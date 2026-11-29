//! The HTTP API.
//!
//! Two groups of routes share one server:
//!
//! * The FINALES2 routes, at the same paths and with the same request and
//!   response bodies as the Python server, so that existing tenants keep
//!   working: `/user_management/authenticate`, `/requests/`, `/results/`,
//!   `/pending_requests/`, `/capabilities/`, `/limitations/`, `/tenants/`
//!   and friends. Trailing slashes are optional.
//! * `/api/v1/…` for everything the process layer and the web UI add:
//!   models, deployments, instances, tasks, forms, incidents, messages and
//!   administration.

use crate::access;
use crate::app::App;
use crate::assets;
use crate::auth::SignIn;
use crate::broker::{self, NewRequest, NewResult};
use crate::entities::*;
use crate::error::{body_error, ApiError};
use crate::forms;
use crate::http::{parse_pairs, Request as HttpRequest, Response};
use crate::process::{self, Settings, StartRequest, Work};
use crate::store::Db;
use finales_bpmn::engine::{InstanceState, TokenState};
use finales_bpmn::model::Kind;
use finales_core::crypto::{constant_time_eq, hex_encode, normalize_uuid, sha256, uuid7};
use finales_core::feel::{self, Scope};
use finales_core::{obj, FromJson, Json, Map, Timestamp, ToJson};
use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

pub(crate) type Reply = Result<Response, ApiError>;

pub fn route(app: &App, req: &HttpRequest) -> Response {
    match dispatch(app, req) {
        Ok(response) => response,
        Err(error) => {
            let response = Response::json(error.status, &error.body());
            if error.status == 401 {
                response.header("www-authenticate", "Bearer")
            } else {
                response
            }
        }
    }
}

pub(crate) fn ok(value: Json) -> Reply {
    Ok(Response::json(200, &value))
}

fn dispatch(app: &App, req: &HttpRequest) -> Reply {
    let segments = req.segments();
    let method = if req.method == "HEAD" { "GET" } else { req.method.as_str() };
    match (method, segments.as_slice()) {
        ("GET", []) if req.wants_html() => assets::serve(app, "index.html", req),
        ("GET", ["assets", rest @ ..]) => assets::serve(app, &rest.join("/"), req),
        ("GET", ["docs"]) => assets::serve(app, "docs.html", req),
        ("GET", ["favicon.ico"]) => assets::serve(app, "favicon.svg", req),
        ("GET", ["healthz"]) => ok(obj! { "status" => "ok" }),
        ("POST", ["user_management", "authenticate"]) => authenticate(app, req),
        // The service worker must live at the root to cover the whole site.
        ("GET", ["sw.js"]) => assets::service_worker(app, req),
        _ => {
            if let Some(reply) = crate::extras::public(app, method, &segments) {
                return reply;
            }
            let user = current_user(app, req)?;
            match segments.first().copied() {
                Some("api") => v1(app, req, &user, method, &segments),
                _ => finales(app, req, &user, method, &segments),
            }
        }
    }
}

// ---------------------------------------------------------------- helpers

fn current_user(app: &App, req: &HttpRequest) -> Result<User, ApiError> {
    let token = req.bearer_token().ok_or_else(|| ApiError::unauthorized("Not authenticated"))?;
    let refused = || ApiError::unauthorized("Authentication failed. The token is invalid or has expired.");
    let claims = app.auth.verify_token(token, Timestamp::now()).ok_or_else(refused)?;
    let db = app.lock();
    let mut user =
        db.users.get(&claims.username).filter(|u| u.active).cloned().ok_or_else(|| {
            ApiError::unauthorized("Authentication failed. The account no longer exists or is disabled.")
        })?;
    // Withdrawn since it was issued: by a password change, by signing out
    // everywhere or because the account was disabled in between.
    if claims.generation != user.token_generation || claims.issued_at < user.tokens_valid_from {
        return Err(refused());
    }
    // While someone is a member of a tenant they belong to its group,
    // which is what the tasks of that tenant's workflows are offered to.
    let groups: Vec<String> =
        db.tenants.iter().filter(|t| t.members.contains(&user.username)).map(Tenant::group).collect();
    user.usergroups.retain(|g| !g.starts_with("tenant:"));
    user.usergroups.extend(groups);
    Ok(user)
}

pub(crate) fn admin(user: &User) -> Result<(), ApiError> {
    if user.is_admin() {
        Ok(())
    } else {
        Err(ApiError::forbidden("this needs an administrator (a user in the group \"admin\")"))
    }
}

pub(crate) fn body(req: &HttpRequest) -> Result<Json, ApiError> {
    if req.body.is_empty() {
        return Err(ApiError::invalid(&["body"], "a JSON body is required"));
    }
    Json::parse_bytes(&req.body).map_err(|e| ApiError::invalid(&["body"], e.to_string()))
}

/// The body as an object, or an empty object when there is no body.
pub(crate) fn optional_body(req: &HttpRequest) -> Result<Json, ApiError> {
    if req.body.iter().all(u8::is_ascii_whitespace) {
        return Ok(Json::object());
    }
    let value = body(req)?;
    if value.as_object().is_none() {
        return Err(ApiError::invalid(&["body"], "a JSON object is expected"));
    }
    Ok(value)
}

fn object_at(value: &Json, name: &str) -> Result<Map, ApiError> {
    match value.get(name) {
        None | Some(Json::Null) => Ok(Map::new()),
        Some(Json::Obj(map)) => Ok(map.clone()),
        Some(_) => Err(ApiError::invalid(&["body", name], "a JSON object is expected")),
    }
}

pub(crate) fn flag(req: &HttpRequest, name: &str, default: bool) -> Result<bool, ApiError> {
    match req.query_param(name).map(str::to_ascii_lowercase).as_deref() {
        None | Some("") => Ok(default),
        Some("true" | "1" | "yes" | "on") => Ok(true),
        Some("false" | "0" | "no" | "off") => Ok(false),
        Some(_) => Err(ApiError::invalid(&["query", name], "expected true or false")),
    }
}

pub(crate) fn text_param<'a>(req: &'a HttpRequest, name: &str) -> Option<&'a str> {
    req.query_param(name).filter(|v| !v.is_empty())
}

fn page(req: &HttpRequest) -> (usize, usize) {
    let number = |name: &str, default: usize| req.query_param(name).and_then(|v| v.parse().ok()).unwrap_or(default);
    (number("limit", 100).clamp(1, 1000), number("offset", 0))
}

pub(crate) fn uuid(text: &str) -> Result<String, ApiError> {
    normalize_uuid(text).ok_or_else(|| ApiError::bad_request("badly formed hexadecimal UUID string"))
}

fn paged(total: usize, items: Vec<Json>) -> Json {
    obj! { "total" => total, "items" => Json::Arr(items) }
}

// --------------------------------------------------------- authentication

fn authenticate(app: &App, req: &HttpRequest) -> Reply {
    // FINALES2 takes an OAuth2 password form; JSON is accepted as well.
    let fields: Vec<(String, String)> = if req.is_form() {
        parse_pairs(&String::from_utf8_lossy(&req.body))
    } else {
        let value = body(req)?;
        ["username", "password"].iter().filter_map(|k| Some((k.to_string(), value.str_at(k)?.to_string()))).collect()
    };
    let field = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    let (Some(username), Some(password)) = (field("username"), field("password")) else {
        return Err(ApiError::invalid(&["body"], "username and password are required"));
    };
    // The generation is read together with the hash: a token for a
    // password that is replaced while this runs is withdrawn at birth.
    let stored =
        app.lock().users.get(username).filter(|u| u.active).map(|u| (u.password_hash.clone(), u.token_generation));
    let (hash, generation) = match &stored {
        Some((hash, generation)) => (Some(hash.as_str()), *generation),
        None => (None, 0),
    };
    match app.auth.sign_in(username, password, hash, &client_address(app, req)) {
        SignIn::Ok => ok(obj! {
            "access_token" => app.auth.issue_token(username, generation, Timestamp::now()),
            "token_type" => "bearer",
        }),
        SignIn::Wrong => Err(ApiError::unauthorized("Authentication failed. Wrong username or password.")),
        refused => Ok(sign_in_refused(&refused)),
    }
}

/// The address sign-in failures are counted under: the connecting one, or,
/// behind a proxy the operator vouches for, the one that proxy reports
/// (the last entry of the last `X-Forwarded-For` line: the only part of
/// that header a client cannot write itself).
fn client_address(app: &App, req: &HttpRequest) -> String {
    if app.config.trusted_proxy {
        let forwarded = req.headers.iter().rev().find(|(name, _)| name == "x-forwarded-for");
        if let Some(address) = forwarded.and_then(|(_, value)| value.rsplit(',').next()).map(str::trim) {
            if !address.is_empty() && address.len() <= 64 {
                return address.to_ascii_lowercase();
            }
        }
    }
    req.peer.map(|peer| peer.ip().to_string()).unwrap_or_default()
}

/// The answer to a sign-in that was not looked at.
fn sign_in_refused(outcome: &SignIn) -> Response {
    match outcome {
        SignIn::LockedOut(seconds) => Response::json(
            429,
            &obj! { "detail" => format!("Too many failed attempts. Try again in {seconds} seconds.") },
        )
        .header("retry-after", seconds.to_string()),
        _ => Response::json(503, &obj! { "detail" => "Too many sign-ins at once. Try again in a moment." })
            .header("retry-after", "1"),
    }
}

// ------------------------------------------------------- FINALES2 routes

fn post_result(
    db: &mut Db,
    settings: Settings,
    new: NewResult,
    unsolicited: bool,
    user: &User,
) -> Result<String, ApiError> {
    let request = new.request_uuid.clone();
    let result = broker::create_result(db, new, unsolicited, Some(user), settings.validation, settings.now)?;
    if let Some(request) = normalize_uuid(&request) {
        process::drive(db, settings, VecDeque::from([Work::ResultPosted { request, result: result.clone() }]));
    }
    Ok(result)
}

/// `new_status` and the optional message, from the query string (as
/// FINALES2 expects) or from a JSON or form body.
fn status_change(req: &HttpRequest, id_name: &str) -> Result<(Option<String>, String, Option<String>), ApiError> {
    let mut fields: Vec<(String, String)> = req.query.clone();
    if req.is_form() {
        fields.extend(parse_pairs(&String::from_utf8_lossy(&req.body)));
    } else if let Ok(Json::Obj(map)) = Json::parse_bytes(&req.body) {
        fields.extend(map.iter().filter_map(|(k, v)| Some((k.to_string(), v.as_str()?.to_string()))));
    }
    let field = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).filter(|v| !v.is_empty());
    let status = field("new_status").ok_or_else(|| ApiError::invalid(&["query", "new_status"], "field required"))?;
    Ok((field(id_name), status, field("status_change_message")))
}

fn finales(app: &App, req: &HttpRequest, user: &User, method: &str, segments: &[&str]) -> Reply {
    let settings = app.settings();
    match (method, segments) {
        ("GET", []) => ok(Json::from("Hello! This is finales-rs, speaking the FINALES2 API.")),
        ("GET", ["test"]) => ok(user.public()),

        ("GET", ["requests", id]) => {
            let id = uuid(id)?;
            ok(app.lock().requests.get(&id).map_or(Json::Null, broker::request_info))
        }
        ("GET", ["results", id]) => {
            let id = uuid(id)?;
            ok(app.lock().results.get(&id).map_or(Json::Null, broker::result_info))
        }
        ("POST", ["requests"]) => {
            let new = NewRequest::from_body(&body(req)?, settings.now)?;
            let id = app.transact(|db| {
                let id = broker::create_request(db, new, false, None, Some(user), settings.now)?;
                process::drive(db, settings, VecDeque::from([Work::RouteRequest(id.clone())]));
                Ok(id)
            })?;
            ok(Json::Str(id))
        }
        ("POST", ["results"]) => {
            let new = NewResult::from_body(&body(req)?)?;
            ok(Json::Str(app.transact(|db| post_result(db, settings, new, false, user))?))
        }
        ("POST", ["results", "post_unsolicited_result"]) => {
            let mut new = NewResult::from_body(&body(req)?)?;
            let id = app.transact(|db| {
                let request = NewRequest {
                    quantity: new.quantity.clone(),
                    methods: new.method.clone(),
                    parameters: new.parameters.clone(),
                    tenant_uuid: new.tenant_uuid.clone(),
                    terms: Default::default(),
                };
                new.request_uuid = broker::create_request(db, request, true, None, Some(user), settings.now)?;
                post_result(db, settings, new, true, user)
            })?;
            ok(Json::Str(id))
        }
        ("GET", ["pending_requests"]) => {
            let db = app.lock();
            let (quantity, method) = (text_param(req, "quantity"), text_param(req, "method"));
            // ?tenant_uuid=: only what that tenant offers, in the order
            // its advertised rule gives. FINALES2 does not know it.
            let found = match text_param(req, "tenant_uuid").and_then(normalize_uuid).and_then(|id| db.tenants.get(&id))
            {
                Some(tenant) if !access::acts_for(tenant, user) => {
                    return Err(ApiError::forbidden(format!(
                        "you are not a member of the tenant {} and cannot act for it",
                        tenant.name
                    )))
                }
                Some(tenant) => broker::pending_for(&db, tenant, quantity, method),
                None => broker::pending_requests(&db, quantity, method),
            };
            ok(Json::Arr(found.into_iter().map(broker::request_info).collect()))
        }
        ("GET", ["all_requests"]) => {
            let db = app.lock();
            ok(Json::Arr(broker::all_requests(&db).into_iter().map(broker::request_info).collect()))
        }
        ("GET", ["results_requested", id]) => {
            let id = uuid(id)?;
            let db = app.lock();
            ok(broker::result_by_request(&db, &id).map_or(Json::Null, broker::result_info))
        }
        ("GET", ["results_requested"]) => {
            let db = app.lock();
            let found = broker::all_results(&db, text_param(req, "quantity"), text_param(req, "method"));
            ok(Json::Arr(found.into_iter().map(broker::result_info).collect()))
        }
        ("GET", ["capabilities"]) => {
            let available = flag(req, "currently_available", true)?;
            let db = app.lock();
            let found = broker::capabilities(&db, available, None, None);
            ok(Json::Arr(found.into_iter().map(broker::capability_info).collect()))
        }
        ("GET", ["capabilities", "templates"]) => {
            let available = flag(req, "currently_available", true)?;
            let db = app.lock();
            ok(broker::capability_templates(&db, text_param(req, "quantity"), text_param(req, "method"), available))
        }
        ("GET", ["limitations"]) => {
            let available = flag(req, "currently_available", true)?;
            ok(broker::limitations_report(&app.lock(), available))
        }
        ("POST", ["requests", id, "update_status"]) => {
            let (other_id, status, message) = status_change(req, "request_id")?;
            let id = uuid(other_id.as_deref().unwrap_or(id))?;
            let status = RequestStatus::parse(&status).ok_or_else(|| {
                ApiError::invalid(&["query", "new_status"], "expected one of: pending, reserved, retracted")
            })?;
            let reply = app.transact(|db| {
                let reply = broker::change_request_status(
                    db,
                    &id,
                    status,
                    message.clone(),
                    Some(&user.username),
                    settings.now,
                )?;
                let follow_up = match status {
                    RequestStatus::Retracted => Some(Work::RequestWithdrawn {
                        request: id.clone(),
                        message: message.unwrap_or_else(|| format!("retracted by {}", user.username)),
                    }),
                    RequestStatus::Pending => Some(Work::RouteRequest(id.clone())),
                    _ => None,
                };
                process::drive(db, settings, follow_up.into_iter().collect());
                Ok(reply)
            })?;
            ok(Json::Str(reply))
        }
        ("POST", ["results", id, "update_status"]) => {
            let (other_id, status, message) = status_change(req, "result_id")?;
            let id = uuid(other_id.as_deref().unwrap_or(id))?;
            let status = ResultStatus::parse(&status)
                .ok_or_else(|| ApiError::invalid(&["query", "new_status"], "expected one of: deleted, amended"))?;
            let reply = app.transact(|db| {
                broker::change_result_status(db, &id, status, message, Some(&user.username), settings.now)
            })?;
            ok(Json::Str(reply))
        }
        ("GET", ["tenants"]) => ok(Json::Arr(app.lock().tenants.iter().map(broker::tenant_info).collect())),
        ("GET", ["database_dump", key]) => {
            admin(user)?;
            // Same rules as FINALES2: the endpoint is closed unless a key
            // other than the placeholder is configured.
            let configured = app.config.dump_key.as_deref().filter(|k| *k != "DEFAULT_KEY_PLACEHOLDER");
            let Some(configured) = configured else {
                return Err(ApiError::bad_request(
                    "The key for accessing the endpoint has not been initiated correctly, contact the server team",
                ));
            };
            if !constant_time_eq(configured.as_bytes(), key.as_bytes()) {
                return Err(ApiError::bad_request("The key is not valid, access to the database-dump endpoint denied"));
            }
            let dump = app.lock().dump();
            Ok(Response::bytes(200, "application/json", dump.to_compact().into_bytes())
                .header("content-disposition", "attachment; filename=\"finales-dump.json\"")
                .header("cache-control", "no-store"))
        }
        _ => Err(ApiError::not_found("Not Found")),
    }
}

// ------------------------------------------------------------ /api/v1

pub(crate) fn tenant_names(db: &Db) -> BTreeMap<&str, &str> {
    db.tenants.iter().map(|t| (t.uuid.as_str(), t.name.as_str())).collect()
}

pub(crate) fn request_row(db: &Db, r: &Request, names: &BTreeMap<&str, &str>, results: usize, served: bool) -> Json {
    obj! {
        "uuid" => r.uuid,
        "quantity" => r.quantity,
        "methods" => r.methods,
        "status" => r.status,
        "ctime" => r.ctime,
        "tenant_uuid" => r.tenant_uuid,
        "tenant_name" => names.get(r.tenant_uuid.as_str()).copied(),
        "origin" => r.origin,
        "handler" => r.handler,
        "posted_by" => r.posted_by,
        "results" => results,
        "served" => served,
        "last_change" => r.status_log.last(),
        "priority" => r.priority,
        "qos" => r.qos,
        "budget" => r.budget,
        "needed_by" => r.needed_by,
        "allocation" => r.allocation,
        "award" => r.award,
        "offers_until" => r.offers_until,
        "awarded" => r.awarded,
        "served_by" => r.served_by,
        "served_by_name" => r.served_by.as_ref().and_then(|uuid| names.get(uuid.as_str()).copied()),
        "schedule" => r.schedule,
        "open_offers" => if r.allocation == "offers" {
            Json::from(db.offers.iter().filter(|o| o.request_uuid == r.uuid && o.status == "open").count() as i64)
        } else {
            Json::Null
        },
    }
}

/// Tenants `user` may act for that offer one of `methods` of `quantity`.
fn tenants_to_act_for(db: &Db, user: &User, quantity: &str, methods: &[String]) -> Vec<Json> {
    db.tenants
        .iter()
        .filter(|t| t.is_active && t.kind != "engine" && t.may_act(user))
        .filter_map(|t| {
            let offered: Vec<&str> = t
                .provides()
                .into_iter()
                .filter(|(q, m)| *q == quantity && methods.iter().any(|x| x == m))
                .map(|(_, m)| m)
                .collect();
            (!offered.is_empty()).then(|| {
                obj! { "uuid" => t.uuid, "name" => t.name, "methods" => offered, "member" => t.members.contains(&user.username) }
            })
        })
        .collect()
}

fn capability_row(db: &Db, c: &Capability, with_schemas: bool) -> Json {
    let providers: Vec<Json> = db
        .tenants
        .iter()
        .filter(|t| t.provides().contains(&(c.quantity.as_str(), c.method.as_str())))
        .map(|t| obj! { "uuid" => t.uuid, "name" => t.name, "kind" => t.kind, "is_active" => t.is_active, "prioritisation" => t.prioritisation })
        .collect();
    let available = c.is_active && providers.iter().any(|p| p["is_active"] == Json::Bool(true));
    let mut row = obj! {
        "uuid" => c.uuid,
        "quantity" => c.quantity,
        "method" => c.method,
        "is_active" => c.is_active,
        "available" => available,
        "providers" => Json::Arr(providers),
        "load_time" => c.load_time,
        "summary" => c.json_schema_specifications.str_at("description").map(|d| d.split_whitespace().collect::<Vec<_>>().join(" ")),
    };
    if with_schemas {
        if let Some(map) = row.as_object_mut() {
            map.insert("json_schema_specifications", c.json_schema_specifications.clone());
            map.insert("json_schema_result_output", c.json_schema_result_output.clone());
        }
    }
    row
}

fn tenant_row(t: &Tenant) -> Json {
    obj! {
        "uuid" => t.uuid,
        "name" => t.name,
        "kind" => t.kind,
        "is_active" => t.is_active,
        "contact_person" => t.contact_person,
        "members" => t.members,
        "limitations" => t.limitations,
        "load_time" => t.load_time,
        "instructions" => t.instructions,
        "forms" => t.forms,
        "workflows" => t.workflows,
        "prioritisation" => t.prioritisation,
    }
}

fn task_row(db: &Db, t: &UserTask, detail: bool) -> Json {
    let definition = db.definitions.get(&t.definition);
    // The group of a tenant's members is shown by the tenant's name.
    let tenant =
        t.candidate_groups.iter().find_map(|g| g.strip_prefix("tenant:")).and_then(|uuid| db.tenants.get(uuid));
    let groups: Vec<String> = t
        .candidate_groups
        .iter()
        .map(|g| match g.strip_prefix("tenant:").and_then(|uuid| db.tenants.get(uuid)) {
            Some(tenant) => tenant.name.clone(),
            None => g.clone(),
        })
        .collect();
    let mut row = obj! {
        "key" => t.key,
        "name" => t.name,
        "state" => t.state,
        "assignee" => t.assignee,
        "candidate_groups" => groups,
        "tenant" => tenant.map(|t| obj! { "uuid" => t.uuid, "name" => t.name }),
        "candidate_users" => t.candidate_users,
        "due_date" => t.due_date,
        "created_at" => t.created_at,
        "completed_at" => t.completed_at,
        "completed_by" => t.completed_by,
        "instance" => t.instance,
        "process_id" => t.process_id,
        "process_name" => definition.and_then(|d| d.name.clone()),
        "element" => t.element,
        "form_id" => t.form_id,
        "business_key" => db.instances.get(&t.instance).and_then(|i| i.business_key.clone()),
    };
    if detail {
        if let Some(map) = row.as_object_mut() {
            map.insert("form", t.form.clone().unwrap_or(Json::Null));
            map.insert("variables", Json::Obj(process::task_context(db, t)));
            map.insert("submitted", t.submitted.clone().unwrap_or(Json::Null));
        }
    }
    row
}

fn draft_row(db: &Db, m: &ModelDraft, with_xml: bool) -> Json {
    let changed = m.deployed_hash.as_deref() != Some(hex_encode(&sha256(m.xml.as_bytes())).as_str());
    let mut row = obj! {
        "id" => m.id,
        "process_id" => m.process_id,
        "name" => m.name,
        "updated_at" => m.updated_at,
        "updated_by" => m.updated_by,
        "deployed_version" => m.deployed_version,
        "undeployed_changes" => changed,
        "definition_key" => process::latest_definition(db, &m.process_id).map(|d| d.key.clone()),
    };
    if with_xml {
        if let Some(map) = row.as_object_mut() {
            map.insert("xml", Json::from(m.xml.as_str()));
        }
    }
    row
}

fn definition_row(db: &Db, d: &Definition, with_xml: bool) -> Json {
    let startable = db.parsed.get(&d.key).map(|m| m.manual_start().is_some());
    let has_start_form = db.parsed.get(&d.key).and_then(|m| m.manual_start().map(|n| n.start_form.is_some()));
    let mut row = obj! {
        "key" => d.key,
        "process_id" => d.process_id,
        "version" => d.version,
        "name" => d.name,
        "deployed_at" => d.deployed_at,
        "deployed_by" => d.deployed_by,
        "model_id" => d.model_id,
        "provides" => d.provides,
        "warnings" => d.warnings,
        "startable" => startable,
        "start_form" => has_start_form,
    };
    if with_xml {
        if let Some(map) = row.as_object_mut() {
            map.insert("xml", Json::from(d.xml.as_str()));
        }
    }
    row
}

/// Makes sure the parsed model of every definition is cached, so that the
/// row builders (which only read) can describe them.
fn warm_models(db: &mut Db, keys: Vec<String>) {
    for key in keys {
        let _ = process::model_of(db, &key);
    }
}

const BLANK_MODEL: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL" xmlns:bpmndi="http://www.omg.org/spec/BPMN/20100524/DI" xmlns:dc="http://www.omg.org/spec/DD/20100524/DC" xmlns:di="http://www.omg.org/spec/DD/20100524/DI" xmlns:zeebe="http://camunda.org/schema/zeebe/1.0" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" id="Definitions_1" targetNamespace="http://bpmn.io/schema/bpmn" exporter="finales-rs" exporterVersion="0.1.0">
  <bpmn:process id="{ID}" name="{NAME}" isExecutable="true">
    <bpmn:startEvent id="StartEvent_1" name="Start" />
  </bpmn:process>
  <bpmndi:BPMNDiagram id="BPMNDiagram_1">
    <bpmndi:BPMNPlane id="BPMNPlane_1" bpmnElement="{ID}">
      <bpmndi:BPMNShape id="StartEvent_1_di" bpmnElement="StartEvent_1">
        <dc:Bounds x="180" y="160" width="36" height="36" />
      </bpmndi:BPMNShape>
    </bpmndi:BPMNPlane>
  </bpmndi:BPMNDiagram>
</bpmn:definitions>
"#;

fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        format!("process-{out}").trim_end_matches('-').to_string()
    } else {
        out
    }
}

/// Process id and name of a BPMN document, read leniently so that a draft
/// that does not parse can still be saved.
fn identify(xml: &str) -> Option<(String, Option<String>)> {
    finales_bpmn::ProcessModel::parse(xml).ok().map(|m| (m.id, m.name))
}

/// A copy of what [`process::lint`] looks at besides the model: the
/// capabilities, the tenants that offer them, the forms, and the newest
/// version of every process (without its XML, which lint does not read).
/// Made with the store locked, so that a model from a request can then be
/// parsed and checked without holding anybody up. If lint comes to read
/// another table, copy it here too.
fn lint_view(db: &Db) -> Db {
    let mut view = Db::in_memory();
    for capability in db.capabilities.iter() {
        view.capabilities.put(capability.clone());
    }
    for tenant in db.tenants.iter() {
        view.tenants.put(tenant.clone());
    }
    for form in db.forms.iter() {
        view.forms.put(form.clone());
    }
    for d in process::latest_definitions(db) {
        view.definitions.put(Definition {
            key: d.key.clone(),
            process_id: d.process_id.clone(),
            version: d.version,
            name: d.name.clone(),
            xml: String::new(),
            deployed_at: d.deployed_at.clone(),
            deployed_by: d.deployed_by.clone(),
            model_id: d.model_id.clone(),
            provides: d.provides.clone(),
            warnings: Vec::new(),
        });
    }
    let _ = view.commit();
    view
}

fn v1(app: &App, req: &HttpRequest, user: &User, method: &str, segments: &[&str]) -> Reply {
    if let Some(reply) = crate::extras::route(app, req, user, method, &segments[1..]) {
        return reply;
    }
    let settings = app.settings();
    let now = settings.now.to_rfc3339();
    match (method, &segments[1..]) {
        ("GET", ["v1", "me"]) => {
            let db = app.lock();
            let tenants: Vec<Json> = db
                .tenants
                .iter()
                .filter(|t| t.members.contains(&user.username))
                .map(|t| obj! { "uuid" => t.uuid, "name" => t.name })
                .collect();
            let mut me = user.public();
            if let Some(map) = me.as_object_mut() {
                map.insert("is_admin", Json::Bool(user.is_admin()));
                map.insert("tenants", Json::Arr(tenants));
            }
            ok(me)
        }
        ("POST", ["v1", "me", "password"]) => {
            let value = body(req)?;
            let (Some(current), Some(new)) = (value.str_at("current"), value.str_at("new")) else {
                return Err(ApiError::invalid(&["body"], "current and new are required"));
            };
            crate::app::check_password(&user.username, new, user.is_admin())
                .map_err(|m| ApiError::invalid(&["body", "new"], m))?;
            match app.auth.sign_in(&user.username, current, Some(&user.password_hash), &client_address(app, req)) {
                SignIn::Ok => {}
                SignIn::Wrong => return Err(ApiError::forbidden("the current password is not correct")),
                refused => return Ok(sign_in_refused(&refused)),
            }
            let hash = app.auth.hash_password(new);
            // Every token issued so far stops working, this one included;
            // the answer carries a new one so that this session goes on.
            let generation = app.transact(|db| {
                db.users.update(&user.username, |u| {
                    u.password_hash = hash;
                    u.revoke_tokens(settings.now.secs());
                    u.updated_at = now;
                });
                Ok(db.users.get(&user.username).map_or(0, |u| u.token_generation))
            })?;
            app.auth.forget(&user.username);
            ok(obj! {
                "changed" => true,
                "access_token" => app.auth.issue_token(&user.username, generation, Timestamp::now()),
                "token_type" => "bearer",
            })
        }
        // Sign out everywhere: every token issued to this user so far
        // stops working.
        ("POST", ["v1", "me", "logout"]) => {
            app.transact(|db| {
                db.users.update(&user.username, |u| u.revoke_tokens(settings.now.secs()));
                Ok(())
            })?;
            ok(obj! { "signed_out" => true })
        }
        ("GET", ["v1", "changes"]) => {
            let since = req.query_param("since").and_then(|v| v.parse().ok()).unwrap_or(0);
            let wait = req.query_param("wait").and_then(|v| v.parse().ok()).unwrap_or(25).min(55);
            // ?topics=requests,offers waits for changes to those tables only.
            let wanted: Vec<String> = req
                .query_param("topics")
                .map(|t| t.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect())
                .unwrap_or_default();
            // A waiting request holds a thread and a connection, so each
            // user has a few places to wait in and all users together a
            // number below the connections the server takes. Beyond that
            // the answer is what it would be had the time run out, and the
            // client asks again. It comes after a second at most, not at
            // once, or a client that asks again right away would spin.
            let place = (wait > 0)
                .then(|| {
                    app.long_polls.enter(&user.username, app.config.max_long_polls_per_user, app.config.max_long_polls)
                })
                .flatten();
            let wait = if place.is_some() { wait } else { wait.min(1) };
            let (sequence, topics) = app.changes.wait_for(since, Duration::from_secs(wait), &wanted);
            drop(place);
            ok(obj! { "seq" => sequence, "topics" => topics })
        }
        ("GET", ["v1", "overview"]) => ok(overview(&app.lock(), user)),
        ("GET", ["v1", "admin", "info"]) => {
            admin(user)?;
            let db = app.lock();
            ok(obj! {
                "version" => env!("CARGO_PKG_VERSION"),
                "started" => app.started.to_rfc3339(),
                "data_dir" => db.data_dir().map(|d| d.display().to_string()),
                "result_validation" => app.config.result_validation.as_str(),
                "token_minutes" => app.config.token_minutes,
                "dump_enabled" => app.config.dump_key.as_deref().is_some_and(|k| k != "DEFAULT_KEY_PLACEHOLDER"),
                "counts" => obj! {
                    "users" => db.users.len(), "tenants" => db.tenants.len(), "capabilities" => db.capabilities.len(),
                    "requests" => db.requests.len(), "results" => db.results.len(), "forms" => db.forms.len(),
                    "definitions" => db.definitions.len(), "instances" => db.instances.len(), "tasks" => db.tasks.len(),
                },
            })
        }

        // ---- users
        ("GET", ["v1", "users"]) => {
            admin(user)?;
            ok(Json::Arr(app.lock().users.iter().map(User::public).collect()))
        }
        ("POST", ["v1", "users"]) => {
            admin(user)?;
            let value = body(req)?;
            let groups = match value.get("usergroups") {
                None | Some(Json::Null) => Vec::new(),
                Some(g) => Vec::<String>::from_json(g).map_err(|e| body_error(e.at("usergroups")))?,
            };
            let created = app.create_user(
                value.str_at("username").unwrap_or_default(),
                value.str_at("password").unwrap_or_default(),
                groups,
            )?;
            ok(created.public())
        }
        ("PATCH", ["v1", "users", name]) => {
            admin(user)?;
            let value = body(req)?;
            let groups = value
                .get("usergroups")
                .map(Vec::<String>::from_json)
                .transpose()
                .map_err(|e| body_error(e.at("usergroups")))?;
            let active = value.get("active").and_then(Json::as_bool);
            let password = match value.str_at("password") {
                Some(p) => {
                    // Judged by what the account will be after this change.
                    let is_admin = match &groups {
                        Some(groups) => groups.iter().any(|g| g == "admin"),
                        None => app.lock().users.get(name).is_some_and(User::is_admin),
                    };
                    crate::app::check_password(name, p, is_admin)
                        .map_err(|m| ApiError::invalid(&["body", "password"], m))?;
                    Some(app.auth.hash_password(p))
                }
                None => None,
            };
            let updated = app.transact(|db| {
                if *name == user.username
                    && (active == Some(false) || groups.as_ref().is_some_and(|g| !g.iter().any(|x| x == "admin")))
                {
                    return Err(ApiError::bad_request(
                        "you cannot disable your own account or remove yourself from the administrators",
                    ));
                }
                let found = db.users.update(name, |u| {
                    if let Some(groups) = groups {
                        u.usergroups = groups;
                    }
                    if let Some(active) = active {
                        u.active = active;
                    }
                    // A new password or a disabled account withdraws the
                    // tokens issued so far; enabling it again does not
                    // bring them back.
                    if password.is_some() || active == Some(false) {
                        u.revoke_tokens(settings.now.secs());
                    }
                    if let Some(hash) = password {
                        u.password_hash = hash;
                    }
                    u.updated_at = now;
                });
                if !found {
                    return Err(ApiError::not_found(format!("there is no user {name}")));
                }
                Ok(db.users.get(name).map(User::public))
            })?;
            app.auth.forget(name);
            ok(updated.to_json())
        }
        // Clears the sign-in failures counted against an account.
        ("POST", ["v1", "users", name, "unlock"]) => {
            admin(user)?;
            if !app.lock().users.contains(name) {
                return Err(ApiError::not_found(format!("there is no user {name}")));
            }
            app.auth.unlock(name);
            ok(obj! { "unlocked" => true })
        }

        // ---- capabilities and tenants
        ("GET", ["v1", "capabilities"]) => {
            let db = app.lock();
            let mut rows: Vec<&Capability> = db.capabilities.iter().collect();
            rows.sort_by(|a, b| (&a.quantity, &a.method, &b.is_active).cmp(&(&b.quantity, &b.method, &a.is_active)));
            ok(Json::Arr(rows.into_iter().map(|c| capability_row(&db, c, false)).collect()))
        }
        ("GET", ["v1", "capabilities", quantity, method_name]) => {
            let db = app.lock();
            let capability = broker::find_capability(&db, quantity, method_name)
                .or_else(|| db.capabilities.iter().find(|c| c.quantity == *quantity && c.method == *method_name))
                .ok_or_else(|| ApiError::not_found(format!("there is no capability {quantity}/{method_name}")))?;
            let mut row = capability_row(&db, capability, true);
            let limitations: Vec<Json> = db
                .tenants
                .iter()
                .flat_map(|t| {
                    t.limitations.as_array().into_iter().flatten().filter(|&entry| entry.str_at("quantity") == Some(*quantity) && entry.str_at("method") == Some(*method_name)).map(|entry| obj! { "tenant" => t.name, "tenant_uuid" => t.uuid, "is_active" => t.is_active, "limitations" => entry["limitations"] })
                })
                .collect();
            let none = Map::new();
            if let Some(map) = row.as_object_mut() {
                map.insert("limitations", Json::Arr(limitations));
                map.insert(
                    "input_template",
                    Json::Obj(crate::templates::template(&capability.json_schema_specifications, &none)),
                );
                map.insert(
                    "output_template",
                    Json::Obj(crate::templates::template(&capability.json_schema_result_output, &none)),
                );
                map.insert("act_for", Json::Arr(tenants_to_act_for(&db, user, quantity, &[method_name.to_string()])));
            }
            ok(row)
        }
        ("POST", ["v1", "capabilities"]) => {
            admin(user)?;
            let spec = body(req)?;
            let created = app.transact(|db| broker::add_capability(db, &spec, settings.now))?;
            ok(capability_row(&app.lock(), &created, false))
        }
        ("POST", ["v1", "capabilities", quantity, method_name, "deactivate"]) => {
            admin(user)?;
            let changed = app.transact(|db| broker::deactivate_capability(db, Some(quantity), method_name))?;
            ok(capability_row(&app.lock(), &changed, false))
        }
        ("GET", ["v1", "tenants"]) => {
            let db = app.lock();
            let mut rows: Vec<&Tenant> = db.tenants.iter().collect();
            rows.sort_by_key(|a| a.name.to_lowercase());
            ok(Json::Arr(rows.into_iter().map(tenant_row).collect()))
        }
        ("POST", ["v1", "tenants"]) => {
            admin(user)?;
            let spec = body(req)?;
            ok(tenant_row(&app.transact(|db| {
                let tenant = broker::add_tenant(db, &spec, settings.now)?;
                process::refresh_engine_tenant(db, settings.now);
                // What it offers may be waiting already, or under way.
                process::adopt_workflows(db, settings, &tenant.uuid);
                process::route_pending(db, settings);
                Ok(tenant)
            })?))
        }
        ("PATCH", ["v1", "tenants", id]) => {
            admin(user)?;
            let id = uuid(id)?;
            let value = body(req)?;
            let members = value
                .get("members")
                .map(Vec::<String>::from_json)
                .transpose()
                .map_err(|e| body_error(e.at("members")))?;
            let updated = app.transact(|db| {
                let tenant =
                    db.tenants.get(&id).cloned().ok_or_else(|| ApiError::not_found("there is no such tenant"))?;
                if let Some(active) = value.get("is_active").and_then(Json::as_bool) {
                    if active != tenant.is_active {
                        broker::alter_tenant_state(db, &id, active)?;
                    }
                }
                if let Some(members) = members {
                    if let Some(unknown) = members.iter().find(|m| !db.users.contains(m)) {
                        return Err(ApiError::bad_request(format!("there is no user named {unknown}")));
                    }
                    db.tenants.update(&id, |t| t.members = members);
                }
                if let Some(rule) = broker::tenant_prioritisation(&value)? {
                    db.tenants.update(&id, |t| t.prioritisation = rule.to_string());
                }
                if let Some(contact) = value.str_at("contact_person") {
                    db.tenants.update(&id, |t| t.contact_person = contact.to_string());
                }
                if tenant.kind != "engine" {
                    if let Some(kind @ ("human" | "external")) = value.str_at("kind") {
                        db.tenants.update(&id, |t| t.kind = kind.to_string());
                    }
                    if let Some(instructions @ Json::Obj(_)) = value.get("instructions") {
                        db.tenants.update(&id, |t| t.instructions = instructions.clone());
                    }
                    if value.get("forms").is_some() {
                        let forms = broker::tenant_forms(db, value.get("forms"))?;
                        db.tenants.update(&id, |t| t.forms = forms);
                    }
                    if value.get("workflows").is_some() {
                        let workflows = broker::tenant_workflows(db, value.get("workflows"))?;
                        db.tenants.update(&id, |t| t.workflows = workflows);
                    }
                }
                if let Some(entries) = value.get("limitations").and_then(Json::as_array) {
                    for entry in entries {
                        broker::validate_limitations(db, entry)?;
                    }
                    db.tenants.update(&id, |t| t.limitations = Json::Arr(entries.clone()));
                }
                // Which processes are the engine's own may have changed,
                // and with them who takes what is waiting.
                process::refresh_engine_tenant(db, settings.now);
                process::adopt_workflows(db, settings, &id);
                process::route_pending(db, settings);
                Ok(db.tenants.get(&id).map(tenant_row))
            })?;
            ok(updated.to_json())
        }

        // ---- requests (reading; posting uses the FINALES2 routes)
        ("GET", ["v1", "requests"]) => {
            let db = app.lock();
            let names = tenant_names(&db);
            let offered = broker::offered(&db);
            let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
            for result in db.results.iter() {
                *counts.entry(result.request_uuid.as_str()).or_default() += 1;
            }
            let status = text_param(req, "status");
            let (quantity, method_name) = (text_param(req, "quantity"), text_param(req, "method"));
            let instance = text_param(req, "instance");
            let matching: Vec<&Request> = db
                .requests
                .iter()
                .rev()
                .filter(|r| status.is_none_or(|s| r.status.as_str() == s))
                .filter(|r| quantity.is_none_or(|q| r.quantity == q))
                .filter(|r| method_name.is_none_or(|m| r.methods.iter().any(|x| x == m)))
                .filter(|r| {
                    instance.is_none_or(|i| {
                        r.origin.as_ref().is_some_and(|o| o.instance == i) || r.handler.as_deref() == Some(i)
                    })
                })
                .collect();
            let (limit, offset) = page(req);
            let mut by_status = Map::new();
            for s in RequestStatus::ALL {
                by_status.insert(s.as_str(), db.requests.iter().filter(|r| r.status == *s).count().to_json());
            }
            let items = matching
                .iter()
                .skip(offset)
                .take(limit)
                .map(|r| {
                    let served = r.methods.iter().any(|m| offered.contains(&(r.quantity.clone(), m.clone())));
                    request_row(&db, r, &names, counts.get(r.uuid.as_str()).copied().unwrap_or(0), served)
                })
                .collect();
            let mut out = paged(matching.len(), items);
            if let Some(map) = out.as_object_mut() {
                map.insert("by_status", Json::Obj(by_status));
            }
            ok(out)
        }
        ("GET", ["v1", "requests", id]) => {
            let id = uuid(id)?;
            let db = app.lock();
            let request = db.requests.get(&id).ok_or_else(|| ApiError::not_found("there is no such request"))?;
            let names = tenant_names(&db);
            let offered = broker::offered(&db);
            let results: Vec<Json> = broker::results_of(&db, &id)
                .into_iter()
                .map(|r| {
                    let mut row = r.to_json();
                    if let Some(map) = row.as_object_mut() {
                        map.insert("tenant_name", names.get(r.tenant_uuid.as_str()).copied().to_json());
                    }
                    row
                })
                .collect();
            let served = request.methods.iter().any(|m| offered.contains(&(request.quantity.clone(), m.clone())));
            let mut row = request_row(&db, request, &names, results.len(), served);
            if let Some(map) = row.as_object_mut() {
                map.insert("parameters", request.parameters.clone());
                map.insert("status_log", request.status_log.to_json());
                map.insert("result_records", Json::Arr(results));
                map.insert("act_for", Json::Arr(tenants_to_act_for(&db, user, &request.quantity, &request.methods)));
                let may_award = crate::market::may_award(&db, request, user);
                let offers: Vec<Json> = crate::market::visible_offers(&db, request, Some(user))
                    .into_iter()
                    .map(|o| crate::market::offer_json(&db, request, o))
                    .collect();
                map.insert("offers", Json::Arr(offers));
                map.insert("may_award", Json::Bool(may_award));
            }
            ok(row)
        }

        // ---- forms
        ("GET", ["v1", "forms"]) => {
            let db = app.lock();
            ok(Json::Arr(
                db.forms
                    .iter()
                    .map(|f| {
                        obj! {
                            "id" => f.id, "name" => f.name, "version" => f.version, "updated_at" => f.updated_at,
                            "updated_by" => f.updated_by,
                            "fields" => f.schema["components"].as_array().map_or(0, Vec::len),
                        }
                    })
                    .collect(),
            ))
        }
        ("GET", ["v1", "forms", id]) => {
            let mut db = app.lock();
            let keys = process::latest_definitions(&db).into_iter().map(|d| d.key.clone()).collect();
            warm_models(&mut db, keys);
            let form = db.forms.get(id).ok_or_else(|| ApiError::not_found(format!("there is no form {id}")))?;
            let linked = finales_bpmn::model::FormRef::Linked(id.to_string());
            let used_by: Vec<Json> = process::latest_definitions(&db)
                .into_iter()
                .filter(|d| {
                    db.parsed.get(&d.key).is_some_and(|m| {
                        m.nodes.iter().any(|n| {
                            n.start_form.as_ref() == Some(&linked)
                                || matches!(&n.kind, Kind::UserTask { form: Some(f), .. } if *f == linked)
                        })
                    })
                })
                .map(|d| obj! { "process_id" => d.process_id, "name" => d.name, "version" => d.version })
                .collect();
            let mut out = form.to_json();
            if let Some(map) = out.as_object_mut() {
                map.insert("used_by", Json::Arr(used_by));
            }
            ok(out)
        }
        ("PUT", ["v1", "forms", id]) => {
            let valid_id = !id.is_empty()
                && id.len() <= 80
                && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
            if !valid_id {
                return Err(ApiError::invalid(&["path", "id"], "use letters, digits, dots, dashes and underscores"));
            }
            let value = body(req)?;
            let schema = value
                .get("schema")
                .cloned()
                .ok_or_else(|| ApiError::invalid(&["body", "schema"], "the form document is required"))?;
            forms::check_form(&schema).map_err(|e| ApiError::invalid(&["body", "schema"], e))?;
            let saved = app.transact(|db| {
                access::check_form_write(db, user, id)?;
                let created_by = match db.forms.get(id) {
                    Some(existing) => existing.created_by.clone(),
                    None => Some(user.username.clone()),
                };
                let version = db.forms.get(id).map_or(1, |f| f.version + 1);
                let form = Form {
                    id: id.to_string(),
                    name: value.str_at("name").map(str::trim).filter(|n| !n.is_empty()).unwrap_or(id).to_string(),
                    schema,
                    version,
                    updated_at: now,
                    updated_by: Some(user.username.clone()),
                    created_by,
                };
                db.forms.put(form.clone());
                Ok(form)
            })?;
            ok(saved.to_json())
        }
        ("DELETE", ["v1", "forms", id]) => {
            app.transact(|db| {
                access::check_form_write(db, user, id)?;
                db.forms.remove(id).map(|_| ()).ok_or_else(|| ApiError::not_found(format!("there is no form {id}")))
            })?;
            ok(obj! { "deleted" => *id })
        }
        ("POST", ["v1", "forms", "evaluate"]) => {
            access::check_evaluate(app, req, user)?;
            let value = body(req)?;
            // The store is locked only to copy the form and what it is
            // shown with. Evaluating it (conditions, patterns, schemas, all
            // of which may come from the request) happens after, so that
            // however long it takes, nobody else waits for it.
            let (form, mut context) = match (value.get("form"), value.str_at("form_id"), value.str_at("task")) {
                (Some(form @ Json::Obj(_)), _, _) => (form.clone(), Map::new()),
                (_, Some(id), _) => (
                    app.lock()
                        .forms
                        .get(id)
                        .map(|f| f.schema.clone())
                        .ok_or_else(|| ApiError::not_found(format!("there is no form {id}")))?,
                    Map::new(),
                ),
                (_, _, Some(key)) => {
                    let db = app.lock();
                    let task = db.tasks.get(key).ok_or_else(|| ApiError::not_found("there is no such task"))?;
                    (task.form.clone().unwrap_or_else(Json::object), process::task_context(&db, task))
                }
                _ => return Err(ApiError::invalid(&["body"], "give a form, a form_id or a task")),
            };
            context.merge(&object_at(&value, "context")?);
            let evaluation = forms::evaluate(&form, &object_at(&value, "data")?, &context);
            let violations: Vec<Json> =
                evaluation.violations.iter().map(|v| obj! { "path" => v.path, "message" => v.message }).collect();
            ok(
                obj! { "hidden" => evaluation.hidden, "violations" => Json::Arr(violations), "schema" => evaluation.schema, "data" => Json::Obj(evaluation.data) },
            )
        }

        // ---- models (drafts)
        ("GET", ["v1", "models"]) => {
            let db = app.lock();
            let mut rows: Vec<&ModelDraft> = db.models.iter().collect();
            rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            ok(Json::Arr(rows.into_iter().map(|m| draft_row(&db, m, false)).collect()))
        }
        ("POST", ["v1", "models"]) => {
            let value = optional_body(req)?;
            let name =
                value.str_at("name").map(str::trim).filter(|n| !n.is_empty()).unwrap_or("New process").to_string();
            // A document from the request is parsed before the store is locked.
            let given = match value.str_at("xml") {
                Some(xml) => Some((
                    xml,
                    identify(xml)
                        .ok_or_else(|| ApiError::invalid(&["body", "xml"], "this is not a readable BPMN 2.0 file"))?,
                )),
                None => None,
            };
            let created = app.transact(|db| {
                let (xml, process_id, name) = match given {
                    Some((xml, (id, model_name))) => (xml.to_string(), id, model_name.unwrap_or(name)),
                    None => {
                        let mut id = slug(&name);
                        if db.models.iter().any(|m| m.process_id == id) || process::latest_definition(db, &id).is_some()
                        {
                            id = format!("{id}-{}", &uuid7(settings.now)[30..]);
                        }
                        let xml = BLANK_MODEL.replace("{ID}", &id).replace("{NAME}", &finales_core::xml::escape(&name));
                        (xml, id, name)
                    }
                };
                let draft = ModelDraft {
                    id: uuid7(settings.now),
                    process_id,
                    name,
                    xml,
                    updated_at: now,
                    updated_by: Some(user.username.clone()),
                    deployed_version: None,
                    deployed_hash: None,
                    created_by: Some(user.username.clone()),
                };
                db.models.put(draft.clone());
                Ok(draft)
            })?;
            ok(draft_row(&app.lock(), &created, true))
        }
        ("POST", ["v1", "models", "lint"]) => {
            let value = body(req)?;
            let xml = value
                .str_at("xml")
                .ok_or_else(|| ApiError::invalid(&["body", "xml"], "the BPMN document is required"))?;
            // Parsed and checked against a copy of what lint looks up, not
            // with the store locked: the document comes from the request.
            let view = lint_view(&app.lock());
            match process::lint(&view, xml) {
                Ok((model, problems)) => ok(obj! {
                    "process_id" => model.id,
                    "name" => model.name,
                    "problems" => Json::Arr(problems.iter().map(process::problem_json).collect()),
                }),
                Err(message) => ok(obj! {
                    "problems" => vec![obj! { "severity" => "error", "element" => Json::Null, "message" => message }],
                }),
            }
        }
        ("GET", ["v1", "models", id]) => {
            let db = app.lock();
            let draft = db.models.get(id).ok_or_else(|| ApiError::not_found("there is no such model"))?;
            ok(draft_row(&db, draft, true))
        }
        ("PUT", ["v1", "models", id]) => {
            let value = body(req)?;
            let xml = value
                .str_at("xml")
                .ok_or_else(|| ApiError::invalid(&["body", "xml"], "the BPMN document is required"))?;
            let identity = identify(xml);
            let saved = app.transact(|db| {
                access::check_draft_write(db, user, id)?;
                let found = db.models.update(id, |m| {
                    m.xml = xml.to_string();
                    if let Some((process_id, name)) = identity {
                        m.process_id = process_id;
                        if let Some(name) = name {
                            m.name = name;
                        }
                    }
                    m.updated_at = now;
                    m.updated_by = Some(user.username.clone());
                });
                if !found {
                    return Err(ApiError::not_found("there is no such model"));
                }
                Ok(db.models.get(id).cloned())
            })?;
            ok(saved.map_or(Json::Null, |m| draft_row(&app.lock(), &m, false)))
        }
        ("DELETE", ["v1", "models", id]) => {
            app.transact(|db| {
                access::check_draft_write(db, user, id)?;
                db.models.remove(id).map(|_| ()).ok_or_else(|| ApiError::not_found("there is no such model"))
            })?;
            ok(obj! { "deleted" => *id })
        }
        ("POST", ["v1", "models", id, "deploy"]) => {
            let outcome = app.transact(|db| {
                let draft = db.models.get(id).cloned().ok_or_else(|| ApiError::not_found("there is no such model"))?;
                access::check_deploy(db, user, &draft.xml)?;
                Ok(process::deploy(db, settings, &draft.xml, Some(&draft.id), Some(&user.username)))
            })?;
            deployment_reply(app, outcome)
        }

        // ---- deployed processes
        ("GET", ["v1", "processes"]) => {
            let mut db = app.lock();
            let keys = process::latest_definitions(&db).into_iter().map(|d| d.key.clone()).collect();
            warm_models(&mut db, keys);
            ok(processes(&db))
        }
        ("POST", ["v1", "definitions"]) => {
            // Direct deployment of a BPMN file, for scripts and the CLI.
            access::check_may_deploy(user)?;
            let xml = if req.header("content-type").is_some_and(|t| t.contains("xml")) {
                String::from_utf8(req.body.clone())
                    .map_err(|_| ApiError::invalid(&["body"], "the document is not valid UTF-8"))?
            } else {
                body(req)?
                    .str_at("xml")
                    .map(str::to_string)
                    .ok_or_else(|| ApiError::invalid(&["body", "xml"], "the BPMN document is required"))?
            };
            // Parsed before the store is locked. (The deployment itself
            // parses once more inside the transaction.)
            let identity = identify(&xml);
            let outcome = app.transact(|db| {
                access::check_deploy(db, user, &xml)?;
                let draft_id = identity.map(|(process_id, name)| {
                    // Keep a draft alongside, so the process can be opened
                    // in the modeler.
                    let existing = db.models.iter().find(|m| m.process_id == process_id).map(|m| m.id.clone());
                    match existing {
                        Some(id) => {
                            db.models.update(&id, |m| {
                                m.xml = xml.clone();
                                m.updated_at = now.clone();
                                m.updated_by = Some(user.username.clone());
                            });
                            id
                        }
                        None => {
                            let draft = ModelDraft {
                                id: uuid7(settings.now),
                                name: name.unwrap_or_else(|| process_id.clone()),
                                process_id,
                                xml: xml.clone(),
                                updated_at: now.clone(),
                                updated_by: Some(user.username.clone()),
                                deployed_version: None,
                                deployed_hash: None,
                                created_by: Some(user.username.clone()),
                            };
                            let id = draft.id.clone();
                            db.models.put(draft);
                            id
                        }
                    }
                });
                let outcome = process::deploy(db, settings, &xml, draft_id.as_deref(), Some(&user.username));
                if outcome.is_err() {
                    // Do not leave a draft behind for a failed deployment.
                    db.rollback();
                }
                Ok(outcome)
            })?;
            deployment_reply(app, outcome)
        }
        ("GET", ["v1", "definitions", key]) => {
            let mut db = app.lock();
            warm_models(&mut db, vec![key.to_string()]);
            let definition =
                db.definitions.get(key).ok_or_else(|| ApiError::not_found("there is no such process definition"))?;
            let mut versions: Vec<&Definition> =
                db.definitions.iter().filter(|d| d.process_id == definition.process_id).collect();
            versions.sort_by_key(|d| std::cmp::Reverse(d.version));
            let start_form =
                db.parsed.get(*key).and_then(|m| m.manual_start().and_then(|n| n.start_form.clone())).and_then(
                    |reference| match &reference {
                        finales_bpmn::model::FormRef::Linked(id) => db.forms.get(id).map(|f| f.schema.clone()),
                        finales_bpmn::model::FormRef::Embedded(text) => Json::parse(text).ok(),
                        finales_bpmn::model::FormRef::Key(_) => None,
                    },
                );
            let mut row = definition_row(&db, definition, true);
            if let Some(map) = row.as_object_mut() {
                map.insert(
                    "versions",
                    Json::Arr(versions.iter().map(|d| obj! { "key" => d.key, "version" => d.version, "deployed_at" => d.deployed_at, "deployed_by" => d.deployed_by }).collect()),
                );
                map.insert("start_form_schema", start_form.unwrap_or(Json::Null));
            }
            ok(row)
        }

        // ---- instances
        ("POST", ["v1", "instances"]) => {
            let value = body(req)?;
            let start = StartRequest {
                process_id: value.str_at("process_id"),
                definition_key: value.str_at("definition_key"),
                variables: object_at(&value, "variables")?,
                business_key: value.str_at("business_key").map(str::to_string),
            };
            let key = app.transact(|db| process::start_instance(db, settings, start, user))?;
            let db = app.lock();
            ok(db.instances.get(&key).map_or(Json::Null, |i| process::instance_summary(&db, i)))
        }
        ("GET", ["v1", "instances"]) => {
            let mut db = app.lock();
            let keys = process::latest_definitions(&db).into_iter().map(|d| d.key.clone()).collect();
            warm_models(&mut db, keys);
            let state = text_param(req, "state");
            let process_id = text_param(req, "process_id");
            let definition_key = text_param(req, "definition_key");
            let readable = access::instance_reader(&db, user);
            let matching: Vec<&finales_bpmn::Instance> = db
                .instances
                .iter()
                .rev()
                .filter(|i| readable(i))
                .filter(|i| process_id.is_none_or(|p| i.process_id == p))
                .filter(|i| definition_key.is_none_or(|d| i.definition_key == d))
                .filter(|i| match state {
                    Some("incident") => i.state == InstanceState::Active && i.incidents().next().is_some(),
                    Some(other) => i.state.as_str() == other,
                    None => true,
                })
                .collect();
            let (limit, offset) = page(req);
            let items = matching.iter().skip(offset).take(limit).map(|i| process::instance_summary(&db, i)).collect();
            ok(paged(matching.len(), items))
        }
        ("GET", ["v1", "instances", key]) => {
            let mut db = app.lock();
            let definition_key = db
                .instances
                .get(key)
                .map(|i| i.definition_key.clone())
                .ok_or_else(|| ApiError::not_found("there is no such process instance"))?;
            access::check_read_instance(&db, user, key)?;
            warm_models(&mut db, vec![definition_key]);
            ok(instance_detail(&db, key, user))
        }
        ("POST", ["v1", "instances", key, "cancel"]) => {
            let value = optional_body(req)?;
            let reason = value.str_at("reason").map(str::trim).filter(|r| !r.is_empty()).map_or_else(
                || format!("cancelled by {}", user.username),
                |r| format!("cancelled by {}: {r}", user.username),
            );
            app.transact(|db| {
                access::check_steer_instance(db, user, key)?;
                process::drive_first(db, settings, Work::CancelInstance { instance: key.to_string(), reason })
            })?;
            ok(obj! { "canceled" => *key })
        }
        ("PATCH", ["v1", "instances", key, "variables"]) => {
            let value = body(req)?;
            let changes = object_at(&value, "variables")?;
            app.transact(|db| process::set_variables(db, settings, key, &changes, user))?;
            ok(obj! { "updated" => changes.keys().collect::<Vec<_>>() })
        }

        // ---- incidents
        ("GET", ["v1", "incidents"]) => {
            let open_only = flag(req, "open", true)?;
            let db = app.lock();
            let readable = access::instance_reader(&db, user);
            let rows: Vec<Json> = db
                .incidents
                .iter()
                .rev()
                .filter(|i| !open_only || i.resolved_at.is_none())
                .filter(|i| db.instances.get(&i.instance).is_some_and(&readable))
                .take(page(req).0)
                .map(|i| {
                    let mut row = i.to_json();
                    if let Some(map) = row.as_object_mut() {
                        map.insert(
                            "process_name",
                            db.definitions.get(&i.definition).and_then(|d| d.name.clone()).to_json(),
                        );
                    }
                    row
                })
                .collect();
            ok(Json::Arr(rows))
        }
        ("POST", ["v1", "incidents", key, "retry"]) => {
            app.transact(|db| {
                let incident =
                    db.incidents.get(key).cloned().ok_or_else(|| ApiError::not_found("there is no such incident"))?;
                access::check_steer_incident(db, user, key)?;
                if incident.resolved_at.is_some() {
                    return Err(ApiError::conflict("this incident is already resolved"));
                }
                process::drive_first(db, settings, Work::Retry { instance: incident.instance, token: incident.token })
            })?;
            ok(obj! { "retried" => *key })
        }

        // ---- tasks
        ("GET", ["v1", "tasks"]) => {
            let view = req.query_param("view").unwrap_or("mine");
            let db = app.lock();
            let matching: Vec<&UserTask> = db
                .tasks
                .iter()
                .rev()
                .filter(|t| match view {
                    "mine" => t.state == TaskState::Created && t.assignee.as_deref() == Some(user.username.as_str()),
                    "available" => t.state == TaskState::Created && t.assignee.is_none() && t.visible_to(user),
                    "open" => t.state == TaskState::Created && t.visible_to(user),
                    "done" => {
                        t.state == TaskState::Completed
                            && (t.completed_by.as_deref() == Some(user.username.as_str()) || user.is_admin())
                    }
                    _ => t.visible_to(user),
                })
                .filter(|t| text_param(req, "instance").is_none_or(|i| t.instance == i))
                .collect();
            let (limit, offset) = page(req);
            let items = matching.iter().skip(offset).take(limit).map(|t| task_row(&db, t, false)).collect();
            ok(paged(matching.len(), items))
        }
        ("GET", ["v1", "tasks", key]) => {
            let db = app.lock();
            let task = db.tasks.get(key).ok_or_else(|| ApiError::not_found("there is no such task"))?;
            if !task.visible_to(user) && task.completed_by.as_deref() != Some(user.username.as_str()) {
                return Err(ApiError::forbidden("this task is not available to you"));
            }
            ok(task_row(&db, task, true))
        }
        ("POST", ["v1", "tasks", key, "claim"]) => {
            app.transact(|db| process::claim_task(db, key, user))?;
            ok(obj! { "assignee" => user.username })
        }
        ("POST", ["v1", "tasks", key, "unclaim"]) => {
            app.transact(|db| process::unclaim_task(db, key, user))?;
            ok(obj! { "assignee" => Json::Null })
        }
        ("POST", ["v1", "tasks", key, "complete"]) => {
            let value = optional_body(req)?;
            let variables = object_at(&value, "variables")?;
            app.transact(|db| process::complete_task(db, settings, key, &variables, user))?;
            ok(obj! { "completed" => *key })
        }

        // ---- messages and expressions
        ("POST", ["v1", "messages"]) => {
            let value = body(req)?;
            let name = value
                .str_at("name")
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .ok_or_else(|| ApiError::invalid(&["body", "name"], "the message name is required"))?;
            let correlation = value.get("correlation_key").filter(|k| !k.is_null()).map(|k| match k {
                Json::Str(s) => s.clone(),
                other => other.to_compact(),
            });
            let variables = object_at(&value, "variables")?;
            let (delivered, started) = app.transact(|db| {
                let starts = process::starts_on_message(db, name);
                access::check_message(db, user, name, correlation.as_deref(), starts)?;
                Ok(process::publish_message(db, settings, name, correlation.as_deref(), &variables, user))
            })?;
            ok(obj! { "delivered" => delivered, "started" => started })
        }
        ("POST", ["v1", "feel", "evaluate"]) => {
            let value = body(req)?;
            let expression = value.str_at("expression").unwrap_or_default();
            let context = object_at(&value, "context")?;
            let source = feel::expression_of(expression).unwrap_or(expression);
            match feel::evaluate(source, &Scope::new().layer(&context)) {
                Ok(result) => ok(obj! { "value" => result }),
                Err(e) => ok(obj! { "error" => e.message, "position" => e.position }),
            }
        }
        _ => Err(ApiError::not_found("Not Found")),
    }
}

fn deployment_reply(app: &App, outcome: Result<Definition, process::DeployError>) -> Reply {
    match outcome {
        Ok(definition) => {
            let mut db = app.lock();
            warm_models(&mut db, vec![definition.key.clone()]);
            let (_, problems) = process::lint(&db, &definition.xml).map_err(ApiError::internal)?;
            let mut row = definition_row(&db, &definition, false);
            if let Some(map) = row.as_object_mut() {
                map.insert("problems", Json::Arr(problems.iter().map(process::problem_json).collect()));
            }
            ok(row)
        }
        Err(failure) => Ok(Response::json(
            422,
            &obj! {
                "detail" => failure.message,
                "problems" => Json::Arr(failure.problems.iter().map(process::problem_json).collect()),
            },
        )),
    }
}

/// One row per process id: its draft, its deployed version, its instances.
fn processes(db: &Db) -> Json {
    #[derive(Default)]
    struct Counts {
        active: i64,
        incidents: i64,
        completed: i64,
        canceled: i64,
    }
    let mut counts: BTreeMap<&str, Counts> = BTreeMap::new();
    for instance in db.instances.iter() {
        let entry = counts.entry(instance.process_id.as_str()).or_default();
        match instance.state {
            InstanceState::Active => {
                entry.active += 1;
                if instance.incidents().next().is_some() {
                    entry.incidents += 1;
                }
            }
            InstanceState::Completed => entry.completed += 1,
            InstanceState::Canceled => entry.canceled += 1,
        }
    }
    let mut ids: Vec<&str> = db.models.iter().map(|m| m.process_id.as_str()).collect();
    ids.extend(process::latest_definitions(db).into_iter().map(|d| d.process_id.as_str()));
    ids.sort_unstable();
    ids.dedup();
    let rows: Vec<Json> = ids
        .into_iter()
        .map(|id| {
            let draft = db.models.iter().filter(|m| m.process_id == id).max_by(|a, b| a.updated_at.cmp(&b.updated_at));
            let definition = process::latest_definition(db, id);
            let count = counts.get(id);
            obj! {
                "process_id" => id,
                "name" => draft.map(|m| m.name.clone()).or_else(|| definition.and_then(|d| d.name.clone())),
                "draft" => draft.map(|m| draft_row(db, m, false)),
                "definition" => definition.map(|d| definition_row(db, d, false)),
                "instances" => obj! {
                    "active" => count.map_or(0, |c| c.active),
                    "incidents" => count.map_or(0, |c| c.incidents),
                    "completed" => count.map_or(0, |c| c.completed),
                    "canceled" => count.map_or(0, |c| c.canceled),
                },
            }
        })
        .collect();
    Json::Arr(rows)
}

fn instance_detail(db: &Db, key: &str, user: &User) -> Json {
    let Some(instance) = db.instances.get(key) else { return Json::Null };
    let model = db.parsed.get(&instance.definition_key);
    let names = tenant_names(db);
    let offered = broker::offered(db);
    let tokens: Vec<Json> = instance
        .tokens
        .iter()
        .map(|t| {
            let reference = match &t.state {
                TokenState::UserTask { task } => Json::from(task.as_str()),
                TokenState::Request { request } => Json::from(request.as_str()),
                TokenState::Child { instance } => Json::from(instance.as_str()),
                TokenState::Timer { due } => Json::from(due.as_str()),
                TokenState::Message { name, .. } => Json::from(name.as_str()),
                TokenState::Incident { incident, .. } => Json::from(incident.as_str()),
                TokenState::MultiInstance { items, done, .. } => obj! { "total" => items.len(), "done" => *done },
                _ => Json::Null,
            };
            let message = match &t.state {
                TokenState::Incident { message, .. } => Some(message.clone()),
                _ => None,
            };
            obj! {
                "id" => t.id,
                "element" => t.node,
                "name" => model.and_then(|m| m.node(&t.node)).map(|n| n.display_name().to_string()),
                "state" => t.state.label(),
                "ref" => reference,
                "message" => message,
                "since" => t.since,
                "iteration" => t.mi_index.map(|i| i + 1),
                "locals" => Json::Obj(t.locals.clone()),
                "boundaries" => t.boundaries,
            }
        })
        .collect();
    let audit: Vec<&AuditRecord> = db.audit.prefix(&format!("{key}:")).collect();
    let audit_total = audit.len();
    let recent: Vec<Json> = audit.iter().rev().take(400).map(|a| a.to_json()).collect();
    let requests: Vec<Json> = db
        .requests
        .iter()
        .filter(|r| r.origin.as_ref().is_some_and(|o| o.instance == key) || r.handler.as_deref() == Some(key))
        .map(|r| {
            let served = r.methods.iter().any(|m| offered.contains(&(r.quantity.clone(), m.clone())));
            request_row(db, r, &names, broker::results_of(db, &r.uuid).len(), served)
        })
        .collect();
    let tasks: Vec<Json> = db
        .tasks
        .iter()
        .filter(|t| t.instance == key && (t.visible_to(user) || t.state != TaskState::Created))
        .map(|t| task_row(db, t, false))
        .collect();
    let incidents: Vec<Json> = db.incidents.iter().filter(|i| i.instance == key).map(|i| i.to_json()).collect();
    let children: Vec<Json> = db
        .instances
        .iter()
        .filter(|i| i.parent.as_ref().is_some_and(|p| p.instance == key))
        .map(|i| process::instance_summary(db, i))
        .collect();
    let mut out = process::instance_summary(db, instance);
    if let Some(map) = out.as_object_mut() {
        map.insert("variables", Json::Obj(instance.variables.clone()));
        map.insert("tokens", Json::Arr(tokens));
        map.insert("activity", process::element_activity(db, key));
        map.insert("audit", Json::Arr(recent));
        map.insert("audit_total", audit_total.to_json());
        map.insert("requests", Json::Arr(requests));
        map.insert("tasks", Json::Arr(tasks));
        map.insert("incident_records", Json::Arr(incidents));
        map.insert("children", Json::Arr(children));
    }
    out
}

fn overview(db: &Db, user: &User) -> Json {
    let offered = broker::offered(db);
    let names = tenant_names(db);
    let open_tasks: Vec<&UserTask> =
        db.tasks.iter().rev().filter(|t| t.state == TaskState::Created && t.visible_to(user)).collect();
    let mine = open_tasks.iter().filter(|t| t.assignee.as_deref() == Some(user.username.as_str())).count();
    let available = open_tasks.iter().filter(|t| t.assignee.is_none()).count();
    let readable = access::instance_reader(db, user);
    let open_incidents: Vec<&Incident> = db
        .incidents
        .iter()
        .rev()
        .filter(|i| i.resolved_at.is_none())
        .filter(|i| db.instances.get(&i.instance).is_some_and(&readable))
        .collect();
    let pending: Vec<&Request> = db.requests.iter().rev().filter(|r| r.status == RequestStatus::Pending).collect();
    let is_served = |r: &Request| r.methods.iter().any(|m| offered.contains(&(r.quantity.clone(), m.clone())));
    let unserved: Vec<&&Request> = pending.iter().filter(|r| !is_served(r)).collect();
    // Requests waiting for a tenant this user is a named member of.
    let for_me: Vec<&&Request> = pending
        .iter()
        .filter(|r| {
            db.tenants.iter().any(|t| {
                t.is_active
                    && t.members.contains(&user.username)
                    && t.provides().iter().any(|(q, m)| *q == r.quantity && r.methods.iter().any(|x| x == m))
            })
        })
        .collect();

    let mut activity: Vec<(String, Json)> = Vec::new();
    for r in db.requests.iter().rev().take(30) {
        activity.push((
            r.ctime.clone(),
            obj! { "at" => r.ctime, "kind" => "request", "id" => r.uuid, "what" => format!("{}/{}", r.quantity, r.methods.join(", ")),
                   "who" => names.get(r.tenant_uuid.as_str()).copied(), "status" => r.status },
        ));
    }
    for r in db.results.iter().rev().take(30) {
        activity.push((
            r.ctime.clone(),
            obj! { "at" => r.ctime, "kind" => "result", "id" => r.request_uuid, "what" => format!("{}/{}", r.quantity, r.method),
                   "who" => names.get(r.tenant_uuid.as_str()).copied() },
        ));
    }
    for i in db.instances.iter().rev().filter(|i| readable(i)).take(30) {
        let name =
            db.definitions.get(&i.definition_key).and_then(|d| d.name.clone()).unwrap_or_else(|| i.process_id.clone());
        activity.push((
            i.started_at.clone(),
            obj! { "at" => i.started_at, "kind" => "instance_started", "id" => i.key, "what" => name, "who" => i.started_by },
        ));
        if let Some(ended) = &i.ended_at {
            let kind = if i.state == InstanceState::Completed { "instance_completed" } else { "instance_canceled" };
            activity.push((ended.clone(), obj! { "at" => ended, "kind" => kind, "id" => i.key, "what" => name }));
        }
    }
    for t in db.tasks.iter().rev().take(30).filter(|t| t.state == TaskState::Completed) {
        if !db.instances.get(&t.instance).is_some_and(&readable) {
            continue;
        }
        if let Some(at) = &t.completed_at {
            activity.push((at.clone(), obj! { "at" => at, "kind" => "task_completed", "id" => t.instance, "what" => t.name, "who" => t.completed_by }));
        }
    }
    activity.sort_by(|a, b| b.0.cmp(&a.0));

    obj! {
        "counts" => obj! {
            "instances_active" => db.instances.iter().filter(|i| i.state == InstanceState::Active).count(),
            "incidents" => open_incidents.len(),
            "tasks_mine" => mine,
            "tasks_available" => available,
            "requests_pending" => pending.len(),
            "requests_reserved" => db.requests.iter().filter(|r| r.status == RequestStatus::Reserved).count(),
            "requests_unserved" => unserved.len(),
            "requests_for_me" => for_me.len(),
            "capabilities" => db.capabilities.iter().filter(|c| c.is_active).count(),
            "tenants_active" => db.tenants.iter().filter(|t| t.is_active).count(),
        },
        "incidents" => Json::Arr(open_incidents.iter().take(8).map(|i| {
            let mut row = i.to_json();
            if let Some(map) = row.as_object_mut() {
                map.insert("process_name", db.definitions.get(&i.definition).and_then(|d| d.name.clone()).to_json());
            }
            row
        }).collect()),
        "tasks" => Json::Arr(open_tasks.iter().take(8).map(|t| task_row(db, t, false)).collect()),
        "unserved" => Json::Arr(unserved.iter().take(8).map(|r| request_row(db, r, &names, 0, false)).collect()),
        "for_me" => Json::Arr(for_me.iter().take(8).map(|r| request_row(db, r, &names, 0, true)).collect()),
        "activity" => Json::Arr(activity.into_iter().take(40).map(|(_, event)| event).collect()),
    }
}
