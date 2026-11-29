//! A fuzzer for finales-rs, standard library only.
//!
//! ```text
//! finales-fuzz run   [--seconds 60] [--seed 1] [--target <name>]... [--out fuzz-findings]
//! finales-fuzz api   --server <path to finales> [--seconds 60] [--seed 1] [--out fuzz-findings]
//! finales-fuzz show  <target> <seed> <case>
//! ```
//!
//! `run` feeds random and mutated inputs to the parsers and interpreters
//! (JSON, XML, BPMN, regular expressions, FEEL, JSON Schema, forms, the
//! small codecs) and raw bytes to the HTTP server. `api` starts a demo
//! server and calls its routes as ordinary users with random paths and
//! bodies.
//!
//! What counts as a finding:
//!
//! * a panic anywhere, also one the server catches;
//! * the process dying (a stack overflow cannot be caught), or hanging;
//! * one input taking longer than the time allowed for it;
//! * a check that must always hold failing (a document that changes when
//!   it is written and read again, a server that stops answering);
//! * for `api`: an answer with status 500, or the server going away.
//!
//! Every target runs in a process of its own, so that a crash ends the
//! target and not the run. An input is determined by target, seed and
//! case number; `show` prints it again.

mod gen;

use finales_core::{feel, regex::Regex, schema, xml, Json, Map};
use gen::Rng;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TARGETS: [&str; 9] = ["json", "xml", "bpmn", "regex", "feel", "schema", "forms", "codecs", "http"];
/// How long one input may take before it is reported.
const SLOW: Duration = Duration::from_secs(2);
static PANICS: AtomicUsize = AtomicUsize::new(0);
/// Set by `show`: print an input before it is run, as the run may not
/// come back.
static SHOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn announce(input: &str) {
    if SHOW.load(Ordering::Relaxed) {
        println!("{input}\n");
        let _ = std::io::stdout().flush();
    }
}

const JSON_SEEDS: [&str; 5] = [
    r#"{"quantity":"density","methods":["a"],"parameters":{"a":{"temperature":298.15,"list":[1,2,{"x":null}]}},"ok":true}"#,
    r#"[1,-2.5e3,"text \"quoted\" é 😀",[],{}]"#,
    r#"{"a":{"a":{"a":{"a":{"a":[[[[["deep"]]]]]}}}}}"#,
    "  \t\n 0 ",
    r#""\u0000\\\/\b\f\n\r\t""#,
];

const XML_SEEDS: [&str; 3] = [
    r#"<?xml version="1.0" encoding="UTF-8"?><a xmlns="urn:a" xmlns:b="urn:b" x="1" b:y="&lt;2&#x41;"><b:c>text<!-- note --><![CDATA[<raw>]]></b:c><d/></a>"#,
    r#"<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL" xmlns:zeebe="http://camunda.org/schema/zeebe/1.0" id="D"><bpmn:process id="p" name="P" isExecutable="true"><bpmn:startEvent id="s"><bpmn:outgoing>f1</bpmn:outgoing></bpmn:startEvent><bpmn:exclusiveGateway id="g" default="f3"/><bpmn:scriptTask id="t" name="T"><bpmn:extensionElements><zeebe:script expression="= x + 1" resultVariable="x"/><zeebe:ioMapping><zeebe:input source="= a" target="b"/></zeebe:ioMapping></bpmn:extensionElements></bpmn:scriptTask><bpmn:endEvent id="e"/><bpmn:sequenceFlow id="f1" sourceRef="s" targetRef="g"/><bpmn:sequenceFlow id="f2" sourceRef="g" targetRef="t"><bpmn:conditionExpression>= x &gt; 1</bpmn:conditionExpression></bpmn:sequenceFlow><bpmn:sequenceFlow id="f3" sourceRef="g" targetRef="e"/><bpmn:sequenceFlow id="f4" sourceRef="t" targetRef="e"/></bpmn:process></bpmn:definitions>"#,
    "<a><b><c><d><e>x</e></d></c></b></a>",
];

const FEEL_SEEDS: [&str; 6] = [
    "if x > 10 then \"large\" else \"small\"",
    "for i in 1..10 return i * i",
    "sum(items[item > 2]) + count(items)",
    "{a: 1, b: a + 1}.b",
    "string join(for s in [\"a\", \"b\"] return upper case(s), \"-\")",
    "some i in items satisfies i = 3 and not(matches(s, \"^a+$\"))",
];

const HTTP_SEEDS: [&str; 6] = [
    "GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n",
    "POST /echo HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer t\r\nContent-Length: 5\r\n\r\nhello",
    "POST /echo HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer t\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
    "GET /a/b%20c?x=1&y=%41 HTTP/1.1\r\nHost: x\r\nConnection: keep-alive\r\n\r\nGET /second HTTP/1.1\r\nHost: x\r\n\r\n",
    "HEAD /file HTTP/1.0\r\nRange: bytes=0-10\r\n\r\n",
    "POST /echo HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\nContent-Length: 3\r\n\r\nabc",
];

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn scope_values(rng: &mut Rng) -> Map {
    let mut values = Map::new();
    values.insert("x", Json::Int(rng.below(100) as i64));
    values.insert("y", Json::Float(2.5));
    values.insert("s", Json::Str(gen::text(rng)));
    values.insert("items", Json::Arr((0..rng.below(6)).map(|n| Json::Int(n as i64)).collect()));
    values.insert("order", gen::json(rng, 2));
    values.insert("big", Json::Str("a".repeat(200_000)));
    values
}

/// The input of one case as text (for reports), and the run of it. `Err`
/// is a check that failed.
fn case(target: &str, rng: &mut Rng, server: Option<&HttpTarget>) -> (String, Result<(), String>) {
    match target {
        "json" => {
            let bytes = if rng.chance(3) {
                {
                    let seed = (gen::json(rng, 5).to_compact().as_bytes()).to_vec();
                    gen::mutate(rng, &seed)
                }
            } else {
                {
                    let seed = (JSON_SEEDS[rng.below(JSON_SEEDS.len())].as_bytes()).to_vec();
                    gen::mutate(rng, &seed)
                }
            };
            let outcome = (|| {
                let Ok(value) = Json::parse_bytes(&bytes) else { return Ok(()) };
                let written = value.to_compact();
                let again = Json::parse(&written).map_err(|e| format!("what was written does not parse: {e:?}"))?;
                if again.to_compact() != written {
                    return Err("the document changes when written and read a second time".to_string());
                }
                let _ = value.to_pretty();
                Ok(())
            })();
            (lossy(&bytes), outcome)
        }
        "xml" | "bpmn" => {
            let text = lossy(&{
                let seed = (XML_SEEDS[rng.below(XML_SEEDS.len())].as_bytes()).to_vec();
                gen::mutate(rng, &seed)
            });
            if target == "xml" {
                if let Ok(root) = xml::parse(&text) {
                    let _ = root.text();
                    let _ = xml::escape(&text);
                }
            } else {
                let _ = finales_bpmn::model::ProcessModel::parse(&text);
            }
            (text, Ok(()))
        }
        "regex" => {
            let pattern = if rng.chance(4) {
                lossy(&{
                    let seed = (gen::regex(rng, 3).as_bytes()).to_vec();
                    gen::mutate(rng, &seed)
                })
            } else {
                gen::regex(rng, 3)
            };
            let text = gen::text(rng);
            announce(&format!("pattern: {pattern}\ntext: {} bytes", text.len()));
            let outcome = (|| {
                let Ok(compiled) = Regex::new(&pattern) else { return Ok(()) };
                let matched = compiled.is_match(&text);
                let replaced = compiled.replace_all(&text, "<$0>");
                let _ = compiled.split(&text);
                if let (Ok(false), Ok(replaced)) = (&matched, &replaced) {
                    if *replaced != text {
                        return Err("nothing matches, yet replacing changes the text".to_string());
                    }
                }
                Ok(())
            })();
            (
                format!(
                    "pattern: {pattern}\ntext ({} bytes): {}",
                    text.len(),
                    text.chars().take(200).collect::<String>()
                ),
                outcome,
            )
        }
        "feel" => {
            let source = match rng.below(3) {
                0 => lossy(&{
                    let seed = (FEEL_SEEDS[rng.below(FEEL_SEEDS.len())].as_bytes()).to_vec();
                    gen::mutate(rng, &seed)
                }),
                1 => lossy(&{
                    let seed = (gen::feel(rng, 4).as_bytes()).to_vec();
                    gen::mutate(rng, &seed)
                }),
                _ => gen::feel(rng, 5),
            };
            announce(&source);
            let values = scope_values(rng);
            let scope = feel::Scope::new().layer(&values);
            let outcome = match feel::evaluate(&source, &scope) {
                Ok(value) if value.to_compact().len() > 64 * 1024 * 1024 => {
                    Err("the result is larger than 64 MiB".to_string())
                }
                _ => Ok(()),
            };
            let _ = feel::check_attribute(&format!("= {source}"));
            (source, outcome)
        }
        "schema" => {
            let (schema, instance) = (gen::schema(rng, 4), gen::json(rng, 4));
            announce(&format!("schema: {}\ninstance: {}", schema.to_compact(), instance.to_compact()));
            let _ = schema::check_schema(&schema);
            let _ = schema::validate(&schema, &instance);
            let _ = schema::dereference(&schema);
            (format!("schema: {}\ninstance: {}", schema.to_compact(), instance.to_compact()), Ok(()))
        }
        "forms" => {
            let form = gen::form(rng);
            let data = match gen::json(rng, 4) {
                Json::Obj(map) => map,
                _ => Map::new(),
            };
            let context = scope_values(rng);
            announce(&format!("form: {}\ndata: {}", form.to_compact(), Json::Obj(data.clone()).to_compact()));
            let _ = finales_server::forms::check_form(&form);
            let _ = finales_server::forms::evaluate(&form, &data, &context);
            let _ = finales_server::forms::validate_submission(&form, &data, &context);
            let (made, _) = finales_server::formgen::components(&gen::schema(rng, 4), &gen::json(rng, 3));
            let _ = made.len();
            (format!("form: {}\ndata: {}", form.to_compact(), Json::Obj(data).to_compact()), Ok(()))
        }
        "codecs" => {
            let text = lossy(&{
                let seed =
                    (b"2026-11-29T10:15:30.5+01:00 PT1H30M eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhIn0.c2ln %41%zz+").to_vec();
                gen::mutate(rng, &seed)
            });
            use finales_core::{crypto, time};
            let _ = time::Timestamp::parse(&text);
            let _ = time::Duration::parse(&text);
            let _ = crypto::jwt_verify(&text, b"secret");
            let _ = crypto::base64url_decode(&text);
            let _ = crypto::base64_decode(&text);
            let _ = crypto::normalize_uuid(&text);
            let _ = crypto::verify_password("password", &text);
            let _ = finales_server::http::percent_decode(&text, true);
            let _ = finales_server::http::parse_pairs(&text);
            (text, Ok(()))
        }
        "http" => {
            let bytes = {
                let seed = (HTTP_SEEDS[rng.below(HTTP_SEEDS.len())].as_bytes()).to_vec();
                gen::mutate(rng, &seed)
            };
            let server = server.expect("the http target has a server");
            server.send(&bytes);
            (lossy(&bytes), Ok(()))
        }
        other => (String::new(), Err(format!("there is no target {other}"))),
    }
}

/// A server on a port of this computer that answers every request, for
/// feeding the HTTP reader raw bytes.
struct HttpTarget {
    address: std::net::SocketAddr,
}

struct Echo;

impl finales_server::http::Handler for Echo {
    fn handle(&self, request: finales_server::http::Request) -> finales_server::http::Response {
        finales_server::http::Response::text(
            200,
            &format!("{} {} {}", request.method, request.path, request.body.len()),
        )
    }
}

impl HttpTarget {
    fn start() -> HttpTarget {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let address = listener.local_addr().expect("an address");
        let limits = finales_server::http::Limits {
            // Few places and short patience: a place that is not given
            // back, or a reader that waits for ever, shows at once.
            max_connections: 24,
            reserved_connections: 2,
            max_connections_per_peer: 1000,
            idle_timeout: Duration::from_millis(150),
            head_timeout: Duration::from_millis(300),
            body_timeout: Duration::from_millis(300),
            ..finales_server::http::Limits::default()
        };
        std::thread::spawn(move || finales_server::http::serve(listener, Arc::new(Echo), limits));
        HttpTarget { address }
    }

    fn send(&self, bytes: &[u8]) {
        let Ok(mut stream) = TcpStream::connect_timeout(&self.address, Duration::from_secs(2)) else { return };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(60)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
        let _ = stream.write_all(bytes);
        let mut sink = [0u8; 2048];
        let _ = stream.read(&mut sink);
    }

    /// A well-formed request must be answered, however many odd ones came
    /// before it.
    fn check(&self) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(mut stream) = TcpStream::connect_timeout(&self.address, Duration::from_secs(2)) {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.write_all(b"GET /check HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
                let mut answer = Vec::new();
                let _ = stream.read_to_end(&mut answer);
                if answer.starts_with(b"HTTP/1.1 200") {
                    return Ok(());
                }
            }
            if Instant::now() > deadline {
                return Err("the server no longer answers a well-formed request".to_string());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn save(out: &Path, target: &str, seed: u64, number: u64, what: &str, input: &str) {
    let _ = std::fs::create_dir_all(out);
    let shown: String = input.chars().take(20_000).collect();
    let text = format!("target: {target}\nseed: {seed}\ncase: {number}\nfinding: {what}\n\n{shown}\n");
    let _ = std::fs::write(out.join(format!("{target}-{seed}-{number}.txt")), text);
    println!("FINDING {target} seed {seed} case {number}: {what}");
}

/// One target in this process: cases until the time is up. The number of
/// the case under way is kept in a file, for the parent to read if this
/// process dies or hangs.
fn run_target(target: &str, seed: u64, seconds: u64, out: &Path, progress: &Path) -> u64 {
    std::panic::set_hook(Box::new(|info| {
        PANICS.fetch_add(1, Ordering::SeqCst);
        eprintln!("panic: {info}");
    }));
    let server = (target == "http").then(HttpTarget::start);
    let started = Instant::now();
    let mut findings = 0;
    let mut number = 0u64;
    while started.elapsed() < Duration::from_secs(seconds) {
        let _ = std::fs::write(progress, number.to_string());
        let mut rng = Rng::new(seed ^ number.wrapping_mul(0x0010_0000_01B3));
        let panics_before = PANICS.load(Ordering::SeqCst);
        let began = Instant::now();
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| case(target, &mut rng, server.as_ref())));
        let took = began.elapsed();
        let (input, mut problem) = match ran {
            Ok((input, Ok(()))) => (input, None),
            Ok((input, Err(why))) => (input, Some(why)),
            Err(_) => (String::from("(the input is printed by: finales-fuzz show)"), Some("panic".to_string())),
        };
        if problem.is_none() && PANICS.load(Ordering::SeqCst) > panics_before {
            // Caught further down, in a server thread for instance.
            problem = Some("a panic that was caught".to_string());
        }
        if problem.is_none() && took > SLOW {
            problem = Some(format!("took {:.1} s", took.as_secs_f64()));
        }
        if problem.is_none() && number % 200 == 199 {
            if let Some(server) = &server {
                // Let the server's threads finish what the last cases sent.
                std::thread::sleep(Duration::from_millis(400));
                if PANICS.load(Ordering::SeqCst) > panics_before {
                    problem = Some("a panic in the server (one of the last 200 cases)".to_string());
                } else {
                    problem = server.check().err();
                }
            }
        }
        if let Some(what) = problem {
            findings += 1;
            save(out, target, seed, number, &what, &input);
            if findings >= 20 {
                println!("{target}: stopping after 20 findings");
                break;
            }
        }
        number += 1;
    }
    println!("{target}: {number} cases in {:.0} s, {findings} findings", started.elapsed().as_secs_f64());
    findings
}

/// Runs each target in a process of its own and watches over it.
fn run(targets: &[String], seed: u64, seconds: u64, out: &Path) -> u64 {
    let me = std::env::current_exe().expect("the path of this program");
    let mut findings = 0;
    for target in targets {
        let progress = std::env::temp_dir().join(format!("finales-fuzz-{}-{target}", std::process::id()));
        let _ = std::fs::write(&progress, "0");
        let mut child = std::process::Command::new(&me)
            .args(["one", target, &seed.to_string(), &seconds.to_string()])
            .arg(out)
            .arg(&progress)
            .spawn()
            .expect("the target starts");
        let mut last = (String::new(), Instant::now());
        let status = loop {
            if let Ok(Some(status)) = child.try_wait() {
                break Some(status);
            }
            let at = std::fs::read_to_string(&progress).unwrap_or_default();
            if at != last.0 {
                last = (at, Instant::now());
            } else if last.1.elapsed() > Duration::from_secs(30) {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        let number: u64 = std::fs::read_to_string(&progress).ok().and_then(|n| n.trim().parse().ok()).unwrap_or(0);
        let _ = std::fs::remove_file(&progress);
        match status {
            Some(status) if status.success() => {}
            Some(status) if status.code().is_some_and(|code| code < 100) => {
                findings += status.code().unwrap_or(0) as u64
            }
            Some(status) => {
                findings += 1;
                save(
                    out,
                    target,
                    seed,
                    number,
                    &format!("the process died ({status}); a stack overflow ends like this"),
                    "(finales-fuzz show prints the input)",
                );
            }
            None => {
                findings += 1;
                save(out, target, seed, number, "no progress for 30 s: a hang", "(finales-fuzz show prints the input)");
            }
        }
    }
    findings
}

// ------------------------------------------------------------------ the API

fn exchange(
    address: &str,
    method: &str,
    path: &str,
    token: &str,
    body: &[u8],
    content_type: &str,
) -> Option<(u16, Vec<u8>)> {
    let mut stream = TcpStream::connect(address).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut head =
        format!("{method} {path} HTTP/1.1\r\nhost: fuzz\r\nconnection: close\r\ncontent-length: {}\r\n", body.len());
    if !token.is_empty() {
        head.push_str(&format!("authorization: Bearer {token}\r\n"));
    }
    if !body.is_empty() {
        head.push_str(&format!("content-type: {content_type}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(body).ok()?;
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let status = std::str::from_utf8(raw.get(9..12)?).ok()?.parse().ok()?;
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").map_or(raw.len(), |i| i + 4);
    Some((status, raw[split..].to_vec()))
}

/// Path segments that are safe to send: what a client library would do.
fn segment(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

const ROUTES: [(&str, &str); 62] = [
    ("GET", "/requests/{request}"),
    ("GET", "/results/{result}"),
    ("GET", "/results_requested/{request}"),
    ("GET", "/all_requests/"),
    ("GET", "/pending_requests/?tenant_uuid={tenant}"),
    ("GET", "/capabilities/"),
    ("GET", "/limitations/"),
    ("GET", "/tenants/"),
    ("POST", "/requests/"),
    ("POST", "/results/"),
    ("POST", "/results/post_unsolicited_result/"),
    ("POST", "/requests/{request}/update_status/?request_id={request}&new_status={status}&status_change_message=x"),
    ("POST", "/results/{result}/update_status/?result_id={result}&new_status={status}&status_change_message=x"),
    ("GET", "/api/v1/overview"),
    ("GET", "/api/v1/requests"),
    ("GET", "/api/v1/requests/{request}"),
    ("GET", "/api/v1/requests/{request}/offers"),
    ("POST", "/api/v1/requests/{request}/offers"),
    ("POST", "/api/v1/requests/{request}/award"),
    ("PUT", "/api/v1/requests/{request}/schedule"),
    ("DELETE", "/api/v1/offers/{any}"),
    ("GET", "/api/v1/market?tenant_uuid={tenant}"),
    ("GET", "/api/v1/capabilities/{quantity}/{method}"),
    ("GET", "/api/v1/tenants"),
    ("GET", "/api/v1/tenants/{tenant}/sheet"),
    ("GET", "/api/v1/tenants/{tenant}/forms"),
    ("POST", "/api/v1/forms/generate"),
    ("GET", "/api/v1/forms"),
    ("GET", "/api/v1/forms/{form}"),
    ("PUT", "/api/v1/forms/{form}"),
    ("DELETE", "/api/v1/forms/{form}"),
    ("POST", "/api/v1/forms/evaluate"),
    ("GET", "/api/v1/models"),
    ("POST", "/api/v1/models"),
    ("PUT", "/api/v1/models/{any}"),
    ("POST", "/api/v1/models/lint"),
    ("POST", "/api/v1/models/{any}/deploy"),
    ("POST", "/api/v1/definitions"),
    ("GET", "/api/v1/processes"),
    ("GET", "/api/v1/instances"),
    ("POST", "/api/v1/instances"),
    ("GET", "/api/v1/instances/{instance}"),
    ("PATCH", "/api/v1/instances/{instance}/variables"),
    ("POST", "/api/v1/instances/{instance}/cancel"),
    ("GET", "/api/v1/instances/{instance}/record"),
    ("POST", "/api/v1/instances/{instance}/replay"),
    ("GET", "/api/v1/incidents"),
    ("POST", "/api/v1/incidents/{any}/retry"),
    ("GET", "/api/v1/tasks"),
    ("GET", "/api/v1/tasks/{task}"),
    ("POST", "/api/v1/tasks/{task}/claim"),
    ("POST", "/api/v1/tasks/{task}/complete"),
    ("POST", "/api/v1/messages"),
    ("POST", "/api/v1/feel/evaluate"),
    ("GET", "/api/v1/work"),
    ("GET", "/api/v1/work/{request}"),
    ("POST", "/api/v1/work/{request}/answer"),
    ("POST", "/api/v1/notes"),
    ("GET", "/api/v1/journal?target_kind={kind}&target_id={any}"),
    ("POST", "/api/v1/attachments?target_kind={kind}&target_id={any}&filename={any}"),
    ("POST", "/api/v1/uploads"),
    ("GET", "/api/v1/export/nomad?request={request}&instance={instance}"),
];

struct Pools {
    by_name: Vec<(&'static str, Vec<String>)>,
}

impl Pools {
    fn of(&self, name: &str) -> &[String] {
        self.by_name.iter().find(|(known, _)| *known == name).map_or(&[], |(_, values)| values.as_slice())
    }

    fn pick(&self, rng: &mut Rng, name: &str) -> String {
        let values = self.of(name);
        if values.is_empty() || rng.chance(10) {
            return (rng.pick(&["00000000-0000-0000-0000-000000000000", "x", "..", "a b", "%", "0", "ä", "__proto__"]))
                .to_string();
        }
        values[rng.below(values.len())].clone()
    }
}

/// A body that looks like what the routes take, with random content.
fn body(rng: &mut Rng, pools: &Pools) -> Json {
    let mut map = Map::new();
    let keys = [
        "quantity",
        "method",
        "methods",
        "parameters",
        "tenant_uuid",
        "request_uuid",
        "data",
        "variables",
        "form",
        "form_id",
        "schema",
        "expression",
        "context",
        "xml",
        "name",
        "text",
        "target_kind",
        "target_id",
        "process_id",
        "task",
        "price",
        "offer",
        "priority",
        "qos",
        "budget",
        "allocation",
        "needed_by",
        "limitations",
        "tenant",
        "purpose",
        "size",
        "filename",
        "sha256",
        "correlation_key",
        "id",
        "booked_from",
        "expected_at",
        "resource",
        "reference",
        "prioritisation",
    ];
    for _ in 0..rng.below(7) {
        let key = keys[rng.below(keys.len())];
        let value = match key {
            "quantity" => Json::from(pools.pick(rng, "quantity")),
            "method" | "methods" if rng.chance(2) => Json::Arr(vec![Json::from(pools.pick(rng, "method"))]),
            "method" => Json::from(pools.pick(rng, "method")),
            "tenant_uuid" => Json::from(pools.pick(rng, "tenant")),
            "request_uuid" | "target_id" => Json::from(pools.pick(rng, "request")),
            "form_id" => Json::from(pools.pick(rng, "form")),
            "task" => Json::from(pools.pick(rng, "task")),
            "process_id" => Json::from(pools.pick(rng, "process")),
            "form" | "schema" if rng.chance(2) => gen::form(rng),
            "schema" => gen::schema(rng, 4),
            "expression" => Json::from(gen::feel(rng, 4)),
            "xml" => Json::from(lossy(&{
                let seed = (XML_SEEDS[1].as_bytes()).to_vec();
                gen::mutate(rng, &seed)
            })),
            "target_kind" => Json::from(rng.pick(&["request", "task", "instance", "form", "note", "none", "x"])),
            "qos" => Json::from(rng.pick(&["critical_latency", "large_files", "standard", "x"])),
            "priority" => Json::from(rng.pick(&["urgent", "low", "x"])),
            "size" => Json::Int(*rng.pick(&[&0i64, &10, &-1, &i64::MAX])),
            "parameters" | "data" | "variables" | "context" => {
                let mut inner = Map::new();
                inner.insert(pools.pick(rng, "method"), gen::json(rng, 3));
                if rng.chance(2) {
                    Json::Obj(inner)
                } else {
                    gen::json(rng, 4)
                }
            }
            _ => gen::json(rng, 3),
        };
        map.insert(key, value);
    }
    Json::Obj(map)
}

fn ids(address: &str, token: &str, path: &str, key: &str) -> Vec<String> {
    let Some((200, body)) = exchange(address, "GET", path, token, b"", "") else { return Vec::new() };
    // A list, or a page of one: {"total": n, "items": [...]}.
    let rows = match Json::parse_bytes(&body) {
        Ok(Json::Arr(rows)) => rows,
        Ok(page) => page.get("items").and_then(Json::as_array).cloned().unwrap_or_default(),
        Err(_) => return Vec::new(),
    };
    rows.iter().filter_map(|row| row.str_at(key).map(str::to_string)).collect()
}

fn api(server: &Path, seed: u64, seconds: u64, out: &Path) -> u64 {
    let port = TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).expect("a free port").port();
    let password = "fuzz-Password-2468";
    let log = std::fs::File::create(std::env::temp_dir().join(format!("finales-fuzz-server-{port}.log")))
        .expect("a log file");
    let mut child = std::process::Command::new(server)
        .args(["demo", "--port", &port.to_string(), "--password", password, "--delay-ms", "50"])
        .stdout(log.try_clone().expect("the log"))
        .stderr(log)
        .spawn()
        .expect("the server starts");
    let address = format!("127.0.0.1:{port}");
    let sign_in = |user: &str| -> Option<String> {
        let form = format!("username={user}&password={password}");
        let (status, body) = exchange(
            &address,
            "POST",
            "/user_management/authenticate",
            "",
            form.as_bytes(),
            "application/x-www-form-urlencoded",
        )?;
        (status == 200).then(|| Json::parse_bytes(&body).ok()?.str_at("access_token").map(str::to_string)).flatten()
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while sign_in("ada").is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(300));
    }
    // The demo sets itself up after it starts to answer: wait until its
    // work in progress is there.
    let seeded = Instant::now() + Duration::from_secs(60);
    while Instant::now() < seeded {
        let known = sign_in("ada").map(|token| ids(&address, &token, "/all_requests/", "uuid").len()).unwrap_or(0);
        if known >= 8 {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    std::thread::sleep(Duration::from_secs(3));
    let users = ["ada", "lena", "omar"];
    let tokens: Vec<String> = users.iter().filter_map(|user| sign_in(user)).collect();
    if tokens.len() != users.len() {
        let _ = child.kill();
        let _ = child.wait();
        println!("api: the demo server did not come up");
        return 1;
    }
    let admin = sign_in("admin").unwrap_or_default();
    // What each of them can see, together: the people have tasks that the
    // administrator does not.
    let everyone: Vec<String> = tokens.iter().cloned().chain([admin.clone()]).collect();
    let all = |path: &str, key: &str| -> Vec<String> {
        let mut found: Vec<String> = everyone.iter().flat_map(|token| ids(&address, token, path, key)).collect();
        found.sort();
        found.dedup();
        found
    };
    let harvest = |token: &str| Pools {
        by_name: vec![
            ("request", ids(&address, token, "/all_requests/", "uuid")),
            ("result", ids(&address, token, "/results_requested/", "uuid")),
            ("tenant", ids(&address, token, "/api/v1/tenants", "uuid")),
            ("form", ids(&address, token, "/api/v1/forms", "id")),
            ("instance", all("/api/v1/instances", "key")),
            ("task", all("/api/v1/tasks", "key")),
            ("process", ids(&address, token, "/api/v1/processes", "process_id")),
            ("quantity", ids(&address, token, "/api/v1/capabilities", "quantity")),
            ("method", ids(&address, token, "/api/v1/capabilities", "method")),
            (
                "status",
                ["pending", "reserved", "retracted", "resolved", "deleted", "amended", "x"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            ),
            ("kind", ["request", "task", "instance", "form", "note", "none"].iter().map(|s| s.to_string()).collect()),
            ("any", vec!["x".to_string(), "00000000-0000-0000-0000-000000000000".to_string()]),
        ],
    };
    let mut pools = harvest(&admin);
    println!(
        "api: fuzzing {} routes as {} users; {} requests, {} instances, {} tasks known",
        ROUTES.len(),
        users.len(),
        pools.of("request").len(),
        pools.of("instance").len(),
        pools.of("task").len()
    );

    let started = Instant::now();
    let (mut number, mut findings) = (0u64, 0u64);
    let mut statuses: std::collections::BTreeMap<u16, u64> = std::collections::BTreeMap::new();
    while started.elapsed() < Duration::from_secs(seconds) && findings < 20 {
        let mut rng = Rng::new(seed ^ number.wrapping_mul(0x0010_0000_01B3));
        let (method, template) = ROUTES[rng.below(ROUTES.len())];
        let mut path = template.to_string();
        while let (Some(open), Some(close)) = (path.find('{'), path.find('}')) {
            let value = pools.pick(&mut rng, &path[open + 1..close]);
            path.replace_range(open..=close, &segment(&value));
        }
        let (payload, content_type) = if method == "GET" || method == "DELETE" {
            (Vec::new(), "")
        } else if path.starts_with("/api/v1/attachments") {
            (
                {
                    let seed = (b"\x89HDF\r\n\x1a\nsome bytes").to_vec();
                    gen::mutate(&mut rng, &seed)
                },
                "application/octet-stream",
            )
        } else if path == "/api/v1/definitions" && rng.chance(2) {
            (
                {
                    let seed = (XML_SEEDS[1].as_bytes()).to_vec();
                    gen::mutate(&mut rng, &seed)
                },
                "application/xml",
            )
        } else if rng.chance(12) {
            (
                {
                    let seed = (body(&mut rng, &pools).to_compact().as_bytes()).to_vec();
                    gen::mutate(&mut rng, &seed)
                },
                "application/json",
            )
        } else {
            (body(&mut rng, &pools).to_compact().into_bytes(), "application/json")
        };
        let token = &tokens[rng.below(tokens.len())];
        let began = Instant::now();
        let answer = exchange(&address, method, &path, token, &payload, content_type);
        let took = began.elapsed();
        let shown = format!("{method} {path}\n\n{}", lossy(&payload));
        let problem = match &answer {
            None => match child.try_wait() {
                Ok(Some(status)) => Some(format!("the server is gone ({status})")),
                _ => Some("no answer".to_string()),
            },
            Some((status, body)) if *status >= 500 && *status != 503 && *status != 507 => {
                Some(format!("status {status}: {}", lossy(body).chars().take(300).collect::<String>()))
            }
            Some(_) if took > Duration::from_secs(5) => Some(format!("took {:.1} s", took.as_secs_f64())),
            Some(_) => None,
        };
        if let Some((status, _)) = &answer {
            *statuses.entry(*status).or_default() += 1;
        }
        if let Some(what) = problem {
            findings += 1;
            save(out, "api", seed, number, &what, &shown);
            if matches!(child.try_wait(), Ok(Some(_))) {
                break;
            }
        }
        if number % 500 == 499 {
            // Everybody must still be served, and there is new material.
            for (user, token) in users.iter().zip(&tokens) {
                let began = Instant::now();
                let me = exchange(&address, "GET", "/api/v1/me", token, b"", "");
                if !matches!(me, Some((200, _))) || began.elapsed() > Duration::from_secs(5) {
                    findings += 1;
                    save(
                        out,
                        "api",
                        seed,
                        number,
                        &format!("{user} is no longer served: {:?}", me.map(|(status, _)| status)),
                        &shown,
                    );
                }
            }
            pools = harvest(&admin);
        }
        number += 1;
    }
    let _ = child.kill();
    let _ = child.wait();
    let counts: Vec<String> = statuses.iter().map(|(status, count)| format!("{status}: {count}")).collect();
    println!(
        "api: {number} requests in {:.0} s, {findings} findings; at the end {} requests, {} instances, {} tasks, {} forms known; answers by status: {}",
        started.elapsed().as_secs_f64(),
        pools.of("request").len(),
        pools.of("instance").len(),
        pools.of("task").len(),
        pools.of("form").len(),
        counts.join(", ")
    );
    findings
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let number = |name: &str, default: u64| value(name).and_then(|v| v.parse().ok()).unwrap_or(default);
    let out = PathBuf::from(value("--out").unwrap_or_else(|| "fuzz-findings".to_string()));
    let findings = match args.first().map(String::as_str) {
        // A target in this process; the parent reads the exit status.
        Some("one") => {
            let (seed, seconds) = (args[2].parse().unwrap_or(1), args[3].parse().unwrap_or(10));
            run_target(&args[1], seed, seconds, Path::new(&args[4]), Path::new(&args[5])).min(99)
        }
        Some("run") => {
            let mut targets: Vec<String> =
                args.windows(2).filter(|w| w[0] == "--target").map(|w| w[1].clone()).collect();
            if targets.is_empty() {
                targets = TARGETS.iter().map(|t| t.to_string()).collect();
            }
            run(&targets, number("--seed", 1), number("--seconds", 60), &out)
        }
        Some("api") => match value("--server") {
            Some(server) => api(Path::new(&server), number("--seed", 1), number("--seconds", 60), &out),
            None => {
                eprintln!("finales-fuzz api --server <path to the finales binary>");
                2
            }
        },
        Some("show") if args.len() == 4 => {
            let (seed, case_number): (u64, u64) = (args[2].parse().unwrap_or(1), args[3].parse().unwrap_or(0));
            let mut rng = Rng::new(seed ^ case_number.wrapping_mul(0x0010_0000_01B3));
            let server = (args[1] == "http").then(HttpTarget::start);
            SHOW.store(true, Ordering::Relaxed);
            let (input, outcome) = case(&args[1], &mut rng, server.as_ref());
            println!("{input}\n\n{outcome:?}");
            0
        }
        _ => {
            eprintln!("finales-fuzz run [--seconds 60] [--seed 1] [--target <{}>]... [--out <dir>]", TARGETS.join("|"));
            eprintln!("finales-fuzz api --server <path to finales> [--seconds 60] [--seed 1] [--out <dir>]");
            eprintln!("finales-fuzz show <target> <seed> <case>");
            2
        }
    };
    std::process::exit(i32::try_from(findings.min(99)).unwrap_or(99));
}
