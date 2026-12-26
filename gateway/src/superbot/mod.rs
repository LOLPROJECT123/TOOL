use anyhow::{anyhow, Result};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

pub const AVATAR_SHAPES: &[&str] = &[
    "waddle", "drop", "cloud", "bean", "onigiri", "cube",
    "sprout", "owl", "dome", "hex", "pixel", "orb",
];

pub const AVATAR_COLORS: &[&str] = &[
    "#1a73e8", "#10a37f", "#8e44ad", "#e67e22", "#e74c3c",
    "#00acc1", "#f39c12", "#2ecc71", "#ec407a", "#5c6bc0", "#455a64",
];

/// The model built into the gateway: it runs on this computer and costs
/// nothing. A bot gets it unless a request names another one.
const BUILTIN_PROVIDER: &str = "local_builtin";
const BUILTIN_MODEL: &str = "qwen3-4b-local";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotProfile {
    pub id: String,
    pub name: String,
    pub job: String,
    pub avatar_shape: String,
    pub avatar_color: String,
    pub harness_adapter: String, // "native_gateway" | "claude_code" | "codex_cli" | "pi_agent" | "grok_build" | "hermes_agent"
    pub provider: String,
    pub model: String,
    pub status: String, // "idle" | "working" | "blocked" | "done"
    pub is_main: bool,
    pub screen_enabled: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotMessage {
    pub id: String,
    pub bot_id: String,
    pub sender: String, // "user" | "bot" | "handoff"
    pub sender_label: String,
    pub content: String,
    pub delegated_to: Option<String>,
    pub model_used: Option<String>,
    pub cost_usd: Option<f64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotMemoryEntry {
    pub id: String,
    pub bot_id: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotRoutine {
    pub id: String,
    pub bot_id: String,
    pub name: String,
    pub cron_expr: String,
    pub prompt: String,
    pub enabled: bool,
    pub last_run_at: Option<String>,
    pub created_at: String,
}

#[derive(Clone)]
pub struct SuperBotStore {
    conn: Arc<Mutex<Connection>>,
    /// Scoped, redacted memory (#52). `superbot_memories` is legacy: it is
    /// copied (redacted) into the new store on open, never modified, and no
    /// longer written.
    memory: crate::memory::MemoryStore,
}

impl SuperBotStore {
    pub fn open(db_path: &Path) -> Result<Self> {
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS superbot_bots (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                job TEXT NOT NULL,
                avatar_shape TEXT NOT NULL,
                avatar_color TEXT NOT NULL,
                harness_adapter TEXT NOT NULL,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                status TEXT NOT NULL,
                is_main INTEGER NOT NULL,
                screen_enabled INTEGER NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS superbot_messages (
                id TEXT PRIMARY KEY,
                bot_id TEXT NOT NULL,
                sender TEXT NOT NULL,
                sender_label TEXT NOT NULL,
                content TEXT NOT NULL,
                delegated_to TEXT,
                model_used TEXT,
                cost_usd REAL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_sb_msg_bot ON superbot_messages(bot_id, created_at);

            CREATE TABLE IF NOT EXISTS superbot_memories (
                id TEXT PRIMARY KEY,
                bot_id TEXT NOT NULL,
                content TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS superbot_routines (
                id TEXT PRIMARY KEY,
                bot_id TEXT NOT NULL,
                name TEXT NOT NULL,
                cron_expr TEXT NOT NULL,
                prompt TEXT NOT NULL,
                enabled INTEGER NOT NULL,
                last_run_at TEXT,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS superbot_channels (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                topic TEXT NOT NULL,
                owner_bot_id TEXT NOT NULL,
                member_bot_ids_json TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS superbot_queue (
                id TEXT PRIMARY KEY,
                bot_id TEXT NOT NULL,
                content TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_sb_queue_bot ON superbot_queue(bot_id, created_at);",
        )?;

        let memory = crate::memory::MemoryStore::open(db_path)?;
        memory.backfill_bot_memories()?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            memory,
        };
        store.seed_defaults_if_empty()?;
        Ok(store)
    }

    fn seed_defaults_if_empty(&self) -> Result<()> {
        let count: i64 = {
            let conn = self.conn.lock().unwrap();
            conn.query_row("SELECT COUNT(*) FROM superbot_bots", [], |r| r.get(0))?
        };
        if count > 0 {
            return Ok(());
        }

        let now = Utc::now().to_rfc3339();
        let defaults = vec![
            BotProfile {
                id: "superbot".into(),
                name: "SuperBot".into(),
                job: "Main coordinator Bot — delegates work to specialist Bots and reports back cleanly.".into(),
                avatar_shape: "orb".into(),
                avatar_color: "#1a73e8".into(),
                harness_adapter: "native_gateway".into(),
                provider: BUILTIN_PROVIDER.into(),
                model: BUILTIN_MODEL.into(),
                status: "idle".into(),
                is_main: true,
                screen_enabled: true,
                created_at: now.clone(),
            },
            BotProfile {
                id: "developer".into(),
                name: "Developer".into(),
                job: "Writes code in isolated git worktrees, runs Hashline edits, and verifies tests.".into(),
                avatar_shape: "cube".into(),
                avatar_color: "#10a37f".into(),
                harness_adapter: "codex_cli".into(),
                provider: BUILTIN_PROVIDER.into(),
                model: BUILTIN_MODEL.into(),
                status: "idle".into(),
                is_main: false,
                screen_enabled: true,
                created_at: now.clone(),
            },
            BotProfile {
                id: "researcher".into(),
                name: "Researcher".into(),
                job: "Deep web & repo research, pricing comparisons, and concise plain-English briefs.".into(),
                avatar_shape: "owl".into(),
                avatar_color: "#8e44ad".into(),
                harness_adapter: "pi_agent".into(),
                provider: BUILTIN_PROVIDER.into(),
                model: BUILTIN_MODEL.into(),
                status: "idle".into(),
                is_main: false,
                screen_enabled: true,
                created_at: now.clone(),
            },
            BotProfile {
                id: "inbox".into(),
                name: "Inbox".into(),
                job: "Triages messages, drafts replies, and waits for your approval before sending.".into(),
                avatar_shape: "cloud".into(),
                avatar_color: "#e67e22".into(),
                harness_adapter: "hermes_agent".into(),
                provider: BUILTIN_PROVIDER.into(),
                model: BUILTIN_MODEL.into(),
                status: "idle".into(),
                is_main: false,
                screen_enabled: false,
                created_at: now.clone(),
            },
        ];

        for b in &defaults {
            self.insert_bot(b)?;
        }

        // Seed helpful initial welcome message, memory, and routine
        self.append_message(
            "superbot",
            "bot",
            "SuperBot",
            "Hi! I'm **SuperBot**, your main coordinator. Message me like a teammate—I can answer you directly, and you can hand work to another bot with the Hand off buttons. Click my name above anytime to inspect my memory, routines or model.",
            None,
            Some(BUILTIN_MODEL),
            Some(0.0),
        )?;
        self.add_memory("superbot", "Always present results in clear, easy-to-understand plain English like Gemini.")?;
        self.add_memory("developer", "Prefer Hashline edits inside isolated git worktrees and verify with tests before reporting done.")?;
        self.add_routine(
            "inbox",
            "Morning Priority Digest",
            "0 9 * * 1-5",
            "Summarize unread messages and draft top 3 replies without sending.",
        )?;
        Ok(())
    }

    pub fn insert_bot(&self, b: &BotProfile) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO superbot_bots (id, name, job, avatar_shape, avatar_color, harness_adapter, provider, model, status, is_main, screen_enabled, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                b.id,
                b.name,
                b.job,
                b.avatar_shape,
                b.avatar_color,
                b.harness_adapter,
                b.provider,
                b.model,
                b.status,
                if b.is_main { 1 } else { 0 },
                if b.screen_enabled { 1 } else { 0 },
                b.created_at
            ],
        )?;
        Ok(())
    }

    pub fn create_bot(
        &self,
        name: &str,
        job: &str,
        avatar_shape: Option<&str>,
        avatar_color: Option<&str>,
        harness_adapter: Option<&str>,
        provider: Option<&str>,
        model: Option<&str>,
        screen_enabled: Option<bool>,
    ) -> Result<BotProfile> {
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err(anyhow!("Bot name cannot be empty"));
        }
        // Without a model the bot gets the built-in one, whatever provider is
        // named. A model is never given a provider the request did not name.
        // A blank value names nothing.
        let named = |value: &&str| !value.trim().is_empty();
        let (provider, model) = match (provider.filter(named), model.filter(named)) {
            (_, None) => (BUILTIN_PROVIDER, BUILTIN_MODEL),
            (Some(provider), Some(model)) => (provider, model),
            (None, Some(_)) => return Err(anyhow!("Name the provider of the model too")),
        };
        let slug: String = clean_name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let id = format!("{}-{}", slug.trim_matches('-'), &Uuid::new_v4().to_string()[..6]);
        let bot = BotProfile {
            id,
            name: clean_name.to_string(),
            job: job.trim().to_string(),
            avatar_shape: avatar_shape.unwrap_or("waddle").to_string(),
            avatar_color: avatar_color.unwrap_or("#1a73e8").to_string(),
            harness_adapter: harness_adapter.unwrap_or("native_gateway").to_string(),
            provider: provider.to_string(),
            model: model.to_string(),
            status: "idle".to_string(),
            is_main: false,
            screen_enabled: screen_enabled.unwrap_or(true),
            created_at: Utc::now().to_rfc3339(),
        };
        self.insert_bot(&bot)?;
        self.append_message(
            &bot.id,
            "bot",
            &bot.name,
            &format!("Hi! I'm **{}**. My job: {}. Ready when you are!", bot.name, bot.job),
            None,
            Some(&bot.model),
            Some(0.0),
        )?;
        Ok(bot)
    }

    pub fn list_bots(&self) -> Result<Vec<BotProfile>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, job, avatar_shape, avatar_color, harness_adapter, provider, model, status, is_main, screen_enabled, created_at
             FROM superbot_bots ORDER BY is_main DESC, created_at ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(BotProfile {
                id: r.get(0)?,
                name: r.get(1)?,
                job: r.get(2)?,
                avatar_shape: r.get(3)?,
                avatar_color: r.get(4)?,
                harness_adapter: r.get(5)?,
                provider: r.get(6)?,
                model: r.get(7)?,
                status: r.get(8)?,
                is_main: r.get::<_, i64>(9)? != 0,
                screen_enabled: r.get::<_, i64>(10)? != 0,
                created_at: r.get(11)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get_bot(&self, bot_id: &str) -> Result<Option<BotProfile>> {
        let bots = self.list_bots()?;
        Ok(bots.into_iter().find(|b| b.id == bot_id))
    }

    pub fn update_bot_config(
        &self,
        bot_id: &str,
        provider: Option<&str>,
        model: Option<&str>,
        harness_adapter: Option<&str>,
        screen_enabled: Option<bool>,
        status: Option<&str>,
    ) -> Result<BotProfile> {
        let mut bot = self
            .get_bot(bot_id)?
            .ok_or_else(|| anyhow!("Bot '{}' not found", bot_id))?;
        if let Some(p) = provider {
            bot.provider = p.to_string();
        }
        if let Some(m) = model {
            bot.model = m.to_string();
        }
        if let Some(h) = harness_adapter {
            bot.harness_adapter = h.to_string();
        }
        if let Some(s) = screen_enabled {
            bot.screen_enabled = s;
        }
        if let Some(st) = status {
            bot.status = st.to_string();
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE superbot_bots SET provider=?1, model=?2, harness_adapter=?3, screen_enabled=?4, status=?5 WHERE id=?6",
            params![
                bot.provider,
                bot.model,
                bot.harness_adapter,
                if bot.screen_enabled { 1 } else { 0 },
                bot.status,
                bot.id
            ],
        )?;
        Ok(bot)
    }

    pub fn append_message(
        &self,
        bot_id: &str,
        sender: &str,
        sender_label: &str,
        content: &str,
        delegated_to: Option<&str>,
        model_used: Option<&str>,
        cost_usd: Option<f64>,
    ) -> Result<BotMessage> {
        let msg = BotMessage {
            id: Uuid::new_v4().to_string(),
            bot_id: bot_id.to_string(),
            sender: sender.to_string(),
            sender_label: sender_label.to_string(),
            content: content.to_string(),
            delegated_to: delegated_to.map(|s| s.to_string()),
            model_used: model_used.map(|s| s.to_string()),
            cost_usd,
            created_at: Utc::now().to_rfc3339(),
        };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO superbot_messages (id, bot_id, sender, sender_label, content, delegated_to, model_used, cost_usd, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                msg.id,
                msg.bot_id,
                msg.sender,
                msg.sender_label,
                msg.content,
                msg.delegated_to,
                msg.model_used,
                msg.cost_usd,
                msg.created_at
            ],
        )?;
        Ok(msg)
    }

    pub fn list_messages(&self, bot_id: &str) -> Result<Vec<BotMessage>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, bot_id, sender, sender_label, content, delegated_to, model_used, cost_usd, created_at
             FROM superbot_messages WHERE bot_id = ?1 ORDER BY created_at ASC LIMIT 200",
        )?;
        let rows = stmt.query_map(params![bot_id], |r| {
            Ok(BotMessage {
                id: r.get(0)?,
                bot_id: r.get(1)?,
                sender: r.get(2)?,
                sender_label: r.get(3)?,
                content: r.get(4)?,
                delegated_to: r.get(5)?,
                model_used: r.get(6)?,
                cost_usd: r.get(7)?,
                created_at: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn add_memory(&self, bot_id: &str, content: &str) -> Result<BotMemoryEntry> {
        let scope = crate::memory::MemoryScope::Bot(bot_id.to_string());
        let item = self
            .memory
            .remember(crate::memory::NewMemory::note(scope, content.trim()))?;
        Ok(BotMemoryEntry {
            id: item.id,
            bot_id: bot_id.to_string(),
            content: item.content,
            created_at: item.created_at,
        })
    }

    /// This bot's notes only (newest first). An invalid bot id is an error,
    /// not an empty or wider read.
    pub fn list_memories(&self, bot_id: &str) -> Result<Vec<BotMemoryEntry>> {
        let allow = crate::memory::ReadAllowList::only(crate::memory::MemoryScope::Bot(
            bot_id.to_string(),
        ))?;
        Ok(self
            .memory
            .list(&allow, 10_000)?
            .into_iter()
            .map(|item| BotMemoryEntry {
                id: item.id,
                bot_id: bot_id.to_string(),
                content: item.content,
                created_at: item.created_at,
            })
            .collect())
    }

    pub fn add_routine(
        &self,
        bot_id: &str,
        name: &str,
        cron_expr: &str,
        prompt: &str,
    ) -> Result<BotRoutine> {
        let routine = BotRoutine {
            id: Uuid::new_v4().to_string(),
            bot_id: bot_id.to_string(),
            name: name.trim().to_string(),
            cron_expr: cron_expr.trim().to_string(),
            prompt: prompt.trim().to_string(),
            enabled: true,
            last_run_at: None,
            created_at: Utc::now().to_rfc3339(),
        };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO superbot_routines (id, bot_id, name, cron_expr, prompt, enabled, last_run_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                routine.id,
                routine.bot_id,
                routine.name,
                routine.cron_expr,
                routine.prompt,
                1,
                routine.last_run_at,
                routine.created_at
            ],
        )?;
        Ok(routine)
    }

    pub fn list_routines(&self, bot_id: &str) -> Result<Vec<BotRoutine>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, bot_id, name, cron_expr, prompt, enabled, last_run_at, created_at
             FROM superbot_routines WHERE bot_id = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![bot_id], |r| {
            Ok(BotRoutine {
                id: r.get(0)?,
                bot_id: r.get(1)?,
                name: r.get(2)?,
                cron_expr: r.get(3)?,
                prompt: r.get(4)?,
                enabled: r.get::<_, i64>(5)? != 0,
                last_run_at: r.get(6)?,
                created_at: r.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn delete_routine(&self, routine_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM superbot_routines WHERE id = ?1", params![routine_id])?;
        Ok(())
    }

    // ---------- OpenBot: Shared Channels (1 Task Owner + Pause/Resume/Reassign/Archive) ----------

    pub fn create_channel(
        &self,
        name: &str,
        topic: &str,
        owner_bot_id: &str,
        member_bot_ids: Vec<String>,
    ) -> Result<SharedChannel> {
        let ch = SharedChannel {
            id: format!("ch-{}", &Uuid::new_v4().to_string()[..8]),
            name: name.trim().to_string(),
            topic: topic.trim().to_string(),
            owner_bot_id: owner_bot_id.to_string(),
            member_bot_ids,
            status: "active".into(),
            created_at: Utc::now().to_rfc3339(),
        };
        let members_json = serde_json::to_string(&ch.member_bot_ids)?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO superbot_channels (id, name, topic, owner_bot_id, member_bot_ids_json, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![ch.id, ch.name, ch.topic, ch.owner_bot_id, members_json, ch.status, ch.created_at],
        )?;
        Ok(ch)
    }

    pub fn list_channels(&self) -> Result<Vec<SharedChannel>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, topic, owner_bot_id, member_bot_ids_json, status, created_at
             FROM superbot_channels ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let m_str: String = r.get(4)?;
            let members: Vec<String> = serde_json::from_str(&m_str).unwrap_or_default();
            Ok(SharedChannel {
                id: r.get(0)?,
                name: r.get(1)?,
                topic: r.get(2)?,
                owner_bot_id: r.get(3)?,
                member_bot_ids: members,
                status: r.get(5)?,
                created_at: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn control_channel(
        &self,
        channel_id: &str,
        action: &str,
        new_owner_bot_id: Option<&str>,
    ) -> Result<SharedChannel> {
        let conn = self.conn.lock().unwrap();
        match action {
            "pause" | "stop" => {
                conn.execute(
                    "UPDATE superbot_channels SET status = 'paused' WHERE id = ?1",
                    params![channel_id],
                )?;
            }
            "resume" | "restore" => {
                conn.execute(
                    "UPDATE superbot_channels SET status = 'active' WHERE id = ?1",
                    params![channel_id],
                )?;
            }
            "archive" => {
                conn.execute(
                    "UPDATE superbot_channels SET status = 'archived' WHERE id = ?1",
                    params![channel_id],
                )?;
            }
            "reassign" => {
                let owner = new_owner_bot_id
                    .ok_or_else(|| anyhow!("reassign requires new_owner_bot_id"))?;
                conn.execute(
                    "UPDATE superbot_channels SET owner_bot_id = ?1 WHERE id = ?2",
                    params![owner, channel_id],
                )?;
            }
            other => return Err(anyhow!("Unsupported channel action '{}'", other)),
        }
        drop(conn);
        self.list_channels()?
            .into_iter()
            .find(|c| c.id == channel_id)
            .ok_or_else(|| anyhow!("Channel '{}' not found", channel_id))
    }

    // ---------- OpenBot: Crash-Safe FIFO Message Queue per Bot ----------

    pub fn enqueue_message(&self, bot_id: &str, content: &str) -> Result<QueuedMessage> {
        let item = QueuedMessage {
            id: Uuid::new_v4().to_string(),
            bot_id: bot_id.to_string(),
            content: content.trim().to_string(),
            status: "queued".into(),
            created_at: Utc::now().to_rfc3339(),
        };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO superbot_queue (id, bot_id, content, status, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![item.id, item.bot_id, item.content, item.status, item.created_at],
        )?;
        Ok(item)
    }

    pub fn list_queue(&self, bot_id: &str) -> Result<Vec<QueuedMessage>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, bot_id, content, status, created_at FROM superbot_queue WHERE bot_id = ?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![bot_id], |r| {
            Ok(QueuedMessage {
                id: r.get(0)?,
                bot_id: r.get(1)?,
                content: r.get(2)?,
                status: r.get(3)?,
                created_at: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn control_queue(&self, bot_id: &str, action: &str, item_id: Option<&str>) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let affected = match action {
            "pause" => conn.execute(
                "UPDATE superbot_queue SET status = 'paused' WHERE bot_id = ?1 AND status = 'queued'",
                params![bot_id],
            )?,
            "resume" => conn.execute(
                "UPDATE superbot_queue SET status = 'queued' WHERE bot_id = ?1 AND status = 'paused'",
                params![bot_id],
            )?,
            "cancel" => {
                if let Some(iid) = item_id {
                    conn.execute(
                        "UPDATE superbot_queue SET status = 'canceled' WHERE id = ?1 AND bot_id = ?2",
                        params![iid, bot_id],
                    )?
                } else {
                    conn.execute(
                        "UPDATE superbot_queue SET status = 'canceled' WHERE bot_id = ?1 AND status IN ('queued','paused')",
                        params![bot_id],
                    )?
                }
            }
            other => return Err(anyhow!("Unsupported queue action '{}'", other)),
        };
        Ok(affected)
    }

    // ---------- OpenBot: Secret-Scrubbed Portable Team Export ----------

    pub fn export_portable_bundle(&self) -> Result<serde_json::Value> {
        let bots = self.list_bots()?;
        let channels = self.list_channels()?;
        let mut exported_bots = Vec::new();
        for b in bots {
            let mems: Vec<String> = self
                .list_memories(&b.id)?
                .into_iter()
                .map(|m| scrub_secrets(&m.content))
                .collect();
            let routines: Vec<serde_json::Value> = self
                .list_routines(&b.id)?
                .into_iter()
                .map(|r| {
                    serde_json::json!({
                        "name": r.name,
                        "schedule": r.cron_expr,
                        "instruction": scrub_secrets(&r.prompt),
                        "active": r.enabled
                    })
                })
                .collect();
            exported_bots.push(serde_json::json!({
                "key": b.id,
                "name": b.name,
                "role": scrub_secrets(&b.job),
                "avatar_shape": b.avatar_shape,
                "avatar_color": b.avatar_color,
                "harness_adapter": b.harness_adapter,
                "model": b.model,
                "memories": mems,
                "routines": routines
            }));
        }
        Ok(serde_json::json!({
            "format": "harness-openbot-team-export",
            "version": 1,
            "secrets_scrubbed": true,
            "exported_at": Utc::now().to_rfc3339(),
            "agents": exported_bots,
            "channels": channels
        }))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedChannel {
    pub id: String,
    pub name: String,
    pub topic: String,
    pub owner_bot_id: String,
    pub member_bot_ids: Vec<String>,
    pub status: String, // "active" | "paused" | "archived"
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub id: String,
    pub bot_id: String,
    pub content: String,
    pub status: String, // "queued" | "paused" | "canceled" | "completed"
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemePalette {
    pub id: String,
    pub name: String,
    pub appearance: String, // "light" | "dark"
    pub colors: serde_json::Value,
    pub source: String,
}

/// Scrub common API keys / tokens from exported agent memory & prompts (OpenBot export safety rule).
pub fn scrub_secrets(input: &str) -> String {
    let mut out = input.to_string();
    for prefix in ["sk-or-v1-", "sk-ant-", "sk-proj-", "sk-", "AIzaSy", "ghp_", "gho_"] {
        while let Some(pos) = out.find(prefix) {
            let end = out[pos..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == ',')
                .map(|off| pos + off)
                .unwrap_or(out.len());
            out.replace_range(pos..end, "[REDACTED_SECRET]");
        }
    }
    out
}

/// OpenBot-inspired hot-reloadable JSON theme palettes (built-ins + ~/.config/harness/themes/*.json).
pub fn load_theme_palettes() -> Vec<ThemePalette> {
    let mut palettes = vec![
        ThemePalette {
            id: "gemini-light".into(),
            name: "Gemini Light".into(),
            appearance: "light".into(),
            colors: serde_json::json!({
                "canvas": "#ffffff", "surface": "#f0f4f9", "text": "#1f1f1f",
                "textMuted": "#5f6368", "border": "#e3e7ed", "accent": "#1a73e8"
            }),
            source: "builtin".into(),
        },
        ThemePalette {
            id: "gemini-dark".into(),
            name: "Gemini Dark".into(),
            appearance: "dark".into(),
            colors: serde_json::json!({
                "canvas": "#131314", "surface": "#1e1f20", "text": "#e3e3e3",
                "textMuted": "#9aa0a6", "border": "#333537", "accent": "#8ab4f8"
            }),
            source: "builtin".into(),
        },
        ThemePalette {
            id: "omarchy-night".into(),
            name: "Omarchy Night".into(),
            appearance: "dark".into(),
            colors: serde_json::json!({
                "canvas": "#1a1b26", "surface": "#24283b", "text": "#a9b1d6",
                "textMuted": "#565f89", "border": "#414868", "accent": "#7aa2f7"
            }),
            source: "builtin".into(),
        },
    ];

    if let Ok(home) = std::env::var("HOME") {
        let dir = std::path::PathBuf::from(home).join(".config/harness/themes");
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|s| s.to_str()) == Some("json") {
                    if let Ok(raw) = std::fs::read_to_string(&p) {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                            let id = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
                            let name = val.get("name").and_then(|v| v.as_str()).unwrap_or(&id).to_string();
                            let appearance = val.get("appearance").and_then(|v| v.as_str()).unwrap_or("dark").to_string();
                            if let Some(colors) = val.get("colors") {
                                palettes.push(ThemePalette {
                                    id,
                                    name,
                                    appearance,
                                    colors: colors.clone(),
                                    source: p.to_string_lossy().to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    palettes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn superbot_seeds_team_creates_bot_memory_and_routines() {
        let db_file = std::env::temp_dir().join(format!("harness_superbot_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_file);
        let store = SuperBotStore::open(&db_file).unwrap();

        let bots = store.list_bots().unwrap();
        assert_eq!(bots.len(), 4);
        assert!(bots[0].is_main);
        assert_eq!(bots[0].id, "superbot");

        let custom = store
            .create_bot(
                "QA Scout",
                "Runs regression checks",
                Some("sprout"),
                Some("#2ecc71"),
                Some("pi_agent"),
                Some("gemini"),
                Some("gemini-3.5-flash-lite"),
                Some(true),
            )
            .unwrap();
        assert_eq!(custom.avatar_shape, "sprout");

        store.add_memory(&custom.id, "Always check mobile viewport width 390px").unwrap();
        assert_eq!(store.list_memories(&custom.id).unwrap().len(), 1);

        let rt = store
            .add_routine(&custom.id, "Nightly UI Check", "0 2 * * *", "Run smoke tests")
            .unwrap();
        assert_eq!(store.list_routines(&custom.id).unwrap().len(), 1);
        store.delete_routine(&rt.id).unwrap();
        assert_eq!(store.list_routines(&custom.id).unwrap().len(), 0);

        let _ = std::fs::remove_file(&db_file);
    }

    fn pair(bot: &BotProfile) -> (&str, &str) {
        (&bot.provider, &bot.model)
    }

    fn make(store: &SuperBotStore, provider: Option<&str>, model: Option<&str>) -> Result<BotProfile> {
        store.create_bot("Helper", "Helps", None, None, None, provider, model, None)
    }

    #[test]
    fn a_new_bot_without_a_model_gets_the_built_in_one() {
        let dir = tempfile::tempdir().unwrap();
        let store = SuperBotStore::open(&dir.path().join("bots.db")).unwrap();
        for provider in [None, Some("openrouter")] {
            let made = make(&store, provider, None).unwrap();
            assert_eq!(pair(&made), ("local_builtin", "qwen3-4b-local"));
            let stored = store.get_bot(&made.id).unwrap().unwrap();
            assert_eq!(pair(&stored), ("local_builtin", "qwen3-4b-local"));
        }
    }

    #[test]
    fn a_blank_provider_or_model_names_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = SuperBotStore::open(&dir.path().join("bots.db")).unwrap();
        for (provider, model) in [(Some(""), Some(" ")), (Some("openrouter"), Some("")), (Some("  "), None)] {
            let made = make(&store, provider, model).unwrap();
            assert_eq!(pair(&made), ("local_builtin", "qwen3-4b-local"), "{provider:?} {model:?}");
        }
        assert!(make(&store, Some(" "), Some("openai/gpt-4.1")).is_err());
    }

    #[test]
    fn a_new_bot_keeps_the_model_the_request_names() {
        let dir = tempfile::tempdir().unwrap();
        let store = SuperBotStore::open(&dir.path().join("bots.db")).unwrap();
        let made = make(&store, Some("openrouter"), Some("openai/gpt-4.1")).unwrap();
        assert_eq!(pair(&store.get_bot(&made.id).unwrap().unwrap()), ("openrouter", "openai/gpt-4.1"));
        let before = store.list_bots().unwrap().len();
        assert!(make(&store, None, Some("openai/gpt-4.1")).is_err());
        assert_eq!(store.list_bots().unwrap().len(), before);
    }

    #[test]
    fn the_first_bots_of_a_fresh_install_use_the_built_in_model() {
        let dir = tempfile::tempdir().unwrap();
        let store = SuperBotStore::open(&dir.path().join("bots.db")).unwrap();
        let bots = store.list_bots().unwrap();
        assert_eq!(bots.len(), 4);
        for bot in &bots {
            assert_eq!(pair(bot), ("local_builtin", "qwen3-4b-local"), "{}", bot.id);
        }
        let greeting = &store.list_messages("superbot").unwrap()[0];
        assert_eq!(greeting.model_used.as_deref(), Some("qwen3-4b-local"));
    }

    #[test]
    fn opening_again_leaves_stored_models_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bots.db");
        let paid = [
            ("superbot", "gemini", "gemini-3.5-flash-lite"),
            ("developer", "openrouter", "openai/gpt-4.1"),
            ("researcher", "gemini", "gemini-3.5-flash-lite"),
            ("inbox", "openrouter", "anthropic/claude-sonnet-5"),
        ];
        let store = SuperBotStore::open(&path).unwrap();
        for (id, provider, model) in paid {
            store.update_bot_config(id, Some(provider), Some(model), None, None, None).unwrap();
        }
        drop(store);
        let store = SuperBotStore::open(&path).unwrap();
        assert_eq!(store.list_bots().unwrap().len(), paid.len());
        for (id, provider, model) in paid {
            assert_eq!(pair(&store.get_bot(id).unwrap().unwrap()), (provider, model), "{id}");
        }
    }

    /// A new store's welcome message names only what the page has.
    #[test]
    fn the_welcome_message_names_no_screen() {
        let dir = tempfile::tempdir().unwrap();
        let store = SuperBotStore::open(&dir.path().join("bots.db")).unwrap();
        let said = store.list_messages("superbot").unwrap().remove(0).content;
        assert!(said.ends_with("inspect my memory, routines or model."), "{said}");
        assert!(!said.contains("screen"), "{said}");
        assert!(said.contains("I can answer you directly, and you can hand work to another bot with the Hand off buttons."), "{said}");
    }

    /// The page names no harness adapter and no screen setting. An edit keeps the
    /// stored ones.
    #[test]
    fn an_edit_without_a_harness_adapter_or_screen_setting_keeps_the_stored_ones() {
        let dir = tempfile::tempdir().unwrap();
        let store = SuperBotStore::open(&dir.path().join("bots.db")).unwrap();
        let made = make(&store, None, None).unwrap();
        assert_eq!(made.harness_adapter, "native_gateway");
        let stored = || {
            let bot = store.get_bot("developer").unwrap().unwrap();
            (bot.harness_adapter, bot.screen_enabled)
        };
        // As preset, then with the setting off: neither edit names either one.
        store.update_bot_config("developer", None, None, None, None, Some("idle")).unwrap();
        assert_eq!(stored(), ("codex_cli".to_string(), true));
        store.update_bot_config("developer", None, None, None, Some(false), None).unwrap();
        store.update_bot_config("developer", None, None, None, None, Some("idle")).unwrap();
        assert_eq!(stored(), ("codex_cli".to_string(), false));
    }

    #[test]
    fn openbot_shared_channel_controls_and_fifo_queue() {
        let db_file = std::env::temp_dir().join(format!("harness_openbot_ch_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_file);
        let store = SuperBotStore::open(&db_file).unwrap();

        let ch = store
            .create_channel("Launch Plan", "Coordinate Friday release", "superbot", vec!["superbot".into(), "developer".into()])
            .unwrap();
        assert_eq!(ch.owner_bot_id, "superbot");
        let paused = store.control_channel(&ch.id, "pause", None).unwrap();
        assert_eq!(paused.status, "paused");
        let reassigned = store.control_channel(&ch.id, "reassign", Some("developer")).unwrap();
        assert_eq!(reassigned.owner_bot_id, "developer");

        let q1 = store.enqueue_message("developer", "Run cargo test").unwrap();
        let _q2 = store.enqueue_message("developer", "Build release APK").unwrap();
        assert_eq!(store.list_queue("developer").unwrap().len(), 2);
        assert_eq!(store.control_queue("developer", "pause", None).unwrap(), 2);
        assert_eq!(store.control_queue("developer", "cancel", Some(&q1.id)).unwrap(), 1);

        let _ = std::fs::remove_file(&db_file);
    }

    #[test]
    fn openbot_export_scrubs_secrets() {
        let scrubbed = scrub_secrets("Use key sk-or-v1-abc123456 and AIzaSySecretToken99 please");
        assert!(!scrubbed.contains("sk-or-v1-abc123456"));
        assert!(!scrubbed.contains("AIzaSySecretToken99"));
        assert!(scrubbed.contains("[REDACTED_SECRET]"));
    }
}
