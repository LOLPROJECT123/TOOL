//! Prefix-cache discipline (#68).
//!
//! Provider prompt caches (Claude, OpenAI-style, DeepSeek, llama.cpp slots)
//! only help when each request starts with exactly the bytes of the last
//! one. This module fingerprints what a session actually sends — after
//! egress redaction, in the provider's own wire shape — and reports the
//! first place a new request stops matching the previous one.
//!
//! Only SHA-256 hashes are kept, never text. State lives in memory for the
//! life of the gateway (a restart reports `first_request` again).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Hashes of one outbound request: provider+model, system text, and each
/// message exactly as serialized for the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    pub head: String,
    pub system: String,
    pub messages: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrefixReport {
    /// first_request | stable | diverged
    pub status: String,
    /// Leading outbound messages identical to the previous request.
    pub stable_messages: usize,
    /// Outbound message index where the request first differs (0 when the
    /// model or system prompt changed). None unless `diverged`.
    #[serde(default)]
    pub divergence_index: Option<usize>,
    /// model_changed | system_changed | message_changed | history_shortened
    #[serde(default)]
    pub reason: Option<String>,
    pub sent_messages: usize,
}

pub const FIRST: &str = "first_request";
pub const STABLE: &str = "stable";
pub const DIVERGED: &str = "diverged";

fn hash(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        // Length-prefix every part so ("ab","c") never equals ("a","bc").
        h.update((p.len() as u64).to_le_bytes());
        h.update(p);
    }
    format!("{:x}", h.finalize())
}

/// Fingerprint an outbound request. `system` and `messages` must be the
/// redacted values that go on the wire.
pub fn fingerprint(provider: &str, model: &str, system: &str, messages: &[Value]) -> Fingerprint {
    Fingerprint {
        head: hash(&[provider.as_bytes(), model.as_bytes()]),
        system: hash(&[system.as_bytes()]),
        messages: messages
            .iter()
            .map(|m| hash(&[serde_json::to_vec(m).unwrap_or_default().as_slice()]))
            .collect(),
    }
}

/// OpenAI-style bodies carry the system prompt as messages[0].
pub fn fingerprint_openai(provider: &str, model: &str, messages: &[Value]) -> Fingerprint {
    match messages.split_first() {
        Some((first, rest)) if first["role"] == "system" => {
            fingerprint(provider, model, first["content"].as_str().unwrap_or(""), rest)
        }
        _ => fingerprint(provider, model, "", messages),
    }
}

fn diverged(stable: usize, reason: &str, sent: usize) -> PrefixReport {
    PrefixReport {
        status: DIVERGED.into(),
        stable_messages: stable,
        divergence_index: Some(stable),
        reason: Some(reason.into()),
        sent_messages: sent,
    }
}

/// Compare a request with the previous one from the same session. Adding
/// messages at the end is not divergence; anything else is.
pub fn compare(prev: Option<&Fingerprint>, cur: &Fingerprint) -> PrefixReport {
    let sent = cur.messages.len();
    let Some(prev) = prev else {
        return PrefixReport {
            status: FIRST.into(),
            stable_messages: 0,
            divergence_index: None,
            reason: None,
            sent_messages: sent,
        };
    };
    if prev.head != cur.head {
        return diverged(0, "model_changed", sent);
    }
    if prev.system != cur.system {
        return diverged(0, "system_changed", sent);
    }
    let common = prev.messages.len().min(sent);
    if let Some(i) = (0..common).find(|&i| prev.messages[i] != cur.messages[i]) {
        return diverged(i, "message_changed", sent);
    }
    if sent < prev.messages.len() {
        return diverged(sent, "history_shortened", sent);
    }
    PrefixReport {
        status: STABLE.into(),
        stable_messages: common,
        divergence_index: None,
        reason: None,
        sent_messages: sent,
    }
}

/// Sessions remembered at once; the least recently used is dropped first.
const MAX_SESSIONS: usize = 512;

struct Tracker {
    tick: u64,
    by_session: HashMap<String, (u64, Fingerprint)>,
}

fn tracker() -> &'static Mutex<Tracker> {
    static T: OnceLock<Mutex<Tracker>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(Tracker { tick: 0, by_session: HashMap::new() }))
}

/// Record this session's request and report how it relates to the last one.
pub fn observe(session_id: &str, fp: Fingerprint) -> PrefixReport {
    let mut t = tracker().lock().unwrap_or_else(|p| p.into_inner());
    let report = compare(t.by_session.get(session_id).map(|(_, f)| f), &fp);
    t.tick += 1;
    let tick = t.tick;
    if !t.by_session.contains_key(session_id) && t.by_session.len() >= MAX_SESSIONS {
        if let Some(oldest) = t.by_session.iter().min_by_key(|(_, (k, _))| *k).map(|(s, _)| s.clone()) {
            t.by_session.remove(&oldest);
        }
    }
    t.by_session.insert(session_id.to_string(), (tick, fp));
    report
}
