//! Tables for the PR feedback router (#38). No raw comment text is stored:
//! only its SHA-256 (`body_hash`, for de-duplication) and the cleaned,
//! capped excerpt (`body_redacted`).

use crate::db::Database;
use crate::principal::Cap;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

/// Called from `Database::migrate`.
pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        -- Which agent owns a PR: filled from agent worktree forks (#32) by branch.
        CREATE TABLE IF NOT EXISTS pr_binding (
            repo TEXT NOT NULL,
            pr_number INTEGER NOT NULL,
            branch TEXT NOT NULL,
            owner_principal_id TEXT NOT NULL,
            task_id TEXT NOT NULL,
            bound_at TEXT NOT NULL,
            PRIMARY KEY (repo, pr_number)
        );
        -- The newest head commit seen for each PR (the "live" head).
        CREATE TABLE IF NOT EXISTS pr_head (
            repo TEXT NOT NULL,
            pr_number INTEGER NOT NULL,
            head_sha TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (repo, pr_number)
        );
        CREATE TABLE IF NOT EXISTS pr_feedback_item (
            id TEXT PRIMARY KEY,
            repo TEXT NOT NULL,
            pr_number INTEGER NOT NULL,
            head_sha TEXT NOT NULL,
            source_kind TEXT NOT NULL,
            author_login TEXT NOT NULL,
            author_assoc TEXT NOT NULL,
            body_hash TEXT NOT NULL,
            body_redacted TEXT NOT NULL,
            flags TEXT NOT NULL,
            class TEXT NOT NULL,
            classified_by TEXT NOT NULL,
            route_to TEXT NOT NULL,
            card_id TEXT,
            status TEXT NOT NULL,
            action TEXT,
            action_hash TEXT,
            approval_id TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE (repo, pr_number, body_hash)
        );
        CREATE INDEX IF NOT EXISTS idx_pr_feedback_item_pr ON pr_feedback_item(repo, pr_number);
        "#,
    )?;
    // What the agent asked to fix an item has done with the request. NULL:
    // nothing yet.
    for column in AGENT_COLS.split(", ") {
        let has: bool = conn.prepare("SELECT 1 FROM pragma_table_info('pr_feedback_item') WHERE name = ?1")?.exists([column])?;
        if !has {
            conn.execute_batch(&format!("ALTER TABLE pr_feedback_item ADD COLUMN {column} TEXT;"))?;
        }
    }
    Ok(())
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Item {
    pub id: String,
    pub repo: String,
    pub pr_number: i64,
    pub head_sha: String,
    pub source_kind: String,
    pub author_login: String,
    pub author_assoc: String,
    pub body_hash: String,
    pub body_redacted: String,
    pub flags: Vec<String>,
    pub class: String,
    pub classified_by: String,
    pub route_to: String,
    pub card_id: Option<String>,
    pub status: String,
    pub action: Option<String>,
    pub action_hash: Option<String>,
    pub approval_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(flatten)]
    pub agent: AgentReport,
}

/// What the agent an approved request is for has done with it. Times are
/// TOOL's; the state and commit are the agent's own word.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct AgentReport {
    pub agent_read_at: Option<String>,
    pub agent_state: Option<String>,
    pub agent_state_at: Option<String>,
    pub agent_commit: Option<String>,
}

const COLS: &str = "id, repo, pr_number, head_sha, source_kind, author_login, author_assoc, body_hash, body_redacted, flags, class, classified_by, route_to, card_id, status, action, action_hash, approval_id, created_at, updated_at";
/// The columns of `AgentReport`, added after the table was first made.
const AGENT_COLS: &str = "agent_read_at, agent_state, agent_state_at, agent_commit";

fn map(r: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    let flags: String = r.get(9)?;
    Ok(Item {
        id: r.get(0)?,
        repo: r.get(1)?,
        pr_number: r.get(2)?,
        head_sha: r.get(3)?,
        source_kind: r.get(4)?,
        author_login: r.get(5)?,
        author_assoc: r.get(6)?,
        body_hash: r.get(7)?,
        body_redacted: r.get(8)?,
        flags: serde_json::from_str(&flags).unwrap_or_default(),
        class: r.get(10)?,
        classified_by: r.get(11)?,
        route_to: r.get(12)?,
        card_id: r.get(13)?,
        status: r.get(14)?,
        action: r.get(15)?,
        action_hash: r.get(16)?,
        approval_id: r.get(17)?,
        created_at: r.get(18)?,
        updated_at: r.get(19)?,
        agent: AgentReport { agent_read_at: r.get(20)?, agent_state: r.get(21)?, agent_state_at: r.get(22)?, agent_commit: r.get(23)? },
    })
}

/// Record the newest head; returns the previous one (a different value is
/// a push).
pub fn set_head(db: &Database, repo: &str, pr: i64, head: &str) -> Result<Option<String>> {
    db.with_conn(|c| {
        let prev: Option<String> = c
            .query_row("SELECT head_sha FROM pr_head WHERE repo = ?1 AND pr_number = ?2", params![repo, pr], |r| r.get(0))
            .optional()?;
        c.execute(
            "INSERT INTO pr_head (repo, pr_number, head_sha, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(repo, pr_number) DO UPDATE SET head_sha = excluded.head_sha, updated_at = excluded.updated_at",
            params![repo, pr, head, now()],
        )?;
        Ok(prev)
    })
}

pub fn live_head(db: &Database, repo: &str, pr: i64) -> Result<Option<String>> {
    db.with_conn(|c| {
        Ok(c.query_row("SELECT head_sha FROM pr_head WHERE repo = ?1 AND pr_number = ?2", params![repo, pr], |r| r.get(0))
            .optional()?)
    })
}

/// The chat session of an active (unrevoked, unexpired) agent principal.
pub fn active_agent_session(db: &Database, principal_id: &str) -> Result<Option<String>> {
    let t = chrono::Utc::now().timestamp();
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT session_id FROM principals WHERE id = ?1 AND kind = 'agent' AND revoked_at IS NULL AND expires_at > ?2",
            params![principal_id, t],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
    })
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Binding {
    pub repo: String,
    pub pr_number: i64,
    pub branch: String,
    pub owner_principal_id: String,
    pub task_id: String,
}

/// Bind `repo#pr` to the agent whose live worktree is on `branch`.
/// Returns the binding, or `None` when no live worktree uses the branch.
pub fn bind_from_worktrees(db: &Database, repo: &str, pr: i64, branch: &str) -> Result<Option<Binding>> {
    let row: Option<(String, String)> = db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT principal_id, task_id FROM agent_worktrees WHERE branch = ?1 AND removed_at IS NULL ORDER BY created_at DESC LIMIT 1",
            params![branch],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
    })?;
    let Some((pid, task)) = row else { return Ok(None) };
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO pr_binding (repo, pr_number, branch, owner_principal_id, task_id, bound_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(repo, pr_number) DO UPDATE SET branch = excluded.branch, owner_principal_id = excluded.owner_principal_id,
                task_id = excluded.task_id, bound_at = excluded.bound_at",
            params![repo, pr, branch, pid, task, now()],
        )?;
        Ok(())
    })?;
    Ok(Some(Binding { repo: repo.into(), pr_number: pr, branch: branch.into(), owner_principal_id: pid, task_id: task }))
}

pub fn binding(db: &Database, repo: &str, pr: i64) -> Result<Option<Binding>> {
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT repo, pr_number, branch, owner_principal_id, task_id FROM pr_binding WHERE repo = ?1 AND pr_number = ?2",
            params![repo, pr],
            |r| Ok(Binding { repo: r.get(0)?, pr_number: r.get(1)?, branch: r.get(2)?, owner_principal_id: r.get(3)?, task_id: r.get(4)? }),
        )
        .optional()?)
    })
}

pub fn list_bindings(db: &Database) -> Result<Vec<Binding>> {
    db.with_conn(|c| {
        let mut st = c.prepare("SELECT repo, pr_number, branch, owner_principal_id, task_id FROM pr_binding ORDER BY bound_at DESC LIMIT 200")?;
        let rows = st
            .query_map([], |r| Ok(Binding { repo: r.get(0)?, pr_number: r.get(1)?, branch: r.get(2)?, owner_principal_id: r.get(3)?, task_id: r.get(4)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn exists(db: &Database, repo: &str, pr: i64, body_hash: &str) -> Result<bool> {
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT 1 FROM pr_feedback_item WHERE repo = ?1 AND pr_number = ?2 AND body_hash = ?3",
            params![repo, pr, body_hash],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
    })
}

/// Insert; `false` when an item with the same body hash exists (dedupe).
pub fn insert(db: &Database, it: &Item) -> Result<bool> {
    db.with_conn(|c| {
        let n = c.execute(
            &format!("INSERT OR IGNORE INTO pr_feedback_item ({}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)", COLS),
            params![
                it.id,
                it.repo,
                it.pr_number,
                it.head_sha,
                it.source_kind,
                it.author_login,
                it.author_assoc,
                it.body_hash,
                it.body_redacted,
                serde_json::to_string(&it.flags).unwrap_or_else(|_| "[]".into()),
                it.class,
                it.classified_by,
                it.route_to,
                it.card_id,
                it.status,
                it.action,
                it.action_hash,
                it.approval_id,
                it.created_at,
                it.updated_at
            ],
        )?;
        Ok(n == 1)
    })
}

pub fn get(db: &Database, id: &str) -> Result<Option<Item>> {
    db.with_conn(|c| Ok(c.query_row(&format!("SELECT {COLS}, {AGENT_COLS} FROM pr_feedback_item WHERE id = ?1"), params![id], map).optional()?))
}

pub fn list(db: &Database, limit: i64) -> Result<Vec<Item>> {
    db.with_conn(|c| {
        let mut st = c.prepare(&format!("SELECT {COLS}, {AGENT_COLS} FROM pr_feedback_item ORDER BY created_at DESC, id LIMIT ?1"))?;
        let rows = st.query_map(params![limit], map)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// Counts over every item (not only the listed ones).
pub fn counts(db: &Database) -> Result<Vec<(String, String, i64)>> {
    db.with_conn(|c| {
        let mut st = c.prepare("SELECT class, status, COUNT(*) FROM pr_feedback_item GROUP BY class, status")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn set_route(db: &Database, id: &str, route_to: &str, card_id: Option<&str>, status: &str) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            "UPDATE pr_feedback_item SET route_to = ?1, card_id = ?2, status = ?3, updated_at = ?4 WHERE id = ?5",
            params![route_to, card_id, status, now(), id],
        )?;
        Ok(())
    })
}

pub fn set_status(db: &Database, id: &str, status: &str) -> Result<()> {
    db.with_conn(|c| {
        c.execute("UPDATE pr_feedback_item SET status = ?1, updated_at = ?2 WHERE id = ?3", params![status, now(), id])?;
        Ok(())
    })
}

/// An agent token that still works: its agent id and permissions.
pub fn active_agent(db: &Database, principal_id: &str) -> Result<Option<(String, Vec<Cap>)>> {
    let t = chrono::Utc::now().timestamp();
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT agent_id, caps_json FROM principals WHERE id = ?1 AND kind = 'agent' AND revoked_at IS NULL AND expires_at > ?2",
            params![principal_id, t],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
        // Permissions that cannot be read are none.
        .map(|(agent, caps)| (agent, serde_json::from_str(&caps).unwrap_or_default())))
    })
}

/// An owner-approved "ask the agent to fix it" request for `?1`.
const MINE: &str = "action = 'ask_agent_to_fix' AND status = 'approved' AND route_to = ?1";
const NOT_FINAL: &str = "(agent_state IS NULL OR agent_state NOT IN ('done', 'could_not'))";

/// The requests an agent is shown, oldest first: its own, without a final
/// report, and either already read or still at the newest known commit of
/// their pull request. Also says whether there is that commit.
pub fn requests_for(db: &Database, route_to: &str, limit: i64) -> Result<Vec<(Item, bool)>> {
    db.with_conn(|c| {
        let at_head = "head_sha IS (SELECT h.head_sha FROM pr_head h WHERE h.repo = i.repo AND h.pr_number = i.pr_number)";
        let mut st = c.prepare(&format!(
            "SELECT {COLS}, {AGENT_COLS}, {at_head} FROM pr_feedback_item i
             WHERE {MINE} AND {NOT_FINAL} AND (agent_read_at IS NOT NULL OR {at_head})
             ORDER BY created_at, id LIMIT ?2"
        ))?;
        let rows = st.query_map(params![route_to, limit], |r| Ok((map(r)?, r.get::<_, bool>(24)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// Record the first read. `true` when this was it.
pub fn mark_read(db: &Database, id: &str, at: &str) -> Result<bool> {
    db.with_conn(|c| Ok(c.execute("UPDATE pr_feedback_item SET agent_read_at = ?1 WHERE id = ?2 AND agent_read_at IS NULL", params![at, id])? == 1))
}

#[derive(Debug, PartialEq)]
pub enum Reported {
    Saved,
    /// A final report is already stored.
    Final,
    /// No request of this agent that it has read has this id.
    NotFound,
}

/// Store the agent's report. Only the report columns change.
pub fn report(db: &Database, route_to: &str, id: &str, state: &str, commit: Option<&str>) -> Result<Reported> {
    db.with_conn(|c| {
        let read = format!("{MINE} AND id = ?2 AND agent_read_at IS NOT NULL");
        let n = c.execute(
            &format!("UPDATE pr_feedback_item SET agent_state = ?3, agent_commit = ?4, agent_state_at = ?5 WHERE {read} AND {NOT_FINAL}"),
            params![route_to, id, state, commit, now()],
        )?;
        if n == 1 {
            return Ok(Reported::Saved);
        }
        let mine = c.query_row(&format!("SELECT 1 FROM pr_feedback_item WHERE {read}"), params![route_to, id], |_| Ok(())).optional()?;
        Ok(if mine.is_some() { Reported::Final } else { Reported::NotFound })
    })
}

pub fn set_pending_action(db: &Database, id: &str, action: &str, action_hash: &str, approval_id: &str) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            "UPDATE pr_feedback_item SET action = ?1, action_hash = ?2, approval_id = ?3, status = 'awaiting_approval', updated_at = ?4 WHERE id = ?5",
            params![action, action_hash, approval_id, now(), id],
        )?;
        Ok(())
    })
}
