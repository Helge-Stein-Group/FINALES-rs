//! Shared test support: a server on an ephemeral port and BPMN shorthand.
#![allow(dead_code)]

use finales_core::Json;
use finales_server::http::{self, Limits};
use finales_server::{App, Config};
use finales_tenant::{Client, ClientError};
use std::net::TcpListener;
use std::sync::Arc;

/// The password of every account made by [`TestServer::user`]. (It must
/// not contain the username, so it cannot be derived from it.)
pub const PASSWORD: &str = "fixture-Pass-2468";

pub struct TestServer {
    pub app: Arc<App>,
    pub url: String,
}

/// A configuration for tests: in memory, with cheap password hashing.
pub fn config() -> Config {
    Config { password_iterations: 2_000, fsync: false, ..Config::default() }
}

impl TestServer {
    pub fn start(config: Config) -> TestServer {
        let app = App::open(config).expect("the app opens");
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let url = format!("http://{}", listener.local_addr().expect("an address"));
        let handler = app.clone();
        std::thread::spawn(move || http::serve(listener, handler, Limits::default()));
        TestServer { app, url }
    }

    pub fn new() -> TestServer {
        TestServer::start(config())
    }

    /// Creates the account `name` in `groups`, with the password
    /// [`PASSWORD`], and returns a client signed in as it.
    pub fn user(&self, name: &str, groups: &[&str]) -> Client {
        self.app.create_user(name, PASSWORD, groups.iter().map(|g| g.to_string()).collect()).expect("the user is new");
        Client::new(&self.url, name, PASSWORD).expect("a valid address")
    }

    /// Registers every capability published in FINALES2_schemas.
    pub fn with_published_capabilities(self) -> TestServer {
        self.app
            .transact(|db| {
                for capability in finales_schemas::capabilities() {
                    finales_server::broker::add_capability(db, &capability.to_json(), finales_core::Timestamp::now())?;
                }
                Ok(())
            })
            .expect("the capabilities are new");
        self
    }
}

pub fn fixture(name: &str) -> Json {
    let path = format!("{}/tests/upstream/{name}", env!("CARGO_MANIFEST_DIR"));
    Json::parse(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))).expect("the fixture is JSON")
}

/// The HTTP status of a failed call; panics if the call succeeded.
pub fn status_of<T: std::fmt::Debug>(outcome: Result<T, ClientError>) -> u16 {
    match outcome {
        Err(ClientError::Http { status, .. }) => status,
        other => panic!("expected an HTTP error, got {other:?}"),
    }
}

pub fn detail_of<T: std::fmt::Debug>(outcome: Result<T, ClientError>) -> String {
    match outcome {
        Err(ClientError::Http { detail, .. }) => detail,
        other => panic!("expected an HTTP error, got {other:?}"),
    }
}

/// Wraps process content in a BPMN definitions element. `prolog` holds
/// root-level declarations such as messages.
pub fn bpmn(process_id: &str, prolog: &str, body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL"
                  xmlns:zeebe="http://camunda.org/schema/zeebe/1.0"
                  xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" id="Definitions_1">
  {prolog}
  <bpmn:process id="{process_id}" name="{process_id} (test)" isExecutable="true">
    {body}
  </bpmn:process>
</bpmn:definitions>"#
    )
}

/// `<bpmn:sequenceFlow>` shorthand; an empty condition means none.
pub fn flow(id: &str, from: &str, to: &str, condition: &str) -> String {
    if condition.is_empty() {
        format!(r#"<bpmn:sequenceFlow id="{id}" sourceRef="{from}" targetRef="{to}"/>"#)
    } else {
        let escaped = condition.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        format!(
            r#"<bpmn:sequenceFlow id="{id}" sourceRef="{from}" targetRef="{to}"><bpmn:conditionExpression xsi:type="bpmn:tFormalExpression">{escaped}</bpmn:conditionExpression></bpmn:sequenceFlow>"#
        )
    }
}

/// Polls `check` for up to five seconds.
pub fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    for _ in 0..250 {
        if let Some(value) = check() {
            return value;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}
