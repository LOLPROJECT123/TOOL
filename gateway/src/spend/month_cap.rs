//! A bot's monthly limit: one more dollar cap of the spend gate. `reserve`
//! reads the limit and the month's spend and records the reservation in one
//! transaction. The month is the calendar month in UTC, and what counts is
//! the bot's own ledger rows, so a new month starts at 0 with nothing to reset.

use super::{SpendError, SUM_SQL};
use crate::db::Database;
use chrono::{DateTime, Datelike, Utc};
use rusqlite::{params, Connection};

/// The principal a bot's ledger rows carry.
pub fn bot_principal(bot_id: &str) -> String {
    format!("bot:{bot_id}")
}

/// Whose monthly limit a run is held to. The limit itself is not kept here:
/// it is read when the call is reserved.
#[derive(Debug, Clone)]
pub struct MonthCap {
    bot_id: String,
    /// The bot's name, for the refusal.
    name: String,
}

impl MonthCap {
    pub fn new(bot_id: &str, name: &str) -> MonthCap {
        MonthCap { bot_id: bot_id.to_string(), name: name.to_string() }
    }

    /// Refuse a paid call that could take the bot past its limit. Exactly at
    /// the limit is allowed; a limit of 0 allows no paid call; a bot that is
    /// no workspace member has no monthly limit.
    pub(super) fn check(
        &self,
        conn: &Connection,
        principal: &str,
        now: DateTime<Utc>,
        estimate: f64,
    ) -> Result<(), SpendError> {
        let unreadable = |detail: String| SpendError::MonthLimitUnreadable { name: self.name.clone(), detail };
        let limit = match crate::workspace_collab::monthly_limit_conn(conn, &self.bot_id) {
            Ok(None) => return Ok(()),
            Ok(Some(v)) if v.is_finite() => v,
            Ok(Some(_)) => return Err(unreadable("the stored limit is not a number".into())),
            Err(e) => return Err(unreadable(e.to_string())),
        };
        let used = month_spent_conn(conn, principal, now).map_err(|e| SpendError::Db(e.to_string()))?.used_usd;
        if !estimate.is_finite() || estimate < 0.0 {
            return Err(SpendError::BadEstimate { detail: format!("estimate {estimate}") });
        }
        if limit <= 0.0 || over(used + estimate, limit) {
            return Err(SpendError::MonthCap { name: self.name.clone(), limit, used, estimate });
        }
        Ok(())
    }
}

/// The margin only absorbs rounding in sums of binary fractions.
fn over(amount: f64, limit: f64) -> bool {
    amount > limit + 1e-9
}

/// The refusal in words. "Next month" is said only when a new month would
/// make room for this message.
pub(super) fn refusal(name: &str, limit: f64, used: f64, estimate: f64) -> String {
    const RAISE: &str = "You can raise the limit in Team Channels.";
    if limit <= 0.0 {
        return format!("{name} has a monthly limit of $0, so it makes no paid calls. {RAISE}");
    }
    let next = if over(estimate, limit) { "" } else { "It can answer again next month. " };
    format!(
        "{name} has reached its monthly limit of {} (used {}, this message could cost up to {}). {next}{RAISE}",
        dollars(limit),
        dollars(used),
        dollars(estimate)
    )
}

/// A principal's paid spend of one calendar month.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonthSpend {
    /// Settled cost plus what is still reserved or unconfirmed.
    pub used_usd: f64,
    /// The part of `used_usd` that is not confirmed: an upper bound.
    pub unconfirmed_usd: f64,
}

/// The month is that of `now`; a row belongs to the month it was reserved in.
/// `created_at` is always written as UTC RFC 3339, so text order is time
/// order and the month is a range.
pub(crate) fn month_spent_conn(conn: &Connection, principal: &str, now: DateTime<Utc>) -> anyhow::Result<MonthSpend> {
    let (year, month) = (now.year(), now.month());
    let (next_year, next_month) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    let (used_usd, unconfirmed_usd): (f64, f64) = conn.query_row(
        &format!(
            "SELECT {SUM_SQL}, COALESCE(SUM(CASE WHEN status = 'settled' THEN 0.0 ELSE reserved_usd END), 0.0)
             FROM spend_ledger WHERE created_at >= ?2 AND created_at < ?3 AND principal = ?1 COLLATE NOCASE AND paid = 1"
        ),
        params![principal, format!("{year:04}-{month:02}-01"), format!("{next_year:04}-{next_month:02}-01")],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    anyhow::ensure!(used_usd.is_finite() && unconfirmed_usd.is_finite(), "the month's total is not a number");
    Ok(MonthSpend { used_usd, unconfirmed_usd })
}

/// This month's spend of a principal.
pub fn month_spent(db: &Database, principal: &str) -> anyhow::Result<MonthSpend> {
    db.with_conn(|c| month_spent_conn(c, principal, Utc::now()))
}

/// Dollars in a refusal: cents, or four places when cents would round away
/// part of the amount.
fn dollars(v: f64) -> String {
    let cents = v * 100.0;
    if (cents - cents.round()).abs() < 1e-6 {
        format!("${v:.2}")
    } else {
        format!("${v:.4}")
    }
}
