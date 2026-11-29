//! The tenant loop.
//!
//! A port of `Tenant` in FINALES2's `tenants/referenceTenant.py`: poll the
//! pending requests, pick those this tenant can serve, reserve one, run the
//! method, post the result. A method is a closure from the request to the
//! result data.
//!
//! Differences from the Python reference:
//!
//! * It signs in once and reuses the token, instead of before every call.
//! * It checks the request parameters against the limitations (see
//!   [`crate::limits`]); upstream leaves that as a to-do.
//! * When a method fails, the request is set back to `pending` as upstream
//!   does, but the loop keeps running and leaves that one request alone for
//!   the rest of the session instead of stopping.
//! * On a finales-rs server a method may carry a quote ([`Tenant::quote`]).
//!   The tenant then makes offers for requests that ask for them and
//!   serves those it is awarded. A FINALES2 server has no such requests.

use crate::client::{Client, ClientError};
use crate::limits;
use finales_core::{obj, Json, Timestamp};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// A request this tenant can serve, narrowed to the matching method.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingRequest {
    pub uuid: String,
    pub ctime: String,
    pub quantity: String,
    /// The method chosen among the acceptable ones.
    pub method: String,
    /// The parameters given for that method.
    pub parameters: Json,
    pub requesting_tenant: String,
}

/// What a tenant asks for serving a request that is given by offers.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Quote {
    pub price: Option<f64>,
    /// Left out, the price is in the currency of the request's budget.
    pub currency: Option<String>,
    /// How long from now until the result can be expected.
    pub lead_time: Option<Duration>,
    pub note: Option<String>,
}

type Run = Box<dyn FnMut(&PendingRequest) -> Result<Json, String> + Send>;
type QuoteFor = Box<dyn Fn(&PendingRequest) -> Option<Quote> + Send>;

struct Method {
    quantity: String,
    name: String,
    limitations: Json,
    run: Run,
    quote: Option<QuoteFor>,
}

pub struct Tenant {
    pub name: String,
    /// The id the server administrator assigned on registration.
    pub tenant_uuid: String,
    pub contact_person: String,
    /// The rule by which this tenant picks the next of several requests
    /// waiting for it: `priority` (the default), `fifo`, `lifo`, `price`,
    /// `deadline`, `random` or `select`. It is advertised with the
    /// registration, and a finales-rs server lists the pending requests
    /// in that order. With `select` the order means nothing: look at
    /// [`Tenant::queue`] and choose.
    pub prioritisation: String,
    /// Pause between two looks at the pending requests.
    pub sleep: Duration,
    /// Instead of pausing, wait for the server to say that requests
    /// changed, and look at once. Takes the delay between a request and
    /// its tenant from up to [`Tenant::sleep`] down to milliseconds.
    /// Against a server without that (FINALES2) the tenant pauses as
    /// before.
    pub wake: bool,
    /// The last change of the server this tenant has seen.
    seen: u64,
    /// Set once the server turns out not to say when requests change.
    no_wake: bool,
    /// When to stop [`Tenant::run`]; `None` runs until the process ends
    /// or [`Tenant::stop`] is set.
    pub end_run_time: Option<Timestamp>,
    /// Set to `true` (from any thread) to end [`Tenant::run`].
    pub stop: Arc<AtomicBool>,
    pub client: Client,
    methods: Vec<Method>,
    queue: Vec<PendingRequest>,
    failed: BTreeSet<String>,
    /// Set once the server turns out to know no offers (FINALES2).
    no_market: bool,
    /// Called with a line of progress; prints to stdout by default.
    pub log: Box<dyn FnMut(&str) + Send>,
}

impl Tenant {
    pub fn new(name: &str, client: Client) -> Tenant {
        let label = name.to_string();
        Tenant {
            name: name.to_string(),
            tenant_uuid: String::new(),
            contact_person: client.username().to_string(),
            prioritisation: "priority".to_string(),
            sleep: Duration::from_secs(1),
            wake: false,
            seen: 0,
            no_wake: false,
            end_run_time: None,
            stop: Arc::new(AtomicBool::new(false)),
            client,
            methods: Vec::new(),
            queue: Vec::new(),
            failed: BTreeSet::new(),
            no_market: false,
            log: Box::new(move |line| println!("[{label}] {line}")),
        }
    }

    /// Adds a method this tenant offers for `quantity`. `limitations`
    /// states which parameters it can serve (`[]` for no restriction).
    pub fn method(
        mut self,
        quantity: &str,
        name: &str,
        limitations: Json,
        run: impl FnMut(&PendingRequest) -> Result<Json, String> + Send + 'static,
    ) -> Tenant {
        self.methods.push(Method {
            quantity: quantity.to_string(),
            name: name.to_string(),
            limitations,
            run: Box::new(run),
            quote: None,
        });
        self
    }

    /// Lets the method `name` of `quantity` take part where a request asks
    /// for offers: `quote` states the price and lead time for a request,
    /// or `None` to stay out of it.
    pub fn quote(
        mut self,
        quantity: &str,
        name: &str,
        quote: impl Fn(&PendingRequest) -> Option<Quote> + Send + 'static,
    ) -> Tenant {
        if let Some(method) = self.methods.iter_mut().find(|m| m.quantity == quantity && m.name == name) {
            method.quote = Some(Box::new(quote));
        }
        self
    }

    /// The document to hand to the server administrator for registration
    /// (`finales db add tenant`), like `tenant_object_to_json` upstream.
    pub fn registration(&self) -> Json {
        let limitations: Vec<Json> = self
            .methods
            .iter()
            .map(|m| obj! { "quantity" => m.quantity, "method" => m.name, "limitations" => m.limitations })
            .collect();
        obj! {
            "name" => self.name, "limitations" => Json::Arr(limitations), "contact_person" => self.contact_person,
            "prioritisation" => self.prioritisation,
        }
    }

    /// Runs the method registered for the quantity and method of `request`
    /// without talking to a server. `None` when this tenant does not offer
    /// it.
    pub fn try_method(&mut self, request: &PendingRequest) -> Option<Result<Json, String>> {
        let method = self.methods.iter_mut().find(|m| m.quantity == request.quantity && m.name == request.method)?;
        Some((method.run)(request))
    }

    /// Picks the method of this tenant that can serve `request`, if any.
    fn matching(&self, request: &Json) -> Option<PendingRequest> {
        let body = &request["request"];
        let quantity = body.str_at("quantity")?;
        let uuid = request.str_at("uuid")?;
        for wanted in body["methods"].as_array()?.iter().filter_map(Json::as_str) {
            let Some(method) = self.methods.iter().find(|m| m.quantity == quantity && m.name == wanted) else {
                continue;
            };
            let parameters = &body["parameters"][wanted];
            if limits::permits(&method.limitations, parameters) {
                return Some(PendingRequest {
                    uuid: uuid.to_string(),
                    ctime: request.str_at("ctime").unwrap_or_default().to_string(),
                    quantity: quantity.to_string(),
                    method: wanted.to_string(),
                    parameters: parameters.clone(),
                    requesting_tenant: body.str_at("tenant_uuid").unwrap_or_default().to_string(),
                });
            }
        }
        None
    }

    /// Rebuilds the queue from the server's pending requests, so that it
    /// never holds a request another tenant has taken in the meantime.
    /// The requests found at the last [`Tenant::update_queue`], in the
    /// order the server listed them.
    pub fn queue(&self) -> &[PendingRequest] {
        &self.queue
    }

    pub fn update_queue(&mut self) -> Result<usize, ClientError> {
        // Naming the tenant asks a finales-rs server for the order this
        // tenant advertises. FINALES2 ignores it.
        let named = [("tenant_uuid", self.tenant_uuid.as_str())];
        let pending = self.client.get("/pending_requests/", if self.tenant_uuid.is_empty() { &[] } else { &named })?;
        self.queue = pending
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|request| self.matching(request))
            .filter(|request| !self.failed.contains(&request.uuid))
            .collect();
        Ok(self.queue.len())
    }

    pub fn change_status(&self, request: &str, status: &str, message: &str) -> Result<(), ClientError> {
        let path = format!("/requests/{}/update_status/", crate::client::segment(request));
        let query = [("request_id", request), ("new_status", status), ("status_change_message", message)];
        self.client.post_query(&path, &query).map(|_| ())
    }

    /// Posts a request of this tenant's own and returns its id.
    pub fn post_request(&self, quantity: &str, methods: &[&str], parameters: &Json) -> Result<String, ClientError> {
        let body = crate::client::request_body(quantity, methods, parameters, &self.tenant_uuid);
        let id = self.client.post("/requests/", &body)?;
        id.as_str()
            .map(str::to_string)
            .ok_or_else(|| ClientError::Protocol("the server did not return a request id".into()))
    }

    /// The first result posted for a request, or `None` while there is none.
    pub fn result_of(&self, request: &str) -> Result<Option<Json>, ClientError> {
        let value = self.client.get(&format!("/results_requested/{}", crate::client::segment(request)), &[])?;
        Ok(Some(value).filter(|v| !v.is_null()))
    }

    /// What this tenant asks for serving `request`, if it quotes for it.
    pub fn quote_for(&self, request: &PendingRequest) -> Option<Quote> {
        self.methods
            .iter()
            .find(|m| m.quantity == request.quantity && m.name == request.method)
            .and_then(|m| m.quote.as_ref())
            .and_then(|quote| quote(request))
    }

    /// Makes offers for the requests that ask for them and returns one
    /// that was awarded to this tenant and waits to be served, if any.
    fn market(&mut self) -> Result<Option<PendingRequest>, ClientError> {
        if self.no_market || self.tenant_uuid.is_empty() || self.methods.iter().all(|m| m.quote.is_none()) {
            return Ok(None);
        }
        let market = match self.client.get("/api/v1/market", &[("tenant_uuid", self.tenant_uuid.as_str())]) {
            Ok(market) => market,
            Err(ClientError::Http { status: 404 | 405, .. }) => {
                self.no_market = true;
                return Ok(None);
            }
            Err(other) => return Err(other),
        };
        for request in market["open"].as_array().into_iter().flatten().filter(|r| r["my_offer"].is_null()) {
            let Some(matched) = self.matching(request) else { continue };
            let Some(quote) = self.quote_for(&matched) else { continue };
            let expected = quote.lead_time.map(|lead| Timestamp::now().plus_secs(lead.as_secs() as i64).to_rfc3339());
            let offer = obj! {
                "tenant_uuid" => self.tenant_uuid,
                "price" => quote.price,
                "currency" => quote.currency,
                "expected_at" => expected,
                "note" => quote.note,
            };
            match self
                .client
                .post(&format!("/api/v1/requests/{}/offers", crate::client::segment(&matched.uuid)), &offer)
            {
                Ok(_) => (self.log)(&format!("made an offer for request {}", matched.uuid)),
                // Awarded or withdrawn in the meantime, or the currency does not fit.
                Err(ClientError::Http { status: 400 | 422, detail }) => {
                    (self.log)(&format!("no offer for request {}: {detail}", matched.uuid));
                    self.failed.insert(matched.uuid.clone());
                }
                Err(other) => return Err(other),
            }
        }
        let awarded = market["awarded"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|request| self.matching(request))
            .find(|request| !self.failed.contains(&request.uuid));
        Ok(awarded)
    }

    /// Serves a request awarded to this tenant, else the oldest request in
    /// the queue. Returns the request id, or `None` when there was nothing
    /// to do.
    pub fn run_once(&mut self) -> Result<Option<String>, ClientError> {
        let request = match self.market()? {
            Some(awarded) => awarded,
            None => {
                self.update_queue()?;
                let Some(request) = self.queue.first().cloned() else { return Ok(None) };
                let reserved = format!("Reserved for {}.", self.client.username());
                match self.change_status(&request.uuid, "reserved", &reserved) {
                    Ok(()) => {}
                    // Someone else was quicker, or the request was withdrawn.
                    Err(ClientError::Http { status: 400, .. }) => return Ok(None),
                    Err(other) => return Err(other),
                }
                request
            }
        };
        (self.log)(&format!("running {}/{} for request {}", request.quantity, request.method, request.uuid));
        let outcome =
            self.try_method(&request).unwrap_or_else(|| Err("the method is no longer registered".to_string()));
        let posted = outcome.and_then(|data| {
            let mut parameters = finales_core::Map::new();
            parameters.insert(request.method.as_str(), request.parameters.clone());
            let result = obj! {
                "data" => data,
                "quantity" => request.quantity,
                "method" => vec![request.method.clone()],
                "parameters" => Json::Obj(parameters),
                "tenant_uuid" => self.tenant_uuid,
                "request_uuid" => request.uuid,
            };
            self.client.post("/results/", &result).map_err(|e| e.to_string())
        });
        match posted {
            Ok(_) => {
                (self.log)(&format!("posted the result for request {}", request.uuid));
                Ok(Some(request.uuid))
            }
            Err(message) => {
                (self.log)(&format!("request {} failed: {message}", request.uuid));
                self.failed.insert(request.uuid.clone());
                let note = format!("Processing of request {} failed: {message}", request.uuid);
                let _ = self.change_status(&request.uuid, "pending", &note);
                Ok(None)
            }
        }
    }

    /// The id of the active tenant registered under this tenant's name, if
    /// there is one. Sets [`Tenant::tenant_uuid`] when found.
    pub fn find_registration(&mut self) -> Result<Option<String>, ClientError> {
        let tenants = self.client.get("/tenants/", &[])?;
        let found = tenants
            .as_array()
            .into_iter()
            .flatten()
            .find(|t| t.str_at("name") == Some(self.name.as_str()) && t["is_active"] != Json::Bool(false))
            .and_then(|t| t.str_at("tenant_uuid").or_else(|| t.str_at("uuid")))
            .map(str::to_string);
        if let Some(uuid) = &found {
            self.tenant_uuid = uuid.clone();
        }
        Ok(found)
    }

    /// Registers this tenant with a finales-rs server and restricts acting
    /// for it to the account it signs in with. `administrator` must be
    /// signed in as an administrator. FINALES2 servers have no such
    /// endpoint; there the server administrator runs `finales db add
    /// tenant` with [`Tenant::registration`].
    pub fn register_with(&mut self, administrator: &Client) -> Result<String, ClientError> {
        let mut document = self.registration();
        if let Some(map) = document.as_object_mut() {
            map.insert("members", Json::Arr(vec![Json::from(self.client.username())]));
        }
        let created = administrator.post("/api/v1/tenants", &document)?;
        let uuid = created
            .str_at("uuid")
            .ok_or_else(|| ClientError::Protocol("the server did not return the tenant id".into()))?
            .to_string();
        self.tenant_uuid = uuid.clone();
        Ok(uuid)
    }

    /// Runs until [`Tenant::end_run_time`] or until [`Tenant::stop`] is set.
    /// Connection problems are logged and retried, so a tenant survives a
    /// server restart.
    pub fn run(&mut self) {
        let mut last_error = String::new();
        while !self.stop.load(Ordering::Relaxed) && self.end_run_time.is_none_or(|end| Timestamp::now() < end) {
            match self.run_once() {
                // Something was served: look for more straight away.
                Ok(Some(_)) => {
                    last_error.clear();
                    continue;
                }
                Ok(None) => last_error.clear(),
                Err(error) => {
                    // Say it once, not on every poll while the server is away.
                    let message = error.to_string();
                    if message != last_error {
                        (self.log)(&message);
                        last_error = message;
                    }
                }
            }
            self.pause();
        }
    }

    /// Between two looks: until the server says that requests changed, if
    /// it does that and the tenant asked for it; otherwise for
    /// [`Tenant::sleep`].
    fn pause(&mut self) {
        if self.wake && !self.no_wake {
            // Short waits, so that `stop` and `end_run_time` are noticed.
            match self.client.changes(self.seen, Duration::from_secs(5), "requests,offers") {
                Ok(seen) => {
                    self.seen = seen;
                    return;
                }
                Err(ClientError::Http { status: 404, .. }) => self.no_wake = true,
                Err(_) => {}
            }
        }
        std::thread::sleep(self.sleep);
    }

    /// Has the tenant woken by the server instead of asking in a loop; see
    /// [`Tenant::wake`].
    pub fn woken_by_server(mut self) -> Tenant {
        self.wake = true;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tenant() -> Tenant {
        let client = Client::new("http://127.0.0.1:1", "robot", "pw").unwrap();
        Tenant::new("Test rig", client)
            .method(
                "density",
                "vibrating_tube_densimetry",
                Json::parse(r#"[{"temperature": [{"min": 280, "max": 320}]}]"#).unwrap(),
                |_| Ok(Json::object()),
            )
            .method("viscosity", "rolling_ball", Json::Arr(vec![]), |_| Ok(Json::object()))
    }

    fn pending(quantity: &str, methods: &[&str], temperature: f64) -> Json {
        let parameters: finales_core::Map =
            methods.iter().map(|m| (m.to_string(), obj! { "temperature" => temperature })).collect();
        obj! {
            "uuid" => "r-1", "ctime" => "t", "status" => "pending",
            "request" => obj! { "quantity" => quantity, "methods" => methods.to_vec(), "parameters" => Json::Obj(parameters), "tenant_uuid" => "other" },
        }
    }

    #[test]
    fn registration_document() {
        let doc = tenant().registration();
        assert_eq!(doc["name"], Json::from("Test rig"));
        assert_eq!(doc["contact_person"], Json::from("robot"));
        assert_eq!(doc["limitations"][0]["method"], Json::from("vibrating_tube_densimetry"));
        assert_eq!(doc["limitations"][1]["limitations"], Json::Arr(vec![]));
    }

    #[test]
    fn requests_are_matched_by_quantity_method_and_limitations() {
        let t = tenant();
        let hit =
            t.matching(&pending("density", &["molecular_dynamics", "vibrating_tube_densimetry"], 298.15)).unwrap();
        assert_eq!(hit.method, "vibrating_tube_densimetry");
        assert_eq!(hit.parameters["temperature"], Json::Float(298.15));
        assert!(t.matching(&pending("density", &["vibrating_tube_densimetry"], 400.0)).is_none(), "outside the limits");
        assert!(t.matching(&pending("density", &["molecular_dynamics"], 298.15)).is_none(), "method not offered");
        assert!(t.matching(&pending("conductivity", &["vibrating_tube_densimetry"], 298.15)).is_none());
        assert!(t.matching(&pending("viscosity", &["rolling_ball"], 1e6)).is_some(), "no limitations");
    }
}
