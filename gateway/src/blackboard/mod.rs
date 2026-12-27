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
    /// None when it is not known what the edit cost.
    pub est_cost_usd: Option<f64>,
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
        // Empty until somebody writes on it.
        let initial = BlackboardDoc {
            id: "board_main".into(),
            title: "Blackboard".into(),
            mode: "document".into(),
            content: String::new(),
            version: 0,
            presence: Vec::new(),
            history: Vec::new(),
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
        if req.append_or_replace == "append" && !doc.content.is_empty() {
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
            // A person's edit costs nothing. For any other, no cost sent is not 0.
            est_cost_usd: req
                .est_cost_usd
                .or((req.actor_kind == "human").then_some(0.0)),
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
            est_cost_usd: Some(0.0),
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

        assert_eq!(doc.version, 2);
        assert!(doc.history.iter().any(|h| h.actor_kind == "human" && h.actor_name == "Alice"));
        assert!(doc.history.iter().any(|h| {
            h.actor_kind == "agent"
                && h.model_id.as_deref() == Some("claude-sonnet-4-20250514")
                && h.est_cost_usd == Some(0.0012)
        }));

        let restored = bb.restore_version("board_main", 1).unwrap();
        assert_eq!(restored.version, 3);
        assert!(!restored.content.contains("mermaid"));
    }

    fn edit_of(actor_kind: &str, sent: Option<f64>) -> EditBoardReq {
        EditBoardReq {
            actor_kind: actor_kind.into(),
            actor_name: "Someone".into(),
            model_id: None,
            est_cost_usd: sent,
            mode: None,
            append_or_replace: "append".into(),
            content: "A line".into(),
        }
    }

    fn cost_of(actor_kind: &str, sent: Option<f64>) -> Option<f64> {
        let doc = BlackboardState::default()
            .apply_edit("board_main", &edit_of(actor_kind, sent))
            .unwrap();
        doc.history.last().unwrap().est_cost_usd
    }

    #[test]
    fn an_agent_edit_without_a_cost_is_not_recorded_as_free() {
        assert_eq!(cost_of("agent", None), None);
        assert_eq!(cost_of("agent", Some(0.0)), Some(0.0));
        assert_eq!(cost_of("agent", Some(0.5)), Some(0.5));
    }

    #[test]
    fn a_persons_edit_and_a_restore_cost_nothing() {
        assert_eq!(cost_of("human", None), Some(0.0));
        let bb = BlackboardState::default();
        bb.apply_edit("board_main", &edit_of("agent", None))
            .unwrap();
        let doc = bb.restore_version("board_main", 1).unwrap();
        assert_eq!(doc.history.last().unwrap().est_cost_usd, Some(0.0));
    }

    #[test]
    fn the_board_starts_empty() {
        let bb = BlackboardState::default();
        let start = bb.docs.read().unwrap()[0].clone();
        assert_eq!(start.content, "");
        assert_eq!(start.version, 0);
        assert!(start.presence.is_empty());
        assert!(start.history.is_empty());
        assert!(start.invites.is_empty());
        let doc = bb
            .apply_edit("board_main", &edit_of("human", None))
            .unwrap();
        assert_eq!((doc.content.as_str(), doc.version), ("A line", 1));
    }

    #[test]
    fn an_edit_without_the_cost_field_still_loads() {
        let edit: BoardEdit = serde_json::from_str(
            r#"{"version":1,"actor_kind":"agent","actor_name":"A","model_id":null,"mode":"document","content":"x","ts":"t"}"#,
        )
        .unwrap();
        assert_eq!(edit.est_cost_usd, None);
        let req: EditBoardReq = serde_json::from_str(
            r#"{"actor_kind":"agent","actor_name":"A","append_or_replace":"append","content":"x"}"#,
        )
        .unwrap();
        assert_eq!((req.model_id, req.est_cost_usd), (None, None));
    }
}
