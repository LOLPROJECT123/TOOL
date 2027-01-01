use super::*;
use crate::model_integrity::{self, scanner::build_test_gguf};
use crate::providers::{ChatMessage, GenerationRequest};
use axum::body::Body;
use axum::http::Request;
use axum::Router;
use serde_json::Value;
use std::net::{SocketAddr, TcpStream};
use std::sync::RwLock;
use tower::ServiceExt;

const ROOT: &str = "root-token-for-engine-tests";

/// The fake server, compiled once per test run.
fn fake() -> &'static Path {
    static BIN: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    &BIN.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("fake_llama_server.rs");
        std::fs::write(&source, include_str!("testdata/fake_llama_server.rs")).unwrap();
        let out = dir.path().join(program::PROGRAM_NAME);
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
        let status = std::process::Command::new(rustc)
            .args(["--edition", "2021", "-o"])
            .arg(&out)
            .arg(&source)
            .status()
            .expect("rustc runs");
        assert!(status.success(), "the fake server must build");
        (dir, out)
    })
    .1
}

/// A folder holding the fake under llama-server's name, behaving as `mode`.
fn install(root: &Path, mode: &str) -> PathBuf {
    let bin = root.join(format!("bin-{mode}"));
    std::fs::create_dir_all(&bin).unwrap();
    let to = bin.join(program::PROGRAM_NAME);
    // A link, not a copy: a freshly written program can be "busy" on Linux.
    if std::fs::hard_link(fake(), &to).is_err() {
        std::fs::copy(fake(), &to).unwrap();
    }
    std::fs::write(bin.join("mode"), mode).unwrap();
    bin
}

struct T<D = crate::test_folders::Folder> {
    db: Database,
    data: PathBuf,
    bin: PathBuf,
    model: PathBuf,
    host: Host,
    // Last: fields are dropped in this order, and Windows cannot delete a
    // folder while the database or a program in it is still open.
    _dir: D,
}

fn record_model(db: &Database, dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let model = dir.join("tiny-q4.gguf");
    std::fs::write(&model, build_test_gguf(Some("{{ messages }}"), &[])).unwrap();
    model_integrity::observe(db, &model).unwrap();
    model
}

fn host_for(bin: &Path, deadline: Duration) -> Host {
    Host::new(HostConfig {
        search_dirs: Some(vec![bin.to_path_buf()]),
        start_deadline: deadline,
        probe_timeout: Duration::from_secs(20),
        end_limit: Duration::from_secs(10),
        system_config_dirs: Vec::new(),
    })
}

fn setup_with(mode: &str, deadline: Duration) -> T {
    let t = setup_plain(mode, deadline);
    T { db: t.db, data: t.data, bin: t.bin, model: t.model, host: t.host, _dir: t._dir.into() }
}

/// The setup with a folder that goes the moment the setup does.
fn setup_plain(mode: &str, deadline: Duration) -> T<tempfile::TempDir> {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let db = Database::open(&data.join("harness.db")).unwrap();
    let model = record_model(&db, &dir.path().join("models"));
    let bin = install(dir.path(), mode);
    let host = host_for(&bin, deadline);
    T { db, data, bin, model, host, _dir: dir }
}

fn setup(mode: &str) -> T {
    setup_with(mode, Duration::from_secs(60))
}

impl T {
    fn request(&self) -> StartRequest {
        StartRequest {
            program: self.bin.join(program::PROGRAM_NAME).to_string_lossy().into_owned(),
            model_id: model_id_of(&self.model.to_string_lossy()),
            ..Default::default()
        }
    }
    async fn start_with(&self, req: StartRequest) -> Result<(), Refusal> {
        self.host.start(self.db.clone(), self.data.clone(), "owner".into(), req).await
    }
    async fn start(&self) {
        self.start_with(self.request()).await.expect("start");
    }
    async fn until(&self, phase: Phase) -> Status {
        for _ in 0..600 {
            let s = self.host.status().await;
            if s.state == phase {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let s = self.host.status().await;
        panic!("never became {phase:?}: {s:?}");
    }
    async fn ready(&self) -> (u16, String) {
        self.start().await;
        self.until(Phase::Ready).await;
        self.host.secret_for_test().unwrap()
    }
    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.bin.join(name)).unwrap_or_default()
    }
    fn audit(&self) -> String {
        serde_json::to_string(&self.db.list_audit_log().unwrap()).unwrap()
    }
    /// A start that failed or exited shows its phase a moment before its audit
    /// row is written. Wait for the rows, and a moment more so that one too
    /// many is there as well. The test then checks the exact numbers.
    async fn until_audited(&self, rows: &[(&str, usize)]) {
        for _ in 0..600 {
            if rows.iter().all(|(action, n)| self.audited(action) >= *n) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// A process a test started itself, ended however the test ends.
struct Own(std::process::Child);

impl Drop for Own {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn open(port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(300)).is_ok()
}

fn closes(port: u16) -> bool {
    for _ in 0..100 {
        if !open(port) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn read_port(path: &Path) -> u16 {
    for _ in 0..400 {
        if let Some(p) = std::fs::read_to_string(path).ok().and_then(|s| s.trim().parse().ok()) {
            return p;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("no port in {}", path.display());
}

#[tokio::test]
async fn dropping_the_setup_removes_its_folder() {
    let t = setup_plain("ok", Duration::from_secs(60));
    let folder = t._dir.path().to_path_buf();
    drop(t);
    assert!(!folder.exists(), "the test's folder was left behind");
}

#[tokio::test]
async fn start_reaches_ready_on_loopback_and_stop_ends_it() {
    let t = setup("ok");
    let (port, key) = t.ready().await;
    let s = t.host.status().await;
    assert_eq!(s.endpoint.as_deref(), Some(format!("http://127.0.0.1:{port}/v1").as_str()));
    assert_eq!(s.metrics.context_per_slot, Some(4096));
    assert_eq!(s.metrics.slots, Some(2));
    assert_eq!(s.metrics.tokens_per_second, Some(12.5));
    assert!(!s.sandboxed);
    let run = s.run.unwrap();
    assert_eq!(run.model_name, "tiny-q4.gguf");
    assert_eq!(run.version.as_deref(), Some("version: 4242 (fake)"));

    let argv: Vec<String> = t.read("argv").lines().map(String::from).collect();
    let after = |flag: &str| argv[argv.iter().position(|a| a == flag).expect(flag) + 1].clone();
    assert_eq!(after("--host"), "127.0.0.1");
    assert_eq!(after("--port"), port.to_string());
    // This program cannot log as JSON, so the port is chosen for it.
    assert!(!argv.iter().any(|a| a == "--log-jsonl"), "{argv:?}");
    assert_eq!(after("--model"), t.model.to_string_lossy());
    assert_eq!(after("--alias"), "tiny-q4.gguf");
    for flag in ["--no-ui", "--no-agent", "--no-ui-mcp-proxy"] {
        assert!(argv.iter().any(|a| a == flag), "{flag} missing from {argv:?}");
    }
    assert!(!argv.iter().any(|a| a.contains(&key) || a == "--api-key" || a == "--rpc" || a == "--tools"));
    let env = t.read("env");
    assert!(env.lines().any(|l| l == "LLAMA_API_KEY"));
    assert!(!env.lines().any(|l| l.starts_with("LLAMA_ARG_") || l == "HARNESS_TOKEN"));

    t.host.stop(&t.db, "owner").await;
    assert_eq!(t.host.status().await.state, Phase::Stopped);
    assert!(closes(port), "the server is still listening");
    let audit = t.audit();
    assert!(audit.contains("\\\"start\\\"") && audit.contains("\\\"stop\\\""), "{audit}");
}

#[tokio::test]
async fn a_start_without_a_hash_keeps_the_hash_the_check_saw() {
    let t = setup("ok");
    let recorded = t.db.get_model_file(&t.model.to_string_lossy()).unwrap().unwrap().sha256;
    assert!(t.request().sha256.is_none());
    t.ready().await;
    assert_eq!(file_sha256(Some(&t.host)).as_deref(), Some(recorded.as_str()));
    let shown = serde_json::to_string(&t.host.status().await).unwrap();
    assert!(!shown.contains(&recorded) && !shown.contains("file_sha256"), "{shown}");
    t.host.stop(&t.db, "owner").await;
    assert_eq!(file_sha256(Some(&t.host)), None);
}

#[test]
fn the_environment_keeps_gpu_variables_and_drops_secrets_and_server_options() {
    let pairs = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
    let absolute = if cfg!(windows) { r"C:\cuda\bin" } else { "/opt/cuda/lib" };
    let out = program::environment(
        pairs(&[
            ("CUDA_VISIBLE_DEVICES", "0"),
            ("LD_LIBRARY_PATH", absolute),
            ("PATH", "relative"),
            ("LLAMA_ARG_HOST", "0.0.0.0"),
            ("LLAMA_ARG_TOOLS", "all"),
            ("OPENAI_API_KEY", "x"),
            ("HARNESS_TOKEN", "x"),
            ("APPDATA", absolute),
            ("ProgramData", absolute),
            ("XDG_CONFIG_HOME", absolute),
        ]),
        Path::new("private-config"),
    );
    let mut names: Vec<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
    names.sort();
    let mut expected = vec!["CUDA_VISIBLE_DEVICES", "LD_LIBRARY_PATH", "PATH"];
    if !cfg!(windows) {
        expected.push("XDG_CONFIG_HOME");
        assert!(out.iter().any(|(k, v)| k == "XDG_CONFIG_HOME" && v == "private-config"));
    }
    assert_eq!(names, expected);
    assert!(out.iter().any(|(k, v)| k == "PATH" && v.is_empty()));
}

/// The server and the version and help calls get the scrubbed environment and
/// no config folder of the user's or the system's.
#[tokio::test]
async fn the_server_gets_only_the_scrubbed_environment_and_no_outside_config_folder() {
    // Set by cargo for this process, and on no list of the server's.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let t = setup("ok");
    t.ready().await;
    for prefix in ["", "probe-"] {
        let env = t.read(&format!("{prefix}env"));
        let has = |name: &str| env.lines().any(|l| l.eq_ignore_ascii_case(name));
        assert!(has("PATH"), "{prefix}: nothing recorded");
        assert!(!has("CARGO_MANIFEST_DIR"), "{prefix}: the gateway's environment was passed on");
        if cfg!(windows) {
            assert!(!has("APPDATA") && !has("PROGRAMDATA"), "{prefix}: {env}");
        } else {
            let config = PathBuf::from(t.read(&format!("{prefix}config-home")));
            assert_eq!(config, t.data.join("engine-host").join("no-config"));
            assert_eq!(std::fs::read_dir(config).unwrap().count(), 0);
        }
    }
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_system_wide_config_file_means_no_start() {
    let mut t = setup("ok");
    let etc = t._dir.path().join("etc-llama");
    std::fs::create_dir_all(&etc).unwrap();
    std::fs::write(etc.join("config.ini"), "[*]\nhost = 0.0.0.0\n").unwrap();
    t.host = Host::new(HostConfig {
        search_dirs: Some(vec![t.bin.clone()]),
        system_config_dirs: vec![etc],
        ..HostConfig::default()
    });
    let (code, why) = t.start_with(t.request()).await.unwrap_err();
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(why.contains("config.ini") && why.contains("will not start"), "{why}");
    assert!(t.read("argv").is_empty());
}

/// A header with `split.count` and nothing else.
fn split_gguf(count: u16) -> Vec<u8> {
    let mut out = b"GGUF".to_vec();
    out.extend_from_slice(&3u32.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());
    out.extend_from_slice(&1u64.to_le_bytes());
    out.extend_from_slice(&11u64.to_le_bytes());
    out.extend_from_slice(b"split.count");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out
}

#[tokio::test]
async fn split_models_are_not_supported_by_name_or_by_header() {
    let t = setup("ok");
    let dir = t.model.parent().unwrap().to_path_buf();
    let named = dir.join("big-00001-of-00003.gguf");
    std::fs::write(&named, build_test_gguf(Some("{{ messages }}"), &[])).unwrap();
    let renamed = dir.join("renamed-part.gguf");
    std::fs::write(&renamed, split_gguf(3)).unwrap();
    let whole = dir.join("one-part.gguf");
    std::fs::write(&whole, split_gguf(1)).unwrap();
    for path in [&named, &renamed, &whole] {
        let rec = model_integrity::observe(&t.db, path).unwrap();
        assert!(!model_integrity::is_blocking(&rec.status), "{}: {}", rec.file_name, rec.detail);
    }
    let models = t.host.options(&t.db, &t.data).unwrap().models;
    let usable = |name: &str| models.iter().find(|m| m.name == name).unwrap().usable;
    assert!(!usable("big-00001-of-00003.gguf") && !usable("renamed-part.gguf"));
    assert!(usable("one-part.gguf") && usable("tiny-q4.gguf"));
    for path in [&named, &renamed] {
        let req = StartRequest { model_id: model_id_of(&path.to_string_lossy()), ..t.request() };
        let (code, why) = t.start_with(req).await.unwrap_err();
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(why.contains("split"), "{why}");
    }
    assert!(t.read("argv").is_empty());
    assert!(!program::split_name("model-q4-of-thing.gguf") && program::split_name("A-00002-OF-00002.GGUF"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_during_the_model_check_starts_nothing() {
    let t = setup("ok");
    let (reached_tx, reached) = std::sync::mpsc::channel();
    let (go, go_rx) = std::sync::mpsc::channel();
    *t.host.shared.pause.lock().unwrap() = Some((reached_tx, go_rx));
    let (host, db, data, req) = (t.host.clone(), t.db.clone(), t.data.clone(), t.request());
    let start = tokio::spawn(async move { host.start(db, data, "owner".into(), req).await });
    reached.recv_timeout(Duration::from_secs(30)).unwrap();
    let status = t.host.status().await;
    assert!(status.state == Phase::Starting && status.can_stop);
    t.host.stop(&t.db, "owner").await;
    go.send(()).unwrap();
    assert_eq!(start.await.unwrap().unwrap_err().0, StatusCode::CONFLICT);
    assert!(t.host.secret_for_test().is_none(), "a process is live");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(t.read("argv").is_empty(), "the server was started");
    assert_eq!(t.host.status().await.state, Phase::Stopped);
}

/// Stop with a server that will not end, so it is kept as stuck.
async fn leave_stuck(t: &T) {
    use std::sync::atomic::Ordering;
    t.host.shared.fail_end.store(true, Ordering::SeqCst);
    t.host.stop(&t.db, "owner").await;
    t.host.shared.fail_end.store(false, Ordering::SeqCst);
}

#[tokio::test]
async fn processes_left_behind_block_the_next_start_without_the_one_we_hold() {
    let t = setup("ok");
    let (port, _) = t.ready().await;
    leave_stuck(&t).await;
    t.host.shared.inner.lock().unwrap().stuck.as_mut().expect("kept").members_left = true;
    // The process we hold ends by itself.
    std::fs::write(t.bin.join("quit"), "").unwrap();
    assert!(closes(port));
    std::thread::sleep(Duration::from_millis(500));
    let refused = t.start_with(t.request()).await;
    t.host.shared.inner.lock().unwrap().stuck.as_mut().into_iter().for_each(|p| p.members_left = false);
    t.host.stop(&t.db, "owner").await;
    std::fs::remove_file(t.bin.join("quit")).unwrap();
    let (code, why) = refused.expect_err("something is still running");
    assert_eq!(code, StatusCode::CONFLICT, "{why}");
    t.ready().await;
    t.host.stop(&t.db, "owner").await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_child_that_outlives_the_watcher_blocks_the_next_start() {
    let t = setup("children");
    let (port, _) = t.ready().await;
    let child = read_port(&t.bin.join("child-port"));
    leave_stuck(&t).await;
    let group = t.host.shared.inner.lock().unwrap().stuck.as_ref().expect("kept").group();
    assert!(group > 1);
    // SAFETY: the watcher this test's host started, not yet waited for.
    unsafe { libc::kill(group, libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(500));
    let alive = open(port) && open(child);
    // Refused while they are there; this look also lets TOOL end them.
    let refused = t.start_with(t.request()).await;
    assert!(alive, "the server and its child outlived the watcher");
    let (code, why) = refused.expect_err("the group is not empty");
    assert_eq!(code, StatusCode::CONFLICT, "{why}");
    assert!(closes(port) && closes(child));
    for attempt in 0.. {
        match t.start_with(t.request()).await {
            Ok(()) => break,
            Err((_, why)) => assert!(attempt < 100, "{why}"),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    t.until(Phase::Ready).await;
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_process_that_will_not_end_is_reported_and_blocks_the_next_start() {
    use std::sync::atomic::Ordering;
    let t = setup("ok");
    let (port, _) = t.ready().await;
    t.host.shared.fail_end.store(true, Ordering::SeqCst);
    t.host.stop(&t.db, "owner").await;
    let s = t.host.status().await;
    assert!(s.state == Phase::Failed && s.can_stop, "{s:?}");
    assert!(s.reason.unwrap().contains("could not end"));
    let (code, why) = t.start_with(t.request()).await.unwrap_err();
    assert_eq!(code, StatusCode::CONFLICT, "{why}");
    assert!(open(port));
    t.host.shared.fail_end.store(false, Ordering::SeqCst);
    t.host.stop(&t.db, "owner").await;
    assert!(closes(port));
    t.ready().await;
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn hidden_programs_are_counted_and_a_refused_start_can_be_restarted() {
    let t = setup("ok");
    install(&t.data, "planted");
    let host = host_for(&t.data.join("bin-planted"), Duration::from_secs(5));
    let options = host.options(&t.db, &t.data).unwrap();
    assert!(options.programs.is_empty() && options.hidden_programs == 1);

    std::fs::write(&t.model, b"GGUF-changed").unwrap();
    assert!(!t.host.status().await.can_restart);
    assert!(t.start_with(t.request()).await.is_err());
    assert!(t.host.status().await.can_restart);
    let (_, why) = t.host.restart(t.db.clone(), t.data.clone(), "owner".into()).await.unwrap_err();
    assert!(why.contains("integrity"), "{why}");
}

#[tokio::test]
async fn the_key_is_in_no_status_row_log_or_file() {
    let t = setup("ok");
    let (_, key) = t.ready().await;
    assert_eq!(key.len(), 64);
    let status = serde_json::to_string(&t.host.status().await).unwrap();
    assert!(!status.contains(&key), "{status}");
    assert!(!t.audit().contains(&key));
    assert!(!t.read("argv").contains(&key));
    for entry in std::fs::read_dir(&t.data).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap_or_default();
        assert!(!bytes.windows(key.len()).any(|w| w == key.as_bytes()));
    }
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_server_that_rejects_the_key_is_never_ready() {
    let t = setup("wrongkey");
    t.start().await;
    let s = t.until(Phase::Failed).await;
    assert!(s.reason.unwrap().contains("did not accept the key"));
    assert!(s.endpoint.is_none());
}

#[tokio::test]
async fn a_server_that_answers_without_the_key_is_stopped() {
    let t = setup("openkey");
    t.start().await;
    let s = t.until(Phase::Failed).await;
    assert!(s.reason.unwrap().contains("had no key"));
    let argv = t.read("argv");
    let port: u16 = argv.lines().skip_while(|l| *l != "--port").nth(1).unwrap().parse().unwrap();
    assert!(closes(port));
}

#[tokio::test]
async fn a_server_that_is_never_healthy_fails_at_the_deadline() {
    let t = setup_with("hang", Duration::from_secs(1));
    t.start().await;
    let s = t.until(Phase::Failed).await;
    assert!(s.reason.unwrap().contains("not ready within"));
}

#[tokio::test]
async fn a_server_that_ends_on_its_own_is_shown_as_exited() {
    let t = setup("ok");
    let (port, _) = t.ready().await;
    std::fs::write(t.bin.join("quit"), "").unwrap();
    let s = t.until(Phase::Exited).await;
    assert!(s.endpoint.is_none() && s.reason.unwrap().contains("ended on its own"));
    assert!(key_for(&reqwest::Url::parse(&format!("http://127.0.0.1:{port}/v1")).unwrap()).is_none());
    t.until_audited(&[("exit", 1)]).await;
    assert_eq!(t.audited("exit"), 1, "{}", t.audit());
}

#[tokio::test]
async fn failure_output_is_short_and_has_no_secrets() {
    let t = setup("die");
    t.start().await;
    let s = t.until(Phase::Failed).await;
    let out = s.output.expect("output");
    assert!(out.len() <= 2048, "{}", out.len());
    assert!(out.contains("out of memory"), "{out}");
    assert!(!out.contains("ghp_abcdefghij"), "{out}");
    assert!(!out.contains("api_keys"), "{out}");
    assert!(out.contains("key was [REDACTED_SECRET]"), "{out}");
}

/// A port another program holds, as one that took it before the server could.
fn taken_port() -> u16 {
    let other = std::net::TcpListener::bind((HOST, 0)).unwrap();
    let port = other.local_addr().unwrap().port();
    std::thread::spawn(move || other.incoming().for_each(drop));
    port
}

impl T {
    fn use_ports(&self, ports: &[u16]) {
        self.host.shared.ports.lock().unwrap().extend(ports.iter().copied());
    }
    /// The port and key of every process spawned.
    fn spawned(&self) -> Vec<(u16, String)> {
        self.host.shared.spawned.lock().unwrap().clone()
    }
    fn nothing_is_left(&self) {
        let inner = self.host.shared.inner.lock().unwrap();
        assert!(inner.live.is_none() && inner.stuck.is_none() && inner.busy == 0);
    }
    /// Actions in the audit log, counted by name.
    fn audited(&self, action: &str) -> usize {
        self.audit().matches(&format!("\\\"{action}\\\"")).count()
    }
}

#[tokio::test]
async fn a_port_taken_once_gives_a_start_on_another() {
    let t = setup("ok");
    let blocked = taken_port();
    t.use_ports(&[blocked]);
    let (port, key) = t.ready().await;
    let spawned = t.spawned();
    // A third start if the free port was taken as well.
    assert!((2..=3).contains(&spawned.len()), "{}", spawned.len());
    assert_eq!(spawned[0].0, blocked);
    assert_ne!(spawned[0].1, key, "each start has its own key");
    assert_eq!(spawned.last(), Some(&(port, key.clone())));
    assert_ne!(port, blocked);
    let status = t.host.status().await;
    assert_eq!(status.endpoint, Some(format!("http://127.0.0.1:{port}/v1")));
    assert!(key_for(&reqwest::Url::parse(&format!("http://127.0.0.1:{blocked}/v1")).unwrap()).is_none());
    assert_eq!((t.audited("start"), t.audited("exit")), (1, 0), "{}", t.audit());
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_port_taken_every_time_is_told_plainly_after_three_starts() {
    // `die` says nothing about ports: the port is seen to be taken.
    let t = setup("die");
    let blocked = [taken_port(), taken_port(), taken_port()];
    t.use_ports(&blocked);
    t.start().await;
    let s = t.until(Phase::Failed).await;
    assert_eq!(s.reason.as_deref(), Some("The engine could not get a free local port. Try again."));
    assert!(s.endpoint.is_none() && !s.can_stop);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let spawned = t.spawned();
    assert_eq!(spawned.iter().map(|s| s.0).collect::<Vec<_>>(), blocked);
    assert!(spawned[0].1 != spawned[1].1 && spawned[1].1 != spawned[2].1 && spawned[0].1 != spawned[2].1);
    t.nothing_is_left();
    t.until_audited(&[("exit", 1)]).await;
    assert_eq!(t.audited("exit"), 1, "{}", t.audit());
}

#[tokio::test]
async fn a_server_that_says_its_port_is_in_use_is_started_again() {
    let t = setup("cantbind");
    t.start().await;
    let s = t.until(Phase::Failed).await;
    assert!(s.reason.unwrap().contains("free local port"));
    assert_eq!(t.spawned().len(), 3);
    let hashed = t.host.shared.hashed.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(hashed, 1, "an unchanged model file was hashed again");
    t.until_audited(&[("start", 1), ("exit", 1)]).await;
    assert_eq!((t.audited("start"), t.audited("exit")), (1, 1), "{}", t.audit());
    t.nothing_is_left();
}

impl T {
    /// Holds the next start before its model check: `recv` says it got there,
    /// `send` lets it go on.
    fn hold_next_start(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached_tx, reached) = std::sync::mpsc::channel();
        let (go, go_rx) = std::sync::mpsc::channel();
        *self.host.shared.pause.lock().unwrap() = Some((reached_tx, go_rx));
        (reached, go)
    }

    /// Start, and wait until the repeat is being held.
    async fn until_the_repeat_is_held(&self) -> std::sync::mpsc::Sender<()> {
        let (first, go_first) = self.hold_next_start();
        let (host, db, data, req) = (self.host.clone(), self.db.clone(), self.data.clone(), self.request());
        let start = tokio::spawn(async move { host.start(db, data, "owner".into(), req).await });
        first.recv_timeout(Duration::from_secs(30)).unwrap();
        let (second, go_second) = self.hold_next_start();
        go_first.send(()).unwrap();
        start.await.unwrap().unwrap();
        second.recv_timeout(Duration::from_secs(30)).unwrap();
        go_second
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deadline_that_passes_during_a_repeat_starts_nothing_more() {
    let t = setup_with("cantbind", Duration::from_secs(5));
    let go = t.until_the_repeat_is_held().await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    go.send(()).unwrap();
    let s = t.until(Phase::Failed).await;
    assert!(s.reason.unwrap().contains("not ready within 5 seconds"));
    assert_eq!(t.spawned().len(), 1, "a server was started after the deadline");
    t.until_audited(&[("start", 1), ("exit", 1)]).await;
    assert_eq!((t.audited("start"), t.audited("exit")), (1, 1), "{}", t.audit());
    t.nothing_is_left();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_model_changed_before_a_repeat_is_not_started() {
    let t = setup("cantbind");
    let go = t.until_the_repeat_is_held().await;
    std::fs::write(&t.model, build_test_gguf(Some("{{ messages }} changed"), &[])).unwrap();
    go.send(()).unwrap();
    let s = t.until(Phase::Failed).await;
    assert!(s.reason.unwrap().contains("failed its integrity check"));
    assert_eq!(t.spawned().len(), 1);
    t.until_audited(&[("start", 1), ("exit", 1)]).await;
    assert_eq!((t.audited("start"), t.audited("exit")), (1, 1), "{}", t.audit());
    t.nothing_is_left();
}

#[tokio::test]
async fn a_server_that_listened_and_then_died_is_not_started_again() {
    let t = setup("healthythendies");
    t.start().await;
    let s = t.until(Phase::Failed).await;
    assert!(s.reason.unwrap().contains("ended on its own with code 4"));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(t.spawned().len(), 1);
}

#[tokio::test]
async fn another_early_failure_is_not_started_again() {
    let t = setup("die");
    t.start().await;
    let s = t.until(Phase::Failed).await;
    assert!(s.reason.unwrap().contains("ended on its own with code 3"));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(t.spawned().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_between_two_starts_starts_nothing_more() {
    let t = setup("cantbind");
    let go = t.until_the_repeat_is_held().await;
    let status = t.host.status().await;
    assert!(status.state == Phase::Starting && status.can_stop);
    t.host.stop(&t.db, "owner").await;
    go.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(t.spawned().len(), 1, "a server was started after Stop");
    assert_eq!(t.host.status().await.state, Phase::Stopped);
    assert_eq!((t.audited("start"), t.audited("exit")), (1, 0), "{}", t.audit());
    t.nothing_is_left();
}

impl T {
    /// Ready on the port the server itself has, and on nothing else.
    async fn ready_on_its_own_port(&self) -> u16 {
        let (port, _) = self.ready().await;
        assert_eq!(port, read_port(&self.bin.join("port")));
        let status = self.host.status().await;
        assert_eq!(status.endpoint, Some(format!("http://127.0.0.1:{port}/v1")));
        port
    }
}

#[tokio::test]
async fn the_engine_picks_its_own_port_when_it_can_say_which() {
    let t = setup("jsonl-ok");
    let port = t.ready_on_its_own_port().await;
    let argv: Vec<String> = t.read("argv").lines().map(String::from).collect();
    assert_eq!(argv[argv.iter().position(|a| a == "--port").unwrap() + 1], "0");
    assert!(argv.iter().any(|a| a == "--log-jsonl"), "{argv:?}");
    assert_eq!(t.spawned().len(), 1);
    t.host.stop(&t.db, "owner").await;
    assert!(closes(port));
}

#[tokio::test]
async fn nothing_is_asked_before_the_port_line_is_complete() {
    let t = setup("jsonl-split");
    t.start().await;
    read_port(&t.bin.join("port"));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let s = t.host.status().await;
    assert!(s.state == Phase::Starting && s.endpoint.is_none(), "{s:?}");
    assert!(!t.bin.join("hit").exists(), "asked before the line ended");
    std::fs::write(t.bin.join("say-end"), "").unwrap();
    t.until(Phase::Ready).await;
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn the_port_line_is_found_after_a_long_output() {
    let t = setup("jsonl-late");
    t.ready_on_its_own_port().await;
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_port_line_may_name_localhost() {
    let t = setup("jsonl-localhost");
    t.ready_on_its_own_port().await;
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn only_the_first_whole_port_message_counts() {
    let t = setup("jsonl-quoted");
    let port = t.ready_on_its_own_port().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(t.host.status().await.endpoint, Some(format!("http://127.0.0.1:{port}/v1")));
    assert!(!t.bin.join("other-hit").exists());
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn the_words_elsewhere_than_a_port_line_are_only_shown() {
    let t = setup_with("jsonl-wrong", Duration::from_secs(5));
    t.start().await;
    let s = t.until(Phase::Failed).await;
    assert!(s.reason.unwrap().contains("not ready within 5 seconds"));
    let out = s.output.expect("output");
    assert!(out.contains("listening on http://127.0.0.1:"), "{out}");
    assert!(!t.bin.join("other-hit").exists() && !t.bin.join("hit").exists());
    t.nothing_is_left();
}

#[tokio::test]
async fn the_json_log_is_shown_as_text_without_the_key() {
    let t = setup("jsonl-die");
    t.start().await;
    let s = t.until(Phase::Failed).await;
    assert!(s.reason.unwrap().contains("ended on its own with code 3"));
    let out = s.output.expect("output");
    assert!(out.contains("out of memory"), "{out}");
    assert!(out.contains("key was [REDACTED_SECRET]"), "{out}");
    assert!(!out.contains("\"msg\""), "{out}");
    assert!(out.contains("a warning beside the log"), "{out}");
    let spawned = t.spawned();
    assert_eq!(spawned.len(), 1);
    assert!(!out.contains(&spawned[0].1));
    // Ending early says nothing about whether it names its port.
    t.start().await;
    t.until(Phase::Failed).await;
    assert_eq!(t.spawned()[1].0, 0);
}

#[tokio::test]
async fn stop_while_the_model_loads_ends_the_server() {
    let t = setup("jsonl-loading");
    t.start().await;
    let port = read_port(&t.bin.join("port"));
    assert_eq!(t.host.status().await.state, Phase::Starting);
    t.host.stop(&t.db, "owner").await;
    assert_eq!(t.host.status().await.state, Phase::Stopped);
    assert!(closes(port));
    t.nothing_is_left();
    // A stopped start says nothing about whether it names its port.
    t.start().await;
    assert_eq!(t.spawned()[1].0, 0);
    t.host.stop(&t.db, "owner").await;
}

/// Gives this test a program file of its own, a new one each time, as an update
/// leaves one. The stand-in the tests share would change with every other test.
fn replace_program(bin: &Path) {
    let program = bin.join(program::PROGRAM_NAME);
    std::fs::rename(&program, bin.join(format!("old-{}", uuid::Uuid::new_v4().simple()))).unwrap();
    if cfg!(windows) {
        std::fs::copy(fake(), &program).unwrap();
    } else {
        // Copied by another process: a file this one wrote can be "busy".
        assert!(std::process::Command::new("cp").arg(fake()).arg(&program).status().unwrap().success());
    }
}

const NO_PORT_NAMED: &str = "The server was not ready within 5 seconds and did not say which port it uses. Start it again and TOOL will choose the port.";

impl T {
    /// A start that reaches the deadline before the server names its port.
    async fn start_without_a_named_port(&self) {
        self.start().await;
        let s = self.until(Phase::Failed).await;
        assert_eq!(s.reason.as_deref(), Some(NO_PORT_NAMED));
        assert!(s.endpoint.is_none());
        assert!(!self.bin.join("hit").exists(), "asked on a port that was not named");
        self.nothing_is_left();
    }

    /// The next start is ready on a port chosen here, without the option.
    async fn ready_on_a_chosen_port(&self) {
        let (port, _) = self.ready().await;
        let spawned = self.spawned();
        assert_eq!(spawned.last().map(|s| s.0), Some(port));
        assert_ne!(port, 0);
        let argv = self.read("argv");
        assert!(!argv.lines().any(|a| a == "--log-jsonl"), "{argv}");
        self.host.stop(&self.db, "owner").await;
    }
}

#[tokio::test]
async fn a_program_that_names_no_port_gets_one_chosen_at_the_next_start() {
    let t = setup_with("jsonl-mute", Duration::from_secs(5));
    replace_program(&t.bin);
    t.start_without_a_named_port().await;
    assert_eq!(t.spawned().len(), 1, "started again by itself");
    t.ready_on_a_chosen_port().await;
}

#[tokio::test]
async fn a_slow_model_is_ready_at_the_second_start() {
    let t = setup_with("jsonl-slow", Duration::from_secs(5));
    replace_program(&t.bin);
    t.start_without_a_named_port().await;
    t.ready_on_a_chosen_port().await;
}

#[tokio::test]
async fn an_updated_program_is_asked_to_pick_its_port_again() {
    let t = setup_with("jsonl-mute", Duration::from_secs(5));
    replace_program(&t.bin);
    t.start_without_a_named_port().await;
    replace_program(&t.bin);
    t.start_without_a_named_port().await;
    assert_eq!(t.spawned().iter().map(|s| s.0).collect::<Vec<_>>(), [0, 0]);
}

#[tokio::test]
async fn stop_ends_the_processes_the_server_started() {
    let t = setup("children");
    let (port, _) = t.ready().await;
    let child = read_port(&t.bin.join("child-port"));
    assert!(open(child));
    t.host.stop(&t.db, "owner").await;
    assert!(closes(port), "server");
    assert!(closes(child), "its child");
}

/// Run by the next test in a process of its own, which is then killed.
#[tokio::test]
async fn engine_host_parent_helper() {
    let Ok(root) = std::env::var("TOOL_ENGINE_HELPER_DIR") else { return };
    let root = PathBuf::from(root);
    let data = root.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let db = Database::open(&data.join("harness.db")).unwrap();
    let model = record_model(&db, &root.join("models"));
    let bin = root.join("bin-children");
    let host = host_for(&bin, Duration::from_secs(60));
    let req = StartRequest {
        program: bin.join(program::PROGRAM_NAME).to_string_lossy().into_owned(),
        model_id: model_id_of(&model.to_string_lossy()),
        ..Default::default()
    };
    host.start(db, data, "owner".into(), req).await.unwrap();
    while host.status().await.state != Phase::Ready {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (port, _) = host.secret_for_test().unwrap();
    std::fs::write(root.join("ready.tmp"), port.to_string()).unwrap();
    std::fs::rename(root.join("ready.tmp"), root.join("ready")).unwrap();
    tokio::time::sleep(Duration::from_secs(120)).await;
}

#[test]
fn the_server_and_its_children_end_when_tool_is_killed() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let bin = install(dir.path(), "children");
    let mut tool = Own(std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "engine_host::tests::engine_host_parent_helper", "--nocapture"])
        .env("TOOL_ENGINE_HELPER_DIR", dir.path())
        .spawn()
        .unwrap());
    let port = read_port(&dir.path().join("ready"));
    let child = read_port(&bin.join("child-port"));
    assert!(open(port) && open(child));
    // No chance to clean up: TerminateProcess on Windows, SIGKILL elsewhere.
    tool.0.kill().unwrap();
    tool.0.wait().unwrap();
    assert!(closes(port), "the server outlived TOOL");
    assert!(closes(child), "the server's child outlived TOOL");
}

#[tokio::test]
async fn a_process_tool_did_not_start_is_left_alone() {
    let t = setup("ok");
    let other = install(t._dir.path(), "other");
    let port = free_port().unwrap();
    let _foreign = Own(std::process::Command::new(other.join(program::PROGRAM_NAME))
        .args(["--host", "127.0.0.1", "--port", &port.to_string()])
        .spawn()
        .unwrap());
    for _ in 0..200 {
        if open(port) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    t.host.stop(&t.db, "owner").await;
    t.ready().await;
    t.host.stop(&t.db, "owner").await;
    assert!(open(port), "a process TOOL did not start was ended");
    assert!(key_for(&reqwest::Url::parse(&format!("http://127.0.0.1:{port}/v1")).unwrap()).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_starts_at_once_give_one_server() {
    let t = setup("ok");
    let (a, b) = tokio::join!(t.start_with(t.request()), t.start_with(t.request()));
    let refused: Vec<_> = [a, b].into_iter().filter_map(Result::err).collect();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].0, StatusCode::CONFLICT);
    t.until(Phase::Ready).await;
    assert_eq!(t.start_with(t.request()).await.unwrap_err().0, StatusCode::CONFLICT);
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn restart_gives_a_new_key_and_runs_the_checks_again() {
    let t = setup("ok");
    let (old_port, old_key) = t.ready().await;
    t.host.restart(t.db.clone(), t.data.clone(), "owner".into()).await.unwrap();
    t.until(Phase::Ready).await;
    let (_, key) = t.host.secret_for_test().unwrap();
    assert_ne!(key, old_key);
    let old = reqwest::Url::parse(&format!("http://127.0.0.1:{old_port}/")).unwrap();
    assert_ne!(key_for(&old).as_deref(), Some(old_key.as_str()));
    std::fs::write(&t.model, b"GGUF-changed").unwrap();
    assert!(t.host.restart(t.db.clone(), t.data.clone(), "owner".into()).await.is_err());
    assert_eq!(t.host.status().await.state, Phase::Failed);
}

#[tokio::test]
async fn settings_outside_their_ranges_and_free_arguments_are_refused() {
    let t = setup("ok");
    let base = t.request();
    for bad in [
        StartRequest { context: Some(255), ..base.clone() },
        StartRequest { context: Some(2_000_000), ..base.clone() },
        StartRequest { gpu_layers: Some(1000), ..base.clone() },
        StartRequest { parallel: Some(0), ..base.clone() },
        StartRequest { parallel: Some(17), ..base.clone() },
    ] {
        assert_eq!(t.start_with(bad).await.unwrap_err().0, StatusCode::BAD_REQUEST);
    }
    for extra in [
        r#""extra_args":["--host","0.0.0.0"]"#,
        r#""host":"0.0.0.0""#,
        r#""kv_type_v":"f32 --tools all""#,
        r#""flash_attention":"on --rpc x""#,
        r#""cache_ram_mib":"1024 --props""#,
    ] {
        let body = format!(r#"{{"program":"p","model_id":"m",{extra}}}"#);
        assert!(serde_json::from_str::<StartRequest>(&body).is_err(), "{body}");
    }
    let all = StartRequest {
        context: Some(8192),
        gpu_layers: Some(0),
        parallel: Some(4),
        kv_type_k: Some(program::KvType::Q8_0),
        kv_type_v: Some(program::KvType::Q8_0),
        ..base
    };
    t.start_with(all).await.unwrap();
    t.until(Phase::Ready).await;
    let argv = t.read("argv");
    let joined = argv.lines().collect::<Vec<_>>().join(" ");
    for part in [
        "--host 127.0.0.1",
        "--ctx-size 8192",
        "--n-gpu-layers 0",
        "--parallel 4",
        "--cache-type-k q8_0",
        "--cache-type-v q8_0",
    ] {
        assert!(joined.contains(part), "{part} missing: {joined}");
    }
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_program_without_a_needed_safety_flag_is_not_started() {
    for (mode, names) in [("noweb", "--no-webui"), ("nokeyenv", "LLAMA_API_KEY")] {
        let t = setup(mode);
        let (code, why) = t.start_with(t.request()).await.unwrap_err();
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(why.contains(names), "{why}");
        assert!(t.read("argv").is_empty(), "{mode} was started");
    }
}

#[tokio::test]
async fn only_a_found_program_by_full_path_is_started() {
    let t = setup("ok");
    let elsewhere = install(t._dir.path(), "elsewhere").join(program::PROGRAM_NAME);
    for program in [
        program::PROGRAM_NAME.to_string(),
        format!("bin-ok/{}", program::PROGRAM_NAME),
        t.bin.join("missing").to_string_lossy().into_owned(),
        elsewhere.to_string_lossy().into_owned(),
    ] {
        let req = StartRequest { program: program.clone(), ..t.request() };
        assert!(t.start_with(req).await.is_err(), "{program}");
    }
    assert!(t.read("argv").is_empty());
    // A program inside TOOL's own data folder is never offered.
    let planted = install(&t.data, "planted");
    let host = host_for(&planted, Duration::from_secs(5));
    assert!(host.options(&t.db, &t.data).unwrap().programs.is_empty());
}

#[tokio::test]
async fn an_unknown_changed_or_quarantined_model_is_refused_right_before_the_start() {
    let t = setup("ok");
    let unknown = StartRequest { model_id: model_id_of("/nowhere.gguf"), ..t.request() };
    assert_eq!(t.start_with(unknown).await.unwrap_err().0, StatusCode::BAD_REQUEST);

    // Changed after TOOL recorded it: the stored status still says it is fine.
    std::fs::write(&t.model, build_test_gguf(Some("{{ other messages }}"), &[])).unwrap();
    let (code, why) = t.start_with(t.request()).await.unwrap_err();
    assert_eq!(code, StatusCode::CONFLICT, "{why}");
    assert!(why.contains("changed"), "{why}");
    assert!(t.read("argv").is_empty());

    let poisoned = t.model.with_file_name("poisoned.gguf");
    std::fs::write(&poisoned, build_test_gguf(Some("{{ ''.__class__.__mro__[1].__subclasses__() }}"), &[])).unwrap();
    model_integrity::observe(&t.db, &poisoned).unwrap();
    let req = StartRequest { model_id: model_id_of(&poisoned.to_string_lossy()), ..t.request() };
    let (code, why) = t.start_with(req).await.unwrap_err();
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(why.contains("quarantined"), "{why}");
    assert!(t.read("argv").is_empty());
    assert!(t.audit().contains("refused"));
}

#[tokio::test]
async fn a_model_that_changes_while_served_refuses_the_next_chat() {
    let t = setup("ok");
    t.ready().await;
    let name = t.host.status().await.run.unwrap().model_name;
    assert!(model_integrity::gate_chat_request(&t.db, "s", &[&name]).is_ok());
    std::fs::write(&t.model, build_test_gguf(Some("{{ a different, longer template }}"), &[])).unwrap();
    assert!(model_integrity::gate_chat_request(&t.db, "s", &[&name]).is_err());
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn the_key_is_only_for_our_port_on_127_0_0_1() {
    let t = setup("ok");
    let (port, key) = t.ready().await;
    let url = |s: String| reqwest::Url::parse(&s).unwrap();
    let ours = url(format!("http://127.0.0.1:{port}/v1/chat/completions"));
    assert!(key_for(&ours).as_ref() == Some(&key), "no key for our own server");
    // The cases are numbered: nothing from `secret_for_test` is printed.
    for (case, other) in [
        format!("http://localhost:{port}/v1"),
        format!("http://[::1]:{port}/v1"),
        format!("http://127.0.0.2:{port}/v1"),
        format!("https://127.0.0.1:{port}/v1"),
        format!("http://user@127.0.0.1:{port}/v1"),
        "http://127.0.0.1/v1".to_string(),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(key_for(&url(other)).is_none(), "a key was given in case {case}");
    }
    // The next port may belong to another test's server, which has its own key.
    let next = url(format!("http://127.0.0.1:{}/v1", port.wrapping_add(1)));
    assert!(key_for(&next) != Some(key), "our key was given for another port");
    t.host.stop(&t.db, "owner").await;
}

/// The test runtime has one thread, so the watcher cannot run while this
/// test sleeps: only `key_for`'s own look at the process can notice.
#[tokio::test]
async fn no_key_is_given_once_the_process_has_exited() {
    let t = setup("ok");
    let (port, _) = t.ready().await;
    let url = reqwest::Url::parse(&format!("http://127.0.0.1:{port}/v1")).unwrap();
    assert!(key_for(&url).is_some());
    std::fs::write(t.bin.join("quit"), "").unwrap();
    assert!(closes(port));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(key_for(&url), None);
}

fn chat(provider: &str, endpoint: String) -> GenerationRequest {
    GenerationRequest {
        provider: provider.into(),
        model_id: "tiny-q4.gguf".into(),
        endpoint: Some(endpoint),
        privacy_class: "local_only".into(),
        explanation_level: "Standard".into(),
        messages: vec![ChatMessage { role: "user".into(), content: "hi".into() }],
        temperature: 0.0,
        max_tokens: 512,
        context_limit: 4096,
    }
}

/// Both local chat paths, each with its own permit. Returns what arrived.
async fn send_both(t: &T, req: &GenerationRequest) -> [String; 2] {
    let run = crate::spend::Run::start("owner", crate::spend::RunLimits { max_usd: 1.0, max_steps: 8 });
    let vault = crate::providers::SecretVault::with_backend(Arc::new(
        crate::providers::keychain::MemoryFallbackKeychain::default(),
    ));
    let seen = || {
        let s = t.read("chat-auth");
        let _ = std::fs::rename(t.bin.join("chat-auth"), t.bin.join("chat-auth.old"));
        s
    };
    let permit = crate::spend::reserve(&t.db, &run, req).unwrap();
    let _ = crate::providers::generate_completion(req, &permit, &vault, true, 0.0).await;
    let plain = seen();
    let permit = crate::spend::reserve(&t.db, &run, req).unwrap();
    let _ = crate::providers::start_local_stream(req, &permit).await;
    [plain, seen()]
}

#[tokio::test]
async fn chats_carry_the_key_only_to_our_llama_server() {
    let t = setup("ok");
    let (port, key) = t.ready().await;
    let endpoint = t.host.status().await.endpoint.unwrap();
    let bearer = format!("Bearer {key}");
    assert_eq!(send_both(&t, &chat("llamacpp", endpoint.clone())).await, [bearer.clone(), bearer]);
    // The model is asked about before the chat, without the key.
    assert_eq!(t.read("other-auth"), "none", "the server was not asked, or got the key");
    let local = chat("llamacpp", format!("http://localhost:{port}/v1"));
    assert_eq!(send_both(&t, &local).await, ["none".to_string(), "none".to_string()]);
    // Labelled as Ollama, this server cannot be checked: no chat is sent.
    assert_eq!(send_both(&t, &chat("ollama", endpoint)).await, [String::new(), String::new()]);
    assert_eq!(t.read("other-auth"), "none", "the key went with another request");
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn the_key_does_not_follow_a_redirect() {
    let t = setup("ok");
    let (_, _) = t.ready().await;
    let elsewhere = crate::providers::limits_tests::Untouched::new();
    let to = format!("{}/v1/chat/completions", elsewhere.url);
    std::fs::write(t.bin.join("redirect-to"), to).unwrap();
    let endpoint = t.host.status().await.endpoint.unwrap();
    let [plain, stream] = send_both(&t, &chat("llamacpp", endpoint)).await;
    assert!(plain.starts_with("Bearer ") && stream.starts_with("Bearer "));
    let arrived = elsewhere.requests().await;
    assert!(arrived.is_empty(), "requests followed the redirect: {arrived:?}");
    t.host.stop(&t.db, "owner").await;
}

fn app_state(data: &Path) -> AppState {
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = data.to_path_buf();
    cfg.db_path = data.join("harness.db");
    cfg.auth_token = ROOT.into();
    AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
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
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
        ecosystem: crate::local_engines::EcosystemState::default(),
    }
}

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

const ROUTES: [(&str, &str); 8] = [
    ("GET", "/engine-host/settings/m"),
    ("PUT", "/engine-host/settings/m"),
    ("DELETE", "/engine-host/settings/m"),
    ("GET", "/engine-host"),
    ("GET", "/engine-host/options"),
    ("POST", "/engine-host/start"),
    ("POST", "/engine-host/restart"),
    ("POST", "/engine-host/stop"),
];

#[tokio::test]
async fn only_the_owner_can_use_the_routes() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = app_state(dir.path());
    let app = crate::api::build_router(state.clone());
    assert_eq!(call(&app, "GET", "/api/engine-host", ROOT, None).await.0, StatusCode::OK);

    let session = json!({ "session_id": "s1", "agent_id": "a1" });
    let (code, agent) = call(&app, "POST", "/api/principals/agents", ROOT, Some(session)).await;
    assert!(code.is_success(), "{agent}");
    let (code, phone) = call(&app, "POST", "/api/principals/devices", ROOT, Some(json!({ "name": "phone", "scopes": ["read_approvals"] }))).await;
    assert!(code.is_success(), "{phone}");

    for (method, path) in ROUTES {
        let (code, _) = call(&app, method, &format!("/api{path}"), "not-a-token", None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED, "{method} {path}");
    }

    let start = json!({ "program": "p", "model_id": "m" });
    for token in [agent["token"].as_str().unwrap(), phone["token"].as_str().unwrap()] {
        let caller = crate::principal::resolve(&state.db, ROOT, token);
        for (method, path) in ROUTES {
            let body = path.ends_with("start").then(|| start.clone());
            let (code, _) = call(&app, method, &format!("/api{path}"), token, body.clone()).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{method} {path}");
            // The handlers refuse on their own too, without the middleware.
            if let Some(caller) = caller.clone() {
                let bare = routes_with(host_for(dir.path(), Duration::from_secs(1)))
                    .layer(Extension(caller))
                    .with_state(state.clone());
                let (code, _) = call(&bare, method, path, token, body).await;
                assert_eq!(code, StatusCode::FORBIDDEN, "handler {method} {path}");
            }
        }
    }
}

fn argv_of(t: &T) -> Vec<String> {
    t.read("argv").lines().map(String::from).collect()
}

#[tokio::test]
async fn every_setting_reaches_the_command_line_exactly_and_nothing_else_does() {
    // This program also lists the flags TOOL must not use.
    let t = setup("allflags");
    let req = StartRequest {
        context: Some(16384),
        parallel: Some(4),
        gpu_layers: Some(20),
        flash_attention: Some(program::FlashAttention::On),
        kv_type_k: Some(program::KvType::F16),
        kv_type_v: Some(program::KvType::Q4_0),
        cache_ram_mib: Some(2048),
        sha256: Some(t.db.list_model_files().unwrap()[0].sha256.clone()),
        ..t.request()
    };
    t.start_with(req).await.unwrap();
    t.until(Phase::Ready).await;
    let (port, _) = t.host.secret_for_test().unwrap();
    let (port, model) = (port.to_string(), t.model.to_string_lossy().into_owned());
    let expected: Vec<&str> = vec![
        "--no-ui",
        "--host", "127.0.0.1",
        "--port", &port,
        "--model", &model,
        "--ctx-size", "16384",
        "--n-gpu-layers", "20",
        "--parallel", "4",
        "--flash-attn", "on",
        "--cache-type-k", "f16",
        "--cache-type-v", "q4_0",
        "--cache-ram", "2048",
        "--alias", "tiny-q4.gguf",
        "--no-agent",
        "--no-ui-mcp-proxy",
        "--no-slots",
        "--offline",
        "--metrics",
    ];
    let argv = argv_of(&t);
    assert_eq!(argv, expected);
    let sha = t.db.list_model_files().unwrap()[0].sha256.clone();
    assert!(!argv.iter().any(|a| a.contains(&sha)), "the hash is for TOOL only: {argv:?}");
    for forbidden in [
        "--tools", "--agent", "--ui-mcp-proxy", "--webui-mcp-proxy", "--mcp-config", "--rpc", "--props", "--slots",
        "--slot-save-path", "--cache-disk", "--media-path", "--chat-template", "--chat-template-file", "--mmproj",
        "--jinja", "--api-key",
    ] {
        assert!(!argv.iter().any(|a| a == forbidden), "{forbidden} in {argv:?}");
    }
    assert_eq!(t.host.status().await.run.unwrap().cache_ram_mib, Some(2048));
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn the_prompt_cache_default_is_passed_only_to_a_program_that_has_the_flag() {
    let t = setup("ok");
    t.ready().await;
    let argv = argv_of(&t);
    let at = argv.iter().position(|a| a == "--cache-ram").expect("the default");
    assert_eq!(argv[at + 1], settings::DEFAULT_CACHE_RAM_MIB.to_string());
    assert!(!argv.iter().any(|a| a == "--flash-attn" || a.starts_with("--cache-type")), "{argv:?}");
    t.host.stop(&t.db, "owner").await;

    let t = setup("nocacheram");
    assert_eq!(t.host.options(&t.db, &t.data).unwrap().programs[0].cache_ram, Some(false));
    let chosen = StartRequest { cache_ram_mib: Some(0), ..t.request() };
    let (code, why) = t.start_with(chosen).await.unwrap_err();
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert!(why.contains("--cache-ram"), "{why}");
    assert!(t.read("argv").is_empty());
    t.ready().await;
    assert!(!argv_of(&t).iter().any(|a| a == "--cache-ram"));
    assert_eq!(t.host.status().await.run.unwrap().cache_ram_mib, None);
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn an_older_flash_attention_switch_takes_no_on_or_off() {
    let t = setup("oldflash");
    for choice in [program::FlashAttention::On, program::FlashAttention::Off] {
        let req = StartRequest { flash_attention: Some(choice), ..t.request() };
        let (code, why) = t.start_with(req).await.unwrap_err();
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(why.contains("--flash-attn"), "{why}");
    }
    // Nothing passed means off there, so a quantized V cache cannot start.
    for choice in [None, Some(program::FlashAttention::Auto)] {
        let req = StartRequest { flash_attention: choice, kv_type_v: Some(program::KvType::Q8_0), ..t.request() };
        let (code, why) = t.start_with(req).await.unwrap_err();
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(why.contains("--flash-attn [on|off|auto]"), "{why}");
    }
    assert!(t.read("argv").is_empty());
    let auto = StartRequest { flash_attention: Some(program::FlashAttention::Auto), ..t.request() };
    t.start_with(auto).await.unwrap();
    t.until(Phase::Ready).await;
    assert!(!argv_of(&t).iter().any(|a| a == "--flash-attn"));
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_quantized_v_cache_without_flash_attention_is_refused() {
    let t = setup("ok");
    for v in [program::KvType::Q8_0, program::KvType::Q4_0] {
        let req = StartRequest {
            flash_attention: Some(program::FlashAttention::Off),
            kv_type_v: Some(v),
            ..t.request()
        };
        let (code, why) = t.start_with(req).await.unwrap_err();
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(why.contains("flash attention"), "{why}");
    }
    assert!(t.read("argv").is_empty());
    let k_only = StartRequest {
        flash_attention: Some(program::FlashAttention::Off),
        kv_type_k: Some(program::KvType::Q8_0),
        ..t.request()
    };
    t.start_with(k_only).await.unwrap();
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn layers_and_load_figures_are_shown_only_when_the_server_reports_them() {
    let t = setup("layers");
    t.ready().await;
    let m = t.host.status().await.metrics;
    assert_eq!((m.layers_on_gpu, m.layers_total), (Some(28), Some(40)));
    assert_eq!((m.waiting_requests, m.prompt_tokens_per_second), (Some(0), Some(250.5)));
    t.host.stop(&t.db, "owner").await;

    let t = setup("jsonl-layers");
    t.ready().await;
    let m = t.host.status().await.metrics;
    assert_eq!((m.layers_on_gpu, m.layers_total), (Some(40), Some(40)));
    t.host.stop(&t.db, "owner").await;

    let t = setup("ok");
    t.ready().await;
    let m = t.host.status().await.metrics;
    assert_eq!((m.layers_on_gpu, m.layers_total), (None, None));
    assert_eq!((m.waiting_requests, m.prompt_tokens_per_second), (None, None));
    t.host.stop(&t.db, "owner").await;
}

/// A header that names a context length and nothing else.
fn gguf_with_context(context: u32) -> Vec<u8> {
    let key = b"llama.context_length";
    let mut out = b"GGUF".to_vec();
    out.extend_from_slice(&3u32.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());
    out.extend_from_slice(&1u64.to_le_bytes());
    out.extend_from_slice(&(key.len() as u64).to_le_bytes());
    out.extend_from_slice(key);
    out.extend_from_slice(&4u32.to_le_bytes());
    out.extend_from_slice(&context.to_le_bytes());
    out
}

#[tokio::test]
async fn settings_are_saved_for_one_file_hash_and_say_where_they_come_from() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = app_state(dir.path());
    let app = crate::api::build_router(state.clone());
    let model = dir.path().join("tiny-q4.gguf");
    std::fs::write(&model, gguf_with_context(32768)).unwrap();
    model_integrity::observe(&state.db, &model).unwrap();
    let id = model_id_of(&model.to_string_lossy());
    let uri = format!("/api/engine-host/settings/{id}");

    let (code, before) = call(&app, "GET", &uri, ROOT, None).await;
    assert_eq!(code, StatusCode::OK, "{before}");
    assert_eq!(before["saved"], Value::Null);
    let sha = before["sha256"].as_str().unwrap().to_string();
    assert_eq!(sha, state.db.list_model_files().unwrap()[0].sha256);
    assert_eq!(before["effective"]["context"], json!({ "value": 32768, "source": "from the model file" }));
    assert_eq!(before["effective"]["cache_ram_mib"], json!({ "value": 1024, "source": "TOOL's default" }));

    let other_file = json!({ "sha256": "0".repeat(64), "settings": { "context": 4096 } });
    let (code, refused) = call(&app, "PUT", &uri, ROOT, Some(other_file)).await;
    assert_eq!(code, StatusCode::CONFLICT, "{refused}");
    assert!(refused["error"].as_str().unwrap().contains("Open the model again"), "{refused}");
    assert_eq!(settings::saved_settings_for(&state.db, &id).unwrap(), None);

    let body = json!({ "sha256": sha, "settings": { "context": 65536, "parallel": 4, "kv_type_v": "q8_0" } });
    let (code, after) = call(&app, "PUT", &uri, ROOT, Some(body)).await;
    assert_eq!(code, StatusCode::OK, "{after}");
    assert_eq!(after["effective"]["context"], json!({ "value": 65536, "source": "you set it" }));
    assert_eq!(after["effective"]["context_per_slot"], json!({ "value": 16384, "source": "you set it" }));
    assert_eq!(before["effective"]["context_per_slot"], json!({ "value": 32768, "source": "from the model file" }));
    assert_eq!(after["effective"]["gpu_layers"], json!({ "value": null, "source": "TOOL's default" }));

    let saved = settings::saved_settings_for(&state.db, &id).unwrap().expect("saved");
    let mut request = StartRequest { context: Some(8192), ..Default::default() };
    saved.apply_to(&mut request);
    assert_eq!((request.context, request.parallel), (Some(8192), Some(4)), "what the request says stays");
    assert_eq!(request.kv_type_v, Some(program::KvType::Q8_0));

    // Another file under the same name, accepted as the new one.
    std::fs::write(&model, gguf_with_context(4096)).unwrap();
    model_integrity::accept_current(&state.db, &model).unwrap();
    assert_eq!(settings::saved_settings_for(&state.db, &id).unwrap(), None);
    let (_, other) = call(&app, "GET", &uri, ROOT, None).await;
    assert_eq!(other["saved"], Value::Null, "{other}");

    // The first file again: its settings are still its own, until removed.
    std::fs::write(&model, gguf_with_context(32768)).unwrap();
    model_integrity::accept_current(&state.db, &model).unwrap();
    assert!(settings::saved_settings_for(&state.db, &id).unwrap().is_some());
    for body in [None, Some(json!({ "sha256": "0".repeat(64) }))] {
        let (code, refused) = call(&app, "DELETE", &uri, ROOT, body).await;
        assert_eq!(code, StatusCode::CONFLICT, "{refused}");
        assert!(settings::saved_settings_for(&state.db, &id).unwrap().is_some(), "removed for another file");
    }
    let (code, gone) = call(&app, "DELETE", &uri, ROOT, Some(json!({ "sha256": sha }))).await;
    assert_eq!(code, StatusCode::OK, "{gone}");
    assert_eq!(gone["saved"], Value::Null);
    assert_eq!(settings::saved_settings_for(&state.db, &id).unwrap(), None);
}

#[tokio::test]
async fn unreadable_or_impossible_settings_are_refused_with_a_fixed_answer() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = app_state(dir.path());
    let app = crate::api::build_router(state.clone());
    let model = record_model(&state.db, &dir.path().join("models"));
    let id = model_id_of(&model.to_string_lossy());
    let uri = format!("/api/engine-host/settings/{id}");
    for body in [
        json!({ "extra_args": ["--rpc"] }),
        json!({ "context": "8192" }),
        json!({ "cache_ram_mib": -1 }),
        json!({ "flash_attention": "yes" }),
    ] {
        let save = json!({ "sha256": "any", "settings": body });
        let (code, answer) = call(&app, "PUT", &uri, ROOT, Some(save)).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
        assert!(answer["error"].as_str().unwrap().starts_with("TOOL could not read these settings"), "{answer}");
        let start = json!({ "program": "p", "model_id": id, "extra_args": body });
        let (code, answer) = call(&app, "POST", "/api/engine-host/start", ROOT, Some(start)).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(answer["error"].as_str().unwrap().starts_with("TOOL could not read this start"), "{answer}");
    }
    for body in [
        json!({ "cache_ram_mib": 32769 }),
        json!({ "parallel": 0 }),
        json!({ "flash_attention": "off", "kv_type_v": "q4_0" }),
    ] {
        let save = json!({ "sha256": "any", "settings": body });
        let (code, answer) = call(&app, "PUT", &uri, ROOT, Some(save)).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{body}: {answer}");
    }
    assert_eq!(settings::saved_settings_for(&state.db, &id).unwrap(), None);
    let unknown = "/api/engine-host/settings/nothing";
    let save = json!({ "sha256": "any", "settings": {} });
    assert_eq!(call(&app, "PUT", unknown, ROOT, Some(save)).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_saved_row_that_breaks_the_rules_is_not_shown_or_handed_on() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = app_state(dir.path());
    let app = crate::api::build_router(state.clone());
    let model = record_model(&state.db, &dir.path().join("models"));
    let id = model_id_of(&model.to_string_lossy());
    let uri = format!("/api/engine-host/settings/{id}");
    let sha = state.db.list_model_files().unwrap()[0].sha256.clone();
    for row in [r#"{"cache_ram_mib":999999}"#, r#"{"flash_attention":"off","kv_type_v":"q4_0"}"#, r#"{"rpc":"x"}"#] {
        let save = json!({ "sha256": sha, "settings": { "parallel": 2 } });
        assert_eq!(call(&app, "PUT", &uri, ROOT, Some(save)).await.0, StatusCode::OK);
        state
            .db
            .with_conn(|c| Ok(c.execute("UPDATE engine_model_settings SET settings = ?1", [row])?))
            .unwrap();
        let (code, answer) = call(&app, "GET", &uri, ROOT, None).await;
        assert_eq!(code, StatusCode::CONFLICT, "{row}: {answer}");
        assert!(answer["error"].as_str().unwrap().contains("cannot be used"), "{answer}");
        assert!(settings::saved_settings_for(&state.db, &id).is_err(), "{row}");
    }
    assert_eq!(call(&app, "DELETE", &uri, ROOT, None).await.0, StatusCode::OK);
    assert_eq!(settings::saved_settings_for(&state.db, &id).unwrap(), None);
}

#[tokio::test]
async fn settings_are_not_saved_for_a_blocked_file() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = app_state(dir.path());
    let app = crate::api::build_router(state.clone());
    let model = record_model(&state.db, &dir.path().join("models"));
    let id = model_id_of(&model.to_string_lossy());
    let uri = format!("/api/engine-host/settings/{id}");
    // Seen as changed, and not accepted.
    std::fs::write(&model, build_test_gguf(Some("{{ messages }} changed"), &[])).unwrap();
    model_integrity::observe(&state.db, &model).unwrap();
    let record = state.db.list_model_files().unwrap().remove(0);
    assert!(model_integrity::is_blocking(&record.status), "{}", record.status);

    // The record's own hash, so that nothing but the block can refuse.
    let save = json!({ "sha256": record.sha256, "settings": { "parallel": 2 } });
    let (code, answer) = call(&app, "PUT", &uri, ROOT, Some(save)).await;
    assert_eq!(code, StatusCode::CONFLICT, "{answer}");
    assert!(answer["error"].as_str().unwrap().contains("integrity"), "{answer}");
    assert_eq!(settings::saved_settings_for(&state.db, &id).unwrap(), None);
}

#[tokio::test]
async fn a_start_or_restart_for_another_file_than_the_one_seen_is_refused() {
    let t = setup("ok");
    let sha = t.db.list_model_files().unwrap()[0].sha256.clone();
    let other = "0".repeat(64);
    let req = StartRequest { sha256: Some(other.clone()), ..t.request() };
    let (code, why) = t.start_with(req).await.unwrap_err();
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(why.contains("Open the model again"), "{why}");
    assert!(t.read("argv").is_empty());

    t.start_with(StartRequest { sha256: Some(sha.clone()), ..t.request() }).await.unwrap();
    t.until(Phase::Ready).await;
    let state = app_state(&t.data);
    let owner = crate::principal::resolve(&state.db, ROOT, ROOT).expect("owner");
    let app = routes_with(t.host.clone()).layer(Extension(owner)).with_state(state);
    let restart = |body: Option<Value>| call(&app, "POST", "/engine-host/restart", ROOT, body);
    let (code, answer) = restart(Some(json!({ "sha256": other }))).await;
    assert_eq!(code, StatusCode::CONFLICT, "{answer}");
    assert!(answer["error"].as_str().unwrap().contains("pick the file again"), "{answer}");
    assert_eq!(t.host.status().await.state, Phase::Ready, "nothing was stopped");
    let (code, answer) = restart(Some(json!({ "sha256": sha }))).await;
    assert_eq!(code, StatusCode::OK, "{answer}");
    t.until(Phase::Ready).await;

    // Another file under the same name, accepted as the new one.
    std::fs::write(&t.model, build_test_gguf(Some("{{ messages }} changed"), &[])).unwrap();
    model_integrity::accept_current(&t.db, &t.model).unwrap();
    let (code, answer) = restart(None).await;
    assert_eq!(code, StatusCode::CONFLICT, "{answer}");
    assert!(answer["error"].as_str().unwrap().contains("pick the file again"), "{answer}");
    assert_eq!(t.host.status().await.state, Phase::Ready, "nothing was stopped");
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_restart_of_a_blocked_file_leaves_the_server_running() {
    let t = setup("ok");
    t.ready().await;
    // Seen as changed, and not accepted.
    std::fs::write(&t.model, build_test_gguf(Some("{{ messages }} changed"), &[])).unwrap();
    model_integrity::observe(&t.db, &t.model).unwrap();
    let state = app_state(&t.data);
    let owner = crate::principal::resolve(&state.db, ROOT, ROOT).expect("owner");
    let app = routes_with(t.host.clone()).layer(Extension(owner)).with_state(state);
    let (code, answer) = call(&app, "POST", "/engine-host/restart", ROOT, None).await;
    assert_eq!(code, StatusCode::CONFLICT, "{answer}");
    assert!(answer["error"].as_str().unwrap().contains("integrity"), "{answer}");
    assert_eq!(t.host.status().await.state, Phase::Ready, "nothing was stopped");
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_restart_announced_as_json_with_an_empty_body_still_restarts() {
    let t = setup("ok");
    let (_, old) = t.ready().await;
    let state = app_state(&t.data);
    let owner = crate::principal::resolve(&state.db, ROOT, ROOT).expect("owner");
    let app = routes_with(t.host.clone()).layer(Extension(owner)).with_state(state);
    let request = Request::builder()
        .method("POST")
        .uri("/engine-host/restart")
        .header("content-type", "application/json")
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.oneshot(request).await.unwrap().status(), StatusCode::OK);
    t.until(Phase::Ready).await;
    assert_ne!(t.host.secret_for_test().unwrap().1, old);
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_restart_body_that_is_not_a_json_object_announced_as_json_is_refused() {
    let t = setup("ok");
    let (_, old) = t.ready().await;
    let sha = t.db.list_model_files().unwrap()[0].sha256.clone();
    let state = app_state(&t.data);
    let owner = crate::principal::resolve(&state.db, ROOT, ROOT).expect("owner");
    let app = routes_with(t.host.clone()).layer(Extension(owner)).with_state(state);
    let ask = |content_type: Option<&str>, body: Body| {
        let mut request = Request::builder().method("POST").uri("/engine-host/restart");
        if let Some(kind) = content_type {
            request = request.header("content-type", kind);
        }
        app.clone().oneshot(request.body(body).unwrap())
    };
    let right = format!(r#"{{"sha256":"{sha}"}}"#);
    let twice = format!(r#"{{"sha256":"{sha}","sha256":"{sha}"}}"#);
    let typed = Some("application/json");
    // Of a length the request does not say in advance.
    let unsized_body = Body::from_stream(futures_util::stream::iter([Ok::<_, std::io::Error>(right.clone())]));
    for (case, content_type, body) in [
        ("no type", None, Body::from(right.clone())),
        ("no type, empty object", None, Body::from("{}")),
        ("no type, a space", None, Body::from(" ")),
        ("no type, length not said", None, unsized_body),
        ("text/plain", Some("text/plain"), Body::from(right.clone())),
        ("unknown field", typed, Body::from(r#"{"sha":"a"}"#)),
        ("repeated field", typed, Body::from(twice)),
        ("malformed", typed, Body::from("{")),
        ("two objects", typed, Body::from("{} {}")),
        ("null", typed, Body::from("null")),
        ("empty list", typed, Body::from("[]")),
        ("list", typed, Body::from(format!(r#"["{sha}"]"#))),
    ] {
        let res = ask(content_type, body).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{case}");
        let bytes = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
        let answer: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(answer["error"], UNREADABLE_START, "{case}");
    }
    assert_eq!(t.host.status().await.state, Phase::Ready);
    assert_eq!(t.host.secret_for_test().unwrap().1, old, "nothing was restarted");

    assert_eq!(ask(typed, Body::from(right)).await.unwrap().status(), StatusCode::OK);
    t.until(Phase::Ready).await;
    assert_eq!(ask(None, Body::empty()).await.unwrap().status(), StatusCode::OK);
    t.until(Phase::Ready).await;
    t.host.stop(&t.db, "owner").await;
}

#[test]
fn a_database_from_before_saved_settings_opens_with_its_records_unchanged() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let path = dir.path().join("harness.db");
    let db = Database::open(&path).unwrap();
    let model = record_model(&db, &dir.path().join("models"));
    db.with_conn(|c| Ok(c.execute_batch("DROP TABLE engine_model_settings")?)).unwrap();
    let before = serde_json::to_string(&db.list_model_files().unwrap()).unwrap();
    drop(db);
    let db = Database::open(&path).unwrap();
    assert_eq!(serde_json::to_string(&db.list_model_files().unwrap()).unwrap(), before);
    let id = model_id_of(&model.to_string_lossy());
    assert_eq!(settings::saved_settings_for(&db, &id).unwrap(), None);
}

#[tokio::test]
async fn a_process_group_seen_empty_is_not_signalled_again_and_blocks_nothing() {
    let t = setup("ok");
    let (port, _) = t.ready().await;
    leave_stuck(&t).await;
    // The process we hold ends by itself.
    std::fs::write(t.bin.join("quit"), "").unwrap();
    assert!(closes(port));
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let mut inner = t.host.shared.inner.lock().unwrap();
        let process = inner.stuck.as_mut().expect("kept");
        if process.all_gone() {
            // As if the system gave the id to something else.
            process.members_left = true;
            assert!(process.all_gone());
            assert!(process.end(Duration::from_secs(1)));
            assert_eq!(process.signals, 0);
            break;
        }
        drop(inner);
        assert!(Instant::now() < until);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::remove_file(t.bin.join("quit")).unwrap();
    t.ready().await;
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn status_lets_go_of_a_kept_process_that_has_ended() {
    let t = setup("ok");
    let (port, _) = t.ready().await;
    leave_stuck(&t).await;
    assert!(t.host.status().await.can_stop);
    std::fs::write(t.bin.join("quit"), "").unwrap();
    assert!(closes(port));
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let s = t.host.status().await;
        if !s.can_stop {
            assert!(s.state == Phase::Stopped && s.reason.is_none(), "{s:?}");
            break;
        }
        assert!(Instant::now() < until, "{s:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(t.host.shared.inner.lock().unwrap().stuck.is_none());
    std::fs::remove_file(t.bin.join("quit")).unwrap();
}

#[cfg(unix)]
#[test]
fn a_server_that_ends_by_itself_leaves_nothing_of_its_group() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    // The "server" starts a helper of its own and ends.
    let script = "/bin/sleep 600 </dev/null >/dev/null 2>&1 &".to_string();
    let shell = if cfg!(target_os = "android") { "/system/bin/sh" } else { "/bin/sh" };
    let mut process =
        Process::spawn(Path::new(shell), &["-c".into(), script], Vec::new(), dir.path(), &Tail::default()).unwrap();
    let group = process.group();
    assert!(group > 1);
    let until = Instant::now() + Duration::from_secs(60);
    while !process.all_gone() {
        assert!(Instant::now() < until, "something of the group is left");
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: signal 0 sends nothing.
    let left = unsafe { libc::killpg(group, 0) };
    assert_eq!((left, std::io::Error::last_os_error().raw_os_error()), (-1, Some(libc::ESRCH)));
    assert_eq!((process.signals, process.exit_code()), (0, Some(0)));
}

#[cfg(unix)]
#[test]
fn ending_after_the_watcher_was_waited_for_signals_nothing() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let script = "/bin/sleep 600 </dev/null >/dev/null 2>&1 &".to_string();
    let shell = if cfg!(target_os = "android") { "/system/bin/sh" } else { "/bin/sh" };
    let mut process =
        Process::spawn(Path::new(shell), &["-c".into(), script], Vec::new(), dir.path(), &Tail::default()).unwrap();
    let group = process.group();
    assert!(group > 1);
    let until = Instant::now() + Duration::from_secs(60);
    // Waits for the watcher and leaves its pipe open.
    while process.exit_code().is_none() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: signal 0 sends nothing.
    assert_eq!(unsafe { libc::killpg(group, 0) }, 0, "something was left behind");
    assert!(process.end(Duration::from_secs(60)));
    // SAFETY: signal 0 sends nothing.
    let left = unsafe { libc::killpg(group, 0) };
    assert_eq!((left, std::io::Error::last_os_error().raw_os_error()), (-1, Some(libc::ESRCH)));
    assert_eq!(process.signals, 0);
}

#[path = "vision_tests.rs"]
mod vision_tests;

// --- Stop and start for a comparison (#118) ---

impl T {
    fn count(&self) -> u64 {
        start_count(Some(&self.host))
    }

    /// `swap` on a task of its own, with other choices than the start had.
    fn swapping(&self, count: u64) -> tokio::task::JoinHandle<Swapped> {
        let mut req = self.request();
        req.parallel = Some(2);
        self.swapping_with(Arc::new(AtomicU64::new(count)), req)
    }

    fn swapping_with(&self, counter: Arc<AtomicU64>, req: StartRequest) -> tokio::task::JoinHandle<Swapped> {
        let (host, db, data) = (self.host.clone(), self.db.clone(), self.data.clone());
        tokio::spawn(async move { swap(Some(&host), db, data, "owner".into(), &counter, req).await })
    }

    /// Holds the next `swap` between its stop and its start.
    fn hold_between(&self) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        let (reached_tx, reached) = tokio::sync::oneshot::channel();
        let (go, go_rx) = tokio::sync::oneshot::channel();
        *self.host.shared.between.lock().unwrap() = Some((reached_tx, go_rx));
        (reached, go)
    }
}

fn done(swapped: Swapped) {
    match swapped {
        Swapped::Done => {}
        Swapped::Refused(why) => panic!("refused: {why}"),
        Swapped::Changed => panic!("someone else acted"),
    }
}

#[tokio::test]
async fn a_swap_with_an_old_count_touches_nothing_after_the_owner_started_again() {
    let t = setup("ok");
    t.ready().await;
    let old = t.count();
    t.host.stop(&t.db, "owner").await;
    t.ready().await;
    assert!(matches!(t.swapping(old).await.unwrap(), Swapped::Changed));
    assert_eq!(t.host.status().await.state, Phase::Ready);
    assert_eq!(t.spawned().len(), 2);
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_swap_with_values_out_of_range_stops_nothing() {
    let t = setup("ok");
    t.ready().await;
    let count = t.count();
    let mut req = t.request();
    req.parallel = Some(99);
    let swapped = t.swapping_with(Arc::new(AtomicU64::new(count)), req).await.unwrap();
    assert!(matches!(swapped, Swapped::Refused(_)));
    assert_eq!(t.count(), count, "the server was stopped or started");
    assert_eq!(t.host.status().await.state, Phase::Ready);
    assert_eq!(t.spawned().len(), 1);
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_swap_stops_and_starts_with_the_new_choices_and_says_so_in_the_audit() {
    let t = setup("ok");
    t.ready().await;
    let counter = Arc::new(AtomicU64::new(t.count()));
    let mut req = t.request();
    req.parallel = Some(2);
    done(t.swapping_with(counter.clone(), req).await.unwrap());
    assert_eq!(counter.load(Ordering::SeqCst), t.count());
    let status = t.until(Phase::Ready).await;
    assert_eq!(status.run.unwrap().settings.parallel, Some(2));
    let audit = t.audit();
    assert!(audit.contains("stop_for_comparison") && audit.contains("start_for_comparison"), "{audit}");
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_stop_between_the_stop_and_the_start_of_a_swap_stands() {
    let t = setup("ok");
    t.ready().await;
    let (reached, go) = t.hold_between();
    let task = t.swapping(t.count());
    reached.await.unwrap();
    t.host.stop(&t.db, "owner").await;
    go.send(()).unwrap();
    assert!(matches!(task.await.unwrap(), Swapped::Changed));
    assert_eq!(t.host.status().await.state, Phase::Stopped);
    assert_eq!(t.spawned().len(), 1, "a server was started after the stop");
}

#[tokio::test]
async fn a_start_between_the_stop_and_the_start_of_a_swap_stands() {
    let t = setup("ok");
    t.ready().await;
    let (reached, go) = t.hold_between();
    let task = t.swapping(t.count());
    reached.await.unwrap();
    let mut own = t.request();
    own.parallel = Some(3);
    t.start_with(own).await.unwrap();
    go.send(()).unwrap();
    assert!(matches!(task.await.unwrap(), Swapped::Changed));
    let status = t.until(Phase::Ready).await;
    assert_eq!(status.run.unwrap().settings.parallel, Some(3));
    assert_eq!(t.spawned().len(), 2);
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_stop_while_the_new_server_is_not_ready_stands() {
    let t = setup("ok");
    t.ready().await;
    // The next process never says it is ready.
    std::fs::write(t.bin.join("mode"), "hang").unwrap();
    done(t.swapping(t.count()).await.unwrap());
    let next = t.count();
    assert_eq!(t.host.status().await.state, Phase::Starting);
    t.host.stop(&t.db, "owner").await;
    assert!(matches!(t.swapping(next).await.unwrap(), Swapped::Changed));
    assert_eq!(t.host.status().await.state, Phase::Stopped);
    assert_eq!(t.spawned().len(), 2);
}

#[tokio::test]
async fn a_stop_while_a_second_swap_goes_back_stands() {
    let t = setup("ok");
    t.ready().await;
    done(t.swapping(t.count()).await.unwrap());
    let next = t.count();
    t.until(Phase::Ready).await;
    let (reached, go) = t.hold_between();
    let task = t.swapping(next);
    reached.await.unwrap();
    t.host.stop(&t.db, "owner").await;
    go.send(()).unwrap();
    assert!(matches!(task.await.unwrap(), Swapped::Changed));
    assert_eq!(t.host.status().await.state, Phase::Stopped);
    assert_eq!(t.spawned().len(), 2);
}

#[tokio::test]
async fn the_end_of_tool_counts_like_a_stop_also_with_nothing_running() {
    let t = setup("ok");
    let before = t.count();
    // What `shutdown` does.
    t.host.halt().await;
    assert_ne!(t.count(), before);
    assert!(matches!(t.swapping(before).await.unwrap(), Swapped::Changed));
    t.host.stop(&t.db, "owner").await;
    assert_ne!(t.count(), before + 1);
    assert!(t.spawned().is_empty());
}
