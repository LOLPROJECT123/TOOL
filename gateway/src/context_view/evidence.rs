//! "Said versus recorded" (Addendum 48): what TOOL itself wrote down between
//! one user message and the next. Records only; the reply's wording is never
//! read and no model judges it.

use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection};
use serde::Serialize;

/// How long a chat approval stays open; older unanswered ones are unknown.
const APPROVAL_OPEN_MINUTES: i64 = 15;
/// Most audit rows, and most events, read for one turn.
pub const MAX_ACTIONS: usize = 200;
const NAME_CHARS: usize = 60;

pub const NOTHING: &str = "No recorded actions in this turn. TOOL cannot confirm anything the reply says it did.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Done,
    Failed,
    Refused,
    Waiting,
    Unknown,
}

/// Tool name, status and time. Never the command, its arguments or the reason.
#[derive(Debug, Clone, Serialize)]
pub struct Action {
    pub tool: String,
    pub status: Status,
    pub outcome: String,
    pub at: String,
}

fn name(s: &str) -> String {
    crate::sandbox::redact_persisted(s).chars().filter(|c| !c.is_control()).take(NAME_CHARS).collect()
}

struct Audit {
    tool: String,
    outcome: String,
    at: String,
    approval_id: Option<String>,
    approver: Option<String>,
}

fn status_of(a: &Audit, all: &[Audit], now: DateTime<Utc>) -> Status {
    match a.outcome.as_str() {
        "executed" | "exited" => Status::Done,
        "error" | "failed" | "timed_out" => Status::Failed,
        "approval_required" => {
            let answered = a.approval_id.is_some()
                && all.iter().any(|b| {
                    b.approval_id == a.approval_id && b.approver.is_some() && b.outcome != "approval_required"
                });
            let age = DateTime::parse_from_rfc3339(&a.at).map(|t| now - t.with_timezone(&Utc));
            if answered {
                Status::Done
            } else if age.is_ok_and(|d| d < Duration::minutes(APPROVAL_OPEN_MINUTES)) {
                Status::Waiting
            } else {
                Status::Unknown
            }
        }
        o if o.starts_with("blocked") || o.starts_with("denied") => Status::Refused,
        _ => Status::Unknown,
    }
}

const AUDIT_COLS: &str = "tool_name, outcome, created_at, approval_id, approver";

fn read_audit(conn: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> rusqlite::Result<Vec<Audit>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map(args, |r| {
            Ok(Audit {
                tool: r.get(0)?,
                outcome: r.get(1)?,
                at: r.get(2)?,
                approval_id: r.get(3)?,
                approver: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn action(a: &Audit, all: &[Audit], now: DateTime<Utc>) -> Action {
    Action { tool: name(&a.tool), status: status_of(a, all, now), outcome: name(&a.outcome), at: a.at.clone() }
}

/// Actions recorded for this chat from `from` (inclusive) to `until`
/// (exclusive; `None`: no end).
pub fn in_window(
    conn: &Connection,
    session_id: &str,
    from: &str,
    until: Option<&str>,
    now: DateTime<Utc>,
) -> rusqlite::Result<Vec<Action>> {
    let limit = MAX_ACTIONS as i64;
    // Rows after the window are read too: an approval can be answered later.
    let all = read_audit(
        conn,
        &format!("SELECT {AUDIT_COLS} FROM audit_log WHERE session_id = ?1 AND created_at >= ?2 ORDER BY created_at ASC LIMIT ?3"),
        &[&session_id, &from, &limit],
    )?;
    let inside = |at: &str| until.is_none_or(|u| at < u);
    let mut out: Vec<Action> = all.iter().filter(|a| inside(&a.at)).map(|a| action(a, &all, now)).collect();
    let mut stmt = conn.prepare(
        "SELECT event_type, CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.tool') END, ts
         FROM events WHERE session_id = ?1 AND event_type IN ('tool_output', 'inbox_answer')
           AND ts >= ?2 ORDER BY seq ASC LIMIT ?3",
    )?;
    let events = stmt
        .query_map(params![session_id, from, limit], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (kind, tool, at) in events.into_iter().filter(|e| inside(&e.2)) {
        let tool = if kind == "inbox_answer" {
            "your answer to a question".into()
        } else {
            name(tool.as_deref().unwrap_or("tool"))
        };
        out.push(Action { tool, status: Status::Done, outcome: kind, at });
    }
    out.sort_by(|a, b| a.at.cmp(&b.at));
    Ok(out)
}

/// Actions that cannot be tied to one chat turn: this chat's records from
/// before its first message, and records naming no existing chat since this
/// chat began. They are never attached to a turn.
pub fn not_linked(
    conn: &Connection,
    session_id: &str,
    first_turn_at: Option<&str>,
    now: DateTime<Utc>,
) -> rusqlite::Result<Vec<Action>> {
    let before = first_turn_at.unwrap_or("9999");
    let rows = read_audit(
        conn,
        &format!(
            "SELECT {AUDIT_COLS} FROM audit_log a WHERE
               (a.session_id = ?1 AND a.created_at < ?2)
               OR (NOT EXISTS (SELECT 1 FROM sessions s WHERE s.id = a.session_id)
                   AND a.created_at >= (SELECT created_at FROM sessions WHERE id = ?1))
             ORDER BY a.created_at DESC LIMIT 50"
        ),
        &[&session_id, &before],
    )?;
    Ok(rows.iter().map(|a| action(a, &rows, now)).collect())
}
