//! The FINALES broker: capabilities, tenants, requests and results.
//!
//! This is the Rust counterpart of `Engine` (engine/main.py) and
//! `ServerManager` (engine/server_manager.py) in FINALES2. A tenant asks for
//! a quantity by posting a *request* that names the acceptable methods and
//! their parameters; another tenant picks it up from the pending requests
//! and posts a *result*. The broker validates both against the schemas of
//! the capability and keeps a log of every status change.
//!
//! Where behaviour differs from FINALES2 on purpose, the function says so;
//! `docs/finales2-parity.md` collects the differences.

use crate::entities::*;
use crate::error::ApiError;
use crate::market::{self, Terms};
use crate::store::Db;
use crate::{access, limitations, templates};
use finales_core::crypto::{normalize_uuid, uuid4, uuid7};
use finales_core::schema::{self, describe};
use finales_core::{obj, FromJson, Json, Map, Timestamp};
use std::collections::BTreeSet;

/// What to do with result data that does not match the output schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultValidation {
    /// Reject the result (the default).
    Strict,
    /// Store it and record the violations with it.
    Warn,
    /// Do not check, as FINALES2 does.
    Off,
}

impl ResultValidation {
    pub fn parse(text: &str) -> Option<ResultValidation> {
        match text {
            "strict" => Some(ResultValidation::Strict),
            "warn" => Some(ResultValidation::Warn),
            "off" => Some(ResultValidation::Off),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            ResultValidation::Strict => "strict",
            ResultValidation::Warn => "warn",
            ResultValidation::Off => "off",
        }
    }
}

// ----------------------------------------------------------- capabilities

pub fn find_capability<'a>(db: &'a Db, quantity: &str, method: &str) -> Option<&'a Capability> {
    db.capabilities.iter().find(|c| c.is_active && c.quantity == quantity && c.method == method)
}

/// Registers a capability from a document in the format of
/// `finales db add capability` (and of FINALES2_schemas'
/// `serialized_quantities`).
pub fn add_capability(db: &mut Db, spec: &Json, now: Timestamp) -> Result<Capability, ApiError> {
    let field = |name: &str| -> Result<String, ApiError> {
        spec.str_at(name)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .ok_or_else(|| ApiError::invalid(&["body", name], "a non-empty string is required"))
    };
    let (quantity, method) = (field("quantity")?, field("method")?);
    let schema_of = |name: &str| -> Result<Json, ApiError> {
        let value = spec.get(name).ok_or_else(|| ApiError::invalid(&["body", name], "a JSON Schema is required"))?;
        schema::check_schema(value).map_err(|e| ApiError::invalid(&["body", name], e))?;
        Ok(value.clone())
    };
    let capability = Capability {
        uuid: uuid4(),
        json_schema_specifications: schema_of("json_schema_specifications")?,
        json_schema_result_output: schema_of("json_schema_result_output")?,
        is_active: spec.get("is_active").and_then(Json::as_bool).unwrap_or(true),
        load_time: now.to_rfc3339(),
        quantity,
        method,
    };
    if capability.is_active && find_capability(db, &capability.quantity, &capability.method).is_some() {
        return Err(ApiError::bad_request(format!(
            "The quantity ({}) method ({}) is already present in the database with same is_active state (true)",
            capability.quantity, capability.method
        )));
    }
    db.capabilities.put(capability.clone());
    Ok(capability)
}

/// Deactivates a capability. As upstream says: this is irreversible for the
/// entry; a new entry is needed for tenants to register for the method
/// again. `quantity` narrows the match when several quantities share a
/// method name (FINALES2 matches on the method alone).
pub fn deactivate_capability(db: &mut Db, quantity: Option<&str>, method: &str) -> Result<Capability, ApiError> {
    let matches: Vec<String> = db
        .capabilities
        .iter()
        .filter(|c| c.is_active && c.method == method && quantity.is_none_or(|q| c.quantity == q))
        .map(|c| c.uuid.clone())
        .collect();
    match matches.as_slice() {
        [] => Err(ApiError::bad_request("No method with this name is currently active in the map")),
        [uuid] => {
            db.capabilities.update(uuid, |c| c.is_active = false);
            Ok(db.capabilities.get(uuid).cloned().expect("row was just updated"))
        }
        _ => Err(ApiError::bad_request(format!(
            "Several quantities have an active method named {method}; name the quantity as well"
        ))),
    }
}

/// The (quantity, method) pairs that an active tenant currently offers.
///
/// FINALES2 compares method names only, so a tenant offering
/// `density/molecular_dynamics` makes `conductivity/molecular_dynamics`
/// look available too; here the pair must match.
pub fn offered(db: &Db) -> BTreeSet<(String, String)> {
    db.tenants
        .iter()
        .filter(|t| t.is_active)
        .flat_map(|t| t.provides())
        .map(|(q, m)| (q.to_string(), m.to_string()))
        .collect()
}

pub fn capabilities<'a>(
    db: &'a Db,
    currently_available: bool,
    quantity: Option<&str>,
    method: Option<&str>,
) -> Vec<&'a Capability> {
    let offered = if currently_available { Some(offered(db)) } else { None };
    let mut found: Vec<&Capability> = db
        .capabilities
        .iter()
        .filter(|c| c.is_active)
        .filter(|c| quantity.is_none_or(|q| c.quantity == q) && method.is_none_or(|m| c.method == m))
        .filter(|c| offered.as_ref().is_none_or(|o| o.contains(&(c.quantity.clone(), c.method.clone()))))
        .collect();
    found.sort_by(|a, b| (&a.quantity, &a.method).cmp(&(&b.quantity, &b.method)));
    found
}

pub fn capability_info(c: &Capability) -> Json {
    obj! {
        "quantity" => c.quantity,
        "method" => c.method,
        "json_schema_specifications" => c.json_schema_specifications,
        "json_schema_result_output" => c.json_schema_result_output,
    }
}

/// Templates keyed `"<quantity>-<method>"`, as `GET /capabilities/templates/`.
pub fn capability_templates(db: &Db, quantity: Option<&str>, method: Option<&str>, currently_available: bool) -> Json {
    let mut out = Map::new();
    for c in capabilities(db, currently_available, quantity, method) {
        let none = Map::new();
        out.insert(
            format!("{}-{}", c.quantity, c.method),
            obj! {
                "input_template" => Json::Obj(templates::template(&c.json_schema_specifications, &none)),
                "output_template" => Json::Obj(templates::template(&c.json_schema_result_output, &none)),
            },
        );
    }
    Json::Obj(out)
}

// ---------------------------------------------------------------- tenants

/// Checks one `{quantity, method, limitations}` entry of a tenant.
pub fn validate_limitations(db: &Db, entry: &Json) -> Result<(), ApiError> {
    let (Some(quantity), Some(method)) = (entry.str_at("quantity"), entry.str_at("method")) else {
        return Err(ApiError::invalid(&["body", "limitations"], "each entry needs a quantity and a method"));
    };
    let capability = find_capability(db, quantity, method).ok_or_else(|| {
        ApiError::bad_request(format!(
            "The quantity ({quantity}) and method ({method}) are not currently present in the capabilities and the tenant can therefore not be added"
        ))
    })?;
    let flat = schema::dereference(&capability.json_schema_specifications).map_err(ApiError::bad_request)?;
    let limits_schema = limitations::schema_for(&flat).map_err(ApiError::bad_request)?;
    let limits = entry.get("limitations").unwrap_or(&Json::Null);
    schema::validate(&limits_schema, limits).map_err(|v| {
        ApiError::bad_request(format!("the limitations for {quantity}/{method} are not valid: {}", describe(&v)))
    })
}

/// Registers a tenant from a document in the format of
/// `finales db add tenant`: `{name, limitations, contact_person}`.
pub fn add_tenant(db: &mut Db, spec: &Json, now: Timestamp) -> Result<Tenant, ApiError> {
    let name = spec
        .str_at("name")
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| ApiError::invalid(&["body", "name"], "a non-empty string is required"))?;
    let entries = spec.get("limitations").and_then(Json::as_array).ok_or_else(|| {
        ApiError::invalid(&["body", "limitations"], "a list of {quantity, method, limitations} is required")
    })?;
    for entry in entries {
        validate_limitations(db, entry)?;
    }
    let members = match spec.get("members") {
        None | Some(Json::Null) => Vec::new(),
        Some(value) => Vec::<String>::from_json(value)
            .map_err(|_| ApiError::invalid(&["body", "members"], "a list of usernames is expected"))?,
    };
    if let Some(unknown) = members.iter().find(|m| !db.users.contains(m)) {
        return Err(ApiError::bad_request(format!("there is no user named {unknown}")));
    }
    let limitations = Json::Arr(entries.clone());
    for existing in db.tenants.iter().filter(|t| t.name == name) {
        if existing.is_active {
            return Err(ApiError::bad_request(format!(
                "The tenant ({name}) is already present in the database with status is_active=1 (tenant_uuid={}). New tenant names must be unique compared to other active tenants",
                existing.uuid
            )));
        }
        if existing.limitations == limitations {
            return Err(ApiError::bad_request(format!(
                "The tenant ({name}) is already present in the database with identical limitations thought with status is_active=0 (tenant_uuid={}). Change the status of this tenant to is_active=1, or change the name for the registration of the desired tenant",
                existing.uuid
            )));
        }
    }
    let tenant = Tenant {
        uuid: uuid4(),
        name: name.to_string(),
        limitations,
        contact_person: match spec.get("contact_person") {
            Some(Json::Str(s)) => s.clone(),
            Some(Json::Null) | None => String::new(),
            Some(other) => other.to_compact(),
        },
        is_active: true,
        members,
        kind: if spec.str_at("kind") == Some("human") { "human" } else { "external" }.to_string(),
        load_time: now.to_rfc3339(),
        instructions: spec
            .get("instructions")
            .filter(|i| i.as_object().is_some())
            .cloned()
            .unwrap_or_else(Json::object),
        forms: tenant_forms(db, spec.get("forms"))?,
        workflows: tenant_workflows(db, spec.get("workflows"))?,
        prioritisation: tenant_prioritisation(spec)?.unwrap_or("priority").to_string(),
    };
    db.tenants.put(tenant.clone());
    Ok(tenant)
}

/// The rule a tenant spec advertises for picking its next request, if it
/// names one.
pub fn tenant_prioritisation(spec: &Json) -> Result<Option<&'static str>, ApiError> {
    match spec.get("prioritisation").or_else(|| spec.get("prioritization")) {
        None | Some(Json::Null) => Ok(None),
        Some(given) => given.as_str().and_then(market::prioritisation_of).map(Some).ok_or_else(|| {
            ApiError::invalid(
                &["body", "prioritisation"],
                format!("use one of: {}", market::PRIORITISATIONS.join(", ")),
            )
        }),
    }
}

/// The pending requests `tenant` can take, in the order its advertised
/// rule gives.
pub fn pending_for<'a>(db: &'a Db, tenant: &Tenant, quantity: Option<&str>, method: Option<&str>) -> Vec<&'a Request> {
    let mut rows: Vec<&Request> = pending_requests(db, quantity, method)
        .into_iter()
        .filter(|r| !tenant.methods_for(&r.quantity, &r.methods).is_empty())
        .collect();
    let salt = finales_core::crypto::random_bytes(8);
    market::prioritise(&tenant.prioritisation, &mut rows, &salt);
    rows
}

/// The forms a human tenant answers with, by `"<quantity>/<method>"`.
/// Every form named must exist.
pub fn tenant_forms(db: &Db, given: Option<&Json>) -> Result<Json, ApiError> {
    let Some(map) = given.and_then(Json::as_object) else { return Ok(Json::object()) };
    let mut kept = Map::new();
    for (capability, form) in map.iter() {
        let Some(id) = form.as_str().map(str::trim).filter(|id| !id.is_empty()) else { continue };
        if !db.forms.contains(id) {
            return Err(ApiError::invalid(&["body", "forms", capability], format!("there is no form {id}")));
        }
        kept.insert(capability, Json::from(id));
    }
    Ok(Json::Obj(kept))
}

/// The processes a human tenant serves capabilities with, by
/// `"<quantity>/<method>"`. Each must be deployed and start on a request
/// for exactly that capability.
pub fn tenant_workflows(db: &Db, given: Option<&Json>) -> Result<Json, ApiError> {
    let Some(map) = given.and_then(Json::as_object) else { return Ok(Json::object()) };
    let mut kept = Map::new();
    for (capability, process) in map.iter() {
        let Some(id) = process.as_str().map(str::trim).filter(|id| !id.is_empty()) else { continue };
        let invalid = |message: String| ApiError::invalid(&["body", "workflows", capability], message);
        let definition = crate::process::latest_definition(db, id)
            .ok_or_else(|| invalid(format!("the process {id} is not deployed")))?;
        let provided = definition.provides.as_ref().map(|p| format!("{}/{}", p.quantity, p.method));
        if provided.as_deref() != Some(capability) {
            return Err(invalid(format!(
                "the process {id} does not start on a request for {capability}; give it a \"Capability requested\" start event for it"
            )));
        }
        kept.insert(capability, Json::from(id));
    }
    Ok(Json::Obj(kept))
}

pub fn alter_tenant_state(db: &mut Db, uuid: &str, active: bool) -> Result<(), ApiError> {
    let uuid = normalize_uuid(uuid).ok_or_else(|| ApiError::bad_request("badly formed hexadecimal UUID string"))?;
    let tenant =
        db.tenants.get(&uuid).ok_or_else(|| ApiError::bad_request("No tenant exists with the provided uuid"))?;
    if tenant.is_active == active {
        return Err(ApiError::bad_request(format!(
            "The tenant with uuid {uuid} already has the state is_active {active}"
        )));
    }
    if active && db.tenants.iter().any(|t| t.is_active && t.name == tenant.name) {
        return Err(ApiError::bad_request(format!(
            "A tenant with the name {} is already with state is_active=1 in the database, it is therefore not possible to activate this tenant since this breaks the rule for a unique tenant name.",
            tenant.name
        )));
    }
    db.tenants.update(&uuid, |t| t.is_active = active);
    Ok(())
}

pub fn tenant_info(t: &Tenant) -> Json {
    obj! {
        "tenant_uuid" => t.uuid,
        "name" => t.name,
        "limitations" => t.limitations,
        "contact_person" => t.contact_person,
        "is_active" => t.is_active,
    }
}

/// Limitations grouped by capability, aggregated over tenants, as
/// `GET /limitations/`.
pub fn limitations_report(db: &Db, currently_available: bool) -> Json {
    let mut grouped: Vec<((String, String), Vec<Json>)> = Vec::new();
    let mut tenants: Vec<&Tenant> = db.tenants.iter().filter(|t| t.is_active || !currently_available).collect();
    tenants.sort_by(|a, b| a.load_time.cmp(&b.load_time));
    for tenant in tenants {
        for entry in tenant.limitations.as_array().into_iter().flatten() {
            let (Some(quantity), Some(method)) = (entry.str_at("quantity"), entry.str_at("method")) else { continue };
            let key = (quantity.to_string(), method.to_string());
            let slot = match grouped.iter().position(|(k, _)| *k == key) {
                Some(i) => i,
                None => {
                    grouped.push((key, Vec::new()));
                    grouped.len() - 1
                }
            };
            match entry.get("limitations") {
                Some(Json::Arr(items)) => grouped[slot].1.extend(items.iter().cloned()),
                Some(Json::Null) | None => {}
                Some(single) => grouped[slot].1.push(single.clone()),
            }
        }
    }
    Json::Arr(
        grouped
            .into_iter()
            .map(|((quantity, method), limits)| {
                obj! { "quantity" => quantity, "method" => method, "limitations" => Json::Arr(limits) }
            })
            .collect(),
    )
}

/// Refuses the action unless `tenant_uuid` is a registered, active tenant
/// that `user` acts for. FINALES2 lets unknown tenant ids through; here
/// nothing is posted in the name of a tenant that does not exist. What the
/// engine does by itself (no user) is not checked.
fn check_may_act(db: &Db, tenant_uuid: &str, user: Option<&User>) -> Result<(), ApiError> {
    match user {
        Some(user) => access::check_posts_as(db, tenant_uuid, user),
        None => Ok(()),
    }
}

// --------------------------------------------------------------- requests

#[derive(Clone, Debug, PartialEq)]
pub struct NewRequest {
    pub quantity: String,
    pub methods: Vec<String>,
    pub parameters: Json,
    pub tenant_uuid: String,
    /// Priority, budget and allocation; the defaults are FINALES2's.
    pub terms: Terms,
}

impl NewRequest {
    /// Reads a request as FINALES2 defines it. The optional keys
    /// `priority`, `budget`, `needed_by`, `allocation`, `award` and
    /// `offers_for` (or `offers_until`) set its terms.
    pub fn from_body(body: &Json, now: Timestamp) -> Result<NewRequest, ApiError> {
        let string = |name: &str| {
            body.str_at(name)
                .map(str::to_string)
                .ok_or_else(|| ApiError::invalid(&["body", name], "a string is required"))
        };
        let methods = body
            .get("methods")
            .and_then(|m| Vec::<String>::from_json(m).ok())
            .ok_or_else(|| ApiError::invalid(&["body", "methods"], "a list of method names is required"))?;
        let parameters = body
            .get("parameters")
            .filter(|p| p.as_object().is_some_and(|m| m.values().all(|v| v.as_object().is_some())))
            .cloned()
            .ok_or_else(|| {
                ApiError::invalid(&["body", "parameters"], "an object of parameters per method is required")
            })?;
        let tenant_uuid = normalize_uuid(&string("tenant_uuid")?)
            .ok_or_else(|| ApiError::invalid(&["body", "tenant_uuid"], "a UUID is required"))?;
        Ok(NewRequest {
            quantity: string("quantity")?,
            methods,
            parameters,
            tenant_uuid,
            terms: Terms::from_json(body, now)?,
        })
    }
}

/// Checks that the quantity and methods exist and that the parameters given
/// for each method satisfy that method's schema.
pub fn validate_submission(db: &Db, quantity: &str, methods: &[String], parameters: &Json) -> Result<(), ApiError> {
    if !db.capabilities.iter().any(|c| c.quantity == quantity) {
        return Err(ApiError::bad_request(format!("No records for this quantity: {quantity}")));
    }
    if methods.is_empty() {
        return Err(ApiError::bad_request("At least one method is required"));
    }
    let empty = Map::new();
    let given = parameters.as_object().unwrap_or(&empty);
    if let Some(extra) = given.keys().find(|k| !methods.iter().any(|m| m == k)) {
        return Err(ApiError::bad_request(format!(
            "Method for params with key {extra} not found in list: {methods:?}"
        )));
    }
    for method in methods {
        let Some(specific) = given.get(method) else {
            let keys: Vec<&str> = given.keys().collect();
            return Err(ApiError::bad_request(format!("Method {method} not found in parameters: {keys:?}")));
        };
        let capability = find_capability(db, quantity, method).ok_or_else(|| {
            if db.capabilities.iter().any(|c| c.quantity == quantity && c.method == *method) {
                ApiError::bad_request(format!("The method {method} for quantity {quantity} is not active"))
            } else {
                ApiError::bad_request(format!("No records for this method: {method}"))
            }
        })?;
        // FINALES2 lets the validation error escape as a 500; a 400 that
        // says what is wrong is the intended behaviour.
        schema::validate(&capability.json_schema_specifications, specific).map_err(|v| {
            ApiError::bad_request(format!(
                "The parameters for {quantity}/{method} do not match the schema: {}",
                describe(&v)
            ))
        })?;
    }
    Ok(())
}

fn log_entry(status: &str, message: Option<String>, by: Option<&str>, now: Timestamp) -> StatusEntry {
    StatusEntry { status: status.to_string(), message, at: now.to_rfc3339(), by: by.map(str::to_string) }
}

/// Stores a new request and returns its id.
pub fn create_request(
    db: &mut Db,
    new: NewRequest,
    unsolicited: bool,
    origin: Option<Origin>,
    user: Option<&User>,
    now: Timestamp,
) -> Result<String, ApiError> {
    validate_submission(db, &new.quantity, &new.methods, &new.parameters)?;
    check_may_act(db, &new.tenant_uuid, user)?;
    let status = if unsolicited { RequestStatus::Unsolicited } else { RequestStatus::Pending };
    let by = user.map(|u| u.username.as_str());
    let request = Request {
        uuid: uuid7(now),
        quantity: new.quantity,
        methods: new.methods,
        parameters: new.parameters,
        tenant_uuid: new.tenant_uuid,
        status,
        ctime: now.to_rfc3339(),
        status_log: vec![log_entry(status.as_str(), Some("The requests was created in the server".into()), by, now)],
        origin,
        handler: None,
        posted_by: by.map(str::to_string),
        priority: new.terms.priority,
        budget: new.terms.budget,
        needed_by: new.terms.needed_by,
        allocation: if unsolicited { "first".to_string() } else { new.terms.allocation },
        award: new.terms.award,
        offers_until: new.terms.offers_until,
        awarded: None,
        served_by: None,
        assignee: None,
        schedule: None,
        qos: new.terms.qos,
    };
    let uuid = request.uuid.clone();
    if request.qos == "critical_latency" {
        db.defer_sync();
    }
    db.requests.put(request);
    Ok(uuid)
}

/// A request as FINALES2 returns it. What FINALES2 does not know (terms
/// beyond the defaults, a schedule) is added next to `request`, where its
/// clients do not look.
pub fn request_info(r: &Request) -> Json {
    let mut info = obj! {
        "uuid" => r.uuid,
        "ctime" => r.ctime,
        "status" => r.status,
        "request" => obj! {
            "quantity" => r.quantity,
            "methods" => r.methods,
            "parameters" => r.parameters,
            "tenant_uuid" => r.tenant_uuid,
        },
    };
    if let Some(map) = info.as_object_mut() {
        if !market::is_plain(r) {
            map.insert("terms", market::terms_json(r));
        }
        if let Some(schedule) = &r.schedule {
            map.insert("schedule", schedule.clone());
        }
        if let Some(awarded) = &r.awarded {
            map.insert("awarded", awarded.clone());
        }
    }
    info
}

fn by_ctime<T>(mut rows: Vec<&T>, ctime: impl Fn(&T) -> &str) -> Vec<&T> {
    rows.sort_by(|a, b| ctime(a).cmp(ctime(b)));
    rows
}

/// What tenants may reserve: pending requests that go to whoever takes
/// them first, the most urgent first and the oldest first among equals.
/// Requests that ask for offers are not listed here; they are reserved by
/// accepting an offer.
pub fn pending_requests<'a>(db: &'a Db, quantity: Option<&str>, method: Option<&str>) -> Vec<&'a Request> {
    let mut rows: Vec<&Request> = db
        .requests
        .iter()
        .filter(|r| r.status == RequestStatus::Pending && r.allocation != "offers")
        .filter(|r| quantity.is_none_or(|q| r.quantity == q))
        .filter(|r| method.is_none_or(|m| r.methods.iter().any(|x| x == m)))
        .collect();
    // What must be fast goes first, then the most urgent, then the oldest.
    rows.sort_by(|a, b| {
        (b.qos == "critical_latency")
            .cmp(&(a.qos == "critical_latency"))
            .then(market::priority_rank(&b.priority).cmp(&market::priority_rank(&a.priority)))
            .then(a.ctime.cmp(&b.ctime))
    });
    rows
}

pub fn all_requests(db: &Db) -> Vec<&Request> {
    by_ctime(db.requests.iter().collect(), |r| &r.ctime)
}

/// Changes the status of a request to `pending`, `reserved` or `retracted`.
/// `resolved` and `unsolicited` are assigned by the server alone, and a
/// request that has reached either keeps it. Only a pending request can be
/// reserved.
pub fn change_request_status(
    db: &mut Db,
    id: &str,
    status: RequestStatus,
    message: Option<String>,
    by: Option<&str>,
    now: Timestamp,
) -> Result<String, ApiError> {
    if matches!(status, RequestStatus::Resolved | RequestStatus::Unsolicited) {
        return Err(ApiError::bad_request(format!(
            "It is not possible to change the status to {status}, since this is handled entirely on ther server side"
        )));
    }
    let uuid = normalize_uuid(id).ok_or_else(|| ApiError::bad_request("badly formed hexadecimal UUID string"))?;
    let request = db.requests.get(&uuid).ok_or_else(|| ApiError::bad_request(format!("No request with id: {uuid}")))?;
    // Who asks matters: the engine (nobody named) may do what it must.
    let actor = match by {
        Some(name) => {
            Some(db.users.get(name).ok_or_else(|| ApiError::forbidden("only a signed-in user can change a status"))?)
        }
        None => None,
    };
    if let Some(user) = actor {
        access::check_request_status(db, user, request, status)?;
    }
    let fast = request.qos == "critical_latency";
    match request.status {
        RequestStatus::Resolved => {
            return Err(ApiError::bad_request(
                "The requests is connected to an already posted results and therefore has the status 'resolved' which cannot be changed.",
            ))
        }
        RequestStatus::Unsolicited => {
            return Err(ApiError::bad_request(
                "The requests was created to accomadate posting a result without a request being present, the status 'unsolicited' can therefore not be changed.",
            ))
        }
        _ => {}
    }
    // First come, first served: FINALES2 lets a second tenant overwrite a
    // reservation, after which both work on the same request.
    if status == RequestStatus::Reserved && request.status != RequestStatus::Pending {
        return Err(ApiError::bad_request(format!(
            "The request is {} and cannot be reserved; only a pending request can",
            request.status
        )));
    }
    if status == RequestStatus::Reserved && request.allocation == "offers" {
        return Err(ApiError::bad_request(
            "The request is given to the tenant whose offer is accepted and cannot be reserved; post an offer at /api/v1/requests/{id}/offers",
        ));
    }
    // A process instance that still serves the request keeps it.
    let handled = request.handler.as_ref().and_then(|key| db.instances.get(key)).is_some_and(|i| i.ended_at.is_none());
    let was_served =
        !handled && (request.awarded.is_some() || request.served_by.is_some() || request.schedule.is_some());
    // Reserved by a user who names no tenant: if only one of theirs offers
    // it, the request is with that tenant from now on.
    let reserved_for = match (status, actor) {
        (RequestStatus::Reserved, Some(user)) if request.served_by.is_none() => {
            access::reserving_tenant(db, user, request)
        }
        _ => None,
    };
    if fast {
        db.defer_sync();
    }
    db.requests.update(&uuid, |r| {
        r.status = status;
        r.status_log.push(log_entry(status.as_str(), message, by, now));
        if reserved_for.is_some() {
            r.served_by = reserved_for;
        }
    });
    match status {
        // Back to pending: whoever had it has let go of it.
        RequestStatus::Pending if was_served => market::release(db, &uuid),
        RequestStatus::Retracted => market::close(db, &uuid),
        _ => {}
    }
    Ok(format!("Successful change of status to {status}"))
}

/// Adds a note to a request's log without changing its status.
pub fn annotate_request(db: &mut Db, uuid: &str, message: String, now: Timestamp) {
    db.requests.update(uuid, |r| {
        let status = r.status.as_str();
        r.status_log.push(log_entry(status, Some(message), None, now));
    });
}

// ---------------------------------------------------------------- results

#[derive(Clone, Debug, PartialEq)]
pub struct NewResult {
    pub data: Json,
    pub quantity: String,
    pub method: Vec<String>,
    pub parameters: Json,
    pub tenant_uuid: String,
    pub request_uuid: String,
}

impl NewResult {
    pub fn from_body(body: &Json) -> Result<NewResult, ApiError> {
        let string = |name: &str| {
            body.str_at(name)
                .map(str::to_string)
                .ok_or_else(|| ApiError::invalid(&["body", name], "a string is required"))
        };
        let object = |name: &str, what: &str| {
            body.get(name)
                .filter(|v| v.as_object().is_some())
                .cloned()
                .ok_or_else(|| ApiError::invalid(&["body", name], format!("{what} is required")))
        };
        let method = body
            .get("method")
            .and_then(|m| Vec::<String>::from_json(m).ok())
            .ok_or_else(|| ApiError::invalid(&["body", "method"], "a list with the one method used is required"))?;
        let tenant_uuid = normalize_uuid(&string("tenant_uuid")?)
            .ok_or_else(|| ApiError::invalid(&["body", "tenant_uuid"], "a UUID is required"))?;
        Ok(NewResult {
            data: object("data", "an object of result data")?,
            quantity: string("quantity")?,
            method,
            parameters: object("parameters", "an object of parameters per method")?,
            tenant_uuid,
            // Empty for unsolicited results, which get their request here.
            request_uuid: body.str_at("request_uuid").unwrap_or_default().to_string(),
        })
    }
}

/// Stores a result for a request and marks the request as resolved.
///
/// Beyond FINALES2 this checks that the result is for the quantity and one
/// of the methods that were requested, that the request was not retracted,
/// and (unless `validation` is `Off`) that the data matches the output
/// schema of the capability. FINALES2 checks none of these.
pub fn create_result(
    db: &mut Db,
    new: NewResult,
    unsolicited: bool,
    user: Option<&User>,
    validation: ResultValidation,
    now: Timestamp,
) -> Result<String, ApiError> {
    let [method] = new.method.as_slice() else {
        return Err(ApiError::bad_request(format!(
            "Wrong length of method string for recieved result. A list with a single method is expected, the recieved list {:?} does not comply with this",
            new.method
        )));
    };
    let keys: Vec<&str> = new.parameters.as_object().map(|m| m.keys().collect()).unwrap_or_default();
    if keys.as_slice() != [method.as_str()] {
        return Err(ApiError::bad_request(format!(
            "Wrong number of keys in passed parameters. A single key with the specific method was expected, the recieved parameters has the following keys {keys:?} and does not comply with this"
        )));
    }
    validate_submission(db, &new.quantity, &new.method, &new.parameters)?;
    check_may_act(db, &new.tenant_uuid, user)?;

    let request_uuid = normalize_uuid(&new.request_uuid)
        .ok_or_else(|| ApiError::bad_request(format!("Submitted result has no request: {}", new.request_uuid)))?;
    let request = db
        .requests
        .get(&request_uuid)
        .ok_or_else(|| ApiError::bad_request(format!("Submitted result has no request: {request_uuid}")))?;
    if request.quantity != new.quantity || !request.methods.contains(method) {
        return Err(ApiError::bad_request(format!(
            "The result is for {}/{method}, but request {request_uuid} asks for {} by {:?}",
            new.quantity, request.quantity, request.methods
        )));
    }
    if request.status == RequestStatus::Retracted {
        return Err(ApiError::bad_request(format!(
            "Request {request_uuid} was retracted and no longer accepts results"
        )));
    }
    let fast = request.qos == "critical_latency";
    // The bulk of a large result travels as files, not in the journal.
    if request.qos == "large_files" && new.data.to_compact().len() > market::LARGE_FILES_JSON_LIMIT {
        return Err(ApiError::bad_request(format!(
            "Request {request_uuid} asks for large files: keep the result data under {} KiB, upload the bulk through /api/v1/uploads and name the files in the data",
            market::LARGE_FILES_JSON_LIMIT / 1024
        )));
    }
    if request.allocation == "offers" && !unsolicited {
        let awarded = request.awarded.as_ref().and_then(|a| a.str_at("tenant_uuid"));
        match awarded {
            None if request.status == RequestStatus::Pending => {
                return Err(ApiError::bad_request(format!(
                "Request {request_uuid} is given to the tenant whose offer is accepted; no offer has been accepted yet"
            )))
            }
            Some(tenant) if tenant != new.tenant_uuid => {
                let name = db.tenants.get(tenant).map_or(tenant, |t| t.name.as_str());
                return Err(ApiError::bad_request(format!(
                    "Request {request_uuid} was awarded to {name}; only that tenant can post its result"
                )));
            }
            _ => {}
        }
    }

    if let (Some(user), false) = (user, unsolicited) {
        access::check_result_for(db, user, request, &new.tenant_uuid)?;
    }

    let mut schema_violations = Vec::new();
    if validation != ResultValidation::Off {
        let capability = find_capability(db, &new.quantity, method)
            .ok_or_else(|| ApiError::bad_request(format!("No records for this method: {method}")))?;
        if let Err(violations) = schema::validate(&capability.json_schema_result_output, &new.data) {
            if validation == ResultValidation::Strict {
                return Err(ApiError::bad_request(format!(
                    "The result data for {}/{method} does not match the output schema: {}",
                    new.quantity,
                    describe(&violations)
                )));
            }
            schema_violations = violations.iter().map(ToString::to_string).collect();
        }
    }

    let by = user.map(|u| u.username.as_str());
    let result = ResultRecord {
        uuid: uuid7(now),
        request_uuid: request_uuid.clone(),
        quantity: new.quantity,
        method: method.clone(),
        parameters: new.parameters,
        data: new.data,
        tenant_uuid: new.tenant_uuid,
        status: ResultStatus::Original,
        ctime: now.to_rfc3339(),
        status_log: vec![log_entry(ResultStatus::Original.as_str(), Some("Result posted".into()), by, now)],
        posted_by: by.map(str::to_string),
        schema_violations,
    };
    let uuid = result.uuid.clone();
    if fast {
        db.defer_sync();
    }
    db.results.put(result);
    if !unsolicited {
        db.requests.update(&request_uuid, |r| {
            r.status = RequestStatus::Resolved;
            r.status_log.push(log_entry(
                RequestStatus::Resolved.as_str(),
                Some("Result posted for corresponding request".into()),
                by,
                now,
            ));
        });
    }
    Ok(uuid)
}

pub fn result_info(r: &ResultRecord) -> Json {
    obj! {
        "uuid" => r.uuid,
        "ctime" => r.ctime,
        "status" => r.status,
        "result" => obj! {
            "data" => r.data,
            "quantity" => r.quantity,
            "method" => vec![r.method.clone()],
            "parameters" => r.parameters,
            "tenant_uuid" => r.tenant_uuid,
            "request_uuid" => r.request_uuid,
        },
    }
}

/// The first result posted for a request, as FINALES2 returns it.
pub fn result_by_request<'a>(db: &'a Db, request_uuid: &str) -> Option<&'a ResultRecord> {
    results_of(db, request_uuid).into_iter().next()
}

pub fn results_of<'a>(db: &'a Db, request_uuid: &str) -> Vec<&'a ResultRecord> {
    by_ctime(db.results.iter().filter(|r| r.request_uuid == request_uuid).collect(), |r| &r.ctime)
}

pub fn all_results<'a>(db: &'a Db, quantity: Option<&str>, method: Option<&str>) -> Vec<&'a ResultRecord> {
    let rows = db
        .results
        .iter()
        .filter(|r| quantity.is_none_or(|q| r.quantity == q) && method.is_none_or(|m| r.method == m))
        .collect();
    by_ctime(rows, |r| &r.ctime)
}

/// Marks a result as `deleted` or `amended`. `original` is reserved for the
/// initial posting.
pub fn change_result_status(
    db: &mut Db,
    id: &str,
    status: ResultStatus,
    message: Option<String>,
    by: Option<&str>,
    now: Timestamp,
) -> Result<String, ApiError> {
    if status == ResultStatus::Original {
        return Err(ApiError::bad_request(
            "Not possible to change status to 'original' since this is reserved only for the initial posting",
        ));
    }
    let uuid = normalize_uuid(id).ok_or_else(|| ApiError::bad_request("badly formed hexadecimal UUID string"))?;
    if let (Some(name), Some(result)) = (by, db.results.get(&uuid)) {
        let user =
            db.users.get(name).ok_or_else(|| ApiError::forbidden("only a signed-in user can change a status"))?;
        access::check_result_status(db, user, result)?;
    }
    let changed = db.results.update(&uuid, |r| {
        r.status = status;
        r.status_log.push(log_entry(status.as_str(), message, by, now));
    });
    if !changed {
        return Err(ApiError::bad_request(format!("No result with id: {uuid}")));
    }
    Ok(format!("Successful change of status to {status}"))
}
