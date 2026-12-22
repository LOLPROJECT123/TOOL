//! "Said versus recorded" (Addendum 48): what TOOL itself wrote down between
//! one user message and the next. Records only; the reply's wording is never
//! read and no model judges it.

use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection};
use serde::Serialize;

/// How long a chat approval stays open; older unanswered ones are unknown.
pub const APPROVAL_OPEN_MINUTES: i64 = 15;
/// Most actions shown for one turn.
pub const MAX_ACTIONS: usize = 200;
/// Most unlinked actions shown.
pub const MAX_NOT_LINKED: usize = 50;
/// Most audit rows, and most events, read for one page.
const MAX_READ: usize = 5000;
const NAME_CHARS: usize = 60;

pub const NOTHING: &str = "No recorded actions in this turn. TOOL cannot confirm anything the reply says it did.";
pub const NOTHING_BY_ASSISTANT: &str = "No recorded actions by the assistant or its agents in this turn. \
TOOL cannot confirm anything the reply says it did.";
pub const NOTHING_UNCLEAR: &str = "No recorded actions by the assistant or its agents in this turn. \
Some records do not say who did them. TOOL cannot confirm anything the reply says it did.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Done,
    Failed,
    Refused,
    Waiting,
    Unknown,
}

/// Who the record names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum By {
    /// The assistant or one of its agents.
    Agent,
    You,
    Tool,
    Unclear,
}

/// Who, tool name, status and time. Never the command, its arguments or the
/// reason.
#[derive(Debug, Clone, Serialize)]
pub struct Action {
    pub by: By,
    pub actor: String,
    pub tool: String,
    pub status: Status,
    pub outcome: String,
    pub at: String,
}

/// The sentence for a turn, or `None` when the assistant or its agents did
/// something on record.
pub fn note_for(actions: &[Action]) -> Option<&'static str> {
    if actions.iter().any(|a| a.by == By::Agent) {
        None
    } else if actions.is_empty() {
        Some(NOTHING)
    } else if actions.iter().any(|a| a.by == By::Unclear) {
        Some(NOTHING_UNCLEAR)
    } else {
        Some(NOTHING_BY_ASSISTANT)
    }
}

/// Redacted whole first (a registered secret may hold a ":"), then piece by
/// piece so a key after `agent:` is still recognised. Reads the environment,
/// so it runs outside the database lock.
fn name(s: &str) -> String {
    let whole = crate::sandbox::redact_persisted(s);
    whole.split(':').map(crate::sandbox::redact_persisted).collect::<Vec<_>>().join(":").chars().filter(|c| !c.is_control()).take(NAME_CHARS).collect()
}

fn who(actor: &str) -> By {
    if actor.starts_with("agent:") || actor == "agent" || actor == "assistant" {
        By::Agent
    } else if actor == "owner" || actor.starts_with("owner:") || actor.starts_with("phone:") {
        By::You
    } else if actor == "gateway" {
        By::Tool
    } else {
        By::Unclear
    }
}

/// One record as read: names are not yet redacted.
pub struct Audit {
    actor: String,
    tool: String,
    outcome: String,
    at: String,
    approval_id: Option<String>,
}

fn plain_status(outcome: &str) -> Status {
    match outcome {
        "executed" | "exited" | "tool_output" | "inbox_answer" => Status::Done,
        "error" | "failed" | "timed_out" => Status::Failed,
        "refused" => Status::Refused,
        o if o.starts_with("blocked") || o.starts_with("denied") => Status::Refused,
        _ => Status::Unknown,
    }
}

/// An approval request takes the status of the record that really answered
/// it. A code that did not match leaves the request unanswered.
fn status_of(a: &Audit, all: &[Audit], now: DateTime<Utc>) -> Status {
    if a.outcome != "approval_required" {
        return plain_status(&a.outcome);
    }
    let answer = a.approval_id.as_ref().and_then(|id| {
        all.iter().find(|b| {
            b.approval_id.as_ref() == Some(id)
                && b.at >= a.at
                && b.outcome != "approval_required"
                && b.outcome != "blocked_approval_mismatch"
        })
    });
    if let Some(b) = answer {
        return plain_status(&b.outcome);
    }
    let age = DateTime::parse_from_rfc3339(&a.at).map(|t| now - t.with_timezone(&Utc));
    if age.is_ok_and(|d| d < Duration::minutes(APPROVAL_OPEN_MINUTES)) {
        Status::Waiting
    } else {
        Status::Unknown
    }
}

const AUDIT_COLS: &str = "actor, tool_name, outcome, created_at, approval_id";

fn read_audit(conn: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> rusqlite::Result<Vec<Audit>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map(args, |r| {
            Ok(Audit { actor: r.get(0)?, tool: r.get(1)?, outcome: r.get(2)?, at: r.get(3)?, approval_id: r.get(4)? })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn action(a: &Audit, all: &[Audit], now: DateTime<Utc>) -> Action {
    Action {
        by: if a.outcome == "inbox_answer" { By::You } else { who(&a.actor) },
        actor: name(&a.actor),
        tool: name(&a.tool),
        status: status_of(a, all, now),
        outcome: name(&a.outcome),
        at: a.at.clone(),
    }
}

/// The records of one page of turns, read once and split in memory.
#[derive(Default)]
pub struct Records {
    audit: Vec<Audit>,
    events: Vec<Audit>,
    /// Set when a read was cut: nothing after this time is known to be shown.
    cut_after: Option<String>,
}

impl Records {
    /// The actions from `from` (inclusive) to `until` (exclusive; `None`: no
    /// end), and whether more exist than are shown.
    pub fn window(&self, from: &str, until: Option<&str>, now: DateTime<Utc>) -> (Vec<Action>, bool) {
        let inside = |at: &str| at >= from && until.is_none_or(|u| at < u);
        let mut rows: Vec<&Audit> = self.audit.iter().chain(&self.events).filter(|a| inside(&a.at)).collect();
        rows.sort_by(|a, b| a.at.cmp(&b.at));
        let cut = self.cut_after.as_deref().is_some_and(|c| until.is_none_or(|u| u > c));
        let more = cut || rows.len() > MAX_ACTIONS;
        rows.truncate(MAX_ACTIONS);
        (rows.into_iter().map(|a| action(a, &self.audit, now)).collect(), more)
    }

    fn note_cut(&mut self, last: &str) {
        if self.cut_after.as_deref().is_none_or(|c| last < c) {
            self.cut_after = Some(last.to_string());
        }
    }
}

/// An approval can be answered after the turn that asked for it, so audit
/// rows are read a little past the page's end.
pub fn read_audit_range(
    conn: &Connection,
    session_id: &str,
    from: &str,
    until: Option<&str>,
    records: &mut Records,
) -> rusqlite::Result<()> {
    let end = until
        .and_then(|u| DateTime::parse_from_rfc3339(u).ok())
        .map(|t| (t.with_timezone(&Utc) + Duration::minutes(APPROVAL_OPEN_MINUTES)).to_rfc3339())
        .unwrap_or_else(|| "9999".into());
    let limit = MAX_READ as i64 + 1;
    records.audit = read_audit(
        conn,
        &format!(
            "SELECT {AUDIT_COLS} FROM audit_log
             WHERE session_id = ?1 AND created_at >= ?2 AND created_at < ?3 ORDER BY created_at ASC LIMIT ?4"
        ),
        &[&session_id, &from, &end, &limit],
    )?;
    if records.audit.len() > MAX_READ {
        records.audit.truncate(MAX_READ);
        if let Some(last) = records.audit.last().map(|a| a.at.clone()) {
            records.note_cut(&last);
        }
    }
    Ok(())
}

/// Tool results and your answers to questions, from the event log.
pub fn read_events(
    conn: &Connection,
    session_id: &str,
    from: &str,
    records: &mut Records,
) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare(
        "SELECT event_type, CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.tool') END,
                ts, actor_kind, actor_id
         FROM events WHERE session_id = ?1 AND event_type IN ('tool_output', 'inbox_answer')
           AND ts >= ?2 ORDER BY seq ASC LIMIT ?3",
    )?;
    let rows = stmt
        .query_map(params![session_id, from, MAX_READ as i64], |r| {
            let kind: String = r.get(0)?;
            let tool: Option<String> = r.get(1)?;
            let (actor_kind, actor_id): (String, String) = (r.get(3)?, r.get(4)?);
            let answered = kind == "inbox_answer";
            let actor = if actor_kind == "assistant" { actor_kind } else { actor_id };
            let tool = if answered { "your answer to a question".into() } else { tool.unwrap_or_else(|| "tool".into()) };
            Ok(Audit { actor, tool, outcome: kind, at: r.get(2)?, approval_id: None })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.len() == MAX_READ {
        if let Some(last) = rows.last().map(|a| a.at.clone()) {
            records.note_cut(&last);
        }
    }
    records.events = rows;
    Ok(())
}

/// Actions that cannot be tied to one chat turn: this chat's records from
/// before its first message of its own, and records naming no existing chat
/// since this chat began. They are never attached to a turn. The flag says
/// more exist than are shown.
pub fn not_linked(
    conn: &Connection,
    session_id: &str,
    first_turn_at: Option<&str>,
) -> rusqlite::Result<(Vec<Audit>, bool)> {
    let before = first_turn_at.unwrap_or("9999");
    let limit = MAX_NOT_LINKED as i64 + 1;
    let mut rows = read_audit(
        conn,
        &format!(
            "SELECT {AUDIT_COLS} FROM audit_log WHERE session_id = ?1 AND created_at < ?2
             ORDER BY created_at DESC LIMIT ?3"
        ),
        &[&session_id, &before, &limit],
    )?;
    // Names in the audit log that are not a chat. The index is walked name by
    // name, so the cost does not grow with the rows of other chats.
    let mut stmt = conn.prepare(
        "WITH RECURSIVE names(n) AS (
             SELECT min(session_id) FROM audit_log
             UNION ALL
             SELECT (SELECT min(session_id) FROM audit_log WHERE session_id > n) FROM names WHERE n IS NOT NULL)
         SELECT n FROM names WHERE n IS NOT NULL AND n NOT IN (SELECT id FROM sessions)",
    )?;
    let loose = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for other in loose {
        rows.extend(read_audit(
            conn,
            &format!(
                "SELECT {AUDIT_COLS} FROM audit_log WHERE session_id = ?1
                   AND created_at >= (SELECT created_at FROM sessions WHERE id = ?2)
                 ORDER BY created_at DESC LIMIT ?3"
            ),
            &[&other, &session_id, &limit],
        )?);
    }
    rows.sort_by(|a, b| b.at.cmp(&a.at));
    let more = rows.len() > MAX_NOT_LINKED;
    rows.truncate(MAX_NOT_LINKED);
    Ok((rows, more))
}

/// Records as they are shown.
pub fn shown(rows: &[Audit], now: DateTime<Utc>) -> Vec<Action> {
    rows.iter().map(|a| action(a, rows, now)).collect()
}
