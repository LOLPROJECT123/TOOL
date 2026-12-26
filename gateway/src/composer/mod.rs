//! Improve prompt (#71, composer utility slot).
//!
//! `POST /api/prompt/improve` (owner only) asks the `improve` utility model
//! to rewrite a draft prompt. The call is always Local Only: the slot must
//! be a real local engine on loopback or the private LAN (never a
//! third-party API, never the built-in echo stub), and the request is sent
//! with privacy class `local_only`.
//!
//! Parts that must not change are swapped for numbered tokens before the
//! model sees the text: @mentions, /commands, code (fenced and inline),
//! URLs, [chips] and `File:` blocks. The reply must contain every token
//! exactly once and no other token, or it is rejected. Chat context is off
//! unless the request asks for it.
//!
//! The reply is only a suggestion: the web UI shows a diff with Accept and
//! Reject, never replaces or sends the text by itself, and drops the
//! suggestion if the text was edited while waiting.

#[cfg(test)]
mod tests;

use crate::api::AppState;
use crate::principal::OwnerOnly;
use crate::providers::{ChatMessage, GenerationRequest};
use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::post, Json, Router};
use serde::Deserialize;

pub fn routes() -> Router<AppState> {
    Router::new().route("/prompt/improve", post(improve_handler).layer(axum::middleware::from_fn(crate::stops::stoppable)))
}

const OPEN: char = '\u{27E6}'; // ⟦
const CLOSE: char = '\u{27E7}'; // ⟧

fn token(i: usize) -> String {
    format!("{}T{}{}", OPEN, i, CLOSE)
}

/// Text with protected parts replaced by `⟦T0⟧`, `⟦T1⟧`, ...
#[derive(Debug, Clone, PartialEq)]
pub struct Masked {
    pub text: String,
    pub parts: Vec<String>,
}

fn is_mention_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':')
}

/// Length in bytes of the protected span starting at byte `i`, if any.
fn protected_len(s: &str, i: usize, line_start: bool, prev: Option<char>) -> Option<usize> {
    let rest = &s[i..];
    let boundary = prev.map_or(true, |p| p.is_whitespace() || matches!(p, '(' | '"' | '\''));
    // Fenced code: to the closing fence, or to the end.
    if rest.starts_with("```") {
        let end = rest[3..].find("```").map(|j| j + 6).unwrap_or(rest.len());
        return Some(end);
    }
    // File: block: from a line starting "File:" to the next blank line.
    if line_start && rest.trim_start_matches([' ', '\t']).starts_with("File:") {
        let end = rest.find("\n\n").unwrap_or(rest.len());
        return Some(end);
    }
    // Inline code on one line.
    if let Some(after) = rest.strip_prefix('`') {
        if let Some(j) = after.find('`') {
            if j > 0 && !after[..j].contains('\n') {
                return Some(j + 2);
            }
        }
    }
    // URLs.
    if rest.starts_with("http://") || rest.starts_with("https://") {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        return Some(end);
    }
    // [chips] on one line.
    if let Some(after) = rest.strip_prefix('[') {
        if let Some(j) = after.find(']') {
            if j > 0 && j <= 200 && !after[..j].contains('\n') {
                return Some(j + 2);
            }
        }
    }
    // @mentions and /commands start at a word boundary.
    if boundary {
        for lead in ['@', '/'] {
            if let Some(after) = rest.strip_prefix(lead) {
                let first = after.chars().next();
                let ok = match lead {
                    '@' => first.is_some_and(|c| c.is_alphanumeric() || c == '_'),
                    _ => first.is_some_and(|c| c.is_ascii_alphabetic()),
                };
                if ok {
                    let body = after
                        .char_indices()
                        .find(|(_, c)| if lead == '@' { !is_mention_char(*c) } else { !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) })
                        .map(|(k, _)| k)
                        .unwrap_or(after.len());
                    // A trailing '.' or ':' is punctuation, not part of the name.
                    let trimmed = after[..body].trim_end_matches(['.', ':']).len();
                    return Some(1 + trimmed);
                }
            }
        }
    }
    None
}

/// Swap protected parts for tokens. Refuses text that already contains the
/// token brackets, since its tokens could not be told apart.
pub fn mask(s: &str) -> Result<Masked, String> {
    if s.contains(OPEN) || s.contains(CLOSE) {
        return Err(format!("The text contains {} or {}, which Improve prompt reserves.", OPEN, CLOSE));
    }
    let mut out = String::with_capacity(s.len());
    let mut parts = Vec::new();
    let mut i = 0;
    let mut prev: Option<char> = None;
    while i < s.len() {
        let line_start = prev.is_none() || prev == Some('\n');
        if let Some(n) = protected_len(s, i, line_start, prev).filter(|n| *n > 0) {
            let piece = &s[i..i + n];
            out.push_str(&token(parts.len()));
            parts.push(piece.to_string());
            prev = piece.chars().last();
            i += n;
            continue;
        }
        let c = s[i..].chars().next().unwrap();
        out.push(c);
        prev = Some(c);
        i += c.len_utf8();
    }
    Ok(Masked { text: out, parts })
}

/// Check the model's reply has every token exactly once and nothing that
/// looks like another token, then put the protected parts back.
pub fn unmask(reply: &str, m: &Masked) -> Result<String, String> {
    let mut seen = vec![0usize; m.parts.len()];
    let mut out = String::with_capacity(reply.len());
    let mut rest = reply;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + OPEN.len_utf8()..];
        let close = after.find(CLOSE).ok_or("a protected part was cut off")?;
        let inner = &after[..close];
        let idx = inner
            .strip_prefix('T')
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|i| *i < m.parts.len())
            .ok_or_else(|| format!("the reply added a protected part that was not in your text ({}{}{})", OPEN, inner, CLOSE))?;
        seen[idx] += 1;
        out.push_str(&m.parts[idx]);
        rest = &after[close + CLOSE.len_utf8()..];
    }
    if rest.contains(CLOSE) {
        return Err("a protected part was cut off".into());
    }
    out.push_str(rest);
    if let Some(i) = seen.iter().position(|n| *n == 0) {
        return Err(format!("the reply dropped a protected part ({})", short(&m.parts[i])));
    }
    if let Some(i) = seen.iter().position(|n| *n > 1) {
        return Err(format!("the reply repeated a protected part ({})", short(&m.parts[i])));
    }
    Ok(out)
}

fn short(s: &str) -> String {
    let t: String = s.chars().take(40).collect();
    if s.chars().count() > 40 {
        format!("{}...", t)
    } else {
        t
    }
}

pub const SYSTEM_PROMPT: &str = "You improve a user's draft prompt for an AI assistant. Make it clearer and more specific while keeping the same intent, language and tone. Do not answer the prompt. Tokens like \u{27E6}T0\u{27E7} stand for exact text: keep each one exactly once, unchanged, and add no new ones. Reply with only the improved prompt.";

/// The request sent for an improve call. Privacy is always `local_only`,
/// whatever the session or the request says.
pub fn build_request(provider: &str, model_id: &str, endpoint: &str, masked: &Masked, context: Option<&str>) -> GenerationRequest {
    let mut messages = vec![ChatMessage { role: "system".into(), content: SYSTEM_PROMPT.into() }];
    if let Some(ctx) = context {
        messages.push(ChatMessage {
            role: "system".into(),
            content: format!("Recent chat, for reference only (do not answer it):\n{}", ctx),
        });
    }
    messages.push(ChatMessage { role: "user".into(), content: masked.text.clone() });
    let approx = (masked.text.chars().count() / 3) as u32;
    GenerationRequest {
        provider: provider.into(),
        model_id: model_id.into(),
        endpoint: Some(endpoint.into()),
        privacy_class: crate::privacy::LOCAL_ONLY.into(),
        explanation_level: "Standard".into(),
        messages,
        temperature: 0.2,
        max_tokens: (approx * 2 + 256).min(4096),
        context_limit: 16384,
    }
}

#[derive(Debug, Deserialize)]
struct ImproveReq {
    text: String,
    #[serde(default)]
    include_context: bool,
    session_id: Option<String>,
}

fn err(status: StatusCode, msg: impl Into<String>) -> axum::response::Response {
    (status, Json(serde_json::json!({ "error": msg.into(), "sent": false }))).into_response()
}

/// Last few chat messages, masked the same way (opt-in only).
fn recent_context(state: &AppState, session_id: &str) -> Option<String> {
    let events = state.db.list_events_since(session_id, 0).ok()?;
    let lines: Vec<String> = events
        .iter()
        .filter(|e| e.event_type == "message" && !e.compacted)
        .rev()
        .take(6)
        .filter_map(|e| e.payload["text"].as_str().map(|t| format!("{}: {}", e.actor_kind, t.chars().take(600).collect::<String>())))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if lines.is_empty() {
        return None;
    }
    // Context is masked too and its tokens are dropped from it, so they
    // can never be confused with the draft's own tokens.
    let m = mask(&lines.join("\n")).ok()?;
    let mut t = m.text;
    for i in 0..m.parts.len() {
        t = t.replace(&token(i), "[hidden]");
    }
    Some(t)
}

async fn improve_handler(
    State(state): State<AppState>,
    OwnerOnly(owner): OwnerOnly,
    Json(req): Json<ImproveReq>,
) -> impl IntoResponse {
    if req.text.trim().is_empty() {
        return err(StatusCode::BAD_REQUEST, "Type a prompt first.");
    }
    if req.text.chars().count() > 20_000 {
        return err(StatusCode::BAD_REQUEST, "The prompt is too long to improve here (20,000 characters at most).");
    }
    let slot = match crate::spend::slots::get(&state.db, "improve") {
        Ok(Some(s)) => s,
        Ok(None) => {
            return err(
                StatusCode::CONFLICT,
                "No model is set for Improve prompt. Pick a local model in Settings > Utility models.",
            )
        }
        Err(e) => return err(StatusCode::SERVICE_UNAVAILABLE, e.to_string()),
    };
    // Trace (#48): one turn, under the named chat only if there is such a chat.
    let db = state.db.clone();
    let chat = req.session_id.clone().filter(|id| db.get_session(id).ok().flatten().is_some()).unwrap_or_default();
    let (provider, model) = (slot.provider.clone(), slot.model_id.clone());
    let call = async move {
    // Re-checked on every use, not only when the slot was saved.
    let endpoint = match crate::spend::slots::local_only_target(&slot.provider, slot.endpoint.as_deref()) {
        Ok(ep) => ep,
        Err(e) => return err(StatusCode::CONFLICT, e),
    };
    let masked = match mask(&req.text) {
        Ok(m) => m,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    let context = match (req.include_context, req.session_id.as_deref()) {
        (true, Some(sid)) => recent_context(&state, sid),
        _ => None,
    };
    let gen_req = build_request(&slot.provider, &slot.model_id, &endpoint, &masked, context.as_deref());
    if crate::spend::is_paid(&gen_req.provider, gen_req.endpoint.as_deref()) {
        return err(StatusCode::CONFLICT, "Improve prompt never uses a paid provider.");
    }
    let limits = match crate::spend::RunLimits::from_env() {
        Ok(l) => l,
        Err(e) => {
            crate::trace_log::spend_refused();
            return (e.status(), Json(e.to_json())).into_response();
        }
    };
    let run = crate::spend::Run::start(&owner.label(), limits);
    let permit = match crate::spend::reserve(&state.db, &run, &gen_req) {
        Ok(p) => p,
        Err(e) => {
            crate::trace_log::spend_refused();
            return (e.status(), Json(e.to_json())).into_response();
        }
    };
    let mut resp = match crate::providers::generate_completion(&gen_req, &permit, &state.vault, true, 0.0).await {
        Ok(r) => r,
        Err(e) => {
            return match e.downcast_ref::<crate::providers::Declined>() {
                Some(d) => err(StatusCode::UNPROCESSABLE_ENTITY, format!("{} Your text is unchanged.", d.message())),
                None => err(StatusCode::BAD_GATEWAY, format!("The local model did not answer: {}", e)),
            }
        }
    };
    permit.settle(&mut resp.metrics);
    let improved = match unmask(resp.text.trim(), &masked) {
        Ok(t) => t,
        Err(e) => {
            return err(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("The suggestion was not used: {}. Your text is unchanged.", e),
            )
        }
    };
    Json(serde_json::json!({
        "original": req.text,
        "improved": improved,
        "changed": improved != req.text,
        "protected_parts": masked.parts.len(),
        "context_used": context.is_some(),
        "provider": resp.provider_used,
        "model": resp.model_used,
        "residency": resp.metrics.residency,
        "label": "suggestion",
    }))
    .into_response()
    };
    let (origin, asked) = (crate::trace_log::Origin::ImprovePrompt, Some((provider.as_str(), model.as_str())));
    let level = crate::privacy::LOCAL_ONLY;
    crate::trace_log::traced(origin, &db, &chat, asked, level, crate::trace_log::answered, call).await
}
