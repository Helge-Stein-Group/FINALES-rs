//! The record of a run: everything needed to understand what a process
//! instance did, to archive it elsewhere, and to replay it.
//!
//! A record holds the process as it was deployed, the forms as they were
//! shown, the schemas of the capabilities that were asked for, the data
//! the instance started with, every request with its results, every form
//! submission, the history, and the same for each process it called.

use crate::broker;
use crate::entities::User;
use crate::store::Db;
use finales_core::{obj, Json, Map, Timestamp, ToJson};

pub const FORMAT: &str = "finales-record/1";
const MAX_DEPTH: usize = 16;

/// Notes and files attached to `(kind, id)`.
pub fn journal(db: &Db, kind: &str, id: &str) -> Json {
    journal_for(db, kind, id, None)
}

/// [`journal`] as `viewer` may see it: what is attached to nothing
/// (`none`) is shown to its author and to administrators only. Whether
/// the viewer may see the target itself is for the caller to check.
pub fn journal_for(db: &Db, kind: &str, id: &str, viewer: Option<&User>) -> Json {
    let loose = kind == "none";
    let own = |author: &str| match viewer {
        Some(user) if loose => user.is_admin() || author == user.username,
        _ => true,
    };
    let files = |kind: &str, id: &str| -> Vec<Json> {
        db.attachments
            .iter()
            .filter(|a| a.target_kind == kind && a.target_id == id && (kind == "note" || own(&a.created_by)))
            .map(|a| a.to_json())
            .collect()
    };
    let notes: Vec<Json> = db
        .notes
        .iter()
        .filter(|n| n.target_kind == kind && n.target_id == id && own(&n.created_by))
        .map(|n| {
            let mut row = n.to_json();
            if let Some(map) = row.as_object_mut() {
                map.insert("attachments", Json::Arr(files("note", &n.id)));
            }
            row
        })
        .collect();
    obj! { "notes" => Json::Arr(notes), "attachments" => Json::Arr(files(kind, id)) }
}

/// The variables an instance started with, from the first entry of its
/// history.
pub fn start_variables(db: &Db, key: &str) -> Map {
    db.audit
        .prefix(&format!("{key}:"))
        .find(|a| a.kind == "instance_started")
        .and_then(|a| a.detail.get("variables").and_then(Json::as_object).cloned())
        .unwrap_or_default()
}

/// The complete record of the instance `key` and of the processes it
/// called, as `viewer` may see it: offers that were not accepted are in it
/// only for whoever could have accepted them (`None`: for everyone).
pub fn instance_record(db: &Db, key: &str, viewer: Option<&User>) -> Option<Json> {
    let mut record = build(db, key, 0, viewer)?;
    if let Some(map) = record.as_object_mut() {
        let mut head = Map::new();
        head.insert("format", Json::from(FORMAT));
        head.insert("exported_at", Json::from(Timestamp::now().to_rfc3339()));
        head.insert("software", Json::from(concat!("finales-rs ", env!("CARGO_PKG_VERSION"))));
        head.merge(map);
        *map = head;
    }
    Some(record)
}

fn build(db: &Db, key: &str, depth: usize, viewer: Option<&User>) -> Option<Json> {
    let instance = db.instances.get(key)?;
    // The runs of other tenants' processes are in the record only for
    // whoever may look at them.
    if depth > 0 && viewer.is_some_and(|user| !crate::access::may_read_instance(db, user, instance)) {
        return None;
    }
    let definition = db.definitions.get(&instance.definition_key);
    let history: Vec<Json> = db.audit.prefix(&format!("{key}:")).map(|a| a.to_json()).collect();

    let mut capabilities = Map::new();
    let mut requests = Vec::new();
    for request in db
        .requests
        .iter()
        .filter(|r| r.origin.as_ref().is_some_and(|o| o.instance == key) || r.handler.as_deref() == Some(key))
    {
        for method in &request.methods {
            let name = format!("{}/{}", request.quantity, method);
            if capabilities.contains_key(&name) {
                continue;
            }
            let found = broker::find_capability(db, &request.quantity, method)
                .or_else(|| db.capabilities.iter().find(|c| c.quantity == request.quantity && c.method == *method));
            if let Some(capability) = found {
                capabilities.insert(name, broker::capability_info(capability));
            }
        }
        let results: Vec<Json> = broker::results_of(db, &request.uuid).into_iter().map(|r| r.to_json()).collect();
        let asked = request.handler.as_deref() != Some(key);
        let mut row = request.to_json();
        if let Some(map) = row.as_object_mut() {
            map.insert("role", Json::from(if asked { "asked" } else { "answered" }));
            map.insert("tenant_name", db.tenants.get(&request.tenant_uuid).map(|t| t.name.clone()).to_json());
            let serving = request.served_by.as_ref().and_then(|uuid| db.tenants.get(uuid));
            map.insert("served_by_name", serving.map(|t| t.name.clone()).to_json());
            let offers: Vec<Json> = crate::market::visible_offers(db, request, viewer)
                .into_iter()
                .map(|o| crate::market::offer_json(db, request, o))
                .collect();
            map.insert("offers", Json::Arr(offers));
            map.insert("results", Json::Arr(results));
            map.insert("journal", journal(db, "request", &request.uuid));
            // What the tenant that answered did to get there, if it served
            // the request with a process of its own.
            if asked && depth < MAX_DEPTH {
                if let Some(served) =
                    request.handler.as_deref().and_then(|handler| build(db, handler, depth + 1, viewer))
                {
                    map.insert("served_by_run", served);
                }
            }
        }
        requests.push(row);
    }

    let tasks: Vec<Json> = db
        .tasks
        .iter()
        .filter(|t| t.instance == key)
        .map(|t| {
            let mut row = t.to_json();
            if let Some(map) = row.as_object_mut() {
                map.insert("journal", journal(db, "task", &t.key));
                let files: Vec<Json> = db
                    .attachments
                    .iter()
                    .filter(|a| a.target_kind == "form" && a.target_id == t.key)
                    .map(|a| a.to_json())
                    .collect();
                map.insert("form_files", Json::Arr(files));
            }
            row
        })
        .collect();
    let incidents: Vec<Json> = db.incidents.iter().filter(|i| i.instance == key).map(|i| i.to_json()).collect();
    let children: Vec<Json> = if depth >= MAX_DEPTH {
        Vec::new()
    } else {
        db.instances
            .iter()
            .filter(|i| i.parent.as_ref().is_some_and(|p| p.instance == key))
            .filter_map(|i| build(db, &i.key, depth + 1, viewer))
            .collect()
    };

    Some(obj! {
        "instance" => obj! {
            "key" => instance.key,
            "process_id" => instance.process_id,
            "version" => instance.version,
            "state" => instance.state,
            "business_key" => instance.business_key,
            "started_by" => instance.started_by,
            "started_at" => instance.started_at,
            "ended_at" => instance.ended_at,
            "parent" => instance.parent.as_ref().map(|p| p.instance.clone()),
            "trigger_request" => instance.trigger_request,
            "replay_of" => db.replays.get(key).map(|r| r.source.clone()),
        },
        "start_variables" => Json::Obj(start_variables(db, key)),
        "variables" => Json::Obj(instance.variables.clone()),
        "definition" => definition.map(|d| obj! {
            "key" => d.key, "process_id" => d.process_id, "version" => d.version, "name" => d.name,
            "deployed_at" => d.deployed_at, "deployed_by" => d.deployed_by, "provides" => d.provides, "xml" => d.xml,
        }),
        "capabilities" => Json::Obj(capabilities),
        "history" => Json::Arr(history),
        "requests" => Json::Arr(requests),
        "tasks" => Json::Arr(tasks),
        "incidents" => Json::Arr(incidents),
        "journal" => journal(db, "instance", key),
        "children" => Json::Arr(children),
    })
}
