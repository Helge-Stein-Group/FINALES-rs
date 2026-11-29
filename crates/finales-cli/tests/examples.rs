//! The example processes and forms, run end to end against simulated
//! tenants over HTTP, with the people's parts played through the API.

use finales_cli::demo::{self, DemoOptions};
use finales_core::{obj, Json};
use finales_server::http::{self, Limits};
use finales_server::{App, Config};
use finales_tenant::Client;
use std::net::TcpListener;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

const PASSWORD: &str = "a-demo-password";

struct Lab {
    app: Arc<App>,
    url: String,
    stops: Vec<Arc<std::sync::atomic::AtomicBool>>,
}

impl Lab {
    fn open(with_courier: bool) -> Lab {
        let app = App::open(Config { password_iterations: 2_000, fsync: false, ..Config::default() }).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handler = app.clone();
        std::thread::spawn(move || http::serve(listener, handler, Limits::default()));
        let options = DemoOptions { password: PASSWORD.into(), delay: Duration::ZERO, with_courier, quiet: true };
        let running = demo::set_up(&app, &url, &options).expect("the demo sets up");
        Lab { app, url, stops: running.stops }
    }

    fn as_user(&self, name: &str) -> Client {
        Client::new(&self.url, name, PASSWORD).unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for stop in &self.stops {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

/// Polls `check` for up to thirty seconds.
fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    for _ in 0..600 {
        if let Some(value) = check() {
            return value;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

/// The open task named `name` that `client` may work on, once there is one.
fn task_named(client: &Client, name: &str) -> Json {
    eventually(&format!("the task {name}"), || {
        let open = client.get("/api/v1/tasks", &[("view", "open")]).unwrap();
        open["items"].as_array().unwrap().iter().find(|t| t["name"] == Json::from(name)).cloned()
    })
}

fn complete(client: &Client, task: &Json, variables: Json) {
    let key = task.str_at("key").unwrap();
    client.post(&format!("/api/v1/tasks/{key}/complete"), &obj! { "variables" => variables }).unwrap();
}

fn instance(client: &Client, key: &str) -> Json {
    client.get(&format!("/api/v1/instances/{key}"), &[]).unwrap()
}

fn finished(client: &Client, key: &str) -> Json {
    eventually("the instance to finish", || Some(instance(client, key)).filter(|i| i["state"] != Json::from("active")))
}

#[test]
fn the_examples_deploy_cleanly_and_the_workflow_runs_unattended() {
    let lab = Lab::open(true);
    let admin = lab.as_user("admin");

    // Every example deploys without a single remark.
    let processes = admin.get("/api/v1/processes", &[]).unwrap();
    let deployed: Vec<(&str, &Json)> = processes
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p.str_at("process_id").unwrap(), &p["definition"]["warnings"]))
        .collect();
    assert_eq!(deployed.len(), 7, "{deployed:?}");
    for (id, warnings) in &deployed {
        assert_eq!(**warnings, Json::Arr(vec![]), "{id}");
    }
    let workflow = processes
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["process_id"] == Json::from("cell-degradation-workflow"))
        .unwrap();
    assert_eq!(workflow["definition"]["provides"]["method"], Json::from("degradation_workflow"));

    // To the optimiser the whole workflow is one capability.
    let available = admin.get("/capabilities/", &[]).unwrap();
    assert!(available.as_array().unwrap().iter().any(|c| c["method"] == Json::from("degradation_workflow")));
    let ada = lab.as_user("ada");
    let tenants = ada.get("/tenants/", &[]).unwrap();
    let optimizer = tenants
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == Json::from("Optimizer"))
        .unwrap()
        .str_at("tenant_uuid")
        .unwrap()
        .to_string();
    let body = finales_tenant::client::request_body(
        "degradationEOL",
        &["degradation_workflow"],
        &demo::degradation_request(0.09, 0.27),
        &optimizer,
    );
    let request = ada.post("/requests/", &body).unwrap().as_str().unwrap().to_string();

    let result = eventually("the lifetimes", || {
        Some(ada.get(&format!("/results_requested/{request}"), &[]).unwrap()).filter(|r| !r.is_null())
    });
    let data = &result["result"]["data"];
    let lifetimes = data["degradationEOL"].as_array().unwrap();
    assert_eq!(lifetimes.len(), 3, "one prediction for each of the three cells");
    for cell in lifetimes {
        assert!(cell["end_of_life"].as_i64().unwrap() > 80, "{cell}");
        assert!(cell["cell_info"]["cell_name"].as_str().unwrap().starts_with("B-"));
    }
    assert_eq!(data["run_info"]["internal_reference"], Json::from(request.as_str()));
    // The dosed formulation, not the requested one, is what was built.
    assert_eq!(data["run_info"]["formulation"].as_array().unwrap().len(), 3);

    // The request shows which instance answered it, and that instance
    // shows the nine requests it placed in turn (three of them through the
    // process it called for each cell).
    let row = admin.get(&format!("/api/v1/requests/{request}"), &[]).unwrap();
    assert_eq!(row["status"], Json::from("resolved"));
    let serving = instance(&admin, row.str_at("handler").unwrap());
    assert_eq!(serving["state"], Json::from("completed"));
    assert_eq!(serving["requests"].as_array().unwrap().len(), 6, "five of its own and the one it answers");
    assert_eq!(serving["children"].as_array().unwrap().len(), 3);
    assert_eq!(serving["variables"]["predictions"].as_array().unwrap().len(), 3);
    assert_eq!(admin.get("/api/v1/incidents", &[]).unwrap(), Json::Arr(vec![]));

    // The whole run, with the three processes it called, replays from its
    // record alone: no tenant is asked again, and it takes the same path.
    let handler = row.str_at("handler").unwrap();
    let requests_before = admin.get("/api/v1/requests", &[]).unwrap()["total"].as_i64();
    let outcome = admin.post(&format!("/api/v1/instances/{handler}/replay"), &Json::object()).unwrap();
    assert_eq!((outcome["same_path"].as_bool(), outcome["instances"].as_i64()), (Some(true), Some(4)), "{outcome}");
    assert_eq!(outcome["same_variables"], Json::Bool(true), "{outcome}");
    assert_eq!(admin.get("/api/v1/requests", &[]).unwrap()["total"].as_i64(), requests_before);

    // And it exports for NOMAD as one upload: the instance, the three it
    // called, and all twelve requests with their results.
    let archive = admin.download("/api/v1/export/nomad", &[("instance", handler)]).unwrap();
    let text = String::from_utf8_lossy(&archive);
    let count = |needle: &str| text.matches(needle).count();
    assert!(archive.starts_with(b"PK"));
    assert_eq!(count("#FinalesProcessInstance\""), 4, "one entry per instance");
    assert!(count("#DegradationEOLDegradationModelResult\"") == 3 && count("#CapacityCyclingRequest\"") == 3);
    assert!(
        text.contains("\"unit\": \"milliampere_hour\"") && text.contains("processes/cell-degradation-workflow.v1.bpmn")
    );
    let _ = &lab.app;
}

#[test]
fn orders_and_screenings_run_with_people_in_the_loop() {
    let lab = Lab::open(false);
    let (ada, lena, omar) = (lab.as_user("ada"), lab.as_user("lena"), lab.as_user("omar"));
    let start = |process: &str, variables: Json| -> String {
        let started =
            ada.post("/api/v1/instances", &obj! { "process_id" => process, "variables" => variables }).unwrap();
        started.str_at("key").unwrap().to_string()
    };

    // A small order: mixed by the robot, carried by Lena, confirmed by Ada.
    let small =
        start("electrolyte-order", obj! { "salt" => 0.09, "ec" => 0.3, "volume" => 4, "deliver_to" => "Assembly lab" });
    let carry = task_named(&lena, "Carry the sample");
    let seen = lena.get(&format!("/api/v1/tasks/{}", carry.str_at("key").unwrap()), &[]).unwrap();
    assert_eq!(seen["variables"]["parameters"]["destination"]["address"], Json::from("Assembly lab"));
    assert_eq!(seen["variables"]["parameters"]["origin"]["detail_1"], Json::from("ASAB output rack"));
    complete(&lena, &carry, obj! { "delivered" => true, "carrier" => "Lena" });
    let receive = task_named(&ada, "Confirm receipt");
    complete(&ada, &receive, obj! { "received" => true });
    let done = finished(&ada, &small);
    assert_eq!(done["state"], Json::from("completed"));
    assert_eq!(done["variables"]["delivery"]["executant"], Json::from("Lena"));
    assert_eq!(done["variables"]["batch"]["electrolyte"]["volume"], Json::Int(4));
    assert_eq!(done["variables"]["formulation"][1]["fraction"], Json::Float(0.273));
    assert_eq!(done["activity"]["elements"]["approve"], Json::Null, "a small order skips the approval");

    // A large order waits for purchasing, and Omar turns it down.
    let large = start(
        "electrolyte-order",
        obj! { "salt" => 0.1, "ec" => 0.3, "volume" => 15, "deliver_to" => "Cycling lab", "purpose" => "refill" },
    );
    let approve = task_named(&omar, "Approve the order");
    assert_eq!(lena.get("/api/v1/tasks", &[("view", "open")]).unwrap()["total"], Json::Int(0), "not Lena's to see");
    let waiting = instance(&ada, &large);
    assert!(
        waiting["tokens"][0]["boundaries"].as_array().is_some_and(|b| b.len() == 1),
        "the reminder is armed: {waiting}"
    );
    complete(&omar, &approve, obj! { "decision" => "reject", "reason" => "over budget this quarter" });
    let declined = finished(&ada, &large);
    assert_eq!(declined["activity"]["elements"]["declined"]["completed"], Json::Int(1));
    assert_eq!(declined["requests"], Json::Arr(vec![]), "nothing was mixed");

    // A screening: three samples measured, the best cross-checked by simulation.
    let screening = start(
        "conductivity-screening",
        obj! { "salt_levels" => vec![0.03, 0.09, 0.15], "ec_share" => 0.3, "celsius" => 25 },
    );
    let review = task_named(&ada, "Review the result");
    let shown = ada.get(&format!("/api/v1/tasks/{}", review.str_at("key").unwrap()), &[]).unwrap();
    assert_eq!(shown["variables"]["measurements"].as_array().unwrap().len(), 3);
    assert_eq!(shown["variables"]["best"]["salt"], Json::Float(0.09), "the maximum of the model is near 0.09");
    complete(&ada, &review, obj! { "cross_check" => true });
    let checked = finished(&ada, &screening);
    let measured = checked["variables"]["best"]["kappa"].as_f64().unwrap();
    let simulated = checked["variables"]["best"]["kappa_simulated"].as_f64().unwrap();
    assert!((simulated / measured - 0.92).abs() < 0.12, "{measured} vs {simulated}");
    assert_eq!(checked["requests"].as_array().unwrap().len(), 4);
}

#[test]
fn a_campaign_runs_through_labs_that_serve_it_with_their_own_processes() {
    let lab = Lab::open(true);
    let (admin, ada, lena, omar) = (lab.as_user("admin"), lab.as_user("ada"), lab.as_user("lena"), lab.as_user("omar"));
    // Nothing fires timers in this test but the test itself.
    let ticking_task = |client: &Client, name: &str| {
        eventually(&format!("the task {name}"), || {
            lab.app.tick();
            let open = client.get("/api/v1/tasks", &[("view", "open")]).unwrap();
            open["items"].as_array().unwrap().iter().find(|t| t["name"] == Json::from(name)).cloned()
        })
    };
    let variables = obj! {
        "elements" => vec!["Pt", "Pd", "Ru"], "reaction" => "OER", "sputter_budget" => 400, "priority" => "high",
        "powder_mass" => 2, "offers_window" => "PT1S",
    };
    let started = ada
        .post("/api/v1/instances", &obj! { "process_id" => "catalyst-optimisation", "variables" => variables })
        .unwrap();
    let campaign = started.str_at("key").unwrap().to_string();
    let request_of = |element: &str| -> Json {
        let asked = admin.get("/api/v1/requests", &[("instance", campaign.as_str())]).unwrap();
        let found =
            asked["items"].as_array().unwrap().iter().find(|r| r["origin"]["element"] == Json::from(element)).cloned();
        let id = found.unwrap_or_else(|| panic!("the campaign has asked at {element}"));
        admin.get(&format!("/api/v1/requests/{}", id.str_at("uuid").unwrap()), &[]).unwrap()
    };

    // Theory ran, the two sputter labs made their offers, and the cheaper
    // one within the budget got the job: 280 EUR in five days rather than
    // 520 EUR tomorrow.
    let book = ticking_task(&lena, "Book the microscope");
    let sputter = request_of("sputter");
    assert_eq!(
        (sputter["status"].as_str(), sputter["served_by_name"].as_str()),
        (Some("resolved"), Some("Sputter lab A simulator"))
    );
    assert_eq!(sputter["awarded"]["price"], Json::from(280.0));
    let offers: Vec<(&str, &str, bool)> = sputter["offers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            (o["tenant_name"].as_str().unwrap(), o["status"].as_str().unwrap(), o["within_budget"] == Json::Bool(true))
        })
        .collect();
    assert!(offers.contains(&("Sputter lab A simulator", "accepted", true)), "{offers:?}");
    assert!(offers.contains(&("Sputter lab B simulator", "declined", false)), "{offers:?}");

    // The EDX request went to the Analytics lab, which serves it with its
    // own process. Its tasks are for its members only.
    let edx = request_of("edx");
    assert_eq!((edx["priority"].as_str(), edx["served_by_name"].as_str()), (Some("high"), Some("Analytics lab")));
    let internal = edx.str_at("handler").unwrap().to_string();
    assert_eq!(instance(&admin, &internal)["process_id"], Json::from("edx-measurement"));
    assert_eq!(book["candidate_groups"], Json::Arr(vec![Json::from("Analytics lab")]));
    assert_eq!(omar.get("/api/v1/tasks", &[("view", "open")]).unwrap()["total"], Json::from(0));
    let seen = lena.get(&format!("/api/v1/tasks/{}", book.str_at("key").unwrap()), &[]).unwrap();
    assert!(seen["variables"]["parameters"]["library_id"].as_str().unwrap().starts_with("LIB-"));
    assert_eq!(
        seen["variables"]["request"]["asked_by"],
        Json::from("Catalyst optimisation campaign, started by ada"),
        "the lab is told who is behind the request of a process"
    );

    // Lena books the microscope by hand and writes down the slot.
    let slot = obj! { "instrument" => "SEM-EDX 2", "booked_from" => "2026-12-02T09:00+01:00", "booked_until" => "2026-12-02T12:00+01:00" };
    complete(&lena, &book, slot);
    let edx = request_of("edx");
    assert_eq!(edx["schedule"]["resource"], Json::from("SEM-EDX 2"));
    assert_eq!(edx["schedule"]["booked_from"], Json::from("2026-12-02T08:00:00.000000+00:00"));
    assert_eq!(edx["schedule"]["expected_at"], edx["schedule"]["booked_until"]);
    let waiting = instance(&ada, &campaign);
    assert_eq!(waiting["state"], Json::from("active"));

    // She measures, uploads the map with the task, and marks it done.
    let measure = task_named(&lena, "Measure and upload");
    let target = [("target_kind", "form"), ("target_id", measure.str_at("key").unwrap()), ("filename", "LIB map.csv")];
    let file = lena.upload("/api/v1/attachments", &target, "text/csv", b"area,Pt,Pd,Ru\n1,42,31,27\n").unwrap();
    let measured =
        obj! { "areas_measured" => 342, "measured_by" => "Lena", "data_files" => vec![file.str_at("id").unwrap()] };
    complete(&lena, &measure, measured);
    assert_eq!(finished(&admin, &internal)["state"], Json::from("completed"));
    let edx = request_of("edx");
    assert_eq!(edx["status"], Json::from("resolved"));
    assert_eq!(edx["result_records"][0]["tenant_name"], Json::from("Analytics lab"));
    assert_eq!(edx["result_records"][0]["data"]["instrument"], Json::from("SEM-EDX 2"));

    // The droplet cell is booked through the booking tenant; the slot it
    // hands out is what the requester is told.
    let scan = ticking_task(&lena, "Run the scan and upload");
    let seen = lena.get(&format!("/api/v1/tasks/{}", scan.str_at("key").unwrap()), &[]).unwrap();
    assert_eq!(seen["variables"]["slot"]["resource"], Json::from("SDC 1"));
    let reference = seen["variables"]["slot"]["reference"].as_str().unwrap().to_string();
    assert!(reference.starts_with("CAL-"));
    let sdc = request_of("sdc");
    assert_eq!(sdc["served_by_name"], Json::from("Electrochemistry lab"));
    assert_eq!(sdc["schedule"]["booking_ref"], Json::from(reference.as_str()));
    assert_eq!(sdc["schedule"]["booked_from"], seen["variables"]["slot"]["booked_from"]);
    let found = obj! { "best_area" => 117, "best_composition" => "Pt42Pd31Ru27", "best_overpotential_mV" => 268, "measured_by" => "Lena" };
    complete(&lena, &scan, found);

    // Powder and XRD run by themselves; Ada decides to scale up.
    let decide = ticking_task(&ada, "Decide on the scale-up");
    complete(&ada, &decide, obj! { "decision" => "scale_up", "scale_up_mass" => 50 });
    let done = finished(&ada, &campaign);
    assert_eq!(done["state"], Json::from("completed"), "{}", done["incidents"]);
    assert!(done["variables"]["batch"]["batch_id"].as_str().unwrap().starts_with("BATCH-"));
    assert_eq!(done["variables"]["sdc"]["best_composition"], Json::from("Pt42Pd31Ru27"));
    assert_eq!(admin.get("/api/v1/incidents", &[]).unwrap(), Json::Arr(vec![]));

    // The sheet of the lab shows what it did and when.
    let labs = admin.get("/api/v1/tenants", &[]).unwrap();
    let analytics = labs.as_array().unwrap().iter().find(|t| t["name"] == Json::from("Analytics lab")).unwrap();
    assert_eq!(analytics["workflows"]["composition/edx"], Json::from("edx-measurement"));
    // The lab's process is the lab's offer, not one of the installation's.
    let engine = labs.as_array().unwrap().iter().find(|t| t["kind"] == Json::from("engine")).unwrap();
    let offered: Vec<&str> =
        engine["limitations"].as_array().unwrap().iter().filter_map(|l| l["quantity"].as_str()).collect();
    assert!(offered.contains(&"degradationEOL") && !offered.contains(&"composition"), "{offered:?}");
    let sheet = lena.get(&format!("/api/v1/tenants/{}/sheet", analytics.str_at("uuid").unwrap()), &[]).unwrap();
    let row = &sheet["rows"][0];
    assert_eq!((row["state"].as_str(), row["quantity"].as_str()), (Some("done"), Some("composition")));
    assert_eq!(row["schedule"]["resource"], Json::from("SEM-EDX 2"));

    // The record of the campaign holds the offers, the slots and the runs
    // of the labs that served it; it replays without asking anyone.
    let record =
        Json::parse_bytes(&admin.download(&format!("/api/v1/instances/{campaign}/record"), &[]).unwrap()).unwrap();
    let asked = |element: &str| {
        record["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["origin"]["element"] == Json::from(element))
            .cloned()
            .unwrap()
    };
    assert_eq!(asked("sputter")["offers"].as_array().unwrap().len(), 2);
    // Someone who could not have accepted an offer gets the record with
    // the accepted one only: what the others asked stays between them and
    // whoever asked.
    // (Lena, whose lab served one request of the campaign, does not get
    // the campaign's record at all; a modeler may read every run.)
    assert!(lena.download(&format!("/api/v1/instances/{campaign}/record"), &[]).is_err());
    admin
        .post("/api/v1/users", &obj! { "username" => "mia", "password" => PASSWORD, "usergroups" => vec!["modeler"] })
        .unwrap();
    let mia = lab.as_user("mia");
    let theirs =
        Json::parse_bytes(&mia.download(&format!("/api/v1/instances/{campaign}/record"), &[]).unwrap()).unwrap();
    let seen: Vec<&str> = theirs["requests"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["origin"]["element"] == Json::from("sputter"))
        .flat_map(|r| r["offers"].as_array().unwrap().iter())
        .map(|o| o["status"].as_str().unwrap())
        .collect();
    assert_eq!(seen, ["accepted"]);
    assert_eq!(asked("edx")["served_by_run"]["instance"]["process_id"], Json::from("edx-measurement"));
    assert_eq!(asked("edx")["served_by_run"]["tasks"].as_array().unwrap().len(), 2);
    assert_eq!(asked("sdc")["schedule"]["booking_ref"], Json::from(reference.as_str()));
    let outcome = admin.post(&format!("/api/v1/instances/{campaign}/replay"), &Json::object()).unwrap();
    assert_eq!(
        (outcome["same_path"].as_bool(), outcome["same_variables"].as_bool()),
        (Some(true), Some(true)),
        "{outcome}"
    );

    // And the export for NOMAD takes the labs' runs along, with the file
    // Lena uploaded and what each request cost and when it was booked.
    let archive = admin.download("/api/v1/export/nomad", &[("instance", campaign.as_str())]).unwrap();
    let text = String::from_utf8_lossy(&archive);
    assert_eq!(text.matches("#FinalesProcessInstance\"").count(), 3, "the campaign and the two labs' runs");
    for expected in [
        "processes/edx-measurement.v1.bpmn",
        "processes/sdc-measurement.v1.bpmn",
        "LIB map.csv",
        "\"booked_resource\": \"SEM-EDX 2\"",
        "\"award_rule\": \"cheapest\"",
        "\"price\": 280",
        "#CompositionEdxResult\"",
        "#ActivityScanningDropletCellRequest\"",
    ] {
        assert!(text.contains(expected), "the export holds {expected}");
    }
}
