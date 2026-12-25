pub mod offload;
pub mod residency;
pub mod small_window;

use crate::db::{Database, EventRecord};
use crate::providers::{approx_tokens, ChatMessage};
use anyhow::Result;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

/// The models TOOL used last. This is TOOL's own record: it says nothing about
/// what an engine has in memory (`model_picker::load` asks the engine).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WarmModelEntry {
    pub model_id: String,
    pub provider: String,
    pub last_used_at: String,
}

#[derive(Clone)]
pub struct WarmPool {
    capacity: usize,
    entries: Arc<Mutex<VecDeque<WarmModelEntry>>>,
}

impl WarmPool {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.clamp(1, 3),
            entries: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// Note that a model is being used. Returns `(used_recently, cold_load_ms)`.
    /// The load time is always 0: nothing here measures one.
    pub fn ensure_warm(&self, provider: &str, model_id: &str) -> (bool, f64) {
        let mut pool = self.entries.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        if let Some(pos) = pool
            .iter()
            .position(|e| e.provider == provider && e.model_id == model_id)
        {
            let mut entry = pool.remove(pos).unwrap();
            entry.last_used_at = now;
            pool.push_back(entry);
            return (true, 0.0);
        }

        if pool.len() >= self.capacity {
            pool.pop_front();
        }
        pool.push_back(WarmModelEntry {
            model_id: model_id.to_string(),
            provider: provider.to_string(),
            last_used_at: now,
        });
        (false, 0.0)
    }

    pub fn list(&self) -> Vec<WarmModelEntry> {
        self.entries.lock().unwrap().iter().cloned().collect()
    }
}

pub use offload::{CompactionResult, SummaryLimit};
use offload::ContextError;

/// Options for one compile / compaction pass.
#[derive(Debug, Clone, Copy)]
pub struct CompactOptions {
    pub context_limit: i64,
    pub threshold_ratio: f64,
    /// Compact now regardless of the ratio (manual "Compact now").
    pub force: bool,
    /// Per-session cap on stored blob bytes (refuse, never drop).
    pub blob_cap_bytes: u64,
}

impl CompactOptions {
    pub fn new(context_limit: i64, threshold_ratio: f64, force: bool) -> Self {
        Self { context_limit, threshold_ratio, force, blob_cap_bytes: offload::session_blob_cap() }
    }
}

/// Event types that make up the prompt.
fn is_context_event(e: &EventRecord) -> bool {
    matches!(e.event_type.as_str(), "message" | "compaction_summary" | "tool_output")
}

/// Role and prompt text of one event. Offloaded tool outputs use their
/// pointer; other tool outputs are labelled user-turn text (every provider
/// accepts it).
fn render_event(ev: &EventRecord, pointers: &HashMap<String, String>, limit: Option<SummaryLimit>) -> (&'static str, String) {
    let text = ev.payload["text"].as_str().unwrap_or("");
    if ev.event_type == "compaction_summary" {
        return ("system", offload::summary_in_prompt(text, &ev.payload, limit));
    }
    if ev.event_type == "tool_output" {
        let content = match pointers.get(&ev.id) {
            Some(p) => p.clone(),
            None => format!("[Tool output: {}]\n{}", ev.payload["tool"].as_str().unwrap_or("tool"), text),
        };
        return ("user", content);
    }
    let role = match ev.actor_kind.as_str() {
        "user" => "user",
        "assistant" => "assistant",
        _ => "system",
    };
    (role, text.to_string())
}

fn active_events(events: &[EventRecord]) -> Vec<&EventRecord> {
    events.iter().filter(|e| !e.compacted && is_context_event(e)).collect()
}

/// What a compaction may fold away, oldest first, and how many of the latest
/// events stay. The last `KEEP_RECENT` messages stay, not counting a summary
/// among them; a message and the tool results that follow it stay or go
/// together, and stay if one of them is pinned.
fn foldable<'a>(active: &[&'a EventRecord]) -> (Vec<&'a EventRecord>, usize) {
    let mut split = active.len();
    let mut recent = 0;
    while split > 0 && recent < offload::KEEP_RECENT {
        split -= 1;
        recent += usize::from(active[split].event_type != "compaction_summary");
    }
    while split > 0 && split < active.len() && active[split].event_type == "tool_output" {
        split -= 1;
    }
    let older = &active[..split];
    let mut out = Vec::new();
    let mut start = 0;
    while start < older.len() {
        let mut end = start + 1;
        while end < older.len() && older[end].event_type == "tool_output" {
            end += 1;
        }
        let group = &older[start..end];
        let held = group.iter().any(|e| e.pinned);
        out.extend(group.iter().filter(|e| !held || e.pinned));
        start = end;
    }
    (out, active.len() - split)
}

/// The history as compaction sees it, by estimate.
pub struct History {
    pub total: i64,
    /// Tokens of the messages a compaction would fold away, earlier summaries
    /// not included.
    pub foldable: i64,
    /// What the summaries take in the prompt now, and what the one summary
    /// after a compaction would take.
    summary_now: i64,
    summary_after: i64,
    /// Tokens of the pinned messages.
    pub pinned: i64,
    pub last_summary_seq: Option<i64>,
    events: Vec<(i64, i64)>,
    /// Tokens of each event that a small window cuts off.
    cut_away: Vec<(i64, i64)>,
}

impl History {
    /// Tokens of the events stored after `seq`.
    pub fn tokens_after(&self, seq: i64) -> i64 {
        self.events.iter().filter(|(s, _)| *s > seq).map(|(_, t)| *t).sum()
    }

    /// Tokens of the event at `seq` that are not sent.
    pub fn cut_away(&self, seq: i64) -> i64 {
        self.cut_away.iter().filter(|(s, _)| *s == seq).map(|(_, t)| *t).sum()
    }

    /// Tokens a compaction would free, counting what the new summary takes.
    pub fn gain(&self) -> i64 {
        self.foldable + self.summary_now - self.summary_after
    }

    /// Whether folding is worth doing: it frees at least a quarter of
    /// `threshold` (one very large message can keep the chat over), or it
    /// brings `used` below it with a gain that is not next to nothing, or it
    /// brings a request that does not fit `window` back under it. Without this
    /// a chat whose pinned and latest messages fill the window would be
    /// compacted again on every turn.
    pub fn compaction_helps(&self, used: i64, threshold: i64, window: i64) -> bool {
        let gain = self.gain();
        self.foldable > 0
            && (gain >= threshold / 4
                || (used - gain < threshold && gain >= WORTHWHILE.min(threshold / 8))
                || (gain > 0 && used >= window && used - gain < window))
    }
}

/// A gain in tokens worth a compaction that brings a chat under its threshold.
const WORTHWHILE: i64 = 256;
/// About what a summary takes: its header, a line's excerpt and its number.
const SUMMARY_HEADER_TOKENS: i64 = 65;
const SUMMARY_EXCERPT_TOKENS: i64 = 36;
const SUMMARY_PREFIX_TOKENS: i64 = 4;

/// Read only. A large tool output counts as no more than the pointer that
/// replaces it in the prompt.
pub fn history(
    db: &Database,
    session_id: &str,
    limit: Option<SummaryLimit>,
    cut: Option<&small_window::TruncationContract>,
    current_stored: bool,
) -> Result<History> {
    history_of(db.list_events_since(session_id, 0)?, limit, cut, current_stored)
}

/// For the settings answer only: the history as the next send will find it,
/// with one more message, the shortest there can be. That message is not
/// stored: it has no id and takes no place in the log.
pub fn history_with_expected_message(
    db: &Database,
    session_id: &str,
    limit: Option<SummaryLimit>,
    cut: Option<&small_window::TruncationContract>,
) -> Result<History> {
    let mut all = db.list_events_since(session_id, 0)?;
    all.push(EventRecord {
        id: String::new(),
        session_id: session_id.to_string(),
        seq: i64::MAX,
        ts: String::new(),
        actor_kind: "user".to_string(),
        actor_id: String::new(),
        event_type: "message".to_string(),
        payload: serde_json::json!({ "text": "" }),
        pinned: false,
        compacted: false,
        hash: String::new(),
        prev_hash: String::new(),
    });
    history_of(all, limit, cut, true)
}

fn history_of(
    all: Vec<EventRecord>,
    limit: Option<SummaryLimit>,
    cut: Option<&small_window::TruncationContract>,
    current_stored: bool,
) -> Result<History> {
    let active = active_events(&all);
    let none = HashMap::new();
    // A small window cuts every message but the user's current one. Before
    // that one is stored, the latest stored message is cut like the others.
    let current = active.iter().rev().find(|e| render_event(e, &none, limit).0 == "user").map(|e| &e.id);
    let current = current.filter(|_| current_stored);
    let counted = |e: &EventRecord, cut: Option<&small_window::TruncationContract>| {
        let mut sent = render_event(e, &none, limit).1;
        if let Some(cut) = cut {
            sent = small_window::truncate_for_small_window(&sent, cut).content;
        }
        let tokens = approx_tokens(&sent);
        let large = e.payload["text"].as_str().is_some_and(|t| t.len() > offload::OFFLOAD_THRESHOLD_BYTES);
        if e.event_type == "tool_output" && large {
            tokens.min((offload::POINTER_MAX_BYTES as f64 / 3.8) as i64)
        } else {
            tokens
        }
    };
    let size = |e: &EventRecord| counted(e, cut.filter(|_| current != Some(&e.id)));
    let events: Vec<(i64, i64)> = active.iter().map(|e| (e.seq, size(e))).collect();
    let cut_away = active.iter().map(|e| (e.seq, counted(e, None) - size(e))).collect();
    let pinned = active.iter().filter(|e| e.pinned).map(|e| size(e)).sum();
    let (candidates, _) = foldable(&active);
    let folded: Vec<i64> =
        candidates.iter().filter(|e| !e.pinned && e.event_type != "compaction_summary").map(|e| size(e)).collect();
    // Only a summary this compaction would fold in: a later one stays.
    let summaries = candidates.iter().filter(|e| !e.pinned && e.event_type == "compaction_summary");
    let carried: i64 = summaries
        .clone()
        .filter_map(|e| e.payload["summary"]["lines"].as_array())
        .flatten()
        .filter_map(|l| l.as_str())
        .map(approx_tokens)
        .sum();
    let added: i64 = folded.iter().map(|t| (*t).min(SUMMARY_EXCERPT_TOKENS) + SUMMARY_PREFIX_TOKENS).sum();
    let cap = limit.map_or(i64::MAX, |l| (l.bytes as f64 / 3.8) as i64);
    Ok(History {
        total: events.iter().map(|(_, t)| *t).sum(),
        foldable: folded.iter().sum(),
        summary_now: summaries.map(|e| size(e)).sum(),
        summary_after: (SUMMARY_HEADER_TOKENS + carried + added).min(cap),
        pinned,
        last_summary_seq: all.iter().filter(|e| e.event_type == "compaction_summary").map(|e| e.seq).max(),
        events,
        cut_away,
    })
}

/// Offload oversized tool outputs, then compact if over the threshold (or
/// forced). Returns `Ok(None)` when there is nothing to compact.
pub fn maybe_compact(db: &Database, session_id: &str, opts: &CompactOptions) -> std::result::Result<Option<CompactionResult>, ContextError> {
    compact_capped(db, session_id, opts, None)
}

/// `maybe_compact`, counting a summary as no more than `limit` lets into the
/// prompt.
fn compact_capped(
    db: &Database,
    session_id: &str,
    opts: &CompactOptions,
    limit: Option<SummaryLimit>,
) -> std::result::Result<Option<CompactionResult>, ContextError> {
    let all_events = db.list_events_since(session_id, 0)?;
    // Offload runs first, so the ratio below already counts pointers.
    let pointers = offload::offload_oversized(db, session_id, &all_events, opts.blob_cap_bytes);
    let active = active_events(&all_events);
    let tokens: Vec<i64> = active.iter().map(|e| approx_tokens(&render_event(e, &pointers, limit).1)).collect();
    let total_tokens: i64 = tokens.iter().sum();
    let ratio = (total_tokens as f64) / (opts.context_limit.max(512) as f64);
    if !((opts.force || ratio >= opts.threshold_ratio) && active.len() > offload::KEEP_RECENT) {
        return Ok(None);
    }
    let (candidates, recent) = foldable(&active);
    // Everything not folded away stays verbatim, so it counts as kept.
    let folded: i64 = active
        .iter()
        .zip(&tokens)
        .filter(|(e, _)| !e.pinned && candidates.iter().any(|c| c.id == e.id))
        .map(|(_, t)| *t)
        .sum();
    let tokens_kept = total_tokens - folded;
    offload::compact_range(
        db,
        session_id,
        &offload::CompactPlan {
            candidates: &candidates,
            tokens_before: total_tokens,
            tokens_kept,
            recent_kept: recent,
            blob_cap_bytes: opts.blob_cap_bytes,
            summary_limit: limit,
        },
    )
}

#[cfg(test)]
/// Compile active context messages from the event log, preserving pinned facts + recent turns verbatim,
/// and triggering auto-compaction when context utilization >= threshold (default 75%).
pub fn compile_context_and_maybe_compact(
    db: &Database,
    session_id: &str,
    context_limit: i64,
    threshold_ratio: f64,
    force: bool,
) -> Result<(Vec<ChatMessage>, Option<CompactionResult>, i64)> {
    compile_context_for_replay(db, session_id, context_limit, threshold_ratio, force)
        .map(|(m, c, t, _)| (m, c, t))
}

#[cfg(test)]
/// Same as `compile_context_and_maybe_compact`, plus the stored reasoning
/// aligned with the returned messages (#64). Any compaction in the history
/// (active summary, compacted events, or one just made) marks the history as
/// rewritten, which turns all reasoning replay off.
pub fn compile_context_for_replay(
    db: &Database,
    session_id: &str,
    context_limit: i64,
    threshold_ratio: f64,
    force: bool,
) -> Result<(
    Vec<ChatMessage>,
    Option<CompactionResult>,
    i64,
    crate::providers::replay::ReplayHistory,
)> {
    compile_context_with(db, session_id, &CompactOptions::new(context_limit, threshold_ratio, force))
}

#[cfg(test)]
/// `compile_context_for_replay` with explicit options. A compaction the
/// runtime chose itself that is refused (cap, verification, storage) leaves
/// the history untouched and the chat continues uncompacted; a forced one
/// returns the error.
pub fn compile_context_with(
    db: &Database,
    session_id: &str,
    opts: &CompactOptions,
) -> Result<(
    Vec<ChatMessage>,
    Option<CompactionResult>,
    i64,
    crate::providers::replay::ReplayHistory,
)> {
    compile_capped(db, session_id, opts, None)
}

/// The history as a prompt, compacted first as `opts` says, with no more of an
/// earlier summary than `limit` lets in (#145). A compaction the runtime chose
/// itself that is refused leaves the history untouched; a forced one returns
/// the error.
pub fn compile_capped(
    db: &Database,
    session_id: &str,
    opts: &CompactOptions,
    limit: Option<SummaryLimit>,
) -> Result<(
    Vec<ChatMessage>,
    Option<CompactionResult>,
    i64,
    crate::providers::replay::ReplayHistory,
)> {
    let compaction_result = match compact_capped(db, session_id, opts, limit) {
        Ok(c) => c,
        Err(e) if opts.force => return Err(anyhow::Error::new(e)),
        Err(e) => {
            tracing::warn!(session_id, error = %e, "auto-compaction refused; history left unchanged");
            None
        }
    };

    // Re-read active events after optional compaction
    let updated = db.list_events_since(session_id, 0)?;
    let pointers = offload::offload_oversized(db, session_id, &updated, opts.blob_cap_bytes);
    let history_rewritten = compaction_result.is_some()
        || updated
            .iter()
            .any(|e| e.compacted || e.event_type == "compaction_summary");
    let stored = db.list_event_reasoning(session_id)?;
    let mut records = Vec::new();
    let mut messages = Vec::new();
    let mut compiled_tokens = 0i64;
    for ev in &updated {
        if ev.compacted && !ev.pinned {
            continue;
        }
        if !is_context_event(ev) {
            continue;
        }
        let (role, content) = render_event(ev, &pointers, limit);
        compiled_tokens += approx_tokens(&content);
        records.push(if role == "assistant" {
            stored
                .get(&ev.id)
                .and_then(|v| serde_json::from_value(v.clone()).ok())
        } else {
            None
        });
        messages.push(ChatMessage {
            role: role.to_string(),
            content,
        });
    }

    let history = crate::providers::replay::ReplayHistory { records, history_rewritten };
    Ok((messages, compaction_result, compiled_tokens, history))
}

/// Pluggable Agent Runtime Adapter registry (user requested all 3: Native SQLite Durable, LangGraph, Pi/Hermes).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeAdapterInfo {
    pub id: String,
    pub name: String,
    pub status: String,
    pub license: String,
    pub execution_model: String,
    pub description: String,
}

pub fn available_runtime_adapters() -> Vec<RuntimeAdapterInfo> {
    vec![
        RuntimeAdapterInfo {
            id: "native".into(),
            name: "Native Durable Runtime (SQLite Event Log)".into(),
            status: "active_default".into(),
            license: "Apache-2.0".into(),
            execution_model: "Rust in-process, hash-chained SQLite WAL event log, resumable replay".into(),
            description: "Default zero-dependency durable runtime with checkpoints, approvals, and instant client reconnect.".into(),
        },
        RuntimeAdapterInfo {
            id: "langgraph".into(),
            name: "LangGraph Adapter (Python Sidecar)".into(),
            status: "pluggable_ready".into(),
            license: "MIT".into(),
            execution_model: "Stateful graph execution over stdio/HTTP sidecar with shared SQLite checkpoint bridge".into(),
            description: "Optional stateful graph workflows and HITL interrupts bridged into the same event log.".into(),
        },
        RuntimeAdapterInfo {
            id: "pi_hermes".into(),
            name: "Pi / Hermes Pattern Adapter (Node/TS Sidecar)".into(),
            status: "pluggable_ready".into(),
            license: "MIT".into(),
            execution_model: "Minimal 4-tool core, progressive SKILL.md disclosure, session-tree branching, gateway cron".into(),
            description: "TypeScript sidecar bridge for JS/TS extensions, Playwright, Yjs CRDT, and MCP servers.".into(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// Phase 1 Acceptance Test: Auto-compactor compacts at threshold, preserves pinned facts/needle, and supports Undo.
    #[test]
    fn phase1_compaction_preserves_pinned_and_supports_undo() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("compact.db")).unwrap();
        let s = db
            .create_session(
                "Compaction Test",
                "local_only",
                "qwen3-4b",
                "local_builtin",
                "Auto",
                "Simple",
                "native",
            )
            .unwrap();

        // Add 8 messages including a pinned needle fact
        db.append_event(
            &s.id,
            "user",
            "owner",
            "message",
            serde_json::json!({"text": "NEEDLE_CODE=ALPHA-9472 must never be forgotten."}),
            true,
        )
        .unwrap();
        for i in 0..7 {
            db.append_event(
                &s.id,
                if i % 2 == 0 { "user" } else { "assistant" },
                "test",
                "message",
                serde_json::json!({"text": format!("Long turn {} {}", i, "detail ".repeat(40))}),
                false,
            )
            .unwrap();
        }

        let (msgs, compacted, _) =
            compile_context_and_maybe_compact(&db, &s.id, 300, 0.75, false).unwrap();
        let res = compacted.expect("compaction should trigger above 75% threshold");
        assert_eq!(res.pinned_preserved, 1);
        assert!(msgs
            .iter()
            .any(|m| m.content.contains("NEEDLE_CODE=ALPHA-9472")));

        // Undo (verified restore) brings every original back and retires the summary.
        let owner = crate::principal::Principal::Owner(crate::principal::OwnerPrincipal { session_id: None });
        let undone = offload::restore(&db, &res.snapshot_id, &owner).unwrap();
        assert_eq!(undone.events_restored, 3); // 4 older turns, minus the pinned one
        let events_after_undo = db.list_events_since(&s.id, 0).unwrap();
        assert!(events_after_undo.iter().filter(|e| e.event_type == "message").all(|e| !e.compacted));
        assert!(events_after_undo.iter().filter(|e| e.event_type == "compaction_summary").all(|e| e.compacted));
    }
}
