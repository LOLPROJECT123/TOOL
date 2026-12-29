//! The phone's router, called in the process. No network is used.

use super::router::{inside, phone_api, router, Failures, Network};
use super::tests::{app_state, OWNER};
use crate::principal::{DeviceScope, IssueDevice};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};
use tower::ServiceExt;

const HOST: &str = "10.77.84.1:7701";
const PEER: &str = "10.77.84.2";
const OTHER: &str = "10.77.84.3";

struct Env {
    app: Router,
    main: Router,
    state: crate::api::AppState,
    network: Network,
    /// Bound to `PEER`, both permissions.
    phone: String,
    /// Bound to `PEER`, reading only.
    reader: String,
    /// Bound to `OTHER`.
    second: String,
    /// Made on the computer: bound to nothing.
    unbound: String,
    agent: String,
    dir: tempfile::TempDir,
}

fn device(state: &crate::api::AppState, decide: bool, address: Option<&str>) -> String {
    let mut scopes = vec![DeviceScope::ReadApprovals];
    if decide {
        scopes.push(DeviceScope::DecideApprovals);
    }
    let issue = IssueDevice {
        name: "phone".into(),
        scopes,
        ttl_days: None,
    };
    let (device, token) = crate::principal::issue_device(&state.db, &issue).unwrap();
    if let Some(address) = address {
        crate::principal::bind_device(&state.db, &device.id, address.parse().unwrap()).unwrap();
    }
    token
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<!doctype html>").unwrap();
    let state = app_state(dir.path());
    let main = crate::api::build_router(state.clone());
    let network = Network {
        address: HOST.parse().unwrap(),
        prefix: 24,
    };
    let body = serde_json::json!({ "session_id": "s1", "agent_id": "a1" });
    let request = Request::post("/api/principals/agents")
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {OWNER}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = main.clone().oneshot(request).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    let answer: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    Env {
        app: router(state.clone(), network, phone_api(), dir.path()),
        phone: device(&state, true, Some(PEER)),
        reader: device(&state, false, Some(PEER)),
        second: device(&state, true, Some(OTHER)),
        unbound: device(&state, true, None),
        agent: answer["token"].as_str().unwrap().to_string(),
        main,
        state,
        network,
        dir,
    }
}

#[derive(Clone)]
struct Call<'a> {
    method: Method,
    uri: &'a str,
    peer: Option<&'a str>,
    hosts: Vec<&'a str>,
    token: Option<&'a str>,
    headers: Vec<(&'a str, &'a str)>,
    body: usize,
}

fn call(uri: &str) -> Call<'_> {
    Call {
        method: Method::GET,
        uri,
        peer: Some(PEER),
        hosts: vec![HOST],
        token: None,
        headers: Vec::new(),
        body: 0,
    }
}

impl<'a> Call<'a> {
    fn with(mut self, token: &'a str) -> Self {
        self.token = Some(token);
        self
    }

    fn method(mut self, method: Method) -> Self {
        self.method = method;
        self
    }

    fn header(mut self, name: &'a str, value: &'a str) -> Self {
        self.headers.push((name, value));
        self
    }

    fn request(&self, body: Body) -> Request<Body> {
        let mut request = Request::builder().method(self.method.clone()).uri(self.uri);
        for host in &self.hosts {
            request = request.header("host", *host);
        }
        if let Some(token) = self.token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        for (name, value) in &self.headers {
            request = request.header(*name, *value);
        }
        let mut request = request.body(body).unwrap();
        if let Some(peer) = self.peer {
            let peer = SocketAddr::new(peer.parse().unwrap(), 5555);
            request.extensions_mut().insert(ConnectInfo(peer));
        }
        request
    }

    async fn answer(&self, app: &Router, body: Body) -> Response {
        app.clone().oneshot(self.request(body)).await.unwrap()
    }

    async fn send(&self, app: &Router) -> (StatusCode, HeaderMap) {
        let response = self.answer(app, Body::from(vec![b' '; self.body])).await;
        (response.status(), response.headers().clone())
    }

    async fn status(&self, app: &Router) -> StatusCode {
        self.send(app).await.0
    }
}

async fn said(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

const DECIDE: &str = "/api/phone/approvals/x/decide";

#[test]
fn a_phone_token_can_reach_exactly_three_routes() {
    let known: Vec<_> = crate::principal::DEVICE_ROUTES
        .iter()
        .map(|r| (r.method, r.template))
        .collect();
    let three = [
        ("GET", "/api/health"),
        ("GET", "/api/phone/approvals"),
        ("POST", "/api/phone/approvals/{id}/decide"),
    ];
    assert_eq!(known, three);
}

#[tokio::test]
async fn a_bound_phone_token_reaches_the_phone_routes() {
    let e = env().await;
    for uri in ["/api/health", "/api/phone/approvals"] {
        assert_eq!(
            call(uri).with(&e.phone).status(&e.app).await,
            StatusCode::OK,
            "{uri}"
        );
        let (status, headers) = call(uri).send(&e.app).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
        assert!(!headers.contains_key("www-authenticate"));
    }
    let decide = call(DECIDE)
        .method(Method::POST)
        .with(&e.reader)
        .status(&e.app)
        .await;
    assert_eq!(decide, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_token_works_only_from_the_address_it_is_bound_to() {
    let e = env().await;
    let health = call("/api/health");
    for token in [e.second.as_str(), e.unbound.as_str()] {
        assert_eq!(
            health.clone().with(token).status(&e.app).await,
            StatusCode::UNAUTHORIZED
        );
    }
    let there = Call {
        peer: Some(OTHER),
        ..health.clone().with(&e.second)
    };
    assert_eq!(there.status(&e.app).await, StatusCode::OK);
    let moved = Call {
        peer: Some(OTHER),
        ..health.with(&e.phone)
    };
    assert_eq!(moved.status(&e.app).await, StatusCode::UNAUTHORIZED);
    // Each of those counts as a refused sign-in.
    let wrong = call("/api/health").with(&e.unbound);
    for _ in 0..18 {
        assert_eq!(wrong.status(&e.app).await, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(wrong.status(&e.app).await, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn every_other_token_is_refused() {
    let e = env().await;
    for (uri, method) in [
        ("/api/health", Method::GET),
        ("/api/phone/approvals", Method::GET),
        (DECIDE, Method::POST),
    ] {
        let at = call(uri).method(method);
        for token in [OWNER, e.agent.as_str()] {
            assert_eq!(
                at.clone().with(token).status(&e.app).await,
                StatusCode::FORBIDDEN,
                "{uri}"
            );
        }
        assert_eq!(
            at.with("not-a-token").status(&e.app).await,
            StatusCode::UNAUTHORIZED,
            "{uri}"
        );
    }
    // Only the Authorization header signs in.
    let header = call("/api/health").header("x-harness-token", &e.phone);
    assert_eq!(header.status(&e.app).await, StatusCode::UNAUTHORIZED);
    let cookie = format!("token={}", e.phone);
    assert_eq!(
        call("/api/health")
            .header("cookie", &cookie)
            .status(&e.app)
            .await,
        StatusCode::UNAUTHORIZED
    );
    let query = format!("/api/health?token={}", e.phone);
    assert_eq!(call(&query).status(&e.app).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn odd_requests_are_never_answered_ok() {
    let e = env().await;
    let spellings = [
        "/api/health/",
        "//api/health",
        "/API/health",
        "/api//health",
        "/api/%68ealth",
        "/%61pi/health",
        "/api%2Fhealth",
        "/api/health;x",
        "/api/./health",
        "/api/phone/../health",
        "/api/phone/approvals/",
    ];
    let mut odd: Vec<Call> = spellings.iter().map(|uri| call(uri)).collect();
    for uri in ["/api/health", "/api/phone/approvals", DECIDE] {
        for method in [Method::HEAD, Method::OPTIONS, Method::TRACE] {
            odd.push(call(uri).method(method));
        }
        odd.push(
            call(uri)
                .header("upgrade", "websocket")
                .header("connection", "upgrade"),
        );
    }
    for request in odd {
        for request in [request.clone(), request.clone().with(&e.phone)] {
            let status = request.status(&e.app).await;
            assert_ne!(status, StatusCode::OK, "{} {}", request.method, request.uri);
        }
    }
}

#[tokio::test]
async fn requests_without_a_token_are_not_counted() {
    let e = env().await;
    for _ in 0..21 {
        assert_eq!(
            call("/api/health").status(&e.app).await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        call("/api/health").with(&e.phone).status(&e.app).await,
        StatusCode::OK
    );
}

/// Every path written in a `.route(` call anywhere in the gateway's source.
fn route_paths(dir: &std::path::Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            route_paths(&path, found);
        } else if path.extension().is_some_and(|x| x == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            for after in text.split(".route(").skip(1) {
                let Some(quoted) = after.trim_start().strip_prefix('"') else {
                    continue;
                };
                let path = quoted.split('"').next().unwrap_or_default();
                if path.starts_with('/') {
                    let filled: Vec<&str> = path
                        .split('/')
                        .map(|s| if s.starts_with('{') { "x" } else { s })
                        .collect();
                    found.push(filled.join("/"));
                }
            }
        }
    }
}

#[tokio::test]
async fn no_other_route_of_the_gateway_is_here() {
    let e = env().await;
    let mut paths = Vec::new();
    route_paths(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut paths,
    );
    paths.sort();
    paths.dedup();
    assert!(paths.len() > 100, "the walk found only {}", paths.len());
    for named in ["/auth/pair", "/providers/key", "/v1/chat/completions"] {
        assert!(paths.iter().any(|p| p == named), "{named}");
    }
    for path in &paths {
        let api = format!("/api{path}");
        let raw = path.starts_with("/v1/").then_some(path.as_str());
        for uri in std::iter::once(api.as_str()).chain(raw) {
            for method in [
                Method::GET,
                Method::POST,
                Method::PUT,
                Method::PATCH,
                Method::DELETE,
            ] {
                if crate::principal::device_route(&method, uri).is_some() {
                    continue;
                }
                let status = call(uri)
                    .method(method.clone())
                    .with(&e.phone)
                    .status(&e.app)
                    .await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
            }
        }
    }
    let post = call("/index.html")
        .method(Method::POST)
        .status(&e.app)
        .await;
    assert_eq!(post, StatusCode::NOT_FOUND);
    // The main router does have one of those, so the walk means something.
    let mut request = call("/api/version").with(OWNER).request(Body::empty());
    request
        .headers_mut()
        .insert("host", "127.0.0.1:7700".parse().unwrap());
    let main = e.main.clone().oneshot(request).await.unwrap();
    assert_eq!(main.status(), StatusCode::OK);
}

#[test]
fn the_range_of_the_private_network() {
    let ip = |a: &str| a.parse::<IpAddr>().unwrap();
    assert!(inside(ip("10.77.84.1"), 24, ip("10.77.84.200")));
    assert!(inside(ip("fd00::1"), 64, ip("fd00::2")));
    for (own, prefix, peer) in [
        ("10.77.84.1", 24, "10.77.85.2"),
        ("10.77.84.1", 24, "::ffff:10.77.84.2"),
        ("10.77.84.1", 24, "fd00::2"),
        ("10.77.84.1", 0, "10.77.84.2"),
        ("10.77.84.1", 33, "10.77.84.1"),
        ("10.77.84.1", 1, "8.8.8.8"),
        ("fd00::1", 64, "fd00:0:0:1::2"),
    ] {
        assert!(!inside(ip(own), prefix, ip(peer)), "{own}/{prefix} {peer}");
    }
}

#[tokio::test]
async fn another_address_or_host_is_refused() {
    let e = env().await;
    let good = call("/api/health").with(&e.phone);
    let own = Some("10.77.84.1");
    for peer in [
        None,
        own,
        Some("10.77.85.2"),
        Some("127.0.0.1"),
        Some("8.8.8.8"),
        Some("::ffff:10.77.84.2"),
    ] {
        let status = Call {
            peer,
            ..good.clone()
        }
        .status(&e.app)
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{peer:?}");
    }
    for hosts in [
        vec![],
        vec!["10.77.84.1"],
        vec!["10.77.84.1:7700"],
        vec!["localhost:7701"],
        vec!["other.example:7701"],
        vec![HOST, "other.example"],
    ] {
        let status = Call {
            hosts: hosts.clone(),
            ..good.clone()
        }
        .status(&e.app)
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{hosts:?}");
    }
    let absolute = Call {
        uri: "http://other.example/api/health",
        ..good
    };
    assert_eq!(absolute.status(&e.app).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_changing_request_must_come_from_this_page() {
    let e = env().await;
    // A path that does not exist: 404 once the origin is accepted.
    let post = call("/nothing").method(Method::POST);
    for (name, value) in [
        ("origin", "http://10.77.84.1:7700"),
        ("origin", "https://10.77.84.1:7701"),
        ("origin", "http://127.0.0.1:7700"),
        ("origin", "null"),
        ("referer", "http://10.77.84.1:77010/"),
        ("referer", "http://other.example/"),
    ] {
        let status = post.clone().header(name, value).status(&e.app).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{name}: {value}");
    }
    let own = post
        .header("origin", "http://10.77.84.1:7701")
        .header("referer", "http://10.77.84.1:7701/page");
    assert_eq!(own.status(&e.app).await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn api_answers_have_fixed_headers_and_no_cross_origin_grant() {
    let e = env().await;
    for (request, status) in [
        (call("/api/health").with(&e.phone), StatusCode::OK),
        (call("/api/health").with(OWNER), StatusCode::FORBIDDEN),
        (call("/api/settings"), StatusCode::NOT_FOUND),
        (
            call("/api/health")
                .method(Method::OPTIONS)
                .header("origin", "http://127.0.0.1:5173"),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (got, headers) = request.send(&e.app).await;
        assert_eq!(got, status);
        assert_eq!(
            headers["content-security-policy"],
            "default-src 'none'; frame-ancestors 'none'"
        );
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(headers["referrer-policy"], "no-referrer");
        assert_eq!(headers["cache-control"], "no-store");
        assert!(!headers
            .keys()
            .any(|k| k.as_str().starts_with("access-control-")));
    }
}

#[tokio::test]
async fn a_page_file_needs_no_sign_in_and_keeps_the_pages_rules() {
    let e = env().await;
    let (status, headers) = call("/index.html").send(&e.app).await;
    assert_eq!(status, StatusCode::OK);
    let rules = headers["content-security-policy"].to_str().unwrap();
    for rule in [
        "default-src 'self';",
        "base-uri 'none';",
        "form-action 'self';",
        "img-src 'self' data:;",
    ] {
        assert!(rules.contains(rule), "{rules}");
    }
}

#[tokio::test]
async fn a_large_or_broken_body_is_refused_in_its_own_words() {
    let e = env().await;
    let post = call(DECIDE).method(Method::POST).with(&e.phone);
    let large = post
        .answer(&e.app, Body::from(vec![b' '; 64 * 1024 + 1]))
        .await;
    assert_eq!(large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(said(large).await.contains("too large"));
    let fits = Call {
        body: 64 * 1024,
        ..post.clone()
    };
    assert_ne!(fits.status(&e.app).await, StatusCode::PAYLOAD_TOO_LARGE);
    let broken = futures_util::stream::iter([Err::<Vec<u8>, _>(std::io::Error::other("cut"))]);
    let answer = post.answer(&e.app, Body::from_stream(broken)).await;
    assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
    assert!(said(answer).await.contains("couldn't be read"));
}

#[tokio::test(start_paused = true)]
async fn a_body_that_does_not_arrive_is_given_ten_seconds() {
    let e = env().await;
    let post = call(DECIDE).method(Method::POST).with(&e.phone);
    let never = futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>();
    let start = tokio::time::Instant::now();
    let answer = post.answer(&e.app, Body::from_stream(never)).await;
    assert_eq!(answer.status(), StatusCode::REQUEST_TIMEOUT);
    assert!(
        start.elapsed() >= Duration::from_secs(10) && start.elapsed() < Duration::from_secs(11)
    );
}

#[tokio::test(start_paused = true)]
async fn a_handler_that_does_not_answer_is_given_thirty_seconds() {
    let e = env().await;
    let slow = Router::new().route(
        "/health",
        get(|| async {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }),
    );
    let app = router(e.state.clone(), e.network, slow, e.dir.path());
    let start = tokio::time::Instant::now();
    let status = call("/api/health").with(&e.phone).status(&app).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    assert!(start.elapsed() < Duration::from_secs(31));
}

#[tokio::test]
async fn twenty_refused_sign_ins_pause_that_address() {
    let e = env().await;
    let wrong = call("/api/health").with("not-a-token");
    for n in 0..20 {
        assert_eq!(wrong.status(&e.app).await, StatusCode::UNAUTHORIZED, "{n}");
    }
    let good = call("/api/health").with(&e.phone);
    let (status, headers) = good.send(&e.app).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(headers["retry-after"], "600");
    let other = Call {
        peer: Some(OTHER),
        ..call("/api/health").with(&e.second)
    };
    assert_eq!(other.status(&e.app).await, StatusCode::OK);
}

#[test]
fn refused_sign_ins_are_forgotten_after_ten_minutes() {
    let peer: IpAddr = PEER.parse().unwrap();
    let start = Instant::now();
    let mut failures = Failures::default();
    for _ in 0..19 {
        failures.note(peer, start);
    }
    assert!(!failures.blocked(peer, start));
    failures.note(peer, start);
    assert!(failures.blocked(peer, start + Duration::from_secs(599)));
    assert!(!failures.blocked(peer, start + Duration::from_secs(600)));
}

#[test]
fn only_so_many_addresses_are_remembered() {
    let address = |n: u32| IpAddr::from(std::net::Ipv4Addr::from(0x0a00_0000 + n));
    let start = Instant::now();
    let mut failures = Failures::default();
    for n in 0..256 {
        failures.note(address(n), start);
    }
    assert!(!failures.blocked(address(0), start));
    assert!(failures.blocked(address(256), start));
    failures.note(address(256), start);
    assert!(failures.blocked(address(256), start));
    assert!(!failures.blocked(address(256), start + Duration::from_secs(600)));
}

#[tokio::test(start_paused = true)]
async fn an_answer_holds_its_turn_until_its_body_is_gone() {
    let e = env().await;
    let health = call("/api/health").with(&e.phone);
    let page = call("/index.html");
    let mut answers = Vec::new();
    let mut pages = Vec::new();
    for _ in 0..16 {
        answers.push(health.answer(&e.app, Body::empty()).await);
        pages.push(page.answer(&e.app, Body::empty()).await);
    }
    assert!(answers
        .iter()
        .chain(&pages)
        .all(|a| a.status() == StatusCode::OK));
    assert_eq!(health.status(&e.app).await, StatusCode::SERVICE_UNAVAILABLE);
    let start = tokio::time::Instant::now();
    assert_eq!(page.status(&e.app).await, StatusCode::SERVICE_UNAVAILABLE);
    assert!(start.elapsed() >= Duration::from_secs(2));
    // Page files have their own turns.
    answers.pop();
    assert_eq!(health.status(&e.app).await, StatusCode::OK);
    pages.pop();
    assert_eq!(page.status(&e.app).await, StatusCode::OK);
}
