pub mod agent_lifecycle;

use crate::harness_engine::line_hash;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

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

    let out = crate::sandbox::scrubbed_host_command("git")
        .arg("-C")
        .arg(repo_path)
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
    let out = crate::sandbox::scrubbed_host_command("git")
        .arg("-C")
        .arg(dir)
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
    let out = crate::sandbox::scrubbed_host_command("git")
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain"])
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
    let out = crate::sandbox::scrubbed_host_command("git")
        .arg("-C")
        .arg(repo_path)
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

    let stat_out = crate::sandbox::scrubbed_host_command("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["diff", "--stat", "HEAD"])
        .output()
        .context("git diff --stat failed")?;

    let diff_out = crate::sandbox::scrubbed_host_command("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["diff", "HEAD"])
        .output()
        .context("git diff failed")?;

    let status_out = crate::sandbox::scrubbed_host_command("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["status", "--porcelain"])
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
    let mut cmd = crate::sandbox::scrubbed_host_command("git");
    cmd.arg("-C").arg(repo_path).args(["worktree", "remove"]);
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

    let _ = crate::sandbox::scrubbed_host_command("git")
        .arg("-C")
        .arg(repo_path)
        .args(["worktree", "prune"])
        .output();

    let branch = format!("harness/{}", safe_id);
    let _ = crate::sandbox::scrubbed_host_command("git")
        .arg("-C")
        .arg(repo_path)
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticItem {
    pub severity: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsReport {
    pub workspace: String,
    pub detector: String,
    pub ok: bool,
    pub diagnostics: Vec<DiagnosticItem>,
    pub elapsed_ms: u64,
}

pub fn run_diagnostics(workspace: &Path) -> DiagnosticsReport {
    let started = Instant::now();
    let (detector, cmd_args): (&str, Vec<&str>) = if workspace.join("Cargo.toml").exists() {
        ("rust-cargo-check", vec!["cargo", "check", "--message-format=short"])
    } else if workspace.join("tsconfig.json").exists() {
        ("typescript-tsc", vec!["npx", "--no-install", "tsc", "--noEmit"])
    } else if workspace.join("go.mod").exists() {
        ("go-vet", vec!["go", "vet", "./..."])
    } else if workspace.join("pyproject.toml").exists() || workspace.join("requirements.txt").exists() {
        ("python-compileall", vec!["python3", "-m", "compileall", "-q", "."])
    } else {
        return DiagnosticsReport {
            workspace: workspace.to_string_lossy().to_string(),
            detector: "none".to_string(),
            ok: true,
            diagnostics: vec![],
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
    };

    let output = crate::sandbox::scrubbed_host_command(cmd_args[0])
        .args(&cmd_args[1..])
        .current_dir(workspace)
        .output();

    match output {
        Ok(out) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let diagnostics: Vec<DiagnosticItem> = combined
                .lines()
                .filter(|l| {
                    let lower = l.to_lowercase();
                    lower.contains("error") || lower.contains("warning:")
                })
                .take(40)
                .map(|l| DiagnosticItem {
                    severity: if l.to_lowercase().contains("error") {
                        "error".to_string()
                    } else {
                        "warning".to_string()
                    },
                    message: l.trim().to_string(),
                })
                .collect();

            DiagnosticsReport {
                workspace: workspace.to_string_lossy().to_string(),
                detector: detector.to_string(),
                ok: out.status.success(),
                diagnostics,
                elapsed_ms: started.elapsed().as_millis() as u64,
            }
        }
        Err(e) => DiagnosticsReport {
            workspace: workspace.to_string_lossy().to_string(),
            detector: detector.to_string(),
            ok: false,
            diagnostics: vec![DiagnosticItem {
                severity: "error".to_string(),
                message: format!("Failed to launch {}: {}", detector, e),
            }],
            elapsed_ms: started.elapsed().as_millis() as u64,
        },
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
