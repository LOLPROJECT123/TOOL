//! `POST /v1/messages` (#118): Anthropic's Messages shape, text only and not
//! streamed.
//!
//! The request is put into the chat shape and answered by the handler of
//! `/v1/chat/completions`, so its checks, spending, records and trace are the
//! ones used here. This file only translates, and refuses what that shape
//! cannot carry.

use super::openai_v1::{openai_v1_chat_completions, OpenAiV1ChatReq};
use super::AppState;
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Map, Value};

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
const CHECKED: [(&str, fn(&Value) -> bool); 8] = [
    ("stream", |v| *v == Value::Bool(false)),
    ("tools", is_empty_list),
    ("tool_choice", |v| matches!(v["type"].as_str(), Some("auto" | "none"))),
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
            Some(kind @ ("image" | "document" | "tool_use" | "tool_result" | "thinking" | "redacted_thinking")) => {
                return Err(unsupported(&format!("{under}.{kind}")))
            }
            _ => return Err(unsupported(&format!("{under}.type"))),
        }
    }
    Ok(texts.join("\n"))
}

/// The request as `/v1/chat/completions` takes it. What is not read here is
/// passed along, so that it is checked and named as it is there.
fn chat_request(mut body: Map<String, Value>) -> Result<OpenAiV1ChatReq, Refused> {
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
    for message in given {
        let Value::Object(mut message) = message else { return Err(unreadable()) };
        if !matches!(message.get("role").and_then(Value::as_str), Some("user" | "assistant")) {
            let message = "TOOL reads the message roles user and assistant here. Put instructions in `system`.";
            return Err(bad("invalid_value", message));
        }
        let content = message.remove("content").ok_or_else(unreadable)?;
        let text = text_of(content, "messages.content", &mut message, "content.")?;
        message.insert("content".into(), text.into());
        messages.push(Value::Object(message));
    }
    body.insert("messages".into(), Value::Array(messages));
    serde_json::from_value(Value::Object(body)).map_err(|_| unreadable())
}

/// The chat answer in Anthropic's shape. A refusal keeps its status, its
/// message and its code.
async fn translated(chat: Response) -> Response {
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
        let message = error["message"].as_str().unwrap_or_default().to_string();
        return Refused { status, message, code, category }.into_response();
    }
    let mut telemetry = body["harness_telemetry"].take();
    let usage = body["usage"].take();
    for key in ["cached_tokens", "cost", "cost_source"] {
        telemetry[key] = usage[key].clone();
    }
    let id = body["id"].as_str().unwrap_or_default().trim_start_matches("chatcmpl-");
    let stop_reason = if body["choices"][0]["finish_reason"] == "length" { "max_tokens" } else { "end_turn" };
    let reply = json!({
        "id": format!("msg_{id}"),
        "type": "message",
        "role": "assistant",
        "model": body["model"],
        "content": [ { "type": "text", "text": body["choices"][0]["message"]["content"] } ],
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
        Ok(request) => translated(openai_v1_chat_completions(State(state), principal, Ok(Json(request))).await).await,
        Err(refused) => refused.into_response(),
    }
}

#[cfg(test)]
#[path = "anthropic_v1_tests.rs"]
mod tests;
