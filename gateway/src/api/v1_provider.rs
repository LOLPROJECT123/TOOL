//! Which provider answers a `/v1/chat/completions` request (#118).
//!
//! A provider is worked out from the model name only when the name says
//! clearly which one is meant. Otherwise the request is answered with 400
//! and the caller is asked to add `provider`.

use crate::pricing::ModelPricing;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

/// The model names the gateway itself runs under `local_builtin`.
const BUILTIN_LOCAL_MODELS: [&str; 3] = ["qwen3-4b-local", "qwen3-8b-local", "qwen3-30b-a3b-local"];

/// The most characters of a model name repeated back in the refusal.
const MAX_NAME_CHARS: usize = 200;

/// No provider is clearly meant by this model name (already bounded).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ProviderRequired {
    name: String,
}

impl IntoResponse for ProviderRequired {
    fn into_response(self) -> Response {
        let message = format!(
            "TOOL does not know which provider runs the model \"{}\". Add \"provider\" to the request, for example \"provider\": \"ollama\".",
            self.name
        );
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": { "message": message, "type": "invalid_request_error", "code": "provider_required" }
            })),
        )
            .into_response()
    }
}

/// `explicit` is the request's `provider`; `listed` is the list that
/// `GET /v1/models` returns. Names are compared exactly.
pub(super) fn resolve(
    explicit: Option<&str>,
    model: &str,
    listed: &[ModelPricing],
) -> Result<String, ProviderRequired> {
    if let Some(provider) = explicit {
        return Ok(provider.to_string());
    }
    let found = if BUILTIN_LOCAL_MODELS.contains(&model) {
        Some("local_builtin")
    } else if let Some(entry) = listed.iter().find(|m| m.model_id == model) {
        listed_provider(entry)
    } else {
        unlisted_provider(model)
    };
    found.map(str::to_string).ok_or_else(|| ProviderRequired {
        name: model.chars().take(MAX_NAME_CHARS).collect(),
    })
}

/// The provider of a listed model, if it is one the gateway can call.
fn listed_provider(entry: &ModelPricing) -> Option<&'static str> {
    // A synced entry comes from OpenRouter's list, under OpenRouter's name
    // for it; its hint is the maker of the model.
    if entry.source == "openrouter_live_catalog" {
        return Some("openrouter");
    }
    let prefixed = entry.model_id.contains('/');
    Some(match entry.provider_hint.as_str() {
        // A maker's name: `maker/model` is OpenRouter's spelling.
        "google" | "openai" | "anthropic" | "deepseek" | "minimax" | "qwen" | "mimo" if prefixed => "openrouter",
        "google" => "gemini",
        "anthropic" => "claude",
        "openai" => "openai",
        "deepseek" => "deepseek",
        "minimax" => "minimax",
        "qwen" => "qwen",
        // The id is in this provider's own naming.
        "amazon-bedrock" => "bedrock",
        "azure-foundry" => "azure_foundry",
        "databricks" => "databricks",
        "opencode" => "opencode",
        "ollama" => "ollama",
        "basalt" => "basalt",
        "magnitude" => "magnitude",
        _ => return None,
    })
}

/// A name that is not listed: only the well-known families of hosted models,
/// spelled as those providers spell them (`a-z 0-9 . -`). Anything else (a
/// tag, a path, a space, a `.gguf` file) or `gpt-oss` points at a model run
/// elsewhere.
fn unlisted_provider(model: &str) -> Option<&'static str> {
    let hosted_spelling = model.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    if !hosted_spelling || model.ends_with(".gguf") || model.starts_with("gpt-oss") {
        None
    } else if model.starts_with("gemini") {
        Some("gemini")
    } else if model.starts_with("claude") {
        Some("claude")
    } else if model.starts_with("gpt-") || model.starts_with("o1") || model.starts_with("o3") {
        Some("openai")
    } else {
        None
    }
}

#[cfg(test)]
#[path = "v1_provider_tests.rs"]
mod tests;
