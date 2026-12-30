#![cfg_attr(not(test), allow(dead_code))]

//! Same-model harness A/B token-efficiency and cost-per-success claim evaluator.
//!
//! Evaluates paired task measurements strictly on common task IDs for the same
//! suite and model, using paired bootstrap confidence intervals from `stats`.

use super::stats::{bootstrap, BOOTSTRAP_SEED};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;

/// Minimum number of matched tasks required before issuing a reproducible verdict.
pub const MIN_REPRODUCIBLE_TASKS: usize = 20;

/// Maximum number of tasks permitted per arm in a single evaluation.
pub const MAX_TASKS: usize = 500;

/// Maximum permitted per-task cost in USD (matches `plan_guard::MAX_PLAN_SPEND_USD`).
pub const MAX_TASK_COST_USD: f64 = 1_000_000.0;

/// Maximum permitted character length for labels (suite name, provider, model, task id).
const MAX_LABEL_CHARS: usize = 128;

/// Identifying metadata for one arm of a same-model A/B evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmMeta {
    pub suite_name: String,
    pub suite_version: u32,
    pub provider: String,
    pub model_id: String,
}

/// Measured outcome for a single task within an evaluation arm.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskMeasurement {
    pub task_id: String,
    pub passed: bool,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

/// Efficiency claim being tested against paired A/B measurements.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClaimSpec {
    pub claimed_token_savings_pct: f64,
    pub max_solve_rate_drop_pp: f64,
}

/// Honest statistical verdict for an efficiency claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimVerdict {
    Reproduced,
    Refuted,
    Inconclusive,
    InsufficientTasks,
}

/// Aggregate metrics for one arm over the matched task subset.
#[derive(Debug, Clone, PartialEq)]
pub struct ArmTotals {
    pub matched_tasks: usize,
    pub solved: usize,
    pub solve_rate: f64,
    pub total_tokens: u64,
    pub total_cost_usd: f64,
    pub cost_per_success_usd: Option<f64>,
}

/// Result of a same-model A/B token-efficiency evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct AbEfficiencyReport {
    pub matched_tasks: usize,
    pub arm_a: ArmTotals,
    pub arm_b: ArmTotals,
    pub overall_token_savings_pct: Option<f64>,
    pub token_savings_pct_ci_95: Option<(f64, f64)>,
    pub solve_diff_ci_95: (f64, f64),
    pub verdict: ClaimVerdict,
    pub eval_digest: String,
}

/// Errors returned when A/B evaluation inputs fail strict validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbError {
    InvalidInput(&'static str),
    SuiteMismatch,
    ModelMismatch,
    DuplicateTaskId(String),
    TooManyTasks,
}

impl fmt::Display for AbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AbError::InvalidInput(field) => write!(f, "invalid input: {field}"),
            AbError::SuiteMismatch => write!(f, "suite name or version mismatch between arms"),
            AbError::ModelMismatch => write!(f, "provider or model mismatch between arms"),
            AbError::DuplicateTaskId(id) => write!(f, "duplicate task id: {id}"),
            AbError::TooManyTasks => write!(f, "task count exceeds maximum of {MAX_TASKS}"),
        }
    }
}

impl std::error::Error for AbError {}

fn validate_label<'a>(value: &'a str, field: &'static str) -> Result<&'a str, AbError> {
    if value.chars().any(|c| c.is_control() || crate::pr_feedback::classify::is_hidden(c)) {
        return Err(AbError::InvalidInput(field));
    }
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_LABEL_CHARS {
        return Err(AbError::InvalidInput(field));
    }
    Ok(trimmed)
}

struct NormalizedMeta<'a> {
    suite_name: &'a str,
    suite_version: u32,
    provider: String,
    model_id: String,
}

fn validate_meta(meta: &ArmMeta) -> Result<NormalizedMeta<'_>, AbError> {
    let suite_name = validate_label(&meta.suite_name, "suite_name")?;
    let provider = validate_label(&meta.provider, "provider")?.to_lowercase();
    let model_id = validate_label(&meta.model_id, "model_id")?.to_lowercase();
    if meta.suite_version < 1 {
        return Err(AbError::InvalidInput("suite_version"));
    }
    Ok(NormalizedMeta {
        suite_name,
        suite_version: meta.suite_version,
        provider,
        model_id,
    })
}

fn validate_claim(claim: &ClaimSpec) -> Result<(), AbError> {
    if !claim.claimed_token_savings_pct.is_finite()
        || !(claim.claimed_token_savings_pct > 0.0 && claim.claimed_token_savings_pct <= 100.0)
    {
        return Err(AbError::InvalidInput("claimed_token_savings_pct"));
    }
    if !claim.max_solve_rate_drop_pp.is_finite()
        || !(claim.max_solve_rate_drop_pp >= 0.0 && claim.max_solve_rate_drop_pp <= 100.0)
    {
        return Err(AbError::InvalidInput("max_solve_rate_drop_pp"));
    }
    Ok(())
}

fn index_tasks(tasks: &[TaskMeasurement]) -> Result<BTreeMap<&str, &TaskMeasurement>, AbError> {
    if tasks.len() > MAX_TASKS {
        return Err(AbError::TooManyTasks);
    }
    let mut map: BTreeMap<&str, &TaskMeasurement> = BTreeMap::new();
    for task in tasks {
        let id = validate_label(&task.task_id, "task_id")?;
        if !task.cost_usd.is_finite() || task.cost_usd < 0.0 || task.cost_usd > MAX_TASK_COST_USD {
            return Err(AbError::InvalidInput("cost_usd"));
        }
        if map.insert(id, task).is_some() {
            return Err(AbError::DuplicateTaskId(id.to_string()));
        }
    }
    Ok(map)
}

fn compute_arm_totals(matched_tasks: usize, solved: usize, total_tokens: u64, total_cost_usd: f64) -> ArmTotals {
    let solve_rate = if matched_tasks == 0 {
        0.0
    } else {
        solved as f64 / matched_tasks as f64
    };
    let cost_per_success_usd = if solved == 0 {
        None
    } else {
        Some(total_cost_usd / solved as f64)
    };
    ArmTotals {
        matched_tasks,
        solved,
        solve_rate,
        total_tokens,
        total_cost_usd,
        cost_per_success_usd,
    }
}

fn hash_str(hasher: &mut Sha256, s: &str) {
    hasher.update((s.len() as u64).to_le_bytes());
    hasher.update(s.as_bytes());
}

fn normalize_zero(x: f64) -> f64 {
    if x == 0.0 { 0.0 } else { x }
}

fn compute_digest(
    meta: &NormalizedMeta<'_>,
    claim: &ClaimSpec,
    pairs: &[(&str, &TaskMeasurement, &TaskMeasurement)],
) -> String {
    let mut hasher = Sha256::new();
    hash_str(&mut hasher, "ab_efficiency_v1");
    hash_str(&mut hasher, meta.suite_name);
    hasher.update(meta.suite_version.to_le_bytes());
    hash_str(&mut hasher, &meta.provider);
    hash_str(&mut hasher, &meta.model_id);
    hasher.update(normalize_zero(claim.claimed_token_savings_pct).to_le_bytes());
    hasher.update(normalize_zero(claim.max_solve_rate_drop_pp).to_le_bytes());
    hasher.update((pairs.len() as u64).to_le_bytes());
    for (id, a, b) in pairs {
        hash_str(&mut hasher, id);
        hasher.update([u8::from(a.passed), u8::from(b.passed)]);
        hasher.update(a.total_tokens.to_le_bytes());
        hasher.update(normalize_zero(a.cost_usd).to_le_bytes());
        hasher.update(b.total_tokens.to_le_bytes());
        hasher.update(normalize_zero(b.cost_usd).to_le_bytes());
    }
    hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Evaluates whether arm B reproduces a claimed token-efficiency improvement over
/// arm A on the same suite and model without exceeding the allowed solve-rate drop.
pub fn evaluate_same_model_ab(
    arm_a_meta: &ArmMeta,
    arm_b_meta: &ArmMeta,
    arm_a_tasks: &[TaskMeasurement],
    arm_b_tasks: &[TaskMeasurement],
    claim: &ClaimSpec,
) -> Result<AbEfficiencyReport, AbError> {
    let meta_a = validate_meta(arm_a_meta)?;
    let meta_b = validate_meta(arm_b_meta)?;

    if meta_a.suite_name != meta_b.suite_name || meta_a.suite_version != meta_b.suite_version {
        return Err(AbError::SuiteMismatch);
    }
    if meta_a.provider != meta_b.provider || meta_a.model_id != meta_b.model_id {
        return Err(AbError::ModelMismatch);
    }

    validate_claim(claim)?;

    let map_a = index_tasks(arm_a_tasks)?;
    let map_b = index_tasks(arm_b_tasks)?;
    let a_len = map_a.len();
    let b_len = map_b.len();

    let mut pairs: Vec<(&str, &TaskMeasurement, &TaskMeasurement)> = Vec::new();
    let mut savings_ratios: Vec<f64> = Vec::new();
    let mut solve_diffs: Vec<f64> = Vec::new();

    let mut a_solved: usize = 0;
    let mut b_solved: usize = 0;
    let mut a_tokens: u64 = 0;
    let mut b_tokens: u64 = 0;
    let mut a_cost: f64 = 0.0;
    let mut b_cost: f64 = 0.0;
    let mut has_zero_a_regression = false;

    for (id, a) in map_a {
        if let Some(&b) = map_b.get(id) {
            if a.passed {
                a_solved += 1;
            }
            if b.passed {
                b_solved += 1;
            }
            a_tokens = a_tokens
                .checked_add(a.total_tokens)
                .ok_or(AbError::InvalidInput("total_tokens"))?;
            b_tokens = b_tokens
                .checked_add(b.total_tokens)
                .ok_or(AbError::InvalidInput("total_tokens"))?;
            a_cost += a.cost_usd;
            b_cost += b.cost_usd;

            if a.total_tokens > 0 {
                let ratio = ((a.total_tokens as f64 - b.total_tokens as f64) / a.total_tokens as f64) * 100.0;
                savings_ratios.push(ratio);
            } else if b.total_tokens > 0 {
                has_zero_a_regression = true;
            }
            solve_diffs.push((i32::from(b.passed) - i32::from(a.passed)) as f64);
            pairs.push((id, a, b));
        }
    }

    let matched_tasks = pairs.len();
    let arm_a = compute_arm_totals(matched_tasks, a_solved, a_tokens, a_cost);
    let arm_b = compute_arm_totals(matched_tasks, b_solved, b_tokens, b_cost);

    let overall_token_savings_pct = if arm_a.total_tokens == 0 {
        None
    } else {
        Some(((arm_a.total_tokens as f64 - arm_b.total_tokens as f64) / arm_a.total_tokens as f64) * 100.0)
    };

    let token_savings_pct_ci_95 = if savings_ratios.is_empty() {
        None
    } else {
        Some(bootstrap(&savings_ratios, BOOTSTRAP_SEED))
    };
    let solve_diff_ci_95 = bootstrap(&solve_diffs, BOOTSTRAP_SEED);

    let verdict = if matched_tasks < MIN_REPRODUCIBLE_TASKS {
        ClaimVerdict::InsufficientTasks
    } else if arm_a.total_tokens == 0 || savings_ratios.len() < MIN_REPRODUCIBLE_TASKS {
        ClaimVerdict::Inconclusive
    } else if let Some(savings_ci) = token_savings_pct_ci_95 {
        let min_allowed_diff = -(claim.max_solve_rate_drop_pp / 100.0);
        let no_attrition = matched_tasks == a_len && matched_tasks == b_len;
        let overall_meets_claim = overall_token_savings_pct.is_some_and(|s| s >= claim.claimed_token_savings_pct);
        let solve_rate_meets_claim = (arm_b.solve_rate - arm_a.solve_rate) >= min_allowed_diff;
        if !has_zero_a_regression
            && no_attrition
            && overall_meets_claim
            && solve_rate_meets_claim
            && solve_diff_ci_95.0 >= min_allowed_diff
            && savings_ci.0 >= claim.claimed_token_savings_pct
        {
            ClaimVerdict::Reproduced
        } else if overall_token_savings_pct.is_some_and(|s| s < 0.0)
            || savings_ci.1 < claim.claimed_token_savings_pct
            || solve_diff_ci_95.1 < min_allowed_diff
        {
            ClaimVerdict::Refuted
        } else {
            ClaimVerdict::Inconclusive
        }
    } else {
        ClaimVerdict::Inconclusive
    };

    let eval_digest = compute_digest(&meta_a, claim, &pairs);

    Ok(AbEfficiencyReport {
        matched_tasks,
        arm_a,
        arm_b,
        overall_token_savings_pct,
        token_savings_pct_ci_95,
        solve_diff_ci_95,
        verdict,
        eval_digest,
    })
}

#[cfg(test)]
#[path = "ab_efficiency_tests.rs"]
mod tests;
