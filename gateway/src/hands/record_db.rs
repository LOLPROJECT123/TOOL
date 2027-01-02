//! SQLite-backed `Record` store for computer control steps.
//!
//! Stores only the minimal fields in `StepRecord` (`id`, `session_id`,
//! `at_unix_ms`, `program`, `step`, `element_kind`, `element_name`, `text`,
//! `decided`, `outcome`). There are no columns for window titles, look
//! snapshots, or password field text.

use super::desk::{Decided, Outcome, Record, StepRecord};
use super::trace_report::{
    build_report, is_valid_session_id, ReportError, TraceReport, MAX_REPORT_STEPS,
};
use super::types::Kind;
use crate::sandbox::redact_persisted;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const BUSY_TIMEOUT: Duration = Duration::from_millis(100);
const RECORDED_NAME_CHARS: usize = 80;
pub(in crate::hands) const RECORD_DB_FILE: &str = "hands.db";

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS hands_steps (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    at_unix_ms INTEGER NOT NULL,
    program TEXT NOT NULL,
    step TEXT NOT NULL,
    element_kind TEXT,
    element_name TEXT,
    text TEXT,
    decided TEXT NOT NULL,
    outcome TEXT
);
CREATE INDEX IF NOT EXISTS idx_hands_steps_session_at ON hands_steps(session_id, at_unix_ms);
";

/// One persisted row from `hands_steps`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::hands) struct StoredStep {
    pub id: String,
    pub session_id: String,
    pub at_unix_ms: i64,
    pub program: String,
    pub step: String,
    pub element_kind: Option<String>,
    pub element_name: Option<String>,
    pub text: Option<String>,
    pub decided: String,
    pub outcome: Option<String>,
}

/// Fail-closed SQLite implementation of `desk::Record`.
pub(in crate::hands) struct SqliteRecord {
    conn: Mutex<Connection>,
}

impl SqliteRecord {
    pub(in crate::hands) fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        Self::from_conn(conn)
    }

    pub(in crate::hands) fn open_in_memory() -> rusqlite::Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::from_conn(conn)
    }

    pub(in crate::hands) fn from_conn(conn: Connection) -> rusqlite::Result<Self> {
        migrate(&conn)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// Read all recorded steps for `session`, ordered chronologically.
    pub(in crate::hands) fn list_session(&self, session: Uuid) -> rusqlite::Result<Vec<StoredStep>> {
        let conn = self.conn.lock().map_err(|_| {
            rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::other(
                "hands record lock poisoned",
            )))
        })?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, at_unix_ms, program, step, element_kind, element_name, text, decided, outcome
             FROM hands_steps
             WHERE session_id = ?1
             ORDER BY at_unix_ms ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![session.to_string()], |row| {
            Ok(StoredStep {
                id: row.get(0)?,
                session_id: row.get(1)?,
                at_unix_ms: row.get(2)?,
                program: row.get(3)?,
                step: row.get(4)?,
                element_kind: row.get(5)?,
                element_name: row.get(6)?,
                text: row.get(7)?,
                decided: row.get(8)?,
                outcome: row.get(9)?,
            })
        })?;
        rows.collect()
    }

    /// Export recorded steps for `session_id`, failing closed if more than
    /// `MAX_REPORT_STEPS` rows exist.
    pub(in crate::hands) fn export_steps(
        &self,
        session_id: &str,
    ) -> rusqlite::Result<Vec<StoredStep>> {
        if !is_valid_session_id(session_id) {
            return Err(rusqlite::Error::InvalidParameterName(
                "session_id must be non-empty without leading or trailing whitespace".to_string(),
            ));
        }
        let rows = self.query_export_rows(session_id)?;
        if rows.len() > MAX_REPORT_STEPS {
            return Err(rusqlite::Error::ToSqlConversionFailure(Box::new(
                std::io::Error::other(format!(
                    "session exceeds MAX_REPORT_STEPS ({MAX_REPORT_STEPS})"
                )),
            )));
        }
        Ok(rows)
    }

    fn query_export_rows(&self, session_id: &str) -> rusqlite::Result<Vec<StoredStep>> {
        let conn = self.conn.lock().map_err(|_| {
            rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::other(
                "hands record lock poisoned",
            )))
        })?;
        query_rows_for_session(&conn, session_id)
    }

    /// Export a redacted, SHA-256-verified `TraceReport` for `session_id`.
    pub(in crate::hands) fn export_trace_report(
        &self,
        session_id: &str,
    ) -> Result<TraceReport, ReportError> {
        if !is_valid_session_id(session_id) {
            return Err(ReportError::EmptySessionId);
        }
        let steps = self
            .query_export_rows(session_id)
            .map_err(|e| ReportError::Storage(e.to_string()))?;
        if steps.len() > MAX_REPORT_STEPS {
            return Err(ReportError::TooManySteps {
                count: steps.len(),
                max: MAX_REPORT_STEPS,
            });
        }
        build_report(session_id, &steps)
    }

    #[cfg(test)]
    pub(in crate::hands) fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> T) -> T {
        let conn = self.conn.lock().unwrap();
        f(&conn)
    }
}

fn query_rows_for_session(conn: &Connection, session_id: &str) -> rusqlite::Result<Vec<StoredStep>> {
    let limit = (MAX_REPORT_STEPS + 1) as i64;
    let mut stmt = conn.prepare(
        "SELECT id, session_id, at_unix_ms, program, step, element_kind, element_name, text, decided, outcome
         FROM hands_steps
         WHERE session_id = ?1
         ORDER BY at_unix_ms ASC, id ASC
         LIMIT ?2",
    )?;
    let rows: Vec<StoredStep> = stmt
        .query_map(params![session_id, limit], |row| {
            Ok(StoredStep {
                id: row.get(0)?,
                session_id: row.get(1)?,
                at_unix_ms: row.get(2)?,
                program: row.get(3)?,
                step: row.get(4)?,
                element_kind: row.get(5)?,
                element_name: row.get(6)?,
                text: row.get(7)?,
                decided: row.get(8)?,
                outcome: row.get(9)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Read-only export of a portable, SHA-256-verified `TraceReport` from `path`.
/// Never creates the database file or executes schema/write statements.
pub(in crate::hands) fn read_trace_report(
    path: &Path,
    session_id: Option<&str>,
) -> Result<TraceReport, ReportError> {
    if let Some(sid) = session_id {
        if !is_valid_session_id(sid) {
            return Err(ReportError::EmptySessionId);
        }
    }
    if !path.exists() {
        return build_report(session_id.unwrap_or("none"), &[]);
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| ReportError::Storage(e.to_string()))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|e| ReportError::Storage(e.to_string()))?;

    let target_session = match session_id {
        Some(sid) => sid.to_string(),
        None => {
            let latest: Option<String> = conn
                .query_row(
                    "SELECT session_id FROM hands_steps ORDER BY at_unix_ms DESC, id DESC LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| ReportError::Storage(e.to_string()))?;
            match latest {
                Some(sid) => sid,
                None => return build_report("none", &[]),
            }
        }
    };

    let steps = query_rows_for_session(&conn, &target_session)
        .map_err(|e| ReportError::Storage(e.to_string()))?;
    if steps.len() > MAX_REPORT_STEPS {
        return Err(ReportError::TooManySteps {
            count: steps.len(),
            max: MAX_REPORT_STEPS,
        });
    }
    build_report(&target_session, &steps)
}

fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(SCHEMA_SQL)
}

fn cap_element_name(redacted: &str, max_chars: usize) -> String {
    let mut capped: String = redacted.chars().take(max_chars).collect();
    if capped.len() < redacted.len() {
        if let Some(pos) = capped.rfind("[REDACTED_") {
            if !capped[pos..].contains(']') {
                capped.truncate(pos);
            }
        } else if let Some(pos) = capped.rfind('[') {
            let tail = &capped[pos..];
            if !tail.contains(']')
                && ("[REDACTED_SECRET]".starts_with(tail) || "[REDACTED_CANARY]".starts_with(tail))
            {
                capped.truncate(pos);
            }
        }
    }
    capped
}

fn unix_ms(at: SystemTime) -> Result<i64, ()> {
    let ms = at.duration_since(UNIX_EPOCH).map_err(|_| ())?.as_millis();
    i64::try_from(ms).map_err(|_| ())
}

fn kind_word(kind: Kind) -> &'static str {
    match kind {
        Kind::Button => "button",
        Kind::Link => "link",
        Kind::MenuEntry => "menu_entry",
        Kind::Menu => "menu",
        Kind::Tab => "tab",
        Kind::TextField => "text_field",
        Kind::PasswordField => "password_field",
        Kind::Tick => "tick",
        Kind::Radio => "radio",
        Kind::ListItem => "list_item",
        Kind::TreeItem => "tree_item",
        Kind::Text => "text",
        Kind::Pane => "pane",
        Kind::Other => "other",
    }
}

fn decided_word(decided: Decided) -> &'static str {
    match decided {
        Decided::OwnerYes => "owner_yes",
        Decided::FreeStep => "free_step",
    }
}

fn outcome_word(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Done => "done",
        Outcome::Unconfirmed => "unconfirmed",
        Outcome::NotDone => "not_done",
    }
}

impl Record for SqliteRecord {
    fn before(&self, step: &StepRecord) -> Result<(), ()> {
        // Defense-in-depth: never persist anything targeting a password field.
        if matches!(step.element, Some((Kind::PasswordField, _))) {
            return Err(());
        }

        let id = step.id.to_string();
        let session_id = step.session.to_string();
        let at_unix_ms = unix_ms(step.at)?;
        let program = redact_persisted(&step.program);
        let (element_kind, element_name) = match &step.element {
            Some((kind, name)) => {
                // Redact before truncating so a secret near the boundary is still caught,
                // and avoid leaving a clipped `[REDACTED_...` marker at the cut.
                let redacted = redact_persisted(name);
                let capped = cap_element_name(&redacted, RECORDED_NAME_CHARS);
                (Some(kind_word(*kind)), Some(capped))
            }
            None => (None, None),
        };
        let text = step.text.as_deref().map(redact_persisted);
        let decided = decided_word(step.decided);

        let mut conn = self.conn.lock().map_err(|_| ())?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ())?;
        tx.execute(
            "INSERT INTO hands_steps
                 (id, session_id, at_unix_ms, program, step, element_kind, element_name, text, decided, outcome)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL)",
            params![id, session_id, at_unix_ms, program, step.step, element_kind, element_name, text, decided],
        )
        .map_err(|_| ())?;
        tx.commit().map_err(|_| ())
    }

    fn after(&self, id: Uuid, outcome: Outcome) -> Result<(), ()> {
        let mut conn = self.conn.lock().map_err(|_| ())?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ())?;
        let rows = tx
            .execute(
                "UPDATE hands_steps SET outcome = ?1 WHERE id = ?2 AND outcome IS NULL",
                params![outcome_word(outcome), id.to_string()],
            )
            .map_err(|_| ())?;
        if rows != 1 {
            return Err(());
        }
        tx.commit().map_err(|_| ())
    }
}
