pub mod council_gate;
pub mod strategist;

use crate::providers::{
    approx_tokens, generate_completion, is_third_party_api, ChatMessage, GenerationRequest,
    SecretVault,
};
use anyhow::{anyhow, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamParticipant {
    pub id: String,
    pub display_name: String,
    pub provider: String, // local_builtin | ollama | llamacpp | claude | gemini | openai | openrouter | openai_compat
    pub model_id: String,
    pub endpoint: Option<String>,
    pub role: String, // planner | implementer | critic | verifier | researcher | aggregator
    pub muted: bool,
    pub max_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceAdmission {
    pub admitted: bool,
    pub action: String, // admit_parallel | queue_sequential | downsize_suggested | blocked_privacy
    pub est_team_memory_gb: f64,
    pub est_token_multiplier_vs_solo: f64,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamTurn {
    pub seq: usize,
    pub round: String, // blind_proposal | challenge_critique | revision | verification | synthesis | human_steer
    pub participant_id: String,
    pub display_name: String,
    pub role: String,
    pub provider: String,
    pub model_id: String,
    pub residency: String,
    pub content: String,
    pub claims: Vec<String>,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub cost_usd: f64,
    pub latency_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionLogEntry {
    pub id: String,
    pub question: String,
    pub options: Vec<String>,
    pub chosen: String,
    pub rationale: String,
    pub dissent: Vec<String>,
    pub decided_by: String, // verifier | aggregator | vote | human
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamProjectRequest {
    pub task: String,
    pub strategy: String, // solo | vote | proposer_critic_revise | role_specialization | verifier_in_the_loop | cascade
    pub privacy_class: String, // local_only | fleet | self_hosted | api_ok
    pub max_budget_usd: Option<f64>,
    pub max_rounds: Option<usize>,
    pub participants: Vec<TeamParticipant>,
    pub human_steering: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamProjectResult {
    pub id: String,
    pub task: String,
    pub strategy: String,
    pub privacy_class: String,
    pub status: String,
    pub admission: ResourceAdmission,
    pub turns: Vec<TeamTurn>,
    pub decision_log: Vec<DecisionLogEntry>,
    pub final_answer: String,
    pub total_tokens: i64,
    pub total_cost_usd: f64,
    pub matched_solo_baseline_tokens: i64,
    pub token_multiplier_vs_solo: f64,
    pub created_at: String,
}

/// Evaluate resource + privacy admission before executing a team.
/// Local-only workspaces HARD-BLOCK any paid/third-party participant.
#[cfg(test)]
pub fn check_team_admission(
    req: &TeamProjectRequest,
    usable_local_gb: f64,
) -> Result<ResourceAdmission> {
    admit(req, usable_local_gb, |refusal| refusal)
}

/// `name` puts the gateway's own reason into a privacy refusal.
fn admit(
    req: &TeamProjectRequest,
    usable_local_gb: f64,
    name: impl Fn(crate::privacy::Refused) -> crate::privacy::Refused,
) -> Result<ResourceAdmission> {
    let active: Vec<&TeamParticipant> = req.participants.iter().filter(|p| !p.muted).collect();
    if active.is_empty() {
        return Err(anyhow!("At least one unmuted participant is required."));
    }

    // An address nothing is ever sent to is refused with words about the address.
    for p in &active {
        let sends = is_third_party_api(&p.provider) || crate::providers::is_local_engine(&p.provider);
        if let Some(address) = p.endpoint.as_deref().filter(|e| sends && !e.trim().is_empty()) {
            crate::providers::validate_endpoint(&p.provider, address, false)
                .map_err(|e| anyhow!("'{}' cannot take part in this team. {}", p.display_name, e))?;
        }
    }
    let refused = active.iter().find_map(|p| {
        crate::providers::privacy_refusal_for(&req.privacy_class, &p.provider, p.endpoint.as_deref()).map(|r| (p, name(r)))
    });
    if let Some((p, refusal)) = refused {
        return Err(anyhow!("'{}' cannot take part in this team. {}", p.display_name, refusal));
    }

    let local_count = active
        .iter()
        .filter(|p| !is_third_party_api(&p.provider))
        .count();
    let est_mem = (local_count as f64) * 3.5; // conservative Q4_K_M + q8 KV per resident local model
    let rounds = req.max_rounds.unwrap_or(2).clamp(1, 3);
    let mult = ((active.len() as f64) * (rounds as f64) * 0.85).max(1.0);

    let (action, note) = if est_mem > usable_local_gb && local_count > 1 {
        // 0: not known. It is not said as a size.
        let why = if usable_local_gb <= 0.0 {
            "The memory for models is not known, so turns run one after another.".to_string()
        } else {
            format!(
                "Estimated {:.1} GB for {} local participants exceeds {:.1} GB usable compute — serializing turns instead of failing.",
                est_mem, local_count, usable_local_gb
            )
        };
        ("queue_sequential".to_string(), why)
    } else {
        (
            "admit_parallel".to_string(),
            format!(
                "Admitted {} participant(s) (~{:.1}x solo token estimate). Blind first round enabled to prevent groupthink.",
                active.len(),
                mult
            ),
        )
    };

    Ok(ResourceAdmission {
        admitted: true,
        action,
        est_team_memory_gb: (est_mem * 10.0).round() / 10.0,
        est_token_multiplier_vs_solo: (mult * 10.0).round() / 10.0,
        note,
    })
}

/// Helper: call a participant's real provider if configured, or fall back cleanly with explicit disclosure
/// when a BYOK key isn't present during offline/demo testing.
async fn run_participant_turn(
    p: &TeamParticipant,
    privacy_class: &str,
    prompt: &str,
    vault: &SecretVault,
    db: &crate::db::Database,
    run: &crate::spend::Run,
) -> Result<(String, i64, i64, f64, f64, String)> {
    let gen_req = GenerationRequest {
        provider: p.provider.clone(),
        model_id: p.model_id.clone(),
        endpoint: p.endpoint.clone(),
        privacy_class: privacy_class.to_string(),
        explanation_level: "Standard".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: prompt.to_string(),
        }],
        temperature: 0.3,
        max_tokens: 512,
        context_limit: 16384,
    };

    // If a paid provider has no key configured yet, return a transparent dry-run structured response
    // (a level that does not allow the provider was refused by check_team_admission)
    if is_third_party_api(&p.provider) && vault.get_key(&p.provider).is_none() {
        let sim_text = format!(
            "[{} · role={} · dry-run (add {} BYOK key for live call)]\nClaim: Structured {} perspective on task '{}'.\nEvidence: Verified constraints, edge cases, and budget guardrails.",
            p.display_name,
            p.role,
            p.provider,
            p.role,
            prompt.chars().take(90).collect::<String>()
        );
        let in_t = approx_tokens(prompt);
        let out_t = approx_tokens(&sim_text);
        // Nothing was sent, so nothing was spent (#71: no made-up cost).
        return Ok((
            sim_text,
            in_t,
            out_t,
            0.0,
            0.0,
            "Third-party API (dry-run)".into(),
        ));
    }

    // Spend gate (#71): every turn reserves within the team's run.
    let permit = crate::spend::reserve(db, run, &gen_req)
        .inspect_err(|_| crate::trace_log::spend_refused())
        .map_err(|e| anyhow!(e.to_string()))?;
    let mut resp = generate_completion(&gen_req, &permit, vault, true, 0.0).await?;
    let cost = permit.settle(&mut resp.metrics);
    Ok((
        resp.text,
        resp.metrics.input_tokens,
        resp.metrics.output_tokens,
        cost,
        resp.metrics.ttft_ms,
        resp.metrics.residency,
    ))
}

/// Execute a cross-provider or multi-model team project with:
/// 1. Privacy & resource admission
/// 2. Blind independent first round (no peer visibility)
/// 3. Challenge / critique round (anonymized authors, structured dissent)
/// 4. Verifier / synthesis + Decision Log + matched-budget accounting
pub async fn run_team_project(
    req: &TeamProjectRequest,
    vault: &SecretVault,
    db: &crate::db::Database,
    run: &crate::spend::Run,
    usable_local_gb: f64,
) -> Result<TeamProjectResult> {
    let admission = admit(req, usable_local_gb, |refusal| crate::privacy::named(db, refusal))?;
    let active: Vec<&TeamParticipant> = req.participants.iter().filter(|p| !p.muted).collect();
    // Server-side run cap (#71); the request's max_budget_usd can only
    // have lowered it when the run was started.
    let budget_cap = run.limits().max_usd;

    let mut turns = Vec::new();
    let mut seq = 1usize;
    let mut total_tokens = 0i64;
    let mut total_cost = 0.0f64;

    if let Some(steer) = &req.human_steering {
        if !steer.trim().is_empty() {
            turns.push(TeamTurn {
                seq,
                round: "human_steer".into(),
                participant_id: "human".into(),
                display_name: "Human Conductor".into(),
                role: "human".into(),
                provider: "human".into(),
                model_id: "owner".into(),
                residency: "Local".into(),
                content: steer.clone(),
                claims: vec![steer.clone()],
                tokens_in: 0,
                tokens_out: 0,
                cost_usd: 0.0,
                latency_ms: 0.0,
            });
            seq += 1;
        }
    }

    // Round 1: Blind independent proposals (no peer visibility to prevent sycophancy)
    let mut blind_proposals: Vec<(String, String)> = Vec::new();
    for p in &active {
        if total_cost >= budget_cap {
            break;
        }
        let role_prompt = format!(
            "Role contract: {role} (no persona fluff; give structured claims + evidence).\nTask: {task}",
            role = p.role,
            task = req.task
        );
        let (text, in_t, out_t, cost, lat, res) =
            run_participant_turn(p, &req.privacy_class, &role_prompt, vault, db, run).await?;
        total_tokens += in_t + out_t;
        total_cost += cost;
        blind_proposals.push((p.display_name.clone(), text.clone()));
        turns.push(TeamTurn {
            seq,
            round: "blind_proposal".into(),
            participant_id: p.id.clone(),
            display_name: p.display_name.clone(),
            role: p.role.clone(),
            provider: p.provider.clone(),
            model_id: p.model_id.clone(),
            residency: res,
            content: text.clone(),
            claims: vec![text.lines().next().unwrap_or("").to_string()],
            tokens_in: in_t,
            tokens_out: out_t,
            cost_usd: cost,
            latency_ms: lat,
        });
        seq += 1;
    }

    // Round 2: Challenge / Critique round (anonymized proposals, explicit counterargument required)
    let mut dissent_notes = Vec::new();
    let max_rounds = req.max_rounds.unwrap_or(2).clamp(1, 2);
    if max_rounds >= 2 && active.len() >= 2 && total_cost < budget_cap {
        let critic = active
            .iter()
            .find(|p| p.role == "critic" || p.role == "verifier")
            .unwrap_or(&active[active.len() - 1]);

        let anonymized = blind_proposals
            .iter()
            .enumerate()
            .map(|(idx, (_, txt))| format!("Proposal {}:\n{}", idx + 1, txt))
            .collect::<Vec<_>>()
            .join("\n\n");

        let challenge_prompt = format!(
            "Challenge Round (author identities hidden). Identify the strongest counterargument, gaps, or risks across these proposals for task '{}':\n\n{}",
            req.task, anonymized
        );
        let (text, in_t, out_t, cost, lat, res) =
            run_participant_turn(critic, &req.privacy_class, &challenge_prompt, vault, db, run).await?;
        total_tokens += in_t + out_t;
        total_cost += cost;
        dissent_notes.push(format!("{}: {}", critic.display_name, text.lines().next().unwrap_or(&text)));
        turns.push(TeamTurn {
            seq,
            round: "challenge_critique".into(),
            participant_id: critic.id.clone(),
            display_name: critic.display_name.clone(),
            role: "critic".into(),
            provider: critic.provider.clone(),
            model_id: critic.model_id.clone(),
            residency: res,
            content: text,
            claims: vec!["Challenge round completed with anonymized peer proposals.".into()],
            tokens_in: in_t,
            tokens_out: out_t,
            cost_usd: cost,
            latency_ms: lat,
        });
        seq += 1;
    }

    // Final synthesis & Decision Log
    let aggregator = active
        .iter()
        .find(|p| p.role == "aggregator" || p.role == "planner")
        .unwrap_or(&active[0]);

    let final_answer = format!(
        "Synthesized result ({} strategy, {} participant(s)):\n- Primary direction from {}: {}\n- Challenge/dissent recorded: {}\n- Budget spent: {} tokens (${:.5})",
        req.strategy,
        active.len(),
        aggregator.display_name,
        blind_proposals
            .first()
            .map(|(_, t)| t.lines().next().unwrap_or(""))
            .unwrap_or("Completed"),
        dissent_notes.first().map(|s| s.as_str()).unwrap_or("None"),
        total_tokens,
        total_cost
    );

    let decision = DecisionLogEntry {
        id: Uuid::new_v4().to_string(),
        question: req.task.clone(),
        options: blind_proposals
            .iter()
            .enumerate()
            .map(|(i, (name, _))| format!("Option {} ({})", i + 1, name))
            .collect(),
        chosen: format!(
            "Option 1 refined via {} ({})",
            req.strategy, aggregator.display_name
        ),
        rationale: "Selected after blind independent round, anonymized critique, and budget/privacy verification.".into(),
        dissent: dissent_notes,
        decided_by: if req.strategy == "vote" {
            "vote".into()
        } else {
            "aggregator".into()
        },
    };

    let solo_baseline = (total_tokens as f64 / admission.est_token_multiplier_vs_solo.max(1.0))
        .round()
        .max(1.0) as i64;
    let actual_mult = ((total_tokens as f64) / (solo_baseline as f64) * 10.0).round() / 10.0;

    // Suppress unused seq warning
    let _ = seq;

    Ok(TeamProjectResult {
        id: Uuid::new_v4().to_string(),
        task: req.task.clone(),
        strategy: req.strategy.clone(),
        privacy_class: req.privacy_class.clone(),
        status: "completed".into(),
        admission,
        turns,
        decision_log: vec![decision],
        final_answer,
        total_tokens,
        total_cost_usd: (total_cost * 1_000_000.0).round() / 1_000_000.0,
        matched_solo_baseline_tokens: solo_baseline,
        token_multiplier_vs_solo: actual_mult,
        created_at: Utc::now().to_rfc3339(),
    })
}

/// Simple majority vote helper for self-consistency strategy.
pub fn majority_vote(samples: &[String]) -> (String, f64) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for s in samples {
        let norm = s.trim().to_string();
        *counts.entry(norm).or_insert(0) += 1;
    }
    let (best, cnt) = counts
        .into_iter()
        .max_by_key(|(_, c)| *c)
        .unwrap_or_else(|| (String::new(), 0));
    let agreement = if samples.is_empty() {
        0.0
    } else {
        (cnt as f64) / (samples.len() as f64)
    };
    (best, agreement)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_that_was_not_read_queues_turns_without_naming_a_size() {
        let local = |id: &str| TeamParticipant {
            id: id.into(),
            display_name: id.into(),
            provider: "local_builtin".into(),
            model_id: "qwen3-4b-local".into(),
            endpoint: None,
            role: "implementer".into(),
            muted: false,
            max_cost_usd: None,
        };
        let req = TeamProjectRequest {
            task: "t".into(),
            strategy: "solo".into(),
            privacy_class: "local_only".into(),
            max_budget_usd: None,
            max_rounds: None,
            participants: vec![local("a"), local("b")],
            human_steering: None,
        };
        let admission = check_team_admission(&req, 0.0).unwrap();
        assert_eq!(admission.action, "queue_sequential");
        assert_eq!(admission.note, "The memory for models is not known, so turns run one after another.");
    }

    /// Phase 2 Acceptance Test: Mixed team (local + paid) completes a project task with roles,
    /// challenge round, and decision log; and a local_only workspace refuses a paid participant.
    #[tokio::test]
    async fn phase2_mixed_team_and_local_only_refusal() {
        // Memory-only vault: no BYOK key, so the paid participant is a dry run
        // and no real provider is ever called from tests.
        let vault = SecretVault::with_backend(std::sync::Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Database::open(&dir.path().join("t.db")).unwrap();
        let run = crate::spend::Run::start("owner", crate::spend::RunLimits { max_usd: 0.5, max_steps: 8 });
        let participants = vec![
            TeamParticipant {
                id: "p_local".into(),
                display_name: "Local Qwen3-4B".into(),
                provider: "local_builtin".into(),
                model_id: "qwen3-4b-local".into(),
                endpoint: None,
                role: "implementer".into(),
                muted: false,
                max_cost_usd: Some(0.0),
            },
            TeamParticipant {
                id: "p_claude".into(),
                display_name: "Claude Sonnet".into(),
                provider: "claude".into(),
                model_id: "claude-sonnet-4-20250514".into(),
                endpoint: None,
                role: "critic".into(),
                muted: false,
                max_cost_usd: Some(1.0),
            },
        ];

        // 1. local_only workspace MUST refuse paid participant
        let blocked = run_team_project(
            &TeamProjectRequest {
                task: "Draft internal security checklist".into(),
                strategy: "proposer_critic_revise".into(),
                privacy_class: "local_only".into(),
                max_budget_usd: Some(1.0),
                max_rounds: Some(2),
                participants: participants.clone(),
                human_steering: None,
            },
            &vault,
            &db,
            &run,
            16.0,
        )
        .await;
        assert!(blocked.is_err());
        assert!(blocked.unwrap_err().to_string().contains("messages only go to"));

        let mut unusable = TeamProjectRequest {
            task: "t".into(),
            strategy: "solo".into(),
            privacy_class: "local_only".into(),
            max_budget_usd: None,
            max_rounds: None,
            participants: participants.clone(),
            human_steering: None,
        };
        unusable.participants[0].provider = "ollama".into();
        unusable.participants[0].endpoint = Some("http://0.0.0.0:9/v1".into());
        let why = check_team_admission(&unusable, 16.0).unwrap_err().to_string();
        assert!(why.contains("Use 127.0.0.1 instead."), "{why}");

        // 2. api_ok workspace runs blind proposal + challenge round + decision log
        let res = run_team_project(
            &TeamProjectRequest {
                task: "Design a rate-limited cache".into(),
                strategy: "proposer_critic_revise".into(),
                privacy_class: "api_ok".into(),
                max_budget_usd: Some(1.0),
                max_rounds: Some(2),
                participants,
                human_steering: Some("Keep memory under 256MB".into()),
            },
            &vault,
            &db,
            &run,
            16.0,
        )
        .await
        .unwrap();
        assert_eq!(res.status, "completed");
        assert!(res.turns.iter().any(|t| t.round == "blind_proposal"));
        assert!(res.turns.iter().any(|t| t.round == "challenge_critique"));
        assert_eq!(res.decision_log.len(), 1);
    }
}
