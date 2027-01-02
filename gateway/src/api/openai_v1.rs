//! The OpenAI-compatible routes (#118): `/v1/models` and `/v1/chat/completions`.
//!
//! A chat request that asks for something TOOL does not do is answered with
//! 400. A field that is only left unused is named in the reply. Tools are
//! passed on to the model and its calls handed back: TOOL runs none here.

use super::{v1_provider, AppState};
use crate::db::UsageRecord;
use crate::providers::tool_calls::{self, CallState, Extra, Finish, ToolCall, ToolChoice, ToolContext, ToolDef};
use crate::providers::{generate_completion, generate_completion_with_tools, is_local_engine, is_third_party_api, ChatMessage, Declined, GenerationRequest};
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// `/v1/embeddings`. Declared here to refuse in the same shape as chat.
#[path = "v1_embeddings.rs"]
pub(super) mod embeddings;

pub(super) async fn openai_v1_models(State(state): State<AppState>) -> impl IntoResponse {
    let snap = state.pricing.snapshot(None, 500);
    let data: Vec<serde_json::Value> = snap
        .models
        .into_iter()
        .map(|m| {
            serde_json::json!({
                "id": m.model_id,
                "object": "model",
                "owned_by": m.provider_hint,
                "pricing_per_1m_usd": {
                    "input": m.input_per_m,
                    "output": m.output_per_m,
                    "cache_read": m.cache_read_per_m,
                    "cache_write": m.cache_write_per_m,
                    "reasoning": m.reasoning_per_m
                },
                "context_length": m.context_length
            })
        })
        .collect();
    (
        StatusCode::OK,
        Json(serde_json::json!({ "object": "list", "data": data })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct OpenAiV1Part {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OpenAiV1Content {
    Text(String),
    Parts(Vec<OpenAiV1Part>),
}

#[derive(Debug, Deserialize)]
struct OpenAiV1Message {
    role: String,
    content: Option<OpenAiV1Content>,
    tool_calls: Option<Value>,
    function_call: Option<Value>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Debug, Deserialize)]
pub(super) struct OpenAiV1ChatReq {
    model: String,
    messages: Vec<OpenAiV1Message>,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    max_completion_tokens: Option<u32>,
    provider: Option<String>,
    /// Harness extension: external apps may tighten privacy per request
    /// (e.g. `"local_only"`). The gateway-wide Local Only lock always wins.
    privacy_class: Option<String>,
    /// Every other field. Only the names, and the checks in [`asks_for`], use it.
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

/// A request TOOL can do as asked.
struct Understood {
    model: String,
    messages: Vec<ChatMessage>,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    provider: Option<String>,
    privacy_class: Option<String>,
    /// The fields that carry the output limit, as the caller spelled them.
    limit_fields: Vec<&'static str>,
    /// Names of the fields left unused, whichever provider answers.
    ignored: BTreeSet<String>,
    /// Empty for a request without tools, calls or results.
    tools: ToolContext,
}

/// An answer that refuses the request. Its sentence repeats nothing the caller
/// sent, except the cleaned, bounded name of an unknown provider.
struct Refused {
    status: StatusCode,
    message: String,
    param: Option<&'static str>,
    code: &'static str,
}

impl Refused {
    fn bad(message: String, param: Option<&'static str>, code: &'static str) -> Self {
        Refused { status: StatusCode::BAD_REQUEST, message, param, code }
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let error = json!({
            "message": self.message,
            "type": "invalid_request_error",
            "param": self.param,
            "code": self.code,
        });
        (self.status, Json(json!({ "error": error }))).into_response()
    }
}

fn unsupported(field: &'static str) -> Refused {
    let message = format!("TOOL does not support `{field}` here yet. Leave it out and send the request again.");
    Refused::bad(message, Some(field), "unsupported_parameter")
}

fn unreadable() -> Refused {
    let message = "TOOL could not read this request. Send JSON with \"model\" and \"messages\".";
    Refused::bad(message.into(), None, "unreadable_body")
}

/// A body the server did not take. The status says what to change.
fn rejected(status: StatusCode) -> Refused {
    let (message, code) = match status {
        StatusCode::PAYLOAD_TOO_LARGE => (
            "This request is too large for TOOL. Make it smaller and send it again.",
            "request_too_large",
        ),
        StatusCode::UNSUPPORTED_MEDIA_TYPE => (
            "TOOL reads JSON only. Send the request with the content type application/json.",
            "unsupported_content_type",
        ),
        _ => return unreadable(),
    };
    Refused { status, message: message.into(), param: None, code }
}

/// A name from the request, safe to show: only letters, digits, `_`, `-` and
/// `.`, and at most [`MAX_FIELD_CHARS`] of them.
fn shown(name: &str) -> String {
    name.chars()
        .take(MAX_FIELD_CHARS)
        .map(|c| if c.is_alphanumeric() || matches!(c, '_' | '-' | '.') { c } else { '_' })
        .collect()
}

/// Refuses a provider that `/v1` cannot call. Known means what the provider
/// layer names: any other name would be answered by the built-in diagnostic.
fn check_provider(provider: &str) -> Result<(), Refused> {
    if provider == "openai_compat" {
        let message = "The provider `openai_compat` needs an address, and /v1 has no field for one. Use it in a chat in TOOL, or name another provider.";
        return Err(Refused::bad(message.into(), Some("provider"), "unsupported_provider"));
    }
    if provider == "local_builtin" || is_local_engine(provider) || is_third_party_api(provider) {
        return Ok(());
    }
    let what = match shown(provider) {
        name if name.is_empty() => "The provider name is empty.".to_string(),
        name => format!("TOOL does not know the provider `{name}`."),
    };
    let message = format!("{what} Provider names are lowercase, for example `ollama`.");
    Err(Refused::bad(message, Some("provider"), "unknown_provider"))
}

/// Fields that can ask for something TOOL does not do, in the order checked.
const CHECKED: [&str; 15] = [
    "tools",
    "functions",
    "tool_choice",
    "function_call",
    "response_format",
    "stream",
    "n",
    "logprobs",
    "top_logprobs",
    "stop",
    "logit_bias",
    "modalities",
    "audio",
    "prediction",
    "web_search_options",
];

fn is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        Value::String(s) => s.is_empty(),
        _ => false,
    }
}

/// Whether this value of a [`CHECKED`] field asks for something TOOL does not
/// do. `value` is not `null`: that always counts as not given.
fn asks_for(field: &str, value: &Value) -> bool {
    match field {
        "tools" | "functions" | "stop" | "logit_bias" => !is_empty(value),
        "tool_choice" | "function_call" => !matches!(value.as_str(), Some("none" | "auto")),
        "response_format" => value.get("type").and_then(Value::as_str) != Some("text"),
        "stream" | "logprobs" => *value != Value::Bool(false),
        "top_logprobs" => value.as_f64() != Some(0.0),
        "n" => value.as_f64().map_or(true, |n| n > 1.0),
        "modalities" => value.as_array().map_or(true, |a| a.iter().any(|m| m != "text")),
        _ => true,
    }
}

/// Whether leaving this field unused loses nothing, so it is not named.
fn loses_nothing(field: &str, value: &Value) -> bool {
    match field {
        "user" | "metadata" | "stream_options" => true,
        // `false` asks for one call at a time, which is not passed on.
        "parallel_tool_calls" => *value == Value::Bool(true),
        "store" => *value == Value::Bool(false),
        "presence_penalty" | "frequency_penalty" => value.as_f64() == Some(0.0),
        "n" => value.as_f64() == Some(1.0),
        // The other checked fields passed [`asks_for`]: their harmless values.
        _ => CHECKED.contains(&field),
    }
}

/// At most this many ignored names are listed, each this long.
const MAX_IGNORED: usize = 20;
const MAX_FIELD_CHARS: usize = 60;

/// Keys of a message that a reply sent back carries, so are not named.
const UNNAMED_MESSAGE_KEYS: [&str; 3] = ["refusal", "annotations", "tool_call_id"];

/// The settings `provider` is never sent. This follows the request bodies in
/// `providers/mod.rs`: `anthropic_body` and the one in `call_google_gemini`
/// carry no temperature, and `call_local_builtin` reads neither setting. The
/// OpenAI-shaped bodies, hosted and local, carry both.
fn not_sent_to(provider: &str) -> (bool, bool) {
    match provider {
        "claude" | "gemini" => (true, false),
        "local_builtin" => (true, true),
        _ => (false, false),
    }
}

/// The names of the unused fields.
fn ignored_names(req: &OpenAiV1ChatReq) -> BTreeSet<String> {
    let top = req
        .rest
        .iter()
        .filter(|(name, value)| !value.is_null() && !loses_nothing(name, value))
        .map(|(name, _)| shown(name));
    let in_messages = req.messages.iter().flat_map(|m| {
        m.rest
            .iter()
            // A media key that got this far is empty: nothing is lost.
            .filter(|(name, value)| {
                !value.is_null()
                    && !MEDIA_KEYS.iter().any(|(key, _)| key == name)
                    && !UNNAMED_MESSAGE_KEYS.contains(&name.as_str())
            })
            .map(|(name, _)| shown(&format!("messages.{name}")))
    });
    top.chain(in_messages).collect()
}

/// Message keys that put a picture or sound next to the text (`images` is
/// Ollama's own spelling), with the field a refusal names.
const MEDIA_KEYS: [(&str, &str); 2] = [("images", "messages.images"), ("audio", "messages.audio")];

/// The keys of `object` that are not read, named under `under`.
fn unread(object: &serde_json::Map<String, Value>, read: &[&str], under: &str, ignored: &mut BTreeSet<String>) {
    let unread = object.iter().filter(|(name, value)| !value.is_null() && !read.contains(&name.as_str()));
    ignored.extend(unread.map(|(name, _)| shown(&format!("{under}.{name}"))));
}

/// One entry of `tools`. `at` counts from 1: a refusal gives no name.
fn tool_def(entry: &Value, at: usize, ignored: &mut BTreeSet<String>) -> Result<ToolDef, Refused> {
    let bad = |message: String| Refused::bad(message, Some("tools"), "invalid_value");
    let shape = || bad(format!("TOOL could not read entry {at} of `tools`. It needs a `function` with a `name`; `description` is text and `parameters` is a JSON object."));
    let entry = entry.as_object().ok_or_else(shape)?;
    if entry.get("type").and_then(Value::as_str) != Some("function") {
        let message = format!("Entry {at} of `tools` is not of type `function`, the only type TOOL passes on.");
        return Err(Refused::bad(message, Some("tools"), "unsupported_parameter"));
    }
    let function = entry.get("function").and_then(Value::as_object).ok_or_else(shape)?;
    match function.get("strict") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => {}
        Some(_) => {
            let message = format!("TOOL does not support `strict` yet (entry {at} of `tools`). Leave it out and send the request again.");
            return Err(Refused::bad(message, Some("tools"), "unsupported_parameter"));
        }
    }
    let name = function.get("name").and_then(Value::as_str).ok_or_else(shape)?.to_string();
    let description = match function.get("description") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err(shape()),
    };
    // Left out: the function takes no arguments.
    let parameters = match function.get("parameters") {
        None | Some(Value::Null) => json!({ "type": "object", "properties": {} }),
        Some(schema) if schema.is_object() => schema.clone(),
        Some(_) => return Err(shape()),
    };
    unread(entry, &["type", "function"], "tools", ignored);
    unread(function, &["name", "description", "parameters", "strict"], "tools.function", ignored);
    Ok(ToolDef { name, description, parameters })
}

/// `tools` and `tool_choice`. Without a tool there is nothing to choose from,
/// so only the values that ask for nothing pass.
fn tool_fields(
    rest: &BTreeMap<String, Value>,
    ignored: &mut BTreeSet<String>,
) -> Result<(Vec<ToolDef>, Option<ToolChoice>), Refused> {
    let given = |field: &str| rest.get(field).filter(|v| !v.is_null());
    let tools = match given("tools") {
        Some(Value::Array(entries)) => {
            entries.iter().enumerate().map(|(i, entry)| tool_def(entry, i + 1, ignored)).collect::<Result<Vec<_>, _>>()?
        }
        Some(other) if !is_empty(other) => {
            return Err(Refused::bad("`tools` is not a list.".into(), Some("tools"), "invalid_value"))
        }
        _ => Vec::new(),
    };
    let choice = given("tool_choice");
    if tools.is_empty() {
        return match choice {
            Some(v) if asks_for("tool_choice", v) => Err(unsupported("tool_choice")),
            _ => Ok((tools, None)),
        };
    }
    let unread_choice = || {
        let message = "TOOL reads `tool_choice` as `auto`, `none`, `required` or one named function.";
        Refused::bad(message.into(), Some("tool_choice"), "invalid_value")
    };
    let choice = match choice {
        None => None,
        Some(Value::String(word)) => Some(match word.as_str() {
            "auto" => ToolChoice::Auto,
            "none" => ToolChoice::None,
            "required" => ToolChoice::Required,
            _ => return Err(unread_choice()),
        }),
        Some(named) => {
            let name = (named["type"] == "function").then(|| named["function"]["name"].as_str()).flatten();
            Some(ToolChoice::Named(name.ok_or_else(unread_choice)?.to_string()))
        }
    };
    Ok((tools, choice))
}

/// The calls of the assistant message at `at` (from 1).
fn earlier_calls(value: &Value, at: usize, ignored: &mut BTreeSet<String>) -> Result<Vec<ToolCall>, Refused> {
    let shape = |n: usize| {
        let message = format!("TOOL could not read call {n} of message {at}. It needs an `id` and a `function` with a `name` and its `arguments` as a string; a `type` must be `function`.");
        Refused::bad(message, Some("messages.tool_calls"), "invalid_value")
    };
    let calls = value.as_array().ok_or_else(|| shape(1))?;
    calls
        .iter()
        .enumerate()
        .map(|(j, call)| {
            let n = j + 1;
            // A call without `type` is read as a function.
            let call = call
                .as_object()
                .filter(|c| c.get("type").map_or(true, |t| t.is_null() || t == "function"))
                .ok_or_else(|| shape(n))?;
            let function = call.get("function").and_then(Value::as_object).ok_or_else(|| shape(n))?;
            let text = |from: &serde_json::Map<String, Value>, key: &str| {
                from.get(key).and_then(Value::as_str).map(str::to_string).ok_or_else(|| shape(n))
            };
            unread(call, &["id", "type", "function"], "messages.tool_calls", ignored);
            unread(function, &["name", "arguments"], "messages.tool_calls.function", ignored);
            Ok(ToolCall {
                id: text(call, "id")?,
                name: text(function, "name")?,
                arguments: text(function, "arguments")?,
                // Only a reply's calls are judged.
                state: CallState::Good,
            })
        })
        .collect()
}

/// A message, with the calls it made or the call it answers. `at` counts from 1.
fn chat_message(
    m: OpenAiV1Message,
    at: usize,
    ignored: &mut BTreeSet<String>,
) -> Result<(ChatMessage, Option<Extra>), Refused> {
    let role = match m.role.as_str() {
        "system" | "developer" => "system",
        "user" => "user",
        "assistant" => "assistant",
        "tool" => "tool",
        "function" => return Err(unsupported("messages.role=function")),
        _ => {
            let message = "TOOL understands the message roles system, developer, user, assistant and tool. Change the role and send the request again.";
            return Err(Refused::bad(message.into(), Some("messages.role"), "invalid_value"));
        }
    };
    let mut extra = None;
    if let Some(calls) = m.tool_calls.as_ref().filter(|v| !is_empty(v)) {
        if role != "assistant" {
            return Err(unsupported("messages.tool_calls"));
        }
        extra = Some(Extra::Calls(earlier_calls(calls, at, ignored)?));
    }
    if role == "tool" {
        let call_id = m.rest.get("tool_call_id").and_then(Value::as_str).filter(|id| !id.is_empty());
        let Some(call_id) = call_id else {
            let message = format!("Message {at} has the role `tool` and needs a `tool_call_id`.");
            return Err(Refused::bad(message, Some("messages.tool_call_id"), "invalid_value"));
        };
        extra = Some(Extra::ResultFor { call_id: call_id.to_string() });
    }
    if m.function_call.is_some_and(|v| !is_empty(&v)) {
        return Err(unsupported("messages.function_call"));
    }
    for (key, field) in MEDIA_KEYS {
        if m.rest.get(key).is_some_and(|v| !is_empty(v)) {
            return Err(unsupported(field));
        }
    }
    let content = match m.content {
        Some(OpenAiV1Content::Text(text)) => text,
        Some(OpenAiV1Content::Parts(parts)) => {
            let mut texts = Vec::with_capacity(parts.len());
            for part in parts {
                match part.kind.as_str() {
                    "text" => texts.push(part.text.ok_or_else(unreadable)?),
                    "image_url" => return Err(unsupported("messages.content.image_url")),
                    "input_audio" => return Err(unsupported("messages.content.input_audio")),
                    "file" => return Err(unsupported("messages.content.file")),
                    _ => {
                        let message = "TOOL reads text parts only here. Send text parts and try again.";
                        return Err(Refused::bad(message.into(), Some("messages.content.type"), "unsupported_parameter"));
                    }
                }
            }
            texts.join("\n")
        }
        // A message that only makes calls need not say anything.
        None if matches!(extra, Some(Extra::Calls(_))) => String::new(),
        None => return Err(unreadable()),
    };
    Ok((ChatMessage { role: role.to_string(), content }, extra))
}

/// Everything about tools that is refused before anything is sent or counted.
/// The call path asks again.
fn check_tools(provider: &str, tools: &ToolContext, messages: &[ChatMessage]) -> Result<(), Refused> {
    if tools.is_empty() {
        return Ok(());
    }
    let cannot = |param: &'static str| move |why: String| Refused::bad(why, Some(param), "unsupported_parameter");
    tool_calls::support(provider).map_err(cannot("tools"))?;
    tool_calls::choice_support(provider, tools.choice.as_ref()).map_err(cannot("tool_choice"))?;
    let mut probe = GenerationRequest {
        provider: provider.to_string(),
        model_id: String::new(),
        endpoint: None,
        privacy_class: String::new(),
        explanation_level: String::new(),
        messages: Vec::new(),
        temperature: 0.0,
        max_tokens: 0,
        context_limit: 0,
    };
    let invalid = |param: &'static str| move |why: String| Refused::bad(why, Some(param), "invalid_value");
    if tools.tools.is_empty() {
        let message = "`messages` holds tool calls or results. Send the same `tools` again with them.";
        return Err(invalid("tools")(message.into()));
    }
    // The definitions by themselves first, to name the field at fault.
    let definitions = ToolContext { extras: BTreeMap::new(), ..tools.clone() };
    definitions.check(&probe).map_err(invalid("tools"))?;
    probe.messages = messages.to_vec();
    tools.check(&probe).map_err(invalid("messages"))
}

/// A hidden value where nothing can be cleaned refuses here, so that nothing is
/// reserved for it. What is sent is cleaned by the call path. Asked only for a
/// request the privacy level lets out, after the key is read.
fn check_hidden_values(tools: &ToolContext) -> Result<(), Refused> {
    let invalid = |param: &'static str| move |why: String| Refused::bad(why, Some(param), "invalid_value");
    // The definitions by themselves first, to name the field at fault.
    let definitions = ToolContext { extras: BTreeMap::new(), ..tools.clone() };
    definitions.redacted().map_err(invalid("tools"))?;
    tools.redacted().map_err(invalid("messages"))?;
    Ok(())
}

fn understood(req: OpenAiV1ChatReq) -> Result<Understood, Refused> {
    for field in CHECKED {
        // `tool_fields` reads these two.
        if matches!(field, "tools" | "tool_choice") {
            continue;
        }
        if req.rest.get(field).is_some_and(|v| !v.is_null() && asks_for(field, v)) {
            return Err(unsupported(field));
        }
    }
    let max_tokens = match (req.max_tokens, req.max_completion_tokens) {
        (Some(a), Some(b)) if a != b => {
            let message = "`max_tokens` and `max_completion_tokens` differ. Send only one of them.";
            return Err(Refused::bad(message.into(), Some("max_completion_tokens"), "invalid_value"));
        }
        (a, b) => a.or(b),
    };
    let mut ignored = ignored_names(&req);
    let (tools, choice) = tool_fields(&req.rest, &mut ignored)?;
    let limit_fields = [("max_tokens", req.max_tokens), ("max_completion_tokens", req.max_completion_tokens)]
        .into_iter()
        .filter_map(|(name, given)| given.map(|_| name))
        .collect();
    let mut tools = ToolContext { tools, choice, extras: BTreeMap::new() };
    let mut messages = Vec::with_capacity(req.messages.len());
    for (i, message) in req.messages.into_iter().enumerate() {
        let (message, extra) = chat_message(message, i + 1, &mut ignored)?;
        messages.push(message);
        tools.extras.extend(extra.map(|extra| (i, extra)));
    }
    Ok(Understood {
        model: req.model,
        messages,
        temperature: req.temperature,
        max_tokens,
        provider: req.provider,
        privacy_class: req.privacy_class,
        limit_fields,
        ignored,
        tools,
    })
}

pub(super) async fn openai_v1_chat_completions(
    State(state): State<AppState>,
    principal: crate::principal::Principal,
    body: Result<Json<OpenAiV1ChatReq>, JsonRejection>,
) -> Response {
    // The rejection's own text can quote the body, so it is not passed on.
    let req = match body.map_err(|e| rejected(e.status())).and_then(|Json(req)| understood(req)) {
        Ok(req) => req,
        Err(refused) => return refused.into_response(),
    };

    // The list is read only when the request names no provider.
    let listed = match req.provider {
        Some(_) => Vec::new(),
        None => state.pricing.snapshot(None, 500).models,
    };
    let provider = match v1_provider::resolve(req.provider.as_deref(), &req.model, &listed) {
        Ok(p) => p,
        Err(refused) => return refused.into_response(),
    };
    if let Err(refused) = check_provider(&provider).and_then(|()| check_tools(&provider, &req.tools, &req.messages)) {
        return refused.into_response();
    }

    if let Err(reason) = crate::model_integrity::gate_chat_request(&state.db, "openai_v1", &[&req.model]) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": { "message": reason, "type": "model_integrity" } })),
        )
            .into_response();
    }

    let (privacy_class, own) = crate::privacy::levels(
        &state.db,
        &[req.privacy_class.as_deref().unwrap_or(crate::privacy::API_OK)],
    );
    // Where the caller's own level refuses by itself, it is the one named.
    let own_refusal = crate::providers::privacy_refusal_for(&own, &provider, None).map(|kept| {
        let in_force = crate::providers::privacy_refusal_for(&privacy_class, &provider, None).unwrap_or_else(|| kept.clone());
        let asked = crate::privacy::chosen(&[req.privacy_class.as_deref().unwrap_or(crate::privacy::API_OK)]);
        crate::privacy::explain(&state.db, in_force, crate::providers::privacy_refusal_for(&asked, &provider, None)).to_string()
    });
    // Trace (#48): one turn, ended on every way out.
    let (db, class, named, model) = (state.db.clone(), privacy_class.clone(), provider.clone(), req.model.clone());
    let call = async {
        match own_refusal {
            Some(why) => (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": { "message": why, "type": "upstream_error" } })),
            )
                .into_response(),
            None => v1_call(state, principal, req, provider, privacy_class).await,
        }
    };
    let (v1, asked) = (crate::trace_log::Origin::V1, Some((named.as_str(), model.as_str())));
    crate::trace_log::traced(v1, &db, "", asked, &class, crate::trace_log::answered, call).await
}

async fn v1_call(
    state: AppState,
    principal: crate::principal::Principal,
    req: Understood,
    provider: String,
    privacy_class: String,
) -> Response {
    let (was_warm, cold_load_ms) = state.warm_pool.ensure_warm(&provider, &req.model);
    // A setting the caller gave and this provider is not sent is named too.
    let (no_temperature, no_limit) = not_sent_to(&provider);
    let mut names = req.ignored;
    if no_temperature && req.temperature.is_some() {
        names.insert("temperature".to_string());
    }
    if no_limit {
        names.extend(req.limit_fields.iter().map(|f| f.to_string()));
    }
    let ignored_more = names.len().saturating_sub(MAX_IGNORED);
    let ignored: Vec<String> = names.into_iter().take(MAX_IGNORED).collect();
    let gen_req = GenerationRequest {
        provider: provider.clone(),
        model_id: req.model.clone(),
        endpoint: None,
        privacy_class,
        explanation_level: "Standard".to_string(),
        messages: req.messages,
        temperature: req.temperature.unwrap_or(0.4),
        max_tokens: req.max_tokens.unwrap_or(4096),
        context_limit: 128_000,
    };

    // A request the privacy level keeps in reads no key: a read can make the
    // system ask the owner.
    let may_leave = crate::providers::privacy_refusal_for(&gen_req.privacy_class, &provider, None).is_none();
    if !req.tools.is_empty() && may_leave {
        // The hidden-value check knows a key once it has been read. A read that
        // gave none is not tried again: the answer is the call path's own.
        if is_third_party_api(&provider) && state.vault.get_key(&provider).is_none() {
            let message = format!("{provider} API key not configured. Add your BYOK key in Settings -> Providers.");
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": { "message": message, "type": "upstream_error" } })),
            )
                .into_response();
        }
        if let Err(refused) = check_hidden_values(&req.tools) {
            return refused.into_response();
        }
    }

    // Spend gate (#71) for proxied external apps too.
    let permit = match crate::spend::RunLimits::from_env().and_then(|l| {
        let run = crate::spend::Run::start(&principal.label(), l);
        if req.tools.is_empty() {
            crate::spend::reserve(&state.db, &run, &gen_req)
        } else {
            crate::spend::reserve_with_tools(&state.db, &run, &gen_req, &req.tools)
        }
    }) {
        Ok(p) => p,
        Err(e) => {
            crate::trace_log::spend_refused();
            return (
                e.status(),
                Json(serde_json::json!({
                    "error": { "message": e.to_string(), "type": "budget_cap_exceeded", "code": e.code() }
                })),
            )
                .into_response()
        }
    };

    // A request without tools goes the way it always has.
    let answered = if req.tools.is_empty() {
        generate_completion(&gen_req, &permit, &state.vault, was_warm, cold_load_ms).await.map(|r| (r, None))
    } else {
        generate_completion_with_tools(&gen_req, &req.tools, &permit, &state.vault, was_warm, cold_load_ms)
            .await
            .map(|t| (t.outcome.response, Some((t.calls, t.finish))))
    };
    match answered {
        Ok((mut gen_resp, called)) => {
            // Cost from the same price row the reservation used (or
            // OpenRouter's billed figure).
            permit.settle(&mut gen_resp.metrics);

            // Record into unified SQLite usage_ledger so external apps appear in Harness budgets & metrics
            let usage = UsageRecord {
                id: Uuid::new_v4().to_string(),
                session_id: "external-v1-proxy".to_string(),
                provider: gen_resp.provider_used.clone(),
                model_id: gen_resp.model_used.clone(),
                residency: gen_resp.metrics.residency.clone(),
                input_tokens: gen_resp.metrics.input_tokens,
                output_tokens: gen_resp.metrics.output_tokens,
                cached_tokens: gen_resp.metrics.cached_tokens,
                ttft_ms: gen_resp.metrics.ttft_ms,
                cold_load_ms: gen_resp.metrics.cold_load_ms,
                tok_per_sec: gen_resp.metrics.tok_per_sec,
                cache_hit_rate: gen_resp.metrics.cache_hit_rate,
                context_used: gen_resp.metrics.context_used,
                context_limit: gen_resp.metrics.context_limit,
                est_cost_usd: gen_resp.metrics.est_cost_usd,
                cost_source: gen_resp.metrics.cost_source.clone(),
                created_at: Utc::now().to_rfc3339(),
                cache: crate::db::UsageCacheFields::from_metrics(&gen_resp.metrics),
            };
            let _ = state.db.record_usage(&usage);

            let mut telemetry = json!({
                "provider_used": gen_resp.provider_used,
                // `null`: the provider did not say which model answered.
                "resolved_model": gen_resp.metrics.model_answered,
                "tok_per_sec": gen_resp.metrics.tok_per_sec,
                "ttft_ms": gen_resp.metrics.ttft_ms,
                // How that time was taken, as the usage row keeps it.
                "ttft_source": usage.cache.ttft_source,
                "ignored_fields": ignored
            });
            if ignored_more > 0 {
                telemetry["ignored_fields_more"] = json!(ignored_more);
            }
            // The provider gave no count: `usage` holds TOOL's own.
            if !gen_resp.metrics.usage_reported {
                telemetry["tokens_estimated"] = Value::Bool(true);
            }
            // The built-in diagnostic only echoes: no model wrote the reply.
            if gen_resp.provider_used == "local_builtin" {
                telemetry["diagnostic"] = Value::Bool(true);
            }

            let mut message = json!({ "role": "assistant", "content": gen_resp.text });
            let mut finish = if gen_resp.metrics.cut_off { "length" } else { "stop" };
            if let Some((calls, ended)) = called {
                if gen_resp.text.is_empty() {
                    message["content"] = Value::Null;
                }
                finish = match ended {
                    Finish::Stop => "stop",
                    Finish::ToolCalls => "tool_calls",
                    Finish::Length => "length",
                };
                let flagged: Vec<Value> = calls
                    .iter()
                    .enumerate()
                    .filter_map(|(i, call)| flag(call.state).map(|reason| json!({ "index": i, "reason": reason })))
                    .collect();
                if !flagged.is_empty() {
                    telemetry["tool_calls_flagged"] = Value::Array(flagged);
                }
                if !calls.is_empty() {
                    message["tool_calls"] = calls
                        .into_iter()
                        .map(|c| json!({ "id": c.id, "type": "function", "function": { "name": c.name, "arguments": c.arguments } }))
                        .collect();
                }
            }

            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "id": format!("chatcmpl-{}", Uuid::new_v4()),
                    "object": "chat.completion",
                    "created": Utc::now().timestamp(),
                    "model": gen_resp.model_used,
                    "choices": [{
                        "index": 0,
                        "message": message,
                        "finish_reason": finish
                    }],
                    "usage": {
                        "prompt_tokens": gen_resp.metrics.input_tokens,
                        "completion_tokens": gen_resp.metrics.output_tokens,
                        "total_tokens": gen_resp.metrics.input_tokens + gen_resp.metrics.output_tokens,
                        "cached_tokens": gen_resp.metrics.cached_tokens,
                        "cost": gen_resp.metrics.est_cost_usd,
                        "cost_source": gen_resp.metrics.cost_source
                    },
                    "harness_telemetry": telemetry
                })),
            )
                .into_response()
        }
        Err(e) => match e.downcast_ref::<Declined>() {
            // Not a gateway error: clients retry those, and the same request
            // would be declined again (#48).
            Some(d) => {
                let _ = state.db.record_usage(&d.usage_record("external-v1-proxy"));
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(serde_json::json!({ "error": {
                        "message": d.message(),
                        "type": "provider_declined",
                        "code": d.category,
                    }})),
                )
                    .into_response()
            }
            None => (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": { "message": e.to_string(), "type": "upstream_error" } })),
            )
                .into_response(),
        },
    }
}

/// Why a reply's call is not one to act on. `None`: it is.
fn flag(state: CallState) -> Option<&'static str> {
    match state {
        CallState::Good => None,
        CallState::NotJson => Some("not_json"),
        CallState::NotAnObject => Some("not_an_object"),
        CallState::RepeatedKey => Some("repeated_key"),
        CallState::UnknownName => Some("unknown_name"),
        CallState::NotAskedFor => Some("not_asked_for"),
    }
}

#[cfg(test)]
#[path = "openai_v1_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "openai_v1_tool_tests.rs"]
mod tool_tests;
