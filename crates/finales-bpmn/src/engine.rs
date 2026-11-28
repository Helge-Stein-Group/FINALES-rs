//! The token engine.
//!
//! An [`Instance`] holds the variables of one run of a process and a set of
//! tokens marking where it currently is. The engine moves tokens through the
//! [`ProcessModel`] until every one of them is waiting for something outside
//! (a person, a tenant, a timer, a message, a child process) or has ended.
//!
//! The engine owns no storage and does no I/O. Everything it needs from the
//! outside world goes through the [`Host`] trait, and the instance is plain
//! data that the caller persists. Failures while executing a model, such as
//! an expression that cannot be evaluated or a request the registry rejects,
//! never abort the run: they park the token as an *incident* that an
//! operator can inspect, fix and retry.

use crate::model::{Flow, FormRef, Kind, MultiInstance, Node, ProcessModel, Timer};
use finales_core::feel::{self, Scope};
use finales_core::json::{FromJson, Json, JsonError, Map, ToJson};
use finales_core::time::{Duration, Timestamp};
use finales_core::{json_enum, json_struct, obj};
use std::collections::BTreeMap;
use std::fmt;

json_enum! {
    pub enum InstanceState { Active = "active", Completed = "completed", Canceled = "canceled" }
}

json_struct! {
    /// The call activity token a child instance reports back to.
    #[derive(Clone, Debug, PartialEq)]
    pub struct ParentRef {
        pub instance: String,
        pub token: u64,
    }
}

json_struct! {
    /// A boundary timer that is running while its activity waits.
    #[derive(Clone, Debug, PartialEq)]
    pub struct ArmedBoundary {
        pub node: String,
        pub due: String,
    }
}

/// What to do when an incident is resolved.
#[derive(Clone, Debug, PartialEq)]
pub enum Retry {
    /// Enter the element again.
    Enter,
    /// Apply the completion of the element again, with the data it
    /// completed with.
    Complete(Map),
    /// Leave the element again.
    Leave,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TokenState {
    /// About to enter its element.
    Ready,
    /// Done with its element and about to take the outgoing flows.
    Leaving,
    UserTask {
        task: String,
    },
    Request {
        request: String,
    },
    Timer {
        due: String,
    },
    Message {
        name: String,
        correlation: Option<String>,
    },
    Child {
        instance: String,
    },
    /// The body of a multi-instance activity, waiting for its iterations.
    MultiInstance {
        items: Vec<Json>,
        results: Vec<Json>,
        done: usize,
        next: usize,
    },
    Incident {
        incident: String,
        message: String,
        retry: Retry,
    },
}

impl TokenState {
    pub fn label(&self) -> &'static str {
        match self {
            TokenState::Ready => "ready",
            TokenState::Leaving => "leaving",
            TokenState::UserTask { .. } => "user_task",
            TokenState::Request { .. } => "request",
            TokenState::Timer { .. } => "timer",
            TokenState::Message { .. } => "message",
            TokenState::Child { .. } => "child",
            TokenState::MultiInstance { .. } => "multi_instance",
            TokenState::Incident { .. } => "incident",
        }
    }
}

impl ToJson for TokenState {
    fn to_json(&self) -> Json {
        let mut out = match self {
            TokenState::Ready | TokenState::Leaving => Json::object(),
            TokenState::UserTask { task } => obj! { "task" => task },
            TokenState::Request { request } => obj! { "request" => request },
            TokenState::Timer { due } => obj! { "due" => due },
            TokenState::Message { name, correlation } => obj! { "name" => name, "correlation" => correlation },
            TokenState::Child { instance } => obj! { "instance" => instance },
            TokenState::MultiInstance { items, results, done, next } => {
                obj! { "items" => items, "results" => results, "done" => *done, "next" => *next }
            }
            TokenState::Incident { incident, message, retry } => {
                let (mode, payload) = match retry {
                    Retry::Enter => ("enter", Json::Null),
                    Retry::Leave => ("leave", Json::Null),
                    Retry::Complete(payload) => ("complete", Json::Obj(payload.clone())),
                };
                obj! { "incident" => incident, "message" => message, "retry" => mode, "payload" => payload }
            }
        };
        if let Some(map) = out.as_object_mut() {
            map.insert("kind", Json::from(self.label()));
        }
        out
    }
}

impl FromJson for TokenState {
    fn from_json(v: &Json) -> Result<Self, JsonError> {
        let kind: String = v.field("kind")?;
        Ok(match kind.as_str() {
            "ready" => TokenState::Ready,
            "leaving" => TokenState::Leaving,
            "user_task" => TokenState::UserTask { task: v.field("task")? },
            "request" => TokenState::Request { request: v.field("request")? },
            "timer" => TokenState::Timer { due: v.field("due")? },
            "message" => TokenState::Message { name: v.field("name")?, correlation: v.field("correlation")? },
            "child" => TokenState::Child { instance: v.field("instance")? },
            "multi_instance" => TokenState::MultiInstance {
                items: v.field("items")?,
                results: v.field("results")?,
                done: v.field("done")?,
                next: v.field("next")?,
            },
            "incident" => {
                let mode: String = v.field("retry")?;
                TokenState::Incident {
                    incident: v.field("incident")?,
                    message: v.field("message")?,
                    retry: match mode.as_str() {
                        "enter" => Retry::Enter,
                        "leave" => Retry::Leave,
                        "complete" => Retry::Complete(v.field("payload")?),
                        other => return Err(JsonError::new(format!("unknown retry mode {other}")).at("retry")),
                    },
                }
            }
            other => return Err(JsonError::new(format!("unknown token state {other}")).at("kind")),
        })
    }
}

json_struct! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct Token {
        pub id: u64,
        /// The element the token is at.
        pub node: String,
        pub state: TokenState,
        /// Variables visible only at this element: input mappings, the
        /// multi-instance element, the data an activity completed with.
        pub locals: Map = Map::new(),
        /// The flow the token arrived by.
        pub via: Option<String>,
        /// For an iteration of a multi-instance activity: its body token.
        pub mi_parent: Option<u64>,
        pub mi_index: Option<usize>,
        /// When the token entered its current state.
        pub since: String,
        pub boundaries: Vec<ArmedBoundary> = Vec::new(),
    }
}

json_struct! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct Instance {
        pub key: String,
        pub definition_key: String,
        pub process_id: String,
        pub version: u32,
        pub state: InstanceState,
        pub variables: Map,
        pub tokens: Vec<Token>,
        pub next_token: u64,
        /// Per joining gateway: the flows that tokens have arrived by so far.
        pub joins: BTreeMap<String, Vec<String>> = BTreeMap::new(),
        pub parent: Option<ParentRef>,
        /// The request that started this instance, if it provides a capability.
        pub trigger_request: Option<String>,
        pub replied: bool = false,
        pub business_key: Option<String>,
        pub started_by: Option<String>,
        pub started_at: String,
        pub ended_at: Option<String>,
    }
}

impl Instance {
    pub fn token(&self, id: u64) -> Option<&Token> {
        self.tokens.iter().find(|t| t.id == id)
    }

    pub fn incidents(&self) -> impl Iterator<Item = &Token> {
        self.tokens.iter().filter(|t| matches!(t.state, TokenState::Incident { .. }))
    }
}

/// One entry of an instance's history.
#[derive(Clone, Debug, PartialEq)]
pub struct AuditEvent {
    pub kind: &'static str,
    pub element: Option<String>,
    pub token: Option<u64>,
    pub detail: Json,
}

/// Identifies the element an engine call is about.
pub struct ElementCtx<'a> {
    pub instance: &'a str,
    pub definition: &'a str,
    pub process_id: &'a str,
    pub element: &'a str,
    pub element_name: &'a str,
    pub token: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UserTaskSpec {
    pub name: String,
    pub form: Option<FormRef>,
    pub assignee: Option<String>,
    pub candidate_groups: Vec<String>,
    pub candidate_users: Vec<String>,
    pub due_date: Option<String>,
}

/// The engine's window to the rest of the system. A call that returns
/// `Err` turns into an incident on the element concerned.
pub trait Host {
    fn now(&self) -> Timestamp;
    /// Posts a capability request and returns its id. `terms` holds what
    /// the task sets of priority, budget and allocation.
    fn create_request(
        &mut self,
        ctx: &ElementCtx,
        quantity: &str,
        methods: &[String],
        parameters: &Json,
        terms: &Json,
    ) -> Result<String, String>;
    /// Records what was booked for the request that started the instance
    /// and when its result is expected.
    fn update_schedule(&mut self, ctx: &ElementCtx, request: &str, schedule: &Json) -> Result<(), String>;
    /// Posts the result for the request that started the instance.
    fn post_result(&mut self, ctx: &ElementCtx, request: &str, data: &Json) -> Result<(), String>;
    fn create_user_task(&mut self, ctx: &ElementCtx, spec: UserTaskSpec) -> Result<String, String>;
    /// Starts an instance of another process and returns its key. The host
    /// calls [`Engine::complete_child`] when that instance completes.
    fn start_child(&mut self, ctx: &ElementCtx, process_id: &str, variables: Map) -> Result<String, String>;
    fn cancel_request(&mut self, request: &str, reason: &str);
    fn cancel_user_task(&mut self, task: &str);
    fn cancel_child(&mut self, instance: &str, reason: &str);
    fn open_incident(&mut self, ctx: &ElementCtx, message: &str) -> String;
    fn close_incident(&mut self, incident: &str);
    fn audit(&mut self, instance: &str, event: AuditEvent);
}

#[derive(Clone, Debug, PartialEq)]
pub enum EngineError {
    NotActive,
    NoSuchToken(u64),
    /// The token is not waiting for what the caller tried to complete,
    /// usually because it was completed or cancelled in the meantime.
    NotWaiting {
        token: u64,
        expected: &'static str,
        actual: &'static str,
    },
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::NotActive => f.write_str("the process instance is no longer active"),
            EngineError::NoSuchToken(id) => write!(f, "the process instance has no token {id}"),
            EngineError::NotWaiting { token, expected, actual } => {
                write!(f, "token {token} is not waiting for a {expected}; its state is {actual}")
            }
        }
    }
}

impl std::error::Error for EngineError {}

/// Sets `path` (a variable name, or a dotted path into nested objects) in
/// `map`, creating intermediate objects as needed.
pub fn assign(map: &mut Map, path: &str, value: Json) {
    match path.split_once('.') {
        None => {
            map.insert(path, value);
        }
        Some((head, rest)) => {
            let slot = map.get_or_insert_with(head, Json::object);
            if !matches!(slot, Json::Obj(_)) {
                *slot = Json::object();
            }
            if let Json::Obj(inner) = slot {
                assign(inner, rest, value);
            }
        }
    }
}

/// Local variable holding what a multi-instance iteration completed with.
const COMPLETION: &str = "_completion";
/// A run that takes this many steps without reaching a wait state is
/// assumed to be looping forever.
const MAX_STEPS: usize = 20_000;
const MAX_ITERATIONS: usize = 10_000;

fn evaluate(inst: &Instance, token: &Token, extra: Option<&Map>, attribute: &str) -> Result<Json, String> {
    let mut scope = Scope::new().layer(&inst.variables).layer(&token.locals);
    if let Some(extra) = extra {
        scope = scope.layer(extra);
    }
    feel::evaluate_attribute(attribute, &scope).map_err(|e| e.to_string())
}

fn condition(inst: &Instance, token: &Token, source: &str) -> Result<Json, String> {
    let scope = Scope::new().layer(&inst.variables).layer(&token.locals);
    feel::evaluate_condition(source, &scope).map_err(|e| e.to_string())
}

/// Evaluates an optional attribute to text; `null` and "" mean absent.
fn text(inst: &Instance, token: &Token, attribute: &Option<String>, what: &str) -> Result<Option<String>, String> {
    let Some(attribute) = attribute else { return Ok(None) };
    match evaluate(inst, token, None, attribute).map_err(|e| format!("{what}: {e}"))? {
        Json::Null => Ok(None),
        Json::Str(s) if s.trim().is_empty() => Ok(None),
        Json::Str(s) => Ok(Some(s.trim().to_string())),
        other if other.is_number() => Ok(Some(other.to_compact())),
        other => Err(format!("{what} must be text, got {}", other.type_name())),
    }
}

/// Evaluates named texts or expressions to an object; what comes out
/// empty is left out.
fn texts(inst: &Instance, token: &Token, fields: &[(String, String)], what: &str) -> Result<Json, String> {
    let mut found = Map::new();
    for (name, value) in fields {
        let label = format!("{what} {}", name.replace('_', " "));
        if let Some(text) = text(inst, token, &Some(value.clone()), &label)? {
            found.insert(name.as_str(), Json::from(text));
        }
    }
    Ok(Json::Obj(found))
}

/// Evaluates an optional attribute to a list of names: a list, or text
/// with commas.
fn names(inst: &Instance, token: &Token, attribute: &Option<String>, what: &str) -> Result<Vec<String>, String> {
    let Some(attribute) = attribute else { return Ok(Vec::new()) };
    let split = |s: &str| s.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
    match evaluate(inst, token, None, attribute).map_err(|e| format!("{what}: {e}"))? {
        Json::Null => Ok(Vec::new()),
        Json::Str(s) => Ok(split(&s)),
        Json::Arr(items) => items
            .iter()
            .map(|i| i.as_str().map(|s| s.trim().to_string()).ok_or_else(|| format!("{what} must be a list of names")))
            .collect(),
        other => Err(format!("{what} must be text or a list, got {}", other.type_name())),
    }
}

pub struct Engine<'a> {
    pub model: &'a ProcessModel,
    pub host: &'a mut dyn Host,
}

impl<'a> Engine<'a> {
    pub fn new(model: &'a ProcessModel, host: &'a mut dyn Host) -> Self {
        Engine { model, host }
    }

    // ------------------------------------------------------- public entry

    /// Places a token on `start_node` and runs the instance.
    pub fn start(&mut self, inst: &mut Instance, start_node: &str) {
        // The variables the instance starts with are part of its record: a
        // replay begins from them.
        let detail = obj! { "variables" => Json::Obj(inst.variables.clone()) };
        self.audit(inst, "instance_started", Some(start_node), None, detail);
        self.spawn(inst, start_node, None, TokenState::Ready);
        self.run(inst);
    }

    /// Completes the user task `token` is waiting for with the submitted
    /// `variables`.
    pub fn complete_user_task(&mut self, inst: &mut Instance, token: u64, variables: Map) -> Result<(), EngineError> {
        let idx = self.waiting(inst, token, "user task", |s| matches!(s, TokenState::UserTask { .. }))?;
        self.finish(inst, idx, variables);
        self.run(inst);
        Ok(())
    }

    /// Resumes the capability task `token` is at with the posted result.
    /// `info` describes the result (id, method, posting tenant).
    pub fn complete_request(
        &mut self,
        inst: &mut Instance,
        token: u64,
        data: Json,
        info: Json,
    ) -> Result<(), EngineError> {
        let idx = self.waiting(inst, token, "result", |s| matches!(s, TokenState::Request { .. }))?;
        let mut payload = Map::new();
        payload.insert("result", data);
        payload.insert("resultInfo", info);
        self.finish(inst, idx, payload);
        self.run(inst);
        Ok(())
    }

    /// Resumes the call activity `token` is at with the variables of the
    /// completed child instance.
    pub fn complete_child(&mut self, inst: &mut Instance, token: u64, variables: Map) -> Result<(), EngineError> {
        let idx = self.waiting(inst, token, "called process", |s| matches!(s, TokenState::Child { .. }))?;
        self.finish(inst, idx, variables);
        self.run(inst);
        Ok(())
    }

    /// Delivers a message to the catch event `token` is waiting at.
    pub fn deliver_message(&mut self, inst: &mut Instance, token: u64, variables: Map) -> Result<(), EngineError> {
        let idx = self.waiting(inst, token, "message", |s| matches!(s, TokenState::Message { .. }))?;
        let (element, id) = (inst.tokens[idx].node.clone(), inst.tokens[idx].id);
        let detail = obj! { "variables" => Json::Obj(variables.clone()) };
        self.audit(inst, "message_received", Some(&element), Some(id), detail);
        self.finish(inst, idx, variables);
        self.run(inst);
        Ok(())
    }

    /// Fires a due timer: the timer event `token` waits at, or with
    /// `boundary` the boundary timer of that id on the token's activity.
    pub fn fire_timer(&mut self, inst: &mut Instance, token: u64, boundary: Option<&str>) -> Result<(), EngineError> {
        let model = self.model;
        let Some(boundary) = boundary else {
            let idx = self.waiting(inst, token, "timer", |s| matches!(s, TokenState::Timer { .. }))?;
            let element = inst.tokens[idx].node.clone();
            self.audit(inst, "timer_fired", Some(&element), Some(token), Json::Null);
            self.finish(inst, idx, Map::new());
            self.run(inst);
            return Ok(());
        };
        let idx = self.waiting(inst, token, "boundary timer", |_| true)?;
        let armed = inst.tokens[idx].boundaries.iter().position(|b| b.node == boundary);
        let (Some(armed), Some(node)) = (armed, model.node(boundary)) else {
            return Err(EngineError::NotWaiting {
                token,
                expected: "boundary timer",
                actual: inst.tokens[idx].state.label(),
            });
        };
        self.audit(inst, "timer_fired", Some(boundary), Some(token), Json::Null);
        if matches!(node.kind, Kind::BoundaryTimer { interrupting: true, .. }) {
            let state = inst.tokens[idx].state.clone();
            let activity = inst.tokens[idx].node.clone();
            self.cancel_wait(&state, "interrupted by a boundary timer");
            self.audit(inst, "interrupted", Some(&activity), Some(token), obj! { "by" => boundary });
            let now = self.now();
            let t = &mut inst.tokens[idx];
            t.node = boundary.to_string();
            t.state = TokenState::Leaving;
            t.locals = Map::new();
            t.boundaries.clear();
            t.via = None;
            t.since = now;
        } else {
            inst.tokens[idx].boundaries.remove(armed);
            self.spawn(inst, boundary, None, TokenState::Leaving);
        }
        self.run(inst);
        Ok(())
    }

    /// Retries the element whose incident `token` is parked on.
    pub fn resolve_incident(&mut self, inst: &mut Instance, token: u64) -> Result<(), EngineError> {
        let idx = self.waiting(inst, token, "resolved incident", |s| matches!(s, TokenState::Incident { .. }))?;
        let TokenState::Incident { incident, retry, .. } = inst.tokens[idx].state.clone() else {
            return Err(EngineError::NoSuchToken(token));
        };
        self.host.close_incident(&incident);
        let element = inst.tokens[idx].node.clone();
        self.audit(inst, "incident_resolved", Some(&element), Some(token), Json::Null);
        match retry {
            Retry::Enter => {
                // Forget what the input mappings of the failed attempt
                // produced: they would shadow the process variables that
                // were repaired in the meantime.
                if let Some(node) = self.model.node(&element) {
                    let item = node.multi.as_ref().and_then(|m| m.input_element.as_deref());
                    for mapping in &node.inputs {
                        let name = mapping.target.split('.').next().unwrap_or(&mapping.target);
                        if Some(name) != item && name != "loopCounter" {
                            inst.tokens[idx].locals.remove(name);
                        }
                    }
                }
                self.set_state(inst, idx, TokenState::Ready)
            }
            Retry::Leave => self.set_state(inst, idx, TokenState::Leaving),
            Retry::Complete(payload) => self.finish(inst, idx, payload),
        }
        self.run(inst);
        Ok(())
    }

    /// Parks `token` as an incident because what it waits for will not
    /// arrive any more (the request was retracted, the called process was
    /// cancelled). Resolving the incident enters the element afresh.
    pub fn fail(&mut self, inst: &mut Instance, token: u64, message: String) -> Result<(), EngineError> {
        let idx = self.waiting(inst, token, "request, task or called process", |s| {
            matches!(s, TokenState::Request { .. } | TokenState::Child { .. } | TokenState::UserTask { .. })
        })?;
        inst.tokens[idx].boundaries.clear();
        self.incident(inst, idx, message, Retry::Enter);
        Ok(())
    }

    /// Cancels the instance and everything it is waiting for.
    pub fn cancel(&mut self, inst: &mut Instance, reason: &str) -> Result<(), EngineError> {
        if inst.state != InstanceState::Active {
            return Err(EngineError::NotActive);
        }
        let states: Vec<TokenState> = inst.tokens.iter().map(|t| t.state.clone()).collect();
        for state in &states {
            self.cancel_wait(state, reason);
        }
        inst.tokens.clear();
        inst.joins.clear();
        inst.state = InstanceState::Canceled;
        inst.ended_at = Some(self.now());
        self.audit(inst, "instance_canceled", None, None, obj! { "reason" => reason });
        Ok(())
    }

    /// Advances every token that can move until all are waiting or gone.
    pub fn run(&mut self, inst: &mut Instance) {
        let mut steps = 0;
        while inst.state == InstanceState::Active {
            let movable = inst.tokens.iter().position(|t| matches!(t.state, TokenState::Ready | TokenState::Leaving));
            let Some(idx) = movable else { break };
            steps += 1;
            if steps > MAX_STEPS {
                let retry = if inst.tokens[idx].state == TokenState::Ready { Retry::Enter } else { Retry::Leave };
                let message = format!(
                    "the process took {MAX_STEPS} steps without waiting for anything, which looks like an endless loop"
                );
                self.incident(inst, idx, message, retry);
                break;
            }
            if inst.tokens[idx].state == TokenState::Ready {
                self.enter(inst, idx);
            } else {
                self.leave(inst, idx);
            }
        }
        if inst.state == InstanceState::Active && inst.tokens.is_empty() {
            inst.state = InstanceState::Completed;
            inst.ended_at = Some(self.now());
            self.audit(inst, "instance_completed", None, None, Json::Null);
        }
    }

    // ------------------------------------------------------------ helpers

    fn now(&self) -> String {
        self.host.now().to_rfc3339()
    }

    fn audit(&mut self, inst: &Instance, kind: &'static str, element: Option<&str>, token: Option<u64>, detail: Json) {
        self.host.audit(&inst.key, AuditEvent { kind, element: element.map(str::to_string), token, detail });
    }

    fn waiting(
        &self,
        inst: &Instance,
        token: u64,
        expected: &'static str,
        accept: impl Fn(&TokenState) -> bool,
    ) -> Result<usize, EngineError> {
        if inst.state != InstanceState::Active {
            return Err(EngineError::NotActive);
        }
        let idx = inst.tokens.iter().position(|t| t.id == token).ok_or(EngineError::NoSuchToken(token))?;
        if accept(&inst.tokens[idx].state) {
            Ok(idx)
        } else {
            Err(EngineError::NotWaiting { token, expected, actual: inst.tokens[idx].state.label() })
        }
    }

    fn spawn(&mut self, inst: &mut Instance, node: &str, via: Option<&str>, state: TokenState) -> u64 {
        let id = inst.next_token;
        inst.next_token += 1;
        inst.tokens.push(Token {
            id,
            node: node.to_string(),
            state,
            locals: Map::new(),
            via: via.map(str::to_string),
            mi_parent: None,
            mi_index: None,
            since: self.now(),
            boundaries: Vec::new(),
        });
        id
    }

    fn set_state(&mut self, inst: &mut Instance, idx: usize, state: TokenState) {
        let now = self.now();
        let token = &mut inst.tokens[idx];
        token.state = state;
        token.since = now;
    }

    fn incident(&mut self, inst: &mut Instance, idx: usize, message: String, retry: Retry) {
        let model = self.model;
        let (element, id) = (inst.tokens[idx].node.clone(), inst.tokens[idx].id);
        let name = model.node(&element).map_or(element.as_str(), Node::display_name).to_string();
        let ctx = ElementCtx {
            instance: &inst.key,
            definition: &inst.definition_key,
            process_id: &inst.process_id,
            element: &element,
            element_name: &name,
            token: id,
        };
        let incident = self.host.open_incident(&ctx, &message);
        self.audit(inst, "incident", Some(&element), Some(id), obj! { "message" => message });
        self.set_state(inst, idx, TokenState::Incident { incident, message, retry });
    }

    fn cancel_wait(&mut self, state: &TokenState, reason: &str) {
        match state {
            TokenState::UserTask { task } => self.host.cancel_user_task(task),
            TokenState::Request { request } => self.host.cancel_request(request, reason),
            TokenState::Child { instance } => self.host.cancel_child(instance, reason),
            TokenState::Incident { incident, .. } => self.host.close_incident(incident),
            _ => {}
        }
    }

    /// Evaluates the input mappings of `node` into the token's locals and
    /// returns the mapped values on their own.
    fn inputs(&self, inst: &mut Instance, idx: usize, node: &Node) -> Result<Map, String> {
        let mut mapped = Map::new();
        for mapping in &node.inputs {
            let value = evaluate(inst, &inst.tokens[idx], None, &mapping.source)
                .map_err(|e| format!("input mapping to {}: {e}", mapping.target))?;
            assign(&mut inst.tokens[idx].locals, &mapping.target, value.clone());
            assign(&mut mapped, &mapping.target, value);
        }
        Ok(mapped)
    }

    fn due(&self, inst: &Instance, token: &Token, timer: &Timer) -> Result<String, String> {
        let now = self.host.now();
        let read = |source: &str| -> Result<String, String> {
            match evaluate(inst, token, None, source)? {
                Json::Str(s) => Ok(s),
                other => Err(format!("the timer value must be text, got {}", other.type_name())),
            }
        };
        match timer {
            Timer::Duration(source) => {
                let value = read(source)?;
                let duration = Duration::parse(&value)
                    .ok_or_else(|| format!("\"{value}\" is not an ISO 8601 duration such as PT30M"))?;
                Ok(now.plus(&duration).to_rfc3339())
            }
            Timer::Date(source) => {
                let value = read(source)?;
                Timestamp::parse(&value)
                    .map(|t| t.to_rfc3339())
                    .ok_or_else(|| format!("\"{value}\" is not an ISO 8601 date-time"))
            }
            Timer::Cycle(_) => Err("repeating timers are not supported".into()),
        }
    }

    /// Puts the token into a wait state and starts the boundary timers of
    /// its activity.
    fn wait(&mut self, inst: &mut Instance, idx: usize, node: &Node, state: TokenState, reference: &str) {
        let model = self.model;
        let on = state.label();
        let mut armed = Vec::new();
        for boundary in model.boundaries_of(&node.id) {
            if let Kind::BoundaryTimer { timer, .. } = &boundary.kind {
                match self.due(inst, &inst.tokens[idx], timer) {
                    Ok(due) => armed.push(ArmedBoundary { node: boundary.id.clone(), due }),
                    Err(e) => {
                        let detail = obj! { "boundary" => boundary.id, "message" => e };
                        self.audit(inst, "boundary_not_armed", Some(&node.id), Some(inst.tokens[idx].id), detail);
                    }
                }
            }
        }
        self.set_state(inst, idx, state);
        inst.tokens[idx].boundaries = armed;
        self.audit(inst, "waiting", Some(&node.id), Some(inst.tokens[idx].id), obj! { "on" => on, "ref" => reference });
    }

    /// Writes a value produced at the token's element: into the instance
    /// variables, or into the token's own scope for a multi-instance
    /// iteration (so that parallel iterations cannot overwrite each other).
    fn store(inst: &mut Instance, idx: usize, path: &str, value: Json) {
        if inst.tokens[idx].mi_parent.is_some() {
            assign(&mut inst.tokens[idx].locals, path, value);
        } else {
            assign(&mut inst.variables, path, value);
        }
    }

    /// Moves the token at `idx` along `flows`, adding tokens for parallel
    /// paths. With no flow to take, the token ends here.
    fn take(&mut self, inst: &mut Instance, idx: usize, flows: &[&Flow]) {
        if flows.is_empty() {
            inst.tokens.remove(idx);
            return;
        }
        let id = inst.tokens[idx].id;
        for (i, flow) in flows.iter().enumerate() {
            self.audit(inst, "flow", Some(&flow.id), Some(id), Json::Null);
            if i == 0 {
                let now = self.now();
                let token = &mut inst.tokens[idx];
                token.node = flow.target.clone();
                token.via = Some(flow.id.clone());
                token.state = TokenState::Ready;
                token.locals = Map::new();
                token.boundaries.clear();
                token.mi_parent = None;
                token.mi_index = None;
                token.since = now;
            } else {
                self.spawn(inst, &flow.target, Some(&flow.id), TokenState::Ready);
            }
        }
    }

    // ----------------------------------------------------------- entering

    fn enter(&mut self, inst: &mut Instance, idx: usize) {
        let model = self.model;
        let node_id = inst.tokens[idx].node.clone();
        let token_id = inst.tokens[idx].id;
        let Some(node) = model.node(&node_id) else {
            let message = format!("element {node_id} does not exist in this version of the process");
            return self.incident(inst, idx, message, Retry::Enter);
        };
        self.audit(inst, "activated", Some(&node_id), Some(token_id), Json::Null);

        if let (Some(multi), None) = (&node.multi, inst.tokens[idx].mi_parent) {
            return self.enter_multi(inst, idx, node, multi);
        }

        // Building the context borrows `inst`; the macro keeps that borrow
        // local to each host call.
        macro_rules! ctx {
            () => {
                ElementCtx {
                    instance: &inst.key,
                    definition: &inst.definition_key,
                    process_id: &inst.process_id,
                    element: &node.id,
                    element_name: node.display_name(),
                    token: token_id,
                }
            };
        }
        macro_rules! attempt {
            ($result:expr) => {
                match $result {
                    Ok(value) => value,
                    Err(message) => return self.incident(inst, idx, message, Retry::Enter),
                }
            };
        }

        match &node.kind {
            Kind::StartEvent
            | Kind::CapabilityStart { .. }
            | Kind::MessageStart { .. }
            | Kind::Task
            | Kind::BoundaryTimer { .. } => self.set_state(inst, idx, TokenState::Leaving),

            Kind::EndEvent => {
                self.audit(inst, "completed", Some(&node_id), Some(token_id), Json::Null);
                inst.tokens.remove(idx);
            }

            Kind::TerminateEnd => {
                self.audit(inst, "completed", Some(&node_id), Some(token_id), Json::Null);
                let others: Vec<TokenState> =
                    inst.tokens.iter().filter(|t| t.id != token_id).map(|t| t.state.clone()).collect();
                for state in &others {
                    self.cancel_wait(state, "the process reached a terminate end event");
                }
                inst.tokens.clear();
                inst.joins.clear();
            }

            Kind::ReplyEnd | Kind::ReplyTask => {
                let mapped = attempt!(self.inputs(inst, idx, node));
                let data = match mapped.get("data") {
                    Some(data) if mapped.len() == 1 => data.clone(),
                    _ => Json::Obj(mapped),
                };
                let request = attempt!(inst.trigger_request.clone().ok_or_else(|| {
                    "this instance was not started by a capability request, so there is nothing to reply to".to_string()
                }));
                attempt!(self
                    .host
                    .post_result(&ctx!(), &request, &data)
                    .map_err(|e| format!("the result was not accepted: {e}")));
                inst.replied = true;
                self.audit(inst, "result_posted", Some(&node_id), Some(token_id), obj! { "request" => request });
                if node.kind == Kind::ReplyEnd {
                    self.audit(inst, "completed", Some(&node_id), Some(token_id), Json::Null);
                    inst.tokens.remove(idx);
                } else {
                    self.set_state(inst, idx, TokenState::Leaving);
                }
            }

            Kind::UserTask { form, assignee, candidate_groups, candidate_users, due_date } => {
                attempt!(self.inputs(inst, idx, node));
                let token = &inst.tokens[idx];
                let spec = UserTaskSpec {
                    name: node.display_name().to_string(),
                    form: form.clone(),
                    assignee: attempt!(text(inst, token, assignee, "assignee")),
                    candidate_groups: attempt!(names(inst, token, candidate_groups, "candidate groups")),
                    candidate_users: attempt!(names(inst, token, candidate_users, "candidate users")),
                    due_date: attempt!(text(inst, token, due_date, "due date")),
                };
                let task = attempt!(self.host.create_user_task(&ctx!(), spec));
                self.wait(inst, idx, node, TokenState::UserTask { task: task.clone() }, &task);
            }

            Kind::CapabilityTask { quantity, methods, terms, .. } => {
                let mapped = attempt!(self.inputs(inst, idx, node));
                // A single mapping to `parameters` supplies the whole object.
                let parameters = match mapped.get("parameters") {
                    Some(whole @ Json::Obj(_)) if mapped.len() == 1 => whole.clone(),
                    _ => Json::Obj(mapped),
                };
                let terms = attempt!(texts(inst, &inst.tokens[idx], terms, "the request's"));
                let request = attempt!(self
                    .host
                    .create_request(&ctx!(), quantity, methods, &parameters, &terms)
                    .map_err(|e| format!("the request for {quantity} was not accepted: {e}")));
                self.wait(inst, idx, node, TokenState::Request { request: request.clone() }, &request);
            }

            Kind::ScheduleTask { fields } => {
                attempt!(self.inputs(inst, idx, node));
                let schedule = attempt!(texts(inst, &inst.tokens[idx], fields, "the schedule's"));
                let request = attempt!(inst.trigger_request.clone().ok_or_else(|| {
                    "this instance was not started by a capability request, so there is nobody to tell".to_string()
                }));
                attempt!(self
                    .host
                    .update_schedule(&ctx!(), &request, &schedule)
                    .map_err(|e| format!("the schedule was not accepted: {e}")));
                self.audit(inst, "schedule_recorded", Some(&node_id), Some(token_id), schedule);
                self.set_state(inst, idx, TokenState::Leaving);
            }

            Kind::ScriptTask { expression, result_variable } => {
                attempt!(self.inputs(inst, idx, node));
                let value = attempt!(evaluate(inst, &inst.tokens[idx], None, expression));
                if inst.tokens[idx].mi_parent.is_some() {
                    inst.tokens[idx].locals.insert(COMPLETION, value.clone());
                }
                Self::store(inst, idx, result_variable, value);
                self.set_state(inst, idx, TokenState::Leaving);
            }

            Kind::CallActivity { process_id, propagate_parent, .. } => {
                let mapped = attempt!(self.inputs(inst, idx, node));
                let called = match attempt!(evaluate(inst, &inst.tokens[idx], None, process_id)) {
                    Json::Str(s) if !s.trim().is_empty() => s.trim().to_string(),
                    other => {
                        let message = format!("the called process id must be text, got {}", other.type_name());
                        return self.incident(inst, idx, message, Retry::Enter);
                    }
                };
                let mut variables = Map::new();
                if *propagate_parent {
                    variables.merge(&inst.variables);
                    variables.merge(&inst.tokens[idx].locals);
                    variables.remove(COMPLETION);
                }
                variables.merge(&mapped);
                let child = attempt!(self
                    .host
                    .start_child(&ctx!(), &called, variables)
                    .map_err(|e| format!("the process {called} could not be started: {e}")));
                self.wait(inst, idx, node, TokenState::Child { instance: child.clone() }, &child);
            }

            Kind::ExclusiveGateway => {
                let flows: Vec<&Flow> = node.outgoing.iter().filter_map(|f| model.flow(f)).collect();
                let chosen = if flows.len() <= 1 {
                    flows.first().copied()
                } else {
                    let mut hit = None;
                    for flow in flows.iter().filter(|f| Some(&f.id) != node.default_flow.as_ref()) {
                        let holds = match &flow.condition {
                            None => true,
                            Some(source) => {
                                let verdict = condition(inst, &inst.tokens[idx], source)
                                    .map_err(|e| format!("condition of flow {}: {e}", flow.id));
                                attempt!(verdict) == Json::Bool(true)
                            }
                        };
                        if holds {
                            hit = Some(*flow);
                            break;
                        }
                    }
                    hit.or_else(|| node.default_flow.as_ref().and_then(|d| model.flow(d)))
                };
                match chosen {
                    Some(flow) => {
                        self.audit(inst, "completed", Some(&node_id), Some(token_id), Json::Null);
                        self.take(inst, idx, &[flow]);
                    }
                    None if flows.is_empty() => {
                        self.audit(inst, "completed", Some(&node_id), Some(token_id), Json::Null);
                        inst.tokens.remove(idx);
                    }
                    None => {
                        let message =
                            "no condition of the outgoing flows is true and there is no default flow".to_string();
                        self.incident(inst, idx, message, Retry::Enter);
                    }
                }
            }

            Kind::ParallelGateway => {
                if node.incoming.len() > 1 {
                    let via = inst.tokens[idx].via.clone().unwrap_or_default();
                    let arrived = inst.joins.entry(node_id.clone()).or_default();
                    arrived.push(via);
                    if !node.incoming.iter().all(|f| arrived.contains(f)) {
                        // Wait for the other branches; this token is merged.
                        inst.tokens.remove(idx);
                        return;
                    }
                    for flow in &node.incoming {
                        if let Some(at) = arrived.iter().position(|a| a == flow) {
                            arrived.remove(at);
                        }
                    }
                    if arrived.is_empty() {
                        inst.joins.remove(&node_id);
                    }
                }
                self.set_state(inst, idx, TokenState::Leaving);
            }

            Kind::TimerCatch(timer) => {
                let due = attempt!(self.due(inst, &inst.tokens[idx], timer));
                self.wait(inst, idx, node, TokenState::Timer { due: due.clone() }, &due);
            }

            Kind::MessageCatch { message, correlation_key } => {
                let correlation = attempt!(text(inst, &inst.tokens[idx], correlation_key, "correlation key"));
                let state = TokenState::Message { name: message.clone(), correlation };
                self.wait(inst, idx, node, state, message);
            }

            Kind::Unsupported(what) => {
                let message = format!("this element is not supported: {what}");
                self.incident(inst, idx, message, Retry::Enter);
            }
        }
    }

    fn enter_multi(&mut self, inst: &mut Instance, idx: usize, node: &Node, multi: &MultiInstance) {
        let items = match evaluate(inst, &inst.tokens[idx], None, &multi.input_collection) {
            Ok(Json::Arr(items)) => items,
            Ok(other) => {
                let message = format!("the multi-instance input collection must be a list, got {}", other.type_name());
                return self.incident(inst, idx, message, Retry::Enter);
            }
            Err(e) => return self.incident(inst, idx, format!("multi-instance input collection: {e}"), Retry::Enter),
        };
        if items.len() > MAX_ITERATIONS {
            let message = format!("the input collection has {} items; the limit is {MAX_ITERATIONS}", items.len());
            return self.incident(inst, idx, message, Retry::Enter);
        }
        if items.is_empty() {
            if let Some(collection) = &multi.output_collection {
                assign(&mut inst.variables, collection, Json::Arr(Vec::new()));
            }
            return self.set_state(inst, idx, TokenState::Leaving);
        }
        let body = inst.tokens[idx].id;
        let first_batch = if multi.sequential { 1 } else { items.len() };
        let state = TokenState::MultiInstance {
            results: vec![Json::Null; items.len()],
            done: 0,
            next: first_batch,
            items: items.clone(),
        };
        self.set_state(inst, idx, state);
        self.audit(
            inst,
            "waiting",
            Some(&node.id),
            Some(body),
            obj! { "on" => "multi_instance", "ref" => items.len() },
        );
        for (index, item) in items.into_iter().take(first_batch).enumerate() {
            self.spawn_iteration(inst, body, node, multi, index, item);
        }
    }

    fn spawn_iteration(
        &mut self,
        inst: &mut Instance,
        body: u64,
        node: &Node,
        multi: &MultiInstance,
        index: usize,
        item: Json,
    ) {
        let id = self.spawn(inst, &node.id, None, TokenState::Ready);
        if let Some(token) = inst.tokens.last_mut().filter(|t| t.id == id) {
            if let Some(name) = &multi.input_element {
                token.locals.insert(name.as_str(), item);
            }
            token.locals.insert("loopCounter", Json::Int(index as i64 + 1));
            token.mi_parent = Some(body);
            token.mi_index = Some(index);
        }
    }

    // ---------------------------------------------------------- finishing

    /// Applies the completion of the activity the token is at: output
    /// mappings (or the default propagation), then marks it as leaving.
    fn finish(&mut self, inst: &mut Instance, idx: usize, payload: Map) {
        let model = self.model;
        let Some(node) = model.node(&inst.tokens[idx].node) else {
            return self.set_state(inst, idx, TokenState::Leaving);
        };
        let iteration = inst.tokens[idx].mi_parent.is_some();

        let mut writes: Vec<(String, Json, bool)> = Vec::new(); // (target, value, target is a path)
        if let Kind::CapabilityTask { result_variable, .. } = &node.kind {
            // A named result variable always receives the result. Without
            // one the result goes to a variable named after the task,
            // unless output mappings say what to keep.
            let target = match (result_variable, node.outputs.is_empty()) {
                (Some(name), _) => Some(name.clone()),
                (None, true) => Some(node.id.clone()),
                (None, false) => None,
            };
            if let Some(target) = target {
                writes.push((target, payload.get("result").cloned().unwrap_or(Json::Null), true));
            }
        }
        if node.outputs.is_empty() {
            match &node.kind {
                Kind::CapabilityTask { .. } | Kind::CallActivity { propagate_child: false, .. } => {}
                _ => writes.extend(payload.iter().map(|(k, v)| (k.to_string(), v.clone(), false))),
            }
        } else {
            for mapping in &node.outputs {
                match evaluate(inst, &inst.tokens[idx], Some(&payload), &mapping.source) {
                    Ok(value) => writes.push((mapping.target.clone(), value, true)),
                    Err(e) => {
                        let message = format!("output mapping to {}: {e}", mapping.target);
                        return self.incident(inst, idx, message, Retry::Complete(payload));
                    }
                }
            }
        }

        let scope = if iteration { &mut inst.tokens[idx].locals } else { &mut inst.variables };
        for (target, value, is_path) in writes {
            if is_path {
                assign(scope, &target, value);
            } else {
                scope.insert(target, value);
            }
        }
        if iteration {
            // The output element of the iteration may refer to `result`.
            if let Some(result) = payload.get("result") {
                inst.tokens[idx].locals.insert("result", result.clone());
            }
            let completion = payload.get("result").cloned().unwrap_or_else(|| Json::Obj(payload.clone()));
            inst.tokens[idx].locals.insert(COMPLETION, completion);
        }
        inst.tokens[idx].boundaries.clear();
        self.set_state(inst, idx, TokenState::Leaving);
    }

    fn leave(&mut self, inst: &mut Instance, idx: usize) {
        let model = self.model;
        if inst.tokens[idx].mi_parent.is_some() {
            return self.leave_iteration(inst, idx);
        }
        let node_id = inst.tokens[idx].node.clone();
        let token_id = inst.tokens[idx].id;
        let Some(node) = model.node(&node_id) else {
            inst.tokens.remove(idx);
            return;
        };
        let conditional = node.kind != Kind::ParallelGateway;
        let mut chosen: Vec<&Flow> = Vec::new();
        for flow in node.outgoing.iter().filter_map(|f| model.flow(f)) {
            if node.default_flow.as_ref() == Some(&flow.id) {
                continue;
            }
            match &flow.condition {
                Some(source) if conditional => match condition(inst, &inst.tokens[idx], source) {
                    Ok(Json::Bool(true)) => chosen.push(flow),
                    Ok(_) => {}
                    Err(e) => {
                        let message = format!("condition of flow {}: {e}", flow.id);
                        return self.incident(inst, idx, message, Retry::Leave);
                    }
                },
                _ => chosen.push(flow),
            }
        }
        if chosen.is_empty() {
            chosen.extend(node.default_flow.as_ref().and_then(|d| model.flow(d)));
        }
        self.audit(inst, "completed", Some(&node_id), Some(token_id), Json::Null);
        self.take(inst, idx, &chosen);
    }

    /// An iteration of a multi-instance activity has finished: record its
    /// output, then start the next iteration or complete the body.
    fn leave_iteration(&mut self, inst: &mut Instance, idx: usize) {
        let model = self.model;
        let node_id = inst.tokens[idx].node.clone();
        let token_id = inst.tokens[idx].id;
        let body = inst.tokens[idx].mi_parent.unwrap_or_default();
        let index = inst.tokens[idx].mi_index.unwrap_or_default();
        let multi = model.node(&node_id).and_then(|n| n.multi.as_ref().map(|m| (n, m)));
        let Some((node, multi)) = multi else {
            inst.tokens.remove(idx);
            return;
        };
        let output = match &multi.output_element {
            Some(source) => match evaluate(inst, &inst.tokens[idx], None, source) {
                Ok(value) => value,
                Err(e) => return self.incident(inst, idx, format!("multi-instance output element: {e}"), Retry::Leave),
            },
            None => inst.tokens[idx].locals.get(COMPLETION).cloned().unwrap_or(Json::Null),
        };
        let detail = obj! { "iteration" => index as i64 + 1 };
        self.audit(inst, "completed", Some(&node_id), Some(token_id), detail);
        inst.tokens.remove(idx);

        let Some(body_idx) = inst.tokens.iter().position(|t| t.id == body) else { return };
        let TokenState::MultiInstance { items, results, done, next } = &mut inst.tokens[body_idx].state else { return };
        if let Some(slot) = results.get_mut(index) {
            *slot = output;
        }
        *done += 1;
        if *done >= items.len() {
            let collected = std::mem::take(results);
            if let Some(collection) = &multi.output_collection {
                assign(&mut inst.variables, collection, Json::Arr(collected));
            }
            self.set_state(inst, body_idx, TokenState::Leaving);
        } else if multi.sequential && *next < items.len() {
            let upcoming = *next;
            *next += 1;
            let item = items[upcoming].clone();
            self.spawn_iteration(inst, body, node, multi, upcoming, item);
        }
    }
}
