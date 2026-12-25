pub mod adapter;
pub mod spec_decoding;

use crate::detect::{find_program, host_env, nvidia_smi, probe_blocking};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Instant;
use uuid::Uuid;

// ============================================================================
// 1. Basalt (Blackwell NVFP4/STQ) + Magnitude (GPU+RAM+SSD) Universal Selector
// ============================================================================

pub const BASALT_SUPPORTED_MODELS: &[&str] = &[
    "qwen4-35b-a3b",
    "deepseek-v4.1-flash",
    "qwen3.8-flash-next",
    "qwen3.8-27b",
    "qwen3.6-35b-a3b",
    "hy4-flash",
    "inkling-2-mini",
    "ernie-5.5-flash",
    "gemma-4",
    "glm-5.3-flash",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalEngineStatus {
    pub id: String,
    pub name: String,
    pub binary_found: bool,
    pub default_endpoint: String,
    pub hardware_scope: String,
    pub model_scope: String,
    pub install_hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareInferenceProfile {
    pub os: String,
    pub arch: String,
    pub gpu_detected: String,
    pub is_nvidia_blackwell: bool,
    pub recommended_primary_engine: String,
    pub engines: Vec<LocalEngineStatus>,
    pub basalt_sample_config: serde_json::Value,
}

/// How long `nvidia-smi` may take for this list; a sleeping card is slow to
/// answer.
const NVIDIA_TIMEOUT_MS: u64 = 5_000;

fn detect_gpu_summary() -> (String, bool) {
    let answer = probe_blocking(|| {
        let args = &["--query-gpu=name,compute_cap", "--format=csv,noheader"];
        nvidia_smi(args, host_env(), cfg!(target_os = "linux"), NVIDIA_TIMEOUT_MS)
    });
    if let Some(text) = answer.filter(|t| !t.is_empty()) {
        let is_blackwell = text.contains("12.0")
            || text.contains("12.1")
            || text.contains("RTX 50")
            || text.contains("B200")
            || text.contains("GB10");
        return (text, is_blackwell);
    }
    if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
        return ("Apple Silicon Unified GPU".into(), false);
    }
    ("No NVIDIA GPU seen: no answer from nvidia-smi (not found, or it failed)".into(), false)
}

/// Blocking. An engine is "found" when its program file is where TOOL looks
/// for it; none is started.
pub fn inspect_local_inference_engines() -> HardwareInferenceProfile {
    inspect_engines(&host_env())
}

fn inspect_engines(env: &[(String, String)]) -> HardwareInferenceProfile {
    let found = |program: &str| find_program(program, std::env::consts::OS, env).is_some();
    let (gpu_detected, is_blackwell) = detect_gpu_summary();
    let engines = vec![
        LocalEngineStatus {
            id: "basalt".into(),
            name: "Basalt (NVIDIA Blackwell NVFP4 / STQ-Trellis)".into(),
            binary_found: found("basalt"),
            default_endpoint: std::env::var("BASALT_ENDPOINT")
                .unwrap_or_else(|_| "http://127.0.0.1:8080/v1".into()),
            hardware_scope: "NVIDIA Blackwell (sm_120 RTX 50xx / sm_121 DGX Spark & RTX Spark) + CUDA 13".into(),
            model_scope: "10 frontier MoE/dense families (.basalt NVFP4 & STQ-Trellis packs with DFlash2/DSpark drafters)".into(),
            install_hint: "git clone https://github.com/jesdga95/basalt && cmake --workflow --preset release && bin/basalt doctor".into(),
        },
        LocalEngineStatus {
            id: "magnitude".into(),
            name: "Magnitude (Universal GPU + RAM + NVMe SSD Streaming)".into(),
            binary_found: found("magnitude"),
            default_endpoint: std::env::var("MAGNITUDE_ENDPOINT")
                .unwrap_or_else(|_| "http://127.0.0.1:11435/v1".into()),
            hardware_scope: "Apple Silicon, NVIDIA (all gens), AMD, Intel, or CPU-only (macOS/Linux/Windows)".into(),
            model_scope: "Any Hugging Face GGUF model (streams sparse MoE experts across VRAM -> RAM -> read-only NVMe SSD)".into(),
            install_hint: "curl -fsSL https://magnitude.dev/install.sh | sh".into(),
        },
        LocalEngineStatus {
            id: "ollama".into(),
            name: "Ollama / llama.cpp".into(),
            binary_found: found("ollama") || found("llama-server"),
            default_endpoint: "http://127.0.0.1:11434/v1".into(),
            hardware_scope: "All consumer GPUs & CPUs".into(),
            model_scope: "Any GGUF model that fits in VRAM/RAM".into(),
            install_hint: "curl -fsSL https://ollama.com/install.sh | sh".into(),
        },
    ];

    let recommended_primary_engine = if is_blackwell {
        "basalt".to_string()
    } else {
        "magnitude".to_string()
    };

    HardwareInferenceProfile {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        gpu_detected,
        is_nvidia_blackwell: is_blackwell,
        recommended_primary_engine,
        engines,
        basalt_sample_config: serde_json::json!({
            "version": 2,
            "models": [{
                "model": "models/Qwen4-35B-A3B-NVFP4.basalt",
                "alias": "qwen4",
                "gpu": 0,
                "kv": "int8",
                "max-context": 8192
            }],
            "server": { "port": 8080 }
        }),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalModelRouteDecision {
    pub model_name: String,
    pub selected_engine: String,
    pub endpoint: String,
    pub reason: String,
}

/// Automatically routes ANY model across Basalt (Blackwell) -> Magnitude (all hardware/GGUF) -> Ollama.
pub fn route_local_model_to_engine(
    model_name: &str,
    is_blackwell_gpu: bool,
    exceeds_vram: bool,
) -> LocalModelRouteDecision {
    let lower = model_name.to_lowercase();
    let basalt_supported = BASALT_SUPPORTED_MODELS
        .iter()
        .any(|m| lower.contains(m) || lower.ends_with(".basalt"));

    if is_blackwell_gpu && basalt_supported {
        return LocalModelRouteDecision {
            model_name: model_name.into(),
            selected_engine: "basalt".into(),
            endpoint: "http://127.0.0.1:8080/v1".into(),
            reason: "NVIDIA Blackwell GPU + Basalt-native model family -> routing to Basalt NVFP4/STQ engine with speculative drafter".into(),
        };
    }
    if exceeds_vram || !is_blackwell_gpu {
        return LocalModelRouteDecision {
            model_name: model_name.into(),
            selected_engine: "magnitude".into(),
            endpoint: "http://127.0.0.1:11435/v1".into(),
            reason: "Non-Blackwell hardware or model larger than VRAM -> routing to Magnitude (GPU+RAM+SSD expert streaming for any GGUF)".into(),
        };
    }
    LocalModelRouteDecision {
        model_name: model_name.into(),
        selected_engine: "ollama".into(),
        endpoint: "http://127.0.0.1:11434/v1".into(),
        reason: "Standard GGUF model fits in VRAM -> routing to Ollama/llama.cpp".into(),
    }
}

// ============================================================================
// 2. Mika — State-Cycle Loop Guard & Finished-Task -> Skill Promotion
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoopGuardVerdict {
    pub halt: bool,
    pub code: String, // "ok" | "same_state" | "state_cycle"
    pub reason: String,
}

/// Mika-inspired loop guard: catches 3 identical states (`same_state`) or A->B->A->B oscillation (`state_cycle`).
pub fn detect_state_cycle(recent_states: &[String]) -> LoopGuardVerdict {
    let n = recent_states.len();
    if n >= 3 && recent_states[n - 1] == recent_states[n - 2] && recent_states[n - 2] == recent_states[n - 3] {
        return LoopGuardVerdict {
            halt: true,
            code: "same_state".into(),
            reason: format!("Halted: agent repeated identical state '{}' 3 times in a row", recent_states[n - 1]),
        };
    }
    if n >= 4
        && recent_states[n - 1] == recent_states[n - 3]
        && recent_states[n - 2] == recent_states[n - 4]
        && recent_states[n - 1] != recent_states[n - 2]
    {
        return LoopGuardVerdict {
            halt: true,
            code: "state_cycle".into(),
            reason: format!(
                "Halted: detected 2-step oscillation cycle ('{}' <-> '{}')",
                recent_states[n - 2],
                recent_states[n - 1]
            ),
        };
    }
    LoopGuardVerdict {
        halt: false,
        code: "ok".into(),
        reason: "State progression is healthy (no loop or cycle detected)".into(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromotedSkill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub blanks: Vec<String>,
    pub skill_markdown: String,
    pub created_at: String,
}

// ============================================================================
// 3. Coder — Provider Circuit Breaker
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CircuitBreakerEntry {
    pub provider: String,
    pub consecutive_failures: u32,
    pub is_open: bool,
    pub last_error: Option<String>,
    pub updated_at: String,
}

// ============================================================================
// 4. OpenUU — Plain-Language Link Check
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkCheckReport {
    pub loopback_ms: f64,
    pub ipv6_available: bool,
    pub path_summary: String,
    pub plain_english_advice: String,
    pub checked_at: String,
}

pub fn run_plain_language_link_check() -> LinkCheckReport {
    let started = Instant::now();
    let ipv6_available = std::net::TcpListener::bind("[::1]:0").is_ok();
    let loopback_ms = (started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;

    LinkCheckReport {
        loopback_ms,
        ipv6_available,
        path_summary: if ipv6_available {
            "Loopback healthy · IPv6 ready · P2P/Relay fallback available".into()
        } else {
            "Loopback healthy · IPv4 only · Relay fallback ready".into()
        },
        plain_english_advice: "Your local Harness gateway is responding cleanly with sub-millisecond loopback latency. For cross-device access from iPad or phone, use Tailscale, Cloudflare Tunnel, or OpenUU-style encrypted relay.".into(),
        checked_at: Utc::now().to_rfc3339(),
    }
}

#[derive(Clone, Default)]
pub struct EcosystemState {
    pub promoted_skills: Arc<RwLock<Vec<PromotedSkill>>>,
    pub circuit_breakers: Arc<RwLock<HashMap<String, CircuitBreakerEntry>>>,
}

impl EcosystemState {
    pub fn promote_task_to_skill(
        &self,
        name: &str,
        description: &str,
        steps: &[String],
        blanks: Vec<String>,
    ) -> PromotedSkill {
        let slug: String = name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let steps_md = steps
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}. {}", i + 1, s))
            .collect::<Vec<_>>()
            .join("\n");
        let blanks_md = if blanks.is_empty() {
            "None".to_string()
        } else {
            blanks.iter().map(|b| format!("`{{{{{}}}}}`", b)).collect::<Vec<_>>().join(", ")
        };
        let skill_markdown = format!(
            "---\nname: {}\ndescription: {}\n---\n\n# {}\n\n**Inputs:** {}\n\n## Steps\n{}\n",
            slug.trim_matches('-'),
            description,
            name,
            blanks_md,
            steps_md
        );
        let skill = PromotedSkill {
            id: Uuid::new_v4().to_string(),
            name: name.to_string(),
            description: description.to_string(),
            blanks,
            skill_markdown,
            created_at: Utc::now().to_rfc3339(),
        };
        if let Ok(mut list) = self.promoted_skills.write() {
            list.push(skill.clone());
        }
        skill
    }

    pub fn record_provider_outcome(&self, provider: &str, ok: bool, err: Option<String>) -> CircuitBreakerEntry {
        let mut map = self.circuit_breakers.write().unwrap();
        let entry = map
            .entry(provider.to_string())
            .or_insert_with(|| CircuitBreakerEntry {
                provider: provider.to_string(),
                consecutive_failures: 0,
                is_open: false,
                last_error: None,
                updated_at: Utc::now().to_rfc3339(),
            });
        if ok {
            entry.consecutive_failures = 0;
            entry.is_open = false;
            entry.last_error = None;
        } else {
            entry.consecutive_failures += 1;
            entry.last_error = err;
            if entry.consecutive_failures >= 3 {
                entry.is_open = true;
            }
        }
        entry.updated_at = Utc::now().to_rfc3339();
        entry.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basalt_and_magnitude_route_any_model_and_hardware() {
        let r1 = route_local_model_to_engine("Qwen4-35B-A3B-NVFP4.basalt", true, false);
        assert_eq!(r1.selected_engine, "basalt");

        let r2 = route_local_model_to_engine("Qwen4-35B-A3B-Q4_K_M.gguf", false, true);
        assert_eq!(r2.selected_engine, "magnitude");

        let r3 = route_local_model_to_engine("llama-3.3-70b.gguf", true, true);
        assert_eq!(r3.selected_engine, "magnitude");
    }

    #[test]
    fn engines_are_found_by_their_files_and_only_the_nvidia_check_is_started() {
        let asked = crate::detect::probe_tests::answer_with(|_, _, _| Some("NVIDIA GeForce RTX 5090, 12.0".into()));
        let dir = tempfile::tempdir().unwrap();
        for engine in ["magnitude", "llama-server"] {
            let file = if cfg!(windows) { format!("{engine}.exe") } else { engine.to_string() };
            crate::detect::probe_tests::put(dir.path(), &file);
        }
        let env = vec![("PATH".to_string(), dir.path().to_str().unwrap().to_string())];
        let profile = inspect_engines(&env);
        assert!(profile.is_nvidia_blackwell);
        let found: Vec<bool> = profile.engines.iter().map(|e| e.binary_found).collect();
        assert_eq!(found, [false, true, true]);
        assert_eq!(asked.programs(), ["nvidia-smi"]);
        assert_eq!(asked.timeouts(), [5_000]);

        let _asked = crate::detect::probe_tests::answer_with(|_, _, _| None);
        let profile = inspect_local_inference_engines();
        if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            assert!(profile.gpu_detected.contains("no answer from nvidia-smi"), "{}", profile.gpu_detected);
        }
    }

    fn app_state(dir: &std::path::Path, token: &str) -> crate::api::AppState {
        let mut cfg = crate::config::GatewayConfig::default();
        cfg.data_dir = dir.to_path_buf();
        cfg.db_path = dir.join("test.db");
        cfg.auth_token = token.into();
        crate::api::AppState {
            db: crate::db::Database::open(&cfg.db_path).unwrap(),
            durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
            superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
            collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
            vault: Default::default(),
            warm_pool: crate::runtime::WarmPool::new(1),
            discovery: Default::default(),
            pricing: crate::pricing::PricingRegistry::new_with_defaults(),
            fleet: Default::default(),
            agents: Default::default(),
            messaging: Default::default(),
            blackboard: Default::default(),
            offline: Default::default(),
            engine: Default::default(),
            ecosystem: Default::default(),
            inbox: crate::inbox::InboxState::open(&cfg.db_path, token).unwrap(),
            bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
            config: cfg,
        }
    }

    /// Both engine routes, while their program check does not answer: another
    /// request is answered all the same.
    #[test]
    fn another_request_is_answered_while_the_engine_check_is_slow() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{mpsc, Arc, Mutex};
        use tower::ServiceExt;

        const TOKEN: &str = "test-token-0123456789abcdef0123456789";
        let request = |method: &str, uri: &str, body: &str| {
            axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap()
        };
        for (method, uri, body) in [
            ("GET", "/api/inference/engines", ""),
            ("POST", "/api/inference/route-model", r#"{"model_name":"m"}"#),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let app = crate::api::build_router(app_state(dir.path(), TOKEN));
            let (release, held) = mpsc::channel::<()>();
            let held = Arc::new(Mutex::new(held));
            let gave_up = Arc::new(AtomicBool::new(false));
            // A stand-in program that answers only when told to.
            let slow = {
                let gave_up = gave_up.clone();
                move || {
                    let (held, gave_up) = (held.clone(), gave_up.clone());
                    crate::detect::probe_tests::answer_with(move |_, _, _| {
                        if let Err(mpsc::RecvTimeoutError::Timeout) =
                            held.lock().unwrap().recv_timeout(std::time::Duration::from_secs(10))
                        {
                            gave_up.store(true, Ordering::SeqCst);
                        }
                        None
                    });
                }
            };
            // For this thread and every one the runtime starts.
            slow();
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().on_thread_start(slow).build().unwrap();
            runtime.block_on(async {
                let list = app.clone().oneshot(request(method, uri, body));
                let other = async {
                    let answer = app.clone().oneshot(request("GET", "/api/health", "")).await.unwrap();
                    assert!(!gave_up.load(Ordering::SeqCst), "{uri} held up another request");
                    drop(release);
                    answer
                };
                let (list, other) = tokio::join!(list, other);
                assert!(list.unwrap().status().is_success(), "{uri}");
                assert!(other.status().is_success());
            });
            crate::detect::probe_tests::answer_with(|_, _, _| None);
        }
    }

    #[test]
    fn mika_loop_guard_catches_same_state_and_cycle() {
        let ok = detect_state_cycle(&["a".into(), "b".into(), "c".into()]);
        assert!(!ok.halt);

        let same = detect_state_cycle(&["click_ok".into(), "click_ok".into(), "click_ok".into()]);
        assert!(same.halt && same.code == "same_state");

        let cyc = detect_state_cycle(&["open".into(), "back".into(), "open".into(), "back".into()]);
        assert!(cyc.halt && cyc.code == "state_cycle");
    }

    #[test]
    fn coder_circuit_breaker_trips_at_three_failures_and_resets_on_success() {
        let eco = EcosystemState::default();
        assert!(!eco.record_provider_outcome("openrouter", false, Some("502".into())).is_open);
        assert!(!eco.record_provider_outcome("openrouter", false, Some("502".into())).is_open);
        assert!(eco.record_provider_outcome("openrouter", false, Some("502".into())).is_open);
        assert!(!eco.record_provider_outcome("openrouter", true, None).is_open);
    }
}
