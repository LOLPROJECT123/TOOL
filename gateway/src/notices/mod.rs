//! Notices for "Needs you" (#48): failed chat replies, a low balance, a
//! reached spending cap and reminders of scheduled tasks (#140). They are
//! worked out when read, from what is already
//! stored: there is no background job, and no provider is ever asked. A notice
//! is shown and can be put away; it cannot be answered or approved.
//!
//! The two tables hold the owner's low-balance limits and which notices were
//! put away: ids, times, amounts and the balance adapters' fixed labels only.
//! See `docs/notices.md`.

pub mod routes;
#[cfg(test)]
mod tests;

pub use routes::routes;

use crate::api::AppState;
use crate::balances::{self, Amount, Latest, Provider};
use crate::context_view::store::clean_name;
use crate::db::Database;
use crate::failure_mining::chat_turns::{NOT_SAVED, OLDER_GONE, RECORDS_OFF};
use crate::scheduled::{MAX_HISTORY_LIMIT, REMINDER, REMINDER_EVENT, REMINDER_LATE};
use crate::spend::month_cap;
use crate::trace_log::store::{self as trace_store, Recorder, CHAT_ROWS, MAX_SPANS};
use chrono::{DateTime, Datelike, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Failed replies of this long ago and less are counted.
const WINDOW_HOURS: i64 = 24;
/// Most failed replies counted; past it the count says "at least".
const MAX_FAILURES: usize = 1000;
const CHAT_KEY: &str = "chat-failures";
/// The adapter's label for what is left of one OpenRouter key's own limit. It
/// is judged on its own; the other amounts of a currency are pools that can
/// stand in for each other.
const KEY_LIMIT: &str = "left on this key's limit";

/// What could not be read, as fixed words.
const UNREAD_CHATS: &str = "chats";
const UNREAD_CAPS: &str = "caps";
const UNREAD_REMINDERS: &str = "reminders";

/// Before the task's id in the key of its notice.
const REMINDER_KEY: &str = "reminder.";

/// Called from `Database::migrate`.
pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS notice_low_limits (
            provider TEXT NOT NULL,
            currency TEXT NOT NULL,
            amount TEXT NOT NULL,
            PRIMARY KEY (provider, currency)
        );
        CREATE TABLE IF NOT EXISTS notice_put_away (
            notice_key TEXT PRIMARY KEY,
            event TEXT NOT NULL
        );",
    )
}

/// One amount of a low balance, as the provider gave it.
#[derive(Debug, Clone, Serialize)]
pub struct Part {
    pub label: String,
    pub amount: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum What {
    /// The newest reminder of one scheduled task.
    Reminder {
        title: String,
        due: String,
        late: bool,
        /// Older ones of this task that were not put away.
        earlier: i64,
        /// Only so many are kept, so there may have been more.
        at_least: bool,
        /// For a task that waits for an event: which one. `due` is then when
        /// it first happened.
        #[serde(skip_serializing_if = "Option::is_none")]
        happened: Option<String>,
        /// How many times it happened since `due`.
        #[serde(skip_serializing_if = "Option::is_none")]
        times: Option<i64>,
    },
    ChatFailures {
        count: usize,
        at_least: bool,
    },
    LowBalance {
        provider: &'static str,
        name: &'static str,
        /// Every pool that was looked at, never added up.
        amounts: Vec<Part>,
        currency: String,
        limit: String,
        /// `None`: when the answer was taken is not known.
        age_seconds: Option<i64>,
        old: bool,
    },
    ProviderCap {
        name: String,
        used_usd: f64,
        cap_usd: f64,
        /// `None`: the cap is used up. Else what the last call was held at,
        /// which is more than what is left.
        held_usd: Option<f64>,
    },
    BotCap {
        name: String,
        used_usd: f64,
        unconfirmed_usd: f64,
        limit_usd: f64,
        held_usd: Option<f64>,
    },
}

#[derive(Debug, Serialize)]
pub struct Notice {
    pub key: String,
    /// Which occurrence this is. Put-away holds for it, not for a newer one.
    pub event: String,
    #[serde(flatten)]
    pub what: What,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Limit {
    pub provider: &'static str,
    pub name: &'static str,
    pub currency: String,
    pub limit: String,
    /// Why this limit cannot give a notice now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub notices: Vec<Notice>,
    /// Why failed chat replies may be missing.
    pub chat_gaps: Vec<&'static str>,
    pub unread: Vec<&'static str>,
    pub limits: Vec<Limit>,
}

/// What `current` found: every notice, put away or not.
pub struct Current {
    pub notices: Vec<Notice>,
    chat_gaps: Vec<&'static str>,
    unread: Vec<&'static str>,
    limits: Vec<Limit>,
}

pub fn current(state: &AppState, now: DateTime<Utc>) -> anyhow::Result<Current> {
    let mut limits = limits(&state.db)?;
    let mut notices = Vec::new();
    let mut unread = Vec::new();
    let mut chat_gaps = Vec::new();
    match reminders(&state.db) {
        Ok(found) => notices.extend(found),
        Err(e) => {
            tracing::warn!(error = %e, "notices: the reminders could not be read");
            unread.push(UNREAD_REMINDERS);
        }
    }
    match chat_failures(&state.db, now, &mut chat_gaps) {
        Ok(found) => notices.extend(found),
        Err(e) => {
            tracing::warn!(error = %e, "notices: the timing records could not be read");
            unread.push(UNREAD_CHATS);
        }
    }
    notices.extend(low_balances(&state.db, now, &mut limits));
    let mut caps_unread = false;
    notices.extend(provider_caps(&state.db, &mut caps_unread));
    notices.extend(bot_caps(state, now, &mut caps_unread));
    if caps_unread {
        unread.push(UNREAD_CAPS);
    }
    Ok(Current {
        notices,
        chat_gaps,
        unread,
        limits,
    })
}

/// The notices the owner has not put away.
pub fn report(state: &AppState, now: DateTime<Utc>) -> anyhow::Result<Report> {
    let found = current(state, now)?;
    let away = put_away_events(&state.db)?;
    let notices = found
        .notices
        .into_iter()
        .filter(|n| !away.get(&n.key).is_some_and(|seen| still_put_away(n, seen)))
        .collect();
    Ok(Report {
        notices,
        chat_gaps: found.chat_gaps,
        unread: found.unread,
        limits: found.limits,
    })
}

/// Failures are a stream: only a later one brings the notice back. A balance,
/// and what is left of a cap, bring it back when they have fallen a lot.
fn still_put_away(notice: &Notice, seen: &str) -> bool {
    match notice.what {
        // Only that very one: the next time is a new notice.
        What::Reminder { .. } => notice.event == seen,
        What::ChatFailures { .. } => match (notice.event.parse::<i64>(), seen.parse::<i64>()) {
            (Ok(newest), Ok(seen)) => newest <= seen,
            _ => false,
        },
        What::LowBalance { .. } => balance_still_put_away(&notice.event, seen),
        What::ProviderCap { .. } | What::BotCap { .. } => cap_still_put_away(&notice.event, seen),
    }
}

/// A cap's event is what names it (the cap, for a bot also the month), then what
/// was left of it.
fn cap_event(named: impl std::fmt::Display, cap: f64, used: f64) -> String {
    format!("{named}|{:.6}", (cap - used).max(0.0))
}

fn cap_still_put_away(now: &str, seen: &str) -> bool {
    match (now.rsplit_once('|'), seen.rsplit_once('|')) {
        (Some((named, left)), Some((was, before))) => named == was && !fallen(left, before),
        _ => false,
    }
}

/// What a low-balance notice states: the limit, and each label and amount.
#[derive(Serialize, Deserialize)]
struct LowEvent {
    limit: String,
    amounts: Vec<(String, String)>,
}

fn balance_still_put_away(now: &str, seen: &str) -> bool {
    let read = |text: &str| serde_json::from_str::<LowEvent>(text).ok();
    let (Some(now), Some(seen)) = (read(now), read(seen)) else {
        return false;
    };
    now.limit == seen.limit
        && !now.amounts.iter().any(|(label, amount)| {
            seen.amounts
                .iter()
                .any(|(was, before)| was == label && fallen(amount, before))
        })
}

/// From something to half of it or less, or to nothing. What was put away at
/// nothing or below cannot fall further in a way worth saying again.
fn fallen(now: &str, before: &str) -> bool {
    let (Some(now), Some(before)) = (balances::scaled(now), balances::scaled(before)) else {
        return false;
    };
    before > 0 && now < before && (now <= 0 || now.saturating_mul(2) <= before)
}

/// The newest reminder of each scheduled task, unless the task is deleted.
/// Only the history that `scheduled` wrote is read: nothing is changed.
fn reminders(db: &Database) -> anyhow::Result<Vec<Notice>> {
    db.with_conn(|c| {
        // Scheduled tasks make their tables when they are first used.
        let used: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'scheduled_task_runs')",
            [],
            |r| r.get(0),
        )?;
        if !used {
            return Ok(Vec::new());
        }
        // One read, so that a reminder another step is rewriting is seen with
        // its event. Nothing is written: it ends when it goes out of scope.
        let c = c.unchecked_transaction()?;
        // Rows are numbered in the order they were written. `earlier` starts
        // after the one that was put away.
        let mut stmt = c.prepare(
            "SELECT t.id, t.title, r.id, r.started_at, instr(r.summary, ?2) > 0,
                (SELECT COUNT(*) FROM scheduled_task_runs o
                 WHERE o.task_id = r.task_id AND o.status = 'skipped'
                     AND (instr(o.summary, ?1) = 1 OR instr(o.summary, ?4) = 1)
                     AND o.rowid < r.rowid
                     AND o.rowid > COALESCE((SELECT s.rowid FROM notice_put_away p
                         JOIN scheduled_task_runs s ON s.id = p.event
                         WHERE p.notice_key = ?3 || r.task_id), 0))
             FROM scheduled_task_runs r JOIN scheduled_tasks t ON t.id = r.task_id
             WHERE r.rowid IN (SELECT MAX(rowid) FROM scheduled_task_runs
                 WHERE status = 'skipped' AND (instr(summary, ?1) = 1 OR instr(summary, ?4) = 1)
                 GROUP BY task_id)
             ORDER BY r.started_at DESC",
        )?;
        let mut found: Vec<Notice> = stmt
            .query_map(params![REMINDER, REMINDER_LATE, REMINDER_KEY, REMINDER_EVENT], |r| {
                Ok(Notice {
                    key: format!("{REMINDER_KEY}{}", r.get::<_, String>(0)?),
                    event: r.get(2)?,
                    what: What::Reminder {
                        title: clean_name(&r.get::<_, String>(1)?),
                        due: r.get(3)?,
                        late: r.get(4)?,
                        earlier: r.get(5)?,
                        at_least: r.get::<_, i64>(5)? >= MAX_HISTORY_LIMIT - 1,
                        happened: None,
                        times: None,
                    },
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        name_events(&c, &mut found)?;
        Ok(found)
    })
}

/// For the reminders that are of an event: which one, and how often.
fn name_events(c: &Connection, found: &mut [Notice]) -> rusqlite::Result<()> {
    // Made when the first event reminder is written.
    let used: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'scheduled_event_reminders')",
        [],
        |r| r.get(0),
    )?;
    if !used {
        return Ok(());
    }
    let mut of_run = c.prepare("SELECT event, times FROM scheduled_event_reminders WHERE run_id = ?1")?;
    for notice in found {
        let row = of_run
            .query_row(params![notice.event], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .optional()?;
        if let (Some((event, count)), What::Reminder { late, happened, times, .. }) = (row, &mut notice.what) {
            // An event is never late: a title is no mark of it.
            *late = false;
            *happened = Some(event);
            *times = Some(count);
        }
    }
    Ok(())
}

fn put_away_events(db: &Database) -> anyhow::Result<HashMap<String, String>> {
    db.with_conn(|c| {
        let mut stmt = c.prepare("SELECT notice_key, event FROM notice_put_away")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })
}

pub fn put_away(db: &Database, key: &str, event: &str) -> anyhow::Result<()> {
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO notice_put_away (notice_key, event) VALUES (?1, ?2)
             ON CONFLICT(notice_key) DO UPDATE SET event = excluded.event",
            params![key, event],
        )?;
        Ok(())
    })
}

pub fn limits(db: &Database) -> anyhow::Result<Vec<Limit>> {
    let stored: Vec<(String, String, String)> = db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT provider, currency, amount FROM notice_low_limits ORDER BY provider, currency",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })?;
    Ok(stored
        .into_iter()
        .filter_map(|(provider, currency, limit)| {
            let p = Provider::from_id(&provider)?;
            Some(Limit {
                provider: p.id(),
                name: p.name(),
                currency,
                limit,
                problem: None,
            })
        })
        .collect())
}

/// `None` removes the limit. A limit that is set anew has put nothing away.
pub fn set_limit(
    db: &Database,
    p: Provider,
    currency: &str,
    amount: Option<&str>,
) -> anyhow::Result<()> {
    db.with_conn(|c| {
        match amount {
            Some(amount) => c.execute(
                "INSERT INTO notice_low_limits (provider, currency, amount) VALUES (?1, ?2, ?3)
                 ON CONFLICT(provider, currency) DO UPDATE SET amount = excluded.amount",
                params![p.id(), currency, amount],
            )?,
            None => c.execute(
                "DELETE FROM notice_low_limits WHERE provider = ?1 AND currency = ?2",
                params![p.id(), currency],
            )?,
        };
        c.execute(
            "DELETE FROM notice_put_away WHERE notice_key IN (?1, ?2)",
            params![low_key(p, currency, ""), low_key(p, currency, ".key")],
        )?;
        Ok(())
    })
}

/// What one group of amounts says against a limit.
enum Judged {
    /// Every one is exact and below it.
    Low(Vec<Part>),
    /// One is at it or above.
    Enough,
    Unknown,
}

/// The groups of `currency` in an answer, with the end of their notice key.
/// Only an exact amount in the limit's own currency is compared.
fn judge(amounts: &[Amount], currency: &str, limit: i128) -> Vec<(&'static str, Judged)> {
    let mut out = Vec::new();
    for (suffix, key_limit) in [("", false), (".key", true)] {
        let group: Vec<&Amount> = amounts
            .iter()
            .filter(|a| a.unit == currency && (a.label == KEY_LIMIT) == key_limit)
            .collect();
        if group.is_empty() {
            continue;
        }
        let mut low = Vec::new();
        let mut enough = false;
        for a in &group {
            let value = a.value.as_deref().filter(|_| a.kind == "exact");
            match value.and_then(|v| Some((v, balances::scaled(v)?))) {
                Some((v, n)) if n < limit => low.push(Part {
                    label: a.label.clone(),
                    amount: v.to_string(),
                }),
                Some(_) => enough = true,
                None => {}
            }
        }
        let judged = if enough {
            Judged::Enough
        } else if low.len() == group.len() {
            Judged::Low(low)
        } else {
            Judged::Unknown
        };
        out.push((suffix, judged));
    }
    out
}

fn low_key(p: Provider, currency: &str, suffix: &str) -> String {
    format!("low-balance.{}.{currency}{suffix}", p.id())
}

/// Called where a balance answer is recorded: an amount back at or above the
/// limit ends the putting away, so that a later low one is shown again.
pub fn answer_recorded(c: &Connection, p: Provider, amounts: &[Amount]) -> anyhow::Result<()> {
    let limits: Vec<(String, String)> = c
        .prepare("SELECT currency, amount FROM notice_low_limits WHERE provider = ?1")?
        .query_map(params![p.id()], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (currency, limit) in limits {
        let Some(limit) = balances::scaled(&limit) else {
            continue;
        };
        for (suffix, judged) in judge(amounts, &currency, limit) {
            if matches!(judged, Judged::Enough) {
                c.execute(
                    "DELETE FROM notice_put_away WHERE notice_key = ?1",
                    params![low_key(p, &currency, suffix)],
                )?;
            }
        }
    }
    Ok(())
}

/// Called where a stored answer is forgotten (a new or removed key).
pub fn answer_forgotten(c: &Connection, p: Provider) -> anyhow::Result<()> {
    c.execute(
        "DELETE FROM notice_put_away WHERE notice_key GLOB ?1",
        params![format!("low-balance.{}.*", p.id())],
    )?;
    Ok(())
}

const STOPPED: &str = "TOOL has stopped asking for this balance";

/// The stored answer a limit is compared with and whether TOOL has stopped
/// asking for a newer one, or why there is no answer.
fn balance_of(db: &Database, provider: &str) -> Result<(Latest, bool), &'static str> {
    match balances::check_state(db, provider) {
        Err(_) => Err("The stored balance could not be read"),
        Ok((false, _)) => Err("Balance checks are off"),
        Ok((true, stopped)) => match balances::latest(db, provider) {
            Some(answer) => Ok((answer, stopped)),
            None if stopped => Err(STOPPED),
            None => Err("No balance yet"),
        },
    }
}

/// Only the stored answer is read (`balances::latest`): no provider is asked.
/// A limit that cannot give a notice says why.
fn low_balances(db: &Database, now: DateTime<Utc>, limits: &mut [Limit]) -> Vec<Notice> {
    let mut out = Vec::new();
    for limit in limits {
        let Some(p) = Provider::from_id(limit.provider) else {
            continue;
        };
        let (answer, stopped) = match balance_of(db, limit.provider) {
            Ok(found) => found,
            Err(why) => {
                limit.problem = Some(why.into());
                continue;
            }
        };
        let Some(below) = balances::scaled(&limit.limit) else {
            continue;
        };
        let age = now
            .timestamp()
            .checked_sub(answer.measured_at)
            .filter(|s| *s >= 0);
        let groups = judge(&answer.amounts, &limit.currency, below);
        if stopped {
            limit.problem = Some(STOPPED.into());
        } else if groups.is_empty() || groups.iter().any(|(_, j)| matches!(j, Judged::Unknown)) {
            limit.problem = Some(format!(
                "No exact {} amount in the last answer",
                limit.currency
            ));
        }
        for (suffix, judged) in groups {
            let Judged::Low(amounts) = judged else {
                continue;
            };
            let event = LowEvent {
                limit: limit.limit.clone(),
                amounts: amounts
                    .iter()
                    .map(|a| (a.label.clone(), a.amount.clone()))
                    .collect(),
            };
            out.push(Notice {
                key: low_key(p, &limit.currency, suffix),
                event: serde_json::to_string(&event).unwrap_or_default(),
                what: What::LowBalance {
                    provider: p.id(),
                    name: p.name(),
                    amounts,
                    currency: limit.currency.clone(),
                    limit: limit.limit.clone(),
                    age_seconds: age,
                    old: answer.old,
                },
            });
        }
    }
    out
}

/// Whether timing records were off at any time since `since`.
fn was_off(db: &Database, since: DateTime<Utc>) -> anyhow::Result<bool> {
    if !trace_store::enabled(db) {
        return Ok(true);
    }
    // Each change of the switch is audited first. The stored setting shows that
    // a change was made.
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT EXISTS (SELECT 1 FROM settings WHERE key = ?2) AND (
                 EXISTS (SELECT 1 FROM audit_log WHERE tool_name = 'trace_log_switch'
                     AND command_or_args = 'enabled=false' AND created_at >= ?1)
                 OR COALESCE((SELECT command_or_args = 'enabled=false' FROM audit_log
                     WHERE tool_name = 'trace_log_switch' AND created_at < ?1
                     ORDER BY created_at DESC, rowid DESC LIMIT 1), 0))",
            params![since.to_rfc3339(), trace_store::SWITCH_KEY],
            |r| r.get(0),
        )?)
    })
}

/// Chat turns that failed, the same ones the failure list counts as a failed
/// chat reply. No notice when none is recorded: that is not said as 0, and
/// `gaps` says why some may be missing.
fn chat_failures(
    db: &Database,
    now: DateTime<Utc>,
    gaps: &mut Vec<&'static str>,
) -> anyhow::Result<Option<Notice>> {
    let since = now - Duration::hours(WINDOW_HOURS);
    let since_ns = since.timestamp_nanos_opt().unwrap_or(0);
    let now_ns = now.timestamp_nanos_opt().unwrap_or(i64::MAX);
    // A turn is stopped after 15 minutes, so none that ended in the window
    // started more than an hour before it.
    let earliest_start = since_ns.saturating_sub(3_600_000_000_000);
    if was_off(db, since).unwrap_or(true) {
        gaps.push(RECORDS_OFF);
    }
    type Row = (i64, Option<i64>);
    let (rows, kept, oldest): (Vec<Row>, i64, Option<i64>) = db.with_conn(|c| {
        let rows = c
            .prepare(&format!(
                "SELECT start_ns, CASE WHEN typeof(duration_ns) = 'integer' THEN duration_ns END
                 FROM trace_spans
                 WHERE kind = 'turn' AND status IN ('failed', 'unreachable') AND {CHAT_ROWS}
                     AND typeof(start_ns) = 'integer' AND start_ns >= ?1 AND start_ns <= ?2
                 ORDER BY start_ns DESC LIMIT ?3",
            ))?
            .query_map(
                params![earliest_start, now_ns, MAX_FAILURES as i64 + 1],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .collect::<rusqlite::Result<_>>()?;
        let (kept, oldest) = c.query_row(
            "SELECT COUNT(*), MIN(CASE WHEN typeof(start_ns) = 'integer' THEN start_ns END) FROM trace_spans",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((rows, kept, oldest))
    })?;
    if kept >= MAX_SPANS && oldest.is_none_or(|o| o >= since_ns) {
        gaps.push(OLDER_GONE);
    }
    if Recorder::global().dropped() > 0 {
        gaps.push(NOT_SAVED);
    }
    let at_least = rows.len() > MAX_FAILURES;
    // When each one failed: its start and how long it ran.
    let failed: Vec<i64> = rows
        .into_iter()
        .take(MAX_FAILURES)
        .map(|(start, ran)| start.saturating_add(ran.unwrap_or(0).max(0)))
        .filter(|at| (since_ns..=now_ns).contains(at))
        .collect();
    let Some(&newest) = failed.iter().max() else {
        return Ok(None);
    };
    Ok(Some(Notice {
        key: CHAT_KEY.into(),
        event: newest.to_string(),
        what: What::ChatFailures {
            count: failed.len(),
            at_least,
        },
    }))
}

/// A ledger row that was a call: not carried over, and sent.
const SENT_CALL: &str =
    "paid = 1 AND run_id <> 'carryover' AND COALESCE(price_source, '') <> 'not sent'";

/// What the newest paid call to a provider was held at.
fn provider_held(db: &Database, provider: &str) -> anyhow::Result<Option<f64>> {
    let sql = format!(
        "SELECT reserved_usd FROM spend_ledger WHERE provider = ?1 AND {SENT_CALL}
         ORDER BY rowid DESC LIMIT 1"
    );
    db.with_conn(|c| {
        Ok(c.query_row(&sql, params![provider], |r| r.get(0))
            .optional()?)
    })
}

/// What a bot's newest paid call of this month was held at. Only this month's
/// rows are walked: the database is held while they are.
fn bot_held(db: &Database, principal: &str, now: DateTime<Utc>) -> anyhow::Result<Option<f64>> {
    let month = format!("{:04}-{:02}-01", now.year(), now.month());
    let sql = format!(
        "SELECT reserved_usd FROM spend_ledger INDEXED BY idx_spend_created
         WHERE created_at >= ?2 AND principal = ?1 COLLATE NOCASE AND {SENT_CALL}
         ORDER BY created_at DESC, rowid DESC LIMIT 1"
    );
    db.with_conn(|c| {
        Ok(c.query_row(&sql, params![principal, month], |r| r.get(0))
            .optional()?)
    })
}

/// The paid providers whose cap is used up, by the rule of the budgets page, or
/// has less left than the last call was held at.
fn provider_caps(db: &Database, unread: &mut bool) -> Vec<Notice> {
    let budgets = crate::spend::budget_rows(db);
    let mut out = Vec::new();
    for row in budgets["budgets"].as_array().into_iter().flatten() {
        let reached = match row["state"].as_str() {
            Some("cap_reached") => true,
            Some("ok") => false,
            Some("refusing") => {
                *unread = true;
                continue;
            }
            _ => continue,
        };
        let (Some(id), Some(used_usd), Some(cap_usd)) = (
            row["provider"].as_str(),
            row["spent_usd"].as_f64(),
            row["cap_usd"].as_f64(),
        ) else {
            *unread = true;
            continue;
        };
        let held_usd = if reached {
            None
        } else {
            // As the gate compares: the exact total, not the rounded one.
            let near = crate::spend::provider_spent(db, id).and_then(|spent| {
                Ok(provider_held(db, id)?.filter(|held| cap_usd - spent < *held))
            });
            match near {
                Ok(Some(held)) => Some(held),
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(error = %e, "notices: the spend ledger could not be read");
                    *unread = true;
                    continue;
                }
            }
        };
        out.push(Notice {
            key: format!("provider-cap.{id}"),
            event: cap_event(cap_usd, cap_usd, used_usd),
            what: What::ProviderCap {
                name: Provider::from_id(id)
                    .map_or_else(|| clean_name(id), |p| p.name().to_string()),
                used_usd,
                cap_usd,
                held_usd,
            },
        });
    }
    out
}

/// The bots at their monthly limit, or with less of it left than their last
/// call was held at. A limit of 0 is the owner's choice that a bot makes no
/// paid calls, so it is not "reached".
fn bot_caps(state: &AppState, now: DateTime<Utc>, unread: &mut bool) -> Vec<Notice> {
    let bots = match state.superbot.list_bots() {
        Ok(bots) => bots,
        Err(e) => {
            tracing::warn!(error = %e, "notices: the bots could not be read");
            *unread = true;
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for bot in bots {
        let principal = month_cap::bot_principal(&bot.id);
        let read = state.db.with_conn(|c| {
            let Some(limit) = crate::workspace_collab::monthly_limit_conn(c, &bot.id)? else {
                return Ok(None);
            };
            anyhow::ensure!(limit.is_finite(), "the stored limit is not a number");
            Ok(Some((
                limit,
                month_cap::month_spent_conn(c, &principal, now)?,
            )))
        });
        let near = read.and_then(|found| {
            let Some((limit, spent)) = found.filter(|(limit, _)| *limit > 0.0) else {
                return Ok(None);
            };
            if spent.used_usd >= limit - 1e-9 {
                return Ok(Some((limit, spent, None)));
            }
            // Nothing used this month: no call to judge by.
            if spent.used_usd <= 0.0 {
                return Ok(None);
            }
            let held = bot_held(&state.db, &principal, now)?;
            Ok(held
                .filter(|held| spent.used_usd + held > limit + 1e-9)
                .map(|held| (limit, spent, Some(held))))
        });
        match near {
            Ok(Some((limit_usd, spent, held_usd))) => {
                let name = clean_name(&bot.name);
                out.push(Notice {
                    key: format!("bot-cap.{}", bot.id),
                    event: cap_event(
                        format_args!("{:04}-{:02}|{limit_usd}", now.year(), now.month()),
                        limit_usd,
                        spent.used_usd,
                    ),
                    what: What::BotCap {
                        name: if name.trim().is_empty() {
                            clean_name(&bot.id)
                        } else {
                            name
                        },
                        used_usd: spent.used_usd,
                        unconfirmed_usd: spent.unconfirmed_usd,
                        limit_usd,
                        held_usd,
                    },
                });
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(error = %e, "notices: a bot's limit could not be read");
                *unread = true;
            }
        }
    }
    out
}
