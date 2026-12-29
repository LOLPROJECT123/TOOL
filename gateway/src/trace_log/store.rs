//! The span table, the background writer and the on/off switch.

use super::{ErrorClass, Origin, Span, Status};
use crate::db::Database;
use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use uuid::Uuid;

/// The SQL condition for the rows of chat replies, for whoever means only
/// those. Rows from before the origin was kept have none.
pub const CHAT_ROWS: &str = "(origin IS NULL OR origin = 'chat')";
/// At most this many spans are kept; the rest are removed.
pub const MAX_SPANS: i64 = 20_000;
/// Most rows removed in one go.
const REMOVE_BATCH: i64 = 500;
/// Spans waiting to be written before new ones are dropped.
const QUEUE: usize = 1024;
/// How long the writer waits for another write to finish before it drops the
/// span. Tests wait much longer, so that a slow machine loses nothing.
const BUSY: Duration = if cfg!(test) { Duration::from_secs(30) } else { Duration::from_millis(50) };
/// A span still running after this long had its end lost: chat runs are
/// stopped after 15 minutes.
const RUN_LIMIT_NS: i64 = 15 * 60 * 1_000_000_000;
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
    )?;
    // Columns added later. `served_tracked` marks rows where an empty
    // `model_served` means "not reported".
    // An empty `origin` is a row from before it was kept: a chat's.
    for (col, ddl) in
        [("decline_category", "TEXT"), ("served_tracked", "INTEGER NOT NULL DEFAULT 0"), ("origin", "TEXT")]
    {
        let exists: bool =
            conn.prepare("SELECT 1 FROM pragma_table_info('trace_spans') WHERE name = ?1")?.exists(params![col])?;
        if !exists {
            conn.execute_batch(&format!("ALTER TABLE trace_spans ADD COLUMN {col} {ddl};"))?;
        }
    }
    // Only now that the column is there.
    conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_trace_spans_other ON trace_spans(origin) WHERE origin <> 'chat';")?;
    Ok(())
}

/// This process. A span still "running" under another one was cut off.
fn run_id() -> &'static str {
    static RUN: OnceLock<String> = OnceLock::new();
    RUN.get_or_init(|| Uuid::new_v4().simple().to_string())
}

/// On unless the owner switched it off. A value that cannot be read or
/// understood counts as off.
fn read_switch(c: &Connection) -> bool {
    let stored = c
        .query_row("SELECT value_json FROM settings WHERE key = ?1", params![SWITCH_KEY], |r| r.get::<_, String>(0))
        .optional();
    match stored {
        Ok(None) => true,
        Ok(Some(v)) => v == "true",
        Err(_) => false,
    }
}

pub fn enabled(db: &Database) -> bool {
    db.with_conn(|c| Ok(read_switch(c))).unwrap_or(false)
}

/// The database file to write spans to, when tracing is on.
pub fn file_if_enabled(db: &Database) -> Option<Arc<Path>> {
    db.with_conn(|c| {
        if !read_switch(c) {
            return Ok(None);
        }
        let file: String =
            c.query_row("SELECT file FROM pragma_database_list WHERE name = 'main'", [], |r| r.get(0))?;
        Ok(Some(Arc::from(Path::new(&file))))
    })
    .ok()
    .flatten()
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

/// Insert or finish one span, then keep at most `max`. With tracing off no
/// row is added; one already there is still finished.
fn write_on(c: &Connection, s: &Span, max: i64) -> Result<()> {
    let on = read_switch(c);
    let a = &s.attrs;
    {
        let finished = c.execute(
            "UPDATE trace_spans SET status = ?2, duration_ns = ?3, model_served = ?4, input_tokens = ?5,
                output_tokens = ?6, cached_tokens = ?7, ttft_ms = ?8, ttft_source = ?9, error_class = ?10,
                left_computer = ?11, decline_category = ?12 WHERE span_id = ?1",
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
                a.decline_category,
            ],
        )?;
        if finished > 0 || !on {
            return Ok(());
        }
        c.execute(
            "INSERT INTO trace_spans (span_id, trace_id, parent_id, session_id, run_id, kind, status, start_ns,
                duration_ns, provider, model_asked, model_served, input_tokens, output_tokens, cached_tokens,
                ttft_ms, ttft_source, error_class, retry_count, harness_version, privacy_class, left_computer,
                decline_category, served_tracked, origin)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, 1, ?24)",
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
                a.decline_category,
                a.origin.map(|o| o.label()),
            ],
        )?;
        let over: i64 = c.query_row("SELECT COUNT(*) FROM trace_spans", [], |r| r.get::<_, i64>(0))? - max;
        if over > 0 {
            remove_oldest(c, over.min(REMOVE_BATCH), max)?;
        }
        Ok(())
    }
}

/// Remove up to `n` rows. While more than half of `max` are rows of other
/// requests than chats (an empty origin is a chat's), the oldest of those go,
/// so that many of them cannot push out the chats' records.
fn remove_oldest(c: &Connection, n: i64, max: i64) -> Result<()> {
    let other: i64 = c.query_row("SELECT COUNT(*) FROM trace_spans WHERE origin <> 'chat'", [], |r| r.get(0))?;
    let above = other - max / 2;
    let (which, n) = if above > 0 { ("WHERE origin <> 'chat'", n.min(above)) } else { ("", n) };
    c.execute(
        &format!(
            "DELETE FROM trace_spans WHERE rowid IN (SELECT rowid FROM trace_spans {which} ORDER BY rowid LIMIT ?1)"
        ),
        params![n],
    )?;
    Ok(())
}

#[cfg(test)]
pub fn write(db: &Database, s: &Span, max: i64) -> Result<()> {
    db.with_conn(|c| write_on(c, s, max))
}

enum Message {
    Write(Arc<Path>, Box<Span>),
    #[cfg(test)]
    Flush(SyncSender<()>),
}

/// Writes spans on its own thread and its own database connection. Queuing a
/// span never waits; SQLite still takes one writer at a time.
pub struct Recorder {
    tx: SyncSender<Message>,
    dropped: Arc<AtomicU64>,
    #[cfg(test)]
    started: Arc<AtomicU64>,
}

impl Recorder {
    pub fn new(queue: usize, max_spans: i64, busy: Duration) -> Self {
        let (tx, rx) = sync_channel(queue);
        let dropped = Arc::new(AtomicU64::new(0));
        let lost = dropped.clone();
        #[cfg(test)]
        let started = Arc::new(AtomicU64::new(0));
        #[cfg(test)]
        let count = started.clone();
        let writer = move || {
            let mut open = None;
            while let Ok(message) = rx.recv() {
                match message {
                    Message::Write(file, span) => {
                        #[cfg(test)]
                        count.fetch_add(1, Ordering::SeqCst);
                        if let Err(e) = write_to(&mut open, &file, &span, max_spans, busy) {
                            lost.fetch_add(1, Ordering::Relaxed);
                            tracing::warn!(error = %e, "tracing: a span was not written");
                        }
                        // One writer serves every test. A test's folder goes
                        // when the test ends, and Windows cannot delete a
                        // database that is still open.
                        #[cfg(test)]
                        {
                            open = None;
                        }
                    }
                    #[cfg(test)]
                    Message::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name("trace-log".into()).spawn(writer) {
            tracing::warn!(error = %e, "tracing: the writer could not start; spans are counted as dropped");
        }
        Self {
            tx,
            dropped,
            #[cfg(test)]
            started,
        }
    }

    pub fn global() -> &'static Recorder {
        static GLOBAL: OnceLock<Recorder> = OnceLock::new();
        GLOBAL.get_or_init(|| Recorder::new(QUEUE, MAX_SPANS, BUSY))
    }

    /// Queue one span. Never blocks.
    pub fn record(&self, file: &Arc<Path>, span: Span) {
        if self.tx.try_send(Message::Write(file.clone(), Box::new(span))).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Spans the writer has taken from the queue.
    #[cfg(test)]
    pub fn started(&self) -> u64 {
        self.started.load(Ordering::SeqCst)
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

/// The writer's connection, kept for as long as the file stays the same.
pub(super) type Writer = Option<(Arc<Path>, Connection)>;

/// One span in one short transaction.
pub(super) fn write_to(open: &mut Writer, file: &Arc<Path>, s: &Span, max: i64, busy: Duration) -> Result<()> {
    if open.as_ref().is_none_or(|(f, _)| f != file) {
        // Never creates a database: a file that is gone stays gone.
        let c = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        c.busy_timeout(busy)?;
        c.pragma_update(None, "synchronous", "NORMAL")?;
        *open = Some((file.clone(), c));
    }
    let (_, c) = open.as_ref().ok_or_else(|| anyhow!("no connection"))?;
    let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
    write_on(&tx, s, max)?;
    Ok(tx.commit()?)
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
    pub decline_category: Option<String>,
    /// False for rows from before the answering model was kept apart.
    pub served_tracked: bool,
    /// One of [`Origin`]'s words, or "other" for one this version does not
    /// know. Empty in rows from before it was kept.
    pub origin: Option<String>,
}

fn known_origin(stored: String) -> String {
    Origin::ALL.iter().map(|o| o.label()).find(|word| *word == stored).unwrap_or("other").to_string()
}

const COLUMNS: &str = "span_id, trace_id, parent_id, session_id, kind, status, start_ns, duration_ns, provider,
    model_asked, model_served, input_tokens, output_tokens, cached_tokens, ttft_ms, ttft_source, error_class,
    retry_count, harness_version, privacy_class, left_computer, decline_category, served_tracked, origin";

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
        decline_category: r.get(21)?,
        served_tracked: r.get(22)?,
        origin: r.get::<_, Option<String>>(23)?.map(known_origin),
    })
}

/// A span running for longer than a run may take lost its end.
fn settled(mut r: Row) -> Row {
    let now = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    if r.status == Status::Running.label() && now.saturating_sub(r.start_ns) > RUN_LIMIT_NS {
        r.status = "end_not_recorded".into();
    }
    r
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
        Ok(rows.into_iter().map(settled).collect())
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
            .map(|id| {
                let rows = stmt.query_map(params![session_id, id], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows.into_iter().map(settled).collect())
            })
            .collect()
    })
}

/// Model calls the provider declined, among the spans kept.
pub fn declined_count(db: &Database) -> Result<i64> {
    db.with_conn(|c| {
        Ok(c.query_row("SELECT COUNT(*) FROM trace_spans WHERE kind = 'model_call' AND status = 'declined'", [], |r| {
            r.get(0)
        })?)
    })
}

pub fn count(db: &Database) -> Result<i64> {
    db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM trace_spans", [], |r| r.get(0))?))
}
