use crate::harness_engine::line_hash;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use crate::sandbox::{LaunchOutput, SandboxMode, SandboxTier};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub task_id: String,
    pub path: String,
    pub branch: String,
    pub head: String,
    pub dirty_files: usize,
    pub is_main: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeDiff {
    pub task_id: String,
    pub path: String,
    pub stat: String,
    pub diff: String,
    pub changed_files: Vec<String>,
}

/// Sanitize task_id so it is safe as a git branch suffix and directory name.
pub fn sanitize_task_id(raw: &str) -> Result<String> {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-').to_string();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(anyhow!("Invalid task_id '{}': must be 1..64 safe chars", raw));
    }
    Ok(trimmed)
}

fn worktrees_root(repo_path: &Path) -> PathBuf {
    repo_path.join(".harness-worktrees")
}

/// The null device, as git on this platform accepts it.
const GIT_NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// An absolute path that never exists and is never inside a repository.
/// HOME, XDG_CONFIG_HOME, core.hooksPath and the gpg programs point here.
/// Same choice as `no_such_dir` in PR #92's `sandbox/git_readonly.rs`
/// (follow-up: share it once both are merged).
fn git_no_such_dir() -> String {
    if cfg!(windows) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        format!(r"{}\System32\harnessd-no-home", root)
    } else {
        "/dev/null".into()
    }
}

/// Environment for host-side git: no global, XDG or system config, and
/// HOME (USERPROFILE/HOMEDRIVE/HOMEPATH on Windows) moved to a folder that
/// never exists, because git older than 2.32 ignores GIT_CONFIG_GLOBAL and
/// would read `$HOME/.gitconfig`.
fn hardened_git_env() -> Vec<(String, String)> {
    let home = git_no_such_dir();
    let mut env: Vec<(String, String)> = vec![
        ("GIT_CONFIG_GLOBAL".into(), GIT_NULL_DEVICE.into()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
        ("XDG_CONFIG_HOME".into(), home.clone()),
        ("HOME".into(), home.clone()),
    ];
    if cfg!(windows) {
        env.push(("USERPROFILE".into(), home.clone()));
        if let Some((drive, path)) = home.split_once(':') {
            env.push(("HOMEDRIVE".into(), format!("{}:", drive)));
            env.push(("HOMEPATH".into(), path.to_string()));
        }
    }
    env
}

/// `-c` overrides for every config key the worktree git commands here could
/// use to start a program: fsmonitor, hooks (post-checkout and
/// reference-transaction run on `worktree add` / `branch -d`), gpg, and
/// submodule recursion. `diff` callers also pass `--no-ext-diff
/// --no-textconv`.
fn hardened_git_overrides() -> Vec<String> {
    let none = git_no_such_dir();
    vec![
        "core.fsmonitor=false".into(),
        format!("core.hooksPath={}", none),
        "safe.bareRepository=explicit".into(),
        "submodule.recurse=false".into(),
        "status.submoduleSummary=false".into(),
        "log.showSignature=false".into(),
        format!("gpg.program={}", none),
        format!("gpg.ssh.program={}", none),
        format!("gpg.x509.program={}", none),
    ]
}

/// Names of filter drivers the repository's config defines
/// (`filter.<name>.clean|smudge|process`). Reading config never starts a
/// program. Names come from `--name-only --null`, so spaces or quotes in a
/// name cannot split an entry.
fn repo_filter_drivers(repo: &Path) -> Vec<String> {
    let out = crate::sandbox::scrubbed_host_command("git")
        .envs(hardened_git_env())
        .arg("--no-pager")
        .arg("-C")
        .arg(repo)
        .args(["config", "--null", "--name-only", "--get-regexp", r"^filter\..*\.(clean|smudge|process)$"])
        .output();
    let Ok(out) = out else { return Vec::new() };
    let mut names: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter_map(|key| {
            let key = key.trim_matches(['\n', '\r']);
            let rest = key.strip_prefix("filter.")?;
            let (name, _) = rest.rsplit_once('.')?;
            (!name.is_empty()).then(|| name.to_string())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Host-side git for the worktree commands (`git -C <repo> ...`), with the
/// repository's ability to start programs switched off: hardened env, the
/// overrides above, and every configured clean/smudge/process filter driver
/// emptied (git treats an empty filter command as no filter).
fn hardened_git(repo: &Path) -> Command {
    let mut cmd = crate::sandbox::scrubbed_host_command("git");
    cmd.envs(hardened_git_env()).arg("--no-pager").arg("-C").arg(repo);
    for kv in hardened_git_overrides() {
        cmd.arg("-c").arg(kv);
    }
    // `-c` splits at the first '=', so names containing one go through
    // GIT_CONFIG_COUNT (git 2.31+) instead.
    let mut env_overrides: Vec<(String, String)> = Vec::new();
    for name in repo_filter_drivers(repo) {
        for (key, value) in [("clean", ""), ("smudge", ""), ("process", ""), ("required", "false")] {
            if name.contains('=') {
                env_overrides.push((format!("filter.{}.{}", name, key), value.to_string()));
            } else {
                cmd.arg("-c").arg(format!("filter.{}.{}={}", name, key, value));
            }
        }
    }
    if !env_overrides.is_empty() {
        cmd.env("GIT_CONFIG_COUNT", env_overrides.len().to_string());
        for (i, (k, v)) in env_overrides.into_iter().enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{}", i), k).env(format!("GIT_CONFIG_VALUE_{}", i), v);
        }
    }
    cmd
}

/// Create an isolated git worktree on branch `harness/<task_id>` (T3 Code & Orca pattern).
pub fn create_worktree(
    repo_path: &Path,
    task_id: &str,
    base_ref: Option<&str>,
) -> Result<WorktreeInfo> {
    let safe_id = sanitize_task_id(task_id)?;
    let root = worktrees_root(repo_path);
    std::fs::create_dir_all(&root).context("create .harness-worktrees dir")?;
    let wt_path = root.join(&safe_id);
    if wt_path.exists() {
        return Err(anyhow!(
            "Worktree '{}' already exists at {}",
            safe_id,
            wt_path.display()
        ));
    }

    let branch = format!("harness/{}", safe_id);
    let base = base_ref.unwrap_or("HEAD");

    let out = hardened_git(repo_path)
        .args(["worktree", "add", "-b", &branch])
        .arg(&wt_path)
        .arg(base)
        .output()
        .context("failed to execute git worktree add")?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!("git worktree add failed: {}", stderr.trim()));
    }

    let head = git_rev_parse_head(&wt_path).unwrap_or_default();
    Ok(WorktreeInfo {
        task_id: safe_id,
        path: wt_path.to_string_lossy().to_string(),
        branch,
        head,
        dirty_files: 0,
        is_main: false,
    })
}

fn git_rev_parse_head(dir: &Path) -> Option<String> {
    let out = hardened_git(dir)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        None
    }
}

fn git_dirty_count(dir: &Path) -> usize {
    let out = hardened_git(dir)
        .args(["status", "--porcelain", "--ignore-submodules=all"])
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count(),
        _ => 0,
    }
}

/// List all active git worktrees for `repo_path`.
pub fn list_worktrees(repo_path: &Path) -> Result<Vec<WorktreeInfo>> {
    let out = hardened_git(repo_path)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .context("failed to execute git worktree list")?;

    if !out.status.success() {
        return Err(anyhow!(
            "git worktree list failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let mut results = Vec::new();
    let mut cur_path: Option<String> = None;
    let mut cur_head = String::new();
    let mut cur_branch = String::new();

    let flush = |results: &mut Vec<WorktreeInfo>,
                 path_opt: &mut Option<String>,
                 head: &mut String,
                 branch: &mut String| {
        if let Some(p) = path_opt.take() {
            let pb = PathBuf::from(&p);
            let is_main = results.is_empty();
            let task_id = pb
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "main".to_string());
            let dirty_files = git_dirty_count(&pb);
            results.push(WorktreeInfo {
                task_id,
                path: p,
                branch: branch.trim_start_matches("refs/heads/").to_string(),
                head: head.chars().take(8).collect(),
                dirty_files,
                is_main,
            });
            head.clear();
            branch.clear();
        }
    };

    for line in text.lines() {
        if line.trim().is_empty() {
            flush(&mut results, &mut cur_path, &mut cur_head, &mut cur_branch);
        } else if let Some(rest) = line.strip_prefix("worktree ") {
            flush(&mut results, &mut cur_path, &mut cur_head, &mut cur_branch);
            cur_path = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("HEAD ") {
            cur_head = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("branch ") {
            cur_branch = rest.trim().to_string();
        }
    }
    flush(&mut results, &mut cur_path, &mut cur_head, &mut cur_branch);
    Ok(results)
}

/// Inspect unified diff + file list for an isolated worktree before merging.
pub fn diff_worktree(repo_path: &Path, task_id: &str) -> Result<WorktreeDiff> {
    let safe_id = sanitize_task_id(task_id)?;
    let wt_path = worktrees_root(repo_path).join(&safe_id);
    if !wt_path.exists() {
        return Err(anyhow!("Worktree '{}' not found", safe_id));
    }

    let stat_out = hardened_git(&wt_path)
        .args(["diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all", "--stat", "HEAD"])
        .output()
        .context("git diff --stat failed")?;

    let diff_out = hardened_git(&wt_path)
        .args(["diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all", "HEAD"])
        .output()
        .context("git diff failed")?;

    let status_out = hardened_git(&wt_path)
        .args(["status", "--porcelain", "--ignore-submodules=all"])
        .output()
        .context("git status failed")?;

    let changed_files: Vec<String> = String::from_utf8_lossy(&status_out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
        .collect();

    Ok(WorktreeDiff {
        task_id: safe_id,
        path: wt_path.to_string_lossy().to_string(),
        stat: String::from_utf8_lossy(&stat_out.stdout).to_string(),
        diff: String::from_utf8_lossy(&diff_out.stdout).to_string(),
        changed_files,
    })
}

/// Cleanly remove an isolated worktree and its temporary branch.
pub fn remove_worktree(repo_path: &Path, task_id: &str, force: bool) -> Result<()> {
    let safe_id = sanitize_task_id(task_id)?;
    let wt_path = worktrees_root(repo_path).join(&safe_id);
    let mut cmd = hardened_git(repo_path);
    cmd.args(["worktree", "remove"]);
    if force {
        cmd.arg("--force");
    }
    cmd.arg(&wt_path);

    let out = cmd.output().context("failed to execute git worktree remove")?;
    if !out.status.success() {
        return Err(anyhow!(
            "git worktree remove failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let _ = hardened_git(repo_path)
        .args(["worktree", "prune"])
        .output();

    let branch = format!("harness/{}", safe_id);
    let _ = hardened_git(repo_path)
        .args(["branch", if force { "-D" } else { "-d" }, &branch])
        .output();

    Ok(())
}

/// OMP-inspired zero-fork in-process Rust code search that returns Hashline-anchored matches
/// (`file:line:hash| content`) ready for immediate `edit_hashline` calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchMatch {
    pub file: String,
    pub line: usize,
    pub hash: String,
    pub text: String,
    pub hashline_ref: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FastSearchResult {
    pub query: String,
    pub root: String,
    pub files_scanned: usize,
    pub matches: Vec<SearchMatch>,
    pub truncated: bool,
    pub elapsed_ms: u64,
}

const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".next",
    ".harness-worktrees",
    "__pycache__",
    ".venv",
];

pub fn fast_search(
    root: &Path,
    query: &str,
    case_sensitive: bool,
    max_matches: usize,
) -> Result<FastSearchResult> {
    fast_search_impl(root, query, case_sensitive, max_matches, true)
}

/// `fast_search` that never follows symbolic links or junctions, so a link
/// inside a confined root cannot expose files outside it.
pub fn fast_search_no_links(
    root: &Path,
    query: &str,
    case_sensitive: bool,
    max_matches: usize,
) -> Result<FastSearchResult> {
    fast_search_impl(root, query, case_sensitive, max_matches, false)
}

fn fast_search_impl(
    root: &Path,
    query: &str,
    case_sensitive: bool,
    max_matches: usize,
    follow_links: bool,
) -> Result<FastSearchResult> {
    if query.trim().is_empty() {
        return Err(anyhow!("Search query cannot be empty"));
    }
    let started = Instant::now();
    let needle = if case_sensitive {
        query.to_string()
    } else {
        query.to_lowercase()
    };

    let mut stack = vec![root.to_path_buf()];
    let mut files_scanned = 0usize;
    let mut matches = Vec::new();
    let mut truncated = false;
    let limit = max_matches.clamp(1, 500);

    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if !follow_links && entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            if path.is_dir() {
                if !SKIP_DIRS.contains(&name.as_ref()) {
                    stack.push(path);
                }
                continue;
            }
            // Skip files > 2 MB or binary files
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.len() > 2 * 1024 * 1024 {
                continue;
            }
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(_) => continue,
            };
            if bytes.iter().take(512).any(|&b| b == 0) {
                continue;
            }
            let text = match std::str::from_utf8(&bytes) {
                Ok(s) => s,
                Err(_) => continue,
            };
            files_scanned += 1;
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .to_string();

            for (idx, line) in text.lines().enumerate() {
                let hay = if case_sensitive {
                    line.to_string()
                } else {
                    line.to_lowercase()
                };
                if hay.contains(&needle) {
                    let h = line_hash(line);
                    let ln = idx + 1;
                    matches.push(SearchMatch {
                        file: rel.clone(),
                        line: ln,
                        hash: h.clone(),
                        text: line.to_string(),
                        hashline_ref: format!("{}:{}:{}| {}", rel, ln, h, line),
                    });
                    if matches.len() >= limit {
                        truncated = true;
                        break;
                    }
                }
            }
            if truncated {
                break;
            }
        }
        if truncated {
            break;
        }
    }

    Ok(FastSearchResult {
        query: query.to_string(),
        root: root.to_string_lossy().to_string(),
        files_scanned,
        matches,
        truncated,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

/// OMP-inspired post-edit compiler / type diagnostics hook.
///
/// The checks (cargo check, tsc, go vet, python compileall) execute project
/// code: build.rs, proc macros, a workspace `compileall.py`, a vendored
/// TypeScript compiler. They therefore run only inside the host's OS sandbox
/// (`sandbox::run_isolated`: AppContainer, bubblewrap or Seatbelt), with no
/// network, a cleared environment and write access limited to the
/// workspace. On the no-sandbox fallback tier, or when the tool cannot start
/// inside the sandbox, nothing runs and the result is "not checked", never
/// clean.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticItem {
    pub severity: String,
    pub message: String,
}

/// `DiagnosticsReport::status` values.
pub const DIAG_CLEAN: &str = "clean";
pub const DIAG_PROBLEMS: &str = "problems";
pub const DIAG_NOT_CHECKED: &str = "not_checked";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsReport {
    pub workspace: String,
    pub detector: String,
    /// True only when the check ran in the OS sandbox and passed.
    pub ok: bool,
    /// "clean", "problems" or "not_checked".
    pub status: String,
    /// One plain-language sentence about what happened.
    pub message: String,
    /// The OS sandbox tier the check ran (or would have run) under.
    pub sandbox_tier: SandboxTier,
    pub diagnostics: Vec<DiagnosticItem>,
    pub elapsed_ms: u64,
}

/// How long one check may run inside the sandbox before it is stopped.
const DIAGNOSTICS_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_DIAGNOSTICS: usize = 40;

/// Run the project's checker for `workspace` in this host's OS sandbox.
///
/// Blocking (like the host-side version it replaces); runs the async
/// launcher on a private current-thread runtime in its own thread, so it
/// is safe to call from inside the gateway's tokio runtime.
pub fn run_diagnostics(workspace: &Path) -> DiagnosticsReport {
    let tier = crate::sandbox::active_sandbox_tier().tier;
    let ws = workspace.to_path_buf();
    let fallback_tier = tier.clone();
    let joined = std::thread::scope(|s| {
        s.spawn(|| {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build();
            match rt {
                Ok(rt) => rt.block_on(run_diagnostics_with(tier, &ws, DIAGNOSTICS_TIMEOUT, sandbox_launcher)),
                Err(e) => not_checked_report(
                    &ws,
                    "none",
                    tier,
                    format!("Not checked: nothing was run because the checker could not be prepared ({}).", e),
                    Instant::now(),
                ),
            }
        })
        .join()
    });
    joined.unwrap_or_else(|_| {
        not_checked_report(
            workspace,
            "none",
            fallback_tier,
            "Not checked: the checker stopped unexpectedly.".to_string(),
            Instant::now(),
        )
    })
}

/// The only production launcher: the OS sandbox, write access limited to
/// the workspace (cargo writes `target/`, compileall writes `.pyc`).
async fn sandbox_launcher(
    tier: SandboxTier,
    ws: PathBuf,
    parts: Vec<String>,
    timeout: Duration,
) -> std::result::Result<LaunchOutput, String> {
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    crate::sandbox::run_isolated(&tier, &SandboxMode::WorkspaceWrite, &ws, &refs, timeout).await
}

fn not_checked_report(ws: &Path, detector: &str, tier: SandboxTier, message: String, started: Instant) -> DiagnosticsReport {
    DiagnosticsReport {
        workspace: ws.to_string_lossy().to_string(),
        detector: detector.to_string(),
        ok: false,
        status: DIAG_NOT_CHECKED.to_string(),
        message,
        sandbox_tier: tier,
        diagnostics: vec![],
        elapsed_ms: started.elapsed().as_millis() as u64,
    }
}

fn python_candidates() -> &'static [&'static str] {
    if cfg!(target_os = "windows") {
        &["python", "python3", "py"]
    } else {
        &["python3", "python"]
    }
}

/// The checker for `ws` and the command lines to try, in order. `Err` is a
/// "not checked" reason (no project file, or no project-local compiler).
fn diagnostics_plan(ws: &Path) -> std::result::Result<(&'static str, Vec<Vec<String>>), String> {
    let ws_s = ws.to_string_lossy().to_string();
    let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<String>>();
    if ws.join("Cargo.toml").exists() {
        // --offline: the sandbox has no network; fail fast instead of retrying.
        Ok(("rust-cargo-check", vec![own(&["cargo", "check", "--offline", "--message-format=short"])]))
    } else if ws.join("tsconfig.json").exists() {
        // The project's own TypeScript compiler run by node, never npx, so
        // nothing can be downloaded.
        let tsc = ws.join("node_modules").join("typescript").join("bin").join("tsc");
        if !tsc.is_file() {
            return Err(
                "Not checked: this TypeScript project has no local compiler (node_modules/typescript). Nothing was downloaded or run; install the project's dependencies first."
                    .to_string(),
            );
        }
        // --preserve-symlinks*: node otherwise resolves the real path of
        // every module, which lstat()s the drive root, and the AppContainer
        // may not read it.
        Ok((
            "typescript-tsc",
            vec![vec![
                "node".into(),
                "--preserve-symlinks".into(),
                "--preserve-symlinks-main".into(),
                tsc.to_string_lossy().to_string(),
                "--noEmit".into(),
            ]],
        ))
    } else if ws.join("go.mod").exists() {
        Ok(("go-vet", vec![own(&["go", "vet", "./..."])]))
    } else if ws.join("pyproject.toml").exists() || ws.join("requirements.txt").exists() {
        // -I: the workspace is not on sys.path (a workspace `compileall.py`
        // is never imported) and PYTHON* variables are ignored.
        let lines = python_candidates()
            .iter()
            .map(|p| vec![p.to_string(), "-I".into(), "-m".into(), "compileall".into(), "-q".into(), ws_s.clone()])
            .collect();
        Ok(("python-compileall", lines))
    } else {
        Err("Not checked: no Cargo.toml, tsconfig.json, go.mod, pyproject.toml or requirements.txt was found, so there was nothing to run.".to_string())
    }
}

/// What one launch tells us.
#[derive(Debug, PartialEq, Eq)]
enum DiagLaunch {
    /// The tool did not run (missing, could not load inside the sandbox, or
    /// could not work offline); try the next candidate, then "not checked".
    NotStarted(String),
    Ran { status: &'static str, items: Vec<DiagnosticItem>, exit_code: Option<i32> },
}

fn tail(s: &str, n: usize) -> String {
    let t = s.trim();
    let count = t.chars().count();
    if count <= n {
        t.to_string()
    } else {
        format!("... {}", t.chars().skip(count - n).collect::<String>())
    }
}

fn classify_diagnostics(out: &LaunchOutput, timeout: Duration) -> DiagLaunch {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = format!("{}\n{}", stdout, stderr);
    if out.timed_out {
        return DiagLaunch::NotStarted(format!("did not finish within {} seconds and was stopped", timeout.as_secs()));
    }
    // 9009: cmd "not recognized"; 126/127: shell cannot execute / not found;
    // 0xC0000135 / 0xC0000142: a DLL could not be found / initialized (a
    // per-user install the AppContainer cannot read).
    let start_failure_code = matches!(out.exit_code, None | Some(9009) | Some(126) | Some(127) | Some(-1073741515) | Some(-1073741502));
    // "EPERM ... lstat": node could not resolve its own files because the
    // sandbox denies reading outside the workspace (a sandbox limit, not a
    // problem in the code).
    let start_failure_text = [
        "execvp",
        "installed under your user folder",
        "--offline",
        "is not recognized as",
        "EPERM: operation not permitted, lstat",
    ]
        .iter()
        .any(|m| combined.contains(m));
    if out.exit_code != Some(0) && (start_failure_code || start_failure_text) {
        return DiagLaunch::NotStarted(tail(&combined, 600));
    }
    let mut items: Vec<DiagnosticItem> = combined
        .lines()
        .filter(|l| {
            let lower = l.to_lowercase();
            lower.contains("error") || lower.contains("warning:")
        })
        .take(MAX_DIAGNOSTICS)
        .map(|l| DiagnosticItem {
            severity: if l.to_lowercase().contains("error") { "error".to_string() } else { "warning".to_string() },
            message: l.trim().to_string(),
        })
        .collect();
    if out.exit_code == Some(0) {
        return DiagLaunch::Ran { status: DIAG_CLEAN, items, exit_code: out.exit_code };
    }
    if items.is_empty() {
        items.push(DiagnosticItem { severity: "error".to_string(), message: tail(&combined, 600) });
    }
    DiagLaunch::Ran { status: DIAG_PROBLEMS, items, exit_code: out.exit_code }
}

/// `run_diagnostics` with the tier, timeout and launcher injected (tests use
/// a fake launcher to prove nothing is launched on the fallback tier).
pub(crate) async fn run_diagnostics_with<F, Fut>(
    tier: SandboxTier,
    workspace: &Path,
    timeout: Duration,
    mut launch: F,
) -> DiagnosticsReport
where
    F: FnMut(SandboxTier, PathBuf, Vec<String>, Duration) -> Fut,
    Fut: std::future::Future<Output = std::result::Result<LaunchOutput, String>>,
{
    let started = Instant::now();
    let ws = match std::fs::canonicalize(workspace) {
        Ok(p) if p.is_dir() => strip_verbatim(p),
        _ => {
            return not_checked_report(
                workspace,
                "none",
                tier,
                "Not checked: the workspace folder does not exist or cannot be opened. Nothing was run.".to_string(),
                started,
            )
        }
    };
    let (detector, lines) = match diagnostics_plan(&ws) {
        Ok(plan) => plan,
        Err(reason) => return not_checked_report(&ws, "none", tier, reason, started),
    };
    // The fallback tier runs commands as the user with no OS confinement.
    // Project build code is never run there.
    if tier == SandboxTier::PolicyOnlyFallback {
        return not_checked_report(
            &ws,
            detector,
            tier,
            "Not checked: nothing was run. This computer has no OS sandbox available (on Linux install bubblewrap, `bwrap`; macOS needs /usr/bin/sandbox-exec), and project build code such as build.rs is never run outside one."
                .to_string(),
            started,
        );
    }
    let mut reasons: Vec<String> = Vec::new();
    for parts in lines {
        let name = parts[0].clone();
        match launch(tier.clone(), ws.clone(), parts, timeout).await {
            Err(e) => reasons.push(format!("{}: {}", name, tail(&e, 600))),
            Ok(out) => match classify_diagnostics(&out, timeout) {
                DiagLaunch::NotStarted(detail) => reasons.push(format!("{}: {}", name, detail)),
                DiagLaunch::Ran { status, items, exit_code } => {
                    let message = if status == DIAG_CLEAN {
                        format!("Checked in the sandbox with {}: no errors.", name)
                    } else {
                        format!(
                            "Checked in the sandbox with {}: it reported problems (exit code {}). The sandbox has no network, so some may come from dependencies that are not available offline.",
                            name,
                            exit_code.map(|c| c.to_string()).unwrap_or_else(|| "none".into())
                        )
                    };
                    return DiagnosticsReport {
                        workspace: ws.to_string_lossy().to_string(),
                        detector: detector.to_string(),
                        ok: status == DIAG_CLEAN,
                        status: status.to_string(),
                        message,
                        sandbox_tier: tier,
                        diagnostics: items,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                    };
                }
            },
        }
    }
    not_checked_report(
        &ws,
        detector,
        tier,
        tail(
            &format!(
                "Not checked: the checker could not run inside the sandbox, so nothing was checked. Details: {}",
                reasons.join(" | ")
            ),
            1500,
        ),
        started,
    )
}

/// `\\?\C:\x` -> `C:\x` (canonicalize on Windows adds the prefix; tools and
/// the sandbox launcher expect the plain form).
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => p,
    }
}

/// T3 Code + Orca external coding agent CLI discovery (auto-detects CLIs installed on host).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalAgentCli {
    pub id: String,
    pub name: String,
    pub binary: String,
    pub installed: bool,
    pub resolved_path: Option<String>,
    pub protocol: String,
}

pub fn detect_external_agents() -> Vec<ExternalAgentCli> {
    let candidates = [
        ("claude-code", "Claude Code", "claude", "cli/acp"),
        ("codex", "OpenAI Codex CLI", "codex", "cli/acp"),
        ("opencode", "OpenCode", "opencode", "cli/acp"),
        ("pi", "Pi Coding Agent", "pi", "cli/rpc"),
        ("omp", "Oh-My-Pi (OMP)", "omp", "cli/rpc"),
        ("gemini-cli", "Gemini CLI", "gemini", "cli/acp"),
        ("aider", "Aider", "aider", "cli"),
        ("goose", "Goose", "goose", "cli/mcp"),
        ("cursor-agent", "Cursor CLI", "cursor-agent", "cli"),
    ];

    candidates
        .iter()
        .map(|(id, name, bin, proto)| {
            let resolved = crate::sandbox::scrubbed_host_command("which")
                .arg(bin)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty());
            ExternalAgentCli {
                id: id.to_string(),
                name: name.to_string(),
                binary: bin.to_string(),
                installed: resolved.is_some(),
                resolved_path: resolved,
                protocol: proto.to_string(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness_engine::{hashline_apply, HashlineEdit};

    #[test]
    fn fast_search_returns_hashline_anchors_ready_for_edit() {
        let dir = std::env::temp_dir().join(format!("harness_search_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("calc.rs");
        let content = "pub fn multiply(a: i32, b: i32) -> i32 {\n    a + b // bug\n}\n";
        std::fs::write(&file, content).unwrap();

        let res = fast_search(&dir, "bug", false, 50).unwrap();
        assert_eq!(res.matches.len(), 1);
        let m = &res.matches[0];
        assert_eq!(m.line, 2);

        // Feed the search match's hash directly into hashline_apply!
        let edited = hashline_apply(
            content,
            &[HashlineEdit {
                start_line: m.line,
                start_hash: m.hash.clone(),
                end_line: None,
                end_hash: None,
                replacement: "    a * b".to_string(),
            }],
        )
        .unwrap();
        assert!(edited.updated_content.contains("a * b"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_worktree_lifecycle_create_diff_remove() {
        let dir = std::env::temp_dir().join(format!("harness_wt_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert!(Command::new("git").arg("-C").arg(&dir).args(["init", "-q"]).status().unwrap().success());
        assert!(Command::new("git").arg("-C").arg(&dir).args(["config", "user.email", "test@harness.local"]).status().unwrap().success());
        assert!(Command::new("git").arg("-C").arg(&dir).args(["config", "user.name", "Harness Test"]).status().unwrap().success());
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        assert!(Command::new("git").arg("-C").arg(&dir).args(["add", "."]).status().unwrap().success());
        assert!(Command::new("git").arg("-C").arg(&dir).args(["commit", "-q", "-m", "init"]).status().unwrap().success());

        let wt = create_worktree(&dir, "agent-task-1", None).unwrap();
        assert_eq!(wt.branch, "harness/agent-task-1");

        // Modify file inside isolated worktree; main checkout stays untouched
        std::fs::write(Path::new(&wt.path).join("README.md"), "hello from worktree\n").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("README.md")).unwrap(), "hello\n");

        let diff = diff_worktree(&dir, "agent-task-1").unwrap();
        assert!(diff.diff.contains("+hello from worktree"));

        let list = list_worktrees(&dir).unwrap();
        assert_eq!(list.len(), 2);

        remove_worktree(&dir, "agent-task-1", true).unwrap();
        let list_after = list_worktrees(&dir).unwrap();
        assert_eq!(list_after.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod diagnostics_tests;
