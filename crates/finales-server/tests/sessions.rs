//! Sign-in, sessions and passwords over real HTTP: withdrawing tokens,
//! throttling of failed sign-ins, and the password rules.

mod support;

use finales_core::{obj, FromJson, Json};
use finales_server::entities::User;
use finales_server::Config;
use std::io::{Read, Write};
use support::*;

/// One exchange without the client library (which would quietly sign in
/// again when a token is refused). `from` is sent as `X-Forwarded-For`.
fn call(server: &TestServer, method: &str, path: &str, token: Option<&str>, from: &str, body: &Json) -> (u16, Json) {
    let mut stream = std::net::TcpStream::connect(server.url.trim_start_matches("http://")).unwrap();
    let payload = if body.is_null() { String::new() } else { body.to_compact() };
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n",
        payload.len()
    );
    if let Some(token) = token {
        head.push_str(&format!("authorization: Bearer {token}\r\n"));
    }
    if !from.is_empty() {
        head.push_str(&format!("x-forwarded-for: {from}\r\n"));
    }
    write!(stream, "{head}\r\n{payload}").unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let status = answer.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("a status line");
    let text = answer.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    (status, Json::parse(text).unwrap_or(Json::Null))
}

fn get(server: &TestServer, path: &str, token: &str) -> u16 {
    call(server, "GET", path, Some(token), "", &Json::Null).0
}

/// The status of a sign-in from the address `from`, and the token if any.
fn sign_in_from(server: &TestServer, name: &str, password: &str, from: &str) -> (u16, String) {
    let body = obj! { "username" => name, "password" => password };
    let (status, answer) = call(server, "POST", "/user_management/authenticate", None, from, &body);
    (status, answer.str_at("access_token").unwrap_or_default().to_string())
}

fn token(server: &TestServer, name: &str, password: &str) -> String {
    let (status, token) = sign_in_from(server, name, password, "");
    assert_eq!(status, 200, "{name} signs in");
    token
}

fn behind_a_proxy() -> TestServer {
    TestServer::start(Config { trusted_proxy: true, ..config() })
}

#[test]
fn a_password_change_withdraws_the_tokens_issued_before() {
    let server = TestServer::new();
    server.user("ada", &[]);
    server.user("lena", &[]);
    let (old, other, lenas) =
        (token(&server, "ada", PASSWORD), token(&server, "ada", PASSWORD), token(&server, "lena", PASSWORD));
    assert_eq!(get(&server, "/api/v1/me", &old), 200);

    let change = obj! { "current" => PASSWORD, "new" => "a-new-password" };
    let (status, answer) = call(&server, "POST", "/api/v1/me/password", Some(&old), "", &change);
    assert_eq!((status, &answer["changed"]), (200, &Json::Bool(true)));
    // All of this happens within one second: neither the token that made
    // the change nor another one from before it survives ...
    assert_eq!(get(&server, "/api/v1/me", &old), 401);
    assert_eq!(get(&server, "/requests/", &other), 401);
    // ... while the one handed back with the change and a sign-in right
    // after it work.
    assert_eq!(get(&server, "/api/v1/me", answer.str_at("access_token").unwrap()), 200);
    assert_eq!(get(&server, "/api/v1/me", &token(&server, "ada", "a-new-password")), 200);
    assert_eq!(sign_in_from(&server, "ada", PASSWORD, "").0, 401, "the old password is gone");
    assert_eq!(get(&server, "/api/v1/me", &lenas), 200, "other accounts are not touched");
}

#[test]
fn a_reset_by_an_administrator_withdraws_the_tokens() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    server.user("ada", &[]);
    let old = token(&server, "ada", PASSWORD);
    admin.patch("/api/v1/users/ada", &obj! { "password" => "reset-by-the-admin" }).unwrap();
    assert_eq!(get(&server, "/api/v1/me", &old), 401);
    assert_eq!(get(&server, "/api/v1/me", &token(&server, "ada", "reset-by-the-admin")), 200);
    // Changing something else leaves sessions alone.
    let current = token(&server, "ada", "reset-by-the-admin");
    admin.patch("/api/v1/users/ada", &obj! { "usergroups" => vec!["lab"] }).unwrap();
    assert_eq!(get(&server, "/api/v1/me", &current), 200);
}

#[test]
fn signing_out_withdraws_every_token_of_the_user() {
    let server = TestServer::new();
    server.user("ada", &[]);
    server.user("lena", &[]);
    let (first, second, lenas) =
        (token(&server, "ada", PASSWORD), token(&server, "ada", PASSWORD), token(&server, "lena", PASSWORD));
    assert_eq!(call(&server, "POST", "/api/v1/me/logout", None, "", &Json::Null).0, 401);
    let (status, answer) = call(&server, "POST", "/api/v1/me/logout", Some(&first), "", &Json::Null);
    assert_eq!((status, answer), (200, obj! { "signed_out" => true }));
    assert_eq!(get(&server, "/api/v1/me", &first), 401);
    assert_eq!(get(&server, "/api/v1/me", &second), 401, "signed out everywhere");
    assert_eq!(call(&server, "POST", "/api/v1/me/logout", Some(&first), "", &Json::Null).0, 401);
    // Signing in again works at once, in the same second.
    let again = token(&server, "ada", PASSWORD);
    assert_eq!(get(&server, "/api/v1/me", &again), 200);
    assert_eq!(get(&server, "/api/v1/me", &lenas), 200);
    // The reference tenant's habit of signing in before every call goes on
    // working through the client library.
    let client = finales_tenant::Client::new(&server.url, "ada", PASSWORD).unwrap();
    client.get("/api/v1/me", &[]).unwrap();
    client.post("/api/v1/me/logout", &Json::object()).unwrap();
    client.get("/api/v1/me", &[]).unwrap();
}

#[test]
fn disabling_an_account_withdraws_its_tokens_for_good() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    server.user("ada", &[]);
    let old = token(&server, "ada", PASSWORD);
    admin.patch("/api/v1/users/ada", &obj! { "active" => false }).unwrap();
    assert_eq!(get(&server, "/api/v1/me", &old), 401);
    assert_eq!(sign_in_from(&server, "ada", PASSWORD, "").0, 401);
    admin.patch("/api/v1/users/ada", &obj! { "active" => true }).unwrap();
    assert_eq!(get(&server, "/api/v1/me", &old), 401, "enabling the account does not bring the token back");
    assert_eq!(get(&server, "/api/v1/me", &token(&server, "ada", PASSWORD)), 200);
}

#[test]
fn stores_and_tokens_from_before_still_work() {
    // A user as earlier versions wrote it.
    let stored = obj! {
        "username" => "ada", "uuid" => "u", "password_hash" => "h", "usergroups" => vec!["lab"],
        "active" => true, "created_at" => "t", "updated_at" => "t",
    };
    let user = User::from_json(&stored).unwrap();
    assert_eq!((user.tokens_valid_from, user.token_generation), (0, 0));

    // The lifetime of a token is what the configuration says.
    let server = TestServer::start(Config { token_minutes: 7, ..config() });
    server.user("ada", &[]);
    let token = token(&server, "ada", PASSWORD);
    let claims = token.split('.').nth(1).and_then(finales_core::crypto::base64url_decode).unwrap();
    let claims = Json::parse_bytes(&claims).unwrap();
    assert_eq!(claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(), 7 * 60);
    assert_eq!(claims["sub"], Json::from("ada"));
}

#[test]
fn failures_from_one_address_do_not_lock_out_another() {
    let server = behind_a_proxy();
    let admin = server.user("admin", &["admin"]);
    let lena = server.user("lena", &[]);
    server.user("ada", &[]);
    let (guesser, owner) = ("203.0.113.9", "198.51.100.7");
    let statuses: Vec<u16> =
        (0..8).map(|attempt| sign_in_from(&server, "ada", &format!("guess-{attempt}"), guesser).0).collect();
    assert_eq!(statuses, [401, 401, 401, 401, 401, 429, 429, 429]);
    // The guesser's address is held up even with the right password; ada
    // signs in from hers as if nothing had happened.
    assert_eq!(sign_in_from(&server, "ada", PASSWORD, guesser).0, 429);
    assert_eq!(sign_in_from(&server, "ada", PASSWORD, owner).0, 200);
    // A proxy that passes on what the client claimed adds its own view at
    // the end; that last entry is what counts.
    assert_eq!(sign_in_from(&server, "ada", PASSWORD, &format!("{owner}, {guesser}")).0, 429);

    // An administrator, and nobody else, can lift it.
    assert_eq!(status_of(lena.post("/api/v1/users/ada/unlock", &Json::object())), 403);
    assert_eq!(status_of(admin.post("/api/v1/users/nobody/unlock", &Json::object())), 404);
    assert_eq!(admin.post("/api/v1/users/ada/unlock", &Json::object()).unwrap(), obj! { "unlocked" => true });
    assert_eq!(sign_in_from(&server, "ada", PASSWORD, guesser).0, 200);
}

#[test]
fn a_forwarded_address_counts_only_behind_a_trusted_proxy() {
    let server = TestServer::new();
    server.user("ada", &[]);
    // Without the option the header is ignored: naming a new address
    // with every guess buys nothing.
    let statuses: Vec<u16> = (0..8)
        .map(|attempt| sign_in_from(&server, "ada", &format!("guess-{attempt}"), &format!("203.0.113.{attempt}")).0)
        .collect();
    assert_eq!(statuses, [401, 401, 401, 401, 401, 429, 429, 429]);
}

#[test]
fn guessing_from_many_addresses_does_not_stop_a_client_that_is_signed_in() {
    let server = behind_a_proxy();
    server.user("ada", &[]);
    server.user("lena", &[]);
    let owner = "198.51.100.7";
    assert_eq!(sign_in_from(&server, "ada", PASSWORD, owner).0, 200);
    let statuses: Vec<u16> =
        (0..60).map(|attempt| sign_in_from(&server, "ada", "a-guess", &format!("203.0.113.{attempt}")).0).collect();
    assert_eq!(statuses.iter().filter(|s| **s == 401).count(), 50, "{statuses:?}");
    assert_eq!(statuses.iter().filter(|s| **s == 429).count(), 10, "{statuses:?}");
    // New addresses wait; the client that showed the password before
    // carries on, and so does everyone else.
    assert_eq!(sign_in_from(&server, "ada", PASSWORD, "192.0.2.200").0, 429);
    assert_eq!(sign_in_from(&server, "ada", PASSWORD, owner).0, 200);
    assert_eq!(sign_in_from(&server, "lena", PASSWORD, "192.0.2.200").0, 200);
}

#[test]
fn guesses_sent_in_parallel_are_limited_like_any_others() {
    // Hashing slow enough that the attempts overlap.
    let server = std::sync::Arc::new(TestServer::start(Config { password_iterations: 60_000, ..config() }));
    server.user("ada", &[]);
    let before = server.app.auth.verifications();
    let threads: Vec<_> = (0..30)
        .map(|attempt| {
            let server = server.clone();
            std::thread::spawn(move || sign_in_from(&server, "ada", &format!("guess-{attempt}"), "").0)
        })
        .collect();
    let statuses: Vec<u16> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    let (looked_at, refused) =
        (statuses.iter().filter(|s| **s == 401).count(), statuses.iter().filter(|s| **s == 429).count());
    assert_eq!(looked_at + refused, 30, "{statuses:?}");
    assert!(looked_at <= 5 && refused >= 25, "{statuses:?}");
    assert!(server.app.auth.verifications() - before <= 5);
}

#[test]
fn over_long_names_and_passwords_are_refused_without_hashing() {
    let server = TestServer::new();
    server.user("ada", &[]);
    let before = server.app.auth.verifications();
    assert_eq!(sign_in_from(&server, &"a".repeat(65), PASSWORD, "").0, 401);
    assert_eq!(sign_in_from(&server, &"a".repeat(60_000), PASSWORD, "").0, 401);
    // Beyond what a request without credentials may carry at all.
    assert_eq!(sign_in_from(&server, &"a".repeat(100_000), PASSWORD, "").0, 413);
    assert_eq!(sign_in_from(&server, "ada", &"p".repeat(1025), "").0, 401);
    assert_eq!(server.app.auth.verifications(), before);
    // And they are not counted against the account.
    for _ in 0..10 {
        sign_in_from(&server, "ada", &"p".repeat(1025), "");
    }
    assert_eq!(sign_in_from(&server, "ada", PASSWORD, "").0, 200);
}

#[test]
fn the_password_rules_hold_on_every_route() {
    let server = TestServer::new();
    let admin = server.user("admin", &["admin"]);
    let ada = server.user("ada", &[]);
    let create = |name: &str, password: &str, groups: &[&str]| {
        admin.post(
            "/api/v1/users",
            &obj! { "username" => name, "password" => password, "usergroups" => groups.to_vec() },
        )
    };
    assert!(detail_of(create("lena", "password", &[])).contains("too common"));
    assert!(detail_of(create("lena", "Lena-2026", &[])).contains("must not contain the username"));
    assert!(detail_of(create("lena", "short12", &[])).contains("at least 8 characters"));
    assert!(detail_of(create("root", "ninechars", &["admin"])).contains("at least 10 characters"));
    create("lena", "ninechars", &[]).unwrap();

    // Reset by an administrator.
    let reset = |name: &str, body: Json| admin.patch(&format!("/api/v1/users/{name}"), &body);
    assert_eq!(status_of(reset("lena", obj! { "password" => "12345678" })), 422);
    assert_eq!(status_of(reset("lena", obj! { "password" => "x-lena-x-lena" })), 422);
    // Judged as the administrator the same change makes of the account.
    assert_eq!(status_of(reset("lena", obj! { "password" => "ninechars", "usergroups" => vec!["admin"] })), 422);
    assert_eq!(status_of(reset("admin", obj! { "password" => "ninechars" })), 422);
    reset("lena", obj! { "password" => "ninechars" }).unwrap();

    // One's own change.
    let change = |new: &str| ada.post("/api/v1/me/password", &obj! { "current" => PASSWORD, "new" => new });
    assert!(detail_of(change("qwertyuiop")).contains("too common"));
    assert!(detail_of(change("ada-ada-ada")).contains("must not contain the username"));
    assert_eq!(status_of(change(&"x".repeat(1025))), 422);
    change("a-new-password").unwrap();
}
