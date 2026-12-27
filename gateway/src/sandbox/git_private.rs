//! A private git folder for one sandboxed run: a snapshot of a repository's
//! small state, with the objects borrowed from the repository itself, which
//! stay where they are. Nothing of the repository is locked or changed.
//!
//! `<root>/<run>/repo` is the private folder. The command may write anything
//! there, so no git command of TOOL's ever uses it as its repository. What
//! the repository looked like when it was taken is in `<root>/<run>/record.json`,
//! beside it, where the command cannot write.

use crate::worktrees::{hardened_git, host_git_at};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime};

/// File systems whose files are on this machine, by the type `statfs` gives:
/// ext2/3/4, btrfs, xfs, zfs, tmpfs, f2fs, eCryptfs, bcachefs. Any other type,
/// and one that cannot be told, counts as not local.
const LOCAL_FILE_SYSTEMS: [u32; 8] =
    [0xEF53, 0x9123_683E, 0x5846_5342, 0x2FC1_2FC1, 0x0102_1994, 0xF2F5_2010, 0xF15F, 0xCA45_1A4E];

// The type a test gives the file system, on the test's own thread.
#[cfg(test)]
thread_local! {
    pub(crate) static TEST_FILE_SYSTEM: std::cell::Cell<Option<Option<u32>>> = const { std::cell::Cell::new(None) };
}

#[cfg(target_os = "linux")]
fn file_system_type(dir: &Path) -> Option<u32> {
    let path = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(dir.as_os_str())).ok()?;
    // SAFETY: a zeroed `statfs` is a valid value, and both pointers live
    // through the call.
    let mut found: libc::statfs = unsafe { std::mem::zeroed() };
    let done = unsafe { libc::statfs(path.as_ptr(), &mut found) };
    (done == 0).then_some(found.f_type as u32)
}

/// Why no private folders are made in `dir`, when its file system is not a
/// local one. Private folders are made on Linux only.
pub(crate) fn why_not_local(dir: &Path) -> Option<&'static str> {
    let why = |kind: Option<u32>| {
        let local = kind.is_some_and(|k| LOCAL_FILE_SYSTEMS.contains(&k));
        (!local).then_some("TOOL's data folder is not on a local file system")
    };
    #[cfg(test)]
    if let Some(kind) = TEST_FILE_SYSTEM.with(|t| t.get()) {
        return why(kind);
    }
    #[cfg(target_os = "linux")]
    return why(file_system_type(dir));
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (dir, why);
        None
    }
}

/// Largest single file that is copied.
const MAX_FILE: u64 = 256 << 20;
/// Largest total that is copied for one run.
const MAX_TOTAL: u64 = 512 << 20;
/// Longest one git call may take.
const GIT_LIMIT: Duration = Duration::from_secs(120);
/// How often the repository is read again when it changes while it is read.
const READ_ATTEMPTS: usize = 5;
/// A file that was there when looked at and gone when opened, as a ref's lock
/// file can be: the repository changed while it was read.
const GONE: &str = "a file went away while it was read";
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
    check_plain(git_dir)?;
    // Before git is asked: it is not started at all for some of these.
    check_alternates(workspace, git_dir)?;
    check_git_dir(tree, git_dir)?;
    for dir in ["refs/heads", "refs/tags", "info", "objects/info", "objects/pack"] {
        make(&p.join(dir))?;
    }

    // git is asked once; the files behind HEAD, the refs and the settings are
    // read before that and after the copy is written, so that all of it is of
    // one moment.
    let mut found = None;
    at_one_moment(
        |total| state_of(git_dir, total),
        |_, total| {
            let (head, refs) = (head_of(git_dir, total)?, refs_of(tree)?);
            let settings = settings_of(tree, git_dir, total)?;
            check_in_use(tree, git_dir, &settings)?;
            copy_files(git_dir, p, total)?;
            write_settings(p, git_dir, seen, &settings)?;
            let index = p.join("index");
            let index = index.is_file().then(|| read_index(tree, &index)).transpose()?;
            let tracked = index.as_ref().map(|i| i.paths.as_slice()).unwrap_or_default();
            check_filters(tree, git_dir, &settings, tracked)?;
            found = Some((head, refs, settings, index));
            Ok(())
        },
    )?;
    let (head, refs, settings, index) = found.ok_or("the repository could not be read")?;
    write(&p.join("HEAD"), format!("{head}\n").as_bytes())?;
    write_refs(p, &refs)?;
    borrow_objects(p, &seen.objects)?;

    let index_listing_sha256 = index.as_ref().map(|i| hex(&Sha256::digest(&i.listing)));
    let index_marks = index.is_some_and(|i| i.marks);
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

#[cfg(test)]
thread_local! {
    /// Every git command of this module on this thread.
    static CALLS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// How long each round of `at_one_moment` took, on this thread.
    static ROUNDS: std::cell::RefCell<Vec<Duration>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Run between the look at a file and its opening.
    static BEFORE_OPEN: std::cell::RefCell<Option<Box<dyn FnMut(&Path)>>> = const { std::cell::RefCell::new(None) };
    /// Asked for each file that is opened: an error it gives is taken for the
    /// system's answer.
    static OPEN_ANSWER: std::cell::RefCell<Option<Box<dyn FnMut(&Path) -> Option<std::io::Error>>>> =
        const { std::cell::RefCell::new(None) };
}

thread_local! {
    /// The file or folder the system refused for the moment, and what is said
    /// of it. Cleared before each round of `at_one_moment`.
    static REFUSED: std::cell::RefCell<Option<(PathBuf, String)>> = const { std::cell::RefCell::new(None) };
}

/// Whether the system can give this error for a moment: on Windows while a
/// program replaces, removes or holds the file (5, 32 and 33).
fn for_a_moment(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

/// What is said of a file or folder that could not be read. A refusal that can
/// pass is noted for `at_one_moment`.
fn not_read(path: &Path, e: &std::io::Error) -> String {
    let why = format!("{} could not be read: {e}", path.display());
    if for_a_moment(e) {
        REFUSED.set(Some((path.to_path_buf(), why.clone())));
    }
    why
}

/// The folders and the one file of the git folder that are read through have to
/// be what they look like.
fn check_plain(git_dir: &Path) -> Result<(), String> {
    for (name, folder) in [("info", true), ("objects", true), ("objects/info", true), ("packed-refs", false)] {
        match std::fs::symlink_metadata(git_dir.join(name)) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Ok(m) if (folder && m.is_dir()) || (!folder && m.is_file()) => {}
            _ => return Err(format!("{name} in the git folder is a link or not plain")),
        }
    }
    Ok(())
}

/// git, run in `tree`, has to mean this git folder, and to work in `tree`.
fn check_git_dir(tree: &Path, git_dir: &Path) -> Result<(), String> {
    let said = git(tree, &["rev-parse", "--absolute-git-dir", "--show-toplevel"])?;
    let said = String::from_utf8(said).map_err(|_| "the git folder's path is not text")?;
    let mut said = said.lines();
    let real = |p: &Path| std::fs::canonicalize(p).map_err(|e| format!("{} could not be read: {e}", p.display()));
    if real(Path::new(said.next().unwrap_or_default()))? != real(git_dir)? {
        return Err(format!("{} is not the git folder git uses there", git_dir.display()));
    }
    if real(Path::new(said.next().unwrap_or_default()))? != real(tree)? {
        return Err(format!("git does not use {} as its work tree (core.worktree)", tree.display()));
    }
    Ok(())
}

/// What `read` says, once it says the same before and after `copy`, and the
/// number of bytes of that round. A round in which a file went away or was
/// refused for the moment is one in which the repository changed. When every
/// round ends with the same file refused, the answer is what is said of it.
fn at_one_moment<T: PartialEq>(
    mut read: impl FnMut(&mut u64) -> Result<T, String>,
    mut copy: impl FnMut(&T, &mut u64) -> Result<(), String>,
) -> Result<(T, u64), String> {
    let (mut refused, mut every_time) = (None::<(PathBuf, String)>, true);
    for n in 0..READ_ATTEMPTS {
        REFUSED.set(None);
        let mut now = None;
        let mut total = 0;
        let mut round = || {
            let before = read(&mut total)?;
            copy(&before, &mut total)?;
            Ok::<_, String>((read(&mut 0)? == before).then_some(before))
        };
        #[cfg(test)]
        let started = Instant::now();
        let answer = round();
        #[cfg(test)]
        ROUNDS.with_borrow_mut(|rounds| rounds.push(started.elapsed()));
        match answer {
            Ok(Some(before)) => return Ok((before, total)),
            Ok(None) => {}
            Err(e) if e == GONE => {}
            Err(e) => match REFUSED.take() {
                Some((path, why)) if why == e => now = Some((path, why)),
                _ => return Err(e),
            },
        }
        every_time &= now.as_ref().is_some_and(|(path, _)| n == 0 || refused.as_ref().is_some_and(|(last, _)| last == path));
        refused = now;
    }
    match refused {
        Some((_, why)) if every_time => Err(why),
        _ => Err("the repository kept changing while it was read".into()),
    }
}

fn head_of(git_dir: &Path, total: &mut u64) -> Result<String, String> {
    let head = read_plain(&git_dir.join("HEAD"), total)?.ok_or("the repository has no HEAD")?;
    Ok(String::from_utf8(head).map_err(|_| "HEAD is not text")?.trim_end().to_string())
}

/// The files that say what HEAD, the refs and the settings are, as they are:
/// reading them again shows whether they changed, without another git call.
fn state_of(git_dir: &Path, total: &mut u64) -> Result<Vec<(PathBuf, Option<Vec<u8>>)>, String> {
    let mut state = Vec::new();
    for name in ["HEAD", "packed-refs", "config", "config.worktree"] {
        state.push((git_dir.join(name), read_plain(&git_dir.join(name), total)?));
    }
    let mut folders = vec![git_dir.join("refs")];
    while let Some(folder) = folders.pop() {
        let unreadable = |e: std::io::Error| not_read(&folder, &e);
        let entries = match std::fs::read_dir(&folder) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            entries => entries.map_err(unreadable)?,
        };
        for entry in entries {
            let entry = entry.map_err(unreadable)?;
            let kind = entry.file_type().map_err(unreadable)?;
            let path = entry.path();
            if kind.is_dir() {
                folders.push(path);
            } else if kind.is_symlink() {
                // Where it points, without following it.
                let to = std::fs::read_link(&path).ok().map(|t| t.into_os_string().into_encoded_bytes());
                state.push((path, to));
            } else {
                let bytes = read_plain(&path, total)?;
                state.push((path, bytes));
            }
        }
    }
    state.sort();
    Ok(state)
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
    Ok(read_index(tree, index)?.marks)
}

/// What one call says about an index file.
#[derive(Default)]
struct Index {
    /// As `ls-files -s -z` prints it.
    listing: Vec<u8>,
    paths: Vec<Vec<u8>>,
    marks: bool,
}

fn read_index(tree: &Path, index: &Path) -> Result<Index, String> {
    const ASSUME_UNCHANGED: u32 = 0x8000;
    const INTENT_TO_ADD: u32 = 1 << 29;
    const SKIP_WORKTREE: u32 = 1 << 30;
    let unreadable = "git's listing of the index could not be read";
    let args = ["-c", "sparse.expectFilesOutsideOfPatterns=true", "ls-files", "-s", "--debug", "-z"];
    let out = git_with(tree, &[("GIT_INDEX_FILE", index)], &args)?;
    let mut found = Index::default();
    // Mode, id, stage and path; then five lines about it, which end before the
    // next one.
    let mut parts = out.split(|b| *b == 0);
    let mut entry = parts.next().unwrap_or_default();
    for about in parts {
        let tab = entry.iter().position(|b| *b == b'\t').ok_or(unreadable)?;
        found.listing.extend_from_slice(entry);
        found.listing.push(0);
        found.paths.push(entry[tab + 1..].to_vec());
        let mut lines = about.splitn(6, |b| *b == b'\n');
        let flags = lines
            .nth(4)
            .and_then(|l| std::str::from_utf8(l).ok())
            .and_then(|l| l.split_once("flags: "))
            .and_then(|(_, f)| u32::from_str_radix(f.trim(), 16).ok())
            .ok_or(unreadable)?;
        found.marks |= flags & (ASSUME_UNCHANGED | INTENT_TO_ADD | SKIP_WORKTREE) != 0;
        entry = lines.next().unwrap_or_default();
    }
    if !entry.is_empty() {
        return Err(unreadable.into());
    }
    Ok(found)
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

/// The filter drivers that an attributes file names `set`, `unset` or
/// `unspecified`: `check-attr` prints those like the three states. Read are
/// `info/attributes` and the `.gitattributes` of the folders of tracked files.
fn named_like_a_state(tree: &Path, git_dir: &Path, tracked: &[Vec<u8>]) -> Result<BTreeSet<&'static str>, String> {
    let mut folders = BTreeSet::from([PathBuf::new()]);
    for file in tracked {
        let mut folder = path_of(file);
        while folder.pop() && folders.insert(folder.clone()) {}
    }
    let files = folders.iter().map(|f| tree.join(f).join(".gitattributes")).chain([git_dir.join("info/attributes")]);
    let mut found = BTreeSet::new();
    for file in files {
        // A folder of a tracked file may be gone, or be a file by now.
        if !std::fs::symlink_metadata(&file).is_ok_and(|m| !m.is_dir()) {
            continue;
        }
        let text = read_plain(&file, &mut 0)?.unwrap_or_default();
        for word in String::from_utf8_lossy(&text).split_whitespace() {
            found.extend(["set", "unset", "unspecified"].iter().find(|n| word.strip_prefix("filter=") == Some(**n)).copied());
        }
    }
    Ok(found)
}

/// A path as git prints it.
fn path_of(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    return PathBuf::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(bytes));
    #[cfg(not(unix))]
    return PathBuf::from(String::from_utf8_lossy(bytes).into_owned());
}

/// A filter changes what is stored when a file is added, so every filter a
/// tracked file has must be one the repository's own settings define.
fn check_filters(tree: &Path, git_dir: &Path, settings: &Own, tracked: &[Vec<u8>]) -> Result<(), String> {
    if tracked.is_empty() {
        return Ok(());
    }
    let literal = named_like_a_state(tree, git_dir, tracked)?;
    let mut paths = Vec::new();
    for file in tracked {
        paths.extend_from_slice(file);
        paths.push(0);
    }
    let said = git_run(tree, &[], &["check-attr", "--stdin", "-z", "filter"], Some(paths))?.success("check-attr")?;
    // Path, attribute, value.
    let mut parts = said.split(|b| *b == 0);
    while let (Some(_), Some(_), Some(value)) = (parts.next(), parts.next(), parts.next()) {
        let driver = std::str::from_utf8(value).map_err(|_| "a filter's name is not text")?;
        if matches!(driver, "unspecified" | "set" | "unset") && !literal.contains(driver) {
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
                // `config.worktree` counts over `config`, so the last lines
                // go there too.
                Some(own) => write(&p.join("config.worktree"), &[own.as_slice(), LAST_LINES].concat())?,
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
    config.extend(LAST_LINES);
    write(&p.join("config"), &config)
}

/// Last in the private settings, so that these count. The command has no
/// signing key. Two line ends first: a file may end in a backslash, which
/// joins the next line to its last one.
const LAST_LINES: &[u8] = b"\n\n[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n[core]\n\tsplitIndex = false\n\
    [commit]\n\tgpgSign = false\n[tag]\n\tgpgSign = false\n\tforceSignAnnotated = false\n";

/// The repository's own settings.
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

/// The entries of one `config --show-scope --show-origin --null --list`:
/// (scope, origin, name, value).
fn entries(out: &[u8]) -> Result<Vec<[String; 4]>, String> {
    let text = std::str::from_utf8(out).map_err(|_| "the repository's settings are not text")?;
    let mut parts = text.split_terminator('\0');
    let mut found = Vec::new();
    while let Some(scope) = parts.next() {
        let (Some(origin), Some(entry)) = (parts.next(), parts.next()) else {
            return Err("the repository's settings could not be read".into());
        };
        let (name, value) = entry.split_once('\n').unwrap_or((entry, "true"));
        found.push([scope, origin, name, value].map(String::from));
    }
    Ok(found)
}

/// A yes/no setting as git reads it.
fn git_flag(value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Ok(true),
        "false" | "no" | "off" | "" => Ok(false),
        number => number
            .trim_end_matches(['k', 'm', 'g'])
            .parse::<i64>()
            .map(|n| n != 0)
            .map_err(|_| "a yes/no setting of the repository has another value".to_string()),
    }
}

fn settings_of(tree: &Path, git_dir: &Path, total: &mut u64) -> Result<Own, String> {
    let file = git_dir.join("config");
    let own_file = std::fs::canonicalize(&file).ok();
    // The format, from the settings file itself and not through an include.
    let mut version = String::from("0");
    let (mut worktree_config, mut sparse) = (false, false);
    let mut all = BTreeMap::new();
    let listed = git(tree, &["config", "--list", "--includes", "--show-scope", "--show-origin", "--null"])?;
    for [scope, origin, name, value] in entries(&listed)? {
        if scope != "local" && scope != "worktree" {
            continue;
        }
        let at = tree.join(origin.strip_prefix("file:").unwrap_or(&origin));
        if scope == "local" && own_file.is_some() && std::fs::canonicalize(at).ok() == own_file {
            if name == "core.repositoryformatversion" {
                version = value.clone();
            } else if name == "extensions.worktreeconfig" {
                worktree_config = git_flag(&value)?;
            } else if name.starts_with("extensions.") {
                // Other formats (SHA-256 among them) are not taken over later.
                return Err(format!("the repository uses {name}"));
            }
        }
        if name == "include.path" || (name.starts_with("includeif.") && name.ends_with(".path")) {
            check_include(tree, git_dir, &origin, &value)?;
        }
        // The command's git would follow this from the private folder. Read
        // here as well: TOOL's git may be told its work tree.
        if name == "core.worktree" && std::fs::canonicalize(git_dir.join(&value)).ok() != std::fs::canonicalize(tree).ok() {
            return Err(format!("git does not use {} as its work tree (core.worktree)", tree.display()));
        }
        if name == "core.sparsecheckout" {
            sparse = git_flag(&value)?;
        }
        all.insert(name, value);
    }
    let config = read_plain(&file, total)?.unwrap_or_default();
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
    let skip = if args.first() == Some(&"-c") { 2 } else { 0 };
    git_run(tree, env, args, None)?.success(args.get(skip).unwrap_or(&""))
}

struct Done {
    status: std::process::ExitStatus,
    out: Vec<u8>,
    err: Vec<u8>,
}

impl Done {
    /// git's own message can repeat lines of the repository's files, so it
    /// goes to the gateway's log only.
    fn success(self, what: &str) -> Result<Vec<u8>, String> {
        if !self.status.success() {
            let said = String::from_utf8_lossy(&self.err);
            tracing::warn!(error = %said.trim(), "git {what} failed for a private git folder");
            return Err(format!("git {what} failed; the gateway's log has git's message"));
        }
        Ok(self.out)
    }
}

fn git_run(tree: &Path, env: &[(&str, &Path)], args: &[&str], input: Option<Vec<u8>>) -> Result<Done, String> {
    #[cfg(test)]
    CALLS.with(|c| c.borrow_mut().push(args.join(" ")));
    let mut command = hardened_git(&host_git_at(tree, tree)?).map_err(|e| {
        tracing::warn!(error = %e, "git was not started for a private git folder");
        "git was not started; the gateway's log says why".to_string()
    })?;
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
    let unreadable = |e: std::io::Error| not_read(git_dir, &e);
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
    let failed = |e: std::io::Error| not_read(path, &e);
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(e)),
    };
    if !meta.is_file() {
        return Err(format!("{} is a link or not a plain file", path.display()));
    }
    #[cfg(test)]
    BEFORE_OPEN.with_borrow_mut(|f| {
        if let Some(f) = f {
            f(path)
        }
    });
    let opened = std::fs::File::open(path);
    #[cfg(test)]
    let opened = OPEN_ANSWER.with_borrow_mut(|f| f.as_mut().and_then(|f| f(path))).map_or(opened, Err);
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(GONE.into()),
        // A folder where the file was refuses every time: not for a moment.
        Err(e) if path.is_dir() => return Err(format!("{} could not be read: {e}", path.display())),
        Err(e) => return Err(failed(e)),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(failed)?;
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

/// A file of TOOL's own in a run folder, for the owner alone.
pub(crate) fn note(run_dir: &Path, name: &str, text: &str) -> Result<(), String> {
    write(&run_dir.join(name), text.as_bytes())
}

/// Whether a run wrote objects of its own, looking at names only: a file below
/// `objects` other than in `info`.
fn has_new_objects(objects: &Path) -> bool {
    let Ok(folders) = std::fs::read_dir(objects) else { return false };
    let folders = folders.filter_map(Result::ok).filter(|f| f.file_name() != "info");
    folders.flat_map(|f| std::fs::read_dir(f.path()).into_iter().flatten()).filter_map(Result::ok).next().is_some()
}

/// Delete a run's folder. Links in it are removed, never followed.
fn delete(run_dir: &Path) {
    if has_new_objects(&run_dir.join("repo/objects")) {
        tracing::warn!(folder = %run_dir.display(), "A kept private git folder is deleted; it may hold commits that were never taken over");
    }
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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
        // No housekeeping in the background from setting up.
        done(&["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-qm", "one"], &ws);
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

    fn refusal(root: &Path, ws: &Path) -> String {
        let said = snapshot(root, "run-r", ws, &ws.join(".git"), &seen(ws, Settings::Copy)).unwrap_err();
        assert!(!root.join("run-r").exists(), "nothing is left");
        said
    }

    #[test]
    fn what_git_says_about_a_file_is_not_part_of_the_reason() {
        let (_t, ws, root) = repository();
        std::fs::write(ws.join(".git/packed-refs"), "MARKER-LINE-OF-A-FILE\n").unwrap();
        // The control: git's own message has the line.
        let own = host_git(&["for-each-ref"], &ws);
        assert!(String::from_utf8_lossy(&own.stderr).contains("MARKER-LINE-OF-A-FILE"));
        let said = refusal(&root, &ws);
        assert!(said.contains("failed") && !said.contains("MARKER"), "{said}");
    }

    #[test]
    fn a_work_tree_set_elsewhere_gets_no_private_folder() {
        let (_t, ws, root) = repository();
        // Above the folder: git still finds the repository from inside it.
        let above = ws.parent().unwrap().to_str().unwrap().replace('\\', "/");
        done(&["config", "core.worktree", &above], &ws);
        let said = refusal(&root, &ws);
        assert!(said.contains("work tree"), "{said}");
        // The control: the folder itself, as git reads it from the git folder.
        done(&["--git-dir=.git", "config", "core.worktree", ".."], &ws);
        snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Copy)).unwrap();
    }

    #[test]
    fn what_is_read_through_in_the_git_folder_has_to_be_plain() {
        for (name, folder) in [("info", true), ("objects", true), ("objects/info", true), ("packed-refs", false)] {
            let (_t, ws, root) = repository();
            let at = ws.join(".git").join(name);
            if folder {
                if at.exists() {
                    std::fs::rename(&at, ws.join("moved-away")).unwrap();
                }
                std::fs::write(&at, "").unwrap();
            } else {
                let _ = std::fs::remove_file(&at);
                std::fs::create_dir(&at).unwrap();
            }
            let said = refusal(&root, &ws);
            assert!(said.contains(&format!("{name} in the git folder")), "{name}: {said}");
            #[cfg(unix)]
            if folder && ws.join("moved-away").exists() {
                std::fs::remove_file(&at).unwrap();
                std::os::unix::fs::symlink(ws.join("moved-away"), &at).unwrap();
                let said = refusal(&root, &ws);
                assert!(said.contains(&format!("{name} in the git folder")), "{name}: {said}");
            }
        }
    }

    #[test]
    fn the_last_lines_count_over_the_worktree_settings_too() {
        let (_t, ws, root) = repository();
        done(&["config", "extensions.worktreeConfig", "true"], &ws);
        done(&["config", "--worktree", "commit.gpgsign", "true"], &ws);
        done(&["config", "--worktree", "user.email", "tree@example.invalid"], &ws);
        let private = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Copy)).unwrap();
        assert_eq!(setting(&private, &ws, "commit.gpgsign"), "false");
        assert_eq!(setting(&private, &ws, "user.email"), "tree@example.invalid");
    }

    #[test]
    fn a_filter_named_like_a_state_counts_as_a_filter() {
        for name in ["set", "unset", "unspecified"] {
            let (_t, ws, root) = repository();
            std::fs::create_dir(ws.join("sub")).unwrap();
            std::fs::write(ws.join("sub/b.txt"), "b\n").unwrap();
            done(&["add", "."], &ws);
            std::fs::write(ws.join("sub/.gitattributes"), format!("*.txt filter={name}\n")).unwrap();
            let said = refusal(&root, &ws);
            assert!(said.contains(&format!("filter `{name}`")), "{said}");
            done(&["config", &format!("filter.{name}.clean"), "cat"], &ws);
            snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Copy)).unwrap();
        }
        // The control: the states themselves are no filters.
        let (_t, ws, root) = repository();
        std::fs::write(ws.join(".gitattributes"), "*.txt -filter\n*.md filter\n").unwrap();
        snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Copy)).unwrap();
    }

    #[test]
    fn a_settings_file_ending_in_a_backslash_takes_none_of_the_last_lines() {
        let (_t, ws, root) = repository();
        let file = ws.join(".git/config");
        let mut settings = std::fs::read(&file).unwrap();
        settings.extend_from_slice(b"[user]\n\tnickname = a\\");
        std::fs::write(&file, settings).unwrap();
        let private = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Copy)).unwrap();
        assert_eq!(setting(&private, &ws, "gc.auto"), "0");
    }

    /// The second read of a snapshot sees a change of each of these.
    #[test]
    fn a_change_of_head_refs_or_settings_is_seen() {
        let (_t, ws, _root) = repository();
        let at = ws.join(".git");
        let state = || state_of(&at, &mut 0).unwrap();
        type Change = (&'static str, fn(&Path));
        let changes: [Change; 4] = [
            ("HEAD", |ws| drop(done(&["symbolic-ref", "HEAD", "refs/heads/side"], ws))),
            ("a ref", |ws| drop(done(&["branch", "another"], ws))),
            ("packed refs", |ws| drop(done(&["pack-refs", "--all"], ws))),
            ("settings", |ws| drop(done(&["config", "user.name", "other"], ws))),
        ];
        for (what, change) in changes {
            let before = state();
            assert_eq!(state(), before);
            change(&ws);
            assert_ne!(state(), before, "{what}");
        }
    }

    /// Each git command is two starts (the gateway's git asks for the settings
    /// first), so their number is kept small.
    #[test]
    fn a_snapshot_asks_git_five_times() {
        let (_t, ws, root) = repository();
        CALLS.with(|c| c.borrow_mut().clear());
        let start = Instant::now();
        let private = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Copy)).unwrap();
        let took = start.elapsed();
        let calls = CALLS.with(|c| c.borrow().clone());
        println!("EVIDENCE snapshot: {} git commands, {took:?}: {calls:?}", calls.len());
        assert_eq!(calls.len(), 5, "{calls:?}");
        // The listing that one call gives is the one the take-over compares.
        let listing = index_listing_sha256(&ws, &ws.join(".git/index")).unwrap();
        assert_eq!(record(&private).index_listing_sha256, Some(listing));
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
        // Written through to the disk: the space a file takes may be known late.
        let make_run = |run: &str, bytes: usize| {
            let file = root.join(run).join("repo/data");
            write(&file, &vec![1; bytes]).unwrap();
            std::fs::OpenOptions::new().write(true).open(file).unwrap().sync_all().unwrap();
        };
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

    #[test]
    fn a_lock_file_that_goes_away_while_it_is_read_is_read_again() {
        let (_t, ws, root) = repository();
        let lock = ws.join(".git/refs/heads/main.lock");
        std::fs::write(&lock, "").unwrap();
        let gone = lock.clone();
        BEFORE_OPEN.set(Some(Box::new(move |path: &Path| {
            if path.ends_with("main.lock") {
                std::fs::remove_file(&gone).unwrap();
            }
        })));
        let taken = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Include));
        BEFORE_OPEN.set(None);
        assert!(!lock.exists(), "the file was looked at and removed");
        taken.unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_opened_or_read_for_another_reason_stays_an_error() {
        let (_t, ws, root) = repository();
        let lock = ws.join(".git/refs/heads/main.lock");
        std::fs::write(&lock, "").unwrap();
        // A folder in its place: it is there, and it cannot be read as a file.
        BEFORE_OPEN.set(Some(Box::new(|path: &Path| {
            if path.ends_with("main.lock") && path.is_file() {
                std::fs::remove_file(path).unwrap();
                std::fs::create_dir(path).unwrap();
            }
        })));
        let taken = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Include));
        BEFORE_OPEN.set(None);
        let why = taken.unwrap_err();
        assert!(why.contains("main.lock could not be read"), "{why}");
    }

    /// `refused_in_turn` for `main.lock` alone.
    #[cfg(windows)]
    fn refused_while_read(answers: &[Option<i32>], then: Option<i32>) -> (Result<Private, String>, usize, tempfile::TempDir) {
        refused_in_turn(&["main.lock"], answers, then)
    }

    /// A snapshot while the system gives `answers`, one after the other and
    /// then `then`, each to an opening of the next of `names` (lock files of
    /// branches); also the number of answers given.
    #[cfg(windows)]
    fn refused_in_turn(
        names: &'static [&'static str],
        answers: &[Option<i32>],
        then: Option<i32>,
    ) -> (Result<Private, String>, usize, tempfile::TempDir) {
        let (t, ws, root) = repository();
        for name in names {
            std::fs::write(ws.join(".git/refs/heads").join(name), "").unwrap();
        }
        let opened = std::rc::Rc::new(std::cell::Cell::new(0));
        let (count, answers) = (opened.clone(), answers.to_vec());
        OPEN_ANSWER.set(Some(Box::new(move |path: &Path| {
            let n = count.get();
            if !path.ends_with(names[n % names.len()]) {
                return None;
            }
            count.set(n + 1);
            answers.get(n).copied().unwrap_or(then).map(std::io::Error::from_raw_os_error)
        })));
        let taken = snapshot(&root, "run-1", &ws, &ws.join(".git"), &seen(&ws, Settings::Include));
        OPEN_ANSWER.set(None);
        (taken, opened.get(), t)
    }

    #[cfg(windows)]
    #[test]
    fn a_file_refused_once_is_read_again() {
        for code in [5, 32, 33] {
            let (taken, opened, _t) = refused_while_read(&[Some(code)], None);
            assert!(taken.is_ok() && opened > 1, "{code}: {taken:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_file_refused_in_every_round_is_named() {
        let (taken, opened, _t) = refused_while_read(&[], Some(32));
        let why = taken.unwrap_err();
        assert!(why.contains("main.lock could not be read") && why.contains("os error 32"), "{why}");
        assert_eq!(opened, READ_ATTEMPTS);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_refused_once_and_gone_after_that_is_a_changing_repository() {
        // 2: the file is not there.
        let (taken, opened, _t) = refused_while_read(&[Some(5)], Some(2));
        assert_eq!(taken.unwrap_err(), "the repository kept changing while it was read");
        assert_eq!(opened, READ_ATTEMPTS);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_refused_in_the_last_round_only_is_a_changing_repository() {
        let (taken, opened, _t) = refused_while_read(&[Some(2), Some(2), Some(2), Some(2)], Some(5));
        assert_eq!(taken.unwrap_err(), "the repository kept changing while it was read");
        assert_eq!(opened, READ_ATTEMPTS);
    }

    #[cfg(windows)]
    #[test]
    fn different_files_refused_in_the_rounds_are_a_changing_repository() {
        let (taken, opened, _t) = refused_in_turn(&["main.lock", "other.lock"], &[], Some(5));
        assert_eq!(taken.unwrap_err(), "the repository kept changing while it was read");
        assert_eq!(opened, READ_ATTEMPTS);
    }

    /// Ends the owner's loop, also when the test fails.
    struct Halt<'a>(&'a AtomicBool);
    impl Drop for Halt<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    /// What the private folder holds is of one moment: the owner tags every
    /// commit after making it, so no tag may be ahead of the branch.
    fn of_one_moment(private: &Private, ws: &Path) {
        let taken = record(private);
        assert_eq!(taken.head, "ref: refs/heads/main");
        let main = private_says(private, ws, &["rev-parse", "refs/heads/main"]);
        assert_eq!(taken.refs["refs/heads/main"], main.trim());
        private_says(private, ws, &["cat-file", "-e", "HEAD^{tree}"]);
        assert_eq!(private_says(private, ws, &["for-each-ref", "--no-merged=refs/heads/main", "refs/tags"]), "");
    }

    /// The owner commits and tags, with `pause` after each, while `look` runs.
    /// `look` is given the number of commits made, which panics once the
    /// owner's loop has ended, so that nothing waits for a commit that will not
    /// come.
    fn beside_commits(ws: &Path, pause: Duration, look: impl FnOnce(&dyn Fn() -> usize)) {
        let (stop, made) = (AtomicBool::new(false), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            let owner = scope.spawn(|| {
                for n in 0.. {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    // The owner's git as owners have it: a commit starts
                    // housekeeping in the background, which may hold a lock on
                    // a ref for a moment. Such a command is not counted.
                    let did = |args: &[&str]| {
                        let out = host_git(args, ws);
                        let said = String::from_utf8_lossy(&out.stderr);
                        assert!(out.status.success() || said.contains("lock"), "git {args:?}: {said}");
                        out.status.success()
                    };
                    if did(&["commit", "-q", "--allow-empty", "-m", "more"]) && did(&["tag", &format!("c-{n}")]) {
                        made.fetch_add(1, Ordering::Relaxed);
                    }
                    std::thread::sleep(pause);
                }
            });
            let _halt = Halt(&stop);
            let commits = || {
                assert!(!owner.is_finished(), "the owner's git ended");
                made.load(Ordering::Relaxed)
            };
            let since = Instant::now();
            while commits() == 0 {
                assert!(since.elapsed() < Duration::from_secs(120), "the owner's git made no commit");
                std::thread::sleep(Duration::from_millis(5));
            }
            look(&commits);
        });
    }

    #[test]
    fn beside_commits_without_a_pause_a_folder_is_of_one_moment_or_there_is_none() {
        let (_t, ws, root) = repository();
        // A round takes seconds on some systems, and private folders are made
        // on Linux only.
        let tries = if cfg!(target_os = "linux") { 20 } else { 3 };
        beside_commits(&ws, Duration::ZERO, |commits| {
            let before = commits();
            for n in 0..tries {
                match snapshot(&root, &format!("run-{n}"), &ws, &ws.join(".git"), &seen(&ws, Settings::Include)) {
                    Ok(private) => of_one_moment(&private, &ws),
                    Err(why) => assert_eq!(why, "the repository kept changing while it was read"),
                }
            }
            assert!(commits() > before, "no overlap");
        });
    }

    /// Only on Linux: TOOL makes private folders only there (runs under
    /// bubblewrap). Snapshots are taken until the owner has made four more
    /// commits; on a Windows computer a round took 6 to 9 s, and every one of 5
    /// tries was refused. The figures of the run are written past the test
    /// harness's capture, so that they are in the log when it passes too.
    #[cfg(target_os = "linux")]
    #[test]
    fn beside_an_owner_who_commits_every_second_a_folder_is_made_within_a_few_tries() {
        const PAUSE: Duration = Duration::from_secs(1);
        let (_t, ws, root) = repository();
        beside_commits(&ws, PAUSE, |commits| {
            let (mut refused, mut commits_in_refused, mut without) = (Vec::new(), 0, 0);
            ROUNDS.take();
            let (from, since) = (commits(), Instant::now());
            for n in 0.. {
                let made = commits() - from;
                if made >= 4 {
                    break;
                }
                assert!(
                    since.elapsed() < Duration::from_secs(120),
                    "{made} of 4 commits in 120 s: {n} folders asked for, {without} without one, {} tries refused",
                    refused.len()
                );
                let private = (0..5).find_map(|again| {
                    let name = format!("run-{n}-{again}");
                    let before = commits();
                    let taken = snapshot(&root, &name, &ws, &ws.join(".git"), &seen(&ws, Settings::Include));
                    if taken.is_err() {
                        commits_in_refused += commits() - before;
                    }
                    taken.map_err(|why| refused.push(why)).ok()
                });
                match private {
                    Some(private) => of_one_moment(&private, &ws),
                    None => without += 1,
                }
            }
            let rounds = ROUNDS.take();
            let lengths: Vec<u128> = rounds.iter().map(Duration::as_millis).collect();
            let line = format!(
                "snapshot beside a commit every {PAUSE:?}: rounds of {lengths:?} ms, {} tries refused, {commits_in_refused} commits in them",
                refused.len()
            );
            std::io::Write::write_all(&mut std::io::stderr(), format!("{line}\n").as_bytes()).unwrap();
            assert_eq!(without, 0, "no private folder: {refused:?}");
        });
    }
}
