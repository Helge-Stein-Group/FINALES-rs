//! Allocation beyond first come, first served: priorities, budgets,
//! offers and awards, and what a tenant has booked for a request.
//!
//! FINALES2 hands a request to whichever tenant reserves it first. That
//! stays the default. A request may instead ask for offers: tenants state
//! a price and when they expect to be done, and one offer is accepted, by
//! the requester or, after a bidding window, by the broker according to
//! the rule the request names. The serving tenant can then say what it has
//! booked and when to expect the result, and keep that up to date.

use crate::broker;
use crate::entities::*;
use crate::error::ApiError;
use crate::store::Db;
use finales_core::crypto::uuid7;
use finales_core::time::Duration;
use finales_core::{obj, Json, Map, Timestamp, ToJson};

pub const PRIORITIES: [&str; 4] = ["low", "normal", "high", "urgent"];
pub const ALLOCATIONS: [&str; 2] = ["first", "offers"];
pub const AWARDS: [&str; 3] = ["manual", "cheapest", "earliest"];
pub const DEFAULT_CURRENCY: &str = "EUR";
/// The quality of service a request can ask for. `critical_latency`: it
/// goes ahead of everything else and waiting tenants are woken at once.
/// `large_files`: its result data stays small and the bulk travels as
/// files.
pub const QOS: [&str; 3] = ["standard", "critical_latency", "large_files"];
/// How much result data a `large_files` request takes as JSON.
pub const LARGE_FILES_JSON_LIMIT: usize = 1024 * 1024;

/// The rules by which a tenant picks the next of several requests waiting
/// for it. A tenant advertises one, so that whoever asks knows what to
/// expect:
///
/// * `priority`: the most urgent first, then the oldest (the default)
/// * `fifo`: the oldest first, whatever its priority
/// * `lifo`: the newest first
/// * `price`: the highest budget first
/// * `deadline`: the earliest `needed_by` first
/// * `random`: any of them
/// * `select`: the tenant chooses, by hand or by a rule of its own
pub const PRIORITISATIONS: [&str; 7] = ["priority", "fifo", "lifo", "price", "deadline", "random", "select"];

/// Reads a prioritisation rule, also under the names people use for them.
pub fn prioritisation_of(text: &str) -> Option<&'static str> {
    let wanted: String = text.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    let wanted = match wanted.as_str() {
        "filo" | "newestfirst" => "lifo",
        "oldestfirst" | "firstcomefirstserved" => "fifo",
        "priomaking" | "prio" | "urgency" => "priority",
        "budget" | "highestprice" => "price",
        "neededby" | "earliestdeadline" => "deadline",
        "manual" | "selection" | "choice" => "select",
        other => other,
    };
    PRIORITISATIONS.into_iter().find(|rule| *rule == wanted)
}

/// Puts `requests` in the order in which a tenant with the rule `rule`
/// takes them. What must be fast (`critical_latency`) stays in front under
/// every rule. `salt` varies the order of `random`.
pub fn prioritise(rule: &str, requests: &mut [&Request], salt: &[u8]) {
    use std::cmp::Ordering;
    let budget = |r: &Request| r.budget.as_ref().and_then(|b| b.get("amount")).and_then(Json::as_f64).unwrap_or(0.0);
    let by_priority = |a: &Request, b: &Request| {
        priority_rank(&b.priority).cmp(&priority_rank(&a.priority)).then(a.ctime.cmp(&b.ctime))
    };
    let lot = |r: &Request| {
        let mut input = salt.to_vec();
        input.extend_from_slice(r.uuid.as_bytes());
        finales_core::crypto::sha256(&input)
    };
    requests.sort_by(|a, b| {
        (b.qos == "critical_latency").cmp(&(a.qos == "critical_latency")).then_with(|| match rule {
            "fifo" => a.ctime.cmp(&b.ctime),
            "lifo" => b.ctime.cmp(&a.ctime),
            "price" => budget(b).partial_cmp(&budget(a)).unwrap_or(Ordering::Equal).then(by_priority(a, b)),
            // Without a deadline: after those that have one.
            "deadline" => match (&a.needed_by, &b.needed_by) {
                (Some(x), Some(y)) => x.cmp(y),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
            .then(by_priority(a, b)),
            "random" => lot(a).cmp(&lot(b)),
            _ => by_priority(a, b),
        })
    });
}

/// Reads a quality of service however it is spelt: `criticalLatency`,
/// `critical-latency` and `critical_latency` are the same.
pub fn qos_of(text: &str) -> Option<&'static str> {
    let wanted: String = text.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    QOS.into_iter().find(|q| q.replace('_', "") == wanted)
}

/// Where a priority stands; a higher rank is served first.
pub fn priority_rank(priority: &str) -> usize {
    PRIORITIES.iter().position(|p| *p == priority).unwrap_or(1)
}

/// What a requester sets beyond quantity, methods and parameters.
#[derive(Clone, Debug, PartialEq)]
pub struct Terms {
    pub priority: String,
    pub budget: Option<Json>,
    pub needed_by: Option<String>,
    pub allocation: String,
    pub award: String,
    pub offers_until: Option<String>,
    pub qos: String,
}

impl Default for Terms {
    fn default() -> Terms {
        Terms {
            priority: "normal".into(),
            budget: None,
            needed_by: None,
            allocation: "first".into(),
            award: "manual".into(),
            offers_until: None,
            qos: "standard".into(),
        }
    }
}

fn number(value: &Json) -> Option<f64> {
    match value {
        Json::Str(text) => text.trim().parse().ok(),
        other => other.as_f64(),
    }
}

fn text_of<'a>(value: &'a Json, key: &str) -> Option<&'a str> {
    value.str_at(key).map(str::trim).filter(|t| !t.is_empty())
}

fn time_of(value: &Json, key: &str) -> Result<Option<String>, ApiError> {
    match text_of(value, key) {
        None => Ok(None),
        Some(text) => Timestamp::parse(text)
            .map(|t| Some(t.to_rfc3339()))
            .ok_or_else(|| ApiError::invalid(&["body", key], "give the time as in 2026-12-01T09:00:00Z")),
    }
}

fn one_of(value: &Json, key: &str, allowed: &[&str]) -> Result<Option<String>, ApiError> {
    match text_of(value, key).map(str::to_ascii_lowercase) {
        None => Ok(None),
        Some(text) if allowed.contains(&text.as_str()) => Ok(Some(text)),
        Some(_) => Err(ApiError::invalid(&["body", key], format!("use one of: {}", allowed.join(", ")))),
    }
}

fn currency_of(value: Option<&str>) -> Result<String, ApiError> {
    let currency = value.map(str::trim).filter(|c| !c.is_empty()).unwrap_or(DEFAULT_CURRENCY);
    if currency.chars().count() > 12 {
        return Err(ApiError::invalid(&["body", "currency"], "use at most 12 characters for the currency"));
    }
    Ok(currency.to_string())
}

impl Terms {
    /// Reads the terms from the body of a request, or from what a process
    /// task sets. Every key is optional; numbers may come as text.
    pub fn from_json(value: &Json, now: Timestamp) -> Result<Terms, ApiError> {
        let mut terms = Terms::default();
        if let Some(priority) = one_of(value, "priority", &PRIORITIES)? {
            terms.priority = priority;
        }
        match value.get("budget") {
            None | Some(Json::Null) => {}
            Some(Json::Str(text)) if text.trim().is_empty() => {}
            Some(budget) => {
                let (amount, currency) = match budget {
                    Json::Obj(map) => (map.get("amount").and_then(number), map.get("currency").and_then(Json::as_str)),
                    other => (number(other), None),
                };
                let amount = amount.filter(|a| a.is_finite() && *a >= 0.0).ok_or_else(|| {
                    ApiError::invalid(&["body", "budget"], "give the budget as a number that is not negative")
                })?;
                let currency = currency_of(currency.or_else(|| text_of(value, "currency")))?;
                terms.budget = Some(obj! { "amount" => amount, "currency" => currency });
            }
        }
        if let Some(given) = text_of(value, "qos") {
            terms.qos = qos_of(given)
                .ok_or_else(|| ApiError::invalid(&["body", "qos"], format!("use one of: {}", QOS.join(", "))))?
                .to_string();
        }
        terms.needed_by = time_of(value, "needed_by")?;
        let allocation = one_of(value, "allocation", &ALLOCATIONS)?;
        let award = one_of(value, "award", &AWARDS)?;
        let mut until = time_of(value, "offers_until")?;
        if let Some(window) = text_of(value, "offers_for") {
            let duration = Duration::parse(window)
                .ok_or_else(|| ApiError::invalid(&["body", "offers_for"], "give the duration as in PT10M"))?;
            until = Some(now.plus(&duration).to_rfc3339());
        }
        // Naming a rule or a window is asking for offers.
        let wants_offers = award.is_some() || until.is_some();
        terms.allocation = allocation.unwrap_or_else(|| if wants_offers { "offers" } else { "first" }.to_string());
        if terms.allocation == "offers" {
            terms.award = award.unwrap_or_else(|| "manual".to_string());
            terms.offers_until = until.filter(|_| terms.award != "manual");
        }
        Ok(terms)
    }
}

/// The terms of a request as the API shows them.
pub fn terms_json(r: &Request) -> Json {
    obj! {
        "priority" => r.priority,
        "budget" => r.budget,
        "needed_by" => r.needed_by,
        "allocation" => r.allocation,
        "award" => r.award,
        "offers_until" => r.offers_until,
        "qos" => r.qos,
    }
}

/// Whether a request sets nothing beyond what FINALES2 knows.
pub fn is_plain(r: &Request) -> bool {
    r.priority == "normal"
        && r.budget.is_none()
        && r.needed_by.is_none()
        && r.allocation == "first"
        && r.qos == "standard"
}

// ------------------------------------------------------------------ offers

pub fn offers_of<'a>(db: &'a Db, request_uuid: &str) -> Vec<&'a Offer> {
    let mut offers: Vec<&Offer> = db.offers.iter().filter(|o| o.request_uuid == request_uuid).collect();
    offers.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
    offers
}

/// The offers of a request that `viewer` may see. Offers are between each
/// tenant and whoever asked: the requester sees all of them, a tenant its
/// own, and what was accepted is public. `None` is the installation
/// itself (the command line), which sees everything.
pub fn visible_offers<'a>(db: &'a Db, request: &Request, viewer: Option<&User>) -> Vec<&'a Offer> {
    let all = viewer.is_none_or(|user| may_award(db, request, user));
    offers_of(db, &request.uuid)
        .into_iter()
        .filter(|offer| {
            all || offer.status == "accepted"
                || viewer.is_some_and(|user| {
                    db.tenants.get(&offer.tenant_uuid).is_some_and(|t| t.kind != "engine" && t.may_act(user))
                })
        })
        .collect()
}

pub fn within_budget(request: &Request, offer: &Offer) -> bool {
    match request.budget.as_ref().and_then(|b| b["amount"].as_f64()) {
        Some(limit) => offer.price.unwrap_or(0.0) <= limit,
        None => true,
    }
}

pub fn offer_json(db: &Db, request: &Request, offer: &Offer) -> Json {
    let mut row = offer.to_json();
    if let Some(map) = row.as_object_mut() {
        map.insert("tenant_name", db.tenants.get(&offer.tenant_uuid).map(|t| t.name.clone()).to_json());
        map.insert("within_budget", Json::Bool(within_budget(request, offer)));
    }
    row
}

fn money(price: Option<f64>, currency: Option<&str>) -> String {
    match price {
        // 70 rather than 70.0, 12.5 as it is.
        Some(price) if price.fract() == 0.0 && price.abs() < 1e15 => {
            format!("{} {}", price as i64, currency.unwrap_or(DEFAULT_CURRENCY))
        }
        Some(price) => format!("{price} {}", currency.unwrap_or(DEFAULT_CURRENCY)),
        None => "no charge".to_string(),
    }
}

/// Stores the offer of a tenant for a request that asks for offers. A
/// tenant has one open offer per request: a new one replaces the old.
pub fn post_offer(
    db: &mut Db,
    request_uuid: &str,
    spec: &Json,
    user: Option<&User>,
    now: Timestamp,
) -> Result<Offer, ApiError> {
    let request =
        db.requests.get(request_uuid).cloned().ok_or_else(|| ApiError::not_found("there is no such request"))?;
    if request.allocation != "offers" {
        return Err(ApiError::bad_request("this request goes to whoever reserves it first; it takes no offers"));
    }
    if request.status != RequestStatus::Pending {
        return Err(ApiError::bad_request(format!(
            "the request is {}; offers are taken only while it is pending",
            request.status
        )));
    }
    let tenant_uuid = text_of(spec, "tenant_uuid")
        .and_then(finales_core::crypto::normalize_uuid)
        .ok_or_else(|| ApiError::invalid(&["body", "tenant_uuid"], "name the tenant that makes the offer"))?;
    let tenant = db
        .tenants
        .get(&tenant_uuid)
        .filter(|t| t.is_active)
        .cloned()
        .ok_or_else(|| ApiError::bad_request("there is no such active tenant"))?;
    if user.is_some_and(|u| !tenant.may_act(u)) {
        return Err(ApiError::forbidden(format!("you are not a member of the tenant {}", tenant.name)));
    }
    if tenant.methods_for(&request.quantity, &request.methods).is_empty() {
        return Err(ApiError::bad_request(format!(
            "{} does not offer {} by any of the requested methods",
            tenant.name, request.quantity
        )));
    }
    let price =
        match spec.get("price") {
            None | Some(Json::Null) => None,
            Some(Json::Str(text)) if text.trim().is_empty() => None,
            Some(value) => Some(number(value).filter(|p| p.is_finite() && *p >= 0.0).ok_or_else(|| {
                ApiError::invalid(&["body", "price"], "give the price as a number that is not negative")
            })?),
        };
    let wanted = request.budget.as_ref().and_then(|b| b.str_at("currency"));
    let currency = currency_of(text_of(spec, "currency").or(wanted))?;
    if wanted.is_some_and(|w| w != currency) {
        return Err(ApiError::invalid(
            &["body", "currency"],
            format!("give the price in {}, the currency of the budget", wanted.unwrap_or_default()),
        ));
    }
    let note = text_of(spec, "note").map(|n| n.chars().take(500).collect::<String>());
    let offer = Offer {
        id: uuid7(now),
        request_uuid: request.uuid.clone(),
        tenant_uuid: tenant.uuid.clone(),
        price,
        currency: price.map(|_| currency),
        expected_at: time_of(spec, "expected_at")?,
        note,
        status: "open".to_string(),
        created_at: now.to_rfc3339(),
        created_by: user.map(|u| u.username.clone()),
    };
    let earlier: Vec<String> = db
        .offers
        .iter()
        .filter(|o| o.request_uuid == request.uuid && o.tenant_uuid == tenant.uuid && o.status == "open")
        .map(|o| o.id.clone())
        .collect();
    for id in earlier {
        db.offers.update(&id, |o| o.status = "withdrawn".to_string());
    }
    db.offers.put(offer.clone());
    // Prices stay between the tenant and the requester until one is accepted.
    broker::annotate_request(db, &request.uuid, format!("{} made an offer", tenant.name), now);
    Ok(offer)
}

pub fn withdraw_offer(db: &mut Db, id: &str, user: &User, now: Timestamp) -> Result<(), ApiError> {
    let offer = db.offers.get(id).cloned().ok_or_else(|| ApiError::not_found("there is no such offer"))?;
    let tenant = db.tenants.get(&offer.tenant_uuid).cloned();
    if !user.is_admin() && !tenant.as_ref().is_some_and(|t| t.may_act(user)) {
        return Err(ApiError::forbidden("only the tenant that made an offer can withdraw it"));
    }
    if offer.status != "open" {
        return Err(ApiError::bad_request(format!("the offer is {} and cannot be withdrawn", offer.status)));
    }
    db.offers.update(id, |o| o.status = "withdrawn".to_string());
    let name = tenant.map_or_else(|| "A tenant".to_string(), |t| t.name);
    broker::annotate_request(db, &offer.request_uuid, format!("{name} withdrew its offer"), now);
    Ok(())
}

/// The offer the request's rule picks among the open ones within the
/// budget, if any.
pub fn choose(db: &Db, request: &Request) -> Option<Offer> {
    let mut candidates: Vec<&Offer> =
        offers_of(db, &request.uuid).into_iter().filter(|o| o.status == "open" && within_budget(request, o)).collect();
    let price = |o: &Offer| o.price.unwrap_or(0.0);
    // No stated time sorts after every stated one.
    let time = |o: &Offer| o.expected_at.clone().unwrap_or_else(|| "~".to_string());
    match request.award.as_str() {
        "cheapest" => candidates.sort_by(|a, b| {
            price(a).total_cmp(&price(b)).then(time(a).cmp(&time(b))).then(a.created_at.cmp(&b.created_at))
        }),
        "earliest" => candidates.sort_by(|a, b| {
            time(a).cmp(&time(b)).then(price(a).total_cmp(&price(b))).then(a.created_at.cmp(&b.created_at))
        }),
        _ => return None,
    }
    candidates.first().map(|o| (*o).clone())
}

/// Whether the broker may pick an offer for this request now: it asks for
/// offers, names a rule, and its bidding window (if it has one) is over.
pub fn ready_to_award(request: &Request, now: Timestamp) -> bool {
    request.status == RequestStatus::Pending
        && request.allocation == "offers"
        && request.award != "manual"
        && request.offers_until.as_deref().and_then(Timestamp::parse).is_none_or(|until| until <= now)
}

/// Requests whose bidding window has just closed.
pub fn windows_closed(db: &Db, now: Timestamp) -> Vec<String> {
    db.requests.iter().filter(|r| r.offers_until.is_some() && ready_to_award(r, now)).map(|r| r.uuid.clone()).collect()
}

/// Notes on a request that its window closed without an acceptable offer;
/// from then on the first acceptable offer is taken.
pub fn window_closed_empty(db: &mut Db, request_uuid: &str, now: Timestamp) {
    db.requests.update(request_uuid, |r| r.offers_until = None);
    let message = "The time for offers is over and none could be accepted; the first acceptable offer will be taken";
    broker::annotate_request(db, request_uuid, message.to_string(), now);
}

/// Accepts an offer: the request is reserved for the tenant that made it
/// and the other open offers are declined.
pub fn accept(
    db: &mut Db,
    request_uuid: &str,
    offer_id: &str,
    by: Option<&str>,
    now: Timestamp,
) -> Result<Offer, ApiError> {
    let request =
        db.requests.get(request_uuid).cloned().ok_or_else(|| ApiError::not_found("there is no such request"))?;
    if request.status != RequestStatus::Pending || request.allocation != "offers" {
        return Err(ApiError::bad_request(format!(
            "the request is {} and cannot be awarded; only a pending request that asks for offers can",
            request.status
        )));
    }
    let offer = db
        .offers
        .get(offer_id)
        .filter(|o| o.request_uuid == request.uuid)
        .cloned()
        .ok_or_else(|| ApiError::not_found("there is no such offer for this request"))?;
    if offer.status != "open" {
        return Err(ApiError::bad_request(format!("the offer is {} and cannot be accepted", offer.status)));
    }
    let tenant = db.tenants.get(&offer.tenant_uuid).map_or_else(|| offer.tenant_uuid.clone(), |t| t.name.clone());
    let others: Vec<String> = offers_of(db, &request.uuid)
        .into_iter()
        .filter(|o| o.status == "open" && o.id != offer.id)
        .map(|o| o.id.clone())
        .collect();
    for id in others {
        db.offers.update(&id, |o| o.status = "declined".to_string());
    }
    db.offers.update(&offer.id, |o| o.status = "accepted".to_string());
    let mut message = format!("Awarded to {tenant} for {}", money(offer.price, offer.currency.as_deref()));
    if let Some(expected) = &offer.expected_at {
        message.push_str(&format!(", result expected {expected}"));
    }
    let awarded = obj! {
        "offer" => offer.id,
        "tenant_uuid" => offer.tenant_uuid,
        "price" => offer.price,
        "currency" => offer.currency,
        "expected_at" => offer.expected_at,
        "at" => now.to_rfc3339(),
        "by" => by,
    };
    db.requests.update(&request.uuid, |r| {
        r.status = RequestStatus::Reserved;
        r.awarded = Some(awarded);
        r.served_by = Some(offer.tenant_uuid.clone());
        if let Some(expected) = &offer.expected_at {
            r.schedule = Some(obj! {
                "tenant_uuid" => offer.tenant_uuid,
                "expected_at" => expected,
                "updated_at" => now.to_rfc3339(),
                "updated_by" => by,
            });
        }
        r.status_log.push(StatusEntry {
            status: RequestStatus::Reserved.as_str().to_string(),
            message: Some(message),
            at: now.to_rfc3339(),
            by: by.map(str::to_string),
        });
    });
    Ok(db.offers.get(&offer.id).cloned().unwrap_or(offer))
}

/// Undoes an award when the request goes back to pending: the accepted
/// offer counts as withdrawn and the declined ones are open again.
pub fn release(db: &mut Db, request_uuid: &str) {
    let ids: Vec<(String, String)> =
        offers_of(db, request_uuid).into_iter().map(|o| (o.id.clone(), o.status.clone())).collect();
    for (id, status) in ids {
        let next = match status.as_str() {
            "accepted" => "withdrawn",
            "declined" => "open",
            _ => continue,
        };
        db.offers.update(&id, |o| o.status = next.to_string());
    }
    db.requests.update(request_uuid, |r| {
        r.awarded = None;
        r.served_by = None;
        r.assignee = None;
        r.schedule = None;
    });
}

/// Declines what is still open when a request is retracted.
pub fn close(db: &mut Db, request_uuid: &str) {
    let ids: Vec<String> =
        offers_of(db, request_uuid).into_iter().filter(|o| o.status == "open").map(|o| o.id.clone()).collect();
    for id in ids {
        db.offers.update(&id, |o| o.status = "declined".to_string());
    }
}

/// Who may accept an offer for `request`: administrators, the members of
/// the tenant that asked, and for a request of a process whoever started
/// that process.
pub fn may_award(db: &Db, request: &Request, user: &User) -> bool {
    if user.is_admin() {
        return true;
    }
    match db.tenants.get(&request.tenant_uuid) {
        Some(tenant) if tenant.kind == "engine" => request
            .origin
            .as_ref()
            .and_then(|o| db.instances.get(&o.instance))
            .is_some_and(|i| i.started_by.as_deref() == Some(user.username.as_str())),
        Some(tenant) => tenant.may_act(user),
        None => request.posted_by.as_deref() == Some(user.username.as_str()),
    }
}

// ---------------------------------------------------------------- schedule

fn describe_schedule(schedule: &Map) -> String {
    let text = |key: &str| schedule.get(key).and_then(Json::as_str);
    let mut parts = Vec::new();
    match (text("resource"), text("booked_from"), text("booked_until")) {
        (resource, Some(from), until) => {
            let mut booked = format!("Booked {}from {from}", resource.map(|r| format!("{r} ")).unwrap_or_default());
            if let Some(until) = until {
                booked.push_str(&format!(" to {until}"));
            }
            parts.push(booked);
        }
        (Some(resource), None, _) => parts.push(format!("Resource: {resource}")),
        _ => {}
    }
    if let Some(expected) = text("expected_at") {
        parts.push(format!("result expected {expected}"));
    }
    if let Some(note) = text("note") {
        parts.push(note.to_string());
    }
    if parts.is_empty() {
        "The schedule was cleared".to_string()
    } else {
        parts.join("; ")
    }
}

/// Records what `tenant_uuid` has booked for a request and when it expects
/// the result. Keys that are left out stay as they are; `null` or empty
/// text clears one.
pub fn set_schedule(
    db: &mut Db,
    request_uuid: &str,
    tenant_uuid: &str,
    fields: &Json,
    by: Option<&str>,
    now: Timestamp,
) -> Result<Json, ApiError> {
    let request =
        db.requests.get(request_uuid).cloned().ok_or_else(|| ApiError::not_found("there is no such request"))?;
    if !matches!(request.status, RequestStatus::Pending | RequestStatus::Reserved) {
        return Err(ApiError::bad_request(format!(
            "the request is {} and its schedule can no longer change",
            request.status
        )));
    }
    if let Some(serving) = request.served_by.as_deref().filter(|s| *s != tenant_uuid) {
        let name = db.tenants.get(serving).map_or(serving, |t| t.name.as_str());
        return Err(ApiError::forbidden(format!("the request is with {name}; only they can say when it will be done")));
    }
    let mut schedule = request.schedule.as_ref().and_then(Json::as_object).cloned().unwrap_or_default();
    for key in ["booked_from", "booked_until", "expected_at"] {
        match fields.get(key) {
            None => {}
            Some(Json::Null) => {
                schedule.remove(key);
            }
            Some(Json::Str(text)) if text.trim().is_empty() => {
                schedule.remove(key);
            }
            Some(_) => {
                let time = time_of(fields, key)?
                    .ok_or_else(|| ApiError::invalid(&["body", key], "give the time as in 2026-12-01T09:00:00Z"))?;
                schedule.insert(key, Json::from(time));
            }
        }
    }
    for key in ["resource", "booking_ref", "note"] {
        match fields.get(key) {
            None => {}
            Some(Json::Str(text)) if !text.trim().is_empty() => {
                schedule.insert(key, Json::from(text.trim().chars().take(300).collect::<String>()));
            }
            Some(Json::Null | Json::Str(_)) => {
                schedule.remove(key);
            }
            Some(_) => return Err(ApiError::invalid(&["body", key], "text is required")),
        }
    }
    let time = |key: &str| schedule.get(key).and_then(Json::as_str).and_then(Timestamp::parse);
    if let (Some(from), Some(until)) = (time("booked_from"), time("booked_until")) {
        if until < from {
            return Err(ApiError::invalid(&["body", "booked_until"], "the booking cannot end before it starts"));
        }
    }
    let message = describe_schedule(&schedule);
    schedule.insert("tenant_uuid", Json::from(tenant_uuid));
    schedule.insert("updated_at", Json::from(now.to_rfc3339()));
    schedule.insert("updated_by", by.to_json());
    let stored = Json::Obj(schedule);
    db.requests.update(&request.uuid, |r| {
        r.schedule = Some(stored.clone());
        if r.status == RequestStatus::Reserved && r.served_by.is_none() {
            r.served_by = Some(tenant_uuid.to_string());
        }
        r.status_log.push(StatusEntry {
            status: r.status.as_str().to_string(),
            message: Some(message),
            at: now.to_rfc3339(),
            by: by.map(str::to_string),
        });
    });
    Ok(stored)
}

/// What a tenant has taken on and when: the requests it serves or has
/// served, soonest first, then what is done. What it has merely made an
/// offer for is shown to its own people only (`own`).
pub fn sheet(db: &Db, tenant_uuid: &str, own: bool) -> Json {
    let names = crate::api::tenant_names(db);
    let mut rows: Vec<(bool, String, Json)> = Vec::new();
    for request in db.requests.iter() {
        let result = broker::results_of(db, &request.uuid).into_iter().find(|r| r.tenant_uuid == tenant_uuid);
        let offer = offers_of(db, &request.uuid)
            .into_iter()
            .rfind(|o| own && o.tenant_uuid == tenant_uuid && o.status == "open");
        let serving = request.served_by.as_deref() == Some(tenant_uuid)
            || request.schedule.as_ref().and_then(|s| s.str_at("tenant_uuid")) == Some(tenant_uuid);
        let open = matches!(request.status, RequestStatus::Pending | RequestStatus::Reserved);
        if !(result.is_some() || (open && (serving || offer.is_some()))) {
            continue;
        }
        let schedule = request.schedule.as_ref();
        let when = schedule
            .and_then(|s| s.str_at("booked_from").or_else(|| s.str_at("expected_at")))
            .unwrap_or(request.ctime.as_str())
            .to_string();
        let done = result.is_some() || !open;
        rows.push((
            done,
            if done { result.map_or(request.ctime.clone(), |r| r.ctime.clone()) } else { when },
            obj! {
                "request" => request.uuid,
                "quantity" => request.quantity,
                "methods" => request.methods,
                "status" => request.status,
                "ctime" => request.ctime,
                "asked_by" => names.get(request.tenant_uuid.as_str()).copied(),
                "origin" => request.origin,
                "priority" => request.priority,
                "needed_by" => request.needed_by,
                "budget" => request.budget,
                "awarded" => request.awarded,
                "offer" => offer.map(|o| o.to_json()),
                "schedule" => request.schedule,
                "instance" => request.handler,
                "state" => if result.is_some() { "done" } else if serving { "serving" } else { "offered" },
                "result" => result.map(|r| r.uuid.clone()),
                "resolved_at" => result.map(|r| r.ctime.clone()),
            },
        ));
    }
    // What is open by when it is due; what is done newest first, after it.
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| if a.0 { b.1.cmp(&a.1) } else { a.1.cmp(&b.1) }));
    rows.truncate(300);
    Json::Arr(rows.into_iter().map(|(_, _, row)| row).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_are_read_from_bodies_and_task_headers() {
        let now = Timestamp::parse("2026-12-01T09:00:00Z").unwrap();
        assert_eq!(Terms::from_json(&obj! { "quantity" => "density" }, now).unwrap(), Terms::default());

        let asked = obj! { "priority" => "Urgent", "budget" => "250", "currency" => "credits", "award" => "cheapest", "offers_for" => "PT10M" };
        let terms = Terms::from_json(&asked, now).unwrap();
        assert_eq!(terms.priority, "urgent");
        assert_eq!(terms.budget, Some(obj! { "amount" => 250.0, "currency" => "credits" }));
        assert_eq!((terms.allocation.as_str(), terms.award.as_str()), ("offers", "cheapest"));
        assert_eq!(terms.offers_until.as_deref(), Some("2026-12-01T09:10:00.000000+00:00"));

        // A budget alone does not change who may take the request.
        let terms = Terms::from_json(&obj! { "budget" => obj! { "amount" => 40, "currency" => "EUR" } }, now).unwrap();
        assert_eq!((terms.allocation.as_str(), terms.offers_until), ("first", None));
        // Without a rule there is nothing for a window to trigger.
        let terms = Terms::from_json(&obj! { "allocation" => "offers", "offers_for" => "PT1H" }, now).unwrap();
        assert_eq!((terms.award.as_str(), terms.offers_until), ("manual", None));

        for bad in [
            obj! { "priority" => "asap" },
            obj! { "budget" => -1 },
            obj! { "budget" => "a lot" },
            obj! { "needed_by" => "next week" },
            obj! { "award" => "nicest" },
            obj! { "offers_for" => "ten minutes" },
        ] {
            assert_eq!(Terms::from_json(&bad, now).unwrap_err().status, 422, "{bad}");
        }
    }

    #[test]
    fn priorities_rank_in_order() {
        let mut names = vec!["high", "low", "urgent", "normal", "unknown"];
        names.sort_by_key(|n| std::cmp::Reverse(priority_rank(n)));
        assert_eq!(names, ["urgent", "high", "normal", "unknown", "low"]);
    }
}
