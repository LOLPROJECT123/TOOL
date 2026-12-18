//! Persistent, scoped, redacted memory store (#52).
//!
//! * Every row belongs to exactly one [`MemoryScope`]. Reads take a
//!   [`ReadAllowList`] that the gateway builds; there is no "all scopes"
//!   constructor, and an empty list is refused.
//! * The scope filter is applied in SQL before anything is ranked. FTS5
//!   `MATCH` is only used to find candidate rows (and per-term document
//!   counts) inside the permitted scopes; the query is turned into quoted
//!   tokens, so FTS5 operators, column filters and quotes in user text have no
//!   effect. FTS5's own `bm25()` is not used because it takes its IDF and
//!   average-length statistics from the whole table: rows in other scopes
//!   would change the scores. Okapi BM25 is computed here from statistics of
//!   the permitted rows only, so other scopes never influence scores,
//!   snippets or neighbouring turns.
//! * Every write (title, category, content, tags) goes through
//!   `sandbox::redact_persisted`. Rows from the legacy `project_memories` and
//!   `superbot_memories` tables are copied in redacted, and the legacy rows
//!   themselves are redacted in place (not deleted); the count is logged.
//!
//! Limitation: the HTTP API has a single shared bearer token, so these scopes
//! separate *model contexts the gateway assembles* (one bot's prompt does not
//! see another bot's notes), not API callers. Any holder of the token can
//! still read or write any scope through the API routes.

use super::tokenize;
use crate::sandbox::redact_persisted;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, params_from_iter, types::Value, Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

const BM25_K1: f64 = 1.5;
const BM25_B: f64 = 0.75;
pub const MAX_SCOPE_ID_LEN: usize = 128;
const MAX_ALLOWED_SCOPES: usize = 8;
const MAX_QUERY_TERMS: usize = 32;
const CANDIDATE_CAP: usize = 5000;
const MAX_LIMIT: usize = 50;
const SNIPPET_CHARS: usize = 160;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum MemoryScope {
    /// Project-wide notes (the old `project_memories`).
    Global,
    /// One bot's notes (the old `superbot_memories`).
    Bot(String),
    /// One session's turns.
    Session(String),
}

impl MemoryScope {
    fn kind(&self) -> &'static str {
        match self {
            MemoryScope::Global => "global",
            MemoryScope::Bot(_) => "bot",
            MemoryScope::Session(_) => "session",
        }
    }

    fn id(&self) -> &str {
        match self {
            MemoryScope::Global => "",
            MemoryScope::Bot(id) | MemoryScope::Session(id) => id,
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            MemoryScope::Global => Ok(()),
            MemoryScope::Bot(id) | MemoryScope::Session(id) => validate_scope_id(id),
        }
    }

    fn from_row(kind: &str, id: &str) -> rusqlite::Result<Self> {
        Ok(match kind {
            "global" => MemoryScope::Global,
            "bot" => MemoryScope::Bot(id.to_string()),
            _ => MemoryScope::Session(id.to_string()),
        })
    }
}

/// Scope ids are opaque identifiers chosen by the gateway: non-empty, at most
/// 128 characters of `[A-Za-z0-9_.:-]`.
pub fn validate_scope_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= MAX_SCOPE_ID_LEN
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'));
    if ok {
        Ok(())
    } else {
        Err(anyhow!("invalid memory scope id"))
    }
}

/// The scopes one read may see. Built by the gateway for the context it is
/// assembling, never taken from model output. No constructor means "all".
#[derive(Debug, Clone)]
pub struct ReadAllowList {
    scopes: Vec<MemoryScope>,
}

impl ReadAllowList {
    pub fn new(scopes: Vec<MemoryScope>) -> Result<Self> {
        if scopes.is_empty() {
            return Err(anyhow!("memory read allow-list is empty"));
        }
        if scopes.len() > MAX_ALLOWED_SCOPES {
            return Err(anyhow!("memory read allow-list is too long"));
        }
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for s in scopes {
            s.validate()?;
            if seen.insert(s.clone()) {
                out.push(s);
            }
        }
        Ok(Self { scopes: out })
    }

    pub fn only(scope: MemoryScope) -> Result<Self> {
        Self::new(vec![scope])
    }

    pub fn permits(&self, scope: &MemoryScope) -> bool {
        self.scopes.contains(scope)
    }

    /// `((m.scope_kind = ? AND m.scope_id = ?) OR ...)` plus its parameters.
    fn sql_filter(&self) -> (String, Vec<Value>) {
        let mut parts = Vec::new();
        let mut vals = Vec::new();
        for s in &self.scopes {
            parts.push("(m.scope_kind = ? AND m.scope_id = ?)");
            vals.push(Value::Text(s.kind().to_string()));
            vals.push(Value::Text(s.id().to_string()));
        }
        (format!("({})", parts.join(" OR ")), vals)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MemoryItem {
    pub id: String,
    pub scope: MemoryScope,
    pub category: String,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub thread_id: Option<String>,
    pub seq: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct NewMemory {
    pub scope: MemoryScope,
    pub category: String,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    /// Groups turns (e.g. a session log) for neighbour expansion.
    pub thread_id: Option<String>,
    pub seq: Option<i64>,
}

impl NewMemory {
    pub fn note(scope: MemoryScope, content: &str) -> Self {
        Self {
            scope,
            category: "note".into(),
            title: String::new(),
            content: content.to_string(),
            tags: Vec::new(),
            thread_id: None,
            seq: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoredMemory {
    pub item: MemoryItem,
    pub score: f64,
    pub snippet: String,
    pub prev_context: Option<String>,
    pub next_context: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct BackfillReport {
    pub copied: usize,
    pub already_present: usize,
    pub legacy_rows_redacted: usize,
    pub skipped_invalid_scope: usize,
}

#[derive(Debug, Clone, Copy)]
enum LegacyTable {
    ProjectMemories,
    SuperbotMemories,
}

#[derive(Clone)]
pub struct MemoryStore {
    conn: Arc<Mutex<Connection>>,
}

const SELECT_COLS: &str = "m.rid, m.id, m.scope_kind, m.scope_id, m.category, m.title, m.content, \
     m.tags_json, m.thread_id, m.seq, m.ts_unix, m.created_at";

struct Row {
    rid: i64,
    ts_unix: i64,
    item: MemoryItem,
}

fn read_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let kind: String = r.get(2)?;
    let sid: String = r.get(3)?;
    let tags_json: String = r.get(7)?;
    Ok(Row {
        rid: r.get(0)?,
        ts_unix: r.get(10)?,
        item: MemoryItem {
            id: r.get(1)?,
            scope: MemoryScope::from_row(&kind, &sid)?,
            category: r.get(4)?,
            title: r.get(5)?,
            content: r.get(6)?,
            tags: serde_json::from_str(&tags_json).unwrap_or_default(),
            thread_id: r.get(8)?,
            seq: r.get(9)?,
            created_at: r.get(11)?,
        },
    })
}

/// Quote one token as an FTS5 string so operators and column filters in
/// user text are inert.
fn fts_phrase(token: &str) -> String {
    format!("\"{}\"", token.replace('"', "\"\""))
}

fn index_tokens(title: &str, content: &str, tags: &[String]) -> Vec<String> {
    tokenize(&format!("{} {} {}", title, content, tags.join(" ")))
}

fn snippet_for(content: &str, terms: &[String]) -> String {
    let lower = content.to_lowercase();
    // Byte offsets only line up when lowercasing kept the length.
    let start = if lower.len() == content.len() {
        terms
            .iter()
            .filter_map(|t| lower.find(t.as_str()))
            .min()
            .unwrap_or(0)
    } else {
        0
    };
    let mut start = start.saturating_sub(SNIPPET_CHARS / 4);
    while !content.is_char_boundary(start) {
        start -= 1;
    }
    let s: String = content[start..].chars().take(SNIPPET_CHARS).collect();
    if start > 0 {
        format!("…{}", s)
    } else {
        s
    }
}

impl MemoryStore {
    pub fn open(db_path: &Path) -> Result<Self> {
        let conn = Connection::open(db_path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // Overwritten or deleted cells are zeroed, so redacting a legacy row
        // in place does not leave the old secret bytes in free pages.
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS memory_items (
                rid INTEGER PRIMARY KEY,
                id TEXT NOT NULL UNIQUE,
                scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global', 'bot', 'session')),
                scope_id TEXT NOT NULL,
                category TEXT NOT NULL,
                title TEXT NOT NULL,
                content TEXT NOT NULL,
                tags_json TEXT NOT NULL,
                thread_id TEXT,
                seq INTEGER,
                doc_len INTEGER NOT NULL,
                ts_unix INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                source TEXT NOT NULL,
                source_id TEXT NOT NULL,
                UNIQUE (source, source_id)
            );
            CREATE INDEX IF NOT EXISTS idx_memory_scope ON memory_items(scope_kind, scope_id, created_at);
            CREATE INDEX IF NOT EXISTS idx_memory_thread ON memory_items(scope_kind, scope_id, thread_id, seq);
            CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(toks, tokenize = 'unicode61 remove_diacritics 0');",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Store a memory in `m.scope`. Text is redacted before it is stored or
    /// indexed.
    pub fn remember(&self, m: NewMemory) -> Result<MemoryItem> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = Uuid::new_v4().to_string();
        let item = insert_item(&tx, m, "native", &id, Utc::now())?
            .ok_or_else(|| anyhow!("memory id collision"))?;
        tx.commit()?;
        Ok(item)
    }

    /// Newest items in the permitted scopes.
    pub fn list(&self, allow: &ReadAllowList, limit: usize) -> Result<Vec<MemoryItem>> {
        let conn = self.conn.lock().unwrap();
        let (filter, vals) = allow.sql_filter();
        let sql = format!(
            "SELECT {SELECT_COLS} FROM memory_items m WHERE {filter} \
             ORDER BY m.created_at DESC, m.rid DESC LIMIT {}",
            limit.min(i64::MAX as usize)
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(vals), read_row)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?.item);
        }
        Ok(out)
    }

    /// BM25 recall restricted to `allow`. Statistics (document count, average
    /// length, document frequency, newest timestamp) come from permitted rows
    /// only.
    pub fn recall(
        &self,
        allow: &ReadAllowList,
        query: &str,
        limit: usize,
        include_neighbors: bool,
    ) -> Result<Vec<ScoredMemory>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = limit.min(MAX_LIMIT);
        let mut terms: Vec<String> = Vec::new();
        for t in tokenize(query) {
            if !terms.contains(&t) {
                terms.push(t);
            }
            if terms.len() >= MAX_QUERY_TERMS {
                break;
            }
        }
        if terms.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.conn.lock().unwrap();
        let (filter, fvals) = allow.sql_filter();

        let (n, total_len, max_ts): (i64, i64, i64) = conn.query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM(m.doc_len), 0), COALESCE(MAX(m.ts_unix), 1) \
                 FROM memory_items m WHERE {filter}"
            ),
            params_from_iter(fvals.clone()),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if n == 0 {
            return Ok(Vec::new());
        }
        let n_f = n as f64;
        let avgdl = (total_len as f64 / n_f).max(1.0);
        let max_ts = max_ts.max(1) as f64;

        // CROSS JOIN pins memory_fts as the outer loop: one FTS lookup, then a
        // rowid probe per hit. A plain JOIN lets the planner walk the scope
        // index and re-run MATCH per row, which is ~1000x slower.
        let join = "FROM memory_fts CROSS JOIN memory_items m ON m.rid = memory_fts.rowid \
                    WHERE memory_fts MATCH ?";
        let mut idf: HashMap<&str, f64> = HashMap::new();
        {
            let mut stmt =
                conn.prepare(&format!("SELECT COUNT(*) {join} AND {filter}"))?;
            for t in &terms {
                let mut vals = vec![Value::Text(fts_phrase(t))];
                vals.extend(fvals.iter().cloned());
                let df: i64 = stmt.query_row(params_from_iter(vals), |r| r.get(0))?;
                let df = df as f64;
                idf.insert(t.as_str(), (((n_f - df + 0.5) / (df + 0.5)) + 1.0).ln());
            }
        }

        let match_expr = terms
            .iter()
            .map(|t| fts_phrase(t))
            .collect::<Vec<_>>()
            .join(" OR ");
        let mut vals = vec![Value::Text(match_expr)];
        vals.extend(fvals.iter().cloned());
        let mut stmt = conn.prepare(&format!(
            "SELECT {SELECT_COLS}, memory_fts.toks {join} AND {filter} \
             ORDER BY m.rid DESC LIMIT {CANDIDATE_CAP}"
        ))?;
        let rows = stmt.query_map(params_from_iter(vals), |r| {
            Ok((read_row(r)?, r.get::<_, String>(12)?))
        })?;

        let q_lower = query.trim().to_lowercase();
        let mut ranked: Vec<(f64, Row)> = Vec::new();
        for row in rows {
            let (row, toks) = row?;
            if !allow.permits(&row.item.scope) {
                continue; // defence in depth; the SQL filter already did this
            }
            let mut tf: HashMap<&str, usize> = HashMap::new();
            let mut dl = 0usize;
            for tok in toks.split_whitespace() {
                dl += 1;
                *tf.entry(tok).or_insert(0) += 1;
            }
            let dl = dl as f64;
            let mut score = 0.0;
            for t in &terms {
                if let Some(&f) = tf.get(t.as_str()) {
                    let f = f as f64;
                    let denom = f + BM25_K1 * (1.0 - BM25_B + BM25_B * (dl / avgdl));
                    score += idf[t.as_str()] * ((f * (BM25_K1 + 1.0)) / denom);
                }
            }
            if q_lower.len() >= 4 && row.item.content.to_lowercase().contains(&q_lower) {
                score += 2.5;
            }
            score += (row.ts_unix.max(0) as f64 / max_ts) * 0.05;
            ranked.push((score, row));
        }
        ranked.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.1.rid.cmp(&a.1.rid))
        });
        ranked.truncate(limit);

        let mut out = Vec::new();
        for (score, row) in ranked {
            let item = row.item;
            let (prev_context, next_context) = match (include_neighbors, &item.thread_id, item.seq)
            {
                (true, Some(thread), Some(seq)) => (
                    neighbour(&conn, &item.scope, thread, seq - 1)?,
                    neighbour(&conn, &item.scope, thread, seq + 1)?,
                ),
                _ => (None, None),
            };
            out.push(ScoredMemory {
                snippet: snippet_for(&item.content, &terms),
                item,
                score,
                prev_context,
                next_context,
            });
        }
        Ok(out)
    }

    pub fn backfill_project_memories(&self) -> Result<BackfillReport> {
        self.backfill(LegacyTable::ProjectMemories)
    }

    pub fn backfill_bot_memories(&self) -> Result<BackfillReport> {
        self.backfill(LegacyTable::SuperbotMemories)
    }

    /// Copy legacy rows into the scoped store (redacted), then redact the
    /// legacy rows in place. Idempotent: copies are keyed by (table, row id)
    /// and rows that are already clean are not rewritten.
    fn backfill(&self, table: LegacyTable) -> Result<BackfillReport> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut report = BackfillReport::default();
        let (source, select) = match table {
            LegacyTable::ProjectMemories => (
                "project_memories",
                "SELECT id, '', category, title, content, tags_json, created_at \
                 FROM project_memories ORDER BY created_at, id",
            ),
            LegacyTable::SuperbotMemories => (
                "superbot_memories",
                "SELECT id, bot_id, '', '', content, '[]', created_at \
                 FROM superbot_memories ORDER BY created_at, id",
            ),
        };
        type Legacy = (String, String, String, String, String, String, String);
        let legacy: Vec<Legacy> = {
            let mut stmt = tx.prepare(select)?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };

        for (id, bot_id, category, title, content, tags_json, created_at) in legacy {
            let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
            let scope = match table {
                LegacyTable::ProjectMemories => Some(MemoryScope::Global),
                LegacyTable::SuperbotMemories => {
                    let s = MemoryScope::Bot(bot_id.clone());
                    s.validate().ok().map(|_| s)
                }
            };
            match scope {
                Some(scope) => {
                    let when = DateTime::parse_from_rfc3339(&created_at)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now());
                    let m = NewMemory {
                        scope,
                        category: if category.is_empty() { "note".into() } else { category.clone() },
                        title: title.clone(),
                        content: content.clone(),
                        tags: tags.clone(),
                        thread_id: None,
                        seq: None,
                    };
                    let new_id = Uuid::new_v4().to_string();
                    match insert_item_keyed(&tx, m, source, &id, &new_id, when, &created_at)? {
                        Some(_) => report.copied += 1,
                        None => report.already_present += 1,
                    }
                }
                None => report.skipped_invalid_scope += 1,
            }

            // Redact the legacy row in place; it is no longer read, but it
            // must not keep a secret at rest.
            let r_content = redact_persisted(&content);
            let r_title = redact_persisted(&title);
            let r_category = redact_persisted(&category);
            let r_tags: Vec<String> = tags.iter().map(|t| redact_persisted(t)).collect();
            let changed = r_content != content
                || r_title != title
                || r_category != category
                || r_tags != tags;
            if changed {
                match table {
                    LegacyTable::ProjectMemories => tx.execute(
                        "UPDATE project_memories SET category = ?1, title = ?2, content = ?3, tags_json = ?4 WHERE id = ?5",
                        params![r_category, r_title, r_content, serde_json::to_string(&r_tags)?, id],
                    )?,
                    LegacyTable::SuperbotMemories => tx.execute(
                        "UPDATE superbot_memories SET content = ?1 WHERE id = ?2",
                        params![r_content, id],
                    )?,
                };
                report.legacy_rows_redacted += 1;
            }
        }
        tx.commit()?;
        if report.legacy_rows_redacted > 0 || report.skipped_invalid_scope > 0 {
            tracing::warn!(
                table = source,
                redacted_in_place = report.legacy_rows_redacted,
                skipped_invalid_scope = report.skipped_invalid_scope,
                "memory backfill redacted secrets in legacy rows (rows kept, secret text replaced)"
            );
        }
        Ok(report)
    }
}

fn neighbour(
    conn: &Connection,
    scope: &MemoryScope,
    thread: &str,
    seq: i64,
) -> Result<Option<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT content FROM memory_items WHERE scope_kind = ?1 AND scope_id = ?2 \
         AND thread_id = ?3 AND seq = ?4 ORDER BY rid DESC LIMIT 1",
    )?;
    let mut rows = stmt.query(params![scope.kind(), scope.id(), thread, seq])?;
    Ok(match rows.next()? {
        Some(r) => Some(r.get(0)?),
        None => None,
    })
}

fn insert_item(
    tx: &rusqlite::Transaction<'_>,
    m: NewMemory,
    source: &str,
    id: &str,
    when: DateTime<Utc>,
) -> Result<Option<MemoryItem>> {
    let created_at = when.to_rfc3339();
    insert_item_keyed(tx, m, source, id, id, when, &created_at)
}

#[allow(clippy::too_many_arguments)]
fn insert_item_keyed(
    tx: &rusqlite::Transaction<'_>,
    m: NewMemory,
    source: &str,
    source_id: &str,
    id: &str,
    when: DateTime<Utc>,
    created_at: &str,
) -> Result<Option<MemoryItem>> {
    m.scope.validate()?;
    if let Some(t) = &m.thread_id {
        validate_scope_id(t)?;
    }
    let item = MemoryItem {
        id: id.to_string(),
        scope: m.scope,
        category: redact_persisted(&m.category),
        title: redact_persisted(&m.title),
        content: redact_persisted(&m.content),
        tags: m.tags.iter().map(|t| redact_persisted(t)).collect(),
        thread_id: m.thread_id,
        seq: m.seq,
        created_at: created_at.to_string(),
    };
    let toks = index_tokens(&item.title, &item.content, &item.tags);
    let changed = tx.execute(
        "INSERT OR IGNORE INTO memory_items (id, scope_kind, scope_id, category, title, content, \
         tags_json, thread_id, seq, doc_len, ts_unix, created_at, source, source_id) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            item.id,
            item.scope.kind(),
            item.scope.id(),
            item.category,
            item.title,
            item.content,
            serde_json::to_string(&item.tags)?,
            item.thread_id,
            item.seq,
            toks.len() as i64,
            when.timestamp(),
            item.created_at,
            source,
            source_id
        ],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    let rid = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO memory_fts (rowid, toks) VALUES (?1, ?2)",
        params![rid, toks.join(" ")],
    )?;
    Ok(Some(item))
}

/// `remember` tool. The scope is supplied by the gateway for the context it
/// is running (never parsed from model output). There is no model tool loop
/// in the gateway yet, so nothing calls this today.
#[allow(dead_code)]
pub fn remember_tool(store: &MemoryStore, scope: &MemoryScope, text: &str) -> Result<serde_json::Value> {
    let item = store.remember(NewMemory::note(scope.clone(), text))?;
    Ok(serde_json::json!({ "stored": true, "id": item.id }))
}

/// `recall` tool. The allow-list is supplied by the gateway; the model only
/// supplies the query text.
#[allow(dead_code)]
pub fn recall_tool(
    store: &MemoryStore,
    allow: &ReadAllowList,
    query: &str,
    limit: usize,
) -> Result<serde_json::Value> {
    let hits = store.recall(allow, query, limit, true)?;
    Ok(serde_json::json!({
        "results": hits.iter().map(|h| serde_json::json!({
            "snippet": h.snippet,
            "score": h.score,
            "before": h.prev_context,
            "after": h.next_context,
        })).collect::<Vec<_>>()
    }))
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
