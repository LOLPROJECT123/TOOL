//! Balance adapters (#145): ask DeepSeek, OpenRouter and Ollama Cloud how much
//! money is left, with the key the owner stored, only when the owner turned
//! that on.
//!
//! Off by default, per provider. The hosts are fixed here. A balance is only
//! shown: it never changes routing, limits or the spend ledger. See
//! `docs/provider-balances.md`.

mod fetch;
mod parse;
mod routes;
mod store;

#[cfg(test)]
mod tests;

pub(crate) use parse::scaled;
pub use routes::routes;

use crate::db::Database;
use serde::{Deserialize, Serialize};

/// An automatic question (the owner opened a screen) at most this often.
pub const EVERY_SECS: i64 = 15 * 60;
/// A refresh the owner asked for, at most this often.
pub const REFRESH_SECS: i64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    DeepSeek,
    OpenRouter,
    OllamaCloud,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::DeepSeek, Provider::OpenRouter, Provider::OllamaCloud];

    /// The name in the routes and tables, and the name the key is stored under.
    /// `ollama_cloud` is not `ollama`, which is the engine on this computer.
    pub fn id(self) -> &'static str {
        match self {
            Provider::DeepSeek => "deepseek",
            Provider::OpenRouter => "openrouter",
            Provider::OllamaCloud => "ollama_cloud",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Provider::DeepSeek => "DeepSeek",
            Provider::OpenRouter => "OpenRouter",
            Provider::OllamaCloud => "Ollama Cloud",
        }
    }

    /// The only host this provider's key is sent to.
    pub fn host(self) -> &'static str {
        match self {
            Provider::DeepSeek => "api.deepseek.com",
            Provider::OpenRouter => "openrouter.ai",
            Provider::OllamaCloud => "ollama.com",
        }
    }

    pub fn from_id(id: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.id() == id)
    }
}

/// One amount, shaped like a value in `docs/usage-meter.md`. The number is
/// decimal text, so it is never rounded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Amount {
    /// What the amount is, in plain words.
    pub label: String,
    /// `exact` or `unknown`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub value: Option<String>,
    /// A currency code, or `percent`.
    pub unit: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub measured_at: Option<String>,
    /// Why it is unknown.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub reason: Option<String>,
}

/// The last answer a provider gave.
#[derive(Debug, Clone, PartialEq)]
pub struct Latest {
    pub amounts: Vec<Amount>,
    /// Unix seconds.
    pub measured_at: i64,
    pub old: bool,
}

/// The stored answer for `provider`, for the usage meter's `reported`. It
/// never sends a request.
pub fn latest(db: &Database, provider: &str) -> Option<Latest> {
    let p = Provider::from_id(provider)?;
    let row = store::load(db, p).ok()?;
    let old = row.is_old(chrono::Utc::now().timestamp());
    let answer = row.answer?;
    Some(Latest { amounts: answer.amounts, measured_at: answer.measured_at, old })
}

/// Whether the owner switched the balance check on, and whether TOOL has
/// stopped asking. It never sends a request.
pub fn check_state(db: &Database, provider: &str) -> anyhow::Result<(bool, bool)> {
    let Some(p) = Provider::from_id(provider) else { return Ok((false, false)) };
    let row = store::load(db, p)?;
    Ok((row.enabled, row.stopped.is_some()))
}

/// Records an answer as a round of asking does, for tests of its readers.
/// `late`: the key or the switch changed while the round was under way.
#[cfg(test)]
pub(crate) fn record_for_test(db: &Database, p: Provider, amounts: Vec<Amount>, measured_at: i64, late: bool) -> anyhow::Result<()> {
    store::set_enabled(db, p, true)?;
    let answer = store::Answer { amounts, measured_at, note: Some("PROVIDER-NOTE-TEXT".into()) };
    let generation = store::load(db, p)?.generation - i64::from(late);
    store::record(db, p, generation, &store::Outcome { answer: Some(answer), ..Default::default() })
}

/// Forgets an answer as a new key does, for tests that need to see it succeed.
#[cfg(test)]
pub(crate) fn forget_for_test(db: &Database, p: Provider) -> anyhow::Result<()> {
    store::forget_answer(db, p)
}

/// A key was stored (or removed) under `provider`. A provider TOOL stopped
/// asking is asked again, and the previous key's answer is forgotten. Nothing
/// about the key is read, and a failure never reaches the caller.
pub fn key_stored(db: &Database, provider: &str) {
    let Some(p) = Provider::from_id(provider) else { return };
    if let Err(e) = store::forget_answer(db, p) {
        tracing::warn!(provider = p.id(), error = %e, "balances: could not reset after a key change");
    }
}
