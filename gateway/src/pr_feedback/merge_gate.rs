#![cfg_attr(not(test), allow(dead_code))]
//! Deterministic, evidence-bound, read-only merge readiness gate.
//!
//! Pure advisory verdict over caller-supplied evidence: never runs `git`,
//! `gh`, or any network/filesystem operation.

use super::classify::is_hidden;
use super::{sha256_hex, CheckRun, Mergeable, MAX_CHECKS};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Observed check conclusions treated as pending / not yet finished.
const PENDING: &[&str] = &["", "pending", "queued", "in_progress", "waiting", "requested"];

/// Maximum allowed length of `owner/name`.
const MAX_REPO_LEN: usize = 200;

/// Maximum allowed byte length of a check name.
const MAX_CHECK_NAME_LEN: usize = 1000;

/// Maximum allowed byte length of a check conclusion.
const MAX_CONCLUSION_LEN: usize = 40;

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
    LocalGitNotKnown,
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

/// Validates a full 40-hex lowercase SHA-1 commit id (matching GitHub PR head commits).
pub fn is_full_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn has_control_or_hidden(s: &str) -> bool {
    s.chars().any(|c| c.is_control() || is_hidden(c))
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
    required_checks: &BTreeMap<String, String>,
    observed_checks: &[(String, String, String)],
    saw_blank_required: bool,
    saw_blank_observed: bool,
) -> String {
    let required: Vec<&str> = required_checks.keys().map(String::as_str).collect();
    let observed: Vec<[&str; 2]> = observed_checks
        .iter()
        .map(|(key, _display, conclusion)| [key.as_str(), conclusion.as_str()])
        .collect();
    let canonical = json!({
        "expected_head_sha": evidence.expected_head_sha,
        "head_sha": evidence.head_sha,
        "invalid_blank_observed": saw_blank_observed,
        "invalid_blank_required": saw_blank_required,
        "local_git_clean": evidence.local_git_clean,
        "mergeable": mergeable_str(evidence.mergeable),
        "observed_checks": observed,
        "observed_checks_count": evidence.observed_checks.len(),
        "owner_approval_head_sha": evidence.owner_approval_head_sha,
        "pr_number": evidence.pr_number,
        "repo": evidence.repo,
        "required_checks": required,
        "required_checks_count": evidence.required_checks.len(),
        "unresolved_change_requests": evidence.unresolved_change_requests,
        "unresolved_suspicious_count": evidence.unresolved_suspicious_count,
    });
    sha256_hex(&format!("{DIGEST_DOMAIN}{canonical}"))
}

/// Evaluates whether the supplied pull request evidence satisfies all
/// merge-readiness requirements. Fail-closed: any missing, malformed, stale,
/// ambiguous, pending, unknown, or failing signal produces a blocker.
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

    let mut required_map: BTreeMap<String, String> = BTreeMap::new();
    if evidence.required_checks.len() > MAX_CHECKS {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: format!("required_checks exceeds maximum of {MAX_CHECKS}"),
        });
    }
    let mut saw_blank_required = false;
    let mut saw_invalid_required = false;
    for raw_name in evidence.required_checks.iter().take(MAX_CHECKS) {
        if raw_name.len() > MAX_CHECK_NAME_LEN || has_control_or_hidden(raw_name) {
            saw_invalid_required = true;
            continue;
        }
        let name = raw_name.trim();
        if name.is_empty() {
            saw_blank_required = true;
            continue;
        }
        let key = name.to_lowercase();
        required_map.entry(key).or_insert_with(|| name.to_string());
    }
    if saw_invalid_required {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: "required_checks contains an oversized check name or control/hidden characters".into(),
        });
    }
    if saw_blank_required {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: "required_checks contains a blank check name".into(),
        });
    }
    if required_map.is_empty() {
        blockers.push(GateBlocker::NoRequiredChecks);
    }

    if evidence.observed_checks.len() > MAX_CHECKS {
        blockers.push(GateBlocker::TooManyObservedChecks {
            count: evidence.observed_checks.len(),
            max: MAX_CHECKS,
        });
    }

    // Tuple: (canonical_lowercase_key, trimmed_display_name, normalized_conclusion)
    let mut observed_norm: Vec<(String, String, String)> = Vec::new();
    let mut observed_by_key: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut saw_blank_observed = false;
    let mut saw_invalid_observed_name = false;
    let mut saw_invalid_observed_conclusion = false;
    for run in evidence.observed_checks.iter().take(MAX_CHECKS) {
        if run.name.len() > MAX_CHECK_NAME_LEN || has_control_or_hidden(&run.name) {
            saw_invalid_observed_name = true;
            continue;
        }
        if run.conclusion.len() > MAX_CONCLUSION_LEN || has_control_or_hidden(&run.conclusion) {
            saw_invalid_observed_conclusion = true;
            continue;
        }
        let name = run.name.trim();
        if name.is_empty() {
            saw_blank_observed = true;
            continue;
        }
        let key = name.to_lowercase();
        let conclusion = run.conclusion.trim().to_ascii_lowercase();
        observed_norm.push((key.clone(), name.to_string(), conclusion.clone()));
        observed_by_key.entry(key).or_default().push(conclusion);
    }
    if saw_invalid_observed_name {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: "observed_checks contains an oversized check name or control/hidden characters".into(),
        });
    }
    if saw_invalid_observed_conclusion {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: "observed_checks contains an oversized conclusion or control/hidden characters".into(),
        });
    }
    if saw_blank_observed {
        blockers.push(GateBlocker::InvalidEvidence {
            reason: "observed_checks contains a blank check name".into(),
        });
    }
    observed_norm.sort();

    let total_required_checks = required_map.len();
    let mut passed_required_checks = 0usize;
    for (req_key, req_display) in &required_map {
        match observed_by_key.get(req_key) {
            None => {
                blockers.push(GateBlocker::RequiredCheckMissing {
                    check: req_display.clone(),
                });
            }
            Some(conclusions) if conclusions.is_empty() => {
                blockers.push(GateBlocker::RequiredCheckMissing {
                    check: req_display.clone(),
                });
            }
            Some(conclusions) => {
                if let Some(bad_conclusion) = conclusions.iter().find(|c| c.as_str() != "success") {
                    blockers.push(GateBlocker::RequiredCheckNotPassing {
                        check: req_display.clone(),
                        conclusion: bad_conclusion.clone(),
                    });
                } else {
                    passed_required_checks += 1;
                }
            }
        }
    }

    for (_key, display_name, conclusion) in &observed_norm {
        if PENDING.contains(&conclusion.as_str()) {
            blockers.push(GateBlocker::ObservedCheckPending {
                check: display_name.clone(),
                conclusion: conclusion.clone(),
            });
        } else if !matches!(conclusion.as_str(), "success" | "skipped" | "neutral") {
            blockers.push(GateBlocker::ObservedCheckFailed {
                check: display_name.clone(),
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

    match evidence.local_git_clean {
        Some(true) => {}
        Some(false) => blockers.push(GateBlocker::LocalGitConflict),
        None => blockers.push(GateBlocker::LocalGitNotKnown),
    }

    let digest = evidence_digest(
        evidence,
        &required_map,
        &observed_norm,
        saw_blank_required,
        saw_blank_observed,
    );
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

/// What the last fetch of a pull request did not add, as stored.
#[derive(Debug, Clone, Deserialize)]
pub struct StoredUnread {
    pub comments_left_out: u64,
    pub checks_left_out: u64,
    pub lists_cut_off: Vec<String>,
}

/// The check runs of one fetch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckCounts {
    pub read: u64,
    pub passed: u64,
    pub failed: u64,
    pub running: u64,
    /// `None` when GitHub did not say how many there are.
    pub left_out: Option<u64>,
}

/// Where each reviewer stood at one fetch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewCounts {
    pub approving: u64,
    pub asking_changes: u64,
    /// Asked for changes on an earlier commit and has not approved since.
    pub asking_changes_earlier: u64,
}

/// What one fetch found. A paste records none of this.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchFacts {
    pub mergeable: Mergeable,
    pub checks: CheckCounts,
    /// `None` when not every review was read, or one does not say who wrote it
    /// or for which commit.
    pub reviews: Option<ReviewCounts>,
}

/// Counts GitHub's check runs; `total` is GitHub's own count, `cut` says the
/// list may go on.
pub fn count_checks(runs: &[Value], total: Option<u64>, cut: bool) -> CheckCounts {
    let read = runs.len().min(MAX_CHECKS);
    let mut c = CheckCounts { read: read as u64, passed: 0, failed: 0, running: 0, left_out: None };
    for run in &runs[..read] {
        match run["conclusion"].as_str() {
            Some("success" | "skipped" | "neutral") => c.passed += 1,
            Some(end) if !PENDING.contains(&end) => c.failed += 1,
            _ => c.running += 1,
        }
    }
    c.left_out = match total {
        Some(n) => Some(n.saturating_sub(c.read)),
        None => (!cut).then_some(0),
    };
    c
}

/// Each reviewer's latest review that approves, asks for changes or was
/// dismissed, counted for the commit `head`. `None`: not known.
pub fn count_reviews(reviews: &[Value], head: &str) -> Option<ReviewCounts> {
    let mut latest: BTreeMap<&str, (&str, &Value)> = BTreeMap::new();
    for review in reviews {
        match review["state"].as_str()? {
            "COMMENTED" | "PENDING" => {}
            "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED" => {
                let who = review["user"]["login"].as_str()?;
                let at = review["submitted_at"].as_str()?;
                if latest.get(who).is_none_or(|(before, _)| *before <= at) {
                    latest.insert(who, (at, review));
                }
            }
            _ => return None,
        }
    }
    let mut c = ReviewCounts { approving: 0, asking_changes: 0, asking_changes_earlier: 0 };
    for (_, review) in latest.values() {
        if review["state"] == "DISMISSED" {
            continue;
        }
        let here = review["commit_id"].as_str()? == head;
        match (review["state"] == "APPROVED", here) {
            (true, true) => c.approving += 1,
            (true, false) => {}
            (false, true) => c.asking_changes += 1,
            (false, false) => c.asking_changes_earlier += 1,
        }
    }
    Some(c)
}

/// The last fetch of a pull request from GitHub.
#[derive(Debug, Clone)]
pub struct LastFetch {
    pub head_sha: String,
    /// `None` when the stored record does not have it.
    pub unread: Option<StoredUnread>,
    pub facts: Option<FetchFacts>,
}

/// What the last fetch found, in words.
pub fn found_at_last_fetch(last: &LastFetch) -> Vec<String> {
    let mut said = vec![format!("Commit read: {}.", last.head_sha.chars().take(12).collect::<String>())];
    let Some(f) = &last.facts else {
        said.push("Checks, reviews and merge state: not known.".to_string());
        return said;
    };
    let merge = match f.mergeable {
        Mergeable::Clean => "clean",
        Mergeable::Conflicting => "conflicts",
        Mergeable::Unknown => "not known",
    };
    said.push(format!("GitHub's merge state: {merge}."));
    let c = &f.checks;
    let left_out = c.left_out.map_or("not known".to_string(), |n| n.to_string());
    said.push(format!(
        "Check runs read: {}. Ended well: {}. Failed: {}. Still running: {}. Left out: {left_out}.",
        c.read, c.passed, c.failed, c.running
    ));
    said.push(match &f.reviews {
        None => "Reviews: not known.".to_string(),
        Some(r) => format!(
            "Approving reviews of that commit: {}. Reviewers asking for changes on it: {}, on an earlier commit: {}.",
            r.approving, r.asking_changes, r.asking_changes_earlier
        ),
    });
    said
}

/// Why the figures of the last fetch do not allow "ready".
fn facts_reasons(facts: Option<&FetchFacts>, why: &mut Vec<String>) {
    let Some(f) = facts else {
        why.push("Checks, reviews and merge state: not known.".to_string());
        return;
    };
    match f.mergeable {
        Mergeable::Clean => {}
        Mergeable::Conflicting => why.push("GitHub reported a merge conflict at the last fetch.".to_string()),
        Mergeable::Unknown => why.push("Whether GitHub can merge it: not known.".to_string()),
    }
    let c = &f.checks;
    if c.failed > 0 {
        why.push(format!("Check runs that had failed at the last fetch: {}.", c.failed));
    }
    if c.running > 0 {
        why.push(format!("Check runs still running at the last fetch: {}, so whether all pass: not known.", c.running));
    }
    if c.left_out != Some(0) {
        why.push("Not every check run was read, so whether all pass: not known.".to_string());
    }
    if c.read == 0 {
        why.push("No check run was read, so whether checks pass: not known.".to_string());
    }
    match &f.reviews {
        None => why.push("Whether a reviewer asks for changes: not known.".to_string()),
        Some(r) => {
            let n = r.asking_changes + r.asking_changes_earlier;
            if n > 0 {
                why.push(format!("Reviewers asking for changes at the last fetch: {n}."));
            }
        }
    }
}

/// Why a pull request is not ready, judged from what TOOL itself holds.
/// `open` is (source kind, head commit) of each item not dismissed and not
/// handled automatically. What TOOL does not hold is a reason too.
pub fn reasons_not_ready(head_sha: &str, last: Option<&LastFetch>, open: &[(String, String)]) -> Vec<String> {
    let mut why = Vec::new();
    match last {
        None => {
            why.push("TOOL has no fetch of this pull request from GitHub.".to_string());
            facts_reasons(None, &mut why);
        }
        Some(f) => {
            if f.head_sha != head_sha {
                why.push("A different latest commit was added after the last fetch.".to_string());
            }
            match &f.unread {
                None => why.push("What the last fetch left out: not known.".to_string()),
                Some(u) => {
                    if u.comments_left_out > 0 {
                        why.push(format!("The last fetch left out {} older comments or reviews.", u.comments_left_out));
                    }
                    if u.checks_left_out > 0 {
                        why.push(format!("The last fetch did not read {} check runs.", u.checks_left_out));
                    }
                    if !u.lists_cut_off.is_empty() {
                        why.push("The last fetch did not read every list on GitHub to its end.".to_string());
                    }
                }
            }
            facts_reasons(f.facts.as_ref(), &mut why);
        }
    }
    // A check or conflict of an earlier commit says nothing about this one.
    let (mut checks, mut conflicts, mut changes, mut other) = (0, 0, 0, 0);
    for (kind, at) in open {
        match kind.as_str() {
            "check_run" if at == head_sha => checks += 1,
            "merge_state" if at == head_sha => conflicts += 1,
            "check_run" | "merge_state" => {}
            "review_changes_requested" => changes += 1,
            _ => other += 1,
        }
    }
    for (n, what) in [
        (checks, "Failed checks not handled"),
        (conflicts, "Merge conflicts not handled"),
        (changes, "Reviews asking for changes, not handled"),
        (other, "Other comments and reviews not handled"),
    ] {
        if n > 0 {
            why.push(format!("{what}: {n}."));
        }
    }
    why.extend(["Your approval in TOOL: not known.", "Whether a local copy merges cleanly: not known."].map(String::from));
    why
}

#[cfg(test)]
#[path = "merge_gate_tests.rs"]
mod tests;
