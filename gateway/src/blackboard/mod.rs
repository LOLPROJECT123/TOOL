use chrono::{Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardEdit {
    pub version: usize,
    pub actor_kind: String, // human | agent
    pub actor_name: String,
    pub model_id: Option<String>,
    pub est_cost_usd: f64,
    pub mode: String, // document | diagram | ide
    pub content: String,
    pub ts: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceInvite {
    pub id: String,
    pub path: String, // directory_sso | contacts | expiring_link
    pub target: String,
    pub role: String, // owner | admin | editor | commenter | viewer | guest
    pub shared_agent_cap_usd: Option<f64>,
    pub expires_at: String,
    pub revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlackboardDoc {
    pub id: String,
    pub title: String,
    pub mode: String, // document | diagram | ide
    pub content: String,
    pub version: usize,
    pub presence: Vec<String>,
    pub history: Vec<BoardEdit>,
    pub invites: Vec<WorkspaceInvite>,
}

#[derive(Clone)]
pub struct BlackboardState {
    pub docs: Arc<RwLock<Vec<BlackboardDoc>>>,
}

impl Default for BlackboardState {
    fn default() -> Self {
        let now = Utc::now().to_rfc3339();
        let initial = BlackboardDoc {
            id: "board_main".into(),
            title: "Project Architecture & Spec Blackboard".into(),
            mode: "document".into(),
            content: "# Shared Blackboard\n\nHumans and agents co-edit here with CRDT-ready versioning, Mermaid diagram-as-code, and per-edit attribution.".into(),
            version: 1,
            presence: vec!["Owner (Human)".into(), "Architect Agent (local)".into()],
            history: vec![BoardEdit {
                version: 1,
                actor_kind: "human".into(),
                actor_name: "Owner".into(),
                model_id: None,
                est_cost_usd: 0.0,
                mode: "document".into(),
                content: "# Shared Blackboard\n\nHumans and agents co-edit here with CRDT-ready versioning, Mermaid diagram-as-code, and per-edit attribution.".into(),
                ts: now,
            }],
            invites: Vec::new(),
        };
        Self {
            docs: Arc::new(RwLock::new(vec![initial])),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditBoardReq {
    pub actor_kind: String, // human | agent
    pub actor_name: String,
    pub model_id: Option<String>,
    pub est_cost_usd: Option<f64>,
    pub mode: Option<String>,
    pub append_or_replace: String, // append | replace
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateInviteReq {
    pub path: String, // directory_sso | contacts | expiring_link
    pub target: String,
    pub role: String,
    pub shared_agent_cap_usd: Option<f64>,
}

impl BlackboardState {
    pub fn apply_edit(&self, doc_id: &str, req: &EditBoardReq) -> Option<BlackboardDoc> {
        let mut docs = self.docs.write().unwrap();
        let doc = docs.iter_mut().find(|d| d.id == doc_id)?;
        if let Some(m) = &req.mode {
            doc.mode = m.clone();
        }
        if req.append_or_replace == "append" {
            doc.content = format!("{}\n\n{}", doc.content, req.content);
        } else {
            doc.content = req.content.clone();
        }
        doc.version += 1;
        if !doc.presence.contains(&req.actor_name) {
            doc.presence.push(req.actor_name.clone());
        }
        doc.history.push(BoardEdit {
            version: doc.version,
            actor_kind: req.actor_kind.clone(),
            actor_name: req.actor_name.clone(),
            model_id: req.model_id.clone(),
            est_cost_usd: req.est_cost_usd.unwrap_or(0.0),
            mode: doc.mode.clone(),
            content: doc.content.clone(),
            ts: Utc::now().to_rfc3339(),
        });
        Some(doc.clone())
    }

    pub fn restore_version(&self, doc_id: &str, target_version: usize) -> Option<BlackboardDoc> {
        let mut docs = self.docs.write().unwrap();
        let doc = docs.iter_mut().find(|d| d.id == doc_id)?;
        let snap = doc.history.iter().find(|h| h.version == target_version)?.clone();
        doc.content = snap.content.clone();
        doc.mode = snap.mode.clone();
        doc.version += 1;
        doc.history.push(BoardEdit {
            version: doc.version,
            actor_kind: "human".into(),
            actor_name: format!("Restore v{}", target_version),
            model_id: None,
            est_cost_usd: 0.0,
            mode: doc.mode.clone(),
            content: doc.content.clone(),
            ts: Utc::now().to_rfc3339(),
        });
        Some(doc.clone())
    }

    pub fn create_invite(&self, doc_id: &str, req: &CreateInviteReq) -> Option<WorkspaceInvite> {
        let mut docs = self.docs.write().unwrap();
        let doc = docs.iter_mut().find(|d| d.id == doc_id)?;
        let inv = WorkspaceInvite {
            id: Uuid::new_v4().to_string(),
            path: req.path.clone(),
            target: req.target.clone(),
            role: req.role.clone(),
            shared_agent_cap_usd: req.shared_agent_cap_usd,
            expires_at: (Utc::now() + ChronoDuration::days(7)).to_rfc3339(),
            revoked: false,
        };
        doc.invites.push(inv.clone());
        Some(inv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Phase 7 Acceptance Test: Human and agent edit the same doc; history shows who
    /// (and which agent/model at what cost) wrote every change, and snapshot restore works.
    #[test]
    fn phase7_human_and_agent_coedit_attribution() {
        let bb = BlackboardState::default();
        bb.apply_edit(
            "board_main",
            &EditBoardReq {
                actor_kind: "human".into(),
                actor_name: "Alice".into(),
                model_id: None,
                est_cost_usd: Some(0.0),
                mode: Some("document".into()),
                append_or_replace: "append".into(),
                content: "## Human Section\nGoals locked.".into(),
            },
        )
        .unwrap();

        let doc = bb
            .apply_edit(
                "board_main",
                &EditBoardReq {
                    actor_kind: "agent".into(),
                    actor_name: "Architect Agent".into(),
                    model_id: Some("claude-sonnet-4-20250514".into()),
                    est_cost_usd: Some(0.0012),
                    mode: Some("diagram".into()),
                    append_or_replace: "append".into(),
                    content: "```mermaid\nflowchart LR\n  Phone --> Gateway --> LocalLLM\n```".into(),
                },
            )
            .unwrap();

        assert_eq!(doc.version, 3);
        assert!(doc.history.iter().any(|h| h.actor_kind == "human" && h.actor_name == "Alice"));
        assert!(doc.history.iter().any(|h| {
            h.actor_kind == "agent"
                && h.model_id.as_deref() == Some("claude-sonnet-4-20250514")
                && h.est_cost_usd > 0.0
        }));

        let restored = bb.restore_version("board_main", 1).unwrap();
        assert_eq!(restored.version, 4);
        assert!(!restored.content.contains("mermaid"));
    }
}
