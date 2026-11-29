//! The process service: deployment, instances, tasks, incidents, timers.
//!
//! This module connects the token engine to the store and to the broker.
//! The connection is where the two worlds meet:
//!
//! * A capability task posts an ordinary FINALES request (on behalf of a
//!   built-in tenant called `process-engine`) and resumes when any tenant
//!   posts a result for it.
//! * A process with a capability start event is itself a provider: a
//!   pending request for that capability is reserved and an instance is
//!   started for it; the instance's reply becomes the result.
//!
//! Engine runs never nest. Everything that follows from a step (a child
//! process to start, a parent to resume, a request to route) is queued as
//! [`Work`] and handled by [`drive`] one item after another, inside the
//! same store transaction as the action that caused it.

use crate::broker::{self, NewRequest, NewResult, ResultValidation};
use crate::entities::*;
use crate::error::ApiError;
use crate::forms;
use crate::market::{self, Terms};
use crate::store::Db;
use finales_bpmn::engine::{
    AuditEvent, ElementCtx, Engine, EngineError, Host, Instance, InstanceState, ParentRef, TokenState, UserTaskSpec,
};
use finales_bpmn::model::{FormRef, Kind, Problem, ProcessModel, Severity};
use finales_core::crypto::{hex_encode, sha256, uuid4, uuid7};
use finales_core::schema::Violation;
use finales_core::{obj, Json, Map, Timestamp};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

/// Name of the built-in tenant on whose behalf processes post requests
/// and results.
pub const ENGINE_TENANT: &str = "process-engine";

#[derive(Clone, Copy)]
pub struct Settings {
    pub now: Timestamp,
    pub validation: ResultValidation,
}

/// A follow-up step for [`drive`].
#[derive(Clone, Debug)]
pub enum Work {
    Start {
        instance: String,
        node: String,
    },
    /// A request became pending: a deployed process may provide it.
    RouteRequest(String),
    /// An offer for a request was accepted: if the tenant serves the
    /// capability with a process, that process starts now.
    Awarded(String),
    ResultPosted {
        request: String,
        result: String,
    },
    /// In a replay: the recorded result for a request that was not posted.
    ReplayResult {
        instance: String,
        token: u64,
        data: Json,
        info: Json,
    },
    /// A request was retracted from outside the engine.
    RequestWithdrawn {
        request: String,
        message: String,
    },
    ChildEnded {
        parent: ParentRef,
        child: String,
    },
    CancelInstance {
        instance: String,
        reason: String,
    },
    Timer {
        instance: String,
        token: u64,
        boundary: Option<String>,
    },
    Message {
        instance: String,
        token: u64,
        variables: Map,
    },
    CompleteTask {
        instance: String,
        token: u64,
        variables: Map,
    },
    Retry {
        instance: String,
        token: u64,
    },
}

// ------------------------------------------------------------ definitions

pub fn latest_definition<'a>(db: &'a Db, process_id: &str) -> Option<&'a Definition> {
    db.definitions.iter().filter(|d| d.process_id == process_id).max_by_key(|d| d.version)
}

/// The newest version of every deployed process, by process id.
pub fn latest_definitions(db: &Db) -> Vec<&Definition> {
    let mut latest: BTreeMap<&str, &Definition> = BTreeMap::new();
    for definition in db.definitions.iter() {
        let slot = latest.entry(definition.process_id.as_str()).or_insert(definition);
        if definition.version > slot.version {
            *slot = definition;
        }
    }
    latest.into_values().collect()
}

/// The parsed model of a deployed definition, cached.
pub fn model_of(db: &mut Db, definition_key: &str) -> Result<Arc<ProcessModel>, String> {
    if let Some(model) = db.parsed.get(definition_key) {
        return Ok(model.clone());
    }
    let definition = db
        .definitions
        .get(definition_key)
        .ok_or_else(|| format!("the process definition {definition_key} does not exist"))?;
    let model = Arc::new(ProcessModel::parse(&definition.xml).map_err(|e| e.to_string())?);
    db.parsed.insert(definition_key.to_string(), model.clone());
    Ok(model)
}

fn resolve_form(db: &Db, reference: &FormRef) -> Result<(Option<String>, Json), String> {
    match reference {
        FormRef::Linked(id) => db
            .forms
            .get(id)
            .map(|form| (Some(id.clone()), form.schema.clone()))
            .ok_or_else(|| format!("the form \"{id}\" does not exist")),
        FormRef::Embedded(text) => {
            let schema = Json::parse(text).map_err(|e| format!("the embedded form is not valid JSON: {e}"))?;
            forms::check_form(&schema).map_err(|e| format!("the embedded form is not valid: {e}"))?;
            Ok((schema.str_at("id").map(str::to_string), schema))
        }
        FormRef::Key(key) => Err(format!("the form key \"{key}\" cannot be resolved; link a form by its id instead")),
    }
}

pub fn problem_json(problem: &Problem) -> Json {
    obj! {
        "severity" => if problem.severity == Severity::Error { "error" } else { "warning" },
        "element" => problem.element,
        "message" => problem.message,
    }
}

/// Checks a model on its own and against what is registered on this
/// server: capabilities, forms and other processes.
pub fn lint(db: &Db, xml: &str) -> Result<(ProcessModel, Vec<Problem>), String> {
    let model = ProcessModel::parse(xml).map_err(|e| e.to_string())?;
    let mut problems = model.lint();
    let mut report = |severity: Severity, element: &str, message: String| {
        problems.push(Problem { severity, element: Some(element.to_string()), message });
    };
    let offered = broker::offered(db);

    for node in &model.nodes {
        let id = node.id.as_str();
        match &node.kind {
            Kind::CapabilityTask { quantity, methods, .. } => {
                for method in methods {
                    let Some(capability) = broker::find_capability(db, quantity, method) else {
                        if !quantity.is_empty() {
                            report(
                                Severity::Error,
                                id,
                                format!("the capability {quantity}/{method} is not registered"),
                            );
                        }
                        continue;
                    };
                    if !offered.contains(&(quantity.clone(), method.clone())) {
                        report(
                            Severity::Warning,
                            id,
                            format!("no active tenant offers {quantity}/{method} at the moment; requests will wait"),
                        );
                    }
                    let whole_object = node.inputs.len() == 1 && node.inputs[0].target == "parameters";
                    let required = capability.json_schema_specifications["required"].as_array();
                    for name in required.into_iter().flatten().filter_map(Json::as_str) {
                        let mapped =
                            node.inputs.iter().any(|m| m.target == name || m.target.starts_with(&format!("{name}.")));
                        if !whole_object && !mapped {
                            report(
                                Severity::Warning,
                                id,
                                format!(
                                    "the required parameter \"{name}\" of {quantity}/{method} has no input mapping"
                                ),
                            );
                        }
                    }
                }
            }
            Kind::CapabilityStart { quantity, method } => {
                if broker::find_capability(db, quantity, method).is_none() {
                    report(Severity::Error, id, format!("the capability {quantity}/{method} is not registered"));
                }
                let other = latest_definitions(db).into_iter().find(|d| {
                    d.process_id != model.id
                        && d.provides.as_ref().is_some_and(|p| p.quantity == *quantity && p.method == *method)
                });
                if let Some(other) = other {
                    report(
                        Severity::Warning,
                        id,
                        format!("the process {} already provides {quantity}/{method}; requests go to whichever was deployed first", other.process_id),
                    );
                }
            }
            Kind::UserTask { form: Some(form), .. } => {
                if let Err(e) = resolve_form(db, form) {
                    report(Severity::Error, id, e);
                }
            }
            Kind::CallActivity { process_id, .. } => {
                let fixed = finales_core::feel::expression_of(process_id).is_none() && !process_id.is_empty();
                if fixed && process_id != &model.id && latest_definition(db, process_id).is_none() {
                    report(Severity::Warning, id, format!("the called process \"{process_id}\" is not deployed yet"));
                }
            }
            _ => {}
        }
        if let Some(form) = &node.start_form {
            if let Err(e) = resolve_form(db, form) {
                report(Severity::Error, id, e);
            }
        }
    }
    Ok((model, problems))
}

pub struct DeployError {
    pub message: String,
    pub problems: Vec<Problem>,
}

/// Deploys `xml` as a new version of its process.
pub fn deploy(
    db: &mut Db,
    settings: Settings,
    xml: &str,
    model_id: Option<&str>,
    user: Option<&str>,
) -> Result<Definition, DeployError> {
    let (model, problems) = lint(db, xml).map_err(|message| DeployError { message, problems: Vec::new() })?;
    let errors = problems.iter().filter(|p| p.severity == Severity::Error).count();
    if errors > 0 {
        let message = format!(
            "the process cannot be deployed: {errors} problem{} must be fixed first",
            if errors == 1 { "" } else { "s" }
        );
        return Err(DeployError { message, problems });
    }
    let version = latest_definition(db, &model.id).map_or(1, |d| d.version + 1);
    let provides = model
        .capability_start()
        .map(|(_, quantity, method)| CapabilityRef { quantity: quantity.to_string(), method: method.to_string() });
    let definition = Definition {
        key: uuid7(settings.now),
        process_id: model.id.clone(),
        version,
        name: model.name.clone(),
        xml: xml.to_string(),
        deployed_at: settings.now.to_rfc3339(),
        deployed_by: user.map(str::to_string),
        model_id: model_id.map(str::to_string),
        provides: provides.clone(),
        warnings: problems
            .iter()
            .map(|p| match &p.element {
                Some(element) => format!("{element}: {}", p.message),
                None => p.message.clone(),
            })
            .collect(),
    };
    db.parsed.insert(definition.key.clone(), Arc::new(model));
    db.definitions.put(definition.clone());
    if let Some(id) = model_id {
        let hash = hex_encode(&sha256(xml.as_bytes()));
        db.models.update(id, |m| {
            m.deployed_version = Some(version);
            m.deployed_hash = Some(hash);
        });
    }
    refresh_engine_tenant(db, settings.now);

    // A newly deployed provider picks up what is already waiting, like a
    // tenant coming online.
    if let Some(provides) = provides {
        let waiting: VecDeque<Work> = broker::pending_requests(db, Some(&provides.quantity), Some(&provides.method))
            .into_iter()
            .map(|r| Work::RouteRequest(r.uuid.clone()))
            .collect();
        drive(db, settings, waiting);
    }
    Ok(definition)
}

// ----------------------------------------------------------- engine tenant

/// The id of the built-in engine tenant, creating it on first use.
pub fn engine_tenant(db: &mut Db, now: Timestamp) -> String {
    let known = db.meta_value("engine_tenant").and_then(Json::as_str).map(str::to_string);
    if let Some(uuid) = known.filter(|uuid| db.tenants.contains(uuid)) {
        return uuid;
    }
    let tenant = Tenant {
        uuid: uuid4(),
        name: ENGINE_TENANT.to_string(),
        limitations: Json::Arr(Vec::new()),
        contact_person: "Deployed processes of this server".to_string(),
        is_active: true,
        members: Vec::new(),
        kind: "engine".to_string(),
        load_time: now.to_rfc3339(),
        instructions: Json::object(),
        forms: Json::object(),
        workflows: Json::object(),
        prioritisation: "priority".to_string(),
    };
    let uuid = tenant.uuid.clone();
    db.tenants.put(tenant);
    db.set_meta("engine_tenant", Json::from(uuid.as_str()));
    uuid
}

/// Lists the capabilities that deployed processes provide as offered by
/// the engine tenant, so that they count as currently available. A
/// process that a tenant has named as its own workflow is that tenant's
/// offer, not the engine's.
pub fn refresh_engine_tenant(db: &mut Db, now: Timestamp) {
    let entries: Vec<Json> = latest_definitions(db)
        .into_iter()
        .filter_map(|d| Some((d, d.provides.as_ref()?)))
        .filter(|(d, p)| {
            !db.tenants
                .iter()
                .any(|t| t.is_active && t.workflow_for(&p.quantity, &p.method) == Some(d.process_id.as_str()))
        })
        .map(|(_, p)| obj! { "quantity" => p.quantity, "method" => p.method, "limitations" => Json::Arr(Vec::new()) })
        .collect();
    // The engine's tenant comes into being with the first process that
    // needs it, not because someone registered a tenant.
    if entries.is_empty() && known_engine_tenant(db).is_none() {
        return;
    }
    let uuid = engine_tenant(db, now);
    db.tenants.update(&uuid, |t| t.limitations = Json::Arr(entries));
}

/// The id of the engine tenant if it exists already.
fn known_engine_tenant(db: &Db) -> Option<String> {
    db.meta_value("engine_tenant").and_then(Json::as_str).map(str::to_string).filter(|uuid| db.tenants.contains(uuid))
}

// ------------------------------------------------------------------- host

struct DbHost<'a> {
    db: &'a mut Db,
    queue: &'a mut VecDeque<Work>,
    settings: Settings,
}

impl DbHost<'_> {
    /// The tenant that serves `request`: the one whose workflow took it
    /// on, else the engine's own.
    fn serving(&mut self, request: &str) -> String {
        let known = self.db.requests.get(request).and_then(|r| r.served_by.clone());
        match known.filter(|uuid| self.db.tenants.contains(uuid)) {
            Some(uuid) => uuid,
            None => engine_tenant(self.db, self.settings.now),
        }
    }
}

/// The human tenant on whose behalf an instance runs: the one that took
/// on the request that started it, or that started the process calling it.
pub fn serving_tenant<'a>(db: &'a Db, instance: &str) -> Option<&'a Tenant> {
    let mut current = db.instances.get(instance)?;
    for _ in 0..16 {
        if let Some(request) = current.trigger_request.as_ref().and_then(|uuid| db.requests.get(uuid)) {
            return request.served_by.as_ref().and_then(|uuid| db.tenants.get(uuid)).filter(|t| t.kind == "human");
        }
        current = db.instances.get(&current.parent.as_ref()?.instance)?;
    }
    None
}

impl Host for DbHost<'_> {
    fn now(&self) -> Timestamp {
        self.settings.now
    }

    fn create_request(
        &mut self,
        ctx: &ElementCtx,
        quantity: &str,
        methods: &[String],
        parameters: &Json,
        terms: &Json,
    ) -> Result<String, String> {
        if self.db.replays.contains(ctx.instance) {
            // Answered from the record by `replay_advance`; tenants never see it.
            return Ok(format!("replay:{}:{}", ctx.instance, ctx.token));
        }
        let tenant_uuid = engine_tenant(self.db, self.settings.now);
        let new = NewRequest {
            quantity: quantity.to_string(),
            methods: methods.to_vec(),
            // FINALES wants the parameters once per acceptable method.
            parameters: Json::Obj(methods.iter().map(|m| (m.clone(), parameters.clone())).collect()),
            tenant_uuid,
            terms: Terms::from_json(terms, self.settings.now).map_err(|e| e.message())?,
        };
        let origin = Origin {
            instance: ctx.instance.to_string(),
            token: ctx.token,
            element: ctx.element.to_string(),
            process_id: ctx.process_id.to_string(),
        };
        let uuid = broker::create_request(self.db, new, false, Some(origin), None, self.settings.now)
            .map_err(|e| e.message())?;
        self.queue.push_back(Work::RouteRequest(uuid.clone()));
        Ok(uuid)
    }

    fn update_schedule(&mut self, ctx: &ElementCtx, request: &str, schedule: &Json) -> Result<(), String> {
        if self.db.replays.contains(ctx.instance) {
            // The original told the requester; a replay tells nobody.
            return Ok(());
        }
        let tenant_uuid = self.serving(request);
        market::set_schedule(self.db, request, &tenant_uuid, schedule, None, self.settings.now)
            .map(|_| ())
            .map_err(|e| e.message())
    }

    fn post_result(&mut self, ctx: &ElementCtx, request: &str, data: &Json) -> Result<(), String> {
        if self.db.replays.contains(ctx.instance) {
            // The original already answered the request.
            return Ok(());
        }
        // In the name of the tenant whose workflow this is, else the engine's.
        let tenant_uuid = self.serving(request);
        let record = self.db.requests.get(request).ok_or("the request that started this instance no longer exists")?;
        let provided =
            self.db.definitions.get(ctx.definition).and_then(|d| d.provides.as_ref()).map(|p| p.method.clone());
        let method = provided
            .filter(|m| record.methods.contains(m))
            .or_else(|| record.methods.first().cloned())
            .ok_or("the request names no method")?;
        let mut parameters = Map::new();
        parameters.insert(method.as_str(), record.parameters[method.as_str()].clone());
        let new = NewResult {
            data: data.clone(),
            quantity: record.quantity.clone(),
            method: vec![method],
            parameters: Json::Obj(parameters),
            tenant_uuid,
            request_uuid: request.to_string(),
        };
        let result = broker::create_result(self.db, new, false, None, self.settings.validation, self.settings.now)
            .map_err(|e| e.message())?;
        self.queue.push_back(Work::ResultPosted { request: request.to_string(), result });
        Ok(())
    }

    fn create_user_task(&mut self, ctx: &ElementCtx, spec: UserTaskSpec) -> Result<String, String> {
        if self.db.replays.contains(ctx.instance) {
            return Ok(format!("replay:{}:{}", ctx.instance, ctx.token));
        }
        let (form_id, form) = match &spec.form {
            Some(reference) => {
                let (id, schema) = resolve_form(self.db, reference)?;
                (id, Some(schema))
            }
            None => (None, None),
        };
        // In a tenant's internal workflow, a task that names nobody is
        // for the members of that tenant.
        let mut candidate_groups = spec.candidate_groups;
        if spec.assignee.is_none() && candidate_groups.is_empty() && spec.candidate_users.is_empty() {
            if let Some(tenant) = serving_tenant(self.db, ctx.instance).filter(|t| !t.members.is_empty()) {
                candidate_groups.push(tenant.group());
            }
        }
        let task = UserTask {
            key: uuid7(self.settings.now),
            instance: ctx.instance.to_string(),
            definition: ctx.definition.to_string(),
            process_id: ctx.process_id.to_string(),
            element: ctx.element.to_string(),
            name: spec.name,
            token: ctx.token,
            form_id,
            form,
            assignee: spec.assignee,
            candidate_groups,
            candidate_users: spec.candidate_users,
            due_date: spec.due_date,
            state: TaskState::Created,
            created_at: self.settings.now.to_rfc3339(),
            completed_at: None,
            completed_by: None,
            submitted: None,
        };
        let key = task.key.clone();
        self.db.tasks.put(task);
        Ok(key)
    }

    fn start_child(&mut self, ctx: &ElementCtx, process_id: &str, variables: Map) -> Result<String, String> {
        // In a replay the called process is replayed too, from the record
        // of the instance that was called then, in the version of then.
        let replayed = match self.db.replays.get(ctx.instance).cloned() {
            Some(mut parent) => {
                let recorded = recorded_children(self.db, &parent.source, ctx.element);
                let source = take_recorded(&mut parent, "child", ctx.element, recorded)
                    .ok_or("the record holds no called process for this step")?;
                let version = self.db.instances.get(&source).map(|i| i.definition_key.clone());
                self.db.replays.put(parent.clone());
                Some((source, parent.root, version))
            }
            None => None,
        };
        let recorded_version =
            replayed.as_ref().and_then(|(_, _, key)| key.as_ref()).and_then(|key| self.db.definitions.get(key));
        let definition = recorded_version
            .or_else(|| latest_definition(self.db, process_id))
            .cloned()
            .ok_or_else(|| format!("no process with the id \"{process_id}\" is deployed"))?;
        let model = model_of(self.db, &definition.key)?;
        let start = model.manual_start().ok_or("the process has no plain start event to start it at")?;
        let mut child = new_instance(&definition, variables, self.settings.now);
        child.parent = Some(ParentRef { instance: ctx.instance.to_string(), token: ctx.token });
        let key = child.key.clone();
        self.db.save_instance(child);
        if let Some((source, root, _)) = replayed {
            self.db.replays.put(Replay {
                instance: key.clone(),
                source,
                root,
                pending: Vec::new(),
                cursors: Json::object(),
                outcome: None,
                created_at: self.settings.now.to_rfc3339(),
                created_by: None,
            });
        }
        self.queue.push_back(Work::Start { instance: key.clone(), node: start.id.clone() });
        Ok(key)
    }

    fn cancel_request(&mut self, request: &str, reason: &str) {
        let Some(record) = self.db.requests.get(request) else { return };
        if !matches!(record.status, RequestStatus::Pending | RequestStatus::Reserved) {
            return;
        }
        let handler = record.handler.clone();
        let _ = broker::change_request_status(
            self.db,
            request,
            RequestStatus::Retracted,
            Some(reason.to_string()),
            None,
            self.settings.now,
        );
        if let Some(instance) = handler {
            let reason = format!("the request it was serving was retracted: {reason}");
            self.queue.push_back(Work::CancelInstance { instance, reason });
        }
    }

    fn cancel_user_task(&mut self, task: &str) {
        let now = self.settings.now.to_rfc3339();
        self.db.tasks.update(task, |t| {
            if t.state == TaskState::Created {
                t.state = TaskState::Canceled;
                t.completed_at = Some(now);
            }
        });
    }

    fn cancel_child(&mut self, instance: &str, reason: &str) {
        self.queue.push_back(Work::CancelInstance { instance: instance.to_string(), reason: reason.to_string() });
    }

    fn open_incident(&mut self, ctx: &ElementCtx, message: &str) -> String {
        let incident = Incident {
            key: uuid7(self.settings.now),
            instance: ctx.instance.to_string(),
            definition: ctx.definition.to_string(),
            process_id: ctx.process_id.to_string(),
            element: ctx.element.to_string(),
            element_name: ctx.element_name.to_string(),
            token: ctx.token,
            message: message.to_string(),
            created_at: self.settings.now.to_rfc3339(),
            resolved_at: None,
        };
        let key = incident.key.clone();
        self.db.incidents.put(incident);
        key
    }

    fn close_incident(&mut self, incident: &str) {
        let now = self.settings.now.to_rfc3339();
        self.db.incidents.update(incident, |i| i.resolved_at = Some(now));
    }

    fn audit(&mut self, instance: &str, event: AuditEvent) {
        record_audit(self.db, instance, event, self.settings.now);
    }
}

fn record_audit(db: &mut Db, instance: &str, event: AuditEvent, now: Timestamp) {
    let seq = db.audit.last_with_prefix(&format!("{instance}:")).map_or(1, |last| last.seq + 1);
    db.audit.put(AuditRecord {
        id: format!("{instance}:{seq:010}"),
        instance: instance.to_string(),
        seq,
        at: now.to_rfc3339(),
        kind: event.kind.to_string(),
        element: event.element,
        token: event.token,
        detail: event.detail,
    });
}

fn new_instance(definition: &Definition, variables: Map, now: Timestamp) -> Instance {
    Instance {
        key: uuid7(now),
        definition_key: definition.key.clone(),
        process_id: definition.process_id.clone(),
        version: definition.version,
        state: InstanceState::Active,
        variables,
        tokens: Vec::new(),
        next_token: 1,
        joins: BTreeMap::new(),
        parent: None,
        trigger_request: None,
        replied: false,
        business_key: None,
        started_by: None,
        started_at: now.to_rfc3339(),
        ended_at: None,
    }
}

// ----------------------------------------------------------------- driver

/// Loads an instance, lets `action` operate the engine on it and stores it
/// again, queueing whatever follows from the instance having ended.
fn with_instance(
    db: &mut Db,
    settings: Settings,
    queue: &mut VecDeque<Work>,
    key: &str,
    action: impl FnOnce(&mut Engine, &mut Instance) -> Result<(), EngineError>,
) -> Result<(), ApiError> {
    let mut instance = db
        .instances
        .get(key)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("there is no process instance {key}")))?;
    let model = model_of(db, &instance.definition_key).map_err(ApiError::internal)?;
    let was_active = instance.state == InstanceState::Active;
    let outcome = {
        let mut host = DbHost { db: &mut *db, queue: &mut *queue, settings };
        let mut engine = Engine::new(&model, &mut host);
        action(&mut engine, &mut instance)
    };
    if was_active && instance.state != InstanceState::Active {
        if let Some(parent) = instance.parent.clone() {
            queue.push_back(Work::ChildEnded { parent, child: instance.key.clone() });
        }
        let replaying = db.replays.contains(key);
        if let (Some(request), false, false) = (&instance.trigger_request, instance.replied, replaying) {
            let note = match instance.state {
                InstanceState::Completed => format!(
                    "The process instance {} that was serving this request completed without posting a result",
                    instance.key
                ),
                _ => format!(
                    "The process instance {} that was serving this request was cancelled; set the request to pending to have it picked up again",
                    instance.key
                ),
            };
            broker::annotate_request(db, request, note, settings.now);
        }
    }
    db.save_instance(instance);
    replay_advance(db, queue, key);
    outcome.map_err(|e| ApiError::conflict(e.to_string()))
}

/// Handles queued work until none is left. Errors on individual items are
/// expected (a result for a token that has moved on, say) and skipped.
pub fn drive(db: &mut Db, settings: Settings, mut queue: VecDeque<Work>) {
    let mut handled = 0;
    while let Some(work) = queue.pop_front() {
        handled += 1;
        if handled > 100_000 {
            eprintln!("finales: abandoned a chain of more than 100000 process steps; check for processes that start each other endlessly");
            break;
        }
        let _ = step(db, settings, &mut queue, work);
    }
}

/// Like [`drive`], but reports the outcome of the first item, which is the
/// one the caller asked for.
pub fn drive_first(db: &mut Db, settings: Settings, first: Work) -> Result<(), ApiError> {
    let mut queue = VecDeque::new();
    let outcome = step(db, settings, &mut queue, first);
    drive(db, settings, queue);
    outcome
}

fn step(db: &mut Db, settings: Settings, queue: &mut VecDeque<Work>, work: Work) -> Result<(), ApiError> {
    // An answer to a waiting token of a replay is being delivered: the
    // token may be answered again once it waits somewhere else.
    if let Work::ReplayResult { instance, token, .. }
    | Work::CompleteTask { instance, token, .. }
    | Work::Message { instance, token, .. }
    | Work::Timer { instance, token, .. } = &work
    {
        if db.replays.contains(instance) {
            db.replays.update(instance, |r| r.pending.retain(|t| t != token));
        }
    }
    match work {
        Work::Start { instance, node } => with_instance(db, settings, queue, &instance, |engine, inst| {
            engine.start(inst, &node);
            Ok(())
        }),
        Work::RouteRequest(request) => {
            route_request(db, settings, queue, &request);
            Ok(())
        }
        Work::Awarded(request) => {
            serve_awarded(db, settings, queue, &request);
            Ok(())
        }
        Work::ResultPosted { request, result } => {
            let Some(origin) = db.requests.get(&request).and_then(|r| r.origin.clone()) else { return Ok(()) };
            let Some(record) = db.results.get(&result) else { return Ok(()) };
            let data = record.data.clone();
            let awarded = db.requests.get(&request).and_then(|r| r.awarded.clone());
            let info = obj! {
                "uuid" => record.uuid,
                "request_uuid" => record.request_uuid,
                "method" => record.method,
                "tenant_uuid" => record.tenant_uuid,
                "tenant_name" => db.tenants.get(&record.tenant_uuid).map(|t| t.name.clone()),
                "parameters" => record.parameters[record.method.as_str()],
                "ctime" => record.ctime,
                "price" => awarded.as_ref().map(|a| a["price"].clone()),
                "currency" => awarded.as_ref().map(|a| a["currency"].clone()),
            };
            with_instance(db, settings, queue, &origin.instance, |engine, inst| {
                engine.complete_request(inst, origin.token, data, info)
            })
        }
        Work::RequestWithdrawn { request, message } => {
            let Some(record) = db.requests.get(&request) else { return Ok(()) };
            let (origin, handler) = (record.origin.clone(), record.handler.clone());
            if let Some(instance) = handler {
                let reason = format!("the request it was serving was retracted: {message}");
                queue.push_back(Work::CancelInstance { instance, reason });
            }
            match origin {
                Some(origin) => with_instance(db, settings, queue, &origin.instance, |engine, inst| {
                    engine.fail(inst, origin.token, format!("the request {request} was retracted: {message}"))
                }),
                None => Ok(()),
            }
        }
        Work::ChildEnded { parent, child } => {
            let Some(ended) = db.instances.get(&child) else { return Ok(()) };
            let (state, variables) = (ended.state, ended.variables.clone());
            with_instance(db, settings, queue, &parent.instance, |engine, inst| match state {
                InstanceState::Completed => engine.complete_child(inst, parent.token, variables),
                _ => engine.fail(inst, parent.token, format!("the called process instance {child} was cancelled")),
            })
        }
        Work::CancelInstance { instance, reason } => {
            with_instance(db, settings, queue, &instance, |engine, inst| engine.cancel(inst, &reason))
        }
        Work::Timer { instance, token, boundary } => with_instance(db, settings, queue, &instance, |engine, inst| {
            engine.fire_timer(inst, token, boundary.as_deref())
        }),
        Work::Message { instance, token, variables } => {
            with_instance(db, settings, queue, &instance, |engine, inst| engine.deliver_message(inst, token, variables))
        }
        Work::CompleteTask { instance, token, variables } => {
            with_instance(db, settings, queue, &instance, |engine, inst| {
                engine.complete_user_task(inst, token, variables)
            })
        }
        Work::Retry { instance, token } => {
            with_instance(db, settings, queue, &instance, |engine, inst| engine.resolve_incident(inst, token))
        }
        Work::ReplayResult { instance, token, data, info } => {
            with_instance(db, settings, queue, &instance, |engine, inst| {
                engine.complete_request(inst, token, data, info)
            })
        }
    }
}

/// A deployed process that provides what a request asks for, the method
/// it provides, and the tenant whose internal workflow it is (none for a
/// process of the installation itself).
type Provider = (Definition, String, Option<Tenant>);

fn providers_for(db: &Db, request: &Request) -> Vec<Provider> {
    let mut definitions: Vec<&Definition> = latest_definitions(db)
        .into_iter()
        .filter(|d| {
            d.provides.as_ref().is_some_and(|p| p.quantity == request.quantity && request.methods.contains(&p.method))
        })
        .collect();
    definitions.sort_by(|a, b| a.deployed_at.cmp(&b.deployed_at));
    let mut found = Vec::new();
    for definition in definitions {
        let Some(method) = definition.provides.as_ref().map(|p| p.method.clone()) else { continue };
        let owners: Vec<&Tenant> = db
            .tenants
            .iter()
            .filter(|t| {
                t.is_active && t.workflow_for(&request.quantity, &method) == Some(definition.process_id.as_str())
            })
            .collect();
        if owners.is_empty() {
            found.push((definition.clone(), method, None));
        } else {
            found.extend(owners.into_iter().map(|t| (definition.clone(), method.clone(), Some(t.clone()))));
        }
    }
    found
}

/// Who asked, in words: the tenant, or for a request of a process that
/// process, its reference and who started it.
pub fn asked_by(db: &Db, request: &Request) -> String {
    let Some(instance) = request.origin.as_ref().and_then(|o| db.instances.get(&o.instance)) else {
        return db.tenants.get(&request.tenant_uuid).map_or_else(|| "a tenant".to_string(), |t| t.name.clone());
    };
    let name = db
        .definitions
        .get(&instance.definition_key)
        .and_then(|d| d.name.clone())
        .unwrap_or_else(|| instance.process_id.clone());
    match (&instance.business_key, &instance.started_by) {
        (Some(reference), Some(who)) => format!("{name} ({reference}), started by {who}"),
        (Some(reference), None) => format!("{name} ({reference})"),
        (None, Some(who)) => format!("{name}, started by {who}"),
        (None, None) => name,
    }
}

/// Starts an instance of `definition` to serve `request`, in the name of
/// `owner` if the process is a tenant's internal workflow.
fn start_provider(db: &mut Db, settings: Settings, queue: &mut VecDeque<Work>, request: &Request, provider: &Provider) {
    let (definition, method, owner) = provider;
    let Ok(model) = model_of(db, &definition.key) else { return };
    let Some((start, _, _)) = model.capability_start() else { return };

    let mut variables = Map::new();
    variables.insert("parameters", request.parameters[method.as_str()].clone());
    variables.insert(
        "request",
        obj! {
            "uuid" => request.uuid,
            "quantity" => request.quantity,
            "method" => method,
            "tenant_uuid" => request.tenant_uuid,
            "tenant_name" => db.tenants.get(&request.tenant_uuid).map(|t| t.name.clone()),
            "asked_by" => asked_by(db, request),
            "ctime" => request.ctime,
            "priority" => request.priority,
            "budget" => request.budget,
            "needed_by" => request.needed_by,
            "price" => request.awarded.as_ref().map(|a| a["price"].clone()),
        },
    );
    if let Some(tenant) = owner {
        variables.insert("tenant", obj! { "uuid" => tenant.uuid, "name" => tenant.name });
    }
    let mut instance = new_instance(definition, variables, settings.now);
    instance.trigger_request = Some(request.uuid.clone());
    instance.business_key = Some(format!("Request {}", short_id(&request.uuid)));
    let key = instance.key.clone();
    db.save_instance(instance);

    let serving = match owner {
        Some(tenant) => tenant.uuid.clone(),
        None => engine_tenant(db, settings.now),
    };
    let message = match owner {
        Some(tenant) => format!(
            "Taken on by {} with its process {} v{}, instance {key}",
            tenant.name, definition.process_id, definition.version
        ),
        None => format!("Reserved for process {} v{}, instance {key}", definition.process_id, definition.version),
    };
    if request.status == RequestStatus::Pending {
        let _ = broker::change_request_status(
            db,
            &request.uuid,
            RequestStatus::Reserved,
            Some(message),
            None,
            settings.now,
        );
    } else {
        broker::annotate_request(db, &request.uuid, message, settings.now);
    }
    db.requests.update(&request.uuid, |r| {
        r.handler = Some(key.clone());
        r.served_by = Some(serving);
    });
    queue.push_back(Work::Start { instance: key, node: start.id.clone() });
}

/// The last characters of an id. Ids start with the time they were made,
/// so their beginnings are alike; their ends tell them apart.
pub fn short_id(id: &str) -> &str {
    &id[id.len().saturating_sub(8)..]
}

/// If a deployed process provides what `request` asks for, reserves the
/// request and starts an instance to serve it. A request that asks for
/// offers gets one from the installation's own processes instead, and is
/// awarded if its rule allows.
fn route_request(db: &mut Db, settings: Settings, queue: &mut VecDeque<Work>, request_uuid: &str) {
    let Some(request) = db.requests.get(request_uuid).filter(|r| r.status == RequestStatus::Pending).cloned() else {
        return;
    };
    // Set back to pending while the instance serving it is still running:
    // leave it with that instance rather than starting a second one.
    let still_served = request
        .handler
        .as_ref()
        .and_then(|key| db.instances.get(key))
        .is_some_and(|instance| instance.state == InstanceState::Active);
    if still_served {
        return;
    }
    let providers = providers_for(db, &request);
    if request.allocation == "offers" {
        if providers.iter().any(|(_, _, owner)| owner.is_none()) {
            let engine = engine_tenant(db, settings.now);
            let offered = market::offers_of(db, &request.uuid).iter().any(|o| o.tenant_uuid == engine);
            if !offered {
                let offer =
                    obj! { "tenant_uuid" => engine, "price" => 0, "note" => "Done by a process of this installation" };
                let _ = market::post_offer(db, &request.uuid, &offer, None, settings.now);
            }
        }
        try_award(db, settings, queue, &request.uuid);
        return;
    }
    if let Some(provider) = providers.first() {
        start_provider(db, settings, queue, &request, provider);
    }
}

/// Hands the runs of a process over to the tenant that has just named the
/// process as its own workflow: requests that the process is serving in
/// the installation's name are from now on served in the tenant's, and
/// the open tasks of those runs that name nobody go to its members.
/// Without this, what arrived between deploying a process and naming it
/// would stay with the installation.
pub fn adopt_workflows(db: &mut Db, settings: Settings, tenant_uuid: &str) {
    let Some(tenant) = db.tenants.get(tenant_uuid).filter(|t| t.is_active).cloned() else { return };
    // Without an engine tenant no process has served anything yet.
    let Some(engine) = known_engine_tenant(db) else { return };
    let adopted: Vec<(String, String)> = db
        .requests
        .iter()
        .filter(|r| r.status == RequestStatus::Reserved && r.served_by.as_deref() == Some(engine.as_str()))
        .filter_map(|r| {
            let instance = db.instances.get(r.handler.as_ref()?).filter(|i| i.state == InstanceState::Active)?;
            let owned =
                r.methods.iter().any(|m| tenant.workflow_for(&r.quantity, m) == Some(instance.process_id.as_str()));
            owned.then(|| (r.uuid.clone(), instance.key.clone()))
        })
        .collect();
    for (request, instance) in adopted {
        db.requests.update(&request, |r| r.served_by = Some(tenant.uuid.clone()));
        broker::annotate_request(
            db,
            &request,
            format!("From now on served in the name of {}", tenant.name),
            settings.now,
        );
        if tenant.members.is_empty() {
            continue;
        }
        let open: Vec<String> = db
            .tasks
            .iter()
            .filter(|t| t.state == TaskState::Created && t.assignee.is_none())
            .filter(|t| t.candidate_groups.is_empty() && t.candidate_users.is_empty())
            .filter(|t| {
                serving_tenant(db, &t.instance).is_some_and(|s| s.uuid == tenant.uuid) || t.instance == instance
            })
            .map(|t| t.key.clone())
            .collect();
        for task in open {
            db.tasks.update(&task, |t| t.candidate_groups.push(tenant.group()));
        }
    }
}

/// Looks at every pending request again: after a tenant was registered or
/// changed, one of them may now have a process to serve it.
pub fn route_pending(db: &mut Db, settings: Settings) {
    let waiting: VecDeque<Work> = db
        .requests
        .iter()
        .filter(|r| r.status == RequestStatus::Pending)
        .map(|r| Work::RouteRequest(r.uuid.clone()))
        .collect();
    drive(db, settings, waiting);
}

/// Accepts the offer the request's rule picks, if the broker may decide
/// now and an offer qualifies. Returns whether the request was awarded.
pub fn try_award(db: &mut Db, settings: Settings, queue: &mut VecDeque<Work>, request_uuid: &str) -> bool {
    let Some(request) = db.requests.get(request_uuid).cloned() else { return false };
    if !market::ready_to_award(&request, settings.now) {
        return false;
    }
    let Some(offer) = market::choose(db, &request) else { return false };
    if market::accept(db, request_uuid, &offer.id, None, settings.now).is_err() {
        return false;
    }
    queue.push_back(Work::Awarded(request_uuid.to_string()));
    true
}

/// After an award: starts the process the awarded tenant serves the
/// capability with, if it has one. Otherwise its people or its program
/// take it from here.
fn serve_awarded(db: &mut Db, settings: Settings, queue: &mut VecDeque<Work>, request_uuid: &str) {
    let Some(request) = db.requests.get(request_uuid).filter(|r| r.status == RequestStatus::Reserved).cloned() else {
        return;
    };
    let Some(awarded) = request.awarded.as_ref().and_then(|a| a.str_at("tenant_uuid")).map(str::to_string) else {
        return;
    };
    let engine = engine_tenant(db, settings.now);
    let provider = providers_for(db, &request).into_iter().find(|(_, _, owner)| match owner {
        Some(tenant) => tenant.uuid == awarded,
        None => awarded == engine,
    });
    if let Some(provider) = provider {
        start_provider(db, settings, queue, &request, &provider);
    }
}

/// Decides the requests whose time for offers is over. Called with the
/// timers. Returns how many were awarded.
pub fn close_bidding(db: &mut Db, settings: Settings) -> usize {
    let mut queue = VecDeque::new();
    let mut awarded = 0;
    for request in market::windows_closed(db, settings.now) {
        if try_award(db, settings, &mut queue, &request) {
            awarded += 1;
        } else {
            market::window_closed_empty(db, &request, settings.now);
        }
    }
    drive(db, settings, queue);
    awarded
}

// ------------------------------------------------------- instance actions

fn violations_error(violations: &[Violation]) -> ApiError {
    let entries = violations
        .iter()
        .map(|v| {
            let mut location = vec![Json::from("variables")];
            location.extend(v.path.split('/').filter(|p| !p.is_empty()).map(Json::from));
            obj! { "loc" => Json::Arr(location), "msg" => v.message, "type" => v.keyword }
        })
        .collect();
    ApiError { status: 422, detail: Json::Arr(entries) }
}

pub struct StartRequest<'a> {
    pub process_id: Option<&'a str>,
    pub definition_key: Option<&'a str>,
    pub variables: Map,
    pub business_key: Option<String>,
}

/// Starts an instance of a deployed process on behalf of `user`.
pub fn start_instance(db: &mut Db, settings: Settings, start: StartRequest, user: &User) -> Result<String, ApiError> {
    let definition = match (start.definition_key, start.process_id) {
        (Some(key), _) => db.definitions.get(key).cloned(),
        (None, Some(process_id)) => latest_definition(db, process_id).cloned(),
        (None, None) => return Err(ApiError::invalid(&["body", "process_id"], "name the process to start")),
    }
    .ok_or_else(|| ApiError::not_found("there is no such deployed process"))?;
    let model = model_of(db, &definition.key).map_err(ApiError::internal)?;
    let node = model.manual_start().ok_or_else(|| {
        ApiError::bad_request(
            "this process has no plain start event; it is started by a capability request or a message",
        )
    })?;
    let variables = match &node.start_form {
        Some(reference) => {
            let (_, form) = resolve_form(db, reference).map_err(ApiError::bad_request)?;
            forms::validate_submission(&form, &start.variables, &Map::new()).map_err(|v| violations_error(&v))?
        }
        None => start.variables,
    };
    let mut instance = new_instance(&definition, variables, settings.now);
    instance.started_by = Some(user.username.clone());
    instance.business_key = start.business_key.filter(|k| !k.trim().is_empty());
    let key = instance.key.clone();
    db.save_instance(instance);
    drive_first(db, settings, Work::Start { instance: key.clone(), node: node.id.clone() })?;
    Ok(key)
}

/// Sets process variables by hand, typically to repair data before
/// retrying an incident.
pub fn set_variables(db: &mut Db, settings: Settings, key: &str, changes: &Map, user: &User) -> Result<(), ApiError> {
    let mut instance = db
        .instances
        .get(key)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("there is no process instance {key}")))?;
    crate::access::check_steer_instance(db, user, key)?;
    if instance.state != InstanceState::Active {
        return Err(ApiError::conflict("the process instance is no longer active"));
    }
    for (name, value) in changes.iter() {
        if value.is_null() {
            instance.variables.remove(name);
        } else {
            instance.variables.insert(name, value.clone());
        }
    }
    let names: Vec<&str> = changes.keys().collect();
    let event = AuditEvent {
        kind: "variables_changed",
        element: None,
        token: None,
        detail: obj! { "by" => user.username, "names" => names },
    };
    record_audit(db, key, event, settings.now);
    db.save_instance(instance);
    Ok(())
}

/// The variables a task's form sees: process variables overlaid with the
/// task's own.
pub fn task_context(db: &Db, task: &UserTask) -> Map {
    let mut context = Map::new();
    if let Some(instance) = db.instances.get(&task.instance) {
        context.merge(&instance.variables);
        if let Some(token) = instance.token(task.token) {
            context.merge(&token.locals);
        }
    }
    context
}

fn open_task(db: &Db, key: &str, user: &User) -> Result<UserTask, ApiError> {
    let task = db.tasks.get(key).ok_or_else(|| ApiError::not_found(format!("there is no task {key}")))?;
    if !task.visible_to(user) {
        return Err(ApiError::forbidden("this task is not available to you"));
    }
    if task.state != TaskState::Created {
        return Err(ApiError::conflict(format!("this task is already {}", task.state)));
    }
    Ok(task.clone())
}

pub fn claim_task(db: &mut Db, key: &str, user: &User) -> Result<(), ApiError> {
    let task = open_task(db, key, user)?;
    match &task.assignee {
        Some(assignee) if *assignee != user.username => {
            Err(ApiError::conflict(format!("this task is already assigned to {assignee}")))
        }
        _ => {
            db.tasks.update(key, |t| t.assignee = Some(user.username.clone()));
            Ok(())
        }
    }
}

pub fn unclaim_task(db: &mut Db, key: &str, user: &User) -> Result<(), ApiError> {
    let task = open_task(db, key, user)?;
    if task.assignee.as_deref() != Some(user.username.as_str()) && !user.is_admin() {
        return Err(ApiError::forbidden("only the assignee can return a task"));
    }
    db.tasks.update(key, |t| t.assignee = None);
    Ok(())
}

/// Completes a task with the submitted form data.
pub fn complete_task(db: &mut Db, settings: Settings, key: &str, submitted: &Map, user: &User) -> Result<(), ApiError> {
    let task = open_task(db, key, user)?;
    if let Some(assignee) = task.assignee.as_deref().filter(|a| *a != user.username && !user.is_admin()) {
        return Err(ApiError::conflict(format!("this task is assigned to {assignee}")));
    }
    let variables = match &task.form {
        Some(form) => {
            forms::validate_submission(form, submitted, &task_context(db, &task)).map_err(|v| violations_error(&v))?
        }
        None => submitted.clone(),
    };
    let now = settings.now.to_rfc3339();
    db.tasks.update(key, |t| {
        t.state = TaskState::Completed;
        t.assignee = Some(user.username.clone());
        t.completed_at = Some(now);
        t.completed_by = Some(user.username.clone());
        t.submitted = Some(Json::Obj(variables.clone()));
    });
    drive_first(db, settings, Work::CompleteTask { instance: task.instance, token: task.token, variables })
}

/// Whether a deployed process starts when the message `name` is published.
pub fn starts_on_message(db: &mut Db, name: &str) -> bool {
    let keys: Vec<String> = latest_definitions(db).into_iter().map(|d| d.key.clone()).collect();
    keys.iter().any(|key| model_of(db, key).is_ok_and(|model| model.message_start(name).is_some()))
}

/// Publishes a message: delivers it to every waiting catch event with the
/// same name and correlation key, and starts every process with a message
/// start event of that name. Returns (delivered, started). Anyone may
/// start a process this way; a waiting instance gets the message only
/// from someone who may steer it.
pub fn publish_message(
    db: &mut Db,
    settings: Settings,
    name: &str,
    correlation: Option<&str>,
    variables: &Map,
    user: &User,
) -> (usize, usize) {
    let mut queue = VecDeque::new();
    for instance in db.instances.iter().filter(|i| i.state == InstanceState::Active) {
        // Only to instances the sender may steer; see `access`.
        if !crate::access::may_message_instance(db, user, instance, correlation) {
            continue;
        }
        for token in &instance.tokens {
            let TokenState::Message { name: wanted, correlation: key } = &token.state else { continue };
            if wanted == name && (key.is_none() || key.as_deref() == correlation) {
                queue.push_back(Work::Message {
                    instance: instance.key.clone(),
                    token: token.id,
                    variables: variables.clone(),
                });
            }
        }
    }
    let delivered = queue.len();
    let starters: Vec<Definition> = latest_definitions(db).into_iter().cloned().collect();
    let mut started = 0;
    for definition in starters {
        let Ok(model) = model_of(db, &definition.key) else { continue };
        let Some(node) = model.message_start(name) else { continue };
        let mut instance = new_instance(&definition, variables.clone(), settings.now);
        instance.started_by = Some(user.username.clone());
        instance.business_key = correlation.map(str::to_string);
        queue.push_back(Work::Start { instance: instance.key.clone(), node: node.id.clone() });
        db.save_instance(instance);
        started += 1;
    }
    drive(db, settings, queue);
    (delivered, started)
}

/// Fires every timer that is due. Returns how many fired.
pub fn fire_due_timers(db: &mut Db, settings: Settings) -> usize {
    let due = db.due_timers(&settings.now.to_rfc3339());
    let count = due.len();
    for (_, instance, token, boundary) in due {
        let boundary = Some(boundary).filter(|b| !b.is_empty());
        let _ = drive_first(db, settings, Work::Timer { instance, token, boundary });
    }
    count
}

// ------------------------------------------------------------------ views

/// Per-element activity of an instance, derived from its history: how
/// often each element was entered and completed, and which flows were
/// taken.
pub fn element_activity(db: &Db, instance: &str) -> Json {
    let mut elements: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
    let mut flows: BTreeMap<&str, i64> = BTreeMap::new();
    for record in db.audit.prefix(&format!("{instance}:")) {
        let Some(element) = record.element.as_deref() else { continue };
        match record.kind.as_str() {
            "activated" => elements.entry(element).or_default().0 += 1,
            "completed" => elements.entry(element).or_default().1 += 1,
            "flow" => *flows.entry(element).or_default() += 1,
            _ => {}
        }
    }
    obj! {
        "elements" => Json::Obj(elements.into_iter().map(|(k, (a, c))| (k.to_string(), obj! { "activated" => a, "completed" => c })).collect()),
        "flows" => Json::Obj(flows.into_iter().map(|(k, n)| (k.to_string(), Json::Int(n))).collect()),
    }
}

pub fn instance_summary(db: &Db, instance: &Instance) -> Json {
    let definition = db.definitions.get(&instance.definition_key);
    let model = db.parsed.get(&instance.definition_key);
    let name_of = |element: &str| -> String {
        model.and_then(|m| m.node(element)).map_or(element, |n| n.display_name()).to_string()
    };
    let waiting: Vec<Json> = instance
        .tokens
        .iter()
        .filter(|t| !matches!(t.state, TokenState::MultiInstance { .. }))
        .map(|t| obj! { "element" => t.node, "name" => name_of(&t.node), "state" => t.state.label(), "since" => t.since })
        .collect();
    obj! {
        "key" => instance.key,
        "process_id" => instance.process_id,
        "process_name" => definition.and_then(|d| d.name.clone()),
        "version" => instance.version,
        "definition_key" => instance.definition_key,
        "state" => instance.state,
        "incidents" => instance.incidents().count() as i64,
        "business_key" => instance.business_key,
        "started_by" => instance.started_by,
        "started_at" => instance.started_at,
        "ended_at" => instance.ended_at,
        "parent" => instance.parent.as_ref().map(|p| p.instance.clone()),
        "trigger_request" => instance.trigger_request,
        "waiting" => Json::Arr(waiting),
    }
}

// ----------------------------------------------------------------- replay

/// The n-th recorded outcome of `kind` at `element` that this replay has
/// not used yet.
fn take_recorded<T>(replay: &mut Replay, kind: &str, element: &str, recorded: Vec<T>) -> Option<T> {
    let name = format!("{kind}:{element}");
    let used = replay.cursors.get(&name).and_then(Json::as_i64).unwrap_or(0) as usize;
    let item = recorded.into_iter().nth(used)?;
    if let Some(map) = replay.cursors.as_object_mut() {
        map.insert(name, Json::Int(used as i64 + 1));
    }
    Some(item)
}

/// The results the requests of `source` at `element` received, in the
/// order the requests were posted. Requests that got no result are left
/// out, so a detour through an incident is not replayed.
fn recorded_results(db: &Db, source: &str, element: &str) -> Vec<(Json, Json)> {
    db.requests
        .iter()
        .filter(|r| r.origin.as_ref().is_some_and(|o| o.instance == source && o.element == element))
        .filter_map(|r| broker::result_by_request(db, &r.uuid))
        .map(|record| {
            let info = obj! {
                "uuid" => record.uuid,
                "request_uuid" => record.request_uuid,
                "method" => record.method,
                "tenant_uuid" => record.tenant_uuid,
                "parameters" => record.parameters[record.method.as_str()],
                "ctime" => record.ctime,
            };
            (record.data.clone(), info)
        })
        .collect()
}

fn recorded_submissions(db: &Db, source: &str, element: &str) -> Vec<Map> {
    db.tasks
        .iter()
        .filter(|t| t.instance == source && t.element == element && t.state == TaskState::Completed)
        .map(|t| t.submitted.as_ref().and_then(Json::as_object).cloned().unwrap_or_default())
        .collect()
}

fn recorded_history(db: &Db, source: &str, kind: &str, element: &str) -> Vec<Json> {
    db.audit
        .prefix(&format!("{source}:"))
        .filter(|a| a.kind == kind && a.element.as_deref() == Some(element))
        .map(|a| a.detail.clone())
        .collect()
}

fn recorded_children(db: &Db, source: &str, element: &str) -> Vec<String> {
    recorded_history(db, source, "waiting", element)
        .into_iter()
        .filter(|detail| detail.str_at("on") == Some("child"))
        .filter_map(|detail| detail.str_at("ref").map(str::to_string))
        .collect()
}

/// Answers the waiting tokens of a replaying instance from the record.
fn replay_advance(db: &mut Db, queue: &mut VecDeque<Work>, key: &str) {
    let Some(mut replay) = db.replays.get(key).cloned() else { return };
    let Some(instance) = db.instances.get(key).cloned() else { return };
    if instance.state != InstanceState::Active {
        return;
    }
    for token in &instance.tokens {
        if replay.pending.contains(&token.id) {
            continue;
        }
        let element = token.node.as_str();
        let (instance, id) = (key.to_string(), token.id);
        let work = match &token.state {
            TokenState::Request { .. } => {
                let recorded = recorded_results(db, &replay.source, element);
                take_recorded(&mut replay, "request", element, recorded).map(|(data, info)| Work::ReplayResult {
                    instance,
                    token: id,
                    data,
                    info,
                })
            }
            TokenState::UserTask { .. } => {
                let recorded = recorded_submissions(db, &replay.source, element);
                take_recorded(&mut replay, "task", element, recorded).map(|variables| Work::CompleteTask {
                    instance,
                    token: id,
                    variables,
                })
            }
            TokenState::Message { .. } => {
                let recorded = recorded_history(db, &replay.source, "message_received", element);
                take_recorded(&mut replay, "message", element, recorded).map(|detail| Work::Message {
                    instance,
                    token: id,
                    variables: detail.get("variables").and_then(Json::as_object).cloned().unwrap_or_default(),
                })
            }
            // Waiting is not replayed: a timer that was waited for then
            // fires at once now.
            TokenState::Timer { .. } => {
                let recorded = recorded_history(db, &replay.source, "timer_fired", element);
                take_recorded(&mut replay, "timer", element, recorded).map(|_| Work::Timer {
                    instance,
                    token: id,
                    boundary: None,
                })
            }
            _ => None,
        };
        if let Some(work) = work {
            replay.pending.push(token.id);
            queue.push_back(work);
        }
    }
    db.replays.put(replay);
}

/// Runs the process of `source_key` again from its record: same version,
/// same start data, and every request, task, message and timer answered
/// with what was recorded. Nothing is asked of tenants or people. Returns
/// how the replay compares with the original.
pub fn replay_instance(db: &mut Db, settings: Settings, source_key: &str, user: &User) -> Result<Json, ApiError> {
    let source = db
        .instances
        .get(source_key)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("there is no process instance {source_key}")))?;
    crate::access::check_steer_instance(db, user, source_key)?;
    if db.replays.contains(source_key) {
        return Err(ApiError::bad_request("this instance is itself a replay; replay the original instead"));
    }
    let definition = db
        .definitions
        .get(&source.definition_key)
        .cloned()
        .ok_or_else(|| ApiError::conflict("the process version this instance ran on is no longer stored"))?;
    let start_node = db
        .audit
        .prefix(&format!("{source_key}:"))
        .find(|a| a.kind == "instance_started")
        .and_then(|a| a.element.clone())
        .ok_or_else(|| ApiError::conflict("the history of this instance does not say where it started"))?;
    let has_start_data = db
        .audit
        .prefix(&format!("{source_key}:"))
        .any(|a| a.kind == "instance_started" && a.detail.get("variables").is_some());
    if !has_start_data {
        return Err(ApiError::conflict("this instance was recorded without its start data and cannot be replayed"));
    }

    let mut instance = new_instance(&definition, crate::record::start_variables(db, source_key), settings.now);
    instance.started_by = Some(user.username.clone());
    instance.trigger_request = source.trigger_request.clone();
    let label = source.business_key.clone().unwrap_or_else(|| format!("instance {}", short_id(&source.key)));
    instance.business_key = Some(format!("Replay of {label}"));
    let key = instance.key.clone();
    db.save_instance(instance);
    db.replays.put(Replay {
        instance: key.clone(),
        source: source_key.to_string(),
        root: key.clone(),
        pending: Vec::new(),
        cursors: Json::object(),
        outcome: None,
        created_at: settings.now.to_rfc3339(),
        created_by: Some(user.username.clone()),
    });
    drive_first(db, settings, Work::Start { instance: key.clone(), node: start_node })?;

    // Whatever still waits has run out of record: end it there.
    let parts: Vec<Replay> = db.replays.iter().filter(|r| r.root == key).cloned().collect();
    let mut stopped_at = Vec::new();
    for part in &parts {
        let Some(replaying) = db.instances.get(&part.instance).filter(|i| i.state == InstanceState::Active).cloned()
        else {
            continue;
        };
        let model = model_of(db, &replaying.definition_key).ok();
        for token in replaying
            .tokens
            .iter()
            .filter(|t| !matches!(t.state, TokenState::Child { .. } | TokenState::MultiInstance { .. }))
        {
            let name =
                model.as_ref().and_then(|m| m.node(&token.node)).map_or(token.node.as_str(), |n| n.display_name());
            stopped_at.push(Json::from(name));
        }
    }
    if db.instances.get(&key).is_some_and(|i| i.state == InstanceState::Active) {
        let reason = "the replay ended here: the record holds nothing more".to_string();
        let _ = drive_first(db, settings, Work::CancelInstance { instance: key.clone(), reason });
    }

    // Compare what was entered, left and taken, element by element.
    let mut differences = Vec::new();
    for part in &parts {
        let (then, now) = (element_activity(db, &part.source), element_activity(db, &part.instance));
        if then == now {
            continue;
        }
        let model = db.instances.get(&part.instance).and_then(|i| db.parsed.get(&i.definition_key).cloned());
        let empty = Map::new();
        let (before, after) =
            (then["elements"].as_object().unwrap_or(&empty), now["elements"].as_object().unwrap_or(&empty));
        let mut names: Vec<&str> = before.keys().chain(after.keys()).collect();
        names.sort_unstable();
        names.dedup();
        for element in names {
            let count = |side: &Map| side.get(element).and_then(|e| e["activated"].as_i64()).unwrap_or(0);
            if before.get(element) != after.get(element) {
                let name = model.as_ref().and_then(|m| m.node(element)).map_or(element, |n| n.display_name());
                differences.push(Json::from(format!(
                    "{name}: entered {} time(s) in the original, {} in the replay",
                    count(before),
                    count(after)
                )));
            }
        }
        if differences.is_empty() {
            differences.push(Json::from("the same steps ran, but different paths were taken between them"));
        }
    }
    let replayed = db.instances.get(&key).cloned();
    let changed: Vec<Json> = match &replayed {
        Some(replayed) => {
            let mut names: Vec<&str> = source.variables.keys().chain(replayed.variables.keys()).collect();
            names.sort_unstable();
            names.dedup();
            names.into_iter().filter(|n| source.variables.get(n) != replayed.variables.get(n)).map(Json::from).collect()
        }
        None => Vec::new(),
    };
    let outcome = obj! {
        "replay" => key,
        "source" => source_key,
        "same_path" => differences.is_empty(),
        "differences" => Json::Arr(differences),
        "same_variables" => changed.is_empty(),
        "changed_variables" => Json::Arr(changed),
        "stopped_at" => Json::Arr(stopped_at),
        "source_state" => source.state,
        "instances" => parts.len(),
    };
    db.replays.update(&key, |r| r.outcome = Some(outcome.clone()));
    Ok(outcome)
}
