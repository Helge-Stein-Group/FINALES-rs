//! End-to-end tests over real HTTP: the FINALES2 routes, the process
//! routes, and the places where the two meet.

mod support;

use finales_core::{obj, Json};
use finales_server::{Config, ResultValidation};
use finales_tenant::{Client, ClientError};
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

/// Registers a tenant that offers the given capabilities and returns its id.
fn tenant(admin: &Client, name: &str, offers: &[(&str, &str)], members: &[&str]) -> String {
    let limitations: Vec<Json> = offers
        .iter()
        .map(|(q, m)| obj! { "quantity" => *q, "method" => *m, "limitations" => Json::Arr(vec![]) })
        .collect();
    let created = admin
        .post("/api/v1/tenants", &obj! { "name" => name, "limitations" => limitations, "contact_person" => "Test", "members" => members.to_vec() })
        .unwrap();
    created.str_at("uuid").unwrap().to_string()
}

fn result_body(request: &str, tenant_uuid: &str, quantity: &str, method: &str, parameters: &Json, data: Json) -> Json {
    let mut per_method = finales_core::Map::new();
    per_method.insert(method, parameters.clone());
    obj! {
        "data" => data, "quantity" => quantity, "method" => vec![method], "parameters" => Json::Obj(per_method),
        "tenant_uuid" => tenant_uuid, "request_uuid" => request,
    }
}

fn reserve(client: &Client, request: &str) -> Result<Json, ClientError> {
    client.post_query(
        &format!("/requests/{request}/update_status/"),
        &[("request_id", request), ("new_status", "reserved"), ("status_change_message", "taken")],
    )
}

#[test]
fn the_finales2_routes_behave_like_the_original() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    admin.post("/api/v1/capabilities", &fixture("example_q1m1.json")).unwrap();
    admin.post("/api/v1/capabilities", &fixture("example_q2m1.json")).unwrap();
    assert_eq!(
        status_of(admin.post("/api/v1/capabilities", &fixture("example_q1m1.json"))),
        400,
        "duplicates are refused"
    );
    let registered = admin.post("/api/v1/tenants", &fixture("example_tenant.json")).unwrap();
    let tenant_uuid = registered.str_at("uuid").unwrap().to_string();

    assert_eq!(admin.get("/", &[]).unwrap().as_str().unwrap(), "Hello! This is finales-rs, speaking the FINALES2 API.");
    let me = admin.get("/test", &[]).unwrap();
    assert_eq!(me.str_at("username"), Some("admin"));
    assert!(me.get("password_hash").is_none() && me.get("password").is_none());

    // Only what an active tenant offers is "currently available".
    let names = |list: Json| -> Vec<String> {
        list.as_array().unwrap().iter().map(|c| c.str_at("method").unwrap().to_string()).collect()
    };
    assert_eq!(names(admin.get("/capabilities/", &[]).unwrap()), ["Example-q1-m1"]);
    assert_eq!(names(admin.get("/capabilities", &[("currently_available", "True")]).unwrap()), ["Example-q1-m1"]);
    assert_eq!(
        names(admin.get("/capabilities/", &[("currently_available", "false")]).unwrap()),
        ["Example-q1-m1", "Example-q2-m1"]
    );
    let limitations = admin.get("/limitations/", &[]).unwrap();
    assert_eq!(limitations[0]["quantity"], Json::from("Example-q1"));
    assert_eq!(limitations[0]["limitations"][0]["quality"][0], Json::from("low"));
    let templates = admin.get("/capabilities/templates/", &[("quantity", "Example-q1")]).unwrap();
    assert!(templates["Example-q1-Example-q1-m1"]["input_template"].get("temperature").is_some(), "{templates}");
    // Registering a tenant registers that tenant and nothing besides.
    let tenants = admin.get("/tenants/", &[]).unwrap();
    assert_eq!(tenants.as_array().unwrap().len(), 1, "{tenants}");
    assert_eq!(tenants[0]["name"], Json::from("Example-t1"));

    // A request, from posting to its result.
    let parameters = obj! { "temperature" => 250.5, "quality" => "high" };
    let request = finales_tenant::client::request_body("Example-q1", &["Example-q1-m1"], &parameters, &tenant_uuid);
    let id = admin.post("/requests/", &request).unwrap().as_str().unwrap().to_string();
    let invalid = finales_tenant::client::request_body(
        "Example-q1",
        &["Example-q1-m1"],
        &obj! { "temperature" => "warm" },
        &tenant_uuid,
    );
    let complaint = detail_of(admin.post("/requests/", &invalid));
    assert!(complaint.contains("temperature") && complaint.contains("expected number"), "{complaint}");
    let unknown = finales_tenant::client::request_body("Nothing", &["Example-q1-m1"], &parameters, &tenant_uuid);
    assert_eq!(detail_of(admin.post("/requests/", &unknown)), "No records for this quantity: Nothing");

    let pending = admin.get("/pending_requests/", &[]).unwrap();
    assert_eq!(pending.as_array().unwrap().len(), 1);
    assert_eq!(pending[0]["uuid"], Json::from(id.as_str()));
    assert_eq!(pending[0]["request"]["parameters"]["Example-q1-m1"]["temperature"], Json::Float(250.5));
    assert_eq!(admin.get("/pending_requests/", &[("quantity", "Example-q2")]).unwrap(), Json::Arr(vec![]));
    assert_eq!(admin.get(&format!("/requests/{id}"), &[]).unwrap()["status"], Json::from("pending"));

    assert_eq!(reserve(&admin, &id).unwrap().as_str().unwrap(), "Successful change of status to reserved");
    assert_eq!(admin.get("/pending_requests/", &[]).unwrap(), Json::Arr(vec![]));
    assert!(detail_of(reserve(&admin, &id)).contains("only a pending request can"), "a reservation is exclusive");
    assert_eq!(
        status_of(
            admin.post_query(
                &format!("/requests/{id}/update_status/"),
                &[("request_id", &id), ("new_status", "resolved")]
            )
        ),
        400,
        "resolved is set by the server alone"
    );

    let data = obj! { "quantity_value" => 1.25 };
    let result = result_body(&id, &tenant_uuid, "Example-q1", "Example-q1-m1", &parameters, data.clone());
    let result_id = admin.post("/results/", &result).unwrap().as_str().unwrap().to_string();
    assert_eq!(admin.get(&format!("/requests/{id}"), &[]).unwrap()["status"], Json::from("resolved"));
    let fetched = admin.get(&format!("/results_requested/{id}"), &[]).unwrap();
    assert_eq!(fetched["uuid"], Json::from(result_id.as_str()));
    assert_eq!(fetched["result"]["data"], data);
    assert_eq!(fetched["result"]["method"], obj! { "m" => vec!["Example-q1-m1"] }["m"]);
    assert_eq!(admin.get(&format!("/results/{result_id}"), &[]).unwrap()["status"], Json::from("original"));
    assert_eq!(admin.get("/results_requested/", &[("quantity", "Example-q1")]).unwrap().as_array().unwrap().len(), 1);
    assert_eq!(admin.get("/all_requests/", &[]).unwrap().as_array().unwrap().len(), 1);

    // Statuses of results.
    let change = |status: &str| {
        admin.post_query(
            &format!("/results/{result_id}/update_status/"),
            &[("result_id", result_id.as_str()), ("new_status", status)],
        )
    };
    assert_eq!(change("amended").unwrap().as_str().unwrap(), "Successful change of status to amended");
    assert_eq!(status_of(change("original")), 400);

    // An unsolicited result brings its own request.
    let unsolicited = result_body("", &tenant_uuid, "Example-q1", "Example-q1-m1", &parameters, data);
    let unsolicited_id = admin.post("/results/post_unsolicited_result/", &unsolicited).unwrap();
    let stored = admin.get(&format!("/results/{}", unsolicited_id.as_str().unwrap()), &[]).unwrap();
    let its_request = stored["result"]["request_uuid"].as_str().unwrap().to_string();
    assert_eq!(admin.get(&format!("/requests/{its_request}"), &[]).unwrap()["status"], Json::from("unsolicited"));

    // The dump endpoint is closed unless a key is configured.
    assert_eq!(status_of(admin.get("/database_dump/anything", &[])), 400);
    // And nothing works without signing in.
    let stranger = Client::new(&server.url, "nobody", "wrong-password").unwrap();
    assert_eq!(status_of(stranger.get("/capabilities/", &[])), 401);
}

#[test]
fn result_data_is_checked_as_configured() {
    for mode in [ResultValidation::Strict, ResultValidation::Warn, ResultValidation::Off] {
        let server = TestServer::start(Config { result_validation: mode, ..config() }).with_published_capabilities();
        let admin = server.user("admin", &["admin"]);
        let tenant_uuid = tenant(&admin, "Bench", &[("conductivity", "two_electrode")], &[]);
        let parameters = conductivity_parameters(0.1);
        let request =
            finales_tenant::client::request_body("conductivity", &["two_electrode"], &parameters, &tenant_uuid);
        let id = admin.post("/requests/", &request).unwrap().as_str().unwrap().to_string();
        let wrong = obj! { "conductivity" => obj! { "values" => "high" } };
        let outcome = admin
            .post("/results/", &result_body(&id, &tenant_uuid, "conductivity", "two_electrode", &parameters, wrong));
        match mode {
            ResultValidation::Strict => {
                let complaint = detail_of(outcome);
                assert!(
                    complaint.contains("does not match the output schema") && complaint.contains("run_info"),
                    "{complaint}"
                );
                assert_eq!(admin.get(&format!("/requests/{id}"), &[]).unwrap()["status"], Json::from("pending"));
                // The correct result is accepted.
                admin
                    .post(
                        "/results/",
                        &result_body(
                            &id,
                            &tenant_uuid,
                            "conductivity",
                            "two_electrode",
                            &parameters,
                            conductivity_result(0.9),
                        ),
                    )
                    .unwrap();
            }
            ResultValidation::Warn | ResultValidation::Off => {
                outcome.unwrap();
                let detail = admin.get(&format!("/api/v1/requests/{id}"), &[]).unwrap();
                let noted = detail["result_records"][0]["schema_violations"].as_array().unwrap().len();
                assert_eq!(noted > 0, mode == ResultValidation::Warn, "{detail}");
            }
        }
        // A result for something that was not asked for is refused in every mode.
        let other = admin.post("/requests/", &request).unwrap().as_str().unwrap().to_string();
        let mismatch = result_body(
            &other,
            &tenant_uuid,
            "conductivity",
            "molecular_dynamics",
            &parameters,
            conductivity_result(0.9),
        );
        assert!(detail_of(admin.post("/results/", &mismatch)).contains("asks for conductivity"));
    }
}

#[test]
fn accounts_tenants_and_administration_are_guarded() {
    let server = TestServer::new().with_published_capabilities();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let lena = server.user("lena", &["lab"]);

    assert_eq!(status_of(ada.post("/api/v1/capabilities", &fixture("example_q1m1.json"))), 403);
    assert_eq!(status_of(ada.get("/api/v1/users", &[])), 403);
    assert_eq!(
        status_of(ada.post("/api/v1/tenants", &obj! { "name" => "x", "limitations" => Json::Arr(vec![]) })),
        403
    );
    assert!(admin
        .get("/api/v1/users", &[])
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .all(|u| u.get("password_hash").is_none()));
    let me = ada.get("/api/v1/me", &[]).unwrap();
    assert_eq!((me["is_admin"].as_bool(), me["usergroups"][0].as_str()), (Some(false), Some("research")));

    // Only members act for a tenant that names members.
    let bench = tenant(&admin, "Bench", &[("conductivity", "two_electrode")], &["lena"]);
    let request =
        finales_tenant::client::request_body("conductivity", &["two_electrode"], &conductivity_parameters(0.1), &bench);
    assert_eq!(status_of(ada.post("/requests/", &request)), 403);
    lena.post("/requests/", &request).unwrap();
    assert_eq!(lena.get("/api/v1/me", &[]).unwrap()["tenants"][0]["name"], Json::from("Bench"));
    // Limitations are checked against the capability's parameters.
    let bad = obj! { "name" => "Odd", "limitations" => vec![obj! {
        "quantity" => "conductivity", "method" => "two_electrode", "limitations" => vec![obj! { "temperature" => "warm" }],
    }] };
    assert!(detail_of(admin.post("/api/v1/tenants", &bad))
        .contains("limitations for conductivity/two_electrode are not valid"));
    let missing = obj! { "name" => "Odd", "limitations" => vec![obj! { "quantity" => "conductivity", "method" => "divination", "limitations" => Json::Arr(vec![]) }] };
    assert!(detail_of(admin.post("/api/v1/tenants", &missing)).contains("not currently present in the capabilities"));

    // Passwords: changing one's own, and the lock after repeated failures.
    assert_eq!(
        status_of(ada.post("/api/v1/me/password", &obj! { "current" => "wrong", "new" => "a-new-password" })),
        403
    );
    ada.post("/api/v1/me/password", &obj! { "current" => "password-of-ada", "new" => "a-new-password" }).unwrap();
    assert!(Client::new(&server.url, "ada", "a-new-password").unwrap().get("/test", &[]).is_ok());
    let guesser =
        |attempt: usize| Client::new(&server.url, "lena", &format!("guess-{attempt}")).unwrap().get("/test", &[]);
    let statuses: Vec<u16> = (0..8).map(|attempt| status_of(guesser(attempt))).collect();
    assert!(statuses.starts_with(&[401, 401, 401, 401, 401]) && statuses.contains(&429), "{statuses:?}");

    // An administrator can disable an account, but not their own.
    admin.patch("/api/v1/users/ada", &obj! { "active" => false }).unwrap();
    assert_eq!(status_of(Client::new(&server.url, "ada", "a-new-password").unwrap().get("/test", &[])), 401);
    assert_eq!(status_of(admin.patch("/api/v1/users/admin", &obj! { "active" => false })), 400);
}

const REVIEW_FORM: &str = r#"{
  "type": "default", "id": "review",
  "components": [
    {"type": "text", "text": "Check the order before it goes out."},
    {"type": "radio", "key": "decision", "label": "Decision", "validate": {"required": true},
     "values": [{"label": "Approve", "value": "approve"}, {"label": "Reject", "value": "reject"}]},
    {"type": "textarea", "key": "reason", "label": "Reason", "validate": {"required": true},
     "conditional": {"hide": "= decision != \"reject\""}}
  ]
}"#;

fn order_process() -> String {
    bpmn(
        "order",
        "",
        &format!(
            r#"<bpmn:startEvent id="start">
                 <bpmn:extensionElements><zeebe:formDefinition formId="order-form"/></bpmn:extensionElements>
               </bpmn:startEvent>
               <bpmn:scriptTask id="price" name="Work out the price">
                 <bpmn:extensionElements><zeebe:script expression="= amount * 12.5" resultVariable="price"/></bpmn:extensionElements>
               </bpmn:scriptTask>
               <bpmn:exclusiveGateway id="needs_review" default="small"/>
               <bpmn:userTask id="review" name="Review the order">
                 <bpmn:extensionElements>
                   <zeebe:formDefinition formId="review"/>
                   <zeebe:assignmentDefinition candidateGroups="purchasing"/>
                 </bpmn:extensionElements>
               </bpmn:userTask>
               <bpmn:exclusiveGateway id="decided" default="approved"/>
               <bpmn:endEvent id="ordered"/>
               <bpmn:endEvent id="rejected"/>
               {}{}{}{}{}{}{}"#,
            flow("f1", "start", "price", ""),
            flow("f2", "price", "needs_review", ""),
            flow("large", "needs_review", "review", "= price > 100"),
            flow("small", "needs_review", "ordered", ""),
            flow("f5", "review", "decided", ""),
            flow("approved", "decided", "ordered", ""),
            flow("declined", "decided", "rejected", r#"= decision = "reject""#),
        ),
    )
}

#[test]
fn a_business_process_runs_through_forms_and_tasks() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let omar = server.user("omar", &["purchasing"]);

    // Deploying needs the forms the model refers to.
    let failure = admin.post("/api/v1/definitions", &obj! { "xml" => order_process() });
    assert_eq!(status_of(failure), 422);
    let order_form = r#"{"type": "default", "components": [
        {"type": "textfield", "key": "item", "label": "Item", "validate": {"required": true}},
        {"type": "number", "key": "amount", "label": "Amount", "validate": {"required": true, "min": 1}}]}"#;
    admin
        .put("/api/v1/forms/order-form", &obj! { "name" => "Order", "schema" => Json::parse(order_form).unwrap() })
        .unwrap();
    admin
        .put("/api/v1/forms/review", &obj! { "name" => "Review", "schema" => Json::parse(REVIEW_FORM).unwrap() })
        .unwrap();
    assert_eq!(
        status_of(admin.put(
            "/api/v1/forms/broken",
            &obj! { "schema" => obj! { "components" => vec![obj! { "type" => "number" }] } }
        )),
        422
    );
    let deployed = admin.post("/api/v1/definitions", &obj! { "xml" => order_process() }).unwrap();
    assert_eq!(
        (deployed["version"].as_i64(), deployed["startable"].as_bool(), deployed["start_form"].as_bool()),
        (Some(1), Some(true), Some(true))
    );
    let definition = admin.get(&format!("/api/v1/definitions/{}", deployed.str_at("key").unwrap()), &[]).unwrap();
    assert_eq!(definition["start_form_schema"]["components"][1]["key"], Json::from("amount"));

    // The start form is validated on the server.
    let start = |variables: Json| {
        ada.post(
            "/api/v1/instances",
            &obj! { "process_id" => "order", "variables" => variables, "business_key" => "PO-7" },
        )
    };
    assert_eq!(status_of(start(obj! { "item" => "EMC" })), 422);
    assert_eq!(status_of(start(obj! { "item" => "EMC", "amount" => 0 })), 422);
    // A small order needs no review.
    let small = start(obj! { "item" => "EMC", "amount" => 4 }).unwrap();
    assert_eq!(small["state"], Json::from("completed"));
    // A large one waits for purchasing.
    let large = start(obj! { "item" => "LiPF6", "amount" => 20 }).unwrap();
    assert_eq!(
        (large["state"].as_str(), large["waiting"][0]["name"].as_str()),
        (Some("active"), Some("Review the order"))
    );
    let key = large.str_at("key").unwrap().to_string();

    // Candidates see the task; others do not.
    let count = |client: &Client, view: &str| {
        client.get("/api/v1/tasks", &[("view", view)]).unwrap()["total"].as_i64().unwrap()
    };
    assert_eq!((count(&omar, "available"), count(&ada, "available"), count(&admin, "open")), (1, 0, 1));
    let task = omar.get("/api/v1/tasks", &[("view", "available")]).unwrap()["items"][0].clone();
    let task_key = task.str_at("key").unwrap().to_string();
    assert_eq!((task["business_key"].as_str(), task["process_id"].as_str()), (Some("PO-7"), Some("order")));
    assert_eq!(status_of(ada.get(&format!("/api/v1/tasks/{task_key}"), &[])), 403);
    let detail = omar.get(&format!("/api/v1/tasks/{task_key}"), &[]).unwrap();
    assert_eq!(detail["variables"]["price"], Json::Float(250.0));
    assert_eq!(detail["form"]["components"][1]["key"], Json::from("decision"));

    // Conditions are evaluated on the server for rendering …
    let shown = |data: Json| {
        omar.post("/api/v1/forms/evaluate", &obj! { "task" => task_key.as_str(), "data" => data }).unwrap()
    };
    assert_eq!(shown(obj! { "decision" => "approve" })["hidden"], obj! { "h" => vec!["reason"] }["h"]);
    assert_eq!(shown(obj! { "decision" => "reject" })["hidden"], Json::Arr(vec![]));
    // … and for validation: a rejection needs a reason, an approval does not.
    omar.post(&format!("/api/v1/tasks/{task_key}/claim"), &Json::object()).unwrap();
    assert_eq!(count(&omar, "mine"), 1);
    let complete =
        |variables: Json| omar.post(&format!("/api/v1/tasks/{task_key}/complete"), &obj! { "variables" => variables });
    assert_eq!(status_of(complete(obj! { "decision" => "maybe" })), 422);
    assert_eq!(status_of(complete(obj! { "decision" => "reject" })), 422);
    complete(obj! { "decision" => "reject", "reason" => "over budget", "smuggled" => true }).unwrap();
    assert_eq!(status_of(complete(obj! { "decision" => "approve" })), 409, "a task is completed once");

    let finished = ada.get(&format!("/api/v1/instances/{key}"), &[]).unwrap();
    assert_eq!(finished["state"], Json::from("completed"));
    assert_eq!(finished["variables"]["reason"], Json::from("over budget"));
    assert!(finished["variables"].get("smuggled").is_none(), "fields that are not on the form are dropped");
    assert_eq!(finished["activity"]["elements"]["rejected"]["completed"], Json::Int(1));
    assert!(finished["activity"]["flows"].get("declined").is_some());
    assert!(finished["audit"].as_array().unwrap().iter().any(|a| a["kind"] == Json::from("instance_completed")));

    let listed = admin.get("/api/v1/processes", &[]).unwrap();
    assert_eq!(listed[0]["instances"]["completed"], Json::Int(2));
    assert_eq!(listed[0]["draft"]["undeployed_changes"], Json::Bool(false));
    assert_eq!(admin.get("/api/v1/forms/review", &[]).unwrap()["used_by"][0]["process_id"], Json::from("order"));
    assert_eq!(admin.get("/api/v1/overview", &[]).unwrap()["counts"]["instances_active"], Json::Int(0));
}

fn screening_process() -> String {
    bpmn(
        "screening",
        "",
        &format!(
            r#"<bpmn:startEvent id="start"/>
               <bpmn:serviceTask id="measure" name="Measure conductivity">
                 <bpmn:extensionElements>
                   <zeebe:taskDefinition type="finales.request"/>
                   <zeebe:taskHeaders>
                     <zeebe:header key="quantity" value="conductivity"/>
                     <zeebe:header key="methods" value="two_electrode"/>
                     <zeebe:header key="resultVariable" value="measurement"/>
                   </zeebe:taskHeaders>
                   <zeebe:ioMapping>
                     <zeebe:input source="= formulation" target="formulation"/>
                     <zeebe:input source="= 273.15 + celsius" target="temperature"/>
                     <zeebe:output source="= mean(result.conductivity.values)" target="kappa"/>
                   </zeebe:ioMapping>
                 </bpmn:extensionElements>
               </bpmn:serviceTask>
               <bpmn:endEvent id="end"/>{}{}"#,
            flow("f1", "start", "measure", ""),
            flow("f2", "measure", "end", ""),
        ),
    )
}

#[test]
fn a_research_step_is_an_ordinary_finales_request() {
    let server = TestServer::new().with_published_capabilities();
    let admin = server.user("admin", &["admin"]);
    let rig = server.user("rig", &[]);
    let bench = tenant(&admin, "Bench", &[("conductivity", "two_electrode")], &["rig"]);
    admin.post("/api/v1/definitions", &obj! { "xml" => screening_process() }).unwrap();

    let formulation = conductivity_parameters(0.1)["formulation"].clone();
    let started = admin
        .post("/api/v1/instances", &obj! { "process_id" => "screening", "variables" => obj! { "formulation" => formulation, "celsius" => 25 } })
        .unwrap();
    let key = started.str_at("key").unwrap().to_string();
    assert_eq!(started["waiting"][0]["state"], Json::from("request"));

    // The tenant sees a request like any other, posted by the engine tenant.
    let pending = rig.get("/pending_requests/", &[("quantity", "conductivity")]).unwrap();
    let request = pending[0].clone();
    let id = request.str_at("uuid").unwrap().to_string();
    assert_eq!(request["request"]["parameters"]["two_electrode"]["temperature"], Json::Float(298.15));
    let poster = request["request"]["tenant_uuid"].as_str().unwrap();
    let tenants = rig.get("/tenants/", &[]).unwrap();
    assert!(tenants
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["tenant_uuid"] == Json::from(poster) && t["name"] == Json::from("process-engine")));
    let row = admin.get(&format!("/api/v1/requests/{id}"), &[]).unwrap();
    assert_eq!(
        (row["origin"]["instance"].as_str(), row["origin"]["element"].as_str()),
        (Some(key.as_str()), Some("measure"))
    );

    reserve(&rig, &id).unwrap();
    let parameters = request["request"]["parameters"]["two_electrode"].clone();
    rig.post(
        "/results/",
        &result_body(&id, &bench, "conductivity", "two_electrode", &parameters, conductivity_result(0.875)),
    )
    .unwrap();

    let finished = admin.get(&format!("/api/v1/instances/{key}"), &[]).unwrap();
    assert_eq!(finished["state"], Json::from("completed"));
    assert_eq!(finished["variables"]["kappa"], Json::Float(0.875));
    assert_eq!(finished["variables"]["measurement"]["run_info"]["internal_reference"], Json::from("test-1"));
    assert_eq!(finished["requests"][0]["status"], Json::from("resolved"));

    // Parameters that do not fit the schema stop the step as an incident,
    // which can be repaired and retried.
    let broken = admin
        .post(
            "/api/v1/instances",
            &obj! { "process_id" => "screening", "variables" => obj! { "formulation" => "salty", "celsius" => 25 } },
        )
        .unwrap();
    let broken_key = broken.str_at("key").unwrap().to_string();
    assert_eq!(broken["incidents"], Json::Int(1));
    let incidents = admin.get("/api/v1/incidents", &[]).unwrap();
    assert!(incidents[0]["message"].as_str().unwrap().contains("formulation"), "{incidents}");
    let repaired = obj! { "variables" => obj! { "formulation" => conductivity_parameters(0.05)["formulation"] } };
    admin.patch(&format!("/api/v1/instances/{broken_key}/variables"), &repaired).unwrap();
    admin.post(&format!("/api/v1/incidents/{}/retry", incidents[0].str_at("key").unwrap()), &Json::object()).unwrap();
    assert_eq!(admin.get("/api/v1/incidents", &[]).unwrap(), Json::Arr(vec![]));
    assert_eq!(rig.get("/pending_requests/", &[]).unwrap().as_array().unwrap().len(), 1);

    // Cancelling the instance withdraws its open request.
    admin.post(&format!("/api/v1/instances/{broken_key}/cancel"), &obj! { "reason" => "test over" }).unwrap();
    assert_eq!(rig.get("/pending_requests/", &[]).unwrap(), Json::Arr(vec![]));
    let withdrawn = admin.get("/api/v1/requests", &[("status", "retracted")]).unwrap();
    assert_eq!((withdrawn["total"].as_i64(), withdrawn["by_status"]["resolved"].as_i64()), (Some(1), Some(1)));
}

fn transport_process() -> String {
    bpmn(
        "transport",
        r#"<bpmn:message id="m1" name="finales:transport/transport_service"/>"#,
        &format!(
            r#"<bpmn:startEvent id="requested"><bpmn:messageEventDefinition messageRef="m1"/></bpmn:startEvent>
               <bpmn:userTask id="carry" name="Carry the sample">
                 <bpmn:extensionElements><zeebe:assignmentDefinition candidateGroups="lab"/></bpmn:extensionElements>
               </bpmn:userTask>
               <bpmn:endEvent id="reply">
                 <bpmn:extensionElements>
                   <zeebe:taskDefinition type="finales.result"/>
                   <zeebe:ioMapping>
                     <zeebe:input source="= delivered" target="success"/>
                     <zeebe:input source="= parameters.destination" target="actual_new_location"/>
                     <zeebe:input source="= carrier" target="executant"/>
                   </zeebe:ioMapping>
                 </bpmn:extensionElements>
                 <bpmn:messageEventDefinition/>
               </bpmn:endEvent>{}{}"#,
            flow("f1", "requested", "carry", ""),
            flow("f2", "carry", "reply", ""),
        ),
    )
}

#[test]
fn a_process_provides_a_capability_to_other_tenants() {
    let server = TestServer::new().with_published_capabilities();
    let admin = server.user("admin", &["admin"]);
    let lena = server.user("lena", &["lab"]);
    let optimizer = tenant(&admin, "Optimizer", &[], &[]);
    let transport = obj! {
        "origin" => obj! { "address" => "Formulation lab" },
        "destination" => obj! { "address" => "Assembly lab", "detail_1" => "glovebox 2" },
    };
    let request = finales_tenant::client::request_body("transport", &["transport_service"], &transport, &optimizer);

    // Nobody offers transport yet: the request waits.
    let early = admin.post("/requests/", &request).unwrap().as_str().unwrap().to_string();
    assert_eq!(admin.get("/capabilities/", &[]).unwrap(), Json::Arr(vec![]));
    assert_eq!(admin.get("/api/v1/overview", &[]).unwrap()["counts"]["requests_unserved"], Json::Int(1));

    // Deploying the process makes the capability available and picks up
    // what was waiting.
    let deployed = admin.post("/api/v1/definitions", &obj! { "xml" => transport_process() }).unwrap();
    assert_eq!(deployed["provides"]["method"], Json::from("transport_service"));
    assert_eq!(deployed["startable"], Json::Bool(false));
    assert_eq!(admin.get("/capabilities/", &[]).unwrap()[0]["quantity"], Json::from("transport"));
    let row = admin.get(&format!("/api/v1/requests/{early}"), &[]).unwrap();
    assert_eq!(row["status"], Json::from("reserved"));
    let instance = row.str_at("handler").unwrap().to_string();

    let tasks = lena.get("/api/v1/tasks", &[("view", "available")]).unwrap();
    let task = tasks["items"][0].str_at("key").unwrap().to_string();
    let seen = lena.get(&format!("/api/v1/tasks/{task}"), &[]).unwrap();
    assert_eq!(seen["variables"]["parameters"]["destination"]["detail_1"], Json::from("glovebox 2"));

    // A reply that does not fit the output schema is an incident, not a
    // wrong result.
    lena.post(
        &format!("/api/v1/tasks/{task}/complete"),
        &obj! { "variables" => obj! { "delivered" => "yes", "carrier" => "lena" } },
    )
    .unwrap();
    let stuck = admin.get(&format!("/api/v1/instances/{instance}"), &[]).unwrap();
    assert_eq!(stuck["incidents"], Json::Int(1));
    assert!(stuck["incident_records"][0]["message"].as_str().unwrap().contains("success"), "{stuck}");
    admin
        .patch(
            &format!("/api/v1/instances/{instance}/variables"),
            &obj! { "variables" => obj! { "delivered" => true } },
        )
        .unwrap();
    admin
        .post(
            &format!("/api/v1/incidents/{}/retry", stuck["incident_records"][0].str_at("key").unwrap()),
            &Json::object(),
        )
        .unwrap();

    let result = admin.get(&format!("/results_requested/{early}"), &[]).unwrap();
    assert_eq!(
        result["result"]["data"],
        obj! {
            "success" => true, "actual_new_location" => transport["destination"], "executant" => "lena",
        }
    );
    assert_eq!(admin.get(&format!("/requests/{early}"), &[]).unwrap()["status"], Json::from("resolved"));
    assert_eq!(admin.get(&format!("/api/v1/instances/{instance}"), &[]).unwrap()["state"], Json::from("completed"));

    // Retracting a request cancels the instance that serves it.
    let second = admin.post("/requests/", &request).unwrap().as_str().unwrap().to_string();
    let serving = admin.get(&format!("/api/v1/requests/{second}"), &[]).unwrap().str_at("handler").unwrap().to_string();
    admin
        .post_query(
            &format!("/requests/{second}/update_status/"),
            &[("request_id", &second), ("new_status", "retracted")],
        )
        .unwrap();
    assert_eq!(admin.get(&format!("/api/v1/instances/{serving}"), &[]).unwrap()["state"], Json::from("canceled"));
    assert_eq!(lena.get("/api/v1/tasks", &[("view", "available")]).unwrap()["total"], Json::Int(0));
}

#[test]
fn drafts_messages_timers_and_called_processes() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);

    // A draft can be saved in any state; deploying it checks it.
    let draft = admin.post("/api/v1/models", &obj! { "name" => "Sample intake" }).unwrap();
    let id = draft.str_at("id").unwrap().to_string();
    assert_eq!(draft["process_id"], Json::from("sample-intake"));
    assert!(draft["xml"].as_str().unwrap().contains("BPMNDiagram"));
    let linted = admin.post("/api/v1/models/lint", &obj! { "xml" => draft["xml"] }).unwrap();
    assert_eq!(linted["problems"][0]["severity"], Json::from("warning"), "a lone start event is legal, if pointless");
    let dangling = draft["xml"].as_str().unwrap().replace(
        r#"<bpmn:startEvent id="StartEvent_1" name="Start" />"#,
        r#"<bpmn:startEvent id="StartEvent_1" name="Start" /><bpmn:sequenceFlow id="f" sourceRef="StartEvent_1" targetRef="nowhere" />"#,
    );
    admin.put(&format!("/api/v1/models/{id}"), &obj! { "xml" => dangling }).unwrap();
    assert_eq!(
        status_of(admin.post(&format!("/api/v1/models/{id}/deploy"), &Json::object())),
        422,
        "errors block deployment"
    );
    assert_eq!(
        admin.post("/api/v1/models/lint", &obj! { "xml" => "<nonsense" }).unwrap()["problems"][0]["severity"],
        Json::from("error")
    );

    let child = bpmn(
        "label",
        "",
        &format!(
            r#"<bpmn:startEvent id="s"/><bpmn:scriptTask id="make">
                 <bpmn:extensionElements><zeebe:script expression="= &quot;S-&quot; + string(number)" resultVariable="label"/></bpmn:extensionElements>
               </bpmn:scriptTask><bpmn:endEvent id="e"/>{}{}"#,
            flow("a", "s", "make", ""),
            flow("b", "make", "e", ""),
        ),
    );
    let parent = bpmn(
        "sample-intake",
        r#"<bpmn:message id="m1" name="sample-arrived"><bpmn:extensionElements><zeebe:subscription correlationKey="= number"/></bpmn:extensionElements></bpmn:message>"#,
        &format!(
            r#"<bpmn:startEvent id="s"/>
               <bpmn:callActivity id="label" name="Make a label">
                 <bpmn:extensionElements><zeebe:calledElement processId="label"/></bpmn:extensionElements>
               </bpmn:callActivity>
               <bpmn:intermediateCatchEvent id="arrival" name="Sample arrived"><bpmn:messageEventDefinition messageRef="m1"/></bpmn:intermediateCatchEvent>
               <bpmn:intermediateCatchEvent id="settle" name="Let it settle">
                 <bpmn:timerEventDefinition><bpmn:timeDuration>PT1S</bpmn:timeDuration></bpmn:timerEventDefinition>
               </bpmn:intermediateCatchEvent>
               <bpmn:endEvent id="e"/>{}{}{}{}"#,
            flow("a", "s", "label", ""),
            flow("b", "label", "arrival", ""),
            flow("c", "arrival", "settle", ""),
            flow("d", "settle", "e", ""),
        ),
    );
    admin.post("/api/v1/definitions", &obj! { "xml" => child }).unwrap();
    admin.put(&format!("/api/v1/models/{id}"), &obj! { "xml" => parent }).unwrap();
    let deployed = admin.post(&format!("/api/v1/models/{id}/deploy"), &Json::object()).unwrap();
    assert_eq!(deployed["model_id"], Json::from(id.as_str()));
    let drafts = admin.get("/api/v1/models", &[]).unwrap();
    let saved = drafts.as_array().unwrap().iter().find(|m| m["id"] == Json::from(id.as_str())).unwrap();
    assert_eq!((saved["deployed_version"].as_i64(), saved["undeployed_changes"].as_bool()), (Some(1), Some(false)));

    let started = admin
        .post("/api/v1/instances", &obj! { "process_id" => "sample-intake", "variables" => obj! { "number" => 7 } })
        .unwrap();
    let key = started.str_at("key").unwrap().to_string();
    assert_eq!(started["waiting"][0]["name"], Json::from("Sample arrived"), "the called process ran to its end first");
    let detail = admin.get(&format!("/api/v1/instances/{key}"), &[]).unwrap();
    assert_eq!(detail["variables"]["label"], Json::from("S-7"));
    assert_eq!(detail["children"][0]["state"], Json::from("completed"));

    // A message for another sample passes this instance by.
    let publish = |number: i64| {
        admin.post("/api/v1/messages", &obj! { "name" => "sample-arrived", "correlation_key" => number, "variables" => obj! { "mass" => 1.5 } }).unwrap()
    };
    assert_eq!(publish(8)["delivered"], Json::Int(0));
    assert_eq!(publish(7)["delivered"], Json::Int(1));
    let waiting = admin.get(&format!("/api/v1/instances/{key}"), &[]).unwrap();
    assert_eq!(
        (waiting["tokens"][0]["state"].as_str(), waiting["variables"]["mass"].as_f64()),
        (Some("timer"), Some(1.5))
    );

    // The timer fires on the server's clock.
    let finished = eventually("the timer", || {
        server.app.tick();
        let now = admin.get(&format!("/api/v1/instances/{key}"), &[]).unwrap();
        (now["state"] == Json::from("completed")).then_some(now)
    });
    assert!(finished["audit"].as_array().unwrap().iter().any(|a| a["kind"] == Json::from("timer_fired")));

    // Clients learn about changes without polling the data itself.
    let before = admin.get("/api/v1/changes", &[("since", "0"), ("wait", "0")]).unwrap();
    admin.post("/api/v1/messages", &obj! { "name" => "unheard" }).unwrap();
    admin.post("/api/v1/instances", &obj! { "process_id" => "label", "variables" => obj! { "number" => 1 } }).unwrap();
    let after = admin.get("/api/v1/changes", &[("since", before["seq"].to_compact().as_str()), ("wait", "5")]).unwrap();
    assert!(after["seq"].as_i64() > before["seq"].as_i64());
    assert!(after["topics"].as_array().unwrap().contains(&Json::from("instances")), "{after}");
}

#[test]
fn the_store_survives_a_restart() {
    let dir = std::env::temp_dir().join(format!("finales-test-{}", finales_core::crypto::uuid4()));
    let durable = || Config { data_dir: Some(dir.clone()), ..config() };
    let key = {
        let server = TestServer::start(durable());
        let admin = server.user("admin", &["admin"]);
        let order_form =
            obj! { "components" => vec![obj! { "type" => "number", "key" => "amount", "label" => "Amount" }] };
        admin.put("/api/v1/forms/order-form", &obj! { "schema" => order_form }).unwrap();
        admin.put("/api/v1/forms/review", &obj! { "schema" => Json::parse(REVIEW_FORM).unwrap() }).unwrap();
        admin.post("/api/v1/definitions", &obj! { "xml" => order_process() }).unwrap();
        let started = admin
            .post("/api/v1/instances", &obj! { "process_id" => "order", "variables" => obj! { "amount" => 30 } })
            .unwrap();
        started.str_at("key").unwrap().to_string()
        // The server thread keeps the store open; a second process could
        // not open it, which is what the next block shows.
    };
    assert!(finales_server::App::open(durable()).is_err(), "one process at a time holds the store");

    // What a restarted server would read is what was written.
    let copy = std::env::temp_dir().join(format!("finales-test-{}", finales_core::crypto::uuid4()));
    std::fs::create_dir_all(&copy).unwrap();
    for name in ["journal.jsonl", "snapshot.json", "secret.key"] {
        if dir.join(name).exists() {
            std::fs::copy(dir.join(name), copy.join(name)).unwrap();
        }
    }
    let reopened = TestServer::start(Config { data_dir: Some(copy.clone()), ..config() });
    let admin = Client::new(&reopened.url, "admin", "password-of-admin").unwrap();
    let instance = admin.get(&format!("/api/v1/instances/{key}"), &[]).unwrap();
    assert_eq!((instance["state"].as_str(), instance["variables"]["price"].as_f64()), (Some("active"), Some(375.0)));
    let task = admin.get("/api/v1/tasks", &[("view", "open")]).unwrap()["items"][0].str_at("key").unwrap().to_string();
    admin
        .post(&format!("/api/v1/tasks/{task}/complete"), &obj! { "variables" => obj! { "decision" => "approve" } })
        .unwrap();
    assert_eq!(admin.get(&format!("/api/v1/instances/{key}"), &[]).unwrap()["state"], Json::from("completed"));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&copy);
}
