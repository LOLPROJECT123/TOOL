//! A private git folder for one sandboxed run: a snapshot of a repository's
//! small state, with the objects borrowed from the repository itself, which
//! stay where they are. Nothing of the repository is locked or changed.
//!
//! `<root>/<run>/repo` is the private folder. The command may write anything
//! there, so no git command of TOOL's ever uses it as its repository. What
//! the repository looked like when it was taken is in `<root>/<run>/record.json`,
//! beside it, where the command cannot write.

use crate::worktrees::{hardened_git, GitAt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime};

/// Largest single file that is copied.
const MAX_FILE: u64 = 256 << 20;
/// Largest total that is copied for one run.
const MAX_TOTAL: u64 = 512 << 20;
/// Longest one git call may take.
const GIT_LIMIT: Duration = Duration::from_secs(120);
/// How often the repository is read again when it changes while it is read.
const READ_ATTEMPTS: usize = 5;
/// An operation is in progress while one of these is in the git folder.
const IN_PROGRESS: [&str; 7] =
    ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "BISECT_LOG", "rebase-merge", "rebase-apply", "sequencer"];
/// Marks a run folder that is kept after its run.
const KEPT: &str = "kept";
/// The version of `Record` this code writes and reads.
pub(crate) const RECORD_VERSION: u32 = 1;

/// Files copied as they are, where present. The unfinished-merge files are
/// data; rebase and sequencer folders can hold commands and are not copied.
const COPIED: [&str; 11] = [
    "index",
    "shallow",
    "info/exclude",
    "info/attributes",
    "info/sparse-checkout",
    "MERGE_HEAD",
    "MERGE_MSG",
    "MERGE_MODE",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "ORIG_HEAD",
];

/// How the private folder gets the repository's settings.
pub(crate) enum Settings {
    /// A copy of the files (the private folder is bound over `.git`).
    Copy,
    /// An include line naming the repository's own file.
    Include,
}

/// The repository's places as the command will see them.
pub(crate) struct Seen {
    pub settings: Settings,
    /// The repository's `objects` folder.
    pub objects: PathBuf,
    /// The repository's `hooks` folder.
    pub hooks: PathBuf,
}

/// What the repository looked like when the snapshot was taken.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Record {
    /// `RECORD_VERSION`; a record of another version is not taken over.
    pub version: u32,
    pub git_dir: PathBuf,
    /// The content of `HEAD`, without the line end.
    pub head: String,
    /// Ref name to object id; a symbolic ref has `ref: <target>`.
    pub refs: BTreeMap<String, String>,
    /// Of the listing of the index (`ls-files -s -z`), when there was one.
    pub index_listing_sha256: Option<String>,
    /// The index has entries marked assume-unchanged, skip-worktree or
    /// intent-to-add.
    pub index_marks: bool,
    pub sparse_checkout: bool,
    /// A merge, rebase, cherry-pick, revert or bisect was not finished.
    pub operation_in_progress: bool,
    /// Path inside the private folder to the hex SHA-256 of what was written
    /// there: the settings files and the files of `COPIED` that exist, the
    /// index aside.
    pub files: BTreeMap<String, String>,
}

/// One run's folder.
#[derive(Debug)]
pub(crate) struct Private {
    pub run_dir: PathBuf,
    /// The private git folder.
    pub git_dir: PathBuf,
}

/// Snapshot the repository whose git folder is `git_dir` (a `.git` folder in
/// `workspace`) for the run `run`. `Err` says why there is no private folder; nothing of
/// it is left then, and the command can still read the repository itself.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn snapshot(root: &Path, run: &str, workspace: &Path, git_dir: &Path, seen: &Seen) -> Result<Private, String> {
    let run_dir = run_folder(root, run)?;
    make(root)?;
    owner_only(root)?;
    new_dir().create(&run_dir).map_err(|e| format!("{} could not be made: {e}", run_dir.display()))?;
    let private = Private { git_dir: run_dir.join("repo"), run_dir };
    match fill(&private, workspace, git_dir, seen) {
        Ok(()) => Ok(private),
        Err(e) => {
            delete(&private.run_dir);
            Err(e)
        }
    }
}

/// The folder of the run `run`, when its name can be one.
fn run_folder(root: &Path, run: &str) -> Result<PathBuf, String> {
    if run.is_empty() || !run.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("the run's name cannot be used as a folder name".into());
    }
    Ok(root.join(run))
}

fn fill(private: &Private, workspace: &Path, git_dir: &Path, seen: &Seen) -> Result<(), String> {
    let p = &private.git_dir;
    let meta = std::fs::symlink_metadata(git_dir).map_err(|e| format!("{} could not be read: {e}", git_dir.display()))?;
    if !meta.is_dir() || std::fs::symlink_metadata(git_dir.join("commondir")).is_ok() {
        return Err(format!("{} is not the git folder of a repository of its own", git_dir.display()));
    }
    let tree = git_dir.parent().ok_or("the git folder has no folder above it")?;
    check_git_dir(tree, git_dir)?;
    check_alternates(workspace, git_dir)?;
    for dir in ["refs/heads", "refs/tags", "info", "objects/info", "objects/pack"] {
        make(&p.join(dir))?;
    }

    // HEAD, the refs and the settings are read before and after the copy is
    // written, so that all of it is of one moment.
    let ((head, refs, settings), _) = at_one_moment(
        |total| {
            let (head, refs) = head_and_refs(tree, git_dir, total)?;
            Ok((head, refs, settings_of(tree, git_dir, total)?))
        },
        |(_, _, settings), total| {
            check_in_use(tree, git_dir, settings)?;
            check_filters(tree, settings)?;
            copy_files(git_dir, p, total)?;
            write_settings(p, git_dir, seen, settings)
        },
    )?;
    write(&p.join("HEAD"), format!("{head}\n").as_bytes())?;
    write_refs(p, &refs)?;
    borrow_objects(p, &seen.objects)?;

    let index = p.join("index");
    let (index_listing_sha256, index_marks) = match index.is_file() {
        true => (Some(index_listing_sha256(tree, &index)?), index_has_marks(tree, &index)?),
        false => (None, false),
    };
    let mut files = BTreeMap::new();
    for name in ["config", "config.worktree"].iter().chain(COPIED.iter().filter(|n| **n != "index")) {
        if let Some(bytes) = read_plain(&p.join(name), &mut 0)? {
            files.insert(name.to_string(), hex(&Sha256::digest(bytes)));
        }
    }
    let record = Record {
        version: RECORD_VERSION,
        git_dir: git_dir.to_path_buf(),
        head,
        refs,
        index_listing_sha256,
        index_marks,
        sparse_checkout: settings.sparse,
        operation_in_progress: operation_in_progress(git_dir),
        files,
    };
    let json = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
    write(&private.run_dir.join("record.json"), &json)
}

/// The record of a run folder, when it is of the version this code knows.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn read_record(run_dir: &Path) -> Result<Record, String> {
    let unreadable = "the run's record could not be read";
    let bytes = read_plain(&run_dir.join("record.json"), &mut 0)?.ok_or(unreadable)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| unreadable)?;
    if value["version"].as_u64() != Some(RECORD_VERSION.into()) {
        return Err(format!("the run's record has the unknown version {}", value["version"]));
    }
    serde_json::from_value(value).map_err(|_| unreadable.into())
}

/// git, run in `tree`, has to mean this git folder.
fn check_git_dir(tree: &Path, git_dir: &Path) -> Result<(), String> {
    let said = git(tree, &["rev-parse", "--absolute-git-dir"])?;
    let said = String::from_utf8(said).map_err(|_| "the git folder's path is not text")?;
    let real = |p: &Path| std::fs::canonicalize(p).map_err(|e| format!("{} could not be read: {e}", p.display()));
    if real(Path::new(said.trim_end_matches(['\r', '\n'])))? != real(git_dir)? {
        return Err(format!("{} is not the git folder git uses there", git_dir.display()));
    }
    Ok(())
}

/// What `read` says, once it says the same before and after `copy`, and the
/// number of bytes of that round.
fn at_one_moment<T: PartialEq>(
    mut read: impl FnMut(&mut u64) -> Result<T, String>,
    mut copy: impl FnMut(&T, &mut u64) -> Result<(), String>,
) -> Result<(T, u64), String> {
    for _ in 0..READ_ATTEMPTS {
        let mut total = 0;
        let before = read(&mut total)?;
        copy(&before, &mut total)?;
        if read(&mut 0)? == before {
            return Ok((before, total));
        }
    }
    Err("the repository kept changing while it was read".into())
}

fn head_and_refs(tree: &Path, git_dir: &Path, total: &mut u64) -> Result<(String, BTreeMap<String, String>), String> {
    let head = read_plain(&git_dir.join("HEAD"), total)?.ok_or("the repository has no HEAD")?;
    let head = String::from_utf8(head).map_err(|_| "HEAD is not text")?.trim_end().to_string();
    Ok((head, refs_of(tree)?))
}

/// Copy the files of `COPIED` and the parts of a split index; one that is
/// gone from the repository is removed again.
fn copy_files(git_dir: &Path, p: &Path, total: &mut u64) -> Result<(), String> {
    let shared = shared_index_files(git_dir)?;
    for name in COPIED.iter().copied().chain(shared.iter().map(String::as_str)) {
        match read_plain(&git_dir.join(name), total)? {
            Some(bytes) => write(&p.join(name), &bytes)?,
            None => remove(&p.join(name))?,
        }
    }
    Ok(())
}

// The four questions below are asked at the snapshot and again at take-over.
// `tree` is the repository's working folder; git runs there.

/// The hex SHA-256 of what the index file `index` lists (`ls-files -s -z`).
pub(crate) fn index_listing_sha256(tree: &Path, index: &Path) -> Result<String, String> {
    Ok(hex(&Sha256::digest(git_with(tree, &[("GIT_INDEX_FILE", index)], &["ls-files", "-s", "-z"])?)))
}

/// Whether an entry of the index file `index` is marked assume-unchanged,
/// skip-worktree or intent-to-add. Only the index is read.
pub(crate) fn index_has_marks(tree: &Path, index: &Path) -> Result<bool, String> {
    const ASSUME_UNCHANGED: u32 = 0x8000;
    const INTENT_TO_ADD: u32 = 1 << 29;
    const SKIP_WORKTREE: u32 = 1 << 30;
    let args = ["-c", "sparse.expectFilesOutsideOfPatterns=true", "ls-files", "--debug", "-z"];
    let out = git_with(tree, &[("GIT_INDEX_FILE", index)], &args)?;
    // A path, then five lines about it, which end before the next path.
    for about in out.split(|b| *b == 0).skip(1) {
        let line = about.split(|b| *b == b'\n').nth(4).and_then(|l| std::str::from_utf8(l).ok());
        let flags = line
            .and_then(|l| l.split_once("flags: "))
            .and_then(|(_, f)| u32::from_str_radix(f.trim(), 16).ok())
            .ok_or("git's listing of the index could not be read")?;
        if flags & (ASSUME_UNCHANGED | INTENT_TO_ADD | SKIP_WORKTREE) != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn uses_sparse_checkout(tree: &Path, git_dir: &Path) -> Result<bool, String> {
    Ok(settings_of(tree, git_dir, &mut 0)?.sparse)
}

/// Whether a merge, rebase, cherry-pick, revert or bisect is not finished.
pub(crate) fn operation_in_progress(git_dir: &Path) -> bool {
    IN_PROGRESS.iter().any(|f| std::fs::symlink_metadata(git_dir.join(f)).is_ok())
}

/// Large files kept outside git's objects are not handled.
fn check_in_use(tree: &Path, git_dir: &Path, settings: &Own) -> Result<(), String> {
    let by_setting = settings.all.keys().any(|k| k.starts_with("lfs.") || k.starts_with("annex.") || k.starts_with("filter.lfs."));
    let by_folder = ["lfs", "annex"].iter().any(|d| git_dir.join(d).exists());
    let mut by_attributes = false;
    for file in [tree.join(".gitattributes"), git_dir.join("info/attributes")] {
        if let Some(text) = read_plain(&file, &mut 0)? {
            by_attributes |= String::from_utf8_lossy(&text).contains("filter=lfs");
        }
    }
    if by_setting || by_folder || by_attributes {
        return Err("the repository uses Git LFS or git-annex".into());
    }
    Ok(())
}

/// A filter changes what is stored when a file is added, so every filter a
/// tracked file has must be one the repository's own settings define.
fn check_filters(tree: &Path, settings: &Own) -> Result<(), String> {
    let tracked = git(tree, &["ls-files", "-z"])?;
    if tracked.is_empty() {
        return Ok(());
    }
    let said = git_run(tree, &[], &["check-attr", "--stdin", "-z", "filter"], Some(tracked))?.success("check-attr")?;
    // Path, attribute, value.
    let mut parts = said.split(|b| *b == 0);
    while let (Some(_), Some(_), Some(value)) = (parts.next(), parts.next(), parts.next()) {
        let driver = std::str::from_utf8(value).map_err(|_| "a filter's name is not text")?;
        if matches!(driver, "unspecified" | "set" | "unset") {
            continue;
        }
        let defined = ["clean", "smudge", "process"].iter().any(|k| settings.all.contains_key(&format!("filter.{driver}.{k}")));
        if !defined {
            return Err(format!("files use the filter `{driver}`, which the repository's own settings do not define"));
        }
    }
    Ok(())
}

/// Objects of other repositories have to lie where the command can read them,
/// and every object path has to fit into a list of paths.
fn check_alternates(workspace: &Path, git_dir: &Path) -> Result<(), String> {
    let separator = if cfg!(windows) { ';' } else { ':' };
    // A drive letter's colon is part of a path on Windows.
    let listed = |p: &str| match p.contains(separator) {
        true => Err(format!("{p} contains `{separator}`")),
        false => Ok(()),
    };
    let objects = git_dir.join("objects");
    listed(&config_path(&objects)?)?;
    let workspace = std::fs::canonicalize(workspace).map_err(|e| format!("the workspace could not be read: {e}"))?;
    let Some(text) = read_plain(&objects.join("info/alternates"), &mut 0)? else { return Ok(()) };
    let text = String::from_utf8(text).map_err(|_| "objects/info/alternates is not text")?;
    for line in text.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
        listed(line)?;
        if !std::fs::canonicalize(objects.join(line)).is_ok_and(|c| c.starts_with(&workspace)) {
            return Err(format!("the repository borrows objects from outside the workspace ({line})"));
        }
    }
    Ok(())
}

fn write_refs(p: &Path, refs: &BTreeMap<String, String>) -> Result<(), String> {
    let mut packed = String::new();
    for (name, value) in refs {
        if value.starts_with("ref: ") {
            write(&p.join(name), format!("{value}\n").as_bytes())?;
        } else {
            packed.push_str(&format!("{value} {name}\n"));
        }
    }
    write(&p.join("packed-refs"), packed.as_bytes())
}

/// The private folder reads the repository's objects where they are.
fn borrow_objects(p: &Path, objects: &Path) -> Result<(), String> {
    write(&p.join("objects/info/alternates"), format!("{}\n", config_path(objects)?).as_bytes())
}

fn write_settings(p: &Path, git_dir: &Path, seen: &Seen, settings: &Own) -> Result<(), String> {
    let worktree_config = settings.worktree_config;
    // git reads the format of a repository from this file only, not through an
    // include.
    let mut config = format!("[core]\n\trepositoryformatversion = {}\n", quoted(&settings.version)?).into_bytes();
    if worktree_config {
        config.extend(b"[extensions]\n\tworktreeConfig = true\n");
    }
    // The project's hooks still run for the command's commits. Before the
    // repository's settings, so that those count.
    if !settings.all.contains_key("core.hookspath") {
        config.extend(format!("[core]\n\thooksPath = {}\n", quoted(&config_path(&seen.hooks)?)?).bytes());
    }
    match seen.settings {
        Settings::Copy => {
            // A byte order mark is only taken at the start of a file.
            config.extend(settings.config.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&settings.config));
            match &settings.worktree {
                Some(own) => write(&p.join("config.worktree"), own)?,
                None => remove(&p.join("config.worktree"))?,
            }
        }
        Settings::Include => {
            // Such a condition looks at the folder git is run with, which is
            // the private one.
            if settings.all.keys().any(|k| k.starts_with("includeif.gitdir:") || k.starts_with("includeif.gitdir/i:")) {
                return Err("the settings include a file depending on the git folder (includeIf \"gitdir:\")".into());
            }
            let files: &[&str] = if worktree_config { &["config", "config.worktree"] } else { &["config"] };
            for file in files {
                let path = config_path(&git_dir.join(file))?;
                config.extend(format!("[include]\n\tpath = {}\n", quoted(&path)?).bytes());
            }
        }
    }
    // Last, so that these count. The command has no signing key.
    config.extend(
        b"\n[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n[core]\n\tsplitIndex = false\n\
          [commit]\n\tgpgSign = false\n[tag]\n\tgpgSign = false\n\tforceSignAnnotated = false\n",
    );
    write(&p.join("config"), &config)
}

/// The repository's own settings.
#[derive(PartialEq)]
struct Own {
    /// `core.repositoryformatversion` as the settings file itself has it.
    version: String,
    worktree_config: bool,
    /// `core.sparseCheckout` as git reads it.
    sparse: bool,
    /// Name to last value, includes followed.
    all: BTreeMap<String, String>,
    /// The bytes of `config` and `config.worktree`.
    config: Vec<u8>,
    worktree: Option<Vec<u8>>,
}

/// The entries of one `config --show-origin --null --list`: (origin, name,
/// value).
fn entries(out: &[u8]) -> Result<Vec<(String, String, String)>, String> {
    let text = std::str::from_utf8(out).map_err(|_| "the repository's settings are not text")?;
    let mut parts = text.split_terminator('\0');
    let mut found = Vec::new();
    while let Some(origin) = parts.next() {
        let entry = parts.next().ok_or("the repository's settings could not be read")?;
        let (name, value) = entry.split_once('\n').unwrap_or((entry, "true"));
        found.push((origin.to_string(), name.to_string(), value.to_string()));
    }
    Ok(found)
}

fn settings_of(tree: &Path, git_dir: &Path, total: &mut u64) -> Result<Own, String> {
    // The format, from the file itself.
    let mut version = String::from("0");
    let file = config_path(&git_dir.join("config"))?;
    for (_, name, value) in entries(&git(tree, &["config", "--file", &file, "--show-origin", "--null", "--list"])?)? {
        if name == "core.repositoryformatversion" {
            version = value;
        } else if name.starts_with("extensions.") && name != "extensions.worktreeconfig" {
            // Other formats (SHA-256 among them) are not taken over later.
            return Err(format!("the repository uses {name}"));
        }
    }
    let worktree_config = git_bool(tree, &["config", "--file", &file, "--type=bool", "--get", "extensions.worktreeconfig"])?;
    let sparse = git_bool(tree, &["config", "--type=bool", "--get", "core.sparsecheckout"])?;

    let mut all = BTreeMap::new();
    let scopes: &[&str] = if worktree_config { &["--local", "--worktree"] } else { &["--local"] };
    for scope in scopes {
        for (origin, name, value) in entries(&git(tree, &["config", scope, "--includes", "--show-origin", "--null", "--list"])?)? {
            if name == "include.path" || (name.starts_with("includeif.") && name.ends_with(".path")) {
                check_include(tree, git_dir, &origin, &value)?;
            }
            all.insert(name, value);
        }
    }
    let config = read_plain(&git_dir.join("config"), total)?.unwrap_or_default();
    let worktree = match worktree_config {
        true => read_plain(&git_dir.join("config.worktree"), total)?,
        false => None,
    };
    Ok(Own { version, worktree_config, sparse, all, config, worktree })
}

/// A settings file included from inside the git folder would be missing in
/// the private folder.
fn check_include(tree: &Path, git_dir: &Path, origin: &str, value: &str) -> Result<(), String> {
    let value = match value.strip_prefix('~') {
        None => PathBuf::from(value),
        Some(rest) => {
            let rest = match rest.strip_prefix('/') {
                Some(r) => r,
                None if rest.is_empty() => "",
                None => return Err(format!("the settings include a file of another user's folder (~{rest})")),
            };
            dirs::home_dir().ok_or("the home folder is unknown")?.join(rest)
        }
    };
    let from = tree.join(origin.strip_prefix("file:").unwrap_or(origin));
    let mut target = PathBuf::new();
    for part in from.parent().unwrap_or(tree).join(&value).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                target.pop();
            }
            other => target.push(other.as_os_str()),
        }
    }
    let real = |p: &Path| std::fs::canonicalize(p).map(|c| super::strip_verbatim_prefix(&c));
    // A file that is not there (yet) is judged by its path.
    let inside = match (real(&target), real(git_dir)) {
        (Ok(target), Ok(git_dir)) => target.starts_with(git_dir),
        _ => target.starts_with(git_dir),
    };
    if inside {
        return Err(format!("the settings include a file of the git folder ({})", value.display()));
    }
    Ok(())
}

fn refs_of(tree: &Path) -> Result<BTreeMap<String, String>, String> {
    let out = git(tree, &["for-each-ref", "--format=%(refname)%00%(objectname)%00%(symref)"])?;
    let out = String::from_utf8(out).map_err(|_| "a ref's name is not text")?;
    out.lines()
        .map(|line| {
            let mut parts = line.split('\0');
            let (Some(name), Some(id), Some(target)) = (parts.next(), parts.next(), parts.next()) else {
                return Err("a ref could not be read".to_string());
            };
            let value = if target.is_empty() { id.to_string() } else { format!("ref: {target}") };
            Ok((name.to_string(), value))
        })
        .collect()
}

/// The gateway's own hardened git, in the repository itself.
fn git(tree: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    git_with(tree, &[], args)
}

fn git_with(tree: &Path, env: &[(&str, &Path)], args: &[&str]) -> Result<Vec<u8>, String> {
    git_run(tree, env, args, None)?.success(args.iter().find(|a| !a.starts_with('-')).unwrap_or(&""))
}

/// A yes/no setting as git reads it; unset is no.
fn git_bool(tree: &Path, args: &[&str]) -> Result<bool, String> {
    let done = git_run(tree, &[], args, None)?;
    if done.status.code() == Some(1) {
        return Ok(false);
    }
    Ok(done.success("config")?.starts_with(b"true"))
}

struct Done {
    status: std::process::ExitStatus,
    out: Vec<u8>,
    err: Vec<u8>,
}

impl Done {
    fn success(self, what: &str) -> Result<Vec<u8>, String> {
        if !self.status.success() {
            return Err(format!("git {what} failed: {}", String::from_utf8_lossy(&self.err).trim()));
        }
        Ok(self.out)
    }
}

fn git_run(tree: &Path, env: &[(&str, &Path)], args: &[&str], input: Option<Vec<u8>>) -> Result<Done, String> {
    let mut command = hardened_git(&GitAt::repo(tree)).map_err(|e| e.to_string())?;
    let nothing = if cfg!(windows) { "NUL" } else { "/dev/null" };
    command
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", nothing)
        .envs(env.iter().copied())
        .args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("git could not be started: {e}"))?;
    if let (Some(input), Some(mut to)) = (input, child.stdin.take()) {
        std::thread::spawn(move || std::io::Write::write_all(&mut to, &input));
    }
    let read = |mut from: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            from.read_to_end(&mut bytes).map(|_| bytes)
        })
    };
    let out = read(Box::new(child.stdout.take().ok_or("git has no output")?));
    let err = read(Box::new(child.stderr.take().ok_or("git has no output")?));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("git could not be waited for: {e}"))? {
            break status;
        }
        if started.elapsed() > GIT_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            return Err("git did not end in time".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let text = |t: std::thread::JoinHandle<std::io::Result<Vec<u8>>>| {
        t.join().ok().and_then(Result::ok).ok_or_else(|| "git's output could not be read".to_string())
    };
    Ok(Done { status, out: text(out)?, err: text(err)? })
}

/// The parts of a split index.
fn shared_index_files(git_dir: &Path) -> Result<Vec<String>, String> {
    let unreadable = |e: std::io::Error| format!("{} could not be read: {e}", git_dir.display());
    let mut names = Vec::new();
    for entry in std::fs::read_dir(git_dir).map_err(unreadable)? {
        let name = entry.map_err(unreadable)?.file_name();
        if let Some(name) = name.to_str().filter(|n| n.starts_with("sharedindex.")) {
            names.push(name.to_string());
        }
    }
    Ok(names)
}

/// The content of a plain file, or `None` when there is none. Counts towards
/// the run's total.
fn read_plain(path: &Path, total: &mut u64) -> Result<Option<Vec<u8>>, String> {
    let failed = |e: std::io::Error| format!("{} could not be read: {e}", path.display());
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(e)),
    };
    if !meta.is_file() {
        return Err(format!("{} is a link or not a plain file", path.display()));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).map_err(failed)?.take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(failed)?;
    *total += bytes.len() as u64;
    if bytes.len() as u64 > MAX_FILE || *total > MAX_TOTAL {
        return Err(format!("{} is too large to copy", path.display()));
    }
    Ok(Some(bytes))
}

/// Folders and files made here are for the owner alone on Unix; on Windows
/// they take over what the data folder allows.
fn new_dir() -> std::fs::DirBuilder {
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
}

fn owner_only(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .map_err(|e| format!("{} could not be closed to others: {e}", dir.display()))?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn make(dir: &Path) -> Result<(), String> {
    new_dir().recursive(true).create(dir).map_err(|e| format!("{} could not be made: {e}", dir.display()))
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        make(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, bytes))
        .map_err(|e| format!("{} could not be written: {e}", path.display()))
}

fn remove(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(format!("{} could not be removed: {e}", path.display())),
        _ => Ok(()),
    }
}

/// A path as git's settings files and `alternates` take it.
fn config_path(path: &Path) -> Result<String, String> {
    let text = path.to_str().ok_or_else(|| format!("{} is not valid text", path.display()))?;
    if text.chars().any(char::is_control) {
        return Err(format!("{text:?} contains a control character"));
    }
    Ok(if cfg!(windows) { text.replace('\\', "/") } else { text.to_string() })
}

/// A quoted value of a settings file.
fn quoted(value: &str) -> Result<String, String> {
    if value.chars().any(char::is_control) {
        return Err(format!("{value:?} contains a control character"));
    }
    Ok(format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Delete a run's folder. Links in it are removed, never followed.
fn delete(run_dir: &Path) {
    if let Err(e) = std::fs::remove_dir_all(run_dir) {
        if e.kind() != ErrorKind::NotFound {
            tracing::warn!(error = %e, folder = %run_dir.display(), "A private git folder could not be deleted");
        }
    }
}

/// Delete the folder of a run.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn discard(root: &Path, run: &str) -> Result<(), String> {
    delete(&run_folder(root, run)?);
    Ok(())
}

/// Keep a run's folder for a while after its run.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn keep(root: &Path, run: &str) -> Result<(), String> {
    write(&run_folder(root, run)?.join(KEPT), b"")
}

/// Delete kept folders that are older than `for_how_long`, and those that do
/// not fit into `cap` bytes of disk, newest first. Folders of runs that are
/// not marked as kept are left alone.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn sweep(root: &Path, now: SystemTime, for_how_long: Duration, cap: u64) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    let mut kept: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(|e| {
            let dir = e.ok()?.path();
            Some((std::fs::metadata(dir.join(KEPT)).ok()?.modified().ok()?, dir))
        })
        .collect();
    kept.sort_by(|a, b| b.0.cmp(&a.0));
    let mut total = 0;
    for (since, dir) in kept {
        if now.duration_since(since).is_ok_and(|age| age > for_how_long) {
            delete(&dir);
            continue;
        }
        let size = size(&dir);
        if total + size > cap {
            delete(&dir);
        } else {
            total += size;
        }
    }
}

/// The disk space a folder's files take.
fn size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .filter_map(Result::ok)
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => size(&e.path()),
            Ok(m) => allocated(&e.path(), &m),
            Err(_) => 0,
        })
        .sum()
}

#[cfg(unix)]
fn allocated(_: &Path, meta: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::blocks(meta) * 512
}

#[cfg(windows)]
fn allocated(path: &Path, meta: &std::fs::Metadata) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    extern "system" {
        fn GetCompressedFileSizeW(name: *const u16, high: *mut u32) -> u32;
    }
    if !meta.is_file() {
        return meta.len();
    }
    let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut high = 0;
    // SAFETY: `name` ends in zero and `high` is writable.
    let low = unsafe { GetCompressedFileSizeW(name.as_ptr(), &mut high) };
    if low == u32::MAX && std::io::Error::last_os_error().raw_os_error() != Some(0) {
        return meta.len();
    }
    (u64::from(high) << 32) | u64::from(low)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn host_git(args: &[&str], dir: &Path) -> std::process::Output {
        Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git")
    }

    fn done(args: &[&str], dir: &Path) -> String {
        let out = host_git(args, dir);
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// git as a command would run it, with the private folder as its
    /// repository.
    fn in_private(private: &Private, ws: &Path, args: &[&str]) -> std::process::Output {
        let git_dir = format!("--git-dir={}", private.git_dir.display());
        let tree = format!("--work-tree={}", ws.display());
        let mut all = vec![git_dir.as_str(), tree.as_str()];
        all.extend_from_slice(args);
        host_git(&all, ws)
    }

    /// A setting as git finds it in the private folder, with nothing given on
    /// the command line.
    fn setting(private: &Private, ws: &Path, name: &str) -> String {
        let git_dir = format!("--git-dir={}", private.git_dir.display());
        let out = Command::new("git").args([git_dir.as_str(), "config", "--get", name]).current_dir(ws).output().expect("git");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn private_says(private: &Private, ws: &Path, args: &[&str]) -> String {
        let out = in_private(private, ws, args);
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// A repository with a commit, a second branch, a tag and a symbolic ref.
    fn repository() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let ws = t.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ws = crate::sandbox::strip_verbatim_prefix(&std::fs::canonicalize(&ws).unwrap());
        done(&["init", "-q", "-b", "main"], &ws);
        done(&["config", "user.name", "owner"], &ws);
        std::fs::write(ws.join("a.txt"), "a\n").unwrap();
        done(&["add", "."], &ws);
        done(&["commit", "-qm", "one"], &ws);
        done(&["branch", "side"], &ws);
        done(&["tag", "-a", "v1", "-m", "v1"], &ws);
        done(&["update-ref", "refs/remotes/origin/main", "HEAD"], &ws);
        done(&["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"], &ws);
        let root = t.path().join("runs");
        (t, ws, root)
    }

    fn seen(ws: &Path, settings: Settings) -> Seen {
        Seen { settings, objects: ws.join(".git/objects"), hooks: ws.join(".git/hooks") }
    }

    /// Every file of a folder, with its content.
    fn everything(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                out.extend(everything(&entry.path()));
            } else {
                out.insert(entry.path(), std::fs::read(entry.path()).unwrap());
            }
        }
        out
    }

    fn record(private: &Private) -> Record {
        serde_json::from_slice(&std::fs::read(private.run_dir.join("record.json")).unwrap()).unwrap()
    }

    #[test]
    fn the_private_folder_reads_like_the_repository_and_takes_its_own_writes() {
        for settings in [Settings::Copy, Settings::Include] {
            let (_t, ws, root) = repository();
            let before = everything(&ws.join(".git"));
            let private = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, settings)).unwrap();
            let format = "--format=%(refname) %(objectname) %(symref)";
            assert_eq!(private_says(&private, &ws, &["for-each-ref", format]), done(&["for-each-ref", format], &ws));
            assert_eq!(private_says(&private, &ws, &["status", "--porcelain"]), "");
            assert_eq!(setting(&private, &ws, "user.name"), "owner");
            assert_eq!(setting(&private, &ws, "gc.auto"), "0");

            std::fs::write(ws.join("b.txt"), "b\n").unwrap();
            private_says(&private, &ws, &["add", "b.txt"]);
            private_says(&private, &ws, &["commit", "-qm", "two"]);
            private_says(&private, &ws, &["config", "user.name", "other"]);
            private_says(&private, &ws, &["branch", "-D", "side"]);
            assert_eq!(everything(&ws.join(".git")), before, "the repository is as it was");

            let taken = record(&private);
            assert_eq!(taken.head, "ref: refs/heads/main");
            assert_eq!(taken.refs["refs/remotes/origin/HEAD"], "ref: refs/remotes/origin/main");
            assert_eq!(taken.refs["refs/heads/side"], done(&["rev-parse", "side"], &ws).trim());
            // The listing stays the same when git only rewrites the file.
            std::fs::remove_file(ws.join("b.txt")).unwrap();
            std::fs::write(ws.join("a.txt"), "a\n").unwrap();
            done(&["status"], &ws);
            let listing = done(&["ls-files", "-s", "-z"], &ws);
            assert_eq!(taken.index_listing_sha256, Some(hex(&Sha256::digest(listing))));
            assert_eq!((taken.index_marks, taken.sparse_checkout, taken.operation_in_progress), (false, false, false));
            // `git init` makes `info/exclude`; the command changed `config`.
            assert_eq!(taken.files.keys().collect::<Vec<_>>(), ["config", "info/exclude"]);
            let now = |name: &str| hex(&Sha256::digest(std::fs::read(private.git_dir.join(name)).unwrap()));
            assert_eq!(taken.files["info/exclude"], now("info/exclude"));
            assert_ne!(taken.files["config"], now("config"));
        }
    }

    #[test]
    fn the_projects_hooks_run_for_commits_in_the_private_folder() {
        let (_t, ws, root) = repository();
        let hook = ws.join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let private = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Include)).unwrap();
        let commit = ["commit", "-q", "--allow-empty", "-m", "two"];
        assert!(!in_private(&private, &ws, &commit).status.success(), "the hook did not run");
        // The control: without the hook the same commit is made.
        std::fs::remove_file(&hook).unwrap();
        private_says(&private, &ws, &commit);
    }

    #[test]
    fn the_settings_file_has_the_format_first_and_signing_off_last() {
        let (_t, ws, root) = repository();
        done(&["config", "commit.gpgsign", "true"], &ws);
        done(&["config", "tag.gpgsign", "true"], &ws);
        done(&["config", "extensions.worktreeConfig", "true"], &ws);
        done(&["config", "--worktree", "user.email", "tree@example.invalid"], &ws);
        let private = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Include)).unwrap();
        let text = std::fs::read_to_string(private.git_dir.join("config")).unwrap();
        assert!(text.starts_with("[core]\n\trepositoryformatversion = "), "{text}");
        assert!(text.contains("[extensions]\n\tworktreeConfig = true\n"), "{text}");
        assert!(text.find("hooksPath").unwrap() < text.find("[include]").unwrap(), "{text}");
        let says = |name: &str| setting(&private, &ws, name);
        assert_eq!(says("commit.gpgsign"), "false");
        assert_eq!(says("tag.gpgsign"), "false");
        assert_eq!(says("user.email"), "tree@example.invalid");
        assert_eq!(says("tag.forcesignannotated"), "false");
        assert_eq!(says("maintenance.auto"), "false");
        assert_eq!(says("core.splitindex"), "false");
        private_says(&private, &ws, &["commit", "-q", "--allow-empty", "-m", "two"]);
    }

    #[test]
    fn the_owners_hooks_folder_setting_counts() {
        let (_t, ws, root) = repository();
        done(&["config", "core.hooksPath", "myhooks"], &ws);
        let private = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Include)).unwrap();
        assert_eq!(setting(&private, &ws, "core.hookspath"), "myhooks");
    }

    #[test]
    fn a_split_index_is_read_in_the_private_folder() {
        let (_t, ws, root) = repository();
        done(&["update-index", "--split-index"], &ws);
        assert!(!shared_index_files(&ws.join(".git")).unwrap().is_empty(), "the index is split");
        let private = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Copy)).unwrap();
        assert_eq!(private_says(&private, &ws, &["status", "--porcelain"]), "");
    }

    #[test]
    fn a_snapshot_is_read_again_until_it_holds_still() {
        // The value changes during the first copy only.
        // The copy is given what was read before it.
        let value = std::cell::Cell::new(0);
        let copies = std::cell::Cell::new(0);
        let read = |_: &mut u64| Ok(value.get());
        let held = at_one_moment(read, |before, total| {
            assert_eq!(*before, value.get());
            copies.set(copies.get() + 1);
            value.set(1);
            *total += 7;
            Ok(())
        });
        assert_eq!((held, copies.get()), (Ok((1, 7)), 2));
        // It changes during every copy.
        let never = at_one_moment(read, |_, _| {
            value.set(value.get() + 1);
            Ok(())
        });
        assert!(never.unwrap_err().contains("kept changing"));
    }

    #[test]
    fn the_record_says_what_the_index_and_the_repository_are_in_the_middle_of() {
        let (_t, ws, root) = repository();
        let at = ws.join(".git");
        let mut run = 0;
        let mut taken = || {
            run += 1;
            let private = snapshot(&root, &format!("run-{run}"), &ws, &at, &seen(&ws, Settings::Include)).unwrap();
            let r = record(&private);
            (r.index_marks, r.sparse_checkout, r.operation_in_progress)
        };
        for (on, off) in [("--assume-unchanged", "--no-assume-unchanged"), ("--skip-worktree", "--no-skip-worktree")] {
            done(&["update-index", on, "a.txt"], &ws);
            assert_eq!(taken(), (true, false, false), "{on}");
            done(&["update-index", off, "a.txt"], &ws);
        }
        std::fs::write(ws.join("later.txt"), "x\n").unwrap();
        done(&["add", "-N", "later.txt"], &ws);
        assert_eq!(taken(), (true, false, false), "intent to add");
        done(&["reset", "-q"], &ws);
        done(&["config", "core.sparseCheckout", "true"], &ws);
        assert_eq!(taken(), (false, true, false));
        assert!(uses_sparse_checkout(&ws, &at).unwrap());
        done(&["config", "--unset", "core.sparseCheckout"], &ws);
        std::fs::write(at.join("MERGE_HEAD"), done(&["rev-parse", "HEAD"], &ws)).unwrap();
        assert_eq!(taken(), (false, false, true));
        std::fs::remove_file(at.join("MERGE_HEAD")).unwrap();
        assert_eq!(taken(), (false, false, false));
    }

    #[test]
    fn a_repository_that_cannot_be_copied_gets_no_private_folder() {
        let (_t, ws, root) = repository();
        let at = ws.join(".git");
        let take = |run: &str| snapshot(&root, run, &ws, &at, &seen(&ws, Settings::Include));
        let refused = |why: &str| {
            let said = take("run-1").unwrap_err();
            assert!(said.contains(why), "{said}");
            assert!(!root.join("run-1").exists(), "nothing is left");
        };
        std::fs::write(at.join("commondir"), ".\n").unwrap();
        refused("not the git folder of a repository of its own");
        std::fs::remove_file(at.join("commondir")).unwrap();
        done(&["config", "extensions.partialClone", "origin"], &ws);
        refused("extensions.partialclone");
        done(&["config", "--unset", "extensions.partialClone"], &ws);
        std::fs::create_dir(at.join("MERGE_MSG")).unwrap();
        refused("not a plain file");
        std::fs::remove_dir(at.join("MERGE_MSG")).unwrap();
        let elsewhere = ws.parent().unwrap().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(at.join("objects/info/alternates"), format!("{}\n", elsewhere.display())).unwrap();
        refused("outside the workspace");
        let separator = if cfg!(windows) { ';' } else { ':' };
        std::fs::write(at.join("objects/info/alternates"), format!("a{separator}b\n")).unwrap();
        refused("contains");
        std::fs::remove_file(at.join("objects/info/alternates")).unwrap();
        std::fs::create_dir(at.join("lfs")).unwrap();
        refused("Git LFS");
        std::fs::remove_dir(at.join("lfs")).unwrap();
        std::fs::write(at.join("more.cfg"), "[user]\n\tname = x\n").unwrap();
        done(&["config", "include.path", "more.cfg"], &ws);
        refused("include a file of the git folder");
        done(&["config", "--unset", "include.path"], &ws);
        // The control.
        take("run-1").unwrap();
        assert!(take("run-1").is_err(), "one folder per run");
        assert!(root.join("run-1/record.json").exists(), "the first one stays");
        assert!(take("../x").is_err());
    }

    #[test]
    fn kept_folders_go_by_age_and_total_size() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let make_run = |run: &str, bytes: usize| write(&root.join(run).join("repo/data"), &vec![1; bytes]).unwrap();
        make_run("old", 100_000);
        make_run("big", 300_000);
        make_run("new", 100_000);
        make_run("running", 100_000);
        for run in ["old", "big", "new"] {
            keep(root, run).unwrap();
            std::thread::sleep(Duration::from_millis(50));
        }
        let week = Duration::from_secs(7 * 24 * 3600);
        let there = |run: &str| root.join(run).exists();
        sweep(root, SystemTime::now(), week, 10_000_000);
        assert!(there("old") && there("big") && there("new"));
        // The big one does not fit; what is deleted takes no room from the
        // older one.
        sweep(root, SystemTime::now(), week, 250_000);
        assert!(there("old") && !there("big") && there("new") && there("running"));
        sweep(root, SystemTime::now(), week, 150_000);
        assert!(!there("old") && there("new"));
        sweep(root, SystemTime::now() + week + week, week, 10_000_000);
        assert!(!there("new") && there("running"));
    }

    #[cfg(unix)]
    #[test]
    fn a_sparse_file_counts_by_the_space_it_takes() {
        let t = tempfile::tempdir().unwrap();
        write(&t.path().join("run/data"), b"x").unwrap();
        std::fs::OpenOptions::new().write(true).open(t.path().join("run/data")).unwrap().set_len(1 << 30).unwrap();
        keep(t.path(), "run").unwrap();
        sweep(t.path(), SystemTime::now(), Duration::from_secs(3600), 1 << 20);
        assert!(t.path().join("run").exists());
    }

    #[cfg(unix)]
    #[test]
    fn run_folders_are_for_the_owner_alone() {
        use std::os::unix::fs::PermissionsExt;
        let (_t, ws, root) = repository();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let private = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Copy)).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        for dir in [&root, &private.run_dir, &private.git_dir, &private.git_dir.join("info")] {
            assert_eq!(mode(dir), 0o700, "{}", dir.display());
        }
        for file in ["repo/config", "repo/index", "record.json"] {
            assert_eq!(mode(&private.run_dir.join(file)), 0o600, "{file}");
        }
    }

    #[test]
    fn a_run_is_kept_and_discarded_by_its_name_only() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("runs");
        write(&root.join("run-1/data"), b"x").unwrap();
        for name in ["", ".", "..", "../runs", "a/b"] {
            assert!(keep(&root, name).is_err(), "{name}");
            assert!(discard(&root, name).is_err(), "{name}");
        }
        assert!(root.join("run-1/data").exists() && !t.path().join(KEPT).exists() && !root.join(KEPT).exists());
        discard(&root, "run-1").unwrap();
        assert!(!root.join("run-1").exists());
    }

    #[test]
    fn a_record_of_another_version_is_not_read() {
        let (_t, ws, root) = repository();
        let private = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Include)).unwrap();
        assert_eq!(read_record(&private.run_dir).unwrap(), record(&private));
        let mut other = record(&private);
        other.version = RECORD_VERSION + 1;
        std::fs::write(private.run_dir.join("record.json"), serde_json::to_vec(&other).unwrap()).unwrap();
        assert!(read_record(&private.run_dir).unwrap_err().contains("unknown version"));
    }

    #[test]
    fn the_worktrees_own_settings_file_is_copied() {
        let (_t, ws, root) = repository();
        // Any word git reads as yes.
        done(&["config", "extensions.worktreeConfig", "yes"], &ws);
        done(&["config", "core.sparseCheckout", "on"], &ws);
        done(&["config", "--worktree", "user.email", "tree@example.invalid"], &ws);
        let private = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Copy)).unwrap();
        assert!(private.git_dir.join("config.worktree").is_file());
        assert_eq!(setting(&private, &ws, "user.email"), "tree@example.invalid");
        let taken = record(&private);
        assert!(taken.files.contains_key("config.worktree") && taken.sparse_checkout);
    }

    #[test]
    fn a_byte_order_mark_in_the_settings_is_taken() {
        let (_t, ws, root) = repository();
        let config = ws.join(".git/config");
        let mut bytes = b"\xef\xbb\xbf".to_vec();
        bytes.extend(std::fs::read(&config).unwrap());
        std::fs::write(&config, bytes).unwrap();
        let private = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Copy)).unwrap();
        assert_eq!(setting(&private, &ws, "user.name"), "owner");
    }

    #[test]
    fn large_file_tools_and_undefined_filters_get_no_private_folder() {
        let (_t, ws, root) = repository();
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        std::fs::write(ws.join("sub/a.bin"), "x").unwrap();
        done(&["add", "sub/a.bin"], &ws);
        let mut run = 0;
        let mut take = || {
            run += 1;
            snapshot(&root, &format!("run-{run}"), &ws, &ws.join(".git"), &seen(&ws, Settings::Include)).map(|_| ())
        };
        take().unwrap();
        // By the settings alone.
        for key in ["filter.lfs.clean", "lfs.url", "annex.version"] {
            done(&["config", key, "x"], &ws);
            assert!(take().unwrap_err().contains("Git LFS"), "{key}");
            done(&["config", "--unset", key], &ws);
        }
        // By attributes alone, with no tracked file that has them.
        std::fs::write(ws.join(".gitattributes"), "*.psd filter=lfs\n").unwrap();
        assert!(take().unwrap_err().contains("Git LFS"));
        std::fs::remove_file(ws.join(".gitattributes")).unwrap();
        // By an attributes file further down.
        std::fs::write(ws.join("sub/.gitattributes"), "*.bin filter=lfs\n").unwrap();
        assert!(take().unwrap_err().contains("filter `lfs`"));
        // Any other filter: defined by the repository or not.
        std::fs::write(ws.join("sub/.gitattributes"), "*.bin filter=mine\n").unwrap();
        assert!(take().unwrap_err().contains("filter `mine`"));
        done(&["config", "filter.mine.clean", "cat"], &ws);
        take().unwrap();
    }

    #[test]
    fn a_git_folder_git_does_not_use_there_gets_no_private_folder() {
        let (_t, ws, root) = repository();
        done(&["clone", "-q", "--bare", ".", "other.git"], &ws);
        let said = snapshot(&root, "run-1", &ws, &ws.join("other.git"), &seen(&ws, Settings::Include)).unwrap_err();
        assert!(said.contains("not the git folder git uses there"), "{said}");
    }

    #[test]
    fn included_files_are_judged_by_where_they_are() {
        let (_t, ws, root) = repository();
        let at = ws.join(".git");
        std::fs::write(at.join("more.cfg"), "").unwrap();
        let mut run = 0;
        let mut take = |settings: Settings| {
            run += 1;
            snapshot(&root, &format!("run-{run}"), &ws, &at, &seen(&ws, settings)).map(|_| ())
        };
        // Named from the home folder.
        let home = dirs::home_dir().unwrap();
        let normal = |p: &Path| p.components().filter(|c| matches!(c, Component::Normal(_))).map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>();
        let from_home = format!("~{}/{}/more.cfg", "/..".repeat(normal(&home).len()), normal(&at).join("/"));
        done(&["config", "include.path", &from_home], &ws);
        assert!(take(Settings::Include).unwrap_err().contains("include a file of the git folder"), "{from_home}");
        done(&["config", "include.path", "~/no-such-settings-of-a-test"], &ws);
        take(Settings::Include).unwrap();
        done(&["config", "--unset", "include.path"], &ws);
        // A condition on the git folder only holds up where the settings are
        // included.
        for condition in ["gitdir:/nowhere/", "gitdir/i:/nowhere/"] {
            let key = format!("includeIf.{condition}.path");
            done(&["config", &key, "../elsewhere.cfg"], &ws);
            assert!(take(Settings::Include).unwrap_err().contains("gitdir:"), "{condition}");
            done(&["config", "--unset", &key], &ws);
        }
        done(&["config", "includeIf.gitdir:/nowhere/.path", "../elsewhere.cfg"], &ws);
        take(Settings::Copy).unwrap();
    }

    #[test]
    fn paths_in_the_settings_file_are_quoted() {
        let t = tempfile::tempdir().unwrap();
        for value in ["a b", "a#b", "a;b", "a\"b", "a\\b", " a # ; \" \\ "] {
            let file = t.path().join("settings");
            let text = format!("[core]\n\thooksPath = {0}\n[include]\n\tpath = {0}\n", quoted(value).unwrap());
            std::fs::write(&file, text).unwrap();
            for key in ["core.hookspath", "include.path"] {
                let read = done(&["config", "--file", &file.to_string_lossy(), "--null", "--get", key], t.path());
                assert_eq!(read.trim_end_matches('\0'), value, "{key}");
            }
        }
        assert!(quoted("a\nb").is_err() && config_path(Path::new("a\nb")).is_err());

        // A whole snapshot in folders with such names (`;` separates paths on
        // Windows, so no repository may have it there).
        let name = if cfg!(windows) { "w s #" } else { "w s #;" };
        let ws = t.path().join(name);
        std::fs::create_dir_all(&ws).unwrap();
        let ws = crate::sandbox::strip_verbatim_prefix(&std::fs::canonicalize(&ws).unwrap());
        done(&["init", "-q"], &ws);
        done(&["config", "user.name", "owner"], &ws);
        let mut places = seen(&ws, Settings::Include);
        places.hooks = ws.join("ho oks #;");
        let private = snapshot(&t.path().join("runs"), "run-1", &ws, &ws.join(".git"), &places).unwrap();
        assert_eq!(setting(&private, &ws, "user.name"), "owner");
        assert_eq!(setting(&private, &ws, "core.hookspath"), config_path(&places.hooks).unwrap());
    }
}
