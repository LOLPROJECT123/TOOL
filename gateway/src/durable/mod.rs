use crate::egress::{as_shown, carried_over, hidden_ranges, SECRET_MARK};
use crate::harness_engine::{
    build_edit_diff_feedback, evaluate_permission, hashline_apply, DiffTruncationContract, HashlineApplyResult,
    HashlineEdit, PermissionMode,
};
use crate::worktrees::{fast_search_no_links, hardened_git, host_git_at, GitAt};
use anyhow::{anyhow, Result};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};
use uuid::Uuid;

// ============================================================================
// Git references for rewind checkpoints
// ============================================================================

/// Most bytes read back from one git command while taking a checkpoint.
const CHECKPOINT_GIT_OUTPUT_CAP: u64 = 16 * 1024 * 1024;

/// Private folder for the checkpoint's copy of the index, removed on drop.
struct ScratchDir(PathBuf);

impl ScratchDir {
    fn create(parent: &Path) -> Result<Self> {
        let dir = parent.join(format!("harness-checkpoint-{}", Uuid::new_v4()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir)?;
        Ok(ScratchDir(dir))
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            tracing::warn!(error = %e, "could not remove the checkpoint's temporary folder");
        }
    }
}

/// One hardened git command at `at`, against `index` when given. Returns
/// stdout; any failure or oversized output is an error.
fn checkpoint_git(at: &GitAt, index: Option<&Path>, args: &[&str], stdin: &[u8]) -> Result<Vec<u8>> {
    let mut cmd = hardened_git(at)?;
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    // The hardened settings hide the user's own git identity.
    for role in ["AUTHOR", "COMMITTER"] {
        cmd.env(format!("GIT_{role}_NAME"), "Harness checkpoint")
            .env(format!("GIT_{role}_EMAIL"), "checkpoint@harness.invalid");
    }
    // Never write a shared index file into the repository.
    let mut child = cmd
        .args(["-c", "core.splitIndex=false"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (Some(mut input), Some(output), Some(mut errors)) = pipes else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(anyhow!("git's pipes could not be opened"));
    };
    // All three pipes are served at once, so none of them can fill and stall.
    let (written, stdout, stderr) = std::thread::scope(|s| {
        let writer = s.spawn(move || input.write_all(stdin));
        let errors = s.spawn(move || {
            let mut head = Vec::new();
            let _ = (&mut errors).take(2048).read_to_end(&mut head);
            let _ = std::io::copy(&mut errors, &mut std::io::sink());
            head
        });
        let mut stdout = Vec::new();
        let read = output.take(CHECKPOINT_GIT_OUTPUT_CAP + 1).read_to_end(&mut stdout);
        if read.is_err() || stdout.len() as u64 > CHECKPOINT_GIT_OUTPUT_CAP {
            let _ = child.kill();
        }
        (writer.join(), read.map(|_| stdout), errors.join())
    });
    let status = child.wait()?;
    let stdout = stdout?;
    if stdout.len() as u64 > CHECKPOINT_GIT_OUTPUT_CAP {
        return Err(anyhow!("git printed more than a checkpoint can read"));
    }
    if !status.success() {
        let stderr = stderr.unwrap_or_default();
        return Err(anyhow!("git {} failed: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&stderr).trim()));
    }
    written.map_err(|_| anyhow!("writing to git failed"))??;
    Ok(stdout)
}

/// `checkpoint_git` for a command that prints one line.
fn checkpoint_git_line(at: &GitAt, index: Option<&Path>, args: &[&str], stdin: &[u8]) -> Result<String> {
    let out = String::from_utf8(checkpoint_git(at, index, args, stdin)?)
        .map_err(|_| anyhow!("git printed a name that is not valid UTF-8"))?;
    Ok(out.trim_end_matches(['\n', '\r']).to_string())
}

/// Where checkpoint git runs for `dir`; `main` is the gateway's workspace.
fn checkpoint_at(main: &Path, dir: &Path) -> Result<GitAt> {
    // Without the workspace there is nothing to judge `dir` against.
    if !main.is_dir() {
        return Err(anyhow!("the gateway's workspace folder was not found"));
    }
    host_git_at(main, dir).map_err(anyhow::Error::msg)
}

/// `(full, short)` commit id of HEAD. `None` when there is none to record
/// (not a repository, or no commits yet).
fn checkpoint_head(main: &Path, workspace: &Path) -> Result<Option<(String, String)>> {
    let at = checkpoint_at(main, workspace)?;
    let read = |args: &[&str]| -> Result<Option<String>> {
        let out = hardened_git(&at)?.args(args).output()?;
        Ok(out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()))
    };
    let Some(full) = read(&["rev-parse", "--verify", "--quiet", "HEAD"])? else {
        return Ok(None);
    };
    Ok(read(&["rev-parse", "--verify", "--short", &full])?.map(|short| (full, short)))
}

/// The top folder of the repository around `workspace`. It must be the
/// folder that holds the `.git`.
fn checkpoint_top(main: &Path, workspace: &Path) -> Result<PathBuf> {
    let at = checkpoint_at(main, workspace)?;
    let top = PathBuf::from(checkpoint_git_line(&at, None, &["rev-parse", "--show-toplevel"], &[])?);
    let workspace = std::fs::canonicalize(workspace)?;
    let holds_dotgit = workspace.ancestors().find(|a| a.join(".git").exists());
    if holds_dotgit != Some(std::fs::canonicalize(&top)?.as_path()) {
        return Err(anyhow!("git's work tree is not the folder that holds this repository"));
    }
    Ok(top)
}

/// Changed paths must be reached through real folders of the repository.
fn refuse_linked_parents(top: &Path, names: &[u8]) -> Result<()> {
    for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        #[cfg(unix)]
        let path = Path::new(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(name));
        #[cfg(not(unix))]
        let path = Path::new(std::str::from_utf8(name)?);
        for parent in path.ancestors().skip(1).filter(|p| !p.as_os_str().is_empty()) {
            if std::fs::symlink_metadata(top.join(parent)).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(anyhow!("a changed file is reached through a link"));
            }
        }
    }
    Ok(())
}

/// A stash-shaped commit of the tracked files' current state, built with
/// plumbing commands against a private copy of the index. `Ok(None)` for a
/// clean tree. Writes objects only: no ref, no index, no working file.
fn checkpoint_snapshot(main: &Path, workspace: &Path, head: &str, label: &str, scratch_parent: &Path) -> Result<Option<String>> {
    let top = checkpoint_top(main, workspace)?;
    let at = checkpoint_at(main, &top)?;
    let index = top.join(checkpoint_git_line(&at, None, &["rev-parse", "--git-path", "index"], &[])?);
    let meta = std::fs::metadata(&index)?;
    if !meta.is_file() {
        return Err(anyhow!("the repository's index is not a file"));
    }
    if std::fs::canonicalize(scratch_parent)?.starts_with(std::fs::canonicalize(&top)?) {
        return Err(anyhow!("the temporary folder is inside the workspace"));
    }
    let scratch = ScratchDir::create(scratch_parent)?;
    let copy = scratch.0.join("index");
    std::fs::copy(&index, &copy)?;
    // Git compares file times with the index's own time to notice edits made
    // in the same instant, so the copy keeps the original's time.
    std::fs::File::options().write(true).open(&copy)?.set_modified(meta.modified()?)?;
    let copy = Some(copy.as_path());

    let index_tree = checkpoint_git_line(&at, copy, &["write-tree"], &[])?;
    // Nested repositories are not inspected, whatever the settings say.
    let changed = checkpoint_git(&at, copy, &["diff-files", "--ignore-submodules=all", "--name-only", "-z"], &[])?;
    refuse_linked_parents(&top, &changed)?;
    if !changed.is_empty() {
        checkpoint_git(&at, copy, &["update-index", "--add", "--remove", "-z", "--stdin"], &changed)?;
    }
    let work_tree = checkpoint_git_line(&at, copy, &["write-tree"], &[])?;
    let head_tree = checkpoint_git_line(&at, None, &["rev-parse", "--verify", &format!("{head}^{{tree}}")], &[])?;
    if index_tree == head_tree && work_tree == head_tree {
        return Ok(None);
    }
    // Messages go through stdin.
    let staged = checkpoint_git_line(
        &at,
        None,
        &["commit-tree", &index_tree, "-p", head, "-F", "-"],
        b"checkpoint index",
    )?;
    let commit = checkpoint_git_line(
        &at,
        None,
        &["commit-tree", &work_tree, "-p", head, "-p", &staged, "-F", "-"],
        label.as_bytes(),
    )?;
    Ok(Some(commit))
}

/// `(git_head, git_tree_ref)` for a checkpoint, using only the hardened git
/// settings. Failures are logged and leave the reference at HEAD, or empty
/// when HEAD itself cannot be read.
fn checkpoint_git_refs(main: &Path, workspace: &Path, label: &str, scratch_parent: &Path) -> (Option<String>, Option<String>) {
    let (full, short) = match checkpoint_head(main, workspace) {
        Ok(Some(head)) => head,
        Ok(None) => return (None, None),
        Err(e) => {
            tracing::warn!(error = %e, "checkpoint saved without a git reference");
            return (None, None);
        }
    };
    let tree_ref = match checkpoint_snapshot(main, workspace, &full, label, scratch_parent) {
        Ok(Some(commit)) => commit,
        Ok(None) => short.clone(),
        Err(e) => {
            tracing::warn!(error = %e, "checkpoint saved without the uncommitted changes");
            short.clone()
        }
    };
    (Some(short), Some(tree_ref))
}

// ============================================================================
// 1. Nanocode 1.0 — GateLog Append-Only Durable Execution Log (SQLite-backed)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateLogStep {
    pub id: String,
    pub run_id: String,
    pub step_index: i64,
    pub tool_name: String,
    pub input_hash: String,
    pub status: String, // "completed" | "failed" | "skipped"
    pub output_json: String,
    pub elapsed_ms: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateLogResumeSummary {
    pub run_id: String,
    pub total_steps: usize,
    pub completed_steps: usize,
    pub next_step_index: i64,
    pub steps: Vec<GateLogStep>,
}

// ============================================================================
// 2. Nanocode 1.0 — Code Mode (Batched Programmatic Tool Execution)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum CodeModeOp {
    Search {
        query: String,
        root: Option<String>,
        max_matches: Option<usize>,
    },
    ReadLines {
        path: String,
        start_line: Option<usize>,
        end_line: Option<usize>,
    },
    EditHashline {
        path: String,
        edits: Vec<HashlineEdit>,
    },
    Diagnostics {
        workspace: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeModeStepResult {
    pub index: usize,
    pub op: String,
    pub ok: bool,
    pub summary: String,
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeModeBatchResult {
    pub ok: bool,
    pub steps_executed: usize,
    pub llm_roundtrips_saved: usize,
    pub elapsed_ms: u64,
    pub reduced_summary: String,
    pub results: Vec<CodeModeStepResult>,
}

fn mode_rank(m: PermissionMode) -> u8 {
    match m {
        PermissionMode::Supervised => 0,
        PermissionMode::AutoAcceptEdits => 1,
        PermissionMode::Auto => 2,
        PermissionMode::FullAccess => 3,
    }
}

/// The mode Code Mode runs under: the caller's requested mode may only
/// narrow the server-side baseline (the owner-set thread mode, or the
/// default `Supervised`), never widen it.
pub fn effective_code_mode_permission(baseline: PermissionMode, requested: Option<PermissionMode>) -> PermissionMode {
    match requested {
        Some(r) if mode_rank(r) < mode_rank(baseline) => r,
        _ => baseline,
    }
}

fn blocked_step(idx: usize, op: &str, reason: String) -> CodeModeStepResult {
    CodeModeStepResult {
        index: idx,
        op: op.into(),
        ok: false,
        summary: format!("{} blocked: {}", op, reason),
        data: serde_json::json!({ "error": reason, "executed": false }),
    }
}

/// What an edit reports: the counts and a diff of the file as shown before
/// and after. A line that was hidden before stays hidden, whatever stands
/// around it now.
fn edit_answer(old: &str, applied: &HashlineApplyResult) -> serde_json::Value {
    let shown = as_shown(old);
    let real: Vec<&str> = old.lines().collect();
    let before: Vec<String> = shown.lines().map(str::to_string).collect();
    let visible: HashSet<&str> = shown.lines().collect();
    let hidden: HashMap<&str, &str> = real
        .iter()
        .enumerate()
        .filter(|(_, line)| !line.is_empty() && !visible.contains(*line))
        .map(|(i, line)| {
            let mark = if before.len() == real.len() { before[i].as_str() } else { SECRET_MARK };
            (*line, mark)
        })
        .collect();
    let new: Vec<&str> = applied
        .updated_content
        .lines()
        .map(|line| hidden.get(line).copied().unwrap_or(line))
        .collect();
    let after: Vec<String> = as_shown(&new.join("\n")).lines().map(str::to_string).collect();
    serde_json::json!({
        "edits_applied": applied.edits_applied,
        "lines_before": applied.lines_before,
        "lines_after": applied.lines_after,
        "diff": build_edit_diff_feedback(&before, &after, DiffTruncationContract::default()),
    })
}

/// `hashline_apply`, but never on a hidden line. That is asked before any
/// anchor is tried, so that the answer is the same whether one fits or not.
fn apply_to_file(src: &str, edits: &[HashlineEdit]) -> Result<HashlineApplyResult> {
    // The first and last line each edit replaces.
    let mut spans: Vec<(usize, usize)> = edits
        .iter()
        .map(|e| (e.start_line, e.end_line.unwrap_or(e.start_line).max(e.start_line)))
        .collect();
    spans.sort_unstable();
    // Edits that share a line can move each other onto lines neither names.
    if spans.windows(2).any(|two| two[1].0 <= two[0].1) {
        return Err(anyhow!("Two edits share a line. Nothing was changed."));
    }
    let shown = as_shown(src);
    let hidden = src.lines().count() != shown.lines().count()
        || src.lines().zip(shown.lines()).enumerate().any(|(i, (real, marked))| {
            real != marked && spans.iter().any(|&(first, last)| (first..=last).contains(&(i + 1)))
        });
    if hidden {
        return Err(anyhow!("A line in this edit holds a hidden value. Change the text beside it with file_edit, or ask the owner to change the value. Nothing was changed."));
    }
    hashline_apply(src, edits)
}

/// The lines of `src` that `edits` leave as they are, which `new` therefore
/// holds: where each starts in the one and in the other, and its length. For
/// edits that `apply_to_file` has applied.
fn copied_lines(src: &str, new: &str, edits: &[HashlineEdit]) -> Vec<(usize, usize, usize)> {
    let starts: Vec<usize> = std::iter::once(0).chain(new.match_indices('\n').map(|(at, _)| at + 1)).collect();
    let mut sorted: Vec<&HashlineEdit> = edits.iter().collect();
    sorted.sort_by_key(|e| e.start_line);
    let mut sorted = sorted.into_iter().peekable();
    let mut copied = Vec::new();
    // Where the line starts in `src`, and its number in `new`.
    let (mut was, mut now) = (0, 0);
    for (i, line) in src.split_inclusive('\n').enumerate() {
        let number = i + 1;
        if let Some(e) = sorted.peek().filter(|e| number >= e.start_line).copied() {
            if number == e.start_line {
                now += e.replacement.lines().count();
            }
            if number == e.end_line.unwrap_or(e.start_line) {
                sorted.next();
            }
        } else {
            copied.push((was, starts[now], line.lines().next().map_or(0, str::len)));
            now += 1;
        }
        was += line.len();
    }
    copied
}

/// The hashline edit of the file at `first`: worked out from the text read
/// there, and written to the same path, reached again, while the file still
/// holds that text.
fn edit_at_place(
    workspace: &Path,
    path: &str,
    edits: &[HashlineEdit],
    first: crate::sandbox::project_files::Place,
) -> std::result::Result<(String, HashlineApplyResult), crate::sandbox::project_files::NotOpened> {
    use crate::sandbox::git_guard;
    use crate::sandbox::project_files::{self, NotOpened};
    let failed = |e: String| NotOpened::Failed(std::io::Error::other(e));
    let src = first.reader().and_then(std::io::read_to_string).map_err(NotOpened::from_open)?;
    let applied = apply_to_file(&src, edits).map_err(|e| failed(e.to_string()))?;
    let updated = format!("{}\n", applied.updated_content);
    let copied = copied_lines(&src, &updated, edits);
    let carried = carried_over(&hidden_ranges(&src), &copied);
    let typed_mark = edits.iter().any(|e| git_guard::holds_placeholder(&e.replacement));
    #[cfg(test)]
    project_files::at(project_files::Step::Checked, &first.real);
    let turn = git_guard::turn();
    let name = first.real.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let allowed = |real: &Path| git_guard::check_write(path, real);
    let target = project_files::place_again(first, workspace, path, &allowed).map_err(|e| match e {
        // A folder on the way went away since the file was read.
        NotOpened::Failed(e) if e.kind() == std::io::ErrorKind::NotFound => {
            failed(git_guard::NotWritten::Changed(name).to_string())
        }
        other => other,
    })?;
    git_guard::write_edit_at(&turn, &target, updated.as_bytes(), &src, typed_mark, &carried)
        .map_err(|e| failed(e.to_string()))?;
    Ok((src, applied))
}

/// Execute a sequence of tool operations in one gateway call (Nanocode 1.0 Code Mode)
/// so only the reduced summary enters the LLM context window.
///
/// Files are reached as the file tools reach them (`project_files`): from the
/// project folder held open, one name at a time (search passes links over),
/// and `diagnostics` is refused: it runs
/// project build tooling (build.rs etc.) outside the OS sandbox without an
/// approval step, so it fails closed here.
pub fn execute_code_mode(
    workspace: &Path,
    ops: &[CodeModeOp],
    permission_mode: PermissionMode,
) -> CodeModeBatchResult {
    use crate::sandbox::git_guard;
    use crate::sandbox::project_files::{self, Missing, NotOpened};
    let started = std::time::Instant::now();
    let mut results = Vec::with_capacity(ops.len());
    let mut all_ok = true;

    for (idx, op) in ops.iter().enumerate() {
        match op {
            CodeModeOp::Search {
                query,
                root,
                max_matches,
            } => {
                let (top, root_path) = match project_files::search_start(workspace, root.as_deref().unwrap_or(".")) {
                    Ok(start) => start,
                    Err(reason) => {
                        all_ok = false;
                        results.push(blocked_step(idx, "search", reason));
                        continue;
                    }
                };
                match fast_search_no_links(top, &root_path, query, false, max_matches.unwrap_or(20)) {
                    Ok(mut res) => {
                        crate::sandbox::redact_search_result(&mut res);
                        let summary = format!(
                            "search '{}' -> {} matches across {} files ({}ms)",
                            res.query,
                            res.matches.len(),
                            res.files_scanned,
                            res.elapsed_ms
                        );
                        results.push(CodeModeStepResult {
                            index: idx,
                            op: "search".into(),
                            ok: true,
                            summary,
                            data: serde_json::to_value(res).unwrap_or_default(),
                        });
                    }
                    Err(e) => {
                        all_ok = false;
                        results.push(CodeModeStepResult {
                            index: idx,
                            op: "search".into(),
                            ok: false,
                            summary: format!("search failed: {}", e),
                            data: serde_json::json!({ "error": e.to_string() }),
                        });
                    }
                }
            }
            CodeModeOp::ReadLines {
                path,
                start_line,
                end_line,
            } => match project_files::open_to_read(workspace, path)
                .map_err(|e| match e {
                    NotOpened::Refused(r) => (true, r),
                    NotOpened::Failed(e) => (false, e.to_string()),
                })
                .and_then(|(file, _)| std::io::read_to_string(file).map_err(|e| (false, e.to_string())))
            {
                Err((true, reason)) => {
                    all_ok = false;
                    results.push(blocked_step(idx, "read_lines", reason));
                }
                Ok(content) => {
                    // Line by line, so that the numbers shown are the file's own.
                    let content = as_shown(&content);
                    let lines: Vec<&str> = content.lines().collect();
                    let s = start_line.unwrap_or(1).max(1);
                    let e = end_line.unwrap_or(lines.len()).min(lines.len());
                    let slice: Vec<String> = if s <= e && !lines.is_empty() {
                        lines[s - 1..e]
                            .iter()
                            .enumerate()
                            .map(|(i, l)| {
                                format!(
                                    "{}:{}| {}",
                                    s + i,
                                    crate::harness_engine::line_hash(l),
                                    l
                                )
                            })
                            .collect()
                    } else {
                        vec![]
                    };
                    let summary = format!("read {} lines {}-{} ({} lines)", path, s, e, slice.len());
                    results.push(CodeModeStepResult {
                        index: idx,
                        op: "read_lines".into(),
                        ok: true,
                        summary,
                        data: serde_json::json!({ "path": path, "annotated": slice.join("\n") }),
                    });
                }
                Err((_, e)) => {
                    all_ok = false;
                    results.push(CodeModeStepResult {
                        index: idx,
                        op: "read_lines".into(),
                        ok: false,
                        summary: format!("read {} failed: {}", path, e),
                        data: serde_json::json!({ "error": e }),
                    });
                }
            },
            CodeModeOp::EditHashline { path, edits } => {
                // As `file_edit` does it: names first, then the place is judged
                // before anything is read, and the text is written only where
                // the file still holds what was read.
                if git_guard::names_git_data(path) {
                    all_ok = false;
                    results.push(blocked_step(idx, "edit_hashline", git_guard::REFUSAL.into()));
                    continue;
                }
                let allowed = |real: &Path| git_guard::check_write(path, real);
                let first = match project_files::place(workspace, path, Missing::Leave, &allowed) {
                    Ok(place) => Ok(place),
                    Err(NotOpened::Refused(reason)) => {
                        all_ok = false;
                        results.push(blocked_step(idx, "edit_hashline", reason));
                        continue;
                    }
                    // Said after the permission check, as any failure to read is.
                    Err(failed) => Err(failed),
                };
                let perm = evaluate_permission(permission_mode, "edit_hashline", path);
                if !perm.allowed {
                    all_ok = false;
                    results.push(CodeModeStepResult {
                        index: idx,
                        op: "edit_hashline".into(),
                        ok: false,
                        summary: format!("blocked by permission mode: {}", perm.reason),
                        data: serde_json::to_value(perm).unwrap_or_default(),
                    });
                    continue;
                }
                match first.and_then(|first| edit_at_place(workspace, path, edits, first)) {
                    Ok((src, applied)) => {
                        let summary = format!(
                            "edited {} ({} edits applied, lines {}->{})",
                            path, applied.edits_applied, applied.lines_before, applied.lines_after
                        );
                        results.push(CodeModeStepResult {
                            index: idx,
                            op: "edit_hashline".into(),
                            ok: true,
                            summary,
                            data: edit_answer(&src, &applied),
                        });
                    }
                    Err(NotOpened::Refused(reason)) => {
                        all_ok = false;
                        results.push(blocked_step(idx, "edit_hashline", reason));
                    }
                    Err(e) => {
                        all_ok = false;
                        results.push(CodeModeStepResult {
                            index: idx,
                            op: "edit_hashline".into(),
                            ok: false,
                            summary: format!("edit {} failed: {}", path, e),
                            data: serde_json::json!({ "error": e.to_string() }),
                        });
                    }
                }
            }
            CodeModeOp::Diagnostics { .. } => {
                // Fail closed: diagnostics runs build scripts with the
                // user's rights and Code Mode has no approval step.
                all_ok = false;
                results.push(blocked_step(
                    idx,
                    "diagnostics",
                    "diagnostics runs project build tooling (for example build.rs) outside the sandbox and cannot run from Code Mode. Nothing was run.".into(),
                ));
            }
        }
    }

    let reduced_summary = results
        .iter()
        .map(|r| format!("[{}] {}", if r.ok { "OK" } else { "ERR" }, r.summary))
        .collect::<Vec<_>>()
        .join("\n");

    CodeModeBatchResult {
        ok: all_ok,
        steps_executed: results.len(),
        llm_roundtrips_saved: results.len().saturating_sub(1),
        elapsed_ms: started.elapsed().as_millis() as u64,
        reduced_summary,
        results,
    }
}

// ============================================================================
// 3. Herdr — Event-Driven Agent Lifecycle State Machine
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentLifecycleState {
    Working,
    Idle,
    Done,
    Blocked,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentLifecycleRecord {
    pub agent_id: String,
    pub label: String,
    pub state: AgentLifecycleState,
    pub detail: String,
    pub worktree: Option<String>,
    pub unseen_done: bool,
    pub updated_at: String,
}

// ============================================================================
// 4. Octomind — Declarative Agent Manifests + Octobrain/Optimus Project Memory
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentManifest {
    pub name: String,
    pub description: String,
    pub model: String,
    pub provider: String,
    pub permission_mode: PermissionMode,
    pub max_budget_usd: f64,
    pub max_tokens_per_run: u64,
    pub system_prompt: String,
    pub allowed_tools: Vec<String>,
    pub headless_ci_ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMemory {
    pub id: String,
    pub category: String, // "architecture" | "bugfix" | "convention" | "decision"
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub created_at: String,
}

fn project_memory(item: crate::memory::MemoryItem) -> ProjectMemory {
    ProjectMemory {
        id: item.id,
        category: item.category,
        title: item.title,
        content: item.content,
        tags: item.tags,
        created_at: item.created_at,
    }
}

// ============================================================================
// 5. Pi Kit — Synchronized Code + Conversation Rewind Checkpoints
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindCheckpoint {
    pub id: String,
    pub session_id: String,
    pub label: String,
    pub event_count: usize,
    pub git_head: Option<String>,
    pub git_tree_ref: Option<String>,
    pub workspace_path: String,
    pub created_at: String,
}

// ============================================================================
// DurableStore (SQLite + in-memory Herdr lifecycle & manifests)
// ============================================================================

#[derive(Clone)]
pub struct DurableStore {
    conn: Arc<Mutex<Connection>>,
    /// Scoped, redacted memory (#52). `project_memories` is legacy: it is
    /// copied (redacted) into the new store on open, never modified, and no
    /// longer written.
    memory: crate::memory::MemoryStore,
    pub lifecycles: Arc<RwLock<HashMap<String, AgentLifecycleRecord>>>,
    pub manifests: Arc<RwLock<HashMap<String, AgentManifest>>>,
}

impl DurableStore {
    pub fn open(db_path: &Path) -> Result<Self> {
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS gatelog_steps (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL,
                step_index INTEGER NOT NULL,
                tool_name TEXT NOT NULL,
                input_hash TEXT NOT NULL,
                status TEXT NOT NULL,
                output_json TEXT NOT NULL,
                elapsed_ms INTEGER NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_gatelog_run ON gatelog_steps(run_id, step_index);

            CREATE TABLE IF NOT EXISTS project_memories (
                id TEXT PRIMARY KEY,
                category TEXT NOT NULL,
                title TEXT NOT NULL,
                content TEXT NOT NULL,
                tags_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS rewind_checkpoints (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                label TEXT NOT NULL,
                event_count INTEGER NOT NULL,
                git_head TEXT,
                git_tree_ref TEXT,
                workspace_path TEXT NOT NULL,
                created_at TEXT NOT NULL
            );",
        )?;

        let mut default_manifests = HashMap::new();
        default_manifests.insert(
            "developer".to_string(),
            AgentManifest {
                name: "developer".into(),
                description: "Balanced coding specialist using Hashline edits, fast search, and verifier-gated cascade.".into(),
                model: "gemini-3.5-flash-lite".into(),
                provider: "gemini".into(),
                permission_mode: PermissionMode::AutoAcceptEdits,
                max_budget_usd: 1.00,
                max_tokens_per_run: 120_000,
                system_prompt: "You are a concise, accurate software engineer. Use Hashline anchors for edits and run diagnostics before finishing.".into(),
                allowed_tools: vec!["read".into(), "edit_hashline".into(), "write".into(), "bash".into(), "fast_search".into(), "diagnostics".into()],
                headless_ci_ready: true,
            },
        );
        default_manifests.insert(
            "reviewer".to_string(),
            AgentManifest {
                name: "reviewer".into(),
                description: "Read-only security and architecture reviewer (zero-mutation CI guardrail).".into(),
                model: "anthropic/claude-sonnet-5".into(),
                provider: "openrouter".into(),
                permission_mode: PermissionMode::Supervised,
                max_budget_usd: 0.75,
                max_tokens_per_run: 80_000,
                system_prompt: "Audit diffs for correctness, edge cases, and security bugs. Never mutate files.".into(),
                allowed_tools: vec!["read".into(), "fast_search".into(), "diagnostics".into()],
                headless_ci_ready: true,
            },
        );
        default_manifests.insert(
            "leaf_worker".to_string(),
            AgentManifest {
                name: "leaf_worker".into(),
                description: "Lean 4-tool worker running inside an isolated git worktree (T3 Code / Pi profile).".into(),
                model: "gemini-3.5-flash-lite".into(),
                provider: "gemini".into(),
                permission_mode: PermissionMode::Auto,
                max_budget_usd: 0.25,
                max_tokens_per_run: 40_000,
                system_prompt: "Complete the assigned subtask cleanly inside your worktree using the 4 core tools.".into(),
                allowed_tools: vec!["read".into(), "edit_hashline".into(), "write".into(), "bash".into()],
                headless_ci_ready: true,
            },
        );

        let memory = crate::memory::MemoryStore::open(db_path)?;
        memory.backfill_project_memories()?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            memory,
            lifecycles: Arc::new(RwLock::new(HashMap::new())),
            manifests: Arc::new(RwLock::new(default_manifests)),
        })
    }

    pub fn append_gatelog_step(
        &self,
        run_id: &str,
        step_index: i64,
        tool_name: &str,
        input_payload: &str,
        status: &str,
        output_json: &str,
        elapsed_ms: i64,
    ) -> Result<GateLogStep> {
        let mut hasher = Sha256::new();
        hasher.update(input_payload.as_bytes());
        let input_hash: String = hasher.finalize()[..8]
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect();

        let step = GateLogStep {
            id: Uuid::new_v4().to_string(),
            run_id: run_id.to_string(),
            step_index,
            tool_name: tool_name.to_string(),
            input_hash,
            status: status.to_string(),
            output_json: output_json.to_string(),
            elapsed_ms,
            created_at: Utc::now().to_rfc3339(),
        };

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO gatelog_steps (id, run_id, step_index, tool_name, input_hash, status, output_json, elapsed_ms, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                step.id,
                step.run_id,
                step.step_index,
                step.tool_name,
                step.input_hash,
                step.status,
                step.output_json,
                step.elapsed_ms,
                step.created_at
            ],
        )?;
        Ok(step)
    }

    pub fn resume_gatelog(&self, run_id: &str) -> Result<GateLogResumeSummary> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, step_index, tool_name, input_hash, status, output_json, elapsed_ms, created_at
             FROM gatelog_steps WHERE run_id = ?1 ORDER BY step_index ASC",
        )?;
        let rows = stmt.query_map(params![run_id], |r| {
            Ok(GateLogStep {
                id: r.get(0)?,
                run_id: r.get(1)?,
                step_index: r.get(2)?,
                tool_name: r.get(3)?,
                input_hash: r.get(4)?,
                status: r.get(5)?,
                output_json: r.get(6)?,
                elapsed_ms: r.get(7)?,
                created_at: r.get(8)?,
            })
        })?;
        let mut steps = Vec::new();
        for row in rows {
            steps.push(row?);
        }
        let completed_steps = steps.iter().filter(|s| s.status == "completed").count();
        let next_step_index = steps.iter().map(|s| s.step_index + 1).max().unwrap_or(0);
        Ok(GateLogResumeSummary {
            run_id: run_id.to_string(),
            total_steps: steps.len(),
            completed_steps,
            next_step_index,
            steps,
        })
    }

    /// The scoped memory store (#52), for curated notes (#35).
    pub fn memory_store(&self) -> &crate::memory::MemoryStore {
        &self.memory
    }

    pub fn store_memory(
        &self,
        category: &str,
        title: &str,
        content: &str,
        tags: Vec<String>,
    ) -> Result<ProjectMemory> {
        let item = self.memory.remember(crate::memory::NewMemory {
            scope: crate::memory::MemoryScope::Global,
            category: category.to_string(),
            title: title.to_string(),
            content: content.to_string(),
            tags,
            thread_id: None,
            seq: None,
        })?;
        Ok(project_memory(item))
    }

    /// Project-scope (Global) recall: BM25 over project notes only. An empty
    /// query lists the newest notes, as before.
    pub fn recall_memories(&self, query: &str, limit: usize) -> Result<Vec<ProjectMemory>> {
        let allow = crate::memory::ReadAllowList::only(crate::memory::MemoryScope::Global)?;
        let limit = limit.clamp(1, 50);
        let items = if query.trim().is_empty() {
            self.memory.list(&allow, limit)?
        } else {
            self.memory
                .recall(&allow, query, limit, false)?
                .into_iter()
                .map(|h| h.item)
                .collect()
        };
        Ok(items.into_iter().map(project_memory).collect())
    }

    /// Save a rewind point. All git commands use the same hardened settings
    /// as the rest of the gateway, and HEAD, branches, the index, the working
    /// files and the stash list are left as they are.
    ///
    /// With uncommitted changes, `git_tree_ref` is a stash-shaped commit
    /// (`git stash apply <id>` works on it); otherwise it is HEAD. Tracked
    /// files are captured; untracked files are not. Repository filters are not
    /// applied, so with Git LFS or another filter the commit holds the working
    /// file's real content. Nested repositories stay as the index records them.
    ///
    /// `main_workspace` is the gateway's workspace: for a folder in it, its
    /// `.git` must be one that is used, and without it no git is read.
    pub fn create_checkpoint(
        &self,
        session_id: &str,
        label: &str,
        event_count: usize,
        workspace_path: &Path,
        main_workspace: &Path,
    ) -> Result<RewindCheckpoint> {
        let (git_head, git_tree_ref) = checkpoint_git_refs(main_workspace, workspace_path, label, &std::env::temp_dir());

        let cp = RewindCheckpoint {
            id: Uuid::new_v4().to_string(),
            session_id: session_id.to_string(),
            label: label.to_string(),
            event_count,
            git_head,
            git_tree_ref,
            workspace_path: workspace_path.to_string_lossy().to_string(),
            created_at: Utc::now().to_rfc3339(),
        };

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO rewind_checkpoints (id, session_id, label, event_count, git_head, git_tree_ref, workspace_path, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                cp.id,
                cp.session_id,
                cp.label,
                cp.event_count as i64,
                cp.git_head,
                cp.git_tree_ref,
                cp.workspace_path,
                cp.created_at
            ],
        )?;
        Ok(cp)
    }

    pub fn list_checkpoints(&self, session_id: Option<&str>) -> Result<Vec<RewindCheckpoint>> {
        let conn = self.conn.lock().unwrap();
        let mut results = Vec::new();
        if let Some(sid) = session_id {
            let mut stmt = conn.prepare(
                "SELECT id, session_id, label, event_count, git_head, git_tree_ref, workspace_path, created_at
                 FROM rewind_checkpoints WHERE session_id = ?1 ORDER BY created_at DESC LIMIT 50",
            )?;
            let rows = stmt.query_map(params![sid], |r| {
                Ok(RewindCheckpoint {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    label: r.get(2)?,
                    event_count: r.get::<_, i64>(3)? as usize,
                    git_head: r.get(4)?,
                    git_tree_ref: r.get(5)?,
                    workspace_path: r.get(6)?,
                    created_at: r.get(7)?,
                })
            })?;
            for row in rows {
                results.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, session_id, label, event_count, git_head, git_tree_ref, workspace_path, created_at
                 FROM rewind_checkpoints ORDER BY created_at DESC LIMIT 50",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(RewindCheckpoint {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    label: r.get(2)?,
                    event_count: r.get::<_, i64>(3)? as usize,
                    git_head: r.get(4)?,
                    git_tree_ref: r.get(5)?,
                    workspace_path: r.get(6)?,
                    created_at: r.get(7)?,
                })
            })?;
            for row in rows {
                results.push(row?);
            }
        }
        Ok(results)
    }

    pub fn update_lifecycle(
        &self,
        agent_id: &str,
        label: Option<&str>,
        state: AgentLifecycleState,
        detail: &str,
        worktree: Option<String>,
    ) -> AgentLifecycleRecord {
        let mut map = self.lifecycles.write().unwrap();
        let existing_label = map
            .get(agent_id)
            .map(|r| r.label.clone())
            .unwrap_or_else(|| agent_id.to_string());
        let rec = AgentLifecycleRecord {
            agent_id: agent_id.to_string(),
            label: label.map(|s| s.to_string()).unwrap_or(existing_label),
            state,
            detail: detail.to_string(),
            worktree,
            unseen_done: state == AgentLifecycleState::Done,
            updated_at: Utc::now().to_rfc3339(),
        };
        map.insert(agent_id.to_string(), rec.clone());
        rec
    }
}

#[cfg(test)]
mod agents_tests;
#[cfg(test)]
mod checkpoint_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nanocode_gatelog_persists_and_resumes_steps() {
        let db_file = std::env::temp_dir().join(format!("harness_gatelog_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_file);
        let store = DurableStore::open(&db_file).unwrap();

        store
            .append_gatelog_step("run-42", 0, "fast_search", "q=main", "completed", "{\"hits\":3}", 4)
            .unwrap();
        store
            .append_gatelog_step("run-42", 1, "edit_hashline", "line=2", "completed", "{\"ok\":true}", 2)
            .unwrap();

        // Re-open DB to simulate crash recovery
        let reopened = DurableStore::open(&db_file).unwrap();
        let resume = reopened.resume_gatelog("run-42").unwrap();
        assert_eq!(resume.completed_steps, 2);
        assert_eq!(resume.next_step_index, 2);
        let _ = std::fs::remove_file(&db_file);
    }

    #[test]
    fn nanocode_code_mode_batches_multiple_ops_and_saves_roundtrips() {
        let dir = std::env::temp_dir().join(format!("harness_cm_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("demo.txt");
        std::fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();

        let batch = execute_code_mode(
            &dir,
            &[
                CodeModeOp::Search {
                    query: "beta".into(),
                    root: Some(dir.to_string_lossy().into()),
                    max_matches: Some(10),
                },
                CodeModeOp::ReadLines {
                    path: file.to_string_lossy().into(),
                    start_line: Some(1),
                    end_line: Some(3),
                },
            ],
            PermissionMode::Auto,
        );
        assert!(batch.ok);
        assert_eq!(batch.steps_executed, 2);
        assert_eq!(batch.llm_roundtrips_saved, 1);
        assert!(batch.reduced_summary.contains("search 'beta'"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    const MARK: &str = "[REDACTED_SECRET]";

    /// The lines of a made-up private key block, put together while the test
    /// runs.
    fn made_up_block(body: usize, closed: bool) -> Vec<String> {
        let mut lines = vec![["-----BEGIN ", "PRIVATE KEY", "-----"].concat()];
        lines.extend((0..body).map(|n| format!("{}{n}", "Qz7mK2pX".repeat(7))));
        if closed {
            lines.push(["-----END ", "PRIVATE KEY", "-----"].concat());
        }
        lines
    }

    /// `read_lines` on the file: each line's number, hash and text.
    fn read_numbered(dir: &std::path::Path, file: &std::path::Path) -> Vec<(usize, String, String)> {
        let op = CodeModeOp::ReadLines { path: file.to_string_lossy().into(), start_line: None, end_line: None };
        let batch = execute_code_mode(dir, &[op], PermissionMode::Auto);
        assert!(batch.ok, "read_lines failed");
        batch.results[0].data["annotated"]
            .as_str()
            .unwrap()
            .split('\n')
            // A file without lines gives an empty text.
            .filter(|shown| !shown.is_empty())
            .map(|shown| {
                let (number, rest) = shown.split_once(':').unwrap();
                let (hash, text) = rest.split_once("| ").unwrap();
                (number.parse().unwrap(), hash.to_string(), text.to_string())
            })
            .collect()
    }

    #[test]
    fn line_numbers_after_a_key_block_still_edit_their_own_line() {
        let dir = std::env::temp_dir().join(format!("harness_lines_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");

        for (case, newline, closed, blocks) in [
            ("closed", "\n", true, 1),
            ("closed, CRLF", "\r\n", true, 1),
            ("no closing line", "\n", false, 1),
            ("no closing line, CRLF", "\r\n", false, 1),
            ("two blocks", "\n", true, 2),
        ] {
            let mut lines = vec!["before the key".to_string()];
            let mut inside = Vec::new();
            for block in 0..blocks {
                let block_lines = made_up_block(4, closed);
                inside.extend(lines.len()..lines.len() + block_lines.len());
                lines.extend(block_lines);
                lines.extend([format!("after block {block}"), String::new(), format!("last words {block}")]);
            }
            let source = format!("{}{newline}", lines.join(newline));
            std::fs::write(&file, &source).unwrap();

            let shown = read_numbered(&dir, &file);
            assert_eq!(shown.len(), lines.len(), "{case}");
            for (at, (number, hash, text)) in shown.iter().enumerate() {
                assert_eq!(*number, at + 1, "{case}");
                if inside.contains(&at) {
                    assert!(text == MARK, "{case} line {number}: {} bytes, not the mark", text.len());
                } else {
                    assert!(text == &lines[at], "{case} line {number}: {} bytes, wanted {}", text.len(), lines[at].len());
                }
                std::fs::write(&file, &source).unwrap();
                let edit = CodeModeOp::EditHashline {
                    path: file.to_string_lossy().into(),
                    edits: vec![HashlineEdit {
                        start_line: *number,
                        start_hash: hash.clone(),
                        end_line: None,
                        end_hash: None,
                        replacement: "changed".into(),
                    }],
                };
                let batch = execute_code_mode(&dir, &[edit], PermissionMode::Auto);
                let now = std::fs::read_to_string(&file).unwrap();
                if inside.contains(&at) {
                    assert!(!batch.ok, "{case} line {number} is inside a block");
                    assert!(now == source, "{case} line {number}: the file changed");
                } else {
                    assert!(batch.ok, "{case} line {number}: the edit failed");
                    let mut wanted = lines.clone();
                    wanted[at] = "changed".into();
                    assert!(now.lines().eq(wanted.iter().map(String::as_str)), "{case} line {number}: the file is not as wanted");
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn replace_line(dir: &std::path::Path, file: &std::path::Path, line: usize, hash: &str, text: &str) -> CodeModeBatchResult {
        let edit = HashlineEdit {
            start_line: line,
            start_hash: hash.into(),
            end_line: None,
            end_hash: None,
            replacement: text.into(),
        };
        let op = CodeModeOp::EditHashline { path: file.to_string_lossy().into(), edits: vec![edit] };
        execute_code_mode(dir, &[op], PermissionMode::Auto)
    }

    /// A made-up token and the lines of a file that holds it between two
    /// made-up key blocks.
    fn made_up_file() -> (String, Vec<String>) {
        let token = ["gh", "p_", &"a1B2".repeat(9)].concat();
        let mut lines = made_up_block(4, true);
        lines.extend(["plain words".into(), format!("token = {token}"), "size = 1".into()]);
        lines.extend(made_up_block(4, true));
        (token, lines)
    }

    /// Whether `answer` holds the token or a line of a key block.
    fn holds_hidden(answer: &CodeModeBatchResult, token: &str) -> bool {
        let text = serde_json::to_string(answer).unwrap();
        text.contains(token) || text.contains("Qz7mK2pX")
    }

    const HIDDEN_LINE: &str = "A line in this edit holds a hidden value. Change the text beside it with file_edit, or ask the owner to change the value. Nothing was changed.";

    const WOULD_SHOW: &str = "This edit would show a hidden value. Nothing was changed.";

    #[test]
    fn a_hashline_edit_does_not_show_what_was_hidden() {
        let dir = std::env::temp_dir().join(format!("harness_would_show_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        // A made-up token that only the line before it marks.
        let token = ["Nx4qT7", "bLm2Rz9", "Kd5wVc8"].concat();
        let lines = ["first words", "Authorization: Bearer", token.as_str(), "size = 1"];

        for newline in ["\n", "\r\n"] {
            let source = format!("{}{newline}", lines.join(newline));
            std::fs::write(&file, &source).unwrap();
            let shown = read_numbered(&dir, &file);
            assert!(shown[2].2 == MARK, "the token line is not marked");

            for (n, replacement) in ["Authorization: none", "", "Authorization: Bearer\nwords"].into_iter().enumerate() {
                let batch = replace_line(&dir, &file, 2, &shown[1].1, replacement);
                assert!(!batch.ok && batch.results[0].summary.contains(WOULD_SHOW), "edit {n} was not refused");
                assert!(!holds_hidden(&batch, &token), "edit {n}: the answer holds the token");
                assert!(std::fs::read_to_string(&file).unwrap() == source, "edit {n}: the file changed");
            }
            // Other lines, one of them beside the value, are edited as usual,
            // also when lines are added above it.
            for (n, (line, replacement)) in [(4, "size = 2"), (1, "more\nwords"), (1, "")].into_iter().enumerate() {
                std::fs::write(&file, &source).unwrap();
                let batch = replace_line(&dir, &file, line, &shown[line - 1].1, replacement);
                assert!(batch.ok, "edit {n} beside the value failed");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn edit_of_line(line: usize, hash: &str, replacement: &str) -> HashlineEdit {
        HashlineEdit { start_line: line, start_hash: hash.into(), end_line: None, end_hash: None, replacement: replacement.into() }
    }

    fn apply(dir: &std::path::Path, file: &std::path::Path, edits: Vec<HashlineEdit>) -> CodeModeBatchResult {
        let op = CodeModeOp::EditHashline { path: file.to_string_lossy().into(), edits };
        execute_code_mode(dir, &[op], PermissionMode::Auto)
    }

    #[test]
    fn lines_added_above_do_not_hide_that_an_edit_would_show_a_value() {
        let dir = std::env::temp_dir().join(format!("harness_two_edits_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        let token = ["Nx4qT7", "bLm2Rz9", "Kd5wVc8"].concat();
        let source = format!("first\nAuthorization: Bearer\n{token}\nlast\n");
        std::fs::write(&file, &source).unwrap();
        let shown = read_numbered(&dir, &file);

        let edits = vec![edit_of_line(1, &shown[0].1, "a\nb\nc"), edit_of_line(2, &shown[1].1, "Authorization: none")];
        let batch = apply(&dir, &file, edits);
        assert!(!batch.ok && batch.results[0].summary.contains(WOULD_SHOW), "not refused");
        assert!(std::fs::read_to_string(&file).unwrap() == source, "the file changed");

        let edits = vec![edit_of_line(1, &shown[0].1, "a\nb\nc"), edit_of_line(4, &shown[3].1, "end")];
        assert!(apply(&dir, &file, edits).ok, "edits away from the value failed");
        let wanted = format!("a\nb\nc\nAuthorization: Bearer\n{token}\nend\n");
        assert!(std::fs::read_to_string(&file).unwrap() == wanted, "the file is not as wanted");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_crlf_value_is_not_shown_by_rewriting_line_endings() {
        let dir = std::env::temp_dir().join(format!("harness_crlf_value_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        let value = ["zzcrlf-first-part", "zzcrlf-second-part"].join("\r\n");
        crate::sandbox::register_secret_value(&value);
        let source = format!("top\r\n{value}\r\nsize = 1\r\n");
        std::fs::write(&file, &source).unwrap();
        let shown = read_numbered(&dir, &file);

        let batch = apply(&dir, &file, vec![edit_of_line(4, &shown[3].1, "size = 2")]);
        assert!(!batch.ok && batch.results[0].summary.contains(WOULD_SHOW), "not refused");
        assert!(std::fs::read_to_string(&file).unwrap() == source, "the file changed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edits_that_share_a_line_are_refused() {
        let dir = std::env::temp_dir().join(format!("harness_shared_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        let mut lines: Vec<String> = vec!["one".into(), "two".into(), "three".into()];
        lines.extend(made_up_block(4, true));
        let source = format!("{}\n", lines.join("\n"));
        std::fs::write(&file, &source).unwrap();

        let edit = |first: usize, last: usize| HashlineEdit {
            start_line: first,
            start_hash: crate::harness_engine::line_hash(&lines[first - 1]),
            end_line: Some(last),
            end_hash: None,
            replacement: String::new(),
        };
        let op = CodeModeOp::EditHashline { path: file.to_string_lossy().into(), edits: vec![edit(1, 3), edit(2, 2)] };
        let batch = execute_code_mode(&dir, &[op], PermissionMode::Auto);
        assert!(!batch.ok, "edits that share a line were applied");
        assert!(std::fs::read_to_string(&file).unwrap() == source, "the file changed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn answers_of_code_mode_show_files_line_by_line_marked() {
        let dir = std::env::temp_dir().join(format!("harness_answer_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        let (token, lines) = made_up_file();
        let size = lines.iter().position(|l| l == "size = 1").unwrap();
        let token_line = size - 1;

        for newline in ["\n", "\r\n"] {
            let source = format!("{}{newline}", lines.join(newline));
            let put = || std::fs::write(&file, &source).unwrap();
            let on_disk = || std::fs::read_to_string(&file).unwrap().lines().map(str::to_string).collect::<Vec<_>>();

            // A harmless edit: the answer holds nothing hidden, the file is right.
            put();
            let shown = read_numbered(&dir, &file);
            let batch = replace_line(&dir, &file, size + 1, &shown[size].1, "size = 2");
            assert!(batch.ok, "the harmless edit failed");
            assert!(!holds_hidden(&batch, &token), "the harmless edit's answer holds a hidden value");
            let data = &batch.results[0].data;
            assert!(data.get("updated_content").is_none(), "the answer holds the whole file");
            let diff = data["diff"]["unified_diff"].as_str().unwrap();
            assert!(diff.contains("-size = 1") && diff.contains("+size = 2"), "the diff lacks the changed line");
            assert!(diff.contains(MARK), "the diff has no mark");
            let mut wanted = lines.clone();
            wanted[size] = "size = 2".into();
            assert!(on_disk() == wanted, "the file on disk is not as wanted");

            // The first line of a block is not replaced, even with its real
            // hash, and the next read stays marked.
            put();
            let header = crate::harness_engine::line_hash(&lines[0]);
            let batch = replace_line(&dir, &file, 1, &header, "no header");
            assert!(!batch.ok, "the first line of a block was replaced");
            assert!(batch.results[0].summary.contains(HIDDEN_LINE), "the refusal is another one");
            assert!(!holds_hidden(&batch, &token), "first line of a block: a hidden value is in the answer");
            assert!(on_disk() == lines, "first line of a block: the file changed");
            let next = read_numbered(&dir, &file);
            assert!(next[..6].iter().all(|line| line.2 == MARK), "the next read is not marked");

            // Every hash there is gives the same answer on a hidden line.
            put();
            let answers: std::collections::HashSet<String> = (0..=u8::MAX)
                .map(|hash| {
                    let batch = replace_line(&dir, &file, token_line + 1, &format!("{hash:02x}"), "token = none");
                    batch.results[0].summary.clone()
                })
                .collect();
            assert_eq!(answers.len(), 1, "the answer depends on the hash");
            assert!(answers.iter().all(|a| a.contains(HIDDEN_LINE) && !a.contains(&token)), "not the refusal");
            assert!(on_disk() == lines, "a hidden line changed");

            // A range that runs out of a block, or into one.
            for (n, (first, last)) in [(6, 7), (size + 1, size + 2)].into_iter().enumerate() {
                put();
                let edit = HashlineEdit {
                    start_line: first,
                    start_hash: shown[first - 1].1.clone(),
                    end_line: Some(last),
                    end_hash: None,
                    replacement: "gone".into(),
                };
                let op = CodeModeOp::EditHashline { path: file.to_string_lossy().into(), edits: vec![edit] };
                let batch = execute_code_mode(&dir, &[op], PermissionMode::Auto);
                assert!(!batch.ok && batch.results[0].summary.contains(HIDDEN_LINE), "range {n} was not refused");
                assert!(on_disk() == lines, "range {n}: the file changed");
            }

            // Text that is hidden is not found; a match beside a token is shown
            // as the file is.
            for (n, (query, found_any)) in [("Qz7m", false), (&token[..8], false), ("token", true), ("size", true)].into_iter().enumerate() {
                let op = CodeModeOp::Search { query: query.into(), root: None, max_matches: Some(50) };
                let batch = execute_code_mode(&dir, &[op], PermissionMode::Auto);
                let matches = batch.results[0].data["matches"].as_array().unwrap();
                assert!(matches.is_empty() != found_any, "query {n}: {} matches", matches.len());
                for found in matches {
                    let line = found["line"].as_u64().unwrap() as usize;
                    assert!(found["text"] == shown[line - 1].2.as_str(), "query {n}, line {line}: not the shown text");
                    assert!(found["hash"] == shown[line - 1].1.as_str(), "query {n}, line {line}: not the shown hash");
                }
                // The query itself is echoed.
                let answer = serde_json::to_string(matches).unwrap();
                assert!(!answer.contains("Qz7mK2pX") && !answer.contains(&token), "query {n}: a hidden value is in the matches");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registered_values_are_hidden_from_read_lines_line_by_line() {
        let dir = std::env::temp_dir().join(format!("harness_registered_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        let token = ["gh", "p_", &"c3D4".repeat(9)].concat();
        let block = made_up_block(3, true).join("\n");

        // Made-up values. Every part that must not be shown starts "zz", or is
        // the token or a line of the block.
        let values = [
            ["Url=postgres://app:", "zzPw9Qz7mK2", "@db.example.invalid/zzmain;zztail"].concat(),
            format!("{{\"zzname\":\"{token}\",\"zztail\":1}}"),
            format!("{token},zzrest-of-the-value"),
            "zzfirst-line-of-it\nzzsecond-line-of-it".to_string(),
            "zzfirst-line-of-it\r\nzzsecond-line-of-it".to_string(),
            format!("zzbefore-the-block\n{block}\nzzafter-the-block"),
            format!("zzbefore-the-block\r\n{}\r\nzzafter-the-block", block.replace('\n', "\r\n")),
            // One value inside another, and two that can overlap.
            "zzouter-zzinner-value-zzend".to_string(),
            "zzinner-value".to_string(),
            "zzleft-zzshared-part".to_string(),
            "zzshared-part-zzright".to_string(),
        ];
        for value in &values {
            crate::sandbox::register_secret_value(value);
        }
        // Too short to count: neither may hide anything.
        std::env::set_var("ZZ_EMPTY_TEST_SECRET", "");
        std::env::set_var("ZZ_LETTER_TEST_SECRET", "p");

        let mut seed: u64 = 0x2026_1224;
        let mut pick = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        for round in 0..400 {
            let newline = ["\n", "\r\n"][round % 2];
            // Each line, and whether it holds no secret.
            let mut lines: Vec<(String, bool)> = Vec::new();
            for _ in 0..1 + pick(6) {
                let secret = |text: String| text.split('\n').map(|l| (l.trim_end_matches('\r').to_string(), false)).collect();
                let added: Vec<(String, bool)> = match pick(8) {
                    0 => vec![("plain words, a p and a password note".into(), true)],
                    1 => vec![(String::new(), true)],
                    2 => secret(values[pick(values.len())].clone()),
                    3 => secret(format!("set it to {} before \u{e9}", values[pick(values.len())])),
                    4 => secret(block.clone()),
                    5 => secret(format!("token {token} here")),
                    6 => secret("zzleft-zzshared-part-zzright".into()),
                    _ => secret(format!("{}{}", values[pick(values.len())], values[pick(values.len())])),
                };
                lines.extend(added);
            }
            let mut text = lines.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>().join(newline);
            if pick(2) == 0 {
                text.push_str(newline);
            }
            std::fs::write(&file, &text).unwrap();
            let shown: Vec<String> = read_numbered(&dir, &file).into_iter().map(|(_, _, t)| t).collect();
            let all = shown.join("\n");

            // Nothing plain redaction hides is visible.
            let plain = crate::sandbox::redact_persisted(&text);
            for (n, word) in text.split_whitespace().filter(|w| !plain.contains(w)).enumerate() {
                assert!(!all.contains(word), "round {round}: hidden word {n}, of {} bytes, is shown", word.len());
            }
            for (n, part) in ["zz", &token[..], "Qz7mK2pX"].into_iter().enumerate() {
                assert!(!all.contains(part), "round {round}: secret part {n} is shown at byte {:?}", all.find(part));
            }
            // The same number of lines, and no other line changed.
            assert_eq!(shown.len(), text.lines().count(), "round {round}");
            for (n, ((line, plain_line), is)) in lines.iter().zip(&shown).enumerate() {
                assert!(!plain_line || line == is, "round {round}: line {n} changed, {} bytes to {}", line.len(), is.len());
            }
        }
        std::env::remove_var("ZZ_EMPTY_TEST_SECRET");
        std::env::remove_var("ZZ_LETTER_TEST_SECRET");

        // Each value on its own, in the middle of a file and as all of it.
        for (n, value) in values.iter().enumerate() {
            for text in [format!("plain words\n{value}\nlast words\n"), value.clone()] {
                std::fs::write(&file, &text).unwrap();
                let shown: Vec<String> = read_numbered(&dir, &file).into_iter().map(|(_, _, t)| t).collect();
                assert_eq!(shown.len(), text.lines().count(), "value {n}");
                let all = shown.join("\n");
                for (m, part) in ["zz", &token[..], "Qz7mK2pX"].into_iter().enumerate() {
                    assert!(!all.contains(part), "value {n}: secret part {m} is shown at byte {:?}", all.find(part));
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_edit_answer_holds_no_part_of_a_registered_value() {
        let dir = std::env::temp_dir().join(format!("harness_answer_values_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        let token = ["gh", "p_", &"e5F6".repeat(9)].concat();
        // Made-up values. Every part that must not be shown starts "zz", or is
        // the token.
        for (n, value) in [
            ["Url=postgres://app:", "zzPw5Rt8nL3", "@db.example.invalid/zzbase;zzend"].concat(),
            format!("{{\"zzuser\":\"{token}\",\"zzlast\":1}}"),
            format!("{token},zzfurther-part-of-it"),
        ]
        .into_iter()
        .enumerate()
        {
            crate::sandbox::register_secret_value(&value);
            std::fs::write(&file, format!("{value}\nsize = 1\n")).unwrap();
            let shown = read_numbered(&dir, &file);
            let batch = replace_line(&dir, &file, 2, &shown[1].1, "size = 2");
            assert!(batch.ok, "value {n}: the edit failed");
            let answer = serde_json::to_string(&batch).unwrap();
            assert!(!answer.contains("zz") && !answer.contains(&token), "value {n}: a part of it is in the answer");
            let now = std::fs::read_to_string(&file).unwrap();
            assert!(now == format!("{value}\nsize = 2\n"), "value {n}: the file is not as wanted");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn marking_line_by_line_keeps_the_number_of_lines() {
        let mut seed: u64 = 0x2026_1223;
        let mut pick = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let key_line = "Qz7mK2pX".repeat(7);
        let token = ["gh", "p_", "a1B2c3D4e5F6g7H8"].concat();
        for round in 0..1000 {
            let newline = ["\n", "\r\n"][pick(2)];
            let mut lines: Vec<String> = Vec::new();
            for _ in 0..pick(8) {
                match pick(8) {
                    0 => lines.push("plain words".into()),
                    1 => lines.push(String::new()),
                    2 => lines.extend(made_up_block(1 + pick(4), true)),
                    3 => lines.extend(made_up_block(1 + pick(4), false)),
                    // The whole block written out on one line.
                    4 => lines.push(made_up_block(2, true).join("\\n")),
                    5 => lines.push(format!("token {token} here")),
                    // Blank and short lines within a block.
                    6 => {
                        let mut block = made_up_block(3, pick(2) == 0);
                        block.insert(2, ["", "Ab3"][pick(2)].to_string());
                        lines.extend(block);
                    }
                    _ => lines.push(format!("Authorization: Bearer {token}")),
                }
            }
            let mut file = lines.join(newline);
            if pick(2) == 0 {
                file.push_str(newline);
            }
            let out = crate::sandbox::redact_persisted(&crate::egress::mark_each_line(&file));
            assert_eq!(out.lines().count(), file.lines().count(), "round {round}");
            assert!(!out.contains(&key_line), "round {round}: key text is left at byte {:?}", out.find(&key_line));
            assert!(!out.contains(&token), "round {round}: the token is left at byte {:?}", out.find(&token));
            for (n, (was, is)) in file.lines().zip(out.lines()).enumerate() {
                assert!(was == is || is.contains("[REDACTED"), "round {round}: line {n} changed, {} bytes to {}", was.len(), is.len());
            }
        }
    }

    #[test]
    fn octobrain_memory_store_and_recall() {
        let db_file = std::env::temp_dir().join(format!("harness_mem_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_file);
        let store = DurableStore::open(&db_file).unwrap();

        store
            .store_memory(
                "architecture",
                "Use HTTP/2 pooled client",
                "Shared OnceLock reqwest client eliminates TLS handshake latency.",
                vec!["performance".into(), "http2".into()],
            )
            .unwrap();

        let hits = store.recall_memories("http2 latency", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Use HTTP/2 pooled client");
        let _ = std::fs::remove_file(&db_file);
    }

    #[test]
    fn herdr_lifecycle_tracks_blocked_and_unseen_done() {
        let db_file = std::env::temp_dir().join(format!("harness_herdr_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_file);
        let store = DurableStore::open(&db_file).unwrap();

        let blocked = store.update_lifecycle(
            "worker-1",
            Some("Refactor Worker"),
            AgentLifecycleState::Blocked,
            "Waiting for shell approval on cargo publish",
            Some("harness/refactor-1".into()),
        );
        assert_eq!(blocked.state, AgentLifecycleState::Blocked);
        assert!(!blocked.unseen_done);

        let done = store.update_lifecycle(
            "worker-1",
            None,
            AgentLifecycleState::Done,
            "All 24 tests passed",
            Some("harness/refactor-1".into()),
        );
        assert_eq!(done.state, AgentLifecycleState::Done);
        assert!(done.unseen_done);
        let _ = std::fs::remove_file(&db_file);
    }
}
