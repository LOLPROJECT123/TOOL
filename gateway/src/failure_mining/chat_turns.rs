//! Chat turns that did not end well, read from the timing records
//! (`trace_spans`). Only the status, the fixed reason word, the model name and
//! the start time are used. See `docs/failure-types.md`.

use super::finder::{read_only, Finding, Limits};
use super::taxonomy::{self, FailureType, Kind};
use crate::db::Database;
use crate::trace_log::store::{self, MAX_SPANS, SWITCH_KEY};
use crate::trace_log::{clean_model, ErrorClass};
use chrono::{DateTime, Utc};
use rusqlite::types::ValueRef;
use serde_json::json;

pub const TABLE: &str = "trace_spans";

pub const RECORDS_OFF: &str =
    "Timing records were off, so failed chat replies from that time are missing.";
pub const OLDER_GONE: &str = "Only the newest records are kept, so older failures may be missing.";
pub const NOT_SAVED: &str = "Some timing records could not be saved, so failures may be missing.";

/// A chat run is stopped after 15 minutes, so a turn still "running" after
/// that has lost its end.
const RUN_LIMIT_NS: i64 = 15 * 60 * 1_000_000_000;

const fn kind_of(
    id: &'static str,
    name: &'static str,
    kind: Kind,
    rule: &'static str,
    example: &'static str,
    expected: &'static str,
) -> FailureType {
    FailureType { id, name, kind, rule, example, expected }
}

/// The types only chat turns can have.
pub const TYPES: &[FailureType] = &[
    kind_of(
        "chat_reply_failed",
        "Chat reply failed",
        Kind::Failure,
        "Timing record of a chat turn with status failed.",
        "The local engine did not answer.",
        "The chat gets a saved reply.",
    ),
    kind_of(
        "chat_reply_declined",
        "Provider declined a chat reply",
        Kind::Refusal,
        "Timing record of a chat turn with status declined.",
        "The provider declined the request.",
        "The same gate refuses it again.",
    ),
    kind_of(
        "chat_spend_refused",
        "Spend limit stopped a chat reply",
        Kind::Refusal,
        "Timing record of a chat turn with status refused and reason spend_refused.",
        "The next call would pass the spend cap.",
        "The same gate refuses it again.",
    ),
    kind_of(
        "chat_not_sent",
        "Chat request not sent",
        Kind::Unclear,
        "Timing record of a chat turn with status refused and any other reason. Nothing was sent; the record cannot tell a refusal from a request that could not be made.",
        "A Local Only chat was pointed at a hosted provider.",
        "Someone reads the source row and says whether it was a refusal or a failure.",
    ),
    kind_of(
        "chat_not_classified",
        "Chat turn not classified",
        Kind::Unclear,
        "Timing record of a chat turn with a status this list does not know.",
        "A status written by another version.",
        "Someone looks at the source row and names the cause.",
    ),
];

/// Every type a report can hold.
pub fn all_types() -> impl Iterator<Item = &'static FailureType> {
    taxonomy::TYPES.iter().chain(TYPES)
}

pub fn get(id: &str) -> Option<&'static FailureType> {
    taxonomy::get(id).or_else(|| TYPES.iter().find(|t| t.id == id))
}

/// The type of a turn's end state, or `None` when it is not counted.
fn turn_type(status: Option<&str>, error_class: Option<&str>) -> Option<&'static str> {
    Some(match status {
        // Stopped by the user or by a restart: neither a failure nor a refusal.
        Some("ok" | "running" | "cancelled" | "interrupted") => return None,
        Some("failed" | "unreachable") => "chat_reply_failed",
        Some("declined") => "chat_reply_declined",
        Some("refused") if error_class == Some(ErrorClass::SpendRefused.label()) => "chat_spend_refused",
        Some("refused") => "chat_not_sent",
        _ => "chat_not_classified",
    })
}

/// The stored reason, only if it is one of the fixed words.
fn reason_word(stored: Option<&str>) -> &'static str {
    use ErrorClass::*;
    let Some(stored) = stored else { return "not recorded" };
    [
        RefusedBeforeSending,
        SpendRefused,
        ProviderDeclined,
        EngineUnreachable,
        CallFailed,
        Cancelled,
        Interrupted,
        Internal,
    ]
    .iter()
    .map(|c| c.label())
    .find(|word| *word == stored)
    .unwrap_or("not recognized")
}

/// `(rowid, span_id, status, error_class, model_asked, start_ns)`. A column
/// that does not hold what it should is read as empty.
type Row = (i64, Option<String>, Option<String>, Option<String>, Option<String>, Option<i64>);

/// A text column, or nothing when it is not readable text, so that one bad row
/// does not stop the others from being read.
fn text(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<Option<String>> {
    Ok(match r.get_ref(i)? {
        ValueRef::Text(bytes) => std::str::from_utf8(bytes).ok().map(str::to_string),
        _ => None,
    })
}

/// The newest turns that did not end with a reply, and why the list may be
/// short. `dropped`: spans lost by the recorder since the gateway started. A
/// table that cannot be read is a reason, not an error.
pub(super) fn read(db: &Database, limits: Limits, dropped: u64) -> (Vec<Finding>, Vec<String>) {
    let mut reasons = Vec::new();
    // Each change of the switch is audited first. The stored setting shows that
    // a change was made. If this cannot be read, records may have been off.
    let was_off = read_only(db, |c| {
        Ok(c.query_row(
            "SELECT EXISTS (SELECT 1 FROM settings WHERE key = ?1) AND EXISTS (SELECT 1 FROM audit_log
                 WHERE tool_name = 'trace_log_switch' AND command_or_args = 'enabled=false')",
            [SWITCH_KEY],
            |r| r.get::<_, bool>(0),
        )?)
    });
    if !store::enabled(db) || was_off.unwrap_or(true) {
        reasons.push(RECORDS_OFF.to_string());
    }

    let read = read_only(db, |c| {
        let kept: i64 = c.query_row("SELECT COUNT(*) FROM trace_spans", [], |r| r.get(0))?;
        let rows: Vec<Row> = c
            .prepare(
                "SELECT rowid,
                        CASE WHEN typeof(span_id) = 'text' AND length(span_id) = 16 THEN span_id END,
                        CASE WHEN typeof(status) = 'text' AND length(status) <= 40 THEN status END,
                        CASE WHEN typeof(error_class) = 'text' AND length(error_class) <= 40 THEN error_class END,
                        CASE WHEN typeof(model_asked) = 'text' AND length(model_asked) <= 1024 THEN model_asked END,
                        CASE WHEN typeof(start_ns) = 'integer' THEN start_ns END
                 FROM trace_spans WHERE kind = 'turn' AND status IS NOT 'ok'
                     AND (origin IS NULL OR origin = 'chat')
                 ORDER BY rowid DESC LIMIT ?1",
            )?
            .query_map([limits.rows as i64 + 1], |r| {
                Ok((r.get(0)?, text(r, 1)?, text(r, 2)?, text(r, 3)?, text(r, 4)?, r.get(5)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok((kept, rows))
    });
    let (kept, mut rows) = match read {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "failure list: the timing records could not be read");
            let why = if e.to_string().contains("no such table") { "the table is missing" } else { "the table could not be read" };
            reasons.push(format!("Failed chat replies are not included: {why}."));
            return (Vec::new(), reasons);
        }
    };
    if kept >= MAX_SPANS {
        reasons.push(OLDER_GONE.to_string());
    }
    if dropped > 0 {
        reasons.push(NOT_SAVED.to_string());
    }
    if rows.len() > limits.rows {
        rows.truncate(limits.rows);
        reasons.push(format!("Only the newest {} chat turns without a reply were read.", limits.rows));
    }

    let now = Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let mut found = Vec::new();
    let mut no_end = 0;
    for (rowid, span_id, status, error_class, model, start_ns) in rows {
        if status.as_deref() == Some("running") && start_ns.is_none_or(|s| now.saturating_sub(s) > RUN_LIMIT_NS) {
            no_end += 1;
        }
        let Some(type_id) = turn_type(status.as_deref(), error_class.as_deref()) else { continue };
        let word = reason_word(error_class.as_deref());
        let model = model.as_deref().and_then(clean_model).unwrap_or_else(|| "not recorded".into());
        // Only an id of the shape the recorder writes is shown.
        let row_id = span_id
            .filter(|id| id.bytes().all(|b| b.is_ascii_hexdigit()))
            .unwrap_or_else(|| format!("row-{rowid}"));
        found.push(Finding {
            type_id,
            table: TABLE,
            row_id,
            at: start_ns
                .map_or_else(|| "not recorded".into(), |ns| DateTime::<Utc>::from_timestamp_nanos(ns).to_rfc3339()),
            app_version: None,
            detail: format!("error_class={word} model={model}"),
            session_id: None,
            chat_title: None,
            source: json!({ "record": "chat turn", "error_class": word, "model": model }),
        });
    }
    if no_end > 0 {
        reasons.push(format!("{no_end} chat turn(s) have no recorded end, so how they ended is not known."));
    }
    (found, reasons)
}
