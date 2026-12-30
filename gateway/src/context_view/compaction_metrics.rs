//! Metadata-only summary of reversible compaction for a single session (#48).
//!
//! No prompt, reply, summary text, or blob body is ever returned or logged.
//! All reads propagate database errors instead of fabricating zeros.

use crate::db::Database;
use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::Value;

/// Aggregated metadata for reversible compaction snapshots and offloaded blobs
/// in one chat session.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CompactionMetrics {
    pub session_id: String,
    /// Total rows in `compaction_snapshots` for this session.
    pub total_snapshots: u64,
    /// Snapshots with `undone = 0`.
    pub active_snapshots: u64,
    /// Snapshots with `undone != 0`.
    pub restored_snapshots: u64,
    /// Sum of `compaction_members` rows across active snapshots (`undone = 0`).
    pub total_events_compacted: u64,
    /// Count of `context_blobs` rows for this session (includes blobs retained
    /// from restored snapshots and oversized tool-output offloads, since
    /// `context_blobs` is append-only).
    pub total_blobs_stored: u64,
    /// Sum of non-negative `context_blobs.size` values for this session.
    pub total_bytes_offloaded: u64,
    /// Number of active snapshots whose current summary event recorded finite
    /// non-negative integer `tokens_before` AND `tokens_after`.
    pub snapshots_with_token_counts: u64,
    /// Saturating sum of `tokens_before` across active snapshots counted in
    /// `snapshots_with_token_counts`.
    pub tokens_before_total: i64,
    /// Saturating sum of `tokens_after` across active snapshots counted in
    /// `snapshots_with_token_counts`.
    pub tokens_after_total: i64,
    /// `tokens_before_total.saturating_sub(tokens_after_total)`. Signed so an
    /// expansion stays honestly negative.
    pub tokens_saved_total: i64,
    /// `tokens_after_total / tokens_before_total` when `tokens_before_total > 0`,
    /// otherwise `None`.
    pub compression_ratio: Option<f64>,
    /// Count of active snapshots whose current `summary_event_id` event is
    /// uncompacted (`compacted = 0`) and has `edited == true`.
    pub edited_summaries_count: u64,
    /// `true` when `active_snapshots + restored_snapshots == total_snapshots`
    /// AND every active snapshot with a non-null `format` has `format == "v2"`,
    /// at least one member in `compaction_members`, and a summary event whose
    /// `events_compacted` and `blob_ids.len()` both match that member count.
    pub reconciled: bool,
}

struct SnapshotEntry {
    id: String,
    format: Option<String>,
    undone: bool,
    summary_event_id: Option<String>,
}

/// Extract a non-negative integer from a JSON value.
/// `as_i64()` rejects floats, strings, booleans, nulls, and out-of-range ints.
fn non_neg_i64(value: Option<&Value>) -> Option<i64> {
    value.and_then(Value::as_i64).filter(|&n| n >= 0)
}

/// Summarize reversible compaction metadata for `session_id`.
///
/// Strictly metadata-only: `events.payload_json` is parsed in memory solely to
/// inspect numeric counters, `blob_ids.len()`, and the boolean `edited` flag.
pub fn summarize_session(db: &Database, session_id: &str) -> Result<CompactionMetrics> {
    db.with_conn(|conn| {
        let (total_blobs_raw, total_bytes_raw): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(CASE WHEN size > 0 THEN size ELSE 0 END), 0)
             FROM context_blobs
             WHERE session_id = ?1",
            params![session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let total_blobs_stored = u64::try_from(total_blobs_raw).unwrap_or(0);
        let total_bytes_offloaded = u64::try_from(total_bytes_raw).unwrap_or(0);

        let mut stmt = conn.prepare(
            "SELECT id, format, undone, summary_event_id
             FROM compaction_snapshots
             WHERE session_id = ?1
             ORDER BY rowid ASC",
        )?;
        let snapshots = stmt
            .query_map(params![session_id], |r| {
                Ok(SnapshotEntry {
                    id: r.get(0)?,
                    format: r.get(1)?,
                    undone: r.get::<_, i64>(2)? != 0,
                    summary_event_id: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut total_snapshots: u64 = 0;
        let mut active_snapshots: u64 = 0;
        let mut restored_snapshots: u64 = 0;
        let mut total_events_compacted: u64 = 0;
        let mut snapshots_with_token_counts: u64 = 0;
        let mut tokens_before_total: i64 = 0;
        let mut tokens_after_total: i64 = 0;
        let mut edited_summaries_count: u64 = 0;
        let mut all_active_v2_reconciled = true;

        for snap in &snapshots {
            total_snapshots = total_snapshots.saturating_add(1);
            if snap.undone {
                restored_snapshots = restored_snapshots.saturating_add(1);
                continue;
            }
            active_snapshots = active_snapshots.saturating_add(1);

            let member_count_raw: i64 = conn.query_row(
                "SELECT COUNT(*) FROM compaction_members WHERE snapshot_id = ?1",
                params![snap.id],
                |r| r.get(0),
            )?;
            let member_count = u64::try_from(member_count_raw).unwrap_or(0);
            total_events_compacted = total_events_compacted.saturating_add(member_count);

            let summary_row: Option<(String, bool)> = match snap.summary_event_id.as_deref() {
                Some(ev_id) => conn
                    .query_row(
                        "SELECT payload_json, compacted FROM events WHERE id = ?1 AND session_id = ?2",
                        params![ev_id, session_id],
                        |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
                    )
                    .optional()?,
                None => None,
            };

            let (parsed, summary_compacted) = match summary_row {
                Some((raw, compacted)) => (serde_json::from_str::<Value>(&raw).ok(), compacted),
                None => (None, true),
            };

            if snap.format.is_some() {
                let is_v2 = snap.format.as_deref() == Some("v2");
                let matches = is_v2
                    && member_count > 0
                    && parsed.as_ref().is_some_and(|p| {
                        let recorded_events = non_neg_i64(p.get("events_compacted"))
                            .and_then(|n| u64::try_from(n).ok());
                        let recorded_blobs = p
                            .get("blob_ids")
                            .and_then(Value::as_array)
                            .map(|a| a.len() as u64);
                        recorded_events == Some(member_count) && recorded_blobs == Some(member_count)
                    });
                if !matches {
                    all_active_v2_reconciled = false;
                }
            }

            if let Some(p) = parsed.as_ref() {
                if !summary_compacted && p.get("edited").and_then(Value::as_bool) == Some(true) {
                    edited_summaries_count = edited_summaries_count.saturating_add(1);
                }
                if let (Some(before), Some(after)) = (
                    non_neg_i64(p.get("tokens_before")),
                    non_neg_i64(p.get("tokens_after")),
                ) {
                    snapshots_with_token_counts = snapshots_with_token_counts.saturating_add(1);
                    tokens_before_total = tokens_before_total.saturating_add(before);
                    tokens_after_total = tokens_after_total.saturating_add(after);
                }
            }
        }

        let tokens_saved_total = tokens_before_total.saturating_sub(tokens_after_total);
        let compression_ratio = if tokens_before_total > 0 {
            Some(tokens_after_total as f64 / tokens_before_total as f64)
        } else {
            None
        };
        let counts_reconcile = active_snapshots.checked_add(restored_snapshots) == Some(total_snapshots);
        let reconciled = counts_reconcile && all_active_v2_reconciled;

        Ok(CompactionMetrics {
            session_id: session_id.to_string(),
            total_snapshots,
            active_snapshots,
            restored_snapshots,
            total_events_compacted,
            total_blobs_stored,
            total_bytes_offloaded,
            snapshots_with_token_counts,
            tokens_before_total,
            tokens_after_total,
            tokens_saved_total,
            compression_ratio,
            edited_summaries_count,
            reconciled,
        })
    })
}
