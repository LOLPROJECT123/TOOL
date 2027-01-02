//! `POST /v1/messages` (#118): Anthropic's Messages shape, text and tool
//! calls, not streamed.
//!
//! The request is put into the chat shape and answered by the handler of
//! `/v1/chat/completions`, so its checks, spending, records and trace are the
//! ones used here. This file only translates, and refuses what that shape
//! cannot carry. TOOL runs no tool here.

use super::openai_v1::{openai_v1_chat_completions, OpenAiV1ChatReq};
use super::AppState;
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

/// Goes ahead of a result marked `is_error`: the chat shape has no field for it.
const TOOL_ERROR: &str = "The tool reported an error:";

/// A refusal in Anthropic's error shape.
struct Refused {
    status: StatusCode,
    message: String,
    code: Value,
    /// The provider's label for a declined request; otherwise `null`.
    category: Value,
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let kind = match self.status.as_u16() {
            402 => "billing_error",
            403 => "permission_error",
            413 => "request_too_large",
            500.. => "api_error",
            _ => "invalid_request_error",
        };
        let mut error = json!({ "type": kind, "message": self.message, "code": self.code });
        if !self.category.is_null() {
            error["category"] = self.category;
        }
        (self.status, Json(json!({ "type": "error", "error": error }))).into_response()
    }
}

fn bad(code: &str, message: impl Into<String>) -> Refused {
    Refused { status: StatusCode::BAD_REQUEST, message: message.into(), code: code.into(), category: Value::Null }
}

fn unsupported(field: &str) -> Refused {
    bad("unsupported_parameter", format!("TOOL does not support `{field}` here yet. Leave it out and send the request again."))
}

fn unreadable() -> Refused {
    bad("unreadable_body", "TOOL could not read this request. Send JSON with \"model\", \"max_tokens\" and \"messages\".")
}

/// The body was not taken. The rejection's own text can quote it, so only the
/// status is used.
fn not_taken(status: StatusCode) -> Refused {
    let (message, code) = match status {
        StatusCode::PAYLOAD_TOO_LARGE => {
            ("This request is too large for TOOL. Make it smaller and send it again.", "request_too_large")
        }
        StatusCode::UNSUPPORTED_MEDIA_TYPE => {
            ("TOOL reads JSON only. Send the request with the content type application/json.", "unsupported_content_type")
        }
        _ => return unreadable(),
    };
    Refused { status, message: message.into(), code: code.into(), category: Value::Null }
}

/// Fields that can ask for something this route does not do, each with the test
/// for a value that asks for nothing. `null` always asks for nothing.
const CHECKED: [(&str, fn(&Value) -> bool); 6] = [
    ("stream", |v| *v == Value::Bool(false)),
    ("thinking", |v| v["type"] == "disabled"),
    ("stop_sequences", is_empty_list),
    ("mcp_servers", is_empty_list),
    ("container", |_| false),
    ("output_format", |_| false),
];

fn is_empty_list(v: &Value) -> bool {
    v.as_array().is_some_and(Vec::is_empty)
}

/// The text of `content`: a string, or a list of `text` blocks joined by line
/// breaks. `under` is the field a refusal names. The other keys of a block go
/// into `unread`, their names after `prefix`, to be named in the reply.
fn text_of(content: Value, under: &str, unread: &mut Map<String, Value>, prefix: &str) -> Result<String, Refused> {
    let shape = || bad("invalid_value", format!("Send `{under}` as a string or as a list of `text` blocks."));
    let blocks = match content {
        Value::String(text) => return Ok(text),
        Value::Array(blocks) if !blocks.is_empty() => blocks,
        _ => return Err(shape()),
    };
    let mut texts = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block["type"].as_str() {
            Some("text") => {
                texts.push(block["text"].as_str().ok_or_else(shape)?.to_string());
                let others = block.as_object().into_iter().flatten().filter(|(key, _)| *key != "type" && *key != "text");
                unread.extend(others.map(|(key, value)| (format!("{prefix}{key}"), value.clone())));
            }
            // Only these names are repeated back.
            Some(
                kind @ ("image" | "document" | "search_result" | "tool_use" | "tool_result" | "thinking" | "redacted_thinking"),
            ) => return Err(unsupported(&format!("{under}.{kind}"))),
            _ => return Err(unsupported(&format!("{under}.type"))),
        }
    }
    Ok(texts.join("\n"))
}

/// One entry of `tools` as a function definition. Keys not read here stay
/// beside it, where the chat route names them as unused.
fn function_tool(tool: Value) -> Result<Value, Refused> {
    let shape = || {
        let message = "Each of `tools` needs a `name`, an `input_schema` object and, if given, a `description` that is text.";
        bad("invalid_value", message)
    };
    let Value::Object(mut tool) = tool else { return Err(shape()) };
    // Any other type is a tool the provider would run or define itself.
    match tool.remove("type") {
        None | Some(Value::Null) => {}
        Some(kind) if kind == "custom" => {}
        _ => return Err(unsupported("tools.type")),
    }
    // Both change who sees or may call the tool.
    if tool.remove("defer_loading").is_some_and(|v| !v.is_null() && v != false) {
        return Err(unsupported("tools.defer_loading"));
    }
    if tool.remove("allowed_callers").is_some_and(|v| !v.is_null() && v != json!(["direct"])) {
        return Err(unsupported("tools.allowed_callers"));
    }
    let mut function = Map::new();
    let name = tool.remove("name").filter(Value::is_string).ok_or_else(shape)?;
    function.insert("name".into(), name);
    let schema = tool.remove("input_schema").filter(Value::is_object).ok_or_else(shape)?;
    function.insert("parameters".into(), schema);
    match tool.remove("description") {
        None | Some(Value::Null) => {}
        Some(text @ Value::String(_)) => {
            function.insert("description".into(), text);
        }
        Some(_) => return Err(shape()),
    }
    if let Some(strict) = tool.remove("strict") {
        function.insert("strict".into(), strict);
    }
    tool.insert("type".into(), "function".into());
    tool.insert("function".into(), function.into());
    Ok(tool.into())
}

/// `tools` and `tool_choice` in the chat shape.
fn tool_fields(body: &mut Map<String, Value>) -> Result<(), Refused> {
    let tools = match body.remove("tools") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(tools)) => tools,
        Some(_) => return Err(bad("invalid_value", "Send `tools` as a list.")),
    };
    let offered = !tools.is_empty();
    if offered {
        let tools = tools.into_iter().map(function_tool).collect::<Result<Vec<_>, _>>()?;
        body.insert("tools".into(), tools.into());
    }
    let Some(choice) = body.remove("tool_choice").filter(|v| !v.is_null()) else { return Ok(()) };
    let chat = match choice["type"].as_str() {
        Some("auto") => json!("auto"),
        Some("none") => json!("none"),
        Some("any") => json!("required"),
        Some("tool") => {
            let name = choice["name"].as_str().ok_or_else(|| bad("invalid_value", "Send `tool_choice.name`."))?;
            json!({ "type": "function", "function": { "name": name } })
        }
        _ => return Err(bad("invalid_value", "Send `tool_choice.type` as `auto`, `any`, `tool` or `none`.")),
    };
    // The chat route does not pass this on, and a reply could hold several calls.
    let one_at_a_time = !matches!(choice["disable_parallel_tool_use"], Value::Null | Value::Bool(false));
    if one_at_a_time && offered && chat != "none" {
        return Err(unsupported("tool_choice.disable_parallel_tool_use"));
    }
    // Without a tool, `auto` and `none` ask for nothing.
    if offered || !(chat == "auto" || chat == "none") {
        body.insert("tool_choice".into(), chat);
    }
    Ok(())
}

/// The `id` of a call or of the call a result answers.
fn call_id<'a>(block: &'a Value, key: &str, field: &str) -> Result<&'a str, Refused> {
    let id = block[key].as_str().filter(|id| !id.is_empty());
    id.ok_or_else(|| bad("invalid_value", format!("Send `{field}.{key}`.")))
}

/// Keys of a tool block that are not read, to be named in the reply.
fn other_keys(block: &Value, read: &[&str], unread: &mut Map<String, Value>) {
    let others = block.as_object().into_iter().flatten().filter(|(key, _)| !read.contains(&key.as_str()));
    unread.extend(others.map(|(key, value)| (format!("content.{key}"), value.clone())));
}

/// A `tool_use` block as a call of the chat shape.
fn call_of(block: &Value, unread: &mut Map<String, Value>) -> Result<Value, Refused> {
    let id = call_id(block, "id", "messages.content.tool_use")?;
    let (Some(name), true) = (block["name"].as_str(), block["input"].is_object()) else {
        return Err(bad("invalid_value", "Each `messages.content.tool_use` needs a `name` and an `input` object."));
    };
    other_keys(block, &["type", "id", "name", "input"], unread);
    let function = json!({ "name": name, "arguments": block["input"].to_string() });
    Ok(json!({ "id": id, "type": "function", "function": function }))
}

/// A `tool_result` block as the call it answers and a `tool` message.
fn result_of(block: &Value, mut message: Map<String, Value>) -> Result<(String, Value), Refused> {
    let under = "messages.content.tool_result";
    let id = call_id(block, "tool_use_id", under)?.to_string();
    // A result that is not the final one.
    if !block["status"].is_null() {
        return Err(unsupported("messages.content.tool_result.status"));
    }
    let failed = match &block["is_error"] {
        Value::Null => false,
        Value::Bool(failed) => *failed,
        _ => return Err(bad("invalid_value", "Send `messages.content.tool_result.is_error` as true or false.")),
    };
    let mut content = match &block["content"] {
        Value::Null => String::new(),
        Value::Array(blocks) if blocks.is_empty() => String::new(),
        content => text_of(content.clone(), under, &mut message, "content.")?,
    };
    if failed {
        content = format!("{TOOL_ERROR} {content}");
    }
    other_keys(block, &["type", "tool_use_id", "content", "is_error", "status"], &mut message);
    message.insert("role".into(), "tool".into());
    message.insert("tool_call_id".into(), id.clone().into());
    message.insert("content".into(), content.into());
    Ok((id, message.into()))
}

/// Which calls of the conversation still wait for their result.
#[derive(Default)]
struct Calls {
    waiting: Vec<String>,
    made: HashSet<String>,
}

fn unanswered(at: usize) -> Refused {
    let message = format!(
        "Every `tool_use` needs a `tool_result` in the next message, ahead of its text. See message {at} of `messages`."
    );
    bad("invalid_value", message)
}

/// One message as chat messages: a result is a message of its own there, and
/// comes before the text. `at` counts from 1.
fn add_message(
    mut message: Map<String, Value>,
    at: usize,
    calls: &mut Calls,
    out: &mut Vec<Value>,
) -> Result<(), Refused> {
    let assistant = match message.get("role").and_then(Value::as_str) {
        Some("user") => false,
        Some("assistant") => true,
        _ => {
            let message = "TOOL reads the message roles user and assistant here. Put instructions in `system`.";
            return Err(bad("invalid_value", message));
        }
    };
    // This route takes calls as `tool_use` blocks only.
    if message.get("tool_calls").is_some_and(|v| !v.is_null()) {
        return Err(unsupported("messages.tool_calls"));
    }
    let content = message.remove("content").ok_or_else(unreadable)?;
    let (mut uses, mut results, mut rest) = (Vec::new(), Vec::new(), Vec::new());
    let content = match content {
        Value::Array(blocks) if !blocks.is_empty() => {
            for block in blocks {
                match block["type"].as_str() {
                    Some("tool_use") if assistant => uses.push(block),
                    Some("tool_result") if !assistant => {
                        if !rest.is_empty() {
                            return Err(unanswered(at));
                        }
                        results.push(block);
                    }
                    _ => rest.push(block),
                }
            }
            (!rest.is_empty()).then(|| Value::Array(rest))
        }
        content => Some(content),
    };

    let answers = !results.is_empty();
    for block in results {
        // What else the message held goes with the first message made of it.
        let (id, result) = result_of(&block, std::mem::take(&mut message))?;
        let Some(place) = calls.waiting.iter().position(|w| *w == id) else {
            let message = format!(
                "A `tool_result` answers no `tool_use` of the message before it, or answers one twice. See message {at} of `messages`."
            );
            return Err(bad("invalid_value", message));
        };
        calls.waiting.remove(place);
        out.push(result);
    }
    if !calls.waiting.is_empty() {
        return Err(unanswered(at));
    }
    // Only results: there is no message left to make.
    if answers && content.is_none() {
        return Ok(());
    }

    let text = match content {
        Some(content) => text_of(content, "messages.content", &mut message, "content.")?,
        None => String::new(),
    };
    if !uses.is_empty() {
        let mut made = Vec::with_capacity(uses.len());
        for block in &uses {
            let call = call_of(block, &mut message)?;
            let id = call["id"].as_str().unwrap_or_default().to_string();
            if !calls.made.insert(id.clone()) {
                let message = format!("Two `tool_use` blocks have the same `id`. See message {at} of `messages`.");
                return Err(bad("invalid_value", message));
            }
            calls.waiting.push(id);
            made.push(call);
        }
        message.insert("tool_calls".into(), made.into());
    }
    message.insert("role".into(), if assistant { "assistant" } else { "user" }.into());
    message.insert("content".into(), text.into());
    out.push(message.into());
    Ok(())
}

/// The request as `/v1/chat/completions` takes it, and for each of its
/// messages the place in `messages` it came from. What is not read here is
/// passed along, so that it is checked and named as it is there.
fn chat_request(mut body: Map<String, Value>) -> Result<(OpenAiV1ChatReq, Vec<usize>), Refused> {
    for (field, asks_nothing) in CHECKED {
        match body.remove(field) {
            Some(v) if !v.is_null() && !asks_nothing(&v) => return Err(unsupported(field)),
            _ => {}
        }
    }
    // A required shape of the reply cannot be passed on. Other settings in
    // `output_config` are only left unused.
    if body.get("output_config").is_some_and(|v| !v["format"].is_null()) {
        return Err(unsupported("output_config.format"));
    }
    if !body.get("model").and_then(Value::as_str).is_some_and(|m| !m.is_empty()) {
        return Err(bad("invalid_value", "Send `model`, the name of the model to ask."));
    }
    if !body.get("max_tokens").and_then(Value::as_u64).is_some_and(|n| (1..=u64::from(u32::MAX)).contains(&n)) {
        return Err(bad("invalid_value", "Send `max_tokens`, a whole number above 0."));
    }
    tool_fields(&mut body)?;
    let given = match body.remove("messages") {
        Some(Value::Array(given)) if !given.is_empty() => given,
        _ => return Err(bad("invalid_value", "Send `messages`, a list with at least one message.")),
    };
    let mut messages = Vec::with_capacity(given.len() + 1);
    match body.remove("system") {
        None | Some(Value::Null) => {}
        Some(Value::Array(blocks)) if blocks.is_empty() => {}
        Some(system) => {
            let text = text_of(system, "system", &mut body, "system.")?;
            messages.push(json!({ "role": "system", "content": text }));
        }
    }
    if given.last().is_some_and(|m| m["role"] == "assistant") {
        let message = "TOOL cannot continue an `assistant` message here yet. End `messages` with a `user` message.";
        return Err(bad("unsupported_parameter", message));
    }
    let mut places = vec![0; messages.len()];
    let mut calls = Calls::default();
    for (i, message) in given.into_iter().enumerate() {
        let Value::Object(message) = message else { return Err(unreadable()) };
        add_message(message, i + 1, &mut calls, &mut messages)?;
        places.resize(messages.len(), i + 1);
    }
    body.insert("messages".into(), Value::Array(messages));
    let request = serde_json::from_value(Value::Object(body)).map_err(|_| unreadable())?;
    Ok((request, places))
}

/// A refusal of the chat route in this route's terms: its message numbers
/// count the chat messages, and a schema is `parameters` there.
fn in_our_terms(message: &str, places: &[usize]) -> String {
    let mut parts = message.split("essage ");
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let digits = part.len() - part.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let place = part[..digits].parse::<usize>().ok().and_then(|n| places.get(n.wrapping_sub(1)));
        out.push_str("essage ");
        match place {
            Some(place) => {
                out.push_str(&place.to_string());
                out.push_str(&part[digits..]);
            }
            None => out.push_str(part),
        }
    }
    out.replace("its parameters", "its `input_schema`")
}

/// The reply's blocks: its text, then its calls. `None`: a call is not one the
/// caller could act on, and no `input` is made up for it.
fn reply_blocks(message: &Value, flagged: bool) -> Option<Vec<Value>> {
    let text = message["content"].as_str().unwrap_or_default();
    let calls = message["tool_calls"].as_array().map(Vec::as_slice).unwrap_or_default();
    if flagged {
        return None;
    }
    let mut blocks = Vec::with_capacity(calls.len() + 1);
    if !text.is_empty() || calls.is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    for call in calls {
        let arguments = call["function"]["arguments"].as_str()?;
        let input = serde_json::from_str::<Value>(arguments).ok().filter(Value::is_object)?;
        blocks.push(json!({ "type": "tool_use", "id": call["id"], "name": call["function"]["name"], "input": input }));
    }
    Some(blocks)
}

/// The chat answer in Anthropic's shape. A refusal keeps its status, its
/// message and its code.
async fn translated(chat: Response, places: &[usize]) -> Response {
    let status = chat.status();
    // Built by the chat handler from a reply it has already read whole.
    let body = axum::body::to_bytes(chat.into_body(), usize::MAX).await.ok();
    let Some(mut body) = body.and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else {
        let message = "TOOL could not read its own answer to this request.".to_string();
        let status = StatusCode::INTERNAL_SERVER_ERROR;
        return Refused { status, message, code: Value::Null, category: Value::Null }.into_response();
    };
    if status != StatusCode::OK {
        let error = body["error"].take();
        // A declined request carries the provider's label as its code there.
        let (code, category) = match error["type"].as_str() {
            Some("provider_declined") => (error["type"].clone(), error["code"].clone()),
            _ if error["code"].is_null() => (error["type"].clone(), Value::Null),
            _ => (error["code"].clone(), Value::Null),
        };
        let mut message = error["message"].as_str().unwrap_or_default().to_string();
        if status == StatusCode::BAD_REQUEST {
            message = in_our_terms(&message, places);
        }
        return Refused { status, message, code, category }.into_response();
    }
    let mut telemetry = body["harness_telemetry"].take();
    let usage = body["usage"].take();
    for key in ["cached_tokens", "cost", "cost_source"] {
        telemetry[key] = usage[key].clone();
    }
    let id = body["id"].as_str().unwrap_or_default().trim_start_matches("chatcmpl-");
    let stop_reason = match body["choices"][0]["finish_reason"].as_str() {
        Some("length") => "max_tokens",
        Some("tool_calls") => "tool_use",
        _ => "end_turn",
    };
    let flagged = !telemetry["tool_calls_flagged"].is_null();
    let Some(content) = reply_blocks(&body["choices"][0]["message"], flagged) else {
        // The chat route has recorded the call and its cost by now.
        let message = "The model asked for a tool in a way TOOL cannot hand on: its input could not be read, or the tool was not one to call. The request was run and is counted.";
        let (status, code) = (StatusCode::BAD_GATEWAY, "tool_call_unreadable".into());
        return Refused { status, message: message.into(), code, category: Value::Null }.into_response();
    };
    let reply = json!({
        "id": format!("msg_{id}"),
        "type": "message",
        "role": "assistant",
        "model": body["model"],
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": null,
        // All input tokens, those read from or written to a cache included.
        "usage": { "input_tokens": usage["prompt_tokens"], "output_tokens": usage["completion_tokens"] },
        "harness_telemetry": telemetry
    });
    (StatusCode::OK, Json(reply)).into_response()
}

pub(super) async fn anthropic_v1_messages(
    State(state): State<AppState>,
    principal: crate::principal::Principal,
    body: Result<Json<Map<String, Value>>, JsonRejection>,
) -> Response {
    let request = body.map_err(|e| not_taken(e.status())).and_then(|Json(body)| chat_request(body));
    match request {
        Ok((request, places)) => {
            let chat = openai_v1_chat_completions(State(state), principal, Ok(Json(request))).await;
            translated(chat, &places).await
        }
        Err(refused) => refused.into_response(),
    }
}

#[cfg(test)]
#[path = "anthropic_v1_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "anthropic_v1_tool_tests.rs"]
mod tool_tests;
