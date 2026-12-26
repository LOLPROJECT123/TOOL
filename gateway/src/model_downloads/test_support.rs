//! The test setup. Every request goes to a stand-in on this computer; no name
//! is looked up for real.

use super::fetch::Engine;
use super::names::{self, Space};
use super::routes::routes_with;
use crate::api::AppState;
use crate::db::Database;
use crate::egress::cred_proxy::net::Resolve;
use crate::principal::{OwnerPrincipal, Principal};
use crate::providers::keychain::MemoryFallbackKeychain;
use crate::providers::SecretVault;
use axum::body::{Body, Bytes};
use axum::http::{header, Request, StatusCode};
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tower::ServiceExt;

pub const ROOT: &str = "test-token-0123456789abcdef0123456789";
pub const REV: &str = "0123456789abcdef0123456789abcdef01234567";
pub const REPO: &str = "acme/tiny";
pub const FILE: &str = "tiny-q4.gguf";
pub const INFO: &str = "/huggingface.co/api/models/acme/tiny";
pub const TREE: &str = "/huggingface.co/api/models/acme/tiny/tree/0123456789abcdef0123456789abcdef01234567";
pub const RESOLVE: &str = "/huggingface.co/acme/tiny/resolve/0123456789abcdef0123456789abcdef01234567/tiny-q4.gguf";
pub const BLOB: &str = "/cdn-lfs.hf.co/blob";
pub const GB: u64 = 1_000_000_000;

/// A GGUF file with one long name and no tensors.
pub fn gguf(name_len: usize) -> Vec<u8> {
    let mut b = b"GGUF".to_vec();
    b.extend_from_slice(&3u32.to_le_bytes());
    b.extend_from_slice(&0u64.to_le_bytes());
    b.extend_from_slice(&1u64.to_le_bytes());
    b.extend_from_slice(&12u64.to_le_bytes());
    b.extend_from_slice(b"general.name");
    b.extend_from_slice(&8u32.to_le_bytes());
    b.extend_from_slice(&(name_len as u64).to_le_bytes());
    b.extend(std::iter::repeat(b'a').take(name_len));
    b
}

pub fn sha(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

// ---- stand-in --------------------------------------------------------------

#[derive(Clone)]
pub enum Sends {
    /// With its length.
    All(Vec<u8>),
    /// Without saying how long it is.
    Unsized(Vec<u8>),
    /// These bytes, then nothing more, ever.
    Stall(Vec<u8>),
    /// Never answers.
    Hang,
}

#[derive(Clone)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub sends: Sends,
}

pub fn reply(status: u16, sends: Sends) -> Reply {
    Reply { status, headers: Vec::new(), sends }
}

pub fn ok_json(v: Value) -> Reply {
    reply(200, Sends::All(v.to_string().into_bytes()))
}

pub fn redirect(to: &str) -> Reply {
    Reply { status: 302, headers: vec![("location", to.into())], sends: Sends::All(Vec::new()) }
}

#[derive(Clone, Default)]
pub struct StandIn {
    pub base: String,
    replies: Arc<Mutex<HashMap<String, Reply>>>,
    /// (path, the whole request line and headers)
    seen: Arc<Mutex<Vec<(String, String)>>>,
    pub on_hit: Arc<Mutex<Option<Box<dyn Fn(&str) + Send>>>>,
}

impl StandIn {
    async fn start() -> StandIn {
        let mut s = StandIn::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        s.base = format!("http://{}", listener.local_addr().unwrap());
        let inner = s.clone();
        let app = Router::new().fallback(move |req: Request<Body>| {
            let s = inner.clone();
            async move {
                let path = req.uri().path().to_string();
                let headers: Vec<String> =
                    req.headers().iter().map(|(k, v)| format!("{k}: {}", String::from_utf8_lossy(v.as_bytes()))).collect();
                s.seen.lock().unwrap().push((path.clone(), format!("{}\n{}", req.uri(), headers.join("\n"))));
                if let Some(f) = s.on_hit.lock().unwrap().as_ref() {
                    f(&path);
                }
                let r = s.replies.lock().unwrap().get(&path).cloned().unwrap_or_else(|| reply(404, Sends::All(Vec::new())));
                let body = match r.sends {
                    Sends::All(b) => Body::from(b),
                    Sends::Unsized(b) => {
                        Body::from_stream(futures_util::stream::iter([Ok::<_, std::io::Error>(Bytes::from(b))]))
                    }
                    Sends::Stall(b) => Body::from_stream(
                        futures_util::stream::iter([Ok::<_, std::io::Error>(Bytes::from(b))])
                            .chain(futures_util::stream::pending()),
                    ),
                    Sends::Hang => std::future::pending().await,
                };
                let mut res = axum::response::Response::builder().status(r.status);
                for (k, v) in &r.headers {
                    res = res.header(*k, v);
                }
                res.body(body).unwrap()
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        s
    }

    pub fn answer(&self, path: &str, r: Reply) {
        self.replies.lock().unwrap().insert(path.into(), r);
    }

    pub fn hits(&self, path: &str) -> usize {
        self.seen.lock().unwrap().iter().filter(|(p, _)| p == path).count()
    }

    pub fn total(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    pub fn requests(&self, path: &str) -> Vec<String> {
        self.seen.lock().unwrap().iter().filter(|(p, _)| p == path).map(|(_, r)| r.clone()).collect()
    }
}

// ---- names and disk ---------------------------------------------------------

pub struct Names(pub HashMap<&'static str, &'static str>);

impl Resolve for Names {
    fn lookup(&self, host: &str, _: u16) -> std::io::Result<Vec<IpAddr>> {
        Ok(vec![self.0.get(host).unwrap_or(&"93.184.216.34").parse().unwrap()])
    }
}

// ---- gateway ---------------------------------------------------------------

pub struct Env {
    pub dir: tempfile::TempDir,
    pub state: AppState,
    pub stand_in: StandIn,
    /// Free bytes on the pretend disk.
    pub free: Arc<AtomicU64>,
    pub engine: Engine,
    pub app: Router,
    pub content: Vec<u8>,
}

fn state(dir: &std::path::Path) -> AppState {
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.to_path_buf();
    cfg.db_path = dir.join("harness.db");
    cfg.auth_token = ROOT.into();
    AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault: SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default())),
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
    }
}

pub fn app_for(state: &AppState, engine: Engine, who: Principal) -> Router {
    routes_with(engine).layer(axum::Extension(who)).with_state(state.clone())
}

pub fn owner() -> Principal {
    Principal::Owner(OwnerPrincipal { session_id: None })
}

pub fn model_info(license: &str) -> Value {
    json!({ "id": REPO, "sha": REV, "gated": false, "private": false, "cardData": { "license": license } })
}

pub fn listing(content: &[u8]) -> Value {
    json!([
        { "type": "directory", "path": "extra", "size": 0 },
        { "type": "file", "path": FILE, "size": content.len(), "lfs": { "oid": sha(content), "size": content.len() } },
        { "type": "file", "path": "README.md", "size": 10 }
    ])
}

/// A stand-in that lists one good file, sent from a second host.
pub async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let state = state(dir.path());
    let stand_in = StandIn::start().await;
    let free = Arc::new(AtomicU64::new(500 * GB));
    let mut engine = Engine::default();
    engine.stand_in = Some(stand_in.base.clone());
    engine.resolver = Arc::new(Names(HashMap::from([("private.hf.co", "10.0.0.1"), ("here.hf.co", "127.0.0.1")])));
    let seen = free.clone();
    engine.disk = Arc::new(move |_| Some(Space { free: seen.load(Ordering::SeqCst), total: 1000 * GB }));
    let app = app_for(&state, engine.clone(), owner());
    let content = gguf(100_000);
    let e = Env { dir, state, stand_in, free, engine, app, content };
    e.hub("apache-2.0");
    e.stand_in.answer(TREE, ok_json(listing(&e.content)));
    e.stand_in.answer(RESOLVE, redirect("https://cdn-lfs.hf.co/blob?sig=abc"));
    e.stand_in.answer(BLOB, reply(200, Sends::All(e.content.clone())));
    e
}

pub async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:7700")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let req = match body {
        Some(v) => b.header(header::CONTENT_TYPE, "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

impl Env {
    /// Both questions about the model itself.
    pub fn hub(&self, license: &str) {
        self.stand_in.answer(INFO, ok_json(model_info(license)));
        self.stand_in.answer(&format!("{INFO}/revision/{REV}"), ok_json(model_info(license)));
    }

    pub fn start_body() -> Value {
        json!({ "repo": REPO, "revision": REV, "file": FILE, "license_seen": "apache-2.0", "accepted": true })
    }

    pub async fn start(&self) -> (StatusCode, Value) {
        call(&self.app, "POST", "/model-downloads", ROOT, Some(Self::start_body())).await
    }

    pub async fn post(&self, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        call(&self.app, "POST", uri, ROOT, body).await
    }

    pub async fn rows(&self) -> Vec<Value> {
        let (st, v) = call(&self.app, "GET", "/model-downloads", ROOT, None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        v["downloads"].as_array().unwrap().clone()
    }

    pub async fn row(&self, id: &str) -> Value {
        self.rows().await.into_iter().find(|r| r["id"] == id).expect("row")
    }

    /// The row once nothing of the transfer runs any more.
    pub async fn finished(&self, id: &str) -> Value {
        let begun = Instant::now();
        while self.engine.slot.lock().unwrap().is_some() || !self.engine.recording.lock().unwrap().is_empty() {
            assert!(begun.elapsed() < Duration::from_secs(20), "the transfer did not end");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.row(id).await
    }

    /// Start, and wait for the end.
    pub async fn download(&self) -> Value {
        let (st, v) = self.start().await;
        assert_eq!(st, StatusCode::OK, "{v}");
        self.finished(v["id"].as_str().unwrap()).await
    }

    pub async fn until(&self, what: impl Fn() -> bool) {
        let begun = Instant::now();
        while !what() {
            assert!(begun.elapsed() < Duration::from_secs(20), "waited too long");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub fn models(&self) -> PathBuf {
        self.dir.path().join("models")
    }

    pub fn dest(&self) -> PathBuf {
        self.models().join("acme").join("tiny").join(FILE)
    }

    pub fn part(&self) -> PathBuf {
        names::part_of(&self.dest())
    }

    pub fn lock(&self, on: bool) {
        self.state.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": on }), true).unwrap();
    }
}

/// A link, or a junction where Windows allows no links.
pub fn link_dir(target: &std::path::Path, link: &std::path::Path) -> bool {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link).is_ok();
    #[cfg(windows)]
    return std::os::windows::fs::symlink_dir(target, link).is_ok()
        || std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|o| o.status.success());
}
