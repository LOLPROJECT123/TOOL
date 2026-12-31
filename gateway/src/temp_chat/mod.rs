//! Temporary chat (#137): a chat that TOOL never saves.
//!
//! - The messages live only in the open page. Each request carries all of
//!   them; the gateway answers that one request and keeps nothing.
//! - Written: the spend ledger, the usage ledger and one audit line, none
//!   with any text of the chat, so that the spending caps hold. They carry the
//!   fixed label `temporary` where a chat id would be.
//! - No session, event, trace, context record or memory is made.
//! - The model gets no tools, memory, files or other chat.
//! - The same rules as a normal message: Local Only and the gateway lock can
//!   only tighten, the egress check, the model integrity gate, provider and
//!   run caps. A paid or third-party model only with `allow_paid`.
//!
//! Nothing here may put text of a message or reply into a log line or an
//! error.

pub mod guard;
#[cfg(test)]
mod guard_tests;
#[cfg(test)]
mod tests;

use crate::api::AppState;
use crate::principal::OwnerOnly;
use crate::providers::{ChatMessage, Declined, GenerationRequest, GenerationResponse};
use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/temp-chat/reply", post(reply_handler))
        .route("/temp-chat/destination", post(destination_handler))
        .route("/temp-chat/zero-rows", get(zero_rows_handler))
}

/// Stands where a chat id would, in the ledgers and the audit log.
pub const LABEL: &str = "temporary";
const MAX_MESSAGES: usize = 200;
/// The text of all messages together.
const MAX_TEXT_BYTES: usize = 256 * 1024;
const MAX_NAME_BYTES: usize = 500;
const MAX_REPLY_CHARS: usize = 100_000;

const SYSTEM_PROMPT: &str = "This is a temporary chat: it is not saved. You have no tools, no memory of other chats \
and no access to files, and you cannot run, fetch or change anything.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplyReq {
    provider: String,
    model_id: String,
    endpoint: Option<String>,
    /// Can only tighten: the gateway lock still applies. Left out: Local Only.
    privacy_class: Option<String>,
    messages: Vec<Message>,
    /// The owner picked a paid or third-party model for this chat.
    #[serde(default)]
    allow_paid: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    role: String,
    content: String,
}

/// Why no reply was given. `sent`: the request had gone out to the model.
struct Refusal {
    status: StatusCode,
    kind: &'static str,
    error: String,
    sent: bool,
    /// Set when the privacy level is the reason.
    privacy: Option<crate::privacy::Refused>,
}

fn refuse(status: StatusCode, kind: &'static str, error: impl Into<String>) -> Refusal {
    Refusal { status, kind, error: error.into(), sent: false, privacy: None }
}

fn bad(kind: &'static str, error: impl Into<String>) -> Refusal {
    refuse(StatusCode::BAD_REQUEST, kind, error)
}

fn too_large() -> Refusal {
    refuse(
        StatusCode::PAYLOAD_TOO_LARGE,
        "too_large",
        "This temporary chat is too long to send: 256 KB of text at most. Nothing was sent. Start a new one.",
    )
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.error, "type": self.kind, "sent": self.sent });
        if let Some(p) = &self.privacy {
            // The same shape as in the chat routes.
            body["privacy_refused"] = json!({ "class": p.class, "destination": p.destination_word() });
        }
        (self.status, Json(body)).into_response()
    }
}

/// The extractor's own words can quote the body, so they are never passed on.
fn read(body: Result<Json<ReplyReq>, JsonRejection>) -> Result<ReplyReq, Refusal> {
    match body {
        Ok(Json(req)) => check(req),
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => Err(too_large()),
        Err(_) => Err(bad("bad_request", "The request could not be read. Nothing was sent.")),
    }
}

fn check(req: ReplyReq) -> Result<ReplyReq, Refusal> {
    if req.messages.len() > MAX_MESSAGES {
        return Err(refuse(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_many",
            "This temporary chat is too long to send: 200 messages at most. Nothing was sent. Start a new one.",
        ));
    }
    if req.messages.iter().any(|m| m.role != "user" && m.role != "assistant") {
        return Err(bad("bad_role", "Only your messages and the model's replies can be sent. Nothing was sent."));
    }
    if req.messages.iter().map(|m| m.content.len()).sum::<usize>() > MAX_TEXT_BYTES {
        return Err(too_large());
    }
    if !req.messages.last().is_some_and(|m| m.role == "user" && !m.content.trim().is_empty()) {
        return Err(bad("empty", "Type a message first."));
    }
    let names = [Some(&req.provider), Some(&req.model_id), req.endpoint.as_ref()];
    if names.into_iter().flatten().any(|n| n.len() > MAX_NAME_BYTES || n.chars().any(char::is_control))
        || req.provider.trim().is_empty()
        || req.model_id.trim().is_empty()
    {
        return Err(bad("no_model", "Choose a model first. Nothing was sent."));
    }
    Ok(req)
}

/// The request to the model, and whether it is paid or third-party.
fn build(state: &AppState, req: ReplyReq) -> Result<(GenerationRequest, bool, bool), Refusal> {
    let asked = req.privacy_class.as_deref().unwrap_or(crate::privacy::LOCAL_ONLY);
    let class = crate::privacy::effective(&state.db, &[asked]);
    let endpoint = req.endpoint.filter(|e| !e.trim().is_empty());
    let third_party = crate::providers::is_third_party_api(&req.provider);
    if !third_party && !crate::providers::is_local_engine(&req.provider) && req.provider != "local_builtin" {
        return Err(bad("no_model", "TOOL does not know this kind of model. Nothing was sent."));
    }
    let paid = third_party || crate::spend::is_paid(&req.provider, endpoint.as_deref());
    let refused = crate::providers::privacy_refusal_for(&class, &req.provider, endpoint.as_deref());
    if let Some(p) = refused.filter(|_| paid) {
        // The chosen level says why where it would refuse by itself.
        let kept = crate::privacy::chosen_for_words(&state.db, None, asked);
        let own = crate::providers::privacy_refusal_for(&kept, &req.provider, endpoint.as_deref()).map(|r| r.of(crate::privacy::Of::Chat));
        let why = crate::privacy::cause(&state.db, crate::privacy::Of::Chat, &kept, own.is_some());
        let words = crate::privacy::sentence(why, "a paid or third-party model cannot be used and nothing was sent", "send this");
        let refusal = refuse(StatusCode::CONFLICT, "local_only", &words);
        let p = crate::privacy::explain(&state.db, p, own);
        return Err(Refusal { privacy: Some(p), ..refusal });
    }
    let mut messages = vec![ChatMessage { role: "system".into(), content: SYSTEM_PROMPT.into() }];
    messages.extend(req.messages.into_iter().map(|m| ChatMessage { role: m.role, content: m.content }));
    let gen = GenerationRequest {
        provider: req.provider,
        model_id: req.model_id,
        endpoint,
        privacy_class: class,
        explanation_level: "Standard".into(),
        messages,
        temperature: 0.4,
        max_tokens: 4096,
        context_limit: 16384,
    };
    Ok((gen, paid, req.allow_paid))
}

async fn reply_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    body: Result<Json<ReplyReq>, JsonRejection>,
) -> Response {
    let result = match read(body) {
        Ok(req) => reply(&state, &owner.label(), req).await,
        Err(r) => Err(r),
    };
    match result {
        Ok(v) => Json(v).into_response(),
        Err(r) => r.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WhereReq {
    provider: String,
    endpoint: Option<String>,
}

/// Whether a request to this model goes out to the internet, by the same rule
/// that decides paid and residency. A request that cannot be read: yes.
async fn destination_handler(_: OwnerOnly, body: Result<Json<WhereReq>, JsonRejection>) -> Json<Value> {
    let leaves = body.map_or(true, |Json(b)| crate::providers::destination(&b.provider, b.endpoint.as_deref()).is_paid());
    Json(json!({ "leaves": leaves }))
}

/// Owner-only live audit verifying zero temporary-chat rows exist across the
/// allowlisted persistence tables. Returns table names and counts only.
async fn zero_rows_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    let db = state.db.clone();
    let result = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| guard::verify_temp_chat_zero_rows(conn).map_err(|e| anyhow::anyhow!(e)))
    })
    .await;
    match result {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "temporary chat: zero-rows check failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "Could not check temporary-chat storage." })),
            )
                .into_response()
        }
        Err(e) => {
            tracing::warn!(error = %e, "temporary chat: zero-rows check task failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "Could not check temporary-chat storage." })),
            )
                .into_response()
        }
    }
}

/// The provider declined. The call is already settled; its usage figures are
/// kept and no reply is. The sentence can quote the chat, so it is only
/// returned to the page, never logged or stored.
fn declined(state: &AppState, model_id: &str, d: &Declined) -> Refusal {
    // The row's own model name is the answer's text; the one asked for is kept.
    let row = crate::db::UsageRecord { model_id: model_id.into(), ..d.usage_record(LABEL) };
    if let Err(e) = state.db.record_usage(&row) {
        tracing::warn!(error = %e, "temporary chat: usage not recorded");
    }
    let mut error = d.message();
    if let Some(category) = &d.category {
        error.push_str(&format!(" Category: {category}."));
    }
    Refusal { status: StatusCode::UNPROCESSABLE_ENTITY, kind: "provider_declined", error, sent: true, privacy: None }
}

/// What to say when the request went out and no answer came of it.
fn no_answer(e: &anyhow::Error) -> String {
    use crate::providers::net::{spoken, TooSlow};
    // Also an answer that started and did not finish in time.
    let late = e.chain().any(|c| c.downcast_ref::<reqwest::Error>().is_some_and(|r| r.is_timeout() && !r.is_connect()));
    match (upstream_status(&e.to_string()), e.downcast_ref::<TooSlow>()) {
        (Some(code), _) => format!("The model did not answer (error {code} from the provider or engine)."),
        // The error says which limit it was, local or not.
        (None, Some(TooSlow::NoAnswer(limit))) => {
            format!("The model took longer than {}, so TOOL stopped waiting. Nothing is sent again.", spoken(*limit))
        }
        _ if late => "The model took too long, so TOOL stopped waiting. Nothing is sent again.".into(),
        _ => "The model did not answer: the connection failed or the answer could not be read.".into(),
    }
}

fn spend_refusal(e: crate::spend::SpendError) -> Refusal {
    refuse(e.status(), "spend", e.to_string())
}

/// The status a provider or engine answered with, from the gateway's own
/// wording of its error. Nothing else of that error is used: a provider can
/// quote the request back.
fn upstream_status(error: &str) -> Option<&str> {
    let rest = match error.split_once("API error (") {
        Some((_, rest)) => rest,
        None if error.starts_with("Local engine ") => error.rsplit_once(" returned ")?.1,
        None => return None,
    };
    rest.get(..3).filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
}

/// A future dropped here (the page stopped waiting) drops the permit, which
/// leaves a sent call's reservation counted as unconfirmed spend.
async fn reply(state: &AppState, principal: &str, req: ReplyReq) -> Result<Value, Refusal> {
    let asked = crate::privacy::chosen_for_words(&state.db, None, req.privacy_class.as_deref().unwrap_or(crate::privacy::LOCAL_ONLY));
    let (gen, paid, allow_paid) = build(state, req)?;
    if paid && !allow_paid {
        return Err(refuse(
            StatusCode::CONFLICT,
            "paid_not_chosen",
            "This is a paid or third-party model. Choose it for this chat first. Nothing was sent.",
        ));
    }
    crate::model_integrity::gate_chat_request(&state.db, LABEL, &[&gen.model_id])
        .map_err(|e| refuse(StatusCode::CONFLICT, "model_integrity", e))?;
    let limits = crate::spend::RunLimits::from_env().map_err(spend_refusal)?;
    let run = crate::spend::Run::start(principal, limits);
    let permit = crate::spend::reserve(&state.db, &run, &gen).map_err(spend_refusal)?.without_answer_names();
    state
        .db
        .record_audit(
            LABEL,
            principal,
            "temp_chat",
            "temporary chat reply",
            "n/a",
            None,
            None,
            "asked",
            &format!("{}/{}", gen.provider, gen.model_id),
        )
        .map_err(|_| refuse(StatusCode::INTERNAL_SERVER_ERROR, "internal", "The audit log could not be written, so nothing was sent."))?;
    let mut resp = crate::providers::generate_completion(&gen, &permit, &state.vault, true, 0.0).await.map_err(|e| {
        if let Some(d) = e.downcast_ref::<Declined>() {
            return declined(state, &gen.model_id, d);
        }
        let sent = permit.was_sent();
        // Not sent: a refusal by this gateway, in its own words.
        let error = if sent { no_answer(&e) } else { e.to_string() };
        let kind = if sent { "model_error" } else { "model_refused" };
        // The chat's own level is named where it refuses by itself, for every
        // destination. Words only: what is refused was settled above.
        let privacy = e.downcast_ref::<crate::privacy::Refused>().filter(|_| !sent).cloned().map(|refused| {
            let own = crate::providers::privacy_refusal_for(&asked, &gen.provider, gen.endpoint.as_deref()).map(|r| r.of(crate::privacy::Of::Chat));
            crate::privacy::explain(&state.db, refused, own)
        });
        let error = privacy.as_ref().map_or(error, |p| p.to_string());
        Refusal { status: StatusCode::BAD_GATEWAY, kind, error, sent, privacy }
    })?;
    permit.settle(&mut resp.metrics);

    let recorded = record_usage(state, &gen.model_id, &resp);
    if let Err(e) = &recorded {
        tracing::warn!(error = %e, "temporary chat: usage not recorded");
    }
    let visible = crate::providers::replay::strip_think(&resp.text).0;
    let text: String = visible.trim().chars().take(MAX_REPLY_CHARS).collect();
    let cut = visible.trim().chars().count() > MAX_REPLY_CHARS;
    let m = &resp.metrics;
    Ok(json!({
        "text": text,
        "cut": cut,
        "cut_off": m.cut_off,
        "provider": resp.provider_used,
        "model": resp.model_used,
        "residency": m.residency,
        "input_tokens": m.input_tokens,
        "output_tokens": m.output_tokens,
        "tokens_reported": m.usage_reported,
        "response_ms": m.ttft_ms,
        "cost_usd": m.est_cost_usd,
        "cost_source": m.cost_source,
        "usage_recorded": recorded.is_ok(),
    }))
}

/// Figures only. The model is the one asked for: the name in an answer is the
/// server's own text.
fn record_usage(state: &AppState, model_id: &str, resp: &GenerationResponse) -> anyhow::Result<()> {
    let m = &resp.metrics;
    state.db.record_usage(&crate::db::UsageRecord {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: LABEL.into(),
        provider: resp.provider_used.clone(),
        model_id: model_id.into(),
        residency: m.residency.clone(),
        input_tokens: m.input_tokens,
        output_tokens: m.output_tokens,
        cached_tokens: m.cached_tokens,
        ttft_ms: m.ttft_ms,
        cold_load_ms: m.cold_load_ms,
        tok_per_sec: m.tok_per_sec,
        cache_hit_rate: m.cache_hit_rate,
        context_used: m.context_used,
        context_limit: m.context_limit,
        est_cost_usd: m.est_cost_usd,
        cost_source: m.cost_source.clone(),
        created_at: Utc::now().to_rfc3339(),
        cache: crate::db::UsageCacheFields::from_metrics(m),
    })
}
