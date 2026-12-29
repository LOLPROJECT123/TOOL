//! Tool calls in the OpenAI chat-completions shape (#118), used by hosted
//! providers and local engines alike. Pure functions: nothing is sent, run or
//! repaired. A reply's calls are handed back as written, each one marked.

use super::replay::{openai_stop, Stop};
use super::tool_calls::{
    pieces, CallState, Extra, Finish, Piece, ToolCall, ToolChoice, ToolContext, MAX_REPLY_CALLS,
};
use super::GenerationRequest;
use serde_json::{json, Value};
use std::collections::HashSet;

/// Add `tools` and `tool_choice` to a request body. Without tools the body is
/// left as it is.
pub fn add_tool_fields(body: &mut Value, ctx: &ToolContext) {
    if ctx.tools.is_empty() {
        return;
    }
    let tools: Vec<Value> = ctx
        .tools
        .iter()
        .map(|t| {
            json!({ "type": "function", "function": {
                "name": t.name, "description": t.description, "parameters": t.parameters } })
        })
        .collect();
    body["tools"] = Value::Array(tools);
    match &ctx.choice {
        // The provider's default.
        None | Some(ToolChoice::Auto) => {}
        Some(ToolChoice::None) => body["tool_choice"] = json!("none"),
        Some(ToolChoice::Required) => body["tool_choice"] = json!("required"),
        Some(ToolChoice::Named(name)) => {
            body["tool_choice"] = json!({ "type": "function", "function": { "name": name } });
        }
    }
}

/// `messages` for a hosted provider: `openai_messages`, with the calls and
/// results put on the messages they belong to.
pub fn openai_tool_messages(
    req: &GenerationRequest,
    ctx: &ToolContext,
) -> Result<Vec<Value>, String> {
    // The instruction goes ahead of every message of the request.
    with_extras(super::openai_messages(req), ctx, 0)
}

/// The same for a local engine, whose leading system messages are one.
pub fn local_openai_tool_messages(
    req: &GenerationRequest,
    ctx: &ToolContext,
) -> Result<Vec<Value>, String> {
    let lead = req
        .messages
        .iter()
        .take_while(|m| m.role == "system")
        .count();
    with_extras(super::local_openai_messages(req), ctx, lead)
}

/// `messages[0]` is the instruction; request message `i` follows at
/// `i - merged + 1`, where `merged` messages were joined into the instruction.
/// An extra without its message is an error: nothing is left out unsaid.
fn with_extras(
    mut messages: Vec<Value>,
    ctx: &ToolContext,
    merged: usize,
) -> Result<Vec<Value>, String> {
    for (i, extra) in &ctx.extras {
        let Some(message) = i
            .checked_sub(merged)
            .and_then(|at| messages.get_mut(at + 1))
        else {
            return Err(format!(
                "Message {} is not sent on its own, so its tool data has no place.",
                i + 1
            ));
        };
        match extra {
            Extra::Calls(calls) => {
                if message["content"] == "" {
                    message["content"] = Value::Null;
                }
                message["tool_calls"] = calls
                    .iter()
                    .map(|c| {
                        json!({ "id": c.id, "type": "function",
                                "function": { "name": c.name, "arguments": c.arguments } })
                    })
                    .collect();
            }
            Extra::ResultFor { call_id } => message["tool_call_id"] = json!(call_id),
        }
    }
    Ok(messages)
}

/// What a reply holds.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplyParts {
    /// The call path reads text and stop the way it does for every reply.
    #[allow(dead_code)]
    pub text: Option<String>,
    pub calls: Vec<ToolCall>,
    pub finish: Finish,
    /// A declined reply has neither text nor calls.
    #[allow(dead_code)]
    pub stop: Stop,
}

/// Read a whole (not streamed) reply to a request made with `ctx`. Calls in a
/// reply to a request without tools are ignored, as they are today.
pub fn read_reply(reply: &Value, ctx: &ToolContext) -> Result<ReplyParts, String> {
    let choice = &reply["choices"][0];
    let stop = openai_stop(choice);
    if matches!(stop, Stop::Declined { .. }) {
        return Ok(ReplyParts {
            text: None,
            calls: Vec::new(),
            finish: Finish::Stop,
            stop,
        });
    }
    let message = &choice["message"];
    let text = message["content"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let asked = message["tool_calls"]
        .as_array()
        .filter(|_| !ctx.tools.is_empty());
    let asked = asked.map(Vec::as_slice).unwrap_or_default();
    if asked.len() > MAX_REPLY_CALLS {
        return Err("The model returned more tool calls than TOOL passes on.".into());
    }
    // Ids already in the conversation: some engines count from the start again.
    let mut ids: HashSet<String> = ctx
        .extras
        .values()
        .filter_map(|e| match e {
            Extra::Calls(calls) => Some(calls),
            Extra::ResultFor { .. } => None,
        })
        .flatten()
        .map(|c| c.id.clone())
        .collect();
    let calls: Vec<ToolCall> = asked
        .iter()
        .map(|call| {
            let name = call["function"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let arguments = match &call["function"]["arguments"] {
                Value::String(text) => text.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            let given = call["id"]
                .as_str()
                .filter(|id| !id.is_empty() && !ids.contains(*id));
            let id = given.map_or_else(
                || format!("call_{}", uuid::Uuid::new_v4().simple()),
                str::to_string,
            );
            ids.insert(id.clone());
            let state = state_of(&name, &arguments, ctx);
            ToolCall {
                id,
                name,
                arguments,
                state,
            }
        })
        .collect();
    let finish = if stop == Stop::CutOff {
        Finish::Length
    } else if calls.is_empty() {
        Finish::Stop
    } else {
        Finish::ToolCalls
    };
    Ok(ReplyParts {
        text,
        calls,
        finish,
        stop,
    })
}

fn state_of(name: &str, arguments: &str, ctx: &ToolContext) -> CallState {
    if ctx.choice == Some(ToolChoice::None) {
        return CallState::NotAskedFor;
    }
    if !ctx.tools.iter().any(|t| t.name == name) {
        return CallState::UnknownName;
    }
    match serde_json::from_str::<Value>(arguments) {
        Err(_) => CallState::NotJson,
        Ok(value) if !value.is_object() => CallState::NotAnObject,
        Ok(_) if has_repeated_key(arguments) => CallState::RepeatedKey,
        Ok(_) => CallState::Good,
    }
}

/// Whether an object of this JSON text gives a key twice, escapes aside.
fn has_repeated_key(json: &str) -> bool {
    let mut open: Vec<HashSet<String>> = Vec::new();
    for piece in pieces(json) {
        match piece {
            Piece::Open => open.push(HashSet::new()),
            Piece::Close => drop(open.pop()),
            Piece::Key(key) => {
                if open.last_mut().is_some_and(|keys| !keys.insert(key)) {
                    return true;
                }
            }
            Piece::Text(_) | Piece::Number(_) => {}
        }
    }
    false
}

#[cfg(test)]
#[path = "tool_wire_openai_tests.rs"]
mod tests;
