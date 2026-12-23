//! What the meter reads, and the one table it owns: balances the owner typed
//! in. Every read is a plain SELECT.

use anyhow::Result;
use chrono::{DateTime, NaiveDate, SecondsFormat, TimeZone, Utc};
use rusqlite::{params, Connection, OptionalExtension};

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS usage_meter_balances (
            provider TEXT PRIMARY KEY,
            amount REAL NOT NULL,
            currency TEXT NOT NULL,
            as_of TEXT NOT NULL,
            entered_at TEXT NOT NULL
        );
        -- Today, history and since-a-date reads.
        CREATE INDEX IF NOT EXISTS idx_spend_created ON spend_ledger(created_at);",
    )
}

/// Midnight that starts `date` in `zone`. A midnight the clocks skip begins
/// at the first time that exists; one that happens twice, at the earlier.
pub fn day_start<Z: TimeZone>(zone: &Z, date: NaiveDate) -> DateTime<Utc> {
    let midnight = date.and_time(chrono::NaiveTime::MIN);
    let mut local = midnight;
    for _ in 0..96 {
        if let Some(t) = zone.from_local_datetime(&local).earliest() {
            return t.with_timezone(&Utc);
        }
        local += chrono::Duration::minutes(15);
    }
    midnight.and_utc()
}

/// A bound that compares correctly with the stored RFC 3339 text.
pub fn stamp(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// The rows of one provider in one period.
#[derive(Debug, Default, Clone)]
pub struct Totals {
    pub provider: String,
    pub paid_rows: i64,
    pub settled_usd: f64,
    /// Settled rows whose figure is not a measured cost.
    pub rough: i64,
    pub reserved: i64,
    pub reserved_usd: f64,
    pub unconfirmed: i64,
    pub unconfirmed_usd: f64,
    pub latest: String,
}

/// A settled figure is rough when the price row was an upper bound, when it
/// was carried over from before the ledger, or when no actual cost was stored.
macro_rules! totals_sql {
    ($from:literal, $where:literal) => {
        concat!(
            "SELECT provider,
                SUM(paid = 1),
                TOTAL(CASE WHEN paid = 1 AND status = 'settled' THEN COALESCE(actual_usd, reserved_usd) END),
                SUM(paid = 1 AND status = 'settled' AND (actual_usd IS NULL OR run_id = 'carryover'
                    OR COALESCE(price_source, '') LIKE '%upper bound%')),
                SUM(paid = 1 AND status = 'reserved'),
                TOTAL(CASE WHEN paid = 1 AND status = 'reserved' THEN reserved_usd END),
                SUM(paid = 1 AND status = 'unconfirmed'),
                TOTAL(CASE WHEN paid = 1 AND status = 'unconfirmed' THEN reserved_usd END),
                MAX(created_at)
             FROM ",
            $from,
            $where,
            " GROUP BY provider ORDER BY provider"
        )
    };
}

pub const ALL_TIME_SQL: &str = totals_sql!("spend_ledger", "");
/// Carried-over spend has no real date, so no dated period includes it.
pub const BETWEEN_SQL: &str = totals_sql!(
    "spend_ledger INDEXED BY idx_spend_created",
    " WHERE created_at >= ?1 AND created_at < ?2 AND run_id != 'carryover'"
);

fn map_totals(r: &rusqlite::Row<'_>) -> rusqlite::Result<Totals> {
    Ok(Totals {
        provider: r.get(0)?,
        paid_rows: r.get(1)?,
        settled_usd: r.get(2)?,
        rough: r.get(3)?,
        reserved: r.get(4)?,
        reserved_usd: r.get(5)?,
        unconfirmed: r.get(6)?,
        unconfirmed_usd: r.get(7)?,
        latest: r.get(8)?,
    })
}

pub fn all_time(conn: &Connection) -> Result<Vec<Totals>> {
    let mut stmt = conn.prepare(ALL_TIME_SQL)?;
    let rows = stmt.query_map([], map_totals)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn between(conn: &Connection, from: &str, to: &str) -> Result<Vec<Totals>> {
    let mut stmt = conn.prepare(BETWEEN_SQL)?;
    let rows = stmt.query_map(params![from, to], map_totals)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub const BEGAN_SQL: &str = "SELECT MIN(created_at) FROM spend_ledger";

pub fn ledger_began(conn: &Connection) -> Result<Option<String>> {
    Ok(conn.query_row(BEGAN_SQL, [], |r| r.get(0))?)
}

/// One paid spend row, for the chart.
pub struct Row {
    pub created_at: String,
    pub provider: String,
    pub status: String,
    pub actual_usd: Option<f64>,
    pub reserved_usd: f64,
    pub rough: bool,
}

pub const HISTORY_SQL: &str = "
    SELECT created_at, provider, status, actual_usd, reserved_usd,
           actual_usd IS NULL OR COALESCE(price_source, '') LIKE '%upper bound%'
    FROM spend_ledger INDEXED BY idx_spend_created
    WHERE created_at >= ?1 AND paid = 1 AND run_id != 'carryover'";

pub fn history_rows(conn: &Connection, from: &str, mut each: impl FnMut(Row)) -> Result<()> {
    let mut stmt = conn.prepare(HISTORY_SQL)?;
    let mut rows = stmt.query(params![from])?;
    while let Some(r) = rows.next()? {
        each(Row {
            created_at: r.get(0)?,
            provider: r.get(1)?,
            status: r.get(2)?,
            actual_usd: r.get(3)?,
            reserved_usd: r.get(4)?,
            rough: r.get(5)?,
        });
    }
    Ok(())
}

/// One chat's saved replies for one provider, from the per-reply records.
#[derive(Debug, Default, Clone)]
pub struct ChatTotals {
    pub provider: String,
    pub paid: i64,
    pub paid_usd: f64,
    /// Paid replies with no token counts: their cost is not known.
    pub missing: i64,
    /// Rows priced by the price table / billed by the provider.
    pub from_table: i64,
    pub billed: i64,
    pub latest: String,
}

pub const CHAT_SQL: &str = "
    SELECT provider,
        SUM(NOT free AND NOT missing),
        TOTAL(CASE WHEN NOT free AND NOT missing THEN est_cost_usd END),
        SUM(NOT free AND missing),
        SUM(NOT free AND cost_source = 'price_row'),
        SUM(NOT free AND cost_source = 'openrouter_billed'),
        MAX(created_at)
    FROM (SELECT provider, est_cost_usd, cost_source, created_at,
                 cost_source = 'free_destination' OR (residency != 'Third-party API' AND est_cost_usd <= 0) AS free,
                 cost_source = 'reserved_upper_bound_usage_not_reported' AS missing
          FROM usage_ledger WHERE session_id = ?1)
    GROUP BY provider ORDER BY provider";

pub fn chat_totals(conn: &Connection, session_id: &str) -> Result<Vec<ChatTotals>> {
    let mut stmt = conn.prepare(CHAT_SQL)?;
    let rows = stmt
        .query_map(params![session_id], |r| {
            Ok(ChatTotals {
                provider: r.get(0)?,
                paid: r.get(1)?,
                paid_usd: r.get(2)?,
                missing: r.get(3)?,
                from_table: r.get(4)?,
                billed: r.get(5)?,
                latest: r.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The saved record of one reply.
pub struct Reply {
    pub provider: String,
    pub residency: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub tok_per_sec: f64,
    pub created_at: String,
}

/// The first reply record of the chat at or after `from`; with `None`, the
/// newest one.
pub fn reply_record(conn: &Connection, session_id: &str, from: Option<&str>) -> Result<Option<Reply>> {
    let (filter, order) = match from {
        Some(_) => ("AND created_at >= ?2", "ASC"),
        None => ("AND ?2 IS NULL", "DESC"),
    };
    let sql = format!(
        "SELECT provider, residency, input_tokens, output_tokens, tok_per_sec, created_at FROM usage_ledger
         WHERE session_id = ?1 {filter} ORDER BY created_at {order} LIMIT 1"
    );
    Ok(conn
        .query_row(&sql, params![session_id, from], |r| {
            Ok(Reply {
                provider: r.get(0)?,
                residency: r.get(1)?,
                input_tokens: r.get(2)?,
                output_tokens: r.get(3)?,
                tok_per_sec: r.get(4)?,
                created_at: r.get(5)?,
            })
        })
        .optional()?)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Balance {
    pub provider: String,
    pub amount: f64,
    pub currency: String,
    /// YYYY-MM-DD on this computer.
    pub as_of: String,
    pub entered_at: String,
}

pub fn balances(conn: &Connection) -> Result<Vec<Balance>> {
    let mut stmt =
        conn.prepare("SELECT provider, amount, currency, as_of, entered_at FROM usage_meter_balances ORDER BY provider")?;
    let rows = stmt
        .query_map([], |r| {
            Ok(Balance { provider: r.get(0)?, amount: r.get(1)?, currency: r.get(2)?, as_of: r.get(3)?, entered_at: r.get(4)? })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn set_balance(conn: &Connection, b: &Balance) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO usage_meter_balances (provider, amount, currency, as_of, entered_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![b.provider, b.amount, b.currency, b.as_of, b.entered_at],
    )?;
    Ok(())
}

pub fn delete_balance(conn: &Connection, provider: &str) -> Result<()> {
    conn.execute("DELETE FROM usage_meter_balances WHERE provider = ?1", params![provider])?;
    Ok(())
}
