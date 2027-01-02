//! `POST /v1/embeddings` (#118): texts to an engine on this computer. The send
//! itself, with its checks, is `providers::embeddings`.

use super::{check_provider, rejected, shown, unsupported, Refused, MAX_IGNORED};
use crate::api::{v1_provider, AppState};
use crate::db::UsageRecord;
use crate::providers::embeddings::{self, ONLY_LOCAL};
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

/// The most texts of one request. The engine's answer is read up to 32 MB.
const MAX_INPUTS: usize = 256;

#[derive(Debug, Deserialize)]
pub(in crate::api) struct EmbeddingsReq {
    model: String,
    #[serde(default)]
    input: Value,
    provider: Option<String>,
    privacy_class: Option<String>,
    #[serde(default)]
    encoding_format: Value,
    #[serde(default)]
    dimensions: Value,
    /// Every other field. Only the names are used.
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

/// A request TOOL can do as asked.
struct Understood {
    model: String,
    texts: Vec<String>,
    provider: Option<String>,
    privacy_class: Option<String>,
    base64: bool,
    /// Names of the fields left unused.
    ignored: BTreeSet<String>,
}

fn texts(input: Value) -> Result<Vec<String>, Refused> {
    let is_tokens = |v: &Value| v.is_number() || v.is_array();
    if input.is_number() || input.as_array().is_some_and(|all| all.iter().any(is_tokens)) {
        let message = "TOOL reads text only here, because it cannot check token numbers for passwords and keys. Send `input` as text.";
        return Err(Refused::bad(message.into(), Some("input"), "unsupported_parameter"));
    }
    let texts = match input {
        Value::String(text) => Some(vec![text]),
        Value::Array(all) => all
            .into_iter()
            .map(|v| match v {
                Value::String(text) => Some(text),
                _ => None,
            })
            .collect(),
        _ => None,
    };
    texts
        .filter(|t| (1..=MAX_INPUTS).contains(&t.len()) && t.iter().all(|text| !text.is_empty()))
        .ok_or_else(|| {
            let message = format!("Send `input` as a text or a list of 1 to {MAX_INPUTS} texts.");
            Refused::bad(message, Some("input"), "invalid_value")
        })
}

fn understood(req: EmbeddingsReq) -> Result<Understood, Refused> {
    if !req.dimensions.is_null() {
        return Err(unsupported("dimensions"));
    }
    let base64 = match &req.encoding_format {
        Value::Null => false,
        Value::String(format) if format == "float" => false,
        Value::String(format) if format == "base64" => true,
        _ => {
            let message = "TOOL reads `encoding_format` as `float` or `base64`.";
            return Err(Refused::bad(message.into(), Some("encoding_format"), "invalid_value"));
        }
    };
    let ignored = req
        .rest
        .iter()
        // Nothing is lost without these two.
        .filter(|(name, value)| !value.is_null() && !matches!(name.as_str(), "user" | "metadata"))
        .map(|(name, _)| shown(name))
        .collect();
    Ok(Understood {
        model: req.model,
        texts: texts(req.input)?,
        provider: req.provider,
        privacy_class: req.privacy_class,
        base64,
        ignored,
    })
}

/// The body could not be taken.
fn not_taken(status: StatusCode) -> Refused {
    match status {
        StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNSUPPORTED_MEDIA_TYPE => rejected(status),
        _ => {
            let message = "TOOL could not read this request. Send JSON with \"model\" and \"input\".";
            Refused::bad(message.into(), None, "unreadable_body")
        }
    }
}

/// Refuses every provider but the four engines, before anything is read.
fn only_local(provider: &str) -> Result<(), Refused> {
    if embeddings::takes_embeddings(provider) {
        return Ok(());
    }
    // A name TOOL does not know is told as for a chat request.
    if provider != "openai_compat" {
        check_provider(provider)?;
    }
    Err(Refused::bad(ONLY_LOCAL.into(), Some("provider"), "unsupported_provider"))
}

pub(in crate::api) async fn openai_v1_embeddings(
    State(state): State<AppState>,
    principal: crate::principal::Principal,
    body: Result<Json<EmbeddingsReq>, JsonRejection>,
) -> Response {
    // The rejection's own text can quote the body, so it is not passed on.
    let req = match body.map_err(|e| not_taken(e.status())).and_then(|Json(req)| understood(req)) {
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
    if let Err(refused) = only_local(&provider) {
        return refused.into_response();
    }

    if let Err(reason) = crate::model_integrity::gate_chat_request(&state.db, "openai_v1", &[&req.model]) {
        return (StatusCode::CONFLICT, Json(json!({ "error": { "message": reason, "type": "model_integrity" } })))
            .into_response();
    }

    let asked_class = req.privacy_class.as_deref().unwrap_or(crate::privacy::API_OK);
    let (privacy_class, _) = crate::privacy::levels(&state.db, &[asked_class]);
    // Trace (#48): one turn, ended on every way out.
    let (db, class, named, model) = (state.db.clone(), privacy_class.clone(), provider.clone(), req.model.clone());
    let call = embed(state, principal, req, provider, privacy_class);
    let (v1, asked) = (crate::trace_log::Origin::V1, Some((named.as_str(), model.as_str())));
    crate::trace_log::traced(v1, &db, "", asked, &class, crate::trace_log::answered, call).await
}

async fn embed(
    state: AppState,
    principal: crate::principal::Principal,
    req: Understood,
    provider: String,
    privacy_class: String,
) -> Response {
    let gen_req = embeddings::request(&provider, &req.model, privacy_class, req.texts);
    // Spend gate (#71): free on this computer, and still a step of the run.
    let permit = match crate::spend::RunLimits::from_env().and_then(|limits| {
        let run = crate::spend::Run::start(&principal.label(), limits);
        crate::spend::reserve(&state.db, &run, gen_req.for_spend())
    }) {
        Ok(permit) => permit,
        Err(e) => {
            crate::trace_log::spend_refused();
            let error = json!({ "message": e.to_string(), "type": "budget_cap_exceeded", "code": e.code() });
            return (e.status(), Json(json!({ "error": error }))).into_response();
        }
    };

    let reply = match embeddings::send(&gen_req, &permit).await {
        Ok(reply) => reply,
        Err(e) => {
            let error = json!({ "message": e.to_string(), "type": "upstream_error" });
            return (StatusCode::BAD_GATEWAY, Json(json!({ "error": error }))).into_response();
        }
    };
    let answer = reply.response;
    let mut metrics = answer.metrics;
    permit.settle(&mut metrics);
    // No words come back, so there is no first one to time. "estimated" is how a
    // row says so: it is shown as "not measured".
    metrics.ttft_source = "estimated".into();
    let usage = UsageRecord {
        id: Uuid::new_v4().to_string(),
        session_id: "external-v1-proxy".to_string(),
        provider: answer.provider_used.clone(),
        model_id: answer.model_used.clone(),
        residency: metrics.residency.clone(),
        input_tokens: metrics.input_tokens,
        output_tokens: 0,
        cached_tokens: 0,
        // Nothing is written, so there is no speed either.
        ttft_ms: 0.0,
        cold_load_ms: 0.0,
        tok_per_sec: 0.0,
        cache_hit_rate: 0.0,
        context_used: 0,
        context_limit: 0,
        est_cost_usd: metrics.est_cost_usd,
        cost_source: metrics.cost_source.clone(),
        created_at: Utc::now().to_rfc3339(),
        cache: crate::db::UsageCacheFields::from_metrics(&metrics),
    };
    let _ = state.db.record_usage(&usage);

    let ignored_more = req.ignored.len().saturating_sub(MAX_IGNORED);
    let ignored: Vec<String> = req.ignored.into_iter().take(MAX_IGNORED).collect();
    let mut telemetry = json!({
        "provider_used": answer.provider_used,
        // `null`: the engine did not say which model answered.
        "resolved_model": metrics.model_answered,
        "elapsed_ms": reply.elapsed_ms,
        "dimensions": reply.vectors.first().map(Vec::len),
        "ignored_fields": ignored
    });
    if ignored_more > 0 {
        telemetry["ignored_fields_more"] = json!(ignored_more);
    }
    if !reply.redacted.is_empty() {
        telemetry["redacted_inputs"] = json!(reply.redacted);
    }
    // The engine gave no count: `usage` holds TOOL's own.
    if !metrics.usage_reported {
        telemetry["tokens_estimated"] = Value::Bool(true);
    }
    let data: Vec<Value> = (reply.vectors.iter().enumerate())
        .map(|(index, vector)| {
            let embedding = if req.base64 { json!(packed(vector)) } else { json!(vector) };
            json!({ "object": "embedding", "index": index, "embedding": embedding })
        })
        .collect();
    let body = json!({
        "object": "list",
        "data": data,
        "model": answer.model_used,
        "usage": {
            "prompt_tokens": metrics.input_tokens,
            "total_tokens": metrics.input_tokens,
            "cost": metrics.est_cost_usd,
            "cost_source": metrics.cost_source
        },
        "harness_telemetry": telemetry
    });
    (StatusCode::OK, Json(body)).into_response()
}

/// A vector as `encoding_format: "base64"` gives it: its numbers as
/// little-endian 32-bit floats, in standard base64.
fn packed(vector: &[f64]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = vector.iter().flat_map(|n| (*n as f32).to_le_bytes()).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let byte = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for i in 0..4 {
            // One byte fills two characters, two fill three.
            let sign = if i <= chunk.len() { TABLE[(bits >> (18 - 6 * i) & 63) as usize] as char } else { '=' };
            out.push(sign);
        }
    }
    out
}

#[cfg(test)]
#[path = "v1_embeddings_tests.rs"]
mod tests;
