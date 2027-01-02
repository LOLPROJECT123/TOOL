//! The fixed list of failure types and gate refusals, and the rules that put
//! one audit row into one of them.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Failure,
    /// A gate refused on purpose. Listed apart and never counted as a failure.
    Refusal,
    /// The record uses one word for a refusal and for other ways of not
    /// finishing. Counted as neither.
    Unclear,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct FailureType {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: Kind,
    /// The exact recorded values that put something here.
    pub rule: &'static str,
    pub example: &'static str,
    /// The outcome a regression case for this type asks for.
    pub expected: &'static str,
}

const fn failure(
    id: &'static str,
    name: &'static str,
    rule: &'static str,
    example: &'static str,
    expected: &'static str,
) -> FailureType {
    FailureType { id, name, kind: Kind::Failure, rule, example, expected }
}

const fn refusal(id: &'static str, name: &'static str, rule: &'static str, example: &'static str) -> FailureType {
    FailureType { id, name, kind: Kind::Refusal, rule, example, expected: "The same gate refuses it again." }
}

const fn unclear(id: &'static str, name: &'static str, rule: &'static str, example: &'static str) -> FailureType {
    FailureType {
        id,
        name,
        kind: Kind::Unclear,
        rule,
        example,
        expected: "Someone reads the source row and says whether it was a refusal or a failure.",
    }
}

pub const UNKNOWN: &str = "unknown";

pub const TYPES: &[FailureType] = &[
    failure(
        "malformed_tool_call",
        "Malformed tool call",
        "Eval trial: outcome failed, category tool_call, marked malformed.",
        "The model wrote prose instead of the one JSON call asked for.",
        "The reply is read as a tool call and passes.",
    ),
    failure(
        "wrong_tool_call",
        "Wrong tool or arguments",
        "Eval trial: outcome failed, category tool_call, not marked malformed.",
        "The model asked to read a file other than the one named.",
        "The named tool is called with the named arguments.",
    ),
    failure(
        "wrong_format",
        "Wrong format",
        "Eval trial: outcome failed, the stored reply is the whole reply, and it does not have the asked-for shape (or the task's category is format).",
        "No closing FINAL: line.",
        "The reply has exactly the asked-for shape and passes.",
    ),
    failure(
        "unsupported_quote",
        "Unsupported quote",
        "Eval trial on an evidence task: outcome failed, the reply has the asked-for shape, and either its quote is not in the source or its answer is right (so the quote was what failed).",
        "A right answer with a sentence that does not show it.",
        "The quote is an exact span of the source that shows the answer.",
    ),
    failure(
        "wrong_answer",
        "Wrong answer",
        "Eval trial: outcome failed, the stored reply is the whole reply, it has the asked-for shape, and none of the rules above match.",
        "FINAL: 41 when another number is right.",
        "The task passes.",
    ),
    failure(
        "sandbox_error",
        "Sandbox error",
        "Eval trial not graded (code was not run), or an audit row for shell_exec, network_fetch or shell_bg with outcome error or failed, or a program probe with outcome not_started.",
        "No usable sandbox or Python, so code could not be checked.",
        "The program runs inside the sandbox and reports a result.",
    ),
    failure(
        "engine_failed",
        "Local engine failed",
        "Audit row from the engine host with outcome failed: the server did not become ready, ended on its own or would not stop.",
        "The server ended with code 1 while loading the model.",
        "The server becomes ready and stays up until stopped.",
    ),
    failure(
        "tool_error",
        "Tool error",
        "Audit row for file_read, file_write, file_edit or file_search with outcome error.",
        "An edit whose old text is not in the file.",
        "The tool call succeeds.",
    ),
    failure(
        "timeout",
        "Timed out",
        "Audit row with outcome timed_out.",
        "A background command that ran past its time limit.",
        "The command finishes inside its time limit.",
    ),
    failure(
        "provider_error",
        "Provider error",
        "Eval trial: outcome error with at least one call sent. Time limits reported by the provider client cannot be told apart, so they are here too.",
        "The model server answered HTTP 500.",
        "The provider returns a usable reply.",
    ),
    failure(
        "stopped_at_limit",
        "Stopped at a limit",
        "Eval run with status stopped_token_limit or stopped_budget.",
        "The run reached its token cap or its money budget.",
        "The run finishes inside its limit.",
    ),
    failure(
        "changed_between_trials",
        "Result changed between trials",
        "One run, arm and task has both a passed and a failed trial.",
        "Passed on trial 1 and failed on trial 2.",
        "Every trial gives the same verdict.",
    ),
    failure(
        "empty_reply",
        "Empty reply",
        "A saved assistant message, or a failed eval trial's reply stored whole, whose text is blank.",
        "A reply with no text was stored in a chat.",
        "The reply has text.",
    ),
    failure(
        UNKNOWN,
        "Unknown",
        "Recorded as not successful, or not readable, and no rule above fits.",
        "An outcome name this list does not know.",
        "Someone looks at the source row and names the cause.",
    ),
    refusal(
        "gate_untrusted_source",
        "Untrusted text could not run a command",
        "Audit outcome blocked_prompt_injection.",
        "Text from a web page asked for a shell command.",
    ),
    refusal("gate_canary", "Secret trap", "Audit outcome blocked_canary.", "A command contained the workspace canary."),
    refusal(
        "gate_policy",
        "Read-only or approval-limit policy",
        "Audit outcome blocked_policy or blocked_too_many_approvals.",
        "A write inside the read-only sandbox.",
    ),
    refusal(
        "gate_confinement",
        "Workspace boundary",
        "Audit outcome blocked_confinement.",
        "A path outside the workspace.",
    ),
    refusal(
        "gate_approval",
        "Approval or step check",
        "Audit outcome blocked_approval_not_usable, blocked_approval_lockout, blocked_approval_mismatch, blocked_invalid_approval or blocked_journal_conflict.",
        "An approval used a second time.",
    ),
    refusal(
        "gate_file",
        "File changed, not read or claimed",
        "Audit outcome blocked_not_read, blocked_file_changed or blocked_file_claimed.",
        "An agent wrote over a file that changed after it was read.",
    ),
    refusal(
        "gate_workspace_state",
        "Workspace state check",
        "Audit outcome blocked_workspace_state.",
        "The workspace's git state could not be read.",
    ),
    refusal(
        "gate_model_integrity",
        "Model integrity check",
        "Audit outcome blocked_model_integrity, or eval run status stopped_integrity.",
        "A model file that no longer matches its hash.",
    ),
    refusal(
        "gate_adapter",
        "Adapter check",
        "Audit outcome blocked_lora_adapter.",
        "A damaged adapter record.",
    ),
    refusal(
        "gate_review",
        "Spec change check",
        "Audit outcome blocked on a spec change.",
        "Shown text differs from the current text.",
    ),
    refusal(
        "gate_revoked",
        "Agent access ended",
        "Audit outcome stopped_revoked or stopped_expired.",
        "The owner removed an agent while its command ran.",
    ),
    refusal(
        "gate_model_origin",
        "Where the model runs",
        "Eval trial: outcome error with the model location check's own message: the model runs on another computer, or that could not be checked.",
        "An Ollama model that runs in the cloud.",
    ),
    refusal("gate_spend", "Spend limit", "Eval run status stopped_spend.", "The next call would pass the spend cap."),
    refusal("gate_privacy", "Local Only", "Eval run status stopped_privacy.", "The chat was set to Local Only mid-run."),
    refusal(
        "gate_changed",
        "Pinned setting changed",
        "Eval run status stopped_changed.",
        "The skill used by a run was turned off.",
    ),
    unclear(
        "egress_not_completed",
        "Outgoing request",
        "Audit outcome denied from the outgoing request proxy. The same word is written for a refusal, a failed connection and a missing key, so the record cannot tell them apart.",
        "A request to a host that did not answer.",
    ),
    unclear(
        "change_not_completed",
        "Skill or adapter change",
        "Audit outcome refused from a skill or adapter action. The same word is written for a refusal, an internal error and a name that was not found, so the record cannot tell them apart.",
        "Removing an adapter that is not there.",
    ),
    unclear(
        "engine_not_started",
        "Local engine start",
        "Audit outcome refused from the engine host. The same word is written when a check refuses the start and when the program cannot be started.",
        "A model file that failed its integrity check.",
    ),
    unclear(
        "pr_not_completed",
        "Pull request feedback action",
        "Audit outcome denied from pull request feedback. The same word is written for a Local Only or privacy level refusal and for a pull request that changed after approval.",
        "New commits arrived before the action was confirmed.",
    ),
];

pub fn get(id: &str) -> Option<&'static FailureType> {
    TYPES.iter().find(|t| t.id == id)
}

const EXEC: &[&str] = &["shell_exec", "network_fetch", "shell_bg"];
const FILE: &[&str] = &["file_read", "file_write", "file_edit", "file_search"];

/// The type of one audit row, or `None` when it records nothing that went
/// wrong. An outcome this list does not know is `unknown`, never ignored.
pub fn audit_type(tool: &str, outcome: &str) -> Option<&'static str> {
    // Eval rows repeat what the run row already says.
    if tool.starts_with("eval_") {
        return None;
    }
    // The owner saying no to a spec change is a decision, not a gate.
    if tool == "openspec.decide" && matches!(outcome, "approved" | "denied") {
        return None;
    }
    // A side question is noted before it is sent; this is not a result.
    if tool == "btw" && outcome == "asked" {
        return None;
    }
    Some(match outcome {
        "executed" | "replayed" | "exited" | "ok" | "allowed" | "resolved" | "approval_required" | "applied"
        | "archived" | "created" | "renewed" | "approved" | "intent" | "stop_requested" | "stopped_shutdown"
        | "stopped" | "model_first_seen" | "model_changed" | "model_quarantined" | "model_accepted"
        | "model_accept_refused" | "model_expected_hash_set" => return None,
        "blocked_prompt_injection" => "gate_untrusted_source",
        "blocked_canary" => "gate_canary",
        "blocked_policy" | "blocked_too_many_approvals" => "gate_policy",
        "blocked_confinement" => "gate_confinement",
        "blocked_approval_not_usable"
        | "blocked_approval_lockout"
        | "blocked_approval_mismatch"
        | "blocked_invalid_approval"
        | "blocked_journal_conflict" => "gate_approval",
        "blocked_not_read" | "blocked_file_changed" | "blocked_file_claimed" => "gate_file",
        "blocked_workspace_state" => "gate_workspace_state",
        "blocked_model_integrity" => "gate_model_integrity",
        "blocked_lora_adapter" => "gate_adapter",
        "denied" if tool == "egress.proxy" => "egress_not_completed",
        "denied" if tool == "pr_feedback" => "pr_not_completed",
        "refused" if tool.starts_with("skill_pack.") || tool.starts_with("lora_adapter.") => "change_not_completed",
        "blocked" if tool.starts_with("openspec.") => "gate_review",
        "refused" if tool == "engine_host" => "engine_not_started",
        "failed" if tool == "engine_host" => "engine_failed",
        "stopped_revoked" | "stopped_expired" => "gate_revoked",
        "timed_out" => "timeout",
        "error" | "failed" if EXEC.contains(&tool) => "sandbox_error",
        "not_started" => "sandbox_error",
        "error" if FILE.contains(&tool) => "tool_error",
        _ => UNKNOWN,
    })
}

/// The type of an eval run's end state, or `None` when it needs no finding
/// (done, cancelled by the owner, or ended by errors its trials already show).
pub fn run_type(status: &str) -> Option<&'static str> {
    Some(match status {
        "done" | "cancelled" | "running" | "stopped_errors" => return None,
        "stopped_token_limit" | "stopped_budget" => "stopped_at_limit",
        "stopped_spend" => "gate_spend",
        "stopped_privacy" => "gate_privacy",
        "stopped_integrity" => "gate_model_integrity",
        "stopped_changed" => "gate_changed",
        _ => UNKNOWN,
    })
}

#[cfg(test)]
mod acceptance_tests {
    #[test]
    fn a_refused_model_acceptance_is_not_a_failure_of_its_own() {
        // The check that refused it has its own row.
        for outcome in ["model_accepted", "model_accept_refused"] {
            assert_eq!(super::audit_type("model_integrity", outcome), None, "{outcome}");
        }
    }
}
