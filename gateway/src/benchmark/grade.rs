//! Strict, deterministic graders (#42). A reply is parsed into the shape the
//! task asked for and then compared whole. No substring matching of words, no
//! model as judge.
//!
//! [`answer_key`] and [`format_ok`] use only the task's *shape* (what the
//! prompt told the model), never the expected answer. Voting and cascade use
//! them; only [`grade`] sees the expected answer.

use super::tasks::Grader;
use super::{CodeVerdict, Verifier};
use crate::tools::canonical::canonicalize;
use crate::tools::json::parse_strict;
use serde_json::Value;

/// Longest reply that is graded.
pub const MAX_REPLY_BYTES: usize = 64 * 1024;
/// Shortest quote that counts as evidence.
const MIN_QUOTE_CHARS: usize = 15;
const MIN_QUOTE_WORDS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed,
    /// Nothing is known (code that could not be run).
    NotGraded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grade {
    pub outcome: Outcome,
    /// Plain words. Never holds the expected answer.
    pub reason: String,
    /// A tool call that could not be read as a tool call.
    pub malformed: bool,
}

fn pass() -> Grade {
    Grade { outcome: Outcome::Passed, reason: String::new(), malformed: false }
}

fn fail(reason: &str) -> Grade {
    Grade { outcome: Outcome::Failed, reason: reason.into(), malformed: false }
}

fn malformed(reason: &str) -> Grade {
    Grade { outcome: Outcome::Failed, reason: reason.into(), malformed: true }
}

/// The whole reply as one JSON value, optionally inside one ``` fence.
/// Duplicate keys and trailing text are refused.
fn whole_json(reply: &str) -> Option<Value> {
    let mut t = reply.trim();
    if let Some(inner) = t.strip_prefix("```").and_then(|r| r.strip_suffix("```")) {
        let (tag, body) = inner.split_once('\n')?;
        if !(tag.trim().is_empty() || tag.trim().eq_ignore_ascii_case("json")) || body.contains("```") {
            return None;
        }
        t = body.trim();
    }
    parse_strict(t).ok()
}

/// The value of the one `FINAL:` line, which must be the last line.
fn final_value(reply: &str) -> Option<&str> {
    let lines: Vec<&str> = reply.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.iter().filter(|l| l.starts_with("FINAL:")).count() != 1 {
        return None;
    }
    let value = lines.last()?.strip_prefix("FINAL:")?.trim();
    (!value.is_empty()).then_some(value)
}

/// The content of the one fenced code block, if there is exactly one.
fn code_block(reply: &str) -> Option<String> {
    let mut blocks = 0;
    let mut open = false;
    let mut out = String::new();
    for line in reply.lines() {
        if let Some(tag) = line.trim_start().strip_prefix("```") {
            if open {
                if !tag.trim().is_empty() {
                    return None;
                }
                open = false;
            } else {
                if !matches!(tag.trim().to_ascii_lowercase().as_str(), "" | "python" | "py") {
                    return None;
                }
                open = true;
                blocks += 1;
            }
        } else if open {
            out.push_str(line);
            out.push('\n');
        }
    }
    (blocks == 1 && !open && !out.trim().is_empty()).then_some(out)
}

/// `(answer, evidence)` of an evidence reply.
fn evidence_reply(reply: &str) -> Option<(String, String)> {
    let v = whole_json(reply)?;
    let o = v.as_object()?;
    if o.len() != 2 {
        return None;
    }
    Some((o.get("answer")?.as_str()?.to_string(), o.get("evidence")?.as_str()?.to_string()))
}

/// A quote that is really in the source and long enough to mean something.
fn real_quote(source: &str, quote: &str) -> bool {
    let q = quote.trim();
    q.chars().count() >= MIN_QUOTE_CHARS && q.split_whitespace().count() >= MIN_QUOTE_WORDS && source.contains(q)
}

/// A reply read as a tool call, checked by the gateway's own tool validation.
/// Pure: nothing is run and nothing is recorded.
fn tool_reply(reply: &str) -> Result<(String, String), &'static str> {
    let v = whole_json(reply).ok_or("The reply was not one JSON object.")?;
    let o = v.as_object().ok_or("The reply was not one JSON object.")?;
    if o.len() != 2 {
        return Err("The reply did not have exactly the keys tool and arguments.");
    }
    let name = o.get("tool").and_then(Value::as_str).ok_or("The reply had no tool name.")?;
    let args = o.get("arguments").ok_or("The reply had no arguments.")?;
    let call = canonicalize(name, args).map_err(|_| "Not a valid call: unknown tool or wrong arguments.")?;
    let args = serde_json::to_string(&call.args).map_err(|_| "Not a valid call.")?;
    Ok((call.tool.name().to_string(), args))
}

/// The answer a reply gives, normalised for comparing replies with each
/// other. `None` when the reply does not have the asked-for shape.
pub fn answer_key(grader: &Grader, reply: &str) -> Option<String> {
    if reply.len() > MAX_REPLY_BYTES {
        return None;
    }
    match grader {
        Grader::Json(_) => whole_json(reply).filter(Value::is_object).map(|v| v.to_string()),
        Grader::Final(_) => final_value(reply).map(str::to_string),
        Grader::Exact(_) => Some(reply.trim().replace("\r\n", "\n")).filter(|s| !s.is_empty()),
        Grader::Evidence { .. } => evidence_reply(reply).map(|(a, _)| a.trim().to_string()),
        Grader::Tool { .. } => tool_reply(reply).ok().map(|(t, a)| format!("{t}{a}")),
        Grader::Code { .. } => code_block(reply),
    }
}

/// Whether the reply has a form the harness can accept, judged only on what
/// the prompt showed the model (an invented quote is visible; a wrong answer
/// is not).
pub fn format_ok(grader: &Grader, reply: &str) -> bool {
    match grader {
        // Only the visible rule: telling cascade about `must_quote` would leak the key.
        Grader::Evidence { source, question, .. } => {
            evidence_reply(reply).is_some_and(|(_, q)| real_quote(source, &q) && !question.contains(q.trim()))
        }
        _ => answer_key(grader, reply).is_some(),
    }
}

/// Grade one reply against the expected answer.
pub async fn grade(grader: &Grader, reply: &str, verifier: &Verifier) -> Grade {
    if reply.trim().is_empty() {
        return fail("The reply was empty.");
    }
    if reply.len() > MAX_REPLY_BYTES {
        return fail("The reply was too long to grade.");
    }
    match grader {
        Grader::Json(expected) => match (whole_json(reply), serde_json::from_str::<Value>(expected)) {
            (None, _) => fail("The reply was not one JSON value on its own."),
            (Some(got), Ok(want)) if got == want => pass(),
            _ => fail("The JSON fields or their types did not match."),
        },
        Grader::Final(expected) => match final_value(reply) {
            None => fail("There was not exactly one closing FINAL: line."),
            Some(v) if v == *expected => pass(),
            Some(_) => fail("The final answer did not match."),
        },
        Grader::Exact(expected) => {
            if reply.trim().replace("\r\n", "\n") == *expected {
                pass()
            } else {
                fail("The reply was not exactly what the instruction asked for.")
            }
        }
        Grader::Evidence { answer, source, question, must_quote } => match evidence_reply(reply) {
            None => fail("The reply was not a JSON object with just answer and evidence."),
            Some((a, q)) => {
                let quote = q.trim();
                if a.trim() != *answer {
                    if real_quote(source, quote) {
                        fail("The answer did not match.")
                    } else {
                        fail("The answer did not match and the quote is not from the source.")
                    }
                } else if !real_quote(source, quote) {
                    fail("The answer matched, but the quote is not a long enough exact span of the source.")
                } else if question.contains(quote) {
                    fail("The answer matched, but the quote only repeats the question.")
                } else if !must_quote.iter().all(|phrase| quote.contains(phrase)) {
                    fail("The answer matched, but the quote does not show it.")
                } else {
                    pass()
                }
            }
        },
        Grader::Tool { tool, args } => {
            let want = serde_json::from_str::<Value>(args).ok().and_then(|a| canonicalize(tool, &a).ok());
            let want = want.and_then(|c| Some((c.tool.name().to_string(), serde_json::to_string(&c.args).ok()?)));
            match (tool_reply(reply), want) {
                (Err(why), _) => malformed(why),
                (Ok(got), Some(want)) if got == want => pass(),
                (Ok(got), Some(want)) if got.0 == want.0 => fail("Right tool, but the arguments did not match."),
                _ => fail("A different tool was called."),
            }
        }
        Grader::Code { tests } => match code_block(reply) {
            None => fail("There was not exactly one Python code block."),
            Some(code) => match verifier(code, tests.to_string()).await {
                CodeVerdict::Passed => pass(),
                CodeVerdict::Failed => fail("The code ran and did not pass the tests."),
                CodeVerdict::NotVerified => Grade {
                    outcome: Outcome::NotGraded,
                    reason: "The code was not run (no usable sandbox or Python), so it is not graded.".into(),
                    malformed: false,
                },
            },
        },
    }
}
