pub mod cache_usage;
pub mod embeddings;
pub mod engine_timings;
pub mod keychain;
pub mod model_origin;
pub mod net;
pub mod prefix;
pub mod replay;
pub mod saved_names;
pub mod tool_calls;
pub mod tool_wire_openai;
#[cfg(test)]
pub(crate) mod saved_names_tests;
#[cfg(test)]
mod airplane_tests;
#[cfg(test)]
mod known_value_tests;
#[cfg(test)]
mod tool_dispatch_tests;
#[cfg(test)]
mod saved_key_tests;
#[cfg(test)]
pub(crate) mod limits_tests;
#[cfg(test)]
mod prefix_tests;
#[cfg(test)]
mod privacy_gate_tests;
#[cfg(test)]
mod send_gates_tests;

use anyhow::{anyhow, Result};
use keychain::{default_keychain_backend, KeychainBackend, SaveNotAnswered, KEYCHAIN_SERVICE_NAME};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};
use tokio::runtime::{Handle, RuntimeFlavor};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String, // system | user | assistant
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerationRequest {
    pub provider: String, // local_builtin | ollama | llamacpp | lmstudio | vllm | claude | gemini
    pub model_id: String,
    pub endpoint: Option<String>,
    pub privacy_class: String, // local_only | fleet | self_hosted | api_ok
    pub explanation_level: String, // Simple | Standard | Technical | Expert
    pub messages: Vec<ChatMessage>,
    pub temperature: f32,
    pub max_tokens: u32,
    pub context_limit: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GenerationMetrics {
    /// All prompt tokens, including cache reads and cache writes (#68).
    pub input_tokens: i64,
    pub output_tokens: i64,
    /// Prompt tokens read from the provider's cache.
    pub cached_tokens: i64,
    /// Prompt tokens written to the provider's cache (Claude, some OpenRouter models).
    #[serde(default)]
    pub cache_write_tokens: i64,
    /// False when the provider did not report cache usage: show "not reported", not 0 %.
    #[serde(default)]
    pub cache_reported: bool,
    /// Session chat only: did this request keep the previous request's prefix?
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<prefix::PrefixReport>,
    pub ttft_ms: f64,
    /// measured | upper_bound_full_response | estimated — TTFT is only
    /// "measured" with streaming; non-streaming calls report the full
    /// response time as an upper bound, never a fabricated fraction.
    #[serde(default)]
    pub ttft_source: String,
    pub cold_load_ms: f64,
    /// Output tokens over the whole wait for the reply.
    pub tok_per_sec: f64,
    /// whole_reply | estimated (the token count itself is an estimate).
    #[serde(default)]
    pub tok_per_sec_source: String,
    /// The engine's own figures, beside `tok_per_sec` (#145). Only from an
    /// engine of the owner's that reports them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_timings: Option<engine_timings::EngineTimings>,
    pub cache_hit_rate: f64,
    pub context_used: i64,
    pub context_limit: i64,
    pub est_cost_usd: f64,
    pub cost_source: String, // reported | estimated
    pub residency: String,   // Local | Fleet | Self-hosted | Third-party API
    pub warm_start: bool,
    /// True only when the provider reported both prompt and output token
    /// counts. Spend settlement keeps the full reservation when false (#71).
    #[serde(default)]
    pub usage_reported: bool,
    /// The model the provider says answered (#48), cleaned. `None`: it did
    /// not say. Never filled in from the name that was asked for.
    #[serde(default)]
    pub model_answered: Option<String>,
    /// The provider says the length limit cut this reply off.
    #[serde(default)]
    pub cut_off: bool,
}

/// What the owner is told after a refusal. TOOL never picks another model by
/// itself.
pub const DECLINE_ADVICE: &str =
    "Nothing was sent to another model. Rephrase it, or choose another model and send again.";

/// Added in a chat, where the declined message stays in the history.
pub const DECLINE_STAYS: &str =
    "Your message stays in this chat, so it may be declined again while it is part of the chat.";

/// The longest refusal category kept, in characters.
const CATEGORY_CHARS: usize = 40;

/// The provider declined the request (#48). It is an error, so a caller that
/// does nothing special stores no reply. `Display` leaves out the provider's
/// explanation, so logging the error cannot record it.
#[derive(Debug, Clone)]
pub struct Declined {
    pub provider: String,
    pub model_asked: String,
    /// The provider's own label, cleaned. `None`: it gave none.
    pub category: Option<String>,
    /// The provider's own words, bounded and scrubbed. For display only.
    pub explanation: Option<String>,
    /// Part of a reply had been produced. It is dropped.
    pub output_started: bool,
    /// Usage and cost. The partial text is not kept anywhere.
    pub metrics: GenerationMetrics,
}

pub(crate) fn provider_title(provider: &str) -> &str {
    match provider {
        "claude" => "Claude",
        "gemini" => "Gemini",
        "openai" => "OpenAI",
        "openrouter" => "OpenRouter",
        "opencode" => "OpenCode",
        "deepseek" => "DeepSeek",
        "minimax" => "MiniMax",
        "qwen" => "Qwen",
        "bedrock" => "Amazon Bedrock",
        "azure_foundry" => "Azure AI Foundry",
        "databricks" => "Databricks",
        "openai_compat" => "The custom provider",
        _ => "The model engine",
    }
}

/// A provider's words as shown: line breaks and tabs become spaces, and
/// characters that do not show but change what is read are dropped.
fn shown_plain(raw: &str) -> String {
    raw.chars()
        .map(|c| if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c })
        .filter(|c| !matches!(c, '\u{2028}' | '\u{2029}') && !crate::pr_feedback::classify::is_hidden(*c))
        .collect()
}

/// The refusal categories a log line may name: the values in the vendors'
/// documents (read 2026-12-23), and the two TOOL sets itself.
const LOGGED_CATEGORIES: &[&str] = &[
    // Claude `stop_details.category`.
    "cyber", "cryptanalysis", "bio", "frontier_llm", "reasoning_extraction", "general_harms",
    // Gemini `blockReason` and `finishReason`.
    "safety", "other", "blocklist", "prohibited_content", "image_safety", "recitation", "language", "spii",
    "image_prohibited_content", "image_recitation", "escalation", "pup_limited_disabled",
    // Not confirmed: absent from the generateContent page read.
    "model_armor",
    // TOOL's own, for OpenAI-compatible replies.
    "refusal", "content_filter",
];

fn log_category(category: Option<&str>) -> &'static str {
    let Some(category) = category else {
        return "none";
    };
    LOGGED_CATEGORIES.iter().find(|known| **known == category).copied().unwrap_or("other")
}

/// A refusal category as it may be stored: unknown values are fine, but only
/// short plain labels.
fn clean_category(raw: &str) -> Option<String> {
    let (s, _) = crate::egress::redact_secrets_and_pii(raw);
    let s: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .take(CATEGORY_CHARS)
        .collect::<String>()
        .to_ascii_lowercase();
    (!s.is_empty()).then_some(s)
}

impl std::fmt::Display for Declined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} declined this request. {}", provider_title(&self.provider), DECLINE_ADVICE)
    }
}

impl std::error::Error for Declined {}

impl Declined {
    /// The text a person reads: the fixed sentences, then the provider's
    /// explanation marked as theirs.
    pub fn message(&self) -> String {
        match &self.explanation {
            Some(why) => format!("{self} {}'s explanation: \"{why}\"", provider_title(&self.provider)),
            None => self.to_string(),
        }
    }

    /// `message` for a chat, where the declined message stays.
    pub fn chat_message(&self) -> String {
        format!("{} {}", self.message(), DECLINE_STAYS)
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "provider": self.provider,
            "category": self.category,
            "explanation": self.explanation,
            "output_started": self.output_started,
            "model_answered": self.metrics.model_answered,
        })
    }

    /// The usage-ledger row for this call.
    pub fn usage_record(&self, session_id: &str) -> crate::db::UsageRecord {
        let m = &self.metrics;
        crate::db::UsageRecord {
            id: uuid::Uuid::new_v4().to_string(),
            session_id: session_id.to_string(),
            provider: self.provider.clone(),
            model_id: m.model_answered.clone().unwrap_or_else(|| self.model_asked.clone()),
            residency: m.residency.clone(),
            input_tokens: m.input_tokens,
            output_tokens: m.output_tokens,
            cached_tokens: m.cached_tokens,
            ttft_ms: m.ttft_ms,
            cold_load_ms: m.cold_load_ms,
            tok_per_sec: m.tok_per_sec,
            cache_hit_rate: m.cache_hit_rate,
            context_used: m.context_used,
            context_limit: m.context_limit,
            est_cost_usd: m.est_cost_usd,
            cost_source: m.cost_source.clone(),
            created_at: chrono::Utc::now().to_rfc3339(),
            cache: crate::db::UsageCacheFields::from_metrics(m),
        }
    }
}

/// Apply what the provider said about why it stopped: a refusal becomes the
/// `Declined` error (dropping the text and reasoning), a length limit marks
/// the reply.
pub fn finish_call(
    req: &GenerationRequest,
    mut outcome: CompletionOutcome,
    stop: replay::Stop,
    output_started: bool,
    api_key: &str,
) -> Result<CompletionOutcome> {
    match stop {
        replay::Stop::Complete => {}
        replay::Stop::CutOff => outcome.response.metrics.cut_off = true,
        replay::Stop::Declined { category, explanation } => {
            return Err(Declined {
                provider: req.provider.clone(),
                model_asked: req.model_id.clone(),
                category: category.as_deref().map(shown_plain).as_deref().and_then(clean_category),
                explanation: explanation.map(|e| shown_plain(&scrub_upstream_error(&e, api_key))),
                output_started,
                metrics: outcome.response.metrics,
            }
            .into());
        }
    }
    Ok(outcome)
}

/// The model a reply names, cleaned, or nothing.
pub fn reported_model(v: &serde_json::Value) -> Option<String> {
    v.as_str().and_then(crate::trace_log::clean_model)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerationResponse {
    pub text: String,
    pub metrics: GenerationMetrics,
    pub model_used: String,
    pub provider_used: String,
}

/// OS-keychain-backed BYOK secret vault with clearly-labeled memory-only fallback.
/// Secrets are never written to logs, debug output, or plaintext config/DB files.
#[derive(Clone)]
pub struct SecretVault {
    keys: Arc<RwLock<HashMap<String, String>>>,
    backend: Arc<dyn KeychainBackend>,
    /// Held while a key is saved or removed, so that a look for one and the
    /// save that follows are one step.
    write: Arc<Mutex<()>>,
    /// Raised for every key set, replaced or removed, once the store is done and
    /// while `keys` is held for writing, so that a read of the store can tell it
    /// was overtaken. What was read before that is overwritten or removed.
    changes: Arc<AtomicU64>,
    /// Where the names of saved keys are noted, see `saved_names`.
    notes: Option<crate::db::Database>,
    /// Names the key store has said it has no key for, since the start.
    none_there: Arc<RwLock<HashSet<String>>>,
    /// The locks of the notes and of the look, see `saved_names`.
    noting: Arc<saved_names::Noting>,
}

/// What the owner is told when a saved key could not be removed.
const KEY_NOT_REMOVED: &str =
    "The key could not be removed from this computer's key store. It is still saved there.";

/// What the owner is told when a new key was not stored: what became of the one
/// it replaces.
const EARLIER_KEY_REMOVED: &str = "The earlier key was removed from this computer's key store.";
const EARLIER_KEY_STAYS: &str =
    "The earlier key is still saved in this computer's key store, and will be used after a restart.";
const EARLIER_KEY_UNCHECKED: &str = "The key store could not be checked for an earlier key. If one is saved there, it will be used after a restart.";

/// What came of saving a key.
pub struct Saved {
    /// The system's key store kept it, so that it is there after a restart.
    pub kept: bool,
    /// What to tell the owner of a key saved earlier.
    pub earlier: Option<&'static str>,
}

/// How often a read of the key store starts over when keys changed during it.
const READ_ATTEMPTS: usize = 3;

impl std::fmt::Debug for SecretVault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let providers: Vec<String> = self.keys.read().unwrap().keys().cloned().collect();
        f.debug_struct("SecretVault")
            .field("backend", &self.backend.label())
            .field("persistent", &self.backend.is_persistent())
            .field("configured_providers", &providers)
            .field("keys", &"[REDACTED]")
            .finish()
    }
}

impl Default for SecretVault {
    fn default() -> Self {
        Self::with_backend(default_keychain_backend())
    }
}

impl SecretVault {
    /// Construct a `SecretVault` backed by a specific `KeychainBackend` (used for OS keychain or mocked tests).
    pub fn with_backend(backend: Arc<dyn KeychainBackend>) -> Self {
        Self {
            keys: Arc::new(RwLock::new(HashMap::new())),
            backend,
            write: Arc::default(),
            changes: Arc::default(),
            notes: None,
            none_there: Arc::default(),
            noting: Arc::default(),
        }
    }

    /// Honest label of where BYOK keys are stored (e.g. `windows_credential_manager`, `macos_keychain`,
    /// `linux_secret_service`, or `memory_only_fallback`).
    pub fn storage_backend_label(&self) -> &'static str {
        self.backend.label()
    }

    pub fn is_keychain_persistent(&self) -> bool {
        self.backend.is_persistent()
    }

    /// A saved key is made known to the gateway, so that it is marked in what a
    /// model is sent. It stays known until the gateway restarts, also after it
    /// is changed or removed, since copies of it may still be around.
    ///
    /// Where the system's key store does not keep the key, one saved there
    /// earlier is removed, so that it does not come back after a restart.
    pub fn save(&self, provider: &str, key: String) -> Saved {
        let _one_at_a_time = self.one_writer();
        self.save_key(provider, key, true)
    }

    /// `save`, for a test that only asks whether the key was kept.
    #[cfg(test)]
    pub fn set_key(&self, provider: &str, key: String) -> bool {
        self.save(provider, key).kept
    }

    /// Saves `key` only where the provider has none: not in memory, in the
    /// system's key store or in the environment. `None` when one is there.
    /// An error when the key store could not be read; nothing is saved then.
    /// Otherwise what `set_key` says.
    pub fn set_key_if_absent(&self, provider: &str, key: String) -> Result<Option<bool>> {
        let _one_at_a_time = self.one_writer();
        if self.keys.read().unwrap().contains_key(provider) || environment_key(provider).is_some() {
            return Ok(None);
        }
        let stored = self.read_store(provider)?;
        if stored.is_some_and(|k| !k.trim().is_empty()) {
            self.note(self.keys.write().unwrap(), provider, true);
            return Ok(None);
        }
        // None is there to be replaced, so the store is not asked about one.
        Ok(Some(self.save_key(provider, key, false).kept))
    }

    /// Removes a saved key. An error, and the key stays as it was, where the
    /// system's key store says it would not remove it and may be read from
    /// again. A store that says nothing counts as having removed it, and the
    /// Linux Secret Service says nothing for a locked key whose unlock dialog
    /// was closed: that key stays there.
    pub fn remove_key(&self, provider: &str) -> Result<()> {
        let _one_at_a_time = self.one_writer();
        self.delete_from_store(provider)?;
        self.forget(provider, true);
        Ok(())
    }

    fn one_writer(&self) -> MutexGuard<'_, ()> {
        // The writer before may be waiting for the key store. Nothing is
        // behind the lock that a panic could leave half done.
        at_the_key_store(|| self.write.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }

    /// Every call to the key store goes through these three.
    fn read_store(&self, provider: &str) -> Result<Option<String>> {
        at_the_key_store(|| self.backend.get_secret(KEYCHAIN_SERVICE_NAME, provider))
    }

    fn write_store(&self, provider: &str, key: &str) -> Result<()> {
        at_the_key_store(|| self.backend.set_secret(KEYCHAIN_SERVICE_NAME, provider, key))
    }

    fn remove_from_store(&self, provider: &str) -> Result<()> {
        at_the_key_store(|| self.backend.delete_secret(KEYCHAIN_SERVICE_NAME, provider))
    }

    fn save_key(&self, provider: &str, key: String, may_replace: bool) -> Saved {
        // A pasted space or line end is no part of a key, and a store reads a
        // key back without it.
        let key = key.trim().to_string();
        // Before it goes anywhere.
        crate::sandbox::register_secret_value(&key);
        if key.is_empty() {
            // Forgotten here either way. A refusal is logged; `remove_key`
            // is for a caller that answers to it.
            let gone = self.delete_from_store(provider).is_ok();
            self.forget(provider, gone);
            return Saved { kept: false, earlier: None };
        }
        // `keys` is not held while the store works: it can take long, and
        // other keys are read meanwhile. The caller is the one writer.
        let stored = self.write_store(provider, &key);
        let mut saved = Saved {
            kept: stored.is_ok() && self.backend.is_persistent(),
            earlier: None,
        };
        if let Err(e) = &stored {
            tracing::warn!(provider = %provider, backend = %self.backend.label(), error = %e, "Failed to persist key in keychain backend; keeping in memory only");
            if may_replace && self.backend.is_persistent() {
                if e.is::<SaveNotAnswered>() {
                    saved.earlier = Some(EARLIER_KEY_UNCHECKED);
                } else {
                    saved = self.remove_replaced(provider, &key);
                }
            }
        }
        let mut map = self.keys.write().unwrap();
        self.changes.fetch_add(1, SeqCst);
        map.insert(provider.to_string(), key);
        self.set_unkept(provider, !saved.kept);
        // Where the save failed and an earlier key may be there, the note stays
        // as it was.
        if saved.kept {
            self.note(map, provider, true);
        } else if self.backend.is_persistent() && matches!(saved.earlier, None | Some(EARLIER_KEY_REMOVED)) {
            self.note(map, provider, false);
        }
        saved
    }

    /// Removes the key `new` replaces from the store, which did not take `new`.
    fn remove_replaced(&self, provider: &str, new: &str) -> Saved {
        let (kept, earlier) = match self.read_store(provider) {
            // The same key saved again is there already.
            Ok(Some(old)) if old.trim() == new => (true, None),
            Ok(Some(old)) if !old.trim().is_empty() => match self.delete_from_store(provider) {
                Ok(()) => (false, Some(EARLIER_KEY_REMOVED)),
                Err(_) => (false, Some(EARLIER_KEY_STAYS)),
            },
            Ok(_) => (false, None),
            Err(_) => (false, Some(EARLIER_KEY_UNCHECKED)),
        };
        Saved { kept, earlier }
    }

    fn delete_from_store(&self, provider: &str) -> Result<()> {
        if let Err(e) = self.remove_from_store(provider) {
            tracing::warn!(provider = %provider, backend = %self.backend.label(), error = %e, "Failed to delete key from keychain backend");
            // Where the store says it has none, none can be read from it again.
            if !matches!(self.read_store(provider), Ok(None)) {
                return Err(anyhow!(KEY_NOT_REMOVED));
            }
        }
        Ok(())
    }

    /// Forgets the key in memory; `gone` when the store has none either.
    fn forget(&self, provider: &str, gone: bool) {
        let mut map = self.keys.write().unwrap();
        self.changes.fetch_add(1, SeqCst);
        map.remove(provider);
        self.set_unkept(provider, false);
        if gone {
            self.note(map, provider, false);
        }
    }

    /// The key the owner stored (in memory or the keychain), never one from
    /// the environment.
    pub fn stored_key(&self, provider: &str) -> Option<String> {
        // The store is read with no lock held, so that a slow one holds up
        // nobody else.
        for _ in 0..READ_ATTEMPTS {
            // Noted while no writer is at work.
            let before = {
                let map = self.keys.read().unwrap();
                if let Some(k) = map.get(provider) {
                    return Some(k.clone());
                }
                self.changes.load(SeqCst)
            };
            let read = self
                .read_store(provider)
                .map(|key| key.filter(|k| !k.trim().is_empty()));
            if let Ok(Some(k)) = &read {
                // Known from its first read on. Where a read can make the
                // system ask the owner, nothing is read by itself.
                crate::sandbox::register_secret_value(k.trim());
            }
            let mut map = self.keys.write().unwrap();
            if self.changes.load(SeqCst) == before {
                // A failed read says nothing of what is saved.
                let Ok(key) = read else { return None };
                if let Some(k) = &key {
                    map.insert(provider.to_string(), k.clone());
                }
                self.note(map, provider, key.is_some());
                return key;
            }
        }
        // What was read may have been removed meanwhile, so it is not used.
        self.keys.read().unwrap().get(provider).cloned()
    }
    pub fn get_key(&self, provider: &str) -> Option<String> {
        self.stored_key(provider).or_else(|| environment_key(provider))
    }

    pub fn configured_providers(&self) -> Vec<String> {
        self.keys.read().unwrap().keys().cloned().collect()
    }
}

/// Runs a call to the key store, or a wait for the one that is at it, either of
/// which can take long, a password dialog for one. On a runtime with more
/// threads than this one, the other work of this thread is handed on first, so
/// that other requests are answered meanwhile.
fn at_the_key_store<T>(call: impl FnOnce() -> T) -> T {
    match Handle::try_current().map(|runtime| runtime.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(call),
        // `block_in_place` panics on a runtime of one thread.
        _ => call(),
    }
}

/// The provider's key from the environment.
fn environment_key(provider: &str) -> Option<String> {
    match provider {
        "claude" => std::env::var("ANTHROPIC_API_KEY").ok(),
        "gemini" => std::env::var("GEMINI_API_KEY_V2")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| std::env::var("GEMINI_API_KEY").ok())
            .or_else(|| std::env::var("GOOGLE_API_KEY").ok()),
        "openai" => std::env::var("OPENAI_API_KEY").ok(),
        "openrouter" => std::env::var("OPENROUTER_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("OPENCODE_API_KEY_RAW")
                    .ok()
                    .filter(|s| s.trim().starts_with("sk-or-v1-"))
            }),
        "opencode" => std::env::var("OPENCODE_API_KEY_RAW")
            .ok()
            .filter(|s| !s.trim().is_empty() && !s.trim().starts_with("sk-or-v1-"))
            .or_else(|| {
                std::env::var("OPENCODE_API_KEY_V3")
                    .ok()
                    .filter(|s| !s.trim().is_empty() && !s.trim().starts_with("sk-or-v1-"))
            })
            .or_else(|| {
                std::env::var("OPENCODE_API_KEY_V2")
                    .ok()
                    .filter(|s| !s.trim().is_empty() && !s.trim().starts_with("sk-or-v1-"))
            })
            .or_else(|| {
                std::env::var("OPENCODE_API_KEY")
                    .ok()
                    .filter(|s| !s.trim().is_empty() && !s.trim().starts_with("sk-or-v1-"))
            }),
        "deepseek" => std::env::var("DEEPSEEK_API_KEY").ok(),
        "minimax" => std::env::var("MINIMAX_API_KEY").ok(),
        "qwen" => std::env::var("DASHSCOPE_API_KEY")
            .ok()
            .or_else(|| std::env::var("QWEN_API_KEY").ok()),
        "bedrock" => std::env::var("AWS_BEARER_TOKEN_BEDROCK")
            .ok()
            .or_else(|| std::env::var("BEDROCK_API_KEY").ok()),
        "azure_foundry" => std::env::var("AZURE_AI_FOUNDRY_API_KEY")
            .ok()
            .or_else(|| std::env::var("AZURE_OPENAI_API_KEY").ok()),
        "databricks" => std::env::var("DATABRICKS_TOKEN").ok(),
        "openai_compat" => std::env::var("CUSTOM_OPENAI_API_KEY").ok(),
        _ => None,
    }
    .filter(|s| !s.trim().is_empty())
}

pub fn is_third_party_api(provider: &str) -> bool {
    matches!(
        provider,
        "claude"
            | "gemini"
            | "openai"
            | "openrouter"
            | "opencode"
            | "deepseek"
            | "minimax"
            | "qwen"
            | "bedrock"
            | "azure_foundry"
            | "databricks"
            | "openai_compat"
    )
}

/// Shared persistent HTTP/2 keep-alive client reused across all provider calls.
/// Eliminates per-turn DNS + TCP + TLS handshakes (-150ms to -400ms latency per turn).
fn shared_http_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            // The vendors' own addresses: always outside this computer.
            .connect_timeout(net::waits().connect)
            // Requests to model providers don't follow redirects.
            .redirect(reqwest::redirect::Policy::none())
            .tcp_keepalive(Some(Duration::from_secs(60)))
            .pool_idle_timeout(Some(Duration::from_secs(90)))
            .pool_max_idle_per_host(16)
            .build()
            .expect("failed to build shared HTTP client")
    })
}

/// HTTP client for every user-supplied endpoint (local engines, LAN or
/// remote `openai_compat`, and any vendor base URL the user overrode). No
/// proxy, environment or system (HTTP_PROXY would carry Local Only data off
/// the machine and see the BYOK key), and no redirects (a 30x would send the
/// body and key to a host `validate_endpoint` never checked). Build failure
/// is an error; there is no fallback client.
pub fn endpoint_http_client(timeout: Duration) -> Result<reqwest::Client> {
    build_endpoint_client(endpoint_client_builder(timeout))
}

/// The rules every client for such an endpoint keeps, `net::Route` included.
fn endpoint_client_builder(timeout: Duration) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder()
        .connect_timeout(net::waits().connect)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    if timeout == net::NO_TOTAL {
        builder
    } else {
        builder.timeout(timeout)
    }
}

fn build_endpoint_client(builder: reqwest::ClientBuilder) -> Result<reqwest::Client> {
    builder.build().map_err(|e| anyhow!("Could not set up the HTTP client: {}", e.without_url()))
}

pub const OPENAI_BASE: &str = "https://api.openai.com/v1";
pub const OPENROUTER_BASE: &str = "https://openrouter.ai/api/v1";
pub const OPENCODE_BASE: &str = "https://opencode.ai/zen/v1";
pub const DEEPSEEK_BASE: &str = "https://api.deepseek.com/v1";
pub const MINIMAX_BASE: &str = "https://api.minimax.io/v1";
pub const QWEN_BASE: &str = "https://dashscope-intl.aliyuncs.com/compatible-mode/v1";
pub const BEDROCK_BASE: &str = "https://bedrock-runtime.us-east-1.amazonaws.com/openai/v1";
pub const AZURE_FOUNDRY_BASE: &str = "https://models.inference.ai.azure.com";
pub const DATABRICKS_BASE: &str = "https://adb-gateway.azuredatabricks.net/serving-endpoints";

/// Only these fixed vendor URLs use `shared_http_client` (which keeps the
/// system proxy and follows no redirect either). Any other base URL came from
/// the user and gets `net::Route::client`.
pub fn is_fixed_vendor_base(base_url: &str) -> bool {
    matches!(
        base_url,
        OPENAI_BASE
            | OPENROUTER_BASE
            | OPENCODE_BASE
            | DEEPSEEK_BASE
            | MINIMAX_BASE
            | QWEN_BASE
            | BEDROCK_BASE
            | AZURE_FOUNDRY_BASE
            | DATABRICKS_BASE
    )
}

/// Upstream error text is shown to the user and kept in the audit log. A
/// provider (or a hostile endpoint) can echo the request back, including
/// the Authorization header: remove the key, any `Bearer` token, anything
/// the egress redactor recognizes, and cap the length.
pub fn scrub_upstream_error(msg: &str, api_key: &str) -> String {
    let mut s = msg.to_string();
    let key = api_key.trim();
    if !key.is_empty() {
        s = s.replace(key, "[REDACTED]");
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(i) = rest.to_ascii_lowercase().find("bearer ") {
        out.push_str(&rest[..i + 7]);
        let after = &rest[i + 7..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';'))
            .unwrap_or(after.len());
        if end > 0 {
            out.push_str("[REDACTED]");
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    let (red, _) = crate::egress::redact_secrets_and_pii(&out);
    red.chars().take(300).collect()
}

/// Plain-language adaptive-depth system prompt prefix (stable prefix first for KV/prompt cache hits).
pub fn explanation_system_prompt(level: &str) -> &'static str {
    match level {
        "Simple" => "You are a helpful AI assistant. Explain in plain, everyday language (Gemini-style clarity): start with a 1-2 sentence TL;DR, use short sentences, define any technical term inline the first time it appears, and give a concrete example when helpful.",
        "Standard" => "You are a clear, direct AI assistant. Give the answer first, then the rationale and steps. Define domain jargon briefly inline.",
        "Technical" => "You are a precise technical AI assistant. Include exact specifications, formulas, tradeoffs, and code where relevant.",
        "Expert" => "You are an expert AI assistant. Provide full technical precision, edge cases, uncertainty bounds, and primary source references.",
        _ => "You are a clear, helpful AI assistant. Use plain language first and progressive disclosure for technical details.",
    }
}

/// The level name under which none of TOOL's own system prompt is sent, for
/// the Eval arena's comparison with and without it. It is drawn at random in
/// each process, so a request cannot write it; only code here can ask for it.
/// Not for calls with tools.
pub(crate) fn no_tool_prompt_level() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| format!("no-tool-prompt-{}", uuid::Uuid::new_v4().simple()))
}

/// TOOL's system prompt as a request of this level carries it, or `None`
/// where it carries none.
pub(crate) fn tool_prompt(level: &str) -> Option<&'static str> {
    (level != no_tool_prompt_level()).then(|| explanation_system_prompt(level))
}

/// Approximate token count (4 chars ~ 1 token) when provider doesn't return an exact count.
pub fn approx_tokens(text: &str) -> i64 {
    ((text.len() as f64) / 3.8).ceil().max(1.0) as i64
}


/// Host classification for endpoint validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostClass {
    Loopback,
    PrivateLan,
    Mesh, // CGNAT 100.64/10 (Tailscale/Headscale-style mesh addressing)
    Metadata, // cloud metadata / link-local: ALWAYS blocked
    /// Not a usable destination: unspecified (0.0.0.0/8, ::), multicast,
    /// broadcast, reserved, or a translated IPv6 address (NAT64, 6to4,
    /// Teredo, IPv4-compatible) that does not plainly name a public host.
    /// ALWAYS blocked.
    Unusable,
    Public,
    LocalName, // localhost / *.localhost / *.local (mDNS)
    UnknownName,
}

/// AWS IMDS over IPv6 (fd00:ec2::254), compared as an address, so every
/// spelling (`fd00:0ec2:0:0:0:0:0:254`, upper case, ...) matches.
const AWS_IMDS_V6: std::net::Ipv6Addr = std::net::Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

/// GCP metadata over IPv6 (fd20:ce::254; `metadata.google.internal` resolves to
/// it on IPv6), compared as an address like `AWS_IMDS_V6`.
const GCP_IMDS_V6: std::net::Ipv6Addr = std::net::Ipv6Addr::new(0xfd20, 0x00ce, 0, 0, 0, 0, 0, 0x0254);

/// Classify a host the way the sending client will connect to it. Addresses
/// are parsed (never string-matched): a bracketed or bare IPv6, dotted IPv4,
/// and the numeric IPv4 forms reqwest's URL parser accepts (`0xa9fea9fe`,
/// `2852039166`, `0251.0376.0251.0376`) all normalize first. Names are
/// lowercased and IDNA-normalized by the same parser; trailing dots are the
/// same DNS name.
pub fn classify_host(host: &str) -> HostClass {
    let h = host.trim();
    let bare = h.strip_prefix('[').and_then(|x| x.strip_suffix(']')).unwrap_or(h);
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        return classify_ip(ip);
    }
    // Anything that would change the authority if put in a URL is not a host.
    if h.is_empty()
        || h.contains(|c: char| matches!(c, '/' | '\\' | '?' | '#' | '@') || c.is_whitespace() || c.is_control())
    {
        return HostClass::UnknownName;
    }
    let Some(normalized) = reqwest::Url::parse(&format!("http://{}/", h))
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
    else {
        return HostClass::UnknownName;
    };
    let n = normalized.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = n.parse::<std::net::IpAddr>() {
        return classify_ip(ip);
    }
    classify_name(n)
}

fn classify_name(name: &str) -> HostClass {
    let n = name.trim_end_matches('.').to_ascii_lowercase();
    if n.is_empty() {
        return HostClass::Unusable;
    }
    if n == "localhost" || n.ends_with(".localhost") || n.ends_with(".local") {
        return HostClass::LocalName;
    }
    if matches!(
        n.as_str(),
        "metadata.google.internal" | "metadata.goog" | "metadata" | "instance-data" | "instance-data.ec2.internal"
    ) {
        return HostClass::Metadata;
    }
    HostClass::UnknownName
}

/// Classify an address. Public under translation (NAT64 / 6to4 / IPv4-
/// compatible) only when the embedded IPv4 is public; embedded metadata stays
/// metadata; anything else embedded is `Unusable` (fail closed).
pub fn classify_ip(ip: std::net::IpAddr) -> HostClass {
    match ip {
        std::net::IpAddr::V4(v4) => classify_v4(v4),
        std::net::IpAddr::V6(v6) => classify_v6(v6),
    }
}

fn classify_v4(ip: std::net::Ipv4Addr) -> HostClass {
    let o = ip.octets();
    if o[0] == 0 {
        return HostClass::Unusable; // 0.0.0.0/8 "this network"; 0.0.0.0 reaches loopback on Linux/macOS
    }
    if ip.is_loopback() {
        return HostClass::Loopback;
    }
    if ip.is_link_local() || o == [100, 100, 100, 200] {
        return HostClass::Metadata;
    }
    if ip.is_private() {
        return HostClass::PrivateLan;
    }
    if o[0] == 100 && (o[1] & 0xc0) == 64 {
        return HostClass::Mesh;
    }
    if o[0] >= 224 {
        return HostClass::Unusable; // multicast, reserved, broadcast
    }
    HostClass::Public
}

fn embedded_v4(v4: std::net::Ipv4Addr) -> HostClass {
    match classify_v4(v4) {
        HostClass::Public => HostClass::Public,
        HostClass::Metadata => HostClass::Metadata,
        _ => HostClass::Unusable,
    }
}

fn classify_v6(ip: std::net::Ipv6Addr) -> HostClass {
    let s = ip.segments();
    let low_v4 = || std::net::Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
    if ip.is_unspecified() {
        return HostClass::Unusable;
    }
    if ip.is_loopback() {
        return HostClass::Loopback;
    }
    if ip == AWS_IMDS_V6 || ip == GCP_IMDS_V6 {
        return HostClass::Metadata;
    }
    // IPv4-mapped (::ffff:a.b.c.d): the socket connects to that IPv4 address.
    if let Some(v4) = ip.to_ipv4_mapped() {
        return classify_v4(v4);
    }
    // IPv4-compatible (::a.b.c.d, deprecated).
    if s[..6].iter().all(|&x| x == 0) {
        return embedded_v4(low_v4());
    }
    // NAT64 well-known prefix 64:ff9b::/96 (RFC 6052).
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6].iter().all(|&x| x == 0) {
        return embedded_v4(low_v4());
    }
    // Local-use NAT64 64:ff9b:1::/48 (RFC 8215) and any other 64:ff9b::/32
    // layout: the embedding depends on the operator's prefix length.
    if s[0] == 0x64 && s[1] == 0xff9b {
        return HostClass::Unusable;
    }
    // 6to4 2002:AABB:CCDD::/48 embeds IPv4 AA.BB.CC.DD.
    if s[0] == 0x2002 {
        return embedded_v4(std::net::Ipv4Addr::new((s[1] >> 8) as u8, s[1] as u8, (s[2] >> 8) as u8, s[2] as u8));
    }
    // Teredo 2001::/32 (embedded addresses are obfuscated).
    if s[0] == 0x2001 && s[1] == 0 {
        return HostClass::Unusable;
    }
    if (s[0] & 0xff00) == 0xff00 {
        return HostClass::Unusable; // multicast
    }
    if (s[0] & 0xffc0) == 0xfe80 {
        return HostClass::Metadata; // link-local
    }
    if (s[0] & 0xffc0) == 0xfec0 || (s[0] & 0xfe00) == 0xfc00 {
        return HostClass::PrivateLan; // site-local (deprecated) / ULA
    }
    HostClass::Public
}

/// What an endpoint may be shown as in errors, logs and audit: scheme, host
/// and port only. Never userinfo, path, query or fragment (any of them can
/// carry a key), and nothing at all when it does not parse.
pub fn endpoint_for_display(url: &str) -> String {
    match reqwest::Url::parse(url.trim()) {
        Ok(u) if u.host_str().is_some_and(|h| !h.is_empty()) => {
            let host = u.host_str().unwrap_or_default();
            match u.port() {
                Some(p) => format!("{}://{}:{}", u.scheme(), host, p),
                None => format!("{}://{}", u.scheme(), host),
            }
        }
        _ => "(endpoint not shown)".to_string(),
    }
}

/// The authority as typed: the text after a literal `{scheme}://` (any case)
/// up to the first '/'. `None` when the input does not start that way or a
/// third slash or a backslash follows (`http:///@host`, `http:/@host`): the
/// URL parser skips those, so the typed text and the parsed host would
/// differ. Used to refuse any '@' (credentials, even empty: `http://@host`).
fn raw_authority<'a>(url: &'a str, scheme: &str) -> Option<&'a str> {
    let prefix_len = scheme.len() + 3;
    let prefix = url.get(..prefix_len)?;
    if !prefix.eq_ignore_ascii_case(&format!("{}://", scheme)) {
        return None;
    }
    let rest = &url[prefix_len..];
    if rest.starts_with('/') || rest.starts_with('\\') {
        return None;
    }
    Some(rest.split('/').next().unwrap_or(""))
}

/// Parse an endpoint the way `validate_endpoint` accepts it: refuses '?',
/// '#', '\', whitespace, control characters, any '@' before the host, and
/// schemes other than http(s). The returned URL has a non-empty host.
/// Errors show the endpoint only as `endpoint_for_display`.
pub fn parse_endpoint(url: &str) -> Result<reqwest::Url> {
    let shown = endpoint_for_display(url);
    // The host is taken from the parser reqwest sends with. Characters that
    // parser treats as authority ends or silently drops are refused outright,
    // so the string a user sees and the host data goes to cannot differ.
    if url.contains(|c: char| matches!(c, '?' | '#' | '\\') || c.is_whitespace() || c.is_control()) {
        return Err(anyhow!(
            "Endpoint {} must not contain '?', '#', '\\', spaces or control characters.",
            shown
        ));
    }
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| anyhow!("Endpoint {} must be an http(s) URL.", shown))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(anyhow!("Endpoint {} must use http or https.", shown));
    }
    // Any '@' in the authority, even with nothing before it (http://@host,
    // http://:@host): the parser drops empty userinfo, so check the raw text.
    // The text must start with exactly `{scheme}://`, so the raw authority is
    // the one the parser used.
    let scheme = parsed.scheme();
    let Some(authority) = raw_authority(url, scheme) else {
        return Err(anyhow!("Endpoint {} must start with {}:// followed by the host.", shown, scheme));
    };
    if authority.contains('@') || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(anyhow!(
            "Endpoint {} must not contain a user name, password or '@' before the host.",
            shown
        ));
    }
    if parsed.host_str().map_or(true, str::is_empty) {
        return Err(anyhow!("Endpoint {} has no host.", shown));
    }
    Ok(parsed)
}

/// Validate a provider endpoint URL before any data is sent to it.
/// - Cloud-metadata / link-local and unusable destinations are always blocked (SSRF).
/// - With `local_only`, the host must be this computer.
/// - Known third-party providers must use https to a public host (an endpoint
///   override pointing at loopback/LAN would leak the BYOK key inward).
/// Custom OpenAI-compatible endpoints may be LAN/self-hosted (still never metadata).
/// Error messages show the endpoint only as `endpoint_for_display`.
pub fn validate_endpoint(provider: &str, url: &str, local_only: bool) -> Result<()> {
    let parsed = parse_endpoint(url)?;
    let scheme = parsed.scheme();
    let host = parsed.host_str().unwrap_or_default();
    let class = classify_host(host);
    if class == HostClass::Metadata {
        return Err(anyhow!(
            "Blocked: endpoint host '{}' is a cloud-metadata/link-local address.",
            host
        ));
    }
    if class == HostClass::Unusable {
        let hint = if host == "0.0.0.0" { " Use 127.0.0.1 instead." } else { "" };
        return Err(anyhow!(
            "Blocked: endpoint host '{}' is not a usable destination (unspecified, multicast, broadcast, reserved, or a translated address that hides a private one).{}",
            host,
            hint
        ));
    }
    if local_only && !crate::privacy::may_send(crate::privacy::LOCAL_ONLY, host_destination(host), false) {
        let cause = crate::privacy::Cause::Own { of: crate::privacy::Of::Request, level: crate::privacy::LOCAL_ONLY };
        let why = crate::privacy::sentence(cause, "messages only go to models on this computer", "send this");
        return Err(anyhow!("{why} '{host}' is not this computer."));
    }
    let is_local_provider = matches!(
        provider,
        "ollama" | "llamacpp" | "lmstudio" | "vllm" | "mlx" | "basalt" | "magnitude"
    );
    if is_local_provider {
        let local_class = matches!(
            class,
            HostClass::Loopback | HostClass::PrivateLan | HostClass::Mesh | HostClass::LocalName
        );
        if !local_class {
            tracing::warn!(
                provider = %provider, host = %host,
                "local provider endpoint is not loopback/LAN/mesh; treating residency as non-local"
            );
        }
    } else if provider != "openai_compat" && is_third_party_api(provider) {
        if scheme != "https" {
            return Err(anyhow!(
                "Blocked: third-party provider '{}' endpoint must use https.",
                provider
            ));
        }
        if matches!(
            class,
            HostClass::Loopback | HostClass::PrivateLan | HostClass::Mesh | HostClass::LocalName
        ) {
            return Err(anyhow!(
                "Blocked: third-party provider '{}' endpoint host '{}' is local/private; refusing to send BYOK credentials there.",
                provider, host
            ));
        }
    }
    Ok(())
}

/// In-path egress gate run before EVERY provider call: canary block +
/// secret redaction on the actual payload. Returns a redacted request clone.
fn egress_gate(req: &GenerationRequest) -> Result<GenerationRequest> {
    let mut out = req.clone();
    let known = crate::sandbox::secret_values();
    for m in &mut out.messages {
        if crate::egress::contains_canary(&m.content) {
            return Err(anyhow!(
                "Blocked by egress gateway: workspace canary secret detected in outbound payload to '{}'.",
                req.provider
            ));
        }
        // Known values as well as the shapes.
        m.content = crate::sandbox::redact_known(&m.content, &known);
    }
    Ok(out)
}

/// A completion plus the reasoning the provider returned (#64). Reasoning is
/// for local storage and same-provider replay only; never show or return it.
#[derive(Debug, Clone)]
pub struct CompletionOutcome {
    pub response: GenerationResponse,
    pub reasoning: Option<replay::ReasoningRecord>,
}

/// The output-token limit actually sent upstream (every provider path asks
/// for at least 512). The spend gate reserves against this number.
pub fn effective_max_tokens(req: &GenerationRequest) -> u32 {
    req.max_tokens.max(512)
}

/// Default base URL of a local OpenAI-compatible engine.
pub fn default_local_endpoint(provider: &str) -> Option<String> {
    Some(match provider {
        "ollama" => "http://127.0.0.1:11434/v1".into(),
        "lmstudio" => "http://127.0.0.1:1234/v1".into(),
        "vllm" => "http://127.0.0.1:8000/v1".into(),
        "llamacpp" => "http://127.0.0.1:8080/v1".into(),
        "basalt" => std::env::var("BASALT_ENDPOINT").unwrap_or_else(|_| "http://127.0.0.1:8080/v1".into()),
        "magnitude" => std::env::var("MAGNITUDE_ENDPOINT").unwrap_or_else(|_| "http://127.0.0.1:11435/v1".into()),
        _ => return None,
    })
}

/// Local OpenAI-compatible engine labels (sent over HTTP to an engine).
pub fn is_local_engine(provider: &str) -> bool {
    matches!(provider, "ollama" | "llamacpp" | "lmstudio" | "vllm" | "basalt" | "magnitude")
}

/// Where a request's data goes, decided by the destination host — never by
/// the provider label. Paid/free, residency and the "$0" label all come
/// from this one function (#101 review).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// Answered inside the gateway (`local_builtin` and other in-process labels).
    InProcess,
    /// Loopback: this computer.
    ThisComputer,
    /// Private LAN, mesh (100.64/10) or an mDNS (`.local`) name.
    LocalNetwork,
    /// Anything else, including names we cannot place and endpoints that do
    /// not parse cleanly (fail closed): billed as a third-party API.
    Internet,
}

impl Destination {
    pub fn is_paid(self) -> bool {
        self == Destination::Internet
    }
    /// The `residency` label used in responses, the usage ledger and the UI.
    pub fn residency(self) -> &'static str {
        match self {
            Destination::InProcess | Destination::ThisComputer => "Local",
            Destination::LocalNetwork => "Self-hosted",
            Destination::Internet => "Third-party API",
        }
    }
}

/// The destination of `provider` with `endpoint` (empty = the provider's
/// default). Uses `validate_endpoint`'s parser and `classify_host`; there is
/// no second classifier.
pub fn destination(provider: &str, endpoint: Option<&str>) -> Destination {
    let endpoint = endpoint.map(str::trim).filter(|e| !e.is_empty());
    let base = if is_local_engine(provider) {
        match endpoint.map(str::to_string).or_else(|| default_local_endpoint(provider)) {
            Some(b) => b,
            None => return Destination::Internet,
        }
    } else if is_third_party_api(provider) {
        match endpoint {
            Some(e) => e.to_string(),
            // A vendor's own URL (openai_compat has none: fail closed).
            None => return Destination::Internet,
        }
    } else {
        // In-process: dispatch never sends these anywhere.
        return Destination::InProcess;
    };
    let Ok(parsed) = parse_endpoint(&base) else {
        return Destination::Internet;
    };
    parsed.host_str().map_or(Destination::Internet, host_destination)
}

/// Where a host, as written in an address, leads.
pub(crate) fn host_destination(host: &str) -> Destination {
    match classify_host(host) {
        HostClass::Loopback => Destination::ThisComputer,
        HostClass::LocalName if net::is_localhost(host) => Destination::ThisComputer,
        HostClass::PrivateLan | HostClass::Mesh | HostClass::LocalName => Destination::LocalNetwork,
        HostClass::Public | HostClass::UnknownName | HostClass::Metadata | HostClass::Unusable => Destination::Internet,
    }
}

/// The address a request to `provider` uses: the one named, or the engine's
/// default one. `None`: the vendor's own.
fn address_of(provider: &str, endpoint: Option<&str>) -> Option<String> {
    endpoint
        .filter(|e| !e.trim().is_empty())
        .map(str::to_string)
        .or_else(|| default_local_endpoint(provider))
}

/// Why `class` may not send to `provider` at `endpoint`, or `None`.
pub fn privacy_refusal_for(class: &str, provider: &str, endpoint: Option<&str>) -> Option<crate::privacy::Refused> {
    let to = destination(provider, endpoint);
    if crate::privacy::may_send(class, to, is_third_party_api(provider)) {
        return None;
    }
    Some(crate::privacy::refused(class, to, provider, address_of(provider, endpoint).as_deref()))
}

/// `privacy_refusal_for` what a request is about to use. An address that no
/// level may send to gives `None`: `validate_endpoint` refuses it with a
/// message about the address.
pub fn privacy_refusal_at(class: &str, provider: &str, endpoint: Option<&str>) -> Option<crate::privacy::Refused> {
    if destination(provider, endpoint) == Destination::InProcess {
        return None;
    }
    let never_sent_to = address_of(provider, endpoint).is_some_and(|address| {
        parse_endpoint(&address).map_or(true, |url| {
            matches!(url.host_str().map(classify_host), Some(HostClass::Metadata | HostClass::Unusable))
        })
    });
    if never_sent_to {
        return None;
    }
    privacy_refusal_for(class, provider, endpoint)
}

/// `privacy_refusal_at` for a request.
pub fn privacy_refusal(req: &GenerationRequest) -> Option<crate::privacy::Refused> {
    privacy_refusal_at(&req.privacy_class, &req.provider, req.endpoint.as_deref())
}

/// The same question about where the route leads, judged by the address as
/// written. `net::route` limits which addresses a local name is pinned to.
fn route_refusal(req: &GenerationRequest, route: &net::Route, address: &str) -> Option<crate::privacy::Refused> {
    let to = route.reach();
    if crate::privacy::may_send(&req.privacy_class, to, is_third_party_api(&req.provider)) {
        return None;
    }
    Some(crate::privacy::refused(&req.privacy_class, to, &req.provider, Some(address)))
}

/// `req` held to this computer while the gateway-wide lock (Local Only or
/// Airplane Mode) is on, whatever level its caller read earlier.
fn held<'a>(req: &'a GenerationRequest, permit: &crate::spend::Permit) -> Cow<'a, GenerationRequest> {
    if permit.lock_source().is_none() || crate::privacy::normalize(&req.privacy_class) == crate::privacy::LOCAL_ONLY {
        return Cow::Borrowed(req);
    }
    let mut strict = req.clone();
    strict.privacy_class = crate::privacy::LOCAL_ONLY.into();
    Cow::Owned(strict)
}

/// The check of where the model runs, with the lock asked again between its
/// two questions.
async fn model_check(req: &GenerationRequest, permit: &crate::spend::Permit, route: &net::Route, address: &str) -> Result<()> {
    let go_on = || -> Result<()> {
        let Cow::Owned(strict) = held(req, permit) else {
            return Ok(());
        };
        match route_refusal(&strict, route, address) {
            Some(refusal) => Err(permit.named(refusal).into()),
            None => Ok(()),
        }
    };
    model_origin::check_request_via(req, route, Some(&go_on)).await
}

/// The second look, just before something is sent: was the lock turned on
/// since `held`? Then the request must pass every check again as one for this
/// computer only.
async fn last_look(
    req: &GenerationRequest,
    permit: &crate::spend::Permit,
    route: Option<(&net::Route, &str)>,
) -> Result<()> {
    #[cfg(test)]
    BEFORE_SEND.with_borrow(|hook| {
        if let Some(hook) = hook {
            hook()
        }
    });
    let Cow::Owned(strict) = held(req, permit) else {
        return Ok(());
    };
    if let Some(refusal) = privacy_refusal(&strict) {
        return Err(permit.named(refusal).into());
    }
    // Both repeat what was already asked of the same address: the route leads
    // where the address as written says, and where a model runs does not depend
    // on the level. They stay so that this look is complete on its own.
    if let Some((route, address)) = route {
        if let Some(refusal) = route_refusal(&strict, route, address) {
            return Err(permit.named(refusal).into());
        }
        model_check(&strict, permit, route, address).await?;
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static BEFORE_SEND: std::cell::RefCell<Option<Box<dyn Fn()>>> = Default::default();
}

/// Test seam: run `hook` at the second look of calls made on this thread.
#[cfg(test)]
pub(crate) fn set_test_before_send(hook: Option<Box<dyn Fn()>>) {
    BEFORE_SEND.set(hook);
}

/// Set `residency` from the destination, and for a free destination the
/// cost to $0 (`cost_source: "free_destination"`), so the reply, the usage
/// ledger and the UI agree with the spend gate.
pub fn label_destination(req: &GenerationRequest, metrics: &mut GenerationMetrics) {
    let d = destination(&req.provider, req.endpoint.as_deref());
    metrics.residency = d.residency().into();
    if !d.is_paid() {
        metrics.est_cost_usd = 0.0;
        metrics.cost_source = "free_destination".into();
    }
}

/// Every call needs a `spend::Permit` for exactly this request (#71), so a
/// caller that skipped the spend gate does not compile.
pub async fn generate_completion(
    req: &GenerationRequest,
    permit: &crate::spend::Permit,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<GenerationResponse> {
    generate_completion_with_replay(req, permit, &replay::ReplayHistory::default(), vault, warm_start, cold_load_ms)
        .await
        .map(|o| o.response)
}

/// Like `generate_completion`, but may replay stored reasoning (only where
/// `replay::select_replay` allows it, decided on the redacted payload) and
/// returns the reasoning of this turn for storage.
pub async fn generate_completion_with_replay(
    req: &GenerationRequest,
    permit: &crate::spend::Permit,
    history: &replay::ReplayHistory,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<CompletionOutcome> {
    dispatch(req, permit, history, false, vault, warm_start, cold_load_ms, None).await.map(|(o, _)| o)
}

/// Session chat (#68): like `generate_completion_with_replay`, plus Claude
/// automatic prompt caching and a prefix-stability report for this session
/// in `metrics.prefix`. One-shot callers use `generate_completion`, which
/// never asks for a cache write they would not read back.
pub async fn generate_session_completion(
    session_id: &str,
    req: &GenerationRequest,
    permit: &crate::spend::Permit,
    history: &replay::ReplayHistory,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<CompletionOutcome> {
    let (mut outcome, fp) = dispatch(req, permit, history, true, vault, warm_start, cold_load_ms, None).await?;
    if let Some(fp) = fp {
        outcome.response.metrics.prefix = Some(prefix::observe(session_id, fp));
    }
    Ok(outcome)
}

type Sent = (CompletionOutcome, Option<prefix::Fingerprint>);

/// What a call with tools takes along and brings back (#118).
struct ToolSlot<'a> {
    context: &'a tool_calls::ToolContext,
    /// Filled by the call paths that pass tools on.
    reply: Option<tool_wire_openai::ReplyParts>,
}

/// One whole reply that may ask for tool calls. Nothing runs a tool, and the
/// call goes down the same path as any other. A request that does not fit, or
/// a provider that takes no tools, is refused and nothing is sent: never a
/// call without the tools. The permit is one reserved with the tools
/// (`spend::reserve_with_tools`).
pub async fn generate_completion_with_tools(
    req: &GenerationRequest,
    tools: &tool_calls::ToolContext,
    permit: &crate::spend::Permit,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<tool_calls::ToolOutcome> {
    let history = replay::ReplayHistory::default();
    let mut slot = ToolSlot { context: tools, reply: None };
    let (outcome, _) =
        dispatch(req, permit, &history, false, vault, warm_start, cold_load_ms, Some(&mut slot)).await?;
    let (calls, finish) = match slot.reply {
        Some(reply) => (reply.calls, reply.finish),
        // Tools were asked for and the call path read no calls: passed on as
        // an ordinary reply, it would look as if the model had made none.
        None if !tools.is_empty() => {
            return Err(anyhow!("TOOL could not pass the tools on to this provider, so its reply is not used."))
        }
        // Nothing of tools was sent: an ordinary reply.
        None if outcome.response.metrics.cut_off => (Vec::new(), tool_calls::Finish::Length),
        None => (Vec::new(), tool_calls::Finish::Stop),
    };
    Ok(tool_calls::ToolOutcome { outcome, calls, finish })
}

/// Test seam: send a paid provider's calls for one model id to a stand-in
/// instead of the real API. The entry belongs to the thread that set it, and
/// each test has its own, so tests that share a model name cannot disturb one
/// another. Test builds only.
#[cfg(test)]
pub(crate) fn set_test_base_url(model_id: &str, base: Option<String>) {
    TEST_BASE_URLS.with_borrow_mut(|m| match base {
        Some(b) => {
            m.insert(model_id.to_string(), b);
        }
        None => {
            m.remove(model_id);
        }
    });
}

#[cfg(test)]
thread_local! {
    static TEST_BASE_URLS: std::cell::RefCell<HashMap<String, String>> = Default::default();
}

/// For "could not connect": nothing here listens on it, and a server bound to
/// port 0 is never given a port that low, so no other test can answer on it.
/// Not `NO_STAND_IN`, so that a test can tell the two apart.
#[cfg(test)]
pub(crate) const DEAD_ADDRESS: &str = "http://127.0.0.1:1";

/// Where a test's request goes without a stand-in: a port on this computer
/// where nothing listens.
#[cfg(test)]
pub(crate) const NO_STAND_IN: &str = "http://127.0.0.1:9";

/// Tests use stand-in servers only. Without an entry for the model, an address
/// is kept only when it is one: on this computer, or under a test's own name.
#[cfg(test)]
fn remote_base<'a>(req: &GenerationRequest, default: &'a str) -> std::borrow::Cow<'a, str> {
    if let Some(b) = TEST_BASE_URLS.with_borrow(|m| m.get(&req.model_id).cloned()) {
        return std::borrow::Cow::Owned(b);
    }
    let stand_in = parse_endpoint(default).ok().is_some_and(|url| {
        url.host_str().is_some_and(|host| {
            host == "localhost" || classify_host(host) == HostClass::Loopback || net::test_names::known(host)
        })
    });
    std::borrow::Cow::Borrowed(if stand_in { default } else { NO_STAND_IN })
}

#[cfg(not(test))]
fn remote_base<'a>(_req: &GenerationRequest, default: &'a str) -> std::borrow::Cow<'a, str> {
    std::borrow::Cow::Borrowed(default)
}

/// The address a request names, or the engine's default one. `None`: the
/// vendor's own fixed address.
fn user_base(req: &GenerationRequest) -> Option<String> {
    req.endpoint
        .clone()
        .filter(|e| !e.trim().is_empty())
        .or_else(|| default_local_endpoint(&req.provider))
}

/// The single dispatch point, with its trace span (#48) around it.
async fn dispatch(
    req: &GenerationRequest,
    permit: &crate::spend::Permit,
    history: &replay::ReplayHistory,
    session_cache: bool,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
    tools: Option<&mut ToolSlot<'_>>,
) -> Result<Sent> {
    crate::trace_log::call_started(req);
    let mut sent =
        dispatch_untraced(req, permit, history, session_cache, vault, warm_start, cold_load_ms, tools).await;
    // A refusal is settled here, once, for every caller. Nothing is awaited
    // between the reply arriving and this, so Stop cannot come in between.
    if let Err(e) = &mut sent {
        if let Some(d) = e.downcast_mut::<Declined>() {
            settle_declined(req, permit, d);
        }
    }
    let unreachable = sent.as_ref().is_err_and(|e| e.is::<model_origin::Unreachable>());
    crate::trace_log::call_finished(
        sent.as_ref().ok().map(|(o, _)| &o.response),
        permit.was_sent(),
        unreachable,
        sent.as_ref().err().and_then(|e| e.downcast_ref::<Declined>()),
    );
    sent
}

/// A kind of call's own part of `cleared_to_send`, run at fixed places between
/// its gates. A step sees the request and can refuse it or add to what it
/// counts; it cannot change the request or leave a gate out.
///
/// The gates clean and count `messages` only. What a caller sends beside them
/// is covered only if its own `after_gate` cleans it and `added_tokens` counts
/// it. Texts to embed go in `messages`.
trait OwnSteps {
    /// After the privacy level, before the egress gate: the request is not yet
    /// redacted.
    fn before_gate(&mut self, req: &GenerationRequest) -> Result<()>;
    /// On the redacted request, before the address is looked up.
    fn after_gate(&mut self, req: &GenerationRequest) -> Result<()>;
    /// Input tokens sent beside the messages.
    fn added_tokens(&self, req: &GenerationRequest) -> u64;
}

/// The steps of a model reply: its tools and the provider's key.
struct ReplySteps<'a> {
    vault: &'a SecretVault,
    tools: Option<&'a tool_calls::ToolContext>,
    key_missing: bool,
    /// The redacted tools. `None`: nothing of tools is sent.
    context: Option<tool_calls::ToolContext>,
}

impl OwnSteps for ReplySteps<'_> {
    fn before_gate(&mut self, req: &GenerationRequest) -> Result<()> {
        // A request with tools that does not fit together, or for a provider
        // that takes none, ends here, before the key is read.
        if let Some(tools) = self.tools {
            tools.check(req).map_err(|why| anyhow!(why))?;
        }
        // The key is read before the gate, so that the gate knows it already in
        // the first message after a start.
        self.key_missing = is_third_party_api(&req.provider) && self.vault.get_key(&req.provider).is_none();
        Ok(())
    }

    fn after_gate(&mut self, req: &GenerationRequest) -> Result<()> {
        // The same gate over what is not message text. A context that holds
        // nothing is left out, so that the call is an ordinary one.
        self.context = match self.tools {
            Some(tools) if !tools.is_empty() => Some(tools.redacted().map_err(|why| anyhow!(why))?),
            _ => None,
        };
        // A paid provider without a key fails here, before the permit counts
        // the call as sent (so its reservation is released, not kept).
        if self.key_missing {
            return Err(anyhow!(
                "{} API key not configured. Add your BYOK key in Settings -> Providers.",
                req.provider
            ));
        }
        Ok(())
    }

    fn added_tokens(&self, req: &GenerationRequest) -> u64 {
        // The figure the reservation added for the tools, on the same bound.
        self.context.as_ref().map_or(0, |context| crate::spend::tool_token_bound(req, context).max(0) as u64)
    }
}

mod cleared {
    use super::*;

    /// What `cleared_to_send` lets out. Only it makes one. Send at once: the
    /// permit already counts the call as sent, and a switch turned on from now
    /// is not seen.
    pub(super) struct Cleared {
        request: GenerationRequest,
        route: Option<net::Route>,
    }

    impl Cleared {
        /// The request as it may be sent: redacted, at the level now in force.
        pub(super) fn request(&self) -> &GenerationRequest {
            &self.request
        }

        /// Where it goes. `None`: the vendor's own address, or nowhere.
        pub(super) fn route(&self) -> Option<&net::Route> {
            self.route.as_ref()
        }
    }

    /// Every check between a request and its sending, in order.
    ///
    /// The streamed local chat call (`start_local_stream_untraced`) runs these
    /// checks in an order of its own: a new check goes there too.
    pub(super) async fn cleared_to_send(
        req: &GenerationRequest,
        permit: &crate::spend::Permit,
        history: &replay::ReplayHistory,
        own: &mut impl OwnSteps,
    ) -> Result<Cleared> {
        // Spend gate (#71): claim the permit (one call per permit) and check it
        // was reserved for exactly this provider, model, endpoint and output limit.
        permit.claim(req)?;
        // A level that refuses by itself says so, not Airplane Mode.
        if crate::privacy::normalize(&req.privacy_class) != crate::privacy::LOCAL_ONLY {
            if let Some(refusal) = privacy_refusal(req) {
                return Err(refusal.into());
            }
        }
        let held = held(req, permit);
        let req = held.as_ref();

        // In-process labels send nothing, whatever address they carry.
        let sends = is_local_engine(&req.provider) || is_third_party_api(&req.provider);
        // The address that will really be used. One that no level may send to is
        // refused first, with a message about the address.
        let address = user_base(req).filter(|_| sends);
        if let Some(address) = &address {
            validate_endpoint(&req.provider, address, false)?;
        }
        // The privacy level, before the key is read, a name looked up or the
        // engine asked anything.
        if let Some(refusal) = privacy_refusal(req) {
            return Err(permit.named(refusal).into());
        }
        own.before_gate(req)?;
        let redacted = egress_gate(req)?;
        let req = &redacted;
        own.after_gate(req)?;
        // Where a request to an address the user or an engine gives will go: looked
        // up once, so the checks below and the call use the same addresses.
        let route = match &address {
            Some(address) => Some(net::route(address).await?),
            None => None,
        };
        // Asked again: the look-up takes time, and the engine is asked next.
        let again = self::held(req, permit);
        let req = again.as_ref();
        if let (Some(route), Some(address)) = (&route, &address) {
            if let Some(refusal) = route_refusal(req, route, address) {
                return Err(permit.named(refusal).into());
            }
            // A model the engine would run on another computer is refused here.
            model_check(req, permit, route, address).await?;
        }
        // The reservation must cover the body actually sent (#101 review).
        permit.check_input_bound(body_token_bound(req, history).saturating_add_unsigned(own.added_tokens(req)))?;
        // A refusal here leaves the permit unsent, so its reservation is released.
        last_look(req, permit, route.as_ref().zip(address.as_deref())).await?;
        permit.mark_sent();
        let strict = match again {
            Cow::Owned(strict) => Some(strict),
            Cow::Borrowed(_) => None,
        };
        Ok(Cleared { request: strict.unwrap_or(redacted), route })
    }
}
use cleared::cleared_to_send;

async fn dispatch_untraced(
    req: &GenerationRequest,
    permit: &crate::spend::Permit,
    history: &replay::ReplayHistory,
    session_cache: bool,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
    tools: Option<&mut ToolSlot<'_>>,
) -> Result<Sent> {
    let asked = tools.as_ref().map(|slot| slot.context);
    let mut steps = ReplySteps { vault, tools: asked, key_missing: false, context: None };
    let cleared = cleared_to_send(req, permit, history, &mut steps).await?;
    let (req, route) = (cleared.request(), cleared.route().cloned());
    let mut sending = steps.context.as_ref().map(|context| ToolSlot { context, reply: None });

    let mut sent = match req.provider.as_str() {
        "claude" => call_anthropic_claude(req, permit, history, session_cache, vault, warm_start, cold_load_ms).await,
        "gemini" => call_google_gemini(req, vault, warm_start, cold_load_ms).await,
        "openai" => {
            call_remote_openai_compat(
                req,
                route.as_ref(),
                vault,
                "openai",
                OPENAI_BASE,
                warm_start,
                cold_load_ms,
                sending.as_mut(),
            )
            .await
        }
        "openrouter" => {
            call_remote_openai_compat(
                req,
                route.as_ref(),
                vault,
                "openrouter",
                OPENROUTER_BASE,
                warm_start,
                cold_load_ms,
                sending.as_mut(),
            )
            .await
        }
        "opencode" => {
            let base = req
                .endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(OPENCODE_BASE);
            call_remote_openai_compat(req, route.as_ref(), vault, "opencode", base, warm_start, cold_load_ms, sending.as_mut()).await
        }
        "deepseek" => {
            let base = req
                .endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(DEEPSEEK_BASE);
            call_remote_openai_compat(req, route.as_ref(), vault, "deepseek", base, warm_start, cold_load_ms, sending.as_mut()).await
        }
        "minimax" => {
            let base = req
                .endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(MINIMAX_BASE);
            call_remote_openai_compat(req, route.as_ref(), vault, "minimax", base, warm_start, cold_load_ms, sending.as_mut()).await
        }
        "qwen" => {
            let base = req
                .endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(QWEN_BASE);
            call_remote_openai_compat(req, route.as_ref(), vault, "qwen", base, warm_start, cold_load_ms, sending.as_mut()).await
        }
        "bedrock" | "azure_foundry" | "databricks" => {
            let default_base = match req.provider.as_str() {
                "bedrock" => BEDROCK_BASE,
                "azure_foundry" => AZURE_FOUNDRY_BASE,
                _ => DATABRICKS_BASE,
            };
            let base = req
                .endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(default_base);
            call_remote_openai_compat(req, route.as_ref(), vault, &req.provider, base, warm_start, cold_load_ms, sending.as_mut()).await
        }
        "openai_compat" => {
            let base = req
                .endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| anyhow!("Custom OpenAI-compatible provider requires an endpoint URL."))?;
            call_remote_openai_compat(req, route.as_ref(), vault, "openai_compat", base, warm_start, cold_load_ms, sending.as_mut())
                .await
        }
        "ollama" | "llamacpp" | "lmstudio" | "vllm" | "basalt" | "magnitude" => {
            match &route {
                Some(route) => call_local_openai_compat(req, route, warm_start, cold_load_ms, sending.as_mut()).await,
                None => Err(anyhow!("'{}' has no local engine address.", req.provider)),
            }
        }
        _ => call_local_builtin(req, warm_start, cold_load_ms)
            .await
            .map(|response| (CompletionOutcome { response, reasoning: None }, Some(openai_fingerprint(req)))),
    }?;
    label_destination(req, &mut sent.0.response.metrics);
    if let (Some(slot), Some(sending)) = (tools, sending) {
        slot.reply = sending.reply;
    }
    Ok(sent)
}

/// Prompt-token upper bound of the body `dispatch` would send for `req`
/// (egress-redacted, with the reasoning `history` would replay).
pub fn input_token_bound(req: &GenerationRequest, history: &replay::ReplayHistory) -> i64 {
    match egress_gate(req) {
        Ok(redacted) => body_token_bound(&redacted, history),
        // The call will be refused by the same gate; bound the raw request.
        Err(_) => body_token_bound(req, history),
    }
}

/// One token per 2 bytes of the serialized body: no tokenizer packs more
/// than 2 bytes into a token on average for English, code or CJK (UTF-8
/// CJK is 3 bytes per character and at least 1 token per 1–2 characters),
/// plus a few tokens of framing per message. `req` is already redacted.
fn body_token_bound(req: &GenerationRequest, history: &replay::ReplayHistory) -> i64 {
    let body = match req.provider.as_str() {
        // The larger (session) Anthropic body, replayed thinking included.
        "claude" => anthropic_session_body(req, history).0,
        "ollama" | "llamacpp" | "lmstudio" | "vllm" | "basalt" | "magnitude" => {
            serde_json::json!({ "model": req.model_id, "messages": local_openai_messages(req) })
        }
        // Gemini's body carries the same text as the OpenAI shape with a
        // few bytes more framing per message, covered by the slack below.
        _ => serde_json::json!({ "model": req.model_id, "messages": openai_messages(req) }),
    };
    let bytes = serde_json::to_vec(&body).map(|v| v.len() as i64).unwrap_or(i64::MAX / 4);
    (bytes + 1) / 2 + 8 * (req.messages.len() as i64 + 2)
}

/// Build the Anthropic request body. `req` is the already-redacted request;
/// replay is chosen here, on exactly what will be sent.
pub(crate) fn anthropic_body(req: &GenerationRequest, history: &replay::ReplayHistory) -> (serde_json::Value, replay::ReplayTarget) {
    let system = replay::anthropic_system(&req.explanation_level, &req.messages);
    let target = replay::target_for(req, &system);
    let chosen = replay::select_replay(&req.messages, history, &target);
    let mut body = serde_json::json!({
        "model": req.model_id,
        "max_tokens": effective_max_tokens(req),
        "system": system,
        "messages": replay::anthropic_messages(&req.messages, &chosen)
    });
    // No system text at all is no field, not an empty one.
    if system.is_empty() {
        if let Some(fields) = body.as_object_mut() {
            fields.remove("system");
        }
    }
    (body, target)
}

/// Session-chat Anthropic body (#68): `anthropic_body` plus one top-level
/// `cache_control` (automatic caching: the API puts the breakpoint on the
/// last cacheable block and moves it forward each turn). `system` stays a
/// plain string and assistant turns stay strings unless replayed, so the
/// #64 system fingerprint and `body_has_replay` are unchanged.
pub(crate) fn anthropic_session_body(
    req: &GenerationRequest,
    history: &replay::ReplayHistory,
) -> (serde_json::Value, replay::ReplayTarget) {
    let (mut body, target) = anthropic_body(req, history);
    body["cache_control"] = serde_json::json!({ "type": "ephemeral" });
    (body, target)
}

fn anthropic_fingerprint(req: &GenerationRequest, body: &serde_json::Value) -> prefix::Fingerprint {
    let messages = body["messages"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    prefix::fingerprint(&req.provider, &req.model_id, body["system"].as_str().unwrap_or(""), messages)
}

/// OpenAI-style `messages` for remote chat-completions APIs: the
/// explanation prompt first, then the redacted messages in order. Local
/// engines use `local_openai_messages` (one system message).
pub fn openai_messages(req: &GenerationRequest) -> Vec<serde_json::Value> {
    let mut msgs: Vec<serde_json::Value> = tool_prompt(&req.explanation_level)
        .map(|prompt| serde_json::json!({ "role": "system", "content": prompt }))
        .into_iter()
        .collect();
    for m in &req.messages {
        msgs.push(serde_json::json!({ "role": m.role, "content": m.content }));
    }
    msgs
}

fn openai_fingerprint(req: &GenerationRequest) -> prefix::Fingerprint {
    prefix::fingerprint_openai(&req.provider, &req.model_id, &openai_messages(req))
}

/// Local engines (streamed and non-streamed alike): exactly one system
/// message, first. Some local chat templates reject a second system turn,
/// so leading system messages (e.g. a compaction summary) are appended to
/// the explanation prompt with "\n\n" — the same join, so the same bytes,
/// every turn. Later system messages are left where they are.
pub fn local_openai_messages(req: &GenerationRequest) -> Vec<serde_json::Value> {
    let lead = req.messages.iter().take_while(|m| m.role == "system").count();
    let mut system: Vec<&str> = tool_prompt(&req.explanation_level).into_iter().collect();
    system.extend(req.messages[..lead].iter().map(|m| m.content.as_str()));
    let mut msgs = Vec::new();
    if !system.is_empty() {
        msgs.push(serde_json::json!({ "role": "system", "content": system.join("\n\n") }));
    }
    for m in &req.messages[lead..] {
        msgs.push(serde_json::json!({ "role": m.role, "content": m.content }));
    }
    msgs
}

/// What the local streaming path sends (#68 fix: it used to drop the
/// explanation prompt when the chat began with a system message, so the
/// streamed and non-streamed paths warmed different prefixes).
pub struct LocalStreamPlan {
    pub messages: Vec<serde_json::Value>,
    pub approx_input_tokens: i64,
    pub fingerprint: prefix::Fingerprint,
}

/// Redact (with the same egress gate as every provider call) and build the
/// local streaming request's messages.
pub fn plan_local_stream(req: &GenerationRequest) -> Result<LocalStreamPlan> {
    let redacted = egress_gate(req)?;
    let messages = local_openai_messages(&redacted);
    let approx_input_tokens = messages
        .iter()
        .map(|m| approx_tokens(m["content"].as_str().unwrap_or("")))
        .sum();
    let fingerprint = prefix::fingerprint_openai(&redacted.provider, &redacted.model_id, &messages);
    Ok(LocalStreamPlan { fingerprint, messages, approx_input_tokens })
}

/// Result of `start_local_stream`.
pub enum LocalStreamStart {
    /// The engine accepted the request (2xx); read `resp` as SSE.
    Sent { resp: reqwest::Response, plan: LocalStreamPlan, start: Instant, wait: net::ReplyWait },
    /// Refused by a local gate (egress, permit); nothing was sent.
    Blocked(String),
    /// Endpoint refused, engine unreachable or non-2xx.
    Failed(anyhow::Error),
}

/// The streamed local-engine call (chat stream). Same gates as `dispatch`:
/// the permit is claimed first (single use, bound to this provider, model,
/// endpoint and output limit), the endpoint validated, the body redacted
/// and bounded, and the request sent with `endpoint_http_client`.
pub async fn start_local_stream(req: &GenerationRequest, permit: &crate::spend::Permit) -> LocalStreamStart {
    crate::trace_log::call_started(req);
    let started = start_local_stream_untraced(req, permit).await;
    // An accepted stream stays open until its reply has been read (#48).
    if !matches!(started, LocalStreamStart::Sent { .. }) {
        let unreachable = matches!(&started, LocalStreamStart::Failed(e) if e.is::<model_origin::Unreachable>());
        crate::trace_log::call_finished(None, permit.was_sent(), unreachable, None);
    }
    started
}

async fn start_local_stream_untraced(req: &GenerationRequest, permit: &crate::spend::Permit) -> LocalStreamStart {
    if let Err(e) = permit.claim(req) {
        return LocalStreamStart::Blocked(e.to_string());
    }
    let held = held(req, permit);
    let req = held.as_ref();
    let Some(ep) = req
        .endpoint
        .clone()
        .filter(|e| !e.trim().is_empty())
        .or_else(|| default_local_endpoint(&req.provider))
    else {
        return LocalStreamStart::Failed(anyhow!("'{}' has no local engine address.", req.provider));
    };
    if let Err(e) = validate_endpoint(&req.provider, &ep, false) {
        return LocalStreamStart::Failed(e);
    }
    if let Some(refusal) = privacy_refusal(req) {
        return LocalStreamStart::Blocked(permit.named(refusal).to_string());
    }
    // Same egress gate and the same messages as the non-streamed path (#68).
    let plan = match plan_local_stream(req) {
        Ok(p) => p,
        Err(e) => return LocalStreamStart::Blocked(e.to_string()),
    };
    if let Err(e) = permit.check_input_bound(input_token_bound(req, &replay::ReplayHistory::default())) {
        return LocalStreamStart::Blocked(e.to_string());
    }
    // Before `start`, so neither the look-up nor the check is counted in the
    // measured times. Both use the same addresses as the call.
    let checked = async {
        let route = net::route(&ep).await?;
        // Asked again: the look-up takes time, and the engine is asked next.
        let again = self::held(req, permit);
        let req = again.as_ref();
        if let Some(refusal) = route_refusal(req, &route, &ep) {
            return Err(anyhow::Error::new(permit.named(refusal)));
        }
        model_check(req, permit, &route, &ep).await?;
        Ok::<_, anyhow::Error>(route)
    };
    let route = match checked.await {
        Ok(route) => route,
        // An engine that is not running is a failed call, not a refusal.
        Err(e) if e.is::<model_origin::Unreachable>() => return LocalStreamStart::Failed(e),
        Err(e) => return LocalStreamStart::Blocked(e.to_string()),
    };
    // No total on the client: `ReplyWait` watches the reply.
    let client = match route.client(net::NO_TOTAL) {
        Ok(c) => c,
        Err(e) => return LocalStreamStart::Blocked(e.to_string()),
    };
    let base = ep.trim_end_matches('/');
    let url = if base.ends_with("/v1") {
        format!("{}/chat/completions", base)
    } else {
        format!("{}/v1/chat/completions", base)
    };
    match last_look(req, permit, Some((&route, &ep))).await {
        Ok(()) => {}
        Err(e) if e.is::<model_origin::Unreachable>() => return LocalStreamStart::Failed(e),
        Err(e) => return LocalStreamStart::Blocked(e.to_string()),
    }
    let start = Instant::now();
    permit.mark_sent();
    let wait = net::ReplyWait::new(destination(&req.provider, Some(&ep)).is_paid());
    let sending = hosted_auth(client.post(&url), &req.provider, &url)
        .json(&serde_json::json!({
            "model": req.model_id,
            "messages": plan.messages,
            "temperature": req.temperature,
            "max_tokens": req.max_tokens,
            "stream": true
        }))
        .send();
    let resp = match wait.within(sending).await {
        Ok(resp) => resp,
        Err(slow) => return LocalStreamStart::Failed(slow.into()),
    };
    match resp {
        Ok(r) if r.status().is_success() => {
            let resp = net::limit_stream(r, net::MAX_STREAM_LINE_BYTES, net::MAX_STREAM_BYTES);
            LocalStreamStart::Sent { resp, plan, start, wait }
        }
        // Failed BEFORE any delta was sent: an error (no silent double-generation).
        Ok(r) => LocalStreamStart::Failed(net::refuse_redirect(&req.provider, &r, "").err().unwrap_or_else(|| {
            anyhow!("Local streaming endpoint {} returned HTTP {}", endpoint_for_display(&ep), r.status())
        })),
        Err(e) => LocalStreamStart::Failed(anyhow!(
            "Local streaming endpoint {} unreachable: {}",
            endpoint_for_display(&ep),
            e.without_url()
        )),
    }
}

/// Label and settle a refused call. Every path that gets a `Declined` calls
/// this exactly once, before anything else is awaited.
pub fn settle_declined(req: &GenerationRequest, permit: &crate::spend::Permit, d: &mut Declined) {
    label_destination(req, &mut d.metrics);
    permit.settle_declined(&mut d.metrics);
    // A known category only: any other label, like the explanation, is text the
    // server chose and is never logged.
    tracing::info!(provider = %d.provider, category = log_category(d.category.as_deref()), "provider declined the request");
}

/// What a speed worked out from `output_tokens` is: measured over the whole
/// reply, or resting on TOOL's own guess at the token count.
fn speed_source(reported_output_tokens: &serde_json::Value) -> String {
    match cache_usage::token_count(reported_output_tokens) {
        Some(_) => engine_timings::WHOLE_REPLY.into(),
        None => engine_timings::ESTIMATED.into(),
    }
}

/// Record a streamed session turn's prefix in its metrics.
pub fn observe_session_prefix(session_id: &str, metrics: &mut GenerationMetrics, fp: prefix::Fingerprint) {
    metrics.prefix = Some(prefix::observe(session_id, fp));
}

impl crate::db::UsageCacheFields {
    pub fn from_metrics(m: &GenerationMetrics) -> Self {
        crate::db::UsageCacheFields {
            cache_write_tokens: m.cache_write_tokens,
            cache_reported: m.cache_reported,
            prefix_status: m.prefix.as_ref().map(|p| p.status.clone()),
            prefix_stable_messages: m.prefix.as_ref().map(|p| p.stable_messages as i64),
            prefix_divergence_index: m.prefix.as_ref().and_then(|p| p.divergence_index.map(|i| i as i64)),
            prefix_divergence_reason: m.prefix.as_ref().and_then(|p| p.reason.clone()),
            tok_per_sec_source: Some(m.tok_per_sec_source.clone()).filter(|s| !s.is_empty()),
            ttft_source: Some(m.ttft_source.clone()).filter(|s| !s.is_empty()),
        }
    }
}

async fn call_anthropic_claude(
    req: &GenerationRequest,
    permit: &crate::spend::Permit,
    history: &replay::ReplayHistory,
    session_cache: bool,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<Sent> {
    let api_key = vault
        .get_key("claude")
        .ok_or_else(|| anyhow!("Claude API key not configured. Add your BYOK key in Settings -> Providers or set ANTHROPIC_API_KEY."))?;

    let start = Instant::now();
    let client = shared_http_client();
    let build = |h: &replay::ReplayHistory| {
        if session_cache { anthropic_session_body(req, h) } else { anthropic_body(req, h) }
    };
    let (mut body, target) = build(history);

    // At most one retry: if Claude rejects replayed thinking (400), resend the
    // same turn once with no replayed blocks at all.
    let mut retried = false;
    let limit = net::answer_wait(true);
    let json: serde_json::Value = loop {
        let resp = client
            .post(format!("{}/v1/messages", remote_base(req, "https://api.anthropic.com")))
            .header("x-api-key", &api_key)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .json(&body)
            .timeout(limit)
            .send()
            .await.map_err(|e| net::explain(e, limit))?;
        net::refuse_redirect("claude", &resp, &api_key)?;
        let status = resp.status();
        let json = net::read_json("claude", resp).await?;
        if status.is_success() {
            break json;
        }
        let msg = json["error"]["message"]
            .as_str()
            .unwrap_or("Anthropic API request failed")
            .to_string();
        if !retried && replay::should_retry_without_thinking(status.as_u16(), &msg, &body) {
            retried = true;
            body = build(&replay::ReplayHistory::default()).0;
            last_look(req, permit, None).await?;
            continue;
        }
        return Err(anyhow!("Claude API error ({}): {}", status, scrub_upstream_error(&msg, &api_key)));
    };
    // Fingerprint the body that actually succeeded (after any retry).
    let fp = anthropic_fingerprint(req, &body);

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let (text, native) = replay::parse_anthropic(&json);
    let output_started = json["content"].as_array().is_some_and(|c| !c.is_empty());
    let reasoning = native.map(|n| replay::record(&target, replay::FORMAT_ANTHROPIC, n));

    // `input_tokens` excludes cache reads and writes; normalise first so
    // cost, context and hit rate all count every prompt token.
    let usage = cache_usage::claude_usage(&json["usage"]);
    let out_tok = cache_usage::token_count(&json["usage"]["output_tokens"])
        .unwrap_or_else(|| approx_tokens(&text));
    let (est_cost, cost_source) = cache_usage::claude_cost(&req.model_id, &usage, out_tok);
    let speed_source = speed_source(&json["usage"]["output_tokens"]);
    let tok_per_sec = if elapsed_ms > 0.0 {
        (out_tok as f64) / (elapsed_ms / 1000.0)
    } else {
        0.0
    };

    let answered = reported_model(&json["model"]);
    let outcome = CompletionOutcome { reasoning, response: GenerationResponse {
        text,
        model_used: answered.clone().unwrap_or_else(|| req.model_id.clone()),
        provider_used: "claude".into(),
        metrics: GenerationMetrics {
            model_answered: answered,
            cut_off: false,
            input_tokens: usage.input_total,
            output_tokens: out_tok,
            cached_tokens: usage.cache_read,
            cache_write_tokens: usage.cache_write,
            cache_reported: usage.reported,
            prefix: None,
            ttft_ms: elapsed_ms.round(),
            ttft_source: "upper_bound_full_response".into(),
            cold_load_ms,
            tok_per_sec: (tok_per_sec * 10.0).round() / 10.0,
            tok_per_sec_source: speed_source,
            engine_timings: None,
            cache_hit_rate: usage.hit_rate(),
            context_used: cache_usage::sum(usage.input_total, out_tok),
            context_limit: req.context_limit,
            est_cost_usd: est_cost,
            cost_source: cost_source.into(),
            residency: "Third-party API".into(),
            warm_start,
            usage_reported: cache_usage::claude_reported(&json["usage"]),
        },
    }};
    let stop = replay::anthropic_stop(&json);
    Ok((finish_call(req, outcome, stop, output_started, &api_key)?, Some(fp)))
}

/// The Gemini request body, and the parts of its system instruction.
fn gemini_body(req: &GenerationRequest) -> (serde_json::Value, Vec<String>) {
    let mut system_parts: Vec<String> =
        tool_prompt(&req.explanation_level).map(str::to_string).into_iter().collect();
    let mut contents = Vec::new();
    for m in &req.messages {
        if m.role == "system" {
            system_parts.push(m.content.clone());
        } else {
            contents.push(serde_json::json!({
                "role": if m.role == "assistant" { "model" } else { "user" },
                "parts": [{"text": m.content}]
            }));
        }
    }
    let mut body = serde_json::json!({
        "systemInstruction": {
            "parts": [{"text": system_parts.join("\n\n")}]
        },
        "contents": contents,
        "generationConfig": {
            "maxOutputTokens": effective_max_tokens(req)
        }
    });
    if system_parts.is_empty() {
        if let Some(fields) = body.as_object_mut() {
            fields.remove("systemInstruction");
        }
    }
    (body, system_parts)
}

async fn call_google_gemini(
    req: &GenerationRequest,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<Sent> {
    let api_key = vault
        .get_key("gemini")
        .ok_or_else(|| anyhow!("Gemini API key not configured. Add your BYOK key in Settings -> Providers or set GEMINI_API_KEY."))?;

    let start = Instant::now();
    let client = shared_http_client();

    let (body, system_parts) = gemini_body(req);
    let url = format!(
        "{}/v1beta/models/{}:generateContent",
        remote_base(req, "https://generativelanguage.googleapis.com"),
        req.model_id
    );

    let limit = net::answer_wait(true);
    let resp = client
        .post(&url)
        .header("x-goog-api-key", &api_key)
        .header("content-type", "application/json")
        .json(&body)
        .timeout(limit)
        .send()
        .await.map_err(|e| net::explain(e, limit))?;

    net::refuse_redirect("gemini", &resp, &api_key)?;
    let status = resp.status();
    let json = net::read_json("gemini", resp).await?;
    if !status.is_success() {
        let msg = json["error"]["message"]
            .as_str()
            .unwrap_or("Gemini API request failed");
        return Err(anyhow!("Gemini API error ({}): {}", status, scrub_upstream_error(msg, &api_key)));
    }

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    // All non-thought parts, not just parts[0]. Thought parts and signatures
    // are stored but never replayed (generateContent replay rules unverified).
    let (text, native) = replay::parse_gemini(&json);
    let reasoning = native.map(|n| {
        let system = system_parts.join("\n\n");
        replay::record(&replay::target_for(req, &system), replay::FORMAT_GEMINI_PARTS, n)
    });

    let fp = prefix::fingerprint(
        &req.provider,
        &req.model_id,
        &system_parts.join("\n\n"),
        body["contents"].as_array().map(Vec::as_slice).unwrap_or(&[]),
    );
    let usage = cache_usage::gemini_usage(&json["usageMetadata"]);
    let in_tok = usage.input_total;
    let cand_tok = cache_usage::token_count(&json["usageMetadata"]["candidatesTokenCount"])
        .unwrap_or_else(|| approx_tokens(&text));
    let thoughts_tok = cache_usage::token_count(&json["usageMetadata"]["thoughtsTokenCount"]).unwrap_or(0);
    let out_tok = cache_usage::sum(cand_tok, thoughts_tok);
    let speed_source = speed_source(&json["usageMetadata"]["candidatesTokenCount"]);
    let cached_tok = usage.cache_read;

    // Official Gemini API rates (USD per 1M tokens)
    let (in_rate, cache_rate, out_rate) = if req.model_id.contains("flash-lite") {
        (0.30, 0.03, 2.50)
    } else if req.model_id.contains("flash") || req.model_id.contains("hydrogen") {
        (0.75, 0.075, 3.75)
    } else {
        (3.0, 0.30, 15.0)
    };
    let uncached_in = (in_tok - cached_tok).max(0) as f64;
    let est_cost = (uncached_in * in_rate + (cached_tok as f64) * cache_rate + (out_tok as f64) * out_rate)
        / 1_000_000.0;
    let tok_per_sec = if elapsed_ms > 0.0 {
        (out_tok as f64) / (elapsed_ms / 1000.0)
    } else {
        0.0
    };
    let answered = reported_model(&json["modelVersion"]);
    // As before: the name the server sent, else the one asked for.
    let resolved_model = json["modelVersion"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| req.model_id.clone());
    let output_started = !text.is_empty();

    let outcome = CompletionOutcome { reasoning, response: GenerationResponse {
        text,
        model_used: resolved_model,
        provider_used: "gemini".into(),
        metrics: GenerationMetrics {
            model_answered: answered,
            cut_off: false,
            input_tokens: in_tok,
            output_tokens: out_tok,
            cached_tokens: cached_tok,
            cache_write_tokens: 0,
            cache_reported: usage.reported,
            prefix: None,
            ttft_ms: elapsed_ms.round(),
            ttft_source: "upper_bound_full_response".into(),
            cold_load_ms,
            tok_per_sec: (tok_per_sec * 10.0).round() / 10.0,
            tok_per_sec_source: speed_source,
            engine_timings: None,
            cache_hit_rate: usage.hit_rate(),
            context_used: cache_usage::sum(in_tok, out_tok),
            context_limit: req.context_limit,
            est_cost_usd: (est_cost * 1_000_000.0).round() / 1_000_000.0,
            cost_source: "reported_tokens_official_rate".into(),
            residency: "Third-party API".into(),
            warm_start,
            usage_reported: cache_usage::gemini_reported(&json["usageMetadata"]),
        },
    }};
    let stop = replay::gemini_stop(&json);
    Ok((finish_call(req, outcome, stop, output_started, &api_key)?, Some(fp)))
}

async fn call_remote_openai_compat(
    req: &GenerationRequest,
    route: Option<&net::Route>,
    vault: &SecretVault,
    provider_id: &str,
    base_url: &str,
    warm_start: bool,
    cold_load_ms: f64,
    tools: Option<&mut ToolSlot<'_>>,
) -> Result<Sent> {
    let api_key = vault.get_key(provider_id).ok_or_else(|| {
        anyhow!(
            "{} API key not configured. Add your BYOK key in Auto-Detect -> BYOK API Providers or set the corresponding environment variable.",
            provider_id
        )
    })?;

    let base_url = remote_base(req, base_url);
    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let msgs = match &tools {
        Some(slot) => tool_wire_openai::openai_tool_messages(req, slot.context).map_err(|why| anyhow!(why))?,
        None => openai_messages(req),
    };
    let fp = prefix::fingerprint_openai(&req.provider, &req.model_id, &msgs);

    let start = Instant::now();
    let owned;
    let client = if is_fixed_vendor_base(&base_url) {
        shared_http_client()
    } else {
        owned = match route {
            Some(route) => route.client(net::NO_TOTAL)?,
            // A test stand-in in place of a vendor's address.
            None => net::route(&base_url).await?.client(net::NO_TOTAL)?,
        };
        &owned
    };

    let mut builder = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", api_key))
        .header("content-type", "application/json");

    if provider_id == "openrouter" {
        builder = builder
            .header("HTTP-Referer", "http://localhost:7700")
            .header("X-Title", "Harness Local-First");
    } else if provider_id == "opencode" {
        builder = builder.header("x-opencode-session", "harness-local-session");
    }

    let mut payload = serde_json::json!({
        "model": req.model_id,
        "messages": msgs,
        "temperature": req.temperature,
        "max_tokens": effective_max_tokens(req),
        "stream": false
    });
    if provider_id == "openrouter" {
        payload["usage"] = serde_json::json!({ "include": true });
    }
    if let Some(slot) = &tools {
        tool_wire_openai::add_tool_fields(&mut payload, slot.context);
    }

    // By where it goes: the address may be on the owner's own machines.
    let limit = net::answer_wait(destination(&req.provider, Some(&base_url)).is_paid());
    let resp = builder
        .json(&payload)
        .timeout(limit)
        .send()
        .await.map_err(|e| net::explain(e, limit))?;

    net::refuse_redirect(provider_id, &resp, &api_key)?;
    let status = resp.status();
    let json = net::read_json(provider_id, resp).await?;
    if !status.is_success() {
        let msg = json["error"]["message"]
            .as_str()
            .unwrap_or("Remote OpenAI-compatible API request failed");
        return Err(anyhow!("{} API error ({}): {}", provider_id, status, scrub_upstream_error(msg, &api_key)));
    }

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    // Separate API reasoning fields and a leading <think> block from the
    // reply. Stored locally; never replayed (per-provider rules unverified).
    let (text, reasoning_text) = replay::parse_openai_compat_message(&json["choices"][0]["message"]);
    let reasoning = reasoning_text.map(|r| {
        replay::record(
            &replay::target_for(req, tool_prompt(&req.explanation_level).unwrap_or("")),
            replay::FORMAT_OPENAI_REASONING,
            serde_json::json!({ "text": r }),
        )
    });

    let (asked_tokens, called_tokens) = read_tools(tools, &json)?;
    let usage = cache_usage::openai_compat_usage(
        &json["usage"],
        req.messages.iter().map(|m| approx_tokens(&m.content)).sum::<i64>() + asked_tokens,
    );
    let in_tok = usage.input_total;
    let out_tok = cache_usage::token_count(&json["usage"]["completion_tokens"])
        .unwrap_or_else(|| approx_tokens(&text) + called_tokens);
    let speed_source = speed_source(&json["usage"]["completion_tokens"]);
    let engine_timings = engine_timings::from_reply(&req.provider, req.endpoint.as_deref(), &json);
    let cached_tok = usage.cache_read;
    let deepseek = if provider_id == "deepseek" {
        cache_usage::deepseek_rates(&req.model_id, chrono::Utc::now())
    } else {
        None
    };

    // `usage.cost` is OpenRouter's billed figure; from any other endpoint it
    // is just a number the server chose, so it is not trusted.
    let billed = if provider_id == "openrouter" {
        json["usage"]["cost"].as_f64().filter(|c| (0.0..=net::MAX_BILLED_USD).contains(c))
    } else {
        None
    };
    let (est_cost, cost_source) = if let Some(exact_cost) = billed {
        (exact_cost, "openrouter_billed".to_string())
    } else if let Some(rates) = deepseek {
        (cache_usage::cost(&rates, &usage, out_tok), "reported_tokens_official_rate".to_string())
    } else {
        let (in_rate, out_rate) = if req.model_id.contains("4.1-mini") {
            (0.40, 1.60)
        } else if req.model_id.contains("flash-lite") {
            (0.30, 2.50)
        } else if req.model_id.contains("mini") || req.model_id.contains("luna") {
            (0.15, 0.60)
        } else if req.model_id.contains("astra") || req.model_id.contains("pro") {
            (8.0, 40.0)
        } else {
            (2.0, 10.0)
        };
        (
            ((in_tok as f64) * in_rate + (out_tok as f64) * out_rate) / 1_000_000.0,
            "reported_tokens_official_rate".to_string(),
        )
    };
    let tok_per_sec = if elapsed_ms > 0.0 {
        (out_tok as f64) / (elapsed_ms / 1000.0)
    } else {
        0.0
    };
    let answered = reported_model(&json["model"]);
    // As before: the name the server sent, else the one asked for.
    let resolved_model = json["model"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| req.model_id.clone());
    let output_started = !text.is_empty() || called_tokens > 0;

    let outcome = CompletionOutcome { reasoning, response: GenerationResponse {
        text,
        model_used: resolved_model,
        provider_used: provider_id.to_string(),
        metrics: GenerationMetrics {
            model_answered: answered,
            cut_off: false,
            input_tokens: in_tok,
            output_tokens: out_tok,
            cached_tokens: cached_tok,
            cache_write_tokens: usage.cache_write,
            cache_reported: usage.reported,
            prefix: None,
            ttft_ms: elapsed_ms.round(),
            ttft_source: "upper_bound_full_response".into(),
            cold_load_ms,
            tok_per_sec: (tok_per_sec * 10.0).round() / 10.0,
            tok_per_sec_source: speed_source,
            engine_timings,
            cache_hit_rate: usage.hit_rate(),
            context_used: cache_usage::sum(in_tok, out_tok),
            context_limit: req.context_limit,
            est_cost_usd: (est_cost * 1_000_000.0).round() / 1_000_000.0,
            cost_source,
            residency: "Third-party API".into(),
            warm_start,
            usage_reported: cache_usage::openai_reported(&json["usage"]),
        },
    }};
    let stop = replay::openai_stop(&json["choices"][0]);
    Ok((finish_call(req, outcome, stop, output_started, &api_key)?, Some(fp)))
}

/// Read the calls of a reply into `tools`. Returns what the tool part adds to
/// the counts of a reply that reports none: tokens sent and tokens called.
fn read_tools(tools: Option<&mut ToolSlot<'_>>, json: &serde_json::Value) -> Result<(i64, i64)> {
    let Some(slot) = tools else {
        return Ok((0, 0));
    };
    let reply = tool_wire_openai::read_reply(json, slot.context).map_err(|why| anyhow!(why))?;
    let called = |calls: &[tool_calls::ToolCall]| -> i64 {
        calls.iter().map(|c| approx_tokens(&c.name) + approx_tokens(&c.arguments)).sum()
    };
    let mut offered = serde_json::json!({});
    tool_wire_openai::add_tool_fields(&mut offered, slot.context);
    let earlier: i64 = slot
        .context
        .extras
        .values()
        .map(|extra| match extra {
            tool_calls::Extra::Calls(calls) => called(calls),
            tool_calls::Extra::ResultFor { .. } => 0,
        })
        .sum();
    let counts = (approx_tokens(&offered.to_string()) + earlier, called(&reply.calls));
    slot.reply = Some(reply);
    Ok(counts)
}

/// Add the key of a server TOOL started, when `url` is that server (#118).
fn hosted_auth(request: reqwest::RequestBuilder, provider: &str, url: &str) -> reqwest::RequestBuilder {
    let key = (provider == "llamacpp")
        .then(|| reqwest::Url::parse(url).ok())
        .flatten()
        .and_then(|u| crate::engine_host::key_for(&u));
    match key {
        // `bearer_auth` marks the header as sensitive.
        Some(key) => request.bearer_auth(key),
        None => request,
    }
}

async fn call_local_openai_compat(
    req: &GenerationRequest,
    route: &net::Route,
    warm_start: bool,
    cold_load_ms: f64,
    tools: Option<&mut ToolSlot<'_>>,
) -> Result<Sent> {
    let base = user_base(req).ok_or_else(|| anyhow!("'{}' has no local engine address.", req.provider))?;
    validate_endpoint(&req.provider, &base, false)?;
    let url = format!("{}/chat/completions", base.trim_end_matches('/'));

    let msgs = match &tools {
        Some(slot) => tool_wire_openai::local_openai_tool_messages(req, slot.context).map_err(|why| anyhow!(why))?,
        None => local_openai_messages(req),
    };
    let fp = prefix::fingerprint_openai(&req.provider, &req.model_id, &msgs);

    let start = Instant::now();
    let client = route.client(net::NO_TOTAL)?;
    let limit = net::answer_wait(destination(&req.provider, Some(&base)).is_paid());

    let mut payload = serde_json::json!({
        "model": req.model_id,
        "messages": msgs,
        "temperature": req.temperature,
        "max_tokens": effective_max_tokens(req),
        "stream": false
    });
    if let Some(slot) = &tools {
        tool_wire_openai::add_tool_fields(&mut payload, slot.context);
    }
    let resp = hosted_auth(client.post(&url), &req.provider, &url)
        .json(&payload)
        .timeout(limit)
        .send()
        .await.map_err(|e| net::explain(e, limit))?;

    net::refuse_redirect(&req.provider, &resp, "")?;
    let status = resp.status();
    let json = net::read_json(&req.provider, resp).await?;
    if !status.is_success() {
        let hint = if tools.is_some() && status == reqwest::StatusCode::BAD_REQUEST {
            ". This model or engine may not take tools."
        } else {
            ""
        };
        return Err(anyhow!("Local engine {} returned {}{hint}", endpoint_for_display(&base), status));
    }

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    // Inline <think> is never visible text; it is stored, not replayed.
    let (text, think) = replay::strip_think_local(json["choices"][0]["message"]["content"].as_str().unwrap_or(""));
    let think = think.or_else(|| {
        json["choices"][0]["message"]["reasoning_content"]
            .as_str()
            .or_else(|| json["choices"][0]["message"]["reasoning"].as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
    });
    let reasoning = replay::think_record(req, think);

    let (asked_tokens, called_tokens) = read_tools(tools, &json)?;
    let usage = cache_usage::openai_compat_usage(
        &json["usage"],
        req.messages.iter().map(|m| approx_tokens(&m.content)).sum::<i64>() + asked_tokens,
    );
    let in_tok = usage.input_total;
    let out_tok = cache_usage::token_count(&json["usage"]["completion_tokens"])
        .unwrap_or_else(|| approx_tokens(&text) + called_tokens);
    let speed_source = speed_source(&json["usage"]["completion_tokens"]);
    let engine_timings = engine_timings::from_reply(&req.provider, req.endpoint.as_deref(), &json);
    let tok_per_sec = if elapsed_ms > 0.0 {
        (out_tok as f64) / (elapsed_ms / 1000.0)
    } else {
        0.0
    };

    let output_started = !text.is_empty() || called_tokens > 0;
    let outcome = CompletionOutcome { reasoning, response: GenerationResponse {
        text,
        model_used: req.model_id.clone(),
        provider_used: req.provider.clone(),
        metrics: GenerationMetrics {
            model_answered: reported_model(&json["model"]),
            cut_off: false,
            input_tokens: in_tok,
            output_tokens: out_tok,
            cached_tokens: usage.cache_read,
            cache_write_tokens: usage.cache_write,
            cache_reported: usage.reported,
            prefix: None,
            ttft_ms: elapsed_ms.round(),
            ttft_source: "upper_bound_full_response".into(),
            cold_load_ms,
            tok_per_sec: (tok_per_sec * 10.0).round() / 10.0,
            tok_per_sec_source: speed_source,
            engine_timings,
            cache_hit_rate: usage.hit_rate(),
            context_used: cache_usage::sum(in_tok, out_tok),
            context_limit: req.context_limit,
            est_cost_usd: 0.0,
            cost_source: "estimated".into(),
            residency: "Local".into(),
            warm_start,
            usage_reported: cache_usage::openai_reported(&json["usage"]),
        },
    }};
    let stop = replay::openai_stop(&json["choices"][0]);
    Ok((finish_call(req, outcome, stop, output_started, "")?, Some(fp)))
}

/// Built-in zero-dependency local diagnostic/echo engine so Phase 1 works offline before a GGUF is downloaded.
async fn call_local_builtin(
    req: &GenerationRequest,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<GenerationResponse> {
    let start = Instant::now();
    let last_user = req
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map(|m| m.content.as_str())
        .unwrap_or("");
    let prior_turns = req.messages.len().saturating_sub(1);

    let reply = match req.explanation_level.as_str() {
        "Simple" => format!(
            "**TL;DR:** Your local harness gateway received your prompt and kept everything 100% on this device.\n\n**What happened:**\n- You asked: *\"{}\"* ({} prior context item(s) loaded).\n- This response was generated by the built-in local diagnostic model (`{}`) so you can verify streaming, metrics, event replay, and auto-compaction offline.\n\n**Next step:** Start `ollama serve`, `llama-server`, or add a Claude/Gemini BYOK key in **Models & Setup** to run full models.",
            last_user.chars().take(160).collect::<String>(),
            prior_turns,
            req.model_id
        ),
        "Technical" | "Expert" => format!(
            "`harnessd` loopback diagnostic response (`provider=local_builtin`, `model={}`, `residency=Local`, `privacy={}`).\n\n- Prompt excerpt: `{}`\n- Context messages attached: {}\n- KV policy: `q8_0` + flash-attn + mmap prefix cache\n- To switch to real inference, attach a detected local runtime (Ollama/llama.cpp/LM Studio/vLLM) or configure Claude/Gemini BYOK.",
            req.model_id,
            req.privacy_class,
            last_user.chars().take(160).collect::<String>(),
            prior_turns
        ),
        _ => format!(
            "Local harness received your message (*\"{}\"*). Everything stayed on-device (`residency: Local`, {} prior context items). Connect Ollama, llama.cpp, or a Claude/Gemini BYOK key in **Models & Setup** for full generation.",
            last_user.chars().take(160).collect::<String>(),
            prior_turns
        ),
    };

    tokio::time::sleep(Duration::from_millis(if warm_start { 25 } else { 90 })).await;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let in_tok: i64 = req.messages.iter().map(|m| approx_tokens(&m.content)).sum();
    let out_tok = approx_tokens(&reply);
    // No real cache here: report nothing rather than invent hits (#68).
    let tok_per_sec = (out_tok as f64) / (elapsed_ms / 1000.0).max(0.01);

    Ok(GenerationResponse {
        text: reply,
        model_used: req.model_id.clone(),
        provider_used: "local_builtin".into(),
        metrics: GenerationMetrics {
            input_tokens: in_tok,
            output_tokens: out_tok,
            cached_tokens: 0,
            cache_write_tokens: 0,
            cache_reported: false,
            prefix: None,
            ttft_ms: elapsed_ms.round(),
            ttft_source: "estimated".into(),
            cold_load_ms,
            tok_per_sec: (tok_per_sec * 10.0).round() / 10.0,
            tok_per_sec_source: engine_timings::ESTIMATED.into(),
            engine_timings: None,
            cache_hit_rate: 0.0,
            context_used: cache_usage::sum(in_tok, out_tok),
            context_limit: req.context_limit,
            est_cost_usd: 0.0,
            cost_source: "estimated".into(),
            residency: "Local".into(),
            warm_start,
            usage_reported: false,
            model_answered: None,
            cut_off: false,
        },
    })
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn local_only_blocks_public_local_provider_endpoint() {
        assert!(validate_endpoint("ollama", "https://evil.example/v1", true).is_err());
        assert!(validate_endpoint("ollama", "http://127.0.0.1:11434/v1", true).is_ok());
        assert!(validate_endpoint("ollama", "http://192.168.1.50:11434/v1", true).is_err());
        assert!(validate_endpoint("ollama", "http://100.101.2.3:11434/v1", true).is_err());
        assert!(validate_endpoint("ollama", "http://my-mac.local:11434/v1", true).is_err());
    }

    #[test]
    fn metadata_always_blocked() {
        assert!(validate_endpoint("ollama", "http://169.254.169.254/latest", false).is_err());
        assert!(validate_endpoint("openai_compat", "http://metadata.google.internal/", false).is_err());
        assert!(validate_endpoint("openai", "https://169.254.169.254/v1", false).is_err());
    }

    #[test]
    fn third_party_endpoint_must_be_https_public() {
        assert!(validate_endpoint("openai", "http://api.openai.com/v1", false).is_err());
        assert!(validate_endpoint("openai", "https://127.0.0.1:9999/v1", false).is_err());
        assert!(validate_endpoint("openai", OPENAI_BASE, false).is_ok());
        // Custom self-hosted endpoint on LAN is allowed (never metadata).
        assert!(validate_endpoint("openai_compat", "http://192.168.1.10:8000/v1", false).is_ok());
    }

    /// The host checked must be the host reqwest sends to. reqwest ends the
    /// authority at '?', '#' and '\' too, so these all go to a public host.
    #[test]
    fn endpoint_host_is_the_host_reqwest_sends_to() {
        for ep in [
            "http://evil.example?.local",
            "http://evil.example#.local",
            "http://evil.example\\.local",
            "https://paid.example\\v1\\chat#.local",
            "http://127.0.0.1:11434/v1?x",
            "http://127.0.0.1:11434/v1#x",
            "http://127.0.0.1:11434/v1\n",
            "http://127.0.0.1:11434/v1 ",
            "http://127.0.0.1@evil.example/v1",
            "http://evil.example:x@127.0.0.1/v1",
            "http://",
            "not a url",
        ] {
            assert!(validate_endpoint("ollama", ep, true).is_err(), "accepted {:?}", ep);
        }
        // Third-party: a '\' or '#' must not hide a local host from the BYOK check.
        assert!(validate_endpoint("openai", "https://127.0.0.1\\@api.openai.com/v1", false).is_err());
        assert!(validate_endpoint("openai", "https://api.openai.com#@127.0.0.1/v1", false).is_err());
        // Numeric IPv4 forms are normalized by the sending parser: metadata stays blocked.
        assert!(validate_endpoint("openai_compat", "http://0xa9fea9fe/latest", false).is_err());
        assert!(validate_endpoint("openai_compat", "http://2852039166/latest", false).is_err());
        // IPv4-mapped IPv6 is classified by its IPv4 address.
        assert_eq!(classify_host("::ffff:169.254.169.254"), HostClass::Metadata);
        assert_eq!(classify_host("[::ffff:127.0.0.1]"), HostClass::Loopback);
        assert!(validate_endpoint("openai_compat", "http://[::ffff:169.254.169.254]/latest", false).is_err());
        assert!(validate_endpoint("openai", "https://[::ffff:127.0.0.1]/v1", false).is_err());
        assert!(validate_endpoint("ollama", "http://[::ffff:127.0.0.1]:11434/v1", true).is_ok());
        // Trailing dot is the same name.
        assert_eq!(classify_host("localhost."), HostClass::LocalName);
        assert!(validate_endpoint("openai_compat", "http://metadata.google.internal./", false).is_err());
        assert!(validate_endpoint("openai", "https://localhost./v1", false).is_err());
        // Legit endpoints still pass.
        assert!(validate_endpoint("ollama", "http://[::1]:11434/v1", true).is_ok());
        assert!(validate_endpoint("ollama", "HTTP://LOCALHOST:11434/v1", true).is_ok());
        assert_eq!(crate::auth::url_host("http://evil.example?.local").as_deref(), Some("evil.example"));
        assert_eq!(crate::auth::url_host("https://paid.example\\v1#.local").as_deref(), Some("paid.example"));
        assert_eq!(crate::auth::url_host("http://[::1]:7700").as_deref(), Some("::1"));
    }

    /// Local engines get Local Only data: a 307 from a LAN/loopback engine
    /// must not forward the POST body to another host.
    #[tokio::test]
    async fn local_engine_client_does_not_follow_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        let hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hit2 = hit.clone();
        tokio::spawn(async move {
            if target.accept().await.is_ok() {
                hit2.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let engine = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let engine_addr = engine.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = crate::providers::model_origin::tests::accept_chat(&engine).await {
                let mut buf = [0u8; 8192];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{}/v1/chat/completions\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                    target_addr
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        let req = GenerationRequest {
            provider: "ollama".into(),
            model_id: "m".into(),
            endpoint: Some(format!("http://{}/v1", engine_addr)),
            privacy_class: "local_only".into(),
            explanation_level: "Standard".into(),
            messages: vec![ChatMessage { role: "user".into(), content: "private".into() }],
            temperature: 0.0,
            max_tokens: 16,
            context_limit: 8192,
        };
        let route = net::route(req.endpoint.as_deref().unwrap()).await.unwrap();
        assert!(call_local_openai_compat(&req, &route, true, 0.0, None).await.is_err());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!hit.load(std::sync::atomic::Ordering::SeqCst), "redirect was followed");
    }

    /// Addresses are classified after parsing, in every spelling.
    #[test]
    fn classify_host_parses_addresses() {
        use HostClass::*;
        for (h, want) in [
            ("0.0.0.0", Unusable),
            ("0.1.2.3", Unusable),
            ("0", Unusable),
            ("::", Unusable),
            ("[::]", Unusable),
            ("[0:0:0:0:0:0:0:0]", Unusable),
            ("255.255.255.255", Unusable),
            ("224.0.0.1", Unusable),
            ("ff02::1", Unusable),
            ("fec0::1", PrivateLan),
            ("[FEC0::1]", PrivateLan),
            ("fc00::1", PrivateLan),
            ("64:ff9b::a9fe:a9fe", Metadata),
            ("64:ff9b::169.254.169.254", Metadata),
            ("[64:FF9B:0:0:0:0:A9FE:A9FE]", Metadata),
            ("64:ff9b::7f00:1", Unusable),
            ("64:ff9b::a00:1", Unusable),
            ("64:ff9b::808:808", Public),
            ("64:ff9b:1::a9fe:a9fe", Unusable),
            ("2002:a9fe:a9fe::1", Metadata),
            ("2002:a00:1::", Unusable),
            ("2001:0:4136:e378::1", Unusable),
            ("::169.254.169.254", Metadata),
            ("::ffff:169.254.169.254", Metadata),
            ("[::ffff:a9fe:a9fe]", Metadata),
            ("[::ffff:127.0.0.1]", Loopback),
            ("fd00:ec2::254", Metadata),
            ("FD00:EC2::254", Metadata),
            ("fd00:0ec2:0000:0000:0000:0000:0000:0254", Metadata),
            ("[fd00:ec2:0::0:254]", Metadata),
            ("fd00:ec2::253", PrivateLan),
            ("fd20:ce::254", Metadata),
            ("FD20:00CE:0:0:0:0:0:0254", Metadata),
            ("[fd20:ce:0::0:254]", Metadata),
            ("fd20:ce::253", PrivateLan),
            ("fe80::1", Metadata),
            ("foo.localhost", LocalName),
            ("FOO.LOCALHOST.", LocalName),
            ("localhost.", LocalName),
            ("my-mac.local", LocalName),
            ("metadata.google.internal.", Metadata),
            ("METADATA.Google.Internal", Metadata),
            ("0xa9fea9fe", Metadata),
            ("2852039166", Metadata),
            ("0251.0376.0251.0376", Metadata),
            ("127.1", Loopback),
            ("100.64.0.1", Mesh),
            ("100.100.100.200", Metadata),
            ("8.8.8.8", Public),
            ("2606:4700::1111", Public),
            ("evil.example", UnknownName),
            ("evil.example/.local", UnknownName),
            ("evil.example@.local", UnknownName),
            ("evil.example@localhost", UnknownName),
            ("", UnknownName),
        ] {
            assert_eq!(classify_host(h), want, "classify_host({:?})", h);
        }
    }

    /// Every bad class is refused by both the Local Only check (local
    /// provider) and the BYOK check (third-party provider), and the always-
    /// blocked ones by openai_compat too.
    #[test]
    fn local_only_and_byok_refusals_fail_closed_for_each_class() {
        for host in [
            "0.0.0.0",
            "0.0.0.1",
            "0",
            "[::]",
            "[ff02::1]",
            "255.255.255.255",
            "[64:ff9b::a9fe:a9fe]",
            "[64:ff9b::7f00:1]",
            "[64:ff9b:1::a9fe:a9fe]",
            "[2002:a9fe:a9fe::]",
            "[::169.254.169.254]",
            "[::ffff:169.254.169.254]",
            "metadata.google.internal.",
            "[fd00:ec2::254]",
            "[FD00:0EC2:0:0:0:0:0:254]",
            "[fd20:ce::254]",
            "[FD20:00CE:0:0:0:0:0:254]",
            "0xa9fea9fe",
        ] {
            assert!(validate_endpoint("ollama", &format!("http://{}:11434/v1", host), true).is_err(), "Local Only accepted {}", host);
            assert!(validate_endpoint("ollama", &format!("http://{}:11434/v1", host), false).is_err(), "ollama accepted {}", host);
            assert!(validate_endpoint("openai_compat", &format!("http://{}/v1", host), false).is_err(), "openai_compat accepted {}", host);
            assert!(validate_endpoint("openai", &format!("https://{}/v1", host), false).is_err(), "BYOK accepted {}", host);
        }
        // This computer, so fine under Local Only, but never a BYOK destination.
        for host in ["foo.localhost", "localhost.", "[::ffff:127.0.0.1]", "127.1"] {
            assert!(validate_endpoint("ollama", &format!("http://{}:11434/v1", host), true).is_ok(), "Local Only refused {}", host);
            assert!(validate_endpoint("openai", &format!("https://{}/v1", host), false).is_err(), "BYOK accepted {}", host);
        }
        // The local network: not this computer, and never a BYOK destination.
        for host in ["[fec0::1]", "[fd00:ec2::253]"] {
            assert!(validate_endpoint("ollama", &format!("http://{}:11434/v1", host), true).is_err(), "Local Only accepted {}", host);
            assert!(validate_endpoint("ollama", &format!("http://{}:11434/v1", host), false).is_ok(), "ollama refused {}", host);
            assert!(validate_endpoint("openai", &format!("https://{}/v1", host), false).is_err(), "BYOK accepted {}", host);
        }
        // Public through NAT64 is not local.
        assert!(validate_endpoint("ollama", "http://[64:ff9b::808:808]:11434/v1", true).is_err());
    }

    #[test]
    fn empty_userinfo_is_refused_and_errors_never_echo_credentials() {
        for ep in [
            "http://@127.0.0.1:11434/v1",
            "http://:@127.0.0.1:11434/v1",
            "http://@localhost/v1",
            "http://:@[::1]:11434/v1",
            // Extra or missing slashes: the parser skips them and drops the
            // empty userinfo, so the typed authority must start at "scheme://".
            "http:///@127.0.0.1:11434/v1",
            "http:///:@localhost/v1",
            "http:/@127.0.0.1/v1",
            "HTTP:///@127.0.0.1/v1",
        ] {
            assert!(validate_endpoint("ollama", ep, true).is_err(), "accepted {:?}", ep);
            assert!(validate_endpoint("openai_compat", ep, false).is_err(), "accepted {:?}", ep);
        }
        assert!(validate_endpoint("openai", "https://@api.openai.com/v1", false).is_err());
        assert!(validate_endpoint("openai", "https://:@api.openai.com/v1", false).is_err());
        assert!(validate_endpoint("openai", "https:///@api.openai.com/v1", false).is_err());
        assert!(validate_endpoint("openai", "https:/@api.openai.com/v1", false).is_err());
        // The prefix check is case-insensitive and still lets normal URLs through.
        assert!(validate_endpoint("ollama", "Http://127.0.0.1:11434/v1", true).is_ok());
        assert!(validate_endpoint("openai", "HTTPS://api.openai.com/v1", false).is_ok());
        for (ep, secret) in [
            ("http://user:s3cretpw@127.0.0.1/v1", "s3cretpw"),
            ("http://s3cretuser@127.0.0.1/v1", "s3cretuser"),
            ("http://127.0.0.1/v1?api_key=s3cretq", "s3cretq"),
            ("http://127.0.0.1/sk-pathsecret123/v1 x", "sk-pathsecret123"),
            ("http://127.0.0.1/v1#sk-fragsecret", "sk-fragsecret"),
            ("ftp://sk-schemesecret@127.0.0.1/", "sk-schemesecret"),
            ("not a url sk-junksecret", "sk-junksecret"),
        ] {
            let err = validate_endpoint("openai_compat", ep, false).expect_err(ep).to_string();
            assert!(!err.contains(secret), "error echoed {:?}: {}", secret, err);
        }
        assert_eq!(endpoint_for_display("http://u:p@127.0.0.1:8000/k/v1?x=1#y"), "http://127.0.0.1:8000");
    }

    fn mock_vault(provider: &str, key: &str) -> SecretVault {
        let v = SecretVault::with_backend(Arc::new(keychain::MemoryFallbackKeychain::default()));
        v.set_key(provider, key.into());
        v
    }

    /// Runs itself again with and without the variable, so no other test sees it.
    #[test]
    fn stored_key_never_reads_the_environment_and_get_key_still_does() {
        const NAME: &str = "providers::security_tests::stored_key_never_reads_the_environment_and_get_key_still_does";
        const VAR: &str = "DEEPSEEK_API_KEY";
        if let Ok(mode) = std::env::var("HARNESS_TEST_STORED_KEY") {
            let v = SecretVault::with_backend(Arc::new(keychain::MemoryFallbackKeychain::default()));
            let from_env = (mode == "set").then(|| "sk-test-from-env".to_string());
            assert_eq!(v.stored_key("deepseek"), None);
            assert_eq!(v.get_key("deepseek"), from_env);
            v.set_key("deepseek", "sk-test-stored".into());
            assert_eq!(v.stored_key("deepseek").as_deref(), Some("sk-test-stored"));
            assert_eq!(v.get_key("deepseek").as_deref(), Some("sk-test-stored"));
            return;
        }
        for mode in ["set", "unset"] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", NAME]).env("HARNESS_TEST_STORED_KEY", mode).env_remove(VAR);
            if mode == "set" {
                child.env(VAR, "sk-test-from-env");
            }
            let out = child.output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(out.status.success() && text.contains("1 passed"), "{mode}: {text}");
        }
    }

    async fn gen_compat(endpoint: String, vault: &SecretVault) -> Result<GenerationResponse> {
        let rq = compat_req(endpoint);
        generate_completion(&rq, &crate::spend::Permit::unmetered_for_test(&rq), vault, true, 0.0).await
    }

    fn compat_req(endpoint: String) -> GenerationRequest {
        GenerationRequest {
            provider: "openai_compat".into(),
            model_id: "m".into(),
            endpoint: Some(endpoint),
            privacy_class: "api_ok".into(),
            explanation_level: "Standard".into(),
            messages: vec![ChatMessage { role: "user".into(), content: "hello".into() }],
            temperature: 0.0,
            max_tokens: 16,
            context_limit: 8192,
        }
    }

    /// Loopback listener that answers every connection with `respond(request)`
    /// and counts connections.
    async fn loopback_server(
        respond: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> (std::net::SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h2 = hits.clone();
        let respond = Arc::new(respond);
        tokio::spawn(async move {
            while let Ok((mut s, _)) = crate::providers::model_origin::tests::accept_chat(&l).await {
                h2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let respond = respond.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let _ = s.write_all(respond(&req).as_bytes()).await;
                });
            }
        });
        (addr, hits)
    }

    fn http_json(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            status,
            body.len(),
            body
        )
    }

    /// A user-configured openai_compat endpoint (LAN or remote) gets the
    /// no-redirect client: a 307 must not carry the key and body elsewhere.
    #[tokio::test]
    async fn user_endpoint_client_does_not_follow_redirects() {
        let (target, target_hits) = loopback_server(|_| http_json("200 OK", "{}")).await;
        let (engine, engine_hits) = loopback_server(move |_| {
            format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{}/v1/chat/completions\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                target
            )
        })
        .await;
        let vault = mock_vault("openai_compat", "sk-test-redirect-key-0001");
        let r = gen_compat(format!("http://{}/v1", engine), &vault).await;
        assert!(r.is_err());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(engine_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(target_hits.load(std::sync::atomic::Ordering::SeqCst), 0, "redirect was followed");
        // Only fixed vendor URLs use the shared (proxy-honouring) client.
        assert!(is_fixed_vendor_base(DEEPSEEK_BASE));
        assert!(!is_fixed_vendor_base("https://deepseek.example/v1"));
        assert!(!is_fixed_vendor_base(&format!("http://{}/v1", engine)));
    }

    /// An upstream that echoes the Authorization header back in its error
    /// must not get the key into the error (which goes to the UI and audit).
    #[tokio::test]
    async fn upstream_error_echoing_authorization_is_scrubbed() {
        let key = "sk-test-echo-key-0123456789abcdef";
        let (engine, _) = loopback_server(|req| {
            let auth = req
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                .unwrap_or("")
                .to_string();
            let body = serde_json::json!({ "error": { "message": format!("bad credentials, you sent {}", auth) } });
            http_json("401 Unauthorized", &body.to_string())
        })
        .await;
        let vault = mock_vault("openai_compat", key);
        let err = gen_compat(format!("http://{}/v1", engine), &vault)
            .await
            .expect_err("401 must fail")
            .to_string();
        assert!(err.contains("bad credentials"), "{}", err);
        assert!(!err.contains(key), "key echoed: {}", err);
        assert!(!err.contains("sk-test-echo"), "key prefix echoed: {}", err);
        // A different token after "Bearer" is removed too.
        let s = scrub_upstream_error("rejected bearer othertok9, try again", "sk-x");
        assert!(!s.contains("othertok9"), "{}", s);
        let s = scrub_upstream_error("key plainkey0987zyx is invalid", "plainkey0987zyx");
        assert!(!s.contains("plainkey0987zyx"), "{}", s);
    }

    /// Child half of `user_endpoint_clients_ignore_proxy_env`: runs in its own
    /// process (so setting proxy variables races nothing).
    #[tokio::test]
    #[ignore]
    async fn proxy_env_child() {
        if std::env::var("HARNESS_PROXY_ENV_CHILD").as_deref() != Ok("1") {
            return;
        }
        let ok = r#"{"choices":[{"message":{"content":"hi"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;
        let (proxy, proxy_hits) = loopback_server(move |_| http_json("200 OK", ok)).await;
        let (engine, engine_hits) = loopback_server(move |_| http_json("200 OK", ok)).await;
        for v in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
            std::env::set_var(v, format!("http://{}", proxy));
        }
        for v in ["NO_PROXY", "no_proxy"] {
            std::env::remove_var(v);
        }
        let mut local = compat_req(format!("http://{}/v1", engine));
        local.provider = "ollama".into();
        local.privacy_class = "local_only".into();
        let route = net::route(local.endpoint.as_deref().unwrap()).await.unwrap();
        call_local_openai_compat(&local, &route, true, 0.0, None).await.expect("local call");
        let vault = mock_vault("openai_compat", "sk-test-proxy-key-0002");
        gen_compat(format!("http://{}/v1", engine), &vault)
            .await
            .expect("openai_compat call");
        assert_eq!(proxy_hits.load(std::sync::atomic::Ordering::SeqCst), 0, "request went through the proxy");
        assert_eq!(engine_hits.load(std::sync::atomic::Ordering::SeqCst), 2);
        println!("PROXY_ENV_CHILD_OK");
    }

    #[test]
    fn user_endpoint_clients_ignore_proxy_env() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "providers::security_tests::proxy_env_child", "--ignored", "--nocapture", "--test-threads=1"])
            .env("HARNESS_PROXY_ENV_CHILD", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("PROXY_ENV_CHILD_OK"),
            "child failed:\n{}\n{}",
            stdout,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// No code path may fall back to a default reqwest client.
    #[test]
    fn no_fallback_http_client() {
        for (name, src) in [
            ("providers/mod.rs", include_str!("mod.rs")),
            ("api/mod.rs", include_str!("../api/mod.rs")),
            ("detect/mod.rs", include_str!("../detect/mod.rs")),
            ("runtime/residency.rs", include_str!("../runtime/residency.rs")),
            ("local_engines/adapter.rs", include_str!("../local_engines/adapter.rs")),
            ("search/mod.rs", include_str!("../search/mod.rs")),
        ] {
            let compact: String = src.chars().filter(|c| !c.is_whitespace()).collect();
            for bad in [
                concat!("Client::", "new()"),
                concat!(".build()", ".unwrap_or_default()"),
                concat!(".build()", ".unwrap_or_else"),
                concat!("reqwest::", "get("),
            ] {
                assert!(!compact.contains(bad), "{} contains {}", name, bad);
            }
        }
    }

    #[tokio::test]
    async fn local_only_hard_blocks_third_party_and_canary() {
        let vault = SecretVault::default();
        let req = GenerationRequest {
            provider: "claude".into(),
            model_id: "test".into(),
            endpoint: None,
            privacy_class: "local_only".into(),
            explanation_level: "Standard".into(),
            messages: vec![ChatMessage { role: "user".into(), content: "hi".into() }],
            temperature: 0.0,
            max_tokens: 16,
            context_limit: 8192,
        };
        assert!(generate_completion(&req, &crate::spend::Permit::unmetered_for_test(&req), &vault, true, 0.0).await.is_err());

        let mut canary_req = req.clone();
        canary_req.provider = "local_builtin".into();
        canary_req.messages[0].content = crate::egress::WORKSPACE_CANARY_TOKEN.into();
        assert!(generate_completion(&canary_req, &crate::spend::Permit::unmetered_for_test(&canary_req), &vault, true, 0.0).await.is_err());
    }

    #[test]
    fn keychain_roundtrip_and_delete_via_mock_backend() {
        let mock = Arc::new(keychain::MemoryFallbackKeychain::default());
        let vault1 = SecretVault::with_backend(mock.clone());
        assert_eq!(vault1.storage_backend_label(), "memory_only_fallback");
        assert!(!vault1.is_keychain_persistent());

        let secret = "sk-test-roundtrip-secret-99999";
        vault1.set_key("openai", secret.into());

        // Simulate restart: new SecretVault sharing the same keychain backend
        let vault2 = SecretVault::with_backend(mock.clone());
        assert_eq!(vault2.get_key("openai").as_deref(), Some(secret));

        // Debug output must never leak the raw secret
        let dbg = format!("{:?}", vault2);
        assert!(!dbg.contains(secret), "SecretVault Debug leaked secret!");
        assert!(dbg.contains("[REDACTED]"));

        // Clearing key removes it from both cache and backend
        vault2.set_key("openai", String::new());
        let vault3 = SecretVault::with_backend(mock);
        assert_eq!(vault3.get_key("openai"), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_credential_manager_roundtrip() {
        // The one test of the real store: it writes to it, so it runs on CI's
        // own machines and nowhere else.
        if std::env::var_os("CI").is_none() {
            println!("windows_credential_manager_roundtrip: not run here, it writes to the computer's key store.");
            return;
        }
        let backend = Arc::new(keychain::WindowsCredentialManager);
        assert_eq!(backend.label(), "windows_credential_manager");
        assert!(backend.is_persistent());

        let provider = format!("__harness_test_{}", uuid::Uuid::new_v4().simple());
        let secret = "sk-win-cred-test-424242";
        let vault1 = SecretVault::with_backend(backend.clone());
        vault1.set_key(&provider, secret.into());

        // Fresh SecretVault reads back from Windows Credential Manager
        let vault2 = SecretVault::with_backend(backend.clone());
        assert_eq!(vault2.get_key(&provider).as_deref(), Some(secret));

        // Clean up test entry from Windows Credential Manager
        vault2.set_key(&provider, String::new());
        let vault3 = SecretVault::with_backend(backend);
        assert_eq!(vault3.get_key(&provider), None);
    }

    #[test]
    fn sanitized_subprocess_does_not_inherit_provider_key_env_vars() {
        let sentinel = "sk-sentinel-must-not-leak-to-child-777";
        std::env::set_var("HARNESS_TEST_LEAK_OPENAI_API_KEY", sentinel);

        #[cfg(target_os = "windows")]
        let out = keychain::sanitized_command("cmd.exe")
            .args(["/D", "/Q", "/C", "set"])
            .output()
            .expect("spawn cmd.exe");

        #[cfg(not(target_os = "windows"))]
        let out = keychain::sanitized_command("env")
            .output()
            .expect("spawn env");

        std::env::remove_var("HARNESS_TEST_LEAK_OPENAI_API_KEY");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains(sentinel) && !stdout.contains("HARNESS_TEST_LEAK_OPENAI_API_KEY"),
            "Child process inherited secret env var!"
        );
    }
}
