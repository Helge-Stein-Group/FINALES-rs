//! Human tenants, attachments, run records, replay, the NOMAD export and
//! branding, over real HTTP.

mod support;

use finales_core::{obj, Json};
use finales_tenant::Client;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use support::*;

fn conductivity_parameters(salt: f64) -> Json {
    let part = |smiles: &str, key: &str, fraction: f64| {
        obj! { "chemical" => obj! { "SMILES" => smiles, "InChIKey" => key }, "fraction" => fraction, "fraction_type" => "molPerMol" }
    };
    obj! {
        "formulation" => vec![
            part("[Li+].F[P-](F)(F)(F)(F)F", "AXPLOJNSKRXQPA-UHFFFAOYSA-N", salt),
            part("CCOC(=O)OC", "JBTWLSYIZRCDFO-UHFFFAOYSA-N", 1.0 - salt),
        ],
        "temperature" => 298.15,
    }
}

fn conductivity_result(value: f64) -> Json {
    obj! {
        "run_info" => obj! { "formulation" => conductivity_parameters(0.1)["formulation"], "internal_reference" => "test-1" },
        "conductivity" => obj! { "values" => vec![value], "meta" => obj! { "success" => true, "rating" => 5 }, "temperature" => 298.15 },
    }
}

fn tenant(admin: &Client, spec: Json) -> String {
    admin.post("/api/v1/tenants", &spec).unwrap().str_at("uuid").unwrap().to_string()
}

fn offers(pairs: &[(&str, &str)]) -> Vec<Json> {
    pairs.iter().map(|(q, m)| obj! { "quantity" => *q, "method" => *m, "limitations" => Json::Arr(vec![]) }).collect()
}

/// The files of a ZIP archive whose entries are stored uncompressed.
fn unzip(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut at = 0;
    while bytes[at..].starts_with(b"PK\x03\x04") {
        let number = |offset: usize, width: usize| -> usize {
            bytes[at + offset..at + offset + width].iter().rev().fold(0usize, |n, b| (n << 8) | *b as usize)
        };
        assert_eq!(number(8, 2), 0, "entries are stored");
        let (size, name_length, extra) = (number(22, 4), number(26, 2), number(28, 2));
        let name = String::from_utf8(bytes[at + 30..at + 30 + name_length].to_vec()).unwrap();
        let start = at + 30 + name_length + extra;
        let data = bytes[start..start + size].to_vec();
        assert_eq!(finales_core::zip::crc32(&data) as usize, number(14, 4), "{name}");
        files.insert(name, data);
        at = start + size;
    }
    assert!(bytes[at..].starts_with(b"PK\x01\x02"), "the central directory follows the files");
    files
}

fn json_file(files: &BTreeMap<String, Vec<u8>>, name: &str) -> Json {
    let bytes = files
        .get(name)
        .unwrap_or_else(|| panic!("{name} is missing; there are {:?}", files.keys().collect::<Vec<_>>()));
    Json::parse_bytes(bytes).unwrap()
}

#[test]
fn people_answer_requests_as_a_human_tenant_and_attach_files() {
    let server = TestServer::new().with_published_capabilities();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let lena = server.user("lena", &["lab"]);
    let research = tenant(&admin, obj! { "name" => "Research group", "limitations" => Json::Arr(vec![]) });
    let logistics = tenant(
        &admin,
        obj! {
            "name" => "Lab logistics", "kind" => "human", "members" => vec!["lena"],
            "limitations" => offers(&[("transport", "transport_service")]),
            "instructions" => obj! { "transport/transport_service" => "Use the sealed carrier and sign the list at the door." },
        },
    );
    // A human tenant makes its capability available like any other tenant.
    assert_eq!(admin.get("/capabilities/", &[]).unwrap()[0]["quantity"], Json::from("transport"));

    let transport = obj! { "origin" => obj! { "address" => "Formulation lab" }, "destination" => obj! { "address" => "Assembly lab" } };
    let request = finales_tenant::client::request_body("transport", &["transport_service"], &transport, &research);
    let id = ada.post("/requests/", &request).unwrap().as_str().unwrap().to_string();

    // The request is work for the members of the tenant, and for nobody else.
    assert_eq!(ada.get("/api/v1/work", &[]).unwrap(), Json::Arr(vec![]));
    let work = lena.get("/api/v1/work", &[]).unwrap();
    assert_eq!(work.as_array().unwrap().len(), 1);
    assert_eq!((work[0]["state"].as_str(), work[0]["tenant"]["name"].as_str()), (Some("open"), Some("Lab logistics")));
    assert!(work[0]["instructions"].as_str().unwrap().starts_with("Use the sealed carrier"));
    assert_eq!(work[0]["parameters"]["transport_service"]["destination"]["address"], Json::from("Assembly lab"));
    assert_eq!(status_of(ada.post(&format!("/api/v1/work/{id}/take"), &Json::object())), 403);

    lena.post(&format!("/api/v1/work/{id}/take"), &Json::object()).unwrap();
    assert_eq!(lena.get("/api/v1/work", &[]).unwrap()[0]["state"], Json::from("mine"));
    assert_eq!(admin.get(&format!("/requests/{id}"), &[]).unwrap()["status"], Json::from("reserved"));
    // Giving it back makes it open again.
    lena.post(&format!("/api/v1/work/{id}/release"), &Json::object()).unwrap();
    assert_eq!(lena.get("/api/v1/work", &[]).unwrap()[0]["state"], Json::from("open"));
    lena.post(&format!("/api/v1/work/{id}/take"), &Json::object()).unwrap();

    // Documenting it: a photo, and a note with a voice memo.
    let photo = b"\x89PNG\r\n\x1a\n a photo of the sealed carrier".to_vec();
    let target = [
        ("target_kind", "request"),
        ("target_id", id.as_str()),
        ("filename", "../carrier photo.png"),
        ("caption", "sealed"),
    ];
    let attached = lena.upload("/api/v1/attachments", &target, "image/png", &photo).unwrap();
    assert_eq!(
        (attached["filename"].as_str(), attached["size"].as_i64()),
        (Some("carrier photo.png"), Some(photo.len() as i64))
    );
    let note = lena.post("/api/v1/notes", &obj! { "text" => "Handed over to Omar at the glovebox.", "target_kind" => "request", "target_id" => id.as_str() }).unwrap();
    let memo_target = [("target_kind", "note"), ("target_id", note.str_at("id").unwrap()), ("filename", "memo.webm")];
    lena.upload("/api/v1/attachments", &memo_target, "audio/webm; codecs=opus", b"voice").unwrap();
    let journal = ada.get("/api/v1/journal", &[("target_kind", "request"), ("target_id", &id)]).unwrap();
    assert_eq!(journal["attachments"][0]["caption"], Json::from("sealed"));
    assert_eq!(journal["notes"][0]["attachments"][0]["content_type"], Json::from("audio/webm"));
    assert_eq!(lena.get("/api/v1/journal", &[("mine", "true")]).unwrap()["notes"].as_array().unwrap().len(), 1);
    let content = format!("/api/v1/attachments/{}/content", attached.str_at("id").unwrap());
    assert_eq!(ada.download(&content, &[]).unwrap(), photo);
    assert_eq!(status_of(ada.upload("/api/v1/attachments", &[("target_kind", "nonsense")], "image/png", b"x")), 422);
    assert_eq!(
        status_of(ada.post_query(&format!("/api/v1/attachments/{}", attached.str_at("id").unwrap()), &[])),
        404,
        "there is no POST there"
    );

    // The answer is an ordinary result, posted as the human tenant.
    let data = obj! { "success" => true, "actual_new_location" => transport["destination"], "executant" => "lena" };
    let mut parameters = finales_core::Map::new();
    parameters.insert("transport_service", transport.clone());
    let result = obj! {
        "data" => data, "quantity" => "transport", "method" => vec!["transport_service"], "parameters" => Json::Obj(parameters),
        "tenant_uuid" => logistics.as_str(), "request_uuid" => id.as_str(),
    };
    assert_eq!(status_of(ada.post("/results/", &result)), 403, "only members act for the tenant");
    lena.post("/results/", &result).unwrap();
    assert_eq!(admin.get(&format!("/requests/{id}"), &[]).unwrap()["status"], Json::from("resolved"));
    assert_eq!(lena.get("/api/v1/work", &[]).unwrap(), Json::Arr(vec![]));
}

/// Every form a tenant needs can be made from its spec: what it offers and
/// within which limits.
#[test]
fn forms_are_made_from_a_tenant_spec() {
    let server = TestServer::new().with_published_capabilities();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let lena = server.user("lena", &["lab"]);
    let research = tenant(&admin, obj! { "name" => "Research group", "limitations" => Json::Arr(vec![]) });
    let logistics = tenant(
        &admin,
        obj! {
            "name" => "Lab logistics", "kind" => "human", "members" => vec!["lena"],
            "limitations" => offers(&[("transport", "transport_service")]),
        },
    );

    // Two forms per capability, each a form the server accepts as it is.
    let made = ada.get(&format!("/api/v1/tenants/{logistics}/forms"), &[]).unwrap();
    let forms = made["forms"].as_array().unwrap();
    let purposes: Vec<&str> = forms.iter().filter_map(|f| f.str_at("purpose")).collect();
    assert_eq!(purposes, ["request", "result"]);
    assert_eq!(forms[1].str_at("id"), Some("lab-logistics-transport-transport_service-result"));
    assert_eq!(forms[1]["saved"], Json::Bool(false));
    let stored = admin
        .put(
            "/api/v1/forms/lab-logistics-transport-transport_service-result",
            &obj! { "name" => forms[1]["name"], "schema" => forms[1]["schema"] },
        )
        .unwrap();
    assert_eq!(stored["version"], Json::Int(1));
    let only = [("purpose", "result")];
    let again = ada.get(&format!("/api/v1/tenants/{logistics}/forms"), &only).unwrap();
    assert_eq!((again["forms"].as_array().unwrap().len(), &again["forms"][0]["saved"]), (1, &Json::Bool(true)));

    // A spec that is not registered yet works the same, and its
    // limitations narrow the request form.
    let spec = obj! {
        "name" => "Cycler 2",
        "limitations" => vec![
            obj! { "quantity" => "capacity", "method" => "cycling",
                   "limitations" => vec![obj! { "number_cycles" => vec![obj! { "min" => 10, "max" => 1000, "step" => 1 }] }] },
            obj! { "quantity" => "capacity", "method" => "guessing", "limitations" => Json::Arr(vec![]) },
        ],
        "purpose" => "request",
    };
    let made = ada.post("/api/v1/forms/generate", &spec).unwrap();
    assert_eq!(made["unknown"], Json::Arr(vec![Json::from("capacity/guessing")]));
    assert_eq!(made["forms"].as_array().unwrap().len(), 1);
    let cycles = made["forms"][0]["schema"]["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c.str_at("key") == Some("number_cycles"))
        .expect("the parameter has a field");
    assert_eq!((&cycles["validate"]["min"], &cycles["validate"]["max"]), (&Json::Int(10), &Json::Int(1000)));
    assert_eq!(status_of(ada.post("/api/v1/forms/generate", &obj! { "name" => "Nothing" })), 422);
    assert_eq!(
        status_of(
            ada.post("/api/v1/forms/generate", &obj! { "tenant_uuid" => research.as_str(), "purpose" => "both" })
        ),
        422
    );

    // Every capability there is has both forms.
    let everything: Vec<Json> = admin
        .get("/capabilities/", &[("currently_available", "false")])
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|c| obj! { "quantity" => c["quantity"], "method" => c["method"], "limitations" => Json::Arr(vec![]) })
        .collect();
    let count = everything.len();
    assert!(count >= 13, "the published capabilities are there");
    let all = ada.post("/api/v1/forms/generate", &obj! { "name" => "All", "limitations" => everything }).unwrap();
    assert_eq!((all["forms"].as_array().unwrap().len(), &all["unknown"]), (2 * count, &Json::Arr(vec![])));
    for form in all["forms"].as_array().unwrap() {
        let id = form.str_at("id").unwrap();
        admin
            .put(&format!("/api/v1/forms/{id}"), &obj! { "name" => form["name"], "schema" => form["schema"] })
            .unwrap_or_else(|e| panic!("{id}: {e:?}"));
    }

    // A human tenant without a form of its own answers with the one its
    // spec gives; what is entered is posted as the result.
    let transport = obj! { "origin" => obj! { "address" => "Formulation lab" }, "destination" => obj! { "address" => "Assembly lab" } };
    let request = finales_tenant::client::request_body("transport", &["transport_service"], &transport, &research);
    let id = ada.post("/requests/", &request).unwrap().as_str().unwrap().to_string();
    let item = lena.get(&format!("/api/v1/work/{id}"), &[]).unwrap();
    assert_eq!((&item["form"]["generated"], &item["form"]["id"]), (&Json::Bool(true), &Json::Null));
    let answer = |variables: Json| lena.post(&format!("/api/v1/work/{id}/answer"), &obj! { "variables" => variables });
    assert_eq!(status_of(answer(obj! { "success" => true })), 422, "the location is required");
    answer(obj! { "success" => true, "actual_new_location" => transport["destination"], "executant" => "lena" })
        .unwrap();
    assert_eq!(admin.get(&format!("/requests/{id}"), &[]).unwrap()["status"], Json::from("resolved"));
}

/// Stored files that a browser could run are handed out as downloads.
#[test]
fn attachments_are_served_inertly() {
    let server = TestServer::new();
    let ada = server.user("ada", &[]);
    let page = ada
        .upload("/api/v1/attachments", &[("filename", "page.html")], "text/html", b"<script>alert(1)</script>")
        .unwrap();
    let raw = |path: &str, token: &str| -> String {
        let mut stream = std::net::TcpStream::connect(server.url.trim_start_matches("http://")).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\nauthorization: Bearer {token}\r\n\r\n")
            .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer.to_ascii_lowercase()
    };
    let token = Client::new(&server.url, "ada", "password-of-ada")
        .unwrap()
        .post("/user_management/authenticate", &obj! { "username" => "ada", "password" => "password-of-ada" })
        .unwrap();
    let answer = raw(
        &format!("/api/v1/attachments/{}/content", page.str_at("id").unwrap()),
        token.str_at("access_token").unwrap(),
    );
    assert!(answer.contains("content-type: application/octet-stream"), "{answer}");
    assert!(answer.contains("content-disposition: attachment") && answer.contains("sandbox"));
    // And without signing in there is nothing to fetch at all.
    assert!(
        raw(&format!("/api/v1/attachments/{}/content", page.str_at("id").unwrap()), "none").starts_with("http/1.1 401")
    );
}

fn screening() -> String {
    bpmn(
        "check",
        "",
        &format!(
            r#"<bpmn:startEvent id="start"/>
               <bpmn:serviceTask id="measure" name="Measure conductivity">
                 <bpmn:extensionElements>
                   <zeebe:taskDefinition type="finales.request"/>
                   <zeebe:taskHeaders>
                     <zeebe:header key="quantity" value="conductivity"/>
                     <zeebe:header key="methods" value="two_electrode"/>
                   </zeebe:taskHeaders>
                   <zeebe:ioMapping>
                     <zeebe:input source="= formulation" target="formulation"/>
                     <zeebe:input source="= 298.15" target="temperature"/>
                     <zeebe:output source="= mean(result.conductivity.values)" target="kappa"/>
                   </zeebe:ioMapping>
                 </bpmn:extensionElements>
               </bpmn:serviceTask>
               <bpmn:exclusiveGateway id="good" default="poor"/>
               <bpmn:userTask id="review" name="Review the value"/>
               <bpmn:endEvent id="accepted"/>
               <bpmn:endEvent id="dropped"/>
               {}{}{}{}{}"#,
            flow("f1", "start", "measure", ""),
            flow("f2", "measure", "good", ""),
            flow("fine", "good", "review", "= kappa > 0.5"),
            flow("poor", "good", "dropped", ""),
            flow("f5", "review", "accepted", ""),
        ),
    )
}

#[test]
fn a_run_is_recorded_replayed_and_exported() {
    let server = TestServer::new().with_published_capabilities();
    let admin = server.user("admin", &["admin"]);
    let rig = server.user("rig", &[]);
    let bench = tenant(
        &admin,
        obj! { "name" => "Bench", "members" => vec!["rig"], "limitations" => offers(&[("conductivity", "two_electrode")]) },
    );
    admin.post("/api/v1/definitions", &obj! { "xml" => screening() }).unwrap();
    let start = || {
        let body = obj! { "process_id" => "check", "business_key" => "Sample 7", "variables" => obj! { "formulation" => conductivity_parameters(0.1)["formulation"] } };
        admin.post("/api/v1/instances", &body).unwrap().str_at("key").unwrap().to_string()
    };
    let answer = |value: f64| {
        let pending = rig.get("/pending_requests/", &[]).unwrap();
        let id = pending[0].str_at("uuid").unwrap().to_string();
        let mut parameters = finales_core::Map::new();
        parameters.insert("two_electrode", pending[0]["request"]["parameters"]["two_electrode"].clone());
        let result = obj! {
            "data" => conductivity_result(value), "quantity" => "conductivity", "method" => vec!["two_electrode"],
            "parameters" => Json::Obj(parameters), "tenant_uuid" => bench.as_str(), "request_uuid" => id.as_str(),
        };
        rig.post("/results/", &result).unwrap();
        id
    };

    let key = start();
    let request = answer(0.875);
    let task = admin.get("/api/v1/tasks", &[("view", "open")]).unwrap()["items"][0].str_at("key").unwrap().to_string();
    admin
        .upload(
            "/api/v1/attachments",
            &[("target_kind", "task"), ("target_id", &task), ("filename", "trace.png")],
            "image/png",
            b"plot",
        )
        .unwrap();
    admin
        .post(&format!("/api/v1/tasks/{task}/complete"), &obj! { "variables" => obj! { "verdict" => "fine" } })
        .unwrap();
    admin
        .post(
            "/api/v1/notes",
            &obj! { "text" => "Ran on the new cell.", "target_kind" => "instance", "target_id" => key.as_str() },
        )
        .unwrap();
    assert_eq!(admin.get(&format!("/api/v1/instances/{key}"), &[]).unwrap()["state"], Json::from("completed"));

    // ---- the record holds the setup and the log
    let record = Json::parse_bytes(&admin.download(&format!("/api/v1/instances/{key}/record"), &[]).unwrap()).unwrap();
    assert_eq!(record["format"], Json::from("finales-record/1"));
    assert!(record["definition"]["xml"].as_str().unwrap().contains("Measure conductivity"));
    assert_eq!(record["start_variables"]["formulation"][0]["fraction"], Json::Float(0.1));
    assert_eq!(record["variables"]["verdict"], Json::from("fine"));
    assert_eq!(record["requests"][0]["results"][0]["data"]["conductivity"]["values"][0], Json::Float(0.875));
    assert!(record["capabilities"]["conductivity/two_electrode"]["json_schema_result_output"].as_object().is_some());
    assert_eq!(record["tasks"][0]["submitted"]["verdict"], Json::from("fine"));
    assert_eq!(record["tasks"][0]["journal"]["attachments"][0]["filename"], Json::from("trace.png"));
    assert_eq!(record["journal"]["notes"][0]["text"], Json::from("Ran on the new cell."));
    let kinds: Vec<&str> = record["history"].as_array().unwrap().iter().filter_map(|h| h.str_at("kind")).collect();
    assert_eq!((kinds.first(), kinds.last()), (Some(&"instance_started"), Some(&"instance_completed")));

    // ---- replay: the same path, without asking the tenant or the person again
    let before = admin.get("/api/v1/requests", &[]).unwrap()["total"].as_i64();
    let outcome = admin.post(&format!("/api/v1/instances/{key}/replay"), &Json::object()).unwrap();
    assert_eq!(
        (outcome["same_path"].as_bool(), outcome["same_variables"].as_bool()),
        (Some(true), Some(true)),
        "{outcome}"
    );
    assert_eq!(admin.get("/api/v1/requests", &[]).unwrap()["total"].as_i64(), before, "a replay posts no requests");
    assert_eq!(admin.get("/api/v1/tasks", &[("view", "open")]).unwrap()["total"], Json::Int(0), "and creates no tasks");
    let replayed = admin.get(&format!("/api/v1/instances/{}", outcome.str_at("replay").unwrap()), &[]).unwrap();
    assert_eq!(
        (replayed["state"].as_str(), replayed["business_key"].as_str()),
        (Some("completed"), Some("Replay of Sample 7"))
    );
    assert_eq!(replayed["variables"]["kappa"], Json::Float(0.875));
    assert_eq!(replayed["activity"], admin.get(&format!("/api/v1/instances/{key}"), &[]).unwrap()["activity"]);
    let listed = admin.get(&format!("/api/v1/instances/{key}/replays"), &[]).unwrap();
    assert_eq!(listed["replays"][0]["outcome"]["same_path"], Json::Bool(true));
    assert_eq!(
        status_of(
            admin.post(&format!("/api/v1/instances/{}/replay", outcome.str_at("replay").unwrap()), &Json::object())
        ),
        400
    );

    // A run that is still waiting replays up to where its record ends.
    let waiting = start();
    let partial = admin.post(&format!("/api/v1/instances/{waiting}/replay"), &Json::object()).unwrap();
    assert_eq!(partial["stopped_at"], obj! { "s" => vec!["Measure conductivity"] }["s"]);
    assert_eq!(partial["same_path"], Json::Bool(true));
    assert_eq!(
        admin.get(&format!("/api/v1/instances/{}", partial.str_at("replay").unwrap()), &[]).unwrap()["state"],
        Json::from("canceled")
    );
    // The other branch, to see a replay follow it too.
    answer(0.2);
    let low = admin.post(&format!("/api/v1/instances/{waiting}/replay"), &Json::object()).unwrap();
    let dropped = admin.get(&format!("/api/v1/instances/{}", low.str_at("replay").unwrap()), &[]).unwrap();
    assert_eq!(dropped["activity"]["elements"]["dropped"]["completed"], Json::Int(1));
    assert_eq!(low["same_path"], Json::Bool(true));

    // ---- the export for NOMAD
    let files = unzip(&admin.download("/api/v1/export/nomad", &[("instance", &key)]).unwrap());
    let schema = json_file(&files, "finales.schema.archive.json");
    let sections = &schema["definitions"]["sections"];
    let parameters = &sections["ConductivityTwoElectrodeParameters"];
    assert_eq!(parameters["quantities"]["temperature"]["type"], Json::from("np.float64"));
    assert_eq!(parameters["quantities"]["temperature"]["unit"], Json::from("kelvin"));
    assert_eq!(
        parameters["sub_sections"]["formulation"],
        obj! { "section" => "FormulationComponent", "repeats" => true }
    );
    assert_eq!(sections["FormulationComponent"]["sub_sections"]["chemical"]["section"], Json::from("Chemical"));
    assert_eq!(sections["Chemical"]["quantities"]["SMILES"]["type"], Json::from("str"));
    assert_eq!(sections["ConductivityTwoElectrodeRequest"]["base_sections"][0], Json::from("FinalesRequest"));
    assert_eq!(sections["ConductivityOutput"]["quantities"]["values"]["shape"][0], Json::from("*"));
    assert_eq!(sections["FinalesProcessInstance"]["base_sections"][0], Json::from("nomad.datamodel.data.EntryData"));

    let exported_request = json_file(&files, &format!("requests/{request}.archive.json"));
    assert_eq!(
        exported_request["data"]["m_def"],
        Json::from("../upload/raw/finales.schema.archive.json#ConductivityTwoElectrodeRequest")
    );
    assert_eq!(
        exported_request["data"]["parameters"]["formulation"][0]["chemical"]["InChIKey"],
        Json::from("AXPLOJNSKRXQPA-UHFFFAOYSA-N")
    );
    assert_eq!(exported_request["data"]["process_element"], Json::from("measure"));
    let result_reference = exported_request["workflow2"]["outputs"][0]["section"].as_str().unwrap();
    let result_path = result_reference.trim_start_matches("../upload/archive/mainfile/").trim_end_matches("#/data");
    let exported_result = json_file(&files, result_path);
    assert_eq!(exported_result["data"]["data"]["conductivity"]["values"][0], Json::Float(0.875));
    assert_eq!(exported_result["data"]["data"]["conductivity"]["meta"]["rating"], Json::Int(5));
    assert_eq!(exported_result["data"]["tenant"], Json::from("Bench"));

    let instance = json_file(&files, &format!("instances/{key}.archive.json"));
    assert_eq!(instance["data"]["definition_file"], Json::from("processes/check.v1.bpmn"));
    assert!(files.contains_key("processes/check.v1.bpmn") && files.contains_key("processes/check.v1.archive.json"));
    let steps = instance["workflow2"]["tasks"].as_array().unwrap();
    assert_eq!(steps.len(), 2, "the request and the task");
    assert_eq!(steps[0]["m_def"], Json::from("nomad.datamodel.metainfo.workflow.TaskReference"));
    assert_eq!(
        steps[0]["task"],
        Json::from(format!("../upload/archive/mainfile/requests/{request}.archive.json#/workflow2"))
    );
    assert_eq!(steps[0]["name"], Json::from("Measure conductivity"));
    assert_eq!(
        steps[1]["task"],
        Json::from(format!("../upload/archive/mainfile/tasks/{task}.archive.json#/workflow2"))
    );
    assert!(instance["data"]["history"].as_array().unwrap().len() > 8);
    let exported_task = json_file(&files, &format!("tasks/{task}.archive.json"));
    let attached = exported_task["data"]["files"][0].as_str().unwrap();
    assert_eq!(files.get(attached).map(Vec::as_slice), Some(&b"plot"[..]), "the attachment travels with the task");
    assert_eq!(json_file(&files, &format!("instances/{key}.record.json"))["format"], Json::from("finales-record/1"));
    assert!(
        files.contains_key("capabilities/conductivity__two_electrode.schema.json") && files.contains_key("README.md")
    );
    assert!(files.keys().any(|name| name.starts_with("notes/")));
    let summary = json_file(&files, "finales-export.json");
    assert_eq!(
        (
            summary["entries"]["requests"].as_i64(),
            summary["entries"]["results"].as_i64(),
            summary["entries"]["tasks"].as_i64()
        ),
        (Some(1), Some(1), Some(1))
    );

    // Units can be left out, and exporting everything is for administrators.
    let plain = unzip(&admin.download("/api/v1/export/nomad", &[("request", &request), ("units", "false")]).unwrap());
    let without = json_file(&plain, "finales.schema.archive.json");
    assert!(without["definitions"]["sections"]["ConductivityTwoElectrodeParameters"]["quantities"]["temperature"]
        .get("unit")
        .is_none());
    assert!(!plain.keys().any(|name| name.starts_with("instances/")), "a request on its own brings no instance");
    assert_eq!(status_of(rig.download("/api/v1/export/nomad", &[("all", "true")])), 403);
    let everything = unzip(&admin.download("/api/v1/export/nomad", &[("all", "true")]).unwrap());
    assert!(
        everything.keys().filter(|name| name.starts_with("instances/") && name.ends_with(".archive.json")).count() >= 5
    );
    assert_eq!(status_of(admin.download("/api/v1/export/nomad", &[])), 400);
}

#[test]
fn branding_and_the_app_manifest() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &[]);
    // Readable without signing in: the sign-in page shows it.
    let anonymous = |path: &str| -> String {
        let mut stream = std::net::TcpStream::connect(server.url.trim_start_matches("http://")).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n").unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    };
    assert!(anonymous("/api/v1/branding").contains(r#""name":"finales""#));
    assert!(anonymous("/api/v1/me").starts_with("HTTP/1.1 401"));

    let brand = obj! { "name" => "Pole Lab", "tagline" => "Cells, from order to end of life.", "accent" => "#0B6E4F", "logo" => "data:image/svg+xml;base64,PHN2Zy8+" };
    assert_eq!(status_of(ada.put("/api/v1/branding", &brand)), 403);
    let saved = admin.put("/api/v1/branding", &brand).unwrap();
    assert_eq!((saved["name"].as_str(), saved["accent"].as_str()), (Some("Pole Lab"), Some("#0b6e4f")));
    assert_eq!(status_of(admin.put("/api/v1/branding", &obj! { "accent" => "green" })), 422);
    assert_eq!(status_of(admin.put("/api/v1/branding", &obj! { "logo" => "data:text/html;base64,PGh0bWw+" })), 422);
    assert_eq!(ada.get("/api/v1/branding", &[]).unwrap()["tagline"], Json::from("Cells, from order to end of life."));

    let manifest = anonymous("/manifest.webmanifest");
    assert!(
        manifest.contains("application/manifest+json")
            && manifest.contains(r#""name":"Pole Lab""#)
            && manifest.contains(r##""theme_color":"#0b6e4f""##)
    );
    assert!(manifest.contains(r#""display":"standalone""#));

    // An Android app built around the site is named here; until then
    // there is no statement to serve.
    assert!(anonymous("/.well-known/assetlinks.json").starts_with("HTTP/1.1 404"));
    let fingerprint = ["AB"; 32].join(":");
    let mut with_app = brand.clone();
    with_app.as_object_mut().unwrap().insert("android_package", Json::from("org.example.polelab"));
    assert_eq!(status_of(admin.put("/api/v1/branding", &with_app)), 422, "a package needs a fingerprint");
    with_app.as_object_mut().unwrap().insert("android_fingerprints", Json::from(fingerprint.to_lowercase().as_str()));
    admin.put("/api/v1/branding", &with_app).unwrap();
    let links = anonymous("/.well-known/assetlinks.json");
    assert!(links.contains(r#""package_name":"org.example.polelab""#) && links.contains(&fingerprint), "{links}");
    assert!(links.contains("delegate_permission/common.handle_all_urls"));
    admin.put("/api/v1/branding", &brand).unwrap();
    // An empty document puts the defaults back.
    assert_eq!(admin.put("/api/v1/branding", &Json::object()).unwrap()["name"], Json::from("finales"));
}
