//! An agent reads the owner's answers to its own questions (#33), through the
//! real router (sign-in, agent tokens, helpers).

use super::*;
use crate::api::AppState;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use std::sync::RwLock;
use tower::ServiceExt;

const ROOT: &str = "rootSENTINELmyquestions0123456789abcdef01";
const MINE: &str = "/api/inbox/my-questions";

struct Env {
    state: AppState,
    app: Router,
    _dir: tempfile::TempDir,
}

fn env() -> Env {
    if !crate::sandbox::active_sandbox_tier().filesystem_confined {
        let mut t = crate::sandbox::fallback_tier_for_test();
        t.filesystem_confined = true;
        t.notes = "test override: labelled sandboxed so agent tokens reach the middleware allowlist".into();
        crate::sandbox::set_tier_override_for_test(Some(t));
    }
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    std::fs::write(data_dir.join("auth-token"), format!("{}\n", ROOT)).unwrap();
    std::fs::create_dir_all(data_dir.join("workspace")).unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = data_dir.clone();
    cfg.db_path = data_dir.join("harness.db");
    cfg.auth_token = ROOT.into();
    cfg.port = 7700;
    let state = AppState {
        db: crate::db::Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault: SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default())),
        warm_pool: crate::runtime::WarmPool::new(1),
        discovery: Arc::new(RwLock::new(None)),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: crate::fleet::FleetState::default(),
        agents: crate::agents::AgentState::default(),
        messaging: crate::messaging::MessagingState::default(),
        blackboard: crate::blackboard::BlackboardState::default(),
        offline: crate::offline::OfflineState::default(),
        engine: crate::harness_engine::EngineRuntimeState::default(),
        ecosystem: crate::local_engines::EcosystemState::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    };
    let app = crate::api::build_router(state.clone());
    Env { _dir: dir, state, app }
}

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder().method(method).uri(uri).header("host", "127.0.0.1:7700").header("authorization", format!("Bearer {}", token));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// An agent token with `caps` in a chat of its own: (principal id, token).
async fn agent_token(e: &Env, name: &str, caps: &[&str]) -> (String, String) {
    let sid = e.state.db.create_session(name, "api_ok", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id;
    let (st, v) = call(&e.app, "POST", "/api/principals/agents", ROOT, Some(json!({ "agent_id": name, "session_id": sid, "caps": caps, "max_depth": 1 }))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    (v["principal"]["id"].as_str().unwrap().into(), v["token"].as_str().unwrap().into())
}

/// Ask a question as `token`; `extra` is added to the body.
async fn ask(e: &Env, token: &str, title: &str, extra: Value) -> Value {
    let mut body = json!({ "kind": "question", "title": title, "summary": "Which one?" });
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    if token == ROOT && body.get("session_id").is_none() {
        body["session_id"] = json!("owners-chat");
    }
    let (st, v) = call(&e.app, "POST", "/api/inbox/cards", token, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    v
}

async fn answer(e: &Env, card: &Value, words: &str) {
    let uri = format!("/api/inbox/cards/{}/answer", card["id"].as_str().unwrap());
    let (st, v) = call(&e.app, "POST", &uri, ROOT, Some(json!({ "payload_hash": card["payload_hash"], "answer": words }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
}

async fn mine(e: &Env, token: &str) -> Value {
    let (st, v) = call(&e.app, "GET", MINE, token, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

fn titles(v: &Value) -> Vec<String> {
    v["questions"].as_array().unwrap().iter().map(|q| q["title"].as_str().unwrap().to_string()).collect()
}

/// (status, asked_by, asked_by_name) as stored.
fn stored(e: &Env, card: &Value) -> (String, Option<String>, Option<String>) {
    let id = card["id"].as_str().unwrap().to_string();
    e.state
        .db
        .with_conn(|c| {
            Ok(c.query_row("SELECT status, asked_by, asked_by_name FROM inbox_cards WHERE id = ?1", [&id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?)
        })
        .unwrap()
}

#[tokio::test]
async fn a_question_is_waiting_and_then_answered_with_the_owners_words() {
    let e = env();
    let (_, tok) = agent_token(&e, "coder", &["inbox.cards"]).await;
    let card = ask(&e, &tok, "Which branch?", json!({})).await;
    assert_eq!(card["asked_by_name"], "coder");
    assert!(card.get("asked_by").is_none(), "{card}");

    let got = mine(&e, &tok).await;
    assert_eq!(
        got,
        json!({ "more": false, "questions": [{
            "id": card["id"], "title": "Which branch?", "state": "waiting", "expires_at": card["expires_at"],
        }]})
    );

    answer(&e, &card, "The second one").await;
    let got = mine(&e, &tok).await;
    let at = got["questions"][0]["answered_at"].as_str().expect("the time is stored").to_string();
    assert!(chrono::DateTime::parse_from_rfc3339(&at).is_ok(), "{at}");
    assert_eq!(
        got,
        json!({ "more": false, "questions": [{
            "id": card["id"], "title": "Which branch?", "state": "answered", "answer": "The second one",
            "answered_at": at, "expires_at": card["expires_at"],
        }]})
    );
    assert_eq!(mine(&e, &tok).await, got, "reading changes nothing");
}

/// Guard: only cards asked under the token's own principal id.
#[tokio::test]
async fn another_agent_and_a_helper_see_nothing_of_it() {
    let e = env();
    let (_, tok) = agent_token(&e, "lead", &["inbox.cards", "agents.delegate"]).await;
    let (_, other) = agent_token(&e, "other", &["inbox.cards"]).await;
    let (st, v) = call(&e.app, "POST", "/api/principals/agents/delegate", &tok, Some(json!({ "caps": ["inbox.cards"] }))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let helper = v["token"].as_str().unwrap().to_string();

    let parents = ask(&e, &tok, "Parent's", json!({})).await;
    answer(&e, &parents, "Yes").await;
    assert_eq!(mine(&e, &other).await["questions"], json!([]));
    assert_eq!(mine(&e, &helper).await["questions"], json!([]));

    ask(&e, &helper, "Helper's", json!({})).await;
    assert_eq!(titles(&mine(&e, &tok).await), ["Parent's"]);
    assert_eq!(titles(&mine(&e, &helper).await), ["Helper's"]);
}

/// Guard: the permission is needed, and the owner has no questions of its own.
#[tokio::test]
async fn reading_needs_an_agent_with_the_permission() {
    let e = env();
    let (_, without) = agent_token(&e, "coder", &["tools.call"]).await;
    let (st, v) = call(&e.app, "GET", MINE, &without, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    let (st, v) = call(&e.app, "GET", MINE, ROOT, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(v["error"], "Only an agent token with the inbox.cards permission can use this.");
}

/// Guard: the handler asks for the permission itself (no middleware).
#[tokio::test]
async fn the_handler_refuses_other_callers_without_the_middleware() {
    use crate::principal::{AgentPrincipal, Cap, OwnerPrincipal, Principal};
    let e = env();
    let (pid, tok) = agent_token(&e, "coder", &["inbox.cards"]).await;
    ask(&e, &tok, "Mine", json!({})).await;
    // The same handler, reached with a principal set by hand.
    let bare: Router = Router::new().route(MINE, axum::routing::get(crate::api::my_inbox_questions)).with_state(e.state.clone());
    let with = |caps: Vec<Cap>| {
        Principal::Agent(AgentPrincipal {
            id: pid.clone(),
            agent_id: "coder".into(),
            session_id: "s".into(),
            caps,
            max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
            expires_at: i64::MAX,
            lineage: Default::default(),
        })
    };
    for (p, want) in [
        (with(vec![Cap::ToolsCall]), StatusCode::FORBIDDEN),
        (Principal::Owner(OwnerPrincipal { session_id: None }), StatusCode::FORBIDDEN),
        (with(vec![Cap::InboxCards]), StatusCode::OK),
    ] {
        let mut req = Request::builder().uri(MINE).body(Body::empty()).unwrap();
        req.extensions_mut().insert(p.clone());
        assert_eq!(bare.clone().oneshot(req).await.unwrap().status(), want, "{p:?}");
    }
}

/// Guard: a revoked token reads nothing.
#[tokio::test]
async fn a_revoked_token_cannot_read() {
    let e = env();
    let (pid, tok) = agent_token(&e, "coder", &["inbox.cards"]).await;
    let card = ask(&e, &tok, "Mine", json!({})).await;
    answer(&e, &card, "Yes").await;
    let (st, _) = call(&e.app, "DELETE", &format!("/api/principals/{pid}"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, v) = call(&e.app, "GET", MINE, &tok, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{v}");
    assert!(!v.to_string().contains("Yes"), "{v}");
}

#[tokio::test]
async fn a_key_request_is_not_listed() {
    let e = env();
    let (_, tok) = agent_token(&e, "coder", &["inbox.cards"]).await;
    let key = ask(&e, &tok, "A key", json!({ "kind": "secret_request", "provider": "openai" })).await;
    assert_eq!(key["asked_by_name"], "coder");
    ask(&e, &tok, "A question", json!({})).await;
    assert_eq!(titles(&mine(&e, &tok).await), ["A question"]);
}

#[tokio::test]
async fn a_question_past_its_time_is_expired_and_the_card_is_left_as_it_is() {
    let e = env();
    let (_, tok) = agent_token(&e, "coder", &["inbox.cards"]).await;
    let card = ask(&e, &tok, "Late", json!({})).await;
    let id = card["id"].as_str().unwrap().to_string();
    let past = (Utc::now() - ChronoDuration::minutes(1)).to_rfc3339();
    e.state
        .db
        .with_conn(|c| Ok(c.execute("UPDATE inbox_cards SET expires_at = ?1 WHERE id = ?2", params![past, id])?))
        .unwrap();
    let got = mine(&e, &tok).await;
    assert_eq!(got["questions"][0]["state"], "expired", "{got}");
    assert!(got["questions"][0].get("answer").is_none(), "{got}");
    assert_eq!(stored(&e, &card).0, "open");
}

/// Guard: who asked is the sign-in's, whatever the body says.
#[tokio::test]
async fn the_body_cannot_say_who_asked() {
    let e = env();
    let (pid, tok) = agent_token(&e, "coder", &["inbox.cards"]).await;
    let (other_id, other) = agent_token(&e, "other", &["inbox.cards"]).await;
    let claim = json!({ "asked_by": other_id, "asked_by_name": "other" });
    let card = ask(&e, &tok, "Mine", claim.clone()).await;
    assert_eq!(card["asked_by_name"], "coder");
    assert_eq!(stored(&e, &card), ("open".into(), Some(pid), Some("coder".into())));
    assert_eq!(mine(&e, &other).await["questions"], json!([]));

    let owners = ask(&e, ROOT, "Owner's", claim).await;
    assert!(owners.get("asked_by_name").is_none(), "{owners}");
    assert_eq!(stored(&e, &owners), ("open".into(), None, None));
    assert_eq!(mine(&e, &other).await["questions"], json!([]));

    // The owner's page is told the name, and nothing where none is known.
    let (st, inbox) = call(&e.app, "GET", "/api/inbox", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{inbox}");
    let shown = |id: &Value| inbox["needs_you"].as_array().unwrap().iter().find(|c| c["id"] == *id).unwrap().clone();
    assert_eq!(shown(&card["id"])["asked_by_name"], "coder");
    assert!(shown(&owners["id"]).get("asked_by_name").is_none(), "{inbox}");
}

#[tokio::test]
async fn at_most_twenty_are_listed_newest_first_and_more_is_said() {
    let e = env();
    let (_, tok) = agent_token(&e, "coder", &["inbox.cards"]).await;
    for n in 0..21 {
        let card = ask(&e, &tok, &format!("q{n}"), json!({})).await;
        // Answered, so the chat's cap on waiting cards is not in the way.
        answer(&e, &card, "ok").await;
        if n == 19 {
            let got = mine(&e, &tok).await;
            assert_eq!((titles(&got).len(), got["more"].as_bool()), (20, Some(false)), "{got}");
        }
    }
    let got = mine(&e, &tok).await;
    let want: Vec<String> = (1..21).rev().map(|n| format!("q{n}")).collect();
    assert_eq!(titles(&got), want);
    assert_eq!(got["more"], true);
}

#[test]
fn a_database_from_before_gets_the_columns_and_keeps_its_cards() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let key = "binding-key-from-before";
    let expires = (Utc::now() + ChronoDuration::minutes(10)).to_rfc3339();
    let hash = compute_keyed_card_hash(key, "old-card", "s", InboxCardKind::Question, "Old?", "From before", &expires);
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE inbox_cards (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, kind TEXT NOT NULL,
             title TEXT NOT NULL, summary TEXT NOT NULL, provider TEXT, payload_hash TEXT NOT NULL,
             expires_at TEXT NOT NULL, status TEXT NOT NULL, answer TEXT, created_at TEXT NOT NULL)",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO inbox_cards VALUES ('old-card', 's', 'question', 'Old?', 'From before', NULL, ?1, ?2, 'open', NULL, ?3)",
            params![hash, expires, Utc::now().to_rfc3339()],
        )
        .unwrap();
    }
    drop(InboxState::open(&path, key).unwrap());
    let inbox = InboxState::open(&path, key).unwrap();
    let card = inbox.load_card("old-card").unwrap().unwrap();
    assert_eq!((card.title.as_str(), card.status.as_str(), card.asked_by_name.clone()), ("Old?", "open", None));
    inbox.verify_card_integrity_and_expiry(&card, &hash).unwrap();
    let db = Database::open(&path).unwrap();
    inbox.resolve_question("old-card", &hash, "Still works", &db).unwrap();
}
