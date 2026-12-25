//! Load and unload local models (#117, #118).
//!
//! Ollama is asked through its documented empty `/api/generate` request with
//! `keep_alive`. llama.cpp is started and stopped through `engine_host`, which
//! makes all its own checks. What is shown as loaded is what the engine
//! reports (`/api/ps`, the server's status): an accepted request is not enough.
//!
//! Every route is owner only.

use super::choose::{Badge, Entry, Fit, Group, Key, NOT_SENT};
use super::gather::{self, Engines};
use super::{fail, DEFAULT_CONTEXT};
use crate::api::AppState;
use crate::db::Database;
use crate::engine_host::{Host, Phase, StartRequest};
use crate::principal::OwnerOnly;
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// The owner's switch for loading while they type. Off unless turned on.
const PREDICTIVE_KEY: &str = "model_picker.predictive_load";
const OLLAMA: &str = "ollama";
const LLAMACPP: &str = "llamacpp";
const MAX_REASON: usize = 300;
const ONE_AT_A_TIME: &str = "Another load or unload is in progress for this engine. Wait for it or cancel it.";
const ONLY_HERE: &str = "TOOL only loads models in Ollama on this computer.";
const IN_USE: &str = "That model is answering in TOOL right now. Wait for the reply or stop it first.";
const MAY_BE_IN_USE: &str = "That model may still be answering: a request for it was never marked finished.";
const STARTING: &str = "starting";
const TYPING_OFF: &str = "Loading while you type is off.";
const CONTEXT_RANGE: std::ops::RangeInclusive<u32> = 256..=1_048_576;
const CANCELLED: &str = "TOOL stopped waiting and closed its request. Ollama may still finish loading it; the list shows what Ollama reports.";

#[derive(Debug, Clone)]
pub struct LoadConfig {
    /// How long one Ollama load request may take.
    pub load_limit: Duration,
    /// How long an unload or a "what is loaded" request may take after it.
    pub request_limit: Duration,
    /// The least time between two loads started by typing.
    pub cooldown: Duration,
    /// How often the engine is asked again before the answer is taken.
    pub confirm_tries: u32,
    pub confirm_pause: Duration,
}

impl Default for LoadConfig {
    fn default() -> Self {
        LoadConfig {
            load_limit: crate::providers::net::waits().model_load,
            request_limit: Duration::from_secs(10),
            cooldown: Duration::from_secs(60),
            confirm_tries: 10,
            confirm_pause: Duration::from_millis(300),
        }
    }
}

#[derive(Debug, Default)]
struct Cancel {
    asked: AtomicBool,
    wake: Notify,
    /// The new llama.cpp server is being started: stopping it is this cancel.
    started: AtomicBool,
}

struct Busy {
    model: String,
    action: &'static str,
    cancel: Arc<Cancel>,
}

#[derive(Debug, Clone, Serialize)]
struct Last {
    model: String,
    action: &'static str,
    result: &'static str,
    message: String,
}

#[derive(Default)]
struct Inner {
    busy: HashMap<&'static str, Busy>,
    last: HashMap<&'static str, Last>,
    /// When typing last looked at loading, or the owner last unloaded.
    held_since: Option<Instant>,
    /// Typing is deciding whether to load. Not shown, and blocks no owner action.
    deciding: bool,
    /// Actions that have taken a slot, so typing sees that one happened.
    actions: u64,
}

/// Runs between the checks and the stop of a replacement.
#[cfg(test)]
type Hook = Box<dyn FnOnce(&AtomicBool) + Send>;

/// One action at a time per engine.
#[derive(Clone)]
pub struct Loads {
    pub(super) engines: Engines,
    config: LoadConfig,
    /// Reservations older than this gateway run are left from a stopped one.
    since: DateTime<Utc>,
    inner: Arc<Mutex<Inner>>,
    #[cfg(test)]
    pub(super) before_stop: Arc<Mutex<Option<Hook>>>,
}

/// An engine's one action slot, free again when dropped.
struct Slot {
    inner: Arc<Mutex<Inner>>,
    engine: &'static str,
    cancel: Arc<Cancel>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        lock(&self.inner).busy.remove(self.engine);
    }
}

/// Typing's look, over when dropped.
struct Deciding(Arc<Mutex<Inner>>);

impl Drop for Deciding {
    fn drop(&mut self) {
        lock(&self.0).deciding = false;
    }
}

fn lock(inner: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn global() -> &'static Loads {
    static L: OnceLock<Loads> = OnceLock::new();
    L.get_or_init(|| Loads::new(Engines::default(), LoadConfig::default()))
}

/// A model as audit rows and messages name it: a path is its file name.
fn label(model_id: &str) -> String {
    // Either system's form, on either system.
    let drive = model_id.get(1..3) == Some(":/");
    let path_like = drive || std::path::Path::new(model_id).is_absolute() || model_id.starts_with(['/', '.']) || model_id.contains('\\');
    let name = if path_like { model_id.rsplit(['/', '\\']).next().unwrap_or(model_id) } else { model_id };
    name.chars().take(200).collect()
}

fn short(text: &str) -> String {
    text.chars().take(MAX_REASON).collect()
}

pub(super) fn audit(db: &Database, actor: &str, action: &str, engine: &str, model: &str, result: &str, reason: &str) {
    let what = json!({ "action": action, "engine": engine, "model": label(model) });
    if let Err(e) = db.record_audit("model_load", actor, "model_load", &what.to_string(), "n/a", None, Some(actor), result, reason) {
        tracing::warn!(error = %e, "could not write the model load audit row");
    }
}

/// Ollama adds `:latest` to a name that has no tag.
fn same_model(a: &str, b: &str) -> bool {
    let full = |s: &str| {
        let s = s.trim().to_ascii_lowercase();
        if s.rsplit('/').next().is_some_and(|n| n.contains(':')) { s } else { format!("{s}:latest") }
    };
    full(a) == full(b)
}

pub(super) fn predictive_on(state: &AppState) -> bool {
    matches!(state.db.get_setting(PREDICTIVE_KEY), Ok(Some((v, _))) if v == json!(true))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Default)]
#[serde(rename_all = "snake_case")]
enum InUse {
    #[default]
    No,
    Maybe,
    Yes,
}

/// One model Ollama says it has loaded.
#[derive(Debug, Clone, Serialize)]
struct Resident {
    model: String,
    memory_gb: Option<f64>,
    gpu_memory_gb: Option<f64>,
    until: Option<String>,
    /// Answering in TOOL right now.
    in_use: InUse,
}

#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Keep {
    /// Ollama's own setting.
    #[default]
    Default,
    FiveMinutes,
    ThirtyMinutes,
    UntilUnload,
}

impl Keep {
    fn value(self) -> Option<Value> {
        match self {
            Keep::Default => None,
            Keep::FiveMinutes => Some(json!("5m")),
            Keep::ThirtyMinutes => Some(json!("30m")),
            Keep::UntilUnload => Some(json!(-1)),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct LoadReq {
    pub provider: String,
    pub model_id: String,
    pub hosted: bool,
    pub keep: Keep,
    pub confirm_too_large: bool,
    /// Stop the model TOOL's llama.cpp server is running now.
    pub replace: bool,
    /// Unload although the model may still be answering.
    pub confirm_in_use: bool,
    /// The llama-server to use, when there is more than one.
    pub program: Option<String>,
    /// llama.cpp only: the context size the owner chose.
    pub context: Option<u32>,
}

/// How an Ollama request ended.
enum Sent {
    Accepted,
    Refused(String),
    TimedOut,
    NoAnswer,
    Cancelled,
}

fn refuse(status: StatusCode, why: impl Into<String>) -> Response {
    fail(status, why)
}

fn needs(what: &str, why: String, extra: Value) -> Response {
    let mut body = json!({ "error": why, "needs": what });
    if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        body.extend(extra.clone());
    }
    (StatusCode::CONFLICT, Json(body)).into_response()
}

impl Loads {
    pub fn new(engines: Engines, config: LoadConfig) -> Loads {
        Loads {
            engines,
            config,
            since: Utc::now(),
            inner: Arc::default(),
            #[cfg(test)]
            before_stop: Arc::default(),
        }
    }

    /// A gateway that has been running since `since`.
    #[cfg(test)]
    pub(crate) fn running_since(mut self, since: DateTime<Utc>) -> Loads {
        self.since = since;
        self
    }

    fn slot(&self, engine: &'static str, model: &str, action: &'static str) -> Result<Slot, Response> {
        let mut inner = lock(&self.inner);
        if inner.busy.contains_key(engine) {
            return Err(refuse(StatusCode::CONFLICT, ONE_AT_A_TIME));
        }
        let cancel = Arc::new(Cancel::default());
        inner.busy.insert(engine, Busy { model: model.into(), action, cancel: cancel.clone() });
        inner.actions += 1;
        Ok(Slot { inner: self.inner.clone(), engine, cancel })
    }

    fn finish(&self, slot: Slot, db: &Database, actor: &str, model: &str, action: &'static str, result: &'static str, message: String) {
        // The message can quote an engine, and so a path: it is not recorded.
        audit(db, actor, action, slot.engine, model, result, "");
        lock(&self.inner).last.insert(slot.engine, Last { model: model.into(), action, result, message });
    }

    /// Is a local model with this name answering a request TOOL sent? Chats
    /// and other calls through the spend gate hold a reservation until the
    /// reply ends, fails or is stopped. A reservation can be left behind by a
    /// gateway that ended, so one from before this run only may be answering.
    /// Benchmarks and other programs' requests are not seen.
    fn in_use(&self, db: &Database, model: &str) -> InUse {
        let rows: anyhow::Result<Vec<(String, String, String)>> = db.with_conn(|c| {
            let mut q = c.prepare("SELECT provider, model_id, created_at FROM spend_ledger WHERE status = 'reserved'")?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        });
        let Ok(rows) = rows else { return InUse::Maybe };
        // However long ago: a reply that keeps arriving has no total limit.
        let fresh = |at: &str| DateTime::parse_from_rfc3339(at).is_ok_and(|at| at >= self.since);
        rows.iter()
            .filter(|(provider, id, _)| (crate::providers::is_local_engine(provider) || provider == "openai_compat") && same_model(id, model))
            .map(|(_, _, at)| if fresh(at) { InUse::Yes } else { InUse::Maybe })
            .max()
            .unwrap_or(InUse::No)
    }

    /// Never stop a model that is answering. Where that cannot be told, the
    /// owner decides.
    fn free_to_stop(&self, db: &Database, model: &str, confirmed: bool) -> Result<(), Response> {
        match self.in_use(db, model) {
            InUse::Yes => Err(refuse(StatusCode::CONFLICT, IN_USE)),
            InUse::Maybe if !confirmed => Err(needs("confirm_in_use", MAY_BE_IN_USE.into(), json!({}))),
            _ => Ok(()),
        }
    }

    fn ollama_root(&self) -> Result<&str, Response> {
        if gather::is_local_http(&self.engines.ollama) {
            Ok(&self.engines.ollama)
        } else {
            Err(refuse(StatusCode::CONFLICT, ONLY_HERE))
        }
    }

    fn client(&self, limit: Duration) -> Result<reqwest::Client, Response> {
        (self.engines.build_client)(limit).ok_or_else(|| refuse(StatusCode::INTERNAL_SERVER_ERROR, "The request could not be prepared."))
    }

    /// What Ollama reports as loaded, or None if it cannot be told.
    async fn resident(&self, client: &reqwest::Client) -> Option<Vec<Resident>> {
        let root = self.ollama_root().ok()?;
        let reply = client.get(format!("{root}/api/ps")).send().await.ok()?.error_for_status().ok()?;
        let body = gather::bounded_json(reply).await?;
        let gb = |v: &Value| v.as_f64().filter(|b| *b > 0.0).map(|b| (b / (1u64 << 30) as f64 * 100.0).round() / 100.0);
        Some(
            body["models"]
                .as_array()?
                .iter()
                .take(100)
                .filter_map(|m| {
                    Some(Resident {
                        model: m["name"].as_str()?.chars().take(200).collect(),
                        memory_gb: gb(&m["size"]),
                        gpu_memory_gb: gb(&m["size_vram"]),
                        until: m["expires_at"].as_str().map(|s| s.chars().take(64).collect()),
                        in_use: InUse::No,
                    })
                })
                .collect(),
        )
    }

    /// Ask until the engine's answer is the wanted one, or the tries run out.
    async fn confirm(&self, client: &reqwest::Client, model: &str, wanted: bool) -> Option<bool> {
        let mut seen = None;
        for i in 0..self.config.confirm_tries.max(1) {
            if i > 0 {
                tokio::time::sleep(self.config.confirm_pause).await;
            }
            seen = self.resident(client).await.map(|all| all.iter().any(|r| same_model(&r.model, model)));
            if seen == Some(wanted) {
                break;
            }
        }
        seen
    }

    /// The entry the list shows for this request, if it may be loaded.
    async fn loadable(&self, state: &AppState, req: &LoadReq) -> Result<Entry, Response> {
        let key = Key { provider: req.provider.clone(), model_id: req.model_id.clone(), hosted: req.hosted };
        let got = gather::gather_for(state, &self.engines, DEFAULT_CONTEXT, Some(&key)).await;
        let Some(e) = got.entries.into_iter().find(|e| key.is(e)) else {
            return Err(refuse(StatusCode::NOT_FOUND, "That model is not available."));
        };
        if let Some(check) = e.file_check.as_ref().filter(|c| c.blocked || c.status == "unreadable") {
            return Err(refuse(StatusCode::CONFLICT, format!("This model cannot be loaded: {}", check.detail)));
        }
        if let Some(why) = e.not_for_chat {
            return Err(refuse(StatusCode::CONFLICT, why));
        }
        if e.group != Group::Device {
            return Err(refuse(StatusCode::CONFLICT, NOT_SENT));
        }
        Ok(e)
    }

    /// The question the send path asks: does the model really run here?
    async fn runs_here(&self, model: &str) -> Result<(), Response> {
        let base = format!("{}/v1", self.ollama_root()?);
        crate::providers::model_origin::check(OLLAMA, &base, model).await.map_err(|why| refuse(StatusCode::CONFLICT, why.to_string()))
    }

    fn too_large(e: &Entry, fit: &Fit, req: &LoadReq) -> Result<(), Response> {
        if fit.badge == Badge::TooLarge && e.loaded.value != Some(true) && !req.confirm_too_large {
            let why = format!("{} Loading it may fail or slow this computer down.", fit.reason);
            return Err(needs("confirm_too_large", why, json!({})));
        }
        Ok(())
    }

    /// Start loading. Returns at once; the engine says later what happened.
    pub async fn load(&self, state: &AppState, actor: String, req: LoadReq) -> Result<(), Response> {
        match req.provider.as_str() {
            OLLAMA => self.load_ollama(state, actor, req).await,
            LLAMACPP => self.start_llama(state, actor, req).await,
            "lmstudio" => Err(refuse(StatusCode::CONFLICT, "Load it in LM Studio.")),
            _ => Err(refuse(StatusCode::CONFLICT, "TOOL cannot load this model.")),
        }
    }

    async fn load_ollama(&self, state: &AppState, actor: String, req: LoadReq) -> Result<(), Response> {
        self.ollama_root()?;
        let slot = self.slot(OLLAMA, &req.model_id, "load")?;
        let e = self.loadable(state, &req).await?;
        Self::too_large(&e, &e.fit, &req)?;
        self.runs_here(&e.model_id).await?;
        self.send_load(state, actor, slot, e.model_id, req.keep)
    }

    fn send_load(&self, state: &AppState, actor: String, slot: Slot, model: String, keep: Keep) -> Result<(), Response> {
        // Built before any time limit starts: building can be slow.
        let loader = self.client(self.config.load_limit)?;
        let asker = self.client(self.config.request_limit)?;
        let mut body = json!({ "model": model, "stream": false });
        if let Some(keep) = keep.value() {
            body["keep_alive"] = keep;
        }
        let (loads, db) = (self.clone(), state.db.clone());
        tokio::spawn(async move {
            let cancel = slot.cancel.clone();
            let sent = tokio::select! {
                biased;
                _ = cancel.wake.notified() => Sent::Cancelled,
                sent = loads.generate(&loader, &body) => sent,
            };
            let (result, message) = match sent {
                Sent::Cancelled => ("cancelled", CANCELLED.to_string()),
                sent => {
                    let listed = loads.confirm(&asker, &model, true).await;
                    loaded_result(sent, listed, loads.config.load_limit)
                }
            };
            loads.finish(slot, &db, &actor, &model, "load", result, message);
        });
        Ok(())
    }

    async fn generate(&self, client: &reqwest::Client, body: &Value) -> Sent {
        let Ok(root) = self.ollama_root() else { return Sent::NoAnswer };
        match client.post(format!("{root}/api/generate")).json(body).send().await {
            Ok(reply) if reply.status().is_success() => match gather::bounded_json(reply).await {
                Some(v) if v.get("error").is_none() => Sent::Accepted,
                Some(v) => Sent::Refused(short(v["error"].as_str().unwrap_or("an error"))),
                None => Sent::NoAnswer,
            },
            Ok(reply) => {
                let status = reply.status().as_u16();
                let why = gather::bounded_json(reply).await.and_then(|v| v["error"].as_str().map(short));
                Sent::Refused(why.unwrap_or_else(|| format!("HTTP {status}")))
            }
            Err(e) if e.is_timeout() => Sent::TimedOut,
            Err(_) => Sent::NoAnswer,
        }
    }

    pub async fn unload(&self, state: &AppState, actor: String, req: LoadReq) -> Result<(), Response> {
        match req.provider.as_str() {
            OLLAMA => self.unload_ollama(state, actor, req).await,
            LLAMACPP if req.hosted => self.stop_llama(state, actor, req).await,
            LLAMACPP => Err(refuse(StatusCode::CONFLICT, "TOOL did not start that server, so it cannot stop it.")),
            "lmstudio" => Err(refuse(StatusCode::CONFLICT, "Unload it in LM Studio.")),
            _ => Err(refuse(StatusCode::CONFLICT, "TOOL cannot unload this model.")),
        }
    }

    async fn unload_ollama(&self, state: &AppState, actor: String, req: LoadReq) -> Result<(), Response> {
        let confirmed = req.confirm_in_use;
        let model = req.model_id;
        self.ollama_root()?;
        let slot = self.slot(OLLAMA, &model, "unload")?;
        let asker = self.client(self.config.request_limit)?;
        let Some(listed) = self.resident(&asker).await else {
            return Err(refuse(StatusCode::BAD_GATEWAY, "TOOL could not tell what is loaded: Ollama did not answer."));
        };
        if !listed.iter().any(|r| same_model(&r.model, &model)) {
            return Err(refuse(StatusCode::CONFLICT, "Ollama does not list that model as loaded."));
        }
        self.runs_here(&model).await?;
        self.free_to_stop(&state.db, &model, confirmed)?;
        // Typing does not bring back what the owner just removed.
        lock(&self.inner).held_since = Some(Instant::now());
        let (loads, db) = (self.clone(), state.db.clone());
        tokio::spawn(async move {
            let body = json!({ "model": model, "stream": false, "keep_alive": 0 });
            let sent = loads.generate(&asker, &body).await;
            let (result, message) = match loads.confirm(&asker, &model, false).await {
                Some(false) => ("not_loaded", "Ollama no longer lists it.".to_string()),
                Some(true) => match sent {
                    Sent::Refused(why) => ("still_loaded", format!("Ollama refused: {why}")),
                    _ => ("still_loaded", "Ollama still lists it. It may be finishing a request.".to_string()),
                },
                None => ("unknown", "TOOL could not tell whether it was unloaded: Ollama did not answer.".to_string()),
            };
            loads.finish(slot, &db, &actor, &model, "unload", result, message);
        });
        Ok(())
    }

    fn host(&self) -> Host {
        crate::engine_host::handle(self.engines.host.as_ref())
    }

    /// Start the file through `engine_host`, the only way TOOL starts a server.
    async fn start_llama(&self, state: &AppState, actor: String, req: LoadReq) -> Result<(), Response> {
        if req.hosted {
            return Err(refuse(StatusCode::CONFLICT, "That server is already running or starting."));
        }
        if req.context.is_some_and(|c| !CONTEXT_RANGE.contains(&c)) {
            return Err(refuse(StatusCode::BAD_REQUEST, "The context size must be from 256 to 1048576 tokens."));
        }
        let slot = self.slot(LLAMACPP, &req.model_id, "start")?;
        let e = self.loadable(state, &req).await?;
        if e.hosted {
            return Err(refuse(StatusCode::CONFLICT, "That model's server is already running."));
        }
        if !std::path::Path::new(&e.model_id).is_absolute() {
            return Err(refuse(StatusCode::CONFLICT, "TOOL can only start a model file."));
        }
        // The owner's size, else the suggested one, else the size the memory
        // estimate was worked out for.
        let context = req
            .context
            .or_else(|| e.suggested_ctx.as_ref().and_then(|s| s.tokens).and_then(|t| u32::try_from(t).ok()))
            .or_else(|| e.fit.sum.as_ref().and_then(|s| u32::try_from(s.context_tokens).ok()))
            .filter(|c| CONTEXT_RANGE.contains(c));
        let at_that_size = context.and_then(|c| gather::fit_at(&e, c.into()));
        Self::too_large(&e, at_that_size.as_ref().unwrap_or(&e.fit), &req)?;
        let host = self.host();
        let model_file = crate::engine_host::model_id_of(&e.model_id);
        let now = host.status().await;
        let running = matches!(now.state, Phase::Starting | Phase::Ready);
        if running {
            let name = now.run.as_ref().map(|r| r.model_name.clone());
            if now.run.as_ref().is_some_and(|r| r.settings.model_id == model_file) {
                return Err(refuse(StatusCode::CONFLICT, "That model's server is already running."));
            }
            let shown = name.clone().unwrap_or_else(|| "another model".into());
            if !req.replace {
                let why = format!("TOOL's llama.cpp server runs one model. Starting this one stops {shown}.");
                return Err(needs("replace", why, json!({ "running": shown })));
            }
            if let Some(name) = name.as_deref() {
                self.free_to_stop(&state.db, name, req.confirm_in_use)?;
            }
        }
        // What engine_host would refuse is found out before anything is stopped.
        let found = {
            let (host, db, data) = (host.clone(), state.db.clone(), state.config.data_dir.clone());
            match tokio::task::spawn_blocking(move || host.options(&db, &data)).await {
                Ok(Ok(o)) => o,
                _ => return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "Could not look for llama-server.")),
            }
        };
        if !found.models.iter().any(|m| m.id == model_file && m.usable) {
            return Err(refuse(StatusCode::CONFLICT, "TOOL cannot start that file: it is not recorded or did not pass its checks."));
        }
        let mut programs = found.programs;
        let program = match req.program.clone() {
            Some(p) if programs.iter().any(|f| f.path == p) => p,
            Some(_) => return Err(refuse(StatusCode::CONFLICT, "That is not one of the llama-server programs found on this computer.")),
            None => match programs.len() {
                0 => return Err(refuse(StatusCode::CONFLICT, "No llama-server was found on this computer.")),
                1 => programs.remove(0).path,
                _ => {
                    let why = "Choose which llama-server to use.".to_string();
                    return Err(needs("program", why, json!({ "programs": programs })));
                }
            },
        };
        let old = now.run.filter(|_| running).map(|r| r.model_name);
        let confirmed = req.confirm_in_use;
        let start = StartRequest { program, model_id: model_file, context, ..Default::default() };
        let (loads, db, data, model) = (self.clone(), state.db.clone(), state.config.data_dir.clone(), e.model_id);
        tokio::spawn(async move {
            let cancel = slot.cancel.clone();
            #[cfg(test)]
            if let Some(hook) = loads.before_stop.lock().unwrap().take() {
                hook(&cancel.asked);
            }
            let shown = old.clone().unwrap_or_else(|| "The other model".into());
            // Nothing is awaited between these looks and the stop.
            let answering = old.as_deref().is_some_and(|n| loads.free_to_stop(&db, n, confirmed).is_err());
            let (result, message) = if cancel.asked.load(Ordering::SeqCst) {
                ("cancelled", "Cancelled before anything was stopped or started.".to_string())
            } else if answering {
                ("not_loaded", format!("Not started: {shown} is answering, or may be. It was left running."))
            } else {
                if running {
                    host.stop(&db, &actor).await;
                }
                let stopped = if running { format!(" {shown} was stopped.") } else { String::new() };
                cancel.started.store(true, Ordering::SeqCst);
                if cancel.asked.load(Ordering::SeqCst) {
                    ("cancelled", format!("Cancelled: the new server was not started.{stopped}"))
                } else {
                    match host.start(db.clone(), data, actor.clone(), start).await {
                        Ok(()) if cancel.asked.load(Ordering::SeqCst) => {
                            host.stop(&db, &actor).await;
                            ("cancelled", format!("The new server was stopped.{stopped}"))
                        }
                        Ok(()) => (STARTING, "The server is starting.".to_string()),
                        Err((_, why)) => ("not_loaded", format!("{}{stopped}", short(&why))),
                    }
                }
            };
            loads.finish(slot, &db, &actor, &model, "start", result, message);
        });
        Ok(())
    }

    async fn stop_llama(&self, state: &AppState, actor: String, req: LoadReq) -> Result<(), Response> {
        let confirmed = req.confirm_in_use;
        let model = req.model_id;
        let slot = self.slot(LLAMACPP, &model, "stop")?;
        let host = self.host();
        let now = host.status().await;
        let ours = matches!(now.state, Phase::Starting | Phase::Ready) && now.run.as_ref().is_some_and(|r| r.model_name == model);
        if !ours {
            return Err(refuse(StatusCode::CONFLICT, "TOOL's server is not running that model."));
        }
        self.free_to_stop(&state.db, &model, confirmed)?;
        let (loads, db) = (self.clone(), state.db.clone());
        // A task of its own: a caller that goes away does not leave it half done.
        let task = tokio::spawn(async move {
            host.stop(&db, &actor).await;
            let (result, message) = match host.status().await.state {
                Phase::Stopped => ("not_loaded", "The server was stopped.".to_string()),
                _ => ("unknown", "TOOL could not tell whether the server ended.".to_string()),
            };
            loads.finish(slot, &db, &actor, &model, "stop", result, message);
        });
        task.await.map_err(|_| refuse(StatusCode::INTERNAL_SERVER_ERROR, "The stop failed."))
    }

    /// Cancel what is loading. Returns what that could do.
    pub async fn cancel(&self, state: &AppState, actor: &str, engine: &str) -> Result<&'static str, Response> {
        let nothing = || refuse(StatusCode::CONFLICT, "Nothing is loading.");
        let busy = |engine: &str| {
            let inner = lock(&self.inner);
            inner.busy.get(engine).filter(|b| matches!(b.action, "load" | "start")).map(|b| (b.model.clone(), b.cancel.clone()))
        };
        match engine {
            OLLAMA => {
                let (model, cancel) = busy(OLLAMA).ok_or_else(nothing)?;
                cancel.asked.store(true, Ordering::SeqCst);
                cancel.wake.notify_one();
                audit(&state.db, actor, "cancel", OLLAMA, &model, "ok", "");
                Ok(CANCELLED)
            }
            LLAMACPP => {
                let pending = busy(LLAMACPP);
                if let Some((_, cancel)) = &pending {
                    cancel.asked.store(true, Ordering::SeqCst);
                }
                let host = self.host();
                let now = host.status().await;
                // While a replacement is still waiting, a server that is
                // starting is the old one: it is left alone.
                let ours = pending.as_ref().map_or(true, |p| p.1.started.load(Ordering::SeqCst));
                let starting = now.state == Phase::Starting && ours;
                if pending.is_none() && !starting {
                    return Err(nothing());
                }
                let model = pending.map(|p| p.0).or_else(|| now.run.map(|r| r.model_name)).unwrap_or_default();
                if starting {
                    host.stop(&state.db, actor).await;
                }
                audit(&state.db, actor, "cancel", LLAMACPP, &model, "ok", "");
                Ok(if starting { "The server was stopped." } else { "Cancel asked. The list shows what is running." })
            }
            _ => Err(nothing()),
        }
    }

    /// Load the model the owner is typing to, if they turned that on. Only an
    /// Ollama model that is installed here, fits and passed its checks.
    /// Returns why nothing was started.
    pub(super) async fn predict(&self, state: &AppState, actor: String, provider: &str, model_id: &str) -> Result<(), &'static str> {
        if !predictive_on(state) {
            return Err(TYPING_OFF);
        }
        if provider != OLLAMA {
            return Err("Only Ollama models are loaded while you type.");
        }
        if self.ollama_root().is_err() {
            return Err(ONLY_HERE);
        }
        // A look counts for the cooldown, so typing asks the engine rarely.
        let (_deciding, actions) = {
            let mut inner = lock(&self.inner);
            if inner.deciding || inner.busy.contains_key(OLLAMA) {
                return Err("Another load or unload is in progress.");
            }
            if inner.held_since.is_some_and(|t| t.elapsed() < self.config.cooldown) {
                return Err("A model was looked at, loaded or unloaded a moment ago.");
            }
            inner.held_since = Some(Instant::now());
            inner.deciding = true;
            (Deciding(self.inner.clone()), inner.actions)
        };
        // Ollama may remove another model to make room, so only into an empty one.
        let asker = self.client(self.config.request_limit).map_err(|_| "The request could not be prepared.")?;
        let listed = self.resident(&asker).await.ok_or("TOOL could not tell what Ollama has loaded.")?;
        if listed.iter().any(|r| !same_model(&r.model, model_id)) {
            return Err("Another model is loaded.");
        }
        if !listed.is_empty() {
            return Err("It is already loaded.");
        }
        let req = LoadReq { provider: provider.into(), model_id: model_id.into(), ..Default::default() };
        let e = self.loadable(state, &req).await.map_err(|_| "That model cannot be loaded.")?;
        if e.refusals_removed.is_some() {
            return Err("It was changed so it refuses less, so it is only loaded when you ask.");
        }
        if e.fit.badge != Badge::Fits {
            return Err("It may not fit in the memory free now.");
        }
        self.runs_here(&e.model_id).await.map_err(|_| "TOOL could not confirm that it runs on this computer.")?;
        // Busy only now that a request will be sent. An owner action wins.
        if lock(&self.inner).actions != actions {
            return Err("You loaded or unloaded something meanwhile.");
        }
        let slot = self.slot(OLLAMA, &e.model_id, "load").map_err(|_| "Another load or unload is in progress.")?;
        // The owner may have turned it off while TOOL was looking.
        if !predictive_on(state) {
            return Err(TYPING_OFF);
        }
        self.send_load(state, actor, slot, e.model_id, Keep::Default).map_err(|_| "The request could not be prepared.")
    }

    /// `predict` for a caller of a route others may call too: only the
    /// owner's call loads anything.
    pub async fn predict_for(
        &self,
        state: &AppState,
        caller: Option<crate::principal::Principal>,
        provider: &str,
        model_id: &str,
    ) -> Result<(), &'static str> {
        let Some(owner) = caller.filter(|p| p.is_owner()) else { return Err("Only the owner can load a model.") };
        self.predict(state, owner.label(), provider, model_id).await
    }

    /// What the engines report now, and what TOOL is doing.
    async fn view(&self, state: &AppState) -> Value {
        let client = (self.engines.build_client)(self.engines.probe_timeout);
        let mut resident = match &client {
            Some(c) => self.resident(c).await,
            None => None,
        };
        for r in resident.iter_mut().flatten() {
            r.in_use = self.in_use(&state.db, &r.model);
        }
        // Read first: a start that ends during the status request keeps its message.
        let was_idle = !lock(&self.inner).busy.contains_key(LLAMACPP);
        let server = self.host().status().await;
        let hosted = server.run.as_ref().map(|r| r.model_name.clone());
        let hosted_in_use = hosted.as_deref().map(|m| self.in_use(&state.db, m)).unwrap_or_default();
        let mut inner = lock(&self.inner);
        // "The server is starting." is not left standing once it is over.
        if was_idle
            && server.state != Phase::Starting
            && !inner.busy.contains_key(LLAMACPP)
            && inner.last.get(LLAMACPP).is_some_and(|l| l.result == STARTING)
        {
            inner.last.remove(LLAMACPP);
        }
        let engine = |name: &str| {
            json!({
                "busy": inner.busy.get(name).map(|b| json!({ "model": b.model, "action": b.action })),
                "last": inner.last.get(name),
            })
        };
        let mut ollama = engine(OLLAMA);
        ollama["loaded"] = json!(resident);
        let mut llamacpp = engine(LLAMACPP);
        llamacpp["server"] = json!({ "state": server.state, "model": hosted, "reason": server.reason, "in_use": hosted_in_use });
        json!({ "predictive": predictive_on(state), OLLAMA: ollama, LLAMACPP: llamacpp })
    }
}

/// What a load request and the engine's list together say.
fn loaded_result(sent: Sent, listed: Option<bool>, limit: Duration) -> (&'static str, String) {
    let Some(listed) = listed else {
        return ("unknown", "TOOL could not tell whether it is loaded: Ollama did not answer.".into());
    };
    match (sent, listed) {
        (Sent::Accepted, true) => ("loaded", "Ollama lists it as loaded.".into()),
        (Sent::Accepted, false) => ("not_loaded", "Ollama accepted the request but does not list the model as loaded.".into()),
        (Sent::Refused(why), false) => ("not_loaded", format!("Ollama refused: {why}")),
        (Sent::Refused(why), true) => ("unknown", format!("Ollama lists it, but refused the request: {why}")),
        (Sent::TimedOut, false) => (
            "timed_out",
            format!("Ollama had not loaded it within {} seconds. It may still be loading; refresh to see.", limit.as_secs()),
        ),
        (_, true) => ("unknown", "Ollama lists it, but did not say that loading finished.".into()),
        _ => ("not_loaded", "Ollama did not answer the request.".into()),
    }
}

pub(super) async fn view(_o: OwnerOnly, State(state): State<AppState>, Extension(loads): Extension<Loads>) -> Response {
    Json(loads.view(&state).await).into_response()
}

fn accepted(r: Result<(), Response>) -> Response {
    match r {
        // Accepted is not loaded: the view says what the engine reports.
        Ok(()) => (StatusCode::ACCEPTED, Json(json!({ "accepted": true }))).into_response(),
        Err(r) => r,
    }
}

pub(super) async fn load(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    Extension(loads): Extension<Loads>,
    Json(req): Json<LoadReq>,
) -> Response {
    accepted(loads.load(&state, p.label(), req).await)
}

pub(super) async fn unload(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    Extension(loads): Extension<Loads>,
    Json(req): Json<LoadReq>,
) -> Response {
    accepted(loads.unload(&state, p.label(), req).await)
}

#[derive(Debug, Deserialize)]
pub(super) struct CancelReq {
    engine: String,
}

pub(super) async fn cancel(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    Extension(loads): Extension<Loads>,
    Json(req): Json<CancelReq>,
) -> Response {
    match loads.cancel(&state, &p.label(), &req.engine).await {
        Ok(message) => Json(json!({ "message": message })).into_response(),
        Err(r) => r,
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct PredictiveReq {
    on: bool,
}

/// The switch alone, without asking any engine.
pub(super) async fn read_predictive(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    Json(json!({ "predictive": predictive_on(&state) })).into_response()
}

pub(super) async fn set_predictive(OwnerOnly(p): OwnerOnly, State(state): State<AppState>, Json(req): Json<PredictiveReq>) -> Response {
    match state.db.set_setting(PREDICTIVE_KEY, &json!(req.on), true) {
        Ok(()) => {
            audit(&state.db, &p.label(), "load while typing", OLLAMA, "", "ok", if req.on { "on" } else { "off" });
            Json(json!({ "predictive": req.on })).into_response()
        }
        Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "The setting could not be saved."),
    }
}
