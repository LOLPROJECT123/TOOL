//! Local engine probes: honest capability/health/context reporting (refs #29).
//!
//! Scope of this module (and only this):
//! - Static probe: is the engine binary on PATH and does `<bin> --version` exit 0 within a
//!   deadline? Runs with a cleared environment, is killed at the deadline, and must be called
//!   off the async worker pool (`probe_all_engines_async` uses `spawn_blocking`).
//! - Live probe: query a running loopback llama-server/OpenAI-compatible endpoint for
//!   `/props` (`loaded_ctx`) and `/v1/models` (`declared_ctx`), without proxies or redirects.
//!
//! Not in this module: spawning engines, spawn arguments, VRAM admission/tiering, or
//! generation-parameter logging. Earlier drafts had those, but nothing in the gateway called
//! them, so they were removed rather than shipped as unverified claims.

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Deadline for `<bin> --version`.
pub const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Honest capability state: never hardcode `true` when an engine has not been probed.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityState {
    VerifiedTrue,
    VerifiedFalse,
    Unprobed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapabilityMatrix {
    pub tool_calling: CapabilityState,
    pub structured_output: CapabilityState,
    pub vision: CapabilityState,
    pub speculative_decoding: CapabilityState,
    pub streaming: CapabilityState,
}

impl CapabilityMatrix {
    pub fn unprobed() -> Self {
        Self {
            tool_calling: CapabilityState::Unprobed,
            structured_output: CapabilityState::Unprobed,
            vision: CapabilityState::Unprobed,
            speculative_decoding: CapabilityState::Unprobed,
            streaming: CapabilityState::Unprobed,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EngineAvailability {
    /// HTTP `/props` or `/v1/models` probe succeeded on a live endpoint.
    RunningHealthy,
    /// Binary exists AND `--version` exited 0 within the deadline; no live server checked.
    BinaryExecutable,
    NotInstalled,
    UnsupportedPlatform,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineProbeResult {
    pub engine_id: String,
    pub availability: EngineAvailability,
    pub binary_path: Option<String>,
    pub binary_version: Option<String>,
    /// Populated ONLY when a live HTTP probe actually succeeded (never fabricated).
    pub proxy_base_url: Option<String>,
    /// Model's declared max context length (e.g. from model metadata), if probed.
    pub declared_ctx: Option<usize>,
    /// Actually loaded runtime context window (e.g. llama-server `/props` `n_ctx`), if probed.
    pub loaded_ctx: Option<usize>,
    pub capabilities: CapabilityMatrix,
    pub notes: String,
}

pub trait EngineAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    /// Blocking (runs a subprocess with a deadline). Call via `spawn_blocking`.
    fn probe(&self) -> EngineProbeResult;
}

/// Run `bin args…` with a cleared environment and a hard deadline. Returns the first line of
/// stdout (or "ok") on exit status 0; `None` on spawn failure, non-zero exit, or timeout (the
/// child is killed and reaped).
fn run_version_probe(bin: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        cmd.env("SystemRoot", &sys_root);
        cmd.env("PATH", format!(r"{}\System32;{}", sys_root, sys_root));
    }
    #[cfg(not(target_os = "windows"))]
    {
        cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    }
    let mut child = cmd.spawn().ok()?;
    // Drain stdout on a thread so a chatty binary cannot block on a full pipe.
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout).take(64 * 1024).read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let status = status?;
    // The child has exited (or was killed), so its stdout is closed; but a grandchild could
    // still hold the pipe open. Never wait for the reader past the deadline.
    let out = if reader.is_finished() || wait_finished(&reader, deadline) {
        reader.join().unwrap_or_default()
    } else {
        Vec::new()
    };
    if !status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out);
    let line = text
        .lines()
        .next()
        .unwrap_or("ok")
        .trim()
        .chars()
        .take(120)
        .collect::<String>();
    Some(if line.is_empty() { "ok".into() } else { line })
}

fn wait_finished<T>(h: &std::thread::JoinHandle<T>, deadline: Instant) -> bool {
    while Instant::now() < deadline + Duration::from_millis(200) {
        if h.is_finished() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn probe_binary_version(bin: &str) -> Option<String> {
    run_version_probe(bin, &["--version"], VERSION_PROBE_TIMEOUT)
}

/// Validates a user-supplied live-engine base URL: http, loopback, no userinfo, path `/` or
/// `/v1`, no query/fragment. Returns the root URL (path `/`).
fn validated_engine_root(base_url: &str) -> Result<reqwest::Url> {
    let mut parsed = reqwest::Url::parse(base_url.trim())
        .map_err(|e| anyhow!("Invalid engine endpoint URL: {}", e))?;
    let path = parsed.path().trim_end_matches('/');
    if parsed.scheme() != "http"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        || !(path.is_empty() || path == "/v1")
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(anyhow!(
            "Live engine probe only allows http://127.0.0.1, localhost, or [::1] (optional /v1), without userinfo, query, or fragment."
        ));
    }
    parsed.set_path("/");
    Ok(parsed)
}

/// Probe a live loopback OpenAI-compatible / llama-server endpoint for real health,
/// `loaded_ctx` (via `/props`), and `declared_ctx` (via `/v1/models`).
/// Blocks non-loopback hosts, userinfo, extra paths/queries, proxies, and redirects.
pub async fn probe_live_http_engine(engine_id: &str, base_url: &str) -> Result<EngineProbeResult> {
    let root = validated_engine_root(base_url)?;
    crate::providers::validate_endpoint(engine_id, base_url, true)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?;

    let mut loaded_ctx: Option<usize> = None;
    let mut declared_ctx: Option<usize> = None;
    let mut healthy = false;

    let mut props = root.clone();
    props.set_path("/props");
    if let Ok(r) = client.get(props).send().await {
        if r.status().is_success() {
            healthy = true;
            if let Ok(v) = r.json::<serde_json::Value>().await {
                loaded_ctx = v["default_generation_settings"]["n_ctx"]
                    .as_u64()
                    .map(|n| n as usize);
                declared_ctx = v["n_ctx_train"].as_u64().map(|n| n as usize);
            }
        }
    }

    let mut models = root.clone();
    models.set_path("/v1/models");
    if let Ok(r) = client.get(models).send().await {
        if r.status().is_success() {
            healthy = true;
            if declared_ctx.is_none() {
                if let Ok(v) = r.json::<serde_json::Value>().await {
                    declared_ctx = v["data"][0]["meta"]["n_ctx_train"]
                        .as_u64()
                        .or_else(|| v["data"][0]["context_length"].as_u64())
                        .map(|n| n as usize);
                }
            }
        }
    }

    if !healthy {
        return Err(anyhow!(
            "Engine endpoint '{}' did not respond healthy on /props or /v1/models.",
            base_url
        ));
    }

    let root_str = root.as_str().trim_end_matches('/').to_string();
    Ok(EngineProbeResult {
        engine_id: engine_id.to_string(),
        availability: EngineAvailability::RunningHealthy,
        binary_path: None,
        binary_version: None,
        proxy_base_url: Some(format!("{}/v1", root_str)),
        declared_ctx,
        loaded_ctx,
        capabilities: CapabilityMatrix::unprobed(),
        notes: format!(
            "Live HTTP probe healthy on {} (loaded_ctx={:?}, declared_ctx={:?}). Capabilities not probed.",
            root_str, loaded_ctx, declared_ctx
        ),
    })
}

/// Static PATH + `--version` probe shared by every adapter.
fn static_probe(id: &str, candidates: &[&str], found_note: &str, missing_note: &str) -> EngineProbeResult {
    let bin = candidates.iter().find_map(|c| find_in_path(c));
    let version = bin.as_deref().and_then(probe_binary_version);
    let ok = version.is_some();
    EngineProbeResult {
        engine_id: id.into(),
        availability: if ok {
            EngineAvailability::BinaryExecutable
        } else {
            EngineAvailability::NotInstalled
        },
        binary_path: if ok { bin } else { None },
        binary_version: version,
        proxy_base_url: None, // Never fabricate a proxy URL until a live server is probed.
        declared_ctx: None,
        loaded_ctx: None,
        capabilities: CapabilityMatrix::unprobed(),
        notes: if ok { found_note.into() } else { missing_note.into() },
    }
}

#[derive(Default)]
pub struct LlamaCppAdapter;

impl EngineAdapter for LlamaCppAdapter {
    fn id(&self) -> &'static str {
        "llamacpp"
    }
    fn probe(&self) -> EngineProbeResult {
        static_probe(
            self.id(),
            &["llama-server", "llama-server.exe"],
            "llama-server ran --version; capabilities and loaded_ctx stay unprobed until a live server is checked.",
            "llama-server not found on PATH, or --version failed or timed out.",
        )
    }
}

pub struct RapidMlxAdapter;

impl EngineAdapter for RapidMlxAdapter {
    fn id(&self) -> &'static str {
        "rapid_mlx"
    }
    fn probe(&self) -> EngineProbeResult {
        #[cfg(target_os = "macos")]
        {
            static_probe(
                self.id(),
                &["mlx_lm.server", "rapid-mlx"],
                "MLX server ran --version (macOS).",
                "MLX server not found on PATH, or --version failed or timed out.",
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            EngineProbeResult {
                engine_id: self.id().into(),
                availability: EngineAvailability::UnsupportedPlatform,
                binary_path: None,
                binary_version: None,
                proxy_base_url: None,
                declared_ctx: None,
                loaded_ctx: None,
                capabilities: CapabilityMatrix::unprobed(),
                notes: "MLX runs on macOS only.".into(),
            }
        }
    }
}

pub struct UzuAdapter;

impl EngineAdapter for UzuAdapter {
    fn id(&self) -> &'static str {
        "uzu"
    }
    fn probe(&self) -> EngineProbeResult {
        static_probe(
            self.id(),
            &["uzu", "uzu.exe"],
            "uzu ran --version.",
            "uzu not found on PATH, or --version failed or timed out.",
        )
    }
}

pub struct StrataAdapter;

impl EngineAdapter for StrataAdapter {
    fn id(&self) -> &'static str {
        "strata"
    }
    fn probe(&self) -> EngineProbeResult {
        static_probe(
            self.id(),
            &["strata", "strata.exe"],
            "strata ran --version.",
            "strata not found on PATH, or --version failed or timed out.",
        )
    }
}

pub struct HermesAdapter;

impl EngineAdapter for HermesAdapter {
    fn id(&self) -> &'static str {
        "hermes"
    }
    fn probe(&self) -> EngineProbeResult {
        static_probe(
            self.id(),
            &["hermes", "hermes.exe"],
            "hermes ran --version.",
            "hermes not found on PATH, or --version failed or timed out.",
        )
    }
}

fn find_in_path(bin: &str) -> Option<String> {
    find_in(&std::env::var_os("PATH")?, bin)
}

/// Only the absolute folders of `path`: nothing is looked for relative to the
/// current folder.
fn find_in(path: &std::ffi::OsStr, bin: &str) -> Option<String> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(bin))
        .find(|candidate| crate::detect::is_program(candidate))
        .map(|found| found.to_string_lossy().into_owned())
}

/// Blocking: probes every adapter (each `--version` bounded by `VERSION_PROBE_TIMEOUT`).
pub fn probe_all_engines() -> Vec<EngineProbeResult> {
    let adapters: Vec<Box<dyn EngineAdapter>> = vec![
        Box::new(LlamaCppAdapter),
        Box::new(RapidMlxAdapter),
        Box::new(UzuAdapter),
        Box::new(StrataAdapter),
        Box::new(HermesAdapter),
    ];
    adapters.into_iter().map(|a| a.probe()).collect()
}

/// Async entry point for handlers: runs the blocking probes on the blocking pool.
pub async fn probe_all_engines_async() -> Result<Vec<EngineProbeResult>> {
    tokio::task::spawn_blocking(probe_all_engines)
        .await
        .map_err(|e| anyhow!("engine probe task failed: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn live_http_probe_reads_loaded_vs_declared_ctx_and_never_fabricates_proxy_url() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Static probe without running server must NEVER fabricate proxy_base_url or capabilities
        let probed = probe_all_engines_async().await.unwrap();
        for p in &probed {
            assert!(p.proxy_base_url.is_none(), "static probe fabricated proxy_base_url for {}", p.engine_id);
            assert_eq!(p.capabilities, CapabilityMatrix::unprobed());
        }
        assert!(probed.iter().any(|e| e.engine_id == "strata"));
        assert!(probed.iter().any(|e| e.engine_id == "hermes"));

        // Mock llama-server /props + /v1/models on 127.0.0.1:0
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Each connection in a task of its own, at most 8 at a time. The probe
        // asks for the next thing only after an answer, and a request is noted
        // before it is answered, so `seen` is in the order asked.
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let server = tokio::spawn(async move {
            let mut open = tokio::task::JoinSet::new();
            while let Ok((mut sock, _)) = listener.accept().await {
                while open.try_join_next().is_some() {}
                if open.len() >= 8 {
                    continue;
                }
                let log = log.clone();
                open.spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let body = if req.starts_with("GET /props") {
                        r#"{"default_generation_settings":{"n_ctx":8192},"n_ctx_train":131072}"#
                    } else {
                        r#"{"data":[{"id":"qwen3-8b","context_length":131072}]}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    log.lock().unwrap().push(req.lines().next().unwrap_or("").to_string());
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let live = probe_live_http_engine("llamacpp", &format!("http://{}/v1", addr))
            .await
            .unwrap();
        server.abort();
        let seen = seen.lock().unwrap().clone();
        assert!(seen[0].starts_with("GET /props "), "{seen:?}");
        assert!(seen[1].starts_with("GET /v1/models "), "{seen:?}");
        assert_eq!(live.availability, EngineAvailability::RunningHealthy);
        assert_eq!(live.loaded_ctx, Some(8192));
        assert_eq!(live.declared_ctx, Some(131072));
        assert_eq!(live.proxy_base_url.as_deref(), Some(format!("http://{}/v1", addr).as_str()));
        assert_eq!(live.capabilities, CapabilityMatrix::unprobed());
    }

    #[test]
    fn engine_programs_are_looked_for_in_absolute_path_folders_only() {
        // Cargo runs tests in the crate's folder, so this folder can be named
        // both ways.
        let dir = tempfile::tempdir_in(".").unwrap();
        let name = dir.path().file_name().unwrap();
        crate::detect::probe_tests::put(dir.path(), "strata");
        assert_eq!(find_in(name, "strata"), None);
        let absolute = std::env::current_dir().unwrap().join(name);
        assert!(find_in(absolute.as_os_str(), "strata").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_executed_does_not_hide_an_engine_later_in_the_path() {
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(first.path().join("strata"), "").unwrap();
        let program = crate::detect::probe_tests::put(second.path(), "strata");
        let path = std::env::join_paths([first.path(), second.path()]).unwrap();
        assert_eq!(find_in(&path, "strata"), Some(program.to_string_lossy().into_owned()));
    }

    #[test]
    fn live_probe_url_must_be_bare_loopback() {
        assert!(validated_engine_root("http://127.0.0.1:8080").is_ok());
        assert!(validated_engine_root("http://localhost:8080/v1/").is_ok());
        for bad in [
            "http://127.0.0.1@evil.com",
            "http://user@127.0.0.1:8080",
            "http://:pw@127.0.0.1:8080",
            "https://127.0.0.1:8080",
            "http://10.1.2.3:8080",
            "http://127.0.0.1:2375/containers/json",
            "http://127.0.0.1:8080/?x=1",
            "http://127.0.0.1:8080/v1#f",
        ] {
            assert!(validated_engine_root(bad).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn version_probe_missing_binary_is_none() {
        assert!(run_version_probe("definitely-not-a-real-engine-xyz", &["--version"], Duration::from_secs(1)).is_none());
    }

    fn hang_cmd() -> (String, Vec<&'static str>) {
        #[cfg(windows)]
        {
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
            (
                format!(r"{}\System32\WindowsPowerShell\v1.0\powershell.exe", root),
                vec!["-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 30"],
            )
        }
        #[cfg(not(windows))]
        {
            ("/bin/sleep".to_string(), vec!["30"])
        }
    }

    #[test]
    fn version_probe_kills_hung_binary_at_deadline() {
        let (bin, args) = hang_cmd();
        let t = Instant::now();
        assert!(run_version_probe(&bin, &args, Duration::from_millis(1500)).is_none());
        assert!(t.elapsed() < Duration::from_secs(10), "probe ignored deadline: {:?}", t.elapsed());
    }

    #[test]
    fn version_probe_reads_first_stdout_line_of_real_binary() {
        #[cfg(windows)]
        let (bin, args) = (
            format!(
                r"{}\System32\cmd.exe",
                std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())
            ),
            vec!["/C", "echo engine 1.2.3"],
        );
        #[cfg(not(windows))]
        let (bin, args) = ("/bin/echo".to_string(), vec!["engine 1.2.3"]);
        assert_eq!(
            run_version_probe(&bin, &args, Duration::from_secs(5)).as_deref(),
            Some("engine 1.2.3")
        );
    }
}
