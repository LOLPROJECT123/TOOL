//! Automatic compaction (#145): when a chat nears its model's window, earlier
//! messages are tucked away before the next message is sent.
//!
//! It happens only against a window that is really known, never calls a model,
//! and keeps every original (`runtime::offload`).

pub mod routes;
pub mod store;

#[cfg(test)]
mod tests;

pub use routes::routes;

use crate::api::AppState;
use crate::context_view::store as context;
use crate::model_picker::gather::Engines;
use crate::runtime::{CompactOptions, History};
use crate::usage_meter::window::{catalogue_window, engine_window};
use crate::usage_meter::{Source, Value, TOKENS};
use serde::Serialize;

/// Room kept for the reply: this, or a quarter of a small window.
const RESERVE: i64 = 4096;
const SHARE_PERCENT: i64 = 85;
/// "Soon" from this much of the threshold on.
const SOON_PERCENT: i64 = 90;

pub const COMPACTED: &str =
    "Earlier messages were tucked away before sending, to fit the model's window. Undo puts them back.";
const CANNOT_HELP: &str = "The chat is near the model's window, and tucking away more would not make room: \
     the pinned and recent messages, earlier summaries and notes take it up. Unpin something or start a new chat.";

/// Where compaction starts: 85% of the window or the window less the reply's
/// room, whichever is lower, and the owner's own limit if that is lower still.
pub fn threshold(window: i64, limit: Option<i64>) -> i64 {
    let share = window.saturating_mul(SHARE_PERCENT) / 100;
    let room = window - RESERVE.min(window / 4);
    share.min(room).min(limit.unwrap_or(i64::MAX))
}

/// The model the next message goes to.
pub struct Target<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    /// The window the request names.
    pub stated: Option<i64>,
    /// The address the request names.
    pub endpoint: Option<&'a str>,
}

/// The engines to ask about their window: only on this computer. `None` for
/// an address elsewhere.
fn engines_for(provider: &str, endpoint: Option<&str>) -> Option<Engines> {
    let mut engines = Engines::default();
    let Some(address) = endpoint.map(str::trim).filter(|e| !e.is_empty()) else {
        return Some(engines);
    };
    let url = reqwest::Url::parse(address).ok()?;
    let host = url.host_str()?.trim_start_matches('[').trim_end_matches(']').to_string();
    if !crate::auth::is_loopback_host(&host) {
        return None;
    }
    let root = address.trim_end_matches('/').trim_end_matches("/v1").to_string();
    match provider {
        "ollama" => engines.ollama = root,
        "llamacpp" => engines.llamacpp = root,
        _ => {}
    }
    Some(engines)
}

/// The window the loaded engine reports, else the one the request names, else
/// the catalogue's, else unknown.
pub async fn window(state: &AppState, target: &Target<'_>) -> Value {
    let now = chrono::Utc::now().to_rfc3339();
    if let Some(engines) = engines_for(target.provider, target.endpoint) {
        if let Some(n) = engine_window(&engines, target.provider, target.model).await {
            return Value::estimated(n as f64, Source::EngineReported, &now, TOKENS);
        }
    }
    if let Some(n) = target.stated.filter(|n| *n > 0) {
        return Value::exact(n as f64, Source::OwnerEntered, &now, TOKENS);
    }
    catalogue_window(&state.pricing, target.provider, target.model, &now).unwrap_or_else(|| Value::unknown(TOKENS))
}

/// Tokens the next request is likely to carry: the history's estimate, or
/// what the last reply's request was reported to take plus everything added
/// since, whichever is more. A report from before a compaction is not used.
fn next_tokens(state: &AppState, sid: &str, history: &History) -> anyhow::Result<i64> {
    let reported = state.db.with_conn(|c| {
        let mut next = context::row_before(c, sid, i64::MAX)?;
        for _ in 0..20 {
            let Some(row) = next else { break };
            if let Some(n) = row.input_tokens.filter(|n| *n > 0 && row.replied) {
                return Ok(Some((row.user_seq, n)));
            }
            next = context::row_before(c, sid, row.user_seq)?;
        }
        Ok(None)
    })?;
    let since = reported
        .filter(|(seq, _)| history.last_summary_seq.is_none_or(|s| s < *seq))
        .map(|(seq, n)| n.saturating_add(history.tokens_after(seq)));
    Ok(history.total.max(since.unwrap_or(0)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Off,
    UnknownWindow,
    Ok,
    Soon,
    NextMessage,
    CannotHelp,
}

#[derive(Debug, Clone, Serialize)]
pub struct Outlook {
    pub state: State,
    pub message: String,
    pub window: Value,
    pub threshold: Option<i64>,
    /// What the next request would carry before the new message's own text.
    pub next_message_tokens: i64,
}

/// What would happen to this chat if a message were sent to `target` now.
pub async fn outlook(state: &AppState, sid: &str, target: &Target<'_>) -> anyhow::Result<Outlook> {
    let setting = state.db.with_conn(|c| Ok(store::effective(c, sid)?))?;
    let history = crate::runtime::history(&state.db, sid)?;
    let used = next_tokens(state, sid, &history)?;
    let window = window(state, target).await;
    let at = window.value.map(|w| threshold(w as i64, setting.limit_tokens));
    let (kind, message) = match at {
        _ if setting.paused => (
            State::Off,
            "Automatic compaction is paused for this chat since you put messages back. Turn it on to resume."
                .to_string(),
        ),
        _ if !setting.enabled => (State::Off, "Automatic compaction is off.".to_string()),
        None => (
            State::UnknownWindow,
            "This model's window is unknown, so nothing is compacted automatically. /compact still works.".to_string(),
        ),
        Some(at) if used >= at && !history.compaction_helps(used, at) => (State::CannotHelp, CANNOT_HELP.to_string()),
        Some(at) if used >= at => (
            State::NextMessage,
            "Earlier messages will be tucked away before the next message is sent.".to_string(),
        ),
        Some(at) if used >= at.saturating_mul(SOON_PERCENT) / 100 => (
            State::Soon,
            "Earlier messages will soon be tucked away to fit the model's window.".to_string(),
        ),
        Some(_) => (State::Ok, "Nothing needs tucking away yet.".to_string()),
    };
    Ok(Outlook { state: kind, message, window, threshold: at, next_message_tokens: used })
}

/// What a send does about compaction.
pub struct Plan {
    compact: bool,
    cannot_help: bool,
}

impl Plan {
    pub const NONE: Plan = Plan { compact: false, cannot_help: false };

    /// The options for `runtime::compile_context_with`. A refused compaction
    /// leaves the history as it is and the message is still sent.
    pub fn options(&self, context_limit: i64) -> CompactOptions {
        CompactOptions::new(context_limit, if self.compact { 0.0 } else { f64::INFINITY }, false)
    }

    /// The sentence for the answer, if there is one to say.
    pub fn notice(&self, compacted: bool) -> Option<&'static str> {
        if compacted {
            Some(COMPACTED)
        } else {
            self.cannot_help.then_some(CANNOT_HELP)
        }
    }
}

/// The smallest window allowed for.
const SMALLEST_WINDOW: i64 = 1024;

/// Whether compaction is on and the chat is long enough to need it in some
/// window.
fn worth_asking(state: &AppState, sid: &str) -> anyhow::Result<bool> {
    let setting = state.db.with_conn(|c| Ok(store::effective(c, sid)?))?;
    if !setting.enabled || setting.paused {
        return Ok(false);
    }
    let history = crate::runtime::history(&state.db, sid)?;
    Ok(next_tokens(state, sid, &history)? >= threshold(SMALLEST_WINDOW, setting.limit_tokens))
}

/// Decided after the new message is stored and before it is sent. `running`:
/// a reply to this chat is already being written, so nothing is touched.
pub async fn plan(state: &AppState, sid: &str, target: &Target<'_>, running: bool) -> Plan {
    if running {
        return Plan::NONE;
    }
    // A short chat is under any window's threshold: no engine is asked for it.
    match worth_asking(state, sid) {
        Ok(false) => return Plan::NONE,
        Ok(true) => {}
        Err(e) => {
            tracing::warn!(session_id = sid, error = %e, "auto-compaction: not decided; history left unchanged");
            return Plan::NONE;
        }
    }
    match outlook(state, sid, target).await {
        Ok(o) => Plan { compact: o.state == State::NextMessage, cannot_help: o.state == State::CannotHelp },
        Err(e) => {
            tracing::warn!(session_id = sid, error = %e, "auto-compaction: not decided; history left unchanged");
            Plan::NONE
        }
    }
}

/// A provider's "too long" answer, with what the owner can do about it.
/// Nothing is compacted or sent again because of it.
pub fn explain_too_long(message: String) -> String {
    let lower = message.to_ascii_lowercase();
    let too_long = [
        "context_length_exceeded",
        "maximum context length",
        "prompt is too long",
        "context window",
        "exceeds the maximum number of tokens",
        "exceeds the available context",
    ]
    .iter()
    .any(|m| lower.contains(m));
    if too_long {
        format!("{message} Type /compact to tuck away earlier messages, then send again.")
    } else {
        message
    }
}
