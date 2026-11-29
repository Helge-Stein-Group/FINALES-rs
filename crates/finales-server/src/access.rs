//! Who may read or change what.
//!
//! One set of rules for the whole API, described for people in
//! `docs/people-and-labs.md` ("Who may do what"). The terms:
//!
//! * an *administrator* is a user in the group `admin`, a *modeler* one in
//!   the group `modeler`;
//! * a user *acts for* a tenant when the tenant lists them as a member,
//!   when the tenant has no member list (FINALES2 behaviour), or when
//!   they are an administrator. Nobody but an administrator acts for the
//!   built-in tenant of the process engine;
//! * the *requester* of a request acts for the tenant that asked; for a
//!   request of a process that is whoever may steer that process instance;
//! * a *server* of a request acts for the tenant it is reserved for or
//!   awarded to, or, while there is none, for an active tenant that offers
//!   what it asks for.
//!
//! What the engine does by itself is never checked here: internal callers
//! have no user.

use crate::api::{body, text_param};
use crate::app::App;
use crate::entities::*;
use crate::error::ApiError;
use crate::http::Request as HttpRequest;
use crate::store::Db;
use finales_bpmn::engine::{InstanceState, TokenState};
use finales_bpmn::Instance;
use finales_core::crypto::normalize_uuid;
use std::collections::BTreeSet;

/// How far the chain of calling processes is followed.
const MAX_DEPTH: usize = 16;

pub fn is_modeler(user: &User) -> bool {
    user.usergroups.iter().any(|g| g == "modeler")
}

/// Whether `user` acts for `tenant`.
pub fn acts_for(tenant: &Tenant, user: &User) -> bool {
    user.is_admin() || (tenant.kind != "engine" && tenant.may_act(user))
}

fn acts_for_id(db: &Db, tenant_uuid: &str, user: &User) -> bool {
    db.tenants.get(tenant_uuid).is_some_and(|t| acts_for(t, user))
}

/// The registered, active tenant `tenant_uuid`, if `user` acts for it:
/// what a request or a result may be posted as.
pub fn check_posts_as(db: &Db, tenant_uuid: &str, user: &User) -> Result<(), ApiError> {
    let tenant = db
        .tenants
        .get(tenant_uuid)
        .filter(|t| t.is_active)
        .ok_or_else(|| ApiError::bad_request(format!("No active tenant is registered with id: {tenant_uuid}")))?;
    if !acts_for(tenant, user) {
        return Err(ApiError::forbidden(format!(
            "you are not a member of the tenant {} and cannot act for it",
            tenant.name
        )));
    }
    Ok(())
}

/// The tenants of `user` that could serve `request`: active, not the
/// engine's, offering its quantity by one of its methods.
fn offering<'a>(db: &'a Db, user: &User, request: &Request) -> Vec<&'a Tenant> {
    db.tenants
        .iter()
        .filter(|t| t.is_active && t.kind != "engine" && t.may_act(user))
        .filter(|t| !t.methods_for(&request.quantity, &request.methods).is_empty())
        .collect()
}

/// The tenants a request is with: the one that serves it and the one it
/// was awarded to, as far as they are registered.
fn holders<'a>(db: &'a Db, request: &Request) -> Vec<&'a Tenant> {
    let awarded = request.awarded.as_ref().and_then(|a| a.str_at("tenant_uuid"));
    let mut found: Vec<&Tenant> =
        [request.served_by.as_deref(), awarded].into_iter().flatten().filter_map(|uuid| db.tenants.get(uuid)).collect();
    found.dedup_by(|a, b| a.uuid == b.uuid);
    found
}

pub fn is_requester(db: &Db, user: &User, request: &Request) -> bool {
    if user.is_admin() {
        return true;
    }
    match db.tenants.get(&request.tenant_uuid) {
        // Asked by a process: whoever steers that process speaks for it.
        Some(tenant) if tenant.kind == "engine" => request
            .origin
            .as_ref()
            .and_then(|o| db.instances.get(&o.instance))
            .is_some_and(|instance| may_steer_instance(db, user, instance)),
        Some(tenant) => tenant.may_act(user),
        // Stored before tenants had to be registered.
        None => request.posted_by.as_deref() == Some(user.username.as_str()),
    }
}

pub fn is_server(db: &Db, user: &User, request: &Request) -> bool {
    if user.is_admin() {
        return true;
    }
    let holders = holders(db, request);
    if holders.is_empty() {
        !offering(db, user, request).is_empty()
    } else {
        holders.iter().any(|t| acts_for(t, user))
    }
}

/// The tenant to note as serving a request that `user` reserves without
/// naming one: the only one of theirs that offers it. Tenants that list
/// the user as a member count before those that anyone may act for.
pub fn reserving_tenant(db: &Db, user: &User, request: &Request) -> Option<String> {
    let candidates = offering(db, user, request);
    let named: Vec<&&Tenant> = candidates.iter().filter(|t| t.members.contains(&user.username)).collect();
    match (named.as_slice(), candidates.as_slice()) {
        ([only], _) => Some(only.uuid.clone()),
        ([], [only]) => Some(only.uuid.clone()),
        _ => None,
    }
}

/// Whether `user` may set `request` to `status` (`pending`, `reserved` or
/// `retracted`).
pub fn check_request_status(db: &Db, user: &User, request: &Request, status: RequestStatus) -> Result<(), ApiError> {
    let allowed = match status {
        RequestStatus::Retracted => is_requester(db, user, request),
        RequestStatus::Reserved => is_server(db, user, request),
        RequestStatus::Pending => {
            let reserved_by =
                request.status_log.iter().rev().find(|e| e.status == "reserved").and_then(|e| e.by.as_deref());
            reserved_by == Some(user.username.as_str())
                || is_server(db, user, request)
                || is_requester(db, user, request)
        }
        // Set by the server alone; refused elsewhere.
        RequestStatus::Resolved | RequestStatus::Unsolicited => true,
    };
    if allowed {
        return Ok(());
    }
    Err(ApiError::forbidden(match status {
        RequestStatus::Retracted => "only the tenant that asked can retract a request",
        RequestStatus::Reserved => "none of your tenants offers what this request asks for",
        _ => "only the tenant that has a request, or the one that asked, can set it back to pending",
    }))
}

/// Whether `user` may mark `result` as deleted or amended.
pub fn check_result_status(db: &Db, user: &User, result: &ResultRecord) -> Result<(), ApiError> {
    let allowed = match db.tenants.get(&result.tenant_uuid) {
        Some(tenant) => acts_for(tenant, user),
        None => user.is_admin() || result.posted_by.as_deref() == Some(user.username.as_str()),
    };
    if allowed {
        Ok(())
    } else {
        Err(ApiError::forbidden("only the tenant that posted a result can change its status"))
    }
}

/// Whether a result of `tenant_uuid`, posted by `user`, is accepted for
/// `request`. That the user acts for the tenant is checked before.
pub fn check_result_for(db: &Db, user: &User, request: &Request, tenant_uuid: &str) -> Result<(), ApiError> {
    // A result comes from a tenant that offers what was asked for: being
    // a member of some tenant is not enough to answer any open request.
    let offers =
        db.tenants.get(tenant_uuid).is_some_and(|t| !t.methods_for(&request.quantity, &request.methods).is_empty());
    if !offers && !user.is_admin() {
        return Err(ApiError::forbidden(format!(
            "The tenant does not offer {} by any of the methods request {} asks for",
            request.quantity, request.uuid
        )));
    }
    let holders = holders(db, request);
    if let Some(holder) = holders.first() {
        if !holders.iter().any(|t| t.uuid == tenant_uuid) {
            return Err(ApiError::forbidden(format!(
                "Request {} is with {}; only that tenant can post its result",
                request.uuid, holder.name
            )));
        }
        return Ok(());
    }
    let handled = request
        .handler
        .as_ref()
        .and_then(|key| db.instances.get(key))
        .is_some_and(|i| i.state == InstanceState::Active);
    if handled && !user.is_admin() {
        return Err(ApiError::forbidden(format!(
            "Request {} is being served by a process; only that process can post its result",
            request.uuid
        )));
    }
    Ok(())
}

// ------------------------------------------------------ process instances

/// The instance and the processes that called it, the nearest first.
fn chain<'a>(db: &'a Db, instance: &'a Instance) -> Vec<&'a Instance> {
    let mut found = vec![instance];
    let mut current = instance;
    while found.len() < MAX_DEPTH {
        let Some(parent) = current.parent.as_ref().and_then(|p| db.instances.get(&p.instance)) else { break };
        found.push(parent);
        current = parent;
    }
    found
}

/// Who may change an instance: administrators, modelers, whoever started
/// it (or the process that called it), and whoever acts for the tenant
/// whose work it is.
pub fn may_steer_instance(db: &Db, user: &User, instance: &Instance) -> bool {
    if user.is_admin() || is_modeler(user) {
        return true;
    }
    chain(db, instance).into_iter().any(|i| {
        i.started_by.as_deref() == Some(user.username.as_str())
            || i.trigger_request
                .as_ref()
                .and_then(|uuid| db.requests.get(uuid))
                .and_then(|r| r.served_by.as_ref())
                .is_some_and(|tenant| acts_for_id(db, tenant, user))
    })
}

fn has_task(task: &UserTask, user: &User) -> bool {
    match task.state {
        TaskState::Created => task.visible_to(user),
        _ => {
            task.completed_by.as_deref() == Some(user.username.as_str())
                || task.assignee.as_deref() == Some(user.username.as_str())
        }
    }
}

fn may_read_apart_from_tasks(db: &Db, user: &User, instance: &Instance) -> bool {
    may_steer_instance(db, user, instance)
        || chain(db, instance).into_iter().any(|i| {
            i.trigger_request
                .as_ref()
                .and_then(|uuid| db.requests.get(uuid))
                .is_some_and(|request| is_requester(db, user, request))
        })
}

/// Who may look at an instance: whoever may steer it, whoever asked for
/// what it serves, and whoever has or has completed one of its tasks.
pub fn may_read_instance(db: &Db, user: &User, instance: &Instance) -> bool {
    may_read_apart_from_tasks(db, user, instance)
        || db.tasks.iter().any(|t| t.instance == instance.key && has_task(t, user))
}

/// [`may_read_instance`] for many instances at once.
pub fn instance_reader<'a>(db: &'a Db, user: &'a User) -> impl Fn(&Instance) -> bool + 'a {
    let open = user.is_admin() || is_modeler(user);
    let by_task: BTreeSet<&str> = if open {
        BTreeSet::new()
    } else {
        db.tasks.iter().filter(|t| has_task(t, user)).map(|t| t.instance.as_str()).collect()
    };
    move |instance| open || by_task.contains(instance.key.as_str()) || may_read_apart_from_tasks(db, user, instance)
}

fn not_yours() -> ApiError {
    ApiError::forbidden("this process instance is not available to you")
}

/// Refuses unless `user` may read the instance `key`. An instance that
/// does not exist passes, so that the caller reports it as missing.
pub fn check_read_instance(db: &Db, user: &User, key: &str) -> Result<(), ApiError> {
    match db.instances.get(key) {
        Some(instance) if !may_read_instance(db, user, instance) => Err(not_yours()),
        _ => Ok(()),
    }
}

/// Refuses unless `user` may steer the instance `key`; see
/// [`check_read_instance`] for instances that do not exist.
pub fn check_steer_instance(db: &Db, user: &User, key: &str) -> Result<(), ApiError> {
    match db.instances.get(key) {
        Some(instance) if !may_steer_instance(db, user, instance) => Err(not_yours()),
        _ => Ok(()),
    }
}

/// Refuses unless `user` may steer the instance the incident `key` is in.
pub fn check_steer_incident(db: &Db, user: &User, key: &str) -> Result<(), ApiError> {
    match db.incidents.get(key) {
        Some(incident) => check_steer_instance(db, user, &incident.instance),
        None => Ok(()),
    }
}

/// Whether `user` may deliver the message `correlation` to a catch event
/// of `instance`: whoever may steer it, and the tenant that serves a
/// request of that instance when the message is keyed by that request.
pub fn may_message_instance(db: &Db, user: &User, instance: &Instance, correlation: Option<&str>) -> bool {
    may_steer_instance(db, user, instance)
        || correlation.and_then(normalize_uuid).and_then(|uuid| db.requests.get(&uuid)).is_some_and(|request| {
            request.origin.as_ref().is_some_and(|o| o.instance == instance.key)
                && !holders(db, request).is_empty()
                && is_server(db, user, request)
        })
}

/// Refuses a message that waits only at instances `user` may not deliver
/// to and that starts nothing. `starts` says whether a process starts on
/// the message.
pub fn check_message(
    db: &Db,
    user: &User,
    name: &str,
    correlation: Option<&str>,
    starts: bool,
) -> Result<(), ApiError> {
    let mut waiting = db
        .instances
        .iter()
        .filter(|i| i.state == InstanceState::Active)
        .filter(|i| {
            i.tokens.iter().any(|t| {
                matches!(&t.state, TokenState::Message { name: wanted, correlation: key }
                    if wanted == name && (key.is_none() || key.as_deref() == correlation))
            })
        })
        .peekable();
    if starts || waiting.peek().is_none() || waiting.any(|i| may_message_instance(db, user, i, correlation)) {
        Ok(())
    } else {
        Err(ApiError::forbidden("the process instance that waits for this message is not available to you"))
    }
}

// --------------------------------------------- attachments, notes, exports

fn task_visible(task: &UserTask, user: &User) -> bool {
    task.visible_to(user) || task.completed_by.as_deref() == Some(user.username.as_str())
}

/// Whether `user` may see the object `(kind, id)` that notes and files
/// are attached to, which must exist. Nothing is attached to `none` for
/// others to see.
pub fn may_see_target(db: &Db, user: &User, kind: &str, id: &str) -> bool {
    match kind {
        "task" => db.tasks.get(id).is_some_and(|t| task_visible(t, user)),
        "instance" => db.instances.get(id).is_some_and(|i| may_read_instance(db, user, i)),
        // Requests and results are open to every account, as in FINALES2.
        "request" => normalize_uuid(id).is_some_and(|uuid| db.requests.contains(&uuid)),
        // The file fields of forms: the id is a task, or empty.
        "form" => true,
        "note" => db.notes.get(id).is_some_and(|n| may_read_note(db, user, n)),
        _ => false,
    }
}

pub fn may_read_note(db: &Db, user: &User, note: &Note) -> bool {
    user.is_admin() || note.created_by == user.username || may_see_target(db, user, &note.target_kind, &note.target_id)
}

pub fn may_read_attachment(db: &Db, user: &User, attachment: &Attachment) -> bool {
    user.is_admin()
        || attachment.created_by == user.username
        || may_see_target(db, user, &attachment.target_kind, &attachment.target_id)
}

/// Refuses unless `user` may read the attachment `id`. One that does not
/// exist passes, so that the caller reports it as missing.
pub fn check_read_attachment(app: &App, user: &User, id: &str) -> Result<(), ApiError> {
    let db = app.lock();
    match db.attachments.get(id) {
        Some(attachment) if !may_read_attachment(&db, user, attachment) => {
            Err(ApiError::forbidden("this file is not available to you"))
        }
        _ => Ok(()),
    }
}

/// Refuses to attach a note or a file to something that does not exist or
/// that `user` may not see. Anyone may keep notes and files of their own
/// (`none`).
pub fn check_attach(db: &Db, user: &User, kind: &str, id: &str) -> Result<(), ApiError> {
    const KINDS: [&str; 5] = ["task", "instance", "request", "note", "form"];
    // An unknown kind is for the route to refuse, in its own words.
    if !KINDS.contains(&kind) || may_see_target(db, user, kind, id) {
        Ok(())
    } else {
        Err(ApiError::forbidden(format!("there is no such {kind}, or it is not available to you")))
    }
}

/// [`check_attach`] for a target named in the query string.
pub fn check_attach_query(app: &App, req: &HttpRequest, user: &User) -> Result<(), ApiError> {
    let kind = text_param(req, "target_kind").unwrap_or("none");
    check_attach(&app.lock(), user, kind, text_param(req, "target_id").unwrap_or_default())
}

/// [`check_attach`] for a target named in a JSON body.
pub fn check_attach_body(app: &App, req: &HttpRequest, user: &User) -> Result<(), ApiError> {
    let value = body(req)?;
    let kind = value.str_at("target_kind").unwrap_or("none");
    check_attach(&app.lock(), user, kind, value.str_at("target_id").unwrap_or_default())
}

/// Refuses to read the notes and files of something `user` may not see.
/// Those of `none` are filtered by author instead.
pub fn check_journal(db: &Db, user: &User, kind: &str, id: &str) -> Result<(), ApiError> {
    if kind == "none" || user.is_admin() || may_see_target(db, user, kind, id) {
        Ok(())
    } else {
        Err(ApiError::forbidden(format!("there is no such {kind}, or it is not available to you")))
    }
}

/// Refuses to evaluate a form against the variables of a task that
/// `user` may not see.
pub fn check_evaluate(app: &App, req: &HttpRequest, user: &User) -> Result<(), ApiError> {
    let Ok(value) = finales_core::Json::parse_bytes(&req.body) else { return Ok(()) };
    let Some(key) = value.str_at("task") else { return Ok(()) };
    match app.lock().tasks.get(key) {
        Some(task) if !task_visible(task, user) => Err(ApiError::forbidden("this task is not available to you")),
        _ => Ok(()),
    }
}

/// Who may export what: the run of an instance whoever may read it, a
/// request whoever asked or serves it.
pub fn check_export(db: &Db, user: &User, instances: &[String], requests: &[String]) -> Result<(), ApiError> {
    for key in instances {
        check_read_instance(db, user, key)?;
    }
    for uuid in requests {
        if let Some(request) = db.requests.get(uuid) {
            if !is_requester(db, user, request) && !is_server(db, user, request) {
                return Err(ApiError::forbidden(
                    "only the tenant that asked or the one that serves a request can export it",
                ));
            }
        }
    }
    Ok(())
}

// ------------------------------------------------- models, forms, deploying

pub fn check_may_deploy(user: &User) -> Result<(), ApiError> {
    if user.is_admin() || is_modeler(user) {
        Ok(())
    } else {
        Err(ApiError::forbidden("deploying a process needs a user in the group \"modeler\" or \"admin\""))
    }
}

/// Refuses a deployment that would take over a capability a registered
/// tenant offers, unless an administrator deploys it or the tenant has
/// named the process as its workflow.
pub fn check_deploy(db: &Db, user: &User, xml: &str) -> Result<(), ApiError> {
    check_may_deploy(user)?;
    if user.is_admin() {
        return Ok(());
    }
    // What does not parse is refused by the deployment itself.
    let Ok(model) = finales_bpmn::ProcessModel::parse(xml) else { return Ok(()) };
    let Some((_, quantity, method)) = model.capability_start() else { return Ok(()) };
    let offering: Vec<&Tenant> = db
        .tenants
        .iter()
        .filter(|t| t.is_active && t.kind != "engine" && t.provides().contains(&(quantity, method)))
        .collect();
    let named = offering.iter().any(|t| t.workflow_for(quantity, method) == Some(model.id.as_str()));
    match offering.first() {
        Some(tenant) if !named => Err(ApiError::forbidden(format!(
            "{} already offers {quantity}/{method}; an administrator must deploy a process that answers requests for it",
            tenant.name
        ))),
        _ => Ok(()),
    }
}

/// Who may overwrite or delete a stored form: whoever created it,
/// administrators, modelers, and whoever acts for a tenant that answers
/// with it. A form that does not exist yet is anyone's to create.
pub fn check_form_write(db: &Db, user: &User, id: &str) -> Result<(), ApiError> {
    let Some(form) = db.forms.get(id) else { return Ok(()) };
    let allowed = user.is_admin()
        || is_modeler(user)
        || form.created_by.as_deref() == Some(user.username.as_str())
        || db.tenants.iter().any(|t| {
            t.kind != "engine"
                && t.may_act(user)
                && t.forms.as_object().is_some_and(|forms| forms.values().any(|f| f.as_str() == Some(id)))
        });
    if allowed {
        Ok(())
    } else {
        Err(ApiError::forbidden("only whoever created a form, its tenant or a modeler can change it"))
    }
}

/// Who may overwrite or delete a draft: its author, administrators and
/// modelers. Drafts stored before authors were recorded belong to whoever
/// saved them last.
pub fn check_draft_write(db: &Db, user: &User, id: &str) -> Result<(), ApiError> {
    let Some(draft) = db.models.get(id) else { return Ok(()) };
    let author = draft.created_by.as_deref().or(draft.updated_by.as_deref());
    if user.is_admin() || is_modeler(user) || author == Some(user.username.as_str()) {
        Ok(())
    } else {
        Err(ApiError::forbidden("only its author or a modeler can change a draft"))
    }
}
