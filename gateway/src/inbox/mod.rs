//! Needs-you Inbox (issue #54):
//! Buckets (Needs-you / Working / Unread), hash+expiry-bound Approval / Question / Secret cards,
//! and secret submission routed strictly to SecretVault (never written to logs or transcripts).

use crate::db::Database;
use crate::providers::SecretVault;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::{Arc, RwLock};
use uuid::Uuid;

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
    pub created_at: String,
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

pub fn compute_card_hash(session_id: &str, kind: InboxCardKind, title: &str, summary: &str) -> String {
    let mut h = Sha256::new();
    h.update(session_id.as_bytes());
    h.update(b"|");
    h.update(format!("{:?}", kind).as_bytes());
    h.update(b"|");
    h.update(title.as_bytes());
    h.update(b"|");
    h.update(summary.as_bytes());
    let digest = h.finalize();
    digest.iter().map(|b| format!("{:02x}", b)).collect()
}

#[derive(Clone, Default)]
pub struct InboxState {
    cards: Arc<RwLock<Vec<InboxCard>>>,
}

impl std::fmt::Debug for InboxState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.cards.read().unwrap().len();
        f.debug_struct("InboxState")
            .field("card_count", &count)
            .finish()
    }
}

impl InboxState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn create_card(
        &self,
        session_id: &str,
        kind: InboxCardKind,
        title: &str,
        summary: &str,
        provider: Option<String>,
        ttl_minutes: i64,
    ) -> InboxCard {
        let now = Utc::now();
        let expires = now + ChronoDuration::minutes(ttl_minutes.clamp(1, 1440));
        let card = InboxCard {
            id: Uuid::new_v4().to_string(),
            session_id: session_id.to_string(),
            bucket: InboxBucket::NeedsYou,
            kind,
            title: title.to_string(),
            summary: summary.to_string(),
            provider,
            payload_hash: compute_card_hash(session_id, kind, title, summary),
            expires_at: expires.to_rfc3339(),
            status: "open".to_string(),
            created_at: now.to_rfc3339(),
        };
        self.cards.write().unwrap().push(card.clone());
        card
    }

    /// Submit a secret for a `SecretRequest` card. Enforces exact `payload_hash` match and expiry,
    /// stores the secret ONLY in `SecretVault`, and never writes the secret into the card,
    /// audit log, or session transcript.
    pub fn submit_secret(
        &self,
        card_id: &str,
        expected_hash: &str,
        secret_value: &str,
        vault: &SecretVault,
        db: &Database,
    ) -> Result<InboxCard> {
        if secret_value.trim().is_empty() {
            return Err(anyhow!("Secret value cannot be empty."));
        }
        let mut cards = self.cards.write().unwrap();
        let card = cards
            .iter_mut()
            .find(|c| c.id == card_id && c.kind == InboxCardKind::SecretRequest)
            .ok_or_else(|| anyhow!("Secret request card not found."))?;

        if card.status != "open" {
            return Err(anyhow!("Secret request card is no longer open."));
        }
        if card.payload_hash != expected_hash {
            return Err(anyhow!("Card payload hash mismatch; submission refused."));
        }
        if let Ok(exp) = DateTime::parse_from_rfc3339(&card.expires_at) {
            if Utc::now() > exp.with_timezone(&Utc) {
                card.status = "expired".to_string();
                return Err(anyhow!("Secret request card has expired."));
            }
        }

        let provider = card
            .provider
            .clone()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| "custom".to_string());

        // Route secret strictly to OS-keychain-backed SecretVault (never logged or written to DB).
        vault.set_key(&provider, secret_value.to_string());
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
            "Secret stored in SecretVault via hash-bound inbox card; raw secret omitted from logs and transcripts.",
        );

        Ok(card.clone())
    }

    pub fn resolve_question(
        &self,
        card_id: &str,
        expected_hash: &str,
        answer: &str,
    ) -> Result<InboxCard> {
        let mut cards = self.cards.write().unwrap();
        let card = cards
            .iter_mut()
            .find(|c| c.id == card_id && c.kind == InboxCardKind::Question)
            .ok_or_else(|| anyhow!("Question card not found."))?;
        if card.status != "open" {
            return Err(anyhow!("Question card is no longer open."));
        }
        if card.payload_hash != expected_hash {
            return Err(anyhow!("Card payload hash mismatch; answer refused."));
        }
        if let Ok(exp) = DateTime::parse_from_rfc3339(&card.expires_at) {
            if Utc::now() > exp.with_timezone(&Utc) {
                card.status = "expired".to_string();
                return Err(anyhow!("Question card has expired."));
            }
        }
        card.summary = format!("{} — Answered: {}", card.summary, answer.trim());
        card.status = "resolved".to_string();
        card.bucket = InboxBucket::Unread;
        Ok(card.clone())
    }

    pub fn snapshot(&self, db: &Database) -> InboxSnapshot {
        let mut needs_you = Vec::new();
        let mut working = Vec::new();
        let mut unread = Vec::new();

        // 1. Pending approvals from DB -> Needs-you Approval cards bound by hash + expiry
        if let Ok(approvals) = db.list_approvals() {
            for a in approvals {
                if a["status"].as_str() == Some("pending") {
                    let id = a["id"].as_str().unwrap_or("").to_string();
                    let sid = a["session_id"].as_str().unwrap_or("").to_string();
                    let summary = a["action_summary"].as_str().unwrap_or("Pending approval").to_string();
                    let title = format!("Approval ({})", a["risk_level"].as_str().unwrap_or("medium"));
                    let expires_at = a["expires_at"].as_str().unwrap_or("").to_string();
                    let created_at = a["created_at"].as_str().unwrap_or("").to_string();
                    needs_you.push(InboxCard {
                        id,
                        session_id: sid.clone(),
                        bucket: InboxBucket::NeedsYou,
                        kind: InboxCardKind::Approval,
                        title: title.clone(),
                        summary: summary.clone(),
                        provider: None,
                        payload_hash: compute_card_hash(&sid, InboxCardKind::Approval, &title, &summary),
                        expires_at,
                        status: "open".into(),
                        created_at,
                    });
                }
            }
        }

        // 2. Question & SecretRequest cards
        let now = Utc::now();
        for c in self.cards.read().unwrap().iter() {
            let expired = DateTime::parse_from_rfc3339(&c.expires_at)
                .map(|e| now > e.with_timezone(&Utc))
                .unwrap_or(false);
            if c.status == "open" && !expired {
                needs_you.push(c.clone());
            } else if c.status == "resolved" {
                unread.push(c.clone());
            }
        }

        // 3. Running / idle sessions -> Working & Unread buckets
        if let Ok(sessions) = db.list_sessions() {
            for s in sessions {
                if s.status == "running" {
                    working.push(InboxCard {
                        id: format!("sess-work-{}", s.id),
                        session_id: s.id.clone(),
                        bucket: InboxBucket::Working,
                        kind: InboxCardKind::Question,
                        title: s.title.clone(),
                        summary: format!("Running on {} / {}", s.provider, s.model_id),
                        provider: Some(s.provider.clone()),
                        payload_hash: compute_card_hash(&s.id, InboxCardKind::Question, &s.title, "running"),
                        expires_at: String::new(),
                        status: "running".into(),
                        created_at: s.updated_at.clone(),
                    });
                } else if s.status == "idle" {
                    unread.push(InboxCard {
                        id: format!("sess-unread-{}", s.id),
                        session_id: s.id.clone(),
                        bucket: InboxBucket::Unread,
                        kind: InboxCardKind::Question,
                        title: s.title.clone(),
                        summary: format!("Ready ({} / {})", s.provider, s.model_id),
                        provider: Some(s.provider.clone()),
                        payload_hash: compute_card_hash(&s.id, InboxCardKind::Question, &s.title, "idle"),
                        expires_at: String::new(),
                        status: "unread".into(),
                        created_at: s.updated_at.clone(),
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

    /// Issue #54 Acceptance Test: Secret submitted through a hash+expiry-bound inbox card
    /// lands in SecretVault and NEVER appears in audit logs, session transcripts, inbox snapshots, or Debug output.
    #[test]
    fn secret_submission_bound_by_hash_and_absent_from_logs_and_transcript() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("inbox.db")).unwrap();
        let sess = db
            .create_session("Inbox Test", "local_only", "local-echo", "local_builtin", "Auto", "Simple", "native")
            .unwrap();
        let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
        let inbox = InboxState::new();

        let card = inbox.create_card(
            &sess.id,
            InboxCardKind::SecretRequest,
            "OpenAI API key needed",
            "Provide key for BYOK provider",
            Some("openai".into()),
            15,
        );

        let sentinel_secret = "sk-inbox-super-secret-never-appear-in-logs-987654321";

        // Wrong payload hash must be refused
        assert!(inbox
            .submit_secret(&card.id, "wrong-hash", sentinel_secret, &vault, &db)
            .is_err());

        // Matching payload hash succeeds
        let resolved = inbox
            .submit_secret(&card.id, &card.payload_hash, sentinel_secret, &vault, &db)
            .unwrap();
        assert_eq!(resolved.status, "resolved");

        // Secret is available in SecretVault
        assert_eq!(vault.get_key("openai").as_deref(), Some(sentinel_secret));

        // Secret MUST NOT appear in audit logs
        let audits_json = serde_json::to_string(&db.list_audit_log().unwrap()).unwrap();
        assert!(!audits_json.contains(sentinel_secret), "secret leaked into audit log!");

        // Secret MUST NOT appear in session transcript
        let events_json = serde_json::to_string(&db.list_events_since(&sess.id, 0).unwrap()).unwrap();
        assert!(!events_json.contains(sentinel_secret), "secret leaked into transcript!");

        // Secret MUST NOT appear in inbox snapshot or Debug output
        let snap_json = serde_json::to_string(&inbox.snapshot(&db)).unwrap();
        assert!(!snap_json.contains(sentinel_secret), "secret leaked into inbox snapshot!");
        assert!(!format!("{:?}", inbox).contains(sentinel_secret));
    }

    #[test]
    fn expired_card_is_refused() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("inbox_exp.db")).unwrap();
        let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
        let inbox = InboxState::new();
        let mut card = inbox.create_card(
            "s1",
            InboxCardKind::SecretRequest,
            "Expired key",
            "Expired",
            Some("openai".into()),
            1,
        );
        // Backdate expiry
        card.expires_at = (Utc::now() - ChronoDuration::minutes(5)).to_rfc3339();
        inbox.cards.write().unwrap()[0].expires_at = card.expires_at.clone();

        assert!(inbox
            .submit_secret(&card.id, &card.payload_hash, "sk-expired-test", &vault, &db)
            .is_err());
    }
}
