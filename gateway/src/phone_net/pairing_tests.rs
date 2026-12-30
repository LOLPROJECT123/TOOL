//! Pairing a phone, called in the process. No network is used.

use super::router::{phone_api, router, Network};
use super::tests::{app_state, OWNER};
use crate::principal::phone_pairing::{self, code_from, Redeemed, ALPHABET};
use crate::principal::{sha256_hex, DeviceScope, IssueDevice, Principal};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr};
use tower::ServiceExt;

const HOST: &str = "10.77.84.1:7701";
const PEER: &str = "10.77.84.2";
const OTHER: &str = "10.77.84.3";
const THIRD: &str = "10.77.84.4";
const COMPUTER: &str = "127.0.0.1:7700";
const READ: &[&str] = &["read_approvals"];
const BOTH: &[&str] = &["read_approvals", "decide_approvals"];
const PAIR: &str = "/api/phone/pair";
const CODE: &str = "/api/phone-access/code";
const CARDS: &str = "/api/phone/approvals";

struct Env {
    phone: Router,
    main: Router,
    state: crate::api::AppState,
    _dir: tempfile::TempDir,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<!doctype html>").unwrap();
    let state = app_state(dir.path());
    let network = Network {
        address: HOST.parse().unwrap(),
        prefix: 24,
    };
    Env {
        phone: router(state.clone(), network, phone_api(), dir.path()),
        main: crate::api::build_router(state.clone()),
        state,
        _dir: dir,
    }
}

async fn send(
    app: &Router,
    host: &str,
    peer: &str,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", host)
        .header("content-type", "application/json");
    // The phone's page posts the code, and a browser names where from.
    if host == HOST && uri == PAIR && method == "POST" {
        request = request.header("origin", format!("http://{HOST}"));
    }
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let body = body.map_or_else(Body::empty, |v| Body::from(v.to_string()));
    let mut request = request.body(body).unwrap();
    let peer = SocketAddr::new(peer.parse().unwrap(), 5555);
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn value(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

impl Env {
    /// From a phone at `peer`.
    async fn phone(
        &self,
        peer: &str,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, String) {
        send(&self.phone, HOST, peer, method, uri, token, body).await
    }

    /// On the computer itself.
    async fn computer(
        &self,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, String) {
        send(&self.main, COMPUTER, "127.0.0.1", method, uri, token, body).await
    }

    async fn code(&self, scopes: &[&str]) -> String {
        let body = json!({ "name": "Pixel", "scopes": scopes });
        let (status, text) = self.computer("POST", CODE, Some(OWNER), Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        value(&text)["code"].as_str().unwrap().to_string()
    }

    async fn pair(&self, peer: &str, code: &str) -> (StatusCode, String) {
        self.phone(peer, "POST", PAIR, None, Some(json!({ "code": code })))
            .await
    }

    async fn token(&self, scopes: &[&str]) -> String {
        let code = self.code(scopes).await;
        let (status, text) = self.pair(PEER, &code).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        value(&text)["token"].as_str().unwrap().to_string()
    }

    async fn phones(&self) -> Vec<Value> {
        let (_, text) = self
            .computer("GET", "/api/principals", Some(OWNER), None)
            .await;
        let rows = value(&text);
        let rows = rows.as_array().unwrap().iter();
        rows.filter(|r| r["kind"] == "device").cloned().collect()
    }

    fn sql(&self, sql: &str) {
        self.state
            .db
            .with_conn(|c| Ok(c.execute_batch(sql)?))
            .unwrap();
    }

    fn count(&self, table: &str) -> i64 {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        self.state
            .db
            .with_conn(|c| Ok(c.query_row(&sql, [], |r| r.get(0))?))
            .unwrap()
    }

    fn audit(&self, outcome: &str) -> i64 {
        let sql =
            "SELECT COUNT(*) FROM audit_log WHERE tool_name = 'phone_access' AND outcome = ?1";
        self.state
            .db
            .with_conn(|c| Ok(c.query_row(sql, params![outcome], |r| r.get(0))?))
            .unwrap()
    }
}

/// A code that is not `code`.
fn wrong(code: &str) -> String {
    let other = if code.starts_with('2') { "3" } else { "2" };
    format!("{other}{}", &code[1..])
}

#[test]
fn a_code_has_ten_characters_and_none_that_look_alike() {
    let mut letters = ALPHABET.to_vec();
    letters.sort_unstable();
    letters.dedup();
    assert_eq!(letters.len(), 32);
    assert!(!letters.iter().any(|c| b"01IO".contains(c)));

    let mut bytes = [0u8; 16];
    for (at, byte) in bytes.iter_mut().enumerate() {
        *byte = at as u8;
    }
    assert_eq!(code_from(&bytes), "2345679BCD");
    // The partly fixed bytes of a v4 UUID make no difference.
    let mut other = bytes;
    other[6] = 0x4f;
    other[8] = 0xbf;
    assert_eq!(code_from(&other), "2345679BCD");
    // Every character stands for the same number of byte values.
    let mut seen = std::collections::HashMap::new();
    for byte in 0..=255u8 {
        let first = code_from(&[byte; 16]).chars().next().unwrap();
        *seen.entry(first).or_insert(0) += 1;
    }
    assert_eq!(seen.len(), 32);
    assert!(seen.values().all(|n| *n == 8));
}

#[tokio::test]
async fn a_code_gives_one_token_that_works_from_the_phones_address_only() {
    let e = env();
    let code = e.code(READ).await;
    assert_eq!(code.len(), 10);
    let stored: String = e
        .state
        .db
        .with_conn(|c| {
            Ok(
                c.query_row("SELECT code_sha256 FROM phone_pairing_codes", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(stored, sha256_hex(&code));

    // Typed in small letters and in two halves.
    let typed = format!("{}-{}", &code[..5], &code[5..]).to_ascii_lowercase();
    let (status, text) = e.pair(PEER, &typed).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let token = value(&text)["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("hpd_"));
    let kept: String = e
        .state
        .db
        .with_conn(|c| Ok(c.query_row("SELECT token_sha256 FROM device_tokens", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(kept, sha256_hex(&token));

    let (status, _) = e.phone(PEER, "GET", CARDS, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = e.phone(OTHER, "GET", CARDS, Some(&token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(e.pair(PEER, &code).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(e.count("device_tokens"), 1);

    let rows = e.phones().await;
    assert_eq!(rows[0]["paired"], format!("paired just now from {PEER}"));
    assert_eq!(rows[0]["days_left"], 7);
    assert_eq!(
        rows[0]["rights"],
        json!(["See what waits for your approval"])
    );
}

#[tokio::test]
async fn permissions_that_cannot_be_read_are_listed_as_unknown() {
    let e = env();
    e.token(READ).await;
    e.sql("UPDATE device_tokens SET scopes_json = 'x'");
    let rows = e.phones().await;
    assert_eq!(rows[0].get("rights"), Some(&Value::Null));
}

#[tokio::test]
async fn a_bound_token_is_refused_on_the_computer_and_an_unbound_one_is_not() {
    let e = env();
    let bound = e.token(BOTH).await;
    let issue = IssueDevice {
        name: "made here".into(),
        scopes: vec![DeviceScope::ReadApprovals],
        ttl_days: None,
    };
    let (_, unbound) = crate::principal::issue_device(&e.state.db, &issue).unwrap();
    for uri in ["/api/health", CARDS] {
        let (status, text) = e.computer("GET", uri, Some(&bound), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
        assert!(value(&text)["error"]
            .as_str()
            .unwrap()
            .starts_with("Missing, expired"));
        let (status, _) = e.computer("GET", uri, Some(&unbound), None).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        let (status, _) = e.phone(PEER, "GET", uri, Some(&unbound), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
    }
    assert!(crate::principal::resolve(&e.state.db, OWNER, &bound).is_none());
}

#[tokio::test]
async fn pairing_is_only_on_the_phones_router_and_codes_only_on_the_computer() {
    let e = env();
    let code = e.code(READ).await;
    let body = Some(json!({ "code": code }));
    let (status, _) = e.computer("POST", PAIR, Some(OWNER), body.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = e.computer("POST", PAIR, None, body).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = e.phone(PEER, "GET", PAIR, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(e.count("device_tokens"), 0);

    let ask = Some(json!({ "name": "Pixel", "scopes": READ }));
    let (status, _) = e.computer("POST", CODE, None, ask.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let elsewhere = send(
        &e.main,
        COMPUTER,
        PEER,
        "POST",
        CODE,
        Some(OWNER),
        ask.clone(),
    )
    .await;
    assert_eq!(elsewhere.0, StatusCode::FORBIDDEN);
    let token = e.token(BOTH).await;
    let (status, _) = e.phone(PEER, "POST", CODE, Some(&token), ask).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_code_needs_a_name_a_permission_and_at_most_thirty_days() {
    let e = env();
    for (body, words) in [
        (json!({ "name": "Pixel" }), "Choose at least one permission"),
        (
            json!({ "name": "Pixel", "scopes": [] }),
            "See what waits for your approval",
        ),
        (json!({ "name": " ", "scopes": READ }), "name"),
        (
            json!({ "name": "Pixel", "scopes": READ, "days": 31 }),
            "1 to 30 days",
        ),
        (
            json!({ "name": "Pixel", "scopes": ["settings"] }),
            "Send a name",
        ),
    ] {
        let (status, text) = e
            .computer("POST", CODE, Some(OWNER), Some(body.clone()))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(text.contains(words), "{body}: {text}");
    }
    assert_eq!(e.count("phone_pairing_codes"), 0);
}

#[tokio::test]
async fn a_new_code_ends_the_old_one_and_the_owner_can_cancel() {
    let e = env();
    let first = e.code(READ).await;
    let second = e.code(READ).await;
    assert_eq!(e.count("phone_pairing_codes"), 1);
    assert_eq!(e.pair(PEER, &first).await.0, StatusCode::UNAUTHORIZED);
    let (status, text) = e.computer("DELETE", CODE, Some(OWNER), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value(&text)["cancelled"], true);
    assert_eq!(e.pair(PEER, &second).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn wrong_expired_burnt_and_missing_codes_answer_alike() {
    let e = env();
    let none = e.pair(PEER, "2222222222").await;
    assert_eq!(none.0, StatusCode::UNAUTHORIZED);

    let code = e.code(READ).await;
    assert_eq!(e.pair(PEER, &wrong(&code)).await, none);
    e.sql("UPDATE phone_pairing_codes SET expires_at = 0");
    assert_eq!(e.pair(PEER, &code).await, none);

    let code = e.code(READ).await;
    for _ in 0..5 {
        assert_eq!(e.pair(PEER, &wrong(&code)).await, none);
    }
    assert_eq!(e.pair(PEER, &code).await, none);
    assert_eq!(e.audit("burnt"), 1);
    let unreadable = e.phone(PEER, "POST", PAIR, None, Some(json!([1]))).await;
    assert_eq!(unreadable, none);
}

#[tokio::test]
async fn four_wrong_codes_leave_the_code_usable() {
    let e = env();
    let code = e.code(READ).await;
    for _ in 0..4 {
        assert_eq!(
            e.pair(PEER, &wrong(&code)).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(e.pair(PEER, &code).await.0, StatusCode::OK);
}

#[tokio::test]
async fn refused_sign_ins_of_one_address_stop_its_pairing_only() {
    let e = env();
    let code = e.code(READ).await;
    for _ in 0..20 {
        let (status, _) = e.phone(PEER, "GET", CARDS, Some("hpd_no"), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(e.pair(PEER, &code).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(e.pair(OTHER, &code).await.0, StatusCode::OK);
}

#[tokio::test]
async fn twenty_wrong_codes_from_all_phones_stop_pairing_and_not_the_computers() {
    let e = env();
    for peer in [PEER, OTHER] {
        for _ in 0..9 {
            assert_eq!(e.pair(peer, "2222222222").await.0, StatusCode::UNAUTHORIZED);
        }
    }
    let code = e.code(READ).await;
    for _ in 0..2 {
        assert_eq!(
            e.pair(OTHER, &wrong(&code)).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(e.pair(THIRD, &code).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(e.count("phone_pairing_failures"), 20);
    assert_eq!(e.count("pairing_failures"), 0);
    assert_eq!(e.audit("paused"), 1);

    // No code is handed out that could not work.
    let ask = Some(json!({ "name": "Pixel", "scopes": READ }));
    let (status, text) = e.computer("POST", CODE, Some(OWNER), ask).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(text.contains("Pairing is paused until "), "{text}");
    let words = format!("after 20 wrong codes, the last from {OTHER}.");
    assert!(text.contains(&words), "{text}");
    let (_, told) = e.computer("GET", CODE, Some(OWNER), None).await;
    assert!(
        value(&told)["paused"].as_str().unwrap().contains(&words),
        "{told}"
    );

    e.sql("UPDATE phone_pairing_failures SET at_unix = at_unix - 601");
    assert_eq!(e.pair(THIRD, &code).await.0, StatusCode::OK);
}

#[tokio::test]
async fn the_owner_is_told_that_five_wrong_tries_ended_the_code() {
    let e = env();
    let code = e.code(READ).await;
    let (_, told) = e.computer("GET", CODE, Some(OWNER), None).await;
    assert_eq!(value(&told)["open"], true);
    assert_eq!(value(&told)["ended"], Value::Null);
    for _ in 0..5 {
        e.pair(PEER, &wrong(&code)).await;
    }
    let (_, told) = e.computer("GET", CODE, Some(OWNER), None).await;
    assert_eq!(value(&told)["open"], false);
    assert_eq!(
        value(&told)["ended"],
        format!("ended after 5 wrong tries, the last from {PEER}")
    );
    let (_, gone) = e.computer("DELETE", CODE, Some(OWNER), None).await;
    assert_eq!(value(&gone)["cancelled"], false);
}

#[tokio::test]
async fn a_clock_set_back_leaves_no_longer_lived_code() {
    let e = env();
    let code = e.code(READ).await;
    // As if the clock had been a minute ahead when the code was made.
    e.sql("UPDATE phone_pairing_codes SET expires_at = expires_at + 60");
    assert_eq!(e.pair(PEER, &code).await.0, StatusCode::UNAUTHORIZED);
    let (_, told) = e.computer("GET", CODE, Some(OWNER), None).await;
    assert_eq!(value(&told)["open"], false);
    assert_eq!(
        value(&told)["ended"],
        "ended because the computer's clock changed"
    );
}

#[tokio::test]
async fn wrong_tries_dated_ahead_of_now_still_end_after_ten_minutes() {
    let e = env();
    for peer in [PEER, OTHER] {
        for _ in 0..10 {
            e.pair(peer, "2222222222").await;
        }
    }
    // As if the clock had been set back a day since.
    e.sql("UPDATE phone_pairing_failures SET at_unix = at_unix + 86400");
    let (_, told) = e.computer("GET", CODE, Some(OWNER), None).await;
    assert!(value(&told)["paused"].is_string(), "{told}");
    e.sql("UPDATE phone_pairing_failures SET at_unix = at_unix - 601");
    let (_, told) = e.computer("GET", CODE, Some(OWNER), None).await;
    assert_eq!(value(&told)["paused"], Value::Null);
}

#[tokio::test]
async fn a_new_code_takes_the_place_of_an_ended_one() {
    let e = env();
    let first = e.code(READ).await;
    for _ in 0..5 {
        e.pair(PEER, &wrong(&first)).await;
    }
    let second = e.code(READ).await;
    let (_, told) = e.computer("GET", CODE, Some(OWNER), None).await;
    assert_eq!(value(&told)["open"], true);
    assert_eq!(value(&told)["ended"], Value::Null);
    assert_eq!(e.count("phone_pairing_codes"), 1);
    assert_eq!(e.pair(PEER, &second).await.0, StatusCode::OK);
}

#[tokio::test]
async fn the_code_is_seen_and_cancelled_only_by_the_owner_on_the_computer() {
    let e = env();
    let bound = e.token(BOTH).await;
    let issue = IssueDevice {
        name: "made here".into(),
        scopes: vec![DeviceScope::ReadApprovals],
        ttl_days: None,
    };
    let (_, unbound) = crate::principal::issue_device(&e.state.db, &issue).unwrap();
    e.code(READ).await;
    for method in ["GET", "DELETE"] {
        let (status, _) = e.computer(method, CODE, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method}");
        let elsewhere = send(&e.main, COMPUTER, PEER, method, CODE, Some(OWNER), None).await;
        assert_eq!(elsewhere.0, StatusCode::FORBIDDEN, "{method}");
        let (status, _) = e.computer(method, CODE, Some(&unbound), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method}");
        let (status, _) = e.computer(method, CODE, Some(&bound), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method}");
        for token in [&bound, &unbound] {
            let (status, _) = e.phone(PEER, method, CODE, Some(token), None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method}");
        }
    }
    let (_, told) = e.computer("GET", CODE, Some(OWNER), None).await;
    assert_eq!(value(&told)["open"], true);
}

#[tokio::test]
async fn one_address_holds_at_most_one_pairing_turn() {
    let e = env();
    let origin = format!("http://{HOST}");
    let request = post(Some(&origin), PEER, Body::empty());
    let held = e.phone.clone().oneshot(request).await.unwrap();
    let (status, _) = e.pair(PEER, "2222222222").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = e.pair(OTHER, "2222222222").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    drop(held);
    let (status, _) = e.pair(PEER, "2222222222").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(start_paused = true)]
async fn a_body_that_does_not_arrive_counts_against_its_address() {
    let e = env();
    let code = e.code(READ).await;
    let origin = format!("http://{HOST}");
    for turn in 0..20 {
        let (body, expected) = match turn % 3 {
            0 => (
                Body::from_stream(futures_util::stream::pending::<
                    Result<Vec<u8>, std::io::Error>,
                >()),
                StatusCode::REQUEST_TIMEOUT,
            ),
            1 => (Body::from(vec![b' '; 2000]), StatusCode::PAYLOAD_TOO_LARGE),
            _ => (
                Body::from_stream(futures_util::stream::iter([Err::<Vec<u8>, _>(
                    std::io::Error::other("cut off"),
                )])),
                StatusCode::BAD_REQUEST,
            ),
        };
        let request = post(Some(&origin), PEER, body);
        let response = e.phone.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "{turn}");
    }
    assert_eq!(e.pair(PEER, &code).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(e.pair(OTHER, &code).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_pairing_body_holds_the_code_and_nothing_else() {
    let e = env();
    let code = e.code(READ).await;
    let none = e.pair(PEER, "2222222222").await;
    let body = Some(json!({ "code": code, "name": "other" }));
    assert_eq!(e.phone(PEER, "POST", PAIR, None, body).await, none);
    let long = Some(json!({ "code": "2".repeat(1100) }));
    let (status, _) = e.phone(PEER, "POST", PAIR, None, long).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

/// A post to the phone's router with the given origin, or none.
fn post(origin: Option<&str>, peer: &str, body: Body) -> Request<Body> {
    let mut request = Request::post(PAIR)
        .header("host", HOST)
        .header("content-type", "text/plain");
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    let mut request = request.body(body).unwrap();
    let peer = SocketAddr::new(peer.parse().unwrap(), 5555);
    request.extensions_mut().insert(ConnectInfo(peer));
    request
}

#[tokio::test]
async fn a_code_is_taken_only_from_the_page_served_here() {
    let e = env();
    let code = e.code(READ).await;
    let body = json!({ "code": code }).to_string();
    for origin in [None, Some("http://evil.example"), Some("null")] {
        let request = post(origin, PEER, Body::from(body.clone()));
        let response = e.phone.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin:?}");
    }
    assert_eq!(e.count("phone_pairing_failures"), 0);
    assert_eq!(e.count("device_tokens"), 0);
    assert_eq!(e.pair(PEER, &code).await.0, StatusCode::OK);
}

#[tokio::test]
async fn pairing_has_two_turns_of_its_own() {
    let e = env();
    let token = e.token(READ).await;
    let origin = format!("http://{HOST}");
    // A turn lasts until the answer's body is dropped.
    let mut held = Vec::new();
    for peer in [PEER, OTHER] {
        let request = post(Some(&origin), peer, Body::empty());
        held.push(e.phone.clone().oneshot(request).await.unwrap());
    }
    let (status, _) = e.pair(THIRD, "2222222222").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = e.phone(PEER, "GET", CARDS, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    held.clear();

    for _ in 0..16 {
        let mut request = Request::get("/api/health")
            .header("host", HOST)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let peer = SocketAddr::new(PEER.parse().unwrap(), 5555);
        request.extensions_mut().insert(ConnectInfo(peer));
        held.push(e.phone.clone().oneshot(request).await.unwrap());
    }
    let (status, _) = e.pair(OTHER, "2222222222").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(start_paused = true)]
async fn a_code_that_takes_more_than_three_seconds_to_arrive_is_given_up() {
    let e = env();
    let never = futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>();
    let origin = format!("http://{HOST}");
    let request = post(Some(&origin), PEER, Body::from_stream(never));
    let began = tokio::time::Instant::now();
    let response = e.phone.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::REQUEST_TIMEOUT);
    assert!(began.elapsed() < std::time::Duration::from_secs(4));
}

#[tokio::test]
async fn requests_at_the_same_moment_give_exactly_one_token() {
    let e = env();
    let code = e.code(READ).await;
    let peer: IpAddr = PEER.parse().unwrap();
    let paired = std::thread::scope(|s| {
        let tries: Vec<_> = (0..8)
            .map(|_| s.spawn(|| phone_pairing::redeem(&e.state.db, &code, peer)))
            .collect();
        tries
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(|r| matches!(r, Redeemed::Paired { .. }))
            .count()
    });
    assert_eq!(paired, 1);
    assert_eq!(e.count("device_tokens"), 1);
}

#[tokio::test]
async fn airplane_mode_refuses_both_steps_in_words() {
    let e = env();
    let code = e.code(READ).await;
    let key = crate::privacy::AIRPLANE_SETTING_KEY;
    e.state
        .db
        .set_setting(key, &json!({ "enabled": true }), true)
        .unwrap();
    let ask = Some(json!({ "name": "Pixel", "scopes": READ }));
    for (status, text) in [
        e.computer("POST", CODE, Some(OWNER), ask).await,
        e.pair(PEER, &code).await,
    ] {
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(text.contains("Airplane Mode is on, so "), "{text}");
        assert!(text.contains("Settings → Airplane Mode"), "{text}");
    }
    // What the phone reads says where the setting is.
    assert!(e.pair(PEER, &code).await.1.contains("on the computer running TOOL"));
    // A switch that cannot be understood counts as on, and both steps say so.
    e.state.db.set_setting(key, &json!("off"), true).unwrap();
    let ask = Some(json!({ "name": "Pixel", "scopes": READ }));
    for (status, text) in [
        e.computer("POST", CODE, Some(OWNER), ask).await,
        e.pair(PEER, &code).await,
    ] {
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(text.contains("could not read whether Airplane Mode is on, so it is treated as on"), "{text}");
    }
    assert_eq!(e.count("device_tokens"), 0);
    assert_eq!(e.count("phone_pairing_failures"), 0);
    e.state
        .db
        .set_setting(key, &json!({ "enabled": false }), true)
        .unwrap();
    assert_eq!(e.pair(PEER, &code).await.0, StatusCode::OK);
}

#[tokio::test]
async fn removing_a_phone_ends_its_token_at_once() {
    let e = env();
    let token = e.token(READ).await;
    let id = e.phones().await[0]["id"].as_str().unwrap().to_string();
    let uri = format!("/api/principals/{id}");
    let (status, _) = e.computer("DELETE", &uri, Some(OWNER), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = e.phone(PEER, "GET", CARDS, Some(&token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(e.audit("removed"), 1);
}

#[tokio::test]
async fn a_token_that_cannot_be_looked_up_is_not_counted_as_refused() {
    let e = env();
    let token = e.token(READ).await;
    e.sql("ALTER TABLE device_tokens RENAME TO held");
    for _ in 0..25 {
        for (status, text) in [
            e.phone(PEER, "GET", CARDS, Some(&token), None).await,
            e.computer("GET", CARDS, Some(&token), None).await,
        ] {
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert!(text.contains("couldn't check"), "{text}");
        }
    }
    e.sql("ALTER TABLE held RENAME TO device_tokens");
    let (status, _) = e.phone(PEER, "GET", CARDS, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);

    let code = e.code(READ).await;
    e.sql("ALTER TABLE phone_pairing_failures RENAME TO held");
    let (status, text) = e.pair(PEER, &code).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(text.contains("couldn't check"), "{text}");
    e.sql("ALTER TABLE held RENAME TO phone_pairing_failures");
    assert_eq!(e.pair(PEER, &code).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_paired_phone_decides_only_with_the_code_from_the_screen() {
    let e = env();
    let token = e.token(BOTH).await;
    let reader = e.token(READ).await;
    let expires = (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339();
    let (record, shown) = e
        .state
        .db
        .create_pending_approval("s1", "run tests", "low", &expires)
        .unwrap();
    let id = record["id"].as_str().unwrap().to_string();

    let (status, cards) = e.phone(PEER, "GET", CARDS, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(cards.contains(&id), "{cards}");
    assert!(!cards.contains(&shown));
    let hash = value(&cards)["approvals"][0]["payload_hash"].clone();
    let uri = format!("{CARDS}/{id}/decide");
    let decide =
        |code: &str| Some(json!({ "payload_hash": hash, "code": code, "decision": "approved" }));

    let (status, text) = e
        .phone(PEER, "POST", &uri, Some(&reader), decide(&shown))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!text.contains(&shown));
    let (status, text) = e
        .phone(PEER, "POST", &uri, Some(&token), decide("000000"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(!text.contains(&shown));
    let (status, text) = e
        .phone(PEER, "POST", &uri, Some(&token), decide(&shown))
        .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(!text.contains(&shown));
}

/// The code, the token and their hashes are in no audit row, log line or Debug
/// output.
#[tokio::test]
async fn neither_the_code_nor_the_token_is_written_down() {
    let e = env();
    let log = crate::trace_log::capture::capture();
    let issue = IssueDevice {
        name: "Pixel".into(),
        scopes: vec![DeviceScope::ReadApprovals],
        ttl_days: None,
    };
    let peer: IpAddr = PEER.parse().unwrap();
    let made = phone_pairing::make_code(&e.state.db, "owner", &issue).unwrap();
    let refused = phone_pairing::redeem(&e.state.db, &wrong(&made.code), peer);
    let paired = phone_pairing::redeem(&e.state.db, &made.code, peer);
    let Redeemed::Paired { token, .. } = &paired else {
        panic!("{paired:?}");
    };
    let principal = crate::principal::look_up(&e.state.db, OWNER, token);
    assert!(matches!(
        principal,
        crate::principal::SignIn::Known {
            principal: Principal::Device(_),
            bound: Some(_)
        }
    ));

    let audit: String = e
        .state
        .db
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT group_concat(actor || command_or_args || outcome || reason, ' ') FROM audit_log",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    for outcome in ["code_made", "failed", "paired"] {
        assert_eq!(e.audit(outcome), 1, "{outcome}");
    }
    let said = format!("{audit} {made:?} {refused:?} {paired:?} {}", log.text());
    let lower = said.to_ascii_lowercase();
    for secret in [
        made.code.clone(),
        sha256_hex(&made.code),
        token.clone(),
        token[4..20].to_string(),
        sha256_hex(token),
    ] {
        assert!(!lower.contains(&secret.to_ascii_lowercase()), "{said}");
    }
}

#[test]
fn a_phone_of_an_older_database_stays_valid_on_the_computer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("harness.db");
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch(
        "CREATE TABLE device_tokens (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            token_sha256 TEXT NOT NULL UNIQUE,
            scopes_json TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL,
            revoked_at INTEGER
        );",
    )
    .unwrap();
    old.execute(
        "INSERT INTO device_tokens VALUES ('d1', 'Old', ?1, '[\"read_approvals\"]', 1, 4102444800, NULL)",
        params![sha256_hex("hpd_old")],
    )
    .unwrap();
    drop(old);

    let db = crate::db::Database::open(&path).unwrap();
    let who = crate::principal::resolve(&db, OWNER, "hpd_old");
    assert!(matches!(who, Some(Principal::Device(d)) if d.id == "d1"));
    let rows = crate::principal::list_devices(&db).unwrap();
    assert!(rows[0].get("paired").is_none());
}
