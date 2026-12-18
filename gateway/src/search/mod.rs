//! Cited local search (Vane pattern), Local Only hard block, and research MCP channel router (issue #47).
//!
//! - Performs real local workspace cited search (file path + 1-based line number + `[N]` citation IDs),
//!   skipping `.git`, `target`, and `node_modules` and respecting workspace boundaries.
//! - Hard-blocks `WebResearchMcp` and any non-loopback search endpoint whenever `local_only == true`.
//! - Exposes the read-only Research MCP pack descriptor and deterministic channel router.

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SearchChannel {
    LocalWorkspace,
    LocalSearxngLoopback,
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
    pub source: String,      // workspace-relative path
    pub line_number: usize,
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
            description: "Self-hosted loopback SearXNG endpoint (requires Local Only disabled for external web queries).".into(),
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
    let Some(rest) = url.trim().strip_prefix("http://") else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or("");
    matches!(host, "127.0.0.1" | "localhost")
}

/// Deterministic channel router enforcing Local Only fail-closed rules.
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
        SearchChannel::LocalSearxngLoopback => {
            if local_only {
                return Err(anyhow!(
                    "Local Only mode hard-blocks SearXNG web meta-search."
                ));
            }
            let ep = searxng_endpoint.unwrap_or("http://127.0.0.1:8888");
            if !is_loopback_http(ep) {
                return Err(anyhow!(
                    "SearXNG endpoint '{}' must be local loopback http://127.0.0.1 or localhost.",
                    ep
                ));
            }
            Ok(())
        }
    }
}

fn collect_workspace_files(root: &Path, dir: &Path, out: &mut Vec<std::path::PathBuf>, cap: usize) {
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
            collect_workspace_files(root, &path, out, cap);
        } else if path.is_file() {
            if let Ok(meta) = entry.metadata() {
                if meta.len() <= 512 * 1024 {
                    out.push(path);
                }
            }
        }
    }
}

/// Execute cited local workspace search (or enforce Local Only hard block on remote channels).
pub fn run_cited_search(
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

    let terms: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let max_results = req.max_results.unwrap_or(10).clamp(1, 50);

    let mut files = Vec::new();
    collect_workspace_files(workspace, workspace, &mut files, 500);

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
                let snippet: String = line.trim().chars().take(200).collect();
                scored.push((hits_count, rel.clone(), idx + 1, snippet));
            }
        }
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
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
        channel_used: req.channel.clone(),
        hits,
        elapsed_ms,
        metric_source: "measured".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn cited_local_search_returns_citations_and_local_only_hard_blocks_web() {
        let ws = tempdir().unwrap();
        std::fs::write(
            ws.path().join("architecture.md"),
            "Line 1\nVane cited search returns exact file and line citations.\nLine 3\n",
        )
        .unwrap();

        // Local Only hard-blocks web search channel
        let blocked = run_cited_search(
            ws.path(),
            &CitedSearchRequest {
                query: "vane cited".into(),
                channel: SearchChannel::WebResearchMcp,
                max_results: Some(5),
                searxng_endpoint: None,
            },
            true,
        );
        assert!(blocked.is_err());
        assert!(blocked.unwrap_err().to_string().contains("Local Only"));

        // Local workspace cited search returns exact [1] citation with line number & measured timing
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
        .unwrap();
        assert_eq!(ok.metric_source, "measured");
        assert_eq!(ok.hits.len(), 1);
        assert_eq!(ok.hits[0].citation_id, "[1]");
        assert_eq!(ok.hits[0].source, "architecture.md");
        assert_eq!(ok.hits[0].line_number, 2);
    }
}
