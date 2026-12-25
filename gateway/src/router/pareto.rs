//! Pareto picker (#28 amendment, #71): the cheapest model whose measured
//! pass rate meets a floor, ties broken by latency.
//!
//! Scores come only from verified runs stored here: each `/api/cascade/solve`
//! attempt whose code was actually run in the OS sandbox (verdict passed or
//! failed). "Not verified" attempts are never stored, and a model with no
//! stored runs is unmeasured and never suggested. The answer is labelled a
//! suggestion and carries its sample size; nothing switches models by itself.

use crate::db::Database;
use rusqlite::{params, Connection};
use serde::Serialize;

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS verified_runs (
            id TEXT PRIMARY KEY,
            provider TEXT NOT NULL,
            model_id TEXT NOT NULL,
            task_kind TEXT NOT NULL,
            passed INTEGER NOT NULL,
            latency_ms REAL NOT NULL,
            cost_usd REAL NOT NULL,
            source TEXT NOT NULL,
            sandbox_tier TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_verified_runs_model ON verified_runs(provider, model_id);
        "#,
    )
}

/// One sandbox-judged attempt.
#[derive(Debug, Clone)]
pub struct VerifiedSample<'a> {
    pub provider: &'a str,
    pub model_id: &'a str,
    pub task_kind: &'a str,
    pub passed: bool,
    pub latency_ms: f64,
    pub cost_usd: f64,
    pub source: &'a str,
    pub sandbox_tier: &'a str,
}

pub fn record(db: &Database, s: &VerifiedSample<'_>) -> anyhow::Result<()> {
    if !s.latency_ms.is_finite() || !s.cost_usd.is_finite() {
        anyhow::bail!("not a measured sample");
    }
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO verified_runs (id, provider, model_id, task_kind, passed, latency_ms, cost_usd, source, sandbox_tier, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                uuid::Uuid::new_v4().to_string(),
                s.provider,
                s.model_id,
                s.task_kind,
                s.passed as i64,
                s.latency_ms,
                s.cost_usd,
                s.source,
                s.sandbox_tier,
                chrono::Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Candidate {
    pub provider: String,
    pub model_id: String,
    pub samples: u32,
    pub passes: u32,
    /// passes / samples; None when there are no samples (unmeasured).
    pub score: Option<f64>,
    pub mean_cost_usd: f64,
    pub median_latency_ms: f64,
}

pub fn candidates(db: &Database, task_kind: &str) -> anyhow::Result<Vec<Candidate>> {
    db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT provider, model_id, passed, latency_ms, cost_usd FROM verified_runs WHERE task_kind = ?1 ORDER BY provider, model_id",
        )?;
        let rows = stmt
            .query_map(params![task_kind], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)? != 0, r.get::<_, f64>(3)?, r.get::<_, f64>(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out: Vec<Candidate> = Vec::new();
        let mut lat: Vec<Vec<f64>> = Vec::new();
        for (p, m, passed, l, cost) in rows {
            let i = match out.iter().position(|c| c.provider == p && c.model_id == m) {
                Some(i) => i,
                None => {
                    out.push(Candidate {
                        provider: p,
                        model_id: m,
                        samples: 0,
                        passes: 0,
                        score: None,
                        mean_cost_usd: 0.0,
                        median_latency_ms: 0.0,
                    });
                    lat.push(Vec::new());
                    out.len() - 1
                }
            };
            let c = &mut out[i];
            c.samples += 1;
            c.passes += passed as u32;
            c.mean_cost_usd += cost;
            lat[i].push(l);
        }
        for (c, l) in out.iter_mut().zip(lat.iter_mut()) {
            if c.samples > 0 {
                c.mean_cost_usd /= c.samples as f64;
                c.score = Some(c.passes as f64 / c.samples as f64);
                l.sort_by(|a, b| a.total_cmp(b));
                c.median_latency_ms = l[l.len() / 2];
            }
        }
        Ok(out)
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    /// Always "suggestion": nothing is switched automatically.
    pub label: &'static str,
    pub provider: String,
    pub model_id: String,
    pub score: f64,
    pub samples: u32,
    pub mean_cost_usd: f64,
    pub median_latency_ms: f64,
    pub floor: f64,
    pub basis: &'static str,
}

/// Cheapest candidate with `score >= floor` and at least `min_samples`
/// verified runs; equal cost goes to the lower median latency.
pub fn pick(cands: &[Candidate], floor: f64, min_samples: u32) -> Option<Suggestion> {
    let min_samples = min_samples.max(1);
    cands
        .iter()
        .filter_map(|c| {
            let score = c.score?;
            (c.samples >= min_samples && score >= floor).then_some((c, score))
        })
        .min_by(|(a, _), (b, _)| {
            a.mean_cost_usd
                .total_cmp(&b.mean_cost_usd)
                .then(a.median_latency_ms.total_cmp(&b.median_latency_ms))
        })
        .map(|(c, score)| Suggestion {
            label: "suggestion",
            provider: c.provider.clone(),
            model_id: c.model_id.clone(),
            score,
            samples: c.samples,
            mean_cost_usd: c.mean_cost_usd,
            median_latency_ms: c.median_latency_ms,
            floor,
            basis: "sandbox-verified /cascade/solve attempts on this machine",
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(p: &str, m: &str, n: u32, passes: u32, cost: f64, lat: f64) -> Candidate {
        Candidate {
            provider: p.into(),
            model_id: m.into(),
            samples: n,
            passes,
            score: (n > 0).then(|| passes as f64 / n as f64),
            mean_cost_usd: cost,
            median_latency_ms: lat,
        }
    }

    #[test]
    fn cheapest_at_or_above_floor_wins() {
        let cands = vec![
            c("openrouter", "big", 10, 10, 0.02, 900.0),
            c("ollama", "small", 10, 8, 0.0, 1500.0),
            c("ollama", "tiny", 10, 5, 0.0, 300.0),
        ];
        let s = pick(&cands, 0.8, 1).unwrap();
        assert_eq!((s.model_id.as_str(), s.samples, s.label), ("small", 10, "suggestion"));
        // Exactly at the floor counts.
        assert_eq!(pick(&cands, 0.8, 1).unwrap().score, 0.8);
        // Higher floor: only the paid model qualifies.
        assert_eq!(pick(&cands, 0.9, 1).unwrap().model_id, "big");
        // Nothing qualifies: no suggestion, not a guess.
        assert!(pick(&cands, 1.01, 1).is_none());
    }

    #[test]
    fn equal_cost_goes_to_lower_latency() {
        let cands = vec![c("ollama", "slow", 4, 4, 0.0, 2000.0), c("lmstudio", "fast", 4, 4, 0.0, 700.0)];
        assert_eq!(pick(&cands, 0.5, 1).unwrap().model_id, "fast");
    }

    #[test]
    fn unmeasured_and_thin_samples_are_excluded() {
        let cands = vec![c("ollama", "never-run", 0, 0, 0.0, 0.0), c("openai", "measured", 3, 3, 0.01, 500.0)];
        let s = pick(&cands, 0.5, 1).unwrap();
        assert_eq!(s.model_id, "measured", "an unmeasured model must never be suggested");
        assert!(pick(&cands, 0.5, 4).is_none(), "below min_samples");
        // min_samples 0 still requires a measurement.
        assert_eq!(pick(&[c("ollama", "never-run", 0, 0, 0.0, 0.0)], 0.0, 0), None);
        // Runs on record but no score: still unmeasured, never suggested.
        let mut no_score = c("ollama", "no-score", 5, 5, 0.0, 10.0);
        no_score.score = None;
        assert_eq!(pick(&[no_score], 0.0, 1), None, "a missing score is not a passing score");
    }

    #[test]
    fn persisted_runs_feed_the_picker() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("p.db")).unwrap();
        for (passed, lat) in [(true, 100.0), (true, 300.0), (false, 200.0)] {
            record(
                &db,
                &VerifiedSample {
                    provider: "ollama",
                    model_id: "qwen3",
                    task_kind: "python_tests",
                    passed,
                    latency_ms: lat,
                    cost_usd: 0.0,
                    source: "cascade_sandbox",
                    sandbox_tier: "test",
                },
            )
            .unwrap();
        }
        let cands = candidates(&db, "python_tests").unwrap();
        assert_eq!(cands.len(), 1);
        assert_eq!((cands[0].samples, cands[0].passes, cands[0].median_latency_ms), (3, 2, 200.0));
        assert!(pick(&cands, 0.66, 3).is_some());
        assert!(pick(&cands, 0.7, 3).is_none());
        assert!(candidates(&db, "other").unwrap().is_empty());
    }
}
