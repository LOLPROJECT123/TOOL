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
//! * `server_log.rs`: the server's JSON log, the port it names, and the
//!   layers it put on the graphics card.
//! * `settings.rs`: load settings saved per model file.
//! * `vision.rs`: the vision file beside a model file.
//!
//! A program that can log as JSON picks its own port. Nothing is sent to it
//! before it has named the port.
//!
//! Every route is owner only.

pub(crate) mod ask;
mod process;
mod program;
mod server_log;
pub(crate) mod settings;
mod vision;
#[cfg(test)]
mod gone_tests;
#[cfg(test)]
mod holding_tests;
#[cfg(test)]
mod sampling_tests;
#[cfg(test)]
mod tests;

use crate::api::AppState;
use crate::db::Database;
use crate::model_integrity;
use crate::principal::{json_error, sha256_hex, OwnerOnly, Principal};
use axum::{
    body::HttpBody,
    extract::{rejection::JsonRejection, FromRequest, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use process::{Port, Process, Tail};
pub(crate) use program::split_name;
pub use program::StartRequest;
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

const HOST: &str = "127.0.0.1";
/// Output returned with a failure.
const REASON_OUTPUT_CAP: usize = 2 * 1024;
const POLL: Duration = Duration::from_millis(100);
/// Another program can take a port between choosing it and the server's use of
/// it. So many starts are made for one request, then it fails.
const MAX_STARTS: u32 = 3;
const NO_PORT: &str = "The engine could not get a free local port. Try again.";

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
    /// Prompt cache in RAM the server was told to use, MiB.
    pub cache_ram_mib: Option<u32>,
    /// SHA-256 of the model file, as the check before this start saw it. Not
    /// part of the status answer.
    #[serde(skip)]
    file_sha256: String,
    /// The vision file it was given. Whether the server takes pictures is what
    /// it reports, in `Metrics::vision`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vision: Option<vision::VisionRun>,
}

struct Live {
    process: Process,
    /// Empty until a server that picks its own port has named it.
    port: Port,
    /// The program as it was started, if it was left to pick its port.
    picks_port: Option<(PathBuf, Stamp)>,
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
    /// Program files that were to pick a port and named none by the deadline,
    /// each as it was then. Their next start gets a port chosen here. Held in
    /// memory only.
    named_none: Mutex<HashMap<PathBuf, Stamp>>,
    /// TOOL's own requests through `ask`: how many began and how many are over.
    asked: [AtomicU64; 2],
    /// Holds a start just before its model check until the test says go.
    #[cfg(test)]
    pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    /// Holds a `swap` between its stop and its start until the test says go.
    #[cfg(test)]
    between: Mutex<Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)>>,
    #[cfg(test)]
    panic_between: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_end: std::sync::atomic::AtomicBool,
    /// Ports the next starts use, before any free one.
    #[cfg(test)]
    ports: Mutex<std::collections::VecDeque<u16>>,
    /// The port and key of every process spawned.
    #[cfg(test)]
    spawned: Mutex<Vec<(u16, String)>>,
    /// How often the model file was hashed for a start.
    #[cfg(test)]
    hashed: std::sync::atomic::AtomicU32,
    /// Run once the next vision file has been checked.
    #[cfg(test)]
    after_vision: Mutex<Option<Box<dyn FnOnce() + Send>>>,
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
            if live.port.get() == Some(&port) && live.process.is_running() {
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

/// Is the vision file this start names still beside its model file? Asked
/// before a running server is stopped for it; the start itself checks it again.
fn vision_still_there(db: &Database, req: &StartRequest) -> Result<(), Refusal> {
    let Some(wanted) = &req.vision_sha256 else { return Ok(()) };
    let records = db
        .list_model_files()
        .map_err(|_| refuse(StatusCode::INTERNAL_SERVER_ERROR, "Could not read the model file records."))?;
    // A model file TOOL no longer knows is refused by the start itself.
    let Some(model) = records.iter().find(|r| model_id_of(&r.path) == req.model_id) else { return Ok(()) };
    vision::pick(&records, Path::new(&model.path), wanted).map(|_| ())
}

/// A model file TOOL has recorded, named by a hash of its path.
pub fn model_id_of(path: &str) -> String {
    sha256_hex(path)
}

fn free_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind((HOST, 0))?.local_addr()?.port())
}

/// Does another program listen on this port? Only asked once our server is
/// gone. Trying to open the port would also fail for what our own server's
/// closed connections leave behind.
fn port_taken(port: u16) -> bool {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok()
}

/// What tells two states of a file apart without reading it.
#[derive(Debug, Clone, PartialEq)]
struct Stamp {
    size: u64,
    modified: std::time::SystemTime,
    /// Which file the name leads to.
    id: (u64, u64),
    /// When it was last changed in any way; Unix only.
    changed: (i64, i64),
}

#[cfg(unix)]
fn stamp_of(path: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let md = std::fs::metadata(path).ok()?;
    Some(Stamp {
        size: md.len(),
        modified: md.modified().ok()?,
        id: (md.dev() as u64, md.ino() as u64),
        changed: (md.ctime() as i64, md.ctime_nsec() as i64),
    })
}

#[cfg(windows)]
fn stamp_of(path: &Path) -> Option<Stamp> {
    use std::os::windows::io::AsRawHandle;
    /// `BY_HANDLE_FILE_INFORMATION`.
    #[repr(C)]
    #[derive(Default)]
    struct Information {
        attributes: u32,
        creation: [u32; 2],
        last_access: [u32; 2],
        last_write: [u32; 2],
        volume_serial: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(file: *mut std::ffi::c_void, info: *mut Information) -> i32;
    }
    let file = std::fs::File::open(path).ok()?;
    let md = file.metadata().ok()?;
    let mut info = Information::default();
    // SAFETY: the handle is open for the call and `info` has the documented layout.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as *mut std::ffi::c_void, &mut info) } == 0 {
        return None;
    }
    Some(Stamp {
        size: md.len(),
        modified: md.modified().ok()?,
        id: (info.volume_serial.into(), (u64::from(info.index_high) << 32) | u64::from(info.index_low)),
        changed: (0, 0),
    })
}

/// What the starts made for one request share.
#[derive(Default)]
struct Attempt {
    /// A repeat spawns nothing after this.
    by: Option<Instant>,
    /// The model file as it was when it was last hashed and found usable, and
    /// the hash it had then.
    checked: Option<(Stamp, String)>,
    /// The same for the vision file.
    checked_vision: Option<(Stamp, String)>,
}

/// Did the server say that it could not have its port?
fn says_port_in_use(output: &str) -> bool {
    let output = output.to_ascii_lowercase();
    [
        "address already in use",
        "addrinuse",
        // Windows' words for the same.
        "only one usage of each socket address",
        // llama-server's own.
        "couldn't bind http server socket",
    ]
    .iter()
    .any(|words| output.contains(words))
}

fn not_ready_in(deadline: Duration) -> String {
    format!("The server was not ready within {} seconds.", deadline.as_secs())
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
    /// Requests waiting for a free slot.
    pub waiting_requests: Option<u64>,
    pub prompt_tokens_per_second: Option<f64>,
    /// Layers on the graphics card and in the model, as the server's log said.
    pub layers_on_gpu: Option<u32>,
    pub layers_total: Option<u32>,
    /// Whether the server says it takes pictures.
    pub vision: Option<bool>,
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
    /// Its help lists `--cache-ram`; `None`: it did not answer.
    pub cache_ram: Option<bool>,
    /// The sampling settings its help lists; `None`: it did not answer.
    pub sampling: Option<Vec<&'static str>>,
}

#[derive(Debug, Serialize)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
    pub status: String,
    pub usable: bool,
    /// Why it is not offered, beyond its status.
    pub note: Option<&'static str>,
    /// The vision files recorded beside it.
    pub vision_files: Vec<vision::VisionOption>,
}

#[derive(Debug, Serialize)]
pub struct Options {
    pub programs: Vec<ProgramOption>,
    pub models: Vec<ModelOption>,
    /// Programs left out because they are in TOOL's data or working folder.
    pub hidden_programs: usize,
}

const SPLIT: &str = "Models split over several files are not supported yet.";
const GONE: &str = "The file is no longer there.";

type Refusal = (StatusCode, String);

fn refuse(code: StatusCode, why: impl Into<String>) -> Refusal {
    (code, why.into())
}

const MODEL_FILE: &str = "The model file";

fn blocked(status: &str, detail: &str) -> Refusal {
    blocked_file(MODEL_FILE, status, detail)
}

fn blocked_file(what: &str, status: &str, detail: &str) -> Refusal {
    refuse(StatusCode::CONFLICT, format!("{what} failed its integrity check ({status}). {detail}"))
}

impl Host {
    pub fn new(config: HostConfig) -> Host {
        let shared = Arc::new(Shared {
            inner: Mutex::default(),
            config,
            named_none: Mutex::default(),
            asked: Default::default(),
            #[cfg(test)]
            pause: Mutex::default(),
            #[cfg(test)]
            between: Mutex::default(),
            #[cfg(test)]
            panic_between: Default::default(),
            #[cfg(test)]
            fail_end: Default::default(),
            #[cfg(test)]
            ports: Mutex::default(),
            #[cfg(test)]
            spawned: Mutex::default(),
            #[cfg(test)]
            hashed: Default::default(),
            #[cfg(test)]
            after_vision: Mutex::default(),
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
                cache_ram: None,
                sampling: None,
                path: p.to_string_lossy().into_owned(),
            })
            .map(|mut option| {
                // A program that did not say its version is not asked again.
                if option.version.is_some() {
                    let program = Path::new(&option.path);
                    let help = program::Help::read(program, &config_home, self.shared.config.probe_timeout);
                    option.cache_ram = help.as_ref().map(|h| h.has_cache_ram());
                    option.sampling = help.as_ref().map(|h| h.sampling());
                }
                option
            })
            .collect();
        let records = db.list_model_files()?;
        let models = records
            .iter()
            .map(|r| {
                let split = program::split_name(&r.file_name)
                    || matches!(program::split_count(Path::new(&r.path)), Ok(Some(n)) if n > 1);
                // Only "not found" counts; any other error says nothing about the file.
                let gone = matches!(std::fs::symlink_metadata(&r.path), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
                ModelOption {
                    id: model_id_of(&r.path),
                    usable: !split && !gone && !model_integrity::is_blocking(&r.status),
                    note: split.then_some(SPLIT).or(gone.then_some(GONE)),
                    name: r.file_name.clone(),
                    status: r.status.clone(),
                    vision_files: vision::options(&records, Path::new(&r.path)),
                }
            })
            .collect();
        Ok(Options { programs, models, hidden_programs })
    }

    fn next_port(&self) -> std::io::Result<u16> {
        #[cfg(test)]
        if let Some(port) = self.shared.ports.lock().unwrap().pop_front() {
            return Ok(port);
        }
        free_port()
    }

    /// The integrity check of a file the server is given, called `what` in
    /// messages. A repeat does not hash it again while the system says it is the
    /// same file, untouched. Returns the hash the check saw.
    fn check_file(
        &self,
        db: &Database,
        path: &Path,
        what: &str,
        checked: &mut Option<(Stamp, String)>,
    ) -> Result<String, Refusal> {
        for _ in 0..3 {
            // Taken before the hash, so a change during it shows.
            let now = stamp_of(path);
            if let Some((stamp, sha256)) = checked.as_ref() {
                if now.as_ref() == Some(stamp) {
                    return Ok(sha256.clone());
                }
            }
            #[cfg(test)]
            self.shared.hashed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let seen = model_integrity::observe(db, path)
                .map_err(|_| refuse(StatusCode::BAD_REQUEST, format!("{what} could not be read, so it was not checked.")))?;
            if model_integrity::is_blocking(&seen.status) {
                return Err(blocked_file(what, &seen.status, &seen.detail));
            }
            let Some(now) = now else { return Ok(seen.sha256) };
            *checked = Some((now, seen.sha256));
        }
        Err(refuse(StatusCode::CONFLICT, format!("{what} kept changing while it was checked, so it was not started.")))
    }

    /// Every check, then the spawn. Blocking; the integrity check hashes the
    /// whole model file.
    fn launch(
        &self,
        generation: u64,
        db: &Database,
        data_dir: &Path,
        req: &StartRequest,
        attempt: &mut Attempt,
    ) -> Result<(), Refusal> {
        let bad = StatusCode::BAD_REQUEST;
        let failed = StatusCode::INTERNAL_SERVER_ERROR;
        let program = PathBuf::from(&req.program);
        if !program.is_absolute() {
            return Err(refuse(bad, "Pick the program by its full path."));
        }
        if !self.found(data_dir).0.contains(&program) {
            return Err(refuse(bad, "That is not one of the llama-server programs found on this computer."));
        }
        let records = db.list_model_files().map_err(|_| refuse(failed, "Could not read the model file records."))?;
        let record = records
            .iter()
            .find(|r| model_id_of(&r.path) == req.model_id)
            .cloned()
            .ok_or_else(|| refuse(bad, "TOOL does not know that model file."))?;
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
        // Taken before the program is asked anything, so an update shows.
        let program_stamp = stamp_of(&program);
        let help = program::Help::read(&program, &config_home, timeout)
            .ok_or_else(|| refuse(bad, "The program did not answer --help, so TOOL will not start it."))?;
        let version = program::version(&program, &config_home, timeout);

        #[cfg(test)]
        {
            // Not held while waiting: a test may set the next hold meanwhile.
            let held = self.shared.pause.lock().unwrap().take();
            if let Some((reached, go)) = held {
                let _ = reached.send(());
                let _ = go.recv_timeout(Duration::from_secs(20));
            }
        }

        // Last, so as little time as possible passes before the start.
        let path = Path::new(&record.path);
        // The vision file first: the model's check is the longer one.
        let vision = match &req.vision_sha256 {
            Some(wanted) => {
                let picked = vision::pick(&records, path, wanted)?;
                let file = Path::new(&picked.path);
                let before = stamp_of(file);
                let seen = self.check_file(db, file, vision::WHAT, &mut attempt.checked_vision)?;
                if seen != *wanted {
                    return Err(refuse(StatusCode::CONFLICT, VISION_CHANGED));
                }
                let arguments = program::vision_arguments(&help, &picked.path).map_err(|e| refuse(bad, e))?;
                let run = vision::VisionRun { file: picked.file_name.clone(), size: picked.size };
                Some((file.to_path_buf(), before, arguments, run))
            }
            None => None,
        };
        #[cfg(test)]
        if vision.is_some() {
            if let Some(then) = self.shared.after_vision.lock().unwrap().take() {
                then();
            }
        }
        let file_sha256 = self.check_file(db, path, MODEL_FILE, &mut attempt.checked)?;
        if let Some(seen) = &req.sha256 {
            let now = db
                .get_model_file(&record.path)
                .map_err(|_| refuse(failed, "Could not read the model file records."))?;
            if !now.is_some_and(|r| r.sha256 == *seen) {
                return Err(refuse(StatusCode::CONFLICT, settings::FILE_CHANGED));
            }
        }
        match program::split_count(path) {
            Ok(Some(n)) if n > 1 => return Err(refuse(bad, SPLIT)),
            Ok(_) => {}
            Err(_) => return Err(refuse(bad, "The model file's header could not be read.")),
        }

        // 0: the server picks one. Any other program gets one chosen here, and
        // so does one that named none the last time.
        let picks_port = program_stamp
            .filter(|now| help.logs_as_json() && self.shared.named_none.lock().unwrap().get(&program) != Some(now))
            .map(|now| (program.clone(), now));
        let own_port = picks_port.is_some();
        let port = if own_port { 0 } else { self.next_port().map_err(|_| refuse(failed, "No free local port."))? };
        let mut arguments =
            program::arguments(&help, req, &record.path, &record.file_name, port).map_err(|e| refuse(bad, e))?;
        let vision = match vision {
            Some((file, before, added, run)) => {
                // Still the file that was checked, also after the model's check.
                if before.is_none() || stamp_of(&file) != before {
                    return Err(refuse(StatusCode::CONFLICT, VISION_CHANGED));
                }
                arguments.args.extend(added);
                Some(run)
            }
            None => None,
        };
        let key = new_key();
        let mut env = program::host_environment(&config_home);
        env.push(("LLAMA_API_KEY".into(), key.clone()));
        let named = Port::default();
        let tail = if own_port {
            Tail::for_log(named.clone())
        } else {
            let _ = named.set(port);
            Tail::default()
        };
        {
            let mut inner = self.shared.inner.lock().unwrap();
            if !current(&inner, generation) {
                return Err(refuse(StatusCode::CONFLICT, STOPPED_EARLY));
            }
            if attempt.by.is_some_and(|by| Instant::now() >= by) {
                return Err(refuse(StatusCode::CONFLICT, not_ready_in(self.shared.config.start_deadline)));
            }
            inner.busy += 1;
        }
        let spawned = Process::spawn(&program, &arguments.args, env, &program::neutral_dir(), &tail);
        let mut inner = self.shared.inner.lock().unwrap();
        inner.busy -= 1;
        let process = spawned.map_err(|e| refuse(bad, format!("Could not start the program: {e}")))?;
        #[cfg(test)]
        self.shared.spawned.lock().unwrap().push((port, key.clone()));
        if !current(&inner, generation) {
            inner.busy += 1;
            drop(inner);
            self.end_blocking(process);
            return Err(refuse(StatusCode::CONFLICT, STOPPED_EARLY));
        }
        inner.live = Some(Live { process, port: named, picks_port, key, metrics: arguments.metrics, tail });
        inner.info = Some(RunInfo {
            program: req.program.clone(),
            version,
            model_name: record.file_name,
            settings: req.clone(),
            cache_ram_mib: arguments.cache_ram_mib,
            file_sha256,
            vision,
        });
        Ok(())
    }

    /// Start a server. Returns once the process is running; `status` then
    /// says when it is ready.
    pub async fn start(&self, db: Database, data_dir: PathBuf, actor: String, req: StartRequest) -> Result<(), Refusal> {
        match self.start_if(None, "start", db, data_dir, actor, req).await {
            Some((_, started)) => started,
            None => Err(refuse(StatusCode::CONFLICT, STOPPED_EARLY)),
        }
    }

    /// `start`, only while the count of starts and stops is still `only`.
    /// `None`: it is not, and nothing was done. Otherwise the count as this
    /// call left it, and how the start went.
    async fn start_if(
        &self,
        only: Option<u64>,
        action: &'static str,
        db: Database,
        data_dir: PathBuf,
        actor: String,
        req: StartRequest,
    ) -> Option<(u64, Result<(), Refusal>)> {
        let ranges = program::check_ranges(&req).map_err(|e| refuse(StatusCode::BAD_REQUEST, e));
        let (generation, ended) = {
            let mut inner = self.shared.inner.lock().unwrap();
            if only.is_some_and(|n| n != inner.generation) {
                return None;
            }
            let at = inner.generation;
            if let Err(r) = ranges {
                return Some((at, Err(r)));
            }
            if matches!(inner.phase, Phase::Starting | Phase::Ready) {
                let why = "A server is already running or starting. Stop it first.";
                return Some((at, Err(refuse(StatusCode::CONFLICT, why))));
            }
            if inner.busy > 0 {
                return Some((at, Err(refuse(StatusCode::CONFLICT, BUSY))));
            }
            // Everything it started, not only the process we hold.
            if inner.stuck.as_mut().is_some_and(|p| !p.all_gone()) {
                return Some((at, Err(refuse(StatusCode::CONFLICT, STUCK))));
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
            let (launched, attempt) = host.launch_off_thread(generation, &db, &data_dir, &req, Attempt::default()).await;
            let info = host.shared.inner.lock().unwrap().info.clone();
            match launched {
                Ok(()) => {
                    audit(&db, &actor, action, info.as_ref(), "ok", "");
                    let choices = (data_dir, req, attempt);
                    tokio::spawn(watch(Arc::downgrade(&host.shared), generation, db, actor, choices));
                    Ok(())
                }
                Err((code, why)) => {
                    host.refused(generation, &db, &actor, action, &why);
                    Err((code, why))
                }
            }
        });
        let started = task.await.unwrap_or_else(|_| Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "The start failed.")));
        Some((generation, started))
    }

    async fn launch_off_thread(
        &self,
        generation: u64,
        db: &Database,
        data_dir: &Path,
        req: &StartRequest,
        mut attempt: Attempt,
    ) -> (Result<(), Refusal>, Attempt) {
        let (host, db, data_dir, req) = (self.clone(), db.clone(), data_dir.to_path_buf(), req.clone());
        tokio::task::spawn_blocking(move || {
            let launched = host.launch(generation, &db, &data_dir, &req, &mut attempt);
            (launched, attempt)
        })
        .await
        .unwrap_or_else(|_| (Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "The start failed.")), Attempt::default()))
    }

    /// A start that came to no process.
    fn refused(&self, generation: u64, db: &Database, actor: &str, action: &str, why: &str) {
        let mut inner = self.shared.inner.lock().unwrap();
        // `stuck` keeps its own, more urgent, message.
        if current(&inner, generation) && inner.stuck.is_none() {
            inner.phase = Phase::Failed;
            inner.reason = Some(why.to_string());
        }
        drop(inner);
        audit(db, actor, action, None, "refused", why);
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
        // With no condition it always stops.
        self.halt_if(None).await.unwrap_or((false, None, true))
    }

    /// `halt`, only while the count of starts and stops is still `only`.
    /// `None`: it is not, and nothing was stopped. Every other halt raises the
    /// count, also with no server running.
    async fn halt_if(&self, only: Option<u64>) -> Option<(bool, Option<RunInfo>, bool)> {
        let (active, info, process) = {
            let mut inner = self.shared.inner.lock().unwrap();
            if only.is_some_and(|n| n != inner.generation) {
                return None;
            }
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
        Some((active, info, ended))
    }

    pub async fn stop(&self, db: &Database, actor: &str) {
        let (active, info, ended) = self.halt().await;
        if active {
            let (outcome, why) = if ended { ("ok", "") } else { ("failed", STUCK) };
            audit(db, actor, "stop", info.as_ref(), outcome, why);
        }
    }

    /// Refused if the recorded model file is blocked, or is no longer the one
    /// the last start, or the caller, saw. Asked before a restart stops
    /// anything.
    fn same_file_as_last(&self, db: &Database, seen: Option<&str>) -> Result<(), Refusal> {
        let Some(last) = self.shared.inner.lock().unwrap().last.clone() else { return Ok(()) };
        let records = db
            .list_model_files()
            .map_err(|_| refuse(StatusCode::INTERNAL_SERVER_ERROR, "Could not read the model file records."))?;
        // A file TOOL no longer knows is refused by the start itself.
        let Some(record) = records.iter().find(|r| model_id_of(&r.path) == last.model_id) else { return Ok(()) };
        if model_integrity::is_blocking(&record.status) {
            return Err(blocked(&record.status, &record.detail));
        }
        if [seen, last.sha256.as_deref()].into_iter().flatten().any(|hash| hash != record.sha256) {
            return Err(refuse(StatusCode::CONFLICT, CHANGED_SINCE_START));
        }
        vision_still_there(db, &last)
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
            let ready = ready.and_then(|l| Some((*l.port.get()?, l.metrics, l.tail.layers())));
            let status = Status {
                state: inner.phase,
                reason: inner.reason.clone(),
                output: inner.output.clone(),
                run: inner.info.clone(),
                endpoint: ready.map(|(port, ..)| format!("http://{HOST}:{port}/v1")),
                metrics: Metrics::default(),
                sandboxed: false,
                can_stop: matches!(inner.phase, Phase::Starting | Phase::Ready) || inner.stuck.is_some(),
                can_restart: inner.last.is_some(),
            };
            (status, ready)
        };
        if let Some((port, metrics, layers)) = ask {
            status.metrics = read_metrics(port, metrics).await;
            status.metrics.layers_on_gpu = layers.map(|l| l.0);
            status.metrics.layers_total = layers.map(|l| l.1);
        }
        status
    }

    #[cfg(test)]
    fn secret_for_test(&self) -> Option<(u16, String)> {
        self.shared.inner.lock().unwrap().live.as_ref().and_then(|l| Some((*l.port.get()?, l.key.clone())))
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
    pub ready: bool,
}

/// What the server (`None`: this gateway's own) may have open, without waiting
/// for it. `None`: nothing is starting, running, ending or kept. `Some(None)`:
/// something is, and which model file is not known. After a stop it stays held
/// until the process has ended.
pub(crate) fn holding(host: Option<&Host>) -> Option<Option<String>> {
    let mut inner = host.unwrap_or_else(|| global()).shared.inner.lock().unwrap();
    let held = matches!(inner.phase, Phase::Starting | Phase::Ready)
        || inner.live.is_some()
        || inner.busy > 0
        || inner.stuck.as_mut().is_some_and(|p| !p.all_gone());
    held.then(|| inner.info.as_ref().map(|i| i.settings.model_id.clone()))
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
    let base_url = format!("http://{HOST}:{}/v1", live.port.get()?);
    let info = inner.info.as_ref()?;
    Some(Running {
        model_id: info.model_name.clone(),
        model_file: info.settings.model_id.clone(),
        base_url,
        ready: true,
    })
}

/// The hash of the model file the running server was started with, under the
/// same conditions as `running`.
pub(crate) fn file_sha256(host: Option<&Host>) -> Option<String> {
    let mut inner = host.unwrap_or_else(|| global()).shared.inner.lock().unwrap();
    if inner.phase != Phase::Ready || !inner.live.as_mut()?.process.is_running() {
        return None;
    }
    inner.info.as_ref().map(|i| i.file_sha256.clone())
}

/// How many starts and stops were asked of the server. It changes with each
/// one, also with a stop while nothing runs and with TOOL's own end (#118).
pub(crate) fn start_count(host: Option<&Host>) -> u64 {
    host.unwrap_or_else(|| global()).shared.inner.lock().unwrap().generation
}

/// Choices a start would refuse for their values alone.
pub(crate) fn check_choices(req: &StartRequest) -> Result<(), String> {
    program::check_ranges(req)
}

/// How a `swap` went.
pub(crate) enum Swapped {
    /// The new server's process is running.
    Done,
    /// The start was refused. With choices `check_choices` refuses, nothing
    /// was stopped.
    Refused(String),
    /// Someone else started or stopped the server, or TOOL is ending. That
    /// stands: nothing more was done.
    Changed,
}

/// Stop the server and start it with other choices, only while the count of
/// starts and stops is `counter`. It is checked again, in the same lock as the
/// start, after the old process has ended. `counter` follows each of the two
/// steps as it is taken.
pub(crate) async fn swap(
    host: Option<&Host>,
    db: Database,
    data_dir: PathBuf,
    actor: String,
    counter: &AtomicU64,
    req: StartRequest,
) -> Swapped {
    if let Err(why) = check_choices(&req) {
        return Swapped::Refused(why);
    }
    let host = handle(host);
    // A vision file that is not there is found out before anything is stopped.
    if let Err((_, why)) = vision_still_there(&db, &req) {
        return Swapped::Refused(why);
    }
    let count = counter.load(Ordering::SeqCst);
    let Some((active, info, ended)) = host.halt_if(Some(count)).await else { return Swapped::Changed };
    counter.store(count + 1, Ordering::SeqCst);
    if active {
        let (outcome, why) = if ended { ("ok", "") } else { ("failed", STUCK) };
        audit(&db, &actor, "stop_for_comparison", info.as_ref(), outcome, why);
    }
    #[cfg(test)]
    {
        let held = host.shared.between.lock().unwrap().take();
        if let Some((reached, go)) = held {
            let _ = reached.send(());
            let _ = go.await;
        }
        if host.shared.panic_between.swap(false, Ordering::SeqCst) {
            panic!("a test ends this swap between its stop and its start");
        }
    }
    let Some((now, started)) = host.start_if(Some(count + 1), "start_for_comparison", db, data_dir, actor, req).await
    else {
        return Swapped::Changed;
    };
    counter.store(now, Ordering::SeqCst);
    match started {
        Ok(()) => Swapped::Done,
        Err((_, why)) => Swapped::Refused(why),
    }
}

#[cfg(test)]
impl Host {
    /// The next `swap` panics once it has stopped the server.
    pub(crate) fn panic_in_next_swap(&self) {
        self.shared.panic_between.store(true, Ordering::SeqCst);
    }

    /// Holds the next start before its model check: the receiver says it got
    /// there, the sender lets it go on.
    pub(crate) fn hold_next_check(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached_tx, reached) = std::sync::mpsc::channel();
        let (go, go_rx) = std::sync::mpsc::channel();
        *self.shared.pause.lock().unwrap() = Some((reached_tx, go_rx));
        (reached, go)
    }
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
                m.vision = v["modalities"]["vision"].as_bool();
            }
        }
    }
    if let Some(send) = get("metrics").filter(|_| has_metrics) {
        if let Ok(r) = send.await {
            if let Ok(text) = r.text().await {
                let number = |name: &str| {
                    text.lines()
                        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
                        .and_then(|v| v.trim().parse::<f64>().ok())
                        .filter(|v| v.is_finite() && *v >= 0.0)
                };
                // A speed of 0 means nothing was written or read since the last look.
                m.tokens_per_second = number("llamacpp:predicted_tokens_seconds").filter(|v| *v > 0.0);
                m.prompt_tokens_per_second = number("llamacpp:prompt_tokens_seconds").filter(|v| *v > 0.0);
                m.waiting_requests = number("llamacpp:requests_deferred").filter(|v| v.fract() == 0.0).map(|v| v as u64);
            }
        }
    }
    m
}

/// Follow one start until it is stopped or its process ends. A server that
/// ends before it is ready because its port was taken is started again, on a
/// new port with a new key, within the same deadline.
async fn watch(shared: Weak<Shared>, generation: u64, db: Database, actor: String, choices: (PathBuf, StartRequest, Attempt)) {
    let Ok(client) = client() else { return };
    let (data_dir, req, mut attempt) = choices;
    let started = Instant::now();
    let mut starts = 1;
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
            (live.port.get().copied(), live.key.clone(), starting, exited)
        };
        if let Some(code) = exited {
            let code = code.map(|c| format!(" with code {c}")).unwrap_or_default();
            let why = format!("The server ended on its own{code}.");
            if !starting {
                host.finish(generation, Phase::Exited, why, &db, &actor, "exit").await;
                return;
            }
            let Some(down) = host.take_down(generation).await else { return };
            if !(down.ended && down.port_lost) {
                host.report(generation, Phase::Failed, why, down, &db, &actor, "exit");
                return;
            }
            // Stopped in the meantime: nothing more is started.
            if !current(&host.shared.inner.lock().unwrap(), generation) {
                return;
            }
            let deadline = host.shared.config.start_deadline;
            if starts >= MAX_STARTS || started.elapsed() >= deadline {
                let why = if starts >= MAX_STARTS { NO_PORT.to_string() } else { not_ready_in(deadline) };
                host.report(generation, Phase::Failed, why, down, &db, &actor, "exit");
                return;
            }
            starts += 1;
            tracing::info!(starts, "the engine could not have its port; starting it on another");
            attempt.by = started.checked_add(deadline);
            let (launched, back) = host.launch_off_thread(generation, &db, &data_dir, &req, attempt).await;
            attempt = back;
            if let Err((_, why)) = launched {
                // Stopped: the stop has its own row, and there is nothing to add.
                if current(&host.shared.inner.lock().unwrap(), generation) {
                    host.report(generation, Phase::Failed, why, down, &db, &actor, "exit");
                }
                return;
            }
            continue;
        }
        if starting {
            let deadline = host.shared.config.start_deadline;
            let result = if started.elapsed() >= deadline {
                Err(match port {
                    Some(_) => not_ready_in(deadline),
                    None => host.gave_no_port(generation, deadline),
                })
            } else if let Some(port) = port {
                check_ready(&client, port, &key).await
            } else {
                // Not named yet: there is nowhere to ask.
                Ok(false)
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

/// What is left of a server that TOOL ended.
struct Down {
    ended: bool,
    /// Another program has its port, or it said so itself.
    port_lost: bool,
    output: Option<String>,
    info: Option<RunInfo>,
}

impl Host {
    /// The deadline passed and the server had not named its port: remember
    /// that of its program file, and say what the next start does.
    fn gave_no_port(&self, generation: u64, deadline: Duration) -> String {
        let program = {
            let inner = self.shared.inner.lock().unwrap();
            // A start that was stopped tells nothing about the program.
            inner.live.as_ref().filter(|_| current(&inner, generation)).and_then(|l| l.picks_port.clone())
        };
        if let Some((path, stamp)) = program {
            self.shared.named_none.lock().unwrap().insert(path, stamp);
        }
        format!(
            "The server was not ready within {} seconds and did not say which port it uses. Start it again and TOOL will choose the port.",
            deadline.as_secs()
        )
    }

    /// End the process of a start that failed or exited, then say so, with
    /// what it last printed.
    async fn finish(&self, generation: u64, phase: Phase, why: String, db: &Database, actor: &str, action: &str) {
        if let Some(down) = self.take_down(generation).await {
            self.report(generation, phase, why, down, db, actor, action);
        }
    }

    /// `None` if this start is no longer the one asked for.
    async fn take_down(&self, generation: u64) -> Option<Down> {
        let (live, info) = {
            let mut inner = self.shared.inner.lock().unwrap();
            if !current(&inner, generation) {
                return None;
            }
            let live = inner.live.take()?;
            inner.busy += 1;
            (live, inner.info.clone())
        };
        let Live { process, port, tail, key, .. } = live;
        let ended = self.end_process(process).await;
        let (output, port_lost) = tokio::task::spawn_blocking(move || {
            tail.settle();
            let raw = tail.text();
            // A server that picks its own port cannot have lost it.
            let port_lost = !tail.reads_log()
                && (says_port_in_use(&raw) || (ended && port.get().is_some_and(|p| port_taken(*p))));
            (clean_output(&raw, &key), port_lost)
        })
        .await
        .unwrap_or_default();
        let output = Some(output).filter(|s| !s.is_empty());
        Some(Down { ended, port_lost, output, info })
    }

    #[allow(clippy::too_many_arguments)]
    fn report(&self, generation: u64, phase: Phase, why: String, down: Down, db: &Database, actor: &str, action: &str) {
        let why = match down.info.as_ref().and_then(|i| i.vision.as_ref()) {
            Some(v) if phase == Phase::Failed => {
                format!("{why} It was started with the vision file {}. TOOL does not start it again without it.", v.file)
            }
            _ => why,
        };
        {
            let mut inner = self.shared.inner.lock().unwrap();
            if current(&inner, generation) {
                inner.output = down.output;
                if down.ended {
                    inner.phase = phase;
                    inner.reason = Some(why.clone());
                }
            }
        }
        audit(db, actor, action, down.info.as_ref(), "failed", &why);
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

const UNREADABLE_START: &str = "TOOL could not read this start. Use only the listed fields and values.";
const VISION_CHANGED: &str = "The vision file changed while it was checked, so the server was not started.";
/// The page looks for "pick the file again" in it.
const CHANGED_SINCE_START: &str =
    "The model file is not the one this server was started with. Stop the server, pick the file again and press Start.";

async fn start_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    Extension(host): Extension<Host>,
    body: Result<Json<StartRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(req)) = body else { return error(refuse(StatusCode::BAD_REQUEST, UNREADABLE_START)) };
    let actor = Principal::label(&p);
    match host.start(state.db.clone(), state.config.data_dir.clone(), actor, req).await {
        Ok(()) => Json(host.status().await).into_response(),
        Err(r) => error(r),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RestartRequest {
    /// SHA-256 of the model file as the page saw it.
    #[serde(default)]
    sha256: Option<String>,
}

/// Takes a JSON object only; a derived struct alone would also take a list and
/// read it by position.
struct ObjectOnly<T>(T);

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for ObjectOnly<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OnlyMap<T>(std::marker::PhantomData<T>);
        impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for OnlyMap<T> {
            type Value = T;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }
        deserializer.deserialize_map(OnlyMap(std::marker::PhantomData)).map(ObjectOnly)
    }
}

async fn restart_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    Extension(host): Extension<Host>,
    request: axum::extract::Request,
) -> Response {
    // An empty body is fine, also one announced as JSON: older pages send that.
    // Any other body is read by axum's `Json`, which needs
    // `Content-Type: application/json`, so none passes as "no hash".
    let seen = if request.body().size_hint().exact() == Some(0) {
        None
    } else {
        match Json::<ObjectOnly<RestartRequest>>::from_request(request, &state).await {
            Ok(Json(ObjectOnly(req))) => req.sha256,
            Err(_) => return error(refuse(StatusCode::BAD_REQUEST, UNREADABLE_START)),
        }
    };
    if let Err(r) = host.same_file_as_last(&state.db, seen.as_deref()) {
        return error(r);
    }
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
        .route(
            "/engine-host/settings/{model}",
            get(settings::get_handler).put(settings::put_handler).delete(settings::delete_handler),
        )
        .layer(Extension(host))
}

pub fn routes() -> Router<AppState> {
    routes_with(global().clone())
}
