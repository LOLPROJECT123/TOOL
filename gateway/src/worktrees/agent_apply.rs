//! Bringing an agent's changes from its copy (worktree) into the project.
//!
//! The owner reads the changes and applies them with the hash of what was
//! shown. Only working files are written: no commit, no staging, no hook and
//! no setting of git. Everything is checked before anything is written, and one
//! file that cannot be applied means that none is.
//!
//! The changes are those since the commit the copy was made from, new files
//! included. Files git ignores are named and left out. Reading them uses git
//! commands that write nothing, so the copy and its index stay as they are.
//!
//! Stated plainly:
//! - A file the owner changed since the copy was made refuses the whole apply,
//!   also where the two changes would not touch each other.
//! - A file is deleted by its path, after its folders were looked at for links;
//!   another program that swaps a folder for a link in that instant is not
//!   held back. Writes go through the same link-safe opening as the file tools.

use super::agent_lifecycle::{LeaseError, ROOT_DIR};
use crate::db::Database;
use crate::principal::OwnerOnly;
use crate::sandbox::git_guard::{self, NotWritten, Over, Turn};
use crate::sandbox::project_files::{self, Missing, NotOpened};
use axum::{
    extract::{Path as AxPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

pub(crate) const MAX_FILES: usize = 200;
/// Largest file, before and after, and largest total of all of them.
pub(crate) const MAX_FILE_BYTES: u64 = 1024 * 1024;
pub(crate) const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024;
/// Ignored files named in an answer.
const MAX_LEFT_OUT: usize = 50;
/// Lines of one file compared line by line; beyond this the whole middle is
/// shown as taken out and put in.
const MAX_COMPARED: usize = 4_000_000;
/// Longest the git commands of one look at a copy may take together.
const GIT_LIMIT: Duration = Duration::from_secs(60);
/// Most bytes read of one answer of git.
const MAX_GIT_OUTPUT: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Added,
    Changed,
    Deleted,
}

struct Change {
    path: String,
    /// The file as the copy got it; `None` for a new one.
    old: Option<Vec<u8>>,
    /// The file in the copy now; `None` for a deleted one.
    new: Option<Vec<u8>>,
}

impl Change {
    fn kind(&self) -> Kind {
        match (&self.old, &self.new) {
            (None, _) => Kind::Added,
            (_, None) => Kind::Deleted,
            _ => Kind::Changed,
        }
    }

}

/// Whether two files differ only in how their lines end.
fn only_line_ends(one: &Option<Vec<u8>>, other: &Option<Vec<u8>>) -> bool {
    fn plain(bytes: &[u8]) -> Option<String> {
        let text = text_of(bytes)?.replace("\r\n", "\n");
        Some(text.strip_suffix('\n').map(str::to_string).unwrap_or(text))
    }
    match (one, other) {
        (Some(one), Some(other)) => one != other && plain(one).is_some() && plain(one) == plain(other),
        _ => false,
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct FileView {
    pub path: String,
    pub change: Kind,
    /// A changed line holds characters that hide or reorder text.
    pub hidden_characters: bool,
    /// Nothing but the line ends differs.
    pub only_line_ends: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct Refused {
    pub path: String,
    pub reason: String,
}

fn refused(path: &str, reason: impl Into<String>) -> Refused {
    Refused { path: visible(path), reason: reason.into() }
}

/// Whether a character can hide, reorder or break text on a screen.
fn hides(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') || crate::pr_feedback::classify::is_hidden(c)
}

/// `path` with such characters written out, so that it can be shown.
fn visible(path: &str) -> String {
    path.chars().map(|c| if hides(c) { format!("\\u{{{:X}}}", c as u32) } else { c.to_string() }).collect()
}

/// What the owner is shown. `hash` is over everything else in here.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Preview {
    pub task_id: String,
    pub files: Vec<FileView>,
    pub diff: String,
    pub refused: Vec<Refused>,
    /// Files git ignores, which are not applied.
    pub left_out: Vec<String>,
    pub can_apply: bool,
    pub hash: String,
}

const LINK: &str = "it is a link, or a folder on the way to it is one";
const BINARY: &str = "it is not a text file";
const SUBMODULE: &str = "it is a submodule or a repository of its own";
const EXECUTABLE: &str = "it would become executable, which is not applied yet";
const GIT_FOLDER: &str = "it is in a git folder";
const HOOKS_FOLDER: &str = "it is in a folder of git hooks";
const OUTSIDE: &str = "it is outside the project";
const HIDDEN_NAME: &str = "its name holds characters that hide or reorder text";
const ODD_NAME: &str = "its name starts or ends with a space or a quote, or starts with ~";
const WINDOWS_NAME: &str = "this name cannot be used on Windows as it is written";
const SAME_NAME: &str = "another file or folder has the same name on Windows";
const ELSEWHERE: &str = "its path leads somewhere else in the project, for example through a short Windows name";
const TOO_LARGE: &str = "it is larger than 1 MiB";
const UNREADABLE: &str = "it could not be read";
const NOT_ORDINARY: &str = "it is not an ordinary file";
const OWNER_CHANGED: &str = "you changed it since the copy was made";
const LINE_ENDS: &str = "your file differs from the one the copy started with only in how its lines end";
const OLD_GIT: &str = "your file does not match the start of the copy; .gitattributes changed in the copy, and this git is older than 2.41, which reads those and not the starting commit's";
const PARTLY: &str = "It may have been left partly written by an apply that was stopped.";

/// Whether `now` is what a stopped write of `new` leaves behind: nothing, or
/// its beginning.
fn partly_written(now: &Option<Vec<u8>>, new: &Option<Vec<u8>>) -> bool {
    matches!((now, new), (Some(now), Some(new)) if new.starts_with(now))
}

/// What to say about such a file. git has only what was in the starting commit.
fn partly_reason(old: &Option<Vec<u8>>, base: &str) -> String {
    match old {
        Some(_) => format!("{PARTLY} Restore it with git from commit {base}, then apply again."),
        None => format!("{PARTLY} It was not in commit {base}: delete it, then apply again."),
    }
}

/// Whether a path, `/` between its names, may be applied at all.
fn path_refusal(path: &str, hooks: &[String]) -> Option<&'static str> {
    let names: Vec<&str> = path.split('/').collect();
    if names.iter().any(|n| matches!(*n, "" | "." | "..")) || names[0].eq_ignore_ascii_case(ROOT_DIR) {
        return Some(OUTSIDE);
    }
    if names.iter().any(|n| git_guard::is_git_name(n)) {
        return Some(GIT_FOLDER);
    }
    if path.chars().any(hides) {
        return Some(HIDDEN_NAME);
    }
    let lower = path.to_lowercase();
    let under = |folder: &String| folder.is_empty() || lower == *folder || lower.starts_with(&format!("{folder}/"));
    if names.iter().any(|n| n.eq_ignore_ascii_case(".husky") || n.eq_ignore_ascii_case(".githooks")) || hooks.iter().any(under) {
        return Some(HOOKS_FOLDER);
    }
    if names.iter().any(|n| n.eq_ignore_ascii_case(".gitmodules")) {
        return Some(SUBMODULE);
    }
    if names.iter().any(|n| !windows_name(n)) {
        return Some(WINDOWS_NAME);
    }
    // The opening of files reads these as something else.
    if path != path.trim().trim_matches('"').trim_matches('\'') || path.starts_with('~') {
        return Some(ODD_NAME);
    }
    None
}

/// Whether Windows keeps a file of this name under this name.
fn windows_name(name: &str) -> bool {
    if name.ends_with(['.', ' ']) || name.chars().any(|c| c.is_control() || "<>:\"|?*\\".contains(c)) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|d| d.len() == 1 && d.chars().all(|c| ('1'..='9').contains(&c)));
    !(matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT"))
}

/// Of `changed`, those whose path or a folder of it differs only in case from
/// another path in `all`.
fn same_names<'a>(all: impl Iterator<Item = &'a str>, changed: &[&'a str]) -> Vec<&'a str> {
    let mut spellings: HashMap<String, &str> = HashMap::new();
    let mut twice: Vec<String> = Vec::new();
    for path in all {
        let ends = path.match_indices('/').map(|(i, _)| i).chain(std::iter::once(path.len()));
        for end in ends {
            let part = &path[..end];
            let lower = part.to_lowercase();
            if *spellings.entry(lower.clone()).or_insert(part) != part {
                twice.push(lower);
            }
        }
    }
    changed
        .iter()
        .copied()
        .filter(|path| {
            let lower = path.to_lowercase();
            twice.iter().any(|t| lower == *t || lower.starts_with(&format!("{t}/")))
        })
        .collect()
}

/// Whether `path` below `root`, or a folder on the way, is a link. A name that
/// is not there is not one.
fn link_on_way(root: &Path, path: &str) -> std::io::Result<bool> {
    let mut at = root.to_path_buf();
    for name in path.split('/') {
        at.push(name);
        match std::fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() => return Ok(true),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

/// One spelling of a whole path, for comparing two of them.
fn exact(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text).trim_end_matches('/');
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text.to_string()
    }
}

/// Whether `real`, a path as the system names it, is `path` below `root`.
fn is_at(real: &Path, root: &Path, path: &str) -> bool {
    std::fs::canonicalize(root).is_ok_and(|root| exact(real) == exact(&root.join(path)))
}

/// Whether the part of `path` that is there is really somewhere else.
fn named_elsewhere(root: &Path, path: &str) -> bool {
    let mut part = path;
    loop {
        match std::fs::canonicalize(root.join(part)) {
            Ok(real) => return !is_at(&real, root, part),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => match part.rsplit_once('/') {
                Some((above, _)) => part = above,
                None => return false,
            },
            Err(_) => return true,
        }
    }
}

/// Why a file was not read.
#[derive(Debug, PartialEq, Eq)]
enum Unfit {
    Gone,
    Folder,
    Link,
    NotOrdinary,
    Large,
    Unread,
}

/// The bytes of the ordinary file `path` below `root`, and whether it is
/// executable. Size, kind and mode are those of the handle that is read.
fn read_ordinary(root: &Path, path: &str) -> Result<(Vec<u8>, bool), Unfit> {
    match std::fs::symlink_metadata(root.join(path)) {
        Ok(m) if m.is_file() => {}
        Ok(m) if m.is_dir() => return Err(Unfit::Folder),
        Ok(m) if m.file_type().is_symlink() => return Err(Unfit::Link),
        Ok(_) => return Err(Unfit::NotOrdinary),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Err(Unfit::Gone),
        Err(_) => return Err(Unfit::Unread),
    }
    #[cfg(test)]
    before_read(root, path);
    // Never waits for a pipe or a device.
    let (file, real) = project_files::open_to_read(root, path).map_err(|e| match e {
        NotOpened::Refused(_) => Unfit::Link,
        NotOpened::Failed(_) => Unfit::Unread,
    })?;
    if !is_at(&real, root, path) {
        return Err(Unfit::Link);
    }
    let about = file.metadata().map_err(|_| Unfit::Unread)?;
    if !about.is_file() {
        return Err(Unfit::NotOrdinary);
    }
    if about.len() > MAX_FILE_BYTES {
        return Err(Unfit::Large);
    }
    #[cfg(unix)]
    let executable = std::os::unix::fs::PermissionsExt::mode(&about.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let executable = false;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).map_err(|_| Unfit::Unread)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(Unfit::Large);
    }
    Ok((bytes, executable))
}

/// The text of one file's changes, in the form of `git diff`, and whether a
/// changed line holds characters that hide or reorder text.
fn file_diff(path: &str, old: Option<&str>, new: Option<&str>) -> (String, bool) {
    let mut out = format!("diff --git a/{path} b/{path}\n");
    if old.is_none() {
        out.push_str("new file\n");
    }
    if new.is_none() {
        out.push_str("deleted file\n");
    }
    out.push_str(&match old {
        Some(_) => format!("--- a/{path}\n"),
        None => "--- /dev/null\n".into(),
    });
    out.push_str(&match new {
        Some(_) => format!("+++ b/{path}\n"),
        None => "+++ /dev/null\n".into(),
    });
    let a: Vec<&str> = old.unwrap_or("").split_inclusive('\n').collect();
    let b: Vec<&str> = new.unwrap_or("").split_inclusive('\n').collect();
    let lines = compare(&a, &b);
    let hidden = lines.iter().filter(|l| l.0 != ' ').any(|(_, line)| {
        let line = match line.strip_suffix('\n') {
            Some(line) => line.strip_suffix('\r').unwrap_or(line),
            None => line,
        };
        line.chars().any(|c| c != '\t' && hides(c))
    });
    let marked: Vec<usize> = (0..lines.len()).filter(|i| lines[*i].0 != ' ').collect();
    let mut next = 0;
    while next < marked.len() {
        let mut last = next;
        while last + 1 < marked.len() && marked[last + 1] - marked[last] <= 7 {
            last += 1;
        }
        let from = marked[next].saturating_sub(3);
        let to = (marked[last] + 4).min(lines.len());
        let before = |sign: char| lines[..from].iter().filter(|l| l.0 != sign).count();
        let within = |sign: char| lines[from..to].iter().filter(|l| l.0 != sign).count();
        let (old_count, new_count) = (within('+'), within('-'));
        let start = |skipped: usize, count: usize| if count == 0 { skipped } else { skipped + 1 };
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            start(before('+'), old_count),
            old_count,
            start(before('-'), new_count),
            new_count
        ));
        for (sign, line) in &lines[from..to] {
            out.push(*sign);
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
        next = last + 1;
    }
    (out, hidden)
}

/// Every line of both, marked ' ' (in both), '-' (old only) or '+' (new only).
fn compare<'a>(a: &[&'a str], b: &[&'a str]) -> Vec<(char, &'a str)> {
    let start = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (old, new) = (&a[start..a.len() - end], &b[start..b.len() - end]);
    let mut lines: Vec<(char, &str)> = a[..start].iter().map(|l| (' ', *l)).collect();
    if old.len().saturating_mul(new.len()) <= MAX_COMPARED {
        // Length of the longest common run of lines from (i, j) to the ends.
        let width = new.len() + 1;
        let mut common = vec![0u32; (old.len() + 1) * width];
        for i in (0..old.len()).rev() {
            for j in (0..new.len()).rev() {
                common[i * width + j] = if old[i] == new[j] {
                    common[(i + 1) * width + j + 1] + 1
                } else {
                    common[(i + 1) * width + j].max(common[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < old.len() || j < new.len() {
            if i < old.len() && j < new.len() && old[i] == new[j] {
                lines.push((' ', old[i]));
                i += 1;
                j += 1;
            } else if i < old.len() && (j == new.len() || common[(i + 1) * width + j] >= common[i * width + j + 1]) {
                lines.push(('-', old[i]));
                i += 1;
            } else {
                lines.push(('+', new[j]));
                j += 1;
            }
        }
    } else {
        lines.extend(old.iter().map(|l| ('-', *l)));
        lines.extend(new.iter().map(|l| ('+', *l)));
    }
    lines.extend(a[a.len() - end..].iter().map(|l| (' ', *l)));
    lines
}

fn text_of(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes).ok().filter(|t| !t.contains('\0'))
}

/// The folders of the project that git takes hooks from, as any of the
/// settings in force there names them (system, the user's, the repository's,
/// the worktree's and included files): lower case, `/` between names, "" for
/// the project itself. More than the one git uses is on the safe side.
fn hooks_folders(ws: &Path, until: Instant) -> Result<Vec<String>, LeaseError> {
    let unread = |e: String| LeaseError::Conflict(format!("Where git takes its hooks from could not be read: {e}"));
    let repo = super::folder_git_at(ws).map_err(|e| unread(e.to_string()))?;
    // Reading settings starts no program, so the user's own are read too.
    let mut cmd = crate::sandbox::scrubbed_host_command("git");
    cmd.arg("--no-pager");
    repo.push_location(&mut cmd);
    cmd.args(["config", "--includes", "--null", "--path", "--get-all", "core.hooksPath"]);
    let out = run_until(cmd, until)
        .map_err(|e| unread(format!("git could not be run: {e}")))?
        .ok_or_else(|| unread("git took too long".into()))?;
    // 1: no such setting.
    if !matches!(out.status.code(), Some(0 | 1)) {
        return Err(unread(String::from_utf8_lossy(&out.stderr).trim().to_string()));
    }
    let named = String::from_utf8_lossy(&out.stdout).into_owned();
    let root = slashed(ws);
    let canon_root = std::fs::canonicalize(ws).map(|p| slashed(&p)).unwrap_or_else(|_| root.clone());
    let below = |folder: &str, root: &str| match folder.strip_prefix(root) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => Some(rest.to_string()),
        _ => None,
    };
    let mut folders = Vec::new();
    for value in named.split('\0').filter(|v| !v.is_empty()) {
        let text = slashed(Path::new(value));
        let mut inside: Vec<String> = Vec::new();
        if Path::new(value).is_absolute() {
            inside.extend(below(&text, &root));
        } else {
            inside.push(text);
        }
        // Under its long name too, when it is there.
        if let Ok(real) = std::fs::canonicalize(ws.join(value)) {
            inside.extend(below(&slashed(&real), &canon_root));
        }
        for folder in inside {
            let mut names = Vec::new();
            for name in folder.split('/') {
                match name {
                    "" | "." => {}
                    ".." => {
                        names.pop();
                    }
                    other => names.push(other),
                }
            }
            folders.push(names.join("/"));
        }
    }
    Ok(folders)
}

/// Lower case, `/` between names, without a trailing one.
fn slashed(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/").to_lowercase();
    text.strip_prefix("//?/").unwrap_or(&text).trim_end_matches('/').to_string()
}

/// The commit the copy of `task_id` was made from.
fn base_of(db: &Database, task_id: &str) -> Result<String, LeaseError> {
    let row = db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT base_commit FROM agent_worktrees WHERE task_id = ?1 AND removed_at IS NULL",
            params![task_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?)
    })?;
    let base = row.ok_or_else(|| LeaseError::NotFound("No agent worktree has this task id.".into()))?;
    base.filter(|b| b.len() >= 40 && b.chars().all(|c| c.is_ascii_hexdigit())).ok_or_else(|| {
        LeaseError::Conflict("Where this copy started is not recorded, so its changes cannot be applied. Make a new copy for the agent.".into())
    })
}

/// Run `cmd`, stopped when `until` passes (`None`). An answer larger than is
/// read is an error.
fn run_until(mut cmd: Command, until: Instant) -> std::io::Result<Option<Output>> {
    /// What was read, and whether there was more.
    type Drained = std::thread::JoinHandle<std::io::Result<(Vec<u8>, bool)>>;
    fn drain(from: Option<impl Read + Send + 'static>, most: u64) -> Drained {
        std::thread::spawn(move || {
            let mut all = Vec::new();
            let mut more = false;
            if let Some(mut from) = from {
                (&mut from).take(most).read_to_end(&mut all)?;
                // The rest is thrown away, so that git is not left waiting.
                more = std::io::copy(&mut from, &mut std::io::sink())? > 0;
            }
            Ok((all, more))
        })
    }
    let most = output_limit();
    if Instant::now() >= until {
        return Ok(None);
    }
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (out, err) = (drain(child.stdout.take(), most), drain(child.stderr.take(), most));
    let mut wait = Duration::from_millis(1);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(wait);
        wait = (wait * 2).min(Duration::from_millis(20));
    };
    let lost = |_| std::io::Error::other("its output could not be read");
    let (stdout, out_more) = out.join().map_err(lost)??;
    let (stderr, err_more) = err.join().map_err(lost)??;
    if out_more || err_more {
        return Err(std::io::Error::other("its answer is larger than TOOL reads"));
    }
    Ok(Some(Output { status, stdout, stderr }))
}

fn output_limit() -> u64 {
    #[cfg(test)]
    if let Some(limit) = OUTPUT.get() {
        return limit;
    }
    MAX_GIT_OUTPUT
}

fn git_limit() -> Duration {
    #[cfg(test)]
    if let Some(limit) = LIMIT.get() {
        return limit;
    }
    GIT_LIMIT
}

struct Collected {
    preview: Preview,
    changes: Vec<Change>,
    /// The commit the copy was made from.
    base: String,
    /// The start was read with other attributes than the starting commit's: an
    /// older git, and a `.gitattributes` that differs in the copy.
    other_attributes: bool,
}

fn parts(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output.split(|b| *b == 0).filter(|p| !p.is_empty())
}

/// The changes of the copy. Writes nothing.
fn collect(db: &Database, ws: &Path, task_id: &str) -> Result<Collected, LeaseError> {
    let base = base_of(db, task_id)?;
    let copy = ws.join(ROOT_DIR).join(task_id);
    let failed = |what: String| LeaseError::Conflict(format!("The copy's changes could not be read: {what}"));
    let at = super::worktree_git_at(ws, &copy).map_err(|e| failed(e.to_string()))?;
    let filters = super::FilterList::default();
    let until = Instant::now() + git_limit();
    let run = |args: &[&str]| -> Result<Output, LeaseError> {
        let mut cmd = super::hardened_git_listed(&at, &filters).map_err(|e| failed(e.to_string()))?;
        cmd.args(args);
        run_until(cmd, until)
            .map_err(|e| failed(format!("git could not be run: {e}")))?
            .ok_or_else(|| failed("git took too long".into()))
    };
    let refused_by_git =
        |args: &[&str], out: &Output| failed(format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    let git = |args: &[&str]| -> Result<Vec<u8>, LeaseError> {
        let out = run(args)?;
        if !out.status.success() {
            return Err(refused_by_git(args, &out));
        }
        Ok(out.stdout)
    };
    let hooks = hooks_folders(ws, until)?;

    // The files the copy started with: path -> (mode, size).
    let mut started: BTreeMap<Vec<u8>, (String, u64)> = BTreeMap::new();
    for entry in parts(&git(&["ls-tree", "-r", "-z", "-l", "--full-tree", &base])?) {
        let tab = entry.iter().position(|b| *b == b'\t').ok_or_else(|| failed("git ls-tree".into()))?;
        let about = String::from_utf8_lossy(&entry[..tab]);
        let mut about = about.split_whitespace();
        let mode = about.next().unwrap_or("").to_string();
        let size = about.nth(2).and_then(|s| s.parse().ok()).unwrap_or(0);
        started.insert(entry[tab + 1..].to_vec(), (mode, size));
    }
    // What may differ: path -> the mode git sees now ("" for a new file it does not track).
    let mut candidates: BTreeMap<Vec<u8>, String> = BTreeMap::new();
    let tracked = git(&["diff-index", "-z", "--no-renames", "--ignore-submodules=all", &base, "--"])?;
    let mut records = parts(&tracked);
    while let Some(about) = records.next() {
        let path = records.next().ok_or_else(|| failed("git diff-index".into()))?;
        let mode = String::from_utf8_lossy(about).split_whitespace().nth(1).unwrap_or("").to_string();
        candidates.insert(path.to_vec(), mode);
    }
    for path in parts(&git(&["ls-files", "-z", "--others", "--exclude-standard"])?) {
        candidates.insert(path.to_vec(), String::new());
    }
    let ignored = git(&["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"])?;
    let mut left_out: Vec<String> = parts(&ignored).map(|p| visible(&String::from_utf8_lossy(p))).collect();
    if left_out.len() > MAX_LEFT_OUT {
        let more = left_out.len() - MAX_LEFT_OUT;
        left_out.truncate(MAX_LEFT_OUT);
        left_out.push(format!("and {more} more"));
    }
    let attributes_changed = candidates.keys().any(|p| p.rsplit(|b| *b == b'/').next() == Some(b".gitattributes".as_slice()));
    // git 2.41 and later read the attributes of a commit; older ones only
    // those of the copy as it is now.
    let attributes = format!("--attr-source={base}");
    let probe = [attributes.as_str(), "rev-parse", "--verify", "--quiet", &base];
    let out = run(&probe)?;
    let from_base = match out.status.code() {
        Some(0) => true,
        // git's answer to an option it does not know.
        Some(129) => false,
        _ => return Err(refused_by_git(&probe, &out)),
    };
    #[cfg(test)]
    let from_base = from_base && !OLDER_GIT.get();

    let mut no: Vec<Refused> = Vec::new();
    // A submodule's folder is empty in a copy; anything in it is a change.
    for (path, _) in started.iter().filter(|(_, (mode, _))| mode == "160000") {
        let shown = String::from_utf8_lossy(path);
        let folder = copy.join(shown.as_ref());
        let empty = !link_on_way(&copy, &shown).unwrap_or(true)
            && std::fs::read_dir(&folder).map(|mut d| d.next().is_none()).unwrap_or(false);
        if !empty {
            no.push(refused(&shown, SUBMODULE));
        }
    }

    let mut changes: Vec<Change> = Vec::new();
    let mut total = 0u64;
    for (bytes, mode_now) in &candidates {
        let Ok(path) = std::str::from_utf8(bytes) else {
            no.push(refused(&String::from_utf8_lossy(bytes), "its name is not readable text"));
            continue;
        };
        let before = started.get(bytes);
        let mode_before = before.map_or("", |(mode, _)| mode.as_str());
        if mode_before == "160000" {
            continue;
        }
        if mode_now == "160000" || path.ends_with('/') {
            no.push(refused(path, SUBMODULE));
            continue;
        }
        if let Some(why) = path_refusal(path, &hooks) {
            no.push(refused(path, why));
            continue;
        }
        if mode_before == "120000" || mode_now == "120000" || link_on_way(&copy, path).unwrap_or(true) {
            no.push(refused(path, LINK));
            continue;
        }
        let new = match read_ordinary(&copy, path) {
            Ok((now, executable)) => {
                // Windows has no such bit: there, what git recorded counts.
                if (executable || (cfg!(not(unix)) && mode_now == "100755")) && mode_before != "100755" {
                    no.push(refused(path, EXECUTABLE));
                    continue;
                }
                Some(now)
            }
            Err(Unfit::Gone) => None,
            // A folder where a file was: the file is gone, its files are listed by themselves.
            Err(Unfit::Folder) if before.is_some() => None,
            Err(unfit) => {
                let why = match unfit {
                    Unfit::Link => LINK,
                    Unfit::Large => TOO_LARGE,
                    Unfit::Unread => UNREADABLE,
                    _ => NOT_ORDINARY,
                };
                no.push(refused(path, why));
                continue;
            }
        };
        let old = match before {
            Some((_, size)) if *size > MAX_FILE_BYTES => {
                no.push(refused(path, TOO_LARGE));
                continue;
            }
            // As the copy's checkout wrote it: with the same line endings.
            Some(_) => {
                let file = format!("{base}:{path}");
                let mut args = vec!["cat-file", "--filters", &file];
                if from_base {
                    args.insert(0, &attributes);
                }
                Some(git(&args)?)
            }
            None => None,
        };
        if old == new {
            continue;
        }
        // Other line ends can make the file that was checked out larger.
        if old.as_ref().is_some_and(|old| old.len() as u64 > MAX_FILE_BYTES) {
            no.push(refused(path, TOO_LARGE));
            continue;
        }
        if old.iter().chain(&new).any(|b| text_of(b).is_none()) {
            no.push(refused(path, BINARY));
            continue;
        }
        total += old.iter().chain(&new).map(|b| b.len() as u64).sum::<u64>();
        if changes.len() == MAX_FILES || total > MAX_TOTAL_BYTES {
            no.push(refused(path, "there are too many changes to apply at once (200 files or 4 MiB)"));
            break;
        }
        changes.push(Change { path: path.to_string(), old, new });
    }

    // Names that are one name on Windows, among the files as they would be.
    let kept = started.keys().filter_map(|p| std::str::from_utf8(p).ok());
    let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
    let clashing: Vec<String> = same_names(kept.chain(paths.iter().copied()), &paths).into_iter().map(String::from).collect();
    no.extend(clashing.iter().map(|p| refused(p, SAME_NAME)));
    changes.retain(|c| !clashing.contains(&c.path));
    no.sort_by(|a, b| a.path.cmp(&b.path));

    let mut files = Vec::new();
    let mut diff = String::new();
    for c in &changes {
        let (text, hidden_characters) = file_diff(&c.path, c.old.as_deref().and_then(text_of), c.new.as_deref().and_then(text_of));
        diff.push_str(&text);
        files.push(FileView { path: c.path.clone(), change: c.kind(), hidden_characters, only_line_ends: only_line_ends(&c.old, &c.new) });
    }
    let shown = json!([task_id, files, diff, no, left_out]).to_string();
    let preview = Preview {
        task_id: task_id.to_string(),
        can_apply: no.is_empty() && !changes.is_empty(),
        hash: sha256(shown.as_bytes()),
        files,
        diff,
        refused: no,
        left_out,
    };
    Ok(Collected { preview, changes, base, other_attributes: !from_base && attributes_changed })
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// The changes of the copy of `task_id`, for the owner to read.
pub(crate) fn preview(db: &Database, ws: &Path, task_id: &str) -> Result<Preview, LeaseError> {
    collect(db, ws, task_id).map(|c| c.preview)
}

/// A file of the project that was not left as it was found.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct Left {
    pub path: String,
    pub state: &'static str,
}

#[derive(Debug)]
pub(crate) enum Outcome {
    Applied(Vec<FileView>),
    /// The changes are not the ones the hash stands for.
    Different(Preview),
    /// Nothing was written.
    Refused(Vec<Refused>),
    /// Writing failed. `left` is empty when everything is as it was.
    Failed { path: String, why: String, left: Vec<Left> },
}

/// A file as it is in the project: `None` when nothing is there.
fn read_project_file(ws: &Path, path: &str) -> Result<Option<Vec<u8>>, &'static str> {
    match read_ordinary(ws, path) {
        Ok((bytes, _)) => Ok(Some(bytes)),
        Err(Unfit::Gone) => Ok(None),
        Err(Unfit::Large) => Err(OWNER_CHANGED),
        Err(Unfit::Folder | Unfit::NotOrdinary) => Err("a folder or something else is in its place"),
        Err(Unfit::Link) => Err(LINK),
        Err(Unfit::Unread) => Err(UNREADABLE),
    }
}

/// Whether a name on the way to `path` is there under another spelling.
fn spelled_differently(ws: &Path, path: &str) -> std::io::Result<bool> {
    let mut at = ws.to_path_buf();
    for name in path.split('/') {
        let entries = match std::fs::read_dir(&at) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let lower = name.to_lowercase();
        let mut exact = false;
        let mut other = false;
        for entry in entries {
            let found = entry?.file_name().to_string_lossy().into_owned();
            exact |= found == name;
            other |= found != name && found.to_lowercase() == lower;
        }
        if !exact {
            return Ok(other);
        }
        at.push(name);
    }
    Ok(false)
}

/// Folders on the way to `path` that are not there yet, outermost first.
fn missing_folders(ws: &Path, path: &str) -> Vec<PathBuf> {
    let mut at = ws.to_path_buf();
    let names: Vec<&str> = path.split('/').collect();
    let mut missing = Vec::new();
    for name in &names[..names.len() - 1] {
        at.push(name);
        if std::fs::symlink_metadata(&at).is_err() {
            missing.push(at.clone());
        }
    }
    missing
}

#[cfg(test)]
type BeforeRead = Box<dyn FnMut(&Path, &str)>;

#[cfg(test)]
thread_local! {
    /// The writes and deletions of this thread that fail, counted from 1; a
    /// failing write leaves half of its bytes behind, as a full disk would.
    static FAIL: std::cell::RefCell<(usize, Vec<usize>)> = const { std::cell::RefCell::new((0, Vec::new())) };
    /// Run between the look at a file and its opening.
    static BEFORE_READ: std::cell::RefCell<Option<BeforeRead>> = const { std::cell::RefCell::new(None) };
    /// Another time limit for git.
    static LIMIT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    /// Another limit for what is read of git's answer.
    static OUTPUT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// Read as with a git that cannot take a commit's attributes.
    static OLDER_GIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn injected() -> bool {
    FAIL.with(|f| {
        let mut f = f.borrow_mut();
        f.0 += 1;
        f.1.contains(&f.0)
    })
}

#[cfg(test)]
fn before_read(root: &Path, path: &str) {
    BEFORE_READ.with(|hook| {
        if let Some(run) = hook.borrow_mut().as_mut() {
            run(root, path)
        }
    })
}

/// Make the file at `path` hold `new`, or be gone. It must hold `before` now
/// (`Over::Any` otherwise, for putting back). `Err((why, touched))`: `touched`
/// when the file may no longer be what it was.
fn set_file(turn: &Turn, ws: &Path, path: &str, new: Option<&[u8]>, over: Over) -> Result<(), (String, bool)> {
    let allowed = |real: &Path| git_guard::check_write(path, real);
    let missing = if new.is_some() { Missing::MakeFolders } else { Missing::Leave };
    let place = match project_files::place(ws, path, missing, &allowed) {
        Ok(place) => place,
        Err(NotOpened::Refused(why)) => return Err((why.to_string(), false)),
        Err(NotOpened::Failed(e)) => return Err((e.to_string(), false)),
    };
    // The path that was opened is the whole one that was asked for.
    if !is_at(&place.real, ws, path) {
        return Err((ELSEWHERE.into(), false));
    }
    #[cfg(test)]
    if injected() {
        if let Some(bytes) = new {
            let _ = git_guard::write_file(turn, &place, &bytes[..bytes.len() / 2], &over);
        }
        return Err(("there is no space left (a test's failure)".into(), new.is_some()));
    }
    match new {
        Some(bytes) => git_guard::write_file(turn, &place, bytes, &over).map_err(|e| {
            let touched = matches!(e, NotWritten::Io(_));
            (e.to_string(), touched)
        }),
        None => std::fs::remove_file(&place.real).map_err(|e| (e.to_string(), false)),
    }
}

/// Give the file at `path` these permissions, through its opened handle.
fn give_permissions(ws: &Path, path: &str, permissions: std::fs::Permissions) -> bool {
    let allowed = |real: &Path| git_guard::check_write(path, real);
    let Ok(place) = project_files::place(ws, path, Missing::Leave, &allowed) else { return false };
    is_at(&place.real, ws, path) && place.open_existing(false, true).and_then(|file| file.set_permissions(permissions)).is_ok()
}

/// What an audit row says about a set of files: numbers only.
fn numbers(kinds: impl Iterator<Item = Kind> + Clone) -> String {
    let count = |kind: Kind| kinds.clone().filter(|k| *k == kind).count();
    format!("added={} changed={} deleted={}", count(Kind::Added), count(Kind::Changed), count(Kind::Deleted))
}

fn record(db: &Database, actor: &str, action: &str, text: &str, outcome: &str) -> anyhow::Result<()> {
    db.record_audit("worktrees", actor, action, text, "host", None, Some(actor), outcome, "").map(|_| ())
}

/// Apply the changes of the copy of `task_id`, if they are still the ones
/// `hash` stands for.
pub(crate) fn apply(db: &Database, ws: &Path, task_id: &str, hash: &str, actor: &str) -> Result<Outcome, LeaseError> {
    // Everything is read before the turn is taken: other writers do not wait
    // for git.
    let Collected { preview, changes, base, other_attributes } = collect(db, ws, task_id)?;
    if preview.hash != hash {
        return Ok(Outcome::Different(preview));
    }
    if !preview.refused.is_empty() {
        return Ok(Outcome::Refused(preview.refused));
    }
    // Why a file of the project may not be the one the copy started with.
    let mismatch = |now: &Option<Vec<u8>>, change: &Change| -> String {
        if partly_written(now, &change.new) {
            return partly_reason(&change.old, &base);
        }
        let why = if other_attributes {
            OLD_GIT
        } else if only_line_ends(now, &change.old) {
            LINE_ENDS
        } else {
            OWNER_CHANGED
        };
        // Named always: a file that a stopped apply lost or cut short while
        // putting it back looks no different from one the owner changed.
        format!("{why} (the copy started from commit {base})")
    };

    // One writer at a time, from the look at the files to the last write.
    let turn = git_guard::turn();
    // Every file is looked at before any is written.
    let mut no = Vec::new();
    let mut todo: Vec<&Change> = Vec::new();
    for change in &changes {
        let path = change.path.as_str();
        let file = ws.join(path);
        if link_on_way(ws, path).unwrap_or(true) {
            no.push(refused(path, LINK));
        } else if spelled_differently(ws, path).unwrap_or(true) {
            no.push(refused(path, SAME_NAME));
        } else if named_elsewhere(ws, path) {
            no.push(refused(path, ELSEWHERE));
        } else if let Err(why) = git_guard::check_write(path, &file) {
            no.push(refused(path, why));
        } else if file.ancestors().skip(1).take_while(|a| *a != ws).any(|a| a.is_file()) {
            no.push(refused(path, "a file is where one of its folders would be"));
        } else {
            match read_project_file(ws, path) {
                // Already as the copy has it.
                Ok(now) if now == change.new => {}
                Ok(now) if now == change.old => todo.push(change),
                Ok(now) => no.push(refused(path, mismatch(&now, change))),
                Err(why) => no.push(refused(path, why)),
            }
        }
    }
    if !no.is_empty() {
        return Ok(Outcome::Refused(no));
    }

    // Written down before the first write: without that, nothing is written.
    let about = format!("task={task_id} {}", numbers(todo.iter().map(|c| c.kind())));
    record(db, actor, "worktree_apply_start", &about, "started")?;

    // Deletions first.
    todo.sort_by_key(|c| c.new.is_some());
    let mut done: Vec<&Change> = Vec::new();
    let mut made: Vec<PathBuf> = Vec::new();
    let mut modes: HashMap<&str, std::fs::Permissions> = HashMap::new();
    for change in todo {
        made.extend(missing_folders(ws, &change.path));
        let over = match &change.old {
            Some(old) => Over::Only(sha256(old)),
            None => Over::OnlyNew,
        };
        if change.new.is_none() {
            if let Ok(about) = std::fs::symlink_metadata(ws.join(&change.path)) {
                modes.insert(change.path.as_str(), about.permissions());
            }
        }
        match set_file(&turn, ws, &change.path, change.new.as_deref(), over) {
            Ok(()) => done.push(change),
            Err((why, touched)) => {
                if touched {
                    done.push(change);
                }
                let left = put_back(&turn, ws, &done, &made, &modes);
                return Ok(Outcome::Failed { path: change.path.clone(), why, left });
            }
        }
    }
    Ok(Outcome::Applied(preview.files))
}

/// Undo `done`, newest first, and say which files could not be put back.
fn put_back(turn: &Turn, ws: &Path, done: &[&Change], made: &[PathBuf], modes: &HashMap<&str, std::fs::Permissions>) -> Vec<Left> {
    let mut left = Vec::new();
    for change in done.iter().rev() {
        let path = change.path.as_str();
        if read_project_file(ws, path).is_ok_and(|now| now == change.old) {
            continue;
        }
        let _ = set_file(turn, ws, path, change.old.as_deref(), Over::Any);
        let state = match read_project_file(ws, path) {
            Ok(now) if now == change.old => match modes.get(path) {
                Some(mode) if !give_permissions(ws, path, mode.clone()) => "is back, without the permissions it had",
                _ => continue,
            },
            Ok(now) if now == change.new && now.is_some() => "has the agent's new content",
            Ok(None) => "is missing",
            Ok(Some(_)) => "is partly written",
            Err(_) => "could not be read",
        };
        left.push(Left { path: change.path.clone(), state });
    }
    // Only empty folders go.
    for folder in made.iter().rev() {
        let _ = std::fs::remove_dir(folder);
    }
    left
}

/// `apply`, with its end written to the audit log too: numbers only.
pub(crate) fn apply_and_record(db: &Database, ws: &Path, task_id: &str, hash: &str, actor: &str) -> Result<Outcome, LeaseError> {
    let result = apply(db, ws, task_id, hash, actor);
    let (outcome, about) = match &result {
        Ok(Outcome::Applied(files)) => ("ok", numbers(files.iter().map(|f| f.change))),
        Ok(Outcome::Different(now)) => ("refused", format!("changed since shown, files={}", now.files.len())),
        Ok(Outcome::Refused(no)) => ("refused", format!("refused={}", no.len())),
        Ok(Outcome::Failed { left, .. }) => ("error", format!("write failed, not_put_back={}", left.len())),
        Err(_) => ("error", "nothing was applied".to_string()),
    };
    // An id that names no copy is not written down.
    let task = if matches!(result, Err(LeaseError::NotFound(_))) { "unknown" } else { task_id };
    if let Err(e) = record(db, actor, "worktree_apply", &format!("task={task} {about}"), outcome) {
        tracing::warn!("The apply could not be written to the audit log: {e}");
    }
    result
}

// ---------------------------------------------------------------------------
// Routes, in `agent_lifecycle::routes()`. Owner only.
// ---------------------------------------------------------------------------

pub(super) async fn changes_handler(_o: OwnerOnly, State(state): State<crate::api::AppState>, AxPath(task_id): AxPath<String>) -> Response {
    let ws = state.config.data_dir.join("workspace");
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || preview(&db, &ws, &task_id)).await {
        Ok(Ok(preview)) => Json(preview).into_response(),
        Ok(Err(e)) => e.into_response(),
        Err(e) => crate::principal::json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApplyReq {
    hash: String,
}

pub(super) async fn apply_handler(
    _o: OwnerOnly,
    State(state): State<crate::api::AppState>,
    AxPath(task_id): AxPath<String>,
    Json(req): Json<ApplyReq>,
) -> Response {
    let ws = state.config.data_dir.join("workspace");
    let db = state.db.clone();
    let task = task_id.clone();
    let result = tokio::task::spawn_blocking(move || apply_and_record(&db, &ws, &task, &req.hash, "owner")).await;
    let answer = |status: StatusCode, body: serde_json::Value| (status, Json(body)).into_response();
    match result {
        Ok(Ok(Outcome::Applied(files))) => answer(
            StatusCode::OK,
            json!({ "applied": files, "note": "Your files were changed. Nothing was committed or staged." }),
        ),
        Ok(Ok(Outcome::Different(now))) => answer(
            StatusCode::CONFLICT,
            json!({ "error": "The changes are not the ones you were shown, so nothing was applied. Read them again.", "changes": now }),
        ),
        Ok(Ok(Outcome::Refused(no))) => answer(
            StatusCode::CONFLICT,
            json!({ "error": "Nothing was applied, because some files cannot be.", "refused": no }),
        ),
        Ok(Ok(Outcome::Failed { path, why, left })) => {
            let state = if left.is_empty() {
                "Your files are as they were before.".to_string()
            } else {
                let each: Vec<String> = left.iter().map(|l| format!("{} {}", l.path, l.state)).collect();
                format!("These could not be put back: {}. All other files are as they were.", each.join("; "))
            };
            answer(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "error": format!("Writing {path} failed: {why}. {state}"), "not_put_back": left }),
            )
        }
        Ok(Err(e)) => e.into_response(),
        Err(e) => crate::principal::json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[cfg(test)]
mod tests;
