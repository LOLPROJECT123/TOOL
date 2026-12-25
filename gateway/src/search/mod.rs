//! Cited local search (Vane pattern), Local Only hard block, and search channel router (refs #47).
//!
//! - `LocalWorkspace`: searches local workspace files (skipping `.git`, `target`, `node_modules`,
//!   `dist`, `.harness-worktrees`), redacting secrets/PII from snippets and returning `[N]` citations.
//!   The walk never follows symlinks or Windows junctions, re-checks that every file's canonical
//!   path stays inside the canonical workspace, and never reads `.env*` or key/credential files.
//! - `LocalSearxngLoopback` / `RustXngSidecar`: query a local loopback SearXNG-compatible
//!   `/search?format=json` endpoint. The endpoint comes from **server configuration only**
//!   (`HARNESS_SEARXNG_URL` / `HARNESS_RUSTXNG_URL`, default `http://127.0.0.1:8888` / `:8889`),
//!   never from the request body. It must be `http`, loopback, no userinfo, path `/`, no
//!   query or fragment; the client ignores proxy env vars and follows no redirects.
//!   Hard-blocked when `local_only == true`.
//! - `WebResearchMcp`: hard-blocked when `local_only == true`; otherwise returns an honest error
//!   because no external web connector exists yet (never falls back to local files).
//!
//! These are gateway HTTP search channels. They are **not** MCP servers; nothing here speaks MCP.

use crate::egress::{redact_secrets_and_pii, shown_line};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SearchChannel {
    LocalWorkspace,
    LocalSearxngLoopback,
    RustXngSidecar,
    WebResearchMcp,
}

/// One entry in the channel list shown to the UI. Plain metadata, not an MCP tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchChannelInfo {
    pub name: String,
    pub channel: SearchChannel,
    /// Whether this channel may ever run while Local Only mode is on.
    pub allowed_in_local_only: bool,
    /// Whether a request on this channel would be allowed right now (given the current mode).
    pub allowed_now: bool,
    /// Whether the channel has a working backend in this build.
    pub implemented: bool,
    pub description: String,
}

/// Cited search request. The meta-search endpoint is deliberately **not** a request field:
/// unknown fields (e.g. a client-supplied `searxng_endpoint`) are rejected.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CitedSearchRequest {
    pub query: String,
    #[serde(default = "default_channel")]
    pub channel: SearchChannel,
    #[serde(default)]
    pub max_results: Option<usize>,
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

/// Server-side meta-search endpoints (from gateway environment at call time, never the request).
#[derive(Debug, Clone, Default)]
pub struct SearchEndpoints {
    pub searxng: Option<String>,
    pub rustxng: Option<String>,
}

impl SearchEndpoints {
    pub fn from_env() -> Self {
        Self {
            searxng: std::env::var("HARNESS_SEARXNG_URL").ok().filter(|s| !s.trim().is_empty()),
            rustxng: std::env::var("HARNESS_RUSTXNG_URL").ok().filter(|s| !s.trim().is_empty()),
        }
    }

    fn for_channel(&self, channel: &SearchChannel) -> &str {
        match channel {
            SearchChannel::RustXngSidecar => {
                self.rustxng.as_deref().unwrap_or("http://127.0.0.1:8889")
            }
            _ => self.searxng.as_deref().unwrap_or("http://127.0.0.1:8888"),
        }
    }
}

const RUSTXNG_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Blocking: runs `rustxng --version` (scrubbed env) with a hard deadline; kills on timeout.
/// Call from `spawn_blocking`, never directly on an async worker.
pub fn probe_rustxng_installed_blocking(timeout: Duration) -> bool {
    run_probe_with_deadline("rustxng", &["--version"], timeout)
}

fn run_probe_with_deadline(program: &str, args: &[&str], timeout: Duration) -> bool {
    let mut cmd = crate::sandbox::scrubbed_host_command(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Async wrapper: probe off the async worker pool.
pub async fn probe_rustxng_installed() -> bool {
    tokio::task::spawn_blocking(|| probe_rustxng_installed_blocking(RUSTXNG_PROBE_TIMEOUT))
        .await
        .unwrap_or(false)
}

pub fn search_channels(local_only: bool, rustxng_installed: bool) -> Vec<SearchChannelInfo> {
    vec![
        SearchChannelInfo {
            name: "local_cited_search".into(),
            channel: SearchChannel::LocalWorkspace,
            allowed_in_local_only: true,
            allowed_now: true,
            implemented: true,
            description: "Cited search over local workspace files: file path, line number, and [N] citation IDs.".into(),
        },
        SearchChannelInfo {
            name: "searxng_local_search".into(),
            channel: SearchChannel::LocalSearxngLoopback,
            allowed_in_local_only: false,
            allowed_now: !local_only,
            implemented: true,
            description: "Your own SearXNG on this machine (server-configured loopback address). It searches the web, so Local Only blocks it.".into(),
        },
        SearchChannelInfo {
            name: "rustxng_sidecar_search".into(),
            channel: SearchChannel::RustXngSidecar,
            allowed_in_local_only: false,
            allowed_now: !local_only,
            implemented: true,
            description: format!(
                "RustXNG sidecar on this machine (binary found: {}). It searches the web, so Local Only blocks it.",
                if rustxng_installed { "yes" } else { "no" }
            ),
        },
        SearchChannelInfo {
            name: "web_cited_search".into(),
            channel: SearchChannel::WebResearchMcp,
            allowed_in_local_only: false,
            allowed_now: false,
            implemented: false,
            description: "External web research connector. Not built yet: requests return an error.".into(),
        },
    ]
}

/// Validates a server-configured meta-search base URL and returns `<base>/search`.
/// Requires: http, loopback host, no userinfo, path empty or "/", no query, no fragment.
pub fn validated_search_url(base: &str) -> Result<reqwest::Url> {
    let mut parsed = reqwest::Url::parse(base.trim())
        .map_err(|e| anyhow!("Invalid meta-search endpoint: {}", e))?;
    let host_ok = matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if parsed.scheme() != "http"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !host_ok
        || !(parsed.path().is_empty() || parsed.path() == "/")
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(anyhow!(
            "Meta-search endpoint must be http://127.0.0.1, localhost, or [::1] with no userinfo, path, query, or fragment."
        ));
    }
    parsed.set_path("/search");
    Ok(parsed)
}

/// Deterministic channel router enforcing Local Only fail-closed rules and SSRF checks.
pub fn validate_search_channel(
    channel: &SearchChannel,
    local_only: bool,
    endpoints: &SearchEndpoints,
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
            validated_search_url(endpoints.for_channel(channel)).map(|_| ())
        }
    }
}

/// True for files the search walk must never open (env files, private keys, credential stores).
pub fn is_sensitive_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with(".env") {
        return true;
    }
    const EXACT: &[&str] = &[
        ".netrc", "_netrc", ".npmrc", ".pypirc", ".git-credentials", "credentials",
        "credentials.json", "secrets.json", "secrets.yaml", "secrets.yml", "id_rsa", "id_dsa",
        "id_ecdsa", "id_ed25519", "known_hosts", "authorized_keys",
    ];
    if EXACT.contains(&lower.as_str()) {
        return true;
    }
    const PREFIX: &[&str] = &["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];
    if PREFIX.iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    const EXT: &[&str] = &[
        ".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".kdbx", ".asc", ".gpg", ".ppk",
        ".der", ".crt", ".cer",
    ];
    EXT.iter().any(|e| lower.ends_with(e))
}

fn collect_workspace_files(
    root_canon: &Path,
    dir: &Path,
    out: &mut Vec<PathBuf>,
    cap: usize,
) {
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
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(
            name.as_str(),
            ".git" | "target" | "node_modules" | "dist" | ".harness-worktrees"
        ) {
            continue;
        }
        // `DirEntry::file_type` does not follow links; on Windows `is_symlink` is also true
        // for junctions and other name-surrogate reparse points.
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        // Defence in depth: the resolved path must stay inside the resolved workspace.
        let Ok(canon) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !canon.starts_with(root_canon) {
            continue;
        }
        if ft.is_dir() {
            collect_workspace_files(root_canon, &path, out, cap);
        } else if ft.is_file() {
            if is_sensitive_file_name(&name) {
                continue;
            }
            if let Ok(meta) = std::fs::symlink_metadata(&path) {
                if meta.len() <= 512 * 1024 {
                    out.push(path);
                }
            }
        }
    }
}

fn search_workspace_blocking(
    workspace: &Path,
    query: &str,
    max_results: usize,
) -> Vec<CitedSearchHit> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    let Ok(root_canon) = std::fs::canonicalize(workspace) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    collect_workspace_files(&root_canon, workspace, &mut files, 500);

    // Score, source, line number and snippet.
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
        let count = |line: &str| {
            let lower = line.to_ascii_lowercase();
            terms.iter().filter(|t| lower.contains(t.as_str())).count()
        };
        let mut shown = None;
        for (idx, line) in content.lines().enumerate() {
            if count(line) == 0 {
                continue;
            }
            // Only what the line as shown holds counts, before the hit limit.
            let line = shown_line(&mut shown, &content, idx);
            let hits_count = count(line);
            if hits_count > 0 {
                scored.push((hits_count, rel.clone(), idx + 1, line.trim().chars().take(200).collect()));
            }
        }
    }

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    scored.truncate(max_results);

    scored
        .into_iter()
        .enumerate()
        .map(|(i, (score, source, line_number, snippet))| {
            CitedSearchHit { citation_id: format!("[{}]", i + 1), source, line_number, snippet, score }
        })
        .collect()
}

/// Execute cited search strictly on the requested channel (never fakes one channel using another).
pub async fn run_cited_search(
    workspace: &Path,
    req: &CitedSearchRequest,
    local_only: bool,
    endpoints: &SearchEndpoints,
) -> Result<CitedSearchResponse> {
    let start = Instant::now();
    let query = req.query.trim().to_string();
    if query.is_empty() {
        return Err(anyhow!("Search query must not be empty"));
    }
    validate_search_channel(&req.channel, local_only, endpoints)?;
    let max_results = req.max_results.unwrap_or(10).clamp(1, 50);

    match req.channel {
        SearchChannel::LocalWorkspace => {
            let ws = workspace.to_path_buf();
            let q = query.clone();
            let hits = tokio::task::spawn_blocking(move || {
                search_workspace_blocking(&ws, &q, max_results)
            })
            .await
            .map_err(|e| anyhow!("Workspace search task failed: {}", e))?;

            let elapsed_ms = ((start.elapsed().as_secs_f64() * 1000.0) * 100.0).round() / 100.0;
            Ok(CitedSearchResponse {
                query,
                channel_used: SearchChannel::LocalWorkspace,
                hits,
                elapsed_ms,
                metric_source: "measured".into(),
            })
        }
        SearchChannel::LocalSearxngLoopback | SearchChannel::RustXngSidecar => {
            let mut url = validated_search_url(endpoints.for_channel(&req.channel))?;
            url.query_pairs_mut()
                .append_pair("q", &query)
                .append_pair("format", "json");

            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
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
                query,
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

    fn req(query: &str, channel: SearchChannel) -> CitedSearchRequest {
        CitedSearchRequest {
            query: query.into(),
            channel,
            max_results: Some(5),
        }
    }

    #[tokio::test]
    async fn cited_local_search_returns_citations_and_blocks_local_only_ssrf_and_fake_web() {
        let ws = tempdir().unwrap();
        std::fs::write(
            ws.path().join("architecture.md"),
            "Line 1\nVane cited search returns exact file and line citations.\nLine 3\n",
        )
        .unwrap();
        let none = SearchEndpoints::default();

        // 1. Local Only hard-blocks web search channel
        let blocked = run_cited_search(ws.path(), &req("vane cited", SearchChannel::WebResearchMcp), true, &none).await;
        assert!(blocked.unwrap_err().to_string().contains("Local Only"));

        // 2. When Local Only is false, unconfigured WebResearchMcp refuses to fake web results
        let unconfigured = run_cited_search(ws.path(), &req("vane cited", SearchChannel::WebResearchMcp), false, &none).await;
        assert!(unconfigured.unwrap_err().to_string().contains("refusing to fake"));

        // 3. SearXNG SSRF userinfo bypass in server config rejected
        let evil = SearchEndpoints { searxng: Some("http://127.0.0.1@evil.com:8888".into()), rustxng: None };
        let ssrf = run_cited_search(ws.path(), &req("vane", SearchChannel::LocalSearxngLoopback), false, &evil).await;
        assert!(ssrf.is_err());

        // 4. Local workspace cited search returns exact [1] citation with line number & measured timing
        let ok = run_cited_search(ws.path(), &req("vane cited", SearchChannel::LocalWorkspace), true, &none)
            .await
            .unwrap();
        assert_eq!(ok.metric_source, "measured");
        assert_eq!(ok.channel_used, SearchChannel::LocalWorkspace);
        assert_eq!(ok.hits.len(), 1);
        assert_eq!(ok.hits[0].citation_id, "[1]");
        assert_eq!(ok.hits[0].source, "architecture.md");
        assert_eq!(ok.hits[0].line_number, 2);
    }

    #[test]
    fn request_body_cannot_choose_the_meta_search_endpoint() {
        let r: std::result::Result<CitedSearchRequest, _> = serde_json::from_str(
            r#"{"query":"x","channel":"local_searxng_loopback","searxng_endpoint":"http://127.0.0.1:2375"}"#,
        );
        assert!(r.is_err(), "client-supplied endpoint must be rejected, not silently honored");
        let ok: CitedSearchRequest =
            serde_json::from_str(r#"{"query":"x","channel":"local_searxng_loopback"}"#).unwrap();
        assert_eq!(ok.channel, SearchChannel::LocalSearxngLoopback);
    }

    #[test]
    fn endpoint_must_be_bare_loopback_root() {
        assert_eq!(
            validated_search_url("http://127.0.0.1:8888").unwrap().as_str(),
            "http://127.0.0.1:8888/search"
        );
        assert_eq!(
            validated_search_url("http://localhost:8888/").unwrap().as_str(),
            "http://localhost:8888/search"
        );
        assert!(validated_search_url("http://[::1]:8888/").is_ok());
        for bad in [
            "http://127.0.0.1@evil.com:8888",
            "http://user:pw@127.0.0.1:8888",
            "http://user@127.0.0.1:8888",
            "http://:pw@127.0.0.1:8888",
            "https://127.0.0.1:8888",
            "http://10.0.0.5:8888",
            "http://evil.com",
            "http://127.0.0.1:2375/containers/json",
            "http://127.0.0.1:8888/admin?x=1",
            "http://127.0.0.1:8888/?x=1",
            "http://127.0.0.1:8888/#frag",
            "file:///etc/passwd",
        ] {
            assert!(validated_search_url(bad).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn walk_cites_lines_as_the_whole_file_shows_them() {
        let ws = tempdir().unwrap();
        // Made-up: a key block and a token, put together while the test runs.
        let body = "Qz7mK2pX".repeat(7);
        let token = ["gh", "p_", &"a1B2".repeat(9)].concat();
        let text = format!(
            "needle first\r\n{}\r\n{body}needle\r\n{body}\r\n{}\r\ntoken {token} needle\r\n",
            ["-----BEGIN ", "PRIVATE KEY", "-----"].concat(),
            ["-----END ", "PRIVATE KEY", "-----"].concat(),
        );
        std::fs::write(ws.path().join("notes.md"), text).unwrap();
        let hits = search_workspace_blocking(ws.path(), "needle", 50);
        let shown: Vec<(usize, &str)> = hits.iter().map(|h| (h.line_number, h.snippet.as_str())).collect();
        // Line 3 holds the word only in hidden text.
        let wanted = vec![(1, "needle first"), (6, "token [REDACTED_SECRET] needle")];
        assert!(shown == wanted, "{} hits, or one is not the shown line", shown.len());
        // A hit on hidden text takes no place under the limit.
        let first_two: Vec<usize> = search_workspace_blocking(ws.path(), "needle", 2).iter().map(|h| h.line_number).collect();
        assert!(first_two == [1, 6], "a hidden hit took a place");
    }

    /// Run by hand: the time of a search with a hit in each of 500 files.
    #[test]
    #[ignore]
    fn cited_search_timing() {
        let ws = tempdir().unwrap();
        // Made-up: a token, put together while the test runs.
        let token = ["gh", "p_", &"a1B2".repeat(9)].concat();
        let filler = "an ordinary line of a file, nothing in it\n".repeat(390);
        for n in 0..500 {
            let text = format!("{filler}token {token} needle\n");
            std::fs::write(ws.path().join(format!("f{n:03}.txt")), text).unwrap();
        }
        let started = std::time::Instant::now();
        let hits = search_workspace_blocking(ws.path(), "needle", 500);
        println!("500 files of 16 KB, a hit in each: {:?}", started.elapsed());
        assert!(hits.len() == 500, "{} hits", hits.len());
        assert!(hits.iter().all(|h| h.snippet == "token [REDACTED_SECRET] needle"), "a line is not marked");
    }

    #[test]
    fn walk_skips_env_and_key_files() {
        let ws = tempdir().unwrap();
        std::fs::write(ws.path().join(".env"), "needle=sk-live-secret\n").unwrap();
        std::fs::write(ws.path().join(".env.local"), "needle=other\n").unwrap();
        std::fs::write(ws.path().join("server.pem"), "needle pem\n").unwrap();
        std::fs::write(ws.path().join("id_ed25519"), "needle key\n").unwrap();
        std::fs::write(ws.path().join("notes.md"), "needle in notes\n").unwrap();
        let hits = search_workspace_blocking(ws.path(), "needle", 50);
        let sources: Vec<_> = hits.iter().map(|h| h.source.as_str()).collect();
        assert_eq!(sources, vec!["notes.md"], "got {sources:?}");
    }

    /// Creates a directory link: symlink on Unix; on Windows a junction (needs no privilege).
    fn make_dir_link(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        }
    }

    #[test]
    fn walk_does_not_follow_directory_links_out_of_workspace() {
        let outside = tempdir().unwrap();
        std::fs::write(outside.path().join("leak.txt"), "needle outside secret\n").unwrap();
        let ws = tempdir().unwrap();
        std::fs::write(ws.path().join("inside.md"), "needle inside\n").unwrap();
        let link = ws.path().join("escape");
        assert!(make_dir_link(outside.path(), &link), "could not create dir link/junction");
        assert!(std::fs::metadata(link.join("leak.txt")).is_ok(), "link should resolve");

        let hits = search_workspace_blocking(ws.path(), "needle", 50);
        let sources: Vec<_> = hits.iter().map(|h| h.source.as_str()).collect();
        assert_eq!(sources, vec!["inside.md"], "walk followed a link: {sources:?}");
    }

    /// Kills the "drop the is_symlink skip" mutant on its own: a link that stays inside the
    /// workspace passes the canonical check, so only the link skip prevents double-reading.
    #[test]
    fn walk_skips_links_even_inside_workspace() {
        let ws = tempdir().unwrap();
        std::fs::create_dir(ws.path().join("real")).unwrap();
        std::fs::write(ws.path().join("real").join("a.md"), "needle\n").unwrap();
        assert!(make_dir_link(&ws.path().join("real"), &ws.path().join("alias")));
        let hits = search_workspace_blocking(ws.path(), "needle", 50);
        let sources: Vec<_> = hits.iter().map(|h| h.source.as_str()).collect();
        assert_eq!(sources, vec!["real/a.md"], "link was walked: {sources:?}");
    }

    #[cfg(unix)]
    #[test]
    fn walk_does_not_follow_file_symlink_to_secret() {
        let outside = tempdir().unwrap();
        std::fs::write(outside.path().join("creds.txt"), "needle outside\n").unwrap();
        let ws = tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path().join("creds.txt"), ws.path().join("notes.txt")).unwrap();
        let hits = search_workspace_blocking(ws.path(), "needle", 50);
        assert!(hits.is_empty(), "file symlink followed: {hits:?}");
    }

    #[test]
    fn probe_of_missing_binary_is_false_and_bounded() {
        let t = Instant::now();
        assert!(!run_probe_with_deadline(
            "definitely-not-a-real-binary-xyz",
            &[],
            Duration::from_secs(2)
        ));
        assert!(t.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn probe_kills_hung_child_at_deadline() {
        #[cfg(windows)]
        let (prog, args): (&str, &[&str]) = ("powershell", &["-NoProfile", "-Command", "Start-Sleep -Seconds 30"]);
        #[cfg(not(windows))]
        let (prog, args): (&str, &[&str]) = ("sleep", &["30"]);
        let t = Instant::now();
        assert!(!run_probe_with_deadline(prog, args, Duration::from_millis(1500)));
        assert!(t.elapsed() < Duration::from_secs(10), "probe did not honor deadline: {:?}", t.elapsed());
    }

    #[test]
    fn channel_list_is_honest() {
        let ch = search_channels(true, false);
        let web = ch.iter().find(|c| c.channel == SearchChannel::WebResearchMcp).unwrap();
        assert!(!web.implemented && !web.allowed_now && !web.allowed_in_local_only);
        let sx = ch.iter().find(|c| c.channel == SearchChannel::LocalSearxngLoopback).unwrap();
        assert!(!sx.allowed_in_local_only && !sx.allowed_now);
        let sx2 = search_channels(false, false);
        assert!(sx2.iter().find(|c| c.channel == SearchChannel::LocalSearxngLoopback).unwrap().allowed_now);
        assert!(!sx2.iter().find(|c| c.channel == SearchChannel::LocalSearxngLoopback).unwrap().allowed_in_local_only);
        for c in ch {
            assert!(!c.description.contains("MCP"), "{}", c.description);
        }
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
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = r#"{"results":[{"url":"https://docs.rs/tokio","content":"Tokio async runtime"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            head
        });

        let eps = SearchEndpoints { searxng: None, rustxng: Some(format!("http://{}", addr)) };
        let res = run_cited_search(ws.path(), &req("tokio", SearchChannel::RustXngSidecar), false, &eps)
            .await
            .unwrap();
        let head = server.await.unwrap();

        assert!(head.starts_with("GET /search?q=tokio&format=json "), "{head}");
        assert_eq!(res.channel_used, SearchChannel::RustXngSidecar);
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].source, "https://docs.rs/tokio");
    }
}
