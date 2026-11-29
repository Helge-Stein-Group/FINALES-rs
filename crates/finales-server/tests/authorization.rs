//! Who may read or change what, over real HTTP: for each rule, someone
//! unrelated is refused and whoever it concerns goes on as before.

mod support;

use finales_core::{obj, Json};
use finales_server::entities::Form;
use finales_tenant::client::request_body;
use finales_tenant::Client;
use support::*;

fn offers(pairs: &[(&str, &str)]) -> Vec<Json> {
    pairs.iter().map(|(q, m)| obj! { "quantity" => *q, "method" => *m, "limitations" => Json::Arr(vec![]) }).collect()
}

/// An installation with a research group that asks (Ada), a lab that
/// answers (Lena), a modeler (Mia) and someone from purchasing (Omar),
/// whose tenant has nothing to do with either.
struct World {
    server: TestServer,
    admin: Client,
    ada: Client,
    lena: Client,
    mia: Client,
    omar: Client,
    research: String,
    lab: String,
    purchasing: String,
}

fn world_with(server: TestServer) -> World {
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let lena = server.user("lena", &["lab"]);
    let mia = server.user("mia", &["modeler"]);
    let omar = server.user("omar", &["purchasing"]);
    let capability = obj! {
        "quantity" => "composition", "method" => "edx",
        "json_schema_specifications" => obj! {
            "title" => "EdxInput", "type" => "object",
            "properties" => obj! { "sample" => obj! { "type" => "string" } },
            "required" => vec!["sample"],
        },
        "json_schema_result_output" => obj! {
            "title" => "EdxOutput", "type" => "object",
            "properties" => obj! { "platinum_at_percent" => obj! { "type" => "number" }, "measured_by" => obj! { "type" => "string" } },
            "required" => vec!["platinum_at_percent"],
        },
    };
    admin.post("/api/v1/capabilities", &capability).unwrap();
    let tenant = |spec: Json| admin.post("/api/v1/tenants", &spec).unwrap().str_at("uuid").unwrap().to_string();
    let research =
        tenant(obj! { "name" => "Research group", "members" => vec!["ada"], "limitations" => Json::Arr(vec![]) });
    let lab =
        tenant(obj! { "name" => "Lab", "members" => vec!["lena"], "limitations" => offers(&[("composition", "edx")]) });
    let purchasing =
        tenant(obj! { "name" => "Purchasing", "members" => vec!["omar"], "limitations" => Json::Arr(vec![]) });
    World { server, admin, ada, lena, mia, omar, research, lab, purchasing }
}

fn world() -> World {
    world_with(TestServer::new())
}

/// One request over a connection of its own; the status and the body.
fn raw(url: &str, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, String) {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(url.trim_start_matches("http://")).unwrap();
    let authorization = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\nContent-Type: application/json\r\n{authorization}Content-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body.as_bytes()).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let status = reply.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("a status line");
    (status, reply.split_once("\r\n\r\n").map(|(_, body)| body.to_string()).unwrap_or_default())
}

impl World {
    /// `DELETE path` as `name`; the status of the reply.
    fn delete(&self, name: &str, path: &str) -> u16 {
        let sign_in = obj! { "username" => name, "password" => PASSWORD };
        let (_, reply) = raw(&self.server.url, "POST", "/user_management/authenticate", None, &sign_in.to_compact());
        let token = Json::parse(&reply).unwrap().str_at("access_token").unwrap().to_string();
        raw(&self.server.url, "DELETE", path, Some(&token), "").0
    }

    fn ask(&self) -> String {
        let body = request_body("composition", &["edx"], &obj! { "sample" => "wafer 17" }, &self.research);
        self.ada.post("/requests/", &body).unwrap().as_str().unwrap().to_string()
    }

    fn request(&self, id: &str) -> Json {
        self.admin.get(&format!("/api/v1/requests/{id}"), &[]).unwrap()
    }
}

fn result_for(id: &str, tenant: &str) -> Json {
    obj! {
        "data" => obj! { "platinum_at_percent" => 42.5, "measured_by" => "a program" },
        "quantity" => "composition", "method" => vec!["edx"],
        "parameters" => obj! { "edx" => obj! { "sample" => "wafer 17" } },
        "tenant_uuid" => tenant, "request_uuid" => id,
    }
}

fn set_status(client: &Client, id: &str, status: &str) -> Result<Json, finales_tenant::ClientError> {
    client.post_query(&format!("/requests/{id}/update_status/"), &[("request_id", id), ("new_status", status)])
}

/// A process that waits for someone of the lab, then for a message.
fn campaign() -> String {
    bpmn(
        "campaign",
        r#"<bpmn:message id="m1" name="go-on"><bpmn:extensionElements><zeebe:subscription correlationKey="= batch"/></bpmn:extensionElements></bpmn:message>"#,
        &format!(
            r#"<bpmn:startEvent id="s"/>
               <bpmn:userTask id="check" name="Check the batch">
                 <bpmn:extensionElements><zeebe:assignmentDefinition candidateGroups="lab"/></bpmn:extensionElements>
               </bpmn:userTask>
               <bpmn:intermediateCatchEvent id="wait" name="Go on"><bpmn:messageEventDefinition messageRef="m1"/></bpmn:intermediateCatchEvent>
               <bpmn:endEvent id="e"/>{}{}{}"#,
            flow("a", "s", "check", ""),
            flow("b", "check", "wait", ""),
            flow("c", "wait", "e", ""),
        ),
    )
}

/// A process that answers requests for composition/edx once someone has
/// measured.
fn edx_process(id: &str) -> String {
    bpmn(
        id,
        r#"<bpmn:message id="m" name="finales:composition/edx"/>"#,
        &format!(
            r#"<bpmn:startEvent id="asked"><bpmn:messageEventDefinition messageRef="m"/></bpmn:startEvent>
               <bpmn:userTask id="measure" name="Measure"/>
               <bpmn:endEvent id="answer"><bpmn:extensionElements><zeebe:taskDefinition type="finales.result"/>
                 <zeebe:ioMapping><zeebe:input source="= platinum" target="platinum_at_percent"/></zeebe:ioMapping>
               </bpmn:extensionElements><bpmn:messageEventDefinition/></bpmn:endEvent>{}{}"#,
            flow("f1", "asked", "measure", ""),
            flow("f2", "measure", "answer", ""),
        ),
    )
}

/// A process that stops at once with an incident: it asks for something
/// with parameters that do not fit.
fn broken() -> String {
    bpmn(
        "broken",
        "",
        &format!(
            r#"<bpmn:startEvent id="s"/>
               <bpmn:serviceTask id="ask" name="Ask">
                 <bpmn:extensionElements>
                   <zeebe:taskDefinition type="finales.request"/>
                   <zeebe:taskHeaders>
                     <zeebe:header key="quantity" value="composition"/>
                     <zeebe:header key="methods" value="edx"/>
                   </zeebe:taskHeaders>
                 </bpmn:extensionElements>
               </bpmn:serviceTask>
               <bpmn:endEvent id="e"/>{}{}"#,
            flow("a", "s", "ask", ""),
            flow("b", "ask", "e", ""),
        ),
    )
}

fn start(client: &Client, process: &str, variables: Json) -> String {
    let started =
        client.post("/api/v1/instances", &obj! { "process_id" => process, "variables" => variables }).unwrap();
    started.str_at("key").unwrap().to_string()
}

fn open_task(client: &Client, name: &str) -> String {
    let open = client.get("/api/v1/tasks", &[("view", "open")]).unwrap();
    let task = open["items"].as_array().unwrap().iter().find(|t| t["name"] == Json::from(name)).cloned();
    task.unwrap_or_else(|| panic!("there is no open task {name}")).str_at("key").unwrap().to_string()
}

/// C3: a result is accepted only in the name of a registered tenant the
/// poster acts for, and only from the tenant the request is with.
#[test]
fn results_come_only_from_the_tenant_a_request_is_with() {
    let w = world();
    let unknown = "0f8fad5b-d9cb-469f-a165-70867728950e";

    // Requests, too, are posted as a registered tenant of one's own.
    let stray = request_body("composition", &["edx"], &obj! { "sample" => "x" }, unknown);
    assert_eq!(status_of(w.omar.post("/requests/", &stray)), 400);
    let theirs = request_body("composition", &["edx"], &obj! { "sample" => "x" }, &w.research);
    assert_eq!(status_of(w.omar.post("/requests/", &theirs)), 403);
    w.admin.patch(&format!("/api/v1/tenants/{}", w.purchasing), &obj! { "is_active" => false }).unwrap();
    let inactive = request_body("composition", &["edx"], &obj! { "sample" => "x" }, &w.purchasing);
    assert_eq!(status_of(w.omar.post("/requests/", &inactive)), 400);
    w.admin.patch(&format!("/api/v1/tenants/{}", w.purchasing), &obj! { "is_active" => true }).unwrap();

    // Lena reserves the request the FINALES2 way; it is with her lab then.
    let id = w.ask();
    set_status(&w.lena, &id, "reserved").unwrap();
    assert_eq!(w.request(&id)["served_by"], Json::from(w.lab.as_str()));

    // Omar cannot answer it: not under an invented tenant id, not in the
    // name of the lab, not in the name of his own tenant.
    assert_eq!(status_of(w.omar.post("/results/", &result_for(&id, unknown))), 400);
    assert_eq!(status_of(w.omar.post("/results/", &result_for(&id, &w.lab))), 403);
    let own = w.omar.post("/results/", &result_for(&id, &w.purchasing));
    assert!(detail_of(own).contains("does not offer"));
    // Nor a request that nobody has taken yet: his tenant does not offer
    // what it asks for.
    let open = w.ask();
    let early = w.omar.post("/results/", &result_for(&open, &w.purchasing));
    assert_eq!(status_of(early), 403);
    assert_eq!(w.request(&open)["status"], Json::from("pending"));
    assert_eq!(status_of(w.omar.post("/results/post_unsolicited_result/", &result_for("", &w.lab))), 403);
    assert_eq!(status_of(w.omar.post("/results/post_unsolicited_result/", &result_for("", unknown))), 400);
    assert_eq!(w.request(&id)["status"], Json::from("reserved"));

    // The lab can, and may post what nobody asked for under its own name.
    w.lena.post("/results/", &result_for(&id, &w.lab)).unwrap();
    assert_eq!(w.request(&id)["status"], Json::from("resolved"));
    w.lena.post("/results/post_unsolicited_result/", &result_for("", &w.lab)).unwrap();

    // What a process serves is answered by that process alone.
    w.admin.post("/api/v1/definitions", &obj! { "xml" => edx_process("edx-by-process") }).unwrap();
    w.admin.patch(&format!("/api/v1/tenants/{}", w.lab), &obj! { "is_active" => false }).unwrap();
    let id = w.ask();
    let handled = w.request(&id);
    assert_eq!(
        (handled["status"].as_str(), handled["served_by_name"].as_str()),
        (Some("reserved"), Some("process-engine"))
    );
    w.admin.patch(&format!("/api/v1/tenants/{}", w.lab), &obj! { "is_active" => true }).unwrap();
    assert_eq!(status_of(w.lena.post("/results/", &result_for(&id, &w.lab))), 403);
    let engine = handled.str_at("served_by").unwrap();
    assert_eq!(status_of(w.lena.post("/results/", &result_for(&id, engine))), 403);
    let task = open_task(&w.admin, "Measure");
    w.admin
        .post(&format!("/api/v1/tasks/{task}/complete"), &obj! { "variables" => obj! { "platinum" => 31.0 } })
        .unwrap();
    let answered = w.request(&id);
    assert_eq!(answered["status"], Json::from("resolved"));
    assert_eq!(answered["result_records"][0]["tenant_name"], Json::from("process-engine"));
}

/// C4: the requester retracts, a tenant that offers it reserves, and
/// whoever has it or asked for it gives it back; a result's status is its
/// tenant's to change.
#[test]
fn status_changes_are_for_the_tenants_concerned() {
    let w = world();
    let id = w.ask();

    assert_eq!(status_of(set_status(&w.omar, &id, "retracted")), 403);
    assert_eq!(status_of(set_status(&w.omar, &id, "reserved")), 403);
    assert_eq!(status_of(set_status(&w.ada, &id, "reserved")), 403, "the requester offers nothing");
    assert_eq!(status_of(set_status(&w.lena, &id, "retracted")), 403, "the lab did not ask");
    assert_eq!(w.request(&id)["status"], Json::from("pending"));

    set_status(&w.lena, &id, "reserved").unwrap();
    assert_eq!(status_of(set_status(&w.omar, &id, "pending")), 403);
    assert_eq!(w.request(&id)["status"], Json::from("reserved"));
    // The requester may take it back; so may whoever reserved it.
    set_status(&w.ada, &id, "pending").unwrap();
    assert_eq!(w.request(&id)["served_by"], Json::Null);
    set_status(&w.lena, &id, "reserved").unwrap();
    set_status(&w.lena, &id, "pending").unwrap();
    set_status(&w.admin, &id, "reserved").unwrap();
    set_status(&w.admin, &id, "pending").unwrap();
    set_status(&w.ada, &id, "retracted").unwrap();
    assert_eq!(w.request(&id)["status"], Json::from("retracted"));

    // Results.
    let id = w.ask();
    let result = w.lena.post("/results/", &result_for(&id, &w.lab)).unwrap().as_str().unwrap().to_string();
    let mark = |client: &Client, status: &str| {
        client
            .post_query(&format!("/results/{result}/update_status/"), &[("result_id", &result), ("new_status", status)])
    };
    assert_eq!(status_of(mark(&w.omar, "deleted")), 403);
    assert_eq!(status_of(mark(&w.ada, "amended")), 403);
    assert_eq!(w.admin.get(&format!("/results/{result}"), &[]).unwrap()["status"], Json::from("original"));
    mark(&w.lena, "amended").unwrap();
    mark(&w.admin, "deleted").unwrap();
    assert_eq!(w.admin.get(&format!("/results/{result}"), &[]).unwrap()["status"], Json::from("deleted"));

    // The pending requests of a tenant are listed for those who act for it.
    let named = [("tenant_uuid", w.lab.as_str())];
    assert_eq!(status_of(w.omar.get("/pending_requests/", &named)), 403);
    w.lena.get("/pending_requests/", &named).unwrap();
    w.omar.get("/pending_requests/", &[]).unwrap();
}

/// H5: a process instance is read by those it concerns and steered by
/// whoever started it, its tenant, modelers and administrators.
#[test]
fn process_instances_are_for_those_they_concern() {
    let w = world();
    w.mia.post("/api/v1/definitions", &obj! { "xml" => campaign() }).unwrap();
    w.mia.post("/api/v1/definitions", &obj! { "xml" => broken() }).unwrap();
    let key = start(&w.ada, "campaign", obj! { "batch" => "B-7", "secret" => "recipe" });
    let failed = start(&w.ada, "broken", Json::object());
    let path = format!("/api/v1/instances/{key}");
    let none = Json::object();

    // Omar has nothing to do with it.
    assert_eq!(status_of(w.omar.get(&path, &[])), 403);
    assert_eq!(status_of(w.omar.get(&format!("{path}/record"), &[])), 403);
    assert_eq!(status_of(w.omar.get(&format!("{path}/replays"), &[])), 403);
    assert_eq!(w.omar.get("/api/v1/instances", &[]).unwrap()["total"], Json::Int(0));
    assert_eq!(w.omar.get("/api/v1/incidents", &[]).unwrap(), Json::Arr(vec![]));
    assert_eq!(w.omar.get("/api/v1/overview", &[]).unwrap()["incidents"], Json::Arr(vec![]));
    let change = obj! { "variables" => obj! { "secret" => "changed" } };
    assert_eq!(status_of(w.omar.patch(&format!("{path}/variables"), &change)), 403);
    assert_eq!(status_of(w.omar.post(&format!("{path}/cancel"), &none)), 403);
    assert_eq!(status_of(w.omar.post(&format!("{path}/replay"), &none)), 403);
    let incidents = w.ada.get("/api/v1/incidents", &[]).unwrap();
    assert_eq!(incidents.as_array().unwrap().len(), 1, "{incidents}");
    let retry = format!("/api/v1/incidents/{}/retry", incidents[0].str_at("key").unwrap());
    assert_eq!(status_of(w.omar.post(&retry, &none)), 403);
    assert_eq!(
        status_of(w.omar.post("/api/v1/forms/evaluate", &obj! { "task" => open_task(&w.lena, "Check the batch") })),
        403
    );

    // Lena has a task of it: she may look, not steer.
    assert_eq!(w.lena.get(&path, &[]).unwrap()["variables"]["secret"], Json::from("recipe"));
    assert_eq!(w.lena.get("/api/v1/instances", &[]).unwrap()["total"], Json::Int(1));
    assert_eq!(status_of(w.lena.patch(&format!("{path}/variables"), &change)), 403);
    assert_eq!(status_of(w.lena.post(&format!("{path}/cancel"), &none)), 403);
    let task = open_task(&w.lena, "Check the batch");
    w.lena.post(&format!("/api/v1/tasks/{task}/complete"), &none).unwrap();
    w.lena.get(&path, &[]).unwrap();

    // The message it waits for comes from someone who may steer it.
    let message = obj! { "name" => "go-on", "correlation_key" => "B-7" };
    assert_eq!(status_of(w.omar.post("/api/v1/messages", &message)), 403);
    assert_eq!(status_of(w.lena.post("/api/v1/messages", &message)), 403);
    assert_eq!(w.ada.get(&path, &[]).unwrap()["state"], Json::from("active"));

    // Ada started it; Mia is a modeler; the administrator may always.
    assert_eq!(w.ada.get("/api/v1/instances", &[]).unwrap()["total"], Json::Int(2));
    assert_eq!(w.mia.get("/api/v1/instances", &[]).unwrap()["total"], Json::Int(2));
    w.ada.patch(&format!("{path}/variables"), &change).unwrap();
    assert_eq!(w.mia.get(&path, &[]).unwrap()["variables"]["secret"], Json::from("changed"));
    w.ada.get(&format!("{path}/replays"), &[]).unwrap();
    assert_eq!(w.ada.post("/api/v1/messages", &message).unwrap()["delivered"], Json::Int(1));
    assert_eq!(w.admin.get(&path, &[]).unwrap()["state"], Json::from("completed"));
    w.ada.post(&format!("{path}/replay"), &none).unwrap();
    w.ada.post(&format!("/api/v1/instances/{failed}/cancel"), &none).unwrap();

    // A tenant's own workflow is its members' to steer, and whoever asked
    // may look at it.
    w.admin.post("/api/v1/definitions", &obj! { "xml" => edx_process("edx-workflow") }).unwrap();
    let spec = obj! {
        "name" => "Analytics lab", "kind" => "human", "members" => vec!["lena"],
        "limitations" => offers(&[("composition", "edx")]),
        "workflows" => obj! { "composition/edx" => "edx-workflow" },
    };
    w.admin.post("/api/v1/tenants", &spec).unwrap();
    w.admin.patch(&format!("/api/v1/tenants/{}", w.lab), &obj! { "is_active" => false }).unwrap();
    let id = w.ask();
    let internal = w.request(&id).str_at("handler").unwrap().to_string();
    let workflow = format!("/api/v1/instances/{internal}");
    assert_eq!(status_of(w.omar.get(&workflow, &[])), 403);
    w.ada.get(&workflow, &[]).unwrap();
    assert_eq!(status_of(w.ada.post(&format!("{workflow}/cancel"), &none)), 403);
    w.lena.patch(&format!("{workflow}/variables"), &obj! { "variables" => obj! { "note" => "ours" } }).unwrap();

    // Starting a process by a message stays open to everyone.
    let intake = bpmn(
        "intake",
        r#"<bpmn:message id="m1" name="sample-in"/>"#,
        &format!(
            r#"<bpmn:startEvent id="s"><bpmn:messageEventDefinition messageRef="m1"/></bpmn:startEvent>
               <bpmn:endEvent id="e"/>{}"#,
            flow("a", "s", "e", "")
        ),
    );
    w.mia.post("/api/v1/definitions", &obj! { "xml" => intake }).unwrap();
    let begun = w.omar.post("/api/v1/messages", &obj! { "name" => "sample-in" }).unwrap();
    assert_eq!((begun["started"].as_i64(), begun["delivered"].as_i64()), (Some(1), Some(0)));
}

/// H6 and L7: notes, files, records and exports follow what they belong
/// to, and nothing is attached to what one cannot see.
#[test]
fn notes_files_and_exports_follow_what_they_belong_to() {
    let w = world();
    w.mia.post("/api/v1/definitions", &obj! { "xml" => campaign() }).unwrap();
    let key = start(&w.ada, "campaign", obj! { "batch" => "B-8" });
    let on_instance = [("target_kind", "instance"), ("target_id", key.as_str()), ("filename", "plan.txt")];
    let file = w.ada.upload("/api/v1/attachments", &on_instance, "text/plain", b"the plan").unwrap();
    let file = file.str_at("id").unwrap().to_string();
    let note = obj! { "text" => "keep cold", "target_kind" => "instance", "target_id" => key.as_str() };
    w.ada.post("/api/v1/notes", &note).unwrap();
    let journal = [("target_kind", "instance"), ("target_id", key.as_str())];

    // Omar: no reading, no attaching.
    assert_eq!(status_of(w.omar.get(&format!("/api/v1/attachments/{file}"), &[])), 403);
    assert_eq!(status_of(w.omar.download(&format!("/api/v1/attachments/{file}/content"), &[])), 403);
    assert_eq!(status_of(w.omar.get("/api/v1/journal", &journal)), 403);
    assert_eq!(status_of(w.omar.upload("/api/v1/attachments", &on_instance, "text/plain", b"mine")), 403);
    assert_eq!(status_of(w.omar.post("/api/v1/notes", &note)), 403);
    let begin = obj! { "filename" => "big.bin", "size" => 4, "target_kind" => "instance", "target_id" => key.as_str() };
    assert_eq!(status_of(w.omar.post("/api/v1/uploads", &begin)), 403);
    let nowhere = [("target_kind", "request"), ("target_id", "0f8fad5b-d9cb-469f-a165-70867728950e")];
    assert_eq!(status_of(w.omar.upload("/api/v1/attachments", &nowhere, "text/plain", b"x")), 403);
    let on_nothing = obj! { "text" => "x", "target_kind" => "task", "target_id" => "no-such-task" };
    assert_eq!(status_of(w.omar.post("/api/v1/notes", &on_nothing)), 403);
    assert_eq!(status_of(w.omar.download("/api/v1/export/nomad", &[("instance", key.as_str())])), 403);

    // Ada started it, Lena works on it: both read; Lena may add to it.
    assert_eq!(w.ada.download(&format!("/api/v1/attachments/{file}/content"), &[]).unwrap(), b"the plan");
    let seen = w.lena.get("/api/v1/journal", &journal).unwrap();
    assert_eq!((seen["notes"].as_array().unwrap().len(), seen["attachments"].as_array().unwrap().len()), (1, 1));
    w.lena.get(&format!("/api/v1/attachments/{file}"), &[]).unwrap();
    w.lena.upload("/api/v1/attachments", &on_instance, "text/plain", b"checked").unwrap();
    w.ada.post("/api/v1/uploads", &begin).unwrap();
    w.ada.download("/api/v1/export/nomad", &[("instance", key.as_str())]).unwrap();

    // What belongs to nothing is its author's alone.
    let loose = w.ada.upload("/api/v1/attachments", &[("filename", "private.txt")], "text/plain", b"mine").unwrap();
    let loose = loose.str_at("id").unwrap().to_string();
    w.ada.post("/api/v1/notes", &obj! { "text" => "to myself" }).unwrap();
    assert_eq!(status_of(w.omar.get(&format!("/api/v1/attachments/{loose}"), &[])), 403);
    let others = w.omar.get("/api/v1/journal", &[("target_kind", "none")]).unwrap();
    assert_eq!((others["notes"].as_array().unwrap().len(), others["attachments"].as_array().unwrap().len()), (0, 0));
    let own = w.ada.get("/api/v1/journal", &[("target_kind", "none")]).unwrap();
    assert_eq!((own["notes"].as_array().unwrap().len(), own["attachments"].as_array().unwrap().len()), (1, 1));
    w.admin.get(&format!("/api/v1/attachments/{loose}"), &[]).unwrap();
    assert_eq!(w.ada.get("/api/v1/journal", &[("mine", "true")]).unwrap()["notes"].as_array().unwrap().len(), 2);

    // Requests are open to every account, and so is what is attached to
    // them; exporting one is for whoever asked or serves it.
    let id = w.ask();
    let on_request = [("target_kind", "request"), ("target_id", id.as_str()), ("filename", "map.csv")];
    let map = w.lena.upload("/api/v1/attachments", &on_request, "text/csv", b"1,2").unwrap();
    w.omar.get(&format!("/api/v1/attachments/{}", map.str_at("id").unwrap()), &[]).unwrap();
    assert_eq!(status_of(w.omar.download("/api/v1/export/nomad", &[("request", id.as_str())])), 403);
    w.ada.download("/api/v1/export/nomad", &[("request", id.as_str())]).unwrap();
    w.lena.download("/api/v1/export/nomad", &[("request", id.as_str())]).unwrap();
    assert_eq!(status_of(w.ada.download("/api/v1/export/nomad", &[("all", "true")])), 403);
}

/// H7: deploying takes a modeler, and a process does not take over what a
/// registered tenant offers unless an administrator or that tenant says so.
#[test]
fn deploying_takes_a_modeler_and_does_not_take_over_a_capability() {
    let w = world();
    // Anyone drafts, checks and starts; not everyone deploys.
    let draft = w.omar.post("/api/v1/models", &obj! { "xml" => campaign() }).unwrap();
    let draft = draft.str_at("id").unwrap().to_string();
    w.omar.post("/api/v1/models/lint", &obj! { "xml" => campaign() }).unwrap();
    assert_eq!(status_of(w.omar.post(&format!("/api/v1/models/{draft}/deploy"), &Json::object())), 403);
    assert_eq!(status_of(w.omar.post("/api/v1/definitions", &obj! { "xml" => campaign() })), 403);
    assert_eq!(w.omar.get("/api/v1/processes", &[]).unwrap()[0]["definition"], Json::Null);
    w.mia.post(&format!("/api/v1/models/{draft}/deploy"), &Json::object()).unwrap();
    start(&w.omar, "campaign", obj! { "batch" => "B-9" });

    // The lab offers composition/edx: a modeler's process may not answer
    // requests for it in the lab's place.
    let taking = w.mia.post("/api/v1/definitions", &obj! { "xml" => edx_process("edx-grab") });
    assert_eq!(status_of(taking), 403);
    let own = w.mia.post("/api/v1/models", &obj! { "xml" => edx_process("edx-grab") }).unwrap();
    let grab = format!("/api/v1/models/{}/deploy", own.str_at("id").unwrap());
    assert_eq!(status_of(w.mia.post(&grab, &Json::object())), 403);
    let id = w.ask();
    assert_eq!(w.request(&id)["status"], Json::from("pending"), "nothing took the request");

    // An administrator decides otherwise; and once a tenant has named a
    // process as its workflow, modelers maintain it.
    w.admin.post("/api/v1/definitions", &obj! { "xml" => edx_process("edx-workflow") }).unwrap();
    assert_eq!(status_of(w.mia.post("/api/v1/definitions", &obj! { "xml" => edx_process("edx-workflow") })), 403);
    let spec = obj! {
        "name" => "Analytics lab", "kind" => "human", "members" => vec!["lena"],
        "limitations" => offers(&[("composition", "edx")]),
        "workflows" => obj! { "composition/edx" => "edx-workflow" },
    };
    w.admin.post("/api/v1/tenants", &spec).unwrap();
    let again = w.mia.post("/api/v1/definitions", &obj! { "xml" => edx_process("edx-workflow") }).unwrap();
    assert_eq!(again["version"], Json::Int(2));
}

/// M9: forms and drafts belong to whoever made them.
#[test]
fn forms_and_drafts_have_owners() {
    let w = world();
    let form = |label: &str| {
        obj! { "name" => "Sample sheet", "schema" => obj! { "type" => "default", "components" => vec![
            obj! { "type" => "textfield", "key" => "sample", "label" => label },
        ] } }
    };
    let saved = w.ada.put("/api/v1/forms/sample-sheet", &form("Sample")).unwrap();
    assert_eq!(saved["created_by"], Json::from("ada"));
    assert_eq!(status_of(w.omar.put("/api/v1/forms/sample-sheet", &form("Mine now"))), 403);
    assert_eq!(w.delete("omar", "/api/v1/forms/sample-sheet"), 403);
    w.omar.get("/api/v1/forms/sample-sheet", &[]).unwrap();
    w.omar.put("/api/v1/forms/omars-own", &form("Order")).unwrap();
    assert_eq!(w.ada.put("/api/v1/forms/sample-sheet", &form("Sample id")).unwrap()["version"], Json::Int(2));
    let by_modeler = w.mia.put("/api/v1/forms/sample-sheet", &form("Sample number")).unwrap();
    assert_eq!((by_modeler["created_by"].as_str(), by_modeler["updated_by"].as_str()), (Some("ada"), Some("mia")));

    // The members of a tenant that answers with a form keep it up.
    assert_eq!(status_of(w.lena.put("/api/v1/forms/sample-sheet", &form("Ours"))), 403);
    let spec = obj! {
        "name" => "Analytics lab", "kind" => "human", "members" => vec!["lena"],
        "limitations" => offers(&[("composition", "edx")]),
        "forms" => obj! { "composition/edx" => "sample-sheet" },
    };
    w.admin.post("/api/v1/tenants", &spec).unwrap();
    w.lena.put("/api/v1/forms/sample-sheet", &form("Ours")).unwrap();

    // A form from before owners were recorded: modelers and administrators.
    w.server
        .app
        .transact(|db| {
            db.forms.put(Form {
                id: "old-form".into(),
                name: "Old".into(),
                schema: form("Old")["schema"].clone(),
                version: 1,
                updated_at: "2025-01-01T00:00:00Z".into(),
                updated_by: Some("ada".into()),
                created_by: None,
            });
            Ok(())
        })
        .unwrap();
    assert_eq!(status_of(w.ada.put("/api/v1/forms/old-form", &form("Old"))), 403);
    w.mia.put("/api/v1/forms/old-form", &form("Old")).unwrap();
    assert_eq!(w.delete("admin", "/api/v1/forms/old-form"), 200);
    assert_eq!(w.delete("ada", "/api/v1/forms/sample-sheet"), 200);

    // Drafts.
    let draft = w.ada.post("/api/v1/models", &obj! { "name" => "Ada's process" }).unwrap();
    let path = format!("/api/v1/models/{}", draft.str_at("id").unwrap());
    let xml = w.ada.get(&path, &[]).unwrap().str_at("xml").unwrap().to_string();
    assert_eq!(status_of(w.omar.put(&path, &obj! { "xml" => campaign() })), 403);
    assert_eq!(w.delete("omar", &path), 403);
    assert_eq!(w.omar.get(&path, &[]).unwrap().str_at("xml"), Some(xml.as_str()));
    w.ada.put(&path, &obj! { "xml" => xml.as_str() }).unwrap();
    w.mia.put(&path, &obj! { "xml" => xml.as_str() }).unwrap();
    assert_eq!(w.delete("ada", &path), 200);
}

/// L2 and L6: what describes the installation, and the dump of all of it,
/// are for administrators.
#[test]
fn the_installation_is_described_and_dumped_for_administrators_only() {
    let mut settings = config();
    settings.dump_key = Some("a-long-key-for-the-dump".into());
    let w = world_with(TestServer::start(settings));
    assert_eq!(status_of(w.omar.get("/api/v1/admin/info", &[])), 403);
    assert_eq!(status_of(w.mia.get("/api/v1/admin/info", &[])), 403);
    assert!(w.admin.get("/api/v1/admin/info", &[]).unwrap()["version"].as_str().is_some());

    assert_eq!(status_of(w.omar.get("/database_dump/a-long-key-for-the-dump", &[])), 403);
    assert_eq!(status_of(w.admin.get("/database_dump/not-the-key", &[])), 400);
    assert!(w.admin.get("/database_dump/a-long-key-for-the-dump", &[]).unwrap().as_object().is_some());
}
