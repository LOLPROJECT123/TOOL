//! What the meter reads, and the one table it owns: balances the owner typed
//! in. Every read is a plain SELECT.

use anyhow::Result;
use chrono::{DateTime, NaiveDate, SecondsFormat, TimeZone, Utc};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::path::Path;
use std::sync::OnceLock;

/// When this gateway started. A call still held from before then will never
/// be settled.
pub fn started() -> DateTime<Utc> {
    static STARTED: OnceLock<DateTime<Utc>> = OnceLock::new();
    *STARTED.get_or_init(Utc::now)
}

/// The meter's own connection: it cannot write, and it does not take the
/// gateway's database lock, so (in WAL mode) neither waits for the other.
pub fn open_read(db_path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

/// What the meter needs to know about a chat.
pub struct Chat {
    pub id: String,
    pub provider: String,
    pub model_id: String,
}

pub fn chat(conn: &Connection, session_id: &str) -> Result<Option<Chat>> {
    Ok(conn
        .query_row("SELECT id, provider, model_id FROM sessions WHERE id = ?1", params![session_id], |r| {
            Ok(Chat { id: r.get(0)?, provider: r.get(1)?, model_id: r.get(2)? })
        })
        .optional()?)
}

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    started();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS usage_meter_balances (
            provider TEXT PRIMARY KEY,
            amount REAL NOT NULL,
            currency TEXT NOT NULL,
            as_of TEXT NOT NULL,
            entered_at TEXT NOT NULL,
            ledger_rowid INTEGER
        );
        -- Today, history and since-a-date reads.
        CREATE INDEX IF NOT EXISTS idx_spend_created ON spend_ledger(created_at);",
    )?;
    let has_rowid = conn
        .prepare("SELECT 1 FROM pragma_table_info('usage_meter_balances') WHERE name = 'ledger_rowid'")?
        .exists([])?;
    if !has_rowid {
        conn.execute_batch("ALTER TABLE usage_meter_balances ADD COLUMN ledger_rowid INTEGER")?;
    }
    Ok(())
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
    /// Unconfirmed calls whose price is not known: they hold $0, and a cost
    /// was recorded for them, which a really free call never needs.
    pub unpriced: i64,
    pub latest: String,
}

impl Totals {
    pub fn add(&mut self, t: &Totals) {
        self.paid_rows += t.paid_rows;
        self.settled_usd += t.settled_usd;
        self.rough += t.rough;
        self.reserved += t.reserved;
        self.reserved_usd += t.reserved_usd;
        self.unconfirmed += t.unconfirmed;
        self.unconfirmed_usd += t.unconfirmed_usd;
        self.unpriced += t.unpriced;
        if t.latest > self.latest {
            self.latest = t.latest.clone();
        }
    }
}

/// A settled figure is rough (not a measured cost) when no actual cost was
/// stored, when it was carried over from before the ledger, when its price
/// was typed in or is an upper bound, when the call may not have been billed,
/// or when its price row has no cache price or is no longer there to check.
/// A call refused before it was sent cost exactly nothing.
macro_rules! rough_sql {
    () => {
        "(COALESCE(price_source, '') != 'not sent') AND (actual_usd IS NULL OR run_id = 'carryover'
          OR COALESCE(price_source, '') LIKE '%upper bound%'
          OR COALESCE(price_source, '') LIKE '%(entered by %'
          OR COALESCE(price_source, '') LIKE '%may not be billed%'
          OR (provider, COALESCE(price_source, '')) IN
             (SELECT provider, source FROM model_prices WHERE cache_read_per_m IS NULL)
          OR (provider, COALESCE(price_source, '')) NOT IN (SELECT provider, source FROM model_prices))"
    };
}

/// One ledger row, as `sums` reads it.
macro_rules! rows_sql {
    ($rest:literal) => {
        concat!(
            "SELECT rowid, provider, run_id = 'carryover', paid, status, actual_usd, reserved_usd, ",
            rough_sql!(),
            ", created_at FROM spend_ledger",
            $rest
        )
    };
}

pub const ROW_SQL: &str = rows_sql!(" WHERE rowid = ?1");
pub const ROWS_AFTER_SQL: &str = rows_sql!(" WHERE rowid > ?1");
pub const ROWS_BETWEEN_SQL: &str =
    rows_sql!(" INDEXED BY idx_spend_created WHERE created_at >= ?1 AND created_at < ?2");

/// `?1` is when this gateway started: a call held since before then counts
/// as unconfirmed. The plain sums, which tests compare the kept ones with.
#[cfg(test)]
macro_rules! totals_sql {
    ($from:literal, $where:literal) => {
        concat!(
            "SELECT provider,
                SUM(paid = 1),
                TOTAL(CASE WHEN paid = 1 AND status = 'settled' THEN COALESCE(actual_usd, reserved_usd) END),
                SUM(paid = 1 AND status = 'settled' AND ",
            rough_sql!(),
            "),
                SUM(paid = 1 AND status = 'reserved' AND created_at >= ?1),
                TOTAL(CASE WHEN paid = 1 AND status = 'reserved' AND created_at >= ?1 THEN reserved_usd END),
                SUM(paid = 1 AND (status = 'unconfirmed' OR (status = 'reserved' AND created_at < ?1))),
                TOTAL(CASE WHEN paid = 1 AND (status = 'unconfirmed' OR (status = 'reserved' AND created_at < ?1))
                      THEN reserved_usd END),
                SUM(paid = 1 AND status = 'unconfirmed' AND reserved_usd = 0 AND actual_usd IS NOT NULL),
                MAX(created_at)
             FROM ",
            $from,
            $where,
            " GROUP BY provider ORDER BY provider"
        )
    };
}

#[cfg(test)]
pub const ALL_TIME_SQL: &str = totals_sql!("spend_ledger", "");
/// Carried-over spend has no real date, so no dated period includes it.
#[cfg(test)]
pub const BETWEEN_SQL: &str = totals_sql!(
    "spend_ledger INDEXED BY idx_spend_created",
    " WHERE created_at >= ?2 AND created_at < ?3 AND run_id != 'carryover'"
);

#[cfg(test)]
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
        unpriced: r.get(8)?,
        latest: r.get(9)?,
    })
}

#[cfg(test)]
pub fn all_time(conn: &Connection, started: &str) -> Result<Vec<Totals>> {
    let mut stmt = conn.prepare(ALL_TIME_SQL)?;
    let rows = stmt.query_map(params![started], map_totals)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[cfg(test)]
pub fn between(conn: &Connection, started: &str, from: &str, to: &str) -> Result<Vec<Totals>> {
    let mut stmt = conn.prepare(BETWEEN_SQL)?;
    let rows = stmt.query_map(params![started, from, to], map_totals)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub const BEGAN_SQL: &str = "SELECT MIN(created_at) FROM spend_ledger";

pub fn ledger_began(conn: &Connection) -> Result<Option<String>> {
    Ok(conn.query_row(BEGAN_SQL, [], |r| r.get(0))?)
}

/// One chat's saved replies for one provider and model.
#[derive(Debug, Default, Clone)]
pub struct ChatTotals {
    pub provider: String,
    pub model_id: String,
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
    SELECT provider, model_id,
        SUM(NOT free AND NOT missing),
        TOTAL(CASE WHEN NOT free AND NOT missing THEN est_cost_usd END),
        SUM(NOT free AND missing),
        SUM(NOT free AND cost_source IN ('price_row', 'price_row_answering_model')),
        SUM(NOT free AND cost_source = 'openrouter_billed'),
        MAX(created_at)
    FROM (SELECT provider, model_id, est_cost_usd, cost_source, created_at,
                 cost_source = 'free_destination' OR (residency != 'Third-party API' AND est_cost_usd <= 0) AS free,
                 cost_source IN ('reserved_upper_bound_usage_not_reported',
                                 'declined_usage_not_reported_may_not_be_billed',
                                 'price_row_other_model_unconfirmed') AS missing
          FROM usage_ledger WHERE session_id = ?1)
    GROUP BY provider, model_id ORDER BY provider, model_id";

pub fn chat_totals(conn: &Connection, session_id: &str) -> Result<Vec<ChatTotals>> {
    let mut stmt = conn.prepare(CHAT_SQL)?;
    let rows = stmt
        .query_map(params![session_id], |r| {
            Ok(ChatTotals {
                provider: r.get(0)?,
                model_id: r.get(1)?,
                paid: r.get(2)?,
                paid_usd: r.get(3)?,
                missing: r.get(4)?,
                from_table: r.get(5)?,
                billed: r.get(6)?,
                latest: r.get(7)?,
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

/// The first reply record of the chat at or after `from`.
pub fn reply_record(conn: &Connection, session_id: &str, from: &str) -> Result<Option<Reply>> {
    let sql = "SELECT provider, residency, input_tokens, output_tokens, tok_per_sec, created_at FROM usage_ledger
               WHERE session_id = ?1 AND created_at >= ?2 ORDER BY created_at ASC LIMIT 1";
    Ok(conn
        .query_row(sql, params![session_id, from], |r| {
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
    /// The highest ledger rowid when it was typed; `None` for a balance
    /// stored before that was kept.
    pub ledger_rowid: Option<i64>,
}

pub fn balances(conn: &Connection) -> Result<Vec<Balance>> {
    let mut stmt = conn.prepare(
        "SELECT provider, amount, currency, as_of, entered_at, ledger_rowid FROM usage_meter_balances ORDER BY provider",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(Balance {
                provider: r.get(0)?,
                amount: r.get(1)?,
                currency: r.get(2)?,
                as_of: r.get(3)?,
                entered_at: r.get(4)?,
                ledger_rowid: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn set_balance(conn: &Connection, b: &Balance) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO usage_meter_balances (provider, amount, currency, as_of, entered_at, ledger_rowid)
         VALUES (?1, ?2, ?3, ?4, ?5, (SELECT COALESCE(MAX(rowid), 0) FROM spend_ledger))",
        params![b.provider, b.amount, b.currency, b.as_of, b.entered_at],
    )?;
    Ok(())
}

pub const STAMPS_SQL: &str = "SELECT MIN(created_at), MAX(created_at) FROM spend_ledger NOT INDEXED WHERE rowid > ?1";

/// The earliest and latest stamp of the ledger rows after `rowid`.
pub fn stamps_after(conn: &Connection, rowid: i64) -> Result<Option<(String, String)>> {
    let (low, high): (Option<String>, Option<String>) =
        conn.prepare_cached(STAMPS_SQL)?.query_row(params![rowid], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(low.zip(high))
}

pub fn delete_balance(conn: &Connection, provider: &str) -> Result<()> {
    conn.execute("DELETE FROM usage_meter_balances WHERE provider = ?1", params![provider])?;
    Ok(())
}
