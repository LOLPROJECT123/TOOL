use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub mod model_files;

/// How long opening waits for another program that is preparing the same file.
const OPEN_WAIT: Duration = Duration::from_secs(30);
/// How long a statement waits for the write lock once the database is open.
const RUNNING_WAIT: Duration = Duration::from_secs(5);
/// What is said when the database cannot be prepared.
const NOT_PREPARED: &str = "TOOL's database could not be prepared, and nothing in it was changed";

/// Statements that happen together or not at all. On its own this is a
/// transaction that holds the write lock from the start; inside a caller's
/// transaction it is a savepoint of it. Dropped without `commit`, what it did
/// is undone.
pub(crate) struct Step<'c> {
    conn: &'c Connection,
    nested: bool,
    open: bool,
}

pub(crate) fn begin_step(conn: &Connection) -> rusqlite::Result<Step<'_>> {
    let nested = !conn.is_autocommit();
    conn.execute_batch(if nested { "SAVEPOINT step" } else { "BEGIN IMMEDIATE" })?;
    Ok(Step { conn, nested, open: true })
}

impl Step<'_> {
    pub(crate) fn commit(mut self) -> rusqlite::Result<()> {
        self.conn.execute_batch(if self.nested { "RELEASE step" } else { "COMMIT" })?;
        self.open = false;
        Ok(())
    }
}

impl std::ops::Deref for Step<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn
    }
}

impl Drop for Step<'_> {
    fn drop(&mut self) {
        if self.open {
            // Fails only if SQLite has already undone everything itself.
            let _ = self.conn.execute_batch(if self.nested { "ROLLBACK TO step; RELEASE step" } else { "ROLLBACK" });
        }
    }
}

/// Write-ahead logging. SQLite does not use the busy time limit for every
/// part of this change, so a busy answer is asked again.
fn use_wal(conn: &Connection) -> rusqlite::Result<()> {
    let started = Instant::now();
    loop {
        match conn.pragma_update(None, "journal_mode", "WAL") {
            Err(e)
                if matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) && started.elapsed() < OPEN_WAIT =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            done => return done,
        }
    }
}

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub title: String,
    pub workspace_id: String,
    pub privacy_class: String, // local_only | fleet | self_hosted | api_ok
    pub model_id: String,
    pub provider: String,
    pub efficiency_mode: String, // Low | Medium | High | Max | Auto
    pub explanation_level: String, // Simple | Standard | Technical | Expert
    pub runtime_adapter: String, // native | langgraph | pi_hermes
    pub status: String, // idle | running | compacted | error
    pub created_at: String,
    pub updated_at: String,
}

/// A pending approval as the inbox and phone read it. Deliberately has no
/// code field: those readers must never be able to pass a code on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    pub id: String,
    pub session_id: String,
    pub action_summary: String,
    pub risk_level: String,
    pub expires_at: String,
    pub created_at: String,
    /// Workspace folder name for sandbox approvals (#100); `None` otherwise.
    pub workspace: Option<String>,
    /// Server-derived requester the approval is bound to (`owner` /
    /// `agent:<id>`); `None` for approvals that record none.
    pub requested_by: Option<String>,
    /// Workspace HEAD marker recorded with a sandbox approval (#27); `None`
    /// for approvals that record none.
    pub workspace_head: Option<String>,
}

impl PendingApproval {
    /// Past expiry or unparseable (fail closed).
    pub fn is_expired(&self, now: chrono::DateTime<Utc>) -> bool {
        match chrono::DateTime::parse_from_rfc3339(&self.expires_at) {
            Ok(e) => now > e.with_timezone(&Utc),
            Err(_) => true,
        }
    }
}

const PENDING_APPROVAL_COLS: &str = "id, session_id, action_summary, risk_level, expires_at, created_at, workspace, requested_by, workspace_head";

fn map_pending_approval(r: &rusqlite::Row<'_>) -> rusqlite::Result<PendingApproval> {
    Ok(PendingApproval {
        id: r.get(0)?,
        session_id: r.get(1)?,
        action_summary: r.get(2)?,
        risk_level: r.get(3)?,
        expires_at: r.get(4)?,
        created_at: r.get(5)?,
        workspace: r.get(6)?,
        requested_by: r.get(7)?,
        workspace_head: r.get(8)?,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRecord {
    pub id: String,
    pub session_id: String,
    pub seq: i64,
    pub ts: String,
    pub actor_kind: String, // user | assistant | agent | system | tool
    pub actor_id: String,
    pub event_type: String,
    pub payload: serde_json::Value,
    pub pinned: bool,
    pub compacted: bool,
    pub hash: String,
    pub prev_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageRecord {
    pub id: String,
    pub session_id: String,
    pub provider: String,
    pub model_id: String,
    pub residency: String, // Local | Fleet | Self-hosted | Third-party API
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
    pub ttft_ms: f64,
    pub cold_load_ms: f64,
    pub tok_per_sec: f64,
    pub cache_hit_rate: f64,
    pub context_used: i64,
    pub context_limit: i64,
    pub est_cost_usd: f64,
    pub cost_source: String, // estimated | reported
    pub created_at: String,
    /// Cache writes and prefix stability (#68). Flattened in the API JSON.
    #[serde(flatten, default)]
    pub cache: UsageCacheFields,
}

/// Prompt-cache fields of a usage row (#68). `cached_tokens` stays the
/// cache-read count; `input_tokens` includes reads and writes. Also carries
/// where the row's speed figure came from (#117).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UsageCacheFields {
    #[serde(default)]
    pub cache_write_tokens: i64,
    /// False when the provider said nothing about its cache ("not reported").
    #[serde(default)]
    pub cache_reported: bool,
    /// first_request | stable | diverged; None for one-shot calls.
    #[serde(default)]
    pub prefix_status: Option<String>,
    #[serde(default)]
    pub prefix_stable_messages: Option<i64>,
    #[serde(default)]
    pub prefix_divergence_index: Option<i64>,
    #[serde(default)]
    pub prefix_divergence_reason: Option<String>,
    /// What `tok_per_sec` rests on: whole_reply (a reported token count) |
    /// estimated. None: not saved, as in rows from older versions.
    #[serde(default)]
    pub tok_per_sec_source: Option<String>,
    /// How `ttft_ms` was timed: measured | upper_bound_full_response |
    /// estimated. None: not recorded, as in rows from older versions.
    #[serde(default)]
    pub ttft_source: Option<String>,
}

/// Length of a single-use approval code, in hex characters (32 bits).
pub const APPROVAL_CODE_LEN: usize = 8;
/// Wrong/expired/used codes allowed inside one lockout window before all
/// redemption is refused.
pub const APPROVAL_MAX_FAILED_ATTEMPTS: i64 = 5;
/// Length of the sliding window that failed attempts are counted over, and
/// therefore the longest a lockout lasts after the last failure.
pub const APPROVAL_LOCKOUT_WINDOW_SECS: i64 = 15 * 60;

/// Result of trying to redeem an approval code.
///
/// The value inside `Decided` / `BoundElsewhere` is the approval record
/// WITHOUT its secret code, safe to hand back to whoever submitted it.
#[derive(Debug, Clone, PartialEq)]
pub enum ApprovalOutcome {
    /// The code matched a pending approval, which is now decided (consumed).
    Decided(serde_json::Value),
    /// No pending, unexpired approval has this code. Counted as a failed
    /// attempt toward the lockout.
    NotFound,
    /// The code is valid but was issued for a different session/action. It
    /// is NOT consumed, so the owner can still use it for the real action.
    BoundElsewhere(serde_json::Value),
    /// Too many failed attempts recently; nothing is redeemed, not even a
    /// correct code, until the window passes.
    LockedOut { retry_after_secs: i64 },
}

/// Result of an agent trying to use an owner-approved approval by id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantOutcome {
    /// Used up now; `decided_by` is the owner who approved it.
    Consumed { decided_by: String },
    NotFound,
    /// The owner has not decided yet.
    Pending,
    Denied,
    Expired,
    /// Already used once (approvals are single-use).
    AlreadyUsed,
    /// Issued for a different session or action.
    Mismatch,
}

/// What an approval must have been issued for, for a redemption to count.
#[derive(Debug, Clone, Copy)]
pub struct ApprovalBinding<'a> {
    pub session_id: &'a str,
    pub action_summary: &'a str,
}

/// One row of the GateLog effect journal.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct JournalEntry {
    pub tool: String,
    pub command_hash: String,
    pub approval_id: Option<String>,
    pub state: String,
    pub result_json: Option<String>,
}

/// Fresh random approval code: `APPROVAL_CODE_LEN` uppercase hex chars.
///
/// Taken from the leading characters of a v4 UUID (OS CSPRNG via getrandom);
/// the first 12 hex characters of a v4 UUID are fully random.
pub fn new_approval_code() -> String {
    Uuid::new_v4()
        .simple()
        .to_string()
        .to_uppercase()
        .chars()
        .take(APPROVAL_CODE_LEN)
        .collect()
}

fn normalize_approval_code(code: &str) -> String {
    code.trim().to_uppercase()
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create db directory {:?}", parent))?;
        }
        Self::prepare(path).with_context(|| format!("{NOT_PREPARED} ({})", path.display()))
    }

    /// A connection that waits for others from its first statement: they may
    /// be opening the file too.
    fn connect(path: &Path) -> Result<Connection> {
        let conn = Connection::open(path)
            .with_context(|| format!("Failed to open SQLite DB at {:?}", path))?;
        conn.busy_timeout(OPEN_WAIT)?;
        Ok(conn)
    }

    fn prepare(path: &Path) -> Result<Self> {
        let conn = Self::connect(path)?;

        // WAL mode for durability, concurrent reads, and crash resilience.
        // These three cannot be changed inside a transaction.
        use_wal(&conn)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        db.conn.lock().unwrap().busy_timeout(RUNNING_WAIT)?;
        Ok(db)
    }

    /// Every table and upgrade step, in one write transaction: what is needed
    /// is looked for after the lock is held, and a failure leaves the file as
    /// it was.
    pub fn migrate(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let step = begin_step(&conn)?;
        Self::upgrade(&step)?;
        step.commit()?;
        Ok(())
    }

    fn upgrade(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                workspace_id TEXT NOT NULL DEFAULT 'default',
                privacy_class TEXT NOT NULL DEFAULT 'local_only',
                model_id TEXT NOT NULL,
                provider TEXT NOT NULL,
                efficiency_mode TEXT NOT NULL DEFAULT 'Auto',
                explanation_level TEXT NOT NULL DEFAULT 'Simple',
                runtime_adapter TEXT NOT NULL DEFAULT 'native',
                status TEXT NOT NULL DEFAULT 'idle',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS events (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                seq INTEGER NOT NULL,
                ts TEXT NOT NULL,
                actor_kind TEXT NOT NULL,
                actor_id TEXT NOT NULL,
                event_type TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                pinned INTEGER NOT NULL DEFAULT 0,
                compacted INTEGER NOT NULL DEFAULT 0,
                hash TEXT NOT NULL,
                prev_hash TEXT NOT NULL,
                UNIQUE(session_id, seq)
            );
            CREATE INDEX IF NOT EXISTS idx_events_session_seq ON events(session_id, seq);

            CREATE TABLE IF NOT EXISTS devices (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                os TEXT NOT NULL,
                arch TEXT NOT NULL,
                role TEXT NOT NULL DEFAULT 'host',
                scopes_json TEXT NOT NULL DEFAULT '["chat","approve"]',
                public_key TEXT,
                last_seen TEXT NOT NULL,
                revoked INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS approvals (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                action_summary TEXT NOT NULL,
                risk_level TEXT NOT NULL,
                code TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                decided_by TEXT,
                expires_at TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            -- Failed approval-code redemptions (wrong, expired, or used
            -- codes). Persisted so a daemon restart does not reset the
            -- brute-force lockout.
            CREATE TABLE IF NOT EXISTS approval_failures (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                at_unix INTEGER NOT NULL,
                attempted_by TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_approval_failures_at ON approval_failures(at_unix);

            CREATE TABLE IF NOT EXISTS routines (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                schedule_cron TEXT NOT NULL,
                playbook_id TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                notify_mode TEXT NOT NULL DEFAULT 'on_finish',
                last_run_at TEXT,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS services (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                kind TEXT NOT NULL,
                url_lan TEXT,
                url_tailnet TEXT,
                status TEXT NOT NULL DEFAULT 'unknown',
                latency_ms REAL,
                last_checked TEXT
            );

            CREATE TABLE IF NOT EXISTS notifications (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                channel TEXT NOT NULL,
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                state TEXT NOT NULL DEFAULT 'queued',
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS outbox (
                id TEXT PRIMARY KEY,
                idempotency_key TEXT NOT NULL UNIQUE,
                operation TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                state TEXT NOT NULL DEFAULT 'queued',
                attempts INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS usage_ledger (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                provider TEXT NOT NULL,
                model_id TEXT NOT NULL,
                residency TEXT NOT NULL,
                input_tokens INTEGER NOT NULL,
                output_tokens INTEGER NOT NULL,
                cached_tokens INTEGER NOT NULL DEFAULT 0,
                ttft_ms REAL NOT NULL DEFAULT 0,
                cold_load_ms REAL NOT NULL DEFAULT 0,
                tok_per_sec REAL NOT NULL DEFAULT 0,
                cache_hit_rate REAL NOT NULL DEFAULT 0,
                context_used INTEGER NOT NULL DEFAULT 0,
                context_limit INTEGER NOT NULL DEFAULT 16384,
                est_cost_usd REAL NOT NULL DEFAULT 0,
                cost_source TEXT NOT NULL DEFAULT 'estimated',
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_usage_session ON usage_ledger(session_id, created_at);

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value_json TEXT NOT NULL,
                pinned INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );

            -- Provider reasoning for an assistant event (#64). Kept out of the
            -- event payload so no transcript read path (events GET, SSE, /v1,
            -- bots) can return it, and out of the hash chain.
            CREATE TABLE IF NOT EXISTS event_reasoning (
                event_id TEXT PRIMARY KEY REFERENCES events(id) ON DELETE CASCADE,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                record_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_event_reasoning_session ON event_reasoning(session_id);

            CREATE TABLE IF NOT EXISTS compaction_snapshots (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                through_seq INTEGER NOT NULL,
                summary_json TEXT NOT NULL,
                undone INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS hardware_cache (
                fingerprint TEXT PRIMARY KEY,
                report_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            -- No longer written; kept so earlier rows stay.
            CREATE TABLE IF NOT EXISTS route_decisions (
                id TEXT PRIMARY KEY,
                task_type TEXT NOT NULL,
                mode TEXT NOT NULL,
                privacy_class TEXT NOT NULL,
                chosen_provider TEXT NOT NULL,
                chosen_model TEXT NOT NULL,
                tier TEXT NOT NULL,
                strategy TEXT NOT NULL,
                est_cost_usd REAL NOT NULL DEFAULT 0,
                reason TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS team_runs (
                id TEXT PRIMARY KEY,
                task TEXT NOT NULL,
                privacy_class TEXT NOT NULL,
                status TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS benchmark_runs (
                id TEXT PRIMARY KEY,
                suite TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS audit_log (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                actor TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                command_or_args TEXT NOT NULL,
                sandbox_mode TEXT NOT NULL,
                approval_id TEXT,
                approver TEXT,
                outcome TEXT NOT NULL,
                reason TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_audit_created ON audit_log(created_at DESC);

            CREATE TABLE IF NOT EXISTS egress_log (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                agent_or_model TEXT NOT NULL,
                destination TEXT NOT NULL,
                bytes_sent INTEGER NOT NULL DEFAULT 0,
                allowed INTEGER NOT NULL DEFAULT 0,
                first_seen_alert INTEGER NOT NULL DEFAULT 0,
                canary_hit INTEGER NOT NULL DEFAULT 0,
                reason TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_egress_created ON egress_log(created_at DESC);

            -- GateLog effect journal (#50): an `intent` row is committed
            -- BEFORE every tool effect and moved to `done`/`failed` after.
            -- A replayed step whose row is still `intent` is indeterminate
            -- (the effect may or may not have happened) and is never re-run.
            CREATE TABLE IF NOT EXISTS effect_journal (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id TEXT NOT NULL,
                step_index INTEGER NOT NULL,
                tool TEXT NOT NULL,
                command_hash TEXT NOT NULL,
                approval_id TEXT,
                state TEXT NOT NULL CHECK (state IN ('intent', 'done', 'failed')),
                result_json TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(run_id, step_index),
                UNIQUE(approval_id)
            );
            "#,
        )?;
        // Approvals created by the sandbox are bound by a SHA-256 action hash
        // (session, tool, mode, canonical workspace, command). Older rows
        // have NULL here and can never redeem a sandboxed effect.
        let has_hash: bool = conn
            .prepare("SELECT 1 FROM pragma_table_info('approvals') WHERE name = 'action_hash'")?
            .exists([])?;
        if !has_hash {
            conn.execute_batch("ALTER TABLE approvals ADD COLUMN action_hash TEXT;")?;
        }
        // Server-identity: an owner-approved approval is consumed exactly
        // once by the agent that requested it (see `consume_granted_approval`).
        let has_consumed: bool = conn
            .prepare("SELECT 1 FROM pragma_table_info('approvals') WHERE name = 'consumed_at'")?
            .exists([])?;
        if !has_consumed {
            conn.execute_batch("ALTER TABLE approvals ADD COLUMN consumed_at TEXT;")?;
        }
        // #100: the folder name of the workspace a sandbox approval would run
        // in (server-derived at creation; NULL for other approvals).
        let has_workspace: bool = conn
            .prepare("SELECT 1 FROM pragma_table_info('approvals') WHERE name = 'workspace'")?
            .exists([])?;
        if !has_workspace {
            conn.execute_batch("ALTER TABLE approvals ADD COLUMN workspace TEXT;")?;
        }
        bind_approvals_to_requester(conn)?;
        // #27: sandbox approval hashes include the workspace HEAD
        // ("approval-v3"). A sandbox approval still pending from before can
        // never match a v3 hash, so on upgrade it is expired (ask again)
        // instead of lingering as an approvable card. Other approvals
        // (egress, OpenSpec, playbooks) keep their own hashes and stay.
        let step = begin_step(conn)?;
        let has_head: bool = step
            .prepare("SELECT 1 FROM pragma_table_info('approvals') WHERE name = 'workspace_head'")?
            .exists([])?;
        if !has_head {
            step.execute_batch(
                "ALTER TABLE approvals ADD COLUMN workspace_head TEXT;
                 UPDATE approvals SET status = 'expired'
                  WHERE status = 'pending' AND action_hash IS NOT NULL AND (
                        workspace IS NOT NULL
                     OR action_summary LIKE 'shell\\_exec (%' ESCAPE '\\'
                     OR action_summary LIKE 'file\\_read (%' ESCAPE '\\'
                     OR action_summary LIKE 'file\\_write (%' ESCAPE '\\'
                     OR action_summary LIKE 'network\\_fetch (%' ESCAPE '\\'
                     OR action_summary LIKE 'file\\_edit (%' ESCAPE '\\'
                     OR action_summary LIKE 'file\\_search (%' ESCAPE '\\');",
            )?;
        }
        step.execute(
            "INSERT OR IGNORE INTO schema_steps (name, done_at) VALUES ('approvals_workspace_head', ?1)",
            params![Utc::now().to_rfc3339()],
        )?;
        step.commit()?;
        crate::principal::migrate(&conn)?;
        crate::worktrees::agent_lifecycle::migrate(&conn)?;
        crate::workspace_collab::openspec::migrate(&conn)?;
        crate::ensemble::council_gate::migrate(&conn)?;
        model_files::migrate(&conn)?;
        // Spend gate, price rows, utility slots, verified runs (#71).
        crate::spend::migrate(&conn)?;
        // Decision lane answers: input hash, never the text (#28).
        crate::decide::migrate(&conn)?;
        // Context blobs and verified compaction snapshots (#34).
        crate::runtime::offload::migrate(&conn)?;
        // PR feedback items and PR bindings: hashes and cleaned text only (#38).
        crate::pr_feedback::store::migrate(&conn)?;
        // Imported skills, their approvals and per-chat switches (#41).
        crate::skill_packs::store::migrate(&conn)?;
        // Registered LoRA adapters (#41).
        crate::lora_adapters::store::migrate(&conn)?;
        // Measured eval runs and trials (#42).
        crate::benchmark::store::migrate(&conn)?;
        // Side questions (#110).
        crate::btw::store::migrate(&conn)?;
        // What each request was made of: sizes and counts only (#48).
        crate::context_view::store::migrate(&conn)?;
        // Messages waiting to be sent (#110).
        crate::chat_queue::store::migrate(&conn)?;
        // Local timing spans, metadata only (#48).
        crate::trace_log::store::migrate(&conn)?;
        // The owner's own slash commands (#110).
        crate::commands::own::migrate(&conn)?;
        // Saved regression cases (#67).
        crate::failure_mining::migrate(&conn)?;
        // Strategist step sessions and step rows (#44).
        crate::router::strategist::migrate(&conn)?;
        // Usage meter (#145): owner-entered balances and a date index.
        crate::usage_meter::store::migrate(&conn)?;
        crate::model_downloads::migrate(&conn)?;
        crate::notices::migrate(&conn)?;
        crate::artifacts::migrate(&conn)?;
        crate::projects::migrate(&conn)?;
        crate::engine_host::settings::migrate(&conn)?;
        crate::engine_conformance::migrate(&conn)?;
        crate::engine_measure::migrate(&conn)?;
        // Runs of outside agents: states and counts, never text (#31).
        crate::agents::runs::migrate(&conn)?;
        // Messages between the agents of a chat (#33).
        crate::agents::team::migrate(&conn)?;
        // #68: cache writes, "reported" flag and prefix stability. Old rows
        // read as not reported (the old built-in echo engine invented hits).
        // #117: the speed's source; NULL in old rows means it is not known.
        for (col, ddl) in [
            ("cache_write_tokens", "INTEGER NOT NULL DEFAULT 0"),
            ("cache_reported", "INTEGER NOT NULL DEFAULT 0"),
            ("prefix_status", "TEXT"),
            ("prefix_stable_messages", "INTEGER"),
            ("prefix_divergence_index", "INTEGER"),
            ("prefix_divergence_reason", "TEXT"),
            ("tok_per_sec_source", "TEXT"),
            // NULL in old rows means not recorded.
            ("ttft_source", "TEXT"),
        ] {
            let exists: bool = conn
                .prepare("SELECT 1 FROM pragma_table_info('usage_ledger') WHERE name = ?1")?
                .exists(params![col])?;
            if !exists {
                conn.execute_batch(&format!("ALTER TABLE usage_ledger ADD COLUMN {} {};", col, ddl))?;
            }
        }
        Ok(())
    }

    /// Commit a journal `intent` row before an effect. With `step_index`
    /// `None` the next index for `run_id` is allocated. Fails (and the caller
    /// must not run the effect) on any insert error, including a reused
    /// `(run_id, step_index)` or a reused `approval_id`.
    pub fn journal_intent(
        &self,
        run_id: &str,
        step_index: Option<i64>,
        tool: &str,
        command_hash: &str,
        approval_id: Option<&str>,
    ) -> Result<i64> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let step = match step_index {
            Some(s) => s,
            None => conn.query_row(
                "SELECT COALESCE(MAX(step_index), -1) + 1 FROM effect_journal WHERE run_id = ?1",
                params![run_id],
                |r| r.get(0),
            )?,
        };
        conn.execute(
            "INSERT INTO effect_journal (run_id, step_index, tool, command_hash, approval_id, state, result_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'intent', NULL, ?6, ?6)",
            params![run_id, step, tool, command_hash, approval_id, now],
        )?;
        Ok(step)
    }

    /// Move an `intent` row to `done` or `failed` with its (already
    /// redacted) result. Only an `intent` row can be finished.
    pub fn journal_finish(&self, run_id: &str, step_index: i64, state: &str, result_json: &str) -> Result<()> {
        anyhow::ensure!(matches!(state, "done" | "failed"), "invalid journal state {}", state);
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE effect_journal SET state = ?1, result_json = ?2, updated_at = ?3
             WHERE run_id = ?4 AND step_index = ?5 AND state = 'intent'",
            params![state, result_json, now, run_id, step_index],
        )?;
        anyhow::ensure!(n == 1, "no open journal intent for {}#{}", run_id, step_index);
        Ok(())
    }

    /// Journal row for a step: (tool, command_hash, approval_id, state, result_json).
    pub fn journal_get(&self, run_id: &str, step_index: i64) -> Result<Option<JournalEntry>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT tool, command_hash, approval_id, state, result_json FROM effect_journal WHERE run_id = ?1 AND step_index = ?2",
        )?;
        let mut rows = stmt.query(params![run_id, step_index])?;
        Ok(match rows.next()? {
            Some(r) => Some(JournalEntry {
                tool: r.get(0)?,
                command_hash: r.get(1)?,
                approval_id: r.get(2)?,
                state: r.get(3)?,
                result_json: r.get(4)?,
            }),
            None => None,
        })
    }

    /// Every journal row as JSON (tests / diagnostics).
    pub fn list_journal(&self) -> Result<Vec<serde_json::Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT run_id, step_index, tool, command_hash, approval_id, state, result_json FROM effect_journal ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(serde_json::json!({
                    "run_id": r.get::<_, String>(0)?,
                    "step_index": r.get::<_, i64>(1)?,
                    "tool": r.get::<_, String>(2)?,
                    "command_hash": r.get::<_, String>(3)?,
                    "approval_id": r.get::<_, Option<String>>(4)?,
                    "state": r.get::<_, String>(5)?,
                    "result_json": r.get::<_, Option<String>>(6)?,
                }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn create_session(
        &self,
        title: &str,
        privacy_class: &str,
        model_id: &str,
        provider: &str,
        efficiency_mode: &str,
        explanation_level: &str,
        runtime_adapter: &str,
    ) -> Result<SessionRecord> {
        let now = Utc::now().to_rfc3339();
        let rec = SessionRecord {
            id: Uuid::new_v4().to_string(),
            title: title.to_string(),
            workspace_id: "default".to_string(),
            privacy_class: privacy_class.to_string(),
            model_id: model_id.to_string(),
            provider: provider.to_string(),
            efficiency_mode: efficiency_mode.to_string(),
            explanation_level: explanation_level.to_string(),
            runtime_adapter: runtime_adapter.to_string(),
            status: "idle".to_string(),
            created_at: now.clone(),
            updated_at: now,
        };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO sessions (id, title, workspace_id, privacy_class, model_id, provider, efficiency_mode, explanation_level, runtime_adapter, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                rec.id,
                rec.title,
                rec.workspace_id,
                rec.privacy_class,
                rec.model_id,
                rec.provider,
                rec.efficiency_mode,
                rec.explanation_level,
                rec.runtime_adapter,
                rec.status,
                rec.created_at,
                rec.updated_at
            ],
        )?;
        Ok(rec)
    }

    pub fn list_sessions(&self) -> Result<Vec<SessionRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, title, workspace_id, privacy_class, model_id, provider, efficiency_mode, explanation_level, runtime_adapter, status, created_at, updated_at
             FROM sessions ORDER BY updated_at DESC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(SessionRecord {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    workspace_id: row.get(2)?,
                    privacy_class: row.get(3)?,
                    model_id: row.get(4)?,
                    provider: row.get(5)?,
                    efficiency_mode: row.get(6)?,
                    explanation_level: row.get(7)?,
                    runtime_adapter: row.get(8)?,
                    status: row.get(9)?,
                    created_at: row.get(10)?,
                    updated_at: row.get(11)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_session(&self, session_id: &str) -> Result<Option<SessionRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, title, workspace_id, privacy_class, model_id, provider, efficiency_mode, explanation_level, runtime_adapter, status, created_at, updated_at
             FROM sessions WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![session_id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(SessionRecord {
                id: row.get(0)?,
                title: row.get(1)?,
                workspace_id: row.get(2)?,
                privacy_class: row.get(3)?,
                model_id: row.get(4)?,
                provider: row.get(5)?,
                efficiency_mode: row.get(6)?,
                explanation_level: row.get(7)?,
                runtime_adapter: row.get(8)?,
                status: row.get(9)?,
                created_at: row.get(10)?,
                updated_at: row.get(11)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn update_session_status(&self, session_id: &str, status: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE sessions SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![status, now, session_id],
        )?;
        Ok(())
    }

    /// At startup no run can still be live (runs live in memory), so any
    /// session row still marked `running` belongs to a gateway that stopped
    /// mid-reply. Mark it `failed` so it is not shown as working forever.
    /// Returns the number of rows changed.
    pub fn fail_stale_running_sessions(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        Ok(conn.execute(
            "UPDATE sessions SET status = 'failed', updated_at = ?1 WHERE status = 'running'",
            params![now],
        )?)
    }

    pub fn append_event(
        &self,
        session_id: &str,
        actor_kind: &str,
        actor_id: &str,
        event_type: &str,
        payload: serde_json::Value,
        pinned: bool,
    ) -> Result<EventRecord> {
        let conn = self.conn.lock().unwrap();
        // The event and the chat's time are written together or not at all, so
        // that an error always means nothing was stored.
        let step = begin_step(&conn)?;
        let event = append_event_on(&step, session_id, actor_kind, actor_id, event_type, payload, pinned)?;
        step.commit()?;
        Ok(event)
    }
}

/// Hash of one event in the session chain. `payload_json` is the exact text
/// stored in `events.payload_json` (the bytes that were hashed).
pub fn event_chain_hash(prev_hash: &str, session_id: &str, seq: i64, event_type: &str, payload_json: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prev_hash.as_bytes());
    hasher.update(session_id.as_bytes());
    hasher.update(seq.to_le_bytes());
    hasher.update(event_type.as_bytes());
    hasher.update(payload_json.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// `Database::append_event` on a connection the caller already holds, so it
/// can run inside a caller's transaction (context compaction, #34).
pub(crate) fn append_event_on(
    conn: &Connection,
    session_id: &str,
    actor_kind: &str,
    actor_id: &str,
    event_type: &str,
    payload: serde_json::Value,
    pinned: bool,
) -> Result<EventRecord> {
    {
        let (last_seq, prev_hash): (i64, String) = conn
            .query_row(
                "SELECT seq, hash FROM events WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
                params![session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap_or((0, "GENESIS".to_string()));

        let seq = last_seq + 1;
        let id = Uuid::new_v4().to_string();
        let ts = Utc::now().to_rfc3339();
        let payload_json = serde_json::to_string(&payload)?;
        let hash = event_chain_hash(&prev_hash, session_id, seq, event_type, &payload_json);

        conn.execute(
            "INSERT INTO events (id, session_id, seq, ts, actor_kind, actor_id, event_type, payload_json, pinned, compacted, hash, prev_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?11)",
            params![
                id,
                session_id,
                seq,
                ts,
                actor_kind,
                actor_id,
                event_type,
                payload_json,
                if pinned { 1 } else { 0 },
                hash,
                prev_hash
            ],
        )?;

        conn.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![ts, session_id],
        )?;

        Ok(EventRecord {
            id,
            session_id: session_id.to_string(),
            seq,
            ts,
            actor_kind: actor_kind.to_string(),
            actor_id: actor_id.to_string(),
            event_type: event_type.to_string(),
            payload,
            pinned,
            compacted: false,
            hash,
            prev_hash,
        })
    }
}

impl Database {
    pub fn list_events_since(&self, session_id: &str, after_seq: i64) -> Result<Vec<EventRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, seq, ts, actor_kind, actor_id, event_type, payload_json, pinned, compacted, hash, prev_hash
             FROM events WHERE session_id = ?1 AND seq > ?2 ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map(params![session_id, after_seq], |row| {
                let payload_str: String = row.get(7)?;
                let payload = serde_json::from_str(&payload_str).unwrap_or(serde_json::Value::Null);
                Ok(EventRecord {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    seq: row.get(2)?,
                    ts: row.get(3)?,
                    actor_kind: row.get(4)?,
                    actor_id: row.get(5)?,
                    event_type: row.get(6)?,
                    payload,
                    pinned: row.get::<_, i64>(8)? != 0,
                    compacted: row.get::<_, i64>(9)? != 0,
                    hash: row.get(10)?,
                    prev_hash: row.get(11)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn set_event_pinned(&self, event_id: &str, pinned: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE events SET pinned = ?1 WHERE id = ?2",
            params![if pinned { 1 } else { 0 }, event_id],
        )?;
        Ok(())
    }

    /// Copy one event's compacted flag (used when branching, #64).
    pub fn set_event_compacted(&self, event_id: &str, compacted: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE events SET compacted = ?1 WHERE id = ?2",
            params![if compacted { 1 } else { 0 }, event_id],
        )?;
        Ok(())
    }

    /// Store provider reasoning for one assistant event (#64). Internal only.
    pub fn save_event_reasoning(&self, session_id: &str, event_id: &str, record: &serde_json::Value) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO event_reasoning (event_id, session_id, record_json, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![event_id, session_id, serde_json::to_string(record)?, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// All stored reasoning records for a session, keyed by event id.
    pub fn list_event_reasoning(&self, session_id: &str) -> Result<std::collections::HashMap<String, serde_json::Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT event_id, record_json FROM event_reasoning WHERE session_id = ?1")?;
        let rows = stmt
            .query_map(params![session_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, j)| serde_json::from_str(&j).ok().map(|v| (id, v)))
            .collect())
    }

    // Compaction snapshots, their blobs and the verified restore live in
    // `crate::runtime::offload` (#34).

    pub fn record_usage(&self, rec: &UsageRecord) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO usage_ledger (id, session_id, provider, model_id, residency, input_tokens, output_tokens, cached_tokens, ttft_ms, cold_load_ms, tok_per_sec, cache_hit_rate, context_used, context_limit, est_cost_usd, cost_source, created_at,
                cache_write_tokens, cache_reported, prefix_status, prefix_stable_messages, prefix_divergence_index, prefix_divergence_reason, tok_per_sec_source, ttft_source)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)",
            params![
                rec.id,
                rec.session_id,
                rec.provider,
                rec.model_id,
                rec.residency,
                rec.input_tokens,
                rec.output_tokens,
                rec.cached_tokens,
                rec.ttft_ms,
                rec.cold_load_ms,
                rec.tok_per_sec,
                rec.cache_hit_rate,
                rec.context_used,
                rec.context_limit,
                rec.est_cost_usd,
                rec.cost_source,
                rec.created_at,
                rec.cache.cache_write_tokens,
                rec.cache.cache_reported,
                rec.cache.prefix_status,
                rec.cache.prefix_stable_messages,
                rec.cache.prefix_divergence_index,
                rec.cache.prefix_divergence_reason,
                rec.cache.tok_per_sec_source,
                rec.cache.ttft_source
            ],
        )?;
        Ok(())
    }

    pub fn list_usage(&self, session_id: Option<&str>) -> Result<Vec<UsageRecord>> {
        self.usage_rows(session_id, false)
    }

    /// The newest 200 rows that have a speed. Rows without one, such as those
    /// of embeddings, do not push replies out of the 200.
    pub fn list_usage_with_speed(&self) -> Result<Vec<UsageRecord>> {
        self.usage_rows(None, true)
    }

    fn usage_rows(&self, session_id: Option<&str>, with_speed: bool) -> Result<Vec<UsageRecord>> {
        let conn = self.conn.lock().unwrap();
        let (sql, param_val): (&str, Option<&str>) = match session_id {
            Some(sid) => (
                "SELECT id, session_id, provider, model_id, residency, input_tokens, output_tokens, cached_tokens, ttft_ms, cold_load_ms, tok_per_sec, cache_hit_rate, context_used, context_limit, est_cost_usd, cost_source, created_at,
                        cache_write_tokens, cache_reported, prefix_status, prefix_stable_messages, prefix_divergence_index, prefix_divergence_reason, tok_per_sec_source, ttft_source
                 FROM usage_ledger WHERE session_id = ?1 ORDER BY created_at DESC LIMIT 200",
                Some(sid),
            ),
            None if with_speed => (
                "SELECT id, session_id, provider, model_id, residency, input_tokens, output_tokens, cached_tokens, ttft_ms, cold_load_ms, tok_per_sec, cache_hit_rate, context_used, context_limit, est_cost_usd, cost_source, created_at,
                        cache_write_tokens, cache_reported, prefix_status, prefix_stable_messages, prefix_divergence_index, prefix_divergence_reason, tok_per_sec_source, ttft_source
                 FROM usage_ledger WHERE tok_per_sec > 0 ORDER BY created_at DESC LIMIT 200",
                None,
            ),
            None => (
                "SELECT id, session_id, provider, model_id, residency, input_tokens, output_tokens, cached_tokens, ttft_ms, cold_load_ms, tok_per_sec, cache_hit_rate, context_used, context_limit, est_cost_usd, cost_source, created_at,
                        cache_write_tokens, cache_reported, prefix_status, prefix_stable_messages, prefix_divergence_index, prefix_divergence_reason, tok_per_sec_source, ttft_source
                 FROM usage_ledger ORDER BY created_at DESC LIMIT 200",
                None,
            ),
        };
        let mut stmt = conn.prepare(sql)?;
        let map_row = |row: &rusqlite::Row| {
            Ok(UsageRecord {
                id: row.get(0)?,
                session_id: row.get(1)?,
                provider: row.get(2)?,
                model_id: row.get(3)?,
                residency: row.get(4)?,
                input_tokens: row.get(5)?,
                output_tokens: row.get(6)?,
                cached_tokens: row.get(7)?,
                ttft_ms: row.get(8)?,
                cold_load_ms: row.get(9)?,
                tok_per_sec: row.get(10)?,
                cache_hit_rate: row.get(11)?,
                context_used: row.get(12)?,
                context_limit: row.get(13)?,
                est_cost_usd: row.get(14)?,
                cost_source: row.get(15)?,
                created_at: row.get(16)?,
                cache: UsageCacheFields {
                    cache_write_tokens: row.get(17)?,
                    cache_reported: row.get(18)?,
                    prefix_status: row.get(19)?,
                    prefix_stable_messages: row.get(20)?,
                    prefix_divergence_index: row.get(21)?,
                    prefix_divergence_reason: row.get(22)?,
                    tok_per_sec_source: row.get(23)?,
                    ttft_source: row.get(24)?,
                },
            })
        };
        let rows = if let Some(sid) = param_val {
            stmt.query_map(params![sid], map_row)?
                .collect::<std::result::Result<Vec<_>, _>>()?
        } else {
            stmt.query_map([], map_row)?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        Ok(rows)
    }

    pub fn set_setting(&self, key: &str, value: &serde_json::Value, pinned: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO settings (key, value_json, pinned, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, pinned = excluded.pinned, updated_at = excluded.updated_at",
            params![key, serde_json::to_string(value)?, if pinned { 1 } else { 0 }, now],
        )?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<(serde_json::Value, bool)>> {
        let conn = self.conn.lock().unwrap();
        let res = conn
            .query_row(
                "SELECT value_json, pinned FROM settings WHERE key = ?1",
                params![key],
                |row| {
                    let s: String = row.get(0)?;
                    let p: i64 = row.get(1)?;
                    Ok((
                        serde_json::from_str(&s).unwrap_or(serde_json::Value::Null),
                        p != 0,
                    ))
                },
            )
            .ok();
        Ok(res)
    }

    pub fn save_team_run(
        &self,
        id: &str,
        task: &str,
        privacy_class: &str,
        status: &str,
        payload: &serde_json::Value,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO team_runs (id, task, privacy_class, status, payload_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET status = excluded.status, payload_json = excluded.payload_json",
            params![
                id,
                task,
                privacy_class,
                status,
                serde_json::to_string(payload)?,
                now
            ],
        )?;
        Ok(())
    }

    pub fn list_team_runs(&self) -> Result<Vec<serde_json::Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT payload_json FROM team_runs ORDER BY created_at DESC LIMIT 30")?;
        let rows = stmt
            .query_map([], |row| {
                let s: String = row.get(0)?;
                Ok(serde_json::from_str(&s).unwrap_or(serde_json::Value::Null))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn create_approval(
        &self,
        session_id: &str,
        action_summary: &str,
        risk_level: &str,
        code: &str,
        expires_at: &str,
    ) -> Result<serde_json::Value> {
        self.create_bound_approval(session_id, action_summary, None, risk_level, code, expires_at)
    }

    /// Create an approval bound to `action_hash` (see
    /// `sandbox::approval_action_hash`). The stored and returned summary is
    /// redacted; the hash, not the summary, is what a redemption must match.
    pub fn create_bound_approval(
        &self,
        session_id: &str,
        action_summary: &str,
        action_hash: Option<&str>,
        risk_level: &str,
        code: &str,
        expires_at: &str,
    ) -> Result<serde_json::Value> {
        self.create_approval_row(session_id, action_summary, action_hash, risk_level, code, expires_at, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn create_approval_row(
        &self,
        session_id: &str,
        action_summary: &str,
        action_hash: Option<&str>,
        risk_level: &str,
        code: &str,
        expires_at: &str,
        requested_by: Option<&str>,
    ) -> Result<serde_json::Value> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let action_summary = crate::sandbox::redact_persisted(action_summary);
        let action_summary = action_summary.as_str();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO approvals (id, session_id, action_summary, risk_level, code, status, decided_by, expires_at, created_at, action_hash, requested_by)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', NULL, ?6, ?7, ?8, ?9)",
            params![id, session_id, action_summary, risk_level, code, expires_at, now, action_hash, requested_by],
        )?;
        // The secret code is deliberately NOT in the returned value: callers
        // hand this record back to requesters. The owner reads codes only
        // from the approvals inbox (`list_approvals`).
        Ok(serde_json::json!({
            "id": id,
            "session_id": session_id,
            "action_summary": action_summary,
            "risk_level": risk_level,
            "status": "pending",
            "decided_by": null,
            "requested_by": requested_by,
            "expires_at": expires_at,
            "created_at": now
        }))
    }

    /// Create a pending approval with a freshly generated secret code.
    ///
    /// Returns the public record (no code) and the code separately, so the
    /// caller must make a deliberate choice to route the code to the owner
    /// channel.
    #[cfg(test)]
    pub fn create_pending_approval(
        &self,
        session_id: &str,
        action_summary: &str,
        risk_level: &str,
        expires_at: &str,
    ) -> Result<(serde_json::Value, String)> {
        self.create_pending_bound_approval(session_id, action_summary, None, risk_level, expires_at)
    }

    /// `create_pending_approval` with a SHA-256 action binding.
    #[cfg(test)]
    pub fn create_pending_bound_approval(
        &self,
        session_id: &str,
        action_summary: &str,
        action_hash: Option<&str>,
        risk_level: &str,
        expires_at: &str,
    ) -> Result<(serde_json::Value, String)> {
        self.create_pending_inner(session_id, action_summary, action_hash, risk_level, expires_at, None)
    }

    /// `create_pending_bound_approval` that also records the server-derived
    /// requester (`owner` / `agent:<id>`, shown in `list_approvals` and the
    /// inbox). The binding itself is the action hash, which includes it.
    pub fn create_pending_requested_approval(
        &self,
        session_id: &str,
        action_summary: &str,
        action_hash: Option<&str>,
        risk_level: &str,
        expires_at: &str,
        requested_by: &str,
    ) -> Result<(serde_json::Value, String)> {
        self.create_pending_inner(session_id, action_summary, action_hash, risk_level, expires_at, Some(requested_by))
    }

    /// This is the single place approval codes are generated.
    fn create_pending_inner(
        &self,
        session_id: &str,
        action_summary: &str,
        action_hash: Option<&str>,
        risk_level: &str,
        expires_at: &str,
        requested_by: Option<&str>,
    ) -> Result<(serde_json::Value, String)> {
        let code = {
            let conn = self.conn.lock().unwrap();
            let mut code = new_approval_code();
            // Avoid ambiguity with another still-pending approval.
            while conn
                .query_row(
                    "SELECT 1 FROM approvals WHERE code = ?1 AND status = 'pending'",
                    params![code],
                    |_| Ok(()),
                )
                .is_ok()
            {
                code = new_approval_code();
            }
            code
        };
        let public = self.create_approval_row(
            session_id,
            action_summary,
            action_hash,
            risk_level,
            &code,
            expires_at,
            requested_by,
        )?;
        Ok((public, code))
    }

    /// Redeem a pending approval by its secret single-use code.
    ///
    /// Only the code redeems. The approval `id` is public (it is returned to
    /// the requesting agent/tool caller in the `approval_required`
    /// response), so accepting it here would let a requester approve its
    /// own action.
    ///
    /// Brute-force protection: every attempt that does not match a pending,
    /// unexpired code is recorded. Once `APPROVAL_MAX_FAILED_ATTEMPTS`
    /// failures fall inside the last `APPROVAL_LOCKOUT_WINDOW_SECS`, all
    /// redemption (approve AND deny, correct code or not) is refused until
    /// the window slides past them. The counter is global, not per caller.
    /// Agent principals cannot submit codes at all (the auth middleware
    /// refuses them, see `crate::principal`), so only owner principals and
    /// in-process callers reach this; before server-derived identity a
    /// requester sharing the owner's token could lock the owner out. The lock
    /// is NOT bounded to one window: attempts made while locked are refused
    /// without being counted, but as soon as the oldest failure ages out the
    /// count drops below the threshold and a single junk guess re-locks it.
    /// A requester that keeps guessing can therefore keep the owner locked
    /// out indefinitely (the owner only gets in if they redeem in the gap
    /// before the next junk guess). That is a denial of service, never an
    /// approval.
    ///
    /// With `binding`, a correct code issued for a different session/action
    /// is reported as `BoundElsewhere` and left pending (not burned).
    pub fn decide_approval(
        &self,
        code: &str,
        decision: &str,
        decided_by: &str,
        binding: Option<ApprovalBinding<'_>>,
    ) -> Result<ApprovalOutcome> {
        self.decide_inner(code, decision, decided_by, binding, None)
            .inspect(|o| crate::scheduled::events::approval_decided(self, o))
    }

    /// Approve by code only if the approval was issued for exactly this
    /// session and SHA-256 action hash. Approvals without a stored hash
    /// (legacy / non-sandbox) never match: fail closed, left pending.
    pub fn redeem_bound_approval(
        &self,
        code: &str,
        decided_by: &str,
        session_id: &str,
        action_hash: &str,
    ) -> Result<ApprovalOutcome> {
        self.decide_inner(code, "approved", decided_by, None, Some((session_id, action_hash)))
            .inspect(|o| crate::scheduled::events::approval_decided(self, o))
    }

    fn decide_inner(
        &self,
        code: &str,
        decision: &str,
        decided_by: &str,
        binding: Option<ApprovalBinding<'_>>,
        hash_binding: Option<(&str, &str)>,
    ) -> Result<ApprovalOutcome> {
        let code = normalize_approval_code(code);
        let conn = self.conn.lock().unwrap();
        let now = Utc::now();
        let now_unix = now.timestamp();
        let window_start = now_unix - APPROVAL_LOCKOUT_WINDOW_SECS;

        conn.execute(
            "DELETE FROM approval_failures WHERE at_unix <= ?1",
            params![window_start],
        )?;
        let (failures, oldest): (i64, Option<i64>) = conn.query_row(
            "SELECT COUNT(*), MIN(at_unix) FROM approval_failures WHERE at_unix > ?1",
            params![window_start],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if failures >= APPROVAL_MAX_FAILED_ATTEMPTS {
            // Unlocks once enough of the counted failures age out; with the
            // oldest gone the count drops below the threshold.
            let retry_after_secs =
                (oldest.unwrap_or(now_unix) + APPROVAL_LOCKOUT_WINDOW_SECS - now_unix).max(1);
            return Ok(ApprovalOutcome::LockedOut { retry_after_secs });
        }

        let found: Option<(String, String, String, String, String, Option<String>)> = if code.is_empty() {
            None
        } else {
            conn.query_row(
                "SELECT id, session_id, action_summary, risk_level, expires_at, action_hash FROM approvals WHERE code = ?1 AND status = 'pending'",
                params![code],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?
        };

        let record_failure = |conn: &Connection| -> Result<ApprovalOutcome> {
            conn.execute(
                "INSERT INTO approval_failures (at_unix, attempted_by) VALUES (?1, ?2)",
                params![now_unix, decided_by],
            )?;
            Ok(ApprovalOutcome::NotFound)
        };

        let Some((id, session_id, action_summary, risk_level, expires_at, stored_hash)) = found else {
            return record_failure(&conn);
        };

        // Single-use + expiry: an expired code can never be redeemed.
        // An unparseable expiry is treated as expired (fail closed).
        let expired = match chrono::DateTime::parse_from_rfc3339(&expires_at) {
            Ok(exp) => now > exp.with_timezone(&Utc),
            Err(_) => true,
        };
        if expired {
            conn.execute(
                "UPDATE approvals SET status = 'expired' WHERE id = ?1",
                params![id],
            )?;
            return record_failure(&conn);
        }

        // OpenSpec approvals are approved only through the OpenSpec decide
        // route, which checks the text the owner was shown (#87). Denying
        // by code still works here.
        let openspec_approve =
            risk_level == crate::workspace_collab::openspec::OPENSPEC_RISK && decision != "denied";
        let bound_elsewhere = openspec_approve
            || match (binding, hash_binding) {
                (_, Some((s, h))) => s != session_id || stored_hash.as_deref() != Some(h),
                (Some(b), None) => b.session_id != session_id || b.action_summary != action_summary,
                (None, None) => false,
            };
        {
            if bound_elsewhere {
                return Ok(ApprovalOutcome::BoundElsewhere(serde_json::json!({
                    "id": id,
                    "session_id": session_id,
                    "action_summary": action_summary,
                    "risk_level": risk_level,
                    "status": "pending"
                })));
            }
        }

        // `status = 'pending'` in the WHERE keeps this single-use even if
        // two redemptions race. Redeeming a code inside the sandbox (hash
        // binding) uses the approval up on the spot, so it is also marked
        // consumed and can never be used again by approval id.
        let consumed_at: Option<String> = hash_binding.map(|_| now.to_rfc3339());
        let changed = conn.execute(
            "UPDATE approvals SET status = ?1, decided_by = ?2, consumed_at = ?4 WHERE id = ?3 AND status = 'pending'",
            params![decision, decided_by, id, consumed_at],
        )?;
        if changed == 0 {
            return record_failure(&conn);
        }
        Ok(ApprovalOutcome::Decided(serde_json::json!({
            "id": id,
            "session_id": session_id,
            "action_summary": action_summary,
            "risk_level": risk_level,
            "status": decision,
            "decided_by": decided_by
        })))
    }

    pub fn list_approvals(&self) -> Result<Vec<serde_json::Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, action_summary, risk_level, code, status, decided_by, expires_at, created_at, consumed_at, requested_by, workspace_head
             FROM approvals ORDER BY created_at DESC LIMIT 50",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let mut row = serde_json::json!({
                    "id": r.get::<_, String>(0)?,
                    "session_id": r.get::<_, String>(1)?,
                    "action_summary": r.get::<_, String>(2)?,
                    "risk_level": r.get::<_, String>(3)?,
                    "code": r.get::<_, String>(4)?,
                    "status": r.get::<_, String>(5)?,
                    "decided_by": r.get::<_, Option<String>>(6)?,
                    "expires_at": r.get::<_, String>(7)?,
                    "created_at": r.get::<_, String>(8)?,
                    "consumed_at": r.get::<_, Option<String>>(9)?,
                    // Server-derived requester the approval is bound to
                    // (`owner` / `agent:<id>`); null for approvals not made
                    // by the tool sandbox.
                    "requested_by": r.get::<_, Option<String>>(10)?
                });
                let head = r.get::<_, Option<String>>(11)?;
                if let Some(note) = crate::sandbox::binding_note(head.as_deref()) {
                    row["binding_note"] = note.into();
                }
                Ok(row)
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Pending, unexpired approvals for one session (flood limit for agents).
    pub fn count_open_approvals(&self, session_id: &str) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now();
        let mut stmt = conn.prepare("SELECT expires_at FROM approvals WHERE session_id = ?1 AND status = 'pending'")?;
        let rows = stmt.query_map(params![session_id], |r| r.get::<_, String>(0))?;
        let mut n = 0;
        for exp in rows {
            let open = chrono::DateTime::parse_from_rfc3339(&exp?)
                .map(|e| now <= e.with_timezone(&Utc))
                .unwrap_or(false);
            if open {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Every pending, unexpired approval, newest first, WITHOUT its code.
    /// No row cap (unlike `list_approvals`, the newest 50 of any status), so
    /// an older pending approval cannot be pushed out of view. Expiry is
    /// judged in Rust; an unparseable expiry counts as expired.
    pub fn list_open_approvals(&self) -> Result<Vec<PendingApproval>> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now();
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM approvals WHERE status = 'pending' ORDER BY created_at DESC",
            PENDING_APPROVAL_COLS
        ))?;
        let rows = stmt.query_map([], map_pending_approval)?.collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().filter(|a| !a.is_expired(now)).collect())
    }

    /// One pending approval by id (expired or not; callers judge expiry),
    /// WITHOUT its code.
    pub fn get_pending_approval(&self, id: &str) -> Result<Option<PendingApproval>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                &format!("SELECT {} FROM approvals WHERE id = ?1 AND status = 'pending'", PENDING_APPROVAL_COLS),
                params![id],
                map_pending_approval,
            )
            .optional()?)
    }

    /// Record the workspace folder name of a sandbox approval (#100).
    pub fn set_approval_workspace(&self, id: &str, workspace: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE approvals SET workspace = ?1 WHERE id = ?2", params![workspace, id])?;
        Ok(())
    }

    /// Record the workspace HEAD marker a sandbox approval's hash covers (#27).
    pub fn set_approval_head(&self, id: &str, head: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE approvals SET workspace_head = ?1 WHERE id = ?2", params![head, id])?;
        Ok(())
    }

    /// Use up an approval the OWNER has already approved, by its public id.
    ///
    /// This is how agents run an approved action: they never see or send the
    /// secret code. The approval must be `approved` (not pending, denied or
    /// expired), not yet consumed, unexpired, and issued for exactly this
    /// session and SHA-256 action hash. Expiry is judged in Rust (stored
    /// RFC 3339 text does not compare reliably in SQL); the final UPDATE then
    /// repeats status, consumed_at, session and hash and pins `expires_at`
    /// to the exact value just judged unexpired, so two racing requests (in
    /// this process or another one on the same database) cannot both consume
    /// it, and a row whose expiry was changed in between is not consumed.
    pub fn consume_granted_approval(
        &self,
        approval_id: &str,
        session_id: &str,
        action_hash: &str,
    ) -> Result<GrantOutcome> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now();
        let row: Option<(String, String, Option<String>, String, Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT status, session_id, action_hash, expires_at, consumed_at, decided_by FROM approvals WHERE id = ?1",
                params![approval_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .ok();
        let Some((status, sid, hash, expires_at, consumed_at, decided_by)) = row else {
            return Ok(GrantOutcome::NotFound);
        };
        if consumed_at.is_some() {
            return Ok(GrantOutcome::AlreadyUsed);
        }
        if sid != session_id || hash.as_deref() != Some(action_hash) {
            return Ok(GrantOutcome::Mismatch);
        }
        let expired = match chrono::DateTime::parse_from_rfc3339(&expires_at) {
            Ok(exp) => now > exp.with_timezone(&Utc),
            Err(_) => true,
        };
        if expired {
            return Ok(GrantOutcome::Expired);
        }
        match status.as_str() {
            "approved" => {}
            "pending" => return Ok(GrantOutcome::Pending),
            "denied" => return Ok(GrantOutcome::Denied),
            _ => return Ok(GrantOutcome::Expired),
        }
        let changed = conn.execute(
            "UPDATE approvals SET consumed_at = ?1
             WHERE id = ?2 AND status = 'approved' AND consumed_at IS NULL AND session_id = ?3 AND action_hash = ?4 AND expires_at = ?5",
            params![now.to_rfc3339(), approval_id, session_id, action_hash, expires_at],
        )?;
        if changed != 1 {
            return Ok(GrantOutcome::AlreadyUsed);
        }
        Ok(GrantOutcome::Consumed { decided_by: decided_by.unwrap_or_else(|| "owner".into()) })
    }

    /// Whether `other` is this same open connection.
    pub(crate) fn same_connection(&self, other: &Database) -> bool {
        Arc::ptr_eq(&self.conn, &other.conn)
    }

    /// Run `f` with the database connection held (for modules that own
    /// their own tables, such as `crate::principal`).
    pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.conn.lock().unwrap();
        f(&conn)
    }

    pub fn record_audit(
        &self,
        session_id: &str,
        actor: &str,
        tool_name: &str,
        command_or_args: &str,
        sandbox_mode: &str,
        approval_id: Option<&str>,
        approver: Option<&str>,
        outcome: &str,
        reason: &str,
    ) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        // Never persist secrets verbatim (#50): commands and reasons are
        // redacted here, the single write path into audit_log.
        let command_or_args = crate::sandbox::redact_persisted(command_or_args);
        let reason = crate::sandbox::redact_persisted(reason);
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO audit_log (id, session_id, actor, tool_name, command_or_args, sandbox_mode, approval_id, approver, outcome, reason, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                id,
                session_id,
                actor,
                tool_name,
                command_or_args,
                sandbox_mode,
                approval_id,
                approver,
                outcome,
                reason,
                now
            ],
        )?;
        Ok(id)
    }

    pub fn list_audit_log(&self) -> Result<Vec<serde_json::Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, actor, tool_name, command_or_args, sandbox_mode, approval_id, approver, outcome, reason, created_at
             FROM audit_log ORDER BY created_at DESC LIMIT 100",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(serde_json::json!({
                    "id": r.get::<_, String>(0)?,
                    "session_id": r.get::<_, String>(1)?,
                    "actor": r.get::<_, String>(2)?,
                    "tool_name": r.get::<_, String>(3)?,
                    "command_or_args": r.get::<_, String>(4)?,
                    "sandbox_mode": r.get::<_, String>(5)?,
                    "approval_id": r.get::<_, Option<String>>(6)?,
                    "approver": r.get::<_, Option<String>>(7)?,
                    "outcome": r.get::<_, String>(8)?,
                    "reason": r.get::<_, String>(9)?,
                    "created_at": r.get::<_, String>(10)?
                }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn record_egress(
        &self,
        session_id: &str,
        agent_or_model: &str,
        destination: &str,
        bytes_sent: i64,
        allowed: bool,
        first_seen_alert: bool,
        canary_hit: bool,
        reason: &str,
    ) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO egress_log (id, session_id, agent_or_model, destination, bytes_sent, allowed, first_seen_alert, canary_hit, reason, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                session_id,
                agent_or_model,
                destination,
                bytes_sent,
                if allowed { 1 } else { 0 },
                if first_seen_alert { 1 } else { 0 },
                if canary_hit { 1 } else { 0 },
                reason,
                now
            ],
        )?;
        Ok(id)
    }

    pub fn has_seen_egress_destination(&self, destination: &str) -> bool {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT 1 FROM egress_log WHERE destination = ?1 LIMIT 1",
            params![destination],
            |_| Ok(true),
        )
        .unwrap_or(false)
    }

    pub fn list_egress_log(&self) -> Result<Vec<serde_json::Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, agent_or_model, destination, bytes_sent, allowed, first_seen_alert, canary_hit, reason, created_at
             FROM egress_log ORDER BY created_at DESC LIMIT 100",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(serde_json::json!({
                    "id": r.get::<_, String>(0)?,
                    "session_id": r.get::<_, String>(1)?,
                    "agent_or_model": r.get::<_, String>(2)?,
                    "destination": r.get::<_, String>(3)?,
                    "bytes_sent": r.get::<_, i64>(4)?,
                    "allowed": r.get::<_, i64>(5)? != 0,
                    "first_seen_alert": r.get::<_, i64>(6)? != 0,
                    "canary_hit": r.get::<_, i64>(7)? != 0,
                    "reason": r.get::<_, String>(8)?,
                    "created_at": r.get::<_, String>(9)?
                }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn check_health(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let _: i64 = conn.query_row("SELECT 1", [], |row| row.get(0))?;
        Ok(())
    }
}

/// Approvals are bound to the server-derived requester (part of the action
/// hash since "approval-v2"). A row with no recorded requester cannot be matched
/// to one, so it fails closed: pending ones are expired (ask again), approved
/// ones are marked used.
///
/// Done once, in one transaction that also records it, so a start that stops
/// part way leaves nothing changed. A database that has the column but no
/// record gets the step again; it only ever takes approvals away.
fn bind_approvals_to_requester(conn: &Connection) -> rusqlite::Result<()> {
    let has_column = |c: &Connection| -> rusqlite::Result<bool> {
        c.prepare("SELECT 1 FROM pragma_table_info('approvals') WHERE name = 'requested_by'")?.exists([])
    };
    let done = |c: &Connection| -> rusqlite::Result<bool> {
        Ok(has_column(c)? && c.prepare("SELECT 1 FROM schema_steps WHERE name = 'approvals_requester'")?.exists([])?)
    };
    conn.execute_batch("CREATE TABLE IF NOT EXISTS schema_steps (name TEXT PRIMARY KEY, done_at TEXT NOT NULL);")?;
    if done(conn)? {
        return Ok(());
    }
    // The write lock first, then look again: another start may have done it.
    let tx = begin_step(conn)?;
    if done(&tx)? {
        return Ok(());
    }
    if !has_column(&tx)? {
        tx.execute_batch("ALTER TABLE approvals ADD COLUMN requested_by TEXT;")?;
    }
    let now = Utc::now().to_rfc3339();
    tx.execute("UPDATE approvals SET status = 'expired' WHERE status = 'pending' AND requested_by IS NULL", [])?;
    tx.execute(
        "UPDATE approvals SET consumed_at = ?1 WHERE status = 'approved' AND consumed_at IS NULL AND requested_by IS NULL",
        params![now],
    )?;
    tx.execute("INSERT OR REPLACE INTO schema_steps (name, done_at) VALUES ('approvals_requester', ?1)", params![now])?;
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// #55: a row left `running` by a gateway that stopped mid-reply becomes
    /// `failed` at startup; other rows are untouched.
    #[test]
    fn stale_running_sessions_become_failed() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("stale.db")).unwrap();
        let mk = || db.create_session("t", "local_only", "m", "local_builtin", "Auto", "Simple", "native").unwrap().id;
        let (running, idle) = (mk(), mk());
        db.update_session_status(&running, "running").unwrap();
        assert_eq!(db.fail_stale_running_sessions().unwrap(), 1);
        assert_eq!(db.get_session(&running).unwrap().unwrap().status, "failed");
        assert_eq!(db.get_session(&idle).unwrap().unwrap().status, "idle");
        assert_eq!(db.fail_stale_running_sessions().unwrap(), 0);
    }

    /// The approval id is public (returned to the requester); only the
    /// secret code may redeem an approval.
    #[test]
    fn approval_redeems_by_code_only_not_by_id() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("appr.db")).unwrap();
        let exp = (Utc::now() + chrono::Duration::minutes(15)).to_rfc3339();
        let a = db.create_approval("s1", "shell_exec: mkdir x", "medium", "C0DE", &exp).unwrap();
        let id = a["id"].as_str().unwrap().to_string();

        assert_eq!(db.decide_approval(&id, "approved", "requester", None).unwrap(), ApprovalOutcome::NotFound);
        assert_eq!(db.decide_approval("", "approved", "requester", None).unwrap(), ApprovalOutcome::NotFound);
        assert_eq!(db.list_approvals().unwrap()[0]["status"], "pending");

        let ApprovalOutcome::Decided(ok) = db.decide_approval("C0DE", "approved", "owner", None).unwrap() else {
            panic!("code redeems");
        };
        assert_eq!(ok["id"], id.as_str());
        assert_eq!(ok["status"], "approved");
        // Single use.
        assert_eq!(db.decide_approval("C0DE", "approved", "owner", None).unwrap(), ApprovalOutcome::NotFound);
    }

    /// Generated codes are 8 uppercase hex chars, and neither creating nor
    /// redeeming an approval hands the secret code back to the caller.
    #[test]
    fn generated_codes_are_long_and_never_returned() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("gen.db")).unwrap();
        let exp = (Utc::now() + chrono::Duration::minutes(15)).to_rfc3339();
        let mut seen = std::collections::HashSet::new();
        for i in 0..50 {
            let (public, code) = db
                .create_pending_approval("s1", &format!("shell_exec: mkdir d{}", i), "medium", &exp)
                .unwrap();
            assert_eq!(code.len(), APPROVAL_CODE_LEN);
            assert!(APPROVAL_CODE_LEN >= 8);
            assert!(code.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()), "{}", code);
            assert!(public.get("code").is_none(), "create must not return the code");
            assert!(!public.to_string().contains(&code));
            seen.insert(code);
        }
        assert_eq!(seen.len(), 50, "pending codes are unique");

        let code = db.list_approvals().unwrap()[0]["code"].as_str().unwrap().to_string();
        // Lower-case input is accepted (messaging/phone keyboards).
        let ApprovalOutcome::Decided(v) = db
            .decide_approval(&code.to_lowercase(), "denied", "owner", None)
            .unwrap()
        else {
            panic!("owner code redeems");
        };
        assert!(v.get("code").is_none(), "decide must not return the code");
        assert!(!v.to_string().contains(&code));
    }

    /// Guard: a code that could not be looked up is an error, not a wrong code,
    /// and does not count toward the lockout.
    #[test]
    fn a_code_that_cannot_be_looked_up_is_not_counted_as_wrong() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("lookup.db")).unwrap();
        db.with_conn(|c| Ok(c.execute_batch("ALTER TABLE approvals RENAME TO approvals_away")?)).unwrap();

        assert!(db.decide_approval("C0DE", "approved", "owner", None).is_err());

        let counted: i64 = db
            .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM approval_failures", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(counted, 0);
    }

    /// After APPROVAL_MAX_FAILED_ATTEMPTS wrong codes, even the correct code
    /// is refused, and the lockout survives a daemon restart.
    #[test]
    fn wrong_code_attempts_lock_out_redemption_persistently() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("lock.db");
        let exp = (Utc::now() + chrono::Duration::minutes(15)).to_rfc3339();
        let code = {
            let db = Database::open(&path).unwrap();
            let (_, code) = db.create_pending_approval("s1", "shell_exec: rm x", "high", &exp).unwrap();
            for i in 0..APPROVAL_MAX_FAILED_ATTEMPTS {
                let guess = format!("{:08X}", i);
                assert_ne!(guess, code);
                assert_eq!(
                    db.decide_approval(&guess, "approved", "requester", None).unwrap(),
                    ApprovalOutcome::NotFound
                );
            }
            code
        };

        // Restart: the lockout is persisted, and the right code is refused.
        let db = Database::open(&path).unwrap();
        match db.decide_approval(&code, "approved", "requester", None).unwrap() {
            ApprovalOutcome::LockedOut { retry_after_secs } => {
                assert!(retry_after_secs > 0 && retry_after_secs <= APPROVAL_LOCKOUT_WINDOW_SECS);
            }
            other => panic!("expected lockout, got {:?}", other),
        }
        assert_eq!(db.list_approvals().unwrap()[0]["status"], "pending", "lockout must not consume");

        // Once the failures age out of the window, the owner's code works.
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "UPDATE approval_failures SET at_unix = at_unix - ?1",
                params![APPROVAL_LOCKOUT_WINDOW_SECS + 1],
            )
            .unwrap();
        }
        assert!(matches!(
            db.decide_approval(&code, "approved", "owner", None).unwrap(),
            ApprovalOutcome::Decided(_)
        ));
    }

    /// A valid code presented for a different action is reported, not burned.
    #[test]
    fn bound_code_for_other_action_is_not_consumed() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("bind.db")).unwrap();
        let exp = (Utc::now() + chrono::Duration::minutes(15)).to_rfc3339();
        let (_, code) = db.create_pending_approval("s1", "shell_exec: mkdir a", "medium", &exp).unwrap();
        let other = ApprovalBinding { session_id: "s1", action_summary: "shell_exec: rm -rf a" };
        assert!(matches!(
            db.decide_approval(&code, "approved", "agent", Some(other)).unwrap(),
            ApprovalOutcome::BoundElsewhere(_)
        ));
        assert_eq!(db.list_approvals().unwrap()[0]["status"], "pending");
        let right = ApprovalBinding { session_id: "s1", action_summary: "shell_exec: mkdir a" };
        assert!(matches!(
            db.decide_approval(&code, "approved", "owner", Some(right)).unwrap(),
            ApprovalOutcome::Decided(_)
        ));
    }

    /// Phase 0 Acceptance Test: SQLite survives restart with monotonic event log intact and hash-chained.
    #[test]
    fn phase0_survives_restart_with_data_intact() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("harness.db");

        let session_id = {
            let db = Database::open(&db_path).unwrap();
            let s = db
                .create_session(
                    "Phase 0 Restart Test",
                    "local_only",
                    "qwen3-8b-q4",
                    "local_llama",
                    "Auto",
                    "Simple",
                    "native",
                )
                .unwrap();
            let e1 = db
                .append_event(
                    &s.id,
                    "user",
                    "owner",
                    "message",
                    serde_json::json!({"text": "hello"}),
                    false,
                )
                .unwrap();
            let e2 = db
                .append_event(
                    &s.id,
                    "assistant",
                    "qwen3-8b-q4",
                    "message",
                    serde_json::json!({"text": "hi there"}),
                    true,
                )
                .unwrap();
            assert_eq!(e1.seq, 1);
            assert_eq!(e2.seq, 2);
            assert_eq!(e2.prev_hash, e1.hash);
            s.id
        };

        // Reopen after simulated daemon restart
        let db2 = Database::open(&db_path).unwrap();
        db2.check_health().unwrap();
        let restored = db2.get_session(&session_id).unwrap().unwrap();
        assert_eq!(restored.title, "Phase 0 Restart Test");
        let events = db2.list_events_since(&session_id, 0).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].seq, 1);
        assert_eq!(events[1].seq, 2);
        assert!(events[1].pinned);
    }

    type ApprovalState = (String, String, Option<String>, Option<String>);

    /// Every approval as (id, status, consumed_at, requested_by).
    fn approvals(path: &Path) -> Vec<ApprovalState> {
        let c = Connection::open(path).unwrap();
        let has = c.prepare("SELECT 1 FROM pragma_table_info('approvals') WHERE name = 'requested_by'").unwrap().exists([]).unwrap();
        let by = if has { "requested_by" } else { "NULL" };
        let mut s = c.prepare(&format!("SELECT id, status, consumed_at, {by} FROM approvals ORDER BY id")).unwrap();
        let rows = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    /// One approval of each kind in a database from before requesters were
    /// recorded.
    fn old_database(path: &Path) {
        drop(Database::open(path).unwrap());
        let c = Connection::open(path).unwrap();
        for (id, status, used) in [
            ("a_pending", "pending", None),
            ("b_approved", "approved", None),
            ("c_used", "approved", Some("2026-01-01T00:00:00+00:00")),
            ("d_denied", "denied", None),
            ("e_expired", "expired", None),
        ] {
            c.execute(
                "INSERT INTO approvals (id, session_id, action_summary, risk_level, code, status, expires_at, created_at, consumed_at)
                 VALUES (?1, 's', 'x', 'low', ?1, ?2, '2099-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', ?3)",
                params![id, status, used],
            )
            .unwrap();
        }
        c.execute_batch("ALTER TABLE approvals DROP COLUMN requested_by; DROP TABLE schema_steps;").unwrap();
    }

    fn assert_upgraded(path: &Path) {
        let now = approvals(path);
        let status: Vec<&str> = now.iter().map(|a| a.1.as_str()).collect();
        assert_eq!(status, ["expired", "approved", "approved", "denied", "expired"]);
        assert!(now[0].2.is_none() && now[3].2.is_none() && now[4].2.is_none(), "{now:?}");
        assert!(now[1].2.is_some(), "an approved one can no longer be used");
        assert_eq!(now[2].2.as_deref(), Some("2026-01-01T00:00:00+00:00"), "used stays as it was");
    }

    #[test]
    fn the_requester_upgrade_happens_once() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("old.db");
        old_database(&path);
        drop(Database::open(&path).unwrap());
        assert_upgraded(&path);
        // Made since, with no recorded requester: a later start leaves them.
        let db = Database::open(&path).unwrap();
        let exp = (Utc::now() + chrono::Duration::minutes(15)).to_rfc3339();
        let (_, code) = db.create_pending_approval("s", "new", "low", &exp).unwrap();
        db.create_pending_approval("s", "waiting", "low", &exp).unwrap();
        db.decide_approval(&code, "approved", "owner", None).unwrap();
        drop(db);
        let before = approvals(&path);
        drop(Database::open(&path).unwrap());
        assert_eq!(approvals(&path), before);
    }

    /// The upgrade stopped at each of its statements: nothing has changed, and
    /// the next start does all of it.
    #[test]
    fn a_requester_upgrade_that_stops_part_way_changes_nothing() {
        for stop in [
            "BEFORE UPDATE OF status ON approvals",
            "BEFORE UPDATE OF consumed_at ON approvals",
            "BEFORE INSERT ON schema_steps",
        ] {
            let dir = tempdir().unwrap();
            let path = dir.path().join("old.db");
            old_database(&path);
            let c = Connection::open(&path).unwrap();
            c.execute_batch(&format!(
                "CREATE TABLE IF NOT EXISTS schema_steps (name TEXT PRIMARY KEY, done_at TEXT NOT NULL);
                 CREATE TRIGGER stop {stop} BEGIN SELECT RAISE(ABORT, 'stopped here'); END;"
            ))
            .unwrap();
            let before = approvals(&path);
            let failed = Database::open(&path).err().expect(stop);
            assert!(format!("{failed:#}").contains("stopped here"), "{stop}: {failed:#}");
            assert_eq!(approvals(&path), before, "{stop}");
            let column = c.prepare("SELECT requested_by FROM approvals").is_ok();
            assert!(!column, "{stop}: the column was left behind");
            c.execute_batch("DROP TRIGGER stop;").unwrap();
            drop(Database::open(&path).unwrap());
            assert_upgraded(&path);
        }
    }

    #[test]
    fn a_column_without_the_rest_of_the_upgrade_is_finished() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("half.db");
        old_database(&path);
        let c = Connection::open(&path).unwrap();
        c.execute_batch(
            "ALTER TABLE approvals ADD COLUMN requested_by TEXT;
             INSERT INTO approvals (id, session_id, action_summary, risk_level, code, status, expires_at, created_at, requested_by)
             VALUES ('f_new', 's', 'x', 'low', 'f', 'pending', '2099-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', 'owner'),
                    ('g_new', 's', 'x', 'low', 'g', 'approved', '2099-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', 'owner');",
        )
        .unwrap();
        drop(Database::open(&path).unwrap());
        let now = approvals(&path);
        assert_eq!(now[5].1, "pending", "one with a requester stays");
        assert!(now[6].2.is_none(), "and one approved for a requester can still be used");
        assert_eq!(now[0].1, "expired");
        assert!(now[1].2.is_some());
    }

    /// A raw connection that waits for another's lock as long as a start of
    /// TOOL does, not the library's shorter default: a slow disk can hold a
    /// lock for longer than that.
    fn waiting_connection(path: &Path) -> Connection {
        Database::connect(path).unwrap()
    }

    /// A start that waited for the write lock looks again, and leaves alone
    /// what was made after the first one finished.
    #[test]
    fn a_start_that_waited_leaves_new_approvals() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("old.db");
        old_database(&path);
        let first = Connection::open(&path).unwrap();
        first
            .execute_batch("CREATE TABLE schema_steps (name TEXT PRIMARY KEY, done_at TEXT NOT NULL); BEGIN IMMEDIATE;")
            .unwrap();
        let second = waiting_connection(&path);
        std::thread::scope(|s| {
            let waiting = s.spawn(move || bind_approvals_to_requester(&second));
            // Long enough for it to have looked once and to be at the lock.
            std::thread::sleep(std::time::Duration::from_millis(500));
            first
                .execute_batch(
                    "ALTER TABLE approvals ADD COLUMN requested_by TEXT;
                     INSERT INTO schema_steps VALUES ('approvals_requester', 'x');
                     INSERT INTO approvals (id, session_id, action_summary, risk_level, code, status, expires_at, created_at)
                     VALUES ('z_new', 's', 'x', 'low', 'z', 'pending', '2099-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00');
                     COMMIT;",
                )
                .unwrap();
            waiting.join().unwrap().unwrap();
        });
        assert_eq!(approvals(&path).last().unwrap().1, "pending");
    }

    #[test]
    fn two_starts_at_once_upgrade_once() {
        for round in 0..20 {
            let dir = tempdir().unwrap();
            let path = dir.path().join("old.db");
            old_database(&path);
            drop(Connection::open(&path).unwrap());
            let start = std::sync::Barrier::new(4);
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        let c = waiting_connection(&path);
                        start.wait();
                        bind_approvals_to_requester(&c).unwrap_or_else(|e| panic!("round {round}: {e}"));
                    });
                }
            });
            assert_upgraded(&path);
        }
    }

    /// Everything in the file: each table's and index's definition, and every
    /// row of every table.
    fn dump(path: &Path) -> Vec<String> {
        let c = Connection::open(path).unwrap();
        let mut out = Vec::new();
        let mut schema = c
            .prepare("SELECT type, name, COALESCE(sql, '') FROM sqlite_master ORDER BY type, name")
            .unwrap();
        let objects: Vec<(String, String, String)> = schema
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        for (kind, name, sql) in &objects {
            out.push(format!("{kind} {name} {sql}"));
            if kind != "table" {
                continue;
            }
            let mut s = c.prepare(&format!("SELECT * FROM \"{name}\"")).unwrap();
            let n = s.column_count();
            let mut rows = s.query([]).unwrap();
            let from = out.len();
            while let Some(row) = rows.next().unwrap() {
                let values: Vec<String> =
                    (0..n).map(|i| format!("{:?}", row.get::<_, rusqlite::types::Value>(i).unwrap())).collect();
                out.push(format!("{name}: {}", values.join(", ")));
            }
            out[from..].sort();
        }
        out
    }

    /// `old_database`, and also without the columns, the slot choices and the
    /// spend carry-over that later versions added, so opening it runs every
    /// upgrade step.
    fn older_database(path: &Path) {
        old_database(path);
        let c = Connection::open(path).unwrap();
        c.execute_batch("DROP INDEX pairing_codes_id; DROP INDEX principals_parent; DROP INDEX idx_trace_spans_other;").unwrap();
        for (table, column) in LATER_COLUMNS {
            c.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column};")).unwrap();
        }
        c.execute_batch(
            "DROP TABLE utility_slots;
             CREATE TABLE utility_slots (slot TEXT PRIMARY KEY CHECK (slot IN ('draft', 'improve')),
                 provider TEXT NOT NULL, model_id TEXT NOT NULL, endpoint TEXT,
                 updated_at TEXT NOT NULL, updated_by TEXT NOT NULL);
             INSERT INTO utility_slots VALUES ('draft', 'ollama', 'm', NULL, 'then', 'owner');
             DELETE FROM spend_meta WHERE key = 'carryover_done';
             INSERT INTO usage_ledger (id, session_id, provider, model_id, residency, input_tokens, output_tokens,
                 est_cost_usd, created_at)
             VALUES ('u1', 's', 'openai', 'm', 'api', 1, 1, 1.5, '2026-01-01T00:00:00+00:00');",
        )
        .unwrap();
    }

    const LATER_COLUMNS: &[(&str, &str)] = &[
        ("approvals", "workspace_head"),
        ("approvals", "workspace"),
        ("approvals", "action_hash"),
        ("pairing_codes", "code_id"),
        ("pairing_codes", "failed_attempts"),
        ("principals", "parent_id"),
        ("principals", "depth_left"),
        ("principals", "max_calls"),
        ("principals", "used_calls"),
        ("compaction_snapshots", "format"),
        ("compaction_snapshots", "restored_by"),
        ("context_requests", "cut_off"),
        ("context_requests", "served_tracked"),
        ("trace_spans", "served_tracked"),
        ("trace_spans", "origin"),
        ("spend_ledger", "billed_by_provider"),
        ("usage_ledger", "cache_write_tokens"),
        ("usage_ledger", "prefix_divergence_reason"),
        ("usage_ledger", "tok_per_sec_source"),
        ("usage_ledger", "ttft_source"),
        ("usage_meter_balances", "ledger_rowid"),
        ("strategist_step_trials", "run_id"),
    ];

    /// A database from before steps noted their run takes that note once opened.
    #[test]
    fn an_older_strategist_step_can_be_marked_with_its_run() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("harness.db");
        older_database(&path);
        let db = Database::open(&path).unwrap();
        db.with_conn(|c| Ok(c.execute("UPDATE strategist_step_trials SET run_id = 'r'", [])?)).unwrap();
    }

    /// A database without the column opens. Its rows stay "not recorded",
    /// and each source written afterwards is returned as written.
    #[test]
    fn a_usage_row_keeps_how_its_first_words_were_timed() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("harness.db");
        older_database(&path);
        let db = Database::open(&path).unwrap();
        let old = db.list_usage(Some("s")).unwrap();
        assert_eq!((old.len(), old[0].cache.ttft_source.as_deref()), (1, None));

        for (session, source) in [
            ("measured", "measured"),
            ("whole", "upper_bound_full_response"),
            ("guessed", "estimated"),
            ("unnamed", ""),
        ] {
            let metrics = crate::providers::GenerationMetrics {
                ttft_ms: 12.5,
                ttft_source: source.into(),
                ..Default::default()
            };
            db.record_usage(&UsageRecord {
                id: session.into(),
                session_id: session.into(),
                cache: UsageCacheFields::from_metrics(&metrics),
                ttft_ms: metrics.ttft_ms,
                ..old[0].clone()
            })
            .unwrap();
            let want = Some(source).filter(|s| !s.is_empty());
            let row = &db.list_usage(Some(session)).unwrap()[0];
            assert_eq!((row.ttft_ms, row.cache.ttft_source.as_deref()), (12.5, want));
            assert_eq!(serde_json::to_value(row).unwrap()["ttft_source"], serde_json::json!(want));
        }
        // The query without a chat filter returns them too, and the old row is untouched.
        let all = db.list_usage(None).unwrap();
        let of = |id: &str| all.iter().find(|r| r.id == id).unwrap().cache.ttft_source.clone();
        assert_eq!(of("measured").as_deref(), Some("measured"));
        assert_eq!(of("u1"), None);
    }

    fn assert_fully_upgraded(path: &Path) {
        assert_upgraded(path);
        let c = Connection::open(path).unwrap();
        for (table, column) in LATER_COLUMNS {
            let has = c
                .prepare(&format!("SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{column}'"))
                .unwrap()
                .exists([])
                .unwrap();
            assert!(has, "{table}.{column} is missing");
        }
        let one = |sql: &str| c.query_row(sql, [], |r| r.get::<_, String>(0)).unwrap();
        assert_eq!(one("SELECT model_id FROM utility_slots WHERE slot = 'draft'"), "m");
        assert!(one("SELECT sql FROM sqlite_master WHERE name = 'utility_slots'").contains("'decide'"));
        assert_eq!(one("SELECT name FROM sqlite_master WHERE name = 'agent_runs'"), "agent_runs");
        assert_eq!(one("SELECT printf('%.2f', actual_usd) FROM spend_ledger WHERE id = 'carryover_openai'"), "1.50");
    }

    /// `count` threads of this process open the file at the same moment.
    fn open_together(path: &Path, count: usize, round: usize) {
        let start = std::sync::Barrier::new(count);
        let failed: Vec<String> = std::thread::scope(|s| {
            let all: Vec<_> = (0..count)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        Database::open(path).err().map(|e| format!("{e:#}"))
                    })
                })
                .collect();
            all.into_iter().filter_map(|t| t.join().unwrap()).collect()
        });
        assert!(failed.is_empty(), "round {round}: {} of {count} did not open: {failed:?}", failed.len());
    }

    /// The other side of `open_from_processes`: does nothing in a normal run.
    #[test]
    fn opens_for_a_parent_process() {
        let Ok(path) = std::env::var("HARNESS_TEST_OPEN_DB") else { return };
        let go = std::path::PathBuf::from(std::env::var("HARNESS_TEST_OPEN_GO").unwrap());
        std::fs::write(format!("{}.{}.ready", go.display(), std::process::id()), "").unwrap();
        let started = std::time::Instant::now();
        while !go.exists() {
            assert!(started.elapsed().as_secs() < 60, "never told to start");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if let Err(e) = Database::open(Path::new(&path)) {
            panic!("did not open: {e:#}");
        }
    }

    /// `count` separate processes open the file at the same moment.
    fn open_from_processes(path: &Path, count: usize, round: usize) {
        let dir = tempdir().unwrap();
        let go = dir.path().join("go");
        let children: Vec<_> = (0..count)
            .map(|_| {
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["db::tests::opens_for_a_parent_process", "--exact", "--nocapture"])
                    .env("HARNESS_TEST_OPEN_DB", path)
                    .env("HARNESS_TEST_OPEN_GO", &go)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let started = std::time::Instant::now();
        while std::fs::read_dir(dir.path()).unwrap().count() < count {
            assert!(started.elapsed().as_secs() < 60, "round {round}: not every process got ready");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        std::fs::write(&go, "").unwrap();
        for child in children {
            let out = child.wait_with_output().unwrap();
            let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success() && said.contains("1 passed"), "round {round}: {said}");
        }
    }

    #[test]
    fn threads_opening_a_new_database_all_succeed() {
        for round in 0..20 {
            let dir = tempdir().unwrap();
            open_together(&dir.path().join("new.db"), 8, round);
        }
    }

    #[test]
    fn threads_opening_an_older_database_all_succeed() {
        for round in 0..20 {
            let dir = tempdir().unwrap();
            let path = dir.path().join("old.db");
            older_database(&path);
            open_together(&path, 8, round);
            assert_fully_upgraded(&path);
        }
    }

    #[test]
    fn processes_opening_a_new_database_all_succeed() {
        for round in 0..20 {
            let dir = tempdir().unwrap();
            open_from_processes(&dir.path().join("new.db"), 4, round);
        }
    }

    #[test]
    fn processes_opening_an_older_database_all_succeed() {
        for round in 0..20 {
            let dir = tempdir().unwrap();
            let path = dir.path().join("old.db");
            older_database(&path);
            open_from_processes(&path, 4, round);
            assert_fully_upgraded(&path);
        }
    }

    /// An upgrade that stops near its end leaves the file as it was, says so,
    /// and finishes at the next start.
    #[test]
    fn a_failed_upgrade_changes_nothing() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("old.db");
        older_database(&path);
        // The table made late in the upgrade cannot be made: its name is taken.
        Connection::open(&path)
            .unwrap()
            .execute_batch("DROP TABLE usage_meter_balances; CREATE INDEX usage_meter_balances ON sessions(title);")
            .unwrap();
        let before = dump(&path);
        let said = format!("{:#}", Database::open(&path).map(|_| ()).unwrap_err());
        assert!(said.starts_with(NOT_PREPARED), "{said}");
        assert!(said.contains("usage_meter_balances"), "{said}");
        assert_eq!(dump(&path), before);

        Connection::open(&path).unwrap().execute_batch("DROP INDEX usage_meter_balances;").unwrap();
        drop(Database::open(&path).unwrap());
        assert_fully_upgraded(&path);
    }

    /// The same when the step that fails is one with its own transaction.
    #[test]
    fn a_failed_inner_step_changes_nothing() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("old.db");
        older_database(&path);
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TRIGGER stop BEFORE INSERT ON spend_ledger BEGIN SELECT RAISE(ABORT, 'stopped here'); END;")
            .unwrap();
        let before = dump(&path);
        let said = format!("{:#}", Database::open(&path).map(|_| ()).unwrap_err());
        assert!(said.starts_with(NOT_PREPARED) && said.contains("stopped here"), "{said}");
        assert_eq!(dump(&path), before);
    }

    /// Inside a caller's transaction a step that is not committed is undone by
    /// itself; on its own it is undone as a whole.
    #[test]
    fn a_step_is_kept_only_when_committed() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE t (x INTEGER);").unwrap();
        let kept = |c: &Connection| -> String {
            c.query_row("SELECT COALESCE(group_concat(x), '') FROM t", [], |r| r.get(0)).unwrap()
        };
        let outer = begin_step(&c).unwrap();
        outer.execute("INSERT INTO t VALUES (1)", []).unwrap();
        {
            let inner = begin_step(&outer).unwrap();
            inner.execute("INSERT INTO t VALUES (2)", []).unwrap();
        }
        assert_eq!(kept(&c), "1");
        let inner = begin_step(&outer).unwrap();
        inner.execute("INSERT INTO t VALUES (3)", []).unwrap();
        inner.commit().unwrap();
        assert!(!c.is_autocommit(), "the caller's transaction is still open");
        outer.commit().unwrap();
        assert_eq!(kept(&c), "1,3");

        begin_step(&c).unwrap().execute("INSERT INTO t VALUES (4)", []).unwrap();
        assert!(c.is_autocommit());
        assert_eq!(kept(&c), "1,3");
    }

    /// The head column is recorded, and an upgrade that finds the column
    /// already there leaves waiting approvals waiting.
    #[test]
    fn the_workspace_head_step_is_recorded() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("db.db");
        drop(Database::open(&path).unwrap());
        let c = Connection::open(&path).unwrap();
        let recorded = |c: &Connection| -> bool {
            c.prepare("SELECT 1 FROM schema_steps WHERE name = 'approvals_workspace_head'").unwrap().exists([]).unwrap()
        };
        assert!(recorded(&c));
        c.execute_batch(
            "DELETE FROM schema_steps WHERE name = 'approvals_workspace_head';
             INSERT INTO approvals (id, session_id, action_summary, risk_level, code, status, expires_at, created_at,
                 action_hash, workspace, requested_by)
             VALUES ('w', 's', 'x', 'low', 'w', 'pending', '2099-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00',
                 'h', 'w', 'agent');",
        )
        .unwrap();
        drop(Database::open(&path).unwrap());
        assert!(recorded(&c));
        assert_eq!(approvals(&path)[0].1, "pending");
    }

    #[test]
    fn opening_waits_longer_from_the_first_statement() {
        let dir = tempdir().unwrap();
        let conn = Database::connect(&dir.path().join("db.db")).unwrap();
        let wait: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
        assert_eq!(wait, 30_000);
    }

    /// A mark that cannot be read is not taken as absent.
    #[test]
    fn a_read_that_fails_stops_the_upgrade() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("db.db");
        drop(Database::open(&path).unwrap());
        // Reading it fails; writing to it would do nothing.
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "DROP TABLE spend_meta;
                 CREATE VIEW spend_meta (key, value) AS SELECT CAST(abs(-9223372036854775807 - 1) AS TEXT), '';
                 CREATE TRIGGER kept_nowhere INSTEAD OF INSERT ON spend_meta BEGIN SELECT 1; END;",
            )
            .unwrap();
        let said = format!("{:#}", Database::open(&path).map(|_| ()).unwrap_err());
        assert!(said.starts_with(NOT_PREPARED) && said.contains("integer overflow"), "{said}");
    }

    /// The longer wait is for opening only.
    #[test]
    fn an_open_database_waits_as_before() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("db.db")).unwrap();
        let wait = db.with_conn(|c| Ok(c.query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))?)).unwrap();
        assert_eq!(wait, 5000);
    }
}
