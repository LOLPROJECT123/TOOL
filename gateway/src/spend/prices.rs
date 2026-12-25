//! Per-model price rows (#71). A paid call is refused when its model has
//! no row or the row has expired. Cache prices are stored only when known;
//! NULL means "not known" and is billed at the full input price (reserving
//! always uses the full input price).
//!
//! Seed rows reuse prices already in this repo and say where each came
//! from; nothing here is a new price. Rows expire after 90 days so a stale
//! price is noticed. The owner can add or replace rows (`PUT
//! /api/spend/prices`).

use super::SpendError;
use crate::providers::GenerationMetrics;
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriceRow {
    pub provider: String,
    /// Normalised model id (`normalize`), or a prefix of one.
    pub model_pattern: String,
    /// "exact" or "prefix" (longest prefix wins).
    pub match_kind: String,
    /// USD per 1M tokens.
    pub input_per_m: f64,
    pub output_per_m: f64,
    pub cache_read_per_m: Option<f64>,
    pub cache_write_per_m: Option<f64>,
    pub source: String,
    /// YYYY-MM-DD (UTC).
    pub effective_from: String,
    /// YYYY-MM-DD (UTC); the row is not used on or after this day.
    pub expires_on: String,
}

/// Lowercase, '.' -> '-' (so "gemini-3.5" and "gemini-3-5" match).
pub fn normalize(model: &str) -> String {
    model.trim().to_ascii_lowercase().replace('.', "-")
}

const CLAUDE_SRC: &str = "Anthropic prompt-caching price table as copied into gateway/src/providers/cache_usage.rs (checked 2026-12-19)";
const CLAUDE_HAIKU55_SRC: &str = "Anthropic prompt-caching price table as copied into gateway/src/providers/cache_usage.rs (checked 2026-12-19); the over-100k-token tier, an upper bound for smaller prompts";
const DEEPSEEK_SRC: &str = "DeepSeek price page as copied into gateway/src/providers/cache_usage.rs (checked 2026-12-19); peak-hour price, an upper bound off-peak";
const REPO_SRC: &str = "Repo built-in table gateway/src/pricing/mod.rs (labelled an official rate; the date it was checked upstream is not recorded); copied 2026-12-21";

type Seed = (&'static str, &'static str, &'static str, f64, f64, Option<f64>, Option<f64>, &'static str, &'static str, &'static str);

/// (provider, pattern, kind, input, output, cache_read, cache_write, source, effective, expires)
const SEEDS: &[Seed] = &[
    // Claude direct: cache_usage::claude_rates (listed models only).
    ("claude", "claude-fable-5-2", "prefix", 8.0, 40.0, Some(0.20), Some(10.0), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-mythos-5-2", "prefix", 8.0, 40.0, Some(0.20), Some(10.0), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-fable-5-1", "prefix", 10.0, 50.0, Some(0.25), Some(12.5), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-mythos-5-1", "prefix", 10.0, 50.0, Some(0.25), Some(12.5), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-fable-5", "prefix", 10.0, 50.0, Some(1.0), Some(12.5), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-mythos-5", "prefix", 10.0, 50.0, Some(1.0), Some(12.5), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-mythos-preview", "prefix", 10.0, 50.0, Some(1.0), Some(12.5), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-opus-5-5", "prefix", 4.0, 20.0, Some(0.20), Some(5.0), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-opus-5", "prefix", 5.0, 25.0, Some(0.50), Some(6.25), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-opus-4-8", "prefix", 5.0, 25.0, Some(0.50), Some(6.25), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-opus-4-7", "prefix", 5.0, 25.0, Some(0.50), Some(6.25), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-opus-4-6", "prefix", 5.0, 25.0, Some(0.50), Some(6.25), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-opus-4-5", "prefix", 5.0, 25.0, Some(0.50), Some(6.25), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-opus-4", "prefix", 15.0, 75.0, Some(1.50), Some(18.75), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-sonnet-5-5", "prefix", 2.0, 10.0, Some(0.10), Some(2.5), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-sonnet-5", "prefix", 2.0, 10.0, Some(0.20), Some(2.5), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-sonnet-4", "prefix", 3.0, 15.0, Some(0.30), Some(3.75), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-haiku-5-5", "prefix", 0.50, 2.50, Some(0.05), Some(0.625), CLAUDE_HAIKU55_SRC, "2026-12-19", "2027-03-19"),
    ("claude", "claude-haiku-4-5", "prefix", 1.0, 5.0, Some(0.10), Some(1.25), CLAUDE_SRC, "2026-12-19", "2027-03-19"),
    // DeepSeek direct: cache_usage::deepseek_rates (peak, no cache-write charge).
    ("deepseek", "deepseek-v4-1-flash", "prefix", 0.30, 1.20, Some(0.006), Some(0.0), DEEPSEEK_SRC, "2026-12-19", "2027-03-19"),
    ("deepseek", "deepseek-v4-flash", "prefix", 0.30, 1.20, Some(0.006), Some(0.0), DEEPSEEK_SRC, "2026-12-19", "2027-03-19"),
    ("deepseek", "deepseek-v4-pro", "prefix", 1.32, 3.96, Some(0.044), Some(0.0), DEEPSEEK_SRC, "2026-12-19", "2027-03-19"),
    // pricing::builtin_official_rates. Cache prices that equal the 0.25x /
    // 1x / 1.25x fallback pattern are left NULL (not known).
    ("gemini", "gemini-3-5-flash-lite", "exact", 0.30, 2.50, Some(0.03), None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("gemini", "gemini-3-6-flash", "exact", 0.75, 3.75, Some(0.075), None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("openrouter", "openai/gpt-4-1", "exact", 2.00, 8.00, None, None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("openrouter", "openai/gpt-4-1-mini", "exact", 0.40, 1.60, None, None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("openrouter", "anthropic/claude-sonnet-5", "exact", 3.00, 15.00, Some(0.30), None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("openrouter", "deepseek/deepseek-v4-1-flash-1214", "exact", 0.14, 0.28, Some(0.014), None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("openrouter", "qwen/qwen3-8-max-prime", "exact", 0.40, 1.60, Some(0.08), None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("openrouter", "minimax/minimax-m3", "exact", 0.30, 1.20, Some(0.03), None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("openrouter", "xiaomi/mimo-7b-rl", "exact", 0.10, 0.30, None, None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("openai", "gpt-4-1", "exact", 2.00, 8.00, None, None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("openai", "gpt-4-1-mini", "exact", 0.40, 1.60, None, None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("azure_foundry", "gpt-4-1", "exact", 2.00, 8.00, None, None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("bedrock", "anthropic-claude-sonnet-5-v1:0", "exact", 3.00, 15.00, Some(0.30), None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("minimax", "minimax-m3", "exact", 0.30, 1.20, Some(0.03), None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("qwen", "qwen3-8-max-prime", "exact", 0.40, 1.60, Some(0.08), None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("databricks", "llama-3-3-70b-instruct", "exact", 0.50, 1.50, None, None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("databricks", "databricks-llama-3-3-70b-instruct", "exact", 0.50, 1.50, None, None, REPO_SRC, "2026-12-21", "2027-03-21"),
    ("opencode", "deepseek-v4-1-flash-free", "exact", 0.0, 0.0, Some(0.0), Some(0.0), REPO_SRC, "2026-12-21", "2027-03-21"),
];

pub fn seed_rows() -> Vec<PriceRow> {
    SEEDS
        .iter()
        .map(|s| PriceRow {
            provider: s.0.into(),
            model_pattern: s.1.into(),
            match_kind: s.2.into(),
            input_per_m: s.3,
            output_per_m: s.4,
            cache_read_per_m: s.5,
            cache_write_per_m: s.6,
            source: s.7.into(),
            effective_from: s.8.into(),
            expires_on: s.9.into(),
        })
        .collect()
}

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS model_prices (
            provider TEXT NOT NULL,
            model_pattern TEXT NOT NULL,
            match_kind TEXT NOT NULL CHECK (match_kind IN ('exact', 'prefix')),
            input_per_m REAL NOT NULL,
            output_per_m REAL NOT NULL,
            cache_read_per_m REAL,
            cache_write_per_m REAL,
            source TEXT NOT NULL,
            effective_from TEXT NOT NULL,
            expires_on TEXT NOT NULL,
            PRIMARY KEY (provider, model_pattern)
        );
        "#,
    )?;
    // Seeds never overwrite a row the owner (or a sync) already wrote.
    for r in seed_rows() {
        insert(conn, &r, false)?;
    }
    Ok(())
}

fn insert(conn: &Connection, r: &PriceRow, replace: bool) -> rusqlite::Result<usize> {
    let verb = if replace { "INSERT OR REPLACE" } else { "INSERT OR IGNORE" };
    conn.execute(
        &format!(
            "{} INTO model_prices (provider, model_pattern, match_kind, input_per_m, output_per_m, cache_read_per_m, cache_write_per_m, source, effective_from, expires_on)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            verb
        ),
        params![
            r.provider,
            r.model_pattern,
            r.match_kind,
            r.input_per_m,
            r.output_per_m,
            r.cache_read_per_m,
            r.cache_write_per_m,
            r.source,
            r.effective_from,
            r.expires_on
        ],
    )
}

fn row_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<PriceRow> {
    Ok(PriceRow {
        provider: r.get(0)?,
        model_pattern: r.get(1)?,
        match_kind: r.get(2)?,
        input_per_m: r.get(3)?,
        output_per_m: r.get(4)?,
        cache_read_per_m: r.get(5)?,
        cache_write_per_m: r.get(6)?,
        source: r.get(7)?,
        effective_from: r.get(8)?,
        expires_on: r.get(9)?,
    })
}

const COLS: &str = "provider, model_pattern, match_kind, input_per_m, output_per_m, cache_read_per_m, cache_write_per_m, source, effective_from, expires_on";

/// Whether a prefix row's `pattern` covers `model`: the whole name, or the
/// pattern followed by `-`, `@` or `:`. A pattern that itself ends in a
/// separator covers whatever follows it. A dot belongs to a version number
/// (`x-5.1` is not `x-5`), so it is read from the name as written.
pub(crate) fn covers(pattern: &str, model: &str) -> bool {
    let written = model.trim().to_ascii_lowercase();
    // `normalize` swaps one byte for one, so positions match.
    normalize(&written).starts_with(pattern)
        && (written.len() == pattern.len()
            || pattern.ends_with(['-', '@', ':', '/'])
            || written[pattern.len()..].starts_with(['-', '@', ':']))
}

/// Whether `model` is `pattern` with only a real date (`-` or `@`, then
/// YYYYMMDD or YYYY-MM-DD) or `-latest` after it, as written.
fn dated_after(pattern: &str, model: &str) -> bool {
    let written = model.trim().to_ascii_lowercase();
    if !covers(pattern, &written) {
        return false;
    }
    let rest = &written[pattern.len()..];
    let Some(date) = rest.strip_prefix(['-', '@']) else { return false };
    let shape: String = date.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
    let real = |format| NaiveDate::parse_from_str(date, format).is_ok();
    rest == "-latest" || (shape == "00000000" && real("%Y%m%d")) || (shape == "0000-00-00" && real("%Y-%m-%d"))
}

fn rows_of(conn: &Connection, provider: &str) -> rusqlite::Result<Vec<PriceRow>> {
    let mut stmt = conn.prepare(&format!("SELECT {} FROM model_prices WHERE provider = ?1", COLS))?;
    let rows = stmt.query_map(params![provider], row_from)?.collect();
    rows
}

/// The longest row, prefix or exact, whose pattern `model` begins with, whether
/// or not it covers the name.
pub(crate) fn begun_by(conn: &Connection, provider: &str, model: &str) -> rusqlite::Result<Option<PriceRow>> {
    let norm = normalize(model);
    Ok(rows_of(conn, provider)?
        .into_iter()
        .filter(|r| norm.starts_with(&r.model_pattern))
        .max_by_key(|r| r.model_pattern.len()))
}

/// Pick the row for `model`: an exact row first, else the longest prefix row
/// that covers it. A longer row of either kind that the name begins with means
/// the shorter row does not price the name, unless the name is that row's own
/// model with a date or `-latest`. Missing, not yet effective, expired or not
/// a valid price: refused.
pub fn lookup(
    conn: &Connection,
    provider: &str,
    model: &str,
    now: DateTime<Utc>,
) -> anyhow::Result<Result<PriceRow, SpendError>> {
    let norm = normalize(model);
    let exact: Option<PriceRow> = conn
        .query_row(
            &format!("SELECT {} FROM model_prices WHERE provider = ?1 AND match_kind = 'exact' AND model_pattern = ?2", COLS),
            params![provider, norm],
            row_from,
        )
        .optional()?;
    let mut in_the_way = None;
    let row = match exact {
        Some(r) => Some(r),
        None => {
            let begun: Vec<PriceRow> =
                rows_of(conn, provider)?.into_iter().filter(|r| norm.starts_with(&r.model_pattern)).collect();
            let longest = begun.iter().max_by_key(|r| r.model_pattern.len()).map(|r| r.model_pattern.clone());
            let covering = begun
                .into_iter()
                .filter(|r| r.match_kind == "prefix" && covers(&r.model_pattern, model))
                .max_by_key(|r| r.model_pattern.len());
            match (covering, longest) {
                (Some(r), Some(longer)) if longer.len() > r.model_pattern.len() && !dated_after(&r.model_pattern, model) => {
                    in_the_way = Some((longer, r.model_pattern));
                    None
                }
                (covering, _) => covering,
            }
        }
    };
    let missing = || SpendError::NoPrice {
        provider: provider.into(),
        model: model.into(),
        local_label_host: None,
        in_the_way: in_the_way.clone(),
    };
    let Some(row) = row else { return Ok(Err(missing())) };
    let today = now.date_naive();
    let (Ok(from), Ok(until)) = (
        NaiveDate::parse_from_str(&row.effective_from, "%Y-%m-%d"),
        NaiveDate::parse_from_str(&row.expires_on, "%Y-%m-%d"),
    ) else {
        return Ok(Err(missing()));
    };
    if today >= until {
        return Ok(Err(SpendError::PriceExpired {
            provider: provider.into(),
            model: model.into(),
            expired_on: row.expires_on.clone(),
            pattern: row.model_pattern.clone(),
            match_kind: row.match_kind.clone(),
        }));
    }
    if today < from || validate(&row).is_err() {
        return Ok(Err(missing()));
    }
    Ok(Ok(row))
}

/// Prices must be finite and 0 or more; dates YYYY-MM-DD with expiry after
/// the start.
pub fn validate(r: &PriceRow) -> Result<(), String> {
    let ok = |v: f64| v.is_finite() && v >= 0.0;
    if r.provider.trim().is_empty() || r.model_pattern.trim().is_empty() {
        return Err("provider and model are required".into());
    }
    if r.match_kind != "exact" && r.match_kind != "prefix" {
        return Err("match_kind must be \"exact\" or \"prefix\"".into());
    }
    if !ok(r.input_per_m) || !ok(r.output_per_m) {
        return Err("input and output prices must be numbers of 0 or more".into());
    }
    if r.cache_read_per_m.is_some_and(|v| !ok(v)) || r.cache_write_per_m.is_some_and(|v| !ok(v)) {
        return Err("cache prices must be numbers of 0 or more, or empty".into());
    }
    let from = NaiveDate::parse_from_str(&r.effective_from, "%Y-%m-%d").map_err(|_| "effective_from must be YYYY-MM-DD")?;
    let until = NaiveDate::parse_from_str(&r.expires_on, "%Y-%m-%d").map_err(|_| "expires_on must be YYYY-MM-DD")?;
    if until <= from {
        return Err("expires_on must be after effective_from".into());
    }
    if r.source.trim().is_empty() {
        return Err("source is required (where the price came from)".into());
    }
    Ok(())
}

pub fn list(db: &crate::db::Database) -> anyhow::Result<Vec<PriceRow>> {
    db.with_conn(|c| {
        let mut stmt = c.prepare(&format!("SELECT {} FROM model_prices ORDER BY provider, model_pattern", COLS))?;
        let rows = stmt.query_map([], row_from)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// Owner write (replaces the row for the same provider + pattern).
pub fn upsert(db: &crate::db::Database, mut r: PriceRow) -> Result<PriceRow, String> {
    r.model_pattern = normalize(&r.model_pattern);
    validate(&r)?;
    db.with_conn(|c| Ok(insert(c, &r, true)?)).map_err(|e| e.to_string())?;
    Ok(r)
}

/// After an owner-triggered OpenRouter catalog sync: store its prices as
/// `openrouter` rows valid for 7 days. Rows the owner entered are kept.
pub fn record_openrouter_sync(db: &crate::db::Database, models: &[crate::pricing::ModelPricing]) -> anyhow::Result<usize> {
    let today = Utc::now().date_naive();
    let from = today.format("%Y-%m-%d").to_string();
    let until = (today + chrono::Days::new(7)).format("%Y-%m-%d").to_string();
    let source = format!("OpenRouter live catalog (openrouter.ai/api/v1/models), synced {}", from);
    db.with_conn(|c| {
        let mut n = 0;
        for m in models.iter().filter(|m| m.source == "openrouter_live_catalog") {
            let row = PriceRow {
                provider: "openrouter".into(),
                model_pattern: normalize(&m.model_id),
                match_kind: "exact".into(),
                input_per_m: m.input_per_m,
                output_per_m: m.output_per_m,
                cache_read_per_m: m.cache_read_per_m,
                cache_write_per_m: m.cache_write_per_m,
                source: source.clone(),
                effective_from: from.clone(),
                expires_on: until.clone(),
            };
            if validate(&row).is_err() {
                continue;
            }
            let owner_row: bool = c
                .query_row(
                    "SELECT 1 FROM model_prices WHERE provider = ?1 AND model_pattern = ?2 AND source LIKE '%(entered by %'",
                    params![row.provider, row.model_pattern],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            if !owner_row {
                n += insert(c, &row, true)?;
            }
        }
        Ok(n)
    })
}

/// Cost of a finished call from its row: uncached prompt tokens at the
/// input price, cache reads / writes at their price or, when NULL, at the
/// input price, output at the output price.
pub fn cost_of(p: &PriceRow, m: &GenerationMetrics) -> f64 {
    let read = m.cached_tokens.max(0);
    let write = m.cache_write_tokens.max(0);
    let uncached = (m.input_tokens - read - write).max(0);
    let micro = uncached as f64 * p.input_per_m
        + read as f64 * p.cache_read_per_m.unwrap_or(p.input_per_m)
        + write as f64 * p.cache_write_per_m.unwrap_or(p.input_per_m)
        + m.output_tokens.max(0) as f64 * p.output_per_m;
    micro.round() / 1_000_000.0
}
