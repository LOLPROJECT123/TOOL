//! Airplane Mode through the real router. Every server here is a stand-in on
//! this computer; one of them answers under another computer's name.

use super::*;
use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

const ROOT: &str = "rootAIRPLANEtoken0123456789abcdef012345";
const PAID: &str = "airplane-paid";

struct Env {
    state: AppState,
    app: Router,
    /// Connections made to the stand-in.
    hits: Arc<AtomicUsize>,
    base: String,
    /// What came to the stand-in.
    seen: Seen,
    _dir: crate::test_folders::Folder,
}

thread_local! {
    static SEARXNG: std::cell::RefCell<Option<String>> = Default::default();
}

/// The search handler's addresses, with this test's SearXNG stand-in.
pub(super) fn searxng_or(endpoints: crate::search::SearchEndpoints) -> crate::search::SearchEndpoints {
    match SEARXNG.with_borrow(Clone::clone) {
        Some(url) => crate::search::SearchEndpoints { searxng: Some(url), ..endpoints },
        None => endpoints,
    }
}

type Seen = Arc<std::sync::Mutex<Vec<String>>>;

/// An OpenAI-style stand-in that counts every connection and keeps what came.
async fn stand_in() -> (String, Arc<AtomicUsize>, Seen) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    let seen: Seen = Default::default();
    let kept = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            counted.fetch_add(1, Ordering::SeqCst);
            let kept = kept.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(split) = text.find("\r\n\r\n") {
                        let len = text[..split]
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                            .unwrap_or(0);
                        if buf.len() >= split + 4 + len {
                            break;
                        }
                    }
                }
                kept.lock().unwrap().push(String::from_utf8_lossy(&buf).to_string());
                let body = json!({
                    "choices": [ { "message": { "role": "assistant", "content": "from the stand-in" } } ],
                    "usage": { "prompt_tokens": 2, "completion_tokens": 2 }
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (base, hits, seen)
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let vault = SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
    vault.set_key("openai", "sk-test-not-real".into());
    let state = AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault,
        warm_pool: WarmPool::new(1),
        discovery: Arc::new(RwLock::new(None)),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: FleetState::default(),
        agents: AgentState::default(),
        messaging: MessagingState::default(),
        blackboard: BlackboardState::default(),
        offline: OfflineState::default(),
        engine: crate::harness_engine::EngineRuntimeState::default(),
        ecosystem: crate::local_engines::EcosystemState::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    };
    let (base, hits, seen) = stand_in().await;
    SEARXNG.set(Some(base.trim_end_matches("/v1").to_string()));
    crate::providers::set_test_base_url(PAID, Some(base.clone()));
    let price = crate::spend::prices::PriceRow {
        provider: "openai".into(),
        model_pattern: PAID.into(),
        match_kind: "exact".into(),
        input_per_m: 1.0,
        output_per_m: 2.0,
        cache_read_per_m: None,
        cache_write_per_m: None,
        source: "test".into(),
        effective_from: "2026-01-01".into(),
        expires_on: "2099-01-01".into(),
    };
    crate::spend::prices::upsert(&state.db, price).unwrap();
    state.db.set_setting(crate::model_picker::ALLOW_PAID_KEY, &json!(true), true).unwrap();
    Env { _dir: dir.into(), app: build_router(state.clone()), state, hits, base, seen }
}

async fn call(e: &Env, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, String) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = e.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn airplane(e: &Env, on: bool) {
    let (st, body) = call(e, "PUT", "/api/settings/airplane-mode", ROOT, Some(json!({ "enabled": on }))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["enabled"], on);
}

async fn lock_status(e: &Env) -> Value {
    let (st, body) = call(e, "GET", "/api/settings/local-only", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn chat(e: &Env, provider: &str, model: &str) -> String {
    e.state.db.create_session("c", "api_ok", model, provider, "Auto", "Simple", "native").unwrap().id
}

/// The other computer: the stand-in under a name that is not this one.
fn other_computer(e: &Env) -> String {
    crate::providers::net::test_names::set("airplane-box.local", &[&["127.0.0.1"]]);
    e.base.replace("127.0.0.1", "airplane-box.local")
}

/// Every way in: (name, address, body).
fn ways(e: &Env) -> Vec<(&'static str, String, Value)> {
    ways_at(e, "api_ok")
}

/// The same, with `level` as the level of each chat and request.
fn ways_at(e: &Env, level: &str) -> Vec<(&'static str, String, Value)> {
    let chat = |e: &Env, provider: &str, model: &str| {
        e.state.db.create_session("c", level, model, provider, "Auto", "Simple", "native").unwrap().id
    };
    let bot = e
        .state
        .superbot
        .create_bot("Paid", "help", None, None, None, Some("openai"), Some(PAID), None)
        .unwrap();
    let paid = json!({ "text": "hi", "privacy_class": level });
    let lan = json!({ "text": "hi", "privacy_class": level, "provider": "ollama", "model_id": "m",
        "endpoint": other_computer(e) });
    vec![
        ("chat", format!("/api/sessions/{}/messages", chat(e, "openai", PAID)), paid.clone()),
        ("stream", format!("/api/sessions/{}/messages/stream", chat(e, "openai", PAID)), paid),
        ("chat to another computer", format!("/api/sessions/{}/messages", chat(e, "ollama", "m")), lan.clone()),
        ("stream to another computer", format!("/api/sessions/{}/messages/stream", chat(e, "ollama", "m")), lan),
        ("v1", "/v1/chat/completions".into(),
            json!({ "model": PAID, "provider": "openai", "privacy_class": level, "messages": [{ "role": "user", "content": "hi" }] })),
        ("bot", format!("/api/bots/{}/messages", bot.id), json!({ "content": "hi" })),
        ("temporary chat", "/api/temp-chat/reply".into(),
            json!({ "provider": "openai", "model_id": PAID, "privacy_class": level, "allow_paid": true,
                "messages": [{ "role": "user", "content": "hi" }] })),
        ("team", "/api/teams/run".into(),
            json!({ "task": "t", "strategy": "solo", "privacy_class": level,
                "participants": [{ "id": "p1", "display_name": "P1", "provider": "openai",
                    "model_id": PAID, "role": "implementer", "muted": false }] })),
        ("cascade", "/api/cascade/solve".into(),
            json!({ "prompt": "p", "test_code": "", "fast_provider": "openai", "fast_model": PAID, "privacy_class": level })),
        ("council", "/api/council/sessions".into(),
            json!({ "submission": "fn a() {}", "privacy_class": level, "allow_paid": true,
                "reviewers": [reviewer(), reviewer(), reviewer()] })),
        ("side question", "/api/btw/ask".into(),
            json!({ "session_id": chat(e, "openai", PAID), "question": "what now?", "provider": "openai",
                "model_id": PAID, "allow_paid": true })),
        // A model on your network is not paid: the level is what keeps it out.
        ("temporary chat to another computer", "/api/temp-chat/reply".into(),
            json!({ "provider": "ollama", "model_id": "m", "endpoint": other_computer(e), "privacy_class": level,
                "messages": [{ "role": "user", "content": "hi" }] })),
        ("side question to another computer", "/api/btw/ask".into(),
            json!({ "session_id": chat(e, "ollama", "m"), "question": "what now?", "provider": "ollama",
                "model_id": "m", "endpoint": other_computer(e), "privacy_class": level })),
        ("web search", "/api/search/cited".into(),
            json!({ "query": "rust", "channel": "local_searxng_loopback" })),
    ]
}

fn reviewer() -> Value {
    json!({ "provider": "openai", "model_id": PAID })
}

/// A Local Only note of a chat that is also sent wider is not taken into the
/// history while Airplane Mode holds every send to this computer: that history
/// may leave later.
#[tokio::test]
async fn an_api_ok_chat_takes_in_no_local_only_notes_while_on() {
    let e = env().await;
    let sid = chat(&e, "ollama", "m");
    let say = |class: &str| json!({ "text": "hi", "endpoint": e.base, "privacy_class": class });
    let send = format!("/api/sessions/{sid}/messages");
    let (st, out) = call(&e, "POST", &send, ROOT, Some(say("local_only"))).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let note = json!({ "content": "ZZLOCALNOTE", "session_id": sid });
    let (st, out) = call(&e, "POST", "/api/memory/curated/propose", ROOT, Some(note)).await;
    assert!(st.is_success(), "{out}");
    let id = serde_json::from_str::<Value>(&out).unwrap()["id"].as_str().unwrap().to_string();
    let yes = json!({ "approve": true, "scope": "this_chat" });
    let (st, out) = call(&e, "POST", &format!("/api/memory/curated/{id}/decide"), ROOT, Some(yes)).await;
    assert_eq!(st, StatusCode::OK, "{out}");

    let took = |e: &Env| e.seen.lock().unwrap().drain(..).any(|r| r.contains("ZZLOCALNOTE"));
    airplane(&e, true).await;
    for uri in [send.clone(), format!("{send}/stream")] {
        took(&e);
        let before = e.hits.load(Ordering::SeqCst);
        call(&e, "POST", &uri, ROOT, Some(say("api_ok"))).await;
        assert!(e.hits.load(Ordering::SeqCst) > before, "{uri} sent nothing");
        assert!(!took(&e), "{uri} took in the note");
    }
    // A request that is Local Only itself still takes it in.
    call(&e, "POST", &send, ROOT, Some(say("local_only"))).await;
    assert!(took(&e));
}

/// The Local Only lock turned on just after the level of a send was read, and
/// off again before it leaves: the request stays api_ok, with no Local Only
/// note in it.
#[tokio::test]
async fn a_switch_during_the_send_lets_no_local_only_note_out() {
    let e = env().await;
    let sid = chat(&e, "ollama", "m");
    let say = |class: &str| json!({ "text": "hi", "endpoint": e.base, "privacy_class": class });
    let send = format!("/api/sessions/{sid}/messages");
    let (st, out) = call(&e, "POST", &send, ROOT, Some(say("local_only"))).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let note = json!({ "content": "ZZLOCALNOTE", "session_id": sid });
    let (st, out) = call(&e, "POST", "/api/memory/curated/propose", ROOT, Some(note)).await;
    assert!(st.is_success(), "{out}");
    let id = serde_json::from_str::<Value>(&out).unwrap()["id"].as_str().unwrap().to_string();
    let yes = json!({ "approve": true, "scope": "this_chat" });
    let (st, out) = call(&e, "POST", &format!("/api/memory/curated/{id}/decide"), ROOT, Some(yes)).await;
    assert_eq!(st, StatusCode::OK, "{out}");

    let lock = |db: &crate::db::Database, on: bool| {
        db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": on }), true).unwrap();
    };
    for uri in [send.clone(), format!("{send}/stream")] {
        e.seen.lock().unwrap().clear();
        let db = e.state.db.clone();
        let turned = std::cell::Cell::new(false);
        crate::privacy::set_test_after_lock_read(Some(Box::new(move || {
            if !turned.replace(true) {
                lock(&db, true);
            }
        })));
        let db = e.state.db.clone();
        crate::providers::set_test_before_send(Some(Box::new(move || lock(&db, false))));
        call(&e, "POST", &uri, ROOT, Some(say("api_ok"))).await;
        crate::privacy::set_test_after_lock_read(None);
        crate::providers::set_test_before_send(None);
        lock(&e.state.db, false);
        assert!(!e.seen.lock().unwrap().iter().any(|r| r.contains("ZZLOCALNOTE")), "{uri} took in the note");
    }
}

/// A chat that is Local Only itself says so, not Airplane Mode.
#[tokio::test]
async fn a_level_that_refuses_by_itself_is_named() {
    let e = env().await;
    airplane(&e, true).await;
    let own = e.state.db.create_session("c", "local_only", PAID, "openai", "Auto", "Simple", "native").unwrap().id;
    let wide = chat(&e, "openai", PAID);
    let say = json!({ "text": "hi" });
    for (sid, airplane_named) in [(own, false), (wide, true)] {
        let (_, out) = call(&e, "POST", &format!("/api/sessions/{sid}/messages"), ROOT, Some(say.clone())).await;
        assert_eq!(out.contains("Airplane Mode"), airplane_named, "{out}");
        assert_eq!(out.contains("is set to Local Only"), !airplane_named, "{out}");
        let ask = json!({ "session_id": sid, "question": "what now?", "provider": "openai", "model_id": PAID, "allow_paid": true });
        let (_, out) = call(&e, "POST", "/api/btw/ask", ROOT, Some(ask)).await;
        assert_eq!(out.contains("Airplane Mode"), airplane_named, "{out}");
    }
    for (class, airplane_named) in [("local_only", false), ("api_ok", true)] {
        let temp = json!({ "provider": "openai", "model_id": PAID, "privacy_class": class, "allow_paid": true,
            "messages": [{ "role": "user", "content": "hi" }] });
        let (_, out) = call(&e, "POST", "/api/temp-chat/reply", ROOT, Some(temp)).await;
        assert_eq!(out.contains("Airplane Mode"), airplane_named, "temporary chat {class}: {out}");
        let council = json!({ "submission": "fn a() {}", "privacy_class": class, "allow_paid": true,
            "reviewers": [reviewer(), reviewer(), reviewer()] });
        let (_, out) = call(&e, "POST", "/api/council/sessions", ROOT, Some(council)).await;
        assert_eq!(out.contains("Airplane Mode"), airplane_named, "council {class}: {out}");
    }
}

/// The same for /v1 and a team run.
#[tokio::test]
async fn a_level_asked_for_is_named_on_the_other_paths_too() {
    let e = env().await;
    airplane(&e, true).await;
    for (class, airplane_named) in [("local_only", false), ("api_ok", true)] {
        let v1 = json!({ "model": PAID, "provider": "openai", "privacy_class": class,
            "messages": [{ "role": "user", "content": "hi" }] });
        let (_, out) = call(&e, "POST", "/v1/chat/completions", ROOT, Some(v1)).await;
        assert_eq!(out.contains("Airplane Mode"), airplane_named, "v1 {class}: {out}");
        let team = json!({ "task": "t", "strategy": "solo", "privacy_class": class,
            "participants": [{ "id": "p1", "display_name": "P1", "provider": "openai",
                "model_id": PAID, "role": "implementer", "muted": false }] });
        let (_, out) = call(&e, "POST", "/api/teams/run", ROOT, Some(team)).await;
        assert_eq!(out.contains("Airplane Mode"), airplane_named, "team {class}: {out}");
    }
}

/// Each way in, under each cause: the refusal names it, and where it is changed.
/// Airplane Mode is never named for what would be refused anyway.
#[tokio::test]
async fn every_path_names_the_cause_and_where() {
    use crate::privacy::{AIRPLANE_PLACE, LOCAL_ONLY_PLACE, LOCK_ENV_VAR};
    // (cause, Airplane Mode, the setting, the environment, the level)
    let causes = [
        ("airplane", true, false, false, "api_ok"),
        ("setting", false, true, false, "api_ok"),
        ("environment", false, false, true, "api_ok"),
        ("both", true, true, false, "api_ok"),
        ("own level", false, false, false, "local_only"),
        ("own level under airplane", true, false, false, "local_only"),
        ("own level under the setting", false, true, false, "local_only"),
        ("own level under the environment", false, false, true, "local_only"),
    ];
    let mut wrong = Vec::new();
    for (cause, air, setting, environment, level) in causes {
        let e = env().await;
        let mut ways = ways_at(&e, level);
        if level == "local_only" {
            // These have no level of their own.
            ways.retain(|w| !["bot", "web search"].contains(&w.0));
        } else {
            ways.push(("downloads", "/api/model-downloads/search".into(), json!({ "text": "tiny" })));
        }
        if cause == "airplane" {
            ways.push(("price list", "/api/pricing/sync".into(), json!({})));
        }
        airplane(&e, air).await;
        e.state.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": setting }), true).unwrap();
        crate::privacy::TEST_ENV_LOCK.set(environment);
        for (name, uri, body) in ways {
            let (_, out) = call(&e, "POST", &uri, ROOT, Some(body)).await;
            let says = |words: &str| out.contains(words);
            let right = match cause {
                "airplane" => says("Airplane Mode is on") && says(AIRPLANE_PLACE) && !says("Local Only is on"),
                "setting" => says("Local Only is on") && says(LOCAL_ONLY_PLACE) && !says("Airplane") && !says("as well"),
                // A temporary chat records nothing: the page sends "Local Only" by itself.
                "own level under the setting" => says("Local Only is on") && says(LOCAL_ONLY_PLACE) && says("is set to Local Only as well") != name.starts_with("temporary chat"),
                "own level under the environment" => says("Local Only is on") && says(LOCK_ENV_VAR) && says("is set to Local Only as well") != name.starts_with("temporary chat"),
                "environment" => says("Local Only is on") && says(LOCK_ENV_VAR) && !says("Airplane"),
                "both" => says("Local Only is on") && says(LOCAL_ONLY_PLACE) && says("Airplane Mode is on as well"),
                _ => says("is set to Local Only") && !says("Airplane") && !says("Local Only is on"),
            };
            if !right {
                wrong.push(format!("{cause} / {name}: {out}"));
            }
        }
        crate::privacy::TEST_ENV_LOCK.set(false);
        assert_eq!(e.hits.load(Ordering::SeqCst), 0, "{cause}: something was sent");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Beside a Local Only switch the page sends "Local Only" by itself: the chat
/// is said to be set so only where that is what it has recorded.
#[tokio::test]
async fn beside_a_local_only_switch_only_a_recorded_level_is_the_chats_own() {
    let e = env().await;
    let recorded = |level: &str| e.state.db.create_session("c", level, PAID, "openai", "Auto", "Simple", "native").unwrap().id;
    for environment in [false, true] {
        e.state.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": !environment }), true).unwrap();
        crate::privacy::TEST_ENV_LOCK.set(environment);
        for (level, as_well) in [("api_ok", false), ("local_only", true)] {
            let sid = recorded(level);
            let say = json!({ "text": "hi", "privacy_class": "local_only" });
            let ask = json!({ "session_id": sid, "question": "what now?", "provider": "openai", "model_id": PAID,
                "privacy_class": "local_only", "allow_paid": true });
            for (uri, body) in [
                (format!("/api/sessions/{sid}/messages"), say.clone()),
                (format!("/api/sessions/{sid}/messages/stream"), say),
                ("/api/btw/ask".to_string(), ask),
            ] {
                let (_, out) = call(&e, "POST", &uri, ROOT, Some(body)).await;
                assert!(out.contains("Local Only is on"), "{level} {uri}: {out}");
                assert_eq!(out.contains("is set to Local Only as well"), as_well, "{level} {uri}: {out}");
            }
        }
        crate::privacy::TEST_ENV_LOCK.set(false);
    }
    assert_eq!(e.hits.load(Ordering::SeqCst), 0);
}

/// A voice setting saved while it is on keeps what was chosen.
#[tokio::test]
async fn saving_a_voice_setting_stores_what_was_chosen() {
    let e = env().await;
    airplane(&e, true).await;
    let chosen = json!({ "enabled": false, "stt_provider_id": "whisper_cpp",
        "tts_provider_id": "windows_sapi_offline", "offline_only": false });
    let (st, out) = call(&e, "PUT", "/api/voice/settings", ROOT, Some(chosen)).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    airplane(&e, false).await;
    let (_, out) = call(&e, "GET", "/api/voice/settings", ROOT, None).await;
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["offline_only"], false, "{out}");
}

#[tokio::test]
async fn nothing_is_sent_while_on_and_everything_works_again_after() {
    let e = env().await;
    let ways = ways(&e);
    airplane(&e, true).await;
    for (name, uri, body) in &ways {
        let (_, out) = call(&e, "POST", uri, ROOT, Some(body.clone())).await;
        assert_eq!(e.hits.load(Ordering::SeqCst), 0, "{name} sent something: {out}");
        assert!(out.contains("Airplane Mode"), "{name} does not say why: {out}");
        assert!(out.contains("Settings → Airplane Mode"), "{name} does not say where it is turned off: {out}");
        assert!(!out.contains("Local Only is on"), "{name}: {out}");
    }
    // Off again: each of them reaches the stand-in.
    airplane(&e, false).await;
    for (name, uri, body) in &ways {
        let before = e.hits.load(Ordering::SeqCst);
        let (st, out) = call(&e, "POST", uri, ROOT, Some(body.clone())).await;
        assert!(e.hits.load(Ordering::SeqCst) > before, "{name} sent nothing: {st} {out}");
    }
}

#[tokio::test]
async fn a_model_on_this_computer_still_answers() {
    let e = env().await;
    airplane(&e, true).await;
    let sid = chat(&e, "local_builtin", "local-echo");
    let body = json!({ "text": "hi", "privacy_class": "api_ok" });
    let (st, out) = call(&e, "POST", &format!("/api/sessions/{sid}/messages"), ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let own = chat(&e, "ollama", "m");
    let body = json!({ "text": "hi", "endpoint": e.base });
    let (st, out) = call(&e, "POST", &format!("/api/sessions/{own}/messages"), ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert!(e.hits.load(Ordering::SeqCst) > 0);
    // What the chat keeps is what was chosen, not the lock.
    let floor = e.state.durable.memory_store().chat_privacy_floor(&sid).unwrap();
    assert_eq!(floor.as_deref(), Some("api_ok"));
    let note = json!({ "content": "a note", "session_id": sid });
    let (st, out) = call(&e, "POST", "/api/memory/curated/propose", ROOT, Some(note)).await;
    assert!(st.is_success(), "{out}");
    let origin: String = e
        .state
        .db
        .with_conn(|c| Ok(c.query_row("SELECT origin_privacy FROM memory_curation", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(origin, "api_ok");
}

/// A stored switch that cannot be read counts as on, is shown as on so that
/// "Turn off" is offered, and turning it off works.
#[tokio::test]
async fn a_switch_that_cannot_be_read_can_be_turned_off() {
    let e = env().await;
    for broken in [json!("yes"), json!({}), json!(null)] {
        e.state.db.set_setting(crate::privacy::AIRPLANE_SETTING_KEY, &broken, true).unwrap();
        let (_, out) = call(&e, "GET", "/api/settings/airplane-mode", ROOT, None).await;
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["enabled"], true, "{broken}: {out}");
        assert_eq!(lock_status(&e).await["airplane"], true, "{broken}");
        // A refusal says the switch could not be read, and where it is.
        let (_, out) = call(&e, "POST", "/api/pricing/sync", ROOT, None).await;
        assert!(out.contains("could not read whether Airplane Mode is on") && out.contains("Settings → Airplane Mode"), "{broken}: {out}");
        airplane(&e, false).await;
        assert_eq!(lock_status(&e).await["airplane"], false, "{broken}");
    }
    // A row that is not text at all.
    e.state
        .db
        .with_conn(|c| Ok(c.execute("UPDATE settings SET value_json = x'ff00' WHERE key = ?1", [crate::privacy::AIRPLANE_SETTING_KEY])?))
        .unwrap();
    assert_eq!(lock_status(&e).await["airplane"], true);
    airplane(&e, false).await;
    assert_eq!(lock_status(&e).await["airplane"], false);
}

/// Off, on, something used, off: every stored setting is as it was, but the
/// switch's own, and a chat made meanwhile keeps the level asked for.
#[tokio::test]
async fn turning_it_on_and_off_leaves_every_other_setting_as_it_was() {
    let e = env().await;
    let rows = |e: &Env| -> Vec<(String, String)> {
        e.state
            .db
            .with_conn(|c| {
                // `bot_…` rows are a bot's own run marks, not settings.
                let mut q = c.prepare("SELECT key, value_json FROM settings WHERE key <> ?1 AND substr(key, 1, 4) <> 'bot_' ORDER BY key")?;
                let found = q.query_map([crate::privacy::AIRPLANE_SETTING_KEY], |r| Ok((r.get(0)?, r.get(1)?)))?;
                Ok(found.collect::<Result<_, _>>()?)
            })
            .unwrap()
    };
    let voice = json!({ "enabled": false, "stt_provider_id": "whisper_cpp",
        "tts_provider_id": "windows_sapi_offline", "offline_only": false });
    let (st, out) = call(&e, "PUT", "/api/voice/settings", ROOT, Some(voice.clone())).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let (st, out) = call(&e, "PUT", "/api/settings/local-only", ROOT, Some(json!({ "enabled": false }))).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let before = rows(&e);

    airplane(&e, true).await;
    let (st, out) = call(&e, "PUT", "/api/voice/settings", ROOT, Some(voice)).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let new = json!({ "title": "t", "privacy_class": "api_ok", "provider": "openai", "model_id": PAID,
        "efficiency_mode": "Auto", "explanation_level": "Simple", "runtime_adapter": "native" });
    let (st, out) = call(&e, "POST", "/api/sessions", ROOT, Some(new)).await;
    assert!(st.is_success(), "{out}");
    let id = serde_json::from_str::<Value>(&out).unwrap()["id"].as_str().unwrap().to_string();
    for (_, uri, body) in ways(&e) {
        call(&e, "POST", &uri, ROOT, Some(body)).await;
    }
    airplane(&e, false).await;

    assert_eq!(rows(&e), before);
    assert_eq!(e.state.db.get_session(&id).unwrap().unwrap().privacy_class, "api_ok");
}

#[tokio::test]
async fn a_queued_message_keeps_its_level_and_stays_with_the_reason() {
    let e = env().await;
    airplane(&e, true).await;
    let sid = chat(&e, "openai", PAID);
    let item = json!({ "text": "later", "client_key": "k1", "provider": "openai", "model_id": PAID, "privacy_class": "api_ok" });
    let (st, out) = call(&e, "POST", &format!("/api/chat-queue/{sid}/items"), ROOT, Some(item)).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let mut view = Value::Null;
    for _ in 0..300 {
        let (_, out) = call(&e, "GET", &format!("/api/chat-queue/{sid}"), ROOT, None).await;
        view = serde_json::from_str(&out).unwrap();
        if view["items"][0]["note"].is_string() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let kept = &view["items"][0];
    assert_eq!((kept["text"].as_str(), kept["state"].as_str()), (Some("later"), Some("queued")), "{view}");
    assert_eq!(kept["privacy_class"], "api_ok", "{view}");
    assert!(kept["note"].as_str().unwrap().contains("Airplane Mode"), "{view}");
    assert_eq!(e.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_team_record_keeps_the_chosen_level() {
    let e = env().await;
    airplane(&e, true).await;
    let team = json!({ "task": "t", "strategy": "solo", "privacy_class": "api_ok",
        "participants": [{ "id": "p1", "display_name": "P1", "provider": "local_builtin",
            "model_id": "local-echo", "role": "implementer", "muted": false }] });
    let (st, out) = call(&e, "POST", "/api/teams/run", ROOT, Some(team)).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(e.state.db.list_team_runs().unwrap()[0]["privacy_class"], "api_ok");
}

#[tokio::test]
async fn the_lock_status_says_airplane_apart_from_local_only() {
    let e = env().await;
    if crate::privacy::env_lock_on() {
        return;
    }
    let status = lock_status(&e).await;
    assert_eq!((status["enabled"].as_bool(), status["airplane"].as_bool()), (Some(false), Some(false)));
    airplane(&e, true).await;
    let status = lock_status(&e).await;
    assert_eq!((status["source"].as_str(), status["airplane"].as_bool()), (Some("airplane"), Some(true)), "{status}");
    let (st, out) = call(&e, "PUT", "/api/settings/local-only", ROOT, Some(json!({ "enabled": true }))).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let status = lock_status(&e).await;
    assert_eq!((status["source"].as_str(), status["airplane"].as_bool()), (Some("setting"), Some(true)), "{status}");
}

#[tokio::test]
async fn an_agent_can_neither_read_nor_turn_it() {
    let e = env().await;
    airplane(&e, true).await;
    let sid = chat(&e, "local_builtin", "local-echo");
    let ask = json!({ "agent_id": "a1", "session_id": sid, "caps": ["egress.proxy"] });
    let (st, out) = call(&e, "POST", "/api/principals/agents", ROOT, Some(ask)).await;
    assert_eq!(st, StatusCode::CREATED, "{out}");
    let token = serde_json::from_str::<Value>(&out).unwrap()["token"].as_str().unwrap().to_string();
    let (st, _) = call(&e, "PUT", "/api/settings/airplane-mode", &token, Some(json!({ "enabled": false }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = call(&e, "GET", "/api/settings/airplane-mode", &token, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(crate::privacy::airplane_on(&e.state.db));
}

#[tokio::test]
async fn the_offline_routes_neither_turn_it_on_nor_off() {
    let e = env().await;
    let queue = json!({ "idempotency_key": "k", "operation": "o", "payload": "p", "set_airplane_mode": true });
    let (st, _) = call(&e, "POST", "/api/offline/outbox", ROOT, Some(queue)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!crate::privacy::airplane_on(&e.state.db));
    airplane(&e, true).await;
    let (st, _) = call(&e, "POST", "/api/offline/reconnect", ROOT, None).await;
    assert_eq!(st, StatusCode::OK);
    let (_, out) = call(&e, "GET", "/api/offline/outbox", ROOT, None).await;
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["airplane_mode"], true);
}

#[tokio::test]
async fn prices_are_not_fetched_by_the_button() {
    let e = env().await;
    airplane(&e, true).await;
    let (st, out) = call(&e, "POST", "/api/pricing/sync", ROOT, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{out}");
    assert!(out.contains("Airplane Mode"), "{out}");
}
