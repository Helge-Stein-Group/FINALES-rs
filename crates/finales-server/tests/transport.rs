//! Quality of service: requests that must be fast, and files too large
//! for one request body. Over real HTTP.

mod support;

use finales_core::crypto::{hex_encode, sha256};
use finales_core::{obj, Json};
use finales_server::Config;
use finales_tenant::client::request_body;
use finales_tenant::Client;
use std::time::{Duration, Instant};
use support::*;

fn tenant(admin: &Client, spec: Json) -> String {
    admin.post("/api/v1/tenants", &spec).unwrap().str_at("uuid").unwrap().to_string()
}

fn spectra(admin: &Client) {
    let capability = obj! {
        "quantity" => "spectrum", "method" => "raman",
        "json_schema_specifications" => obj! {
            "type" => "object", "properties" => obj! { "sample" => obj! { "type" => "string" } }, "required" => vec!["sample"],
        },
        "json_schema_result_output" => obj! {
            "type" => "object",
            "properties" => obj! { "peak" => obj! { "type" => "number" }, "files" => obj! { "type" => "array", "items" => obj! { "type" => "string" } } },
        },
    };
    admin.post("/api/v1/capabilities", &capability).unwrap();
}

fn ask(client: &Client, tenant: &str, extra: Json) -> Result<String, finales_tenant::client::ClientError> {
    let mut body = request_body("spectrum", &["raman"], &obj! { "sample" => "wafer 17" }, tenant);
    body.as_object_mut().unwrap().merge(extra.as_object().unwrap());
    client.post("/requests/", &body).map(|id| id.as_str().unwrap().to_string())
}

fn result_for(id: &str, tenant: &str, data: Json) -> Json {
    obj! {
        "data" => data, "quantity" => "spectrum", "method" => vec!["raman"],
        "parameters" => obj! { "raman" => obj! { "sample" => "wafer 17" } },
        "tenant_uuid" => tenant, "request_uuid" => id,
    }
}

#[test]
fn what_must_be_fast_goes_first_and_reaches_a_waiting_tenant_at_once() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    spectra(&admin);
    let research = tenant(&admin, obj! { "name" => "Research group", "limitations" => Json::Arr(vec![]) });

    // However it is spelt, and ahead of what is merely urgent.
    let urgent = ask(&ada, &research, obj! { "priority" => "urgent" }).unwrap();
    let fast = ask(&ada, &research, obj! { "qos" => "criticalLatency" }).unwrap();
    let plain = ask(&ada, &research, Json::object()).unwrap();
    assert_eq!(status_of(ask(&ada, &research, obj! { "qos" => "warp" })), 422);
    let pending = ada.get("/pending_requests/", &[]).unwrap();
    let order: Vec<&str> = pending.as_array().unwrap().iter().filter_map(|r| r.str_at("uuid")).collect();
    assert_eq!(order, [fast.as_str(), urgent.as_str(), plain.as_str()]);
    assert_eq!(ada.get(&format!("/api/v1/requests/{fast}"), &[]).unwrap()["qos"], Json::from("critical_latency"));
    assert_eq!(pending[0]["terms"]["qos"], Json::from("critical_latency"));
    assert_eq!(pending[2].get("terms"), None, "a plain request looks as in FINALES2");

    // A tenant that would look only every 30 seconds, but lets the server
    // wake it.
    let robot = server.user("robot", &["lab"]);
    let mut raman = finales_tenant::Tenant::new("Raman", server.user("raman", &["lab"]))
        .method("spectrum", "raman", Json::Arr(vec![]), |_| Ok(obj! { "peak" => 520.7 }))
        .woken_by_server();
    raman.sleep = Duration::from_secs(30);
    raman.log = Box::new(|_| {});
    raman.register_with(&admin).unwrap();
    let stop = raman.stop.clone();
    let running = std::thread::spawn(move || raman.run());
    // It serves what is there, then waits.
    for id in [&fast, &urgent, &plain] {
        assert!(robot.wait_for_result(id, Duration::from_secs(20)).unwrap().is_some());
    }

    let mut times = Vec::new();
    for _ in 0..20 {
        let started = Instant::now();
        let id = ask(&ada, &research, obj! { "qos" => "critical_latency" }).unwrap();
        let result = ada.wait_for_result(&id, Duration::from_secs(20)).unwrap().expect("a result");
        times.push(started.elapsed());
        assert_eq!(result["result"]["data"]["peak"], Json::Float(520.7));
    }
    times.sort();
    println!("request to result, woken by the server: median {:?}, slowest {:?}", times[10], times[19]);
    assert!(times[10] < Duration::from_secs(2), "far below the tenant's 30 s pause: {:?}", times[10]);

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    running.join().unwrap();
    // Waiting for nothing ends when the time is up.
    let started = Instant::now();
    let seen = ada.changes(0, Duration::ZERO, "").unwrap();
    assert_eq!(ada.changes(seen, Duration::from_secs(1), "tenants").unwrap(), seen);
    assert!(started.elapsed() >= Duration::from_millis(900));
}

#[test]
fn large_files_arrive_in_parts_and_are_read_in_ranges() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let lena = server.user("lena", &["lab"]);
    spectra(&admin);
    let research = tenant(&admin, obj! { "name" => "Research group", "limitations" => Json::Arr(vec![]) });
    let lab = tenant(
        &admin,
        obj! { "name" => "Raman lab", "members" => vec!["lena"],
        "limitations" => vec![obj! { "quantity" => "spectrum", "method" => "raman", "limitations" => Json::Arr(vec![]) }] },
    );
    let id = ask(&ada, &research, obj! { "qos" => "large-files" }).unwrap();

    // 20 MiB that look like an HDF5 file: three parts.
    let mut content = b"\x89HDF\r\n\x1a\n".to_vec();
    let mut state = 0x9e3779b97f4a7c15u64;
    while content.len() < 20 * 1024 * 1024 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        content.extend_from_slice(&state.to_le_bytes());
    }
    let dir = std::env::temp_dir().join(format!("finales-transport-{}", finales_core::crypto::uuid4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("map 17.h5");
    std::fs::write(&path, &content).unwrap();

    let file = lena.upload_file(&path, "application/octet-stream", ("request", &id)).unwrap();
    let file_id = file.str_at("id").unwrap();
    assert_eq!(file["size"], Json::Int(content.len() as i64));
    assert_eq!(file.str_at("sha256").unwrap(), hex_encode(&sha256(&content)));
    assert_eq!((file.str_at("filename"), file.str_at("content_type")), (Some("map 17.h5"), Some("application/x-hdf5")));
    assert_eq!(
        ada.get("/api/v1/journal", &[("target_kind", "request"), ("target_id", &id)]).unwrap()["attachments"][0]["id"],
        file["id"]
    );

    // A slice from the middle, without the rest; then all of it.
    assert_eq!(ada.download_range(file_id, 9_999_999, 4096).unwrap(), content[9_999_999..9_999_999 + 4096]);
    assert_eq!(ada.download_range(file_id, content.len() as u64 - 3, 100).unwrap(), content[content.len() - 3..]);
    assert_eq!(status_of(ada.download_range(file_id, content.len() as u64, 1)), 416);
    let copy = dir.join("copy.h5");
    assert_eq!(ada.download_file(file_id, &copy).unwrap(), content.len() as u64);
    assert!(std::fs::read(&copy).unwrap() == content);
    assert!(
        ada.download(&format!("/api/v1/attachments/{file_id}/content"), &[]).unwrap() == content,
        "in one piece too"
    );

    // The result names the file; the bulk does not go through as JSON.
    let ids: Vec<String> = (0..40_000).map(|n| format!("not-a-file-but-a-lot-of-text-{n}")).collect();
    let too_much = result_for(&id, &lab, obj! { "peak" => 520.7, "files" => ids });
    assert!(detail_of(lena.post("/results/", &too_much)).contains("/api/v1/uploads"));
    lena.post("/results/", &result_for(&id, &lab, obj! { "peak" => 520.7, "files" => vec![file_id] })).unwrap();

    // By hand: where a broken upload is picked up, and what is refused.
    let begun = lena.post("/api/v1/uploads", &obj! { "filename" => "../notes.txt", "size" => 10 }).unwrap();
    let place = format!("/api/v1/uploads/{}", begun.str_at("id").unwrap());
    assert_eq!((begun.str_at("filename"), &begun["offset"]), (Some("notes.txt"), &Json::Int(0)));
    assert_eq!(lena.put_bytes(&place, &[("offset", "0")], b"hello").unwrap()["offset"], Json::Int(5));
    assert_eq!(status_of(lena.put_bytes(&place, &[("offset", "0")], b"hello")), 409, "it is there already");
    assert_eq!(status_of(ada.get(&place, &[])), 403, "it is lena's");
    assert_eq!(lena.get(&place, &[]).unwrap()["offset"], Json::Int(5));
    assert_eq!(status_of(lena.post(&format!("{place}/finish"), &Json::object())), 409, "half of it is missing");
    lena.put_bytes(&place, &[("offset", "5")], b"world").unwrap();
    let wrong = obj! { "sha256" => "0".repeat(64) };
    assert!(detail_of(lena.post(&format!("{place}/finish"), &wrong)).contains("damaged"));
    assert_eq!(status_of(lena.get(&place, &[])), 404);

    // A server says how much it takes.
    let small = TestServer::start(Config { max_file_bytes: 1000, ..config() });
    let user = small.user("ada", &["research"]);
    assert_eq!(status_of(user.post("/api/v1/uploads", &obj! { "filename" => "big.h5", "size" => 1001 })), 413);
    let open = user.post("/api/v1/uploads", &obj! { "filename" => "big.h5" }).unwrap();
    let place = format!("/api/v1/uploads/{}", open.str_at("id").unwrap());
    assert_eq!(status_of(user.put_bytes(&place, &[], &[0u8; 1001])), 413);
    user.post_query(&place, &[]).unwrap_err();
    let _ = std::fs::remove_dir_all(dir);
}
