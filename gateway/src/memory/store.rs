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
//!   `superbot_memories` tables are copied in redacted. The legacy rows are
//!   never updated or deleted: secrets already in them stay on disk as before
//!   (cleanup would be a separate opt-in step with backup and preview), and
//!   redaction of the copies can over-redact, so the originals are kept.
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
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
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

    /// `(((m.scope_kind = ? AND m.scope_id = ?) OR ...) AND <curation gate>)`
    /// plus its parameters.
    ///
    /// The single read choke point: every reader (list, recall and its BM25
    /// statistics, durable project memory, bot memory) goes through this, so
    /// a curated note is invisible everywhere until it is approved and while
    /// it is unexpired. Rows without a curation row (ordinary and legacy
    /// memories) are unaffected.
    fn sql_filter(&self) -> (String, Vec<Value>) {
        let mut parts = Vec::new();
        let mut vals = Vec::new();
        for s in &self.scopes {
            parts.push("(m.scope_kind = ? AND m.scope_id = ?)");
            vals.push(Value::Text(s.kind().to_string()));
            vals.push(Value::Text(s.id().to_string()));
        }
        vals.push(Value::Integer(Utc::now().timestamp()));
        (format!("(({}) AND {})", parts.join(" OR "), curation::VISIBLE_SQL), vals)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryProvenance {
    #[default]
    Asserted,
    Inferred,
}

impl MemoryProvenance {
    fn as_str(self) -> &'static str {
        match self {
            MemoryProvenance::Asserted => "asserted",
            MemoryProvenance::Inferred => "inferred",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "inferred" => MemoryProvenance::Inferred,
            _ => MemoryProvenance::Asserted,
        }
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
    #[serde(default)]
    pub provenance: MemoryProvenance,
    #[serde(default)]
    pub content_sha256: String,
    #[serde(default)]
    pub superseded_by: Option<String>,
    #[serde(default)]
    pub superseded_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContradictionPair {
    pub title: String,
    pub first: MemoryItem,
    pub second: MemoryItem,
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
     m.tags_json, m.thread_id, m.seq, m.ts_unix, m.created_at, \
     m.provenance, m.content_sha256, m.superseded_by, m.superseded_at";

struct Row {
    rid: i64,
    ts_unix: i64,
    item: MemoryItem,
}

fn read_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let kind: String = r.get(2)?;
    let sid: String = r.get(3)?;
    let tags_json: String = r.get(7)?;
    let provenance: String = r.get(12)?;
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
            provenance: MemoryProvenance::parse(&provenance),
            content_sha256: r.get(13)?,
            superseded_by: r.get(14)?,
            superseded_at: r.get(15)?,
        },
    })
}

fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn migrate_supersession_and_provenance(conn: &Connection) -> Result<()> {
    let mut cols: HashSet<String> = HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(memory_items)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for r in rows {
            cols.insert(r?);
        }
    }
    for (name, ddl) in [
        (
            "provenance",
            "ALTER TABLE memory_items ADD COLUMN provenance TEXT NOT NULL DEFAULT 'asserted'",
        ),
        (
            "content_sha256",
            "ALTER TABLE memory_items ADD COLUMN content_sha256 TEXT NOT NULL DEFAULT ''",
        ),
        (
            "superseded_by",
            "ALTER TABLE memory_items ADD COLUMN superseded_by TEXT",
        ),
        (
            "superseded_at",
            "ALTER TABLE memory_items ADD COLUMN superseded_at INTEGER",
        ),
    ] {
        if !cols.contains(name) {
            conn.execute_batch(ddl)?;
        }
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_memories_superseded ON memory_items(superseded_by, superseded_at);",
    )?;
    Ok(())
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
                provenance TEXT NOT NULL DEFAULT 'asserted',
                content_sha256 TEXT NOT NULL DEFAULT '',
                superseded_by TEXT,
                superseded_at INTEGER,
                UNIQUE (source, source_id)
            );
            CREATE INDEX IF NOT EXISTS idx_memory_scope ON memory_items(scope_kind, scope_id, created_at);
            CREATE INDEX IF NOT EXISTS idx_memory_thread ON memory_items(scope_kind, scope_id, thread_id, seq);
            CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(toks, tokenize = 'unicode61 remove_diacritics 0');",
        )?;
        migrate_supersession_and_provenance(&conn)?;
        curation::migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Store a memory in `m.scope` with default [`MemoryProvenance::Asserted`].
    /// Text is redacted before it is stored or indexed.
    pub fn remember(&self, m: NewMemory) -> Result<MemoryItem> {
        self.remember_with_provenance(m, MemoryProvenance::Asserted)
    }

    /// Store a memory in `m.scope` with explicit [`MemoryProvenance`]. Text is
    /// redacted before it is stored, hashed (SHA-256), or indexed.
    pub fn remember_with_provenance(
        &self,
        m: NewMemory,
        provenance: MemoryProvenance,
    ) -> Result<MemoryItem> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = Uuid::new_v4().to_string();
        let item = insert_item_with_provenance(&tx, m, "native", &id, Utc::now(), provenance)?
            .ok_or_else(|| anyhow!("memory id collision"))?;
        tx.commit()?;
        Ok(item)
    }

    /// Atomically replace an active, visible memory item in `allow` with a new
    /// item in the exact same scope. Cross-scope supersession is refused.
    pub fn supersede(
        &self,
        allow: &ReadAllowList,
        old_id: &str,
        replacement: NewMemory,
        provenance: MemoryProvenance,
    ) -> Result<MemoryItem> {
        replacement.scope.validate()?;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (filter, mut vals) = allow.sql_filter();
        vals.insert(0, Value::Text(old_id.to_string()));
        let existing: Option<(String, String, Option<String>, bool)> = {
            let mut stmt = tx.prepare(&format!(
                "SELECT m.scope_kind, m.scope_id, m.superseded_by, \
                 EXISTS (SELECT 1 FROM memory_curation c WHERE c.item_id = m.id) \
                 FROM memory_items m \
                 WHERE m.id = ? AND {filter}"
            ))?;
            let mut rows = stmt.query(params_from_iter(vals))?;
            match rows.next()? {
                Some(r) => Some((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0)),
                None => None,
            }
        };
        let (old_kind, old_sid, old_superseded_by, is_curated) = existing
            .ok_or_else(|| anyhow!("memory item not found or not visible in allowed scopes"))?;
        if is_curated {
            return Err(anyhow!(
                "curated memory items cannot be superseded directly; use propose/decide instead"
            ));
        }
        if old_superseded_by.is_some() {
            return Err(anyhow!("memory item is already superseded"));
        }
        let old_scope = MemoryScope::from_row(&old_kind, &old_sid)?;
        if old_scope != replacement.scope {
            return Err(anyhow!("cross-scope supersession is refused"));
        }
        let now = Utc::now();
        let new_id = Uuid::new_v4().to_string();
        let created_at = now.to_rfc3339();
        let new_item = insert_item_keyed(
            &tx,
            replacement,
            "native",
            &new_id,
            &new_id,
            now,
            &created_at,
            provenance,
        )?
        .ok_or_else(|| anyhow!("memory id collision"))?;
        let updated = tx.execute(
            "UPDATE memory_items SET superseded_by = ?1, superseded_at = ?2 \
             WHERE id = ?3 AND scope_kind = ?4 AND scope_id = ?5 AND superseded_by IS NULL \
             AND NOT EXISTS (SELECT 1 FROM memory_curation c WHERE c.item_id = memory_items.id)",
            params![
                new_item.id,
                now.timestamp(),
                old_id,
                old_scope.kind(),
                old_scope.id()
            ],
        )?;
        if updated != 1 {
            return Err(anyhow!("failed to supersede memory item"));
        }
        tx.commit()?;
        Ok(new_item)
    }

    /// Newest active (non-superseded) items in the permitted scopes.
    pub fn list(&self, allow: &ReadAllowList, limit: usize) -> Result<Vec<MemoryItem>> {
        let conn = self.conn.lock().unwrap();
        let (filter, vals) = allow.sql_filter();
        let sql = format!(
            "SELECT {SELECT_COLS} FROM memory_items m WHERE {filter} AND m.superseded_by IS NULL \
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

    /// BM25 recall restricted to active (non-superseded) rows in `allow`.
    /// Statistics (document count, average length, document frequency, newest
    /// timestamp) come from permitted active rows only.
    pub fn recall(
        &self,
        allow: &ReadAllowList,
        query: &str,
        limit: usize,
        include_neighbors: bool,
    ) -> Result<Vec<ScoredMemory>> {
        self.recall_filtered(allow, query, None, limit, include_neighbors)
    }

    /// Point-in-time BM25 recall restricted to `allow`, returning rows that
    /// existed at `as_of_unix` and had not yet been superseded at `as_of_unix`.
    pub fn recall_as_of(
        &self,
        allow: &ReadAllowList,
        query: &str,
        as_of_unix: i64,
        limit: usize,
    ) -> Result<Vec<ScoredMemory>> {
        self.recall_filtered(allow, query, Some(as_of_unix), limit, false)
    }

    fn recall_filtered(
        &self,
        allow: &ReadAllowList,
        query: &str,
        as_of_unix: Option<i64>,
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
        let (base_filter, mut fvals) = allow.sql_filter();
        let filter = match as_of_unix {
            None => format!("{base_filter} AND m.superseded_by IS NULL"),
            Some(ts) => {
                fvals.push(Value::Integer(ts));
                fvals.push(Value::Integer(ts));
                format!(
                    "{base_filter} AND m.ts_unix <= ? AND (m.superseded_by IS NULL OR m.superseded_at > ?)"
                )
            }
        };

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
            Ok((read_row(r)?, r.get::<_, String>(16)?))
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
                    neighbour(&conn, &item.scope, thread, seq - 1, as_of_unix)?,
                    neighbour(&conn, &item.scope, thread, seq + 1, as_of_unix)?,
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

    /// Find active (non-superseded) items within `allow` that share the same
    /// `(scope_kind, scope_id, lower(trim(title)))` (non-empty title) but have
    /// distinct `content_sha256`.
    pub fn find_contradictions(
        &self,
        allow: &ReadAllowList,
        category: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ContradictionPair>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = limit.min(MAX_LIMIT);
        let conn = self.conn.lock().unwrap();
        let (filter, mut vals) = allow.sql_filter();
        let mut sql = format!(
            "SELECT {SELECT_COLS} FROM memory_items m \
             WHERE {filter} AND m.superseded_by IS NULL AND trim(m.title) <> ''"
        );
        if let Some(cat) = category {
            sql.push_str(" AND m.category = ?");
            vals.push(Value::Text(cat.to_string()));
        }
        sql.push_str(&format!(
            " ORDER BY m.scope_kind ASC, m.scope_id ASC, lower(trim(m.title)) ASC, \
              m.ts_unix ASC, m.rid ASC LIMIT {CANDIDATE_CAP}"
        ));
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(vals), read_row)?;

        let mut grouped: BTreeMap<(String, String, String), Vec<MemoryItem>> = BTreeMap::new();
        for r in rows {
            let item = r?.item;
            if !allow.permits(&item.scope) {
                continue;
            }
            let key = (
                item.scope.kind().to_string(),
                item.scope.id().to_string(),
                item.title.trim().to_lowercase(),
            );
            grouped.entry(key).or_default().push(item);
        }

        let mut pairs = Vec::new();
        for ((_, _, key_title), items) in grouped {
            if items.len() < 2 {
                continue;
            }
            let hashes: Vec<String> = items
                .iter()
                .map(|it| {
                    if it.content_sha256.is_empty() {
                        sha256_hex(&it.content)
                    } else {
                        it.content_sha256.clone()
                    }
                })
                .collect();
            for i in 0..items.len() {
                for j in (i + 1)..items.len() {
                    if hashes[i] != hashes[j] {
                        pairs.push(ContradictionPair {
                            title: key_title.clone(),
                            first: items[i].clone(),
                            second: items[j].clone(),
                        });
                        if pairs.len() >= limit {
                            return Ok(pairs);
                        }
                    }
                }
            }
        }
        Ok(pairs)
    }

    /// Export items strictly within `allow`.
    pub fn export_scoped(
        &self,
        allow: &ReadAllowList,
        include_superseded: bool,
    ) -> Result<Vec<MemoryItem>> {
        let conn = self.conn.lock().unwrap();
        let (filter, vals) = allow.sql_filter();
        let active = if include_superseded {
            ""
        } else {
            " AND m.superseded_by IS NULL"
        };
        let sql = format!(
            "SELECT {SELECT_COLS} FROM memory_items m WHERE {filter}{active} \
             ORDER BY m.ts_unix ASC, m.rid ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(vals), read_row)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?.item);
        }
        Ok(out)
    }

    /// Re-import items into `target_scope`, preserving `provenance`, forcing
    /// `scope` to `target_scope`, re-redacting all text, recomputing
    /// `content_sha256`, and ignoring incoming `superseded_by`/`superseded_at`.
    pub fn import_scoped(
        &self,
        target_scope: &MemoryScope,
        items: &[MemoryItem],
    ) -> Result<usize> {
        target_scope.validate()?;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut imported = 0usize;
        for src in items {
            let when = DateTime::parse_from_rfc3339(&src.created_at)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            let new_id = Uuid::new_v4().to_string();
            let created_at = when.to_rfc3339();
            let m = NewMemory {
                scope: target_scope.clone(),
                category: src.category.clone(),
                title: src.title.clone(),
                content: src.content.clone(),
                tags: src.tags.clone(),
                thread_id: src.thread_id.clone(),
                seq: src.seq,
            };
            if insert_item_keyed(
                &tx,
                m,
                "import",
                &new_id,
                &new_id,
                when,
                &created_at,
                src.provenance,
            )?
            .is_some()
            {
                imported += 1;
            }
        }
        tx.commit()?;
        Ok(imported)
    }

    pub fn backfill_project_memories(&self) -> Result<BackfillReport> {
        self.backfill(LegacyTable::ProjectMemories)
    }

    pub fn backfill_bot_memories(&self) -> Result<BackfillReport> {
        self.backfill(LegacyTable::SuperbotMemories)
    }

    /// Copy legacy rows into the scoped store (redacted). Read-only on the
    /// legacy tables: originals are never updated or deleted. Idempotent:
    /// copies are keyed by (table, row id).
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
                    match insert_item_keyed(
                        &tx,
                        m,
                        source,
                        &id,
                        &new_id,
                        when,
                        &created_at,
                        MemoryProvenance::Asserted,
                    )? {
                        Some(_) => report.copied += 1,
                        None => report.already_present += 1,
                    }
                }
                None => report.skipped_invalid_scope += 1,
            }
        }
        tx.commit()?;
        if report.skipped_invalid_scope > 0 {
            tracing::warn!(
                table = source,
                skipped_invalid_scope = report.skipped_invalid_scope,
                "memory backfill skipped legacy rows with an invalid scope id; they remain unchanged in the legacy table"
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
    as_of_unix: Option<i64>,
) -> Result<Option<String>> {
    let now = Utc::now().timestamp();
    let (sql, vals) = match as_of_unix {
        None => (
            format!(
                "SELECT m.content FROM memory_items m WHERE m.scope_kind = ? AND m.scope_id = ? \
                 AND m.thread_id = ? AND m.seq = ? AND {} AND m.superseded_by IS NULL \
                 ORDER BY m.rid DESC LIMIT 1",
                curation::VISIBLE_SQL
            ),
            vec![
                Value::Text(scope.kind().to_string()),
                Value::Text(scope.id().to_string()),
                Value::Text(thread.to_string()),
                Value::Integer(seq),
                Value::Integer(now),
            ],
        ),
        Some(ts) => (
            format!(
                "SELECT m.content FROM memory_items m WHERE m.scope_kind = ? AND m.scope_id = ? \
                 AND m.thread_id = ? AND m.seq = ? AND {} AND m.ts_unix <= ? \
                 AND (m.superseded_by IS NULL OR m.superseded_at > ?) \
                 ORDER BY m.rid DESC LIMIT 1",
                curation::VISIBLE_SQL
            ),
            vec![
                Value::Text(scope.kind().to_string()),
                Value::Text(scope.id().to_string()),
                Value::Text(thread.to_string()),
                Value::Integer(seq),
                Value::Integer(now),
                Value::Integer(ts),
                Value::Integer(ts),
            ],
        ),
    };
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query(params_from_iter(vals))?;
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
    insert_item_with_provenance(tx, m, source, id, when, MemoryProvenance::Asserted)
}

fn insert_item_with_provenance(
    tx: &rusqlite::Transaction<'_>,
    m: NewMemory,
    source: &str,
    id: &str,
    when: DateTime<Utc>,
    provenance: MemoryProvenance,
) -> Result<Option<MemoryItem>> {
    let created_at = when.to_rfc3339();
    insert_item_keyed(tx, m, source, id, id, when, &created_at, provenance)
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
    provenance: MemoryProvenance,
) -> Result<Option<MemoryItem>> {
    m.scope.validate()?;
    if let Some(t) = &m.thread_id {
        validate_scope_id(t)?;
    }
    let content = redact_persisted(&m.content);
    let content_sha256 = sha256_hex(&content);
    let item = MemoryItem {
        id: id.to_string(),
        scope: m.scope,
        category: redact_persisted(&m.category),
        title: redact_persisted(&m.title),
        content,
        tags: m.tags.iter().map(|t| redact_persisted(t)).collect(),
        thread_id: m.thread_id,
        seq: m.seq,
        created_at: created_at.to_string(),
        provenance,
        content_sha256,
        superseded_by: None,
        superseded_at: None,
    };
    let toks = index_tokens(&item.title, &item.content, &item.tags);
    let changed = tx.execute(
        "INSERT OR IGNORE INTO memory_items (id, scope_kind, scope_id, category, title, content, \
         tags_json, thread_id, seq, doc_len, ts_unix, created_at, source, source_id, \
         provenance, content_sha256, superseded_by, superseded_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, NULL, NULL)",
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
            source_id,
            item.provenance.as_str(),
            item.content_sha256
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

/// Curated, owner-approved notes (#35) kept in this store.
#[path = "curation.rs"]
mod curation;
pub use curation::{CuratedNote, CurationError, CurationState, CurationTier, Proposal, MAX_PENDING_TOTAL, SUGGESTED_BY};

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
