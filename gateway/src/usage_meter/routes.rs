//! Owner-only routes. `meter` and `history` take the clock and the time zone
//! as arguments; the handlers pass this computer's.

use super::store::{self, day_start, stamp, Chat, Reply, Totals};
use super::sums::{self, Cache};
use super::window::{catalogue_window, engine_window, Windows};
use super::{Kind, Source, Value, PERCENT, TIME, TOKENS, TOKENS_PER_SECOND, USD};
use crate::api::AppState;
use crate::context_view::store as context;
use crate::model_picker::gather::Engines;
use crate::principal::OwnerOnly;
use crate::providers::is_local_engine;
use crate::spend::{prices, PAID_PROVIDERS};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, put},
    Extension, Json, Router,
};
use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Utc};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value as Body};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;

pub const HISTORY_MAX_DAYS: i64 = 400;
const MAX_AMOUNT: f64 = 1e12;
/// Providers that have subscription plans. Slots only: nothing is read yet.
const PLAN_PROVIDERS: &[&str] = &["claude", "openai", "gemini"];

pub fn routes() -> Router<AppState> {
    routes_with(Engines::default())
}

/// The kept ledger sums, one for this router's database.
type Shared = Arc<Mutex<Cache>>;

/// Meter reads that may run or wait on a blocking thread at once. The rest
/// wait without holding one.
const READS_AT_ONCE: usize = 4;
type Turns = Arc<Semaphore>;

/// `routes` asking these engines for their windows.
pub fn routes_with(engines: Engines) -> Router<AppState> {
    routes_sharing(engines, Shared::default(), Arc::new(Semaphore::new(READS_AT_ONCE)))
}

/// `routes_with` on sums and turns the caller can also see.
pub fn routes_sharing(engines: Engines, shared: Shared, turns: Turns) -> Router<AppState> {
    Router::new()
        .route("/usage-meter", get(meter_handler))
        .route("/usage-meter/history", get(history_handler))
        .route("/usage-meter/balance/{provider}", put(put_balance).delete(delete_balance))
        .layer(Extension(engines))
        .layer(Extension(shared))
        .layer(Extension(turns))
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

/// The chat's last finished reply: what was recorded for its request, and
/// what was saved for the reply.
pub struct Finished {
    row: context::RequestRow,
    record: Reply,
}

/// A failed or stopped request has no saved reply and is stepped over (a
/// bounded number of them).
pub fn last_finished(conn: &Connection, sid: &str) -> anyhow::Result<Option<Finished>> {
    // The context view records no more after its limit, so the newest row it
    // has is then not the last request.
    if context::row_count(conn, sid)? >= context::MAX_ROWS_PER_SESSION {
        return Ok(None);
    }
    let mut next = context::row_before(conn, sid, i64::MAX)?;
    for _ in 0..20 {
        let Some(row) = next else { break };
        if row.replied {
            let record = store::reply_record(conn, sid, &row.created_at)?.filter(|rec| {
                // The record saved for this very reply, not a later side question.
                let soon = DateTime::parse_from_rfc3339(&rec.created_at)
                    .ok()
                    .zip(DateTime::parse_from_rfc3339(&row.created_at).ok())
                    .is_some_and(|(a, b)| a - b < chrono::Duration::seconds(60));
                soon && name(&rec.provider) == row.provider && row.input_tokens.is_none_or(|n| n == rec.input_tokens)
            });
            if let Some(record) = record {
                return Ok(Some(Finished { row, record }));
            }
        }
        next = context::row_before(conn, sid, row.user_seq)?;
    }
    Ok(None)
}

/// `used` is what the next request carries from the last one: its input and
/// its reply.
fn context_part(chat: &Chat, last: Option<&Finished>, windows: Windows) -> Body {
    let (mut used, mut total) = (Value::unknown(TOKENS), Value::unknown(TOKENS));
    let (mut provider, mut model) = (name(&chat.provider), name(&chat.model_id));
    if let Some(Finished { row, record }) = last {
        provider = row.provider.clone();
        model = row.model_asked.clone();
        let at = &row.created_at;
        let reply = record.output_tokens.max(0);
        used = match row.input_tokens {
            Some(n) if n > 0 => Value::exact((n + reply) as f64, reported_by(&row.provider, false), at, TOKENS),
            _ if !row.unreadable && !row.parts.is_empty() => {
                let sent: u64 = row.parts.iter().map(|p| p.est_tokens).sum();
                Value::estimated(sent as f64 + reply as f64, Source::ToolEstimate, at, TOKENS)
            }
            _ => Value::unknown(TOKENS),
        };
        // The engine's own window is what is enforced; then what the request
        // named; then the catalogue. A window TOOL merely assumed is not one.
        let stated = (row.limit_stated && row.context_limit > 0)
            .then(|| Value::exact(row.context_limit as f64, Source::OwnerEntered, at, TOKENS));
        total = windows.engine.or(stated).or(windows.catalogue).unwrap_or_else(|| Value::unknown(TOKENS));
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
        // True: the model of the chat's last finished reply, which may not be
        // the one picked for the next. False: the chat's starting model.
        "model_is_last_request": last.is_some(),
        "used": used,
        "total": total,
        "percent": percent,
    })
}

/// Exact only when the provider reported this reply's token counts.
fn speed(last: Option<&Finished>) -> Value {
    let Some(Finished { row, record: rec }) = last else { return Value::unknown(TOKENS_PER_SECOND) };
    if rec.output_tokens <= 0 || rec.tok_per_sec <= 0.0 {
        return Value::unknown(TOKENS_PER_SECOND);
    }
    if row.input_tokens.is_some() {
        let source = reported_by(&rec.provider, rec.residency == "Local");
        Value::exact(rec.tok_per_sec, source, &rec.created_at, TOKENS_PER_SECOND)
    } else {
        Value::estimated(rec.tok_per_sec, Source::ToolEstimate, &rec.created_at, TOKENS_PER_SECOND)
    }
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
    /// How many calls are unconfirmed; `None` where that is not known.
    unconfirmed_calls: Option<i64>,
}

impl Line {
    fn json(&self) -> Body {
        match &self.spent {
            None => json!({ "provider": self.provider, "no_cost": true, "unconfirmed_calls": self.unconfirmed_calls }),
            Some(spent) => json!({
                "provider": self.provider,
                "no_cost": false,
                "spent": spent,
                "reserved": self.reserved,
                "unconfirmed": self.unconfirmed,
                "unconfirmed_calls": self.unconfirmed_calls,
            }),
        }
    }
}

fn ledger_line(t: &Totals, now: &str) -> Line {
    let at = if t.latest.is_empty() { now } else { t.latest.as_str() };
    let spent = (t.paid_rows > 0).then(|| {
        let v = money(t.settled_usd);
        // A rough figure may be above or below the real one, so it is never
        // called "at least".
        let spent = if t.rough > 0 {
            Value::estimated(v, Source::SpendLedger, at, USD).may_be_less()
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
            Value::estimated(money(usd), Source::SpendLedger, at, USD).may_be_less()
        } else {
            Value::exact(0.0, Source::SpendLedger, at, USD)
        }
    };
    Line {
        provider: name(&t.provider),
        spent,
        reserved: held(t.reserved, t.reserved_usd),
        // With one price unknown the sum is neither a lower nor an upper limit.
        unconfirmed: if t.unpriced > 0 {
            Value::unknown(USD)
        } else {
            held(t.unconfirmed, t.unconfirmed_usd)
        },
        unconfirmed_calls: Some(t.unconfirmed),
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
    // One provider's unknown unconfirmed amount leaves the total unknown.
    let unconfirmed = if lines.iter().any(|l| l.spent.is_some() && l.unconfirmed.value.is_none()) {
        Value::unknown(USD)
    } else {
        total(|l| Some(&l.unconfirmed))
    };
    json!({
        "no_cost": !lines.is_empty() && lines.iter().all(|l| l.spent.is_none()),
        "spent": total(|l| l.spent.as_ref()),
        "reserved": total(|l| Some(&l.reserved)),
        "unconfirmed": unconfirmed,
        "unconfirmed_calls": lines.iter().map(|l| l.unconfirmed_calls).sum::<Option<i64>>(),
        "providers": lines.iter().map(Line::json).collect::<Vec<_>>(),
    })
}

fn ledger_period(totals: &[Totals], now: &str) -> Body {
    let lines = totals.iter().map(|t| ledger_line(t, now)).collect();
    period(lines, Value::exact(0.0, Source::SpendLedger, now, USD))
}

/// Whether replies priced by the price table for this model may have been
/// priced above what was really billed.
fn may_overprice(conn: &Connection, provider: &str, model: &str, now: DateTime<Utc>) -> anyhow::Result<bool> {
    Ok(match prices::lookup(conn, provider, model, now)? {
        Ok(row) => {
            row.cache_read_per_m.is_none()
                || ["upper bound", "(entered by ", "may not be billed"].iter().any(|w| row.source.contains(w))
        }
        Err(_) => true,
    })
}

const EITHER_WAY: &str =
    "Some calls are estimates and at least one isn't included, so the real amount can be lower or higher.";

/// This chat, from its saved replies. A call that saved no reply (failed or
/// stopped) is not tied to a chat, so a figure is "at least" unless a price
/// behind it may be too high.
fn chat_period(conn: &Connection, sid: &str, now: DateTime<Utc>) -> anyhow::Result<Body> {
    #[derive(Default)]
    struct Sum {
        usd: f64,
        paid: i64,
        missing: i64,
        from_table: i64,
        billed: i64,
        over: bool,
        latest: String,
    }
    let mut by_provider: BTreeMap<String, Option<Sum>> = BTreeMap::new();
    for t in store::chat_totals(conn, sid)? {
        let entry = by_provider.entry(t.provider.clone()).or_default();
        if t.paid + t.missing == 0 {
            continue; // local: no cost
        }
        let sum = entry.get_or_insert_with(Sum::default);
        sum.usd += t.paid_usd;
        sum.paid += t.paid;
        sum.missing += t.missing;
        sum.from_table += t.from_table;
        sum.billed += t.billed;
        sum.over |= t.paid > t.from_table + t.billed
            || (t.from_table > 0 && may_overprice(conn, &t.provider, &t.model_id, now)?);
        if t.latest > sum.latest {
            sum.latest = t.latest;
        }
    }
    let sums = || by_provider.values().flatten();
    // A total that "may be less" must not be read as a limit while a call is
    // left out of it.
    let either_way = sums().any(|s| s.over) && sums().any(|s| s.missing > 0);
    let lines: Vec<Line> = by_provider
        .into_iter()
        .map(|(provider, sum)| {
            let spent = sum.map(|s| {
                let source = if s.paid > 0 && s.from_table == s.paid {
                    Source::PriceTable
                } else if s.paid > 0 && s.billed == s.paid {
                    Source::ProviderReported
                } else {
                    Source::ToolEstimate
                };
                if s.paid == 0 {
                    return Value::unknown(USD);
                }
                let v = Value::estimated(money(s.usd), source, &s.latest, USD);
                if s.over {
                    v.may_be_less()
                } else {
                    v.or_more()
                }
            });
            // A chat's replies don't say which calls are unconfirmed.
            let unconfirmed_calls = spent.is_none().then_some(0);
            let (reserved, unconfirmed) = (Value::unknown(USD), Value::unknown(USD));
            Line { provider: name(&provider), spent, reserved, unconfirmed, unconfirmed_calls }
        })
        .collect();
    let no_replies = lines.is_empty();
    let mut body = period(lines, Value::unknown(USD));
    if no_replies {
        body["unconfirmed_calls"] = Body::Null;
    }
    if either_way {
        body["note"] = json!(EITHER_WAY);
    }
    Ok(body)
}

// ---- balances and plans ---------------------------------------------------

/// A balance typed for the day it was typed counts spend from that moment on;
/// one for an earlier day, from the start of that day.
fn spent_since<Z: TimeZone>(zone: &Z, b: &store::Balance) -> anyhow::Result<String> {
    let date = NaiveDate::parse_from_str(&b.as_of, "%Y-%m-%d")?;
    let entered = DateTime::parse_from_rfc3339(&b.entered_at)?.with_timezone(&Utc);
    Ok(if entered.with_timezone(zone).date_naive() == date {
        b.entered_at.clone()
    } else {
        stamp(day_start(zone, date))
    })
}

fn balance_rows<Z: TimeZone>(
    conn: &Connection,
    cache: &mut Cache,
    zone: &Z,
    now: DateTime<Utc>,
) -> anyhow::Result<Vec<Body>> {
    let entered = store::balances(conn)?;
    let at = now.to_rfc3339();
    let until = stamp(now + chrono::Duration::days(1));
    // One read per distinct starting point, not per balance.
    let mut reads: HashMap<String, Vec<Totals>> = HashMap::new();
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
            } else if let Some(doubt) = match b.ledger_rowid {
                Some(rowid) => cache.clock_doubt(conn, rowid, &b.entered_at, &until)?,
                None => None,
            } {
                Some(format!("A call was recorded with {doubt}, so the remaining amount isn't certain. Enter the balance again."))
            } else {
                let from = spent_since(zone, b)?;
                if !reads.contains_key(&from) {
                    let totals = cache.between(conn, &from, &until)?;
                    reads.insert(from.clone(), totals);
                }
                let mine = reads[&from].iter().find(|t| t.provider == *p).cloned().unwrap_or_default();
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

/// The clock the meter reads by, passed in so tests can set it.
pub struct Clock<Z> {
    pub zone: Z,
    pub now: DateTime<Utc>,
    /// When this gateway started.
    pub started: DateTime<Utc>,
}

/// Everything in one answer is read in one transaction of `conn`, the meter's
/// own read-only connection, so the figures fit together. `after_sums` runs
/// between the money sums and the chat's records (tests write there).
/// `windows` is asked for what is known about the last reply's model, after
/// the transaction has ended: asking an engine takes a while.
pub fn meter<Z: TimeZone>(
    conn: &Connection,
    shared: &Mutex<Cache>,
    chat: &Chat,
    clock: &Clock<Z>,
    after_sums: impl FnOnce(),
    windows: impl FnOnce(&Finished) -> Windows,
) -> anyhow::Result<Body> {
    let Clock { zone, now, started } = clock;
    let now = *now;
    let sid = chat.id.as_str();
    let at = now.to_rfc3339();
    // Locked before the transaction's first read: the kept sums are then never
    // newer than what it sees.
    let mut cache = sums::lock(shared);
    let tx = conn.unchecked_transaction()?;
    cache.refresh(&tx, &stamp(*started))?;
    let today = now.with_timezone(zone).date_naive();
    let from = stamp(day_start(zone, today));
    let to = stamp(day_start(zone, today.succ_opt().unwrap_or(today)));
    let mut today_json = ledger_period(&cache.between(&tx, &from, &to)?, &at);
    today_json["date"] = json!(today.to_string());
    let mut all_json = ledger_period(&cache.all(), &at);
    all_json["since"] = json!(store::ledger_began(&tx)?);
    let balances = balance_rows(&tx, &mut cache, zone, now)?;
    drop(cache);
    after_sums();
    let last = last_finished(&tx, sid)?;
    let chat_money = chat_period(&tx, sid, now)?;
    drop(tx);
    let windows = last.as_ref().map(windows).unwrap_or_default();
    Ok(json!({
        "session_id": sid,
        "generated_at": at,
        "context": context_part(chat, last.as_ref(), windows),
        "speed": { "last_reply": speed(last.as_ref()) },
        "money": { "currency": USD, "chat": chat_money, "today": today_json, "all_time": all_json },
        "balances": balances,
        "plans": plan_slots(),
    }))
}

/// Spend per local day and provider over the last `days` days (at most 400).
/// Days with no paid call have no row.
pub fn history<Z: TimeZone>(
    conn: &Connection,
    shared: &Mutex<Cache>,
    clock: &Clock<Z>,
    days: i64,
) -> anyhow::Result<Body> {
    let Clock { zone, now, started } = clock;
    let now = *now;
    let days = days.clamp(1, HISTORY_MAX_DAYS);
    let today = now.with_timezone(zone).date_naive();
    let first = today - chrono::Duration::days(days - 1);
    let at = now.to_rfc3339();
    let mut cache = sums::lock(shared);
    let tx = conn.unchecked_transaction()?;
    cache.refresh(&tx, &stamp(*started))?;
    let mut rows: Vec<Body> = Vec::new();
    let mut day = first;
    let mut from = day_start(zone, day);
    while day <= today {
        let Some(next) = day.succ_opt() else { break };
        let to = day_start(zone, next);
        for t in cache.between(&tx, &stamp(from), &stamp(to))? {
            if t.paid_rows > 0 {
                let mut row = ledger_line(&t, &at).json();
                row["date"] = json!(day.to_string());
                rows.push(row);
            }
        }
        (day, from) = (next, to);
    }
    Ok(json!({ "from": first.to_string(), "to": today.to_string(), "currency": USD, "rows": rows }))
}

/// Compare the kept sums with a full read now and then, away from the answer.
/// Takes the sums' lock, so only call it from a blocking thread.
fn check_later(shared: &Shared, path: PathBuf) {
    if !sums::lock(shared).check_due(sums::CHECK_EVERY) {
        return;
    }
    let shared = shared.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(e) = sums::check(&shared, &path) {
            tracing::warn!(error = %e, "usage meter: the kept sums could not be checked");
        }
    });
}

#[derive(Deserialize)]
struct MeterQuery {
    session: String,
}

fn this_computer() -> Clock<Local> {
    Clock { zone: Local, now: Utc::now(), started: store::started() }
}

/// Reading and summing run away from the async workers, a few at a time.
async fn blocking(turns: Turns, f: impl FnOnce() -> anyhow::Result<Option<Body>> + Send + 'static) -> Response {
    let Ok(turn) = turns.acquire_owned().await else {
        return unreadable(anyhow::anyhow!("the meter is shutting down"));
    };
    // The turn goes with the thread, also if the request is given up.
    let read = tokio::task::spawn_blocking(move || {
        let _turn = turn;
        f()
    });
    match read.await.unwrap_or_else(|e| Err(e.into())) {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => fail(StatusCode::NOT_FOUND, "Session not found"),
        Err(e) => unreadable(e),
    }
}

async fn meter_handler(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Extension(engines): Extension<Engines>,
    Extension(shared): Extension<Shared>,
    Extension(turns): Extension<Turns>,
    Query(q): Query<MeterQuery>,
) -> Response {
    let path: PathBuf = state.config.db_path.clone();
    let pricing = state.pricing.clone();
    let runtime = tokio::runtime::Handle::current();
    let data = state.config.data_dir.clone();
    blocking(turns, move || {
        check_later(&shared, path.clone());
        let conn = store::open_read(&path)?;
        let Some(chat) = store::chat(&conn, &q.session)? else { return Ok(None) };
        let answer = meter(&conn, &shared, &chat, &this_computer(), || {}, |last| {
            let (row, local) = (&last.row, last.record.residency == "Local");
            let engine = local
                .then(|| runtime.block_on(engine_window(&engines, &row.provider, &row.model_asked)))
                .flatten()
                .map(|n| Value::estimated(n as f64, Source::EngineReported, &Utc::now().to_rfc3339(), TOKENS));
            let catalogue = catalogue_window(&pricing, &row.provider, &row.model_asked, &row.created_at);
            Windows { engine, catalogue }
        })?;
        Ok(Some(crate::plan_usage::filled(answer, &data, Utc::now())))
    })
    .await
}

#[derive(Deserialize)]
struct HistoryQuery {
    days: Option<i64>,
}

async fn history_handler(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Extension(shared): Extension<Shared>,
    Extension(turns): Extension<Turns>,
    Query(q): Query<HistoryQuery>,
) -> Response {
    let path = state.config.db_path.clone();
    blocking(turns, move || {
        check_later(&shared, path.clone());
        history(&store::open_read(&path)?, &shared, &this_computer(), q.days.unwrap_or(30)).map(Some)
    })
    .await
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
    if date.year() < 2000 {
        return Err("The date is from the year 2000 on.");
    }
    if date > today {
        return Err("The date cannot be in the future.");
    }
    Ok(store::Balance {
        ledger_rowid: None,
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
