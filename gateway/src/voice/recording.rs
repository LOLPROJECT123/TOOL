//! Speech recorded in the browser, written down by the Whisper program on this
//! computer (refs #46).
//!
//! The sound is kept only while Whisper reads it: a file with a random name in
//! TOOL's own data folder, removed after every outcome. A file that stayed
//! (a crash, a removal that failed) goes once it is older than any run. The
//! sound and the text are not logged or stored. Nothing is downloaded or sent
//! anywhere.

use super::{BoundedOutput, VoiceSettings};
use crate::api::AppState;
use crate::principal::{json_error, OwnerOnly};
use axum::{
    body::Bytes,
    extract::{rejection::BytesRejection, DefaultBodyLimit, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Extension, Json, Router,
};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub const SAMPLE_RATE: u32 = 16_000;
pub const MAX_SECONDS: usize = 60;
/// The WAV header and 60 seconds of 16-bit mono sound.
pub const MAX_BYTES: usize = 44 + SAMPLE_RATE as usize * 2 * MAX_SECONDS;

const FOLDER: &str = "voice-recordings";
/// Longer than the longest run. A younger file may be one that another gateway
/// with the same data folder is reading.
const LEFT_AFTER: Duration = Duration::from_secs(super::STT_TIMEOUT.as_secs() + 60);

const NOT_A_RECORDING: &str = "Not taken: that is not a 16 kHz mono 16-bit WAV recording.";
const TOO_LONG: &str = "Not taken: a recording can be at most 60 seconds.";
const BUSY: &str = "Another recording is being written down. Try again when it has finished.";
const MODEL_CHANGED: &str = "The speech model changed. Look again.";

/// The Whisper program and the voice settings. Tests stand in for both.
pub(crate) trait Speech: Send + Sync {
    fn settings(&self) -> VoiceSettings;
    fn installed(&self) -> bool;
    fn run(&self, model: &Path, wav: &Path) -> anyhow::Result<BoundedOutput>;
    fn providers(&self) -> Vec<super::VoiceProviderInfo> {
        super::list_voice_providers()
    }
}

struct Local;

impl Speech for Local {
    fn settings(&self) -> VoiceSettings {
        super::get_voice_settings()
    }
    fn installed(&self) -> bool {
        super::whisper_program().is_some()
    }
    fn run(&self, model: &Path, wav: &Path) -> anyhow::Result<BoundedOutput> {
        let bin = super::whisper_program().ok_or_else(|| anyhow::anyhow!("Whisper is not installed"))?;
        super::run_whisper(bin, model, wav)
    }
}

/// Accepts only the WAV the page makes: a 44-byte header, 16 kHz, one channel,
/// 16-bit, with sizes that match what was sent.
fn check_wav(bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.len() > MAX_BYTES {
        return Err(TOO_LONG);
    }
    if bytes.len() <= 44 || bytes.len() % 2 != 0 {
        return Err(NOT_A_RECORDING);
    }
    let size = |n: usize| (n as u32).to_le_bytes();
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&size(bytes.len() - 8));
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes()); // PCM
    header.extend_from_slice(&1u16.to_le_bytes()); // channels
    header.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    header.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // bytes a second
    header.extend_from_slice(&2u16.to_le_bytes()); // bytes a sample
    header.extend_from_slice(&16u16.to_le_bytes()); // bits
    header.extend_from_slice(b"data");
    header.extend_from_slice(&size(bytes.len() - 44));
    if bytes[..44] != header[..] {
        return Err(NOT_A_RECORDING);
    }
    Ok(())
}

fn model_name(name: &str) -> bool {
    name.starts_with("ggml-")
        && name.ends_with(".bin")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// The model files in the workspace's `models` folder, by name.
fn find_models(workspace: &Path) -> Vec<(String, PathBuf)> {
    let mut names: Vec<String> = std::fs::read_dir(workspace.join("models"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| model_name(n))
        .collect();
    names.sort();
    names
        .into_iter()
        .filter_map(|name| {
            let path = crate::sandbox::resolve_confined_path(workspace, &format!("models/{name}")).ok()?;
            path.is_file().then_some((name, path))
        })
        .collect()
}

/// The models there are to use, or what has to be set up first.
fn readiness(speech: &dyn Speech, data_dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let settings = speech.settings();
    if !settings.enabled {
        return Err("Voice is turned off. Turn it on under Settings on this screen, or in Settings → Voice on the computer.".into());
    }
    if !speech.installed() {
        return Err("Whisper is not set up. Install whisper-cli on the computer running TOOL and put it on its PATH.".into());
    }
    let workspace = data_dir.join("workspace");
    let models = find_models(&workspace);
    if models.is_empty() {
        return Err(format!(
            "Whisper has no model yet. Put a model file (ggml-….bin) in this folder on the computer running TOOL: {}",
            workspace.join("models").display()
        ));
    }
    Ok(models)
}

/// Data folders with a recording being written down.
fn busy() -> &'static Mutex<HashSet<PathBuf>> {
    static BUSY_IN: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    BUSY_IN.get_or_init(Default::default)
}

struct Turn(PathBuf);

impl Turn {
    fn take(data_dir: &Path) -> Option<Self> {
        let mut held = busy().lock().unwrap_or_else(|e| e.into_inner());
        held.insert(data_dir.to_path_buf()).then(|| Turn(data_dir.to_path_buf()))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        busy().lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
    }
}

/// Removes a recording, trying again for half a second: something else (a
/// virus scanner) may hold it for a moment.
fn remove(path: &Path) {
    for _ in 0..10 {
        match std::fs::remove_file(path) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    tracing::warn!("A voice recording could not be removed.");
}

/// A recording on disk, removed when this is dropped.
struct Kept(PathBuf);

impl Drop for Kept {
    fn drop(&mut self) {
        remove(&self.0);
    }
}

/// TOOL's own folder, and not a link to somewhere else.
fn real_folder(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
}

fn keep(data_dir: &Path, bytes: &[u8]) -> std::io::Result<Kept> {
    let dir = data_dir.join(FOLDER);
    std::fs::create_dir_all(&dir)?;
    if !real_folder(&dir) {
        return Err(std::io::Error::other("the recordings folder is not a folder"));
    }
    let path = dir.join(format!("rec-{}.wav", uuid::Uuid::new_v4().simple()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&path)?;
    let kept = Kept(path);
    file.write_all(bytes)?;
    Ok(kept)
}

/// Removes the files in `dir` that have a name given above and are at least
/// `age` old. Nothing else is touched.
fn remove_older(dir: &Path, age: Duration) {
    if !real_folder(dir) {
        return;
    }
    let ours = |name: &str| {
        name.strip_prefix("rec-")
            .and_then(|n| n.strip_suffix(".wav"))
            .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    };
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        // Neither call follows a link.
        let file = entry.file_type().is_ok_and(|t| t.is_file());
        if !file || !entry.file_name().to_str().is_some_and(ours) {
            continue;
        }
        let modified = entry.metadata().and_then(|m| m.modified());
        if modified.is_ok_and(|at| at.elapsed().unwrap_or_default() >= age) {
            remove(&entry.path());
        }
    }
}

/// Removes recordings an earlier run left behind. Called when the gateway has
/// its port.
pub fn sweep(data_dir: &Path) {
    remove_older(&data_dir.join(FOLDER), LEFT_AFTER);
}

/// Writes one recording down with the model of this name. Blocking; the file is
/// removed before this returns.
fn write_down(
    speech: &dyn Speech,
    data_dir: &Path,
    model: Option<&str>,
    bytes: &[u8],
) -> Result<String, (StatusCode, String)> {
    check_wav(bytes).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let _turn = Turn::take(data_dir).ok_or_else(|| (StatusCode::CONFLICT, BUSY.to_string()))?;
    let refused = |e: String| (StatusCode::UNPROCESSABLE_ENTITY, e);
    let models = readiness(speech, data_dir).map_err(refused)?;
    // Only one of the names just found: the request never gives a path.
    let (_, model) = models
        .into_iter()
        .find(|(name, _)| Some(name.as_str()) == model)
        .ok_or_else(|| (StatusCode::CONFLICT, MODEL_CHANGED.to_string()))?;
    sweep(data_dir);
    // What went wrong inside is not passed on: it can name files.
    let kept = keep(data_dir, bytes).map_err(|_| refused("The recording could not be kept for Whisper.".into()))?;
    let out = speech.run(&model, &kept.0).map_err(|e| {
        // As `run_bounded` says it.
        let late = e.to_string().starts_with("timed out");
        refused(if late { "Whisper took too long and was stopped." } else { "Whisper could not be run." }.into())
    })?;
    if !out.success {
        // What the program printed is not passed on: it can quote the file.
        let code = out.code.map_or("unknown".to_string(), |c| c.to_string());
        return Err(refused(format!("Whisper could not write this down (exit code {code}).")));
    }
    if !out.stdout_read {
        return Err(refused("Whisper's answer could not be read.".into()));
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        return Err(refused("No speech was recognised.".into()));
    }
    Ok(text)
}

async fn status(_: OwnerOnly, State(state): State<AppState>, Extension(speech): Extension<Arc<dyn Speech>>) -> Response {
    let data_dir = state.config.data_dir.clone();
    match tokio::task::spawn_blocking(move || readiness(speech.as_ref(), &data_dir)).await {
        Ok(found) => {
            let (ready, problem, models) = match found {
                Ok(models) => (true, None, models.into_iter().map(|(name, _)| name).collect::<Vec<_>>()),
                Err(problem) => (false, Some(problem), Vec::new()),
            };
            Json(serde_json::json!({ "ready": ready, "problem": problem, "models": models, "max_seconds": MAX_SECONDS }))
                .into_response()
        }
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "The speech to text set-up could not be checked."),
    }
}

#[derive(serde::Deserialize)]
struct Chosen {
    model: Option<String>,
}

async fn take(
    _: OwnerOnly,
    State(state): State<AppState>,
    Extension(speech): Extension<Arc<dyn Speech>>,
    Query(chosen): Query<Chosen>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let bytes = match body {
        Ok(b) => b,
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => return json_error(e.status(), TOO_LONG),
        Err(e) => return json_error(e.status(), NOT_A_RECORDING),
    };
    let data_dir = state.config.data_dir.clone();
    // The blocking job runs to its end even if the page goes away, so the file
    // is removed and the turn given back in every case.
    let job = move || write_down(speech.as_ref(), &data_dir, chosen.model.as_deref(), &bytes);
    match tokio::task::spawn_blocking(job).await {
        Ok(Ok(text)) => Json(serde_json::json!({ "text": text })).into_response(),
        Ok(Err((status, problem))) => json_error(status, &problem),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "The recording could not be written down."),
    }
}

pub(crate) fn license_status_str(status: super::policy::LicenseStatus) -> &'static str {
    match status {
        super::policy::LicenseStatus::Allowed => "allowed",
        super::policy::LicenseStatus::Restricted => "restricted",
        super::policy::LicenseStatus::Unknown => "unknown",
    }
}

pub(crate) fn blocker_str(blocker: super::policy::VoiceGateBlocker) -> &'static str {
    match blocker {
        super::policy::VoiceGateBlocker::VoiceDisabled => "voice_disabled",
        super::policy::VoiceGateBlocker::NotInstalled => "not_installed",
        super::policy::VoiceGateBlocker::WrongSelection => "wrong_selection",
        super::policy::VoiceGateBlocker::OfflineRequired => "offline_required",
        super::policy::VoiceGateBlocker::LicenseUnknown => "license_unknown",
        super::policy::VoiceGateBlocker::LicenseRestricted => "license_restricted",
        super::policy::VoiceGateBlocker::ProprietaryBlocked => "proprietary_blocked",
    }
}

pub(crate) fn evaluate_voice_gate_report(
    providers: &[super::VoiceProviderInfo],
    settings: &VoiceSettings,
    local_only_lock: bool,
) -> serde_json::Value {
    let verdicts: Vec<serde_json::Value> = providers
        .iter()
        .map(|p| {
            let verdict = super::policy::evaluate_voice_provider_gate(p, settings, local_only_lock, false);
            let blockers: Vec<&'static str> = verdict.blockers.into_iter().map(blocker_str).collect();
            serde_json::json!({
                "id": p.id,
                "display_name": p.display_name,
                "role": p.role,
                "license": p.license,
                "installed": p.installed,
                "offline_capable": p.offline_capable,
                "allowed": verdict.allowed,
                "license_status": license_status_str(verdict.license_status),
                "blockers": blockers,
                "flags_unchecked": p.notes.ends_with(super::FLAGS_UNCHECKED),
            })
        })
        .collect();
    serde_json::json!({
        "enabled": settings.enabled,
        "offline_only": settings.offline_only,
        "local_only_lock": local_only_lock,
        "verdicts": verdicts,
    })
}

async fn gate(_: OwnerOnly, State(state): State<AppState>, Extension(speech): Extension<Arc<dyn Speech>>) -> Response {
    let local_only_lock = crate::privacy::local_only_locked(&state.db);
    match tokio::task::spawn_blocking(move || {
        let settings = speech.settings();
        let providers = speech.providers();
        evaluate_voice_gate_report(&providers, &settings, local_only_lock)
    })
    .await
    {
        Ok(report) => Json(report).into_response(),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "The voice gate could not be checked."),
    }
}

pub(crate) fn routes_with(speech: Arc<dyn Speech>) -> Router<AppState> {
    Router::new()
        .route("/voice/recording", get(status).post(take).layer(DefaultBodyLimit::max(MAX_BYTES)))
        .route("/voice/gate", get(gate))
        .layer(Extension(speech))
}

pub fn routes() -> Router<AppState> {
    routes_with(Arc::new(Local))
}

#[cfg(test)]
mod tests;
