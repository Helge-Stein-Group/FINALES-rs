//! Priorities, offers and awards, schedules, answering with a form, and
//! tenants' internal workflows, over real HTTP.

mod support;

use finales_core::{obj, Json};
use finales_tenant::client::request_body;
use finales_tenant::Client;
use support::*;

fn tenant(admin: &Client, spec: Json) -> String {
    admin.post("/api/v1/tenants", &spec).unwrap().str_at("uuid").unwrap().to_string()
}

fn offers(pairs: &[(&str, &str)]) -> Vec<Json> {
    pairs.iter().map(|(q, m)| obj! { "quantity" => *q, "method" => *m, "limitations" => Json::Arr(vec![]) }).collect()
}

/// A capability with small schemas: a sample goes in, a composition and
/// who measured it come out.
fn edx(admin: &Client) {
    let capability = obj! {
        "quantity" => "composition", "method" => "edx",
        "json_schema_specifications" => obj! {
            "title" => "EdxInput", "type" => "object",
            "properties" => obj! { "sample" => obj! { "type" => "string" }, "areas" => obj! { "type" => "integer", "minimum" => 1 } },
            "required" => vec!["sample"],
        },
        "json_schema_result_output" => obj! {
            "title" => "EdxOutput", "type" => "object",
            "properties" => obj! {
                "platinum_at_percent" => obj! { "type" => "number", "minimum" => 0, "maximum" => 100 },
                "measured_by" => obj! { "type" => "string" },
                "files" => obj! { "type" => "array", "items" => obj! { "type" => "string" } },
            },
            "required" => vec!["platinum_at_percent", "measured_by"],
        },
    };
    admin.post("/api/v1/capabilities", &capability).unwrap();
}

fn ask(client: &Client, tenant: &str, extra: Json) -> String {
    let mut body = request_body("composition", &["edx"], &obj! { "sample" => "wafer 17" }, tenant);
    body.as_object_mut().unwrap().merge(extra.as_object().unwrap());
    client.post("/requests/", &body).unwrap().as_str().unwrap().to_string()
}

fn result_for(id: &str, tenant: &str, platinum: f64) -> Json {
    obj! {
        "data" => obj! { "platinum_at_percent" => platinum, "measured_by" => "a program" },
        "quantity" => "composition", "method" => vec!["edx"],
        "parameters" => obj! { "edx" => obj! { "sample" => "wafer 17" } },
        "tenant_uuid" => tenant, "request_uuid" => id,
    }
}

/// A tenant says by which rule it picks its next request, and gets its
/// pending requests in that order.
#[test]
fn a_tenant_advertises_how_it_prioritises() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    edx(&admin);
    let research = tenant(
        &admin,
        obj! { "name" => "Research group", "members" => vec!["ada"], "limitations" => Json::Arr(vec![]) },
    );
    let spec = |name: &str, rule: &str| obj! { "name" => name, "limitations" => offers(&[("composition", "edx")]), "prioritisation" => rule };
    assert_eq!(status_of(admin.post("/api/v1/tenants", &spec("Lab X", "whoever shouts loudest"))), 422);
    let lab = tenant(&admin, obj! { "name" => "Lab", "limitations" => offers(&[("composition", "edx")]) });
    let other = tenant(&admin, obj! { "name" => "Other lab", "limitations" => Json::Arr(vec![]) });

    // Posted in this order: old and cheap, urgent, well paid, due soon.
    let old = ask(&ada, &research, obj! { "budget" => 10 });
    let urgent = ask(&ada, &research, obj! { "priority" => "urgent" });
    let paid = ask(&ada, &research, obj! { "budget" => 900, "needed_by" => "2031-01-01T00:00:00Z" });
    let soon = ask(&ada, &research, obj! { "needed_by" => "2030-01-01T00:00:00Z", "priority" => "low" });

    let listed = |tenant: &str| -> Vec<String> {
        ada.get("/pending_requests/", &[("tenant_uuid", tenant)])
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r.str_at("uuid").unwrap().to_string())
            .collect()
    };
    let named = |ids: &[&String]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    // Not said: the most urgent first, then the oldest. And it is told.
    assert_eq!(listed(&lab), named(&[&urgent, &old, &paid, &soon]));
    let row = |id: &str| {
        admin
            .get("/api/v1/tenants", &[])
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t.str_at("uuid") == Some(id))
            .cloned()
            .unwrap()
    };
    assert_eq!(row(&lab)["prioritisation"], Json::from("priority"));
    assert_eq!(listed(&other), Vec::<String>::new(), "only what the tenant offers");

    let set = |rule: &str| admin.patch(&format!("/api/v1/tenants/{lab}"), &obj! { "prioritisation" => rule });
    for (rule, expected) in [
        ("fifo", [&old, &urgent, &paid, &soon]),
        ("FILO", [&soon, &paid, &urgent, &old]),
        ("price", [&paid, &old, &urgent, &soon]),
        ("deadline", [&soon, &paid, &urgent, &old]),
        ("select", [&urgent, &old, &paid, &soon]),
    ] {
        set(rule).unwrap();
        assert_eq!(listed(&lab), named(&expected), "{rule}");
    }
    assert_eq!(row(&lab)["prioritisation"], Json::from("select"));
    set("random").unwrap();
    let mut drawn = listed(&lab);
    drawn.sort();
    let mut all = named(&[&old, &urgent, &paid, &soon]);
    all.sort();
    assert_eq!(drawn, all, "random leaves none out");
    assert_eq!(status_of(set("alphabetical")), 422);

    // Whoever looks at the capability sees how its providers choose, and
    // what must be fast is in front under every rule.
    let capability = ada.get("/api/v1/capabilities/composition/edx", &[]).unwrap();
    assert_eq!(capability["providers"][0]["prioritisation"], Json::from("random"));
    set("lifo").unwrap();
    let fast = ask(&ada, &research, obj! { "qos" => "critical_latency" });
    let newest = ask(&ada, &research, Json::object());
    assert_eq!(listed(&lab)[..2], [fast, newest]);
}

#[test]
fn urgent_requests_come_first_and_plain_ones_look_as_in_finales2() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    edx(&admin);
    let research = tenant(&admin, obj! { "name" => "Research group", "limitations" => Json::Arr(vec![]) });
    tenant(&admin, obj! { "name" => "EDX lab", "limitations" => offers(&[("composition", "edx")]) });

    let plain = ask(&admin, &research, Json::object());
    let low = ask(&admin, &research, obj! { "priority" => "low" });
    let urgent =
        ask(&admin, &research, obj! { "priority" => "urgent", "budget" => 80, "needed_by" => "2026-12-05T12:00:00Z" });
    let pending = admin.get("/pending_requests/", &[]).unwrap();
    let order: Vec<&str> = pending.as_array().unwrap().iter().map(|r| r["uuid"].as_str().unwrap()).collect();
    assert_eq!(order, [urgent.as_str(), plain.as_str(), low.as_str()]);

    // A request that sets nothing new is what FINALES2 returns, key for key.
    let keys = |value: &Json| value.as_object().unwrap().keys().map(str::to_string).collect::<Vec<_>>();
    assert_eq!(keys(&pending[1]), ["uuid", "ctime", "status", "request"]);
    assert_eq!(keys(&pending[1]["request"]), ["quantity", "methods", "parameters", "tenant_uuid"]);
    // What is new sits next to it, where FINALES2 clients do not look.
    assert_eq!(keys(&pending[0]["request"]), ["quantity", "methods", "parameters", "tenant_uuid"]);
    assert_eq!(pending[0]["terms"]["priority"], Json::from("urgent"));
    assert_eq!(pending[0]["terms"]["budget"], obj! { "amount" => 80.0, "currency" => "EUR" });
    assert_eq!(pending[0]["terms"]["allocation"], Json::from("first"));

    let mut bad = request_body("composition", &["edx"], &obj! { "sample" => "wafer 17" }, &research);
    bad.as_object_mut().unwrap().insert("priority", Json::from("asap"));
    assert_eq!(status_of(admin.post("/requests/", &bad)), 422);
}

#[test]
fn a_request_is_awarded_to_the_best_offer() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let near = server.user("near", &[]);
    let far = server.user("far", &[]);
    edx(&admin);
    let research = tenant(
        &admin,
        obj! { "name" => "Research group", "members" => vec!["ada"], "limitations" => Json::Arr(vec![]) },
    );
    let lab_near = tenant(
        &admin,
        obj! { "name" => "EDX near", "members" => vec!["near"], "limitations" => offers(&[("composition", "edx")]) },
    );
    let lab_far = tenant(
        &admin,
        obj! { "name" => "EDX far", "members" => vec!["far"], "limitations" => offers(&[("composition", "edx")]) },
    );

    // The cheapest offer within the budget wins once the window is over.
    let id = ask(
        &ada,
        &research,
        obj! { "budget" => obj! { "amount" => 100, "currency" => "credits" }, "award" => "cheapest", "offers_for" => "PT1S" },
    );
    let market = near.get("/api/v1/market", &[("tenant_uuid", lab_near.as_str())]).unwrap();
    assert_eq!(market["open"][0]["uuid"], Json::from(id.as_str()));
    assert_eq!(market["open"][0]["terms"]["award"], Json::from("cheapest"));
    // It is not among the requests that can simply be reserved or answered.
    assert_eq!(near.get("/pending_requests/", &[]).unwrap(), Json::Arr(vec![]));
    let reserve = [("request_id", id.as_str()), ("new_status", "reserved")];
    assert!(detail_of(near.post_query(&format!("/requests/{id}/update_status/"), &reserve)).contains("post an offer"));
    assert!(detail_of(near.post("/results/", &result_for(&id, &lab_near, 40.0))).contains("no offer has been accepted"));

    let offers_at = format!("/api/v1/requests/{id}/offers");
    assert_eq!(status_of(near.post(&offers_at, &obj! { "tenant_uuid" => lab_far.as_str(), "price" => 1 })), 403);
    assert_eq!(status_of(near.post(&offers_at, &obj! { "price" => 60, "currency" => "EUR" })), 422);
    near.post(&offers_at, &obj! { "price" => 90, "expected_at" => "2026-12-02T12:00:00Z" }).unwrap();
    // A second offer of the same tenant replaces its first.
    near.post(&offers_at, &obj! { "price" => 70, "expected_at" => "2026-12-02T12:00:00Z", "note" => "Tuesday slot" })
        .unwrap();
    far.post(&offers_at, &obj! { "price" => 55, "expected_at" => "2026-12-09T12:00:00Z" }).unwrap();
    // Too dear: it stays on the table but cannot win.
    let dear = admin.post(&offers_at, &obj! { "tenant_uuid" => lab_far.as_str(), "price" => 10 }).unwrap();
    assert_eq!(dear["price"], Json::from(10.0));
    far.post(&offers_at, &obj! { "price" => 120 }).unwrap();

    // Each tenant sees its own offers; whoever asked sees them all.
    let seen = |client: &Client| client.get(&offers_at, &[]).unwrap()["offers"].as_array().unwrap().len();
    assert_eq!((seen(&near), seen(&far), seen(&ada)), (2, 3, 5));
    // The same holds for a tenant's sheet: what it has offered for is for
    // its own people to see.
    let sheet_of_far =
        |client: &Client| client.get(&format!("/api/v1/tenants/{lab_far}/sheet"), &[]).unwrap()["rows"].clone();
    assert_eq!(sheet_of_far(&far)[0]["offer"]["price"], Json::from(120.0));
    assert_eq!((sheet_of_far(&far)[0]["state"].as_str(), sheet_of_far(&near)), (Some("offered"), Json::Arr(vec![])));
    let all = ada.get(&offers_at, &[]).unwrap();
    let open: Vec<(&str, f64)> = all["offers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["status"] == Json::from("open"))
        .map(|o| (o["tenant_name"].as_str().unwrap(), o["price"].as_f64().unwrap()))
        .collect();
    assert_eq!(open, [("EDX near", 70.0), ("EDX far", 120.0)]);

    let awarded = eventually("the award", || {
        server.app.tick();
        let request = ada.get(&format!("/api/v1/requests/{id}"), &[]).unwrap();
        (request["status"] == Json::from("reserved")).then_some(request)
    });
    assert_eq!(awarded["served_by_name"], Json::from("EDX near"));
    assert_eq!(awarded["awarded"]["price"], Json::from(70.0));
    assert_eq!(awarded["schedule"]["expected_at"], Json::from("2026-12-02T12:00:00.000000+00:00"));
    assert!(awarded["last_change"]["message"].as_str().unwrap().starts_with("Awarded to EDX near for 70 credits"));
    let market = near.get("/api/v1/market", &[("tenant_uuid", lab_near.as_str())]).unwrap();
    assert_eq!(
        (market["open"].as_array().unwrap().len(), market["awarded"][0]["uuid"].as_str()),
        (0, Some(id.as_str()))
    );

    // Only the tenant it was awarded to can answer.
    assert!(detail_of(far.post("/results/", &result_for(&id, &lab_far, 40.0))).contains("awarded to EDX near"));
    near.post("/results/", &result_for(&id, &lab_near, 41.5)).unwrap();
    assert_eq!(ada.get(&format!("/requests/{id}"), &[]).unwrap()["status"], Json::from("resolved"));

    // Whoever asked can also pick by hand, and nobody else can.
    let id = ask(&ada, &research, obj! { "allocation" => "offers" });
    let offers_at = format!("/api/v1/requests/{id}/offers");
    let slow = far.post(&offers_at, &obj! { "price" => 5 }).unwrap();
    let quick = near.post(&offers_at, &obj! { "price" => 50, "expected_at" => "2026-12-01T10:00:00Z" }).unwrap();
    server.app.tick();
    assert_eq!(ada.get(&format!("/requests/{id}"), &[]).unwrap()["status"], Json::from("pending"));
    let award = format!("/api/v1/requests/{id}/award");
    assert_eq!(status_of(near.post(&award, &obj! { "offer" => quick["id"].as_str() })), 403);
    ada.post(&award, &obj! { "offer" => quick["id"].as_str() }).unwrap();
    let request = ada.get(&format!("/api/v1/requests/{id}"), &[]).unwrap();
    assert_eq!(request["served_by"], Json::from(lab_near.as_str()));
    let statuses: Vec<&str> =
        request["offers"].as_array().unwrap().iter().map(|o| o["status"].as_str().unwrap()).collect();
    assert_eq!(statuses, ["declined", "accepted"]);
    assert_eq!(status_of(ada.post(&award, &obj! { "offer" => slow["id"].as_str() })), 400);

    // Back to pending: the award is undone and the other offer counts again.
    let pending = [("request_id", id.as_str()), ("new_status", "pending")];
    near.post_query(&format!("/requests/{id}/update_status/"), &pending).unwrap();
    let request = ada.get(&format!("/api/v1/requests/{id}"), &[]).unwrap();
    assert_eq!((request["served_by"].clone(), request["awarded"].clone()), (Json::Null, Json::Null));
    let statuses: Vec<&str> =
        request["offers"].as_array().unwrap().iter().map(|o| o["status"].as_str().unwrap()).collect();
    assert_eq!(statuses, ["open", "withdrawn"]);

    // With a rule and no window, the first acceptable offer is taken at once.
    let id = ask(&ada, &research, obj! { "award" => "earliest", "budget" => 30 });
    let offers_at = format!("/api/v1/requests/{id}/offers");
    far.post(&offers_at, &obj! { "price" => 31 }).unwrap();
    assert_eq!(ada.get(&format!("/requests/{id}"), &[]).unwrap()["status"], Json::from("pending"));
    near.post(&offers_at, &obj! { "price" => 30 }).unwrap();
    assert_eq!(ada.get(&format!("/api/v1/requests/{id}"), &[]).unwrap()["served_by_name"], Json::from("EDX near"));
}

#[test]
fn the_serving_tenant_says_what_it_booked_and_when_to_expect_the_result() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let lena = server.user("lena", &["lab"]);
    edx(&admin);
    let research = tenant(
        &admin,
        obj! { "name" => "Research group", "members" => vec!["ada"], "limitations" => Json::Arr(vec![]) },
    );
    let lab = tenant(
        &admin,
        obj! { "name" => "Analytics lab", "kind" => "human", "members" => vec!["lena"], "limitations" => offers(&[("composition", "edx")]) },
    );
    let id = ask(&ada, &research, obj! { "priority" => "high" });
    let schedule = format!("/api/v1/requests/{id}/schedule");

    // Whoever does not serve the capability has no say.
    assert_eq!(status_of(ada.put(&schedule, &obj! { "expected_at" => "2026-12-03T16:00:00Z" })), 403);
    lena.post(&format!("/api/v1/work/{id}/take"), &Json::object()).unwrap();
    let booked = obj! { "resource" => "SEM 2", "booked_from" => "2026-12-02T09:00:00+01:00", "booked_until" => "2026-12-02T11:00:00+01:00", "expected_at" => "2026-12-03T16:00:00Z" };
    let stored = lena.put(&schedule, &booked).unwrap();
    assert_eq!(stored["booked_from"], Json::from("2026-12-02T08:00:00.000000+00:00"));
    assert_eq!((stored["tenant_uuid"].as_str(), stored["updated_by"].as_str()), (Some(lab.as_str()), Some("lena")));
    assert_eq!(status_of(lena.put(&schedule, &obj! { "booked_until" => "2026-12-01T09:00:00Z" })), 422);
    assert_eq!(status_of(lena.put(&schedule, &obj! { "expected_at" => "soon" })), 422);

    // The expected time moves; the rest stays, and the log says what changed.
    lena.put(&schedule, &obj! { "expected_at" => "2026-12-04T10:00:00Z", "note" => "Detector service on the 3rd" })
        .unwrap();
    let request = ada.get(&format!("/api/v1/requests/{id}"), &[]).unwrap();
    assert_eq!(request["schedule"]["resource"], Json::from("SEM 2"));
    assert_eq!(request["schedule"]["expected_at"], Json::from("2026-12-04T10:00:00.000000+00:00"));
    let log: Vec<&str> =
        request["status_log"].as_array().unwrap().iter().filter_map(|e| e["message"].as_str()).collect();
    assert!(log[log.len() - 2].starts_with("Booked SEM 2 from 2026-12-02T08:00"), "{log:?}");
    assert!(
        log[log.len() - 1].ends_with("result expected 2026-12-04T10:00:00.000000+00:00; Detector service on the 3rd"),
        "{log:?}"
    );
    // FINALES2 clients find it next to the request they know.
    assert_eq!(ada.get(&format!("/requests/{id}"), &[]).unwrap()["schedule"]["resource"], Json::from("SEM 2"));

    // The tenant's sheet: what it has taken on, with times and priority.
    let sheet = ada.get(&format!("/api/v1/tenants/{lab}/sheet"), &[]).unwrap();
    assert_eq!(sheet["tenant"]["name"], Json::from("Analytics lab"));
    let row = &sheet["rows"][0];
    assert_eq!(
        (row["request"].as_str(), row["state"].as_str(), row["priority"].as_str()),
        (Some(id.as_str()), Some("serving"), Some("high"))
    );
    assert_eq!(row["schedule"]["booked_until"], Json::from("2026-12-02T10:00:00.000000+00:00"));

    // Giving the request back clears what was promised.
    lena.post(&format!("/api/v1/work/{id}/release"), &Json::object()).unwrap();
    let request = ada.get(&format!("/api/v1/requests/{id}"), &[]).unwrap();
    assert_eq!((request["schedule"].clone(), request["served_by"].clone()), (Json::Null, Json::Null));
    assert_eq!(ada.get(&format!("/api/v1/tenants/{lab}/sheet"), &[]).unwrap()["rows"], Json::Arr(vec![]));
}

#[test]
fn a_lab_that_names_a_process_as_its_own_takes_over_what_the_process_is_doing() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    let lena = server.user("lena", &["lab"]);
    let omar = server.user("omar", &["lab"]);
    edx(&admin);
    admin.put("/api/v1/forms/edx-result", &obj! { "name" => "EDX result", "schema" => edx_form() }).unwrap();
    let research = tenant(&admin, obj! { "name" => "Research group", "limitations" => Json::Arr(vec![]) });
    let spec = obj! { "name" => "Analytics lab", "kind" => "human", "members" => vec!["lena"], "limitations" => offers(&[("composition", "edx")]) };
    let lab = tenant(&admin, spec);

    // A request waits for the lab's people; there is no process yet.
    let waiting = ask(&admin, &research, Json::object());
    assert_eq!(lena.get("/api/v1/work", &[]).unwrap()[0]["request"]["uuid"], Json::from(waiting.as_str()));

    // Deploying a process for the capability makes it the installation's
    // own for the moment, and like any provider it picks up what waits.
    admin.post("/api/v1/definitions", &obj! { "xml" => internal_workflow() }).unwrap();
    let taken = admin.get(&format!("/api/v1/requests/{waiting}"), &[]).unwrap();
    assert_eq!(
        (taken["status"].as_str(), taken["served_by_name"].as_str()),
        (Some("reserved"), Some("process-engine"))
    );
    assert_eq!(
        omar.get("/api/v1/tasks", &[("view", "available")]).unwrap()["total"],
        Json::from(1),
        "its task names nobody yet"
    );

    // The lab names the process as its own: the run under way is the
    // lab's from now on, its open task goes to the lab's members, and the
    // installation no longer offers the capability itself.
    admin
        .patch(
            &format!("/api/v1/tenants/{lab}"),
            &obj! { "workflows" => obj! { "composition/edx" => "edx-measurement" } },
        )
        .unwrap();
    let request = admin.get(&format!("/api/v1/requests/{waiting}"), &[]).unwrap();
    assert_eq!(request["served_by_name"], Json::from("Analytics lab"));
    assert_eq!(request["last_change"]["message"], Json::from("From now on served in the name of Analytics lab"));
    assert_eq!(omar.get("/api/v1/tasks", &[("view", "available")]).unwrap()["total"], Json::from(0));
    let tasks = lena.get("/api/v1/tasks", &[("view", "available")]).unwrap();
    assert_eq!(tasks["items"][0]["candidate_groups"], Json::Arr(vec![Json::from("Analytics lab")]));
    let tenants = admin.get("/api/v1/tenants", &[]).unwrap();
    let engine = tenants.as_array().unwrap().iter().find(|t| t["kind"] == Json::from("engine")).unwrap();
    assert_eq!(engine["limitations"], Json::Arr(vec![]));

    // Its result is the lab's.
    let book = tasks["items"][0]["key"].as_str().unwrap().to_string();
    let slot =
        obj! { "instrument" => "SEM 2", "slot_from" => "2026-12-02T09:00:00Z", "slot_until" => "2026-12-02T11:00:00Z" };
    lena.post(&format!("/api/v1/tasks/{book}/complete"), &obj! { "variables" => slot }).unwrap();
    let measure =
        lena.get("/api/v1/tasks", &[("view", "available")]).unwrap()["items"][0]["key"].as_str().unwrap().to_string();
    lena.post(
        &format!("/api/v1/tasks/{measure}/complete"),
        &obj! { "variables" => obj! { "platinum_at_percent" => 40, "measured_by" => "Lena" } },
    )
    .unwrap();
    let result = admin.get(&format!("/results_requested/{waiting}"), &[]).unwrap();
    assert_eq!(result["result"]["tenant_uuid"], Json::from(lab.as_str()));
}

fn edx_form() -> Json {
    obj! {
        "type" => "default", "id" => "edx-result",
        "components" => vec![
            obj! { "type" => "text", "id" => "t", "text" => "Sample: {{parameters.sample}}" },
            obj! { "type" => "number", "id" => "pt", "key" => "platinum_at_percent", "label" => "Platinum (at.%)", "validate" => obj! { "required" => true, "min" => 0, "max" => 100 } },
            obj! { "type" => "textfield", "id" => "by", "key" => "measured_by", "label" => "Measured by", "validate" => obj! { "required" => true } },
            obj! { "type" => "filepicker", "id" => "files", "key" => "files", "label" => "Spectra", "multiple" => true },
        ],
    }
}

#[test]
fn a_human_tenant_answers_with_its_own_form() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let lena = server.user("lena", &["lab"]);
    edx(&admin);
    admin.put("/api/v1/forms/edx-result", &obj! { "name" => "EDX result", "schema" => edx_form() }).unwrap();
    let research = tenant(
        &admin,
        obj! { "name" => "Research group", "members" => vec!["ada"], "limitations" => Json::Arr(vec![]) },
    );
    let spec = obj! { "name" => "Analytics lab", "kind" => "human", "members" => vec!["lena"], "limitations" => offers(&[("composition", "edx")]) };
    let mut wrong = spec.clone();
    wrong.as_object_mut().unwrap().insert("forms", obj! { "composition/edx" => "no-such-form" });
    assert_eq!(status_of(admin.post("/api/v1/tenants", &wrong)), 422);
    let lab = tenant(&admin, spec);
    let id = ask(&ada, &research, Json::object());

    // Without a form of its own the tenant answers with the one made from
    // its spec, which asks for what the capability's result requires.
    let answer = format!("/api/v1/work/{id}/answer");
    assert_eq!(lena.get(&format!("/api/v1/work/{id}"), &[]).unwrap()["form"]["generated"], Json::Bool(true));
    assert_eq!(status_of(lena.post(&answer, &obj! { "variables" => Json::object() })), 422);
    admin
        .patch(&format!("/api/v1/tenants/{lab}"), &obj! { "forms" => obj! { "composition/edx" => "edx-result" } })
        .unwrap();

    let item = lena.get(&format!("/api/v1/work/{id}"), &[]).unwrap();
    assert_eq!(item["form"]["id"], Json::from("edx-result"));
    assert_eq!(item["context"]["parameters"]["sample"], Json::from("wafer 17"));
    assert_eq!(item["forms"]["edx"], Json::from("edx-result"));

    // The form is checked first, then the capability's result schema.
    assert_eq!(status_of(lena.post(&answer, &obj! { "variables" => obj! { "measured_by" => "Lena" } })), 422);
    assert_eq!(
        status_of(
            lena.post(&answer, &obj! { "variables" => obj! { "platinum_at_percent" => 140, "measured_by" => "Lena" } })
        ),
        422
    );
    assert_eq!(
        status_of(
            ada.post(&answer, &obj! { "variables" => obj! { "platinum_at_percent" => 40, "measured_by" => "Ada" } })
        ),
        403
    );
    let photo = lena
        .upload(
            "/api/v1/attachments",
            &[("target_kind", "request"), ("target_id", id.as_str()), ("filename", "spectrum.png")],
            "image/png",
            b"\x89PNG spectrum",
        )
        .unwrap();
    let given = obj! { "platinum_at_percent" => 41.5, "measured_by" => "Lena", "files" => vec![photo["id"].as_str().unwrap()], "not_on_the_form" => true };
    lena.post(&answer, &obj! { "variables" => given }).unwrap();

    let result = ada.get(&format!("/results_requested/{id}"), &[]).unwrap();
    assert_eq!(result["result"]["tenant_uuid"], Json::from(lab.as_str()));
    assert_eq!(
        result["result"]["data"],
        obj! { "platinum_at_percent" => 41.5, "measured_by" => "Lena", "files" => vec![photo["id"].as_str().unwrap()] }
    );
    assert_eq!(lena.get("/api/v1/work", &[]).unwrap(), Json::Arr(vec![]));
    assert_eq!(
        status_of(
            lena.post(&answer, &obj! { "variables" => obj! { "platinum_at_percent" => 1, "measured_by" => "Lena" } })
        ),
        409
    );
}

/// The lab's own way of serving an EDX request: book, tell the requester,
/// measure, answer.
fn internal_workflow() -> String {
    let headers = |pairs: &[(&str, &str)]| {
        pairs.iter().map(|(k, v)| format!(r#"<zeebe:header key="{k}" value="{v}"/>"#)).collect::<String>()
    };
    let body = format!(
        r#"<bpmn:startEvent id="asked"><bpmn:messageEventDefinition messageRef="m"/></bpmn:startEvent>
        <bpmn:userTask id="book" name="Book the microscope"/>
        <bpmn:serviceTask id="tell" name="Tell the requester"><bpmn:extensionElements>
          <zeebe:taskDefinition type="finales.schedule"/><zeebe:taskHeaders>{}</zeebe:taskHeaders></bpmn:extensionElements></bpmn:serviceTask>
        <bpmn:userTask id="measure" name="Measure and upload"><bpmn:extensionElements><zeebe:formDefinition formId="edx-result"/></bpmn:extensionElements></bpmn:userTask>
        <bpmn:endEvent id="answer"><bpmn:extensionElements><zeebe:taskDefinition type="finales.result"/>
          <zeebe:ioMapping><zeebe:input source="= platinum_at_percent" target="platinum_at_percent"/><zeebe:input source="= measured_by" target="measured_by"/></zeebe:ioMapping>
          </bpmn:extensionElements><bpmn:messageEventDefinition/></bpmn:endEvent>
        {}{}{}{}"#,
        headers(&[
            ("resource", "= instrument"),
            ("bookedFrom", "= slot_from"),
            ("bookedUntil", "= slot_until"),
            ("expectedAt", "= slot_until")
        ]),
        flow("f1", "asked", "book", ""),
        flow("f2", "book", "tell", ""),
        flow("f3", "tell", "measure", ""),
        flow("f4", "measure", "answer", "")
    );
    bpmn("edx-measurement", r#"<bpmn:message id="m" name="finales:composition/edx"/>"#, &body)
}

#[test]
fn a_request_starts_the_internal_workflow_of_the_tenant_that_serves_it() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let lena = server.user("lena", &["lab"]);
    let omar = server.user("omar", &["lab"]);
    edx(&admin);
    admin.put("/api/v1/forms/edx-result", &obj! { "name" => "EDX result", "schema" => edx_form() }).unwrap();
    tenant(&admin, obj! { "name" => "Research group", "members" => vec!["ada"], "limitations" => Json::Arr(vec![]) });
    let spec = obj! { "name" => "Analytics lab", "kind" => "human", "members" => vec!["lena"], "limitations" => offers(&[("composition", "edx")]) };

    // The workflow must be deployed and start on a request for the capability.
    let mut early = spec.clone();
    early.as_object_mut().unwrap().insert("workflows", obj! { "composition/edx" => "edx-measurement" });
    assert!(detail_of(admin.post("/api/v1/tenants", &early)).contains("not deployed"));
    admin.post("/api/v1/definitions", &obj! { "xml" => internal_workflow() }).unwrap();
    let lab = tenant(&admin, early);

    // A higher-level process asks for the composition and waits.
    let outer = bpmn(
        "campaign",
        "",
        &format!(
            r#"<bpmn:startEvent id="start"/>
            <bpmn:serviceTask id="edx" name="EDX"><bpmn:extensionElements><zeebe:taskDefinition type="finales.request"/>
              <zeebe:taskHeaders><zeebe:header key="quantity" value="composition"/><zeebe:header key="methods" value="edx"/>
                <zeebe:header key="resultVariable" value="edx"/><zeebe:header key="priority" value="high"/></zeebe:taskHeaders>
              <zeebe:ioMapping><zeebe:input source="= wafer" target="sample"/></zeebe:ioMapping></bpmn:extensionElements></bpmn:serviceTask>
            <bpmn:endEvent id="end"/>{}{}"#,
            flow("f1", "start", "edx", ""),
            flow("f2", "edx", "end", "")
        ),
    );
    admin.post("/api/v1/definitions", &obj! { "xml" => outer }).unwrap();
    let campaign = ada
        .post("/api/v1/instances", &obj! { "process_id" => "campaign", "variables" => obj! { "wafer" => "wafer 17" } })
        .unwrap();
    let campaign = campaign["key"].as_str().unwrap().to_string();

    // The request went to the lab, which serves it with its own process.
    let requests = ada.get("/api/v1/requests", &[("instance", campaign.as_str())]).unwrap();
    let request = &requests["items"][0];
    let id = request["uuid"].as_str().unwrap().to_string();
    assert_eq!((request["status"].as_str(), request["priority"].as_str()), (Some("reserved"), Some("high")));
    assert_eq!(request["served_by_name"], Json::from("Analytics lab"));
    assert!(request["last_change"]["message"]
        .as_str()
        .unwrap()
        .starts_with("Taken on by Analytics lab with its process edx-measurement v1"));
    // It is not something to answer by form: the process brings the tasks.
    assert_eq!(lena.get("/api/v1/work", &[]).unwrap(), Json::Arr(vec![]));

    // Its tasks are for the members of the lab, and only for them.
    let open = |client: &Client| client.get("/api/v1/tasks", &[("view", "available")]).unwrap();
    assert_eq!(open(&omar)["total"], Json::from(0));
    assert_eq!(open(&ada)["total"], Json::from(0));
    let tasks = open(&lena);
    assert_eq!(
        (tasks["total"].clone(), tasks["items"][0]["name"].as_str()),
        (Json::from(1), Some("Book the microscope"))
    );
    assert_eq!(tasks["items"][0]["candidate_groups"], Json::Arr(vec![Json::from("Analytics lab")]));
    assert_eq!(tasks["items"][0]["tenant"]["uuid"], Json::from(lab.as_str()));
    let task = tasks["items"][0]["key"].as_str().unwrap().to_string();
    assert_eq!(
        status_of(omar.post(&format!("/api/v1/tasks/{task}/complete"), &obj! { "variables" => Json::object() })),
        403
    );
    // Joining the lab is enough to see them; nothing is copied onto the task.
    admin.patch(&format!("/api/v1/tenants/{lab}"), &obj! { "members" => vec!["lena", "omar"] }).unwrap();
    assert_eq!(open(&omar)["total"], Json::from(1));
    assert!(!omar.get("/api/v1/me", &[]).unwrap()["usergroups"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g.as_str().unwrap().starts_with("tenant:")));

    let detail = lena.get(&format!("/api/v1/tasks/{task}"), &[]).unwrap();
    assert_eq!(detail["variables"]["parameters"]["sample"], Json::from("wafer 17"));
    assert_eq!(detail["variables"]["request"]["priority"], Json::from("high"));
    assert_eq!(detail["variables"]["tenant"]["name"], Json::from("Analytics lab"));
    let slot =
        obj! { "instrument" => "SEM 2", "slot_from" => "2026-12-02T09:00:00Z", "slot_until" => "2026-12-02T11:00:00Z" };
    lena.post(&format!("/api/v1/tasks/{task}/complete"), &obj! { "variables" => slot }).unwrap();

    // Whoever asked sees what was booked, and the lab's sheet shows it.
    let request = ada.get(&format!("/api/v1/requests/{id}"), &[]).unwrap();
    assert_eq!(request["schedule"]["resource"], Json::from("SEM 2"));
    assert_eq!(request["schedule"]["expected_at"], Json::from("2026-12-02T11:00:00.000000+00:00"));
    let sheet = lena.get(&format!("/api/v1/tenants/{lab}/sheet"), &[]).unwrap();
    assert_eq!(sheet["rows"][0]["schedule"]["booked_from"], Json::from("2026-12-02T09:00:00.000000+00:00"));
    assert!(sheet["rows"][0]["instance"].as_str().is_some());

    let task = open(&lena)["items"][0]["key"].as_str().unwrap().to_string();
    lena.post(
        &format!("/api/v1/tasks/{task}/complete"),
        &obj! { "variables" => obj! { "platinum_at_percent" => 38.2, "measured_by" => "Lena" } },
    )
    .unwrap();

    // The lab's result, in the lab's name, lets the campaign go on.
    let result = ada.get(&format!("/results_requested/{id}"), &[]).unwrap();
    assert_eq!(result["result"]["tenant_uuid"], Json::from(lab.as_str()));
    let done = ada.get(&format!("/api/v1/instances/{campaign}"), &[]).unwrap();
    assert_eq!(done["state"], Json::from("completed"));
    assert_eq!(done["variables"]["edx"]["platinum_at_percent"], Json::from(38.2));
    assert_eq!(lena.get(&format!("/api/v1/tenants/{lab}/sheet"), &[]).unwrap()["rows"][0]["state"], Json::from("done"));
}
