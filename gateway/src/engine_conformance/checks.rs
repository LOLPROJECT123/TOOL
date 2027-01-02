//! The fixed requests, and what counts as an answer to each.
//!
//! What the engine sends is untrusted. It is read to decide an outcome and then
//! dropped: a note here is TOOL's own words, with numbers at most.

use super::pictures;
use crate::engine_host::ask::{Lost, Reply, To};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Works,
    DoesNotWork,
    /// The engine refused the request itself.
    NotSupported,
    NotTested,
    /// A figure the server gave, shown as it is: neither passed nor failed.
    Reported,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub outcome: Outcome,
    pub note: String,
}

fn verdict(outcome: Outcome, note: impl Into<String>) -> Verdict {
    Verdict { outcome, note: note.into() }
}

pub(super) fn works(note: impl Into<String>) -> Verdict {
    verdict(Outcome::Works, note)
}

pub(super) fn broken(note: impl Into<String>) -> Verdict {
    verdict(Outcome::DoesNotWork, note)
}

pub fn untested(note: impl Into<String>) -> Verdict {
    verdict(Outcome::NotTested, note)
}

/// What coding agents usually want. Below it the result says so.
pub const CONTEXT_FLOOR_64K: u64 = 64_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Check {
    Plain,
    Stream,
    Json,
    OneTool,
    SeveralTools,
    Limit,
    Embeddings,
    Pictures,
    ContextFloor64k,
}

pub const ALL: [Check; 9] = [
    Check::Plain,
    Check::Stream,
    Check::Json,
    Check::OneTool,
    Check::SeveralTools,
    Check::Limit,
    Check::Embeddings,
    Check::Pictures,
    Check::ContextFloor64k,
];

/// The limit of the "stops at the limit" request.
const SHORT: u64 = 8;

const PLAIN: &str = r#"{"messages":[{"role":"user","content":"Reply with one short greeting."}],"max_tokens":512,"stream":false}"#;
const STREAM: &str = r#"{"messages":[{"role":"user","content":"Count from one to ten in words."}],"max_tokens":512,"stream":true}"#;
const JSON: &str = r#"{"messages":[{"role":"user","content":"Name one fruit and the number of letters in its name. Answer as JSON with the fields fruit (text) and letters (whole number)."}],"max_tokens":512,"stream":false,"response_format":{"type":"json_schema","json_schema":{"name":"fruit","strict":true,"schema":{"type":"object","properties":{"fruit":{"type":"string"},"letters":{"type":"integer"}},"required":["fruit","letters"],"additionalProperties":false}}}}"#;
const ONE_TOOL: &str = r#"{"messages":[{"role":"user","content":"What is the weather in Paris? Use the tool."}],"max_tokens":512,"stream":false,"tools":[{"type":"function","function":{"name":"get_weather","description":"The weather in a city now.","parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"],"additionalProperties":false}}}]}"#;
const SEVERAL_TOOLS: &str = r#"{"messages":[{"role":"user","content":"What is the weather in Paris, and what time is it in Tokyo? Call both tools now, in one reply."}],"max_tokens":512,"stream":false,"parallel_tool_calls":true,"tools":[{"type":"function","function":{"name":"get_weather","description":"The weather in a city now.","parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"],"additionalProperties":false}}},{"type":"function","function":{"name":"get_time","description":"The time in a city now.","parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"],"additionalProperties":false}}}]}"#;
const LIMIT: &str = r#"{"messages":[{"role":"user","content":"Write the numbers from 1 to 200 in words."}],"max_tokens":8,"stream":false}"#;
const EMBEDDINGS: &str = r#"{"input":"The quick brown fox jumps over the lazy dog."}"#;

impl Check {
    pub fn id(self) -> &'static str {
        match self {
            Check::Plain => "plain",
            Check::Stream => "stream",
            Check::Json => "json",
            Check::OneTool => "one_tool",
            Check::SeveralTools => "several_tools",
            Check::Limit => "limit",
            Check::Embeddings => "embeddings",
            Check::Pictures => "pictures",
            Check::ContextFloor64k => "context_floor_64k",
        }
    }

    /// What is sent for one try: one request, or one for each picture.
    pub fn requests(self) -> Vec<(To, &'static str)> {
        let chat = |body| vec![(To::Chat, body)];
        match self {
            Check::Plain => chat(PLAIN),
            Check::Stream => chat(STREAM),
            Check::Json => chat(JSON),
            Check::OneTool => chat(ONE_TOOL),
            Check::SeveralTools => chat(SEVERAL_TOOLS),
            Check::Limit => chat(LIMIT),
            Check::Embeddings => vec![(To::Embeddings, EMBEDDINGS)],
            Check::Pictures => pictures::requests().iter().map(|body| (To::Chat, body.as_str())).collect(),
            Check::ContextFloor64k => Vec::new(),
        }
    }
}

/// 8192 as "8,192".
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Say what context per slot the running server reports. A small one is not a fault.
pub fn judge_context_floor(loaded_ctx: Option<u64>) -> Verdict {
    let Some(n) = loaded_ctx else {
        return untested("The server did not report a loaded context size per slot.");
    };
    let mut note = format!("Context: {} tokens", grouped(n));
    if n < CONTEXT_FLOOR_64K {
        note += &format!(", less than the {} that coding agents usually want", grouped(CONTEXT_FLOOR_64K));
    }
    note.push('.');
    verdict(Outcome::Reported, note)
}

/// What a missing answer says: never "does not work".
pub fn lost(why: Lost) -> Verdict {
    match why {
        Lost::Gone { .. } => untested("The server stopped during this check."),
        Lost::TimeLimit => untested("No full answer within the time limit."),
        Lost::Connection => untested("The connection to the engine was lost."),
        Lost::TooLarge => untested("The answer was larger than TOOL reads."),
    }
}

/// A reply that TOOL's own limit ended says nothing against the model.
const CUT_OFF: &str = "The reply was cut off before it was complete.";

#[cfg(test)]
pub fn judge(check: Check, reply: &Reply) -> Verdict {
    judge_at(check, 0, reply)
}

/// `at`: which of the check's requests this answers.
pub fn judge_at(check: Check, at: usize, reply: &Reply) -> Verdict {
    if reply.status != 200 {
        return if check == Check::Pictures { pictures::refusal(reply) } else { refused(reply) };
    }
    if check == Check::Stream {
        return stream(&reply.body);
    }
    let Ok(answer) = serde_json::from_slice::<Value>(&reply.body) else {
        return broken("The answer was not readable.");
    };
    if check == Check::Embeddings {
        return embeddings(&answer);
    }
    let choice = &answer["choices"][0];
    let message = &choice["message"];
    if !message.is_object() {
        return broken("The answer held no reply.");
    }
    if check == Check::Limit {
        return limit(&answer);
    }
    let content = message["content"].as_str().unwrap_or("").trim();
    let calls = message["tool_calls"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let thought = message["reasoning_content"].as_str().is_some_and(|t| !t.is_empty());
    if content.is_empty() && calls.is_empty() && thought && choice["finish_reason"] == "length" {
        return untested("The model used the whole limit on thinking, so no reply was seen.");
    }
    let judged = match check {
        Check::Plain if content.is_empty() => broken("The reply was empty."),
        Check::Plain => works("A reply with text arrived."),
        Check::Json => form(content),
        Check::OneTool => tools(calls, &["get_weather"]),
        Check::SeveralTools => tools(calls, &["get_weather", "get_time"]),
        Check::Pictures => pictures::answer(content, at),
        _ => untested("TOOL does not test this."),
    };
    // An engine may close half-written arguments itself, so a cut-off tool
    // call says nothing either way.
    let tool_check = matches!(check, Check::OneTool | Check::SeveralTools);
    if (tool_check || judged.outcome == Outcome::DoesNotWork) && choice["finish_reason"] == "length" {
        return untested(CUT_OFF);
    }
    judged
}

/// An answer that is not a 200.
pub(super) fn refused(reply: &Reply) -> Verdict {
    let status = reply.status;
    let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    let kind = body["error"]["type"].as_str().unwrap_or("");
    let said = body["error"]["message"].as_str().unwrap_or("").to_ascii_lowercase();
    match status {
        401 | 403 => return untested("The engine did not accept TOOL's request key."),
        429 | 503 => return untested("The engine was busy or still loading."),
        _ => {}
    }
    if kind == "exceed_context_size_error" || said.contains("context size") {
        return untested("The request did not fit the loaded context.");
    }
    let says_so = kind == "not_supported_error"
        || ["not supported", "does not support", "unsupported", "requires --"].iter().any(|w| said.contains(w));
    if says_so || matches!(status, 400 | 404 | 405 | 415 | 422 | 501) {
        return verdict(Outcome::NotSupported, format!("The engine refused this request (status {status})."));
    }
    broken(format!("The engine answered with status {status}."))
}

/// Server-sent events: several parts with text, then `[DONE]`.
fn stream(body: &[u8]) -> Verdict {
    let text = String::from_utf8_lossy(body);
    let mut parts = 0;
    let mut done = false;
    let mut cut_off = false;
    for data in text.lines().filter_map(|l| l.strip_prefix("data:")).map(str::trim) {
        if done {
            return broken("Data followed the end of the stream.");
        }
        if data == "[DONE]" {
            done = true;
            continue;
        }
        let Ok(part) = serde_json::from_str::<Value>(data) else {
            return broken("A part of the stream was not readable.");
        };
        if !part["error"].is_null() {
            return broken("The stream reported an error.");
        }
        let choice = &part["choices"][0];
        if let Some(reason) = choice["finish_reason"].as_str() {
            cut_off = reason == "length";
        }
        // Thinking is not the reply.
        if choice["delta"]["content"].as_str().is_some_and(|t| !t.is_empty()) {
            parts += 1;
        }
    }
    if parts < 2 && cut_off {
        return untested(CUT_OFF);
    }
    match (done, parts) {
        (false, _) => broken("The stream stopped without saying it was complete."),
        (true, n) if n < 2 => broken("The reply did not arrive in several parts."),
        (true, n) => works(format!("The answer was made of {n} parts.")),
    }
}

/// Exactly these fields, each text or a whole number as asked.
fn form(content: &str) -> Verdict {
    let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(content) else {
        return broken("The reply was not a JSON object.");
    };
    let fruit = fields.get("fruit").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let letters = fields.get("letters").is_some_and(|n| n.is_i64() || n.is_u64());
    if fields.len() == 2 && fruit && letters {
        works("The reply was JSON with exactly the asked fields and types.")
    } else {
        broken("The JSON did not have exactly the asked fields and types.")
    }
}

/// Each asked tool called once, with one argument `city` as text.
fn tools(calls: &[Value], asked: &[&str]) -> Verdict {
    if calls.is_empty() {
        return broken("No tool was called.");
    }
    let mut left: Vec<&str> = asked.to_vec();
    for call in calls {
        let name = call["function"]["name"].as_str().unwrap_or("");
        let Some(at) = left.iter().position(|n| *n == name) else {
            return broken("A tool was called that was not asked for, or one was called twice.");
        };
        left.remove(at);
        let arguments = call["function"]["arguments"].as_str().and_then(|a| serde_json::from_str::<Value>(a).ok());
        let fits = arguments.as_ref().and_then(Value::as_object).is_some_and(|a| {
            a.len() == 1 && a.get("city").and_then(Value::as_str).is_some_and(|c| !c.is_empty())
        });
        if !fits {
            return broken("A tool's arguments did not parse or did not fit.");
        }
    }
    if !left.is_empty() {
        return broken("Not every asked tool was called.");
    }
    works(if asked.len() == 1 {
        "The asked tool was called with fitting arguments."
    } else {
        "Both tools were called with fitting arguments."
    })
}

fn limit(answer: &Value) -> Verdict {
    let choice = &answer["choices"][0];
    let used = answer["usage"]["completion_tokens"].as_u64();
    let words: usize = ["content", "reasoning_content"]
        .iter()
        .filter_map(|k| choice["message"][*k].as_str())
        .map(|t| t.split_whitespace().count())
        .sum();
    // The words are counted only when the engine gives no count of its own.
    if used.map_or(words as u64 > SHORT, |n| n > SHORT) {
        return broken("The reply was longer than the limit.");
    }
    match (choice["finish_reason"].as_str(), used) {
        (Some("length"), Some(SHORT)) => works("The reply ended at the limit."),
        (Some("length"), Some(_)) => untested("By the engine's own count the reply ended before the limit."),
        (Some("length"), None) => untested("The engine did not say how long the reply was."),
        (Some("stop"), _) => untested("The reply ended by itself before the limit."),
        _ => broken("The engine did not say that the limit ended the reply."),
    }
}

fn embeddings(answer: &Value) -> Verdict {
    match answer["data"][0]["embedding"].as_array() {
        Some(list) if !list.is_empty() && list.iter().all(|n| n.as_f64().is_some_and(f64::is_finite)) => {
            works(format!("A list of {} numbers.", list.len()))
        }
        _ => broken("The answer held no list of numbers."),
    }
}
