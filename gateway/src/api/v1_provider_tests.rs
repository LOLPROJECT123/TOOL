//! The rule by itself, then through the real router. Stand-in servers only.

use super::super::*;
use super::*;
use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

fn listed() -> Vec<crate::pricing::ModelPricing> {
    crate::pricing::PricingRegistry::new_with_defaults().snapshot(None, 500).models
}

/// One row for every entry of the built-in list.
const BUILT_IN_LIST: &[(&str, &str)] = &[
    ("anthropic/claude-sonnet-5", "openrouter"),
    ("azure-foundry/gpt-4.1", "azure_foundry"),
    ("basalt/qwen4-35b-a3b-nvfp4", "basalt"),
    ("bedrock/anthropic.claude-sonnet-5-v1:0", "bedrock"),
    ("databricks/llama-3.3-70b-instruct", "databricks"),
    ("deepseek/deepseek-v4.1-flash-1214", "openrouter"),
    ("gemini-3.5-flash-lite", "gemini"),
    ("gemini-3.6-flash", "gemini"),
    ("magnitude/gguf-vram-ram-ssd", "magnitude"),
    ("minimax/minimax-m3", "openrouter"),
    ("openai/gpt-4.1", "openrouter"),
    ("openai/gpt-4.1-mini", "openrouter"),
    ("opencode/deepseek-v4.1-flash-free", "opencode"),
    ("qwen/qwen3.8-max-prime", "openrouter"),
    // Listed with the hint "ollama", but one of the built-in engine's names.
    ("qwen3-4b-local", "local_builtin"),
    ("xiaomi/mimo-7b-rl", "openrouter"),
];

#[test]
fn every_built_in_entry_has_its_provider() {
    let listed = listed();
    assert_eq!(listed.len(), BUILT_IN_LIST.len(), "add a row for the new entry");
    for (model, want) in BUILT_IN_LIST {
        assert!(listed.iter().any(|m| m.model_id == *model), "not listed: {model}");
        assert_eq!(resolve(None, model, &listed), Ok(want.to_string()), "{model}");
    }
}

#[test]
fn an_unlisted_name_goes_to_its_provider_or_is_refused() {
    let listed = listed();
    let cases: &[(&str, Option<&str>)] = &[
        // The built-in engine's other names.
        ("qwen3-8b-local", Some("local_builtin")),
        ("qwen3-30b-a3b-local", Some("local_builtin")),
        // Well-known families.
        ("gemini-9-pro", Some("gemini")),
        ("claude-next", Some("claude")),
        ("gpt-9", Some("openai")),
        ("o1-preview", Some("openai")),
        ("o3-mini", Some("openai")),
        // Everything else.
        ("qwen3:8b", None),
        ("llama3.2", None),
        ("mistral", None),
        ("gpt-oss:20b", None),
        ("gpt-oss-20b", None),
        ("gpt-4:latest", None),
        ("claude/local", None),
        ("claude-sonnet-4-distill-q4_k_m.gguf", None),
        ("claude-sonnet-4-distill.gguf", None),
        ("gpt-4 local", None),
        ("Claude-Sonnet-4", None),
        ("qwen/qwen3-8b", None),
        ("my-local-model", None),
        ("local-model", None),
        ("GEMINI-3.5-flash-lite", None),
        (" gemini-3.5-flash-lite", None),
        ("", None),
    ];
    for (model, want) in cases {
        let got = resolve(None, model, &listed).ok();
        assert_eq!(got.as_deref(), *want, "{model:?}");
    }
}

#[test]
fn a_named_provider_is_used_as_given() {
    let listed = listed();
    for (provider, model) in [("ollama", "gemini-3.5-flash-lite"), ("lmstudio", "qwen/qwen3-8b"), ("llamacpp", "")] {
        assert_eq!(resolve(Some(provider), model, &listed), Ok(provider.to_string()));
    }
}

fn entry(model: &str, hint: &str, source: &str) -> crate::pricing::ModelPricing {
    let mut e = listed().remove(0);
    e.model_id = model.into();
    e.provider_hint = hint.into();
    e.source = source.into();
    e
}

#[test]
fn a_synced_entry_goes_to_openrouter() {
    for (model, hint) in [("qwen/qwen3-8b", "qwen"), ("meta-llama/llama-3.3-70b", "meta-llama"), ("databricks/dbrx", "databricks")] {
        let synced = entry(model, hint, "openrouter_live_catalog");
        assert_eq!(resolve(None, model, &[synced]), Ok("openrouter".to_string()), "{model}");
    }
}

#[test]
fn a_listed_name_without_a_slash_follows_its_hint() {
    for (hint, want) in [
        ("openai", "openai"),
        ("anthropic", "claude"),
        ("deepseek", "deepseek"),
        ("minimax", "minimax"),
        ("qwen", "qwen"),
        ("ollama", "ollama"),
    ] {
        let listed = entry("some-model", hint, "official_other_rate");
        assert_eq!(resolve(None, "some-model", &[listed]), Ok(want.to_string()), "{hint}");
    }
}

#[test]
fn a_hint_the_gateway_cannot_call_is_refused() {
    for model in ["someone/model", "claude-by-someone"] {
        let other = entry(model, "someone", "official_other_rate");
        assert!(resolve(None, model, &[other]).is_err(), "{model}");
    }
}

#[test]
fn the_repeated_name_is_bounded() {
    let long = "é".repeat(5000);
    let refused = resolve(None, &long, &[]).unwrap_err();
    assert_eq!(refused.name, "é".repeat(MAX_NAME_CHARS));
}

const ROOT: &str = "rootV1PROVIDERtoken0123456789abcdef01234";

struct Env {
    _dir: tempfile::TempDir,
    db: Database,
    app: Router,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let vault = SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
    // A key is present, so only the rule decides whether a call is made.
    vault.set_key("openrouter", "sk-test-not-real".into());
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
    let db = state.db.clone();
    Env { _dir: dir, db, app: build_router(state) }
}

async fn chat(e: &Env, model: &str) -> (StatusCode, Value) {
    let body = json!({ "model": model, "messages": [ { "role": "user", "content": "hi" } ] });
    let req = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {}", ROOT))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = e.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// An OpenAI-style stand-in for OpenRouter that counts the requests for
/// `model`, with a price row so the spend gate lets such a call through.
async fn stand_in(e: &Env, model: &str) -> Arc<AtomicUsize> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let hits = hits_bg.clone();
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
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                            .unwrap_or(0);
                        if buf.len() >= split + 4 + len {
                            break;
                        }
                    }
                }
                hits.fetch_add(1, Ordering::SeqCst);
                let body = json!({
                    "choices": [ { "message": { "role": "assistant", "content": "hello" } } ],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 10 }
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
    crate::providers::set_test_base_url(model, Some(format!("http://{}/v1", addr)));
    crate::spend::prices::upsert(
        &e.db,
        crate::spend::prices::PriceRow {
            provider: "openrouter".into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m: 1.0,
            output_per_m: 2.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        },
    )
    .unwrap();
    hits
}

fn rows(e: &Env, table: &str) -> i64 {
    e.db.with_conn(|c| Ok(c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?))
        .unwrap()
}

#[tokio::test]
async fn v1_unknown_model_name_is_answered_400_and_nothing_is_sent() {
    let e = env();
    for model in ["v1provider-unknown", "gpt-oss-v1provider"] {
        let hits = stand_in(&e, model).await;
        let (st, body) = chat(&e, model).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "provider_required");
        assert_eq!(body["error"]["type"], "invalid_request_error");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains(model), "{message}");
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }
    assert_eq!(rows(&e, "spend_ledger"), 0, "a refused request reserved spend");
    assert_eq!(rows(&e, "usage_ledger"), 0, "a refused request was recorded as usage");
}

#[tokio::test]
async fn v1_listed_model_reaches_its_provider() {
    let e = env();
    let model = "openai/gpt-4.1";
    let hits = stand_in(&e, model).await;
    let (st, body) = chat(&e, model).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["harness_telemetry"]["provider_used"], "openrouter");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(rows(&e, "spend_ledger"), 1);
    assert_eq!(rows(&e, "usage_ledger"), 1);
}
