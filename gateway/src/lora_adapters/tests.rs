//! Tiny GGUF fixtures built in code; no real model, provider or network.

use super::manifest::{Base, Engine as Serve, Link, Manifest, Role, Serving};
use super::{settings, EVAL_STATUS};
use crate::api::AppState;
use crate::db::Database;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootLORAtoken0123456789abcdef0123456789";
const MIT: &str = r#"MIT License

Copyright (c) 2026 Someone

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction, including
without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the
following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial
portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT
LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO
EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE
USE OR OTHER DEALINGS IN THE SOFTWARE.
"#;

struct Env {
    db: Database,
    app: Router,
    dir: tempfile::TempDir,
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
        // Never the computer's real keychain.
        vault: crate::providers::SecretVault::with_backend(Arc::new(
            crate::providers::keychain::MemoryFallbackKeychain::default(),
        )),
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
    Env { dir, db, app: crate::api::build_router(state) }
}

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {}", token));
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

// ---------------------------------------------------------------------------
// GGUF fixtures
// ---------------------------------------------------------------------------

fn string(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u64).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

/// String metadata and F32 tensors with zeroed data.
fn gguf(kv: &[(&str, &str)], tensors: &[(&str, &[u64])]) -> Vec<u8> {
    let mut out = b"GGUF".to_vec();
    out.extend_from_slice(&3u32.to_le_bytes());
    out.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
    out.extend_from_slice(&(kv.len() as u64).to_le_bytes());
    for (k, v) in kv {
        string(&mut out, k);
        out.extend_from_slice(&8u32.to_le_bytes());
        string(&mut out, v);
    }
    let mut offset = 0u64;
    for (name, dims) in tensors {
        string(&mut out, name);
        out.extend_from_slice(&(dims.len() as u32).to_le_bytes());
        for d in *dims {
            out.extend_from_slice(&d.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += (dims.iter().product::<u64>() * 4).div_ceil(32) * 32;
    }
    if !tensors.is_empty() {
        out.resize(out.len().div_ceil(32) * 32 + offset as usize, 0);
    }
    out
}

const ADAPTER_KV: [(&str, &str); 3] =
    [("general.type", "adapter"), ("adapter.type", "lora"), ("general.architecture", "llama")];
/// Rank 4, stored innermost dimension first.
const PAIRS: [(&str, &[u64]); 4] = [
    ("blk.0.ffn_up.weight.lora_a", &[16, 4]),
    ("blk.0.ffn_up.weight.lora_b", &[4, 16]),
    ("token_embd.weight.lora_a", &[4, 32]),
    ("token_embd.weight.lora_b", &[4, 16]),
];

fn adapter_bytes() -> Vec<u8> {
    gguf(&ADAPTER_KV, &PAIRS)
}

fn base_bytes(arch: &str) -> Vec<u8> {
    gguf(&[("general.type", "model"), ("general.architecture", arch)], &[("token_embd.weight", &[16, 32])])
}

/// A file the gateway has seen, as discovery would leave it.
fn file(e: &Env, name: &str, bytes: &[u8]) -> PathBuf {
    let p = unseen(e, name, bytes);
    crate::model_integrity::observe(&e.db, &p).unwrap();
    p
}

fn unseen(e: &Env, name: &str, bytes: &[u8]) -> PathBuf {
    let p = e.dir.path().join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn link(role: Role) -> Link {
    Link { role, name: format!("{role:?} weights"), spdx: "MIT".into(), text: MIT.into() }
}

fn manifest(name: &str, adapter: &Path, served: &str) -> Manifest {
    Manifest {
        manifest_version: 1,
        name: name.into(),
        adapter_path: adapter.to_string_lossy().into(),
        expected_sha256: None,
        base: Base { name: "Tiny base".into(), path: None },
        rank: 4,
        serving: Serving { engine: Serve::LlamaCpp, scale: 1.0, context: None },
        served_as: vec![served.into()],
        license_chain: vec![link(Role::Base), link(Role::Adapter)],
        author_claims: None,
    }
}

async fn register(e: &Env, m: &Manifest) -> (StatusCode, Value) {
    call(&e.app, "POST", "/api/lora-adapters", ROOT, Some(serde_json::to_value(m).unwrap())).await
}

async fn detail(e: &Env, name: &str) -> Value {
    let (st, v) = call(&e.app, "GET", &format!("/api/lora-adapters/{name}"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

/// Register and return the detail.
async fn registered(e: &Env, m: &Manifest) -> Value {
    let (st, v) = register(e, m).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    detail(e, &m.name).await
}

fn codes(v: &Value, severity: &str) -> Vec<String> {
    v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["severity"] == severity)
        .map(|f| f["code"].as_str().unwrap().to_string())
        .collect()
}

fn gate(e: &Env, id: &str) -> Result<(), String> {
    crate::model_integrity::gate_chat_request(&e.db, "s", &[id])
}

fn sql(e: &Env, statement: &str) {
    e.db.with_conn(|c| Ok(c.execute_batch(statement)?)).unwrap();
}

// ---------------------------------------------------------------------------
// Who may call
// ---------------------------------------------------------------------------

#[tokio::test]
async fn agent_helper_and_phone_tokens_are_refused_on_every_route() {
    let e = env();
    let session = e.db.create_session("a", "local_only", "m", "ollama", "Auto", "Standard", "native").unwrap().id;
    let body = json!({ "agent_id": "coder", "session_id": session, "caps": ["tools.call", "agents.delegate"],
        "max_sandbox_mode": "read_only", "max_depth": 1 });
    let (st, v) = call(&e.app, "POST", "/api/principals/agents", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let agent = v["token"].as_str().unwrap().to_string();
    let (st, v) = call(&e.app, "POST", "/api/principals/agents/delegate", &agent, Some(json!({ "caps": [] }))).await;
    assert!(st.is_success(), "{v}");
    let helper = v["token"].as_str().unwrap().to_string();
    let body = json!({ "name": "Phone", "scopes": ["read_approvals", "decide_approvals"] });
    let (st, v) = call(&e.app, "POST", "/api/principals/devices", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let phone = v["token"].as_str().unwrap().to_string();

    let m = serde_json::to_value(manifest("a", &file(&e, "a.gguf", &adapter_bytes()), "a-id")).unwrap();
    let routes = [
        ("POST", "/api/lora-adapters", Some(m)),
        ("GET", "/api/lora-adapters", None),
        ("GET", "/api/lora-adapters/a", None),
        ("GET", "/api/lora-adapters/a/policy-check?provider=ollama&model=qwen3", None),
        ("POST", "/api/lora-adapters/a/recheck", None),
        ("POST", "/api/lora-adapters/a/remove", None),
        ("POST", "/api/lora-adapter-rows/1/remove", None),
    ];
    for token in [&agent, &helper, &phone] {
        for (method, uri, body) in &routes {
            let (st, v) = call(&e.app, method, uri, token, body.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{method} {uri}: {v}");
        }
    }
    assert!(super::store::live(&e.db).unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Manifest and file checks
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_manifest_has_bounds_and_no_unknown_fields() {
    let e = env();
    let p = file(&e, "a.gguf", &adapter_bytes());
    let good = manifest("a", &p, "a-id");
    assert!(good.validate().is_ok());
    let edit = |f: &dyn Fn(&mut Manifest)| {
        let mut m = good.clone();
        f(&mut m);
        m
    };
    let long = "x".repeat(501);
    let bad: Vec<(&str, Manifest)> = vec![
        ("version", edit(&|m| m.manifest_version = 2)),
        ("name", edit(&|m| m.name = "-a".into())),
        ("name case", edit(&|m| m.name = "A".into())),
        ("name long", edit(&|m| m.name = "a".repeat(65))),
        ("relative", edit(&|m| m.adapter_path = "a.gguf".into())),
        ("extension", edit(&|m| m.adapter_path.push_str(".bin"))),
        ("network share", edit(&|m| m.adapter_path = r"\\host.invalid\share\a.gguf".into())),
        ("slashed share", edit(&|m| m.base.path = Some("//host.invalid/share/a.gguf".into()))),
        ("quote", edit(&|m| m.adapter_path.push_str("\".gguf"))),
        ("newline", edit(&|m| m.adapter_path.push_str("\n.gguf"))),
        ("hash", edit(&|m| m.expected_sha256 = Some("abc".into()))),
        ("base name", edit(&|m| m.base.name = "x".repeat(201))),
        ("hidden", edit(&|m| m.base.name = "a\u{200b}b".into())),
        ("rank 0", edit(&|m| m.rank = 0)),
        ("rank big", edit(&|m| m.rank = 1025)),
        ("scale 0", edit(&|m| m.serving.scale = 0.0)),
        ("scale big", edit(&|m| m.serving.scale = 2.01)),
        ("scale nan", edit(&|m| m.serving.scale = f64::NAN)),
        ("context", edit(&|m| m.serving.context = Some(255))),
        ("no ids", edit(&|m| m.served_as.clear())),
        ("five ids", edit(&|m| m.served_as = (0..5).map(|i| format!("i{i}")).collect())),
        ("same id twice", edit(&|m| m.served_as = vec!["a".into(), "A:latest".into()])),
        ("comma id", edit(&|m| m.served_as = vec!["a,b".into()])),
        ("cloud id", edit(&|m| m.served_as = vec!["claude-mine".into()])),
        ("one link", edit(&|m| m.license_chain.truncate(1))),
        ("no base link", edit(&|m| m.license_chain[0].role = Role::Intermediate)),
        ("no adapter link", edit(&|m| m.license_chain[1].role = Role::Intermediate)),
        ("wrong order", edit(&|m| m.license_chain.reverse())),
        ("seven links", edit(&|m| {
            let mid = vec![link(Role::Intermediate); 5];
            m.license_chain.splice(1..1, mid);
        })),
        ("text", edit(&|m| m.license_chain[0].text = "x".repeat(64 * 1024 + 1))),
        ("claim", edit(&|m| m.author_claims = Some(long.clone()))),
    ];
    for (what, m) in bad {
        assert!(m.validate().is_err(), "{what}");
    }
    for at in ["", "/base", "/serving", "/license_chain/0"] {
        let mut v = serde_json::to_value(&good).unwrap();
        v.pointer_mut(at).unwrap().as_object_mut().unwrap().insert("score".into(), json!(1));
        let (st, _) = call(&e.app, "POST", "/api/lora-adapters", ROOT, Some(v)).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{at:?}");
    }
    assert!(super::store::live(&e.db).unwrap().is_empty());
}

#[tokio::test]
async fn only_files_the_gateway_has_seen_can_be_registered() {
    let e = env();
    let listed = file(&e, "a.gguf", &adapter_bytes());
    let hidden = unseen(&e, "hidden.gguf", &adapter_bytes());
    let text = listed.to_string_lossy().to_string();
    let sep = std::path::MAIN_SEPARATOR;
    let other_sep = if sep == '/' { '\\' } else { '/' };
    let dir = e.dir.path().to_string_lossy().to_string();
    let spellings = [
        hidden.to_string_lossy().to_string(),
        e.dir.path().join("none.gguf").to_string_lossy().to_string(),
        format!("{dir}{sep}..{sep}{}{sep}a.gguf", e.dir.path().file_name().unwrap().to_string_lossy()),
        format!("{dir}{sep}.{sep}a.gguf"),
        format!("{dir}{other_sep}a.gguf"),
        format!("{text}."),
        format!("{dir}.{sep}a.gguf"),
    ];
    let before = e.db.list_model_files().unwrap().len();
    for spelling in &spellings {
        for as_base in [false, true] {
            let mut m = manifest("a", &listed, "a-id");
            if as_base {
                m.base.path = Some(spelling.clone());
            } else {
                m.adapter_path = spelling.clone();
            }
            let (st, v) = register(&e, &m).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{spelling}: {v}");
            // A trailing dot fails the shape check first; the rest are unknown.
            let said = v["error"].as_str().unwrap();
            assert!(said.starts_with("TOOL has not seen this file") || said.contains(".gguf file"), "{spelling}: {said}");
        }
    }
    assert_eq!(e.db.list_model_files().unwrap().len(), before, "nothing was looked at");
    assert!(super::store::live(&e.db).unwrap().is_empty());
    assert_eq!(registered(&e, &manifest("a", &listed, "a-id")).await["blocked"], false);

    // Seen once, then taken away.
    std::fs::remove_file(&listed).unwrap();
    let (st, v) = register(&e, &manifest("b", &listed, "b-id")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap().contains("no longer where TOOL saw it"), "{v}");
}

#[tokio::test]
async fn a_good_adapter_is_stored_with_its_hashes_and_settings() {
    let e = env();
    let p = file(&e, "a.gguf", &adapter_bytes());
    let base = file(&e, "base.gguf", &base_bytes("llama"));
    let mut m = manifest("good", &p, "good-id");
    m.base.path = Some(base.to_string_lossy().into());
    m.expected_sha256 = Some(super::manifest::hex(&Sha256::digest(adapter_bytes())).to_uppercase());
    m.author_claims = Some("Best at everything.".into());
    let v = registered(&e, &m).await;
    assert_eq!(v["blocked"], false, "{}", v["findings"]);
    assert!(v["problem"].is_null(), "{v}");
    assert_eq!((v["detected_rank"].as_u64(), v["declared_rank"].as_u64()), (Some(4), Some(4)));
    assert!(codes(&v, "warn").is_empty(), "{}", v["findings"]);
    assert_eq!(v["eval_status"], EVAL_STATUS);
    assert_eq!(v["adapter_sha256"].as_str().unwrap(), m.expected_sha256.unwrap().to_ascii_lowercase());
    assert!(v["base_sha256"].is_string());
    assert_eq!(v["manifest"]["author_claims"], "Best at everything.");
    assert!(gate(&e, "good-id").is_ok());
    let audits = e.db.list_audit_log().unwrap();
    let row = audits.iter().find(|a| a["tool_name"] == "lora_adapter.register").expect("audited");
    assert!(!row.to_string().contains("Permission is hereby granted"), "{row}");
}

#[tokio::test]
async fn files_that_are_not_the_declared_adapter_are_blocked() {
    let e = env();
    let without = |key: &str| ADAPTER_KV.iter().copied().filter(|(k, _)| *k != key).collect::<Vec<_>>();
    let with = |key: &'static str, value: &'static str| {
        let mut kv = without(key);
        kv.push((key, value));
        kv
    };
    let ffn = |ra: u64, rb: u64| [("x.lora_a", vec![16, ra]), ("x.lora_b", vec![rb, 16])];
    let owned = |t: &[(&str, Vec<u64>)]| {
        gguf(&ADAPTER_KV, &t.iter().map(|(n, d)| (*n, d.as_slice())).collect::<Vec<_>>())
    };
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("not gguf", b"not a model at all, just some text".to_vec(), "unreadable"),
        ("normal model", base_bytes("llama"), "not_adapter"),
        ("type", gguf(&with("general.type", "model"), &PAIRS), "not_adapter"),
        ("adapter type", gguf(&with("adapter.type", "cvec"), &PAIRS), "not_lora"),
        ("no arch", gguf(&without("general.architecture"), &PAIRS), "no_architecture"),
        ("unpaired", gguf(&ADAPTER_KV, &PAIRS[..3]), "unpaired_tensor"),
        ("no pairs", gguf(&ADAPTER_KV, &[]), "no_pairs"),
        ("other tensor", gguf(&ADAPTER_KV, &[("x.weight", &[4, 4])]), "unexpected_tensor"),
        ("misfit", owned(&ffn(4, 2)), "pair_mismatch"),
        ("wrong rank", owned(&ffn(8, 8)), "rank_mismatch"),
    ];
    for (i, (what, bytes, code)) in cases.into_iter().enumerate() {
        let p = file(&e, &format!("{i}.gguf"), &bytes);
        let v = registered(&e, &manifest(&format!("n{i}"), &p, &format!("id{i}"))).await;
        assert_eq!(v["blocked"], true, "{what}: {}", v["findings"]);
        assert!(codes(&v, "block").iter().any(|c| c == code), "{what}: {}", v["findings"]);
        let refused = gate(&e, &format!("id{i}")).expect_err(what);
        assert!(refused.contains(&format!("n{i}")), "{refused}");
    }
}

#[tokio::test]
async fn mixed_ranks_warn_and_compare_the_largest() {
    let e = env();
    let mixed: [(&str, &[u64]); 4] =
        [("a.lora_a", &[16, 2]), ("a.lora_b", &[2, 16]), ("b.lora_a", &[16, 4]), ("b.lora_b", &[4, 16])];
    let p = file(&e, "m.gguf", &gguf(&ADAPTER_KV, &mixed));
    let v = registered(&e, &manifest("mixed", &p, "mixed-id")).await;
    assert_eq!(v["blocked"], false, "{}", v["findings"]);
    assert_eq!(v["detected_rank"], 4);
    assert!(codes(&v, "warn").contains(&"mixed_ranks".to_string()));
    assert!(codes(&v, "warn").contains(&"base_not_checked".to_string()));
}

#[tokio::test]
async fn wrong_hash_and_wrong_base_are_blocked() {
    let e = env();
    let p = file(&e, "a.gguf", &adapter_bytes());
    let mut m = manifest("hash", &p, "hash-id");
    m.expected_sha256 = Some("0".repeat(64));
    let v = registered(&e, &m).await;
    assert_eq!(codes(&v, "block"), ["hash_mismatch"]);
    let base = file(&e, "base.gguf", &base_bytes("qwen2"));
    let mut m = manifest("arch", &p, "arch-id");
    m.base.path = Some(base.to_string_lossy().into());
    let v = registered(&e, &m).await;
    assert_eq!(codes(&v, "block"), ["architecture_mismatch"]);
    assert!(gate(&e, "hash-id").is_err() && gate(&e, "arch-id").is_err());
}

#[tokio::test]
async fn every_license_link_must_pass() {
    let e = env();
    let p = file(&e, "a.gguf", &adapter_bytes());
    let nc = "Creative Commons Attribution-NonCommercial 4.0 International";
    let cases: [(&str, &str, String, &str); 6] = [
        ("mismatch", "Apache-2.0", MIT.into(), "license_mismatch"),
        ("NC text", "MIT", nc.into(), "license_unrecognised"),
        ("rider", "MIT", format!("{MIT}\nNot for commercial use."), "license_unrecognised"),
        ("unrecognised", "MIT", "All mine.".into(), "license_unrecognised"),
        ("N/A", "N/A", MIT.into(), "license_not_allowed"),
        ("Public-Domain", "Public-Domain", MIT.into(), "license_not_allowed"),
    ];
    for (i, (what, spdx, text, code)) in cases.into_iter().enumerate() {
        for at in 0..2 {
            let name = format!("l{i}-{at}");
            let mut m = manifest(&name, &p, &name);
            m.license_chain[at].spdx = spdx.into();
            m.license_chain[at].text = text.clone();
            let v = registered(&e, &m).await;
            assert_eq!(codes(&v, "block"), [code], "{what}: {}", v["findings"]);
            let message = v["findings"].to_string();
            assert!(message.contains(&m.license_chain[at].name), "{what}: {message}");
            assert!(gate(&e, &name).is_err(), "{what}");
        }
    }
}

// ---------------------------------------------------------------------------
// After registration
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_changed_replaced_or_missing_file_is_refused() {
    let e = env();
    let p = file(&e, "a.gguf", &adapter_bytes());
    let base = file(&e, "base.gguf", &base_bytes("llama"));
    let mut m = manifest("a", &p, "a-id");
    m.base.path = Some(base.to_string_lossy().into());
    registered(&e, &m).await;
    for id in ["a-id", "A-ID", " a-id:latest "] {
        assert!(gate(&e, id).is_ok(), "{id}");
    }

    // A different valid adapter, accepted through the integrity route.
    let other = gguf(&ADAPTER_KV, &PAIRS[..2]);
    std::fs::write(&p, &other).unwrap();
    for id in ["a-id", "A-ID", " a-id:latest "] {
        assert!(gate(&e, id).unwrap_err().contains("changed"), "{id}");
    }
    let body = json!({ "path": m.adapter_path, "action": "accept" });
    let (st, v) = call(&e.app, "POST", "/api/models/integrity", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(gate(&e, "a-id").unwrap_err().contains("not the file that was registered"));
    assert!(gate(&e, "unrelated").is_ok());

    // Put back, and hashed again: usable once more.
    std::fs::write(&p, adapter_bytes()).unwrap();
    let (st, v) = call(&e.app, "POST", "/api/lora-adapters/a/recheck", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    // The integrity record had accepted the other file, so this is a change to it.
    assert!(!v["problem"].is_null(), "{v}");
    let (st, _) = call(&e.app, "POST", "/api/models/integrity", ROOT, Some(json!({ "path": m.adapter_path, "action": "accept" }))).await;
    assert_eq!(st, StatusCode::OK);
    assert!(gate(&e, "a-id").is_ok());

    // Same size and modified time: only Re-check sees it.
    let mtime = std::fs::metadata(&base).unwrap().modified().unwrap();
    let mut bytes = base_bytes("llama");
    *bytes.last_mut().unwrap() = 1;
    std::fs::write(&base, bytes).unwrap();
    std::fs::OpenOptions::new().write(true).open(&base).unwrap().set_modified(mtime).unwrap();
    assert!(gate(&e, "a-id").is_ok());
    let (_, v) = call(&e.app, "POST", "/api/lora-adapters/a/recheck", ROOT, None).await;
    assert!(v["problem"].as_str().unwrap().contains("base model file"), "{v}");
    assert!(gate(&e, "a-id").is_err());

    std::fs::remove_file(&p).unwrap();
    assert!(gate(&e, "a-id").unwrap_err().contains("missing"));
}

#[tokio::test]
async fn versions_clashes_and_removal() {
    let e = env();
    let p = file(&e, "a.gguf", &adapter_bytes());
    registered(&e, &manifest("one", &p, "shared-id")).await;
    let (st, v) = register(&e, &manifest("two", &p, "Shared-ID:latest")).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(gate(&e, "shared-id").is_ok());

    let mut blocked = manifest("one", &p, "shared-id");
    blocked.rank = 5;
    assert_eq!(registered(&e, &blocked).await["version_no"], 2);
    assert!(gate(&e, "shared-id").is_err(), "the newest version counts");

    let (st, v) = call(&e.app, "POST", "/api/lora-adapters/one/remove", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(gate(&e, "shared-id").is_ok(), "removing lifts the refusal, older versions included");
    assert!(p.is_file(), "the file is not touched");
    assert_eq!(call(&e.app, "POST", "/api/lora-adapters/one/remove", ROOT, None).await.0, StatusCode::NOT_FOUND);
    registered(&e, &manifest("two", &p, "shared-id")).await;
    assert_eq!(registered(&e, &manifest("one", &p, "other-id")).await["version_no"], 3);

    for _ in 3..super::store::MAX_VERSIONS_PER_NAME {
        assert_eq!(register(&e, &manifest("one", &p, "other-id")).await.0, StatusCode::OK);
    }
    assert_eq!(register(&e, &manifest("one", &p, "other-id")).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_tampered_row_is_not_trusted() {
    let e = env();
    let p = file(&e, "a.gguf", &adapter_bytes());
    let mut m = manifest("t", &p, "t-id");
    m.rank = 9;
    registered(&e, &m).await;
    assert!(e.db.with_conn(|c| Ok(c.execute("UPDATE lora_adapters SET findings_json = '{}'", [])?)).is_err());
    assert!(e.db.with_conn(|c| Ok(c.execute("DELETE FROM lora_adapters", [])?)).is_err());
    sql(&e, "DROP TRIGGER lora_adapters_immutable");

    // Findings edited to say nothing is wrong.
    sql(&e, r#"UPDATE lora_adapters SET findings_json = '{"detected_rank":9,"architecture":"llama","findings":[]}'"#);
    assert!(gate(&e, "t-id").unwrap_err().contains("does not match its hashes"));
    let v = detail(&e, "t").await;
    assert_eq!(v["blocked"], true);
    assert!(v["settings"].is_null() && v["manifest"].is_null());

    // A served-as id edited away must not free the real one.
    sql(&e, "UPDATE lora_adapters SET manifest_json = replace(manifest_json, 't-id', 'elsewhere')");
    assert!(gate(&e, "t-id").is_err());
    assert!(gate(&e, "claude-x").is_ok());
    assert_eq!(register(&e, &manifest("u", &p, "u-id")).await.0, StatusCode::CONFLICT);
    let (st, _) = call(&e.app, "POST", "/api/lora-adapters/t/remove", ROOT, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(gate(&e, "t-id").is_ok());

    sql(&e, "DROP TABLE lora_adapters");
    assert!(gate(&e, "t-id").unwrap_err().contains("could not be read"));
    assert!(gate(&e, "claude-x").is_ok() && gate(&e, "gpt-5").is_ok());
}

/// One row holds something of the wrong type or encoding, as a damaged file
/// might. The list still loads and the row can be removed from it.
#[tokio::test]
async fn a_damaged_row_can_be_removed_from_the_list() {
    for damage in [
        "manifest_json = CAST(x'7bff7d' AS TEXT)",
        "findings_json = CAST(x'7bff7d' AS TEXT)",
        "manifest_json = x'7b7d'",
        "version_no = 'two'",
        "name = CAST(x'7bff7d' AS TEXT)",
        "name = x'00'",
        "name = ''",
        "created_at = x'00'",
        "base_sha256 = 7",
    ] {
        let e = env();
        let p = file(&e, "a.gguf", &adapter_bytes());
        registered(&e, &manifest("d", &p, "d-id")).await;
        registered(&e, &manifest("d", &p, "d-id")).await;
        registered(&e, &manifest("ok", &p, "ok-id")).await;
        sql(&e, "DROP TRIGGER lora_adapters_immutable");
        sql(&e, &format!("UPDATE lora_adapters SET {damage} WHERE name = 'd' AND version_no = 2"));
        e.db.with_conn(|c| Ok(super::store::migrate(c)?)).unwrap();

        let refusal = gate(&e, "llama3").unwrap_err();
        assert!(refusal.contains("Open LoRA adapters and remove it"), "{damage}: {refusal}");
        assert!(gate(&e, "claude-x").is_ok(), "{damage}");

        let (st, v) = call(&e.app, "GET", "/api/lora-adapters", ROOT, None).await;
        assert_eq!(st, StatusCode::OK, "{damage}: {v}");
        let rows = v["adapters"].as_array().unwrap();
        let bad: Vec<&Value> = rows.iter().filter(|r| r["damaged"] == true).collect();
        assert_eq!(bad.len(), 1, "{damage}: {v}");
        assert_eq!(bad[0]["problem"], "This record is damaged. Remove it to use local models again.");
        let good = rows.iter().find(|r| r["name"] == "ok").unwrap();
        assert_eq!(good["damaged"], false);
        // A good row is not removed by id.
        let uri = format!("/api/lora-adapter-rows/{}/remove", good["row_id"]);
        assert_eq!(call(&e.app, "POST", &uri, ROOT, None).await.0, StatusCode::NOT_FOUND, "{damage}");

        let uri = format!("/api/lora-adapter-rows/{}/remove", bad[0]["row_id"]);
        let (st, v) = call(&e.app, "POST", &uri, ROOT, None).await;
        assert_eq!(st, StatusCode::OK, "{damage}: {v}");
        assert!(gate(&e, "llama3").is_ok(), "{damage}");
        let (_, v) = call(&e.app, "GET", "/api/lora-adapters", ROOT, None).await;
        // A renamed row leaves version 1 under the old name, which is sound.
        assert!(v["adapters"].as_array().unwrap().iter().all(|r| r["damaged"] == false), "{damage}: {v}");
        assert!(p.is_file());
        let audited = e.db.with_conn(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM audit_log WHERE tool_name = 'lora_adapter.remove_damaged'",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        });
        assert!(audited.unwrap() > 0, "{damage}");
    }
}

#[tokio::test]
async fn hidden_and_added_license_text() {
    let e = env();
    let p = file(&e, "a.gguf", &adapter_bytes());
    let mut m = manifest("l", &p, "l-id");
    for hidden in [
        "Not for com\u{200b}mercial use.",
        "Not for com\u{ad}mercial use.",
        "A\u{0}B",
        "\u{202e}esu rof toN",
        "\u{feff}\u{feff}twice",
    ] {
        m.license_chain[1].text = format!("{MIT}\n{hidden}\n");
        let (st, v) = register(&e, &m).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{hidden:?}: {v}");
    }
    m.license_chain[1].text = format!("\u{feff}{}", MIT.replace('\n', "\r\n").replace("to deal", "\tto deal"));
    let clean = registered(&e, &m).await;
    assert!(!codes(&clean, "warn").contains(&"license_extra_text".to_string()), "{clean}");
    for added in ["For evaluation only.", "You cannot compete with X."] {
        m.license_chain[1].text = format!("{MIT}\n{added}\n");
        let v = registered(&e, &m).await;
        assert!(codes(&v, "warn").contains(&"license_extra_text".to_string()), "{added}: {v}");
    }
}

/// An adapter retrained and saved over the same file.
#[tokio::test]
async fn a_replaced_file_can_be_accepted_and_registered_again() {
    let e = env();
    let p = file(&e, "a.gguf", &adapter_bytes());
    let m = manifest("r", &p, "r-id");
    registered(&e, &m).await;
    let other = gguf(&ADAPTER_KV, &PAIRS[..2]);
    std::fs::write(&p, &other).unwrap();

    // Replaced, then restored: Re-check is enough.
    std::fs::write(&p, adapter_bytes()).unwrap();
    std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
    assert!(gate(&e, "r-id").unwrap_err().contains("Press Re-check"));
    let (_, v) = call(&e.app, "POST", "/api/lora-adapters/r/recheck", ROOT, None).await;
    assert!(v["problem"].is_null(), "{v}");
    assert!(gate(&e, "r-id").is_ok());

    // Replaced for good.
    std::fs::write(&p, &other).unwrap();
    let (st, v) = register(&e, &m).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"], "This file is different from the one TOOL recorded.");
    assert!(gate(&e, "r-id").unwrap_err().contains("choose Use the new file"));
    let (_, v) = call(&e.app, "GET", "/api/models/integrity", ROOT, None).await;
    let rec = &v["files"].as_array().unwrap()[0];
    assert_eq!(rec["status"], "changed", "{v}");
    let short = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes))[..12].to_string();
    let says = format!("SHA-256 was {}, now {}", short(&adapter_bytes()), short(&other));
    assert!(rec["detail"].as_str().unwrap().contains(&says), "{v}");

    // Accepted: still refused until registered again.
    let body = json!({ "path": m.adapter_path, "action": "accept" });
    let (st, v) = call(&e.app, "POST", "/api/models/integrity", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(gate(&e, "r-id").unwrap_err().contains("Register it again"));
    assert_eq!(registered(&e, &m).await["version_no"], 2);
    assert!(gate(&e, "r-id").is_ok());
}

#[test]
fn settings_use_the_engine_syntax() {
    let dir = Path::new("/models");
    let mut m = manifest("s", &dir.join("a.gguf"), "s-id");
    m.adapter_path = "/models/a.gguf".into();
    m.served_as.push("s2".into());
    m.serving.context = Some(4096);
    let args = |m: &Manifest| settings(m).llama_cpp.join(" ");
    assert_eq!(
        args(&m),
        "llama-server -m <path to the base model .gguf> --lora /models/a.gguf --alias s-id,s2 -c 4096"
    );
    m.serving.scale = 0.5;
    assert!(args(&m).contains("--lora-scaled /models/a.gguf:0.5 "));
    m.adapter_path = "/models/a,b.gguf".into();
    assert!(args(&m).contains("--lora-scaled \"/models/a,b.gguf:0.5\" "));
    m.adapter_path = r"C:\models\a.gguf".into();
    let s = settings(&m);
    assert!(s.llama_cpp.join(" ").contains(r"--lora-init-without-apply --lora C:\models\a.gguf "));
    assert!(s.notes.iter().any(|n| n.contains("\"scale\": 0.5")), "{:?}", s.notes);
    m.serving.engine = Serve::Ollama;
    let s = settings(&m);
    assert!(s.llama_cpp.is_empty() && s.notes[0].contains("refuse LoRA adapters"));
}

// ---------------------------------------------------------------------------
// End to end
// ---------------------------------------------------------------------------

/// Loopback engine that records every request and answers with a short stream.
async fn fake_engine() -> (std::net::SocketAddr, Arc<Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let seen = seen_bg.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = vec![0u8; 8192];
                loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                    let s = String::from_utf8_lossy(&req).to_string();
                    if let Some(h) = s.find("\r\n\r\n") {
                        let len = s[..h]
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                            .unwrap_or(0);
                        if req.len() >= h + 4 + len {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&req).to_string();
                let (kind, reply) = if text.contains("\"stream\":true") {
                    let chunk = json!({ "choices": [ { "delta": { "content": "ok" } } ] });
                    ("text/event-stream", format!("data: {chunk}\n\ndata: [DONE]\n\n"))
                } else {
                    ("application/json", json!({ "choices": [ { "message": { "content": "ok" } } ] }).to_string())
                };
                seen.lock().unwrap().push(text);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            });
        }
    });
    (addr, seen)
}

#[tokio::test]
async fn chats_reach_the_engine_only_for_a_usable_adapter() {
    let e = env();
    let (addr, seen) = fake_engine().await;
    let good = file(&e, "good.gguf", &adapter_bytes());
    let bad = file(&e, "bad.gguf", &base_bytes("llama"));
    let changed = file(&e, "changed.gguf", &adapter_bytes());
    registered(&e, &manifest("good", &good, "good-id")).await;
    registered(&e, &manifest("bad", &bad, "bad-id")).await;
    registered(&e, &manifest("changed", &changed, "changed-id")).await;
    std::fs::write(&changed, gguf(&ADAPTER_KV, &PAIRS[..2])).unwrap();

    for (model, ok) in [("good-id", true), ("bad-id", false), ("changed-id", false)] {
        for tail in ["", "/stream"] {
            let sid = e.db.create_session("c", "local_only", model, "ollama", "Auto", "Standard", "native").unwrap().id;
            let text = format!("hello {model}{tail}");
            let body = json!({ "text": text, "provider": "ollama", "model_id": model,
                "endpoint": format!("http://{addr}"), "privacy_class": "local_only" });
            let (st, v) = call(&e.app, "POST", &format!("/api/sessions/{sid}/messages{tail}"), ROOT, Some(body)).await;
            assert_eq!(st == StatusCode::OK, ok, "{model}{tail}: {st} {v}");
            if !ok {
                assert_eq!(st, StatusCode::CONFLICT, "{v}");
                assert!(v["error"].as_str().unwrap().contains("LoRA adapter"), "{v}");
            }
            let reached = seen.lock().unwrap().iter().any(|r| r.contains(&text));
            assert_eq!(reached, ok, "{model}{tail}");
        }
        // The OpenAI-compatible route takes no endpoint, so the in-process
        // provider stands in for the engine.
        let body = json!({ "model": model, "provider": "local_builtin", "messages": [{ "role": "user", "content": "hi" }] });
        let (st, v) = call(&e.app, "POST", "/v1/chat/completions", ROOT, Some(body)).await;
        assert_eq!(st, if ok { StatusCode::OK } else { StatusCode::CONFLICT }, "{model}: {v}");
    }
    let audits = e.db.list_audit_log().unwrap();
    assert!(audits.iter().any(|a| a["outcome"] == "blocked_lora_adapter"));
}

#[test]
fn manifest_rejects_entity_exclusion_licenseref_mitnc_and_revenue_capped_spdx() {
    let dir = tempfile::tempdir().unwrap();
    let adapter = dir.path().join("adapter.gguf");
    for spdx in [
        "MITNC-1.0",
        "LicenseRef-Custom",
        "licenseref-proprietary",
        "FSL-1.1-MIT",
        "PolyForm-Noncommercial-1.0.0",
        "BUSL-1.1",
        "MIT WITH Commons-Clause",
        "MIT AND LicenseRef-Custom",
        "MIT AND MITNC-1.0",
        "SSPL-1.0",
        "CC-BY-NC-4.0",
        "CC-BY-ND-4.0",
        "MIT-Excluded-Party",
        "No-Anthropic-1.0",
        "Custom-Revenue-Cap",
    ] {
        let mut m = manifest("bad-lic", &adapter, "bad-lic-id");
        m.license_chain[1].spdx = spdx.into();
        let err = m.validate().expect_err(&format!("expected rejection for {spdx}"));
        assert!(err.contains("not allowed"), "{spdx}: {err}");
    }

    // Boost Software License (BSL-1.0) is not conflated with BUSL-1.1.
    let mut boost = manifest("boost-lic", &adapter, "boost-lic-id");
    boost.license_chain[1].spdx = "BSL-1.0".into();
    assert!(boost.validate().is_ok());

    // Valid SPDX IDs and SHA-256 hex formats still pass manifest validation.
    let mut ok = manifest("good-lic", &adapter, "good-lic-id");
    ok.expected_sha256 = Some("a".repeat(64));
    assert!(ok.validate().is_ok());

    ok.expected_sha256 = Some("z".repeat(64));
    assert!(ok.validate().is_err());

    ok.expected_sha256 = Some("a".repeat(63));
    assert!(ok.validate().is_err());
}

// ---------------------------------------------------------------------------
// Live license policy check route (#41)
// ---------------------------------------------------------------------------

async fn call_no_auth(app: &Router, method: &str, uri: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

#[tokio::test]
async fn policy_check_route_enforces_vendor_exclusions_and_license_findings() {
    let e = env();
    let p = file(&e, "a.gguf", &adapter_bytes());

    // Adapter with "No Anthropic License" rider in text.
    let mut no_anth = manifest("no-anth", &p, "no-anth-id");
    no_anth.license_chain[1].text = format!("{MIT}\nNo Anthropic License\n");
    registered(&e, &no_anth).await;

    let (st, v) = call(
        &e.app,
        "GET",
        "/api/lora-adapters/no-anth/policy-check?provider=anthropic&model=claude-sonnet-4",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["name"], "no-anth");
    assert_eq!(v["version_no"], 1);
    assert_eq!(v["target_provider"], "anthropic");
    assert_eq!(v["target_model"], "claude-sonnet-4");
    assert_eq!(v["inferred_vendor"], "anthropic");
    assert_eq!(v["allowed"], false);
    assert!(
        v["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "vendor_exclusion" && f["severity"] == "block"),
        "{v}"
    );

    let (st, v) = call(
        &e.app,
        "GET",
        "/api/lora-adapters/no-anth/policy-check?provider=ollama&model=qwen3",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["inferred_vendor"], "other");
    assert_eq!(v["allowed"], true);
    assert!(v["findings"].as_array().unwrap().is_empty(), "{v}");

    // Adapter with MITNC-1.0 stored directly (valid hash) and GLM-5.4 notice in text.
    let mut mitnc_glm = manifest("mitnc-glm", &p, "mitnc-glm-id");
    mitnc_glm.license_chain[1].spdx = "MITNC-1.0".into();
    mitnc_glm.license_chain[1].text = format!("{MIT}\nGLM-5.4 license terms apply.\n");
    let sha = super::manifest::hex(&Sha256::digest(adapter_bytes()));
    let report = super::Report::default();
    super::store::insert(
        &e.db,
        super::store::NewRow {
            manifest: &mitnc_glm,
            adapter_sha256: &sha,
            base_sha256: None,
            report: &report,
        },
        "owner",
    )
    .unwrap();

    let (st, v) = call(
        &e.app,
        "GET",
        "/api/lora-adapters/mitnc-glm/policy-check?provider=ollama&model=qwen3",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["allowed"], false);
    let findings = v["findings"].as_array().unwrap();
    assert!(
        findings.iter().any(|f| f["code"] == "non_osi_or_commercial_restriction" && f["severity"] == "block"),
        "{v}"
    );
    assert!(
        findings.iter().any(|f| f["code"] == "maas_security_review"
            && f["severity"] == "warn"
            && f["requires_security_review"] == true),
        "{v}"
    );
}

#[tokio::test]
async fn policy_check_route_validates_query_auth_and_missing_adapter() {
    let e = env();
    let p = file(&e, "a.gguf", &adapter_bytes());
    registered(&e, &manifest("good", &p, "good-id")).await;

    // 401 for unauthenticated request (even with bad query params).
    let (st, v) = call_no_auth(&e.app, "GET", "/api/lora-adapters/good/policy-check?bad=1").await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{v}");

    // 403 for non-owner agent/device principals (before query parsing).
    let session = e
        .db
        .create_session("a", "local_only", "m", "ollama", "Auto", "Standard", "native")
        .unwrap()
        .id;
    let body = json!({
        "agent_id": "coder",
        "session_id": session,
        "caps": ["tools.call"],
        "max_sandbox_mode": "read_only",
        "max_depth": 1
    });
    let (st, v) = call(&e.app, "POST", "/api/principals/agents", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let agent = v["token"].as_str().unwrap().to_string();
    let (st, v) = call(&e.app, "GET", "/api/lora-adapters/good/policy-check?bad=1", &agent, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");

    // 400 with JSON error body on missing, blank, oversized, control, hidden-char, or unknown query params.
    let oversized = "x".repeat(129);
    let bad_queries = [
        "".to_string(),
        "?provider=ollama".to_string(),
        "?model=qwen3".to_string(),
        "?provider=%20%20&model=qwen3".to_string(),
        "?provider=ollama&model=".to_string(),
        format!("?provider={oversized}&model=qwen3"),
        format!("?provider=ollama&model={oversized}"),
        "?provider=ollama%0A&model=qwen3".to_string(),
        "?provider=ollama&model=qwen3%07".to_string(),
        "?provider=ollama%E2%80%8B&model=qwen3".to_string(),
        "?provider=ollama&model=qwen3%E2%80%8B".to_string(),
        "?provider=ollama&model=qwen3&extra=1".to_string(),
    ];
    for q in &bad_queries {
        let uri = format!("/api/lora-adapters/good/policy-check{q}");
        let (st, v) = call(&e.app, "GET", &uri, ROOT, None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{q}: {v}");
        assert!(v["error"].is_string(), "{q}: expected JSON error body, got {v}");
    }

    // 404 for unknown adapter name.
    let (st, v) = call(
        &e.app,
        "GET",
        "/api/lora-adapters/does-not-exist/policy-check?provider=ollama&model=qwen3",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{v}");
    assert!(v["error"].is_string(), "{v}");

    // 409 for damaged adapter record.
    sql(&e, "DROP TRIGGER lora_adapters_immutable");
    sql(&e, "UPDATE lora_adapters SET findings_json = '{}' WHERE name = 'good'");
    let (st, v) = call(
        &e.app,
        "GET",
        "/api/lora-adapters/good/policy-check?provider=ollama&model=qwen3",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].is_string(), "{v}");
}
