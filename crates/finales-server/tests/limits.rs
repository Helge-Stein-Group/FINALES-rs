//! Limits on storage and on work: what one user can keep, how long a
//! request can hold everybody else up, and who can read the files on
//! disk. Over real HTTP.

mod support;

use finales_core::crypto::{hex_encode, sha256};
use finales_core::{obj, Json};
use finales_server::Config;
use finales_tenant::client::request_body;
use finales_tenant::Client;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use support::*;

fn temp_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("finales-limits-{tag}-{}", finales_core::crypto::uuid4()))
}

/// Sends a DELETE as `name` and returns the status.
fn delete(server: &TestServer, name: &str, path: &str) -> u16 {
    let password = format!("password-of-{name}");
    let token = Client::new(&server.url, name, &password)
        .unwrap()
        .post("/user_management/authenticate", &obj! { "username" => name, "password" => password })
        .unwrap();
    let token = token.str_at("access_token").unwrap();
    let mut stream = std::net::TcpStream::connect(server.url.trim_start_matches("http://")).unwrap();
    write!(stream, "DELETE {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\nauthorization: Bearer {token}\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer.split_whitespace().nth(1).and_then(|status| status.parse().ok()).expect("a status line")
}

fn attach(client: &Client, bytes: &[u8]) -> Json {
    client.upload("/api/v1/attachments", &[("filename", "data.bin")], "application/octet-stream", bytes).unwrap()
}

/// Every file below `dir`, by its name.
fn files_below(dir: &std::path::Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.path().is_dir() {
            found.extend(files_below(&entry.path()));
        } else {
            found.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    found
}

#[test]
fn evaluating_a_form_does_not_hold_other_requests_up() {
    let server = TestServer::new();
    let ada = server.user("ada", &["research"]);
    let lena = server.user("lena", &["lab"]);
    // Slow, but it ends: 2,000 fields, each hidden by a condition that
    // counts for a while. The request itself is small and quickly read.
    let fields: Vec<Json> = (0..2000)
        .map(|n| {
            obj! { "type" => "number", "key" => format!("f{n}"),
            "conditional" => obj! { "hide" => "=count(for i in 1..12000 return i * 2) < 0" } }
        })
        .collect();
    let slow = obj! { "form" => obj! { "components" => fields }, "data" => Json::object() };
    let done = AtomicBool::new(false);
    let (took, slowest, asked) = std::thread::scope(|scope| {
        let evaluation = scope.spawn(|| {
            let started = Instant::now();
            let answer = ada.post("/api/v1/forms/evaluate", &slow);
            done.store(true, Ordering::SeqCst);
            (started.elapsed(), answer)
        });
        // Somebody else goes on working meanwhile.
        let (mut slowest, mut asked) = (Duration::ZERO, 0);
        while !done.load(Ordering::SeqCst) {
            let started = Instant::now();
            assert_eq!(lena.get("/api/v1/me", &[]).unwrap().str_at("username"), Some("lena"));
            slowest = slowest.max(started.elapsed());
            asked += 1;
            std::thread::sleep(Duration::from_millis(2));
        }
        let (took, answer) = evaluation.join().unwrap();
        assert!(answer.unwrap()["schema"]["properties"].as_object().is_some());
        (took, slowest, asked)
    });
    println!("the evaluation took {took:?}; meanwhile {asked} other requests, the slowest {slowest:?}");
    if took < Duration::from_millis(200) {
        // Too quick on this machine (or cut short by a budget) to tell
        // waiting from not waiting.
        return;
    }
    // Had the evaluation held the store, one of these requests would have
    // waited for the rest of it.
    assert!(slowest < took / 2, "a request took {slowest:?} while a form was evaluated for {took:?}");
    assert!(asked >= 2, "{asked} requests were answered during {took:?}");
}

#[test]
fn form_keys_are_plain_names() {
    let server = TestServer::new();
    let ada = server.user("ada", &["research"]);
    let form = |key: &str| obj! { "schema" => obj! { "components" => vec![obj! { "type" => "textfield", "label" => "Name", "key" => key }] } };
    ada.put("/api/v1/forms/plain", &form("sample.InChIKey")).unwrap();
    for (key, reason) in [
        ("__proto__.polluted", "must not contain __proto__"),
        ("a.constructor.prototype", "must not contain constructor"),
        ("has space", "not usable"),
        ("a.b.c.d.e.f.g.h.i.j.k.l.m.n.o.p.q", "more than 16 parts"),
    ] {
        let detail = detail_of(ada.put("/api/v1/forms/odd", &form(key)));
        assert!(detail.contains(reason), "{key}: {detail}");
    }
    let many: Vec<Json> = (0..2001).map(|n| obj! { "type" => "number", "key" => format!("f{n}") }).collect();
    let detail = detail_of(ada.put("/api/v1/forms/many", &obj! { "schema" => obj! { "components" => many } }));
    assert!(detail.contains("at most 2000 components"), "{detail}");

    // A form that is only evaluated is not checked first; a key with
    // 200,000 parts is left out, and the server lives.
    let deep = vec!["a"; 200_000].join(".");
    let unchecked = obj! { "components" => vec![
        obj! { "type" => "textfield", "key" => deep, "validate" => obj! { "required" => true } },
        obj! { "type" => "textfield", "key" => "__proto__.x" },
        obj! { "type" => "number", "key" => "kept" },
    ] };
    let answer =
        ada.post("/api/v1/forms/evaluate", &obj! { "form" => unchecked, "data" => obj! { "kept" => 3 } }).unwrap();
    assert_eq!(answer["data"], obj! { "kept" => 3 });
    assert_eq!(answer["schema"]["properties"].as_object().unwrap().len(), 1);
    assert_eq!(answer["violations"], Json::Arr(vec![]));
    assert!(ada.get("/api/v1/me", &[]).is_ok());
}

#[cfg(unix)]
#[test]
fn what_is_written_to_disk_is_for_the_server_account_alone() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let dir = temp_dir("modes");
    // A directory from before, open to others, is closed on start.
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    {
        let server = TestServer::start(Config { data_dir: Some(dir.clone()), ..config() });
        assert_eq!(mode(&dir), 0o700);
        let ada = server.user("ada", &["research"]);
        attach(&ada, b"in one piece");
        let begun = ada.post("/api/v1/uploads", &obj! { "filename" => "parts.bin" }).unwrap();
        let place = format!("/api/v1/uploads/{}", begun.str_at("id").unwrap());
        ada.put_bytes(&place, &[("offset", "0")], b"in parts").unwrap();
        // While the upload is open: its part and its description.
        for entry in std::fs::read_dir(dir.join("uploads")).unwrap() {
            let path = entry.unwrap().path();
            assert_eq!(mode(&path), 0o600, "{}", path.display());
        }
        assert_eq!(std::fs::read_dir(dir.join("uploads")).unwrap().count(), 2);
        ada.post(&format!("{place}/finish"), &Json::object()).unwrap();
        server.app.transact(|db| db.compact().map_err(Into::into)).unwrap();

        fn check(dir: &std::path::Path, mode: &dyn Fn(&std::path::Path) -> u32, seen: &mut Vec<String>) {
            assert_eq!(mode(dir), 0o700, "{}", dir.display());
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    check(&path, mode, seen);
                } else if path.file_name().is_some_and(|name| name != "secret.key") {
                    assert_eq!(mode(&path), 0o600, "{}", path.display());
                    seen.push(path.file_name().unwrap().to_string_lossy().into_owned());
                }
            }
        }
        let mut seen = Vec::new();
        check(&dir, &mode, &mut seen);
        for expected in [
            "LOCK",
            "journal.jsonl",
            "snapshot.json",
            &hex_encode(&sha256(b"in one piece")),
            &hex_encode(&sha256(b"in parts")),
        ] {
            assert!(seen.iter().any(|name| name == expected), "{expected} in {seen:?}");
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_user_keeps_no_more_than_the_quota_and_a_few_open_uploads() {
    let server = TestServer::start(Config { user_quota_bytes: 1000, max_open_uploads_per_user: 2, ..config() });
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let lena = server.user("lena", &["lab"]);

    // In one piece.
    let first = attach(&ada, &[1u8; 600]);
    let refused = ada.upload("/api/v1/attachments", &[], "application/octet-stream", &[2u8; 600]);
    assert_eq!(status_of(refused), 413);
    let refused = ada.upload("/api/v1/attachments", &[], "application/octet-stream", &[2u8; 600]);
    assert!(detail_of(refused).contains("more than the 1000 bytes a user may keep"), "the message names the limit");
    // The quota is each user's own, and not an administrator's.
    attach(&lena, &[3u8; 900]);
    attach(&admin, &[4u8; 5000]);

    // In parts: what is announced counts from the beginning.
    assert_eq!(status_of(ada.post("/api/v1/uploads", &obj! { "filename" => "big.h5", "size" => 401 })), 413);
    let announced = ada.post("/api/v1/uploads", &obj! { "filename" => "fits.h5", "size" => 300 }).unwrap();
    let announced = format!("/api/v1/uploads/{}", announced.str_at("id").unwrap());
    // 600 kept and 300 set aside: 100 are left for an upload that says nothing.
    let open = ada.post("/api/v1/uploads", &obj! { "filename" => "unknown.h5" }).unwrap();
    let open = format!("/api/v1/uploads/{}", open.str_at("id").unwrap());
    assert_eq!(ada.put_bytes(&open, &[("offset", "0")], &[5u8; 60]).unwrap()["offset"], Json::Int(60));
    assert_eq!(status_of(ada.put_bytes(&open, &[("offset", "60")], &[5u8; 41])), 413, "every chunk is counted");
    assert_eq!(ada.get(&open, &[]).unwrap()["offset"], Json::Int(60), "nothing of the refused chunk was kept");
    assert_eq!(ada.put_bytes(&open, &[("offset", "60")], &[5u8; 40]).unwrap()["offset"], Json::Int(100));
    // What was announced has its room.
    ada.put_bytes(&announced, &[("offset", "0")], &[6u8; 300]).unwrap();

    // No more than two uploads open at a time, whatever their size.
    let third = ada.post("/api/v1/uploads", &obj! { "filename" => "third.h5", "size" => 0 });
    assert_eq!(status_of(third), 413);
    let third = ada.post("/api/v1/uploads", &obj! { "filename" => "third.h5", "size" => 0 });
    assert!(detail_of(third).contains("2 uploads open"), "the message names the limit");
    assert_eq!(server.app.uploads.usage("ada"), (2, 400));

    // Finishing turns an upload into an attachment of the same size.
    let finished = ada.post(&format!("{announced}/finish"), &Json::object()).unwrap();
    assert_eq!(finished["size"], Json::Int(300));
    ada.post(&format!("{open}/finish"), &Json::object()).unwrap();
    assert_eq!(server.app.uploads.usage("ada"), (0, 0));
    assert_eq!(status_of(ada.upload("/api/v1/attachments", &[], "application/octet-stream", b"x")), 413, "full");

    // Removing a file makes room again.
    assert_eq!(delete(&server, "ada", &format!("/api/v1/attachments/{}", first.str_at("id").unwrap())), 200);
    attach(&ada, &[7u8; 600]);

    // No quota, no limit.
    let open_house = TestServer::start(Config { user_quota_bytes: 0, max_open_uploads_per_user: 0, ..config() });
    let omar = open_house.user("omar", &["lab"]);
    for _ in 0..10 {
        omar.post("/api/v1/uploads", &obj! { "filename" => "any.h5", "size" => 1_000_000 }).unwrap();
    }
    assert_eq!(Config::default().max_file_bytes, 16 << 30);
    assert_eq!((Config::default().user_quota_bytes, Config::default().max_open_uploads_per_user), (50 << 30, 8));
}

#[test]
fn the_file_goes_with_the_last_attachment_that_names_it() {
    let dir = temp_dir("delete");
    for data_dir in [Some(dir.clone()), None] {
        let on_disk = data_dir.is_some();
        let server = TestServer::start(Config { data_dir, ..config() });
        let ada = server.user("ada", &["research"]);
        let lena = server.user("lena", &["lab"]);
        let content = b"the same spectrum, attached twice";
        let digest = hex_encode(&sha256(content));
        let (one, two) = (attach(&ada, content), attach(&lena, content));
        let other = attach(&ada, b"something else");
        let path = |file: &Json| format!("/api/v1/attachments/{}", file.str_at("id").unwrap());
        if on_disk {
            assert_eq!(files_below(&dir.join("blobs")).len(), 2, "content is kept once");
        }

        assert_eq!(delete(&server, "lena", &path(&one)), 403, "it is ada's");
        assert_eq!(server.app.blobs.size(&digest), Some(content.len() as u64));
        assert_eq!(delete(&server, "ada", &path(&one)), 200);
        // Lena's attachment names the same content: it stays.
        assert_eq!(server.app.blobs.size(&digest), Some(content.len() as u64));
        assert_eq!(lena.download(&format!("{}/content", path(&two)), &[]).unwrap(), content);
        assert_eq!(delete(&server, "lena", &path(&two)), 200);
        assert_eq!(server.app.blobs.size(&digest), None, "the last one took the file along");
        if on_disk {
            assert_eq!(files_below(&dir.join("blobs")), [hex_encode(&sha256(b"something else"))]);
        }
        assert_eq!(ada.download(&format!("{}/content", path(&other)), &[]).unwrap(), b"something else");

        // The files of a note go with the note.
        let note = ada.post("/api/v1/notes", &obj! { "text" => "see the photo" }).unwrap();
        let target = [("target_kind", "note"), ("target_id", note.str_at("id").unwrap())];
        ada.upload("/api/v1/attachments", &target, "image/png", b"a photo of the cell").unwrap();
        let photo = hex_encode(&sha256(b"a photo of the cell"));
        assert!(server.app.blobs.size(&photo).is_some());
        assert_eq!(delete(&server, "ada", &format!("/api/v1/notes/{}", note.str_at("id").unwrap())), 200);
        assert_eq!(server.app.blobs.size(&photo), None);

        // The same content can come back afterwards.
        let again = attach(&ada, content);
        assert_eq!(ada.download(&format!("{}/content", path(&again)), &[]).unwrap(), content);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn abandoned_uploads_are_swept_while_the_server_runs() {
    let dir = temp_dir("sweep");
    let server = TestServer::start(Config { data_dir: Some(dir.clone()), ..config() });
    let ada = server.user("ada", &["research"]);
    let begun = ada.post("/api/v1/uploads", &obj! { "filename" => "left.h5", "size" => 100 }).unwrap();
    let place = format!("/api/v1/uploads/{}", begun.str_at("id").unwrap());
    ada.put_bytes(&place, &[("offset", "0")], b"and then nothing").unwrap();
    let kept = ada.post("/api/v1/uploads", &obj! { "filename" => "going.h5" }).unwrap();
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(8 * 24 * 3600);
    for kind in ["part", "json"] {
        let file = dir.join("uploads").join(format!("{}.{kind}", begun.str_at("id").unwrap()));
        std::fs::File::options().write(true).open(file).unwrap().set_modified(long_ago).unwrap();
    }
    // The timer thread calls this every half second; it looks at the disk
    // once an hour, so here the sweep is called as it then would be.
    server.app.tick();
    assert_eq!(server.app.uploads.usage("ada"), (2, 100), "not due within the first hour");
    assert_eq!(server.app.uploads.sweep(finales_server::uploads::KEEP_UNFINISHED), 2);
    assert_eq!(status_of(ada.get(&place, &[])), 404);
    assert_eq!(server.app.uploads.usage("ada"), (1, 0));
    assert_eq!(
        ada.get(&format!("/api/v1/uploads/{}", kept.str_at("id").unwrap()), &[]).unwrap()["offset"],
        Json::Int(0)
    );
    assert_eq!(files_below(&dir.join("uploads")).len(), 2);
    drop(server);
    let _ = std::fs::remove_dir_all(dir);
}

/// A request with files attached, and the export of it.
fn export_with_files(config: Config, files: &[&[u8]]) -> (Vec<u8>, Vec<String>) {
    let server = TestServer::start(config);
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let capability = obj! {
        "quantity" => "spectrum", "method" => "raman",
        "json_schema_specifications" => obj! { "type" => "object", "properties" => obj! { "sample" => obj! { "type" => "string" } } },
        "json_schema_result_output" => obj! { "type" => "object", "properties" => obj! { "peak" => obj! { "type" => "number" } } },
    };
    admin.post("/api/v1/capabilities", &capability).unwrap();
    let research = admin
        .post(
            "/api/v1/tenants",
            &obj! { "name" => "Research group", "members" => vec!["ada"], "limitations" => Json::Arr(vec![]) },
        )
        .unwrap();
    let body = request_body("spectrum", &["raman"], &obj! { "sample" => "wafer 17" }, research.str_at("uuid").unwrap());
    let request = ada.post("/requests/", &body).unwrap();
    let request = request.as_str().unwrap();
    let mut ids = Vec::new();
    for (n, content) in files.iter().enumerate() {
        let target = [("target_kind", "request"), ("target_id", request), ("filename", &format!("file-{n}.bin"))];
        let file = ada.upload("/api/v1/attachments", &target, "application/octet-stream", content).unwrap();
        ids.push(file.str_at("id").unwrap().to_string());
    }
    (ada.download("/api/v1/export/nomad", &[("request", request)]).unwrap(), ids)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// The text of one file of an archive whose entries are stored as they
/// are: from after its name up to the next entry.
fn text_in(archive: &[u8], name: &str) -> String {
    let at = archive.windows(name.len()).position(|w| w == name.as_bytes()).expect("the file is in the archive");
    let rest = &archive[at + name.len()..];
    let end = rest.windows(4).position(|w| w == b"PK\x03\x04" || w == b"PK\x01\x02").unwrap_or(rest.len());
    String::from_utf8_lossy(&rest[..end]).into_owned()
}

#[test]
fn an_export_leaves_out_what_is_too_large_and_says_so() {
    let small = [b"small-file-".as_slice(), &[b'a'; 500]].concat();
    let large = [b"large-file-".as_slice(), &[b'b'; 5000]].concat();
    let (archive, ids) =
        export_with_files(Config { export_max_file_bytes: 1000, ..config() }, &[&small, &large, &small[..300]]);
    assert!(contains(&archive, &small) && contains(&archive, &small[..300]));
    assert!(!contains(&archive, &large[..100]), "the large file is not in the archive");
    // The archive's own manifest and README name what is missing.
    let manifest = Json::parse(&text_in(&archive, "finales-export.json")).unwrap();
    assert_eq!(manifest["complete"], Json::Bool(false));
    assert_eq!(manifest["entries"]["attachments"], Json::Int(2));
    assert_eq!(manifest["entries"]["attachments not included"], Json::Int(1));
    let omitted = manifest["omitted"].as_array().unwrap();
    assert_eq!(omitted.len(), 1);
    assert_eq!(omitted[0].str_at("id"), Some(ids[1].as_str()));
    assert_eq!(
        (omitted[0].str_at("filename"), &omitted[0]["size"]),
        (Some("file-1.bin"), &Json::Int(large.len() as i64))
    );
    assert_eq!(omitted[0].str_at("sha256"), Some(hex_encode(&sha256(&large)).as_str()));
    assert!(omitted[0].str_at("reason").unwrap().starts_with("not included: too large"));
    assert!(manifest["remarks"].as_array().unwrap().iter().any(|r| r.as_str().is_some_and(|r| r.contains(&ids[1]))));
    let readme = text_in(&archive, "README.md");
    assert!(readme.contains("## Not included") && readme.contains(&ids[1]) && readme.contains("download_file"));

    // And an archive takes files only until it holds so much.
    let block = |byte: u8| [format!("block-{byte}-").as_bytes(), &vec![byte; 200_000]].concat();
    let (first, second, third) = (block(b'x'), block(b'y'), block(b'z'));
    let (archive, ids) =
        export_with_files(Config { export_max_total_bytes: 450_000, ..config() }, &[&first, &second, &third]);
    let manifest = Json::parse(&text_in(&archive, "finales-export.json")).unwrap();
    let omitted = manifest["omitted"].as_array().unwrap();
    assert_eq!(omitted.iter().filter_map(|o| o.str_at("id")).collect::<Vec<_>>(), [ids[2].as_str()]);
    assert!(omitted[0].str_at("reason").unwrap().starts_with("not included: the archive is full"));
    assert!(contains(&archive, &first) && contains(&archive, &second) && !contains(&archive, &third[..100]));

    // Nothing left out: the manifest says that too.
    let (archive, _) = export_with_files(config(), &[&small]);
    let manifest = Json::parse(&text_in(&archive, "finales-export.json")).unwrap();
    assert_eq!((&manifest["complete"], &manifest["omitted"]), (&Json::Bool(true), &Json::Arr(vec![])));
    assert!(!text_in(&archive, "README.md").contains("## Not included"));
}

#[test]
fn only_so_many_requests_wait_for_changes() {
    let server = TestServer::start(Config { max_long_polls_per_user: 1, max_long_polls: 2, ..config() });
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let lena = server.user("lena", &["lab"]);
    let omar = server.user("omar", &["lab"]);
    let seen = ada.changes(0, Duration::ZERO, "").unwrap();
    let long = Duration::from_secs(20);
    let waiting = |client: &Client| client.changes(seen, long, "tenants").unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| (waiting(&ada), Instant::now()));
        eventually("ada's request to wait", || (server.app.long_polls.waiting("ada") == (1, 1)).then_some(()));
        // Her second request is answered as if its time had run out.
        let started = Instant::now();
        assert_eq!(ada.changes(seen, long, "tenants").unwrap(), seen);
        assert!(started.elapsed() < Duration::from_secs(10), "it did not wait: {:?}", started.elapsed());
        assert_eq!(server.app.long_polls.waiting("ada"), (1, 1));
        // Asking without waiting needs no place.
        assert_eq!(ada.changes(seen, Duration::ZERO, "").unwrap(), seen);

        // Someone else has a place of their own, until all are taken.
        let second = scope.spawn(|| (waiting(&lena), Instant::now()));
        eventually("lena's request to wait", || (server.app.long_polls.waiting("lena") == (2, 1)).then_some(()));
        let started = Instant::now();
        assert_eq!(omar.changes(seen, long, "tenants").unwrap(), seen);
        assert!(started.elapsed() < Duration::from_secs(10), "it did not wait: {:?}", started.elapsed());

        // Those that wait are woken by what they wait for.
        let changed = Instant::now();
        admin.post("/api/v1/tenants", &obj! { "name" => "New lab", "limitations" => Json::Arr(vec![]) }).unwrap();
        for waiter in [first, second] {
            let (sequence, woken) = waiter.join().unwrap();
            assert!(sequence > seen);
            assert!(woken.duration_since(changed) < Duration::from_secs(10));
        }
    });
    // And the places are free again.
    eventually("the places to be given back", || (server.app.long_polls.waiting("ada") == (0, 0)).then_some(()));
    assert_eq!((Config::default().max_long_polls_per_user, Config::default().max_long_polls), (6, 256));
}

/// Lint works on a copy of what it looks up, made with the store locked
/// for no longer than the copying. It must still know all of it.
#[test]
fn a_model_is_checked_against_what_is_registered_without_holding_the_store() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &["research"]);
    let capability = |method: &str| {
        obj! {
            "quantity" => "spectrum", "method" => method,
            "json_schema_specifications" => obj! { "type" => "object", "properties" => obj! { "sample" => obj! { "type" => "string" } }, "required" => vec!["sample"] },
            "json_schema_result_output" => obj! { "type" => "object" },
        }
    };
    admin.post("/api/v1/capabilities", &capability("raman")).unwrap();
    admin.post("/api/v1/capabilities", &capability("infrared")).unwrap();
    admin
        .post(
            "/api/v1/tenants",
            &obj! { "name" => "Raman lab", "limitations" => vec![obj! { "quantity" => "spectrum", "method" => "raman", "limitations" => Json::Arr(vec![]) }] },
        )
        .unwrap();
    let form = obj! { "schema" => obj! { "components" => vec![obj! { "type" => "number", "key" => "peak" }] } };
    ada.put("/api/v1/forms/review", &form).unwrap();
    let label =
        bpmn("label", "", &format!(r#"<bpmn:startEvent id="s"/><bpmn:endEvent id="e"/>{}"#, flow("f", "s", "e", "")));
    admin.post("/api/v1/definitions", &obj! { "xml" => label }).unwrap();

    let request = |id: &str, method: &str| {
        format!(
            r#"<bpmn:serviceTask id="{id}"><bpmn:extensionElements>
                 <zeebe:taskDefinition type="finales.request"/>
                 <zeebe:taskHeaders><zeebe:header key="quantity" value="spectrum"/><zeebe:header key="methods" value="{method}"/></zeebe:taskHeaders>
               </bpmn:extensionElements></bpmn:serviceTask>"#
        )
    };
    let task = |id: &str, form: &str| {
        format!(
            r#"<bpmn:userTask id="{id}"><bpmn:extensionElements><zeebe:formDefinition formId="{form}"/></bpmn:extensionElements></bpmn:userTask>"#
        )
    };
    let call = |id: &str, process: &str| {
        format!(
            r#"<bpmn:callActivity id="{id}"><bpmn:extensionElements><zeebe:calledElement processId="{process}"/></bpmn:extensionElements></bpmn:callActivity>"#
        )
    };
    let steps = [
        request("known", "raman"),
        request("unoffered", "infrared"),
        request("unknown", "xrd"),
        task("review", "review"),
        task("lost", "no-such-form"),
        call("deployed", "label"),
        call("missing", "no-such-process"),
    ];
    let ids = ["start", "known", "unoffered", "unknown", "review", "lost", "deployed", "missing", "end"];
    let flows: String = ids.windows(2).map(|pair| flow(&format!("to-{}", pair[1]), pair[0], pair[1], "")).collect();
    let body = format!(r#"<bpmn:startEvent id="start"/>{}<bpmn:endEvent id="end"/>{flows}"#, steps.concat());
    let linted = ada.post("/api/v1/models/lint", &obj! { "xml" => bpmn("campaign", "", &body) }).unwrap();
    let problems: Vec<(&str, &str)> = linted["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p.str_at("element").unwrap_or_default(), p.str_at("message").unwrap_or_default()))
        .collect();
    let said = |element: &str, part: &str| problems.iter().any(|(e, message)| *e == element && message.contains(part));
    assert!(said("known", "required parameter \"sample\""), "{problems:?}");
    assert!(!said("known", "no active tenant") && !said("known", "not registered"), "{problems:?}");
    assert!(said("unoffered", "no active tenant offers spectrum/infrared"), "{problems:?}");
    assert!(said("unknown", "the capability spectrum/xrd is not registered"), "{problems:?}");
    assert!(said("lost", "the form \"no-such-form\" does not exist"), "{problems:?}");
    assert!(said("missing", "the called process \"no-such-process\" is not deployed yet"), "{problems:?}");
    assert!(!problems.iter().any(|(element, _)| *element == "review" || *element == "deployed"), "{problems:?}");
    assert_eq!(linted.str_at("process_id"), Some("campaign"));
}
