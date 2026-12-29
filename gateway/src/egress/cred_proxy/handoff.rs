//! Handoff file list: which files of an exact commit may be handed to
//! another machine or service, leaving out credential and memory paths.
//!
//! This is a list of paths from `git ls-tree` at `head_sha`. It does not
//! copy files, build an archive or read file contents, so a secret pasted
//! into an ordinary source file is NOT caught. Symlinks and submodules are
//! left out because their targets live outside the commit.

use anyhow::{anyhow, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct Excluded {
    pub path: String,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct HandoffFileList {
    pub trusted_base_sha: String,
    pub head_sha: String,
    pub files: Vec<String>,
    pub excluded: Vec<Excluded>,
    pub note: &'static str,
}

pub const NOTE: &str = "A list of file paths at head_sha, not an archive. File contents were not scanned: a secret written inside an ordinary file is not caught. Symlinks, submodules and credential or memory paths are left out.";

fn is_sha(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Why a path must not be handed off, judged on every path component,
/// ignoring case. `None` means it may be listed.
pub fn sensitive_reason(path: &str) -> Option<&'static str> {
    let parts: Vec<String> = path.split('/').map(|p| p.to_ascii_lowercase()).collect();
    let last = parts.len().saturating_sub(1);
    for (i, p) in parts.iter().enumerate() {
        if matches!(p.as_str(), ".ssh" | ".aws" | ".gnupg") {
            return Some("credential folder");
        }
        if p.starts_with(".env") {
            return Some("environment file");
        }
        if matches!(p.as_str(), ".netrc" | ".npmrc" | ".git-credentials") {
            return Some("credential file");
        }
        if p.starts_with("id_rsa") || p.starts_with("id_ed25519") {
            return Some("SSH key");
        }
        if [".pem", ".key", ".p12", ".pfx"].iter().any(|ext| p.ends_with(ext)) {
            return Some("key or certificate file");
        }
        if p.starts_with("credentials") || p.starts_with("secrets") {
            return Some("credentials or secrets");
        }
        if p == "memory" && i < last {
            return Some("memory folder");
        }
    }
    None
}

/// `repo_path` must be the gateway workspace or inside it.
pub fn confine_repo(workspace: &Path, repo_path: &str) -> Result<PathBuf> {
    let ws = workspace
        .canonicalize()
        .map_err(|_| anyhow!("The gateway workspace folder does not exist."))?;
    let raw = Path::new(repo_path);
    let joined = if raw.is_absolute() { raw.to_path_buf() } else { ws.join(raw) };
    let repo = joined
        .canonicalize()
        .map_err(|_| anyhow!("repo_path does not exist."))?;
    if !repo.starts_with(&ws) {
        return Err(anyhow!("repo_path must be inside the gateway workspace."));
    }
    // The folder alone is not enough: its `.git` can be a file pointing at
    // a repository anywhere. The git dir git actually uses must also be
    // inside the workspace. A workspace whose own `.git` is not used is
    // refused first; this is the check for the git calls made in `repo`.
    let ws_at = crate::worktrees::host_git_at(&ws, &repo).map_err(|why| anyhow!("Not run: {why}."))?;
    let ws_root_at = crate::worktrees::host_git_at(&ws, &ws).map_err(|why| anyhow!("Not run: {why}."))?;
    let out = git_ok(&repo, &["rev-parse", "--absolute-git-dir"])?;
    if !out.status.success() {
        return Err(anyhow!("repo_path is not a git repository."));
    }
    let git_dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let git_dir = Path::new(&git_dir)
        .canonicalize()
        .map_err(|_| anyhow!("The repository's git folder could not be found."))?;
    let trusted_external = ws_root_at
        .explicit_git_dir()
        .and_then(|g| g.canonicalize().ok())
        .is_some_and(|g| g == git_dir)
        && ws_at
            .explicit_git_dir()
            .and_then(|g| g.canonicalize().ok())
            .is_some_and(|g| g == git_dir);
    if !git_dir.starts_with(&ws) && !trusted_external {
        return Err(anyhow!("The repository's git folder is outside the gateway workspace."));
    }
    Ok(repo)
}

fn git_ok(repo: &Path, args: &[&str]) -> Result<std::process::Output> {
    let out = crate::worktrees::hardened_git(&crate::worktrees::GitAt::repo(repo))?
        .args(args)
        .output()
        .map_err(|e| anyhow!("git could not be started: {}", e))?;
    Ok(out)
}

fn verify_commit(repo: &Path, sha: &str) -> Result<()> {
    let spec = format!("{}^{{commit}}", sha);
    let out = git_ok(repo, &["rev-parse", "--verify", "--quiet", &spec])?;
    let got = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || got != sha {
        return Err(anyhow!("{} is not a commit in this repository.", sha));
    }
    Ok(())
}

/// List the files at `head_sha`, after checking both commits exist and
/// `trusted_base_sha` is an ancestor of `head_sha`.
pub fn file_list(repo: &Path, trusted_base_sha: &str, head_sha: &str) -> Result<HandoffFileList> {
    if !is_sha(trusted_base_sha) || !is_sha(head_sha) {
        return Err(anyhow!("trusted_base_sha and head_sha must be full commit ids (40 or 64 lowercase hex characters)."));
    }
    verify_commit(repo, trusted_base_sha)?;
    verify_commit(repo, head_sha)?;
    let anc = git_ok(repo, &["merge-base", "--is-ancestor", trusted_base_sha, head_sha])?;
    if !anc.status.success() {
        return Err(anyhow!("trusted_base_sha is not an ancestor of head_sha."));
    }
    let out = git_ok(repo, &["ls-tree", "-r", "-z", "--full-tree", head_sha])?;
    if !out.status.success() {
        return Err(anyhow!("git ls-tree failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let mut files = Vec::new();
    let mut excluded = Vec::new();
    for rec in out.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let rec = String::from_utf8_lossy(rec);
        let Some((meta, path)) = rec.split_once('\t') else { continue };
        let mode = meta.split(' ').next().unwrap_or("");
        let path = path.to_string();
        match mode {
            "120000" => excluded.push(Excluded { path, reason: "symlink" }),
            "160000" => excluded.push(Excluded { path, reason: "submodule" }),
            _ => match sensitive_reason(&path) {
                Some(reason) => excluded.push(Excluded { path, reason }),
                None => files.push(path),
            },
        }
    }
    Ok(HandoffFileList {
        trusted_base_sha: trusted_base_sha.to_string(),
        head_sha: head_sha.to_string(),
        files,
        excluded,
        note: NOTE,
    })
}
