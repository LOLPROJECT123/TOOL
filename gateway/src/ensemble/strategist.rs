//! Bounded small-strategist loop (`AgentPilot + d1` pattern, Refs #44).
//!
//! Enforces hard caps on step count, consecutive failures, spend budget
//! (including in-flight pending reservations), local-only provider rules,
//! independent verifier separation, and repeated-failure loop detection.
//! Trace entries are redacted via [`crate::sandbox::redact_persisted`] and
//! bounded by [`MAX_SUMMARY_BYTES`] and [`MAX_TRACE_EVENTS`].

use crate::providers::is_third_party_api;
use crate::sandbox::redact_persisted;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[cfg(test)]
#[path = "strategist_tests.rs"]
mod strategist_tests;

pub const MAX_ALLOWED_STEPS: usize = 12;
pub const MAX_ALLOWED_CONSECUTIVE_FAILURES: usize = 3;
pub const MAX_TRACE_EVENTS: usize = 64;
pub const MAX_TARGET_FILES: usize = 64;
pub const MAX_SUMMARY_BYTES: usize = 1024;
pub const MAX_IDENT_CHARS: usize = 128;
pub const REPEAT_FAILURE_LIMIT: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopStatus {
    Running,
    PausedForHuman { reason: String },
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    Passed,
    Failed { reason: String },
    Aborted { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StrategistError {
    InvalidConfig(String),
    LoopNotRunning(String),
    LocalOnlyViolation(String),
    InvalidProposal(String),
    SelfVerificationForbidden,
    StepCapReached(usize),
    BudgetExceeded {
        spent_nano_usd: u128,
        requested_nano_usd: u128,
        max_budget_nano_usd: u128,
    },
    LoopDetected {
        fingerprint: String,
    },
    UnknownStep(u64),
    StepAlreadyResolved(u64),
}

impl fmt::Display for StrategistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid strategist config: {msg}"),
            Self::LoopNotRunning(status) => write!(f, "strategist loop is not running: {status}"),
            Self::LocalOnlyViolation(provider) => {
                write!(f, "local-only policy forbids third-party provider: {provider}")
            }
            Self::InvalidProposal(msg) => write!(f, "invalid step proposal: {msg}"),
            Self::SelfVerificationForbidden => {
                write!(f, "worker cannot self-verify its own step")
            }
            Self::StepCapReached(cap) => write!(f, "step cap reached ({cap})"),
            Self::BudgetExceeded {
                spent_nano_usd,
                requested_nano_usd,
                max_budget_nano_usd,
            } => write!(
                f,
                "budget exceeded: spent={spent_nano_usd} requested={requested_nano_usd} max={max_budget_nano_usd} nano-USD"
            ),
            Self::LoopDetected { fingerprint } => {
                write!(f, "repeated failure loop detected for action {fingerprint}")
            }
            Self::UnknownStep(seq) => write!(f, "unknown step sequence number: {seq}"),
            Self::StepAlreadyResolved(seq) => {
                write!(f, "step {seq} has already been resolved")
            }
        }
    }
}

impl std::error::Error for StrategistError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategistConfig {
    pub max_steps: usize,
    pub max_consecutive_failures: usize,
    pub max_budget_nano_usd: u128,
    pub local_only: bool,
    pub require_independent_verifier: bool,
}

impl StrategistConfig {
    pub fn validate(&self) -> Result<(), StrategistError> {
        if !(1..=MAX_ALLOWED_STEPS).contains(&self.max_steps) {
            return Err(StrategistError::InvalidConfig(format!(
                "max_steps must be in 1..={MAX_ALLOWED_STEPS}"
            )));
        }
        if !(1..=MAX_ALLOWED_CONSECUTIVE_FAILURES).contains(&self.max_consecutive_failures) {
            return Err(StrategistError::InvalidConfig(format!(
                "max_consecutive_failures must be in 1..={MAX_ALLOWED_CONSECUTIVE_FAILURES}"
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepProposal {
    pub worker_id: String,
    pub verifier_id: Option<String>,
    pub provider: String,
    pub model_id: String,
    pub target_files: Vec<String>,
    pub action_summary: String,
    pub estimated_cost_nano_usd: u128,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmittedStep {
    pub seq: u64,
    pub worker_id: String,
    pub action_fingerprint: String,
    pub reserved_cost_nano_usd: u128,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEntry {
    pub seq: u64,
    pub kind: String,
    pub worker_id: String,
    pub fingerprint: Option<String>,
    pub detail: String,
    pub cost_nano_usd: u128,
}

#[derive(Debug, Clone)]
struct PendingStep {
    worker_id: String,
    fingerprint: String,
    reserved_cost_nano_usd: u128,
}

#[derive(Debug, Clone)]
pub struct StrategistLoop {
    config: StrategistConfig,
    status: LoopStatus,
    next_seq: u64,
    steps_executed: usize,
    spent_nano_usd: u128,
    consecutive_failures: usize,
    pending_reservations: BTreeMap<u64, PendingStep>,
    resolved_steps: BTreeSet<u64>,
    failure_counts: BTreeMap<String, usize>,
    trace: Vec<TraceEntry>,
}

impl StrategistLoop {
    pub fn new(config: StrategistConfig) -> Result<Self, StrategistError> {
        config.validate()?;
        Ok(Self {
            config,
            status: LoopStatus::Running,
            next_seq: 1,
            steps_executed: 0,
            spent_nano_usd: 0,
            consecutive_failures: 0,
            pending_reservations: BTreeMap::new(),
            resolved_steps: BTreeSet::new(),
            failure_counts: BTreeMap::new(),
            trace: Vec::new(),
        })
    }

    pub fn status(&self) -> &LoopStatus {
        &self.status
    }

    pub fn steps_executed(&self) -> usize {
        self.steps_executed
    }

    pub fn spent_nano_usd(&self) -> u128 {
        self.spent_nano_usd
    }

    pub fn consecutive_failures(&self) -> usize {
        self.consecutive_failures
    }

    pub fn trace(&self) -> &[TraceEntry] {
        &self.trace
    }

    /// Compute a canonical length-prefixed SHA-256 fingerprint for a step proposal.
    /// Target file paths are normalized to POSIX `/`, trimmed, sorted, and deduplicated.
    pub fn compute_fingerprint(proposal: &StepProposal) -> String {
        let mut hasher = Sha256::new();
        hash_field(&mut hasher, proposal.worker_id.trim());
        hash_field(&mut hasher, &proposal.provider.trim().to_ascii_lowercase());
        hash_field(&mut hasher, proposal.model_id.trim());

        let mut files: Vec<String> = proposal
            .target_files
            .iter()
            .map(|p| p.trim().replace('\\', "/"))
            .filter(|p| !p.is_empty())
            .collect();
        files.sort();
        files.dedup();
        hasher.update((files.len() as u64).to_be_bytes());
        for file in &files {
            hash_field(&mut hasher, file);
        }

        hash_field(&mut hasher, proposal.action_summary.trim());
        let digest = hasher.finalize();
        hex_lower(&digest)
    }

    pub fn admit_step(&mut self, proposal: &StepProposal) -> Result<AdmittedStep, StrategistError> {
        if !matches!(self.status, LoopStatus::Running) {
            return Err(StrategistError::LoopNotRunning(status_label(&self.status)));
        }

        let worker_id = proposal.worker_id.trim();
        let provider_raw = proposal.provider.trim();
        let model_id = proposal.model_id.trim();
        let action_summary = proposal.action_summary.trim();

        if worker_id.is_empty() || worker_id.chars().count() > MAX_IDENT_CHARS {
            return Err(StrategistError::InvalidProposal(
                "worker_id must be non-empty and within length limit".to_string(),
            ));
        }
        if provider_raw.is_empty() || provider_raw.chars().count() > MAX_IDENT_CHARS {
            return Err(StrategistError::InvalidProposal(
                "provider must be non-empty and within length limit".to_string(),
            ));
        }
        if model_id.is_empty() || model_id.chars().count() > MAX_IDENT_CHARS {
            return Err(StrategistError::InvalidProposal(
                "model_id must be non-empty and within length limit".to_string(),
            ));
        }
        if action_summary.is_empty() {
            return Err(StrategistError::InvalidProposal(
                "action_summary must be non-empty".to_string(),
            ));
        }
        if proposal.target_files.len() > MAX_TARGET_FILES {
            return Err(StrategistError::InvalidProposal(format!(
                "target_files exceeds maximum of {MAX_TARGET_FILES}"
            )));
        }
        if let Some(ref verifier) = proposal.verifier_id {
            if verifier.trim().chars().count() > MAX_IDENT_CHARS {
                return Err(StrategistError::InvalidProposal(
                    "verifier_id exceeds length limit".to_string(),
                ));
            }
        }

        let provider_norm = provider_raw.to_ascii_lowercase();
        if self.config.local_only && is_third_party_api(&provider_norm) {
            return Err(StrategistError::LocalOnlyViolation(provider_norm));
        }

        if self.config.require_independent_verifier {
            if let Some(verifier) = proposal.verifier_id.as_deref().map(str::trim) {
                if !verifier.is_empty() && verifier.eq_ignore_ascii_case(worker_id) {
                    return Err(StrategistError::SelfVerificationForbidden);
                }
            }
        }

        if self.steps_executed >= self.config.max_steps {
            let reason = format!("step_cap_reached:{}", self.config.max_steps);
            self.status = LoopStatus::PausedForHuman {
                reason: reason.clone(),
            };
            self.push_trace(TraceEntry {
                seq: 0,
                kind: "paused_step_cap".to_string(),
                worker_id: sanitize_ident(worker_id),
                fingerprint: None,
                detail: sanitize_detail(&reason),
                cost_nano_usd: 0,
            });
            return Err(StrategistError::StepCapReached(self.config.max_steps));
        }

        let committed = self.committed_nano_usd();
        let would_exceed = match committed.and_then(|c| c.checked_add(proposal.estimated_cost_nano_usd))
        {
            Some(total) => total > self.config.max_budget_nano_usd,
            None => true,
        };
        if would_exceed {
            let reported_spent = self.spent_plus_pending_saturating();
            self.status = LoopStatus::PausedForHuman {
                reason: "budget_exceeded".to_string(),
            };
            self.push_trace(TraceEntry {
                seq: 0,
                kind: "paused_budget_exceeded".to_string(),
                worker_id: sanitize_ident(worker_id),
                fingerprint: None,
                detail: sanitize_detail("budget_exceeded"),
                cost_nano_usd: proposal.estimated_cost_nano_usd,
            });
            return Err(StrategistError::BudgetExceeded {
                spent_nano_usd: reported_spent,
                requested_nano_usd: proposal.estimated_cost_nano_usd,
                max_budget_nano_usd: self.config.max_budget_nano_usd,
            });
        }

        let fingerprint = Self::compute_fingerprint(proposal);
        if self.failure_counts.get(&fingerprint).copied().unwrap_or(0) >= REPEAT_FAILURE_LIMIT {
            let reason = format!("loop_detected:{fingerprint}");
            self.status = LoopStatus::PausedForHuman {
                reason: reason.clone(),
            };
            self.push_trace(TraceEntry {
                seq: 0,
                kind: "paused_loop_detected".to_string(),
                worker_id: sanitize_ident(worker_id),
                fingerprint: Some(fingerprint.clone()),
                detail: sanitize_detail(&reason),
                cost_nano_usd: 0,
            });
            return Err(StrategistError::LoopDetected { fingerprint });
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.steps_executed += 1;

        self.pending_reservations.insert(
            seq,
            PendingStep {
                worker_id: worker_id.to_string(),
                fingerprint: fingerprint.clone(),
                reserved_cost_nano_usd: proposal.estimated_cost_nano_usd,
            },
        );

        self.push_trace(TraceEntry {
            seq,
            kind: "step_admitted".to_string(),
            worker_id: sanitize_ident(worker_id),
            fingerprint: Some(fingerprint.clone()),
            detail: sanitize_detail(action_summary),
            cost_nano_usd: proposal.estimated_cost_nano_usd,
        });

        Ok(AdmittedStep {
            seq,
            worker_id: worker_id.to_string(),
            action_fingerprint: fingerprint,
            reserved_cost_nano_usd: proposal.estimated_cost_nano_usd,
        })
    }

    pub fn record_outcome(
        &mut self,
        step_seq: u64,
        outcome: StepOutcome,
        actual_cost_nano_usd: u128,
        verifier_id: Option<&str>,
    ) -> Result<LoopStatus, StrategistError> {
        let Some(pending_ref) = self.pending_reservations.get(&step_seq) else {
            if self.resolved_steps.contains(&step_seq) {
                return Err(StrategistError::StepAlreadyResolved(step_seq));
            }
            return Err(StrategistError::UnknownStep(step_seq));
        };

        if matches!(outcome, StepOutcome::Passed) && self.config.require_independent_verifier {
            let valid_verifier = verifier_id
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .is_some_and(|v| !v.eq_ignore_ascii_case(&pending_ref.worker_id));
            if !valid_verifier {
                return Err(StrategistError::SelfVerificationForbidden);
            }
        }

        let pending = self
            .pending_reservations
            .remove(&step_seq)
            .expect("step verified present");
        self.resolved_steps.insert(step_seq);

        let checked_total = self.spent_nano_usd.checked_add(actual_cost_nano_usd);
        self.spent_nano_usd = self.spent_nano_usd.saturating_add(actual_cost_nano_usd);
        let budget_overshoot =
            checked_total.is_none() || self.spent_nano_usd > self.config.max_budget_nano_usd;

        let (kind, detail) = match outcome {
            StepOutcome::Passed => {
                self.consecutive_failures = 0;
                ("step_passed", "passed".to_string())
            }
            StepOutcome::Failed { reason } => {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                *self
                    .failure_counts
                    .entry(pending.fingerprint.clone())
                    .or_insert(0) += 1;
                if self.consecutive_failures >= self.config.max_consecutive_failures
                    && matches!(self.status, LoopStatus::Running)
                {
                    self.status = LoopStatus::PausedForHuman {
                        reason: format!("consecutive_failures:{}", self.consecutive_failures),
                    };
                }
                ("step_failed", reason)
            }
            StepOutcome::Aborted { reason } => {
                if matches!(self.status, LoopStatus::Running) {
                    self.status = LoopStatus::PausedForHuman {
                        reason: "step_aborted".to_string(),
                    };
                }
                ("step_aborted", reason)
            }
        };

        if budget_overshoot {
            self.status = LoopStatus::PausedForHuman {
                reason: "budget_exceeded".to_string(),
            };
        }

        self.push_trace(TraceEntry {
            seq: step_seq,
            kind: kind.to_string(),
            worker_id: sanitize_ident(&pending.worker_id),
            fingerprint: Some(pending.fingerprint),
            detail: sanitize_detail(&detail),
            cost_nano_usd: actual_cost_nano_usd,
        });

        Ok(self.status.clone())
    }

    pub fn mark_completed(&mut self) -> Result<(), StrategistError> {
        if !matches!(self.status, LoopStatus::Running) {
            return Err(StrategistError::LoopNotRunning(status_label(&self.status)));
        }
        if !self.pending_reservations.is_empty() {
            return Err(StrategistError::InvalidProposal(
                "cannot mark loop completed with pending steps".to_string(),
            ));
        }
        self.status = LoopStatus::Completed;
        self.push_trace(TraceEntry {
            seq: 0,
            kind: "loop_completed".to_string(),
            worker_id: "system".to_string(),
            fingerprint: None,
            detail: "completed".to_string(),
            cost_nano_usd: 0,
        });
        Ok(())
    }

    fn committed_nano_usd(&self) -> Option<u128> {
        let mut total = self.spent_nano_usd;
        for pending in self.pending_reservations.values() {
            total = total.checked_add(pending.reserved_cost_nano_usd)?;
        }
        Some(total)
    }

    fn spent_plus_pending_saturating(&self) -> u128 {
        let mut total = self.spent_nano_usd;
        for pending in self.pending_reservations.values() {
            total = total.saturating_add(pending.reserved_cost_nano_usd);
        }
        total
    }

    fn push_trace(&mut self, entry: TraceEntry) {
        if self.trace.len() >= MAX_TRACE_EVENTS {
            self.trace.remove(0);
        }
        self.trace.push(entry);
    }
}

fn hash_field(hasher: &mut Sha256, value: &str) {
    let bytes = value.as_bytes();
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::new();
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sanitize_detail(raw: &str) -> String {
    let redacted = redact_persisted(raw);
    truncate_utf8_bytes(&redacted, MAX_SUMMARY_BYTES)
}

fn sanitize_ident(raw: &str) -> String {
    let redacted = redact_persisted(raw);
    redacted.chars().take(MAX_IDENT_CHARS).collect()
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn status_label(status: &LoopStatus) -> String {
    match status {
        LoopStatus::Running => "running".to_string(),
        LoopStatus::PausedForHuman { .. } => "paused_for_human".to_string(),
        LoopStatus::Completed => "completed".to_string(),
    }
}
