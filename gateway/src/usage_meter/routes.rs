//! Owner-only routes. `meter` and `history` take the clock and the time zone
//! as arguments; the handlers pass this computer's.

use super::store::{self, day_start, stamp, Totals};
use super::{Kind, Source, Value, PERCENT, TIME, TOKENS, TOKENS_PER_SECOND, USD};
use crate::api::AppState;
use crate::context_view::store as context;
use crate::db::{Database, SessionRecord};
use crate::principal::OwnerOnly;
use crate::providers::is_local_engine;
use crate::spend::PAID_PROVIDERS;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, put},
    Json, Router,
};
use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use serde::Deserialize;
use serde_json::{json, Value as Body};
use std::collections::BTreeMap;

pub const HISTORY_MAX_DAYS: i64 = 400;
const MAX_AMOUNT: f64 = 1e12;
/// Providers that have subscription plans. Slots only: nothing is read yet.
const PLAN_PROVIDERS: &[&str] = &["claude", "openai", "gemini"];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/usage-meter", get(meter_handler))
        .route("/usage-meter/history", get(history_handler))
        .route("/usage-meter/balance/{provider}", put(put_balance).delete(delete_balance))
}

fn fail(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn unreadable(e: anyhow::Error) -> Response {
    tracing::warn!(error = %e, "usage meter: could not read the records");
    fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not read the usage records.")
}

/// Provider and model names come from requests: redact and bound them.
fn name(s: &str) -> String {
    context::clean_name(s)
}

fn reported_by(provider: &str, local: bool) -> Source {
    if local || is_local_engine(provider) {
        Source::EngineReported
    } else {
        Source::ProviderReported
    }
}

// ---- context and speed ----------------------------------------------------

/// The newest recorded request, and the newest one that got a reply.
fn last_requests(db: &Database, sid: &str) -> anyhow::Result<(Option<context::RequestRow>, Option<context::RequestRow>)> {
    let newest = db.with_conn(|c| Ok(context::row_before(c, sid, i64::MAX)?))?;
    let mut replied = newest.clone();
    // A bounded number of failed or stopped turns is stepped over.
    for _ in 0..20 {
        match replied {
            Some(r) if !r.replied => replied = db.with_conn(|c| Ok(context::row_before(c, sid, r.user_seq)?))?,
            _ => break,
        }
    }
    Ok((newest, replied.filter(|r| r.replied)))
}

fn context_part(session: &SessionRecord, row: Option<&context::RequestRow>) -> Body {
    let (mut used, mut total) = (Value::unknown(TOKENS), Value::unknown(TOKENS));
    let (mut provider, mut model) = (name(&session.provider), name(&session.model_id));
    if let Some(r) = row {
        provider = r.provider.clone();
        model = r.model_asked.clone();
        let at = &r.created_at;
        used = match r.input_tokens {
            Some(n) if n > 0 => Value::exact(n as f64, reported_by(&r.provider, false), at, TOKENS),
            _ if !r.unreadable && !r.parts.is_empty() => {
                let n: u64 = r.parts.iter().map(|p| p.est_tokens).sum();
                Value::estimated(n as f64, Source::ToolEstimate, at, TOKENS)
            }
            _ => Value::unknown(TOKENS),
        };
        if r.context_limit > 0 {
            total = if r.limit_stated {
                Value::exact(r.context_limit as f64, Source::OwnerEntered, at, TOKENS)
            } else {
                // The request named no window, so TOOL assumed one.
                Value::estimated(r.context_limit as f64, Source::ToolEstimate, at, TOKENS)
            };
        }
    }
    let percent = match (used.value, total.value) {
        (Some(u), Some(t)) if t > 0.0 => {
            let at = used.measured_at.clone().unwrap_or_default();
            let p = (u / t * 1000.0).round() / 10.0;
            if used.kind == Kind::Exact && total.kind == Kind::Exact {
                Value::exact(p, Source::ToolEstimate, &at, PERCENT)
            } else {
                Value::estimated(p, Source::ToolEstimate, &at, PERCENT)
            }
        }
        _ => Value::unknown(PERCENT),
    };
    json!({
        "provider": provider,
        "model": model,
        // True: the model of the chat's last recorded request, which may not
        // be the one picked for the next. False: the chat's starting model.
        "model_is_last_request": row.is_some(),
        "used": used,
        "total": total,
        "percent": percent,
    })
}

/// Exact only when the provider reported this reply's token counts.
fn speed(db: &Database, sid: &str, replied: Option<&context::RequestRow>) -> anyhow::Result<Value> {
    let record = db.with_conn(|c| store::reply_record(c, sid, replied.map(|r| r.created_at.as_str())))?;
    let Some(rec) = record else { return Ok(Value::unknown(TOKENS_PER_SECOND)) };
    if rec.output_tokens <= 0 || rec.tok_per_sec <= 0.0 {
        return Ok(Value::unknown(TOKENS_PER_SECOND));
    }
    let reported = replied.is_some_and(|r| r.input_tokens == Some(rec.input_tokens) && r.provider == name(&rec.provider));
    Ok(if reported {
        let source = reported_by(&rec.provider, rec.residency == "Local");
        Value::exact(rec.tok_per_sec, source, &rec.created_at, TOKENS_PER_SECOND)
    } else {
        Value::estimated(rec.tok_per_sec, Source::ToolEstimate, &rec.created_at, TOKENS_PER_SECOND)
    })
}

// ---- money ----------------------------------------------------------------

fn money(v: f64) -> f64 {
    (v * 1e9).round() / 1e9
}

/// One provider's line. `spent` is `None` for a local model: no cost.
struct Line {
    provider: String,
    spent: Option<Value>,
    reserved: Value,
    unconfirmed: Value,
}

impl Line {
    fn json(&self) -> Body {
        match &self.spent {
            None => json!({ "provider": self.provider, "no_cost": true }),
            Some(spent) => json!({
                "provider": self.provider,
                "no_cost": false,
                "spent": spent,
                "reserved": self.reserved,
                "unconfirmed": self.unconfirmed,
            }),
        }
    }
}

fn ledger_line(t: &Totals, now: &str) -> Line {
    let at = if t.latest.is_empty() { now } else { t.latest.as_str() };
    let spent = (t.paid_rows > 0).then(|| {
        let v = money(t.settled_usd);
        let spent = if t.rough > 0 {
            Value::estimated(v, Source::SpendLedger, at, USD)
        } else {
            Value::exact(v, Source::SpendLedger, at, USD)
        };
        // A call with no confirmed cost may have been billed.
        if t.unconfirmed > 0 {
            spent.or_more()
        } else {
            spent
        }
    });
    // Held amounts are upper bounds, never measured costs.
    let held = |n: i64, usd: f64| {
        if n > 0 {
            Value::estimated(money(usd), Source::SpendLedger, at, USD)
        } else {
            Value::exact(0.0, Source::SpendLedger, at, USD)
        }
    };
    Line {
        provider: name(&t.provider),
        spent,
        reserved: held(t.reserved, t.reserved_usd),
        unconfirmed: held(t.unconfirmed, t.unconfirmed_usd),
    }
}

/// Totals across the paid lines; `when_empty` is used when there are none.
fn period(lines: Vec<Line>, when_empty: Value) -> Body {
    let total = |f: fn(&Line) -> Option<&Value>| {
        let parts: Vec<Value> = lines.iter().filter(|l| l.spent.is_some()).filter_map(|l| f(l).cloned()).collect();
        if parts.is_empty() {
            when_empty.clone()
        } else {
            Value::sum(&parts, USD)
        }
    };
    json!({
        "no_cost": !lines.is_empty() && lines.iter().all(|l| l.spent.is_none()),
        "spent": total(|l| l.spent.as_ref()),
        "reserved": total(|l| Some(&l.reserved)),
        "unconfirmed": total(|l| Some(&l.unconfirmed)),
        "providers": lines.iter().map(Line::json).collect::<Vec<_>>(),
    })
}

fn ledger_period(totals: &[Totals], now: &str) -> Body {
    let lines = totals.iter().map(|t| ledger_line(t, now)).collect();
    period(lines, Value::exact(0.0, Source::SpendLedger, now, USD))
}

/// This chat, from its saved replies. A call that saved no reply (failed or
/// stopped) is not tied to a chat, so every figure is "at least".
fn chat_period(db: &Database, sid: &str) -> anyhow::Result<Body> {
    let totals = db.with_conn(|c| store::chat_totals(c, sid))?;
    let lines = totals
        .iter()
        .map(|t| {
            let source = if t.paid > 0 && t.from_table == t.paid {
                Source::PriceTable
            } else if t.paid > 0 && t.billed == t.paid {
                Source::ProviderReported
            } else {
                Source::ToolEstimate
            };
            let spent = (t.paid + t.missing > 0).then(|| {
                if t.paid > 0 {
                    Value::estimated(money(t.paid_usd), source, &t.latest, USD).or_more()
                } else {
                    Value::unknown(USD)
                }
            });
            Line { provider: name(&t.provider), spent, reserved: Value::unknown(USD), unconfirmed: Value::unknown(USD) }
        })
        .collect();
    Ok(period(lines, Value::unknown(USD)))
}

// ---- balances and plans ---------------------------------------------------

fn balance_rows<Z: TimeZone>(db: &Database, zone: &Z, now: DateTime<Utc>) -> anyhow::Result<Vec<Body>> {
    let entered = db.with_conn(store::balances)?;
    let at = now.to_rfc3339();
    let until = stamp(now + chrono::Duration::days(1));
    PAID_PROVIDERS
        .iter()
        .map(|p| {
            let mut row = json!({ "provider": p, "reported": Value::unknown(USD) });
            let Some(b) = entered.iter().find(|b| b.provider == *p) else {
                row["entered"] = Body::Null;
                row["remaining"] = json!(Value::unknown(USD));
                return Ok(row);
            };
            row["entered"] = json!({
                "amount": Value::exact(b.amount, Source::OwnerEntered, &b.entered_at, &b.currency),
                "date": b.as_of,
            });
            let mut remaining = Value::unknown(&b.currency);
            let note = if b.currency != USD {
                Some(format!("Spending is recorded in US dollars, so it is not taken from a balance in {}.", b.currency))
            } else {
                let from = stamp(day_start(zone, NaiveDate::parse_from_str(&b.as_of, "%Y-%m-%d")?));
                let totals = db.with_conn(|c| store::between(c, &from, &until))?;
                let mine = totals.into_iter().find(|t| t.provider == *p).unwrap_or_default();
                let left = money(b.amount - mine.settled_usd);
                if left < 0.0 {
                    row["used_more_than_entered"] = json!(true);
                    Some("More was used than the balance you entered. Enter the current balance.".to_string())
                } else {
                    remaining = Value::estimated(left, Source::ToolEstimate, &at, USD);
                    (mine.reserved + mine.unconfirmed > 0)
                        .then(|| "Calls without a confirmed cost are not taken off, so less may be left.".to_string())
                }
            };
            row["remaining"] = json!(remaining);
            if let Some(n) = note {
                row["note"] = json!(n);
            }
            Ok(row)
        })
        .collect()
}

fn plan_slots() -> Vec<Body> {
    PLAN_PROVIDERS
        .iter()
        .map(|p| json!({ "provider": p, "used": Value::unknown(PERCENT), "resets_at": Value::unknown(TIME) }))
        .collect()
}

// ---- the answers ----------------------------------------------------------

/// The database is taken for one read at a time, never for the whole answer.
pub fn meter<Z: TimeZone>(db: &Database, session: &SessionRecord, zone: &Z, now: DateTime<Utc>) -> anyhow::Result<Body> {
    let sid = session.id.as_str();
    let at = now.to_rfc3339();
    let (newest, replied) = last_requests(db, sid)?;
    let today = now.with_timezone(zone).date_naive();
    let from = stamp(day_start(zone, today));
    let to = stamp(day_start(zone, today.succ_opt().unwrap_or(today)));
    let chat = chat_period(db, sid)?;
    let today_totals = db.with_conn(|c| store::between(c, &from, &to))?;
    let mut today_json = ledger_period(&today_totals, &at);
    today_json["date"] = json!(today.to_string());
    let all = db.with_conn(store::all_time)?;
    let mut all_json = ledger_period(&all, &at);
    all_json["since"] = json!(db.with_conn(store::ledger_began)?);
    Ok(json!({
        "session_id": sid,
        "generated_at": at,
        "context": context_part(session, newest.as_ref()),
        "speed": { "last_reply": speed(db, sid, replied.as_ref())? },
        "money": { "currency": USD, "chat": chat, "today": today_json, "all_time": all_json },
        "balances": balance_rows(db, zone, now)?,
        "plans": plan_slots(),
    }))
}

/// Spend per local day and provider over the last `days` days (at most 400).
pub fn history<Z: TimeZone>(db: &Database, zone: &Z, now: DateTime<Utc>, days: i64) -> anyhow::Result<Body> {
    let days = days.clamp(1, HISTORY_MAX_DAYS);
    let today = now.with_timezone(zone).date_naive();
    let first = today - chrono::Duration::days(days - 1);
    let mut lines: BTreeMap<(NaiveDate, String), Totals> = BTreeMap::new();
    db.with_conn(|c| {
        store::history_rows(c, &stamp(day_start(zone, first)), |r| {
            let Ok(t) = DateTime::parse_from_rfc3339(&r.created_at) else { return };
            let day = t.with_timezone(zone).date_naive();
            if day > today {
                return;
            }
            let line = lines.entry((day, r.provider)).or_default();
            line.paid_rows += 1;
            match r.status.as_str() {
                "settled" => {
                    line.settled_usd += r.actual_usd.unwrap_or(r.reserved_usd);
                    line.rough += i64::from(r.rough);
                }
                "reserved" => {
                    line.reserved += 1;
                    line.reserved_usd += r.reserved_usd;
                }
                _ => {
                    line.unconfirmed += 1;
                    line.unconfirmed_usd += r.reserved_usd;
                }
            }
            if r.created_at > line.latest {
                line.latest = r.created_at;
            }
        })
    })?;
    let at = now.to_rfc3339();
    let rows: Vec<Body> = lines
        .into_iter()
        .map(|((day, provider), mut t)| {
            t.provider = provider;
            let mut row = ledger_line(&t, &at).json();
            row["date"] = json!(day.to_string());
            row
        })
        .collect();
    Ok(json!({ "from": first.to_string(), "to": today.to_string(), "currency": USD, "rows": rows }))
}

#[derive(Deserialize)]
struct MeterQuery {
    session: String,
}

/// Reading and summing run away from the async workers.
async fn blocking(f: impl FnOnce() -> anyhow::Result<Body> + Send + 'static) -> Response {
    match tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(e.into())) {
        Ok(v) => Json(v).into_response(),
        Err(e) => unreadable(e),
    }
}

async fn meter_handler(_owner: OwnerOnly, State(state): State<AppState>, Query(q): Query<MeterQuery>) -> Response {
    let session = match state.db.get_session(&q.session) {
        Ok(Some(s)) => s,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "Session not found"),
        Err(e) => return unreadable(e),
    };
    let db = state.db.clone();
    blocking(move || meter(&db, &session, &Local, Utc::now())).await
}

#[derive(Deserialize)]
struct HistoryQuery {
    days: Option<i64>,
}

async fn history_handler(_owner: OwnerOnly, State(state): State<AppState>, Query(q): Query<HistoryQuery>) -> Response {
    let db = state.db.clone();
    blocking(move || history(&db, &Local, Utc::now(), q.days.unwrap_or(30))).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BalanceBody {
    amount: f64,
    currency: String,
    date: String,
}

fn checked(provider: &str, body: BalanceBody, today: NaiveDate) -> Result<store::Balance, &'static str> {
    if !PAID_PROVIDERS.contains(&provider) {
        return Err("That is not a paid provider TOOL knows.");
    }
    if !(body.amount.is_finite() && (0.0..=MAX_AMOUNT).contains(&body.amount)) {
        return Err("The amount must be a number from 0 upward.");
    }
    if body.currency.len() != 3 || !body.currency.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err("The currency is three capital letters, such as USD or EUR.");
    }
    let date = NaiveDate::parse_from_str(&body.date, "%Y-%m-%d").map_err(|_| "The date looks like 2026-12-31.")?;
    if date > today {
        return Err("The date cannot be in the future.");
    }
    Ok(store::Balance {
        provider: provider.into(),
        amount: body.amount,
        currency: body.currency,
        as_of: date.to_string(),
        entered_at: Utc::now().to_rfc3339(),
    })
}

async fn put_balance(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Json(body): Json<BalanceBody>,
) -> Response {
    let balance = match checked(&provider, body, Local::now().date_naive()) {
        Ok(b) => b,
        Err(why) => return fail(StatusCode::BAD_REQUEST, why),
    };
    match state.db.with_conn(|c| store::set_balance(c, &balance)) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => unreadable(e),
    }
}

async fn delete_balance(_owner: OwnerOnly, State(state): State<AppState>, Path(provider): Path<String>) -> Response {
    match state.db.with_conn(|c| store::delete_balance(c, &provider)) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => unreadable(e),
    }
}
