//! Model providers' hosts stay with the providers, and a model behind a
//! loopback address has to run on this computer. Stand-ins on loopback only.

use super::*;

const PROVIDER_TEXT: &str = "This address belongs to an AI model provider. Add it under providers instead, so your spending limits count it.";
fn own_level() -> crate::privacy::Cause {
    crate::privacy::Cause::Own { of: crate::privacy::Of::Chat, level: crate::privacy::LOCAL_ONLY }
}
/// What an agent is told; the owner is told where to change it.
fn local_text() -> String {
    super::super::loopback::route_refusal_for(own_level(), false)
}
const FORWARDED_TEXT: &str = "This Ollama model runs on another company's computer";
const UNCHECKED_TEXT: &str = "TOOL could not check where this model runs, so nothing was sent.";
const UNKNOWN_TEXT: &str = "TOOL doesn't know this Ollama route, so nothing was sent.";

/// An entry put straight into the database, as one registered earlier is.
fn store(db: &Database, x: &EgressManifestEntry) {
    let x = x.clone();
    update(db, move |entries| {
        entries.retain(|y| y.id != x.id);
        entries.push(x);
        true
    })
    .unwrap();
}

fn owner() -> Principal {
    Principal::Owner(crate::principal::OwnerPrincipal { session_id: None })
}

fn at(host: &str, prefix: &str) -> EgressManifestEntry {
    let mut x = entry(host);
    x.allowed_path_prefixes = vec![prefix.into()];
    x
}

#[tokio::test]
async fn model_provider_addresses_are_refused_when_requested() {
    let e = env();
    for x in [
        at("api.openai.com", "/v1"),
        at("api.openai.com.", "/v1"),
        at("api.openai.com:8443", "/v1"),
        at("eu.api.openai.com", "/v1"),
        at("api.anthropic.com", "/"),
        at("bedrock-runtime.eu-west-1.amazonaws.com", "/model"),
        at("openrouter.ai", "/"),
        at("openrouter.ai", "/api/v1"),
        at("myres.services.ai.azure.com", "/openai"),
        at("us-central1-aiplatform.googleapis.com", "/v1"),
        at("adb-1.2.azuredatabricks.net", "/serving-endpoints/x"),
    ] {
        let (st, b) = call(&e.app, "POST", "/api/egress/manifest/request", Some(ROOT), Some(json!({ "entry": x }))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{} {:?}: {b}", x.host, x.allowed_path_prefixes);
        assert!(b.contains(PROVIDER_TEXT), "{b}");
        let (st, b) = call(&e.app, "POST", "/api/egress/manifest", Some(ROOT), Some(json!({ "entry": x, "approval_id": "none" }))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "register {}: {b}", x.host);
    }
    for x in [
        at("notopenai.com", "/v1"),
        at("api.openai.com.example.org", "/v1"),
        at("openrouter.ai", "/docs"),
        at("openrouter.ai", "/apis"),
        at("myres.services.ai.azure.com", "/speechtotext"),
        at("us-central1-aiplatform.googleapis.com", "/v1/projects/p/locations/l/datasets"),
        at("adb-1.2.azuredatabricks.net", "/api/2.0/clusters"),
    ] {
        let (st, b) = call(&e.app, "POST", "/api/egress/manifest/request", Some(ROOT), Some(json!({ "entry": x }))).await;
        assert_eq!(st, StatusCode::CREATED, "{} {:?}: {b}", x.host, x.allowed_path_prefixes);
    }
}

#[tokio::test]
async fn an_earlier_entry_for_a_model_provider_is_listed_but_not_used() {
    let e = env();
    let sid = session(&e.db, "api_ok");
    store(&e.db, &entry("api.openai.com"));
    let reads = AtomicUsize::new(0);
    // A private answer: nothing could leave this computer either way.
    let resolver = FakeResolver { answers: vec!["10.0.0.1".parse().unwrap()], calls: AtomicUsize::new(0) };
    let secret = |_: &str| {
        reads.fetch_add(1, Ordering::SeqCst);
        Some(SECRET.to_string())
    };
    let env = ProxyEnv { db: &e.db, gateway_port: GATEWAY_PORT, resolver: &resolver, secret: &secret };
    let req = EgressProxyRequest {
        session_id: sid,
        manifest_id: "api".into(),
        method: "GET".into(),
        url: "https://api.openai.com/v1/models".into(),
        body: None,
        content_type: None,
    };
    let (st, msg) = proxy(&env, &owner(), &req).await.unwrap_err();
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(msg, PROVIDER_TEXT);
    assert_eq!((reads.load(Ordering::SeqCst), resolver.calls.load(Ordering::SeqCst)), (0, 0));
    let audit = serde_json::to_string(&e.db.list_audit_log().unwrap()).unwrap();
    assert!(audit.contains(PROVIDER_TEXT) && audit.contains("denied"), "{audit}");

    let (st, b) = call(&e.app, "GET", "/api/egress/manifest", Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK);
    let row = &j(&b)["entries"][0];
    assert_eq!(row["entry"]["host"], "api.openai.com");
    assert!(row["note"].as_str().unwrap_or("").contains("isn't used"), "{b}");
}

/// What a stand-in engine says about itself and its models.
#[derive(Clone, Copy)]
enum Kind {
    Ollama,
    Plain,
    /// Needs a login, so the version question gets a 401.
    Login,
    /// The version question gets a server error.
    Unsure,
}

async fn engine(kind: Kind) -> (SocketAddr, Seen) {
    stand_in(true, move |req| {
        let line = req.lines().next().unwrap_or("");
        if line.starts_with("GET /api/version ") {
            return match kind {
                Kind::Ollama => http_ok(r#"{"version":"0.40.0"}"#, ""),
                Kind::Plain => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                Kind::Login => "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                Kind::Unsure => "HTTP/1.1 500 Oops\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            };
        }
        if line.starts_with("POST /api/show ") {
            return http_ok(
                if req.contains("copy-of-remote") { r#"{"remote_host":"https://cloud.invalid"}"# } else { "{}" },
                "",
            );
        }
        http_ok("done", "")
    })
    .await
}

struct Loop {
    env: Env,
    token: String,
    session: String,
    addr: SocketAddr,
    seen: Seen,
}

impl Loop {
    async fn new(kind: Kind, class: &str) -> Loop {
        let env = env();
        let session = session(&env.db, class);
        let token = agent(&env.app, "alpha", &session, &["egress.proxy"]).await;
        let (addr, seen) = engine(kind).await;
        let mut x = entry(&addr.to_string());
        x.allowed_path_prefixes = vec!["/".into()];
        store(&env.db, &x);
        env.vault.set_key("egress:demo", SECRET.into());
        Loop { env, token, session, addr, seen }
    }

    async fn post(&self, path: &str, body: &str) -> (StatusCode, String) {
        let url = format!("http://{}{}", self.addr, path);
        let b = json!({ "session_id": self.session, "manifest_id": "api", "method": "POST", "url": url, "body": body, "content_type": "application/json" });
        call(&self.env.app, "POST", "/api/egress/proxy", Some(&self.token), Some(b)).await
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }

    /// Refused with `text`, and the stand-in saw only questions: no key, no
    /// request for the path itself, none of the body's other text.
    async fn refused(&self, path: &str, body: &str, text: &str) {
        let (st, b) = self.post(path, body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path} {body}: {b}");
        assert!(b.contains(text), "{path} {body}: {b}");
        for r in self.take() {
            let line = r.lines().next().unwrap_or("");
            let question = (line.starts_with("GET ") && line.contains("/api/version ")) || (line.starts_with("POST ") && line.contains("/api/show "));
            assert!(question, "{path} {body} sent: {r}");
            let low = r.to_ascii_lowercase();
            assert!(!low.contains("authorization") && !r.contains(SECRET), "key sent: {r}");
            assert!(!r.contains("PROMPTTEXT"), "request text sent: {r}");
        }
    }

    /// Sent: the request itself arrived, with the key.
    async fn sent(&self, path: &str, body: &str) {
        let (st, b) = self.post(path, body).await;
        assert_eq!(st, StatusCode::OK, "{path} {body}: {b}");
        let seen = self.take();
        let last = seen.last().unwrap();
        assert!(last.starts_with(&format!("POST {path} ")), "{seen:?}");
        assert!(last.contains(SECRET), "{last}");
        for r in &seen[..seen.len() - 1] {
            assert!(!r.contains(SECRET) && !r.contains("PROMPTTEXT"), "{r}");
        }
    }
}

#[tokio::test]
async fn a_model_behind_loopback_has_to_run_here_in_every_class() {
    let l = Loop::new(Kind::Ollama, "api_ok").await;
    for body in [
        r#"{"model":"llama3:cloud","prompt":"PROMPTTEXT"}"#,
        r#"{"Model":"llama3:cloud"}"#,
        r#"{"name":"llama3:120b-cloud"}"#,
        r#"{"model":"llama3:cloud","model":"llama3"}"#,
        r#"{"model":"llama3","MODEL":"llama3:cloud"}"#,
        r#"{"mod\u0065l":"llama3:cloud"}"#,
        r#"{"model":"copy-of-remote","prompt":"PROMPTTEXT"}"#,
    ] {
        l.refused("/api/chat", body, FORWARDED_TEXT).await;
    }
    l.refused("/v1/chat/completions", r#"{"model":"copy-of-remote"}"#, FORWARDED_TEXT).await;
    l.refused("/api/pull", r#"{"name":"llama3:cloud"}"#, FORWARDED_TEXT).await;
    for body in [r#"{"model":7}"#, r#"{"model":null}"#, r#"{"name":["a"]}"#, r#"{"model":"a","name":"b","Model":"c","Name":"d","MODEL":"e"}"#] {
        l.refused("/api/chat", body, UNCHECKED_TEXT).await;
    }
    for body in ["PROMPTTEXT", "[1]", r#"{"model":"llama3""#, r#"{"model":"llama3"} more"#] {
        l.refused("/api/generate", body, UNCHECKED_TEXT).await;
    }
    l.refused("/v1/anything", r#"{"model":"llama3:cloud"} more"#, UNCHECKED_TEXT).await;
    l.refused("/v1//Anything/", "\u{feff} {\"model\":\"llama3:cloud\"", UNCHECKED_TEXT).await;
    l.refused("//API//Chat/", "PROMPTTEXT", UNCHECKED_TEXT).await;
    let audit = serde_json::to_string(&l.env.db.list_audit_log().unwrap()).unwrap();
    assert!(audit.contains("denied") && !audit.contains("PROMPTTEXT") && !audit.contains("llama3"), "{audit}");

    l.sent("/api/chat", r#"{"model":"llama3","prompt":"PROMPTTEXT"}"#).await;
    l.sent("/api/pull", r#"{"name":"llama3"}"#).await;
}

#[tokio::test]
async fn local_only_keeps_ollama_to_routes_that_stay_here() {
    for class in ["fleet", "self_hosted"] {
        let l = Loop::new(Kind::Ollama, class).await;
        let why = super::super::loopback::route_refusal_for(crate::privacy::Cause::Own { of: crate::privacy::Of::Chat, level: class }, false);
        for path in ["/api/pull", "/api/web_search", "/v1/messages"] {
            l.refused(path, r#"{"q":"PROMPTTEXT"}"#, &why).await;
        }
    }
    let l = Loop::new(Kind::Ollama, "local_only").await;
    for path in ["/api/pull", "/api/push", "/api/create", "/api/web_search", "/api/experimental/web_search", "/v1/messages", "/api/unknown", "/other"] {
        l.refused(path, r#"{"q":"PROMPTTEXT"}"#, &local_text()).await;
    }
    for path in ["/api/chat", "/api/generate", "/api/embed", "/api/embeddings", "/api/show", "/v1/chat/completions", "/v1/completions", "/v1/embeddings"] {
        let (st, b) = l.post(path, r#"{"model":"llama3"}"#).await;
        assert_eq!(st, StatusCode::OK, "{path}: {b}");
        assert_eq!(l.take().iter().filter(|r| r.starts_with("GET /api/version ")).count(), 1, "{path}");
    }
    l.refused("/api/chat", r#"{"model":"copy-of-remote"}"#, FORWARDED_TEXT).await;

    let other = Loop::new(Kind::Plain, "local_only").await;
    other.sent("/api/push", r#"{"q":"x"}"#).await;
    other.sent("/items", "plain words").await;

    let unsure = Loop::new(Kind::Unsure, "local_only").await;
    unsure.refused("/api/chat", r#"{"model":"llama3"}"#, UNCHECKED_TEXT).await;
    unsure.refused("/api/pull", "{}", UNCHECKED_TEXT).await;
}

#[tokio::test]
async fn a_service_with_a_login_works_except_on_engine_routes() {
    let l = Loop::new(Kind::Login, "local_only").await;
    l.sent("/api/services", r#"{"entity":"light"}"#).await;
    l.sent("/items", "plain words").await;
    for path in ["/api/push", "/api/pull", "/api/create", "/api/blobs/sha256:1", "/api/experimental/web_search", "/api/web_fetch", "/API//Push/"] {
        l.refused(path, "{}", UNCHECKED_TEXT).await;
    }
    l.refused("/v1/chat/completions", r#"{"model":"llama3"}"#, UNCHECKED_TEXT).await;
    l.refused("/api/chat", r#"{"model":"llama3"}"#, UNCHECKED_TEXT).await;
}

#[tokio::test]
async fn paths_and_bodies_are_judged_in_normal_form() {
    let l = Loop::new(Kind::Ollama, "local_only").await;
    l.refused("/API//Pull/", "{}", &local_text()).await;
    l.refused("/api/balance", "{}", &local_text()).await;
    let url = format!("http://{}/api/balance", l.addr);
    let (st, b) = proxy_call(&l.env.app, &l.token, &l.session, "GET", &url, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{b}");
    l.take();
    let (st, b) = l.post("/Api//Chat/", r#"{"model":"llama3"}"#).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    l.take();
}

/// Answers `status` to everything but the lamp.
async fn login_service(status: u16) -> (SocketAddr, Seen) {
    stand_in(true, move |req| {
        if req.starts_with("POST /api/services/light ") {
            return http_ok("on", "");
        }
        format!("HTTP/1.1 {status} No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    })
    .await
}

#[tokio::test]
async fn a_name_in_another_services_body_is_its_own() {
    for status in [401, 403] {
        for class in ["api_ok", "local_only"] {
            let mut l = Loop::new(Kind::Plain, class).await;
            (l.addr, l.seen) = login_service(status).await;
            let mut x = entry(&l.addr.to_string());
            x.allowed_path_prefixes = vec!["/".into()];
            store(&l.env.db, &x);
            l.sent("/api/services/light", r#"{"name":"Kitchen lamp"}"#).await;
            for path in ["/v1/chat/completions", "/ollama/api/chat"] {
                l.refused(path, r#"{"model":"llama3"}"#, UNCHECKED_TEXT).await;
            }
        }
    }
}

#[tokio::test]
async fn an_ollama_gets_only_routes_it_is_known_to_have() {
    let l = Loop::new(Kind::Ollama, "api_ok").await;
    for path in [
        "/api/codex/v1/responses",
        "/api/codex/responses",
        "/api/codex/v1/api/chat",
        "/api/me",
        "/api/usage",
        "/api/web_search",
        "/api/experimental/web_fetch",
        "/api/services/light",
        "/api/pull/v1",
        "/v1/api/pull",
        "/v1/things",
        "/items",
    ] {
        l.refused(path, r#"{"q":"PROMPTTEXT"}"#, UNKNOWN_TEXT).await;
    }
    for path in ["/api/pull", "/api/push", "/api/create", "/api/copy", "/api/delete", "/api/blobs/sha256:1", "/v1/responses", "/v1/messages"] {
        l.sent(path, r#"{"q":"x"}"#).await;
    }
    l.refused("/v1/messages", r#"{"model":"copy-of-remote"}"#, FORWARDED_TEXT).await;

    let unsure = Loop::new(Kind::Unsure, "api_ok").await;
    for path in ["/api/codex/responses", "/api/codex/v1/api/chat"] {
        unsure.refused(path, r#"{"q":"x"}"#, UNCHECKED_TEXT).await;
    }
    let other = Loop::new(Kind::Plain, "api_ok").await;
    other.sent("/api/codex/responses", r#"{"q":"x"}"#).await;
}

#[tokio::test]
async fn a_model_named_in_the_path_is_checked() {
    for class in ["api_ok", "local_only"] {
        let l = Loop::new(Kind::Ollama, class).await;
        let get = |path: &str| format!("http://{}{}", l.addr, path);
        for path in ["/v1/models/any:cloud?q=1", "/v1/models/Any:120b-cloud", "/v1/models/copy-of-remote", "/V1//Models/copy-of-remote/"] {
            let (st, b) = proxy_call(&l.env.app, &l.token, &l.session, "GET", &get(path), None).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{class} {path}: {b}");
            assert!(b.contains(FORWARDED_TEXT), "{class} {path}: {b}");
            for r in l.take() {
                assert!(r.starts_with("GET /api/version ") || r.starts_with("POST /api/show "), "{class} {path} sent: {r}");
                assert!(!r.contains(SECRET), "{r}");
            }
        }
        for path in ["/v1/models", "/v1/models/llama3", "/v1/models/api"] {
            let (st, b) = proxy_call(&l.env.app, &l.token, &l.session, "GET", &get(path), None).await;
            assert_eq!(st, StatusCode::OK, "{class} {path}: {b}");
            assert!(l.take().last().unwrap().starts_with(&format!("GET {path} ")));
        }
        let unsure = Loop::new(Kind::Unsure, class).await;
        let url = format!("http://{}/v1/models/any:cloud", unsure.addr);
        let (st, b) = proxy_call(&unsure.env.app, &unsure.token, &unsure.session, "GET", &url, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{b}");
        assert!(b.contains(UNCHECKED_TEXT), "{b}");
        assert!(unsure.take().iter().all(|r| !r.contains(SECRET)));
    }
}

#[tokio::test]
async fn an_ollama_mounted_under_a_prefix_is_found() {
    // The mount point may itself have "api" or "v1" in it.
    for prefix in ["/ollama", "/api/ollama", "/v1/engines/api"] {
        let mut l = Loop::new(Kind::Plain, "local_only").await;
        (l.addr, l.seen) = stand_in(true, move |req| {
            if req.starts_with(&format!("GET {prefix}/api/version ")) {
                return http_ok(r#"{"version":"0.40.0"}"#, "");
            }
            if req.starts_with(&format!("POST {prefix}/api/show ")) {
                return http_ok("{}", "");
            }
            if req.starts_with(&format!("POST {prefix}/api/chat ")) {
                return http_ok("done", "");
            }
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
        })
        .await;
        let mut x = entry(&l.addr.to_string());
        x.allowed_path_prefixes = vec!["/".into()];
        store(&l.env.db, &x);
        l.sent(&format!("{prefix}/api/chat"), r#"{"model":"llama3"}"#).await;
        l.refused(&format!("{prefix}/api/web_search"), r#"{"q":"PROMPTTEXT"}"#, &local_text()).await;
    }
}

/// `/api/codex` under a mount point: the server is found at that mount
/// point, whatever follows in the path.
#[tokio::test]
async fn an_ollama_under_a_prefix_gets_no_codex_route() {
    for class in ["api_ok", "local_only"] {
        let mut l = Loop::new(Kind::Plain, class).await;
        (l.addr, l.seen) = stand_in(true, |req| {
            if req.starts_with("GET /x/api/version ") {
                return http_ok(r#"{"version":"0.40.0"}"#, "");
            }
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
        })
        .await;
        let mut x = entry(&l.addr.to_string());
        x.allowed_path_prefixes = vec!["/".into()];
        store(&l.env.db, &x);
        let local = local_text();
        let text = if class == "local_only" { local.as_str() } else { UNKNOWN_TEXT };
        for (method, path, body) in [
            ("POST", "/x/api/codex/v1/images/generations", Some(r#"{"prompt":"PROMPTTEXT"}"#)),
            ("GET", "/x/api/codex/v1/models?q=words", None),
            ("POST", "/x//api/codex/v1/moderations", Some(r#"{"input":"PROMPTTEXT"}"#)),
        ] {
            let url = format!("http://{}{}", l.addr, path);
            let (st, b) = proxy_call(&l.env.app, &l.token, &l.session, method, &url, body).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{class} {path}: {b}");
            assert!(b.contains(text), "{class} {path}: {b}");
            let seen = l.take();
            assert!(!seen.is_empty() && seen.iter().all(|r| r.contains("/api/version ") && !r.contains(SECRET)), "{seen:?}");
        }
    }
}

/// A server that gives no answer to the version question isn't taken to be
/// something other than Ollama.
#[tokio::test]
async fn a_server_that_never_answers_the_version_question_gets_no_model_route() {
    let mut l = Loop::new(Kind::Plain, "local_only").await;
    (l.addr, l.seen) = stand_in(true, |req| {
        if req.starts_with("GET /api/version ") {
            return String::new();
        }
        http_ok("done", "")
    })
    .await;
    let mut x = entry(&l.addr.to_string());
    x.allowed_path_prefixes = vec!["/".into()];
    store(&l.env.db, &x);
    l.refused("/v1/moderations", r#"{"input":"PROMPTTEXT"}"#, UNCHECKED_TEXT).await;
}

/// A list as the body goes to a service that is clearly not Ollama.
#[tokio::test]
async fn a_list_body_goes_only_to_a_service_that_is_not_ollama() {
    let plain = Loop::new(Kind::Plain, "local_only").await;
    plain.sent("/v1/batch", r#"[{"id":"a"},{"id":"b"}]"#).await;
    plain.refused("/v1/batch", r#"[{"id":"a"}"#, UNCHECKED_TEXT).await;
    plain.refused("/v1/chat/completions", "[1]", UNCHECKED_TEXT).await;
    for kind in [Kind::Ollama, Kind::Unsure, Kind::Login] {
        let l = Loop::new(kind, "local_only").await;
        l.refused("/v1/batch", "[1]", UNCHECKED_TEXT).await;
    }
}

/// The key is read only after the loopback rules have passed.
#[tokio::test]
async fn a_loopback_refusal_reads_no_key() {
    let l = Loop::new(Kind::Ollama, "local_only").await;
    let reads = AtomicUsize::new(0);
    let secret = |_: &str| {
        reads.fetch_add(1, Ordering::SeqCst);
        Some(SECRET.to_string())
    };
    let env = ProxyEnv { db: &l.env.db, gateway_port: GATEWAY_PORT, resolver: &net::SystemResolver, secret: &secret };
    for (path, body) in [("/api/pull", "{}"), ("/api/chat", r#"{"model":"llama3:cloud"}"#)] {
        let req = EgressProxyRequest {
            session_id: l.session.clone(),
            manifest_id: "api".into(),
            method: "POST".into(),
            url: format!("http://{}{}", l.addr, path),
            body: Some(body.into()),
            content_type: Some("application/json".into()),
        };
        let (st, _) = proxy(&env, &owner(), &req).await.unwrap_err();
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(reads.load(Ordering::SeqCst), 0, "{path}");
    }
}

#[tokio::test]
async fn an_address_saved_for_a_small_job_model_counts_as_a_providers() {
    let e = env();
    let allowed = at("llm.example.test:8443", "/v1");
    let (st, b) = call(&e.app, "POST", "/api/egress/manifest/request", Some(ROOT), Some(json!({ "entry": allowed }))).await;
    assert_eq!(st, StatusCode::CREATED, "{b}");
    crate::spend::slots::set(&e.db, "draft", "openai_compat", "m", Some("https://LLM.example.test.:8443/v1"), "owner").unwrap();
    for x in [allowed.clone(), at("llm.example.test:8443", "/"), at("llm.example.test:8443", "/v1/chat")] {
        let (st, b) = call(&e.app, "POST", "/api/egress/manifest/request", Some(ROOT), Some(json!({ "entry": x }))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{:?}: {b}", x.allowed_path_prefixes);
        assert!(b.contains(PROVIDER_TEXT), "{b}");
    }
    for x in [at("llm.example.test:8443", "/files"), at("llm.example.test", "/v1"), at("other.example.test:8443", "/v1")] {
        let (st, b) = call(&e.app, "POST", "/api/egress/manifest/request", Some(ROOT), Some(json!({ "entry": x }))).await;
        assert_eq!(st, StatusCode::CREATED, "{} {:?}: {b}", x.host, x.allowed_path_prefixes);
    }

    let sid = session(&e.db, "api_ok");
    store(&e.db, &allowed);
    let resolver = FakeResolver { answers: vec!["10.0.0.1".parse().unwrap()], calls: AtomicUsize::new(0) };
    let secret = |_: &str| Some(SECRET.to_string());
    let env = ProxyEnv { db: &e.db, gateway_port: GATEWAY_PORT, resolver: &resolver, secret: &secret };
    let req = EgressProxyRequest {
        session_id: sid,
        manifest_id: "api".into(),
        method: "GET".into(),
        url: "https://llm.example.test:8443/v1/models".into(),
        body: None,
        content_type: None,
    };
    let (_, msg) = proxy(&env, &owner(), &req).await.unwrap_err();
    assert_eq!(msg, PROVIDER_TEXT);

    // The same for an address saved under any other label.
    for (provider, address, host) in [
        ("claude", "https://gw.example.test/v1", "gw.example.test"),
        ("ollama", "http://engine.example.test:8444", "engine.example.test:8444"),
    ] {
        crate::spend::slots::set(&e.db, "draft", provider, "m", Some(address), "owner").unwrap();
        let (st, b) = call(&e.app, "POST", "/api/egress/manifest/request", Some(ROOT), Some(json!({ "entry": at(host, "/v1") }))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{provider}: {b}");
        assert!(b.contains(PROVIDER_TEXT), "{b}");
    }
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_ollama_gets_no_unlisted_route_whatever_the_request_looks_like() {
    for class in ["api_ok", "local_only"] {
        let l = Loop::new(Kind::Ollama, class).await;
        let local = super::super::loopback::route_refusal(own_level());
        let text = if class == "local_only" { local.as_str() } else { UNKNOWN_TEXT };
        let reads = AtomicUsize::new(0);
        let secret = |_: &str| {
            reads.fetch_add(1, Ordering::SeqCst);
            Some(SECRET.to_string())
        };
        let env = ProxyEnv { db: &l.env.db, gateway_port: GATEWAY_PORT, resolver: &net::SystemResolver, secret: &secret };
        for (method, path, body) in [
            ("POST", "/items", None),
            ("POST", "/items", Some("plain words")),
            ("GET", "/items", None),
            ("GET", "/v1/things", None),
            ("POST", "/v1/things", None),
        ] {
            let req = EgressProxyRequest {
                session_id: l.session.clone(),
                manifest_id: "api".into(),
                method: method.into(),
                url: format!("http://{}{}", l.addr, path),
                body: body.map(str::to_string),
                content_type: body.map(|_| "text/plain".to_string()),
            };
            let (st, msg) = proxy(&env, &owner(), &req).await.unwrap_err();
            assert_eq!(st, StatusCode::FORBIDDEN, "{class} {method} {path}");
            assert_eq!(msg, text, "{class} {method} {path} {body:?}");
            assert!(l.take().iter().all(|r| r.starts_with("GET /api/version ")), "{path}");
        }
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }
}

/// Airplane Mode or the Local Only lock turned on while the key is read, after
/// the first look: the request is looked at again and not sent. Turned on
/// before, it is refused at the first look, for this computer and for any other.
#[tokio::test]
async fn airplane_mode_is_asked_again_before_the_proxy_sends() {
    use super::super::loopback;
    use crate::privacy::Cause;
    for (key, cause) in [
        (crate::privacy::AIRPLANE_SETTING_KEY, Cause::Airplane { unreadable: false }),
        (crate::privacy::LOCK_SETTING_KEY, Cause::Setting { unreadable: false, airplane_too: false, own_too: None }),
    ] {
        asked_again(key, &loopback::route_refusal(cause), &loopback::host_refusal(cause, true)).await;
    }
}

async fn asked_again(key: &'static str, refusal: &str, away_refusal: &str) {
    let e = env();
    let sid = session(&e.db, "api_ok");
    let (addr, seen) = engine(Kind::Ollama).await;
    store(&e.db, &at(&addr.to_string(), "/api"));
    store_as(&e.db, "away", &entry("api.example.test"));
    let on = |db: &Database| {
        db.set_setting(key, &json!({ "enabled": true }), true).unwrap();
    };
    let db = e.db.clone();
    let secret = move |_: &str| {
        on(&db);
        Some(SECRET.to_string())
    };
    let env = ProxyEnv { db: &e.db, gateway_port: GATEWAY_PORT, resolver: &net::SystemResolver, secret: &secret };
    let pull = EgressProxyRequest {
        session_id: sid.clone(),
        manifest_id: "api".into(),
        method: "POST".into(),
        url: format!("http://{addr}/api/pull"),
        body: Some(r#"{"model":"m"}"#.into()),
        content_type: Some("application/json".into()),
    };
    let (st, msg) = proxy(&env, &owner(), &pull).await.unwrap_err();
    assert_eq!((st, msg.as_str()), (StatusCode::FORBIDDEN, refusal));
    let sent = || seen.lock().unwrap().iter().any(|r| r.starts_with("POST /api/pull "));
    assert!(!sent(), "the request was sent");

    // Now it is on from the start.
    let (st, msg) = proxy(&env, &owner(), &pull).await.unwrap_err();
    assert_eq!((st, msg.as_str()), (StatusCode::FORBIDDEN, refusal));
    assert!(!sent());
    let resolver = FakeResolver { answers: vec!["10.0.0.1".parse().unwrap()], calls: AtomicUsize::new(0) };
    let env = ProxyEnv { db: &e.db, gateway_port: GATEWAY_PORT, resolver: &resolver, secret: &secret };
    let away = EgressProxyRequest {
        session_id: sid,
        manifest_id: "away".into(),
        method: "GET".into(),
        url: "https://api.example.test/v1/x".into(),
        body: None,
        content_type: None,
    };
    let (st, msg) = proxy(&env, &owner(), &away).await.unwrap_err();
    assert_eq!((st, msg.as_str()), (StatusCode::FORBIDDEN, away_refusal));
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 0);
}

fn store_as(db: &Database, id: &str, x: &EgressManifestEntry) {
    let mut x = x.clone();
    x.id = id.into();
    store(db, &x);
}

/// A read with nothing in it may go on when the server can't be told. The
/// version question carries none of its path.
#[tokio::test]
async fn a_plain_read_goes_on_when_the_server_cannot_be_told() {
    let l = Loop::new(Kind::Unsure, "local_only").await;
    for path in ["/items", "/v1/models"] {
        let url = format!("http://{}{}", l.addr, path);
        let (st, b) = proxy_call(&l.env.app, &l.token, &l.session, "GET", &url, None).await;
        assert_eq!(st, StatusCode::OK, "{path}: {b}");
        let seen = l.take();
        assert!(seen.iter().any(|r| r.starts_with("GET /api/version ")), "{seen:?}");
        assert!(!seen.iter().any(|r| r.contains("items/api/version")), "{seen:?}");
    }
}
