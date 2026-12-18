//! Per-tool call metrics for the canonical layer (#63). Counts only: no
//! argument values, paths, commands or session ids are stored. Persisted in
//! the `settings` table under one key so no schema migration is needed.

use crate::db::Database;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;

pub const SETTINGS_KEY: &str = "tool_call_metrics_v1";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ToolCounters {
    /// Calls that reached the canonical layer (accepted or rejected).
    pub calls: u64,
    /// Calls accepted after canonicalization.
    pub accepted: u64,
    /// Individual alias rewrites (tool name or argument key).
    pub alias_rewrites: u64,
    /// Rejections by structured error code.
    pub rejections: BTreeMap<String, u64>,
    /// Payloads that needed a lossless JSON repair.
    pub repairs: u64,
    /// Repaired payloads for side-effecting tools that were refused.
    pub repairs_refused: u64,
    /// A session's call to this tool was accepted right after a rejection.
    pub recoveries: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ToolMetrics {
    pub tools: BTreeMap<String, ToolCounters>,
}

/// One observation of the canonical layer.
pub enum Outcome<'a> {
    Accepted { alias_rewrites: u32, repairs: usize },
    Rejected { code: &'a str, repairs: usize, repair_refused: bool },
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    static M: Mutex<()> = Mutex::new(());
    M.lock().unwrap_or_else(|p| p.into_inner())
}

/// (session, tool) pairs whose last call was rejected. In memory only, so a
/// restart forgets pending recoveries; bounded so it cannot grow forever.
fn pending() -> std::sync::MutexGuard<'static, HashSet<(String, String)>> {
    static P: std::sync::OnceLock<Mutex<HashSet<(String, String)>>> = std::sync::OnceLock::new();
    P.get_or_init(|| Mutex::new(HashSet::new())).lock().unwrap_or_else(|p| p.into_inner())
}

pub fn load(db: &Database) -> ToolMetrics {
    db.get_setting(SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|(v, _)| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// `tool` must be a canonical tool name or "unknown" (never caller text).
pub fn record(db: &Database, session_id: &str, tool: &'static str, outcome: Outcome<'_>) {
    let _g = lock();
    let mut m = load(db);
    let c = m.tools.entry(tool.to_string()).or_default();
    c.calls += 1;
    let key = (session_id.to_string(), tool.to_string());
    match outcome {
        Outcome::Accepted { alias_rewrites, repairs } => {
            c.accepted += 1;
            c.alias_rewrites += alias_rewrites as u64;
            if repairs > 0 {
                c.repairs += 1;
            }
            if pending().remove(&key) {
                c.recoveries += 1;
            }
        }
        Outcome::Rejected { code, repairs, repair_refused } => {
            *c.rejections.entry(code.to_string()).or_default() += 1;
            if repairs > 0 {
                c.repairs += 1;
            }
            if repair_refused {
                c.repairs_refused += 1;
            }
            let mut p = pending();
            if p.len() >= 10_000 {
                p.clear();
            }
            p.insert(key);
        }
    }
    if let Ok(v) = serde_json::to_value(&m) {
        if let Err(e) = db.set_setting(SETTINGS_KEY, &v, false) {
            tracing::warn!(error = %e, "could not persist tool-call metrics");
        }
    }
}
