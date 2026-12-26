//! Usage report (#48): who used paid models, and how much input each chat read
//! again from the provider's cache. Read only, over `spend_ledger` and
//! `usage_ledger`, with no table or index of its own.
//!
//! Amounts and settled or unconfirmed mean what they mean for a bot's monthly
//! limit (`spend::month_cap`). What is not known stays `None`: it is never
//! added up as 0.

pub mod routes;
#[cfg(test)]
mod tests;

pub use routes::routes;

use crate::context_view::store::clean_name;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, types::Value, Connection};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;

/// The newest rows of each ledger that are read.
pub const MAX_ROWS: usize = 20_000;
/// The groups of each list that are answered.
pub const MAX_GROUPS: usize = 100;
/// Characters of a chat title.
const TITLE_CHARS: i64 = 200;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub rows: usize,
    pub groups: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { rows: MAX_ROWS, groups: MAX_GROUPS }
    }
}

/// The report's own connection: it cannot write, and it does not take the
/// gateway's database lock.
pub(crate) fn open_read(db_path: &Path) -> anyhow::Result<Connection> {
    crate::usage_meter::store::open_read(db_path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    You,
    Bot,
    Agent,
    Phone,
    Other,
}

#[derive(Debug, Serialize)]
pub struct Actor {
    pub kind: ActorKind,
    pub name: Option<String>,
    pub calls: i64,
    /// `None`: there are settled calls and no amount of them can be read.
    pub settled_usd: Option<f64>,
    pub unconfirmed_calls: i64,
    /// An upper bound. `None`: one of the amounts is not known.
    pub unconfirmed_usd_max: Option<f64>,
    /// Calls whose stored amount is not a number of 0 or more.
    pub not_readable: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    Chat,
    /// All temporary chats together.
    Temporary,
    /// Calls that belong to no saved chat.
    Other,
}

#[derive(Debug, Serialize)]
pub struct ChatUse {
    pub kind: ChatKind,
    /// The chat's title, for `Chat` only.
    pub title: Option<String>,
    pub calls: i64,
    pub not_reported_calls: i64,
    /// Over the calls that reported cache use; `None` when none did.
    pub input_tokens: Option<i64>,
    pub cached_tokens: Option<i64>,
    /// Calls that reported cache use with token counts that cannot be read.
    pub not_readable: i64,
}

#[derive(Debug, Serialize)]
pub struct Section<T> {
    pub rows: Vec<T>,
    pub groups_left_out: usize,
    /// Calls of the period may be older than the rows that were read.
    pub older_rows_left_out: bool,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub days: i64,
    pub from: String,
    pub by_actor: Section<Actor>,
    pub by_chat: Section<ChatUse>,
}

/// Both lists, read in one transaction so they fit together.
pub fn report(conn: &Connection, now: DateTime<Utc>, days: i64, limits: Limits) -> anyhow::Result<Report> {
    // Stored stamps are UTC RFC 3339, so text order is time order.
    let from = (now - Duration::days(days)).to_rfc3339();
    let tx = conn.unchecked_transaction()?;
    let by_actor = by_actor(&tx, &from, limits)?;
    let by_chat = by_chat(&tx, &from, limits)?;
    drop(tx);
    Ok(Report { days, from, by_actor, by_chat })
}

fn amount(v: &Value) -> Option<f64> {
    match v {
        Value::Real(x) if x.is_finite() && *x >= 0.0 => Some(*x),
        Value::Integer(i) if *i >= 0 => Some(*i as f64),
        _ => None,
    }
}

fn dollars(v: f64) -> Option<f64> {
    let rounded = (v * 1e9).round() / 1e9;
    rounded.is_finite().then_some(rounded)
}

/// Add `v`, unless the sum could then no longer be answered as a number.
fn add(sum: &mut f64, v: f64) -> bool {
    let next = *sum + v;
    let answerable = dollars(next).is_some();
    if answerable {
        *sum = next;
    }
    answerable
}

/// Whether a ledger row is a call the first list counts. Carried-over spend
/// has no real date, and a call refused before it was sent is no call.
fn listed(paid: bool, run: &str, source: Option<&str>) -> bool {
    paid && run != "carryover" && source != Some("not sent")
}

#[derive(Default)]
struct Spent {
    name: Option<String>,
    calls: i64,
    settled: f64,
    settled_read: i64,
    settled_unread: i64,
    unconfirmed_calls: i64,
    unconfirmed: f64,
    bound_unknown: bool,
    not_readable: i64,
}

/// The actor a ledger row's principal stands for, and the key its rows are
/// added up under.
fn actor_of(principal: &str) -> (ActorKind, String, Option<String>) {
    if principal == "owner" || principal.starts_with("owner:") {
        return (ActorKind::You, String::new(), None);
    }
    for (prefix, kind) in [("bot:", ActorKind::Bot), ("agent:", ActorKind::Agent), ("phone:", ActorKind::Phone)] {
        if let Some(rest) = principal.strip_prefix(prefix) {
            // A bot's monthly limit does not tell capitals apart either.
            let key = if kind == ActorKind::Bot { rest.to_ascii_lowercase() } else { rest.to_string() };
            return (kind, key, Some(clean_name(rest)));
        }
    }
    (ActorKind::Other, principal.to_string(), Some(clean_name(principal)))
}

fn by_actor(conn: &Connection, from: &str, limits: Limits) -> anyhow::Result<Section<Actor>> {
    let mut stmt = conn.prepare(
        "SELECT principal, paid, status, actual_usd, reserved_usd, price_source, run_id, created_at
         FROM spend_ledger ORDER BY rowid DESC LIMIT ?1",
    )?;
    let mut rows = stmt.query(params![limits.rows as i64 + 1])?;
    let mut groups: HashMap<(u8, String), (ActorKind, Spent)> = HashMap::new();
    let (mut read, mut older_rows_left_out) = (0usize, false);
    while let Some(row) = rows.next()? {
        let created: String = row.get(7)?;
        let paid: bool = row.get(1)?;
        let run: String = row.get(6)?;
        let source: Option<String> = row.get(5)?;
        let in_period = created.as_str() >= from;
        // The first row past the limit only says whether something may be
        // missing: a row that is not listed can have a listed one behind it.
        if read == limits.rows {
            older_rows_left_out = in_period;
            break;
        }
        read += 1;
        if !in_period || !listed(paid, &run, source.as_deref()) {
            continue;
        }
        let principal: String = row.get(0)?;
        let status: String = row.get(2)?;
        let actual: Value = row.get(3)?;
        let reserved: Value = row.get(4)?;
        let (kind, key, name) = actor_of(&principal);
        let (_, g) = groups.entry((kind as u8, key)).or_insert_with(|| (kind, Spent { name, ..Spent::default() }));
        g.calls += 1;
        if status == "settled" {
            let figure = if actual == Value::Null { &reserved } else { &actual };
            if amount(figure).is_some_and(|v| add(&mut g.settled, v)) {
                g.settled_read += 1;
            } else {
                g.settled_unread += 1;
                g.not_readable += 1;
            }
        } else {
            g.unconfirmed_calls += 1;
            match amount(&reserved) {
                // Nothing held for a call that recorded a cost: its price was
                // not known, so 0 is no upper bound.
                Some(v) if v == 0.0 && actual != Value::Null => g.bound_unknown = true,
                Some(v) if add(&mut g.unconfirmed, v) => {}
                _ => {
                    g.bound_unknown = true;
                    g.not_readable += 1;
                }
            }
        }
    }
    let mut all: Vec<Actor> = groups
        .into_values()
        .map(|(kind, g)| Actor {
            kind,
            name: g.name,
            calls: g.calls,
            settled_usd: if g.settled_read == 0 && g.settled_unread > 0 { None } else { dollars(g.settled) },
            unconfirmed_calls: g.unconfirmed_calls,
            unconfirmed_usd_max: if g.bound_unknown { None } else { dollars(g.unconfirmed) },
            not_readable: g.not_readable,
        })
        .collect();
    let size = |a: &Actor| a.settled_usd.unwrap_or(0.0) + a.unconfirmed_usd_max.unwrap_or(0.0);
    // The owner's own line first, so it is never one of those left out.
    all.sort_by(|a, b| {
        (b.kind == ActorKind::You)
            .cmp(&(a.kind == ActorKind::You))
            .then_with(|| size(b).total_cmp(&size(a)))
            .then_with(|| b.calls.cmp(&a.calls))
            .then_with(|| a.name.cmp(&b.name))
    });
    let groups_left_out = all.len().saturating_sub(limits.groups);
    all.truncate(limits.groups);
    Ok(Section { rows: all, groups_left_out, older_rows_left_out })
}

#[derive(Default)]
struct Read {
    title: Option<String>,
    calls: i64,
    not_reported: i64,
    not_readable: i64,
    counted: i64,
    input: i64,
    cached: i64,
}

fn by_chat(conn: &Connection, from: &str, limits: Limits) -> anyhow::Result<Section<ChatUse>> {
    let mut stmt = conn.prepare(
        "SELECT u.session_id, substr(s.title, 1, ?2), s.id IS NOT NULL, u.input_tokens, u.cached_tokens,
                u.cache_reported = 1, u.created_at
         FROM usage_ledger u LEFT JOIN sessions s ON s.id = u.session_id
         ORDER BY u.rowid DESC LIMIT ?1",
    )?;
    let mut rows = stmt.query(params![limits.rows as i64 + 1, TITLE_CHARS])?;
    let mut groups: HashMap<(u8, String), (ChatKind, Read)> = HashMap::new();
    let (mut read, mut older_rows_left_out) = (0usize, false);
    while let Some(row) = rows.next()? {
        let created: String = row.get(6)?;
        let in_period = created.as_str() >= from;
        if read == limits.rows {
            older_rows_left_out = in_period;
            break;
        }
        read += 1;
        if !in_period {
            continue;
        }
        let session: String = row.get(0)?;
        let saved: bool = row.get(2)?;
        let (kind, key) = if session == crate::temp_chat::LABEL {
            (ChatKind::Temporary, String::new())
        } else if saved {
            (ChatKind::Chat, session)
        } else {
            (ChatKind::Other, String::new())
        };
        let title: Option<String> = if kind == ChatKind::Chat { row.get(1)? } else { None };
        let (_, g) = groups.entry((kind as u8, key)).or_insert_with(|| (kind, Read { title, ..Read::default() }));
        g.calls += 1;
        let reported: bool = row.get(5)?;
        if !reported {
            g.not_reported += 1;
            continue;
        }
        let input: Value = row.get(3)?;
        let cached: Value = row.get(4)?;
        match (input, cached) {
            (Value::Integer(i), Value::Integer(c)) if c >= 0 && i >= c => {
                g.counted += 1;
                g.input = g.input.saturating_add(i);
                g.cached = g.cached.saturating_add(c);
            }
            _ => g.not_readable += 1,
        }
    }
    let (mut chats, mut rest): (Vec<ChatUse>, Vec<ChatUse>) = groups
        .into_values()
        .map(|(kind, g)| ChatUse {
            kind,
            title: g.title,
            calls: g.calls,
            not_reported_calls: g.not_reported,
            input_tokens: (g.counted > 0).then_some(g.input),
            cached_tokens: (g.counted > 0).then_some(g.cached),
            not_readable: g.not_readable,
        })
        .partition(|c| c.kind == ChatKind::Chat);
    chats.sort_by(|a, b| {
        b.input_tokens.cmp(&a.input_tokens).then_with(|| b.calls.cmp(&a.calls)).then_with(|| a.title.cmp(&b.title))
    });
    rest.sort_by_key(|c| c.kind as u8);
    // The two shared groups are always answered.
    let room = limits.groups.saturating_sub(rest.len());
    let groups_left_out = chats.len().saturating_sub(room);
    chats.truncate(room);
    chats.append(&mut rest);
    Ok(Section { rows: chats, groups_left_out, older_rows_left_out })
}
