//! What kind of task a message is, and the two helpers kept beside it
//! (the Pareto table and the strategist step). Automatic's choice for a chat
//! message is made only by the model picker (`model_picker`).

pub mod pareto;
pub mod strategist;

use serde::{Deserialize, Serialize};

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

/// Fast deterministic keyword + structure classifier (runs in microseconds).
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The picker reads these two: a task's words, and high-stakes words first.
    #[test]
    fn words_tell_the_task_and_high_stakes_comes_first() {
        assert_eq!(classify_task("Extract the invoice total as JSON.", None), TaskType::Extraction);
        assert_eq!(classify_task("Design a system architecture for the ledger.", None), TaskType::Planning);
        assert_eq!(classify_task("Refactor this function for a wire transfer.", None), TaskType::HighStakes);
        assert_eq!(classify_task("tell me something nice", None), TaskType::General);
    }
}
