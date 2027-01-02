//! Tests for memory supersession, as-of recall, contradiction detection,
//! and scoped export/import HTTP routes (#52).

use crate::api::AppState;
use crate::db::Database;
use crate::memory::{MemoryScope, MemoryStore, NewMemory};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::Utc;
use serde_json::{json, Value};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootROUTES0token0123456789abcdef01234567";

struct Env {
    db: Database,
    store: MemoryStore,
    app: Router,
    _dir: tempfile::TempDir,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let state = AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault: crate::providers::SecretVault::default(),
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
    let db = state.db.clone();
    let store = state.durable.memory_store().clone();
    Env {
        _dir: dir,
        db,
        store,
        app: crate::api::build_router(state),
    }
}

async fn call_raw(
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<String>,
) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"));
    let req = match body {
        Some(s) => b
            .header("content-type", "application/json")
            .body(Body::from(s))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_raw(app, method, uri, token, body.map(|v| v.to_string())).await
}

fn chat(e: &Env) -> String {
    e.db.create_session("c", "local_only", "qwen3", "ollama", "Auto", "Standard", "native")
        .unwrap()
        .id
}

async fn agent_token(e: &Env, session: &str) -> String {
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/principals/agents",
        ROOT,
        Some(json!({ "agent_id": "coder", "session_id": session, "caps": ["memory.propose"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    v["token"].as_str().unwrap().to_string()
}

fn remember_item(store: &MemoryStore, scope: MemoryScope, title: &str, content: &str) -> String {
    store
        .remember(NewMemory {
            scope,
            category: "note".into(),
            title: title.into(),
            content: content.into(),
            tags: vec![],
            thread_id: None,
            seq: None,
        })
        .unwrap()
        .id
}

#[tokio::test]
async fn owner_happy_paths_supersede_as_of_contradictions_export_import() {
    let e = env();
    let sid = "sess-alpha";
    let scope = MemoryScope::Session(sid.into());

    let before_ts = Utc::now().timestamp() - 1;
    let old_id = remember_item(&e.store, scope.clone(), "region", "deploy region is us-east-1");
    let after_create_ts = Utc::now().timestamp();

    // Wait a tick so superseded_at is strictly after after_create_ts.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;

    // Supersede the memory via HTTP.
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/memory/supersede",
        ROOT,
        Some(json!({
            "old_id": old_id,
            "scope": { "kind": "session", "id": sid },
            "title": "region",
            "content": "deploy region is eu-west-1",
            "category": "note"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let new_id = v["id"].as_str().unwrap().to_string();
    assert!(!v["content_sha256"].as_str().unwrap().is_empty());
    assert_ne!(new_id, old_id);

    // As-of before creation returns nothing.
    let (st, v) = call(
        &e.app,
        "GET",
        &format!("/api/memory/as-of?scope_kind=session&scope_id={sid}&query=region&as_of_unix={before_ts}"),
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(v["results"].as_array().unwrap().is_empty());

    // As-of after creation but before supersession returns the old item.
    let (st, v) = call(
        &e.app,
        "GET",
        &format!("/api/memory/as-of?scope_kind=session&scope_id={sid}&query=region&as_of_unix={after_create_ts}"),
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let results = v["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["item"]["id"], old_id);

    // As-of now returns the new item.
    let now_ts = Utc::now().timestamp() + 1;
    let (st, v) = call(
        &e.app,
        "GET",
        &format!("/api/memory/as-of?scope_kind=session&scope_id={sid}&query=region&as_of_unix={now_ts}&limit=10"),
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let results = v["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["item"]["id"], new_id);

    // Contradictions: add a conflicting active item with the same title.
    remember_item(&e.store, scope.clone(), "region", "deploy region is ap-south-1");
    let (st, v) = call(
        &e.app,
        "GET",
        &format!("/api/memory/contradictions?scope_kind=session&scope_id={sid}"),
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let contras = v["contradictions"].as_array().unwrap();
    assert_eq!(contras.len(), 1);
    assert_eq!(contras[0]["title"], "region");

    // Export active items and round-trip import into a fresh Env.
    let (st, exported) = call(
        &e.app,
        "GET",
        &format!("/api/memory/export?scope_kind=session&scope_id={sid}"),
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{exported}");
    let items = exported["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for it in items {
        assert_eq!(it["content_sha256"].as_str().unwrap().len(), 64);
    }

    let e2 = env();
    let (st, v) = call(
        &e2.app,
        "POST",
        "/api/memory/import",
        ROOT,
        Some(json!({
            "scope": { "kind": "session", "id": sid },
            "items": items
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    assert_eq!(v["imported"], 2);

    let (st, re_exported) = call(
        &e2.app,
        "GET",
        &format!("/api/memory/export?scope_kind=session&scope_id={sid}"),
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{re_exported}");
    assert_eq!(re_exported["count"], 2);
}

#[tokio::test]
async fn agent_token_gets_403_on_all_five_routes() {
    let e = env();
    let sid = chat(&e);
    let tok = agent_token(&e, &sid).await;

    let cases = [
        (
            "GET",
            "/api/memory/search?scope_kind=global&q=foo",
            None,
        ),
        (
            "POST",
            "/api/memory/supersede",
            Some(json!({
                "old_id": "x",
                "scope": { "kind": "global" },
                "content": "y"
            })),
        ),
        (
            "GET",
            "/api/memory/as-of?scope_kind=global&query=foo&as_of_unix=1700000000",
            None,
        ),
        (
            "GET",
            "/api/memory/contradictions?scope_kind=global",
            None,
        ),
        ("GET", "/api/memory/export?scope_kind=global", None),
        (
            "POST",
            "/api/memory/import",
            Some(json!({ "scope": { "kind": "global" }, "items": [] })),
        ),
    ];

    for (method, uri, body) in cases {
        let (st, v) = call(&e.app, method, uri, &tok, body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{method} {uri} -> {st} {v}");
    }
}

#[tokio::test]
async fn cross_scope_and_governed_supersede_refused() {
    let e = env();
    let a_id = remember_item(&e.store, MemoryScope::Bot("alpha".into()), "k", "alpha value");

    // Cross-scope supersede (attempting to supersede bot:alpha item under bot:beta).
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/memory/supersede",
        ROOT,
        Some(json!({
            "old_id": a_id,
            "scope": { "kind": "bot", "id": "beta" },
            "content": "hijacked"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "cross-scope supersede must fail closed: {v}");

    // Curated (governed) item cannot be superseded via /memory/supersede.
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/memory/curated/propose",
        ROOT,
        Some(json!({ "content": "governed fact" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let curated_id = v["id"].as_str().unwrap().to_string();
    let (st, _) = call(
        &e.app,
        "POST",
        &format!("/api/memory/curated/{curated_id}/decide"),
        ROOT,
        Some(json!({ "approve": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, v) = call(
        &e.app,
        "POST",
        "/api/memory/supersede",
        ROOT,
        Some(json!({
            "old_id": curated_id,
            "scope": { "kind": "global" },
            "content": "bypass curation"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "governed supersede must be refused: {v}");
}

#[tokio::test]
async fn import_rejects_tampered_hash_and_cross_scope_item() {
    let e = env();
    remember_item(&e.store, MemoryScope::Bot("src".into()), "t", "hello");
    let (st, exported) = call(
        &e.app,
        "GET",
        "/api/memory/export?scope_kind=bot&scope_id=src",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{exported}");
    let valid_item = exported["items"][0].clone();

    // Tampered hash.
    let mut bad_hash = valid_item.clone();
    bad_hash["content_sha256"] = json!("0".repeat(64));
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/memory/import",
        ROOT,
        Some(json!({
            "scope": { "kind": "bot", "id": "src" },
            "items": [bad_hash]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "tampered hash must be rejected: {v}");

    // Empty hash.
    let mut empty_hash = valid_item.clone();
    empty_hash["content_sha256"] = json!("");
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/memory/import",
        ROOT,
        Some(json!({
            "scope": { "kind": "bot", "id": "src" },
            "items": [empty_hash]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "empty hash must be rejected: {v}");

    // Cross-scope item.
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/memory/import",
        ROOT,
        Some(json!({
            "scope": { "kind": "bot", "id": "other" },
            "items": [valid_item]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "cross-scope item must be rejected: {v}");
}

#[tokio::test]
async fn validation_rejects_bad_params_unknown_fields_and_caps() {
    let e = env();

    // as_of_unix <= 0
    for ts in [0, -10] {
        let (st, _) = call(
            &e.app,
            "GET",
            &format!("/api/memory/as-of?scope_kind=global&query=a&as_of_unix={ts}"),
            ROOT,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    // limit == 0 or limit > 50
    for lim in [0, 51, 101] {
        let (st, _) = call(
            &e.app,
            "GET",
            &format!("/api/memory/as-of?scope_kind=global&query=a&as_of_unix=1700000000&limit={lim}"),
            ROOT,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, _) = call(
            &e.app,
            "GET",
            &format!("/api/memory/contradictions?scope_kind=global&limit={lim}"),
            ROOT,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    // Invalid / missing scope ids.
    for uri in [
        "/api/memory/export?scope_kind=bot",
        "/api/memory/export?scope_kind=session&scope_id=",
        "/api/memory/export?scope_kind=global&scope_id=unexpected",
        "/api/memory/export?scope_kind=invalid",
        "/api/memory/export?scope_kind=global&extra=1",
    ] {
        let (st, _) = call(&e.app, "GET", uri, ROOT, None).await;
        assert!(st.is_client_error(), "{uri} -> {st}");
    }

    // Unknown JSON field in supersede and import.
    let (st, _) = call(
        &e.app,
        "POST",
        "/api/memory/supersede",
        ROOT,
        Some(json!({
            "old_id": "id",
            "scope": { "kind": "global" },
            "content": "text",
            "unknown_field": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = call(
        &e.app,
        "POST",
        "/api/memory/import",
        ROOT,
        Some(json!({
            "scope": { "kind": "global" },
            "items": [],
            "unknown_field": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // > 500 import items rejected with 400.
    let item = e
        .store
        .remember(NewMemory::note(MemoryScope::Global, "x"))
        .unwrap();
    let too_many: Vec<Value> = (0..501)
        .map(|_| serde_json::to_value(&item).unwrap())
        .collect();
    let (st, _) = call(
        &e.app,
        "POST",
        "/api/memory/import",
        ROOT,
        Some(json!({
            "scope": { "kind": "global" },
            "items": too_many
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Oversized import body (> 1 MiB) rejected with 413.
    let big = format!(
        r#"{{"scope":{{"kind":"global"}},"items":[],"pad":"{}"}}"#,
        "a".repeat(1024 * 1024 + 64)
    );
    let (st, _) = call_raw(&e.app, "POST", "/api/memory/import", ROOT, Some(big)).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

    // Oversized supersede body (> 64 KiB) rejected with 413.
    let big_sup = format!(
        r#"{{"old_id":"x","scope":{{"kind":"global"}},"content":"{}"}}"#,
        "a".repeat(64 * 1024 + 64)
    );
    let (st, _) = call_raw(&e.app, "POST", "/api/memory/supersede", ROOT, Some(big_sup)).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn nested_unknown_fields_and_superseded_import_rejected() {
    let e = env();
    let sid = "sess-audit";
    let scope = MemoryScope::Session(sid.into());
    let old_id = remember_item(&e.store, scope.clone(), "k", "old value");

    // D-1: {"kind":"global","scope_id":"sess-123"} rejected with 400 on supersede and import.
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/memory/supersede",
        ROOT,
        Some(json!({
            "old_id": old_id,
            "scope": { "kind": "global", "scope_id": "sess-123" },
            "content": "should fail"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "nested unknown field in supersede scope: {v}");

    let (st, v) = call(
        &e.app,
        "POST",
        "/api/memory/import",
        ROOT,
        Some(json!({
            "scope": { "kind": "global", "scope_id": "sess-123" },
            "items": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "nested unknown field in import scope: {v}");

    // D-1: unknown field inside items[0] rejected with 400 on import.
    let active_item = remember_item(&e.store, scope.clone(), "other", "active value");
    let (st, exported_active) = call(
        &e.app,
        "GET",
        &format!("/api/memory/export?scope_kind=session&scope_id={sid}"),
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{exported_active}");
    let mut bad_item = exported_active["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["id"] == active_item)
        .unwrap()
        .clone();
    bad_item["extra_nested_field"] = json!("nope");
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/memory/import",
        ROOT,
        Some(json!({
            "scope": { "kind": "session", "id": sid },
            "items": [bad_item]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "nested unknown field in items[0]: {v}");

    // D-3: importing a superseded/retired item exported with include_superseded=true is rejected with 400.
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/memory/supersede",
        ROOT,
        Some(json!({
            "old_id": old_id,
            "scope": { "kind": "session", "id": sid },
            "title": "k",
            "content": "new value"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");

    let (st, exported_all) = call(
        &e.app,
        "GET",
        &format!("/api/memory/export?scope_kind=session&scope_id={sid}&include_superseded=true"),
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{exported_all}");
    let superseded_item = exported_all["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["id"] == old_id)
        .expect("exported items with include_superseded=true should contain old_id")
        .clone();
    assert!(superseded_item["superseded_by"].is_string());
    assert!(superseded_item["superseded_at"].is_i64());

    let (st, v) = call(
        &e.app,
        "POST",
        "/api/memory/import",
        ROOT,
        Some(json!({
            "scope": { "kind": "session", "id": sid },
            "items": [superseded_item]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "superseded item import must fail with 400: {v}");
}

#[tokio::test]
async fn search_is_strictly_scoped_and_include_global_is_opt_in() {
    let e = env();
    let id_a = remember_item(
        &e.store,
        MemoryScope::Session("sess-a".into()),
        "alpha note",
        "sharedneedle belongs to session alpha only",
    );
    remember_item(
        &e.store,
        MemoryScope::Session("sess-b".into()),
        "beta note",
        "sharedneedle belongs to session beta private",
    );
    remember_item(
        &e.store,
        MemoryScope::Bot("bot-x".into()),
        "bot note",
        "sharedneedle belongs to bot x internal",
    );
    let id_global = remember_item(
        &e.store,
        MemoryScope::Global,
        "global note",
        "sharedneedle belongs to global handbook",
    );

    // Default include_global is false: session:sess-a sees ONLY session:sess-a.
    let (st, v) = call(
        &e.app,
        "GET",
        "/api/memory/search?scope_kind=session&scope_id=sess-a&q=sharedneedle",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["query"], "sharedneedle");
    assert_eq!(v["scope"], json!({ "kind": "session", "id": "sess-a" }));
    assert_eq!(v["include_global"], false);
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{v}");
    assert_eq!(items[0]["item"]["id"], id_a);
    assert!(items[0]["score"].is_f64());
    assert!(items[0]["snippet"].is_string());

    // include_global=true returns session:sess-a + global, still NEVER sess-b or bot-x.
    let (st, v) = call(
        &e.app,
        "GET",
        "/api/memory/search?scope_kind=session&scope_id=sess-a&q=sharedneedle&include_global=true&limit=10",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["include_global"], true);
    let ids: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|it| it["item"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 2, "{v}");
    assert!(ids.contains(&id_a.as_str()));
    assert!(ids.contains(&id_global.as_str()));

    // Global scope returns only global rows.
    let (st, v) = call(
        &e.app,
        "GET",
        "/api/memory/search?scope_kind=global&q=sharedneedle",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{v}");
    assert_eq!(items[0]["item"]["id"], id_global);
}

#[tokio::test]
async fn search_blocks_adversarial_fts5_queries_cross_scope() {
    let e = env();
    remember_item(
        &e.store,
        MemoryScope::Session("sess-a".into()),
        "public",
        "ordinary note in session a",
    );
    remember_item(
        &e.store,
        MemoryScope::Session("sess-b".into()),
        "private",
        "canaryb confidential marker inside session b",
    );
    remember_item(
        &e.store,
        MemoryScope::Bot("bot-x".into()),
        "internal",
        "canaryx confidential marker inside bot x",
    );
    remember_item(
        &e.store,
        MemoryScope::Global,
        "global",
        "canaryglobal marker inside global",
    );

    let adversarial_queries = [
        "canaryb OR canaryx",
        "*",
        "ordinary OR *",
        "canaryb NEAR/2 confidential",
        "\"canaryb\" \"canaryx\"",
        "scope:global canaryglobal",
        "scope_kind:session canaryb",
        "\"unmatched quote",
        "(unmatched paren AND canaryb",
        "NOT ordinary",
    ];

    for raw_q in adversarial_queries {
        let encoded = raw_q
            .replace('%', "%25")
            .replace(' ', "%20")
            .replace('"', "%22")
            .replace('(', "%28")
            .replace(')', "%29")
            .replace(':', "%3A")
            .replace('*', "%2A")
            .replace('/', "%2F");
        let uri = format!("/api/memory/search?scope_kind=session&scope_id=sess-a&q={encoded}");
        let (st, v) = call(&e.app, "GET", &uri, ROOT, None).await;
        assert!(
            st == StatusCode::OK,
            "adversarial query {raw_q:?} must not 500 or leak SQL: {st} {v}"
        );
        let items = v["items"].as_array().expect("items must be an array");
        for it in items {
            assert_eq!(
                it["item"]["scope"],
                json!({ "kind": "session", "id": "sess-a" }),
                "unexpected scope for query {raw_q:?}: {it}"
            );
        }
        let items_text = v["items"].to_string();
        assert!(
            !items_text.contains("canaryb")
                && !items_text.contains("canaryx")
                && !items_text.contains("canaryglobal"),
            "cross-scope leak for query {raw_q:?}: {items_text}"
        );
    }
}

#[tokio::test]
async fn search_redacts_secrets_and_validates_auth_and_params() {
    let e = env();
    let sample_tok = ["sk-", "live_", "0123456789abcdefghijklmnopqrstuvwxyz"].concat();
    remember_item(
        &e.store,
        MemoryScope::Session("sess-sec".into()),
        "token note",
        &format!("stored credvalue {sample_tok} for test"),
    );

    let (st, v) = call(
        &e.app,
        "GET",
        "/api/memory/search?scope_kind=session&scope_id=sess-sec&q=credvalue",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let body_text = v.to_string();
    assert!(!body_text.contains(&sample_tok), "raw token leaked: {body_text}");
    assert_eq!(v["items"].as_array().unwrap().len(), 1);

    // Unauthenticated request gets 401 before query parsing.
    let unauth_req = Request::builder()
        .method("GET")
        .uri("/api/memory/search?scope_kind=global&unknown=1")
        .header("host", "127.0.0.1:7700")
        .body(Body::empty())
        .unwrap();
    let res = e.app.clone().oneshot(unauth_req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // Non-owner device principal gets 403 before query parsing.
    let (st, dev) = call(
        &e.app,
        "POST",
        "/api/principals/devices",
        ROOT,
        Some(json!({ "label": "phone", "caps": ["memory.read"] })),
    )
    .await;
    if st == StatusCode::CREATED {
        if let Some(dtok) = dev["token"].as_str() {
            let (dst, _) = call(
                &e.app,
                "GET",
                "/api/memory/search?scope_kind=global&q=credvalue",
                dtok,
                None,
            )
            .await;
            assert_eq!(dst, StatusCode::FORBIDDEN);
        }
    }

    // Validation errors: empty, whitespace, oversized, control char, hidden Unicode char,
    // unknown query field, invalid scope_kind, limit=0/51.
    let oversized = "a".repeat(257);
    let bad_uris = [
        "/api/memory/search?scope_kind=global&q=".to_string(),
        "/api/memory/search?scope_kind=global&q=%20%20".to_string(),
        format!("/api/memory/search?scope_kind=global&q={oversized}"),
        "/api/memory/search?scope_kind=global&q=hello%00world".to_string(),
        "/api/memory/search?scope_kind=global&q=hello%0Aworld".to_string(),
        "/api/memory/search?scope_kind=global&q=hello%E2%80%8Bworld".to_string(),
        "/api/memory/search?scope_kind=global&q=hello&extra_param=1".to_string(),
        "/api/memory/search?scope_kind=invalid&q=hello".to_string(),
        "/api/memory/search?scope_kind=bot&q=hello".to_string(),
        "/api/memory/search?scope_kind=global&scope_id=unexpected&q=hello".to_string(),
        "/api/memory/search?scope_kind=global&q=hello&limit=0".to_string(),
        "/api/memory/search?scope_kind=global&q=hello&limit=51".to_string(),
    ];
    for uri in bad_uris {
        let (st, v) = call(&e.app, "GET", &uri, ROOT, None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{uri} -> {st} {v}");
        assert!(
            !v.to_string().contains("extra_param"),
            "must not echo unknown query param names: {v}"
        );
    }
}
