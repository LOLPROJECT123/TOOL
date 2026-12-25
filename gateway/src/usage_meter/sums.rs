//! Sums of the spend ledger kept in memory, so a request reads only what
//! changed. A ledger row changes only while it is `reserved`; `settled` and
//! `unconfirmed` are final. So the final rows up to the highest rowid read
//! are summed once, per UTC quarter-hour, and a request reads the newer rows
//! and reads the open ones again.
//!
//! A local day is a run of quarters, so a changed clock or time zone needs no
//! new sums. Everything is read again after a restart, for another database,
//! when the price rows changed, or when the ledger does not hold what was
//! read before. Every so often a full read is compared with the kept sums.
//! The meter only reads: nothing here is on the ledger's write path.

use super::store::{self, Totals};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Params};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// "2026-05-01T12:15": the quarter-hour a stored time falls in.
const QUARTER: usize = 16;
/// How often the kept sums are compared with a full read.
pub const CHECK_EVERY: Duration = Duration::from_secs(15 * 60);

/// Sums by quarter, then by provider with carried-over spend apart.
type Quarters = BTreeMap<String, BTreeMap<(String, bool), Totals>>;

#[derive(Default)]
pub struct Cache {
    built: bool,
    database: Option<String>,
    prices: u64,
    /// Calls held since before this time count as unconfirmed.
    started: String,
    last_rowid: i64,
    /// The id of the row at `last_rowid`, to see a rowid used again.
    last_id: Option<String>,
    rows: i64,
    /// Final rows.
    settled: Quarters,
    /// Rows still `reserved`, by rowid, and their sums as last read.
    open: BTreeSet<i64>,
    held: Quarters,
    checked: Option<Instant>,
    /// For each balance: how far the ledger was looked at, and the earliest
    /// and latest stamp of the rows written after it.
    clock: BTreeMap<(i64, String), (i64, Option<(String, String)>)>,
    /// Ledger rows read so far, to show what a request costs.
    pub rows_read: u64,
}

/// A panic half way leaves the sums unusable: start again.
pub fn lock(shared: &Mutex<Cache>) -> MutexGuard<'_, Cache> {
    shared.lock().unwrap_or_else(|poisoned| {
        shared.clear_poison();
        let mut cache = poisoned.into_inner();
        *cache = Cache::default();
        cache
    })
}

fn quarter_of(at: &str) -> String {
    let minute: u32 = at.get(14..16).and_then(|m| m.parse().ok()).unwrap_or(0);
    format!("{}{:02}", at.get(..14).unwrap_or(at), minute / 15 * 15)
}

/// Sorts after every stored time of the quarter and before the next one.
fn quarter_end(quarter: &str) -> String {
    let minute: u32 = quarter.get(14..16).and_then(|m| m.parse().ok()).unwrap_or(0);
    format!("{}{:02}", quarter.get(..14).unwrap_or(quarter), minute + 15)
}

fn on_a_quarter(bound: &str) -> bool {
    quarter_of(bound) == bound.get(..QUARTER).unwrap_or("") && bound.get(QUARTER..) == Some(":00+00:00")
}

fn add(sums: &mut BTreeMap<String, Totals>, t: &Totals) {
    let into = sums
        .entry(t.provider.clone())
        .or_insert_with(|| Totals { provider: t.provider.clone(), ..Totals::default() });
    into.add(t);
}

/// One ledger row, as sums of its own.
struct Entry {
    rowid: i64,
    carried: bool,
    reserved: bool,
    sums: Totals,
}

fn read<P: Params>(
    conn: &Connection,
    sql: &str,
    bounds: P,
    started: &str,
    mut each: impl FnMut(Entry),
) -> Result<i64> {
    let mut stmt = conn.prepare_cached(sql)?;
    let mut rows = stmt.query(bounds)?;
    let mut n = 0;
    while let Some(r) = rows.next()? {
        n += 1;
        let paid: bool = r.get(3)?;
        let status: String = r.get(4)?;
        let actual: Option<f64> = r.get(5)?;
        let reserved: f64 = r.get(6)?;
        let at: String = r.get(8)?;
        let mut t = Totals { provider: r.get(1)?, latest: at.clone(), ..Totals::default() };
        if paid {
            t.paid_rows = 1;
            match status.as_str() {
                "settled" => {
                    t.settled_usd = actual.unwrap_or(reserved);
                    t.rough = i64::from(r.get::<_, bool>(7)?);
                }
                "reserved" if at.as_str() >= started => (t.reserved, t.reserved_usd) = (1, reserved),
                _ => {
                    (t.unconfirmed, t.unconfirmed_usd) = (1, reserved);
                    t.unpriced = i64::from(status == "unconfirmed" && reserved == 0.0 && actual.is_some());
                }
            }
        }
        each(Entry { rowid: r.get(0)?, carried: r.get(2)?, reserved: status == "reserved", sums: t });
    }
    Ok(n)
}

/// What the price rows say about which figures are exact, in one number.
fn price_digest(conn: &Connection) -> Result<u64> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT provider, source, cache_read_per_m IS NULL FROM model_prices ORDER BY 1, 2, 3",
    )?;
    let mut rows = stmt.query([])?;
    let mut hash = DefaultHasher::new();
    while let Some(r) = rows.next()? {
        (r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?).hash(&mut hash);
    }
    Ok(hash.finish())
}

fn same(a: &[Totals], b: &[Totals]) -> bool {
    let close = |x: f64, y: f64| (x - y).abs() < 1e-6;
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            (&a.provider, a.paid_rows, a.rough, a.reserved, a.unconfirmed, a.unpriced, &a.latest)
                == (&b.provider, b.paid_rows, b.rough, b.reserved, b.unconfirmed, b.unpriced, &b.latest)
                && close(a.settled_usd, b.settled_usd)
                && close(a.reserved_usd, b.reserved_usd)
                && close(a.unconfirmed_usd, b.unconfirmed_usd)
        })
}

/// Every cell of both maps, in order, for comparing two reads.
fn cells(settled: &Quarters, held: &Quarters) -> Vec<Totals> {
    let mut all: BTreeMap<(&String, &(String, bool)), Totals> = BTreeMap::new();
    for (quarter, cell) in settled.iter().chain(held) {
        for (key, t) in cell {
            all.entry((quarter, key))
                .or_insert_with(|| Totals { provider: t.provider.clone(), ..Totals::default() })
                .add(t);
        }
    }
    all.into_values().collect()
}

impl Cache {
    fn take(&mut self, row: Entry) {
        let quarters = if row.reserved {
            self.open.insert(row.rowid);
            &mut self.held
        } else {
            &mut self.settled
        };
        let cell = quarters.entry(quarter_of(&row.sums.latest)).or_default();
        let provider = row.sums.provider.clone();
        cell.entry((provider.clone(), row.carried))
            .or_insert_with(|| Totals { provider, ..Totals::default() })
            .add(&row.sums);
    }

    fn read_into<P: Params>(&mut self, conn: &Connection, sql: &str, bounds: P) -> Result<i64> {
        let mut found = Vec::new();
        let n = read(conn, sql, bounds, &self.started, |row| found.push(row))?;
        found.into_iter().for_each(|row| self.take(row));
        self.rows_read += n as u64;
        Ok(n)
    }

    /// Read what is new or still open. `false`: the ledger does not hold what
    /// was read before.
    fn catch_up(&mut self, conn: &Connection, max: i64, rows: i64) -> Result<bool> {
        let id_at = |rowid: i64| -> Result<Option<String>> {
            Ok(conn
                .query_row("SELECT id FROM spend_ledger WHERE rowid = ?1", params![rowid], |r| r.get(0))
                .optional()?)
        };
        if max < self.last_rowid || rows < self.rows || id_at(self.last_rowid)? != self.last_id {
            return Ok(false);
        }
        let open = std::mem::take(&mut self.open);
        self.held.clear();
        for rowid in open {
            if self.read_into(conn, store::ROW_SQL, params![rowid])? != 1 {
                return Ok(false);
            }
        }
        let last = self.last_rowid;
        let new = self.read_into(conn, store::ROWS_AFTER_SQL, params![last])?;
        if rows - new != self.rows {
            return Ok(false);
        }
        (self.last_rowid, self.rows, self.last_id) = (max, rows, id_at(max)?);
        Ok(true)
    }

    /// Bring the sums up to what `conn`'s read transaction sees. The caller
    /// holds the lock from before that transaction's first read.
    pub fn refresh(&mut self, conn: &Connection, started: &str) -> Result<()> {
        let database = conn.path().map(str::to_string);
        let prices = price_digest(conn)?;
        let (max, rows): (i64, i64) = conn.query_row(
            "SELECT COALESCE(MAX(rowid), 0), COUNT(*) FROM spend_ledger",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let known = self.built && self.database == database && self.prices == prices && self.started == started;
        // Not to be trusted again until this read has finished.
        self.built = false;
        if !(known && self.catch_up(conn, max, rows)?) {
            let rows_read = self.rows_read;
            *self = Cache { database, prices, rows_read, ..Cache::default() };
            self.started = started.to_string();
            self.read_into(conn, store::ROWS_AFTER_SQL, params![i64::MIN])?;
            self.last_id = conn
                .query_row("SELECT id FROM spend_ledger WHERE rowid = ?1", params![max], |r| r.get(0))
                .optional()?;
            (self.last_rowid, self.rows) = (max, rows);
            self.checked = Some(Instant::now());
        }
        self.built = true;
        Ok(())
    }

    /// Whether it is time to compare with a full read; asked once per period.
    pub fn check_due(&mut self, every: Duration) -> bool {
        let due = self.built && self.checked.is_none_or(|t| t.elapsed() >= every);
        if due {
            self.checked = Some(Instant::now());
        }
        due
    }

    /// Why a balance typed at `at`, when `rowid` was the newest row, cannot be
    /// counted down: a row written since is stamped before it, or at `until`
    /// or later, as after a clock that was moved. Only rows not looked at
    /// before are read.
    pub fn clock_doubt(&mut self, conn: &Connection, rowid: i64, at: &str, until: &str) -> Result<Option<&'static str>> {
        let key = (rowid, at.to_string());
        let (from, mut span) = self.clock.get(&key).cloned().unwrap_or((rowid, None));
        if self.last_rowid > from {
            if let Some((low, high)) = store::stamps_after(conn, from)? {
                span = Some(match span {
                    Some((a, b)) => (a.min(low), b.max(high)),
                    None => (low, high),
                });
            }
        }
        let doubt = span.as_ref().and_then(|(low, high)| {
            if low.as_str() < at {
                Some("an earlier time than this balance")
            } else if high.as_str() >= until {
                Some("a later time than today")
            } else {
                None
            }
        });
        self.clock.insert(key, (self.last_rowid.max(rowid), span));
        Ok(doubt)
    }

    /// Everything, carried-over spend included.
    pub fn all(&self) -> Vec<Totals> {
        let mut sums = BTreeMap::new();
        for t in self.settled.values().chain(self.held.values()).flat_map(|c| c.values()) {
            add(&mut sums, t);
        }
        sums.into_values().collect()
    }

    /// Dated spend in `[from, to)`. A bound inside a quarter reads the rows
    /// of that quarter's part.
    pub fn between(&mut self, conn: &Connection, from: &str, to: &str) -> Result<Vec<Totals>> {
        let mut sums = BTreeMap::new();
        if from >= to {
            return Ok(Vec::new());
        }
        // Whole quarters are those from `first` up to, not with, `last`.
        let mut parts = Vec::new();
        let first = if on_a_quarter(from) {
            quarter_of(from)
        } else {
            let end = quarter_end(&quarter_of(from));
            parts.push((from.to_string(), end.as_str().min(to).to_string()));
            end
        };
        let last = quarter_of(to);
        if !on_a_quarter(to) && last >= first {
            parts.push((last.clone(), to.to_string()));
        }
        if first < last {
            let whole = |q: &Quarters| q.range(first.clone()..last.clone()).flat_map(|(_, c)| c.clone()).collect();
            let settled: Vec<_> = whole(&self.settled);
            let held: Vec<_> = whole(&self.held);
            for ((_, carried), t) in settled.iter().chain(&held) {
                if !carried {
                    add(&mut sums, t);
                }
            }
        }
        for (a, b) in parts {
            self.rows_read += read(conn, store::ROWS_BETWEEN_SQL, params![a, b], &self.started, |row| {
                if !row.carried {
                    add(&mut sums, &row.sums);
                }
            })? as u64;
        }
        Ok(sums.into_values().collect())
    }
}

/// Compare the kept sums with a full read of the same moment. If they differ,
/// that is logged, without amounts, and the fresh ones are kept. Returns
/// whether they differed.
pub fn check(shared: &Mutex<Cache>, db_path: &Path) -> Result<bool> {
    let conn = store::open_read(db_path)?;
    let mut cache = lock(shared);
    let tx = conn.unchecked_transaction()?;
    let started = cache.started.clone();
    cache.refresh(&tx, &started)?;
    let kept = cells(&cache.settled, &cache.held);
    drop(cache);
    let mut fresh = Cache::default();
    fresh.refresh(&tx, &started)?;
    let differed = !same(&kept, &cells(&fresh.settled, &fresh.held));
    if differed {
        tracing::warn!("usage meter: kept sums differed from a full read; using the fresh ones");
        *lock(shared) = fresh;
    }
    Ok(differed)
}
