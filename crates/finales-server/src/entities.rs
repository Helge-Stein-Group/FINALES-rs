//! The records the server stores.
//!
//! The first group mirrors the tables of FINALES2 (`quantity`, `tenant`,
//! `request`, `result` and their status logs, plus the user table). The
//! second group belongs to the process layer.

use crate::store::Entity;
use finales_bpmn::engine::Instance;
use finales_core::{json_enum, json_struct, Json};

json_enum! {
    /// As in FINALES2. `resolved` and `unsolicited` are set by the server
    /// only.
    pub enum RequestStatus {
        Pending = "pending",
        Reserved = "reserved",
        Resolved = "resolved",
        Retracted = "retracted",
        Unsolicited = "unsolicited",
    }
}

json_enum! {
    pub enum ResultStatus { Original = "original", Deleted = "deleted", Amended = "amended" }
}

json_struct! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct User {
        pub username: String,
        pub uuid: String,
        pub password_hash: String,
        pub usergroups: Vec<String> = Vec::new(),
        pub active: bool = true,
        pub created_at: String,
        pub updated_at: String,
        /// Tokens issued before this time (seconds) are refused.
        pub tokens_valid_from: i64 = 0,
        /// Counts "sign out everywhere", password changes and
        /// deactivations. A token carries the number it was issued under
        /// and is refused once the account has moved on; unlike the time
        /// above this also tells apart what happens within one second.
        pub token_generation: u64 = 0,
    }
}

impl User {
    /// Makes every token issued to this user so far invalid.
    pub fn revoke_tokens(&mut self, now_secs: i64) {
        self.tokens_valid_from = self.tokens_valid_from.max(now_secs);
        self.token_generation += 1;
    }

    pub fn is_admin(&self) -> bool {
        self.usergroups.iter().any(|g| g == "admin")
    }

    /// The user as shown to clients: never includes the password hash,
    /// nor the groups that stand for tenant membership.
    pub fn public(&self) -> Json {
        let groups: Vec<&String> = self.usergroups.iter().filter(|g| !g.starts_with("tenant:")).collect();
        finales_core::obj! {
            "username" => self.username,
            "uuid" => self.uuid,
            "usergroups" => groups,
            "active" => self.active,
            "created_at" => self.created_at,
        }
    }
}

json_struct! {
    /// A provider of capabilities: an instrument, a simulation, a person or
    /// team, or (kind `engine`) the process engine itself.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Tenant {
        pub uuid: String,
        pub name: String,
        /// List of `{quantity, method, limitations}` as in FINALES2.
        pub limitations: Json,
        pub contact_person: String,
        pub is_active: bool = true,
        /// Users allowed to act for this tenant. Empty means any signed-in
        /// user may, which is how FINALES2 behaves.
        pub members: Vec<String> = Vec::new(),
        /// `external` for a tenant that runs elsewhere, `human` for one
        /// whose requests people answer in the web interface, `engine` for
        /// the built-in tenant of the process engine.
        pub kind: String = "external".to_string(),
        pub load_time: String,
        /// What the people of a human tenant should do, by
        /// `"<quantity>/<method>"` (or `"*"` for all).
        pub instructions: Json = Json::object(),
        /// For a human tenant: the form its people answer a request with,
        /// by `"<quantity>/<method>"`. Without one, the form is made from
        /// the capability's result schema.
        pub forms: Json = Json::object(),
        /// For a human tenant: the process that serves a capability, by
        /// `"<quantity>/<method>"`. A request then starts an instance of
        /// it in the tenant's name: the tenant's internal workflow.
        pub workflows: Json = Json::object(),
        /// The rule by which this tenant picks the next of several
        /// requests waiting for it, advertised to whoever asks: see
        /// `market::PRIORITISATIONS`.
        pub prioritisation: String = "priority".to_string(),
    }
}

impl Tenant {
    /// The (quantity, method) pairs this tenant lists limitations for.
    pub fn provides(&self) -> Vec<(&str, &str)> {
        self.limitations
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| Some((l.str_at("quantity")?, l.str_at("method")?)))
            .collect()
    }

    pub fn may_act(&self, user: &User) -> bool {
        self.members.is_empty() || user.is_admin() || self.members.contains(&user.username)
    }

    /// The group name that stands for "the members of this tenant" on a
    /// user task. Users carry it while they are members.
    pub fn group(&self) -> String {
        format!("tenant:{}", self.uuid)
    }

    /// The methods of `quantity` among `methods` that this tenant offers.
    pub fn methods_for<'a>(&'a self, quantity: &str, methods: &[String]) -> Vec<&'a str> {
        self.provides()
            .into_iter()
            .filter(|(q, m)| *q == quantity && methods.iter().any(|x| x == m))
            .map(|(_, m)| m)
            .collect()
    }

    /// The process a human tenant serves `quantity`/`method` with, if any.
    pub fn workflow_for(&self, quantity: &str, method: &str) -> Option<&str> {
        if self.kind != "human" {
            return None;
        }
        self.workflows.str_at(&format!("{quantity}/{method}")).filter(|id| !id.is_empty())
    }

    /// The form a human tenant answers `quantity`/`method` with, if any.
    pub fn form_for(&self, quantity: &str, method: &str) -> Option<&str> {
        if self.kind != "human" {
            return None;
        }
        self.forms.str_at(&format!("{quantity}/{method}")).filter(|id| !id.is_empty())
    }
}

json_struct! {
    /// A row of the FINALES2 `quantity` table: one method for one quantity.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Capability {
        pub uuid: String,
        pub quantity: String,
        pub method: String,
        pub json_schema_specifications: Json,
        pub json_schema_result_output: Json,
        pub is_active: bool = true,
        pub load_time: String,
    }
}

json_struct! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct StatusEntry {
        pub status: String,
        pub message: Option<String>,
        pub at: String,
        pub by: Option<String>,
    }
}

json_struct! {
    /// The process element that posted a request and waits for its result.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Origin {
        pub instance: String,
        pub token: u64,
        pub element: String,
        pub process_id: String,
    }
}

json_struct! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct Request {
        pub uuid: String,
        pub quantity: String,
        pub methods: Vec<String>,
        /// Parameters per method: `{method: {...}}`.
        pub parameters: Json,
        pub tenant_uuid: String,
        pub status: RequestStatus,
        pub ctime: String,
        pub status_log: Vec<StatusEntry> = Vec::new(),
        pub origin: Option<Origin>,
        /// The process instance that is providing this request.
        pub handler: Option<String>,
        pub posted_by: Option<String>,
        /// `low`, `normal`, `high` or `urgent`: tenants see urgent
        /// requests first.
        pub priority: String = "normal".to_string(),
        /// The most the requester will pay: `{amount, currency}`.
        pub budget: Option<Json> = None,
        /// When the requester needs the result.
        pub needed_by: Option<String> = None,
        /// `first`: whoever reserves the request serves it, as in
        /// FINALES2. `offers`: tenants make offers and one is awarded it.
        pub allocation: String = "first".to_string(),
        /// How an offer is chosen: `manual`, `cheapest` or `earliest`.
        pub award: String = "manual".to_string(),
        /// Until when offers are collected before one is chosen.
        pub offers_until: Option<String> = None,
        /// The accepted offer:
        /// `{offer, tenant_uuid, price, currency, expected_at, at, by}`.
        pub awarded: Option<Json> = None,
        /// The tenant that has taken the request on, where the server
        /// knows it (FINALES2 reservations do not say).
        pub served_by: Option<String> = None,
        /// The member of a human tenant who has taken it.
        pub assignee: Option<String> = None,
        /// What the serving tenant has booked and when it expects to be
        /// done: `{tenant_uuid, resource, booked_from, booked_until,
        /// expected_at, note, updated_at, updated_by}`.
        pub schedule: Option<Json> = None,
        /// The quality of service asked for: `standard`,
        /// `critical_latency` or `large_files`.
        pub qos: String = "standard".to_string(),
    }
}

json_struct! {
    /// What a tenant asks for serving a request that is allocated by
    /// offers.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Offer {
        pub id: String,
        pub request_uuid: String,
        pub tenant_uuid: String,
        pub price: Option<f64> = None,
        pub currency: Option<String> = None,
        pub expected_at: Option<String> = None,
        pub note: Option<String> = None,
        /// `open`, `accepted`, `declined` or `withdrawn`.
        pub status: String = "open".to_string(),
        pub created_at: String,
        pub created_by: Option<String> = None,
    }
}

json_struct! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct ResultRecord {
        pub uuid: String,
        pub request_uuid: String,
        pub quantity: String,
        pub method: String,
        pub parameters: Json,
        pub data: Json,
        pub tenant_uuid: String,
        pub status: ResultStatus,
        pub ctime: String,
        pub status_log: Vec<StatusEntry> = Vec::new(),
        pub posted_by: Option<String>,
        /// Ways the data deviates from the output schema; only ever
        /// non-empty when result validation is set to `warn`.
        pub schema_violations: Vec<String> = Vec::new(),
    }
}

json_struct! {
    /// A form-js document that user tasks and start events refer to.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Form {
        pub id: String,
        pub name: String,
        pub schema: Json,
        pub version: u32 = 1,
        pub updated_at: String,
        pub updated_by: Option<String>,
        /// Who stored the form first. Forms from before this was recorded
        /// have none.
        pub created_by: Option<String> = None,
    }
}

json_struct! {
    /// A BPMN file being worked on in the modeler. Saving never fails on
    /// model problems; deploying does.
    #[derive(Clone, Debug, PartialEq)]
    pub struct ModelDraft {
        pub id: String,
        pub process_id: String,
        pub name: String,
        pub xml: String,
        pub updated_at: String,
        pub updated_by: Option<String>,
        pub deployed_version: Option<u32>,
        /// SHA-256 of the XML that was last deployed.
        pub deployed_hash: Option<String>,
        /// Who made the draft.
        pub created_by: Option<String> = None,
    }
}

json_struct! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct CapabilityRef {
        pub quantity: String,
        pub method: String,
    }
}

json_struct! {
    /// A deployed, immutable version of a process.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Definition {
        pub key: String,
        pub process_id: String,
        pub version: u32,
        pub name: Option<String>,
        pub xml: String,
        pub deployed_at: String,
        pub deployed_by: Option<String>,
        pub model_id: Option<String>,
        /// The capability instances of this process provide, if any.
        pub provides: Option<CapabilityRef>,
        pub warnings: Vec<String> = Vec::new(),
    }
}

json_enum! {
    pub enum TaskState { Created = "created", Completed = "completed", Canceled = "canceled" }
}

json_struct! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct UserTask {
        pub key: String,
        pub instance: String,
        pub definition: String,
        pub process_id: String,
        pub element: String,
        pub name: String,
        pub token: u64,
        pub form_id: Option<String>,
        /// The form as it was when the task was created.
        pub form: Option<Json>,
        pub assignee: Option<String>,
        pub candidate_groups: Vec<String> = Vec::new(),
        pub candidate_users: Vec<String> = Vec::new(),
        pub due_date: Option<String>,
        pub state: TaskState,
        pub created_at: String,
        pub completed_at: Option<String>,
        pub completed_by: Option<String>,
        pub submitted: Option<Json>,
    }
}

impl UserTask {
    /// Whether `user` may see and work on this task.
    pub fn visible_to(&self, user: &User) -> bool {
        if user.is_admin() || self.assignee.as_deref() == Some(user.username.as_str()) {
            return true;
        }
        let unrestricted = self.candidate_groups.is_empty() && self.candidate_users.is_empty();
        if self.assignee.is_some() {
            // Assigned to someone else: visible to their fellow candidates.
            return !unrestricted && self.is_candidate(user);
        }
        unrestricted || self.is_candidate(user)
    }

    pub fn is_candidate(&self, user: &User) -> bool {
        self.candidate_users.contains(&user.username)
            || self.candidate_groups.iter().any(|g| user.usergroups.contains(g))
    }
}

json_struct! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct Incident {
        pub key: String,
        pub instance: String,
        pub definition: String,
        pub process_id: String,
        pub element: String,
        pub element_name: String,
        pub token: u64,
        pub message: String,
        pub created_at: String,
        pub resolved_at: Option<String>,
    }
}

json_struct! {
    /// One entry of a process instance's history.
    #[derive(Clone, Debug, PartialEq)]
    pub struct AuditRecord {
        /// `<instance>:<sequence>`, so that an instance's history is a key
        /// range.
        pub id: String,
        pub instance: String,
        pub seq: u64,
        pub at: String,
        pub kind: String,
        pub element: Option<String>,
        pub token: Option<u64>,
        pub detail: Json,
    }
}

json_struct! {
    /// A file someone attached: a photo, a voice memo, a document. The
    /// bytes live in the blob store under `sha256`.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Attachment {
        pub id: String,
        pub filename: String,
        pub content_type: String,
        pub size: u64,
        pub sha256: String,
        /// What it belongs to: `task`, `instance`, `request`, `note`,
        /// `form` (a file field of a form) or `none`.
        pub target_kind: String,
        pub target_id: String,
        pub caption: Option<String>,
        pub created_by: String,
        pub created_at: String,
    }
}

json_struct! {
    /// A written note about a task, an instance or a request, or on its own.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Note {
        pub id: String,
        pub text: String,
        pub target_kind: String,
        pub target_id: String,
        pub created_by: String,
        pub created_at: String,
    }
}

json_struct! {
    /// Marks a process instance as a replay of another one: its requests,
    /// tasks, messages and timers are answered from the record of `source`.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Replay {
        /// The replaying instance.
        pub instance: String,
        /// The instance whose record is replayed.
        pub source: String,
        /// The replay this belongs to (its own key for the outermost one).
        pub root: String,
        /// Tokens that have an answer queued.
        pub pending: Vec<u64> = Vec::new(),
        /// How many recorded outcomes each element has used up.
        pub cursors: Json = Json::object(),
        pub outcome: Option<Json>,
        pub created_at: String,
        pub created_by: Option<String>,
    }
}

json_struct! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct MetaEntry {
        pub key: String,
        pub value: Json,
    }
}

macro_rules! entity {
    ($ty:ty, $table:literal, $key:ident) => {
        impl Entity for $ty {
            const TABLE: &'static str = $table;
            fn key(&self) -> String {
                self.$key.clone()
            }
        }
    };
}

entity!(User, "users", username);
entity!(Tenant, "tenants", uuid);
entity!(Capability, "capabilities", uuid);
entity!(Request, "requests", uuid);
entity!(ResultRecord, "results", uuid);
entity!(Form, "forms", id);
entity!(ModelDraft, "models", id);
entity!(Definition, "definitions", key);
entity!(Instance, "instances", key);
entity!(UserTask, "tasks", key);
entity!(Incident, "incidents", key);
entity!(AuditRecord, "audit", id);
entity!(MetaEntry, "meta", key);
entity!(Attachment, "attachments", id);
entity!(Note, "notes", id);
entity!(Replay, "replays", instance);
entity!(Offer, "offers", id);
