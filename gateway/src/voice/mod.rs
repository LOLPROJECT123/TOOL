//! Local-first voice pipeline: Whisper STT + Phonon/Supertonic/Offline-SAPI TTS (issue #46).
//!
//! - Defines `VoiceSttProvider` and `VoiceTtsProvider` traits + `VoicePipelineSettings`.
//! - Real subprocess dispatch:
//!   - `transcribe_audio_wav`: runs local `whisper-cli` on a workspace-confined WAV file (returns
//!     honest error when `whisper-cli` is not installed; never fabricates a transcript).
//!   - `synthesize_speech_wav`: runs local `phonon` / `supertonic` when installed, or on Windows
//!     runs built-in offline `System.Speech.Synthesis.SpeechSynthesizer` (SAPI) with text passed
//!     strictly via environment variable (no shell injection), writing a real spoken-word WAV file.
//! - License-gated (MIT / Apache-2.0 / OS-builtin offline only).
//! - Local Only enforced: blocks remote cloud voice endpoints when `local_only == true`.
//! - Measured latency (`metric_source: "measured"`) recorded via `Instant::now()` only on real runs.

use crate::sandbox::resolve_confined_path;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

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

fn probe_bin(bin: &str) -> bool {
    crate::sandbox::scrubbed_host_command(bin)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub struct WhisperCppStt;
impl VoiceSttProvider for WhisperCppStt {
    fn info(&self) -> VoiceProviderInfo {
        let installed = probe_bin("whisper-cli") || probe_bin("whisper");
        VoiceProviderInfo {
            id: "whisper_cpp".into(),
            display_name: "Whisper.cpp (Local STT)".into(),
            role: VoiceRole::Stt,
            license: "MIT".into(),
            binary_name: "whisper-cli".into(),
            offline_capable: true,
            installed,
            notes: "100% local offline speech-to-text.".into(),
        }
    }
}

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
            notes: "Low-latency local neural TTS (MIT/Apache-2.0 weights only).".into(),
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
            notes: "CPU/ONNX offline TTS engine.".into(),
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
            notes: "Built-in offline Windows spoken-word TTS (zero network calls).".into(),
        }
    }
}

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

pub fn update_voice_settings(next: VoiceSettings, local_only: bool) -> Result<VoiceSettings> {
    if local_only && !next.offline_only {
        return Err(anyhow!(
            "Local Only mode requires offline_only=true for voice providers."
        ));
    }
    let providers = list_voice_providers();
    let stt_ok = providers
        .iter()
        .any(|p| p.role == VoiceRole::Stt && p.id == next.stt_provider_id && p.offline_capable);
    let tts_ok = providers
        .iter()
        .any(|p| p.role == VoiceRole::Tts && p.id == next.tts_provider_id && p.offline_capable);
    if !stt_ok || !tts_ok {
        return Err(anyhow!(
            "Unknown or non-offline voice provider selected (stt='{}', tts='{}')",
            next.stt_provider_id,
            next.tts_provider_id
        ));
    }
    *settings_lock().lock().unwrap() = next.clone();
    Ok(next)
}

/// Real local Whisper.cpp STT dispatch on a workspace-confined WAV file.
/// Fails honestly when `whisper-cli` is not installed (never fabricates a transcript).
pub fn transcribe_audio_wav(
    workspace: &Path,
    wav_rel_path: &str,
    model_rel_path: &str,
) -> Result<VoiceSttResult> {
    let wav_path = resolve_confined_path(workspace, wav_rel_path).map_err(|e| anyhow!(e))?;
    let model_path = resolve_confined_path(workspace, model_rel_path).map_err(|e| anyhow!(e))?;
    let bin = if probe_bin("whisper-cli") {
        "whisper-cli"
    } else if probe_bin("whisper") {
        "whisper"
    } else {
        return Err(anyhow!(
            "Local Whisper STT binary ('whisper-cli' / 'whisper') is not installed on PATH; refusing to fabricate transcript."
        ));
    };

    let start = Instant::now();
    let out = crate::sandbox::scrubbed_host_command(bin)
        .arg("-m")
        .arg(&model_path)
        .arg("-f")
        .arg(&wav_path)
        .arg("-nt")
        .output()
        .map_err(|e| anyhow!("Failed to launch {}: {}", bin, e))?;

    if !out.status.success() {
        return Err(anyhow!(
            "Whisper STT exited with status {:?}: {}",
            out.status.code(),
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

/// Real local TTS synthesis into a workspace-confined `.wav` file.
/// Uses `phonon` / `supertonic` if installed, or Windows built-in offline `System.Speech` SAPI.
/// Fails honestly if the selected provider is unavailable (never fakes speech synthesis).
pub fn synthesize_speech_wav(
    workspace: &Path,
    provider_id: &str,
    text: &str,
    out_rel_path: &str,
) -> Result<VoiceTtsResult> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 2000 {
        return Err(anyhow!("TTS text must be 1..2000 characters"));
    }
    let out_path = resolve_confined_path(workspace, out_rel_path).map_err(|e| anyhow!(e))?;
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let start = Instant::now();
    match provider_id {
        "windows_sapi_offline" => {
            #[cfg(not(target_os = "windows"))]
            {
                return Err(anyhow!(
                    "windows_sapi_offline is only available on Windows hosts."
                ));
            }
            #[cfg(target_os = "windows")]
            {
                // Pass text and output path strictly via env vars (zero shell interpolation/injection).
                let ps_script = "Add-Type -AssemblyName System.Speech; \
                    $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
                    $s.SetOutputToWaveFile($env:HARNESS_TTS_OUT); \
                    $s.Speak($env:HARNESS_TTS_TEXT); \
                    $s.Dispose();";
                let out = std::process::Command::new("powershell")
                    .args(["-NoProfile", "-NonInteractive", "-Command", ps_script])
                    .env("HARNESS_TTS_TEXT", trimmed)
                    .env("HARNESS_TTS_OUT", &out_path)
                    .output()
                    .map_err(|e| anyhow!("Failed to invoke Windows offline SAPI: {}", e))?;
                if !out.status.success() {
                    return Err(anyhow!(
                        "Windows offline SAPI failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
            }
        }
        "phonon_tts" | "supertonic_tts" => {
            let bin = if provider_id == "phonon_tts" {
                "phonon"
            } else {
                "supertonic"
            };
            if !probe_bin(bin) {
                return Err(anyhow!(
                    "Local TTS binary '{}' is not installed on PATH; refusing to fake speech synthesis.",
                    bin
                ));
            }
            let out = crate::sandbox::scrubbed_host_command(bin)
                .arg("--text")
                .arg(trimmed)
                .arg("--output")
                .arg(&out_path)
                .output()
                .map_err(|e| anyhow!("Failed to launch {}: {}", bin, e))?;
            if !out.status.success() {
                return Err(anyhow!(
                    "{} TTS failed: {}",
                    bin,
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
        other => return Err(anyhow!("Unknown offline TTS provider '{}'", other)),
    }

    let bytes = std::fs::read(&out_path)
        .map_err(|e| anyhow!("TTS completed but output WAV unreadable: {}", e))?;
    if bytes.len() <= 44 || !bytes.starts_with(b"RIFF") {
        return Err(anyhow!(
            "TTS output at '{}' is not a valid RIFF WAV file ({} bytes)",
            out_path.display(),
            bytes.len()
        ));
    }
    let latency_ms = ((start.elapsed().as_secs_f64() * 1000.0) * 100.0).round() / 100.0;

    Ok(VoiceTtsResult {
        ok: true,
        provider_id: provider_id.into(),
        output_path: out_rel_path.into(),
        bytes_synthesized: bytes.len(),
        latency_ms,
        metric_source: "measured".into(),
        note: format!(
            "Real offline speech WAV synthesized via {} ({} bytes).",
            provider_id,
            bytes.len()
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn voice_settings_enforce_local_only_and_real_offline_tts_synthesizes_valid_wav() {
        let providers = list_voice_providers();
        assert!(providers.iter().any(|p| p.id == "whisper_cpp"));
        assert!(providers.iter().any(|p| p.id == "phonon_tts"));

        // Local Only rejects offline_only=false
        let bad = VoiceSettings {
            enabled: true,
            stt_provider_id: "whisper_cpp".into(),
            tts_provider_id: "phonon_tts".into(),
            offline_only: false,
        };
        assert!(update_voice_settings(bad, true).is_err());

        // Missing whisper binary fails honestly (never fabricates transcript)
        let ws = tempdir().unwrap();
        std::fs::write(ws.path().join("in.wav"), b"RIFF").unwrap();
        std::fs::write(ws.path().join("ggml-tiny.bin"), b"model").unwrap();
        if !probe_bin("whisper-cli") && !probe_bin("whisper") {
            let err = transcribe_audio_wav(ws.path(), "in.wav", "ggml-tiny.bin").unwrap_err();
            assert!(err.to_string().contains("not installed"));
        }

        // On Windows, real offline SAPI synthesizes an actual spoken-word RIFF WAV file
        #[cfg(target_os = "windows")]
        {
            let res = synthesize_speech_wav(
                ws.path(),
                "windows_sapi_offline",
                "Local offline voice check",
                "demo_out.wav",
            )
            .expect("Windows offline SAPI synthesis succeeds");
            assert!(res.ok);
            assert_eq!(res.metric_source, "measured");
            assert!(res.bytes_synthesized > 1000);
            assert!(res.latency_ms > 0.0);
        }
    }
}
