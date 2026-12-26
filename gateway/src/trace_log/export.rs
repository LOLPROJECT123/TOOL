//! Spans as an OTLP/JSON document, with OpenTelemetry's GenAI names where
//! they exist (semantic-conventions-genai v0.1.0, status "Development").
//! This only builds a value: nothing is sent anywhere.

use super::store::Row;
use serde_json::{json, Value};

/// Every attribute key a span in the file can carry.
pub const FIELDS: &[&str] = &[
    "gen_ai.operation.name",
    "gen_ai.provider.name",
    "gen_ai.conversation.id",
    "gen_ai.conversation.compacted",
    "gen_ai.request.model",
    "gen_ai.response.model",
    "gen_ai.usage.input_tokens",
    "gen_ai.usage.output_tokens",
    "gen_ai.usage.cache_read.input_tokens",
    "error.type",
    // The category a provider gave when it declined a request.
    "harness.decline_category",
    "harness.status",
    // Where the turn came from, one of a fixed list.
    "harness.origin",
    "harness.ttft_ms",
    "harness.ttft_source",
    "harness.retry_count",
    "harness.privacy_class",
    "harness.left_computer",
    "harness.version",
];

fn provider_name(p: &str) -> &str {
    match p {
        "claude" => "anthropic",
        "gemini" => "gcp.gemini",
        "bedrock" => "aws.bedrock",
        "azure_foundry" => "azure.ai.inference",
        other => other,
    }
}

fn span(r: &Row) -> Value {
    let mut attrs: Vec<Value> = Vec::new();
    let mut add = |key: &str, value: Option<Value>| {
        if let Some(v) = value {
            attrs.push(json!({ "key": key, "value": v }));
        }
    };
    let s = |v: &str| json!({ "stringValue": v });
    let i = |v: i64| json!({ "intValue": v.to_string() });
    let call = r.kind == "model_call";
    add("gen_ai.operation.name", call.then(|| s("chat")));
    add("gen_ai.provider.name", r.provider.as_deref().map(|p| s(provider_name(p))));
    add("gen_ai.conversation.id", (!r.session_id.is_empty()).then(|| s(&r.session_id)));
    add("harness.origin", r.origin.as_deref().map(s));
    add("gen_ai.conversation.compacted", (r.kind == "compaction").then(|| json!({ "boolValue": true })));
    add("gen_ai.request.model", r.model_asked.as_deref().map(s));
    add("gen_ai.response.model", r.model_served.as_deref().map(s));
    add("gen_ai.usage.input_tokens", r.input_tokens.map(i));
    add("gen_ai.usage.output_tokens", r.output_tokens.map(i));
    add("gen_ai.usage.cache_read.input_tokens", r.cached_tokens.map(i));
    // Time to the first visible text. The GenAI "first chunk" name also counts
    // reasoning, which is not timed, so it is not used.
    add("harness.ttft_ms", r.ttft_ms.map(|ms| json!({ "doubleValue": ms })));
    add("harness.ttft_source", r.ttft_source.as_deref().map(s));
    add("error.type", r.error_class.as_deref().map(s));
    add("harness.decline_category", r.decline_category.as_deref().map(s));
    add("harness.status", Some(s(&r.status)));
    add("harness.retry_count", r.retry_count.map(i));
    add("harness.privacy_class", r.privacy_class.as_deref().map(s));
    add("harness.left_computer", r.left_computer.map(|b| json!({ "boolValue": b })));
    add("harness.version", Some(s(&r.harness_version)));

    let (name, kind) = match (r.kind.as_str(), r.model_asked.as_deref()) {
        // 3: a call to another process. 1: work inside this one.
        ("model_call", model) => (
            model.map_or_else(|| "chat".to_string(), |m| format!("chat {m}")),
            if r.provider.as_deref() == Some("local_builtin") { 1 } else { 3 },
        ),
        ("compaction", _) => ("compaction".to_string(), 1),
        _ => (format!("{} turn", r.origin.as_deref().unwrap_or("chat")), 1),
    };
    let code = match r.status.as_str() {
        "ok" => 1,
        "running" | "end_not_recorded" => 0,
        _ => 2,
    };
    let mut out = json!({
        "traceId": r.trace_id,
        "spanId": r.span_id,
        "name": name,
        "kind": kind,
        "startTimeUnixNano": r.start_ns.to_string(),
        "attributes": attrs,
        "status": { "code": code },
    });
    if let Some(p) = &r.parent_id {
        out["parentSpanId"] = json!(p);
    }
    // No end time is written for a span whose length is not known.
    if let Some(d) = r.duration_ns {
        out["endTimeUnixNano"] = json!((r.start_ns + d).to_string());
    }
    out
}

/// The keys of [`FIELDS`] that at least one of these spans carries.
pub fn present_fields(rows: &[Row]) -> Vec<&'static str> {
    let used: std::collections::HashSet<String> = rows
        .iter()
        .flat_map(|r| span(r)["attributes"].as_array().cloned().unwrap_or_default())
        .filter_map(|a| a["key"].as_str().map(str::to_string))
        .collect();
    FIELDS.iter().copied().filter(|f| used.contains(*f)).collect()
}

pub fn otlp(rows: &[Row]) -> Value {
    let version = env!("CARGO_PKG_VERSION");
    json!({
        "resourceSpans": [{
            "resource": { "attributes": [
                { "key": "service.name", "value": { "stringValue": "harnessd" } },
                { "key": "service.version", "value": { "stringValue": version } },
            ] },
            "scopeSpans": [{
                "scope": { "name": "harness.trace_log", "version": version },
                "spans": rows.iter().map(span).collect::<Vec<_>>(),
            }],
        }]
    })
}
