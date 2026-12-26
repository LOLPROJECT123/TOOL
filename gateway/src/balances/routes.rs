//! Owner-only routes. Agent and phone tokens are refused by their route
//! allowlists and, again, by `OwnerOnly`.

use super::fetch::{refused, words, Engine, Round};
use super::store::{self, Row};
use super::{Provider, EVERY_SECS, REFRESH_SECS};
use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Extension, Json, Router,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{json, Value as Body};

pub fn routes() -> Router<AppState> {
    routes_with(Engine::default())
}

pub fn routes_with(engine: Engine) -> Router<AppState> {
    Router::new()
        .route("/provider-balances", get(list))
        .route("/provider-balances/{provider}", put(set))
        .route("/provider-balances/{provider}/refresh", post(refresh))
        .layer(Extension(engine))
}

/// The chat the owner is in. It can only make the answer stricter.
#[derive(Deserialize)]
struct Where {
    session: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setting {
    enabled: bool,
}

fn fail(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn unreadable(e: anyhow::Error) -> Response {
    tracing::warn!(error = %e, "balances: could not read or write the records");
    fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not read the balance records.")
}

pub fn rfc3339(secs: i64) -> String {
    DateTime::<Utc>::from_timestamp(secs, 0).unwrap_or_default().to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Turning on or off, and refused requests. Never an amount or a key.
pub fn audit(state: &AppState, actor: &str, p: Provider, action: &str, outcome: &str, reason: &str) {
    let what = json!({ "provider": p.id(), "action": action }).to_string();
    if let Err(e) = state.db.record_audit("provider_balances", actor, "provider_balances", &what, "n/a", None, Some(actor), outcome, reason) {
        tracing::warn!(error = %e, "balances: could not write the audit log");
    }
}

/// What turning `p` on does, in plain words.
fn what_on_means(p: Provider) -> String {
    format!(
        "TOOL asks {} for your balance, sending the key you stored as \"{}\", at most every {} minutes when a screen asks, or every {} seconds when you refresh.",
        p.host(),
        p.id(),
        EVERY_SECS / 60,
        REFRESH_SECS
    )
}

fn state_words(p: Provider, row: &Row, key_stored: bool, blocked: Option<&str>, now: i64) -> String {
    if !row.enabled {
        "Off.".into()
    } else if !key_stored {
        "No key stored.".into()
    } else if let Some(why) = &row.stopped {
        format!("{why} Store the key again, or turn this off and on.")
    } else if let Some(why) = blocked {
        why.into()
    } else if let Some(why) = &row.problem {
        why.clone()
    } else if row.answer.is_none() {
        format!("{} has not been asked yet.", p.name())
    } else if row.is_old(now) {
        "This answer is old.".into()
    } else {
        "Up to date.".into()
    }
}

fn held_name(cause: crate::privacy::Cause) -> &'static str {
    use crate::privacy::Cause;
    match cause {
        Cause::Airplane { .. } => "airplane",
        Cause::Own { level: "fleet" | "self_hosted", .. } => "level",
        _ => "local_only",
    }
}

fn entry(state: &AppState, engine: &Engine, p: Provider, session: Option<&str>) -> anyhow::Result<Body> {
    let row = store::load(&state.db, p)?;
    let now = (engine.clock)();
    let key_stored = state.vault.stored_key(p.id()).is_some();
    let cause = refused(&state.db, session);
    let blocked = cause.map(words);
    let said = state_words(p, &row, key_stored, blocked.as_deref(), now);
    // Which switch holds it, where that is what the state says.
    let held = cause.filter(|_| Some(&said) == blocked.as_ref()).map(held_name);
    let mut out = json!({
        "provider": p.id(),
        "name": p.name(),
        "host": p.host(),
        "enabled": row.enabled,
        "key_stored": key_stored,
        "what_on_means": what_on_means(p),
        "state": said,
        "old": row.is_old(now),
        "amounts": [],
    });
    if let Some(held) = held {
        out["held"] = json!(held);
    }
    if let Some(answer) = &row.answer {
        out["amounts"] = json!(answer.amounts);
        out["measured_at"] = json!(rfc3339(answer.measured_at));
        out["age_seconds"] = json!((now - answer.measured_at).max(0));
        out["note"] = json!(answer.note);
    }
    Ok(out)
}

async fn list(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    Extension(engine): Extension<Engine>,
    Query(q): Query<Where>,
) -> Response {
    let session = q.session.as_deref();
    let actor = owner.label();
    let rounds = futures_util::future::join_all(Provider::ALL.map(|p| engine.refresh(&state, p, false, session, &actor))).await;
    for (p, round) in Provider::ALL.into_iter().zip(rounds) {
        if let Err(e) = round {
            tracing::warn!(provider = p.id(), error = %e, "balances: could not ask");
        }
    }
    let entries: anyhow::Result<Vec<Body>> = Provider::ALL.into_iter().map(|p| entry(&state, &engine, p, session)).collect();
    match entries {
        Ok(providers) => Json(json!({ "providers": providers })).into_response(),
        Err(e) => unreadable(e),
    }
}

async fn set(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    Extension(engine): Extension<Engine>,
    Path(provider): Path<String>,
    Json(setting): Json<Setting>,
) -> Response {
    let Some(p) = Provider::from_id(&provider) else {
        return fail(StatusCode::NOT_FOUND, "TOOL cannot ask this provider for a balance.");
    };
    match store::set_enabled(&state.db, p, setting.enabled) {
        Ok(true) => {
            let action = if setting.enabled { "turn_on" } else { "turn_off" };
            audit(&state, &owner.label(), p, action, "ok", "");
        }
        Ok(false) => {}
        Err(e) => return unreadable(e),
    }
    match entry(&state, &engine, p, None) {
        Ok(body) => Json(body).into_response(),
        Err(e) => unreadable(e),
    }
}

async fn refresh(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    Extension(engine): Extension<Engine>,
    Path(provider): Path<String>,
    Query(q): Query<Where>,
) -> Response {
    let Some(p) = Provider::from_id(&provider) else {
        return fail(StatusCode::NOT_FOUND, "TOOL cannot ask this provider for a balance.");
    };
    let session = q.session.as_deref();
    let actor = owner.label();
    let round = match engine.refresh(&state, p, true, session, &actor).await {
        Ok(r) => r,
        Err(e) => return unreadable(e),
    };
    if matches!(round, Round::LocalOnly) {
        let why = match refused(&state.db, session).map(held_name) {
            Some("airplane") => "Airplane Mode",
            Some("level") => "Privacy level",
            _ => "Local Only",
        };
        audit(&state, &actor, p, "refresh", "denied", why);
    }
    match entry(&state, &engine, p, session) {
        Ok(body) => Json(body).into_response(),
        Err(e) => unreadable(e),
    }
}
