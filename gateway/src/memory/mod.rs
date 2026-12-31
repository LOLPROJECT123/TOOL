//! Prototype: Session-log-indexed agent memory without embeddings (cocomem pattern).
//!
//! Opt-in prototype only (not default-on). Indexes append-only session logs with a
//! code-aware tokenizer (`snake_case` + `camelCase` splitting, stopword filtering),
//! an in-memory inverted index, Okapi BM25 scoring, exact-phrase boost, and optional
//! ±1 turn session-window expansion. Zero embeddings, zero external models, 100% local.

//!
//! The persistent, scoped store that the gateway actually uses lives in
//! [`store`] (#52); this in-memory index remains as the reference prototype.

pub mod curated;
pub mod dream_proposal;
pub mod routes;
mod store;
pub mod suggest;
pub use store::*;

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const BM25_K1: f64 = 1.5;
const BM25_B: f64 = 0.75;

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "has", "he", "in", "is",
    "it", "its", "of", "on", "or", "that", "the", "to", "was", "were", "will", "with", "this",
    "we", "you", "your", "our", "not", "can", "all", "if", "do", "how", "what", "when", "where",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionLogEntry {
    pub id: String,
    pub session_id: String,
    pub seq: usize,
    pub role: String,
    pub timestamp_unix: i64,
    pub text: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryHit {
    pub entry: SessionLogEntry,
    pub score: f64,
    pub prev_context: Option<String>,
    pub next_context: Option<String>,
}

/// Code-aware tokenizer: preserves full identifier tokens and splits `snake_case` / `camelCase`
/// subtokens while filtering common English stopwords.
pub fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();

    let flush_word = |word: &str, dst: &mut Vec<String>| {
        if word.len() < 2 {
            return;
        }
        let lower = word.to_lowercase();
        if !STOPWORDS.contains(&lower.as_str()) {
            dst.push(lower.clone());
        }
        // Split camelCase / PascalCase subtokens (e.g. AbortOnDrop -> abort, on, drop)
        let mut sub = String::new();
        let chars: Vec<char> = word.chars().collect();
        for (i, &c) in chars.iter().enumerate() {
            if c.is_uppercase() && i > 0 && chars[i - 1].is_lowercase() && !sub.is_empty() {
                let sl = sub.to_lowercase();
                if sl.len() >= 2 && sl != lower && !STOPWORDS.contains(&sl.as_str()) {
                    dst.push(sl);
                }
                sub.clear();
            }
            sub.push(c);
        }
        if !sub.is_empty() {
            let sl = sub.to_lowercase();
            if sl.len() >= 2 && sl != lower && !STOPWORDS.contains(&sl.as_str()) {
                dst.push(sl);
            }
        }
    };

    for ch in text.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else {
            if !current.is_empty() {
                flush_word(&current, &mut out);
                current.clear();
            }
        }
    }
    if !current.is_empty() {
        flush_word(&current, &mut out);
    }
    out
}

/// Session-log-indexed no-embeddings memory (cocomem pattern).
#[derive(Default)]
pub struct SessionLogMemoryIndex {
    entries: Vec<SessionLogEntry>,
    /// doc_idx -> token length
    doc_lens: Vec<usize>,
    total_tokens: usize,
    /// term -> list of (doc_idx, term_freq)
    postings: HashMap<String, Vec<(usize, usize)>>,
    /// (session_id, seq) -> doc_idx for fast ±1 turn context expansion
    session_seq_map: HashMap<(String, usize), usize>,
}

impl SessionLogMemoryIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Append a session log entry and update the inverted index incrementally in O(tokens).
    pub fn index_entry(&mut self, entry: SessionLogEntry) {
        let doc_idx = self.entries.len();
        let combined = if entry.tags.is_empty() {
            entry.text.clone()
        } else {
            format!("{} {}", entry.text, entry.tags.join(" "))
        };
        let tokens = tokenize(&combined);
        let doc_len = tokens.len();
        self.total_tokens += doc_len;
        self.doc_lens.push(doc_len);

        let mut tf: HashMap<String, usize> = HashMap::new();
        for tok in tokens {
            *tf.entry(tok).or_insert(0) += 1;
        }
        for (term, freq) in tf {
            self.postings.entry(term).or_default().push((doc_idx, freq));
        }

        self.session_seq_map
            .insert((entry.session_id.clone(), entry.seq), doc_idx);
        self.entries.push(entry);
    }

    /// Query the session log index with Okapi BM25 + exact-phrase bonus + gentle recency tie-break.
    /// Returns top `limit` hits with optional ±1 turn session context.
    pub fn recall(&self, query: &str, limit: usize, include_neighbors: bool) -> Vec<MemoryHit> {
        let n = self.entries.len();
        if n == 0 || limit == 0 {
            return Vec::new();
        }
        let q_tokens = tokenize(query);
        if q_tokens.is_empty() {
            return Vec::new();
        }
        let unique_q: HashSet<String> = q_tokens.into_iter().collect();
        let avgdl = (self.total_tokens as f64 / n as f64).max(1.0);
        let q_lower = query.trim().to_lowercase();

        let mut scores: HashMap<usize, f64> = HashMap::new();
        for term in &unique_q {
            if let Some(plist) = self.postings.get(term) {
                let df = plist.len() as f64;
                let idf = (((n as f64 - df + 0.5) / (df + 0.5)) + 1.0).ln();
                for &(doc_idx, tf) in plist {
                    let dl = self.doc_lens[doc_idx] as f64;
                    let tf_f = tf as f64;
                    let denom = tf_f + BM25_K1 * (1.0 - BM25_B + BM25_B * (dl / avgdl));
                    let bm25 = idf * ((tf_f * (BM25_K1 + 1.0)) / denom);
                    *scores.entry(doc_idx).or_insert(0.0) += bm25;
                }
            }
        }

        let max_ts = self
            .entries
            .iter()
            .map(|e| e.timestamp_unix)
            .max()
            .unwrap_or(1)
            .max(1) as f64;

        let mut ranked: Vec<(usize, f64)> = scores
            .into_iter()
            .map(|(doc_idx, mut score)| {
                let entry = &self.entries[doc_idx];
                // Exact phrase boost
                if q_lower.len() >= 4 && entry.text.to_lowercase().contains(&q_lower) {
                    score += 2.5;
                }
                // Tiny recency tie-breaker (max +0.05) so BM25 relevance dominates
                let recency = (entry.timestamp_unix.max(0) as f64 / max_ts) * 0.05;
                (doc_idx, score + recency)
            })
            .collect();

        ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        ranked
            .into_iter()
            .take(limit)
            .map(|(doc_idx, score)| {
                let entry = self.entries[doc_idx].clone();
                let (prev_context, next_context) = if include_neighbors {
                    let prev = entry.seq.checked_sub(1).and_then(|s| {
                        self.session_seq_map
                            .get(&(entry.session_id.clone(), s))
                            .map(|&idx| self.entries[idx].text.clone())
                    });
                    let next = self
                        .session_seq_map
                        .get(&(entry.session_id.clone(), entry.seq + 1))
                        .map(|&idx| self.entries[idx].text.clone());
                    (prev, next)
                } else {
                    (None, None)
                };
                MemoryHit {
                    entry,
                    score,
                    prev_context,
                    next_context,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tempfile::tempdir;

    /// The pre-#52 `DurableStore::recall_memories` scan, kept here as the
    /// benchmark baseline: newest 200 rows, whitespace terms, substring count.
    struct LegacyScanBaseline {
        rows: Vec<(String, String, Vec<String>)>, // (title, content, tags), oldest first
    }

    impl LegacyScanBaseline {
        fn recall(&self, query: &str, limit: usize) -> Vec<String> {
            let terms: Vec<String> = query.to_lowercase().split_whitespace().map(String::from).collect();
            let mut scored: Vec<(usize, &String)> = Vec::new();
            for (title, content, tags) in self.rows.iter().rev().take(200) {
                let hay = format!("session_log {} {} {}", title, content, tags.join(" ")).to_lowercase();
                let score = terms.iter().filter(|t| hay.contains(t.as_str())).count();
                if score > 0 {
                    scored.push((score, title));
                }
            }
            scored.sort_by(|a, b| b.0.cmp(&a.0));
            scored.into_iter().take(limit.clamp(1, 50)).map(|(_, t)| t.clone()).collect()
        }
    }

    #[test]
    fn cocomem_splits_camel_case_and_expands_session_neighbors() {
        let mut idx = SessionLogMemoryIndex::new();
        idx.index_entry(SessionLogEntry {
            id: "e0".into(),
            session_id: "sess_a".into(),
            seq: 0,
            role: "user".into(),
            timestamp_unix: 1000,
            text: "How should we cancel SSE streams on disconnect?".into(),
            tags: vec!["sse".into()],
        });
        idx.index_entry(SessionLogEntry {
            id: "e1".into(),
            session_id: "sess_a".into(),
            seq: 1,
            role: "assistant".into(),
            timestamp_unix: 1001,
            text: "Use AbortOnDrop guard wrapping JoinHandle so client disconnect aborts server generation.".into(),
            tags: vec!["streaming".into(), "rust".into()],
        });
        idx.index_entry(SessionLogEntry {
            id: "e2".into(),
            session_id: "sess_a".into(),
            seq: 2,
            role: "user".into(),
            timestamp_unix: 1002,
            text: "Great, add a unit test that drops the response body.".into(),
            tags: vec!["test".into()],
        });

        assert!(!idx.is_empty());
        assert_eq!(idx.len(), 3);
        let hits = idx.recall("abort drop guard", 3, true);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].entry.id, "e1");
        assert!(hits[0].prev_context.as_deref().unwrap().contains("cancel SSE"));
        assert!(hits[0].next_context.as_deref().unwrap().contains("unit test"));
    }

    /// Measured head-to-head benchmark comparing the no-embeddings cocomem prototype
    /// against the current `DurableStore::recall_memories` across 500 harness session entries.
    #[test]
    fn benchmark_cocomem_vs_durable_baseline_recall_and_latency() {
        let dir = tempdir().unwrap();
        let mut baseline = LegacyScanBaseline { rows: Vec::new() };
        let fts = MemoryStore::open(&dir.path().join("bench.db")).unwrap();
        let fts_allow = ReadAllowList::only(MemoryScope::Session("bench".into())).unwrap();
        let mut cocomem = SessionLogMemoryIndex::new();

        // 12 needle memories planted across early (older than LIMIT 200) and recent session turns
        let needles: Vec<(usize, &str, &str, &str)> = vec![
            (5, "win_cred", "Windows Credential Manager FFI uses CredWriteW and CredReadW in advapi32", "CredWriteW advapi32"),
            (25, "macos_stdin", "macOS keychain writes pipe add-generic-password into security -i stdin to avoid ps leaks", "security -i stdin ps"),
            (60, "job_obj", "Windows sandbox uses CreateJobObjectW with KILL_ON_JOB_CLOSE and canonical workspace confinement", "CreateJobObjectW confinement"),
            (110, "host_rebinding", "DNS rebinding defense checks Host header allowlist in auth_middleware before bootstrap", "DNS rebinding Host header"),
            (150, "local_only_lock", "Gateway-wide Local Only lock stored in privacy.local_only_lock with HARNESS_LOCAL_ONLY env override", "HARNESS_LOCAL_ONLY lock"),
            (190, "approval_code", "Approval redemption matches secret code only and binds to session_id plus action_summary", "approval code action_summary"),
            (260, "sse_abort", "SSE streaming uses AbortOnDrop guard to cancel Tokio generation when browser clicks Stop", "AbortOnDrop SSE cancel"),
            (310, "http2_pool", "Shared OnceLock reqwest client keeps HTTP/2 connections warm and removes TLS handshake overhead", "OnceLock HTTP/2 TLS"),
            (360, "deskdive_mcp", "DeskDive is Apache-2.0 Rust desktop agent exposing a stdio MCP server", "DeskDive Apache-2.0 MCP"),
            (410, "tailremote_agpl", "TailRemote is AGPL-3.0 C WebRTC host and cannot be vendored into Apache-2.0 harnessd", "TailRemote AGPL-3.0 WebRTC"),
            (455, "canary_trap", "Workspace canary token triggers egress block before any outbound HTTP provider call", "canary token egress"),
            (490, "env_clear", "sanitized_command calls env_clear so OPENAI_API_KEY never leaks into child subprocesses", "env_clear child subprocesses"),
        ];
        let needle_map: HashMap<usize, (&str, &str)> = needles
            .iter()
            .map(|&(pos, id, text, _)| (pos, (id, text)))
            .collect();

        let t_index_start = Instant::now();
        for i in 0..500usize {
            let (id, text, tags) = if let Some(&(nid, ntext)) = needle_map.get(&i) {
                (nid.to_string(), ntext.to_string(), vec!["needle".to_string()])
            } else {
                (
                    format!("noise_{}", i),
                    format!(
                        "Routine session turn {}: checked gateway status, ran cargo test, reviewed API response metrics and local model warm pool latency.",
                        i
                    ),
                    vec!["routine".to_string()],
                )
            };

            baseline.rows.push((id.clone(), text.clone(), tags.clone()));
            fts.remember(NewMemory {
                scope: MemoryScope::Session("bench".into()),
                category: "session_log".into(),
                title: id.clone(),
                content: text.clone(),
                tags: tags.clone(),
                thread_id: Some(format!("sess_{}", i / 20)),
                seq: Some((i % 20) as i64),
            })
            .unwrap();
            cocomem.index_entry(SessionLogEntry {
                id,
                session_id: format!("sess_{}", i / 20),
                seq: i % 20,
                role: if i % 2 == 0 { "user".into() } else { "assistant".into() },
                timestamp_unix: 1_700_000_000 + i as i64,
                text,
                tags,
            });
        }
        let index_ms = t_index_start.elapsed().as_secs_f64() * 1000.0;

        let mut base_r1 = 0usize;
        let mut base_r3 = 0usize;
        let mut base_lat_us = Vec::new();

        let mut coco_r1 = 0usize;
        let mut coco_r3 = 0usize;
        let mut coco_lat_us = Vec::new();

        let mut fts_r1 = 0usize;
        let mut fts_r3 = 0usize;
        let mut fts_lat_us = Vec::new();

        for &(_, expected_id, _, query) in &needles {
            let tb = Instant::now();
            let b_hits = baseline.recall(query, 3);
            base_lat_us.push(tb.elapsed().as_secs_f64() * 1_000_000.0);
            if b_hits.first().map(|t| t.as_str()) == Some(expected_id) {
                base_r1 += 1;
            }
            if b_hits.iter().any(|t| t == expected_id) {
                base_r3 += 1;
            }

            let tf = Instant::now();
            let f_hits = fts.recall(&fts_allow, query, 3, true).unwrap();
            fts_lat_us.push(tf.elapsed().as_secs_f64() * 1_000_000.0);
            if f_hits.first().map(|h| h.item.title.as_str()) == Some(expected_id) {
                fts_r1 += 1;
            }
            if f_hits.iter().any(|h| h.item.title == expected_id) {
                fts_r3 += 1;
            }

            let tc = Instant::now();
            let c_hits = cocomem.recall(query, 3, true);
            coco_lat_us.push(tc.elapsed().as_secs_f64() * 1_000_000.0);
            if c_hits.first().map(|h| h.entry.id.as_str()) == Some(expected_id) {
                coco_r1 += 1;
            }
            if c_hits.iter().any(|h| h.entry.id == expected_id) {
                coco_r3 += 1;
            }
        }

        base_lat_us.sort_by(|a, b| a.partial_cmp(b).unwrap());
        coco_lat_us.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let base_p50 = base_lat_us[base_lat_us.len() / 2];
        let coco_p50 = coco_lat_us[coco_lat_us.len() / 2];
        fts_lat_us.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let fts_p50 = fts_lat_us[fts_lat_us.len() / 2];

        println!(
            "[MEASURED BENCHMARK n=500 entries, q=12 queries]\n  Index build (baseline+cocomem+fts store): {:.2} ms\n  Baseline (legacy LIMIT 200 substring scan): Recall@1={}/12, Recall@3={}/12, p50={:.1} us\n  Cocomem  (BM25 inverted index, no embeddings): Recall@1={}/12, Recall@3={}/12, p50={:.1} us\n  MemoryStore (SQLite FTS5 candidates + scoped BM25): Recall@1={}/12, Recall@3={}/12, p50={:.1} us",
            index_ms, base_r1, base_r3, base_p50, coco_r1, coco_r3, coco_p50, fts_r1, fts_r3, fts_p50
        );
        assert_eq!(fts_r1, 12);
        assert_eq!(fts_r3, 12);

        // Cocomem must achieve full recall across both old (<200) and recent (>200) entries
        // and outperform the LIMIT-200 baseline on Recall@3.
        assert_eq!(coco_r1, 12);
        assert_eq!(coco_r3, 12);
        assert!(coco_r3 > base_r3, "expected cocomem to beat LIMIT-200 baseline on older memories");
    }
}

#[cfg(test)]
mod routes_tests;
