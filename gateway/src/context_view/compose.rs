//! Splits the request that is really sent into parts and measures each one.
//!
//! The parts are measured from the messages this chat path built; the total
//! is measured separately from the provider's wire shape. If the two differ,
//! the row says so. Nothing is adjusted to make them agree.

use super::Injected;
use crate::db::{Database, EventRecord};
use crate::providers::replay::ReplayHistory;
use crate::providers::{ChatMessage, GenerationRequest};
use anyhow::Result;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Fixed labels; nothing else is ever stored as a part name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", from = "String")]
pub enum Part {
    BaseInstructions,
    Preamble,
    Skills,
    Notes,
    Summaries,
    ToolPointers,
    EarlierUser,
    EarlierReplies,
    ToolOutput,
    CurrentMessage,
    Other,
}

/// A stored label this version does not know reads as "Other".
impl From<String> for Part {
    fn from(label: String) -> Self {
        match label.as_str() {
            "base_instructions" => Part::BaseInstructions,
            "preamble" => Part::Preamble,
            "skills" => Part::Skills,
            "notes" => Part::Notes,
            "summaries" => Part::Summaries,
            "tool_pointers" => Part::ToolPointers,
            "earlier_user" => Part::EarlierUser,
            "earlier_replies" => Part::EarlierReplies,
            "tool_output" => Part::ToolOutput,
            "current_message" => Part::CurrentMessage,
            _ => Part::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartSize {
    pub part: Part,
    pub bytes: u64,
    pub messages: u64,
    /// An estimate from the byte count, never a provider figure.
    pub est_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Composition {
    pub parts: Vec<PartSize>,
    /// Bytes of the list that is sent, measured apart from the parts.
    pub total_bytes: u64,
    pub adds_up: bool,
    /// Event numbers of the tucked-away summaries in this request.
    pub summary_seqs: Vec<i64>,
}

/// The same rule of thumb as `providers::approx_tokens`, from a length.
fn est_tokens(bytes: u64) -> u64 {
    (bytes as f64 / 3.8).ceil() as u64
}

/// Sum the pieces per part and check them against the separately measured total.
pub fn finish(pieces: &[(Part, u64)], total_bytes: u64, summary_seqs: Vec<i64>) -> Composition {
    let mut sizes: std::collections::BTreeMap<Part, (u64, u64)> = Default::default();
    for (part, bytes) in pieces {
        let e = sizes.entry(*part).or_default();
        e.0 += bytes;
        e.1 += 1;
    }
    let sum: u64 = sizes.values().map(|v| v.0).sum();
    Composition {
        parts: sizes
            .into_iter()
            .map(|(part, (bytes, messages))| PartSize { part, bytes, messages, est_tokens: est_tokens(bytes) })
            .collect(),
        total_bytes,
        adds_up: sum == total_bytes,
        summary_seqs,
    }
}

/// One event of the history: enough to name its part, without its text.
struct Source {
    seq: i64,
    event_type: String,
    actor_kind: String,
    id: String,
}

/// The events that make up the history, in prompt order (the same filter the
/// compiler uses).
fn history_events(db: &Database, session_id: &str, limit: usize) -> Result<Vec<Source>> {
    db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT seq, event_type, actor_kind, id FROM events
             WHERE session_id = ?1 AND (compacted = 0 OR pinned = 1)
               AND event_type IN ('message', 'compaction_summary', 'tool_output')
             ORDER BY seq ASC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![session_id, limit as i64], |r| {
                Ok(Source { seq: r.get(0)?, event_type: r.get(1)?, actor_kind: r.get(2)?, id: r.get(3)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

fn kind_of(source: Option<&Source>, message: &ChatMessage, current_id: &str) -> Part {
    let Some(s) = source else { return Part::Other };
    match (s.event_type.as_str(), s.actor_kind.as_str()) {
        ("compaction_summary", _) => Part::Summaries,
        ("tool_output", _) => {
            if message.content.starts_with("[Tool output stored outside the prompt to save space]") {
                Part::ToolPointers
            } else {
                Part::ToolOutput
            }
        }
        ("message", "user") if s.id == current_id => Part::CurrentMessage,
        ("message", "user") => Part::EarlierUser,
        ("message", "assistant") => Part::EarlierReplies,
        _ => Part::Other,
    }
}

/// Parts of each message as `(part, bytes)`: usually one, two when the
/// preamble was prefixed onto a system message.
fn classify(
    messages: &[ChatMessage],
    injected: &Injected<'_>,
    events: &[Source],
    current_id: &str,
) -> (Vec<Vec<(Part, u64)>>, Vec<i64>) {
    let mut out: Vec<Vec<(Part, u64)>> = Vec::with_capacity(messages.len());
    let mut summaries = Vec::new();
    let mut lead_preamble: Option<u64> = None;
    let mut rest = messages;
    if let (Some(preamble), Some(first)) = (injected.preamble, messages.first()) {
        if first.role == "system" && first.content == preamble {
            out.push(vec![(Part::Preamble, preamble.len() as u64)]);
            rest = &messages[1..];
        } else if first.role == "system" && first.content.starts_with(&format!("{preamble}\n\n")) {
            lead_preamble = Some(preamble.len() as u64 + 2);
        }
    }
    let mut blocks = Vec::new();
    if injected.notes > 0 {
        blocks.push(Part::Notes);
    }
    if injected.skills > 0 {
        blocks.push(Part::Skills);
    }
    let mut blocks = blocks.into_iter();
    let mut next_event = events.iter();
    for (i, m) in rest.iter().enumerate() {
        let part = match blocks.next() {
            Some(p) if m.role == "system" => p,
            Some(_) => Part::Other,
            None => {
                let source = next_event.next();
                let part = kind_of(source, m, current_id);
                if let (Part::Summaries, Some(s)) = (part, source) {
                    summaries.push(s.seq);
                }
                part
            }
        };
        let len = m.content.len() as u64;
        match lead_preamble {
            Some(p) if i == 0 => out.push(vec![(Part::Preamble, p), (part, len.saturating_sub(p))]),
            _ => out.push(vec![(part, len)]),
        }
    }
    (out, summaries)
}

fn content_bytes(v: &Value) -> u64 {
    match v.as_str() {
        Some(s) => s.len() as u64,
        None => serde_json::to_string(v).map_or(0, |s| s.len() as u64),
    }
}

/// The size of Claude's body, and for each message what was sent in place of
/// its text. Only a reply sent back as content blocks is sized from the body:
/// a plain string that differs from the message is a difference to report.
pub fn claude_wire(messages: &[ChatMessage], body: &Value) -> (u64, Vec<Option<u64>>) {
    let sent = body["messages"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut instead = vec![None; messages.len()];
    let others = messages.iter().enumerate().filter(|(_, m)| m.role != "system");
    for ((i, _), wire) in others.zip(sent) {
        if wire["content"].is_array() {
            instead[i] = Some(content_bytes(&wire["content"]));
        }
    }
    let total = content_bytes(&body["system"]) + sent.iter().map(|m| content_bytes(&m["content"])).sum::<u64>();
    (total, instead)
}

/// Bytes of the separator the providers put between joined system messages.
const JOIN: u64 = 2;

/// The parts laid over the list each provider path sends, and that list's size.
fn lay_out(req: &GenerationRequest, history: &ReplayHistory, kinds: &[Vec<(Part, u64)>]) -> (Vec<(Part, u64)>, u64) {
    let base = crate::providers::explanation_system_prompt(&req.explanation_level);
    let mut pieces = vec![(Part::BaseInstructions, base.len() as u64)];
    let local = crate::providers::is_local_engine(&req.provider);
    // Claude and Gemini send one system string; local engines join only the
    // leading system messages; everyone else sends each message as it is.
    let one_system = matches!(req.provider.as_str(), "claude" | "gemini");
    let lead = req.messages.iter().take_while(|m| m.role == "system").count();
    // What is sent for message `i` when it differs from its text (Claude can
    // get stored reasoning blocks back with an earlier reply).
    let mut sent_instead: Vec<Option<u64>> = vec![None; req.messages.len()];
    let total = match req.provider.as_str() {
        "claude" => {
            let body = crate::providers::anthropic_session_body(req, history).0;
            let (total, instead) = claude_wire(&req.messages, &body);
            sent_instead = instead;
            total
        }
        "gemini" => {
            let system: Vec<&str> = std::iter::once(base)
                .chain(req.messages.iter().filter(|m| m.role == "system").map(|m| m.content.as_str()))
                .collect();
            system.join("\n\n").len() as u64
                + req.messages.iter().filter(|m| m.role != "system").map(|m| m.content.len() as u64).sum::<u64>()
        }
        _ => {
            let sent = if local {
                crate::providers::local_openai_messages(req)
            } else {
                crate::providers::openai_messages(req)
            };
            sent.iter().map(|m| content_bytes(&m["content"])).sum()
        }
    };
    for (i, (m, segments)) in req.messages.iter().zip(kinds).enumerate() {
        let joined = if one_system { m.role == "system" } else { local && i < lead };
        for (n, (part, bytes)) in segments.iter().enumerate() {
            let mut bytes = sent_instead[i].unwrap_or(*bytes);
            if joined && n == 0 {
                bytes += JOIN;
            }
            pieces.push((*part, bytes));
        }
    }
    (pieces, total)
}

/// Measure the request as it goes out: redacted the way the egress gate
/// redacts it, in the provider's wire shape.
pub fn compose(
    db: &Database,
    session_id: &str,
    user_event: &EventRecord,
    req: &GenerationRequest,
    history: &ReplayHistory,
    injected: &Injected<'_>,
) -> Result<Composition> {
    let mut sent = req.clone();
    for m in &mut sent.messages {
        m.content = crate::egress::redact_secrets_and_pii(&m.content).0;
    }
    let events = history_events(db, session_id, sent.messages.len())?;
    let (kinds, summaries) = classify(&sent.messages, injected, &events, &user_event.id);
    let (pieces, total) = lay_out(&sent, history, &kinds);
    Ok(finish(&pieces, total, summaries))
}
