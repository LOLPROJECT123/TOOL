//! Pairing a phone: the owner makes a short code on the computer, and the phone
//! trades it once for its own token. Nothing listens for a phone yet.

use super::{
    audit_phone, checked_device, ct_eq, json_error, now_unix, peer_is_loopback, random_hex, sha256_hex,
    DevicePrincipal, DeviceScope, IssueDevice, OwnerOnly, PAIRING_FAILURE_WINDOW_SECS, PAIRING_MAX_FAILED_GLOBAL,
    PAIRING_MAX_FAILED_PER_CODE, PAIRING_TTL_SECS,
};
use crate::api::AppState;
use crate::db::Database;
use crate::privacy::{sentence, Cause};
use anyhow::Result;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{routing::post, Json, Router};
use chrono::TimeZone;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::IpAddr;

/// 32 characters, without 0, 1, I and O.
pub const ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
pub const CODE_LEN: usize = 10;

/// Five bits for each character, from the random bytes of a v4 UUID. Bytes 6
/// and 8 are partly fixed, so they are left out.
pub fn code_from(bytes: &[u8; 16]) -> String {
    bytes
        .iter()
        .enumerate()
        .filter(|(at, _)| !matches!(at, 6 | 8))
        .take(CODE_LEN)
        .map(|(_, byte)| char::from(ALPHABET[usize::from(byte & 31)]))
        .collect()
}

/// A code as the owner sees it, once.
pub struct Code {
    pub code: String,
    pub expires_at: i64,
}

impl std::fmt::Debug for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Code").field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub enum NotMade {
    Airplane(Cause),
    /// The request, in words for the owner.
    Refused(String),
    /// No code would work for now, in words for the owner.
    Paused(String),
    Failed,
}

/// Forget what no longer counts, also after the clock was set back: a code never
/// lasts longer than 10 minutes from now, and no wrong try lies ahead of now.
fn tidy(c: &Connection, now: i64) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM phone_pairing_failures WHERE at_unix <= ?1",
        params![now - PAIRING_FAILURE_WINDOW_SECS],
    )?;
    c.execute("UPDATE phone_pairing_failures SET at_unix = ?1 WHERE at_unix > ?1", params![now])?;
    // An ended code stays, without its hash, so the owner can see why.
    c.execute(
        "UPDATE phone_pairing_codes SET code_sha256 = '' WHERE code_sha256 <> '' AND expires_at > ?1",
        params![now + PAIRING_TTL_SECS],
    )?;
    c.execute(
        "DELETE FROM phone_pairing_codes WHERE code_sha256 <> '' AND expires_at <= ?1",
        params![now],
    )?;
    Ok(())
}

/// The minute, on this computer's clock, by which `unix` has passed.
fn clock(unix: i64) -> String {
    chrono::Local
        .timestamp_opt(unix + 59, 0)
        .single()
        .map_or_else(|| "a few minutes from now".into(), |t| t.format("%H:%M").to_string())
}

/// Why no code works for now, in words; `None` when pairing is open.
fn paused(c: &Connection) -> rusqlite::Result<Option<String>> {
    let (wrong, oldest): (i64, Option<i64>) = c.query_row(
        "SELECT COUNT(*), MIN(at_unix) FROM phone_pairing_failures",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let Some(oldest) = oldest.filter(|_| wrong >= PAIRING_MAX_FAILED_GLOBAL) else {
        return Ok(None);
    };
    let from: String = c.query_row(
        "SELECT peer FROM phone_pairing_failures ORDER BY at_unix DESC, rowid DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    Ok(Some(format!(
        "Pairing is paused until {}, after {wrong} wrong codes, the last from {from}.",
        clock(oldest + PAIRING_FAILURE_WINDOW_SECS)
    )))
}

/// Make the one open code. An earlier one stops working.
pub fn make_code(db: &Database, by: &str, req: &IssueDevice) -> Result<Code, NotMade> {
    if let Some(cause) = crate::privacy::airplane_cause(db) {
        return Err(NotMade::Airplane(cause));
    }
    if req.scopes.is_empty() {
        return Err(NotMade::Refused(format!(
            "Choose at least one permission for the phone: {}, or {}.",
            DeviceScope::ReadApprovals.words(),
            DeviceScope::DecideApprovals.words()
        )));
    }
    let (name, scopes, ttl) = checked_device(req).map_err(|e| NotMade::Refused(e.to_string()))?;
    let scopes = serde_json::to_string(&scopes).map_err(|_| NotMade::Failed)?;
    let code = code_from(uuid::Uuid::new_v4().as_bytes());
    let now = now_unix();
    let expires_at = now + PAIRING_TTL_SECS;
    let why = db
        .with_conn(|c| {
            tidy(c, now)?;
            if let Some(why) = paused(c)? {
                return Ok(Some(why));
            }
            c.execute(
                "INSERT OR REPLACE INTO phone_pairing_codes (one, code_sha256, name, scopes_json, ttl_days, expires_at, wrong_tries, last_from)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5, 0, NULL)",
                params![sha256_hex(&code), name, scopes, ttl, expires_at],
            )?;
            Ok(None)
        })
        .map_err(|_| NotMade::Failed)?;
    if let Some(why) = why {
        return Err(NotMade::Paused(why));
    }
    audit_phone(db, by, name, "code_made", "a pairing code was made");
    Ok(Code { code, expires_at })
}

/// What the owner is told about the open code.
pub fn code_state(db: &Database) -> Result<Value> {
    let now = now_unix();
    db.with_conn(|c| {
        tidy(c, now)?;
        let row: Option<(String, i64, i64, Option<String>)> = c
            .query_row(
                "SELECT code_sha256, expires_at, wrong_tries, last_from FROM phone_pairing_codes",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let open = row.as_ref().filter(|r| !r.0.is_empty());
        let ended = row.as_ref().filter(|r| r.0.is_empty()).map(|r| {
            if r.2 < PAIRING_MAX_FAILED_PER_CODE {
                return "ended because the computer's clock changed".to_string();
            }
            let from = r.3.as_deref().unwrap_or("an unknown address");
            format!("ended after {} wrong tries, the last from {from}", r.2)
        });
        Ok(json!({
            "open": open.is_some(),
            "expires_at": open.map(|r| r.1),
            "ended": ended,
            "paused": paused(c)?,
        }))
    })
}

/// End the open code. True if there was one.
pub fn cancel_code(db: &Database) -> Result<bool> {
    db.with_conn(|c| {
        let open = c.execute("DELETE FROM phone_pairing_codes WHERE code_sha256 <> ''", [])? > 0;
        c.execute("DELETE FROM phone_pairing_codes", [])?;
        Ok(open)
    })
}

pub enum Redeemed {
    /// The token is given here and nowhere else.
    Paired { token: String, device: DevicePrincipal },
    /// Wrong, expired, burnt or no code at all.
    Wrong,
    /// Too many wrong codes from all phones together.
    Limited,
    Airplane(Cause),
    /// The database could not be read or written.
    Unchecked,
}

impl std::fmt::Debug for Redeemed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Redeemed::Paired { device, .. } => f.debug_struct("Paired").field("device", device).finish_non_exhaustive(),
            Redeemed::Wrong => f.write_str("Wrong"),
            Redeemed::Limited => f.write_str("Limited"),
            Redeemed::Airplane(_) => f.write_str("Airplane"),
            Redeemed::Unchecked => f.write_str("Unchecked"),
        }
    }
}

enum Step {
    Paired { token: String, device: DevicePrincipal },
    Wrong { open: Option<String>, burnt: bool, paused: bool },
    Limited,
    Airplane(Cause),
}

/// Trade a code for a token that works only from `peer`.
pub fn redeem(db: &Database, presented: &str, peer: IpAddr) -> Redeemed {
    let typed: String = presented
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let hash = sha256_hex(&typed);
    let now = now_unix();
    // One transaction: the code is used up in the step that makes the token.
    let step = db.with_conn(|c| {
        // The write lock from the start, so nothing changes between the steps.
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        if let Some(cause) = crate::privacy::airplane_cause_in(&tx) {
            return Ok(Step::Airplane(cause));
        }
        tidy(&tx, now)?;
        let wrong: i64 = tx.query_row("SELECT COUNT(*) FROM phone_pairing_failures", [], |r| r.get(0))?;
        if wrong >= PAIRING_MAX_FAILED_GLOBAL {
            tx.commit()?;
            return Ok(Step::Limited);
        }
        let open: Option<(String, String, String, i64)> = tx
            .query_row(
                "SELECT code_sha256, name, scopes_json, ttl_days FROM phone_pairing_codes WHERE code_sha256 <> ''",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        // Compared even with no code open, so both take about the same work.
        let none = "0".repeat(64);
        let stored = open.as_ref().map_or(none.as_str(), |o| o.0.as_str());
        if let (true, Some((_, name, scopes_json, ttl))) = (ct_eq(&hash, stored), &open) {
            tx.execute("DELETE FROM phone_pairing_codes", [])?;
            let token = format!("hpd_{}", random_hex());
            let id = uuid::Uuid::new_v4().to_string();
            let expires_at = now + ttl * 86_400;
            tx.execute(
                "INSERT INTO device_tokens (id, name, token_sha256, scopes_json, created_at, expires_at, bound_address)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id, name, sha256_hex(&token), scopes_json, now, expires_at, peer.to_string()],
            )?;
            let scopes: Vec<DeviceScope> = serde_json::from_str(scopes_json)?;
            let device = DevicePrincipal { id, name: name.clone(), scopes, expires_at };
            tx.commit()?;
            return Ok(Step::Paired { token, device });
        }
        tx.execute(
            "UPDATE phone_pairing_codes SET wrong_tries = wrong_tries + 1, last_from = ?1 WHERE code_sha256 <> ''",
            params![peer.to_string()],
        )?;
        let burnt = tx.execute(
            "UPDATE phone_pairing_codes SET code_sha256 = '' WHERE wrong_tries >= ?1 AND code_sha256 <> ''",
            params![PAIRING_MAX_FAILED_PER_CODE],
        )? > 0;
        tx.execute(
            "INSERT INTO phone_pairing_failures (at_unix, peer) VALUES (?1, ?2)",
            params![now, peer.to_string()],
        )?;
        tx.commit()?;
        // True only for the try that reaches the limit.
        let paused = wrong + 1 == PAIRING_MAX_FAILED_GLOBAL;
        Ok(Step::Wrong { open: open.map(|o| o.1), burnt, paused })
    });
    let from = format!("from {peer}");
    match step {
        Ok(Step::Paired { token, device }) => {
            audit_phone(db, "phone", &device.name, "paired", &from);
            Redeemed::Paired { token, device }
        }
        Ok(Step::Wrong { open, burnt, paused }) => {
            let name = open.as_deref().unwrap_or("(no open code)");
            audit_phone(db, "phone", name, "failed", &from);
            if burnt {
                audit_phone(db, "phone", name, "burnt", &from);
            }
            if paused {
                let why = format!("pairing paused after {PAIRING_MAX_FAILED_GLOBAL} wrong codes, the last {from}");
                audit_phone(db, "phone", name, "paused", &why);
            }
            Redeemed::Wrong
        }
        Ok(Step::Limited) => Redeemed::Limited,
        Ok(Step::Airplane(cause)) => Redeemed::Airplane(cause),
        Err(_) => Redeemed::Unchecked,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MakeReq {
    name: String,
    #[serde(default)]
    scopes: Vec<DeviceScope>,
    days: Option<i64>,
}

/// The owner's routes, nested under `/api`.
pub fn owner_routes() -> Router<AppState> {
    Router::new().route("/phone-access/code", post(make_handler).get(state_handler).delete(cancel_handler))
}

async fn state_handler(_o: OwnerOnly, State(state): State<AppState>, request: Request) -> Response {
    if !peer_is_loopback(&request) {
        return not_here();
    }
    match code_state(&state.db) {
        Ok(told) => Json(told).into_response(),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "The code could not be read."),
    }
}

fn not_here() -> Response {
    json_error(StatusCode::FORBIDDEN, "A phone is added only on the computer running TOOL.")
}

async fn make_handler(OwnerOnly(owner): OwnerOnly, State(state): State<AppState>, request: Request) -> Response {
    if !peer_is_loopback(&request) {
        return not_here();
    }
    let body = axum::body::to_bytes(request.into_body(), 4096).await.ok();
    let Some(req) = body.and_then(|b| serde_json::from_slice::<MakeReq>(&b).ok()) else {
        return json_error(StatusCode::BAD_REQUEST, "Send a name, the permissions and, if you like, the days.");
    };
    let req = IssueDevice { name: req.name, scopes: req.scopes, ttl_days: req.days };
    match make_code(&state.db, &owner.label(), &req) {
        Ok(made) => (
            StatusCode::CREATED,
            Json(json!({
                "code": made.code,
                "expires_at": made.expires_at,
                "note": "Shown once. Type it on the phone within 10 minutes. It works once.",
            })),
        )
            .into_response(),
        Err(NotMade::Airplane(cause)) => json_error(StatusCode::FORBIDDEN, &sentence(cause, "no phone can be added", "add a phone")),
        Err(NotMade::Refused(why)) => json_error(StatusCode::BAD_REQUEST, &why),
        Err(NotMade::Paused(why)) => json_error(StatusCode::TOO_MANY_REQUESTS, &why),
        Err(NotMade::Failed) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "The code could not be saved."),
    }
}

async fn cancel_handler(_o: OwnerOnly, State(state): State<AppState>, request: Request) -> Response {
    if !peer_is_loopback(&request) {
        return not_here();
    }
    match cancel_code(&state.db) {
        Ok(cancelled) => Json(json!({ "ok": true, "cancelled": cancelled })).into_response(),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "The code could not be cancelled."),
    }
}
