//! A stand-in takes Whisper's place: no program is started.

use super::*;
use crate::principal::{Cap, DeviceScope, OwnerPrincipal, Principal};
use axum::{body::Body, http::Request};
use std::time::SystemTime;
use tempfile::{tempdir, TempDir};
use tower::ServiceExt;

type Run = Box<dyn Fn(&Path, &Path) -> anyhow::Result<BoundedOutput> + Send + Sync>;

struct Fake {
    enabled: bool,
    installed: bool,
    run: Run,
    /// Model, recording and the bytes it held, for every start.
    started: Mutex<Vec<(PathBuf, PathBuf, Vec<u8>)>>,
}

impl Speech for Fake {
    fn settings(&self) -> VoiceSettings {
        VoiceSettings { enabled: self.enabled, ..VoiceSettings::default() }
    }
    fn installed(&self) -> bool {
        self.installed
    }
    fn run(&self, model: &Path, wav: &Path) -> anyhow::Result<BoundedOutput> {
        self.started.lock().unwrap().push((model.into(), wav.into(), std::fs::read(wav)?));
        (self.run)(model, wav)
    }
}

fn said(success: bool, stdout: &str) -> BoundedOutput {
    BoundedOutput {
        success,
        code: Some(i32::from(!success)),
        stdout: stdout.into(),
        stderr: b"inside the file".to_vec(),
        stdout_read: true,
    }
}

fn fake_with(run: Run) -> Fake {
    Fake { enabled: true, installed: true, run, started: Mutex::new(Vec::new()) }
}

fn fake() -> Fake {
    fake_with(Box::new(|_, _| Ok(said(true, "  Hello there.\n"))))
}

const TINY: Option<&str> = Some("ggml-tiny.bin");

/// A data folder with one model in place.
fn data() -> TempDir {
    let dir = tempdir().unwrap();
    let models = dir.path().join("workspace").join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("ggml-tiny.bin"), "model").unwrap();
    dir
}

fn wav(samples: usize) -> Vec<u8> {
    let data = samples * 2;
    let mut b = b"RIFF".to_vec();
    b.extend(((36 + data) as u32).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(16_000u32.to_le_bytes());
    b.extend(32_000u32.to_le_bytes());
    b.extend(2u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend((data as u32).to_le_bytes());
    b.resize(44 + data, 1);
    b
}

fn left(data_dir: &Path) -> usize {
    std::fs::read_dir(data_dir.join(FOLDER)).map(|d| d.count()).unwrap_or(0)
}

/// A name this module could have given.
fn ours(pair: &str) -> String {
    format!("rec-{}.wav", pair.repeat(16))
}

fn make_old(path: &Path) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - LEFT_AFTER - Duration::from_secs(1)).unwrap();
}

/// A link to a folder, without the right Windows wants for other links.
fn link_folder(link: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let out = std::process::Command::new("cmd")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(out.status.success(), "mklink: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn only_the_pages_own_wav_is_taken() {
    assert!(check_wav(&wav(1)).is_ok());
    assert!(check_wav(&wav(16_000 * 60)).is_ok());
    assert_eq!(check_wav(&wav(16_000 * 60 + 1)), Err(TOO_LONG));
    assert_eq!(check_wav(&wav(0)), Err(NOT_A_RECORDING));
    assert_eq!(check_wav(b"RIFF"), Err(NOT_A_RECORDING));
    // One changed byte in each field of the header.
    for at in [0, 4, 8, 12, 16, 20, 22, 24, 28, 32, 34, 36, 40] {
        let mut b = wav(100);
        b[at] ^= 2;
        assert_eq!(check_wav(&b), Err(NOT_A_RECORDING), "byte {at}");
    }
    let mut longer = wav(100);
    longer.extend([0, 0]);
    assert_eq!(check_wav(&longer), Err(NOT_A_RECORDING));
    let mut odd = wav(100);
    odd.push(0);
    assert_eq!(check_wav(&odd), Err(NOT_A_RECORDING));
}

#[test]
fn whisper_reads_the_recording_and_it_is_removed() {
    let dir = data();
    let speech = fake();
    assert_eq!(write_down(&speech, dir.path(), TINY, &wav(100)).unwrap(), "Hello there.");
    let started = speech.started.lock().unwrap();
    let (model, file, held) = &started[0];
    assert!(model.ends_with("ggml-tiny.bin"), "{model:?}");
    assert_eq!(held, &wav(100));
    assert_eq!(file.parent().unwrap(), dir.path().join(FOLDER));
    let name = file.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("rec-") && name.ends_with(".wav") && name.len() == 40, "{name}");
    assert_eq!(left(dir.path()), 0);
}

#[test]
fn the_recording_is_removed_when_whisper_gives_no_text() {
    let dir = data();
    let cases: [(Run, &str); 5] = [
        (Box::new(|_, _| Ok(said(false, "half"))), "Whisper could not write this down (exit code 1)."),
        (
            Box::new(|_, _| Err(anyhow::anyhow!("timed out after 120000 ms and was stopped"))),
            "Whisper took too long and was stopped.",
        ),
        (Box::new(|_, _| Err(anyhow::anyhow!("failed to launch: INTERNAL-TEXT"))), "Whisper could not be run."),
        (Box::new(|_, _| Ok(said(true, " \n"))), "No speech was recognised."),
        (
            Box::new(|_, _| Ok(BoundedOutput { stdout_read: false, ..said(true, "") })),
            "Whisper's answer could not be read.",
        ),
    ];
    for (run, expected) in cases {
        let (status, problem) = write_down(&fake_with(run), dir.path(), TINY, &wav(100)).unwrap_err();
        assert_eq!((status, problem.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, expected));
        assert_eq!(left(dir.path()), 0);
    }
}

#[test]
fn a_panic_leaves_no_file_and_no_turn_taken() {
    let dir = data();
    let speech = fake_with(Box::new(|_, _| panic!("stand-in")));
    let run = std::panic::AssertUnwindSafe(|| write_down(&speech, dir.path(), TINY, &wav(10)));
    assert!(std::panic::catch_unwind(run).is_err());
    assert_eq!(left(dir.path()), 0);
    assert!(write_down(&fake(), dir.path(), TINY, &wav(10)).is_ok());
}

#[test]
fn nothing_is_kept_or_started_before_everything_is_in_order() {
    let dir = data();
    let off = Fake { enabled: false, ..fake() };
    let missing = Fake { installed: false, ..fake() };
    for (speech, words) in [(&off, "Voice is turned off"), (&missing, "Whisper is not set up")] {
        let (status, problem) = write_down(speech, dir.path(), TINY, &wav(100)).unwrap_err();
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(problem.starts_with(words), "{problem}");
        assert!(speech.started.lock().unwrap().is_empty());
    }
    let speech = fake();
    assert_eq!(write_down(&speech, dir.path(), TINY, b"not a wav").unwrap_err().0, StatusCode::BAD_REQUEST);
    std::fs::remove_file(dir.path().join("workspace/models/ggml-tiny.bin")).unwrap();
    let (_, problem) = write_down(&speech, dir.path(), TINY, &wav(100)).unwrap_err();
    assert!(problem.starts_with("Whisper has no model yet") && problem.contains("models"), "{problem}");
    assert!(speech.started.lock().unwrap().is_empty());
    assert!(!dir.path().join(FOLDER).exists());
}

#[test]
fn the_model_is_one_of_the_names_just_found_and_is_named_in_the_request() {
    let dir = data();
    let models = dir.path().join("workspace/models");
    std::fs::write(models.join("ggml-base.en.bin"), "x").unwrap();
    let speech = fake();
    for wanted in [
        None,
        Some(""),
        Some("ggml-large.bin"),
        Some("models/ggml-tiny.bin"),
        Some("../models/ggml-tiny.bin"),
        Some("GGML-TINY.BIN"),
    ] {
        let (status, problem) = write_down(&speech, dir.path(), wanted, &wav(10)).unwrap_err();
        assert_eq!((status, problem.as_str()), (StatusCode::CONFLICT, MODEL_CHANGED), "{wanted:?}");
    }
    assert!(speech.started.lock().unwrap().is_empty());
    assert!(!dir.path().join(FOLDER).exists());
    write_down(&speech, dir.path(), TINY, &wav(10)).unwrap();
    assert!(speech.started.lock().unwrap()[0].0.ends_with("ggml-tiny.bin"));
}

#[test]
fn only_model_files_in_the_models_folder_are_listed() {
    let dir = tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    assert!(find_models(&workspace).is_empty());
    let models = workspace.join("models");
    std::fs::create_dir_all(models.join("ggml-a-folder.bin")).unwrap();
    for name in ["notes.txt", "llama.bin", "ggml-has space.bin", "ggml-tiny.gguf"] {
        std::fs::write(models.join(name), "x").unwrap();
    }
    assert!(find_models(&workspace).is_empty());
    std::fs::write(models.join("ggml-tiny.bin"), "x").unwrap();
    std::fs::write(models.join("ggml-base.en.bin"), "x").unwrap();
    let names: Vec<String> = find_models(&workspace).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["ggml-base.en.bin", "ggml-tiny.bin"]);
}

#[test]
fn a_model_reached_through_a_link_out_of_the_workspace_is_not_listed() {
    let outside = data();
    let dir = tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    // Joined one name at a time: `mklink` reads a `/` as a switch.
    link_folder(&workspace.join("models"), &outside.path().join("workspace").join("models"));
    assert!(find_models(&workspace).is_empty());
}

#[cfg(unix)]
#[test]
fn a_model_file_linking_out_of_the_workspace_is_not_listed() {
    let outside = data();
    let dir = tempdir().unwrap();
    let models = dir.path().join("workspace/models");
    std::fs::create_dir_all(&models).unwrap();
    std::os::unix::fs::symlink(outside.path().join("workspace/models/ggml-tiny.bin"), models.join("ggml-tiny.bin"))
        .unwrap();
    assert!(find_models(&dir.path().join("workspace")).is_empty());
}

#[cfg(unix)]
#[test]
fn only_the_user_running_the_gateway_can_read_a_recording() {
    use std::os::unix::fs::PermissionsExt;
    let dir = data();
    let speech = fake_with(Box::new(|_, wav| {
        assert_eq!(std::fs::metadata(wav)?.permissions().mode() & 0o777, 0o600);
        Ok(said(true, "ok"))
    }));
    assert_eq!(write_down(&speech, dir.path(), TINY, &wav(10)).unwrap(), "ok");
}

#[test]
fn one_recording_at_a_time_in_one_gateway() {
    let dir = data();
    let other = data();
    let (inner, elsewhere) = (dir.path().to_path_buf(), other.path().to_path_buf());
    let speech = fake_with(Box::new(move |_, _| {
        let (status, problem) = write_down(&fake(), &inner, TINY, &wav(10)).unwrap_err();
        assert_eq!((status, problem.as_str()), (StatusCode::CONFLICT, BUSY));
        assert!(write_down(&fake(), &elsewhere, TINY, &wav(10)).is_ok());
        Ok(said(true, "done"))
    }));
    assert_eq!(write_down(&speech, dir.path(), TINY, &wav(10)).unwrap(), "done");
    assert!(write_down(&fake(), dir.path(), TINY, &wav(10)).is_ok());
}

#[test]
fn old_files_named_by_this_module_are_removed_at_a_start_and_before_a_recording() {
    let dir = data();
    sweep(dir.path());
    let folder = dir.path().join(FOLDER);
    let folder_named_like_ours = ours("1b");
    std::fs::create_dir_all(folder.join(&folder_named_like_ours)).unwrap();
    let others = ["rec-123.wav".to_string(), "notes.wav".into(), ours("7E"), format!("{}.bak", ours("0a"))];
    for name in &others {
        std::fs::write(folder.join(name), "x").unwrap();
        make_old(&folder.join(name));
    }
    // Recent: it may be another gateway's, being read right now.
    let recent = folder.join(ours("3d"));
    std::fs::write(&recent, "x").unwrap();
    let start = || sweep(dir.path());
    let recording = || drop(write_down(&fake(), dir.path(), TINY, &wav(10)).unwrap());
    for clean in [&start as &dyn Fn(), &recording] {
        let old = folder.join(ours("0a"));
        std::fs::write(&old, "x").unwrap();
        make_old(&old);
        clean();
        assert!(!old.exists());
        assert!(recent.exists());
        assert!(folder.join(&folder_named_like_ours).is_dir());
        for name in &others {
            assert!(folder.join(name).exists(), "{name}");
        }
    }
}

#[test]
fn a_link_in_place_of_the_folder_or_a_recording_is_left_alone() {
    let outside = tempdir().unwrap();
    let theirs = outside.path().join(ours("4e"));
    std::fs::write(&theirs, "keep").unwrap();
    make_old(&theirs);

    let dir = data();
    link_folder(&dir.path().join(FOLDER), outside.path());
    sweep(dir.path());
    let speech = fake();
    let (_, problem) = write_down(&speech, dir.path(), TINY, &wav(10)).unwrap_err();
    assert!(problem.starts_with("The recording could not be kept"), "{problem}");
    assert!(speech.started.lock().unwrap().is_empty());
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);

    let dir = data();
    let folder = dir.path().join(FOLDER);
    std::fs::create_dir_all(&folder).unwrap();
    link_folder(&folder.join(ours("5f")), outside.path());
    remove_older(&folder, Duration::ZERO);
    assert!(std::fs::symlink_metadata(folder.join(ours("5f"))).is_ok());
    assert!(theirs.exists());
}

#[cfg(windows)]
#[test]
fn a_removal_that_fails_at_first_is_tried_again() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempdir().unwrap();
    let file = dir.path().join(ours("6a"));
    std::fs::write(&file, "x").unwrap();
    // Shared for reading only, so it cannot be removed while open.
    let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&file).unwrap();
    let later = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        drop(held);
    });
    remove(&file);
    later.join().unwrap();
    assert!(!file.exists());
}

const ROOT: &str = "voice-root-token";

fn app_state(dir: &Path) -> AppState {
    let mut config = crate::config::GatewayConfig::default();
    config.data_dir = dir.to_path_buf();
    config.db_path = dir.join("test.db");
    config.auth_token = ROOT.into();
    AppState {
        db: crate::db::Database::open(&config.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&config.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&config.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&config.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&config.db_path, ROOT).unwrap(),
        config,
        vault: crate::providers::SecretVault::default(),
        warm_pool: crate::runtime::WarmPool::new(1),
        discovery: Arc::new(std::sync::RwLock::new(None)),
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

/// The two routes with a stand-in, called by the owner.
fn owner_app(speech: Arc<Fake>, dir: &Path) -> Router {
    routes_with(speech)
        .layer(Extension(Principal::Owner(OwnerPrincipal { session_id: None })))
        .with_state(app_state(dir))
}

async fn send(app: Router, method: &str, uri: &str, token: Option<&str>, body: Vec<u8>) -> (StatusCode, serde_json::Value) {
    let mut request = Request::builder().method(method).uri(uri).header("content-type", "audio/wav");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = app.oneshot(request.body(Body::from(body)).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

const SEND: &str = "/voice/recording?model=ggml-tiny.bin";

#[tokio::test]
async fn the_owner_sends_a_recording_of_up_to_sixty_seconds_and_gets_the_text() {
    let dir = data();
    let speech = Arc::new(fake());
    let app = owner_app(speech.clone(), dir.path());

    let (status, ready) = send(app.clone(), "GET", "/voice/recording", None, Vec::new()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ready["ready"], true);
    assert_eq!(ready["models"], serde_json::json!(["ggml-tiny.bin"]));
    assert_eq!(ready["max_seconds"], 60);
    assert!(speech.started.lock().unwrap().is_empty());

    let (status, out) = send(app.clone(), "POST", SEND, None, wav(16_000 * 60)).await;
    assert_eq!((status, out["text"].as_str()), (StatusCode::OK, Some("Hello there.")), "{out}");

    let (status, out) = send(app.clone(), "POST", "/voice/recording", None, wav(10)).await;
    assert_eq!((status, out["error"].as_str()), (StatusCode::CONFLICT, Some(MODEL_CHANGED)), "{out}");

    let (status, out) = send(app.clone(), "POST", SEND, None, wav(16_000 * 60 + 1)).await;
    assert_eq!((status, out["error"].as_str()), (StatusCode::PAYLOAD_TOO_LARGE, Some(TOO_LONG)), "{out}");
    assert_eq!(speech.started.lock().unwrap().len(), 1);
    assert_eq!(left(dir.path()), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_given_up_still_removes_the_recording_and_frees_the_turn() {
    let dir = data();
    let (entered, has_entered) = std::sync::mpsc::channel();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let speech = fake_with(Box::new(move |_, _| {
        entered.send(()).unwrap();
        wait.lock().unwrap().recv_timeout(Duration::from_secs(10))?;
        Ok(said(true, "late"))
    }));
    let request = tokio::spawn(send(owner_app(Arc::new(speech), dir.path()), "POST", SEND, None, wav(10)));
    has_entered.recv_timeout(Duration::from_secs(10)).unwrap();
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert_eq!(left(dir.path()), 1);
    go.send(()).unwrap();
    let taken = || busy().lock().unwrap().contains(dir.path());
    for _ in 0..500 {
        if left(dir.path()) == 0 && !taken() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(left(dir.path()), 0);
    assert!(!taken());
}

#[tokio::test]
async fn only_the_owner() {
    let dir = data();
    let state = app_state(dir.path());
    let session = state.db.create_session("v", "local_only", "qwen3", "ollama", "Auto", "Simple", "native").unwrap();
    let (_, agent) = crate::principal::issue_agent(
        &state.db,
        &crate::principal::IssueAgent {
            agent_id: "voice-agent".into(),
            session_id: session.id,
            caps: vec![Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let (_, phone) = crate::principal::issue_device(
        &state.db,
        &crate::principal::IssueDevice {
            name: "Phone".into(),
            scopes: vec![DeviceScope::ReadApprovals],
            ttl_days: None,
        },
    )
    .unwrap();

    let app = crate::api::build_router(state);
    // The routes are there for the owner. Refused for its bytes, before the
    // Whisper program on this computer is looked for.
    let (status, out) = send(app.clone(), "POST", "/api/voice/recording", Some(ROOT), vec![0; 10]).await;
    assert_eq!((status, out["error"].as_str()), (StatusCode::BAD_REQUEST, Some(NOT_A_RECORDING)), "{out}");
    for method in ["GET", "POST"] {
        for (token, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(agent.as_str()), StatusCode::FORBIDDEN),
            (Some(phone.as_str()), StatusCode::FORBIDDEN),
        ] {
            let (status, _) = send(app.clone(), method, "/api/voice/recording", token, wav(10)).await;
            assert_eq!(status, expected, "{method}");
        }
    }

    // The routes refuse by themselves too, whatever stands before them.
    let phone = Principal::Device(crate::principal::DevicePrincipal {
        id: "phone".into(),
        name: "Phone".into(),
        scopes: vec![DeviceScope::ReadApprovals],
        expires_at: i64::MAX,
    });
    let speech = Arc::new(fake());
    let alone = routes_with(speech.clone()).layer(Extension(phone)).with_state(app_state(dir.path()));
    for method in ["GET", "POST"] {
        let (status, _) = send(alone.clone(), method, SEND, None, wav(10)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method}");
    }
    assert!(speech.started.lock().unwrap().is_empty());
    assert_eq!(left(dir.path()), 0);
}

struct GateFake {
    settings: VoiceSettings,
    providers: Vec<super::super::VoiceProviderInfo>,
}

impl Speech for GateFake {
    fn settings(&self) -> VoiceSettings {
        self.settings.clone()
    }
    fn installed(&self) -> bool {
        true
    }
    fn run(&self, _model: &Path, _wav: &Path) -> anyhow::Result<BoundedOutput> {
        Ok(said(true, "unused"))
    }
    fn providers(&self) -> Vec<super::super::VoiceProviderInfo> {
        self.providers.clone()
    }
}

fn provider(
    id: &str,
    role: super::super::VoiceRole,
    license: &str,
    installed: bool,
    offline_capable: bool,
) -> super::super::VoiceProviderInfo {
    super::super::VoiceProviderInfo {
        id: id.into(),
        display_name: id.into(),
        role,
        license: license.into(),
        binary_name: id.into(),
        offline_capable,
        installed,
        notes: String::new(),
    }
}

#[test]
fn voice_gate_serializes_all_license_statuses_and_blockers() {
    use super::super::policy::{LicenseStatus, VoiceGateBlocker};
    use super::super::VoiceRole;

    assert_eq!(license_status_str(LicenseStatus::Allowed), "allowed");
    assert_eq!(license_status_str(LicenseStatus::Restricted), "restricted");
    assert_eq!(license_status_str(LicenseStatus::Unknown), "unknown");

    assert_eq!(blocker_str(VoiceGateBlocker::VoiceDisabled), "voice_disabled");
    assert_eq!(blocker_str(VoiceGateBlocker::NotInstalled), "not_installed");
    assert_eq!(blocker_str(VoiceGateBlocker::WrongSelection), "wrong_selection");
    assert_eq!(blocker_str(VoiceGateBlocker::OfflineRequired), "offline_required");
    assert_eq!(blocker_str(VoiceGateBlocker::LicenseUnknown), "license_unknown");
    assert_eq!(blocker_str(VoiceGateBlocker::LicenseRestricted), "license_restricted");
    assert_eq!(blocker_str(VoiceGateBlocker::ProprietaryBlocked), "proprietary_blocked");

    let settings = VoiceSettings {
        enabled: false,
        stt_provider_id: "whisper_cpp".into(),
        tts_provider_id: "piper".into(),
        offline_only: false,
    };
    let providers = vec![
        provider("cloud_stt", VoiceRole::Stt, "Proprietary", false, false),
        provider("nc_tts", VoiceRole::Tts, "CC-BY-NC-4.0", true, true),
        provider("mystery_stt", VoiceRole::Stt, "Custom-Unlisted", true, true),
        provider("whisper_cpp", VoiceRole::Stt, "MIT", true, true),
    ];

    let report = evaluate_voice_gate_report(&providers, &settings, true);
    assert_eq!(report["enabled"], false);
    assert_eq!(report["offline_only"], false);
    assert_eq!(report["local_only_lock"], true);
    let verdicts = report["verdicts"].as_array().unwrap();
    assert_eq!(verdicts.len(), 4);

    assert_eq!(verdicts[0]["id"], "cloud_stt");
    assert_eq!(verdicts[0]["allowed"], false);
    assert_eq!(verdicts[0]["license_status"], "restricted");
    assert_eq!(
        verdicts[0]["blockers"],
        serde_json::json!([
            "voice_disabled",
            "not_installed",
            "wrong_selection",
            "offline_required",
            "proprietary_blocked"
        ])
    );

    assert_eq!(verdicts[1]["id"], "nc_tts");
    assert_eq!(verdicts[1]["license_status"], "restricted");
    assert_eq!(
        verdicts[1]["blockers"],
        serde_json::json!(["voice_disabled", "wrong_selection", "license_restricted"])
    );

    assert_eq!(verdicts[2]["id"], "mystery_stt");
    assert_eq!(verdicts[2]["license_status"], "unknown");
    assert_eq!(
        verdicts[2]["blockers"],
        serde_json::json!(["voice_disabled", "wrong_selection", "license_unknown"])
    );

    let enabled_settings = VoiceSettings {
        enabled: true,
        stt_provider_id: "whisper_cpp".into(),
        tts_provider_id: "piper".into(),
        offline_only: false,
    };
    let ok_report = evaluate_voice_gate_report(
        &[provider("whisper_cpp", VoiceRole::Stt, "MIT", true, true)],
        &enabled_settings,
        false,
    );
    assert_eq!(ok_report["verdicts"][0]["allowed"], true);
    assert_eq!(ok_report["verdicts"][0]["license_status"], "allowed");
    assert_eq!(ok_report["verdicts"][0]["blockers"], serde_json::json!([]));
}

#[test]
fn voice_gate_says_which_engines_have_unchecked_flags() {
    use super::super::{SupertonicTts, VoiceRole, VoiceTtsProvider};

    // PhononTts and SupertonicTts probe a program, so only the notes are taken
    // from one and the rest is a stand-in.
    let mut unchecked = provider("supertonic_tts", VoiceRole::Tts, "MIT", true, true);
    unchecked.notes = format!("CPU/ONNX offline TTS. {}", super::super::FLAGS_UNCHECKED);
    let checked = provider("whisper_cpp", VoiceRole::Stt, "MIT", true, true);
    let report =
        evaluate_voice_gate_report(&[unchecked, checked], &VoiceSettings::default(), false);
    assert_eq!(report["verdicts"][0]["flags_unchecked"], true);
    assert_eq!(report["verdicts"][1]["flags_unchecked"], false);
}

#[tokio::test]
async fn voice_gate_route_returns_schema_and_respects_owner_only() {
    use super::super::VoiceRole;

    let dir = data();
    let gate_fake = Arc::new(GateFake {
        settings: VoiceSettings {
            enabled: true,
            stt_provider_id: "whisper_cpp".into(),
            tts_provider_id: "windows_sapi_offline".into(),
            offline_only: true,
        },
        providers: vec![
            provider("whisper_cpp", VoiceRole::Stt, "MIT", true, true),
            provider("remote_stt", VoiceRole::Stt, "MIT", true, false),
        ],
    });
    let app = routes_with(gate_fake)
        .layer(Extension(Principal::Owner(OwnerPrincipal { session_id: None })))
        .with_state(app_state(dir.path()));

    let (status, body) = send(app, "GET", "/voice/gate", None, Vec::new()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], true);
    assert_eq!(body["offline_only"], true);
    assert!(body["local_only_lock"].is_boolean());
    let verdicts = body["verdicts"].as_array().unwrap();
    assert_eq!(verdicts.len(), 2);
    assert_eq!(verdicts[0]["id"], "whisper_cpp");
    assert_eq!(verdicts[0]["allowed"], true);
    assert_eq!(verdicts[0]["license_status"], "allowed");
    assert_eq!(verdicts[0]["blockers"], serde_json::json!([]));
    assert_eq!(verdicts[1]["id"], "remote_stt");
    assert_eq!(verdicts[1]["allowed"], false);
    assert_eq!(
        verdicts[1]["blockers"],
        serde_json::json!(["wrong_selection", "offline_required"])
    );

    let state = app_state(dir.path());
    let session = state.db.create_session("vg", "local_only", "qwen3", "ollama", "Auto", "Simple", "native").unwrap();
    let (_, agent) = crate::principal::issue_agent(
        &state.db,
        &crate::principal::IssueAgent {
            agent_id: "voice-gate-agent".into(),
            session_id: session.id,
            caps: vec![Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let (_, phone) = crate::principal::issue_device(
        &state.db,
        &crate::principal::IssueDevice {
            name: "PhoneGate".into(),
            scopes: vec![DeviceScope::ReadApprovals],
            ttl_days: None,
        },
    )
    .unwrap();

    let router = crate::api::build_router(state);
    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(agent.as_str()), StatusCode::FORBIDDEN),
        (Some(phone.as_str()), StatusCode::FORBIDDEN),
    ] {
        let (status, _) = send(router.clone(), "GET", "/api/voice/gate", token, Vec::new()).await;
        assert_eq!(status, expected);
    }
}
