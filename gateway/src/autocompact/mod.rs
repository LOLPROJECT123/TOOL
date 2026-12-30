//! Automatic compaction (#145): when a chat nears its model's window, earlier
//! messages are tucked away before the next message is sent.
//!
//! It happens only against a window that is really known, never calls a model,
//! and keeps every original (`runtime::offload`).

pub mod prune;
pub mod routes;
pub mod store;

#[cfg(test)]
mod tests;

pub use routes::routes;

use crate::api::AppState;
use crate::context_view::store as context;
use crate::model_picker::gather::Engines;
use crate::db::Database;
use crate::memory::curated::{reference_block, OWNER_ID, PROMPT_MAX_BYTES, PROMPT_MAX_NOTES};
use crate::providers::replay::ReplayHistory;
use crate::providers::{approx_tokens, ChatMessage};
use crate::runtime::offload::{OFFLOAD_THRESHOLD_BYTES, POINTER_MAX_BYTES};
use crate::runtime::small_window::{is_local_provider, profile_for_request, SmallWindowProfile, TruncationContract};
use crate::runtime::{compile_capped, CompactOptions, CompactionResult, History, SummaryLimit};
use crate::skill_packs::prompt::PROMPT_MAX_BYTES as SKILLS_MAX_BYTES;
use crate::usage_meter::window::{catalogue_window, engine_window};
use crate::usage_meter::{Source, Value, TOKENS};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

/// Room kept for the reply: this, or a quarter of a small window.
const RESERVE: i64 = 4096;
const SHARE_PERCENT: i64 = 85;
/// "Soon" from this much of the threshold on.
const SOON_PERCENT: i64 = 90;

pub const COMPACTED: &str =
    "Earlier messages were tucked away before sending, to fit the model's window. Undo puts back the latest round.";
const CANNOT_HELP: &str = "The chat is near the model's window, and tucking away more would not make room: \
     the pinned and recent messages, the summary and notes take it up. Unpin something or start a new chat.";

pub const PINNED_TOO_MUCH: &str = "Pinned messages take up too much of the model's window, \
     so the request does not fit it. Unpin something or start a new chat.";

/// What chats have been told (by database, chat and notice), until they are
/// back under the threshold.
static TOLD: LazyLock<Mutex<HashSet<(PathBuf, String, &'static str)>>> = LazyLock::new(Mutex::default);

/// What a test does while a chat's first frame is being written.
#[cfg(test)]
type Hooks = HashMap<(PathBuf, String), Box<dyn FnOnce() + Send>>;
#[cfg(test)]
pub(crate) static BEFORE_FIRST_FRAME: LazyLock<Mutex<Hooks>> = LazyLock::new(Mutex::default);

/// The owner's limit, when it and not the window decides where compaction
/// starts.
fn own_limit(window: i64, limit: Option<i64>) -> Option<i64> {
    limit.filter(|l| *l < threshold(window, None))
}

/// `text`, naming the owner's limit in place of the window where that decided.
fn worded(text: &str, limit: Option<i64>) -> String {
    match limit {
        None => text.to_string(),
        Some(n) => text
            .replace("to fit the model's window", &format!("to stay under your limit of {n} tokens"))
            .replace("near the model's window", &format!("near your limit of {n} tokens")),
    }
}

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

/// The last window Ollama reported for a model, by address and model. In
/// memory only: it unloads an idle model and then says nothing about it.
static REPORTED: LazyLock<Mutex<HashMap<(String, String), (u64, String)>>> = LazyLock::new(Mutex::default);

/// The window the loaded engine reports, else the one the request names, else
/// the catalogue's, else what Ollama last reported for the model, else unknown.
pub async fn window(state: &AppState, target: &Target<'_>) -> Value {
    let now = chrono::Utc::now().to_rfc3339();
    let mut ollama = None;
    if let Some(engines) = engines_for(target.provider, target.endpoint) {
        let key = (target.provider == "ollama").then(|| (engines.ollama.clone(), target.model.to_string()));
        if let Some(n) = engine_window(&engines, target.provider, target.model).await {
            if let Some(key) = key {
                REPORTED.lock().unwrap_or_else(|e| e.into_inner()).insert(key, (n, now.clone()));
            }
            return Value::estimated(n as f64, Source::EngineReported, &now, TOKENS);
        }
        ollama = key;
    }
    if let Some(n) = target.stated.filter(|n| *n > 0) {
        return Value::exact(n as f64, Source::OwnerEntered, &now, TOKENS);
    }
    if let Some(value) = catalogue_window(&state.pricing, target.provider, target.model, &now) {
        return value;
    }
    let last = ollama.and_then(|key| REPORTED.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned());
    match last {
        Some((n, at)) => Value::estimated(n as f64, Source::EngineReported, &at, TOKENS),
        None => Value::unknown(TOKENS),
    }
}

/// Tokens the next request is likely to carry: the history's estimate, or
/// what the last reply's request was reported to take plus everything added
/// since, whichever is more. A report from before a compaction is not used.
///
/// That request's message was sent whole and from now on is cut, so the report
/// loses the same share of itself as the request loses by estimate. The
/// provider's count and the estimate are different measures; a share holds in
/// both. The request's estimate rounds up and the tokens taken off round down,
/// so the size never comes out low for the rounding.
fn next_tokens(state: &AppState, sid: &str, history: &History) -> anyhow::Result<i64> {
    let reported = state.db.with_conn(|c| {
        let mut next = context::row_before(c, sid, i64::MAX)?;
        for _ in 0..20 {
            let Some(row) = next else { break };
            if let Some(n) = row.input_tokens.filter(|n| *n > 0 && row.replied) {
                // By its recorded size, parts outside the history included.
                let held = tokens_of_bytes(row.total_bytes);
                return Ok(Some((row.user_seq, n, held)));
            }
            next = context::row_before(c, sid, row.user_seq)?;
        }
        Ok(None)
    })?;
    let since = reported
        .filter(|(seq, ..)| history.last_summary_seq.is_none_or(|s| s < *seq))
        .map(|(seq, n, held)| {
            let after = history.tokens_after(seq);
            let cut = history.cut_away(seq);
            // At least the messages up to and including it, as they were sent.
            let held = held.max(history.total.saturating_sub(after).saturating_add(cut));
            let off = if cut > 0 { i128::from(n) * i128::from(cut) / i128::from(held) } else { 0 };
            (n - off as i64).saturating_add(after)
        });
    Ok(history.total.max(since.unwrap_or(0)))
}

/// The estimate for text of this many bytes, rounded up.
fn tokens_of_bytes(bytes: i64) -> i64 {
    (bytes.max(0) as f64 / 3.8).ceil() as i64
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
    /// Pinned messages keep the request from fitting the window, compacted or
    /// not.
    #[serde(skip)]
    pub pinned_too_much: bool,
    /// The next request is under the threshold, compacted if it is to be.
    #[serde(skip)]
    pub back_under: bool,
}

/// What would happen to this chat if a short message were sent to `target` now.
pub async fn outlook(state: &AppState, sid: &str, target: &Target<'_>) -> anyhow::Result<Outlook> {
    let window = window(state, target).await;
    // The same cut as a send makes.
    // The settings are the owner's alone, as is the send they answer for.
    let profile = cut_profile(state, sid, target, Some(&window), "", true);
    assess(state, sid, window, profile.as_ref().filter(|p| p.active).map(|p| &p.truncation), false)
}

/// `current_stored`: the message about to be sent is already in the history.
fn assess(
    state: &AppState,
    sid: &str,
    window: Value,
    cut: Option<&TruncationContract>,
    current_stored: bool,
) -> anyhow::Result<Outlook> {
    let setting = state.db.with_conn(|c| Ok(store::effective(c, sid)?))?;
    let size = window.value.map(|w| w as i64);
    let summary = SummaryLimit::of(size, cut);
    // Without a message being sent, the answer is for one that is expected:
    // it decides what stays, and is left out of the size that is named.
    let (history, expected) = if current_stored {
        (crate::runtime::history(&state.db, sid, summary, cut, true)?, 0)
    } else {
        (crate::runtime::history_with_expected_message(&state.db, sid, summary, cut)?, approx_tokens(""))
    };
    let used = next_tokens(state, sid, &history)?;
    let at = size.map(|w| threshold(w, setting.limit_tokens));
    let limit = size.and_then(|w| own_limit(w, setting.limit_tokens));
    let helps = size.zip(at).is_some_and(|(w, at)| history.compaction_helps(used, at, w));
    let on = setting.enabled && !setting.paused;
    let after = match at {
        Some(at) if on && used >= at && helps => used - history.gain().max(0),
        _ => used,
    };
    // Only where the request would fit without them.
    let pinned_too_much =
        on && history.pinned > 0 && size.is_some_and(|w| after >= w && after - history.pinned < w);
    let back_under = at.is_some_and(|at| after < at);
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
        Some(at) if used >= at && !helps => {
            (State::CannotHelp, worded(CANNOT_HELP, limit))
        }
        Some(at) if used >= at => (
            State::NextMessage,
            "Earlier messages will be tucked away before the next message is sent.".to_string(),
        ),
        Some(at) if used >= at.saturating_mul(SOON_PERCENT) / 100 => (
            State::Soon,
            worded("Earlier messages will soon be tucked away to fit the model's window.", limit),
        ),
        Some(_) => (State::Ok, "Nothing needs tucking away yet.".to_string()),
    };
    Ok(Outlook { state: kind, message, window, threshold: at, next_message_tokens: used - expected, pinned_too_much, back_under })
}

/// What `runtime::compile_capped` returns.
pub type Compiled = (Vec<ChatMessage>, Option<CompactionResult>, i64, ReplayHistory);

/// What a send does about compaction.
pub struct Plan {
    /// The database and chat the notices are told to.
    chat: (PathBuf, String),
    compact: bool,
    /// The first send of this chat that finds each of these so.
    tell_cannot_help: bool,
    tell_pinned: bool,
    /// The owner's limit, when that is what decided.
    limit: Option<i64>,
    summary: Option<SummaryLimit>,
}

impl Plan {
    /// The prompt of this send, compacted first if decided. A refused
    /// compaction leaves the history as it is and the message is still sent.
    pub fn compile(&self, db: &Database, sid: &str, context_limit: i64) -> anyhow::Result<Compiled> {
        let ratio = if self.compact { 0.0 } else { f64::INFINITY };
        compile_capped(db, sid, &CompactOptions::new(context_limit, ratio, false), self.summary)
    }

    /// The sentences for the answer, if there is anything to say.
    pub fn notice(&self, compacted: bool) -> Option<String> {
        let first = if compacted { Some(COMPACTED) } else { self.tell_cannot_help.then_some(CANNOT_HELP) };
        let mut said: Vec<String> = first.map(|t| worded(t, self.limit)).into_iter().collect();
        said.extend(self.tell_pinned.then(|| PINNED_TOO_MUCH.to_string()));
        (!said.is_empty()).then(|| said.join(" "))
    }

    /// `notice` as the first frame of a streamed reply carries it.
    pub fn in_first_frame(&self, notice: &Option<String>) -> Option<String> {
        #[cfg(test)]
        {
            let hook = BEFORE_FIRST_FRAME.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.chat);
            if let Some(hook) = hook {
                hook();
            }
        }
        notice.clone()
    }

    /// `notice`, now on its way to the owner: only from here on is what it
    /// says not said again. A send that is refused or fails before this says
    /// it next time.
    pub fn told(&self, notice: Option<String>) -> Option<String> {
        if notice.is_some() {
            let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
            for (kind, says) in [("cannot_help", self.tell_cannot_help), ("pinned", self.tell_pinned)] {
                if says {
                    told.insert((self.chat.0.clone(), self.chat.1.clone(), kind));
                }
            }
        }
        notice
    }
}

/// The smallest window allowed for.
const SMALLEST_WINDOW: i64 = 1024;

/// Whether compaction is on and the chat, with the new message, is long enough
/// to need it in some window.
fn worth_asking(state: &AppState, sid: &str, new_text: &str) -> anyhow::Result<bool> {
    let setting = state.db.with_conn(|c| Ok(store::effective(c, sid)?))?;
    if !setting.enabled || setting.paused {
        return Ok(false);
    }
    let history = crate::runtime::history(&state.db, sid, None, None, false)?;
    let used = next_tokens(state, sid, &history)?.saturating_add(approx_tokens(new_text));
    Ok(used >= threshold(SMALLEST_WINDOW, setting.limit_tokens))
}

/// What a send learned about the window before it stored anything.
pub struct Asked {
    pub window: Value,
    /// Compaction needs it. Otherwise it was asked for the cut alone.
    compaction: bool,
}

/// The window, when compaction or the small-window cut will need it. This is
/// the only wait of the whole decision and belongs BEFORE the run is reserved
/// and the message is stored: a client that leaves meanwhile leaves nothing
/// half done. `owner_privacy`: the privacy class of an owner's send, whose
/// notes and skills are put in front.
pub async fn ask(
    state: &AppState,
    sid: &str,
    target: &Target<'_>,
    new_text: &str,
    owner_privacy: Option<&str>,
) -> Option<Asked> {
    // A short chat is under any window's threshold and has nothing to cut: no
    // engine is asked for it.
    let compaction = worth_asking(state, sid, new_text).unwrap_or_else(|e| {
        tracing::warn!(session_id = sid, error = %e, "auto-compaction: not decided; history left unchanged");
        false
    });
    let cut = || {
        cut_needs_window(state, sid, target, new_text, owner_privacy).unwrap_or_else(|e| {
            tracing::warn!(session_id = sid, error = %e, "small window: not asked; 16384 tokens are counted with");
            false
        })
    };
    if !compaction && !cut() {
        return None;
    }
    Some(Asked { window: window(state, target).await, compaction })
}

/// Whether the window of a local engine could change what a send without a
/// stated limit is cut to: something is over what the smallest window takes, or
/// could be. Any summary and any skill of the chat count, as their room depends
/// on the window.
fn cut_needs_window(
    state: &AppState,
    sid: &str,
    target: &Target<'_>,
    new_text: &str,
    owner_privacy: Option<&str>,
) -> anyhow::Result<bool> {
    if target.stated.is_some() || !is_local_provider(target.provider) {
        return Ok(false);
    }
    let smallest = SmallWindowProfile::for_context_limit(0);
    let (bytes, lines) = (smallest.truncation.max_bytes, smallest.truncation.max_lines);
    let over = |text: &str| text.len() > bytes || text.lines().count() > lines;
    let history_over = state.db.list_events_since(sid, 0)?.iter().filter(|e| !e.compacted || e.pinned).any(|e| {
        let text = e.payload["text"].as_str().unwrap_or("");
        match e.event_type.as_str() {
            "message" => over(text),
            // A large one goes out as a short pointer, unless it is pinned.
            "tool_output" if !e.pinned && text.len() > OFFLOAD_THRESHOLD_BYTES => false,
            "tool_output" => over(&format!("[Tool output: {}]\n{text}", e.payload["tool"].as_str().unwrap_or("tool"))),
            "compaction_summary" => true,
            _ => false,
        }
    });
    if history_over || over(new_text) {
        return Ok(true);
    }
    // Notes and skills are put in front of the owner's sends only.
    let Some(privacy) = owner_privacy else { return Ok(false) };
    if crate::skill_packs::store::session_skills(&state.db, sid).is_ok_and(|all| all.iter().any(|s| s.on)) {
        return Ok(true);
    }
    let now = chrono::Utc::now().timestamp();
    let notes = state
        .durable
        .memory_store()
        .approved_for_prompt(OWNER_ID, sid, privacy, now, PROMPT_MAX_NOTES)
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    // Notes that the smallest window has no room for beside its preamble.
    Ok(reference_block(&notes, PROMPT_MAX_BYTES, PROMPT_MAX_NOTES + 1)
        .is_some_and(|block| block.len() + smallest.preamble.len() + 2 > bytes))
}

/// The window counted with for a local provider when none is named or reported.
const FALLBACK_WINDOW: i64 = 16384;

/// The small-window profile of a request to `target`: made for the window the
/// request names, else for the one a local engine reports (see `may_use`), else
/// for 16384 tokens. `window` is what `window` answered, if it was asked;
/// `new_text` is the message being sent, not yet stored; `owner`: the owner
/// sends it, so notes and skills may be put in front.
pub fn cut_profile(
    state: &AppState,
    sid: &str,
    target: &Target<'_>,
    window: Option<&Value>,
    new_text: &str,
    owner: bool,
) -> Option<SmallWindowProfile> {
    let reported = window.filter(|w| w.source == Some(Source::EngineReported)).and_then(|w| w.value).map(|n| n as i64);
    let size = target.stated.or_else(|| {
        reported.filter(|n| {
            may_use(state, sid, *n, new_text, owner).unwrap_or_else(|e| {
                tracing::warn!(session_id = sid, error = %e, "small window: 16384 tokens are counted with");
                false
            })
        })
    });
    profile_for_request(target.stated, target.provider, size.unwrap_or(FALLBACK_WINDOW))
}

/// Whether the cut may be made for the `reported` window. A window larger than
/// the fallback is used only if what would then be sent, nothing cut, stays
/// under its threshold: the history, less what compaction would free for this
/// send, and the most that can be put in front. A smaller one is always used.
fn may_use(state: &AppState, sid: &str, reported: i64, new_text: &str, owner: bool) -> anyhow::Result<bool> {
    if reported <= FALLBACK_WINDOW {
        return Ok(true);
    }
    let setting = state.db.with_conn(|c| Ok(store::effective(c, sid)?))?;
    let summary = SummaryLimit::of(Some(reported), None);
    let history = crate::runtime::history_with_expected_message(&state.db, sid, summary, None)?;
    let mut used = next_tokens(state, sid, &history)?.saturating_add(approx_tokens(new_text) - approx_tokens(""));
    // As `assess` decides it.
    let at = threshold(reported, setting.limit_tokens);
    // Nor does `decide` compact while a reply to this chat is being written.
    let replying = state.db.get_session(sid)?.is_none_or(|s| s.status == "running");
    let compacts = !replying && setting.enabled && !setting.paused;
    if compacts && used >= at && history.compaction_helps(used, at, reported) {
        used -= history.gain().max(0);
    }
    // By the maximum of each, whether or not as much is there.
    let mut front = 0;
    if owner {
        front += PROMPT_MAX_BYTES;
        // A list that cannot be read counts as a skill being on.
        let skills = crate::skill_packs::store::session_skills(&state.db, sid);
        if skills.map_or(true, |all| all.iter().any(|s| s.on)) {
            front += SKILLS_MAX_BYTES;
        }
    }
    // A pinned large tool result is counted above as a pointer and sent whole.
    let pinned: usize = state
        .db
        .list_events_since(sid, 0)?
        .iter()
        .filter(|e| e.pinned && e.event_type == "tool_output")
        .filter_map(|e| e.payload["text"].as_str())
        .filter(|text| text.len() > OFFLOAD_THRESHOLD_BYTES)
        .map(|text| text.len() - POINTER_MAX_BYTES)
        .sum();
    Ok(used.saturating_add(tokens_of_bytes((front + pinned) as i64)) < threshold(reported, None))
}

/// Decided after the new message is stored and before it is sent, without
/// waiting. `asked` is what `ask` returned, `stated` the window the request
/// names, `cut` the small-window cut of this request. `running`: a reply to
/// this chat is already being written, so nothing is touched.
pub fn decide(
    state: &AppState,
    sid: &str,
    asked: Option<Asked>,
    stated: Option<i64>,
    cut: Option<&TruncationContract>,
    running: bool,
) -> Plan {
    let size = asked.as_ref().and_then(|a| a.window.value).map(|w| w as i64).or(stated.filter(|n| *n > 0));
    let mut plan = Plan {
        chat: (state.config.db_path.clone(), sid.to_string()),
        compact: false,
        tell_cannot_help: false,
        tell_pinned: false,
        limit: None,
        summary: SummaryLimit::of(size, cut),
    };
    // An answer asked for the cut alone is no reason to act.
    let Some(window) = asked.filter(|a| a.compaction && !running).map(|a| a.window) else {
        return plan;
    };
    let decided = state.db.with_conn(|c| Ok(store::effective(c, sid)?)).and_then(|setting| {
        plan.limit = size.and_then(|w| own_limit(w, setting.limit_tokens));
        assess(state, sid, window, cut, true)
    });
    match decided {
        Ok(o) => {
            plan.compact = o.state == State::NextMessage;
            let chat = |notice| (state.config.db_path.clone(), sid.to_string(), notice);
            let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
            if o.back_under {
                told.remove(&chat("pinned"));
                told.remove(&chat("cannot_help"));
            }
            // Pinned messages that fill the window say more than the other.
            if o.pinned_too_much {
                plan.tell_pinned = !told.contains(&chat("pinned"));
            } else if o.state == State::CannotHelp {
                plan.tell_cannot_help = !told.contains(&chat("cannot_help"));
            }
        }
        Err(e) => tracing::warn!(session_id = sid, error = %e, "auto-compaction: not decided; history left unchanged"),
    }
    plan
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
