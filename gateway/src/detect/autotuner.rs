//! Live 3-prompt HTTP bench (issue #30).
//!
//! Times a running local OpenAI-compatible engine. A figure is `Measured` only
//! when the engine answered and reported its own token count.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkSource {
    Measured,
    Estimated,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchProvenance {
    pub endpoint: String,
    pub engine: String,
    pub model_id: String,
    pub measured_at: String,
    pub http_statuses: Vec<u16>,
    pub prompt_count: usize,
    pub usage_reported_by_engine: bool,
    pub streamed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchPromptSample {
    pub prompt_id: String,
    pub output_tokens: usize,
    /// `None` for non-streaming requests where first-token latency is not measured.
    pub ttft_ms: Option<f64>,
    pub total_ms: f64,
    pub tok_per_sec: f64,
    pub metric_source: BenchmarkSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreePromptBenchReport {
    pub model_id: String,
    pub engine: String,
    pub samples: Vec<BenchPromptSample>,
    pub avg_tok_per_sec: f64,
    pub avg_ttft_ms: Option<f64>,
    pub metric_source: BenchmarkSource,
    pub provenance: Option<BenchProvenance>,
    pub note: String,
}

pub const THREE_BENCH_PROMPTS: &[(&str, &str)] = &[
    ("short_qa", "Explain why KV cache quantization saves VRAM in two plain sentences."),
    ("code_gen", "Write a Rust function that trims trailing ASCII whitespace without allocating."),
    ("long_extract", "List the three risk items from the provided deployment checklist as JSON."),
];

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn is_loopback_http_endpoint(endpoint: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(endpoint.trim()) else {
        return false;
    };
    if url.scheme() != "http" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

/// Run a real 3-prompt micro-bench against a live local OpenAI-compatible HTTP engine
/// (`/chat/completions`). Only tags `BenchmarkSource::Measured` when the live engine
/// returns HTTP 200 and reports real `usage.completion_tokens > 0`, with full provenance.
/// Redirects are disabled so loopback validation cannot be bypassed via 30x redirects.
/// Because this uses non-streaming (`stream: false`), `ttft_ms` is honestly `None`.
pub async fn run_live_three_prompt_bench(
    endpoint: &str,
    model_id: &str,
    engine: &str,
) -> Result<ThreePromptBenchReport, String> {
    if !is_loopback_http_endpoint(endpoint) {
        return Err(
            "Live bench only permits local loopback http:// endpoints without userinfo (127.0.0.1, localhost, [::1])"
                .into(),
        );
    }

    let base = endpoint.trim_end_matches('/');
    let url = if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{}/chat/completions", base)
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|e| format!("failed to build HTTP client: {}", e))?;

    // Refuse a model the engine would run on another computer. `engine` is the
    // caller's label: any label but "ollama" is checked as an unknown server.
    let label = if engine == "ollama" { "ollama" } else { "openai_compat" };
    crate::providers::model_origin::check(label, base.trim_end_matches("/chat/completions"), model_id)
        .await
        .map_err(|e| e.to_string())?;

    let mut samples = Vec::with_capacity(THREE_BENCH_PROMPTS.len());
    let mut http_statuses = Vec::with_capacity(THREE_BENCH_PROMPTS.len());
    let mut all_usage_reported = true;

    for &(pid, prompt) in THREE_BENCH_PROMPTS {
        let start = Instant::now();
        let resp = client
            .post(&url)
            .json(&serde_json::json!({
                "model": model_id,
                "messages": [{ "role": "user", "content": prompt }],
                "max_tokens": 64,
                "temperature": 0.0,
                "stream": false
            }))
            .send()
            .await
            .map_err(|e| format!("bench request failed for '{}': {}", pid, e))?;

        let status = resp.status().as_u16();
        http_statuses.push(status);
        if !resp.status().is_success() {
            return Err(format!(
                "engine returned HTTP {} on bench prompt '{}'",
                status, pid
            ));
        }

        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("invalid JSON from engine on '{}': {}", pid, e))?;
        let total_ms = (start.elapsed().as_secs_f64() * 1000.0).max(0.1);

        let reported_tokens = body
            .pointer("/usage/completion_tokens")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .filter(|&n| n > 0);

        let (out_toks, sample_source) = if let Some(toks) = reported_tokens {
            (toks, BenchmarkSource::Measured)
        } else {
            all_usage_reported = false;
            let text = body
                .pointer("/choices/0/message/content")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let est_toks = ((text.split_whitespace().count() as f64) * 1.3).ceil() as usize;
            (est_toks.max(1), BenchmarkSource::Estimated)
        };

        let tok_per_sec = round2((out_toks as f64) / (total_ms / 1000.0));
        samples.push(BenchPromptSample {
            prompt_id: pid.into(),
            output_tokens: out_toks,
            ttft_ms: None, // non-streaming request: first-token time not measured
            total_ms: round2(total_ms),
            tok_per_sec,
            metric_source: sample_source,
        });
    }

    let n = samples.len().max(1) as f64;
    let avg_tok_per_sec = round2(samples.iter().map(|s| s.tok_per_sec).sum::<f64>() / n);
    let report_source = if all_usage_reported {
        BenchmarkSource::Measured
    } else {
        BenchmarkSource::Estimated
    };

    Ok(ThreePromptBenchReport {
        model_id: model_id.into(),
        engine: engine.into(),
        samples,
        avg_tok_per_sec,
        avg_ttft_ms: None,
        metric_source: report_source,
        provenance: Some(BenchProvenance {
            endpoint: url,
            engine: engine.into(),
            model_id: model_id.into(),
            measured_at: Utc::now().to_rfc3339(),
            http_statuses,
            prompt_count: THREE_BENCH_PROMPTS.len(),
            usage_reported_by_engine: all_usage_reported,
            streamed: false,
        }),
        note: if all_usage_reported {
            "Measured end-to-end throughput against live local engine with engine-reported completion_tokens (non-streaming; TTFT not measured).".into()
        } else {
            "Live engine omitted usage.completion_tokens; token counts and tok/s are labeled Estimated (non-streaming; TTFT not measured).".into()
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn live_bench_measures_real_local_http_engine_with_provenance() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = crate::providers::model_origin::tests::accept_chat(&listener).await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let body = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"completion_tokens":24}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        // Non-loopback and userinfo SSRF bypasses are rejected
        assert!(
            run_live_three_prompt_bench("https://api.example.com/v1", "m", "llamacpp_cuda")
                .await
                .is_err()
        );
        assert!(
            run_live_three_prompt_bench("http://127.0.0.1@evil.com/v1", "m", "llamacpp_cuda")
                .await
                .is_err()
        );

        let endpoint = format!("http://{}/v1", addr);
        let rep = run_live_three_prompt_bench(&endpoint, "flint-7b", "llamacpp_cuda")
            .await
            .expect("live bench succeeds");
        server.await.unwrap();

        assert_eq!(rep.samples.len(), 3);
        assert_eq!(rep.metric_source, BenchmarkSource::Measured);
        assert!(rep.avg_ttft_ms.is_none());
        assert!(rep.samples.iter().all(|s| s.ttft_ms.is_none()));
        let prov = rep.provenance.expect("provenance recorded");
        assert!(prov.usage_reported_by_engine);
        assert_eq!(prov.http_statuses, vec![200, 200, 200]);
        assert!(!prov.streamed);
        assert_eq!(prov.prompt_count, 3);
    }

    #[tokio::test]
    async fn a_reply_without_usage_is_not_labelled_measured() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            // Two replies report their token count and one does not.
            for usage in [r#","usage":{"completion_tokens":24}"#, "", r#","usage":{"completion_tokens":24}"#] {
                let (mut sock, _) = crate::providers::model_origin::tests::accept_chat(&listener).await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let body = format!(r#"{{"choices":[{{"message":{{"content":"ok"}}}}]{usage}}}"#);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let rep = run_live_three_prompt_bench(&format!("http://{addr}/v1"), "flint-7b", "llamacpp")
            .await
            .expect("live bench succeeds");
        server.await.unwrap();

        assert_eq!(rep.metric_source, BenchmarkSource::Estimated);
        assert_eq!(rep.samples[0].metric_source, BenchmarkSource::Measured);
        assert_eq!(rep.samples[1].metric_source, BenchmarkSource::Estimated);
        assert!(!rep.provenance.expect("provenance recorded").usage_reported_by_engine);
    }

    #[tokio::test]
    async fn live_bench_sends_no_prompt_to_a_model_that_runs_elsewhere() {
        use crate::providers::model_origin::tests::{engine, Reply};
        let remote = r#"{"remote_model":"m","remote_host":"https://cloud.invalid"}"#;
        // Whatever the caller calls the engine, a forwarded model is refused.
        for label in ["ollama", "llamacpp_cuda", "Ollama", ""] {
            let mock = engine(move |_, _| Reply::json(200, remote)).await;
            let err = run_live_three_prompt_bench(&mock.v1(), "m", label).await.unwrap_err();
            assert_eq!(err, crate::providers::model_origin::FORWARDED, "{label}");
            assert_eq!(mock.chats(), 0, "{label}");
        }
        // A cloud name is refused too, before the model route is asked.
        let mock = engine(|_, _| Reply::json(200, r#"{"version":"0.1"}"#)).await;
        assert!(run_live_three_prompt_bench(&mock.v1(), "m:cloud", "llamacpp").await.is_err());
        assert_eq!(mock.chats(), 0);
        assert_eq!(mock.requests().len(), 1);
        // A path that isn't a plain model API gets no request at all.
        for path in ["/api/codex/v1", "/API/Codex/v1", "/%61pi/codex/v1", "//api//codex/v1", "/x/../api/codex/v1", "/ollama/api/codex/v1"] {
            let mock = engine(|_, _| Reply::json(200, "{}")).await;
            let base = format!("{}{path}", mock.v1().trim_end_matches("/v1"));
            let err = run_live_three_prompt_bench(&base, "m", "llamacpp").await.unwrap_err();
            assert_eq!(err, crate::providers::model_origin::UNCHECKED, "{path}");
            assert!(mock.requests().is_empty(), "{path}");
        }
    }
}
