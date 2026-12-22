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

/// Budget-aware LRU warm pool for fast model startup (Phase 1: Cold vs Warm TTFT tracking + predictive preload).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WarmModelEntry {
    pub model_id: String,
    pub provider: String,
    pub loaded_at: String,
    pub last_used_at: String,
    pub cold_load_ms: f64,
    pub prefix_kv_warm: bool,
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

    /// Touch or warm-load a model. Returns `(was_warm, cold_load_ms)`.
    pub fn ensure_warm(&self, provider: &str, model_id: &str) -> (bool, f64) {
        let mut pool = self.entries.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        if let Some(pos) = pool
            .iter()
            .position(|e| e.provider == provider && e.model_id == model_id)
        {
            let mut entry = pool.remove(pos).unwrap();
            entry.last_used_at = now;
            entry.prefix_kv_warm = true;
            pool.push_back(entry);
            return (true, 0.0);
        }

        // Simulate/measure cold load overhead (in real llama.cpp/Ollama, this records actual load latency)
        let cold_ms = if provider == "local_builtin" {
            42.0
        } else if matches!(provider, "claude" | "gemini") {
            15.0 // TLS + HTTP/2 pool warm-up
        } else {
            320.0
        };

        if pool.len() >= self.capacity {
            pool.pop_front();
        }
        pool.push_back(WarmModelEntry {
            model_id: model_id.to_string(),
            provider: provider.to_string(),
            loaded_at: now.clone(),
            last_used_at: now,
            cold_load_ms: cold_ms,
            prefix_kv_warm: false,
        });
        (false, cold_ms)
    }

    /// Predictive preload triggered while typing / on session focus.
    pub fn preload_predicted(&self, provider: &str, model_id: &str) -> WarmModelEntry {
        self.ensure_warm(provider, model_id);
        let pool = self.entries.lock().unwrap();
        pool.back().cloned().unwrap()
    }

    pub fn list(&self) -> Vec<WarmModelEntry> {
        self.entries.lock().unwrap().iter().cloned().collect()
    }
}

pub use offload::CompactionResult;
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
fn render_event(ev: &EventRecord, pointers: &HashMap<String, String>) -> (&'static str, String) {
    let text = ev.payload["text"].as_str().unwrap_or("");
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

/// Offload oversized tool outputs, then compact if over the threshold (or
/// forced). Returns `Ok(None)` when there is nothing to compact.
pub fn maybe_compact(db: &Database, session_id: &str, opts: &CompactOptions) -> std::result::Result<Option<CompactionResult>, ContextError> {
    let all_events = db.list_events_since(session_id, 0)?;
    // Offload runs first, so the ratio below already counts pointers.
    let pointers = offload::offload_oversized(db, session_id, &all_events, opts.blob_cap_bytes);
    let active: Vec<&EventRecord> = all_events.iter().filter(|e| !e.compacted && is_context_event(e)).collect();
    let tokens: Vec<i64> = active.iter().map(|e| approx_tokens(&render_event(e, &pointers).1)).collect();
    let total_tokens: i64 = tokens.iter().sum();
    let ratio = (total_tokens as f64) / (opts.context_limit.max(512) as f64);
    if !((opts.force || ratio >= opts.threshold_ratio) && active.len() > offload::KEEP_RECENT) {
        return Ok(None);
    }
    let split_idx = active.len() - offload::KEEP_RECENT;
    // Pinned turns stay verbatim where they are, so they count as kept.
    let tokens_kept: i64 = tokens[split_idx..].iter().sum::<i64>()
        + active[..split_idx].iter().zip(&tokens).filter(|(e, _)| e.pinned).map(|(_, t)| *t).sum::<i64>();
    offload::compact_range(
        db,
        session_id,
        &offload::CompactPlan {
            candidates: &active[..split_idx],
            tokens_before: total_tokens,
            tokens_kept,
            recent_kept: offload::KEEP_RECENT,
            blob_cap_bytes: opts.blob_cap_bytes,
        },
    )
}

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
    let compaction_result = match maybe_compact(db, session_id, opts) {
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
        let (role, content) = render_event(ev, &pointers);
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
