//! Export for NOMAD, the research data infrastructure of FAIRmat.
//!
//! The export is one upload (a ZIP file) in NOMAD's own formats:
//!
//! * `finales.schema.archive.json`: a schema package. Besides fixed sections
//!   for requests, results, processes, instances, tasks and notes it holds
//!   sections *generated from the JSON Schemas of the capabilities*, so that
//!   parameters and result data arrive in NOMAD as typed quantities with
//!   their units, not as opaque text.
//! * one `*.archive.json` entry for each exported object, with `workflow2`
//!   sections that tie a process instance to the requests, tasks and called
//!   processes it consisted of;
//! * the raw material: the BPMN files, the forms, the capability schemas,
//!   the attachments, and for every instance its complete record
//!   (`*.record.json`, see [`crate::record`]).
//!
//! Nothing is left out silently: whatever has no typed place in NOMAD's
//! data model is still in the upload as JSON, referenced from an entry.
//! Attachments are the one exception, because an archive is built in
//! memory: a file above [`Limits::max_file_bytes`], and any file once the
//! archive holds [`Limits::max_total_bytes`], is not copied. Each such file
//! is named, with its size and SHA-256, in `finales-export.json` and in
//! the README of the upload.
//!
//! An export is made in two steps, so that the store is not locked while
//! files are read: [`prepare`] writes the entries from the rows of the
//! store and notes which files belong to them; [`Prepared::finish`] then
//! reads those files and needs the store no more.
//!
//! The formats follow NOMAD's documentation (YAML schema packages, archive
//! files, custom workflows). This module has not been run against a NOMAD
//! installation; `docs/nomad-export.md` says what to check on a first upload.

use crate::blobs::Blobs;
use crate::broker;
use crate::entities::*;
use crate::record;
use crate::store::Db;
use finales_bpmn::engine::Instance;
use finales_core::schema;
use finales_core::zip::ZipWriter;
use finales_core::{obj, Json, Map, Timestamp, ToJson};
use std::collections::{BTreeMap, BTreeSet};

pub const SCHEMA_FILE: &str = "finales.schema.archive.json";
const ENTRY_DATA: &str = "nomad.datamodel.data.EntryData";
const TASK_REFERENCE: &str = "nomad.datamodel.metainfo.workflow.TaskReference";

/// How much of the attachments an export takes along.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// A larger attachment is left out and listed.
    pub max_file_bytes: u64,
    /// Attachments are added until the archive holds this much. Must stay
    /// well below the 4 GiB an archive can hold at all.
    pub max_total_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_file_bytes: 256 * 1024 * 1024, max_total_bytes: 1024 * 1024 * 1024 }
    }
}

/// An attachment that is to be copied into the archive.
struct Pending {
    path: String,
    sha256: String,
    id: String,
    filename: String,
}

#[derive(Clone, Debug, Default)]
pub struct Scope {
    /// Process instances to export, with everything they touched.
    pub instances: Vec<String>,
    /// Requests to export, with their results.
    pub requests: Vec<String>,
    /// Everything the server holds.
    pub all: bool,
    /// Write units into the generated schema. NOMAD refuses a schema with a
    /// unit it does not know; turn this off if that happens.
    pub units: bool,
    /// On whose behalf the export is made. Offers that were not accepted
    /// are exported only for whoever could have accepted them. `None` is
    /// the installation itself, which exports everything.
    pub viewer: Option<User>,
}

fn section_ref(name: &str) -> String {
    format!("../upload/raw/{SCHEMA_FILE}#{name}")
}

fn entry_ref(path: &str, section: &str) -> String {
    format!("../upload/archive/mainfile/{path}#/{section}")
}

/// `conductivity`, `two_electrode` → `ConductivityTwoElectrode`.
fn camel(parts: &[&str]) -> String {
    let mut out = String::new();
    for part in parts.iter().flat_map(|p| p.split(|c: char| !c.is_ascii_alphanumeric())).filter(|p| !p.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    if out.starts_with(|c: char| c.is_ascii_digit()) || out.is_empty() {
        out.insert(0, 'X');
    }
    out
}

fn identifier(name: &str) -> String {
    let mut out: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if out.starts_with(|c: char| c.is_ascii_digit()) || out.is_empty() {
        out.insert(0, '_');
    }
    out
}

fn safe_file_name(name: &str) -> String {
    let cleaned: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn quantity(kind: &str, description: &str) -> Json {
    let mut q = obj! { "type" => kind };
    if !description.is_empty() {
        if let Some(map) = q.as_object_mut() {
            map.insert("description", Json::from(description));
        }
    }
    q
}

fn list_quantity(kind: &str, description: &str) -> Json {
    let mut q = quantity(kind, description);
    if let Some(map) = q.as_object_mut() {
        map.insert("shape", Json::Arr(vec![Json::from("*")]));
    }
    q
}

/// A quantity holding the path of a file of the upload.
fn file_quantity(description: &str) -> Json {
    let mut q = quantity("str", description);
    if let Some(map) = q.as_object_mut() {
        map.insert("m_annotations", obj! { "eln" => obj! { "component" => "FileEditQuantity" } });
    }
    q
}

// ------------------------------------------------- JSON Schema → sections

/// How a property of a JSON object is written into a NOMAD section.
#[derive(Clone, Debug)]
enum Plan {
    /// A quantity that takes the value as it is.
    Value,
    /// A quantity of type `str` that takes the value as JSON text.
    Text,
    /// A sub-section.
    Section(String),
    /// A repeating sub-section.
    Sections(String),
    /// An object with free keys: a repeating sub-section of key and value.
    Entries(Box<Plan>),
}

#[derive(Default)]
struct Package {
    sections: Map,
    /// The JSON Schema each generated section was made from.
    origin: BTreeMap<String, String>,
    /// Per section: JSON property name → (name in NOMAD, how to write it).
    plans: BTreeMap<String, Vec<(String, String, Plan)>>,
    units: bool,
}

/// Follows `$ref`, one-element `allOf` and `anyOf [T, null]`. Returns the
/// schema and, if it was reached through a reference, the name it has
/// among the definitions.
fn resolve<'a>(schema: &'a Json, root: &'a Json) -> (&'a Json, Option<&'a str>) {
    let mut current = schema;
    let mut name = None;
    for _ in 0..24 {
        if let Some(target) = current.str_at("$ref") {
            let Some(found) = schema::resolve_ref(root, target) else { break };
            name = target.rsplit('/').next();
            current = found;
        } else if let Some([only]) = current.get("allOf").and_then(Json::as_array).map(Vec::as_slice) {
            current = only;
        } else if let Some(options) = current.get("anyOf").and_then(Json::as_array) {
            let real: Vec<&Json> = options.iter().filter(|o| o.str_at("type") != Some("null")).collect();
            match real.as_slice() {
                [only] if options.len() > 1 => current = only,
                _ => break,
            }
        } else {
            break;
        }
    }
    (current, name)
}

fn scalar_type(schema: &Json) -> Option<&'static str> {
    match schema.str_at("type")? {
        "string" => Some("str"),
        "number" => Some("np.float64"),
        "integer" => Some("int"),
        "boolean" => Some("bool"),
        _ => None,
    }
}

impl Package {
    /// The section for an object schema, generated on first use.
    fn section(&mut self, wanted: &str, schema: &Json, root: &Json) -> String {
        let canonical = schema.to_compact();
        let mut name = wanted.to_string();
        let mut attempt = 1;
        // The same name for a different shape (two versions of a
        // capability, say) gets a number.
        while self.origin.get(&name).is_some_and(|known| *known != canonical) {
            attempt += 1;
            name = format!("{wanted}{attempt}");
        }
        if self.origin.contains_key(&name) {
            return name;
        }
        self.origin.insert(name.clone(), canonical);
        self.plans.insert(name.clone(), Vec::new());

        let (mut quantities, mut sub_sections, mut plan) = (Map::new(), Map::new(), Vec::new());
        let empty = Map::new();
        for (property, raw) in schema.get("properties").and_then(Json::as_object).unwrap_or(&empty).iter() {
            let field = identifier(property);
            let description =
                raw.str_at("description").unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
            let unit = raw.str_at("unit").or_else(|| raw.str_at("units")).filter(|u| !u.is_empty() && self.units);
            let how = self.property(&name, &field, raw, root, &description, unit, &mut quantities, &mut sub_sections);
            plan.push((property.to_string(), field, how));
        }
        let mut definition = Map::new();
        if let Some(text) = schema.str_at("description") {
            definition.insert("description", Json::from(text.split_whitespace().collect::<Vec<_>>().join(" ")));
        }
        if !quantities.is_empty() {
            definition.insert("quantities", Json::Obj(quantities));
        }
        if !sub_sections.is_empty() {
            definition.insert("sub_sections", Json::Obj(sub_sections));
        }
        self.sections.insert(name.as_str(), Json::Obj(definition));
        self.plans.insert(name.clone(), plan);
        name
    }

    #[allow(clippy::too_many_arguments)]
    fn property(
        &mut self,
        owner: &str,
        field: &str,
        raw: &Json,
        root: &Json,
        description: &str,
        unit: Option<&str>,
        quantities: &mut Map,
        sub_sections: &mut Map,
    ) -> Plan {
        let (schema, referenced) = resolve(raw, root);
        let nested_name = || referenced.map(|n| camel(&[n])).unwrap_or_else(|| camel(&[owner, field]));
        let mut add = |kind: &str, shape: Option<Vec<Json>>| {
            let mut q = quantity(kind, description);
            if let Some(map) = q.as_object_mut() {
                if let Some(shape) = shape {
                    map.insert("shape", Json::Arr(shape));
                }
                if let (Some(unit), true) = (unit, kind == "np.float64" || kind == "int") {
                    map.insert("unit", Json::from(unit));
                }
            }
            quantities.insert(field, q);
        };
        if let Some(kind) = scalar_type(schema) {
            add(kind, None);
            return Plan::Value;
        }
        match schema.str_at("type") {
            Some("array") => {
                if let Some(parts) = schema.get("prefixItems").and_then(Json::as_array) {
                    // A tuple of equal scalars: a fixed-length array.
                    let kinds: Vec<Option<&str>> = parts.iter().map(|p| scalar_type(resolve(p, root).0)).collect();
                    if let Some(Some(kind)) = kinds.first().filter(|first| kinds.iter().all(|k| k == *first)) {
                        add(kind, Some(vec![Json::Int(parts.len() as i64)]));
                        return Plan::Value;
                    }
                } else if let Some(items) = schema.get("items") {
                    let (item, item_name) = resolve(items, root);
                    if let Some(kind) = scalar_type(item) {
                        add(kind, Some(vec![Json::from("*")]));
                        return Plan::Value;
                    }
                    let inner = item.get("items").map(|i| resolve(i, root).0).and_then(scalar_type);
                    if let (Some("array"), Some(kind)) = (item.str_at("type"), inner) {
                        add(kind, Some(vec![Json::from("*"), Json::from("*")]));
                        return Plan::Value;
                    }
                    if item.get("properties").is_some() {
                        let wanted = item_name.map(|n| camel(&[n])).unwrap_or_else(|| camel(&[owner, field, "item"]));
                        let section = self.section(&wanted, item, root);
                        sub_sections.insert(field, obj! { "section" => section, "repeats" => true });
                        return Plan::Sections(section);
                    }
                }
            }
            Some("object") if schema.get("properties").is_some() => {
                let section = self.section(&nested_name(), schema, root);
                sub_sections.insert(field, obj! { "section" => section });
                return Plan::Section(section);
            }
            Some("object") => {
                if let Some(values @ Json::Obj(_)) = schema.get("additionalProperties") {
                    // Free keys: one sub-section per key.
                    let entry = camel(&[owner, field, "entry"]);
                    let (mut entry_quantities, mut entry_sections) = (Map::new(), Map::new());
                    entry_quantities.insert("key", quantity("str", "The key of this entry."));
                    let value = self.property(
                        &entry,
                        "value",
                        values,
                        root,
                        "",
                        unit,
                        &mut entry_quantities,
                        &mut entry_sections,
                    );
                    let mut definition = Map::new();
                    definition.insert("quantities", Json::Obj(entry_quantities));
                    if !entry_sections.is_empty() {
                        definition.insert("sub_sections", Json::Obj(entry_sections));
                    }
                    self.sections.insert(entry.as_str(), Json::Obj(definition));
                    sub_sections.insert(field, obj! { "section" => entry, "repeats" => true });
                    return Plan::Entries(Box::new(value));
                }
            }
            _ => {}
        }
        // Anything else is kept word for word, as JSON.
        add("str", None);
        Plan::Text
    }

    /// Writes `value` the way the section `name` was generated.
    fn convert(&self, name: &str, value: &Json) -> Json {
        let mut out = Map::new();
        let Some(plan) = self.plans.get(name) else { return Json::Obj(out) };
        for (property, field, how) in plan {
            let Some(item) = value.get(property).filter(|v| !v.is_null()) else { continue };
            out.insert(field.as_str(), self.convert_one(how, item));
        }
        Json::Obj(out)
    }

    fn convert_one(&self, how: &Plan, item: &Json) -> Json {
        match how {
            Plan::Value => item.clone(),
            Plan::Text => Json::from(match item {
                Json::Str(text) => text.clone(),
                other => other.to_compact(),
            }),
            Plan::Section(section) => self.convert(section, item),
            Plan::Sections(section) => {
                Json::Arr(item.as_array().into_iter().flatten().map(|entry| self.convert(section, entry)).collect())
            }
            Plan::Entries(value) => Json::Arr(
                item.as_object()
                    .into_iter()
                    .flat_map(Map::iter)
                    .map(|(key, entry)| obj! { "key" => key, "value" => self.convert_one(value, entry) })
                    .collect(),
            ),
        }
    }

    fn fixed(&mut self) {
        let entry = |quantities: Json, sub_sections: Option<Json>, description: &str| {
            let mut definition =
                obj! { "description" => description, "base_sections" => vec![ENTRY_DATA], "quantities" => quantities };
            if let (Some(subs), Some(map)) = (sub_sections, definition.as_object_mut()) {
                map.insert("sub_sections", subs);
            }
            definition
        };
        let text = |d: &str| quantity("str", d);
        let time = |d: &str| quantity("Datetime", d);
        self.sections.insert(
            "FinalesStatusEntry",
            obj! { "quantities" => obj! {
                "status" => text(""), "message" => text(""), "at" => time(""), "by" => text("The account that made the change."),
            } },
        );
        self.sections.insert(
            "FinalesHistoryEntry",
            obj! { "quantities" => obj! {
                "seq" => quantity("int", "Position in the history of the instance."), "at" => time(""),
                "kind" => text("What happened: activated, completed, flow, waiting, incident, ..."),
                "element" => text("The id of the BPMN element."), "element_name" => text(""),
                "token" => quantity("int", ""), "detail" => text("Further data of the entry, as JSON."),
            } },
        );
        self.sections.insert(
            "FinalesOffer",
            obj! { "quantities" => obj! {
                "tenant" => text("The tenant that made the offer."), "tenant_uuid" => text(""),
                "price" => quantity("np.float64", "What the tenant asks for serving the request."), "currency" => text(""),
                "expected" => time("When the tenant expects to have the result."), "note" => text(""),
                "status" => text("open, accepted, declined or withdrawn."), "posted" => time(""), "posted_by" => text(""),
            } },
        );
        self.sections.insert(
            "FinalesRequest",
            entry(
                obj! {
                    "priority" => text("low, normal, high or urgent."),
                    "needed_by" => time("When the requester needs the result."),
                    "budget" => quantity("np.float64", "The most the requester pays."), "budget_currency" => text(""),
                    "allocation" => text("first: whoever reserves the request serves it. offers: tenants make offers and one is accepted."),
                    "award_rule" => text("How an offer is chosen: manual, cheapest or earliest."),
                    "served_by" => text("The tenant that took the request on."), "served_by_uuid" => text(""),
                    "price" => quantity("np.float64", "The price of the accepted offer."), "price_currency" => text(""),
                    "booked_resource" => text("The instrument, room or person the serving tenant booked."),
                    "booked_from" => time(""), "booked_until" => time(""),
                    "booking_reference" => text("The booking system's id of the reservation."),
                    "expected" => time("When the serving tenant expects to have the result."),
                    "schedule_note" => text(""),
                    "uuid" => text(""), "quantity" => text("The quantity that was asked for."),
                    "methods" => list_quantity("str", "The methods the requester accepts."),
                    "status" => text("pending, reserved, resolved, retracted or unsolicited."), "posted" => time(""),
                    "tenant" => text("The tenant that asked."), "tenant_uuid" => text(""), "posted_by" => text("The account that posted the request."),
                    "process_instance" => text("The process instance that asked, if a process did."),
                    "process_element" => text("The BPMN element that asked."),
                    "answered_by_instance" => text("The process instance that answered, if a process did."),
                    "parameters_json" => text("The parameters for every acceptable method, exactly as posted."),
                },
                Some(obj! {
                    "status_log" => obj! { "section" => "FinalesStatusEntry", "repeats" => true },
                    "offers" => obj! { "section" => "FinalesOffer", "repeats" => true },
                }),
                "A FINALES request: a tenant asks for a quantity, to be determined by one of the named methods.",
            ),
        );
        self.sections.insert(
            "FinalesResult",
            entry(
                obj! {
                    "uuid" => text(""), "request_uuid" => text(""), "quantity" => text(""), "method" => text("The method that was used."),
                    "status" => text("original, amended or deleted."), "posted" => time(""),
                    "tenant" => text("The tenant that answered."), "tenant_uuid" => text(""), "posted_by" => text(""),
                    "data_json" => text("The result data exactly as posted."),
                    "schema_violations" => list_quantity("str", "Where the data deviates from the output schema of the capability, if it does."),
                },
                Some(obj! { "status_log" => obj! { "section" => "FinalesStatusEntry", "repeats" => true } }),
                "A FINALES result: what a tenant determined for a request.",
            ),
        );
        self.sections.insert(
            "FinalesProcessDefinition",
            entry(
                obj! {
                    "process_id" => text(""), "version" => quantity("int", ""), "name" => text(""), "notes" => text(""),
                    "deployed" => time(""), "deployed_by" => text(""),
                    "provides_quantity" => text("The quantity instances of this process provide, if any."), "provides_method" => text(""),
                    "bpmn_file" => file_quantity("The process as BPMN 2.0 XML with Zeebe extension elements."),
                },
                None,
                "A deployed version of a process (BPMN 2.0).",
            ),
        );
        self.sections.insert(
            "FinalesProcessInstance",
            entry(
                obj! {
                    "key" => text(""), "process_id" => text(""), "version" => quantity("int", ""), "state" => text("active, completed or canceled."),
                    "reference" => text("The reference the instance was started with."), "started_by" => text(""),
                    "started" => time(""), "ended" => time(""), "parent_instance" => text("The instance that called this one."),
                    "trigger_request" => text("The request this instance answers."), "replay_of" => text("The instance this one replays."),
                    "start_variables" => text("The variables the instance started with, as JSON."),
                    "variables" => text("The variables at the time of export, as JSON."),
                    "definition_file" => file_quantity("The BPMN file of the version that ran."),
                    "record_file" => file_quantity("The complete record of the run: definition, forms, capability schemas, start data, requests, results, form submissions and history. Sufficient to replay the run."),
                },
                Some(obj! { "history" => obj! { "section" => "FinalesHistoryEntry", "repeats" => true } }),
                "One run of a process.",
            ),
        );
        self.sections.insert(
            "FinalesUserTask",
            entry(
                obj! {
                    "key" => text(""), "name" => text(""), "element" => text(""), "state" => text("created, completed or canceled."),
                    "process_instance" => text(""), "assignee" => text(""), "completed_by" => text(""), "created" => time(""), "completed" => time(""),
                    "form_id" => text(""), "form_file" => file_quantity("The form as it was shown (form-js JSON)."),
                    "submitted" => text("What was entered, as JSON."), "files" => list_quantity("str", "Files attached to the task."),
                },
                None,
                "A step of a process done by a person.",
            ),
        );
        self.sections.insert(
            "FinalesNote",
            entry(
                obj! {
                    "text" => text(""), "about_kind" => text("task, instance, request or none."), "about_id" => text(""),
                    "written_by" => text(""), "written" => time(""), "files" => list_quantity("str", "Photos, voice memos and other files that belong to the note."),
                },
                None,
                "A note with its attachments.",
            ),
        );
    }
}

/// Section names for a capability: (request entry, result entry,
/// parameters, data).
fn capability_sections(package: &mut Package, capability: &Capability) -> (String, String, String, String) {
    let stem = camel(&[&capability.quantity, &capability.method]);
    let input = &capability.json_schema_specifications;
    let output = &capability.json_schema_result_output;
    let parameters = package.section(&format!("{stem}Parameters"), resolve(input, input).0, input);
    let data = package.section(&format!("{stem}Data"), resolve(output, output).0, output);
    let (request, result) = (format!("{stem}Request"), format!("{stem}Result"));
    let about = format!("{} determined by {}", capability.quantity, capability.method);
    package.sections.insert(
        request.as_str(),
        obj! { "description" => format!("A request for {about}."), "base_sections" => vec!["FinalesRequest"],
        "sub_sections" => obj! { "parameters" => obj! { "section" => parameters } } },
    );
    package.sections.insert(
        result.as_str(),
        obj! { "description" => format!("A result for {about}."), "base_sections" => vec!["FinalesResult"],
        "sub_sections" => obj! { "data" => obj! { "section" => data } } },
    );
    (request, result, parameters, data)
}

// ------------------------------------------------------------------ export

fn put(map: &mut Map, key: &str, value: impl ToJson) {
    let encoded = value.to_json();
    if !encoded.is_null() {
        map.insert(key, encoded);
    }
}

fn status_log(entries: &[StatusEntry]) -> Json {
    Json::Arr(
        entries
            .iter()
            .map(|e| {
                let mut row = Map::new();
                put(&mut row, "status", &e.status);
                put(&mut row, "message", &e.message);
                put(&mut row, "at", &e.at);
                put(&mut row, "by", &e.by);
                Json::Obj(row)
            })
            .collect(),
    )
}

struct Bundle<'a> {
    db: &'a Db,
    blobs: &'a Blobs,
    limits: Limits,
    /// Bytes written to the archive so far, and bytes of the attachments
    /// that are yet to be copied into it.
    written: u64,
    planned: u64,
    pending: Vec<Pending>,
    /// Attachments that are not copied, with the reason.
    omitted: Vec<Json>,
    zip: ZipWriter,
    package: Package,
    counts: BTreeMap<&'static str, usize>,
    notes: Vec<String>,
    /// The keys of the process instances that are part of the export.
    instances: BTreeSet<String>,
    viewer: Option<User>,
}

impl Bundle<'_> {
    fn file(&mut self, path: &str, bytes: &[u8]) -> Result<(), String> {
        self.written += bytes.len() as u64;
        self.zip.add(path, bytes)
    }

    fn entry(
        &mut self,
        kind: &'static str,
        path: &str,
        section: &str,
        data: Map,
        workflow: Option<Json>,
    ) -> Result<(), String> {
        let mut body = Map::new();
        body.insert("m_def", Json::from(section_ref(section)));
        body.merge(&data);
        let mut entry = obj! { "data" => Json::Obj(body) };
        if let (Some(workflow), Some(map)) = (workflow, entry.as_object_mut()) {
            map.insert("workflow2", workflow);
        }
        *self.counts.entry(kind).or_default() += 1;
        self.file(path, entry.to_pretty().as_bytes())
    }

    /// Notes the attachments of `(kind, id)` for copying into the upload
    /// and returns their paths. Nothing is read here: the store is locked.
    /// What is too large, or would make the archive too large, is listed
    /// as left out instead.
    fn attachments(&mut self, kind: &str, id: &str) -> Result<Vec<String>, String> {
        let db = self.db;
        let mut paths = Vec::new();
        for attachment in db.attachments.iter().filter(|a| a.target_kind == kind && a.target_id == id) {
            let path = format!("attachments/{}/{}", attachment.id, safe_file_name(&attachment.filename));
            if self.pending.iter().any(|p| p.path == path) {
                paths.push(path);
                continue;
            }
            let Some(size) = self.blobs.size(&attachment.sha256) else {
                self.notes.push(format!(
                    "The file of attachment {} ({}) is missing from the store.",
                    attachment.id, attachment.filename
                ));
                continue;
            };
            let reason = if size > self.limits.max_file_bytes {
                Some(format!(
                    "not included: too large (an export takes files of up to {})",
                    amount(self.limits.max_file_bytes)
                ))
            } else if self.written + self.planned + size > self.limits.max_total_bytes {
                Some(format!(
                    "not included: the archive is full (an export holds up to {})",
                    amount(self.limits.max_total_bytes)
                ))
            } else {
                None
            };
            if let Some(reason) = reason {
                if !self.omitted.iter().any(|o| o.str_at("id") == Some(attachment.id.as_str())) {
                    self.omitted.push(obj! {
                        "id" => attachment.id, "filename" => attachment.filename, "size" => size,
                        "sha256" => attachment.sha256, "content_type" => attachment.content_type,
                        "about_kind" => attachment.target_kind, "about_id" => attachment.target_id,
                        "reason" => reason,
                    });
                }
                continue;
            }
            self.planned += size;
            self.pending.push(Pending {
                path: path.clone(),
                sha256: attachment.sha256.clone(),
                id: attachment.id.clone(),
                filename: attachment.filename.clone(),
            });
            *self.counts.entry("attachments").or_default() += 1;
            paths.push(path);
        }
        Ok(paths)
    }

    fn notes_of(&mut self, kind: &str, id: &str) -> Result<(), String> {
        let db = self.db;
        for note in db.notes.iter().filter(|n| n.target_kind == kind && n.target_id == id) {
            let files = self.attachments("note", &note.id)?;
            let mut data = Map::new();
            put(&mut data, "text", &note.text);
            put(&mut data, "about_kind", &note.target_kind);
            put(&mut data, "about_id", &note.target_id);
            put(&mut data, "written_by", &note.created_by);
            put(&mut data, "written", &note.created_at);
            if !files.is_empty() {
                put(&mut data, "files", files);
            }
            self.entry("notes", &format!("notes/{}.archive.json", note.id), "FinalesNote", data, None)?;
        }
        Ok(())
    }

    fn request(&mut self, request: &Request) -> Result<(), String> {
        let db = self.db;
        let results = broker::results_of(db, &request.uuid);
        // The typed sections follow the method that answered, or the first
        // acceptable one while there is no answer.
        let method =
            results.first().map(|r| r.method.clone()).or_else(|| request.methods.first().cloned()).unwrap_or_default();
        let capability = db.capabilities.iter().find(|c| c.quantity == request.quantity && c.method == method);
        let sections = capability.map(|c| capability_sections(&mut self.package, c));
        let path = format!("requests/{}.archive.json", request.uuid);

        let mut data = Map::new();
        put(&mut data, "uuid", &request.uuid);
        put(&mut data, "quantity", &request.quantity);
        put(&mut data, "methods", &request.methods);
        put(&mut data, "status", request.status);
        put(&mut data, "posted", &request.ctime);
        put(&mut data, "tenant", db.tenants.get(&request.tenant_uuid).map(|t| t.name.clone()));
        put(&mut data, "tenant_uuid", &request.tenant_uuid);
        put(&mut data, "posted_by", &request.posted_by);
        put(&mut data, "process_instance", request.origin.as_ref().map(|o| o.instance.clone()));
        put(&mut data, "process_element", request.origin.as_ref().map(|o| o.element.clone()));
        put(&mut data, "answered_by_instance", &request.handler);
        put(&mut data, "parameters_json", request.parameters.to_compact());
        data.insert("status_log", status_log(&request.status_log));
        put(&mut data, "priority", &request.priority);
        put(&mut data, "needed_by", &request.needed_by);
        put(&mut data, "budget", request.budget.as_ref().and_then(|b| b["amount"].as_f64()));
        put(&mut data, "budget_currency", request.budget.as_ref().and_then(|b| b.str_at("currency")));
        put(&mut data, "allocation", &request.allocation);
        if request.allocation == "offers" {
            put(&mut data, "award_rule", &request.award);
        }
        put(
            &mut data,
            "served_by",
            request.served_by.as_ref().and_then(|uuid| db.tenants.get(uuid)).map(|t| t.name.clone()),
        );
        put(&mut data, "served_by_uuid", &request.served_by);
        put(&mut data, "price", request.awarded.as_ref().and_then(|a| a["price"].as_f64()));
        put(&mut data, "price_currency", request.awarded.as_ref().and_then(|a| a.str_at("currency")));
        if let Some(schedule) = &request.schedule {
            put(&mut data, "booked_resource", schedule.str_at("resource"));
            put(&mut data, "booked_from", schedule.str_at("booked_from"));
            put(&mut data, "booked_until", schedule.str_at("booked_until"));
            put(&mut data, "booking_reference", schedule.str_at("booking_ref"));
            put(&mut data, "expected", schedule.str_at("expected_at"));
            put(&mut data, "schedule_note", schedule.str_at("note"));
        }
        let offers: Vec<Json> = crate::market::visible_offers(db, request, self.viewer.as_ref())
            .into_iter()
            .map(|offer| {
                let mut row = Map::new();
                put(&mut row, "tenant", db.tenants.get(&offer.tenant_uuid).map(|t| t.name.clone()));
                put(&mut row, "tenant_uuid", &offer.tenant_uuid);
                put(&mut row, "price", offer.price);
                put(&mut row, "currency", &offer.currency);
                put(&mut row, "expected", &offer.expected_at);
                put(&mut row, "note", &offer.note);
                put(&mut row, "status", &offer.status);
                put(&mut row, "posted", &offer.created_at);
                put(&mut row, "posted_by", &offer.created_by);
                Json::Obj(row)
            })
            .collect();
        if !offers.is_empty() {
            data.insert("offers", Json::Arr(offers));
        }
        let parameters = &request.parameters[method.as_str()];
        let typed = match (&sections, capability) {
            (Some((_, _, section, _)), Some(c)) if schema::is_valid(&c.json_schema_specifications, parameters) => {
                data.insert("parameters", self.package.convert(section, parameters));
                true
            }
            _ => false,
        };
        let section = sections.as_ref().filter(|_| typed).map_or("FinalesRequest", |s| s.0.as_str());

        let mut outputs = Vec::new();
        for result in &results {
            let result_path = format!("results/{}.archive.json", result.uuid);
            let mut row = Map::new();
            put(&mut row, "uuid", &result.uuid);
            put(&mut row, "request_uuid", &result.request_uuid);
            put(&mut row, "quantity", &result.quantity);
            put(&mut row, "method", &result.method);
            put(&mut row, "status", result.status);
            put(&mut row, "posted", &result.ctime);
            put(&mut row, "tenant", db.tenants.get(&result.tenant_uuid).map(|t| t.name.clone()));
            put(&mut row, "tenant_uuid", &result.tenant_uuid);
            put(&mut row, "posted_by", &result.posted_by);
            put(&mut row, "data_json", result.data.to_compact());
            if !result.schema_violations.is_empty() {
                put(&mut row, "schema_violations", &result.schema_violations);
            }
            row.insert("status_log", status_log(&result.status_log));
            let result_capability =
                db.capabilities.iter().find(|c| c.quantity == result.quantity && c.method == result.method);
            let result_sections = result_capability.map(|c| capability_sections(&mut self.package, c));
            let fits = result_capability.is_some_and(|c| schema::is_valid(&c.json_schema_result_output, &result.data));
            let result_section = match (&result_sections, fits) {
                (Some((_, entry, _, data_section)), true) => {
                    row.insert("data", self.package.convert(data_section, &result.data));
                    entry.clone()
                }
                _ => {
                    self.notes.push(format!(
                        "The data of result {} does not match the output schema of {}/{}; it is exported as JSON text only.",
                        result.uuid, result.quantity, result.method
                    ));
                    "FinalesResult".to_string()
                }
            };
            self.entry("results", &result_path, &result_section, row, None)?;
            outputs.push(
                obj! { "name" => format!("Result by {}", result.method), "section" => entry_ref(&result_path, "data") },
            );
        }
        let mut workflow = obj! {
            "name" => format!("{} / {}", request.quantity, request.methods.join(", ")),
            "inputs" => vec![obj! { "name" => "Request", "section" => entry_ref(&path, "data") }],
            "outputs" => Json::Arr(outputs),
        };
        // Served by a process (a tenant's internal workflow, say): that run
        // is the one step of this request.
        if let Some(handler) =
            request.handler.as_ref().and_then(|key| db.instances.get(key)).filter(|i| self.instances.contains(&i.key))
        {
            let handler_path = format!("instances/{}.archive.json", handler.key);
            let name = db
                .definitions
                .get(&handler.definition_key)
                .and_then(|d| d.name.clone())
                .unwrap_or_else(|| handler.process_id.clone());
            let step = obj! {
                "m_def" => TASK_REFERENCE, "name" => name, "task" => entry_ref(&handler_path, "workflow2"),
                "inputs" => vec![obj! { "name" => "Request", "section" => entry_ref(&path, "data") }],
            };
            if let Some(map) = workflow.as_object_mut() {
                map.insert("tasks", Json::Arr(vec![step]));
            }
        }
        self.notes_of("request", &request.uuid)?;
        self.attachments("request", &request.uuid)?;
        self.entry("requests", &path, section, data, Some(workflow))
    }

    fn definition(&mut self, definition: &Definition) -> Result<String, String> {
        let stem = format!("processes/{}.v{}", safe_file_name(&definition.process_id), definition.version);
        let bpmn = format!("{stem}.bpmn");
        self.file(&bpmn, definition.xml.as_bytes())?;
        let mut data = Map::new();
        put(&mut data, "process_id", &definition.process_id);
        put(&mut data, "version", definition.version);
        put(&mut data, "name", &definition.name);
        put(&mut data, "deployed", &definition.deployed_at);
        put(&mut data, "deployed_by", &definition.deployed_by);
        put(&mut data, "provides_quantity", definition.provides.as_ref().map(|p| p.quantity.clone()));
        put(&mut data, "provides_method", definition.provides.as_ref().map(|p| p.method.clone()));
        put(&mut data, "bpmn_file", &bpmn);
        self.entry("process versions", &format!("{stem}.archive.json"), "FinalesProcessDefinition", data, None)?;
        Ok(bpmn)
    }

    fn task(&mut self, task: &UserTask) -> Result<String, String> {
        let path = format!("tasks/{}.archive.json", task.key);
        let mut files = self.attachments("task", &task.key)?;
        files.extend(self.attachments("form", &task.key)?);
        let mut data = Map::new();
        put(&mut data, "key", &task.key);
        put(&mut data, "name", &task.name);
        put(&mut data, "element", &task.element);
        put(&mut data, "state", task.state);
        put(&mut data, "process_instance", &task.instance);
        put(&mut data, "assignee", &task.assignee);
        put(&mut data, "completed_by", &task.completed_by);
        put(&mut data, "created", &task.created_at);
        put(&mut data, "completed", &task.completed_at);
        put(&mut data, "form_id", &task.form_id);
        if let Some(form) = &task.form {
            let form_path = format!("tasks/{}.form.json", task.key);
            self.file(&form_path, form.to_pretty().as_bytes())?;
            put(&mut data, "form_file", form_path);
        }
        put(&mut data, "submitted", task.submitted.as_ref().map(Json::to_compact));
        if !files.is_empty() {
            put(&mut data, "files", files);
        }
        let workflow = obj! {
            "name" => task.name,
            "outputs" => vec![obj! { "name" => "What was entered", "section" => entry_ref(&path, "data") }],
        };
        self.notes_of("task", &task.key)?;
        self.entry("tasks", &path, "FinalesUserTask", data, Some(workflow))?;
        Ok(path)
    }

    fn instance(&mut self, instance: &Instance, bpmn: Option<&str>) -> Result<(), String> {
        let db = self.db;
        let key = instance.key.as_str();
        let path = format!("instances/{key}.archive.json");
        let record_path = format!("instances/{key}.record.json");
        if let Some(record) = record::instance_record(db, key, self.viewer.as_ref()) {
            self.file(&record_path, record.to_pretty().as_bytes())?;
        }
        let model = db.parsed.get(&instance.definition_key);
        let name_of = |element: &str| model.and_then(|m| m.node(element)).map(|n| n.display_name().to_string());

        let mut data = Map::new();
        put(&mut data, "key", key);
        put(&mut data, "process_id", &instance.process_id);
        put(&mut data, "version", instance.version);
        put(&mut data, "state", instance.state);
        put(&mut data, "reference", &instance.business_key);
        put(&mut data, "started_by", &instance.started_by);
        put(&mut data, "started", &instance.started_at);
        put(&mut data, "ended", &instance.ended_at);
        put(&mut data, "parent_instance", instance.parent.as_ref().map(|p| p.instance.clone()));
        put(&mut data, "trigger_request", &instance.trigger_request);
        put(&mut data, "replay_of", db.replays.get(key).map(|r| r.source.clone()));
        put(&mut data, "start_variables", Json::Obj(record::start_variables(db, key)).to_compact());
        put(&mut data, "variables", Json::Obj(instance.variables.clone()).to_compact());
        put(&mut data, "definition_file", bpmn);
        put(&mut data, "record_file", &record_path);
        let history: Vec<Json> = db
            .audit
            .prefix(&format!("{key}:"))
            .map(|a| {
                let mut row = Map::new();
                put(&mut row, "seq", a.seq);
                put(&mut row, "at", &a.at);
                put(&mut row, "kind", &a.kind);
                put(&mut row, "element", &a.element);
                put(&mut row, "element_name", a.element.as_deref().and_then(name_of));
                put(&mut row, "token", a.token);
                if !a.detail.is_null() {
                    put(&mut row, "detail", a.detail.to_compact());
                }
                Json::Obj(row)
            })
            .collect();
        data.insert("history", Json::Arr(history));

        // The steps, in the order they began: requests asked, tasks done,
        // processes called.
        let mut steps: Vec<(String, Json)> = Vec::new();
        let mut outputs = Vec::new();
        for request in db.requests.iter().filter(|r| r.origin.as_ref().is_some_and(|o| o.instance == key)) {
            let request_path = format!("requests/{}.archive.json", request.uuid);
            let results: Vec<Json> = broker::results_of(db, &request.uuid)
                .iter()
                .map(|r| obj! { "name" => "Result", "section" => entry_ref(&format!("results/{}.archive.json", r.uuid), "data") })
                .collect();
            outputs.extend(results.iter().cloned());
            let element = request.origin.as_ref().map(|o| o.element.as_str()).unwrap_or_default();
            steps.push((
                request.ctime.clone(),
                obj! {
                    "m_def" => TASK_REFERENCE,
                    "name" => name_of(element).unwrap_or_else(|| format!("{} / {}", request.quantity, request.methods.join(", "))),
                    "task" => entry_ref(&request_path, "workflow2"),
                    "inputs" => vec![obj! { "name" => "Request", "section" => entry_ref(&request_path, "data") }],
                    "outputs" => Json::Arr(results),
                },
            ));
        }
        for task in db.tasks.iter().filter(|t| t.instance == key) {
            let task_path = self.task(task)?;
            steps.push((
                task.created_at.clone(),
                obj! {
                    "m_def" => TASK_REFERENCE, "name" => task.name, "task" => entry_ref(&task_path, "workflow2"),
                    "outputs" => vec![obj! { "name" => "What was entered", "section" => entry_ref(&task_path, "data") }],
                },
            ));
        }
        for child in db.instances.iter().filter(|i| i.parent.as_ref().is_some_and(|p| p.instance == key)) {
            let child_path = format!("instances/{}.archive.json", child.key);
            steps.push((
                child.started_at.clone(),
                obj! {
                    "m_def" => TASK_REFERENCE,
                    "name" => db.definitions.get(&child.definition_key).and_then(|d| d.name.clone()).unwrap_or_else(|| child.process_id.clone()),
                    "task" => entry_ref(&child_path, "workflow2"),
                    "inputs" => vec![obj! { "name" => "Start data", "section" => entry_ref(&child_path, "data") }],
                },
            ));
        }
        steps.sort_by(|a, b| a.0.cmp(&b.0));
        let mut inputs = vec![obj! { "name" => "Start data", "section" => entry_ref(&path, "data") }];
        if let Some(request) = &instance.trigger_request {
            inputs.push(obj! { "name" => "The request it answers", "section" => entry_ref(&format!("requests/{request}.archive.json"), "data") });
        }
        let title = db
            .definitions
            .get(&instance.definition_key)
            .and_then(|d| d.name.clone())
            .unwrap_or_else(|| instance.process_id.clone());
        let workflow = obj! {
            "name" => match &instance.business_key { Some(reference) => format!("{title}: {reference}"), None => title },
            "inputs" => Json::Arr(inputs),
            "outputs" => Json::Arr(outputs),
            "tasks" => Json::Arr(steps.into_iter().map(|(_, step)| step).collect()),
        };
        self.notes_of("instance", key)?;
        self.attachments("instance", key)?;
        self.entry("process instances", &path, "FinalesProcessInstance", data, Some(workflow))
    }
}

const README: &str = r#"# FINALES export for NOMAD

This folder is one NOMAD upload, written by finales-rs.

- `finales.schema.archive.json` is the schema package. Its sections for
  parameters and result data are generated from the JSON Schemas of the
  FINALES capabilities.
- `requests/`, `results/`, `instances/`, `tasks/`, `notes/` and `processes/`
  hold one entry (`*.archive.json`) per object. Instances, requests and tasks
  carry a `workflow2` section, so NOMAD shows a process run as a workflow of
  its steps.
- `processes/*.bpmn` are the process models (BPMN 2.0),
  `capabilities/*.schema.json` the capability schemas, `tasks/*.form.json` the
  forms as they were shown, `attachments/` the photos, voice memos and files.
- `instances/*.record.json` is the complete record of each run. finales-rs
  replays a run from it, and it holds everything in this export once more,
  unabridged.
- `finales-export.json` says what was exported and lists anything that
  could only be exported as text. Under `omitted` it names every attachment
  that is not in this folder because it is too large for an export, with
  its id, size and SHA-256. Such a file is still on the FINALES server:
  fetch it with `download_file` of the client library, or from
  `/api/v1/attachments/<id>/content`.

## Uploading

Drop the ZIP file onto a new upload in the NOMAD web interface, or:

```
curl -X POST "$NOMAD_URL/api/v1/uploads?file_name=finales-export.zip" \
     -H "Authorization: Bearer $NOMAD_TOKEN" -H "Accept: application/json" \
     -T finales-export.zip
```

`$NOMAD_URL` is, for example, `https://nomad-lab.eu/prod/v1/test` for the
public test deployment, or the address of your NOMAD Oasis. Leave the upload
unpublished until you have looked at it: publishing in NOMAD cannot be undone.

If NOMAD rejects the schema because of a unit, export again without units.
"#;

/// `300 MiB`, `1.5 GiB`.
pub(crate) fn amount(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    let value = bytes as f64;
    let (number, unit) = if value >= 1024.0 * MIB {
        (value / (1024.0 * MIB), "GiB")
    } else if value >= MIB {
        (value / MIB, "MiB")
    } else if value >= 1024.0 {
        (value / 1024.0, "KiB")
    } else {
        return format!("{bytes} bytes");
    };
    let text = format!("{number:.1}");
    format!("{} {unit}", text.strip_suffix(".0").unwrap_or(&text))
}

/// An export whose entries are written; the attachments are yet to be
/// copied in. Holds nothing of the store.
pub struct Prepared {
    zip: ZipWriter,
    pending: Vec<Pending>,
    omitted: Vec<Json>,
    counts: BTreeMap<&'static str, usize>,
    notes: Vec<String>,
    limits: Limits,
    units: bool,
    now: Timestamp,
}

impl Prepared {
    /// Attachments that will not be in the archive, as listed in it.
    pub fn omitted(&self) -> &[Json] {
        &self.omitted
    }

    /// Copies the attachments in and closes the archive. Reads files, one
    /// at a time and none above the limit: call it without the store
    /// locked.
    pub fn finish(self, blobs: &Blobs) -> Result<Vec<u8>, String> {
        let Prepared { mut zip, pending, omitted, mut counts, mut notes, limits, units, now } = self;
        for file in pending {
            // Looked at again: the size is that of the file itself.
            let fits = blobs.size(&file.sha256).is_some_and(|size| size <= limits.max_file_bytes);
            match fits.then(|| blobs.get(&file.sha256)).flatten() {
                Some(bytes) => zip.add(&file.path, &bytes)?,
                None => {
                    if let Some(count) = counts.get_mut("attachments") {
                        *count = count.saturating_sub(1);
                    }
                    notes.push(format!(
                        "The file of attachment {} ({}) was removed while the export was made; {} is missing.",
                        file.id, file.filename, file.path
                    ));
                }
            }
        }
        let mut readme = README.to_string();
        if !omitted.is_empty() {
            readme.push_str(NOT_INCLUDED);
            for file in &omitted {
                let size = amount(file["size"].as_i64().unwrap_or(0) as u64);
                let text = |key: &str| file.str_at(key).unwrap_or_default();
                readme.push_str(&format!(
                    "- `{}` ({size}, attachment `{}`, SHA-256 `{}`): {}\n",
                    safe_file_name(text("filename")),
                    text("id"),
                    text("sha256"),
                    text("reason"),
                ));
                notes.push(format!("Attachment {} ({}, {size}) is {}.", text("id"), text("filename"), text("reason")));
            }
            counts.insert("attachments not included", omitted.len());
        }
        let summary = obj! {
            "format" => "finales-nomad-export/1",
            "software" => concat!("finales-rs ", env!("CARGO_PKG_VERSION")),
            "exported_at" => now.to_rfc3339(),
            "units" => units,
            "entries" => Json::Obj(counts.iter().map(|(kind, count)| (kind.to_string(), Json::Int(*count as i64))).collect()),
            "complete" => omitted.is_empty(),
            "omitted" => Json::Arr(omitted),
            "limits" => obj! {
                "max_file_bytes" => limits.max_file_bytes as i64, "max_total_bytes" => limits.max_total_bytes as i64,
            },
            "remarks" => notes,
        };
        zip.add("finales-export.json", summary.to_pretty().as_bytes())?;
        zip.add("README.md", readme.as_bytes())?;
        Ok(zip.finish())
    }
}

const NOT_INCLUDED: &str = r#"
## Not included

These attachments are not in this folder. They are still on the FINALES
server; fetch them with `download_file` or from
`/api/v1/attachments/<id>/content`.

"#;

/// Builds the upload for `scope` in one go, with the usual limits. For
/// callers that have the store to themselves; a server uses [`prepare`]
/// and finishes with the store unlocked.
pub fn export(db: &Db, blobs: &Blobs, scope: &Scope, now: Timestamp) -> Result<Vec<u8>, String> {
    prepare(db, blobs, scope, now, Limits::default())?.finish(blobs)
}

/// Writes the entries of the upload for `scope` and notes which
/// attachments belong into it. Reads no file.
pub fn prepare(db: &Db, blobs: &Blobs, scope: &Scope, now: Timestamp, limits: Limits) -> Result<Prepared, String> {
    // What to include: the named instances with the processes they called,
    // and every request they asked or answered.
    let mut instances: Vec<&Instance> = Vec::new();
    let mut queue: Vec<&str> = if scope.all {
        db.instances.iter().map(|i| i.key.as_str()).collect()
    } else {
        scope.instances.iter().map(String::as_str).collect()
    };
    while let Some(key) = queue.pop() {
        if instances.iter().any(|i| i.key == key) {
            continue;
        }
        let instance = db.instances.get(key).ok_or_else(|| format!("there is no process instance {key}"))?;
        instances.push(instance);
        queue.extend(
            db.instances
                .iter()
                .filter(|i| i.parent.as_ref().is_some_and(|p| p.instance == key))
                .map(|i| i.key.as_str()),
        );
        // And the processes that served what it asked for: the internal
        // workflows of the tenants that answered.
        queue.extend(
            db.requests
                .iter()
                .filter(|r| r.origin.as_ref().is_some_and(|o| o.instance == key))
                .filter_map(|r| r.handler.as_deref())
                // A lab's own run goes along only for those who may read
                // it; to everyone else the request and its result are
                // what there is to see.
                .filter(|handler| {
                    db.instances.get(handler).is_some_and(|served| {
                        scope.viewer.as_ref().is_none_or(|viewer| crate::access::may_read_instance(db, viewer, served))
                    })
                }),
        );
    }
    instances.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    let mut requests: BTreeSet<&str> = BTreeSet::new();
    for id in &scope.requests {
        requests
            .insert(db.requests.get(id).map(|r| r.uuid.as_str()).ok_or_else(|| format!("there is no request {id}"))?);
    }
    for request in db.requests.iter() {
        let touches = |key: &str| {
            request.origin.as_ref().is_some_and(|o| o.instance == key) || request.handler.as_deref() == Some(key)
        };
        if scope.all || instances.iter().any(|i| touches(&i.key)) {
            requests.insert(&request.uuid);
        }
    }
    if instances.is_empty() && requests.is_empty() {
        return Err("there is nothing to export: name an instance or a request, or export everything".into());
    }

    let mut bundle = Bundle {
        db,
        blobs,
        limits,
        written: 0,
        planned: 0,
        pending: Vec::new(),
        omitted: Vec::new(),
        zip: ZipWriter::new(now),
        package: Package { units: scope.units, ..Package::default() },
        counts: BTreeMap::new(),
        notes: Vec::new(),
        instances: instances.iter().map(|i| i.key.clone()).collect(),
        viewer: scope.viewer.clone(),
    };
    bundle.package.fixed();

    let mut definitions: BTreeMap<&str, String> = BTreeMap::new();
    for instance in &instances {
        if let (false, Some(definition)) =
            (definitions.contains_key(instance.definition_key.as_str()), db.definitions.get(&instance.definition_key))
        {
            definitions.insert(&instance.definition_key, bundle.definition(definition)?);
        }
    }
    if scope.all {
        for definition in
            db.definitions.iter().filter(|d| !definitions.contains_key(d.key.as_str())).collect::<Vec<_>>()
        {
            definitions.insert(&definition.key, bundle.definition(definition)?);
        }
        for form in db.forms.iter() {
            bundle
                .file(&format!("forms/{}.form.json", safe_file_name(&form.id)), form.schema.to_pretty().as_bytes())?;
        }
        bundle.notes_of("none", "")?;
    }
    for instance in &instances {
        bundle.instance(instance, definitions.get(instance.definition_key.as_str()).map(String::as_str))?;
    }
    let mut capabilities: BTreeSet<(&str, &str)> = BTreeSet::new();
    for id in &requests {
        let Some(request) = db.requests.get(id) else { continue };
        bundle.request(request)?;
        for method in &request.methods {
            capabilities.insert((&request.quantity, method));
        }
    }
    for (quantity, method) in capabilities {
        if let Some(capability) = db.capabilities.iter().find(|c| c.quantity == quantity && c.method == method) {
            let path = format!("capabilities/{}__{}.schema.json", safe_file_name(quantity), safe_file_name(method));
            bundle.file(&path, broker::capability_info(capability).to_pretty().as_bytes())?;
        }
    }

    let Bundle { mut zip, package, counts, notes, pending, omitted, .. } = bundle;
    let schema = obj! {
        "definitions" => obj! {
            "name" => "FINALES",
            "description" => "Requests, results and process runs of a FINALES broker, exported by finales-rs. The parameter and data sections are generated from the JSON Schemas of the capabilities.",
            "sections" => Json::Obj(package.sections),
        },
    };
    zip.add(SCHEMA_FILE, schema.to_pretty().as_bytes())?;
    Ok(Prepared { zip, pending, omitted, counts, notes, limits, units: scope.units, now })
}
