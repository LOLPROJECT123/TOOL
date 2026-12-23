//! Start and stop an installed llama.cpp server (#118).
//!
//! The owner picks a llama-server that is already on this computer and a model
//! file TOOL has recorded. The gateway builds the arguments, gives each start
//! a new random key held only in memory, and ends the process with TOOL.
//! TOOL installs and downloads nothing.
//!
//! The server does NOT run in the OS sandbox: GPU access does not work there.
//!
//! * `program.rs`: finding the program, its help, the argument list.
//! * `process.rs`: the process tree and its end.
//!
//! Every route is owner only.

mod process;
mod program;
#[cfg(test)]
mod tests;

use crate::api::AppState;
use crate::db::Database;
use crate::model_integrity;
use crate::principal::{json_error, sha256_hex, OwnerOnly, Principal};
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use process::{Process, Tail};
pub(crate) use program::split_name;
pub use program::StartRequest;
use serde::Serialize;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

const HOST: &str = "127.0.0.1";
/// Output returned with a failure.
const REASON_OUTPUT_CAP: usize = 2 * 1024;
const POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
pub struct HostConfig {
    /// Folders searched for llama-server; `None` means the usual ones.
    pub search_dirs: Option<Vec<PathBuf>>,
    /// How long a model may take to load.
    pub start_deadline: Duration,
    pub probe_timeout: Duration,
    /// How long ending the server may take.
    pub end_limit: Duration,
    /// Folders whose `config.ini` llama.cpp would read and TOOL cannot move.
    pub system_config_dirs: Vec<PathBuf>,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            search_dirs: None,
            start_deadline: Duration::from_secs(300),
            probe_timeout: Duration::from_secs(10),
            end_limit: Duration::from_secs(10),
            system_config_dirs: program::system_config_dirs(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Stopped,
    Starting,
    Ready,
    Failed,
    /// The server ended on its own after it was ready.
    Exited,
}

/// What a start is running. No key here: this is shown to the owner.
#[derive(Debug, Clone, Serialize)]
pub struct RunInfo {
    pub program: String,
    pub version: Option<String>,
    /// File name, also the model id chats use.
    pub model_name: String,
    pub settings: StartRequest,
}

struct Live {
    process: Process,
    port: u16,
    key: String,
    metrics: bool,
    tail: Tail,
}

#[derive(Default)]
struct Inner {
    /// Bumped by every start and stop, so late work from an old one is dropped.
    generation: u64,
    phase: Phase,
    live: Option<Live>,
    /// Processes being started or ended right now, outside the lock.
    busy: u32,
    /// A process that could not be ended. No start on top of it.
    stuck: Option<Process>,
    /// The choices of the last start asked for, also a refused one.
    last: Option<StartRequest>,
    info: Option<RunInfo>,
    reason: Option<String>,
    output: Option<String>,
}

struct Shared {
    inner: Mutex<Inner>,
    config: HostConfig,
    /// Holds a start after its model check until the test says go.
    #[cfg(test)]
    pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    #[cfg(test)]
    fail_end: std::sync::atomic::AtomicBool,
}

const STUCK: &str = "TOOL could not end the server process, so it will not start another. Press Stop to try again, or restart TOOL.";
const BUSY: &str = "The last server is still being started or stopped. Try again in a moment.";
const STOPPED_EARLY: &str = "Stopped before it started.";

/// Is this still the start the owner is waiting for?
fn current(inner: &Inner, generation: u64) -> bool {
    inner.generation == generation
}

/// One server at a time.
#[derive(Clone)]
pub struct Host {
    shared: Arc<Shared>,
}

fn registry() -> &'static Mutex<Vec<Weak<Shared>>> {
    static R: OnceLock<Mutex<Vec<Weak<Shared>>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

fn global() -> &'static Host {
    static H: OnceLock<Host> = OnceLock::new();
    H.get_or_init(|| Host::new(HostConfig::default()))
}

/// The key for a request about to be sent to `url`: only when it goes over
/// http to exactly 127.0.0.1 on the port of a ready server whose process, which
/// TOOL started, is running right now.
pub(crate) fn key_for(url: &reqwest::Url) -> Option<String> {
    if url.scheme() != "http" || url.host_str() != Some(HOST) || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let port = url.port()?;
    let hosts: Vec<Arc<Shared>> = registry().lock().unwrap().iter().filter_map(Weak::upgrade).collect();
    for shared in hosts {
        let mut inner = shared.inner.lock().unwrap();
        if inner.phase != Phase::Ready {
            continue;
        }
        if let Some(live) = inner.live.as_mut() {
            if live.port == port && live.process.is_running() {
                return Some(live.key.clone());
            }
        }
    }
    None
}

/// The given host, or this gateway's own.
pub(crate) fn handle(host: Option<&Host>) -> Host {
    host.unwrap_or_else(|| global()).clone()
}

/// Called when the gateway shuts down.
pub async fn shutdown() {
    global().halt().await;
}

fn audit(db: &Database, actor: &str, action: &str, info: Option<&RunInfo>, outcome: &str, reason: &str) {
    let what = match info {
        Some(i) => json!({ "action": action, "model": i.model_name, "program": i.program }),
        None => json!({ "action": action }),
    };
    if let Err(e) = db.record_audit("engine_host", actor, "engine_host", &what.to_string(), "n/a", None, Some(actor), outcome, reason) {
        tracing::warn!(error = %e, "could not write the engine audit row");
    }
}

/// Server output as it may be shown: secrets removed, lines about keys
/// dropped, at most `REASON_OUTPUT_CAP` bytes from the end.
fn clean_output(raw: &str, key: &str) -> String {
    let raw = raw.replace(key, "[REDACTED_SECRET]");
    let kept: Vec<&str> = raw
        .lines()
        .filter(|l| {
            let l = l.to_ascii_lowercase();
            !l.contains("api_key") && !l.contains("api key")
        })
        .collect();
    let text = crate::sandbox::redact_persisted(&kept.join("\n"));
    let mut at = text.len().saturating_sub(REASON_OUTPUT_CAP);
    while !text.is_char_boundary(at) {
        at += 1;
    }
    text[at..].to_string()
}

/// A model file TOOL has recorded, named by a hash of its path.
pub fn model_id_of(path: &str) -> String {
    sha256_hex(path)
}

fn free_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind((HOST, 0))?.local_addr()?.port())
}

fn new_key() -> String {
    let key = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    crate::sandbox::register_secret_value(&key);
    key
}

fn client() -> Result<reqwest::Client, String> {
    crate::providers::endpoint_http_client(Duration::from_secs(3)).map_err(|e| e.to_string())
}

/// `Ok(true)` ready, `Ok(false)` not yet, `Err` never will be.
async fn check_ready(client: &reqwest::Client, port: u16, key: &str) -> Result<bool, String> {
    let base = format!("http://{HOST}:{port}");
    let healthy = client.get(format!("{base}/health")).send().await.is_ok_and(|r| r.status().is_success());
    if !healthy {
        return Ok(false);
    }
    // Asked without the key first: the key is not sent to a server that does
    // not require one.
    let Ok(open) = client.get(format!("{base}/props")).send().await else { return Ok(false) };
    if open.status() != reqwest::StatusCode::UNAUTHORIZED {
        if open.status().is_server_error() {
            return Ok(false);
        }
        return Err("The server answered a request that had no key, so TOOL stopped it.".into());
    }
    let Ok(keyed) = client.get(format!("{base}/props")).bearer_auth(key).send().await else { return Ok(false) };
    match keyed.status() {
        s if s.is_success() => Ok(true),
        reqwest::StatusCode::UNAUTHORIZED => Err("The server did not accept the key TOOL gave it.".into()),
        _ => Ok(false),
    }
}

/// Numbers the server itself reports; `None` is "not reported".
#[derive(Debug, Default, Serialize)]
pub struct Metrics {
    pub context_per_slot: Option<u64>,
    pub slots: Option<u64>,
    pub tokens_per_second: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub state: Phase,
    pub reason: Option<String>,
    pub output: Option<String>,
    pub run: Option<RunInfo>,
    /// Only while ready.
    pub endpoint: Option<String>,
    pub metrics: Metrics,
    pub sandboxed: bool,
    pub can_stop: bool,
    pub can_restart: bool,
}

#[derive(Debug, Serialize)]
pub struct ProgramOption {
    pub path: String,
    /// What the program says; not verified.
    pub version: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
    pub status: String,
    pub usable: bool,
    /// Why it is not offered, beyond its status.
    pub note: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct Options {
    pub programs: Vec<ProgramOption>,
    pub models: Vec<ModelOption>,
    /// Programs left out because they are in TOOL's data or working folder.
    pub hidden_programs: usize,
}

const SPLIT: &str = "Models split over several files are not supported yet.";

type Refusal = (StatusCode, String);

fn refuse(code: StatusCode, why: impl Into<String>) -> Refusal {
    (code, why.into())
}

impl Host {
    pub fn new(config: HostConfig) -> Host {
        let shared = Arc::new(Shared {
            inner: Mutex::default(),
            config,
            #[cfg(test)]
            pause: Mutex::default(),
            #[cfg(test)]
            fail_end: Default::default(),
        });
        let mut r = registry().lock().unwrap();
        r.retain(|w| w.strong_count() > 0);
        r.push(Arc::downgrade(&shared));
        Host { shared }
    }

    fn found(&self, data_dir: &Path) -> (Vec<PathBuf>, usize) {
        let dirs = self.shared.config.search_dirs.clone().unwrap_or_else(program::default_search_dirs);
        let mut excluded = vec![data_dir.to_path_buf()];
        excluded.extend(std::env::current_dir().ok());
        program::find(&dirs, &excluded)
    }

    /// An empty folder of TOOL's that stands in for the user's config folder.
    fn config_home(data_dir: &Path) -> std::io::Result<PathBuf> {
        let dir = data_dir.join("engine-host").join("no-config");
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        if program::config_file(&[dir.join("llama.cpp"), dir.join("llama")]).is_some() {
            return Err(std::io::Error::other("the folder is not empty"));
        }
        Ok(dir)
    }

    /// Programs found and model files recorded. Blocking: asks each program
    /// its version.
    pub fn options(&self, db: &Database, data_dir: &Path) -> anyhow::Result<Options> {
        let config_home = Self::config_home(data_dir)?;
        let (found, hidden_programs) = self.found(data_dir);
        let programs = found
            .into_iter()
            .map(|p| ProgramOption {
                version: program::version(&p, &config_home, self.shared.config.probe_timeout),
                path: p.to_string_lossy().into_owned(),
            })
            .collect();
        let models = db
            .list_model_files()?
            .into_iter()
            .map(|r| {
                let split = program::split_name(&r.file_name)
                    || matches!(program::split_count(Path::new(&r.path)), Ok(Some(n)) if n > 1);
                ModelOption {
                    id: model_id_of(&r.path),
                    usable: !split && !model_integrity::is_blocking(&r.status),
                    note: split.then_some(SPLIT),
                    name: r.file_name,
                    status: r.status,
                }
            })
            .collect();
        Ok(Options { programs, models, hidden_programs })
    }

    /// Every check, then the spawn. Blocking; the integrity check hashes the
    /// whole model file.
    fn launch(&self, generation: u64, db: &Database, data_dir: &Path, req: &StartRequest) -> Result<(), Refusal> {
        let bad = StatusCode::BAD_REQUEST;
        let failed = StatusCode::INTERNAL_SERVER_ERROR;
        let program = PathBuf::from(&req.program);
        if !program.is_absolute() {
            return Err(refuse(bad, "Pick the program by its full path."));
        }
        if !self.found(data_dir).0.contains(&program) {
            return Err(refuse(bad, "That is not one of the llama-server programs found on this computer."));
        }
        let record = db
            .list_model_files()
            .map_err(|_| refuse(failed, "Could not read the model file records."))?
            .into_iter()
            .find(|r| model_id_of(&r.path) == req.model_id)
            .ok_or_else(|| refuse(bad, "TOOL does not know that model file."))?;
        let blocked = |status: &str, detail: &str| {
            refuse(StatusCode::CONFLICT, format!("The model file failed its integrity check ({status}). {detail}"))
        };
        if model_integrity::is_blocking(&record.status) {
            return Err(blocked(&record.status, &record.detail));
        }
        if program::split_name(&record.file_name) {
            return Err(refuse(bad, SPLIT));
        }
        if let Some(file) = program::config_file(&self.shared.config.system_config_dirs) {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!(
                    "llama.cpp would take settings from {}, which TOOL does not control, so it will not start it. Move that file away to start from TOOL.",
                    file.display()
                ),
            ));
        }
        let config_home = Self::config_home(data_dir)
            .map_err(|_| refuse(failed, "Could not prepare an empty settings folder for the server."))?;
        let timeout = self.shared.config.probe_timeout;
        let help = program::Help::read(&program, &config_home, timeout)
            .ok_or_else(|| refuse(bad, "The program did not answer --help, so TOOL will not start it."))?;
        let version = program::version(&program, &config_home, timeout);

        // Last, so as little time as possible passes before the start.
        let path = Path::new(&record.path);
        let checked = model_integrity::observe(db, path)
            .map_err(|_| refuse(bad, "The model file could not be read, so it was not checked."))?;
        if model_integrity::is_blocking(&checked.status) {
            return Err(blocked(&checked.status, &checked.detail));
        }
        match program::split_count(path) {
            Ok(Some(n)) if n > 1 => return Err(refuse(bad, SPLIT)),
            Ok(_) => {}
            Err(_) => return Err(refuse(bad, "The model file's header could not be read.")),
        }
        #[cfg(test)]
        if let Some((reached, go)) = self.shared.pause.lock().unwrap().take() {
            let _ = reached.send(());
            let _ = go.recv_timeout(Duration::from_secs(20));
        }

        let port = free_port().map_err(|_| refuse(failed, "No free local port."))?;
        let arguments = program::arguments(&help, req, &record.path, &record.file_name, port).map_err(|e| refuse(bad, e))?;
        let key = new_key();
        let mut env = program::host_environment(&config_home);
        env.push(("LLAMA_API_KEY".into(), key.clone()));
        let tail = Tail::default();
        {
            let mut inner = self.shared.inner.lock().unwrap();
            if !current(&inner, generation) {
                return Err(refuse(StatusCode::CONFLICT, STOPPED_EARLY));
            }
            inner.busy += 1;
        }
        let spawned = Process::spawn(&program, &arguments.args, env, &program::neutral_dir(), &tail);
        let mut inner = self.shared.inner.lock().unwrap();
        inner.busy -= 1;
        let process = spawned.map_err(|e| refuse(bad, format!("Could not start the program: {e}")))?;
        if !current(&inner, generation) {
            inner.busy += 1;
            drop(inner);
            self.end_blocking(process);
            return Err(refuse(StatusCode::CONFLICT, STOPPED_EARLY));
        }
        inner.live = Some(Live { process, port, key, metrics: arguments.metrics, tail });
        inner.info = Some(RunInfo {
            program: req.program.clone(),
            version,
            model_name: record.file_name,
            settings: req.clone(),
        });
        Ok(())
    }

    /// Start a server. Returns once the process is running; `status` then
    /// says when it is ready.
    pub async fn start(&self, db: Database, data_dir: PathBuf, actor: String, req: StartRequest) -> Result<(), Refusal> {
        program::check_ranges(&req).map_err(|e| refuse(StatusCode::BAD_REQUEST, e))?;
        let (generation, ended) = {
            let mut inner = self.shared.inner.lock().unwrap();
            if matches!(inner.phase, Phase::Starting | Phase::Ready) {
                return Err(refuse(StatusCode::CONFLICT, "A server is already running or starting. Stop it first."));
            }
            if inner.busy > 0 {
                return Err(refuse(StatusCode::CONFLICT, BUSY));
            }
            // Everything it started, not only the process we hold.
            if inner.stuck.as_mut().is_some_and(|p| !p.all_gone()) {
                return Err(refuse(StatusCode::CONFLICT, STUCK));
            }
            let ended = inner.stuck.take();
            inner.generation += 1;
            inner.phase = Phase::Starting;
            inner.last = Some(req.clone());
            inner.info = None;
            inner.reason = None;
            inner.output = None;
            (inner.generation, ended)
        };
        // Dropping can wait for the process, so not under the lock.
        if let Some(process) = ended {
            tokio::task::spawn_blocking(move || drop(process));
        }
        let host = self.clone();
        // A task of its own: a caller that goes away does not leave the start half done.
        let task = tokio::spawn(async move {
            let (worker, worker_db) = (host.clone(), db.clone());
            let launched = tokio::task::spawn_blocking(move || worker.launch(generation, &worker_db, &data_dir, &req))
                .await
                .unwrap_or_else(|_| Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "The start failed.")));
            let info = host.shared.inner.lock().unwrap().info.clone();
            match launched {
                Ok(()) => {
                    audit(&db, &actor, "start", info.as_ref(), "ok", "");
                    tokio::spawn(watch(Arc::downgrade(&host.shared), generation, db, actor));
                    Ok(())
                }
                Err((code, why)) => {
                    let mut inner = host.shared.inner.lock().unwrap();
                    // `stuck` keeps its own, more urgent, message.
                    if current(&inner, generation) && inner.stuck.is_none() {
                        inner.phase = Phase::Failed;
                        inner.reason = Some(why.clone());
                    }
                    drop(inner);
                    audit(&db, &actor, "start", None, "refused", &why);
                    Err((code, why))
                }
            }
        });
        task.await.unwrap_or_else(|_| Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "The start failed.")))
    }

    /// End a process taken out of `inner`, where `busy` already counts it.
    /// Blocking. A process that will not end is kept, and reported.
    fn end_blocking(&self, mut process: Process) -> bool {
        #[cfg(test)]
        let refused = self.shared.fail_end.load(std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(test))]
        let refused = false;
        let ended = !refused && process.end(self.shared.config.end_limit);
        let mut inner = self.shared.inner.lock().unwrap();
        inner.busy -= 1;
        if !ended {
            inner.stuck = Some(process);
            inner.phase = Phase::Failed;
            inner.reason = Some(STUCK.into());
        }
        ended
    }

    /// `end_blocking` off the async threads, waited for with a time limit.
    async fn end_process(&self, process: Process) -> bool {
        let host = self.clone();
        let task = tokio::task::spawn_blocking(move || host.end_blocking(process));
        let limit = self.shared.config.end_limit + Duration::from_secs(2);
        matches!(tokio::time::timeout(limit, task).await, Ok(Ok(true)))
    }

    /// Stop whatever is running or starting. Returns what there was to stop,
    /// and whether it ended.
    async fn halt(&self) -> (bool, Option<RunInfo>, bool) {
        let (active, info, process) = {
            let mut inner = self.shared.inner.lock().unwrap();
            let active = matches!(inner.phase, Phase::Starting | Phase::Ready) || inner.stuck.is_some();
            inner.generation += 1;
            inner.phase = Phase::Stopped;
            inner.reason = None;
            inner.output = None;
            let process = inner.live.take().map(|l| l.process).or_else(|| inner.stuck.take());
            if process.is_some() {
                inner.busy += 1;
            }
            (active, inner.info.clone(), process)
        };
        let ended = match process {
            Some(p) => self.end_process(p).await,
            None => true,
        };
        (active, info, ended)
    }

    pub async fn stop(&self, db: &Database, actor: &str) {
        let (active, info, ended) = self.halt().await;
        if active {
            let (outcome, why) = if ended { ("ok", "") } else { ("failed", STUCK) };
            audit(db, actor, "stop", info.as_ref(), outcome, why);
        }
    }

    /// Stop, then start again with the last choices. Every check runs again.
    pub async fn restart(&self, db: Database, data_dir: PathBuf, actor: String) -> Result<(), Refusal> {
        let last = self.shared.inner.lock().unwrap().last.clone();
        let Some(last) = last else {
            return Err(refuse(StatusCode::CONFLICT, "Nothing has been started since TOOL started."));
        };
        self.stop(&db, &actor).await;
        self.start(db, data_dir, actor, last).await
    }

    pub async fn status(&self) -> Status {
        let (mut status, ask) = {
            let mut inner = self.shared.inner.lock().unwrap();
            // A kept process whose group is empty is let go now, so its id is
            // not looked at again once it can belong to something else.
            if inner.stuck.as_mut().is_some_and(|p| p.all_gone()) {
                inner.stuck = None;
                inner.phase = Phase::Stopped;
                inner.reason = None;
            }
            let ready = inner.live.as_ref().filter(|_| inner.phase == Phase::Ready);
            let status = Status {
                state: inner.phase,
                reason: inner.reason.clone(),
                output: inner.output.clone(),
                run: inner.info.clone(),
                endpoint: ready.map(|l| format!("http://{HOST}:{}/v1", l.port)),
                metrics: Metrics::default(),
                sandboxed: false,
                can_stop: matches!(inner.phase, Phase::Starting | Phase::Ready) || inner.stuck.is_some(),
                can_restart: inner.last.is_some(),
            };
            (status, ready.map(|l| (l.port, l.metrics)))
        };
        if let Some((port, metrics)) = ask {
            status.metrics = read_metrics(port, metrics).await;
        }
        status
    }

    #[cfg(test)]
    fn secret_for_test(&self) -> Option<(u16, String)> {
        self.shared.inner.lock().unwrap().live.as_ref().map(|l| (l.port, l.key.clone()))
    }
}

/// What the model picker (#117) may know about a running server. No key.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Running {
    /// The model id chats use (the file name).
    pub model_id: String,
    /// The recorded file, as `model_id_of` names it.
    pub model_file: String,
    pub base_url: String,
    /// Context per slot, when TOOL set one.
    pub context: Option<u64>,
    pub ready: bool,
}

/// The server TOOL started (`None`: this gateway's own), only while it is
/// ready and our process is alive. Read only.
pub(crate) fn running(host: Option<&Host>) -> Option<Running> {
    let mut inner = host.unwrap_or_else(|| global()).shared.inner.lock().unwrap();
    if inner.phase != Phase::Ready {
        return None;
    }
    let live = inner.live.as_mut()?;
    if !live.process.is_running() {
        return None;
    }
    let base_url = format!("http://{HOST}:{}/v1", live.port);
    let info = inner.info.as_ref()?;
    let slots = info.settings.parallel.unwrap_or(1).max(1);
    Some(Running {
        model_id: info.model_name.clone(),
        model_file: info.settings.model_id.clone(),
        base_url,
        context: info.settings.context.map(|c| u64::from(c / slots)),
        ready: true,
    })
}

async fn read_metrics(port: u16, has_metrics: bool) -> Metrics {
    let mut m = Metrics::default();
    let Ok(client) = client() else { return m };
    let get = |path: &str| {
        let url = reqwest::Url::parse(&format!("http://{HOST}:{port}/{path}")).ok()?;
        // Same rule as for chats: our key only while our process runs.
        let key = key_for(&url)?;
        Some(client.get(url).bearer_auth(key).send())
    };
    if let Some(send) = get("props") {
        if let Ok(r) = send.await {
            if let Ok(v) = r.json::<serde_json::Value>().await {
                m.context_per_slot = v["default_generation_settings"]["n_ctx"].as_u64().filter(|n| *n > 0);
                m.slots = v["total_slots"].as_u64().filter(|n| *n > 0);
            }
        }
    }
    if let Some(send) = get("metrics").filter(|_| has_metrics) {
        if let Ok(r) = send.await {
            if let Ok(text) = r.text().await {
                m.tokens_per_second = text
                    .lines()
                    .find_map(|l| l.strip_prefix("llamacpp:predicted_tokens_seconds "))
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v > 0.0);
            }
        }
    }
    m
}

/// Follow one start until it is stopped or its process ends.
async fn watch(shared: Weak<Shared>, generation: u64, db: Database, actor: String) {
    let Ok(client) = client() else { return };
    let started = Instant::now();
    loop {
        let Some(shared) = shared.upgrade() else { return };
        let host = Host { shared };
        let (port, key, starting, exited) = {
            let mut inner = host.shared.inner.lock().unwrap();
            if !current(&inner, generation) {
                return;
            }
            let starting = inner.phase == Phase::Starting;
            let Some(live) = inner.live.as_mut() else { return };
            let exited = (!live.process.is_running()).then(|| live.process.exit_code());
            (live.port, live.key.clone(), starting, exited)
        };
        if let Some(code) = exited {
            let code = code.map(|c| format!(" with code {c}")).unwrap_or_default();
            let phase = if starting { Phase::Failed } else { Phase::Exited };
            host.finish(generation, phase, format!("The server ended on its own{code}."), &db, &actor, "exit").await;
            return;
        }
        if starting {
            let deadline = host.shared.config.start_deadline;
            let result = if started.elapsed() >= deadline {
                Err(format!("The server was not ready within {} seconds.", deadline.as_secs()))
            } else {
                check_ready(&client, port, &key).await
            };
            match result {
                Ok(true) => {
                    let mut inner = host.shared.inner.lock().unwrap();
                    // Still running: an answer from the port is not enough.
                    if current(&inner, generation) && inner.live.as_mut().is_some_and(|l| l.process.is_running()) {
                        inner.phase = Phase::Ready;
                    }
                }
                Ok(false) => {}
                Err(why) => {
                    host.finish(generation, Phase::Failed, why, &db, &actor, "start").await;
                    return;
                }
            }
        }
        drop(host);
        tokio::time::sleep(POLL).await;
    }
}

impl Host {
    /// End the process of a start that failed or exited, then say so, with
    /// what it last printed.
    async fn finish(&self, generation: u64, phase: Phase, why: String, db: &Database, actor: &str, action: &str) {
        let (live, info) = {
            let mut inner = self.shared.inner.lock().unwrap();
            if !current(&inner, generation) {
                return;
            }
            let Some(live) = inner.live.take() else { return };
            inner.busy += 1;
            (live, inner.info.clone())
        };
        let Live { process, tail, key, .. } = live;
        let ended = self.end_process(process).await;
        let output = tokio::task::spawn_blocking(move || {
            tail.settle();
            clean_output(&tail.text(), &key)
        })
        .await
        .ok()
        .filter(|s| !s.is_empty());
        {
            let mut inner = self.shared.inner.lock().unwrap();
            if current(&inner, generation) {
                inner.output = output;
                if ended {
                    inner.phase = phase;
                    inner.reason = Some(why.clone());
                }
            }
        }
        audit(db, actor, action, info.as_ref(), "failed", &why);
    }
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

fn error(r: Refusal) -> Response {
    json_error(r.0, &r.1)
}

async fn status_handler(_: OwnerOnly, Extension(host): Extension<Host>) -> Response {
    Json(host.status().await).into_response()
}

async fn options_handler(_: OwnerOnly, State(state): State<AppState>, Extension(host): Extension<Host>) -> Response {
    let (db, data_dir) = (state.db.clone(), state.config.data_dir.clone());
    match tokio::task::spawn_blocking(move || host.options(&db, &data_dir)).await {
        Ok(Ok(options)) => Json(options).into_response(),
        _ => error(refuse(StatusCode::INTERNAL_SERVER_ERROR, "Could not list programs and models.")),
    }
}

async fn start_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    Extension(host): Extension<Host>,
    Json(req): Json<StartRequest>,
) -> Response {
    let actor = Principal::label(&p);
    match host.start(state.db.clone(), state.config.data_dir.clone(), actor, req).await {
        Ok(()) => Json(host.status().await).into_response(),
        Err(r) => error(r),
    }
}

async fn restart_handler(OwnerOnly(p): OwnerOnly, State(state): State<AppState>, Extension(host): Extension<Host>) -> Response {
    match host.restart(state.db.clone(), state.config.data_dir.clone(), p.label()).await {
        Ok(()) => Json(host.status().await).into_response(),
        Err(r) => error(r),
    }
}

async fn stop_handler(OwnerOnly(p): OwnerOnly, State(state): State<AppState>, Extension(host): Extension<Host>) -> Response {
    host.stop(&state.db, &p.label()).await;
    Json(host.status().await).into_response()
}

fn routes_with(host: Host) -> Router<AppState> {
    Router::new()
        .route("/engine-host", get(status_handler))
        .route("/engine-host/options", get(options_handler))
        .route("/engine-host/start", post(start_handler))
        .route("/engine-host/restart", post(restart_handler))
        .route("/engine-host/stop", post(stop_handler))
        .layer(Extension(host))
}

pub fn routes() -> Router<AppState> {
    routes_with(global().clone())
}
