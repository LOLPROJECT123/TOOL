//! Local-first voice pipeline: Whisper STT + Phonon/Supertonic/Offline-SAPI TTS (refs #46).
//!
//! - `VoiceSttProvider` / `VoiceTtsProvider` traits + `VoiceSettings`.
//! - Dispatch (`dispatch_stt` / `dispatch_tts`) refuses to run unless voice is **enabled** in
//!   settings and the requested provider is the one selected in settings.
//! - Every subprocess (probes, whisper, TTS) runs with a scrubbed environment
//!   (`sandbox::scrubbed_host_command`) and a hard deadline (kill + reap on timeout). All entry
//!   points here are blocking; API handlers call them through `spawn_blocking`.
//! - Windows offline SAPI: PowerShell gets the scrubbed host env plus only `HARNESS_TTS_TEXT`
//!   and `HARNESS_TTS_OUT` (text and path never interpolated into the script).
//! - TTS output: workspace-confined, must end in `.wav`, never overwrites an existing file
//!   (written to a random temp name, verified as RIFF/WAVE, then hard-linked into place, which
//!   fails if the target exists).
//! - Measured latency (`metric_source: "measured"`) only on real runs.

pub mod policy;
pub mod recording;

use crate::sandbox::resolve_confined_path;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
pub const STT_TIMEOUT: Duration = Duration::from_secs(120);
pub const TTS_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VoiceRole {
    Stt,
    Tts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceProviderInfo {
    pub id: String,
    pub display_name: String,
    pub role: VoiceRole,
    pub license: String,
    pub binary_name: String,
    pub offline_capable: bool,
    pub installed: bool,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceSettings {
    pub enabled: bool,
    pub stt_provider_id: String,
    pub tts_provider_id: String,
    pub offline_only: bool,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            stt_provider_id: "whisper_cpp".into(),
            tts_provider_id: if cfg!(target_os = "windows") {
                "windows_sapi_offline".into()
            } else {
                "phonon_tts".into()
            },
            offline_only: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceSttResult {
    pub provider_id: String,
    pub transcript: String,
    pub latency_ms: f64,
    pub metric_source: String, // "measured"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceTtsResult {
    pub ok: bool,
    pub provider_id: String,
    pub output_path: String,
    pub bytes_synthesized: usize,
    pub latency_ms: f64,
    pub metric_source: String, // "measured"
    pub note: String,
}

pub trait VoiceSttProvider: Send + Sync {
    fn info(&self) -> VoiceProviderInfo;
}

pub trait VoiceTtsProvider: Send + Sync {
    fn info(&self) -> VoiceProviderInfo;
}

/// Output of a bounded subprocess run.
#[derive(Debug)]
pub struct BoundedOutput {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// `false` when the output was still not read after the program ended.
    pub stdout_read: bool,
}

fn drain<R: Read + Send + 'static>(r: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(r) = r {
            let _ = r.take(1024 * 1024).read_to_end(&mut buf);
        }
        buf
    })
}

/// Spawn `cmd` (stdin null, stdout/stderr piped and drained on threads) and wait at most
/// `timeout`. On timeout the child is killed and reaped and an error is returned.
pub fn run_bounded(mut cmd: Command, timeout: Duration) -> Result<BoundedOutput> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| anyhow!("failed to launch: {}", e))?;
    let out_h = drain(child.stdout.take());
    let err_h = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(anyhow!("timed out after {} ms and was stopped", timeout.as_millis()));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(anyhow!("wait failed: {}", e));
            }
        }
    };
    // Don't hang on a grandchild that inherited the pipes.
    let join = |h: std::thread::JoinHandle<Vec<u8>>| {
        let until = Instant::now() + Duration::from_millis(500);
        while !h.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        if h.is_finished() {
            h.join().ok()
        } else {
            None
        }
    };
    let stdout = join(out_h);
    Ok(BoundedOutput {
        success: status.success(),
        code: status.code(),
        stdout_read: stdout.is_some(),
        stdout: stdout.unwrap_or_default(),
        stderr: join(err_h).unwrap_or_default(),
    })
}

fn probe_bin(bin: &str) -> bool {
    let mut cmd = crate::sandbox::scrubbed_host_command(bin);
    cmd.arg("--version");
    run_bounded(cmd, PROBE_TIMEOUT)
        .map(|o| o.success)
        .unwrap_or(false)
}

/// The Whisper program found on this computer. Blocking.
fn whisper_program() -> Option<&'static str> {
    ["whisper-cli", "whisper"].into_iter().find(|bin| probe_bin(bin))
}

/// The one way Whisper is started. Blocking.
fn run_whisper(bin: &str, model_path: &Path, wav_path: &Path) -> Result<BoundedOutput> {
    let mut cmd = crate::sandbox::scrubbed_host_command(bin);
    cmd.arg("-m").arg(model_path).arg("-f").arg(wav_path).arg("-nt");
    run_bounded(cmd, STT_TIMEOUT)
}

pub struct WhisperCppStt;
impl VoiceSttProvider for WhisperCppStt {
    fn info(&self) -> VoiceProviderInfo {
        let installed = whisper_program().is_some();
        VoiceProviderInfo {
            id: "whisper_cpp".into(),
            display_name: "Whisper.cpp (Local STT)".into(),
            role: VoiceRole::Stt,
            license: "MIT".into(),
            binary_name: "whisper-cli".into(),
            offline_capable: true,
            installed,
            notes: "Local speech-to-text. You supply the whisper-cli binary and a model file.".into(),
        }
    }
}

/// Ends the notes of an engine that TOOL starts with flags nobody has tried.
pub(crate) const FLAGS_UNCHECKED: &str =
    "Command-line flags not yet checked against a real install.";

pub struct PhononTts;
impl VoiceTtsProvider for PhononTts {
    fn info(&self) -> VoiceProviderInfo {
        VoiceProviderInfo {
            id: "phonon_tts".into(),
            display_name: "Phonon (Local Neural TTS)".into(),
            role: VoiceRole::Tts,
            license: "MIT".into(),
            binary_name: "phonon".into(),
            offline_capable: true,
            installed: probe_bin("phonon"),
            notes: format!("Local neural TTS. {FLAGS_UNCHECKED}"),
        }
    }
}

pub struct SupertonicTts;
impl VoiceTtsProvider for SupertonicTts {
    fn info(&self) -> VoiceProviderInfo {
        VoiceProviderInfo {
            id: "supertonic_tts".into(),
            display_name: "Supertonic ONNX (Local TTS)".into(),
            role: VoiceRole::Tts,
            license: "MIT".into(),
            binary_name: "supertonic".into(),
            offline_capable: true,
            installed: probe_bin("supertonic"),
            notes: format!("CPU/ONNX offline TTS. {FLAGS_UNCHECKED}"),
        }
    }
}

pub struct WindowsSapiOfflineTts;
impl VoiceTtsProvider for WindowsSapiOfflineTts {
    fn info(&self) -> VoiceProviderInfo {
        VoiceProviderInfo {
            id: "windows_sapi_offline".into(),
            display_name: "Windows Offline SAPI (System.Speech)".into(),
            role: VoiceRole::Tts,
            license: "OS-Builtin".into(),
            binary_name: "powershell".into(),
            offline_capable: true,
            installed: cfg!(target_os = "windows"),
            notes: "Built-in Windows speech, runs offline.".into(),
        }
    }
}

/// Blocking (probes binaries). Call via `spawn_blocking`.
pub fn list_voice_providers() -> Vec<VoiceProviderInfo> {
    vec![
        WhisperCppStt.info(),
        PhononTts.info(),
        SupertonicTts.info(),
        WindowsSapiOfflineTts.info(),
    ]
}

static GLOBAL_VOICE_SETTINGS: OnceLock<Arc<Mutex<VoiceSettings>>> = OnceLock::new();

fn settings_lock() -> &'static Arc<Mutex<VoiceSettings>> {
    GLOBAL_VOICE_SETTINGS.get_or_init(|| Arc::new(Mutex::new(VoiceSettings::default())))
}

pub fn get_voice_settings() -> VoiceSettings {
    settings_lock().lock().unwrap().clone()
}

const STT_IDS: &[&str] = &["whisper_cpp"];
const TTS_IDS: &[&str] = &["phonon_tts", "supertonic_tts", "windows_sapi_offline"];

/// Said of a setting that would let voice go out while it is held here.
pub fn offline_only_words(cause: crate::privacy::Cause) -> String {
    crate::privacy::sentence(cause, "voice providers must stay offline only (offline_only=true)", "change this")
}

/// Validates and stores settings. Does not probe binaries (no subprocess).
pub fn update_voice_settings(next: VoiceSettings, local_only: bool) -> Result<VoiceSettings> {
    if local_only && !next.offline_only {
        let cause = crate::privacy::Cause::Own { of: crate::privacy::Of::Request, level: crate::privacy::LOCAL_ONLY };
        return Err(anyhow!(offline_only_words(cause)));
    }
    if !STT_IDS.contains(&next.stt_provider_id.as_str())
        || !TTS_IDS.contains(&next.tts_provider_id.as_str())
    {
        return Err(anyhow!(
            "Unknown voice provider selected (stt='{}', tts='{}')",
            next.stt_provider_id,
            next.tts_provider_id
        ));
    }
    *settings_lock().lock().unwrap() = next.clone();
    Ok(next)
}

fn check_enabled_and_provider(
    settings: &VoiceSettings,
    selected: &str,
    requested: Option<&str>,
    role: &str,
) -> Result<String> {
    if !settings.enabled {
        return Err(anyhow!("Voice is turned off in Settings → Voice."));
    }
    if let Some(r) = requested {
        if r != selected {
            return Err(anyhow!(
                "{} provider '{}' is not the one selected in Settings ('{}').",
                role,
                r,
                selected
            ));
        }
    }
    Ok(selected.to_string())
}

/// STT entry point used by the API: enforces settings, then runs the selected provider.
pub fn dispatch_stt(
    settings: &VoiceSettings,
    workspace: &Path,
    requested_provider: Option<&str>,
    wav_rel_path: &str,
    model_rel_path: &str,
) -> Result<VoiceSttResult> {
    let provider =
        check_enabled_and_provider(settings, &settings.stt_provider_id, requested_provider, "STT")?;
    match provider.as_str() {
        "whisper_cpp" => transcribe_audio_wav(workspace, wav_rel_path, model_rel_path),
        other => Err(anyhow!("Unknown STT provider '{}'", other)),
    }
}

/// TTS entry point used by the API: enforces settings, then runs the selected provider.
pub fn dispatch_tts(
    settings: &VoiceSettings,
    workspace: &Path,
    requested_provider: Option<&str>,
    text: &str,
    out_rel_path: &str,
) -> Result<VoiceTtsResult> {
    let provider =
        check_enabled_and_provider(settings, &settings.tts_provider_id, requested_provider, "TTS")?;
    synthesize_speech_wav(workspace, &provider, text, out_rel_path)
}

/// A fresh, unique demo file name (never collides with an earlier demo).
pub fn unique_demo_name() -> String {
    format!("voice_demo_{}.wav", uuid::Uuid::new_v4().simple())
}

/// Whisper.cpp STT on a workspace-confined WAV file. Fails honestly when not installed.
fn transcribe_audio_wav(
    workspace: &Path,
    wav_rel_path: &str,
    model_rel_path: &str,
) -> Result<VoiceSttResult> {
    let wav_path = resolve_confined_path(workspace, wav_rel_path).map_err(|e| anyhow!(e))?;
    let model_path = resolve_confined_path(workspace, model_rel_path).map_err(|e| anyhow!(e))?;
    let Some(bin) = whisper_program() else {
        return Err(anyhow!(
            "Local Whisper STT binary ('whisper-cli' / 'whisper') is not installed on PATH; refusing to fabricate transcript."
        ));
    };

    let start = Instant::now();
    let out = run_whisper(bin, &model_path, &wav_path).map_err(|e| anyhow!("{}: {}", bin, e))?;
    if !out.success {
        return Err(anyhow!(
            "Whisper STT exited with status {:?}: {}",
            out.code,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let latency_ms = ((start.elapsed().as_secs_f64() * 1000.0) * 100.0).round() / 100.0;
    Ok(VoiceSttResult {
        provider_id: "whisper_cpp".into(),
        transcript: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        latency_ms,
        metric_source: "measured".into(),
    })
}

/// PowerShell with the scrubbed host env plus only the two `HARNESS_TTS_*` variables.
#[cfg(target_os = "windows")]
fn sapi_powershell(script: &str, text: &str, out_path: &Path) -> Command {
    let mut cmd = crate::sandbox::scrubbed_host_command("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("HARNESS_TTS_TEXT", text)
        .env("HARNESS_TTS_OUT", out_path);
    cmd
}

#[cfg(target_os = "windows")]
const SAPI_SCRIPT: &str = "Add-Type -AssemblyName System.Speech; \
    $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
    $s.SetOutputToWaveFile($env:HARNESS_TTS_OUT); \
    $s.Speak($env:HARNESS_TTS_TEXT); \
    $s.Dispose();";

/// Resolve the final `.wav` target: confined, `.wav` extension, must not already exist.
fn resolve_new_wav_target(workspace: &Path, out_rel_path: &str) -> Result<PathBuf> {
    let lower = out_rel_path.trim().to_ascii_lowercase();
    if !lower.ends_with(".wav") {
        return Err(anyhow!("TTS output must be a .wav file."));
    }
    let out_path = crate::sandbox::git_guard::resolve_for_write(workspace, out_rel_path).map_err(|e| anyhow!(e))?;
    if std::fs::symlink_metadata(&out_path).is_ok() {
        return Err(anyhow!(
            "'{}' already exists; TTS never overwrites files.",
            out_rel_path
        ));
    }
    Ok(out_path)
}

fn is_riff_wave(bytes: &[u8]) -> bool {
    bytes.len() > 44 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE"
}

/// Move a verified temp WAV into place without ever replacing an existing file.
fn publish_no_overwrite(tmp: &Path, target: &Path) -> Result<()> {
    // hard_link fails with AlreadyExists if `target` exists (atomic no-clobber).
    let r = std::fs::hard_link(tmp, target);
    let _ = std::fs::remove_file(tmp);
    r.map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            anyhow!("Output file appeared while synthesizing; not overwriting it.")
        } else {
            anyhow!("Could not place TTS output: {}", e)
        }
    })
}

/// Local TTS into a new workspace-confined `.wav` file.
fn synthesize_speech_wav(
    workspace: &Path,
    provider_id: &str,
    text: &str,
    out_rel_path: &str,
) -> Result<VoiceTtsResult> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 2000 {
        return Err(anyhow!("TTS text must be 1..2000 characters"));
    }
    if !TTS_IDS.contains(&provider_id) {
        return Err(anyhow!("Unknown offline TTS provider '{}'", provider_id));
    }
    let out_path = resolve_new_wav_target(workspace, out_rel_path)?;
    let parent = out_path
        .parent()
        .ok_or_else(|| anyhow!("TTS output has no parent directory"))?
        .to_path_buf();
    std::fs::create_dir_all(&parent)?;
    let tmp_path = parent.join(format!(".tts-{}.tmp.wav", uuid::Uuid::new_v4().simple()));

    let start = Instant::now();
    let run = || -> Result<()> {
        match provider_id {
            "windows_sapi_offline" => {
                #[cfg(not(target_os = "windows"))]
                {
                    Err(anyhow!("windows_sapi_offline is only available on Windows hosts."))
                }
                #[cfg(target_os = "windows")]
                {
                    let out = run_bounded(sapi_powershell(SAPI_SCRIPT, trimmed, &tmp_path), TTS_TIMEOUT)
                        .map_err(|e| anyhow!("Windows offline SAPI: {}", e))?;
                    if !out.success {
                        return Err(anyhow!(
                            "Windows offline SAPI failed: {}",
                            String::from_utf8_lossy(&out.stderr).trim()
                        ));
                    }
                    Ok(())
                }
            }
            _ => {
                let bin = if provider_id == "phonon_tts" { "phonon" } else { "supertonic" };
                if !probe_bin(bin) {
                    return Err(anyhow!(
                        "Local TTS binary '{}' is not installed on PATH; refusing to fake speech synthesis.",
                        bin
                    ));
                }
                let mut cmd = crate::sandbox::scrubbed_host_command(bin);
                cmd.arg(format!("--text={}", trimmed))
                    .arg("--output")
                    .arg(&tmp_path);
                let out = run_bounded(cmd, TTS_TIMEOUT).map_err(|e| anyhow!("{}: {}", bin, e))?;
                if !out.success {
                    return Err(anyhow!(
                        "{} TTS failed: {}",
                        bin,
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
                Ok(())
            }
        }
    };
    if let Err(e) = run() {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    let bytes = match std::fs::read(&tmp_path) {
        Ok(b) => b,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(anyhow!("TTS finished but produced no readable WAV: {}", e));
        }
    };
    if !is_riff_wave(&bytes) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(anyhow!(
            "TTS output is not a valid RIFF/WAVE file ({} bytes)",
            bytes.len()
        ));
    }
    publish_no_overwrite(&tmp_path, &out_path)?;
    let latency_ms = ((start.elapsed().as_secs_f64() * 1000.0) * 100.0).round() / 100.0;

    Ok(VoiceTtsResult {
        ok: true,
        provider_id: provider_id.into(),
        output_path: out_rel_path.into(),
        bytes_synthesized: bytes.len(),
        latency_ms,
        metric_source: "measured".into(),
        note: format!(
            "Offline speech WAV synthesized via {} ({} bytes).",
            provider_id,
            bytes.len()
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn enabled(tts: &str) -> VoiceSettings {
        VoiceSettings {
            enabled: true,
            stt_provider_id: "whisper_cpp".into(),
            tts_provider_id: tts.into(),
            offline_only: true,
        }
    }

    #[test]
    fn local_only_requires_offline_and_unknown_providers_rejected() {
        let mut bad = enabled("phonon_tts");
        bad.offline_only = false;
        assert!(update_voice_settings(bad, true).is_err());
        assert!(update_voice_settings(enabled("cloud_tts"), false).is_err());
    }

    #[test]
    fn dispatch_refuses_when_voice_disabled() {
        let ws = tempdir().unwrap();
        let mut s = enabled("windows_sapi_offline");
        s.enabled = false;
        let e = dispatch_tts(&s, ws.path(), None, "hello", "a.wav").unwrap_err();
        assert!(e.to_string().contains("turned off"), "{e}");
        let e = dispatch_stt(&s, ws.path(), None, "in.wav", "m.bin").unwrap_err();
        assert!(e.to_string().contains("turned off"), "{e}");
        assert!(std::fs::read_dir(ws.path()).unwrap().next().is_none(), "nothing may be written");
    }

    #[test]
    fn dispatch_refuses_provider_other_than_selected() {
        let ws = tempdir().unwrap();
        let s = enabled("phonon_tts");
        let e = dispatch_tts(&s, ws.path(), Some("windows_sapi_offline"), "hello", "a.wav").unwrap_err();
        assert!(e.to_string().contains("not the one selected"), "{e}");
        let e = dispatch_stt(&s, ws.path(), Some("other_stt"), "in.wav", "m.bin").unwrap_err();
        assert!(e.to_string().contains("not the one selected"), "{e}");
    }

    #[test]
    fn tts_target_must_be_new_wav_inside_workspace() {
        let ws = tempdir().unwrap();
        std::fs::write(ws.path().join("notes.txt"), "keep").unwrap();
        std::fs::write(ws.path().join("old.wav"), "keep").unwrap();
        assert!(resolve_new_wav_target(ws.path(), "notes.txt").is_err());
        assert!(resolve_new_wav_target(ws.path(), "script.ps1").is_err());
        let e = resolve_new_wav_target(ws.path(), "old.wav").unwrap_err();
        assert!(e.to_string().contains("never overwrites"), "{e}");
        assert!(resolve_new_wav_target(ws.path(), "../escape.wav").is_err());
        assert!(resolve_new_wav_target(ws.path(), "sub/new.WAV").is_ok());
        // Full path through dispatch must leave the existing file untouched.
        let r = dispatch_tts(&enabled("windows_sapi_offline"), ws.path(), None, "hi", "old.wav");
        assert!(r.is_err());
        assert_eq!(std::fs::read_to_string(ws.path().join("old.wav")).unwrap(), "keep");
    }

    #[test]
    fn publish_never_replaces_existing_file() {
        let ws = tempdir().unwrap();
        let tmp = ws.path().join("t.wav");
        let target = ws.path().join("x.wav");
        std::fs::write(&tmp, "new").unwrap();
        std::fs::write(&target, "old").unwrap();
        assert!(publish_no_overwrite(&tmp, &target).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert!(!tmp.exists(), "temp file must be cleaned up");
    }

    #[test]
    fn demo_names_are_unique_wavs() {
        let a = unique_demo_name();
        let b = unique_demo_name();
        assert_ne!(a, b);
        assert!(a.ends_with(".wav") && a.starts_with("voice_demo_"));
    }

    #[test]
    fn riff_check_requires_wave_header() {
        let mut ok = b"RIFF\0\0\0\0WAVE".to_vec();
        ok.resize(100, 0);
        assert!(is_riff_wave(&ok));
        let mut avi = b"RIFF\0\0\0\0AVI ".to_vec();
        avi.resize(100, 0);
        assert!(!is_riff_wave(&avi));
    }

    fn hang_cmd() -> Command {
        #[cfg(windows)]
        {
            let mut c = crate::sandbox::scrubbed_host_command("powershell");
            c.args(["-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 30"]);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = crate::sandbox::scrubbed_host_command("sleep");
            c.arg("30");
            c
        }
    }

    #[test]
    fn run_bounded_kills_at_deadline() {
        let t = Instant::now();
        let e = run_bounded(hang_cmd(), Duration::from_millis(1500)).unwrap_err();
        assert!(e.to_string().contains("timed out"), "{e}");
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    }

    #[test]
    fn probe_of_missing_binary_is_false() {
        assert!(!probe_bin("definitely-not-a-voice-binary-xyz"));
    }

    /// SECURITY: PowerShell must not inherit gateway secrets. A canary variable set in this
    /// process must be invisible to the SAPI PowerShell child; the two HARNESS_TTS_* vars
    /// must be visible.
    #[cfg(target_os = "windows")]
    #[test]
    fn sapi_powershell_gets_scrubbed_env_plus_only_tts_vars() {
        std::env::set_var("HARNESS_VOICE_TEST_CANARY", "canary-value-91");
        std::env::set_var("OPENAI_API_KEY_VOICE_TEST", "sk-should-not-leak");
        let ws = tempdir().unwrap();
        let script = "Write-Output (\"canary=\" + $env:HARNESS_VOICE_TEST_CANARY); \
            Write-Output (\"key=\" + $env:OPENAI_API_KEY_VOICE_TEST); \
            Write-Output (\"text=\" + $env:HARNESS_TTS_TEXT); \
            Write-Output (\"out=\" + $env:HARNESS_TTS_OUT)";
        let out = run_bounded(
            sapi_powershell(script, "hello world", &ws.path().join("o.wav")),
            Duration::from_secs(30),
        )
        .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(out.success, "{text}");
        assert!(text.contains("canary=\r\n") || text.contains("canary=\n"), "canary leaked: {text}");
        assert!(!text.contains("sk-should-not-leak"), "secret leaked: {text}");
        assert!(text.contains("text=hello world"), "{text}");
        assert!(text.contains("out="), "{text}");
    }

    /// Real end-to-end Windows SAPI synthesis into a new, unique .wav.
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_sapi_synthesizes_valid_wav_once() {
        let ws = tempdir().unwrap();
        let s = enabled("windows_sapi_offline");
        let name = unique_demo_name();
        let res = dispatch_tts(&s, ws.path(), None, "Local offline voice check", &name)
            .expect("Windows offline SAPI synthesis succeeds");
        assert!(res.ok);
        assert_eq!(res.metric_source, "measured");
        assert!(res.bytes_synthesized > 1000);
        assert!(is_riff_wave(&std::fs::read(ws.path().join(&name)).unwrap()));
        // Second call to the same name must refuse, not overwrite.
        assert!(dispatch_tts(&s, ws.path(), None, "again", &name).is_err());
        // No temp files left behind.
        let leftovers: Vec<_> = std::fs::read_dir(ws.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tts-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn missing_whisper_fails_honestly() {
        if probe_bin("whisper-cli") || probe_bin("whisper") {
            return;
        }
        let ws = tempdir().unwrap();
        std::fs::write(ws.path().join("in.wav"), b"RIFF").unwrap();
        std::fs::write(ws.path().join("ggml-tiny.bin"), b"model").unwrap();
        let err = dispatch_stt(&enabled("phonon_tts"), ws.path(), None, "in.wav", "ggml-tiny.bin")
            .unwrap_err();
        assert!(err.to_string().contains("not installed"));
    }
}
