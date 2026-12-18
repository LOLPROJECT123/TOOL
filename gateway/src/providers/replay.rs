//! Reasoning capture and replay (#64).
//!
//! Pure functions only: no I/O, no network. The rules:
//! - Reasoning is kept in the provider's own format, tagged with the
//!   provider, model, endpoint, privacy class and a fingerprint of the
//!   system prompt that produced it.
//! - It is replayed only to the exact same provider/model/endpoint/privacy
//!   class and system prompt, and only for formats checked against the
//!   provider's official docs (today: Anthropic content blocks).
//! - It is never converted into another provider's message content.
//! - Anything that would have to be edited before sending (canary, secret
//!   redaction, transcript changed) is dropped together with every older
//!   reasoning record, so what is sent is always an unbroken, unmodified run.
//! - After compaction (or a branch of a compacted chat) nothing is replayed.
//! - Inline `<think>…</think>` text is never shown, stored as visible text,
//!   or replayed.

use super::ChatMessage;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Anthropic Messages API `content` array, kept exactly as returned.
pub const FORMAT_ANTHROPIC: &str = "anthropic_content_v1";
/// Inline `<think>` text from a local OpenAI-compatible engine.
pub const FORMAT_THINK_TAGS: &str = "think_tags";
/// `reasoning_content` / `reasoning` / inline think text from a remote
/// OpenAI-compatible API.
pub const FORMAT_OPENAI_REASONING: &str = "openai_compat_reasoning";
/// Gemini `parts` that carried `thought` or `thoughtSignature`.
pub const FORMAT_GEMINI_PARTS: &str = "gemini_parts";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningRecord {
    pub provider: String,
    pub model: String,
    /// Normalized endpoint override ("" = provider default).
    pub endpoint: String,
    pub local_only: bool,
    /// sha256 of the exact system prompt sent with the request.
    pub system_fp: String,
    pub format: String,
    pub native: Value,
}

/// Stored reasoning aligned with the compiled context messages.
#[derive(Debug, Clone, Default)]
pub struct ReplayHistory {
    /// One entry per context message (None = nothing stored / not assistant).
    pub records: Vec<Option<ReasoningRecord>>,
    /// True when earlier turns were compacted, summarized or branched from a
    /// compacted chat: the prefix the reasoning was produced against is gone.
    pub history_rewritten: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReplayTarget {
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub local_only: bool,
    pub system_fp: String,
}

pub fn normalize_endpoint(ep: Option<&str>) -> String {
    ep.map(|e| e.trim().trim_end_matches('/'))
        .filter(|e| !e.is_empty())
        .unwrap_or("")
        .to_string()
}

pub fn fingerprint(system: &str) -> String {
    let mut h = Sha256::new();
    h.update(system.as_bytes());
    format!("{:x}", h.finalize())
}

/// Formats whose multi-turn replay rules were checked against official
/// provider docs. Everything else is stored locally and never replayed.
pub fn replay_verified(provider: &str, format: &str) -> bool {
    provider == "claude" && format == FORMAT_ANTHROPIC
}

pub fn replayable(rec: &ReasoningRecord, target: &ReplayTarget) -> bool {
    replay_verified(&rec.provider, &rec.format)
        && rec.provider == target.provider
        && rec.model == target.model
        && rec.endpoint == target.endpoint
        && rec.local_only == target.local_only
        && rec.system_fp == target.system_fp
}

fn for_each_string<'a>(v: &'a Value, f: &mut dyn FnMut(&'a str) -> bool) -> bool {
    match v {
        Value::String(s) => f(s),
        Value::Array(a) => a.iter().all(|x| for_each_string(x, f)),
        Value::Object(o) => o.values().all(|x| for_each_string(x, f)),
        _ => true,
    }
}

/// True when every string in the native blocks would leave the egress gate
/// unchanged: no canary, nothing the secret/PII redactor would rewrite.
/// Signed blocks cannot be edited, so "unclean" means "drop", never "fix".
pub fn native_is_clean(native: &Value) -> bool {
    for_each_string(native, &mut |s| {
        !crate::egress::contains_canary(s) && crate::egress::redact_secrets_and_pii(s).0 == s
    })
}

/// Visible text of an Anthropic `content` array: every `text` block, in order.
pub fn anthropic_visible_text(content: &Value) -> String {
    content
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

/// Parse an Anthropic Messages response: (visible text, native content).
/// Fixes the old "first block only" bug where a leading thinking block gave
/// an empty reply.
pub fn parse_anthropic(json: &Value) -> (String, Option<Value>) {
    let content = &json["content"];
    let native = content.is_array().then(|| content.clone());
    (anthropic_visible_text(content), native)
}

/// Parse a Gemini generateContent response: (visible text, native parts if
/// any part carried a thought or thought signature). Thought parts are never
/// visible text.
pub fn parse_gemini(json: &Value) -> (String, Option<Value>) {
    let parts = &json["candidates"][0]["content"]["parts"];
    let Some(arr) = parts.as_array() else {
        return (String::new(), None);
    };
    let text = arr
        .iter()
        .filter(|p| p["thought"] != Value::Bool(true))
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("");
    let has_thought = arr
        .iter()
        .any(|p| p["thought"] == Value::Bool(true) || p.get("thoughtSignature").is_some());
    (text, has_thought.then(|| parts.clone()))
}

/// The exact `system` string the Claude path sends.
pub fn anthropic_system(explanation_level: &str, messages: &[ChatMessage]) -> String {
    let mut parts = vec![super::explanation_system_prompt(explanation_level).to_string()];
    parts.extend(messages.iter().filter(|m| m.role == "system").map(|m| m.content.clone()));
    parts.join("\n\n")
}

/// Anthropic `messages`: assistant turns with replay go back exactly as the
/// API returned them; everything else is plain text.
pub fn anthropic_messages(messages: &[ChatMessage], replay: &[Option<Value>]) -> Vec<Value> {
    messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role != "system")
        .map(|(i, m)| {
            let role = if m.role == "assistant" { "assistant" } else { "user" };
            match replay.get(i).and_then(|r| r.as_ref()) {
                Some(native) if role == "assistant" => serde_json::json!({ "role": role, "content": native }),
                _ => serde_json::json!({ "role": role, "content": m.content }),
            }
        })
        .collect()
}

/// Choose what to replay, newest first. Stops at the first assistant turn
/// that cannot be replayed unmodified, so older reasoning is left out too
/// (the run of reasoning sent is always unbroken). `messages` must be the
/// already-redacted outbound messages.
pub fn select_replay(messages: &[ChatMessage], history: &ReplayHistory, target: &ReplayTarget) -> Vec<Option<Value>> {
    let mut out = vec![None; messages.len()];
    if history.history_rewritten || history.records.len() != messages.len() {
        return out;
    }
    for i in (0..messages.len()).rev() {
        if messages[i].role != "assistant" {
            continue;
        }
        match history.records[i].as_ref() {
            Some(rec)
                if replayable(rec, target)
                    && native_is_clean(&rec.native)
                    && anthropic_visible_text(&rec.native) == messages[i].content =>
            {
                out[i] = Some(rec.native.clone())
            }
            _ => break,
        }
    }
    out
}

/// Streaming-safe `<think>…</think>` filter. Tags split across chunks are
/// handled; whitespace right after a closed block is not shown.
#[derive(Debug, Default)]
pub struct ThinkFilter {
    in_think: bool,
    pending: String,
    reasoning: String,
    skip_ws: bool,
}

const OPEN: &str = "<think>";
const CLOSE: &str = "</think>";

impl ThinkFilter {
    pub fn new() -> Self {
        Self::default()
    }

    fn route(&mut self, s: &str, out: &mut String) {
        if self.in_think {
            self.reasoning.push_str(s);
        } else if self.skip_ws {
            let t = s.trim_start();
            if !t.is_empty() {
                self.skip_ws = false;
                out.push_str(t);
            }
        } else {
            out.push_str(s);
        }
    }

    /// Feed a chunk; returns the text that may be shown now.
    pub fn push(&mut self, chunk: &str) -> String {
        self.pending.push_str(chunk);
        let mut out = String::new();
        loop {
            let tag = if self.in_think { CLOSE } else { OPEN };
            if let Some(pos) = self.pending.find(tag) {
                let before: String = self.pending[..pos].to_string();
                self.route(&before, &mut out);
                self.pending.drain(..pos + tag.len());
                self.in_think = !self.in_think;
                if !self.in_think {
                    self.skip_ws = true;
                }
                continue;
            }
            // Hold back a suffix that could be the start of the tag (ASCII,
            // so the cut is always on a char boundary).
            let keep = (1..tag.len()).rev().find(|&k| self.pending.ends_with(&tag[..k])).unwrap_or(0);
            let cut = self.pending.len() - keep;
            let flush: String = self.pending[..cut].to_string();
            self.route(&flush, &mut out);
            self.pending.drain(..cut);
            return out;
        }
    }

    /// End of stream: flush held-back text (an unclosed block stays reasoning).
    pub fn finish(&mut self) -> String {
        let rest = std::mem::take(&mut self.pending);
        let mut out = String::new();
        self.route(&rest, &mut out);
        out
    }

    pub fn reasoning(&self) -> Option<String> {
        let r = self.reasoning.trim();
        (!r.is_empty()).then(|| r.to_string())
    }
}

/// Non-streaming strip: (visible text, reasoning). Also handles output that
/// starts mid-reasoning and only has a closing `</think>` (templates that
/// pre-fill the opening tag).
pub fn strip_think(raw: &str) -> (String, Option<String>) {
    let mut f = ThinkFilter::new();
    let close = raw.find(CLOSE);
    let open = raw.find(OPEN);
    let body = match (close, open) {
        (Some(c), o) if o.map_or(true, |o| c < o) => {
            f.reasoning.push_str(&raw[..c]);
            f.skip_ws = true;
            &raw[c + CLOSE.len()..]
        }
        _ => raw,
    };
    let mut visible = f.push(body);
    visible.push_str(&f.finish());
    (visible, f.reasoning())
}

pub fn target_for(req: &super::GenerationRequest, system: &str) -> ReplayTarget {
    ReplayTarget {
        provider: req.provider.clone(),
        model: req.model_id.clone(),
        endpoint: normalize_endpoint(req.endpoint.as_deref()),
        local_only: req.privacy_class == "local_only",
        system_fp: fingerprint(system),
    }
}

pub fn record(target: &ReplayTarget, format: &str, native: Value) -> ReasoningRecord {
    ReasoningRecord {
        provider: target.provider.clone(),
        model: target.model.clone(),
        endpoint: target.endpoint.clone(),
        local_only: target.local_only,
        system_fp: target.system_fp.clone(),
        format: format.to_string(),
        native,
    }
}

/// Record for inline think text from a local engine (stored, never replayed).
pub fn think_record(req: &super::GenerationRequest, reasoning: Option<String>) -> Option<ReasoningRecord> {
    let r = reasoning?;
    let t = target_for(req, super::explanation_system_prompt(&req.explanation_level));
    Some(record(&t, FORMAT_THINK_TAGS, serde_json::json!({ "text": r })))
}

#[cfg(test)]
#[path = "replay_tests.rs"]
mod tests;
