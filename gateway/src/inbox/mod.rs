//! Needs-you Inbox (issue #54):
//! Persistent SQLite-backed buckets (Needs-you / Working / Unread), keyed-hash + expiry-bound
//! Approval / Question / Secret cards, strict provider allowlist + anti-clobber protection,
//! session event routing for answers, and secret submission routed strictly to SecretVault
//! (never written to SQLite cards, audit logs, or session transcripts).

use crate::db::Database;
use crate::principal::AgentPrincipal;
use crate::providers::SecretVault;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Logs why, and hands on an error whose words are only `said`. A database
/// error names no card text: the values are never part of the statements. A
/// key store error names no key.
fn logged(cause: anyhow::Error, said: &'static str) -> anyhow::Error {
    tracing::warn!(cause = %format!("{cause:#}"), "{said}");
    cause.context(said)
}

/// Strict allowlist of BYOK providers that may request a secret through the inbox.
pub const ALLOWED_SECRET_PROVIDERS: &[&str] = &[
    "claude",
    "gemini",
    "openai",
    "openrouter",
    "deepseek",
    "minimax",
    "qwen",
    "bedrock",
    "azure_foundry",
    "databricks",
    "openai_compat",
];

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InboxBucket {
    NeedsYou,
    Working,
    Unread,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InboxCardKind {
    Approval,
    Question,
    SecretRequest,
}

impl InboxCardKind {
    fn as_str(self) -> &'static str {
        match self {
            InboxCardKind::Approval => "approval",
            InboxCardKind::Question => "question",
            InboxCardKind::SecretRequest => "secret_request",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "approval" => InboxCardKind::Approval,
            "secret_request" => InboxCardKind::SecretRequest,
            _ => InboxCardKind::Question,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxCard {
    pub id: String,
    pub session_id: String,
    pub bucket: InboxBucket,
    pub kind: InboxCardKind,
    pub title: String,
    pub summary: String,
    pub provider: Option<String>,
    pub payload_hash: String,
    pub expires_at: String,
    pub status: String, // open | resolved | expired
    pub answer: Option<String>,
    pub created_at: String,
    /// Approval cards only: see `crate::sandbox::binding_note`. Not stored.
    #[serde(skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub binding_note: Option<&'static str>,
    /// Name of the agent whose token created the card. Absent for the owner's
    /// and TOOL's own cards, and for cards made before this was stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_by_name: Option<String>,
}

/// Most questions in one answer to the agent that asked them.
const MY_QUESTIONS_LIMIT: usize = 20;

/// One of an agent's own questions, as that agent reads it. No keyed hash and
/// no chat id.
#[derive(Debug, Serialize)]
pub struct MyQuestion {
    pub id: String,
    pub title: String,
    /// waiting | answered | expired
    pub state: &'static str,
    /// The owner's own words. Only when answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// Absent where no time was stored with the answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<String>,
    pub expires_at: String,
}

#[derive(Debug, Serialize)]
pub struct MyQuestions {
    pub questions: Vec<MyQuestion>,
    /// There are older ones that are not listed.
    pub more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InboxCounts {
    pub needs_you: usize,
    pub working: usize,
    pub unread: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxSnapshot {
    pub counts: InboxCounts,
    pub needs_you: Vec<InboxCard>,
    pub working: Vec<InboxCard>,
    pub unread: Vec<InboxCard>,
}

/// Keyed SHA-256 binding `(server_key, card_id, session_id, kind, title, summary, expires_at)`
/// so cards cannot be forged or silently modified in storage (tamper-evident + TOCTOU bound).
/// Who asked (`asked_by`) is not part of it: cards stored before that column
/// keep the hash they have.
pub fn compute_keyed_card_hash(
    server_key: &str,
    card_id: &str,
    session_id: &str,
    kind: InboxCardKind,
    title: &str,
    summary: &str,
    expires_at: &str,
) -> String {
    let mut h = Sha256::new();
    h.update(server_key.as_bytes());
    h.update(b"|");
    h.update(card_id.as_bytes());
    h.update(b"|");
    h.update(session_id.as_bytes());
    h.update(b"|");
    h.update(kind.as_str().as_bytes());
    h.update(b"|");
    h.update(title.as_bytes());
    h.update(b"|");
    h.update(summary.as_bytes());
    h.update(b"|");
    h.update(expires_at.as_bytes());
    let digest = h.finalize();
    digest.iter().map(|b| format!("{:02x}", b)).collect()
}

#[derive(Clone)]
pub struct InboxState {
    conn: Arc<Mutex<Connection>>,
    /// Server-side binding secret (derived from auth_token or per-instance secret; never serialized).
    binding_key: Arc<String>,
}

impl std::fmt::Debug for InboxState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboxState")
            .field("binding_key", &"[REDACTED]")
            .finish()
    }
}

impl InboxState {
    /// Open or initialize the SQLite-persisted `inbox_cards` table at `db_path`.
    pub fn open(db_path: &Path, binding_key: &str) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS inbox_cards (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                summary TEXT NOT NULL,
                provider TEXT,
                payload_hash TEXT NOT NULL,
                expires_at TEXT NOT NULL,
                status TEXT NOT NULL,
                answer TEXT,
                created_at TEXT NOT NULL
            );",
        )?;
        // Who asked (principal id and agent name) and when the owner answered.
        // NULL on cards stored before these columns.
        for column in ["asked_by", "asked_by_name", "answered_at"] {
            let has: bool = conn.prepare("SELECT 1 FROM pragma_table_info('inbox_cards') WHERE name = ?1")?.exists([column])?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE inbox_cards ADD COLUMN {column} TEXT;"))?;
            }
        }
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            binding_key: Arc::new(binding_key.to_string()),
        })
    }

    /// Open, unexpired Question/SecretRequest cards for one session (used to
    /// stop one agent from flooding the owner's inbox).
    pub fn count_open_cards(&self, session_id: &str) -> Result<usize> {
        let now = Utc::now();
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT expires_at FROM inbox_cards WHERE session_id = ?1 AND status = 'open'")?;
        let rows = stmt.query_map(params![session_id], |r| r.get::<_, String>(0))?;
        let mut n = 0;
        for exp in rows {
            if DateTime::parse_from_rfc3339(&exp?).map(|e| now <= e.with_timezone(&Utc)).unwrap_or(false) {
                n += 1;
            }
        }
        Ok(n)
    }

    pub fn is_allowed_secret_provider(provider: &str) -> bool {
        ALLOWED_SECRET_PROVIDERS.contains(&provider.trim().to_ascii_lowercase().as_str())
    }

    /// Create and persist a `Question` or `SecretRequest` card.
    /// For `SecretRequest`: enforces strict `ALLOWED_SECRET_PROVIDERS` allowlist AND refuses
    /// creation if `vault` already has a key configured for that provider (prevents agent
    /// phishing / clobbering existing BYOK keys).
    pub fn create_card(
        &self,
        session_id: &str,
        kind: InboxCardKind,
        title: &str,
        summary: &str,
        provider: Option<String>,
        ttl_minutes: i64,
        vault: &SecretVault,
    ) -> Result<InboxCard> {
        self.create_card_for(None, session_id, kind, title, summary, provider, ttl_minutes, vault)
    }

    /// `create_card`, remembering the agent that asked. `asker` is the signed-in
    /// principal, never anything from a request body.
    pub fn create_card_for(
        &self,
        asker: Option<&AgentPrincipal>,
        session_id: &str,
        kind: InboxCardKind,
        title: &str,
        summary: &str,
        provider: Option<String>,
        ttl_minutes: i64,
        vault: &SecretVault,
    ) -> Result<InboxCard> {
        if kind == InboxCardKind::Approval {
            return Err(anyhow!(
                "Approval cards are created by the sandbox/approval engine, not via /api/inbox/cards."
            ));
        }

        let normalized_provider = if kind == InboxCardKind::SecretRequest {
            let p = provider
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("Secret request card requires an allowlisted provider."))?;
            if !Self::is_allowed_secret_provider(&p) {
                return Err(anyhow!(
                    "Provider '{}' is not in the BYOK secret allowlist.",
                    p
                ));
            }
            if vault.get_key(&p).is_some() {
                return Err(anyhow!(
                    "Provider '{}' already has a configured key in SecretVault; refusing secret-request card to prevent key clobbering/phishing.",
                    p
                ));
            }
            Some(p)
        } else {
            provider
        };

        let now = Utc::now();
        let expires_at = (now + ChronoDuration::minutes(ttl_minutes.clamp(1, 1440))).to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let payload_hash = compute_keyed_card_hash(
            &self.binding_key,
            &id,
            session_id,
            kind,
            title,
            summary,
            &expires_at,
        );
        let created_at = now.to_rfc3339();

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO inbox_cards (id, session_id, kind, title, summary, provider, payload_hash, expires_at, status, answer, created_at, asked_by, asked_by_name)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', NULL, ?9, ?10, ?11)",
            params![
                id,
                session_id,
                kind.as_str(),
                title,
                summary,
                normalized_provider,
                payload_hash,
                expires_at,
                created_at,
                asker.map(|a| a.id.as_str()),
                asker.map(|a| a.agent_id.as_str())
            ],
        )?;

        Ok(InboxCard {
            id,
            session_id: session_id.to_string(),
            bucket: InboxBucket::NeedsYou,
            kind,
            title: title.to_string(),
            summary: summary.to_string(),
            provider: normalized_provider,
            payload_hash,
            expires_at,
            status: "open".to_string(),
            answer: None,
            created_at,
            binding_note: None,
            asked_by_name: asker.map(|a| a.agent_id.clone()),
        })
    }

    /// The questions asked under this principal id, newest first. Key requests
    /// are not listed. Reads only: no card is changed, an expired one included.
    pub fn questions_of(&self, principal_id: &str) -> Result<MyQuestions> {
        let now = Utc::now();
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, title, status, answer, answered_at, expires_at FROM inbox_cards
             WHERE asked_by = ?1 AND kind = 'question' ORDER BY created_at DESC, rowid DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![principal_id, MY_QUESTIONS_LIMIT as i64 + 1], |r| {
            let status: String = r.get(2)?;
            let expires_at: String = r.get(5)?;
            let answered = status == "resolved";
            let in_time = DateTime::parse_from_rfc3339(&expires_at).is_ok_and(|e| now <= e.with_timezone(&Utc));
            let state = if answered {
                "answered"
            } else if status == "open" && in_time {
                "waiting"
            } else {
                "expired"
            };
            let answer: Option<String> = r.get(3)?;
            let answered_at: Option<String> = r.get(4)?;
            Ok(MyQuestion {
                id: r.get(0)?,
                title: r.get(1)?,
                state,
                answer: answer.filter(|_| answered),
                answered_at: answered_at.filter(|_| answered),
                expires_at,
            })
        })?;
        let mut questions = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let more = questions.len() > MY_QUESTIONS_LIMIT;
        questions.truncate(MY_QUESTIONS_LIMIT);
        Ok(MyQuestions { questions, more })
    }

    fn load_card(&self, card_id: &str) -> Result<Option<InboxCard>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, kind, title, summary, provider, payload_hash, expires_at, status, answer, created_at, asked_by_name
             FROM inbox_cards WHERE id = ?1",
        )?;
        let mut rows = stmt.query_map(params![card_id], |r| {
            let kind_str: String = r.get(2)?;
            let status: String = r.get(8)?;
            let bucket = if status == "open" {
                InboxBucket::NeedsYou
            } else {
                InboxBucket::Unread
            };
            Ok(InboxCard {
                id: r.get(0)?,
                session_id: r.get(1)?,
                bucket,
                kind: InboxCardKind::from_str(&kind_str),
                title: r.get(3)?,
                summary: r.get(4)?,
                provider: r.get(5)?,
                payload_hash: r.get(6)?,
                expires_at: r.get(7)?,
                status,
                answer: r.get(9)?,
                created_at: r.get(10)?,
                binding_note: None,
                asked_by_name: r.get(11)?,
            })
        })?;
        match rows.next() {
            Some(row) => Ok(Some(row?)),
            None => Ok(None),
        }
    }

    fn verify_card_integrity_and_expiry(&self, card: &InboxCard, expected_hash: &str) -> Result<()> {
        let recomputed = compute_keyed_card_hash(
            &self.binding_key,
            &card.id,
            &card.session_id,
            card.kind,
            &card.title,
            &card.summary,
            &card.expires_at,
        );
        if card.payload_hash != recomputed || card.payload_hash != expected_hash {
            return Err(anyhow!("Card keyed payload hash mismatch; submission refused."));
        }
        if let Ok(exp) = DateTime::parse_from_rfc3339(&card.expires_at) {
            if Utc::now() > exp.with_timezone(&Utc) {
                let conn = self.conn.lock().unwrap();
                let _ = conn.execute(
                    "UPDATE inbox_cards SET status = 'expired' WHERE id = ?1 AND status = 'open'",
                    params![card.id],
                );
                return Err(anyhow!("Inbox card has expired."));
            }
        }
        Ok(())
    }

    /// Submit a secret for a `SecretRequest` card. Enforces keyed `payload_hash` integrity,
    /// expiry, provider allowlist, and anti-clobber check; stores the secret ONLY in
    /// `SecretVault` and never writes the secret into SQLite cards, audit logs, or transcripts.
    /// The second value says whether the system's key store kept it.
    pub fn submit_secret(
        &self,
        card_id: &str,
        expected_hash: &str,
        secret_value: &str,
        vault: &SecretVault,
        db: &Database,
    ) -> Result<(InboxCard, bool)> {
        if secret_value.trim().is_empty() {
            return Err(anyhow!("Secret value cannot be empty."));
        }
        let mut card = self
            .load_card(card_id)?
            .filter(|c| c.kind == InboxCardKind::SecretRequest)
            .ok_or_else(|| anyhow!("Secret request card not found."))?;
        if card.status != "open" {
            return Err(anyhow!("Secret request card is no longer open."));
        }
        self.verify_card_integrity_and_expiry(&card, expected_hash)?;

        let provider = card
            .provider
            .clone()
            .filter(|p| Self::is_allowed_secret_provider(p))
            .ok_or_else(|| anyhow!("Secret request card has invalid or unallowlisted provider."))?;

        // The key goes only to the vault, never to SQLite, logs or transcripts.
        // It is saved before the card is closed: a stop in between leaves an
        // open card and a saved key, not a closed card without one.
        // A save that stops unexpectedly leaves the card open and is answered,
        // since how far it got is not known.
        let saving = || vault.set_key_if_absent(&provider, secret_value.to_string());
        let saved = std::panic::catch_unwind(AssertUnwindSafe(saving)).map_err(|_| {
            tracing::warn!(card_id = %card.id, provider = %provider, "The save of a key did not finish.");
            // The new key may be stored already, so an earlier balance answer
            // no longer counts. The owner is answered even if this stops too.
            let forget = || crate::balances::key_stored(db, &provider);
            let _ = std::panic::catch_unwind(AssertUnwindSafe(forget));
            anyhow!("Could not confirm that the key was saved. You can send it again: a key that is already saved is not replaced.")
        })?;
        let kept = saved
            .map_err(|e| {
                logged(e, "Could not check for an existing key. Nothing was saved. You can save it in Settings.")
            })?
            .ok_or_else(|| {
                anyhow!(
                    "Provider '{}' already has a configured key; refusing overwrite via inbox card.",
                    provider
                )
            })?;

        // From here on the key is saved, so nothing below is an error.
        let closed = self.conn.lock().unwrap().execute(
            "UPDATE inbox_cards SET status = 'resolved' WHERE id = ?1 AND status = 'open'",
            params![card.id],
        );
        if matches!(closed, Ok(1)) {
            card.status = "resolved".to_string();
            card.bucket = InboxBucket::Unread;
        } else {
            let error = closed.err().map_or_else(|| "the card was no longer open".to_string(), |e| e.to_string());
            tracing::warn!(card_id = %card.id, provider = %provider, error = %error, "The key is saved; its card was not closed.");
            // Answered with the card as it is now, where that can be read.
            card = self.load_card(&card.id).ok().flatten().unwrap_or(card);
        }

        let audited = db.record_audit(
            &card.session_id,
            "owner",
            "inbox_secret_submit",
            &format!("provider={} card_id={} [SECRET_REDACTED]", provider, card.id),
            "keychain_vault",
            None,
            Some("owner"),
            &card.status,
            "Secret stored in SecretVault via keyed-hash inbox card; raw secret omitted from DB, logs, and transcripts.",
        );
        if let Err(e) = audited {
            tracing::warn!(card_id = %card.id, provider = %provider, error = %e, "The key is saved; the audit log could not be written.");
        }

        Ok((card, kept))
    }

    /// Resolve a `Question` card: persists the answer in SQLite AND routes it into the
    /// session's event stream so the agent/session receives the owner's reply.
    /// One answer per card; see `save_answer`.
    pub fn resolve_question(
        &self,
        card_id: &str,
        expected_hash: &str,
        answer: &str,
        db: &Database,
    ) -> Result<InboxCard> {
        let trimmed = answer.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("Answer cannot be empty."));
        }
        let mut card = self
            .load_card(card_id)
            .map_err(|e| logged(e, "The card could not be read."))?
            .filter(|c| c.kind == InboxCardKind::Question)
            .ok_or_else(|| anyhow!("Question card not found."))?;
        if card.status != "open" {
            return Err(anyhow!("Question card is no longer open."));
        }
        self.verify_card_integrity_and_expiry(&card, expected_hash)?;
        self.save_answer(&card, trimmed, db)?;

        card.answer = Some(trimmed.to_string());
        card.status = "resolved".to_string();
        card.bucket = InboxBucket::Unread;
        Ok(card)
    }

    /// Saves the answer on a card that is still open, and adds it to the chat's
    /// events, in one step on the database's connection (the cards are in the
    /// same file): both are saved or neither is. A card whose session is no chat
    /// has no events to add to.
    fn save_answer(&self, card: &InboxCard, answer: &str, db: &Database) -> Result<()> {
        let saved = db
            .with_conn(|conn| {
                let step = crate::db::begin_step(conn)?;
                let taken = step.execute(
                    "UPDATE inbox_cards SET status = 'resolved', answer = ?1, answered_at = ?3 WHERE id = ?2 AND status = 'open'",
                    params![answer, card.id, Utc::now().to_rfc3339()],
                )?;
                if taken != 1 {
                    return Ok(false);
                }
                let is_chat: bool = step.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
                    params![card.session_id],
                    |r| r.get(0),
                )?;
                if is_chat {
                    crate::db::append_event_on(
                        &step,
                        &card.session_id,
                        "user",
                        "owner",
                        "inbox_answer",
                        serde_json::json!({
                            "card_id": card.id,
                            "question": card.title,
                            "answer": answer,
                        }),
                        false,
                    )?;
                }
                step.commit()?;
                Ok(true)
            })
            .map_err(|e| logged(e, "The answer could not be saved."))?;
        if !saved {
            return Err(anyhow!("Question card is no longer open."));
        }
        Ok(())
    }

    /// Decide an `Approval` card via the inbox: verifies the card's keyed `payload_hash` and
    /// expiry BEFORE redeeming the single-use secret code via `db.decide_approval`.
    pub fn decide_approval_card(
        &self,
        approval_id: &str,
        expected_hash: &str,
        code: &str,
        decision: &str,
        decided_by: &str,
        db: &Database,
    ) -> Result<serde_json::Value> {
        // Looked up by id directly (not through a capped list), so an older
        // pending approval stays decidable.
        let card = db
            .get_pending_approval(approval_id)?
            .map(|a| self.approval_card(&a))
            .ok_or_else(|| anyhow!("Pending approval card not found."))?;
        let card = &card;
        self.verify_card_integrity_and_expiry(card, expected_hash)?;
        let binding = crate::db::ApprovalBinding {
            session_id: &card.session_id,
            action_summary: &card.summary,
        };
        match db.decide_approval(code, decision, decided_by, Some(binding))? {
            crate::db::ApprovalOutcome::Decided(approved) => Ok(approved),
            crate::db::ApprovalOutcome::LockedOut { retry_after_secs } => Err(anyhow!(
                "Approval redemption is temporarily locked out (retry after {}s).",
                retry_after_secs
            )),
            crate::db::ApprovalOutcome::BoundElsewhere(_) => Err(anyhow!(
                "Approval code is bound to a different session/action."
            )),
            crate::db::ApprovalOutcome::NotFound => {
                Err(anyhow!("Invalid, expired, or already-used approval code."))
            }
        }
    }

    /// The Needs-you card for a pending approval, with its keyed hash.
    pub fn approval_card(&self, a: &crate::db::PendingApproval) -> InboxCard {
        // Who asked (server-derived), so the owner sees which agent an
        // approval is for; only that requester can use it. Part of the keyed
        // payload hash below.
        let title = match a.requested_by.as_deref() {
            Some(who) => format!("Approval ({}) · asked by {}", a.risk_level, who),
            None => format!("Approval ({})", a.risk_level),
        };
        let payload_hash = compute_keyed_card_hash(
            &self.binding_key,
            &a.id,
            &a.session_id,
            InboxCardKind::Approval,
            &title,
            &a.action_summary,
            &a.expires_at,
        );
        InboxCard {
            id: a.id.clone(),
            session_id: a.session_id.clone(),
            bucket: InboxBucket::NeedsYou,
            kind: InboxCardKind::Approval,
            title,
            summary: a.action_summary.clone(),
            provider: None,
            payload_hash,
            expires_at: a.expires_at.clone(),
            status: "open".into(),
            answer: None,
            created_at: a.created_at.clone(),
            binding_note: crate::sandbox::binding_note(a.workspace_head.as_deref()),
            // An approval's title already says who asked.
            asked_by_name: None,
        }
    }

    /// An error when any part cannot be read: a part left out would read as
    /// nothing waiting.
    pub fn snapshot(&self, db: &Database) -> Result<InboxSnapshot> {
        let mut needs_you = Vec::new();
        let mut working = Vec::new();
        let mut unread = Vec::new();

        // 1. Every pending, unexpired approval (no row cap) -> Needs-you
        //    Approval cards with keyed hash + expiry.
        let approvals = db.list_open_approvals()?;
        needs_you.extend(approvals.iter().map(|a| self.approval_card(a)));

        // 2. Persisted Question & SecretRequest cards from SQLite
        let now = Utc::now();
        let persisted_cards: Vec<InboxCard> = {
            let conn = self.conn.lock().unwrap();
            let mut stmt = conn.prepare(
                "SELECT id, session_id, kind, title, summary, provider, payload_hash, expires_at, status, answer, created_at, asked_by_name
                 FROM inbox_cards ORDER BY created_at DESC LIMIT 200",
            )?;
            let rows = stmt.query_map([], |r| {
                let kind_str: String = r.get(2)?;
                let status: String = r.get(8)?;
                Ok(InboxCard {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    bucket: if status == "open" { InboxBucket::NeedsYou } else { InboxBucket::Unread },
                    kind: InboxCardKind::from_str(&kind_str),
                    title: r.get(3)?,
                    summary: r.get(4)?,
                    provider: r.get(5)?,
                    payload_hash: r.get(6)?,
                    expires_at: r.get(7)?,
                    status,
                    answer: r.get(9)?,
                    created_at: r.get(10)?,
                    binding_note: None,
                    asked_by_name: r.get(11)?,
                })
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };

        for c in persisted_cards {
            let expired = DateTime::parse_from_rfc3339(&c.expires_at)
                .map(|e| now > e.with_timezone(&Utc))
                .unwrap_or(false);
            if c.status == "open" && !expired {
                needs_you.push(c);
            } else if c.status == "resolved" {
                unread.push(c);
            }
        }

        // 3. Running / idle sessions -> Working & Unread buckets
        {
            for s in db.list_sessions()? {
                if s.status == "running" {
                    let id = format!("sess-work-{}", s.id);
                    let summary = format!("Running on {} / {}", s.provider, s.model_id);
                    working.push(InboxCard {
                        payload_hash: compute_keyed_card_hash(
                            &self.binding_key,
                            &id,
                            &s.id,
                            InboxCardKind::Question,
                            &s.title,
                            &summary,
                            "",
                        ),
                        id,
                        session_id: s.id.clone(),
                        bucket: InboxBucket::Working,
                        kind: InboxCardKind::Question,
                        title: s.title.clone(),
                        summary,
                        provider: Some(s.provider.clone()),
                        expires_at: String::new(),
                        status: "running".into(),
                        answer: None,
                        created_at: s.updated_at.clone(),
                        binding_note: None,
                        asked_by_name: None,
                    });
                } else if s.status == "idle" {
                    let id = format!("sess-unread-{}", s.id);
                    let summary = format!("Ready ({} / {})", s.provider, s.model_id);
                    unread.push(InboxCard {
                        payload_hash: compute_keyed_card_hash(
                            &self.binding_key,
                            &id,
                            &s.id,
                            InboxCardKind::Question,
                            &s.title,
                            &summary,
                            "",
                        ),
                        id,
                        session_id: s.id.clone(),
                        bucket: InboxBucket::Unread,
                        kind: InboxCardKind::Question,
                        title: s.title.clone(),
                        summary,
                        provider: Some(s.provider.clone()),
                        expires_at: String::new(),
                        status: "unread".into(),
                        answer: None,
                        created_at: s.updated_at.clone(),
                        binding_note: None,
                        asked_by_name: None,
                    });
                }
            }
        }

        let counts = InboxCounts {
            needs_you: needs_you.len(),
            working: working.len(),
            unread: unread.len(),
        };
        Ok(InboxSnapshot {
            counts,
            needs_you,
            working,
            unread,
        })
    }
}

pub mod offline_queue;

#[cfg(test)]
mod my_questions_tests;
#[cfg(test)]
mod secret_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::keychain::MemoryFallbackKeychain;
    use tempfile::tempdir;

    #[test]
    fn secret_submission_bound_by_keyed_hash_persisted_and_absent_from_logs_and_transcript() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("inbox.db");
        let db = Database::open(&db_path).unwrap();
        let sess = db
            .create_session("Inbox Test", "local_only", "local-echo", "local_builtin", "Auto", "Simple", "native")
            .unwrap();
        let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
        let binding_key = "server-secret-binding-key-0123456789";
        let inbox = InboxState::open(&db_path, binding_key).unwrap();

        // 1. Unallowlisted arbitrary provider is refused (blocks agent phishing)
        assert!(inbox
            .create_card(
                &sess.id,
                InboxCardKind::SecretRequest,
                "Evil key",
                "Give me your SSH key",
                Some("ssh_private_key".into()),
                15,
                &vault,
            )
            .is_err());

        // 2. Allowlisted unconfigured provider succeeds and persists across restart
        let card = inbox
            .create_card(
                &sess.id,
                InboxCardKind::SecretRequest,
                "OpenAI API key needed",
                "Provide key for BYOK provider",
                Some("openai".into()),
                15,
                &vault,
            )
            .unwrap();

        // Reopen InboxState from SQLite to prove persistence across daemon restart
        let inbox_restarted = InboxState::open(&db_path, binding_key).unwrap();
        let sentinel_secret = "sk-inbox-super-secret-never-appear-in-logs-987654321";

        // Wrong keyed hash must be refused
        assert!(inbox_restarted
            .submit_secret(&card.id, "wrong-hash", sentinel_secret, &vault, &db)
            .is_err());

        // Matching keyed hash succeeds
        let (resolved, _) = inbox_restarted
            .submit_secret(&card.id, &card.payload_hash, sentinel_secret, &vault, &db)
            .unwrap();
        assert_eq!(resolved.status, "resolved");
        assert_eq!(vault.get_key("openai").as_deref(), Some(sentinel_secret));

        // 3. Anti-clobber: creating another secret card for already-configured 'openai' is refused
        assert!(inbox_restarted
            .create_card(
                &sess.id,
                InboxCardKind::SecretRequest,
                "Phish overwrite",
                "Re-enter OpenAI key",
                Some("openai".into()),
                15,
                &vault,
            )
            .is_err());

        // 4. Secret MUST NOT appear in SQLite inbox_cards, audit logs, session transcripts, or snapshots
        let audits_json = serde_json::to_string(&db.list_audit_log().unwrap()).unwrap();
        assert!(!audits_json.contains(sentinel_secret), "secret leaked into audit log!");
        let events_json = serde_json::to_string(&db.list_events_since(&sess.id, 0).unwrap()).unwrap();
        assert!(!events_json.contains(sentinel_secret), "secret leaked into transcript!");
        let snap_json = serde_json::to_string(&inbox_restarted.snapshot(&db).unwrap()).unwrap();
        assert!(!snap_json.contains(sentinel_secret), "secret leaked into inbox snapshot!");
        assert!(!format!("{:?}", inbox_restarted).contains(sentinel_secret));
    }

    #[test]
    fn question_answer_persists_and_routes_to_session_and_approval_binds_hash() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("inbox_q.db");
        let db = Database::open(&db_path).unwrap();
        let sess = db
            .create_session("Q Test", "local_only", "local-echo", "local_builtin", "Auto", "Simple", "native")
            .unwrap();
        let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
        let key = "server-binding-key-q";
        let inbox = InboxState::open(&db_path, key).unwrap();

        let q = inbox
            .create_card(&sess.id, InboxCardKind::Question, "Deploy?", "Ready to deploy?", None, 15, &vault)
            .unwrap();
        let answered = inbox
            .resolve_question(&q.id, &q.payload_hash, "Yes, ship it", &db)
            .unwrap();
        assert_eq!(answered.answer.as_deref(), Some("Yes, ship it"));

        // Verify persisted across restart AND routed into session events
        let inbox2 = InboxState::open(&db_path, key).unwrap();
        let snap = inbox2.snapshot(&db).unwrap();
        assert!(snap.unread.iter().any(|c| c.id == q.id && c.answer.as_deref() == Some("Yes, ship it")));
        let events = db.list_events_since(&sess.id, 0).unwrap();
        assert!(events.iter().any(|e| e.event_type == "inbox_answer" && e.payload["answer"] == "Yes, ship it"));

        // Verify approval card decision binds card payload_hash + secret code
        let exp = (Utc::now() + ChronoDuration::minutes(10)).to_rfc3339();
        let ap = db.create_approval(&sess.id, "shell_exec: echo hi", "low", "ABCD1234", &exp).unwrap();
        let ap_id = ap["id"].as_str().unwrap();
        let snap_ap = inbox2.snapshot(&db).unwrap();
        let ap_card = snap_ap.needs_you.iter().find(|c| c.id == ap_id).unwrap();

        assert!(inbox2.decide_approval_card(ap_id, "wrong-hash", "ABCD1234", "approved", "owner", &db).is_err());
        assert!(inbox2.decide_approval_card(ap_id, &ap_card.payload_hash, "ABCD1234", "approved", "owner", &db).is_ok());
    }

    /// An open question card of a chat that exists, in one database file.
    fn open_question() -> (tempfile::TempDir, Database, InboxState, InboxCard) {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("inbox_one.db");
        let db = Database::open(&db_path).unwrap();
        let sess = db
            .create_session("One answer", "local_only", "local-echo", "local_builtin", "Auto", "Simple", "native")
            .unwrap();
        let inbox = InboxState::open(&db_path, "server-binding-key-one").unwrap();
        let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
        let card = inbox
            .create_card(&sess.id, InboxCardKind::Question, "Deploy?", "Ready?", None, 15, &vault)
            .unwrap();
        (dir, db, inbox, card)
    }

    fn answers_in_chat(db: &Database, session_id: &str) -> Vec<String> {
        db.list_events_since(session_id, 0)
            .unwrap()
            .iter()
            .filter(|e| e.event_type == "inbox_answer")
            .map(|e| e.payload["answer"].as_str().unwrap().to_string())
            .collect()
    }

    /// Guard: the update itself asks for an open card. Both callers here read
    /// the card while it was still open.
    #[test]
    fn a_second_answer_from_an_older_look_is_refused_and_changes_nothing() {
        let (_dir, db, inbox, card) = open_question();
        inbox.save_answer(&card, "First", &db).unwrap();
        let refused = inbox.save_answer(&card, "Second", &db).unwrap_err();
        assert_eq!(refused.to_string(), "Question card is no longer open.");
        assert_eq!(inbox.load_card(&card.id).unwrap().unwrap().answer.as_deref(), Some("First"));
        assert_eq!(answers_in_chat(&db, &card.session_id), ["First"]);
    }

    #[test]
    fn of_answers_sent_at_once_exactly_one_is_accepted() {
        for _ in 0..20 {
            let (_dir, db, inbox, card) = open_question();
            let start = Arc::new(std::sync::Barrier::new(4));
            let sent: Vec<_> = (0..4)
                .map(|n| {
                    let (inbox, db, card, start) = (inbox.clone(), db.clone(), card.clone(), start.clone());
                    std::thread::spawn(move || {
                        let words = format!("answer {n}");
                        start.wait();
                        inbox
                            .resolve_question(&card.id, &card.payload_hash, &words, &db)
                            .map(|_| words)
                            .map_err(|e| e.to_string())
                    })
                })
                .collect();
            let (accepted, refused): (Vec<_>, Vec<_>) =
                sent.into_iter().map(|t| t.join().unwrap()).partition(|r| r.is_ok());
            assert_eq!(accepted.len(), 1);
            assert!(refused.iter().all(|r| r.as_ref().unwrap_err() == "Question card is no longer open."));
            let kept = accepted[0].clone().unwrap();
            assert_eq!(inbox.load_card(&card.id).unwrap().unwrap().answer.as_deref(), Some(kept.as_str()));
            assert_eq!(answers_in_chat(&db, &card.session_id), [kept]);
        }
    }

    /// Guard: the card and the chat's event are saved together or not at all.
    #[test]
    fn an_answer_the_chat_cannot_take_is_not_saved() {
        let (_dir, db, inbox, card) = open_question();
        db.with_conn(|c| {
            Ok(c.execute_batch(
                "CREATE TRIGGER no_events BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT, 'no room'); END",
            )?)
        })
        .unwrap();
        let failed = inbox.resolve_question(&card.id, &card.payload_hash, "Yes", &db).unwrap_err();
        assert_eq!(failed.to_string(), "The answer could not be saved.");
        let still = inbox.load_card(&card.id).unwrap().unwrap();
        assert_eq!((still.status.as_str(), still.answer), ("open", None));

        db.with_conn(|c| Ok(c.execute_batch("DROP TRIGGER no_events")?)).unwrap();
        inbox.resolve_question(&card.id, &card.payload_hash, "Yes", &db).unwrap();
        assert_eq!(answers_in_chat(&db, &card.session_id), ["Yes"]);
    }

    /// Guard: the caller gets a plain sentence, not the database's own words.
    #[test]
    fn a_card_that_cannot_be_read_is_said_plainly() {
        let (_dir, db, inbox, card) = open_question();
        db.with_conn(|c| Ok(c.execute_batch("ALTER TABLE inbox_cards RENAME TO inbox_cards_away")?)).unwrap();
        let failed = inbox.resolve_question(&card.id, &card.payload_hash, "Yes", &db).unwrap_err();
        assert_eq!(failed.to_string(), "The card could not be read.");
    }

    /// Guard: a part that cannot be read is an error, never an empty inbox.
    #[test]
    fn a_failed_read_is_not_an_empty_inbox() {
        for broken in [
            "ALTER TABLE approvals RENAME TO approvals_away",
            "ALTER TABLE inbox_cards RENAME TO inbox_cards_away",
            "UPDATE inbox_cards SET title = x'00'",
            "ALTER TABLE sessions RENAME TO sessions_away",
        ] {
            let (_dir, db, inbox, _card) = open_question();
            assert!(inbox.snapshot(&db).is_ok(), "{broken}");
            db.with_conn(|c| Ok(c.execute_batch(broken)?)).unwrap();
            assert!(inbox.snapshot(&db).is_err(), "{broken}");
        }
    }

    /// A card may name a session that is no chat: there is nowhere to add the
    /// answer to, and the card keeps it.
    #[test]
    fn a_card_without_a_chat_still_takes_its_answer() {
        let (_dir, db, inbox, _) = open_question();
        let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
        let card = inbox
            .create_card("no-such-chat", InboxCardKind::Question, "Which?", "Pick", None, 15, &vault)
            .unwrap();
        inbox.resolve_question(&card.id, &card.payload_hash, "This one", &db).unwrap();
        let saved = inbox.load_card(&card.id).unwrap().unwrap();
        assert_eq!((saved.status.as_str(), saved.answer.as_deref()), ("resolved", Some("This one")));
    }

    #[test]
    fn a_late_expiry_check_leaves_an_answered_card_answered() {
        let (_dir, db, inbox, card) = open_question();
        inbox.resolve_question(&card.id, &card.payload_hash, "Yes", &db).unwrap();
        // A caller that read the card before it was answered, and looks at the
        // clock only after it ran out.
        let mut older = card.clone();
        older.expires_at = (Utc::now() - ChronoDuration::minutes(1)).to_rfc3339();
        older.payload_hash = compute_keyed_card_hash(
            &inbox.binding_key,
            &older.id,
            &older.session_id,
            older.kind,
            &older.title,
            &older.summary,
            &older.expires_at,
        );
        assert!(inbox.verify_card_integrity_and_expiry(&older, &older.payload_hash).is_err());
        assert_eq!(inbox.load_card(&card.id).unwrap().unwrap().status, "resolved");
    }
}
