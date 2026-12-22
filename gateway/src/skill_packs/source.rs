//! Reading a skill folder out of a local git repository at an exact commit.
//!
//! Only git objects are read, never the working tree, and the folders are
//! walked here level by level with fixed limits, so uncommitted edits are
//! ignored and a small repository cannot make git list millions of paths.
//!
//! Every object used (the commit, each folder, each file) is hashed again
//! with `git hash-object` and must match the id that named it. The pin is
//! therefore as strong as git's own object hash (SHA-1 with collision
//! detection for most repositories, SHA-256 for repositories that use it).
//! Replace refs are ignored.

use super::scan::is_hidden_char;
use super::Refusal;
use crate::worktrees::{hardened_git, GitAt};
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const MAX_FILES: usize = 64;
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 1024 * 1024;
pub const MAX_SKILL_MD_BYTES: u64 = 32 * 1024;
pub const MAX_DESCRIPTION_CHARS: usize = 1024;
/// Folders opened by one import: the root, the folders on the way and every
/// folder of the skill.
pub const MAX_FOLDERS: usize = 64;
/// Levels below the repository root.
pub const MAX_DEPTH: usize = 16;
/// A commit or folder object.
pub const MAX_OBJECT_BYTES: u64 = 1024 * 1024;
/// All the git work of one import.
pub const GIT_DEADLINE: Duration = Duration::from_secs(60);
/// Objects read at the same time. Starting git can take a few hundred
/// milliseconds, so one at a time would not fit a full skill in the deadline.
const PARALLEL: usize = 8;
/// Prefix of the stored path of a license file taken from the repository
/// root. A colon is refused in skill paths, so it cannot collide.
pub const REPO_PREFIX: &str = "repo:";
/// The usual license file names, which come first when naming the license.
pub const LICENSE_NAMES: [&str; 4] = ["license", "license.txt", "license.md", "copying"];
/// Any file whose name starts with one of these is a license file.
const LICENSE_PREFIXES: [&str; 4] = ["license", "licence", "copying", "unlicense"];
/// License files read from the repository root.
const MAX_ROOT_LICENSES: usize = 16;
const MISMATCH: &str = "This repository's stored data does not match its commit id.";
const TOO_SLOW: &str = "Reading this repository took too long, so the import was stopped. Nothing was stored.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFile {
    /// Relative to the skill folder, or `repo:<name>` for a root license.
    pub path: String,
    pub body: String,
    pub executable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrontMatter {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    /// Keys that are not used.
    pub ignored: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The repository folder relative to the workspace ("." for itself).
    pub source_repo: String,
    pub source_path: String,
    pub commit: String,
    /// Sorted by path.
    pub files: Vec<SkillFile>,
    pub front: FrontMatter,
    /// License-like names seen while reading that the license gate does not
    /// look at, as paths from the repository root.
    pub unused_licenses: Vec<String>,
}

fn bad(msg: impl Into<String>) -> Refusal {
    Refusal::Bad(msg.into())
}

pub fn is_commit_id(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_reserved_windows_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or("").trim_end().to_ascii_lowercase();
    if matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$" | "clock$") {
        return true;
    }
    ["com", "lpt"].iter().any(|p| {
        stem.strip_prefix(p).is_some_and(|rest| {
            let mut c = rest.chars();
            matches!((c.next(), c.next()), (Some('0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None))
        })
    })
}

/// Why a path inside a skill is refused, or `None`.
pub fn path_problem(path: &str) -> Option<&'static str> {
    if path.starts_with('/') {
        return Some("is an absolute path");
    }
    if path.contains("..") {
        return Some("contains \"..\"");
    }
    if path.contains('\\') {
        return Some("contains a backslash");
    }
    if path.contains(':') {
        return Some("contains a colon");
    }
    if path.chars().any(|c| c.is_control() || is_hidden_char(c)) {
        return Some("contains a control or hidden character");
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." {
            return Some("has an empty part");
        }
        if seg.ends_with('.') || seg.ends_with(' ') {
            return Some("has a part ending in a dot or space");
        }
        if is_reserved_windows_name(seg) {
            return Some("uses a name Windows reserves");
        }
    }
    None
}

pub fn is_license_like(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    LICENSE_PREFIXES.iter().any(|p| n.starts_with(p))
}

/// The repository's hardened git command, built once, then copied for each
/// call, with one deadline over all of them.
struct Git {
    program: OsString,
    args: Vec<OsString>,
    envs: Vec<(OsString, Option<OsString>)>,
    dir: Option<PathBuf>,
    deadline: Instant,
}

impl Git {
    fn new(repo: &Path, budget: Duration) -> Result<Git, Refusal> {
        let deadline = Instant::now() + budget;
        let base = hardened_git(&GitAt::repo(repo)).map_err(|e| bad(e.to_string()))?;
        Ok(Git {
            program: base.get_program().to_owned(),
            args: base.get_args().map(OsString::from).collect(),
            envs: base.get_envs().map(|(k, v)| (k.to_owned(), v.map(OsString::from))).collect(),
            dir: base.get_current_dir().map(Path::to_path_buf),
            deadline,
        })
    }

    fn command(&self) -> Command {
        // The same starting point as `hardened_git`: an emptied environment
        // plus the toolchain allowlist.
        let mut cmd = crate::sandbox::scrubbed_host_command(&self.program);
        for (key, value) in &self.envs {
            match value {
                Some(v) => cmd.env(key, v),
                None => cmd.env_remove(key),
            };
        }
        if let Some(dir) = &self.dir {
            cmd.current_dir(dir);
        }
        // GIT_NO_LAZY_FETCH and GIT_ALLOW_PROTOCOL="" come with `envs`, so a
        // partial clone cannot fetch a missing object.
        cmd.args(&self.args).env("GIT_NO_REPLACE_OBJECTS", "1");
        cmd
    }

    /// Run one git command, keeping at most `cap` bytes of output. Returns
    /// whether it succeeded and the output, or refuses when there is more
    /// output than `cap` or the deadline passes. The process started here is
    /// then killed and waited for. On Windows, git.exe can be a wrapper whose
    /// own child is not killed; that one ends when its pipes close.
    fn run(&self, args: &[&str], stdin: Option<Vec<u8>>, cap: u64) -> Result<(bool, Vec<u8>), Refusal> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(bad(TOO_SLOW));
        }
        let mut child = self
            .command()
            .args(args)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Refusal::Internal(format!("git could not be started: {}", e)))?;
        let stop = |child: &mut std::process::Child| {
            let _ = child.kill();
            let _ = child.wait();
        };
        // Writing and reading happen off this thread, so a full pipe cannot
        // block the deadline.
        if let (Some(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) {
            std::thread::spawn(move || {
                let _ = pipe.write_all(&bytes);
            });
        }
        let Some(out) = child.stdout.take() else {
            stop(&mut child);
            return Err(Refusal::Internal("git output could not be read".into()));
        };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let read = out.take(cap + 1).read_to_end(&mut buf);
            let _ = tx.send(read.map(|_| buf));
        });
        let buf = match rx.recv_timeout(left) {
            Ok(Ok(buf)) if buf.len() as u64 <= cap => buf,
            Ok(Ok(_)) => {
                stop(&mut child);
                return Err(bad("git returned more data than expected."));
            }
            Ok(Err(e)) => {
                stop(&mut child);
                return Err(Refusal::Internal(e.to_string()));
            }
            Err(_) => {
                stop(&mut child);
                return Err(bad(TOO_SLOW));
            }
        };
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok((status.success(), buf)),
                Ok(None) if Instant::now() < self.deadline => std::thread::sleep(Duration::from_millis(2)),
                Ok(None) => {
                    stop(&mut child);
                    return Err(bad(TOO_SLOW));
                }
                Err(e) => {
                    stop(&mut child);
                    return Err(Refusal::Internal(e.to_string()));
                }
            }
        }
    }

    /// The object's type and size, without reading it.
    fn object_info(&self, oid: &str) -> Result<Option<(String, u64)>, Refusal> {
        let input = format!("{}\n", oid).into_bytes();
        let (ok, out) = self.run(&["cat-file", "--batch-check"], Some(input), 256)?;
        let text = String::from_utf8_lossy(&out);
        let mut words = text.split_whitespace();
        match (ok, words.next(), words.next(), words.next()) {
            (true, Some(found), Some(kind), Some(size)) if found == oid => {
                Ok(size.parse().ok().map(|s| (kind.to_string(), s)))
            }
            _ => Ok(None),
        }
    }

    /// The size of an object that must be of type `kind`.
    fn size_of(&self, oid: &str, kind: &str) -> Result<u64, Refusal> {
        let (found, size) = self
            .object_info(oid)?
            .ok_or_else(|| bad("Something this commit needs is missing from the repository."))?;
        if found != kind {
            return Err(bad(MISMATCH));
        }
        Ok(size)
    }

    /// Read one object of the given type and size limit, and check that its
    /// bytes hash to `oid`. `Ok(None)` when it is larger than `max_bytes`
    /// (nothing is read then).
    fn read_object(&self, oid: &str, kind: &str, max_bytes: u64) -> Result<Option<Vec<u8>>, Refusal> {
        let size = self.size_of(oid, kind)?;
        if size > max_bytes {
            return Ok(None);
        }
        self.read_verified(oid, kind, size).map(Some)
    }

    /// The bytes of an object whose size was checked, verified against `oid`.
    fn read_verified(&self, oid: &str, kind: &str, size: u64) -> Result<Vec<u8>, Refusal> {
        let (ok, bytes) = self.run(&["cat-file", kind, oid], None, size)?;
        if !ok || bytes.len() as u64 != size {
            return Err(bad(MISMATCH));
        }
        // No -w and no --literally: nothing is written, and a malformed
        // object is refused.
        let (ok, out) = self.run(&["hash-object", "-t", kind, "--stdin"], Some(bytes.clone()), 256)?;
        if !ok {
            // git refuses to hash a folder holding this old file mode, so the
            // reason is named here.
            let old = (kind == "tree")
                .then(|| parse_tree(&bytes, oid.len() / 2).ok())
                .flatten()
                .and_then(|entries| entries.into_iter().find(|e| e.mode == "100664"));
            return Err(bad(match old {
                Some(e) => format!(
                    "{:?} has an old git file mode (100664) that cannot be checked. Commit it again as an ordinary file.",
                    String::from_utf8_lossy(&e.name)
                ),
                None => "This repository has an object git cannot verify.".to_string(),
            }));
        }
        if String::from_utf8_lossy(&out).trim() != oid {
            return Err(bad(MISMATCH));
        }
        Ok(bytes)
    }
}

/// `f` over every item, a few at a time, in order. The first error wins.
fn in_parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> Result<R, Refusal> + Sync) -> Result<Vec<R>, Refusal> {
    let mut out = Vec::with_capacity(items.len());
    for group in items.chunks(PARALLEL) {
        let done: Vec<Result<R, Refusal>> = std::thread::scope(|scope| {
            let f = &f;
            let running: Vec<_> = group.iter().map(|item| scope.spawn(move || f(item))).collect();
            running
                .into_iter()
                .map(|t| t.join().unwrap_or_else(|_| Err(Refusal::Internal("reading git objects failed".into()))))
                .collect()
        });
        for result in done {
            out.push(result?);
        }
    }
    Ok(out)
}

struct Entry {
    mode: String,
    name: Vec<u8>,
    oid: String,
}

/// Entries of a raw tree object: `<mode> <name>\0<raw id>`, repeated.
fn parse_tree(raw: &[u8], id_bytes: usize) -> Result<Vec<Entry>, Refusal> {
    let broken = || bad("A folder in this commit could not be read.");
    let mut out = Vec::new();
    let mut rest = raw;
    while !rest.is_empty() {
        let space = rest.iter().position(|b| *b == b' ').ok_or_else(broken)?;
        let mode = String::from_utf8_lossy(&rest[..space]).into_owned();
        rest = &rest[space + 1..];
        let nul = rest.iter().position(|b| *b == 0).ok_or_else(broken)?;
        let name = rest[..nul].to_vec();
        rest = &rest[nul + 1..];
        if rest.len() < id_bytes {
            return Err(broken());
        }
        let oid = rest[..id_bytes].iter().map(|b| format!("{:02x}", b)).collect();
        rest = &rest[id_bytes..];
        out.push(Entry { mode, name, oid });
    }
    Ok(out)
}

const TREE_MODE: &str = "40000";

struct Walker {
    git: Git,
    id_bytes: usize,
    folders: usize,
    unused_licenses: BTreeSet<String>,
}

impl Walker {
    /// Open folders that are all `depth` levels below the root, given as
    /// `(path from the root ending in "/", or "" for the root, tree id)`.
    /// The limits are checked before anything is read.
    fn folders(&mut self, level: &[(String, String)], depth: usize) -> Result<Vec<Vec<Entry>>, Refusal> {
        if level.is_empty() {
            return Ok(Vec::new());
        }
        if depth > MAX_DEPTH {
            return Err(bad(format!("Folders are nested more than {} deep.", MAX_DEPTH)));
        }
        if self.folders + level.len() > MAX_FOLDERS {
            return Err(bad(format!("The import would open more than {} folders.", MAX_FOLDERS)));
        }
        self.folders += level.len();
        let (git, id_bytes) = (&self.git, self.id_bytes);
        let opened = in_parallel(level, |(_, oid)| {
            let raw = git
                .read_object(oid, "tree", MAX_OBJECT_BYTES)?
                .ok_or_else(|| bad("A folder in this commit is larger than 1 MiB."))?;
            parse_tree(&raw, id_bytes)
        })?;
        for ((prefix, _), entries) in level.iter().zip(&opened) {
            for e in entries {
                if let Some(name) = std::str::from_utf8(&e.name).ok().filter(|n| is_license_like(n)) {
                    self.unused_licenses.insert(format!("{}{}", prefix, name));
                }
            }
        }
        Ok(opened)
    }

    fn folder(&mut self, oid: &str, depth: usize, prefix: &str) -> Result<Vec<Entry>, Refusal> {
        let level = [(prefix.to_string(), oid.to_string())];
        Ok(self.folders(&level, depth)?.pop().unwrap_or_default())
    }
}

fn check_kind(e: &Entry, shown: &str) -> Result<(), Refusal> {
    match e.mode.as_str() {
        "120000" => Err(bad(format!("{:?} is a symlink. Skills with symlinks are not imported.", shown))),
        "160000" => Err(bad(format!("{:?} is a submodule. Skills with submodules are not imported.", shown))),
        "100644" | "100755" | TREE_MODE => Ok(()),
        _ => Err(bad(format!("{:?} is not an ordinary file.", shown))),
    }
}

/// A file of the skill (or its license), still to be read.
struct Wanted {
    path: String,
    entry: Entry,
}

#[cfg(test)]
pub(super) fn git_environment(repo: &Path) -> Vec<(String, String)> {
    let git = Git::new(repo, GIT_DEADLINE).expect("git");
    git.command()
        .get_envs()
        .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
        .collect()
}

/// Read the skill folder `path` of `repo_path` at `commit`. Nothing is
/// stored; any problem refuses the whole import.
pub fn read(workspace: &Path, repo_path: &str, commit: &str, path: &str) -> Result<Snapshot, Refusal> {
    read_within(workspace, repo_path, commit, path, GIT_DEADLINE)
}

pub fn read_within(
    workspace: &Path,
    repo_path: &str,
    commit: &str,
    path: &str,
    budget: Duration,
) -> Result<Snapshot, Refusal> {
    let not_pinned = "Pin an exact commit: give its full id (40 or 64 lowercase hex characters), not a branch, tag, short id or HEAD.";
    if !is_commit_id(commit) {
        return Err(bad(not_pinned));
    }
    if !path.is_empty() {
        if let Some(why) = path_problem(path) {
            return Err(bad(format!("The skill folder {}.", why)));
        }
    }
    let repo = crate::egress::cred_proxy::handoff::confine_repo(workspace, repo_path).map_err(|e| bad(e.to_string()))?;
    let ws = workspace.canonicalize().map_err(|_| bad("The gateway workspace folder does not exist."))?;
    let rel = repo
        .strip_prefix(&ws)
        .map_err(|_| bad("repo_path must be inside the gateway workspace."))?
        .to_string_lossy()
        .replace('\\', "/");
    let source_repo = if rel.is_empty() { ".".to_string() } else { rel };

    let git = Git::new(&repo, budget)?;
    let (ok, out) = git.run(&["rev-parse", "--git-path", "objects/info/alternates"], None, 4096)?;
    if !ok {
        return Err(bad("repo_path is not a git repository."));
    }
    let alternates = String::from_utf8_lossy(&out).trim_end_matches(['\n', '\r']).to_string();
    if repo.join(alternates).symlink_metadata().is_ok() {
        return Err(bad(
            "This repository borrows objects from another folder (objects/info/alternates). Import from a full clone instead.",
        ));
    }

    if !git.object_info(commit)?.is_some_and(|(kind, _)| kind == "commit") {
        return Err(bad("Pin an exact commit: that id is not a commit in this repository."));
    }
    let raw = git
        .read_object(commit, "commit", MAX_OBJECT_BYTES)?
        .ok_or_else(|| bad("The commit is larger than 1 MiB."))?;
    let id_len = commit.len();
    let root_oid = std::str::from_utf8(raw.split(|b| *b == b'\n').next().unwrap_or_default())
        .ok()
        .and_then(|l| l.strip_prefix("tree "))
        .filter(|id| id.len() == id_len && is_commit_id(id))
        .ok_or_else(|| bad("The commit could not be read."))?
        .to_string();

    let mut walk = Walker { git, id_bytes: id_len / 2, folders: 0, unused_licenses: BTreeSet::new() };
    let root = walk.folder(&root_oid, 0, "")?;

    // Down to the skill folder, one component at a time.
    let parts: Vec<&str> = if path.is_empty() { Vec::new() } else { path.split('/').collect() };
    let mut below: Option<Vec<Entry>> = None;
    let mut prefix = String::new();
    for (i, part) in parts.iter().enumerate() {
        let here = below.as_ref().unwrap_or(&root);
        let found = here
            .iter()
            .find(|e| e.name == part.as_bytes())
            .ok_or_else(|| bad("That folder is not in this commit."))?;
        check_kind(found, part)?;
        if found.mode != TREE_MODE {
            return Err(bad("The skill folder is a file, not a folder."));
        }
        let oid = found.oid.clone();
        prefix.push_str(part);
        prefix.push('/');
        below = Some(walk.folder(&oid, i + 1, &prefix)?);
    }

    // The skill folder and everything below it.
    let mut wanted: Vec<Wanted> = Vec::new();
    let mut root_licenses: Vec<Wanted> = Vec::new();
    let skill_entries = match below {
        Some(entries) => {
            for e in &root {
                let Ok(name) = std::str::from_utf8(&e.name) else { continue };
                if is_license_like(name) && e.mode != TREE_MODE {
                    root_licenses.push(Wanted {
                        path: format!("{}{}", REPO_PREFIX, name),
                        entry: Entry { mode: e.mode.clone(), name: e.name.clone(), oid: e.oid.clone() },
                    });
                }
            }
            entries
        }
        None => root,
    };
    // One level at a time; `inside` is a path relative to the skill folder.
    let mut level: Vec<(String, Vec<Entry>)> = vec![(String::new(), skill_entries)];
    let mut depth = parts.len();
    while !level.is_empty() {
        let mut next: Vec<(String, String)> = Vec::new();
        for (inside, entries) in level {
            let mut names = HashSet::new();
            for e in entries {
                let name = std::str::from_utf8(&e.name)
                    .map_err(|_| bad("A file name in the skill is not valid UTF-8."))?;
                let rel = format!("{}{}", inside, name);
                check_kind(&e, &rel)?;
                if name.contains('/') {
                    return Err(bad(format!("The file name {:?} contains a slash.", rel)));
                }
                if let Some(why) = path_problem(&rel) {
                    return Err(bad(format!("The file name {:?} {}.", rel, why)));
                }
                if !names.insert(name.to_lowercase()) {
                    return Err(bad(format!("Two names differ only in letter case or clash: {:?}.", rel)));
                }
                if e.mode == TREE_MODE {
                    next.push((format!("{}{}/", prefix, rel), e.oid));
                } else {
                    if wanted.len() == MAX_FILES {
                        return Err(bad(format!("The skill has more than {} files.", MAX_FILES)));
                    }
                    wanted.push(Wanted { path: rel, entry: e });
                }
            }
        }
        depth += 1;
        let opened = walk.folders(&next, depth)?;
        level = next
            .into_iter()
            .zip(opened)
            .map(|((full, _), entries)| (full[prefix.len()..].to_string(), entries))
            .collect();
    }
    if !wanted.iter().any(|w| w.path == "SKILL.md") {
        return Err(bad("There is no SKILL.md in this folder at this commit."));
    }
    // No license file in the skill folder: rely on the repository root's,
    // from the same commit, and take every one of them.
    let own_license = |path: &str| !path.contains('/') && is_license_like(path);
    if !wanted.iter().any(|w| own_license(&w.path)) {
        if root_licenses.len() > MAX_ROOT_LICENSES {
            return Err(bad(format!("The repository root has more than {} license files.", MAX_ROOT_LICENSES)));
        }
        for w in &root_licenses {
            check_kind(&w.entry, &w.path)?;
        }
        wanted.append(&mut root_licenses);
    }
    // Names the gate checks are not "unused".
    for w in &wanted {
        match w.path.strip_prefix(REPO_PREFIX) {
            Some(root_name) => walk.unused_licenses.remove(root_name),
            None if own_license(&w.path) => {
                walk.unused_licenses.remove(&format!("{}{}", prefix, w.path))
            }
            None => false,
        };
    }

    // Every size is checked before any file is read.
    // SKILL.md first, so its own size limit is the message for it.
    wanted.sort_by_key(|w| w.path != "SKILL.md");
    let git = &walk.git;
    let sizes = in_parallel(&wanted, |w| git.size_of(&w.entry.oid, "blob"))?;
    let mut total = 0u64;
    for (w, size) in wanted.iter().zip(&sizes) {
        if w.path == "SKILL.md" && *size > MAX_SKILL_MD_BYTES {
            return Err(bad("SKILL.md is larger than 32 KiB."));
        }
        if *size > MAX_FILE_BYTES {
            return Err(bad(format!("{:?} is larger than 256 KiB.", w.path)));
        }
        total += size;
        if total > MAX_TOTAL_BYTES {
            return Err(bad("The skill is larger than 1 MiB in total."));
        }
    }
    let sized: Vec<(&Wanted, u64)> = wanted.iter().zip(sizes).collect();
    let contents = in_parallel(&sized, |(w, size)| git.read_verified(&w.entry.oid, "blob", *size))?;
    let mut files = Vec::with_capacity(wanted.len());
    for (w, bytes) in wanted.iter().zip(contents) {
        if bytes.contains(&0) {
            return Err(bad(format!("{:?} is not a text file (it contains a NUL byte).", w.path)));
        }
        let body = String::from_utf8(bytes).map_err(|_| bad(format!("{:?} is not UTF-8 text.", w.path)))?;
        files.push(SkillFile { path: w.path.clone(), body, executable: w.entry.mode == "100755" });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let skill_md = files.iter().find(|f| f.path == "SKILL.md").ok_or_else(|| bad("There is no SKILL.md."))?;
    let (front, _) = front_matter(&skill_md.body).map_err(bad)?;
    Ok(Snapshot {
        source_repo,
        source_path: path.to_string(),
        commit: commit.to_string(),
        files,
        front,
        unused_licenses: walk.unused_licenses.into_iter().collect(),
    })
}

fn unquote(value: &str) -> Result<&str, ()> {
    match value.chars().next() {
        Some(q @ ('"' | '\'')) => {
            if value.len() >= 2 && value.ends_with(q) {
                Ok(&value[1..value.len() - 1])
            } else {
                Err(())
            }
        }
        _ => Ok(value),
    }
}

fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=64).contains(&b.len())
        && b[0] != b'-'
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Minimal front-matter reader: `---`, single-line `key: value` pairs,
/// `---`. Returns the fields and the Markdown body after it. Other keys may
/// have block or list values; `name`, `description` and `license` may not.
pub fn front_matter(text: &str) -> Result<(FrontMatter, &str), String> {
    const USED: [&str; 3] = ["name", "description", "license"];
    // A byte-order mark is left for the scan to report.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let first = lines.next().unwrap_or("");
    if first.trim_end() != "---" {
        return Err("SKILL.md must start with a --- front matter block.".into());
    }
    let mut offset = first.len();
    let mut values: Vec<(String, String)> = Vec::new();
    for line in lines {
        offset += line.len();
        let line = line.trim_end_matches(['\n', '\r']);
        if line.trim_end() == "---" {
            return finish_front_matter(values).map(|f| (f, &text[offset..]));
        }
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) || line == "-" || line.starts_with("- ") {
            match values.last() {
                Some((k, _)) if !USED.contains(&k.as_str()) => continue,
                _ => return Err("name, description and license must each be on a single line.".into()),
            }
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err("The front matter has a line that is not \"key: value\".".into());
        };
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) {
            return Err("The front matter has a key that is not a simple word.".into());
        }
        if values.iter().any(|(k, _)| k == key) {
            return Err("The front matter repeats a key.".into());
        }
        values.push((key.to_string(), value.trim().to_string()));
    }
    Err("The front matter has no closing ---.".into())
}

fn finish_front_matter(values: Vec<(String, String)>) -> Result<FrontMatter, String> {
    let mut out = FrontMatter::default();
    for (key, raw) in values {
        if !matches!(key.as_str(), "name" | "description" | "license") {
            out.ignored.push(key);
            continue;
        }
        if raw.starts_with(['|', '>', '&', '*', '[', '{', '!']) {
            return Err(format!("{} must be plain text on one line.", key));
        }
        let value = unquote(&raw).map_err(|_| format!("{} has a quote that is not closed.", key))?;
        match key.as_str() {
            "name" => out.name = value.to_string(),
            "description" => out.description = value.to_string(),
            _ => out.license = Some(value.to_string()),
        }
    }
    if !valid_name(&out.name) {
        return Err("name is required: 1 to 64 lowercase letters, digits or hyphens, not starting with a hyphen.".into());
    }
    let chars = out.description.chars().count();
    if !(1..=MAX_DESCRIPTION_CHARS).contains(&chars) {
        return Err("description is required: 1 to 1024 characters on one line.".into());
    }
    if out.license.as_deref().is_some_and(str::is_empty) {
        return Err("license is empty.".into());
    }
    Ok(out)
}
