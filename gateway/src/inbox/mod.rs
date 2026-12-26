//! Needs-you Inbox (issue #54):
//! Persistent SQLite-backed buckets (Needs-you / Working / Unread), keyed-hash + expiry-bound
//! Approval / Question / Secret cards, strict provider allowlist + anti-clobber protection,
//! session event routing for answers, and secret submission routed strictly to SecretVault
//! (never written to SQLite cards, audit logs, or session transcripts).

use crate::db::Database;
use crate::providers::SecretVault;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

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
            "INSERT INTO inbox_cards (id, session_id, kind, title, summary, provider, payload_hash, expires_at, status, answer, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', NULL, ?9)",
            params![
                id,
                session_id,
                kind.as_str(),
                title,
                summary,
                normalized_provider,
                payload_hash,
                expires_at,
                created_at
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
        })
    }

    fn load_card(&self, card_id: &str) -> Result<Option<InboxCard>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, kind, title, summary, provider, payload_hash, expires_at, status, answer, created_at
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
                    "UPDATE inbox_cards SET status = 'expired' WHERE id = ?1",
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

        if vault.get_key(&provider).is_some() {
            return Err(anyhow!(
                "Provider '{}' already has a configured key; refusing overwrite via inbox card.",
                provider
            ));
        }

        // Route secret strictly to OS-keychain-backed SecretVault (never persisted to SQLite/logs/transcripts).
        let kept = vault.set_key(&provider, secret_value.to_string());

        {
            let conn = self.conn.lock().unwrap();
            conn.execute(
                "UPDATE inbox_cards SET status = 'resolved' WHERE id = ?1",
                params![card.id],
            )?;
        }
        card.status = "resolved".to_string();
        card.bucket = InboxBucket::Unread;

        let _ = db.record_audit(
            &card.session_id,
            "owner",
            "inbox_secret_submit",
            &format!("provider={} card_id={} [SECRET_REDACTED]", provider, card.id),
            "keychain_vault",
            None,
            Some("owner"),
            "resolved",
            "Secret stored in SecretVault via keyed-hash inbox card; raw secret omitted from DB, logs, and transcripts.",
        );

        Ok((card, kept))
    }

    /// Resolve a `Question` card: persists the answer in SQLite AND routes it into the
    /// session's event stream so the agent/session receives the owner's reply.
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
            .load_card(card_id)?
            .filter(|c| c.kind == InboxCardKind::Question)
            .ok_or_else(|| anyhow!("Question card not found."))?;
        if card.status != "open" {
            return Err(anyhow!("Question card is no longer open."));
        }
        self.verify_card_integrity_and_expiry(&card, expected_hash)?;

        {
            let conn = self.conn.lock().unwrap();
            conn.execute(
                "UPDATE inbox_cards SET status = 'resolved', answer = ?1 WHERE id = ?2",
                params![trimmed, card.id],
            )?;
        }
        // Route the persisted answer into the session event stream (if session exists)
        let _ = db.append_event(
            &card.session_id,
            "user",
            "owner",
            "inbox_answer",
            serde_json::json!({
                "card_id": card.id,
                "question": card.title,
                "answer": trimmed,
            }),
            false,
        );

        card.answer = Some(trimmed.to_string());
        card.status = "resolved".to_string();
        card.bucket = InboxBucket::Unread;
        Ok(card)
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
        }
    }

    pub fn snapshot(&self, db: &Database) -> InboxSnapshot {
        let mut needs_you = Vec::new();
        let mut working = Vec::new();
        let mut unread = Vec::new();

        // 1. Every pending, unexpired approval (no row cap) -> Needs-you
        //    Approval cards with keyed hash + expiry.
        if let Ok(approvals) = db.list_open_approvals() {
            needs_you.extend(approvals.iter().map(|a| self.approval_card(a)));
        }

        // 2. Persisted Question & SecretRequest cards from SQLite
        let now = Utc::now();
        let persisted_cards: Vec<InboxCard> = {
            let conn = self.conn.lock().unwrap();
            let mut stmt = match conn.prepare(
                "SELECT id, session_id, kind, title, summary, provider, payload_hash, expires_at, status, answer, created_at
                 FROM inbox_cards ORDER BY created_at DESC LIMIT 200",
            ) {
                Ok(s) => s,
                Err(_) => return InboxSnapshot {
                    counts: InboxCounts { needs_you: needs_you.len(), working: 0, unread: 0 },
                    needs_you,
                    working,
                    unread,
                },
            };
            stmt.query_map([], |r| {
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
                })
            })
            .ok()
            .map(|iter| iter.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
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
        if let Ok(sessions) = db.list_sessions() {
            for s in sessions {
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
                    });
                }
            }
        }

        let counts = InboxCounts {
            needs_you: needs_you.len(),
            working: working.len(),
            unread: unread.len(),
        };
        InboxSnapshot {
            counts,
            needs_you,
            working,
            unread,
        }
    }
}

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
        let snap_json = serde_json::to_string(&inbox_restarted.snapshot(&db)).unwrap();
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
        let snap = inbox2.snapshot(&db);
        assert!(snap.unread.iter().any(|c| c.id == q.id && c.answer.as_deref() == Some("Yes, ship it")));
        let events = db.list_events_since(&sess.id, 0).unwrap();
        assert!(events.iter().any(|e| e.event_type == "inbox_answer" && e.payload["answer"] == "Yes, ship it"));

        // Verify approval card decision binds card payload_hash + secret code
        let exp = (Utc::now() + ChronoDuration::minutes(10)).to_rfc3339();
        let ap = db.create_approval(&sess.id, "shell_exec: echo hi", "low", "ABCD1234", &exp).unwrap();
        let ap_id = ap["id"].as_str().unwrap();
        let snap_ap = inbox2.snapshot(&db);
        let ap_card = snap_ap.needs_you.iter().find(|c| c.id == ap_id).unwrap();

        assert!(inbox2.decide_approval_card(ap_id, "wrong-hash", "ABCD1234", "approved", "owner", &db).is_err());
        assert!(inbox2.decide_approval_card(ap_id, &ap_card.payload_hash, "ABCD1234", "approved", "owner", &db).is_ok());
    }
}
