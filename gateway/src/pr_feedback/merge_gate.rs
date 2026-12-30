//! Deterministic, evidence-bound, read-only merge readiness gate.
//!
//! Pure advisory verdict over caller-supplied evidence: never runs `git`,
//! `gh`, or any network/filesystem operation.

use super::{sha256_hex, CheckRun, Mergeable, FAILED, MAX_CHECKS};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// Observed check conclusions treated as pending / not yet finished.
const PENDING: &[&str] = &["", "pending", "queued", "in_progress", "waiting", "requested"];

/// Maximum allowed length of `owner/name`.
const MAX_REPO_LEN: usize = 200;

/// Domain prefix for canonical merge-gate evidence digests.
const DIGEST_DOMAIN: &str = "harness.pr_feedback.merge_gate.v1\n";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MergeEvidence {
    pub repo: String,
    pub pr_number: i64,
    pub head_sha: String,
    pub expected_head_sha: String,
    pub required_checks: Vec<String>,
    pub observed_checks: Vec<CheckRun>,
    pub mergeable: Mergeable,
    pub unresolved_change_requests: usize,
    pub unresolved_suspicious_count: usize,
    pub owner_approval_head_sha: Option<String>,
    pub local_git_clean: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum GateBlocker {
    InvalidEvidence { reason: String },
    HeadShaMismatch { head_sha: String, expected_head_sha: String },
    NoRequiredChecks,
    TooManyObservedChecks { count: usize, max: usize },
    RequiredCheckMissing { check: String },
    RequiredCheckNotPassing { check: String, conclusion: String },
    ObservedCheckFailed { check: String, conclusion: String },
    ObservedCheckPending { check: String, conclusion: String },
    NotMergeableClean { mergeable: String },
    UnresolvedFeedback { change_requests: usize, suspicious: usize },
    MissingOwnerApprovalForHead { head_sha: String, approved_sha: Option<String> },
    LocalGitConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeGateVerdict {
    pub ready: bool,
    pub head_sha: String,
    pub blockers: Vec<GateBlocker>,
    pub passed_required_checks: usize,
    pub total_required_checks: usize,
    pub evidence_digest: String,
}

/// Validates a repository identifier of the form `owner/name`.
///
/// Rules: exact single `/`, non-empty segments, only ASCII alphanumeric plus
/// `-`, `_`, `.`, no `..`, no leading/trailing `.` or `-` in either segment,
/// and total length `<= 200`.
pub fn is_valid_repo(repo: &str) -> bool {
    if repo.len() > MAX_REPO_LEN {
        return false;
    }
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    if name.contains('/') {
        return false;
    }
    valid_repo_segment(owner) && valid_repo_segment(name)
}

fn valid_repo_segment(seg: &str) -> bool {
    if seg.is_empty() || seg.contains("..") {
        return false;
    }
    if seg.starts_with(['.', '-']) || seg.ends_with(['.', '-']) {
        return false;
    }
    seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Validates a full commit SHA: exact 40 lowercase ASCII hex characters.
pub fn is_full_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn mergeable_str(m: Mergeable) -> &'static str {
    match m {
        Mergeable::Clean => "clean",
        Mergeable::Conflicting => "conflicting",
        Mergeable::Unknown => "unknown",
    }
}

fn evidence_digest(
    evidence: &MergeEvidence,
    required_checks: &BTreeSet<String>,
    observed_checks: &[(String, String)],
) -> String {
    let required: Vec<&str> = required_checks.iter().map(String::as_str).collect();
    let observed: Vec<[&str; 2]> = observed_checks
        .iter()
        .map(|(name, conclusion)| [name.as_str(), conclusion.as_str()])
        .collect();
    let canonical = json!({
        "expected_head_sha": evidence.expected_head_sha,
        "head_sha": evidence.head_sha,
        "local_git_clean": evidence.local_git_clean,
        "mergeable": mergeable_str(evidence.mergeable),
        "observed_checks": observed,
        "owner_approval_head_sha": evidence.owner_approval_head_sha,
        "pr_number": evidence.pr_number,
        "repo": evidence.repo,
        "required_checks": required,
        "unresolved_change_requests": evidence.unresolved_change_requests,
        "unresolved_suspicious_count": evidence.unresolved_suspicious_count,
    });
    sha256_hex(&format!("{DIGEST_DOMAIN}{canonical}"))
}

/// Evaluates whether the supplied pull request evidence satisfies all
/// merge-readiness requirements. Fail-closed: any missing, malformed, stale,
/// ambiguous, pending, or failing signal produces a blocker.
pub fn evaluate_merge_gate(evidence: &MergeEvidence) -> MergeGateVerdict {
    let mut blockers: Vec<GateBlocker> = Vec::new();

    if !is_valid_repo(&evidence.repo) {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: "repo must be valid owner/name (<=200 chars, no '..', no leading/trailing '.' or '-')".into(),
        });
    }
    if evidence.pr_number <= 0 {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: "pr_number must be positive".into(),
        });
    }

    let head_valid = is_full_sha(&evidence.head_sha);
    if !head_valid {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: "head_sha must be 40 lowercase hex characters".into(),
        });
    }
    let expected_valid = is_full_sha(&evidence.expected_head_sha);
    if !expected_valid {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: "expected_head_sha must be 40 lowercase hex characters".into(),
        });
    }
    if head_valid && expected_valid && evidence.head_sha != evidence.expected_head_sha {
        blockers.push(GateBlocker::HeadShaMismatch {
            head_sha: evidence.head_sha.clone(),
            expected_head_sha: evidence.expected_head_sha.clone(),
        });
    }

    let mut required_set: BTreeSet<String> = BTreeSet::new();
    if evidence.required_checks.len() > MAX_CHECKS {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: format!("required_checks exceeds maximum of {MAX_CHECKS}"),
        });
    }
    let mut saw_blank_required = false;
    for raw_name in &evidence.required_checks {
        let name = raw_name.trim();
        if name.is_empty() {
            saw_blank_required = true;
            continue;
        }
        required_set.insert(name.to_string());
    }
    if saw_blank_required {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: "required_checks contains a blank check name".into(),
        });
    }
    if required_set.is_empty() {
        blockers.push(GateBlocker::NoRequiredChecks);
    }

    if evidence.observed_checks.len() > MAX_CHECKS {
        blockers.push(GateBlocker::TooManyObservedChecks {
            count: evidence.observed_checks.len(),
            max: MAX_CHECKS,
        });
    }

    let mut observed_norm: Vec<(String, String)> = Vec::new();
    let mut observed_by_name: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut saw_blank_observed = false;
    for run in &evidence.observed_checks {
        let name = run.name.trim();
        if name.is_empty() {
            saw_blank_observed = true;
            continue;
        }
        let conclusion = run.conclusion.trim().to_ascii_lowercase();
        observed_norm.push((name.to_string(), conclusion.clone()));
        observed_by_name.entry(name.to_string()).or_default().push(conclusion);
    }
    if saw_blank_observed {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: "observed_checks contains a blank check name".into(),
        });
    }
    observed_norm.sort();

    let total_required_checks = required_set.len();
    let mut passed_required_checks = 0usize;
    for req_name in &required_set {
        match observed_by_name.get(req_name) {
            None => {
                blockers.push(GateBlocker::RequiredCheckMissing {
                    check: req_name.clone(),
                });
            }
            Some(conclusions) if conclusions.is_empty() => {
                blockers.push(GateBlocker::RequiredCheckMissing {
                    check: req_name.clone(),
                });
            }
            Some(conclusions) => {
                if let Some(bad_conclusion) = conclusions.iter().find(|c| c.as_str() != "success") {
                    blockers.push(GateBlocker::RequiredCheckNotPassing {
                        check: req_name.clone(),
                        conclusion: bad_conclusion.clone(),
                    });
                } else {
                    passed_required_checks += 1;
                }
            }
        }
    }

    for (name, conclusion) in &observed_norm {
        if FAILED.contains(&conclusion.as_str()) {
            blockers.push(GateBlocker::ObservedCheckFailed {
                check: name.clone(),
                conclusion: conclusion.clone(),
            });
        } else if PENDING.contains(&conclusion.as_str()) {
            blockers.push(GateBlocker::ObservedCheckPending {
                check: name.clone(),
                conclusion: conclusion.clone(),
            });
        }
    }

    if evidence.mergeable != Mergeable::Clean {
        blockers.push(GateBlocker::NotMergeableClean {
            mergeable: mergeable_str(evidence.mergeable).to_string(),
        });
    }

    if evidence.unresolved_change_requests > 0 || evidence.unresolved_suspicious_count > 0 {
        blockers.push(GateBlocker::UnresolvedFeedback {
            change_requests: evidence.unresolved_change_requests,
            suspicious: evidence.unresolved_suspicious_count,
        });
    }

    if evidence.owner_approval_head_sha.as_deref() != Some(evidence.head_sha.as_str()) {
        blockers.push(GateBlocker::MissingOwnerApprovalForHead {
            head_sha: evidence.head_sha.clone(),
            approved_sha: evidence.owner_approval_head_sha.clone(),
        });
    }

    if evidence.local_git_clean == Some(false) {
        blockers.push(GateBlocker::LocalGitConflict);
    }

    let digest = evidence_digest(evidence, &required_set, &observed_norm);
    let ready = blockers.is_empty() && passed_required_checks == total_required_checks;

    MergeGateVerdict {
        ready,
        head_sha: evidence.head_sha.clone(),
        blockers,
        passed_required_checks,
        total_required_checks,
        evidence_digest: digest,
    }
}

#[cfg(test)]
#[path = "merge_gate_tests.rs"]
mod tests;
