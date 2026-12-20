//! Cited local search (Vane pattern), Local Only hard block, and research MCP channel router (issue #47).
//!
//! - `LocalWorkspace`: searches local workspace files (skipping `.git`, `target`, `node_modules`,
//!   `dist`, `.harness-worktrees`), redacting secrets/PII from snippets and returning `[N]` citations.
//! - `LocalSearxngLoopback`: queries a real local loopback SearXNG `/search?format=json` endpoint
//!   with `reqwest::Url::parse` validation (blocking userinfo SSRF bypasses) and `redirect::Policy::none()`.
//!   Hard-blocked when `local_only == true`.
//! - `WebResearchMcp`: hard-blocked when `local_only == true`; returns an honest error when no
//!   external web connector is configured (never silently falls back to local files while claiming web).

use crate::egress::redact_secrets_and_pii;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SearchChannel {
    LocalWorkspace,
    LocalSearxngLoopback,
    RustXngSidecar,
    WebResearchMcp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResearchMcpTool {
    pub name: String,
    pub channel: SearchChannel,
    pub allowed_in_local_only: bool,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CitedSearchRequest {
    pub query: String,
    #[serde(default = "default_channel")]
    pub channel: SearchChannel,
    #[serde(default)]
    pub max_results: Option<usize>,
    pub searxng_endpoint: Option<String>,
}

fn default_channel() -> SearchChannel {
    SearchChannel::LocalWorkspace
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CitedSearchHit {
    pub citation_id: String, // e.g. "[1]"
    pub source: String,      // workspace-relative path or URL
    pub line_number: usize,  // 1-based line number for local files; 0 for URL hits
    pub snippet: String,
    pub score: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CitedSearchResponse {
    pub query: String,
    pub channel_used: SearchChannel,
    pub hits: Vec<CitedSearchHit>,
    pub elapsed_ms: f64,
    pub metric_source: String, // "measured"
}

pub fn research_mcp_pack(local_only: bool) -> Vec<ResearchMcpTool> {
    vec![
        ResearchMcpTool {
            name: "local_cited_search".into(),
            channel: SearchChannel::LocalWorkspace,
            allowed_in_local_only: true,
            description: "Cited local workspace search returning file path, line number, and [N] citation IDs.".into(),
        },
        ResearchMcpTool {
            name: "searxng_local_search".into(),
            channel: SearchChannel::LocalSearxngLoopback,
            allowed_in_local_only: !local_only,
            description: "Self-hosted loopback SearXNG endpoint (blocked under Local Only mode).".into(),
        },
        ResearchMcpTool {
            name: "rustxng_sidecar_search".into(),
            channel: SearchChannel::RustXngSidecar,
            allowed_in_local_only: !local_only,
            description: format!(
                "Lightweight RustXNG local loopback sidecar (installed={}; blocked under Local Only mode).",
                crate::sandbox::scrubbed_host_command("rustxng")
                    .arg("--version")
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false)
            ),
        },
        ResearchMcpTool {
            name: "web_cited_search".into(),
            channel: SearchChannel::WebResearchMcp,
            allowed_in_local_only: false,
            description: "External web research MCP (hard-blocked under Local Only mode).".into(),
        },
    ]
}

fn is_loopback_http(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    if parsed.scheme() != "http" || !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

/// Deterministic channel router enforcing Local Only fail-closed rules and SSRF checks.
pub fn validate_search_channel(
    channel: &SearchChannel,
    local_only: bool,
    searxng_endpoint: Option<&str>,
) -> Result<()> {
    match channel {
        SearchChannel::LocalWorkspace => Ok(()),
        SearchChannel::WebResearchMcp => {
            if local_only {
                return Err(anyhow!(
                    "Local Only mode hard-blocks external web search channel (web_research_mcp)."
                ));
            }
            Ok(())
        }
        SearchChannel::LocalSearxngLoopback | SearchChannel::RustXngSidecar => {
            if local_only {
                return Err(anyhow!(
                    "Local Only mode hard-blocks SearXNG/RustXNG web meta-search."
                ));
            }
            let default_ep = if *channel == SearchChannel::RustXngSidecar {
                "http://127.0.0.1:8889"
            } else {
                "http://127.0.0.1:8888"
            };
            let ep = searxng_endpoint.unwrap_or(default_ep);
            if !is_loopback_http(ep) {
                return Err(anyhow!(
                    "Meta-search sidecar endpoint '{}' must be local loopback http://127.0.0.1, localhost, or [::1] without userinfo.",
                    ep
                ));
            }
            Ok(())
        }
    }
}

fn collect_workspace_files(dir: &Path, out: &mut Vec<std::path::PathBuf>, cap: usize) {
    if out.len() >= cap {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= cap {
            break;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(
            name.as_str(),
            ".git" | "target" | "node_modules" | "dist" | ".harness-worktrees"
        ) {
            continue;
        }
        if path.is_dir() {
            collect_workspace_files(&path, out, cap);
        } else if path.is_file() {
            if let Ok(meta) = entry.metadata() {
                if meta.len() <= 512 * 1024 {
                    out.push(path);
                }
            }
        }
    }
}

/// Execute cited search strictly on the requested channel (never fakes one channel using another).
pub async fn run_cited_search(
    workspace: &Path,
    req: &CitedSearchRequest,
    local_only: bool,
) -> Result<CitedSearchResponse> {
    let start = Instant::now();
    let query = req.query.trim();
    if query.is_empty() {
        return Err(anyhow!("Search query must not be empty"));
    }
    validate_search_channel(&req.channel, local_only, req.searxng_endpoint.as_deref())?;
    let max_results = req.max_results.unwrap_or(10).clamp(1, 50);

    match req.channel {
        SearchChannel::LocalWorkspace => {
            let terms: Vec<String> = query
                .split_whitespace()
                .map(|t| t.to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect();

            let mut files = Vec::new();
            collect_workspace_files(workspace, &mut files, 500);

            let mut scored: Vec<(usize, String, usize, String)> = Vec::new();
            for file in files {
                let Ok(content) = std::fs::read_to_string(&file) else {
                    continue;
                };
                let rel = file
                    .strip_prefix(workspace)
                    .unwrap_or(&file)
                    .to_string_lossy()
                    .replace('\\', "/");
                for (idx, line) in content.lines().enumerate() {
                    let lower = line.to_ascii_lowercase();
                    let hits_count = terms.iter().filter(|t| lower.contains(t.as_str())).count();
                    if hits_count > 0 {
                        let (clean, _) = redact_secrets_and_pii(line.trim());
                        let snippet: String = clean.chars().take(200).collect();
                        scored.push((hits_count, rel.clone(), idx + 1, snippet));
                    }
                }
            }

            scored.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            scored.truncate(max_results);

            let hits: Vec<CitedSearchHit> = scored
                .into_iter()
                .enumerate()
                .map(|(i, (score, source, line_number, snippet))| CitedSearchHit {
                    citation_id: format!("[{}]", i + 1),
                    source,
                    line_number,
                    snippet,
                    score,
                })
                .collect();

            let elapsed_ms = ((start.elapsed().as_secs_f64() * 1000.0) * 100.0).round() / 100.0;
            Ok(CitedSearchResponse {
                query: query.to_string(),
                channel_used: SearchChannel::LocalWorkspace,
                hits,
                elapsed_ms,
                metric_source: "measured".into(),
            })
        }
        SearchChannel::LocalSearxngLoopback | SearchChannel::RustXngSidecar => {
            let default_ep = if req.channel == SearchChannel::RustXngSidecar {
                "http://127.0.0.1:8889"
            } else {
                "http://127.0.0.1:8888"
            };
            let base = req
                .searxng_endpoint
                .as_deref()
                .unwrap_or(default_ep)
                .trim_end_matches('/');
            let mut url = reqwest::Url::parse(&format!("{}/search", base))
                .map_err(|e| anyhow!("Invalid SearXNG URL: {}", e))?;
            url.query_pairs_mut()
                .append_pair("q", query)
                .append_pair("format", "json");

            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| anyhow!("HTTP client error: {}", e))?;
            let resp = client
                .get(url)
                .send()
                .await
                .map_err(|e| anyhow!("Local SearXNG request failed: {}", e))?;
            if !resp.status().is_success() {
                return Err(anyhow!(
                    "Local SearXNG returned HTTP {}",
                    resp.status().as_u16()
                ));
            }
            let json: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| anyhow!("Invalid SearXNG JSON response: {}", e))?;
            let mut hits = Vec::new();
            if let Some(arr) = json["results"].as_array() {
                for (i, item) in arr.iter().take(max_results).enumerate() {
                    let source = item["url"].as_str().unwrap_or("unknown").to_string();
                    let raw_snip = item["content"]
                        .as_str()
                        .or_else(|| item["title"].as_str())
                        .unwrap_or("");
                    let (clean, _) = redact_secrets_and_pii(raw_snip);
                    hits.push(CitedSearchHit {
                        citation_id: format!("[{}]", i + 1),
                        source,
                        line_number: 0,
                        snippet: clean.chars().take(200).collect(),
                        score: 1,
                    });
                }
            }
            let elapsed_ms = ((start.elapsed().as_secs_f64() * 1000.0) * 100.0).round() / 100.0;
            Ok(CitedSearchResponse {
                query: query.to_string(),
                channel_used: req.channel.clone(),
                hits,
                elapsed_ms,
                metric_source: "measured".into(),
            })
        }
        SearchChannel::WebResearchMcp => Err(anyhow!(
            "WebResearchMcp external connector is not configured; refusing to fake web search with local files."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn cited_local_search_returns_citations_and_blocks_local_only_ssrf_and_fake_web() {
        let ws = tempdir().unwrap();
        std::fs::write(
            ws.path().join("architecture.md"),
            "Line 1\nVane cited search returns exact file and line citations.\nLine 3\n",
        )
        .unwrap();

        // 1. Local Only hard-blocks web search channel
        let blocked = run_cited_search(
            ws.path(),
            &CitedSearchRequest {
                query: "vane cited".into(),
                channel: SearchChannel::WebResearchMcp,
                max_results: Some(5),
                searxng_endpoint: None,
            },
            true,
        )
        .await;
        assert!(blocked.unwrap_err().to_string().contains("Local Only"));

        // 2. When Local Only is false, unconfigured WebResearchMcp refuses to fake web results
        let unconfigured = run_cited_search(
            ws.path(),
            &CitedSearchRequest {
                query: "vane cited".into(),
                channel: SearchChannel::WebResearchMcp,
                max_results: Some(5),
                searxng_endpoint: None,
            },
            false,
        )
        .await;
        assert!(unconfigured.unwrap_err().to_string().contains("refusing to fake"));

        // 3. SearXNG SSRF userinfo bypass rejected
        let ssrf = run_cited_search(
            ws.path(),
            &CitedSearchRequest {
                query: "vane".into(),
                channel: SearchChannel::LocalSearxngLoopback,
                max_results: Some(5),
                searxng_endpoint: Some("http://127.0.0.1@evil.com:8888".into()),
            },
            false,
        )
        .await;
        assert!(ssrf.is_err());

        // 4. Local workspace cited search returns exact [1] citation with line number & measured timing
        let ok = run_cited_search(
            ws.path(),
            &CitedSearchRequest {
                query: "vane cited".into(),
                channel: SearchChannel::LocalWorkspace,
                max_results: Some(5),
                searxng_endpoint: None,
            },
            true,
        )
        .await
        .unwrap();
        assert_eq!(ok.metric_source, "measured");
        assert_eq!(ok.channel_used, SearchChannel::LocalWorkspace);
        assert_eq!(ok.hits.len(), 1);
        assert_eq!(ok.hits[0].citation_id, "[1]");
        assert_eq!(ok.hits[0].source, "architecture.md");
        assert_eq!(ok.hits[0].line_number, 2);
    }

    #[tokio::test]
    async fn local_searxng_channel_queries_real_loopback_http_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let ws = tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"results":[{"url":"https://docs.rs/tokio","content":"Tokio async runtime"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let res = run_cited_search(
            ws.path(),
            &CitedSearchRequest {
                query: "tokio".into(),
                channel: SearchChannel::RustXngSidecar,
                max_results: Some(5),
                searxng_endpoint: Some(format!("http://{}", addr)),
            },
            false,
        )
        .await
        .unwrap();
        server.await.unwrap();

        assert_eq!(res.channel_used, SearchChannel::RustXngSidecar);
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].source, "https://docs.rs/tokio");
    }
}
