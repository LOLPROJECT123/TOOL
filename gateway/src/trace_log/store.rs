//! The span table, the background writer and the on/off switch.

use super::{ErrorClass, Span, Status};
use crate::db::Database;
use anyhow::Result;
use rusqlite::{params, Connection};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

/// The newest spans kept; older ones are removed.
pub const MAX_SPANS: i64 = 20_000;
/// Most rows removed in one go.
const REMOVE_BATCH: i64 = 500;
/// Spans waiting to be written before new ones are dropped.
const QUEUE: usize = 1024;
pub const SWITCH_KEY: &str = "trace_log_enabled";

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS trace_spans (
            span_id TEXT PRIMARY KEY,
            trace_id TEXT NOT NULL,
            parent_id TEXT,
            session_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            status TEXT NOT NULL,
            start_ns INTEGER NOT NULL,
            duration_ns INTEGER,
            provider TEXT,
            model_asked TEXT,
            model_served TEXT,
            input_tokens INTEGER,
            output_tokens INTEGER,
            cached_tokens INTEGER,
            ttft_ms REAL,
            ttft_source TEXT,
            error_class TEXT,
            retry_count INTEGER,
            harness_version TEXT NOT NULL,
            privacy_class TEXT,
            left_computer INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_trace_spans_session ON trace_spans(session_id, start_ns);
        CREATE INDEX IF NOT EXISTS idx_trace_spans_running ON trace_spans(run_id) WHERE status = 'running';",
    )
}

/// This process. A span still "running" under another one was cut off.
fn run_id() -> &'static str {
    static RUN: OnceLock<String> = OnceLock::new();
    RUN.get_or_init(|| Uuid::new_v4().simple().to_string())
}

/// On unless the owner switched it off. A value that cannot be understood
/// counts as off.
pub fn enabled(db: &Database) -> bool {
    match db.get_setting(SWITCH_KEY) {
        Ok(Some((v, _))) => v.as_bool().unwrap_or(false),
        Ok(None) => true,
        Err(_) => false,
    }
}

pub fn set_enabled(db: &Database, on: bool) -> Result<()> {
    db.set_setting(SWITCH_KEY, &serde_json::Value::Bool(on), true)
}

/// Close spans that an earlier gateway process left running.
pub fn close_interrupted(db: &Database) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            "UPDATE trace_spans SET status = ?1, error_class = ?2 WHERE status = 'running' AND run_id <> ?3",
            params![Status::Interrupted.label(), ErrorClass::Interrupted.label(), run_id()],
        )?;
        Ok(())
    })
}

/// Insert or finish one span, then keep the newest `max`. With tracing off no
/// row is added; one already there is still finished.
pub fn write(db: &Database, s: &Span, max: i64) -> Result<()> {
    let on = enabled(db);
    let a = &s.attrs;
    db.with_conn(|c| {
        let finished = c.execute(
            "UPDATE trace_spans SET status = ?2, duration_ns = ?3, model_served = ?4, input_tokens = ?5,
                output_tokens = ?6, cached_tokens = ?7, ttft_ms = ?8, ttft_source = ?9, error_class = ?10,
                left_computer = ?11 WHERE span_id = ?1",
            params![
                s.span_id,
                s.status.label(),
                s.duration_ns,
                a.model_served,
                a.input_tokens,
                a.output_tokens,
                a.cached_tokens,
                a.ttft_ms,
                a.ttft_source,
                a.error_class.map(|e| e.label()),
                a.left_computer,
            ],
        )?;
        if finished > 0 || !on {
            return Ok(());
        }
        c.execute(
            "INSERT INTO trace_spans (span_id, trace_id, parent_id, session_id, run_id, kind, status, start_ns,
                duration_ns, provider, model_asked, model_served, input_tokens, output_tokens, cached_tokens,
                ttft_ms, ttft_source, error_class, retry_count, harness_version, privacy_class, left_computer)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
            params![
                s.span_id,
                s.trace_id,
                s.parent_id,
                s.session_id,
                run_id(),
                s.kind.label(),
                s.status.label(),
                s.start_ns,
                s.duration_ns,
                a.provider,
                a.model_asked,
                a.model_served,
                a.input_tokens,
                a.output_tokens,
                a.cached_tokens,
                a.ttft_ms,
                a.ttft_source,
                a.error_class.map(|e| e.label()),
                a.retry_count,
                env!("CARGO_PKG_VERSION"),
                a.privacy_class,
                a.left_computer,
            ],
        )?;
        let over: i64 = c.query_row("SELECT COUNT(*) FROM trace_spans", [], |r| r.get::<_, i64>(0))? - max;
        if over > 0 {
            c.execute(
                "DELETE FROM trace_spans WHERE rowid IN (SELECT rowid FROM trace_spans ORDER BY rowid LIMIT ?1)",
                params![over.min(REMOVE_BATCH)],
            )?;
        }
        Ok(())
    })
}

enum Message {
    Write(Database, Box<Span>),
    #[cfg(test)]
    Flush(SyncSender<()>),
}

/// Writes spans on its own thread, so a chat never waits for the database on
/// account of tracing.
pub struct Recorder {
    tx: SyncSender<Message>,
    dropped: Arc<AtomicU64>,
}

impl Recorder {
    pub fn new(queue: usize, max_spans: i64) -> Self {
        let (tx, rx) = sync_channel(queue);
        let dropped = Arc::new(AtomicU64::new(0));
        let lost = dropped.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("trace-log".into())
            .spawn(move || run(rx, max_spans, &lost))
        {
            tracing::warn!(error = %e, "tracing: the writer could not start; spans are counted as dropped");
        }
        Self { tx, dropped }
    }

    pub fn global() -> &'static Recorder {
        static GLOBAL: OnceLock<Recorder> = OnceLock::new();
        GLOBAL.get_or_init(|| Recorder::new(QUEUE, MAX_SPANS))
    }

    /// Queue one span. Never blocks.
    pub fn record(&self, db: &Database, span: Span) {
        if self.tx.try_send(Message::Write(db.clone(), Box::new(span))).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Spans lost since the gateway started.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Wait until everything queued before this call is written.
    #[cfg(test)]
    pub fn flush(&self) {
        let (tx, rx) = sync_channel(1);
        self.tx.send(Message::Flush(tx)).expect("writer running");
        rx.recv().expect("writer running");
    }
}

fn run(rx: Receiver<Message>, max_spans: i64, dropped: &AtomicU64) {
    while let Ok(message) = rx.recv() {
        match message {
            Message::Write(db, span) => {
                if let Err(e) = write(&db, &span, max_spans) {
                    dropped.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(error = %e, "tracing: a span was not written");
                }
            }
            #[cfg(test)]
            Message::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

/// One stored span, as the screen and the export read it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Row {
    pub span_id: String,
    pub trace_id: String,
    pub parent_id: Option<String>,
    pub session_id: String,
    pub kind: String,
    pub status: String,
    pub start_ns: i64,
    pub duration_ns: Option<i64>,
    pub provider: Option<String>,
    pub model_asked: Option<String>,
    pub model_served: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cached_tokens: Option<i64>,
    pub ttft_ms: Option<f64>,
    pub ttft_source: Option<String>,
    pub error_class: Option<String>,
    pub retry_count: Option<i64>,
    pub harness_version: String,
    pub privacy_class: Option<String>,
    pub left_computer: Option<bool>,
}

const COLUMNS: &str = "span_id, trace_id, parent_id, session_id, kind, status, start_ns, duration_ns, provider,
    model_asked, model_served, input_tokens, output_tokens, cached_tokens, ttft_ms, ttft_source, error_class,
    retry_count, harness_version, privacy_class, left_computer";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        span_id: r.get(0)?,
        trace_id: r.get(1)?,
        parent_id: r.get(2)?,
        session_id: r.get(3)?,
        kind: r.get(4)?,
        status: r.get(5)?,
        start_ns: r.get(6)?,
        duration_ns: r.get(7)?,
        provider: r.get(8)?,
        model_asked: r.get(9)?,
        model_served: r.get(10)?,
        input_tokens: r.get(11)?,
        output_tokens: r.get(12)?,
        cached_tokens: r.get(13)?,
        ttft_ms: r.get(14)?,
        ttft_source: r.get(15)?,
        error_class: r.get(16)?,
        retry_count: r.get(17)?,
        harness_version: r.get(18)?,
        privacy_class: r.get(19)?,
        left_computer: r.get(20)?,
    })
}

/// Spans of one chat (or all), started in `[from_ns, to_ns]`, oldest first.
pub fn spans(db: &Database, session_id: Option<&str>, from_ns: i64, to_ns: i64) -> Result<Vec<Row>> {
    close_interrupted(db)?;
    db.with_conn(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {COLUMNS} FROM trace_spans
             WHERE (?1 IS NULL OR session_id = ?1) AND start_ns BETWEEN ?2 AND ?3 ORDER BY start_ns, rowid"
        ))?;
        let rows = stmt.query_map(params![session_id, from_ns, to_ns], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// The newest `limit` turns of a chat, each with its spans.
pub fn turns(db: &Database, session_id: &str, limit: i64) -> Result<Vec<Vec<Row>>> {
    close_interrupted(db)?;
    db.with_conn(|c| {
        let mut ids = c.prepare(
            "SELECT trace_id FROM trace_spans WHERE session_id = ?1 AND kind = 'turn'
             ORDER BY start_ns DESC, rowid DESC LIMIT ?2",
        )?;
        let ids = ids
            .query_map(params![session_id, limit], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut stmt = c.prepare(&format!(
            "SELECT {COLUMNS} FROM trace_spans WHERE session_id = ?1 AND trace_id = ?2 ORDER BY start_ns, rowid"
        ))?;
        ids.iter()
            .map(|id| Ok(stmt.query_map(params![session_id, id], row)?.collect::<rusqlite::Result<Vec<_>>>()?))
            .collect()
    })
}

pub fn count(db: &Database) -> Result<i64> {
    db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM trace_spans", [], |r| r.get(0))?))
}
