pub mod pareto;
pub mod strategist;

use crate::providers::{approx_tokens, is_third_party_api};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskType {
    Extraction,
    Formatting,
    Coding,
    Planning,
    Research,
    Writing,
    HighStakes,
    General,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    CheapLocal,
    MidLocal,
    StrongLocal,
    CheapApi,
    StrongApi,
    FrontierApi,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteRequest {
    pub prompt: String,
    pub mode: String,          // Low | Medium | High | Max | Auto
    pub privacy_class: String, // local_only | fleet | self_hosted | api_ok
    pub step_role: Option<String>, // optional per-step role inside agent loops (extract, plan, code, verify)
    pub max_budget_usd: Option<f64>,
    pub active_concurrency: Option<usize>,
    pub measured_spec_acceptance: Option<f64>,
    pub available_api_providers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteCandidate {
    pub provider: String,
    pub model_id: String,
    pub tier: Tier,
    pub est_cost_usd: f64,
    pub score: f64,
    pub eligible: bool,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeculativeGate {
    pub enabled: bool,
    pub mode: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteDecision {
    pub id: String,
    pub task_type: TaskType,
    pub mode: String,
    pub privacy_class: String,
    pub chosen_provider: String,
    pub chosen_model: String,
    pub tier: Tier,
    pub strategy: String, // solo | vote | verifier_in_the_loop | cascade | proposer_critic_revise
    pub est_cost_usd: f64,
    pub est_tokens: i64,
    pub escalation_path: Vec<String>,
    pub speculative_gate: SpeculativeGate,
    pub reason: String,
    pub candidates: Vec<RouteCandidate>,
    /// What decided `task_type`: `step_role`, `keywords` or `decision_lane`.
    #[serde(default)]
    pub classified_by: String,
}

/// Fast deterministic keyword + structure classifier (runs in microseconds; feeds predictive preload while typing).
pub fn classify_task(prompt: &str, step_role: Option<&str>) -> TaskType {
    if let Some(t) = step_role.and_then(step_role_task) {
        return t;
    }
    keyword_task(prompt)
}

/// The task type an explicit per-step role names, if it names one.
pub fn step_role_task(role: &str) -> Option<TaskType> {
    Some(match role.to_lowercase().as_str() {
        "extract" | "extraction" | "triage" | "classify" | "parse" => TaskType::Extraction,
        "format" | "formatting" | "summarize" => TaskType::Formatting,
        "plan" | "planner" | "architect" | "orchestrate" | "design" => TaskType::Planning,
        "code" | "coder" | "implement" | "implementer" | "debug" => TaskType::Coding,
        "research" | "researcher" => TaskType::Research,
        _ => return None,
    })
}

impl TaskType {
    /// Every task type, by its snake_case name (the decision lane's labels).
    pub const ALL: &'static [(&'static str, TaskType)] = &[
        ("extraction", TaskType::Extraction),
        ("formatting", TaskType::Formatting),
        ("coding", TaskType::Coding),
        ("planning", TaskType::Planning),
        ("research", TaskType::Research),
        ("writing", TaskType::Writing),
        ("high_stakes", TaskType::HighStakes),
        ("general", TaskType::General),
    ];

    pub fn from_label(label: &str) -> Option<TaskType> {
        Self::ALL.iter().find(|(n, _)| *n == label).map(|(_, t)| t.clone())
    }
}

/// The keyword classifier alone (no step role).
pub fn keyword_task(prompt: &str) -> TaskType {
    let lower = prompt.to_lowercase();
    if lower.contains("medical")
        || lower.contains("diagnosis")
        || lower.contains("legal contract")
        || lower.contains("tax filing")
        || lower.contains("wire transfer")
    {
        return TaskType::HighStakes;
    }
    if lower.contains("extract")
        || lower.contains("parse json")
        || lower.contains("csv")
        || lower.contains("classify")
        || lower.contains("pull out fields")
        || lower.contains("schema")
    {
        return TaskType::Extraction;
    }
    if lower.contains("architecture")
        || lower.contains("plan ")
        || lower.contains("roadmap")
        || lower.contains("design a system")
        || lower.contains("migration strategy")
        || lower.contains("tradeoff")
    {
        return TaskType::Planning;
    }
    if lower.contains("function")
        || lower.contains("rust")
        || lower.contains("typescript")
        || lower.contains("python")
        || lower.contains("refactor")
        || lower.contains("bug")
        || lower.contains("unit test")
        || lower.contains("sql")
    {
        return TaskType::Coding;
    }
    if lower.contains("research") || lower.contains("compare") || lower.contains("literature") {
        return TaskType::Research;
    }
    if lower.contains("format") || lower.contains("reformat") || lower.contains("bullet points") {
        return TaskType::Formatting;
    }
    if lower.contains("draft") || lower.contains("email") || lower.contains("blog") {
        return TaskType::Writing;
    }
    TaskType::General
}

/// Speculative decoding acceptance gate: off at high concurrency (>2) or low acceptance (<0.60).
pub fn evaluate_speculative_gate(
    task_type: &TaskType,
    concurrency: usize,
    measured_acceptance: Option<f64>,
) -> SpeculativeGate {
    if concurrency > 2 {
        return SpeculativeGate {
            enabled: false,
            mode: "off".into(),
            reason: format!(
                "Disabled at concurrency={} (speculative decoding slows throughput under batch saturation).",
                concurrency
            ),
        };
    }
    if let Some(acc) = measured_acceptance {
        if acc < 0.60 {
            return SpeculativeGate {
                enabled: false,
                mode: "off".into(),
                reason: format!(
                    "Disabled: measured acceptance {:.0}% < 60% floor.",
                    acc * 100.0
                ),
            };
        }
    }
    let mode = match task_type {
        TaskType::Coding | TaskType::Extraction | TaskType::Formatting => "ngram-mod",
        _ => "mtp_or_draft",
    };
    SpeculativeGate {
        enabled: true,
        mode: mode.into(),
        reason: format!(
            "Enabled ({}) at batch={} — lossless verification with expected 1.4-2.8x decode speedup.",
            mode,
            concurrency.max(1)
        ),
    }
}

/// Core auto-router: route-first, cascade-on-doubt, hard privacy & budget guardrails, explainable reason.
pub fn decide_route(req: &RouteRequest) -> RouteDecision {
    let by = if req.step_role.as_deref().and_then(step_role_task).is_some() { "step_role" } else { "keywords" };
    decide_route_as(req, classify_task(&req.prompt, req.step_role.as_deref()), by)
}

/// `decide_route` with the task type already decided (by `classified_by`:
/// `step_role`, `keywords` or `decision_lane`).
pub fn decide_route_as(req: &RouteRequest, task_type: TaskType, classified_by: &str) -> RouteDecision {
    let est_in = approx_tokens(&req.prompt).max(64);
    let est_out = match task_type {
        TaskType::Extraction | TaskType::Formatting => 180,
        TaskType::Coding | TaskType::Planning | TaskType::Research => 700,
        _ => 350,
    };
    // Whether the level refuses outside providers.
    let api_refused = crate::providers::privacy_refusal_for(&req.privacy_class, "claude", None).is_some();
    let budget_cap = req.max_budget_usd.unwrap_or(5.0);

    let has_claude = req.available_api_providers.iter().any(|p| p == "claude");
    let has_gemini = req.available_api_providers.iter().any(|p| p == "gemini");
    let has_openai = req.available_api_providers.iter().any(|p| p == "openai");

    // Pick preferred API provider when API is allowed (prefers user's configured Claude/Gemini)
    let strong_api = if has_claude {
        ("claude", "claude-sonnet-4-20250514", 2.0, 10.0)
    } else if has_gemini {
        ("gemini", "gemini-2.5-pro", 3.0, 15.0)
    } else if has_openai {
        ("openai", "gpt-4.1", 2.0, 10.0)
    } else {
        ("claude", "claude-sonnet-4-20250514", 2.0, 10.0)
    };

    let cheap_api = if has_gemini {
        ("gemini", "gemini-3.5-flash-lite", 0.75, 3.75)
    } else if has_claude {
        ("claude", "claude-3-5-haiku-latest", 0.10, 0.50)
    } else if has_openai {
        ("openai", "gpt-4.1-mini", 0.15, 0.60)
    } else {
        ("gemini", "gemini-3.5-flash-lite", 0.75, 3.75)
    };

    let raw_pool = vec![
        ("local_builtin", "qwen3-4b-local", Tier::CheapLocal, 0.0, 0.0),
        ("local_builtin", "qwen3-8b-local", Tier::MidLocal, 0.0, 0.0),
        ("local_builtin", "qwen3-30b-a3b-local", Tier::StrongLocal, 0.0, 0.0),
        (cheap_api.0, cheap_api.1, Tier::CheapApi, cheap_api.2, cheap_api.3),
        (strong_api.0, strong_api.1, Tier::StrongApi, strong_api.2, strong_api.3),
    ];

    let mut candidates = Vec::new();
    for (prov, mid, tier, in_r, out_r) in &raw_pool {
        let est_cost = ((est_in as f64) * in_r + (est_out as f64) * out_r) / 1_000_000.0;
        let is_api = is_third_party_api(prov);
        let eligible = if is_api && api_refused {
            false
        } else {
            est_cost <= budget_cap
        };
        let note = if is_api && api_refused {
            "Blocked by this privacy level".into()
        } else if est_cost > budget_cap {
            format!("Exceeds budget cap ${:.4}", budget_cap)
        } else if is_api {
            format!("API eligible (est. ${:.5})", est_cost)
        } else {
            "Local $0".into()
        };
        candidates.push(RouteCandidate {
            provider: (*prov).to_string(),
            model_id: (*mid).to_string(),
            tier: tier.clone(),
            est_cost_usd: (est_cost * 1_000_000.0).round() / 1_000_000.0,
            score: 0.0,
            eligible,
            note,
        });
    }

    // Target tier by efficiency mode + task type (high-stakes never allows Low downgrade)
    let effective_mode = if task_type == TaskType::HighStakes && req.mode == "Low" {
        "High".to_string()
    } else {
        req.mode.clone()
    };

    let (desired_tier, strategy, tier_reason) = match effective_mode.as_str() {
        "Low" => (
            Tier::CheapLocal,
            "solo",
            "Low mode: cheapest fast local model, short context, cascade only on verifier failure.",
        ),
        "Medium" => (
            match task_type {
                TaskType::Extraction | TaskType::Formatting => Tier::CheapLocal,
                _ => Tier::MidLocal,
            },
            "cascade",
            "Medium mode: balanced local model with verifier-gated cascade on doubt.",
        ),
        "High" => (
            if api_refused {
                Tier::StrongLocal
            } else {
                Tier::StrongApi
            },
            "verifier_in_the_loop",
            "High mode: strong reasoning tier with deterministic verifier.",
        ),
        "Max" => (
            if api_refused {
                Tier::StrongLocal
            } else {
                Tier::StrongApi
            },
            "proposer_critic_revise",
            "Max mode: strongest eligible tier with cross-check critique + verification.",
        ),
        _ => {
            // Auto (default): per-task/per-step strength matching
            match task_type {
                TaskType::Extraction | TaskType::Formatting => (
                    Tier::CheapLocal,
                    "solo",
                    "Auto mode: extraction/formatting routed to cheap fast tier (low stakes, schema-verifiable).",
                ),
                TaskType::Planning | TaskType::HighStakes => (
                    if api_refused {
                        Tier::StrongLocal
                    } else {
                        Tier::StrongApi
                    },
                    "verifier_in_the_loop",
                    "Auto mode: planning/high-stakes routed to strong tier for architecture & judgment.",
                ),
                TaskType::Coding => (
                    if api_refused {
                        Tier::MidLocal
                    } else {
                        Tier::StrongApi
                    },
                    "cascade",
                    "Auto mode: coding routed to code-capable tier with test/verifier cascade.",
                ),
                TaskType::Research => (
                    if api_refused {
                        Tier::MidLocal
                    } else {
                        Tier::CheapApi
                    },
                    "vote",
                    "Auto mode: research routed to fast/mid tier with synthesis verification.",
                ),
                _ => (
                    Tier::MidLocal,
                    "cascade",
                    "Auto mode: general task starts on balanced local tier and escalates on doubt.",
                ),
            }
        }
    };

    // Select best eligible candidate matching desired_tier, else gracefully fall back to strongest eligible local
    let chosen = candidates
        .iter()
        .find(|c| c.eligible && c.tier == desired_tier)
        .or_else(|| candidates.iter().rev().find(|c| c.eligible && !is_third_party_api(&c.provider)))
        .or_else(|| candidates.first())
        .cloned()
        .unwrap();

    let mut escalation_path = vec!["local_builtin:qwen3-4b-local".to_string()];
    escalation_path.push("local_builtin:qwen3-30b-a3b-local".to_string());
    if !api_refused {
        escalation_path.push(format!("{}:{}", cheap_api.0, cheap_api.1));
        escalation_path.push(format!("{}:{}", strong_api.0, strong_api.1));
    }

    let spec_gate = evaluate_speculative_gate(
        &task_type,
        req.active_concurrency.unwrap_or(1),
        req.measured_spec_acceptance,
    );

    let privacy_note = if api_refused {
        "Privacy level enforced (API tiers excluded)."
    } else {
        "API tiers eligible within budget cap."
    };

    let reason = format!(
        "{} Chosen: {}:{} ({:?}, est. ${:.5}). {}",
        tier_reason, chosen.provider, chosen.model_id, chosen.tier, chosen.est_cost_usd, privacy_note
    );

    RouteDecision {
        id: Uuid::new_v4().to_string(),
        task_type,
        mode: effective_mode,
        privacy_class: req.privacy_class.clone(),
        chosen_provider: chosen.provider,
        chosen_model: chosen.model_id,
        tier: chosen.tier,
        strategy: strategy.to_string(),
        est_cost_usd: chosen.est_cost_usd,
        est_tokens: est_in + est_out,
        escalation_path,
        speculative_gate: spec_gate,
        reason,
        candidates,
        classified_by: classified_by.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Phase 2 Acceptance Test: Router sends extraction to cheap tier and planning to strong tier,
    /// with a visible reason per step, and local_only never routes to API.
    #[test]
    fn phase2_router_sends_extraction_cheap_and_planning_strong() {
        let extract = decide_route(&RouteRequest {
            prompt: "Extract the invoice number, date, and total as JSON from this receipt.".into(),
            mode: "Auto".into(),
            privacy_class: "api_ok".into(),
            step_role: None,
            max_budget_usd: Some(2.0),
            active_concurrency: Some(1),
            measured_spec_acceptance: Some(0.78),
            available_api_providers: vec!["claude".into(), "gemini".into()],
        });
        assert_eq!(extract.task_type, TaskType::Extraction);
        assert_eq!(extract.tier, Tier::CheapLocal);
        assert!(extract.reason.contains("extraction"));
        assert!(extract.speculative_gate.enabled);

        let plan = decide_route(&RouteRequest {
            prompt: "Design a system architecture and migration strategy for our multi-region database.".into(),
            mode: "Auto".into(),
            privacy_class: "api_ok".into(),
            step_role: None,
            max_budget_usd: Some(2.0),
            active_concurrency: Some(4),
            measured_spec_acceptance: Some(0.78),
            available_api_providers: vec!["claude".into(), "gemini".into()],
        });
        assert_eq!(plan.task_type, TaskType::Planning);
        assert_eq!(plan.tier, Tier::StrongApi);
        assert_eq!(plan.chosen_provider, "claude");
        // High concurrency disables speculative decoding
        assert!(!plan.speculative_gate.enabled);

        // Local-only privacy pin MUST block API even for planning
        let plan_local = decide_route(&RouteRequest {
            prompt: "Design a system architecture for confidential internal ledger.".into(),
            mode: "Auto".into(),
            privacy_class: "local_only".into(),
            step_role: None,
            max_budget_usd: Some(2.0),
            active_concurrency: Some(1),
            measured_spec_acceptance: None,
            available_api_providers: vec!["claude".into(), "gemini".into()],
        });
        assert_eq!(plan_local.tier, Tier::StrongLocal);
        assert!(!is_third_party_api(&plan_local.chosen_provider));
    }

    #[test]
    fn linked_devices_and_my_own_computers_keep_outside_providers_out() {
        for class in ["fleet", "self_hosted"] {
            let plan = decide_route(&RouteRequest {
                prompt: "Design a system architecture and migration strategy for our multi-region database.".into(),
                mode: "Auto".into(),
                privacy_class: class.into(),
                step_role: None,
                max_budget_usd: Some(2.0),
                active_concurrency: Some(1),
                measured_spec_acceptance: None,
                available_api_providers: vec!["claude".into(), "gemini".into()],
            });
            assert_eq!(plan.tier, Tier::StrongLocal, "{class}");
            assert!(!is_third_party_api(&plan.chosen_provider), "{class}");
            assert!(plan.candidates.iter().all(|c| !c.eligible || !is_third_party_api(&c.provider)), "{class}");
            assert!(plan.escalation_path.iter().all(|step| step.starts_with("local_builtin:")), "{class}");
            assert!(plan.reason.contains("Privacy level enforced"), "{class}: {}", plan.reason);
        }
    }
}
