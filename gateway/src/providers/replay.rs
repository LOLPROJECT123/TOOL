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
    let known = crate::sandbox::secret_values();
    for_each_string(native, &mut |s| {
        !crate::egress::contains_canary(s) && crate::sandbox::redact_known(s, &known) == s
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

/// Why a reply ended, as far as the provider says (#48). Anything not listed
/// is a complete reply: nothing is guessed from the text.
#[derive(Debug, Clone, PartialEq)]
pub enum Stop {
    Complete,
    /// The length limit cut the reply off.
    CutOff,
    /// The provider declined. `explanation` is its own text, not yet cleaned.
    Declined { category: Option<String>, explanation: Option<String> },
}

fn text_of(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.trim().is_empty()).map(str::to_string)
}

/// Anthropic Messages: `stop_reason` alone says whether it was a refusal
/// (platform.claude.com/docs/en/build-with-claude/refusals-and-fallback).
pub fn anthropic_stop(json: &Value) -> Stop {
    match json["stop_reason"].as_str() {
        Some("refusal") => Stop::Declined {
            category: text_of(&json["stop_details"]["category"]),
            explanation: text_of(&json["stop_details"]["explanation"]),
        },
        Some("max_tokens" | "model_context_window_exceeded") => Stop::CutOff,
        _ => Stop::Complete,
    }
}

/// Gemini generateContent: a blocked prompt (`promptFeedback.blockReason`) or
/// a `finishReason` that names a content block (aistudio.google.com/api-reference/generate-content).
pub fn gemini_stop(json: &Value) -> Stop {
    let feedback = &json["promptFeedback"];
    if let Some(reason) = feedback["blockReason"].as_str().filter(|r| !r.ends_with("_UNSPECIFIED")) {
        return Stop::Declined {
            category: Some(reason.to_string()),
            explanation: text_of(&feedback["blockReasonMessage"]),
        };
    }
    let candidate = &json["candidates"][0];
    match candidate["finishReason"].as_str() {
        Some(
            reason @ ("SAFETY" | "RECITATION" | "LANGUAGE" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
            | "MODEL_ARMOR" | "IMAGE_SAFETY" | "IMAGE_PROHIBITED_CONTENT" | "IMAGE_RECITATION" | "ESCALATION"
            | "PUP_LIMITED_DISABLED"),
        ) => Stop::Declined {
            category: Some(reason.to_string()),
            explanation: text_of(&candidate["finishMessage"]),
        },
        Some("MAX_TOKENS" | "CONTINUATION") => Stop::CutOff,
        _ => Stop::Complete,
    }
}

/// One OpenAI chat-completions choice, or one streamed chunk of it:
/// `refusal` text, or `finish_reason` "content_filter" / "length"
/// (developers.openai.com/api/reference/resources/chat).
pub fn openai_stop(choice: &Value) -> Stop {
    let refusal = text_of(&choice["message"]["refusal"]).or_else(|| text_of(&choice["delta"]["refusal"]));
    if refusal.is_some() {
        return Stop::Declined { category: Some("refusal".into()), explanation: refusal };
    }
    match choice["finish_reason"].as_str() {
        Some("content_filter") => Stop::Declined { category: Some("content_filter".into()), explanation: None },
        Some("length") => Stop::CutOff,
        _ => Stop::Complete,
    }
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
    let mut parts: Vec<String> =
        super::tool_prompt(explanation_level).map(str::to_string).into_iter().collect();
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

/// True when an Anthropic request carried replayed blocks (any assistant
/// turn sent as a content array).
pub fn body_has_replay(body: &Value) -> bool {
    body["messages"]
        .as_array()
        .is_some_and(|m| m.iter().any(|x| x["role"] == "assistant" && x["content"].is_array()))
}

/// One retry without replayed thinking: only for a 400 that names thinking
/// blocks (e.g. "bound to a different conversation"), and only if this
/// request replayed something.
pub fn should_retry_without_thinking(status: u16, message: &str, body: &Value) -> bool {
    let m = message.to_ascii_lowercase();
    status == 400
        && body_has_replay(body)
        && (m.contains("thinking") || m.contains("bound to a different conversation") || m.contains("signature"))
}

/// Streaming-safe `<think>…</think>` filter.
///
/// A think block counts as reasoning **only at the very start of the reply**
/// (after optional whitespace). Anywhere else — prose, code blocks, a reply
/// that explains the tags — `<think>` and `</think>` are ordinary answer text
/// and pass through unchanged. Tags split across chunks are handled; the
/// whitespace right after a leading block is not shown. A leading block that
/// never closes (reply cut off while thinking) stays reasoning.
#[derive(Debug, Default)]
pub struct ThinkFilter {
    phase: Phase,
    pending: String,
    reasoning: String,
    skip_ws: bool,
}

#[derive(Debug, Default, PartialEq)]
enum Phase {
    /// Nothing but whitespace (or a partial `<think>`) seen so far.
    #[default]
    Start,
    /// Inside the leading think block.
    Think,
    /// Everything from here on is answer text.
    Visible,
}

const OPEN: &str = "<think>";
const CLOSE: &str = "</think>";

impl ThinkFilter {
    pub fn new() -> Self {
        Self::default()
    }

    fn show(&mut self, s: &str, out: &mut String) {
        if self.skip_ws {
            let t = s.trim_start();
            if t.is_empty() {
                return;
            }
            self.skip_ws = false;
            out.push_str(t);
        } else {
            out.push_str(s);
        }
    }

    /// Feed a chunk; returns the text that may be shown now.
    pub fn push(&mut self, chunk: &str) -> String {
        self.pending.push_str(chunk);
        let mut out = String::new();
        loop {
            match self.phase {
                Phase::Start => {
                    let t = self.pending.trim_start();
                    if let Some(rest) = t.strip_prefix(OPEN) {
                        self.pending = rest.to_string();
                        self.phase = Phase::Think;
                        continue;
                    }
                    if t.is_empty() || OPEN.starts_with(t) {
                        return out; // still undecided: hold back
                    }
                    self.phase = Phase::Visible;
                }
                Phase::Think => {
                    if let Some(pos) = self.pending.find(CLOSE) {
                        self.reasoning.push_str(&self.pending[..pos]);
                        self.pending = self.pending[pos + CLOSE.len()..].to_string();
                        self.phase = Phase::Visible;
                        self.skip_ws = true;
                        continue;
                    }
                    // Hold back a suffix that could start `</think>` (ASCII,
                    // so the cut is on a char boundary).
                    let keep = (1..CLOSE.len()).rev().find(|&k| self.pending.ends_with(&CLOSE[..k])).unwrap_or(0);
                    let cut = self.pending.len() - keep;
                    self.reasoning.push_str(&self.pending[..cut]);
                    self.pending.drain(..cut);
                    return out;
                }
                Phase::Visible => {
                    let rest = std::mem::take(&mut self.pending);
                    self.show(&rest, &mut out);
                    return out;
                }
            }
        }
    }

    /// End of stream: flush held-back text.
    pub fn finish(&mut self) -> String {
        let rest = std::mem::take(&mut self.pending);
        let mut out = String::new();
        match self.phase {
            Phase::Think => self.reasoning.push_str(&rest),
            _ => self.show(&rest, &mut out),
        }
        self.phase = Phase::Visible;
        out
    }

    pub fn reasoning(&self) -> Option<String> {
        let r = self.reasoning.trim();
        (!r.is_empty()).then(|| r.to_string())
    }
}

/// Non-streaming strip with exactly the streaming rules, so what was shown
/// live and what is stored always agree.
pub fn strip_think(raw: &str) -> (String, Option<String>) {
    let mut f = ThinkFilter::new();
    let mut visible = f.push(raw);
    visible.push_str(&f.finish());
    (visible, f.reasoning())
}

/// Remote OpenAI-compatible `choices[0].message`: (visible text, reasoning).
/// `reasoning_content` / `reasoning` fields and a leading think block are
/// reasoning; tags anywhere else are answer text.
pub fn parse_openai_compat_message(message: &Value) -> (String, Option<String>) {
    let raw = message["content"].as_str().unwrap_or("");
    let api = message["reasoning_content"]
        .as_str()
        .or_else(|| message["reasoning"].as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string());
    let (visible, inline) = strip_think(raw);
    let parts: Vec<String> = api.into_iter().chain(inline).collect();
    (visible, (!parts.is_empty()).then(|| parts.join("\n\n")))
}

/// Local engines only (non-streaming): also handle chat templates that
/// pre-fill `<think>`, so the reply starts mid-reasoning and only the closing
/// tag arrives. Tight rule: `</think>` must sit alone on its own line, before
/// any code fence, with some text before it. Otherwise same as `strip_think`.
pub fn strip_think_local(raw: &str) -> (String, Option<String>) {
    if raw.trim_start().starts_with(OPEN) {
        return strip_think(raw);
    }
    let mut offset = 0usize;
    for line in raw.split_inclusive('\n') {
        if line.trim() == CLOSE {
            let before = &raw[..offset];
            if before.trim().is_empty() || before.contains("```") {
                break;
            }
            let after = raw[offset + line.len()..].trim_start();
            return (after.to_string(), Some(before.trim().to_string()));
        }
        if line.contains("```") {
            break;
        }
        offset += line.len();
    }
    (raw.to_string(), None)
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
    let t = target_for(req, super::tool_prompt(&req.explanation_level).unwrap_or(""));
    Some(record(&t, FORMAT_THINK_TAGS, serde_json::json!({ "text": r })))
}

#[cfg(test)]
#[path = "replay_tests.rs"]
mod tests;
