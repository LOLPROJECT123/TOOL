pub mod openspec;

use anyhow::{anyhow, Result};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceMember {
    pub id: String,
    pub handle: String,
    pub display_name: String,
    pub kind: String, // "human" | "agent"
    pub role: String, // "owner" | "member" | "guest" | "agent"
    pub monthly_budget_usd: f64,
    pub can_use_shared_keys: bool,
    pub can_use_local_gpu: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelMessage {
    pub id: String,
    pub channel_id: String,
    pub sender_handle: String,
    pub sender_kind: String, // "human" | "agent"
    pub content: String,
    pub mentioned_handles: Vec<String>,
    pub cost_usd: f64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceTicket {
    pub id: String,
    pub title: String,
    pub description: String,
    pub status: String, // "todo" | "in_progress" | "review" | "done"
    pub assignee_handle: String,
    pub assignee_kind: String, // "human" | "agent"
    pub channel_id: Option<String>,
    /// Kept in the database, not sent: nothing holds a ticket to this figure.
    #[serde(default, skip_serializing)]
    pub budget_usd: f64,
    /// Kept in the database, not sent: TOOL never measured it.
    #[serde(default, skip_serializing)]
    pub spent_usd: f64,
    pub created_at: String,
    pub updated_at: String,
}

/// Extract normalized `@handle` mentions from a shared channel message (OpenAgents & Buzz style).
pub fn parse_mentions(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for token in text.split_whitespace() {
        if let Some(rest) = token.strip_prefix('@') {
            let handle: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect::<String>()
                .to_lowercase();
            if !handle.is_empty() && !found.contains(&handle) {
                found.push(handle);
            }
        }
    }
    found
}

/// The monthly limit of the member whose handle is `handle`, ignoring case,
/// read on the caller's connection so that it can be part of the caller's
/// transaction. `None`: there is no such member. A limit that cannot be read
/// is an error, never "no limit".
pub(crate) fn monthly_limit_conn(conn: &Connection, handle: &str) -> Result<Option<f64>> {
    let mut stmt = conn.prepare("SELECT monthly_budget_usd FROM workspace_members WHERE lower(handle) = lower(?1)")?;
    let mut limit: Option<f64> = None;
    for row in stmt.query_map(params![handle], |r| r.get::<_, f64>(0))? {
        let v = row?;
        // The strictest of the matches; one that is not a number stays.
        limit = Some(match limit {
            Some(seen) if !seen.is_finite() || (v.is_finite() && seen <= v) => seen,
            _ => v,
        });
    }
    Ok(limit)
}

#[derive(Clone)]
pub struct CollabStore {
    conn: Arc<Mutex<Connection>>,
}

impl CollabStore {
    pub fn open(db_path: &Path) -> Result<Self> {
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS workspace_members (
                id TEXT PRIMARY KEY,
                handle TEXT NOT NULL UNIQUE,
                display_name TEXT NOT NULL,
                kind TEXT NOT NULL,
                role TEXT NOT NULL,
                monthly_budget_usd REAL NOT NULL,
                spent_this_month_usd REAL NOT NULL,
                can_use_shared_keys INTEGER NOT NULL,
                can_use_local_gpu INTEGER NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS channel_messages (
                id TEXT PRIMARY KEY,
                channel_id TEXT NOT NULL,
                sender_handle TEXT NOT NULL,
                sender_kind TEXT NOT NULL,
                content TEXT NOT NULL,
                mentioned_handles_json TEXT NOT NULL,
                cost_usd REAL NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_ch_msg ON channel_messages(channel_id, created_at);

            CREATE TABLE IF NOT EXISTS workspace_tickets (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                description TEXT NOT NULL,
                status TEXT NOT NULL,
                assignee_handle TEXT NOT NULL,
                assignee_kind TEXT NOT NULL,
                channel_id TEXT,
                budget_usd REAL NOT NULL,
                spent_usd REAL NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );",
        )?;

        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.seed_defaults_if_empty()?;
        Ok(store)
    }

    fn seed_defaults_if_empty(&self) -> Result<()> {
        let count: i64 = {
            let conn = self.conn.lock().unwrap();
            conn.query_row("SELECT COUNT(*) FROM workspace_members", [], |r| r.get(0))?
        };
        if count > 0 {
            return Ok(());
        }

        let defaults = [
            ("you", "Workspace Owner", "human", "owner", 25.0, true, true),
            ("superbot", "SuperBot", "agent", "agent", 5.0, true, true),
            ("developer", "Developer Bot", "agent", "agent", 5.0, true, true),
            ("researcher", "Researcher Bot", "agent", "agent", 3.0, true, true),
            ("inbox", "Inbox Bot", "agent", "agent", 2.0, true, true),
        ];
        for (handle, name, kind, role, budget, keys, gpu) in defaults {
            let _ = self.add_member(handle, name, kind, role, budget, keys, gpu);
        }
        Ok(())
    }

    pub fn add_member(
        &self,
        handle: &str,
        display_name: &str,
        kind: &str,
        role: &str,
        monthly_budget_usd: f64,
        can_use_shared_keys: bool,
        can_use_local_gpu: bool,
    ) -> Result<WorkspaceMember> {
        let clean_handle = handle.trim().trim_start_matches('@').to_lowercase();
        if clean_handle.is_empty() {
            return Err(anyhow!("handle cannot be empty"));
        }
        let m = WorkspaceMember {
            id: Uuid::new_v4().to_string(),
            handle: clean_handle,
            display_name: display_name.trim().to_string(),
            kind: kind.to_string(),
            role: role.to_string(),
            monthly_budget_usd: monthly_budget_usd.max(0.0),
            can_use_shared_keys,
            can_use_local_gpu,
            created_at: Utc::now().to_rfc3339(),
        };
        let conn = self.conn.lock().unwrap();
        // `spent_this_month_usd` is not used (what was spent is read from the
        // spend ledger); the column takes no empty value.
        conn.execute(
            "INSERT INTO workspace_members (id, handle, display_name, kind, role, monthly_budget_usd, spent_this_month_usd, can_use_shared_keys, can_use_local_gpu, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, ?9)",
            params![
                m.id,
                m.handle,
                m.display_name,
                m.kind,
                m.role,
                m.monthly_budget_usd,
                if m.can_use_shared_keys { 1 } else { 0 },
                if m.can_use_local_gpu { 1 } else { 0 },
                m.created_at
            ],
        )?;
        Ok(m)
    }

    pub fn list_members(&self) -> Result<Vec<WorkspaceMember>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, handle, display_name, kind, role, monthly_budget_usd, can_use_shared_keys, can_use_local_gpu, created_at
             FROM workspace_members ORDER BY kind DESC, handle ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(WorkspaceMember {
                id: r.get(0)?,
                handle: r.get(1)?,
                display_name: r.get(2)?,
                kind: r.get(3)?,
                role: r.get(4)?,
                // One unreadable limit does not hide the list: it is NaN
                // here, which an answer shows as null.
                monthly_budget_usd: r.get::<_, f64>(5).unwrap_or(f64::NAN),
                can_use_shared_keys: r.get::<_, i64>(6)? != 0,
                can_use_local_gpu: r.get::<_, i64>(7)? != 0,
                created_at: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Set the monthly limit of the bot `bot_id`: on the member whose handle
    /// is that id (ignoring case), or on a new member with the bot's name.
    /// Looking and writing are one transaction, so two calls at once make one
    /// member. Returns the limit as stored.
    pub fn set_monthly_limit(&self, bot_id: &str, bot_name: &str, limit_usd: f64) -> Result<f64> {
        let conn = self.conn.lock().unwrap();
        let step = crate::db::begin_step(&conn)?;
        let changed = step.execute(
            "UPDATE workspace_members SET monthly_budget_usd = ?2 WHERE lower(handle) = lower(?1)",
            params![bot_id, limit_usd],
        )?;
        if changed == 0 {
            step.execute(
                "INSERT INTO workspace_members (id, handle, display_name, kind, role, monthly_budget_usd, spent_this_month_usd, can_use_shared_keys, can_use_local_gpu, created_at)
                 VALUES (?1, ?2, ?3, 'agent', 'agent', ?4, 0, 1, 1, ?5)",
                params![Uuid::new_v4().to_string(), bot_id.to_lowercase(), bot_name, limit_usd, Utc::now().to_rfc3339()],
            )?;
        }
        let stored = step.query_row(
            "SELECT monthly_budget_usd FROM workspace_members WHERE lower(handle) = lower(?1)",
            params![bot_id],
            |r| r.get(0),
        )?;
        step.commit()?;
        Ok(stored)
    }

    pub fn append_channel_message(
        &self,
        channel_id: &str,
        sender_handle: &str,
        sender_kind: &str,
        content: &str,
        cost_usd: f64,
    ) -> Result<ChannelMessage> {
        let mentioned_handles = parse_mentions(content);
        let msg = ChannelMessage {
            id: Uuid::new_v4().to_string(),
            channel_id: channel_id.to_string(),
            sender_handle: sender_handle.trim().trim_start_matches('@').to_lowercase(),
            sender_kind: sender_kind.to_string(),
            content: content.to_string(),
            mentioned_handles,
            cost_usd,
            created_at: Utc::now().to_rfc3339(),
        };
        let mentions_json = serde_json::to_string(&msg.mentioned_handles)?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO channel_messages (id, channel_id, sender_handle, sender_kind, content, mentioned_handles_json, cost_usd, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                msg.id,
                msg.channel_id,
                msg.sender_handle,
                msg.sender_kind,
                msg.content,
                mentions_json,
                msg.cost_usd,
                msg.created_at
            ],
        )?;
        Ok(msg)
    }

    pub fn list_channel_messages(&self, channel_id: &str) -> Result<Vec<ChannelMessage>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, channel_id, sender_handle, sender_kind, content, mentioned_handles_json, cost_usd, created_at
             FROM channel_messages WHERE channel_id = ?1 ORDER BY created_at ASC LIMIT 200",
        )?;
        let rows = stmt.query_map(params![channel_id], |r| {
            let m_str: String = r.get(5)?;
            let mentioned: Vec<String> = serde_json::from_str(&m_str).unwrap_or_default();
            Ok(ChannelMessage {
                id: r.get(0)?,
                channel_id: r.get(1)?,
                sender_handle: r.get(2)?,
                sender_kind: r.get(3)?,
                content: r.get(4)?,
                mentioned_handles: mentioned,
                cost_usd: r.get(6)?,
                created_at: r.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn create_ticket(
        &self,
        title: &str,
        description: &str,
        assignee_handle: &str,
        assignee_kind: &str,
        channel_id: Option<String>,
        budget_usd: f64,
    ) -> Result<WorkspaceTicket> {
        let now = Utc::now().to_rfc3339();
        let ticket = WorkspaceTicket {
            id: format!("TKT-{}", &Uuid::new_v4().to_string()[..6].to_uppercase()),
            title: title.trim().to_string(),
            description: description.trim().to_string(),
            status: "todo".into(),
            assignee_handle: assignee_handle.trim().trim_start_matches('@').to_lowercase(),
            assignee_kind: assignee_kind.to_string(),
            channel_id,
            budget_usd: budget_usd.max(0.0),
            spent_usd: 0.0,
            created_at: now.clone(),
            updated_at: now,
        };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO workspace_tickets (id, title, description, status, assignee_handle, assignee_kind, channel_id, budget_usd, spent_usd, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                ticket.id,
                ticket.title,
                ticket.description,
                ticket.status,
                ticket.assignee_handle,
                ticket.assignee_kind,
                ticket.channel_id,
                ticket.budget_usd,
                ticket.spent_usd,
                ticket.created_at,
                ticket.updated_at
            ],
        )?;
        Ok(ticket)
    }

    pub fn list_tickets(&self) -> Result<Vec<WorkspaceTicket>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, title, description, status, assignee_handle, assignee_kind, channel_id, budget_usd, spent_usd, created_at, updated_at
             FROM workspace_tickets ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(WorkspaceTicket {
                id: r.get(0)?,
                title: r.get(1)?,
                description: r.get(2)?,
                status: r.get(3)?,
                assignee_handle: r.get(4)?,
                assignee_kind: r.get(5)?,
                channel_id: r.get(6)?,
                budget_usd: r.get(7)?,
                spent_usd: r.get(8)?,
                created_at: r.get(9)?,
                updated_at: r.get(10)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn update_ticket(
        &self,
        ticket_id: &str,
        status: Option<&str>,
        assignee_handle: Option<&str>,
    ) -> Result<WorkspaceTicket> {
        let mut t = self
            .list_tickets()?
            .into_iter()
            .find(|x| x.id == ticket_id)
            .ok_or_else(|| anyhow!("Ticket '{}' not found", ticket_id))?;

        if let Some(st) = status {
            if !matches!(st, "todo" | "in_progress" | "review" | "done") {
                return Err(anyhow!("Invalid ticket status '{}'", st));
            }
            t.status = st.to_string();
        }
        if let Some(a) = assignee_handle {
            t.assignee_handle = a.trim().trim_start_matches('@').to_lowercase();
        }
        t.updated_at = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE workspace_tickets SET status=?1, assignee_handle=?2, updated_at=?3 WHERE id=?4",
            params![t.status, t.assignee_handle, t.updated_at, t.id],
        )?;
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_members_monthly_limit_is_found_by_handle_in_any_case() {
        let dir = tempfile::tempdir().unwrap();
        let store = CollabStore::open(&dir.path().join("collab.db")).unwrap();
        store.add_member("Alex", "Alex", "human", "member", 2.00, true, true).unwrap();
        let limit = |handle: &str| monthly_limit_conn(&store.conn.lock().unwrap(), handle);
        assert_eq!(limit("ALEX").unwrap(), Some(2.00));
        assert_eq!(limit("nobody").unwrap(), None);
        store.conn.lock().unwrap().execute("UPDATE workspace_members SET monthly_budget_usd = 'lots'", []).unwrap();
        assert!(limit("alex").is_err());
        let listed = store.list_members().unwrap();
        assert!(listed.iter().all(|m| m.monthly_budget_usd.is_nan()), "the list is still read");
    }

    #[test]
    fn mention_parser_extracts_unique_bot_handles() {
        let m = parse_mentions("Hey @Developer and @Researcher, can @developer check the diff?");
        assert_eq!(m, vec!["developer".to_string(), "researcher".to_string()]);
    }

    #[test]
    fn ticket_board_tracks_status_and_reassignment_and_sends_no_money_figures() {
        let db = std::env::temp_dir().join(format!("harness_collab_tkt_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let store = CollabStore::open(&db).unwrap();

        let t = store
            .create_ticket("Ship mobile build", "Verify Android APK", "developer", "agent", None, 1.0)
            .unwrap();
        assert_eq!(t.status, "todo");

        // A figure an older version stored stays in the database through an edit.
        store.conn.lock().unwrap().execute("UPDATE workspace_tickets SET spent_usd = 0.042", []).unwrap();
        let updated = store.update_ticket(&t.id, Some("review"), Some("you")).unwrap();
        assert_eq!(updated.status, "review");
        assert_eq!(updated.assignee_handle, "you");
        let kept = store.list_tickets().unwrap().remove(0);
        assert_eq!((kept.budget_usd, kept.spent_usd), (1.0, 0.042));
        let sent = serde_json::to_value(&kept).unwrap();
        assert!(sent.get("budget_usd").is_none() && sent.get("spent_usd").is_none(), "{sent}");
        let _ = std::fs::remove_file(&db);
    }
}
