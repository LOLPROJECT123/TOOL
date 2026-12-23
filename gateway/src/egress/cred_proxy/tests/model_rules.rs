//! Model providers' hosts stay with the providers, and a model behind a
//! loopback address has to run on this computer. Stand-ins on loopback only.

use super::*;

const PROVIDER_TEXT: &str = "This address belongs to an AI model provider. Add it under providers instead, so your spending limits count it.";
const LOCAL_TEXT: &str = "Local Only is on for this chat, and this request could leave your computer.";
const FORWARDED_TEXT: &str = "This Ollama model runs on another company's computer";
const UNCHECKED_TEXT: &str = "TOOL could not check where this model runs, so nothing was sent.";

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
    server(move |req| {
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
    let l = Loop::new(Kind::Ollama, "local_only").await;
    for path in ["/api/pull", "/api/push", "/api/create", "/api/web_search", "/api/experimental/web_search", "/v1/messages", "/api/unknown", "/other"] {
        l.refused(path, r#"{"q":"PROMPTTEXT"}"#, LOCAL_TEXT).await;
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
    l.refused("/API//Pull/", "{}", LOCAL_TEXT).await;
    l.refused("/api/balance", "{}", LOCAL_TEXT).await;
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
    server(move |req| {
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
async fn an_ollama_is_asked_about_a_model_on_any_path() {
    let l = Loop::new(Kind::Ollama, "api_ok").await;
    l.refused("/api/services/light", r#"{"Model":"llama3:cloud"}"#, FORWARDED_TEXT).await;
    l.refused("/items", r#"{"Model":"copy-of-remote"}"#, FORWARDED_TEXT).await;
}
