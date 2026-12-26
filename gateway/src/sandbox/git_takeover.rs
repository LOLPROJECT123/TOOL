//! Take over what a sandboxed run wrote into its private git folder (see
//! `git_private`), after the run's last process has ended.
//!
//! The private folder is data that the command wrote. It is checked and read
//! as plain files, and no git call here uses it, or anything in it, as a
//! repository or object folder. Every git call runs in the owner's repository,
//! so that only the owner's settings are read, through the gateway's hardened
//! git and with a time limit.
//!
//! Only data is taken: objects (each one checked by git), branches, tags,
//! notes, HEAD and the staging area, and only where the owner's repository is
//! still as it was when the run began. Everything else is named in the
//! [`Outcome`], with the command for the owner where one can be given safely.
//!
//! Objects are first received into a folder of the run's own, checked there,
//! and then brought into the repository as one pack of exactly what is needed.
//! The new staging area carries no file times, so the owner's first
//! `git status` afterwards reads every file again.

use super::git_private::{self, Record};
use crate::worktrees::{hardened_git, hardened_git_listed, FilterList, GitAt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// Most entries (files and folders) a private folder may hold.
const MAX_ENTRIES: usize = 100_000;
/// Most bytes all files of a private folder may hold together.
const MAX_BYTES: u64 = 1 << 30;
/// Most bytes one small file (a ref, HEAD, a settings file) may hold.
const MAX_SMALL: u64 = 16 << 20;
/// Most refs a run may have changed.
const MAX_CHANGES: usize = 2000;
/// Longest one git call may take.
const GIT_LIMIT: Duration = Duration::from_secs(120);
/// Longest all calls that receive and check the run's objects may take.
const RECEIVE_LIMIT: Duration = Duration::from_secs(600);
/// Most bytes of packs fed to git over all rounds.
const MAX_FED: u64 = 4 << 30;
/// Fewer objects than this come into the repository loose, from this many on
/// as one pack: git's own fetch does the same below its unpack limit. A pack
/// for every take-over would soon have the owner's git repack.
const UNPACK_BELOW: u32 = 100;
/// Largest pack that comes in loose. A few very large objects come in as a
/// pack: loose, each would lie there on its own until the owner's git packed it.
const UNPACK_MAX_BYTES: u64 = 32 << 20;
/// The lines for objects that did not come into the repository. The first is
/// for a pack that git's check did not pass, and advises nothing.
const CHECK_REFUSED: &str = "git's check of the command's objects did not pass, so they were not brought into this repository";
/// After a check that passed, where the working folder shows what the command
/// committed.
const NOT_WRITTEN_COMMIT: &str = "the command's objects were not brought into this repository. The files are as the command left them: commit them in a normal terminal, or run the command again";
const NOT_WRITTEN: &str = "the command's objects were not brought into this repository: run the command again";

/// For a part that was in the repository already and is not there any more.
const NOT_ALL_THERE: &str = "a part of the command's commits is not in this repository: run the command again";

/// Why the objects of the pack did not come in.
enum NotIn {
    /// git's check of the pack ran and did not pass.
    Refused,
    /// The pack was not checked: the check, or what comes before it, could not
    /// be made.
    Unchecked(String),
    /// The check passed, and the objects could not be written.
    Unwritten(String),
}

/// What is said of a git call that ran and ended with a failure.
fn git_failed(verb: &str) -> String {
    format!("git {verb} failed")
}
/// Most bytes of the run's index file.
const MAX_INDEX: u64 = 256 << 20;
/// Most bytes read from one git call.
const MAX_OUTPUT: u64 = 512 << 20;
/// How long a program may hold the index open before the change is undone.
const RENAME_LIMIT: Duration = Duration::from_secs(2);
/// How long another program's index lock is waited for: another git often
/// holds it only for a moment.
const LOCK_WAIT: Duration = Duration::from_secs(1);
/// The names git itself reads, which no new ref may be reached by.
const SPECIAL_NAMES: [&str; 9] = [
    "HEAD", "FETCH_HEAD", "ORIG_HEAD", "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "REBASE_HEAD", "BISECT_HEAD",
    "AUTO_MERGE",
];
const NO_HARD_LINKS: &str = "this disk cannot make the lock TOOL needs (a hard link), so nothing is taken over here";
/// What a private folder holds after ordinary work; anything else is kept and
/// named.
const KNOWN: [&str; 24] = [
    "HEAD", "config", "config.worktree", "index", "packed-refs", "refs", "objects", "info", "logs", "hooks",
    "shallow", "description", "COMMIT_EDITMSG", "ORIG_HEAD", "FETCH_HEAD", "MERGE_HEAD", "MERGE_MSG", "MERGE_MODE",
    "SQUASH_MSG", "CHERRY_PICK_HEAD", "REVERT_HEAD", "REBASE_HEAD", "AUTO_MERGE", "gc.log",
];
/// Most lines of one kind that an outcome names.
const MAX_LISTED: usize = 50;
/// Where commits go that are not applied. Nothing here is ever deleted by TOOL.
const KEPT_REFS: &str = "refs/tool-kept";

/// Settings files and other files of the private folder whose changes are
/// named and never applied.
const NEVER_APPLIED: [&str; 5] = ["config", "config.worktree", "info/exclude", "info/attributes", "info/sparse-checkout"];

/// A branch, tag or note that was made or moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RefChange {
    pub name: String,
    /// `None` for a new one.
    pub old: Option<String>,
    pub new: String,
    /// The new value does not contain the old one.
    pub rewound: bool,
}

/// A commit that was not applied and is held under `refs/tool-kept`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Kept {
    pub ref_name: String,
    pub id: String,
    pub why: Why,
    pub command: Option<String>,
}

/// Why something was not applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    /// The owner changed the same branch, HEAD or staging area meanwhile.
    OwnerMoved,
    /// Another program holds the index lock.
    IndexLocked,
    /// The owner's staging area has marks, or sparse checkout is on.
    MarksOrSparse,
    /// The owner's staging area could not be kept as it is.
    IndexNotKept,
    /// A merge, rebase, cherry-pick, revert or bisect is not finished.
    InProgress,
    /// The branch is checked out in another worktree.
    OtherWorktree,
    /// The command's staging area cannot be used.
    BadIndex,
    /// A tag that exists is never moved.
    TagExists,
    /// A stash entry.
    Stash,
    /// Git did not accept the change.
    Refused,
    /// Found after the gateway stopped during a run.
    Recovered,
    /// It adds or changes a submodule entry.
    Submodules,
    /// This git is too old to switch a branch safely.
    OldGit,
    /// Another ref is reached by the new one's short name, or git reads that
    /// name as something else.
    NameTaken,
    /// Its entries could not be listed, so it may change a submodule entry.
    NotChecked,
}

/// Something that is named to the owner and not applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Named {
    pub what: String,
    pub command: Option<String>,
}

/// Everything the owner has to be told about one run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Outcome {
    /// Set when nothing at all could be taken: the reason.
    pub nothing_taken: Option<String>,
    pub created: Vec<RefChange>,
    pub moved: Vec<RefChange>,
    /// The new HEAD, when it was switched.
    pub head: Option<String>,
    pub index_updated: bool,
    /// The command changed the staging area and the owner's stayed as it was.
    pub index_left: Option<Why>,
    pub kept: Vec<Kept>,
    /// Deletions, remote-tracking refs, changed settings and the like.
    pub not_applied: Vec<Named>,
    /// What the private folder holds beyond the above.
    pub left_behind: Vec<String>,
    /// New commits with no signature. TOOL signs nothing: sign them yourself
    /// if your project asks for it. Signatures that are there are not
    /// verified.
    pub unsigned_commits: usize,
    /// How many more there are than `not_applied` names.
    pub unlisted: usize,
    /// Where the owner's staging area from before is held, when it held
    /// something that no commit had.
    pub index_before: Option<String>,
    /// The private folder, when it is kept for a while.
    pub folder_kept: Option<PathBuf>,
    /// Set when what an earlier attempt had begun could not be settled: the
    /// run stays unfinished, and this is all that is said of it.
    pub unfinished: Option<&'static str>,
    /// The journal is left for a later gateway start to finish: the folder is
    /// not marked as kept.
    pub for_next_start: bool,
}

impl Outcome {
    fn name(&mut self, what: String, command: Option<String>) {
        if self.not_applied.len() < MAX_LISTED {
            self.not_applied.push(Named { what, command });
        } else {
            self.unlisted += 1;
        }
    }

    fn anything_applied(&self) -> bool {
        !self.created.is_empty() || !self.moved.is_empty() || self.head.is_some() || self.index_updated
    }

    fn anything_left(&self) -> bool {
        self.nothing_taken.is_some()
            || self.index_left.is_some()
            || !self.kept.is_empty()
            || !self.not_applied.is_empty()
            || !self.left_behind.is_empty()
    }
}

/// Said of a run whose unfinished change could not be settled.
const UNFINISHED: &str = "an unfinished change could not be checked; a branch may hold the command's commit while your staging area is from before: check `git status` before the next commit";

/// The steps that change the owner's repository, in order. Each one is written
/// into the run's folder before it is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Step {
    Objects,
    Kept,
    Lock,
    Refs,
    Head,
    Index,
    Others,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Journal {
    step: Step,
    lock: Option<LockId>,
    /// Set before the refs change: what a repeat needs.
    plan: Option<Plan>,
    /// A change that could not be undone may be left.
    #[serde(default)]
    unsettled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Plan {
    /// Name, value before (`None` for a new one), value after.
    refs: Vec<(String, Option<String>, String)>,
    head: Option<(String, String)>,
    /// The lock holds a new index.
    install: bool,
    /// Of the new index's listing.
    listing: Option<String>,
    /// The tree of the staging area that the new index replaces.
    before: Option<String>,
}

/// What tells TOOL's own index lock from any other file of that name: its
/// content, and the file itself (device and inode; on Windows the time the
/// file was made).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LockId {
    sha256: String,
    len: u64,
    file: (u64, u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The run has ended in this gateway.
    Apply,
    /// The gateway stopped during the run: only objects and kept refs.
    Recover,
}

#[cfg(test)]
thread_local! {
    static STOP_AT: std::cell::Cell<Option<Step>> = const { std::cell::Cell::new(None) };
    /// Every git subcommand that was run.
    static CALLS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    pub(crate) static GIT_VERSION: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
    /// In place of `UNPACK_BELOW`, for the tests that are about the pack.
    static UNPACK_BELOW_TEST: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    static LINKS_FAIL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static UNLOCK_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// HEAD's log shows nothing of a call that was just made.
    static NO_HEAD_LOG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What is there after a change was undone cannot be read.
    static UNREAD_AFTER_UNDO: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BETWEEN_LISTS: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
    static LIMITS: std::cell::Cell<Option<Limits>> = const { std::cell::Cell::new(None) };
    static BEFORE_LOCK: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
    static BEFORE_SWITCH: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
    /// Done once, between the unpack and the look for each object.
    static AFTER_UNPACK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    /// The arguments git was handed to unpack with.
    static UNPACK_ARGS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// For each call made, the filters it is told to leave alone.
    static CARRIED: std::cell::RefCell<Vec<Vec<String>>> = const { std::cell::RefCell::new(Vec::new()) };
    /// What the check of the pack ends with, in place of what git says.
    static CHECK_ENDS: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// Calls that fail, each once: what names the call, and whether it is made
    /// all the same before the failure is reported.
    static FAILING: std::cell::RefCell<Vec<(String, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Done once, when the take-over reaches the step.
    static MEANWHILE: std::cell::RefCell<Option<(Step, Box<dyn FnOnce()>)>> = const { std::cell::RefCell::new(None) };
}

/// The next failure for a call with this argument, or (for `update-ref`) with
/// this in its input.
#[cfg(test)]
fn test_failure(args: &[&str], input: &[u8]) -> Option<bool> {
    let fed = |needle: &str| args.contains(&"update-ref") && String::from_utf8_lossy(input).contains(needle);
    FAILING.with_borrow_mut(|all| {
        let at = all.iter().position(|(needle, _)| args.contains(&needle.as_str()) || fed(needle))?;
        Some(all.remove(at).1)
    })
}

fn unpack_below() -> u32 {
    #[cfg(test)]
    if let Some(below) = UNPACK_BELOW_TEST.get() {
        return below;
    }
    UNPACK_BELOW
}

/// How many objects the pack `file` holds, as its header says.
fn objects_in_pack(file: &mut std::fs::File) -> Result<u32, String> {
    let mut header = [0; 12];
    let read = file.read_exact(&mut header).map_err(|e| e.to_string());
    read.map_err(|e| format!("the pack of the command's objects could not be read: {e}"))?;
    let [b'P', b'A', b'C', b'K', _, _, _, _, a, b, c, d] = header else {
        return Err("the pack of the command's objects is not one".into());
    };
    Ok(u32::from_be_bytes([a, b, c, d]))
}

/// Whether a pack of this many objects and bytes comes in loose.
fn goes_loose(objects: u32, bytes: u64) -> bool {
    objects < unpack_below() && bytes <= UNPACK_MAX_BYTES
}

/// The open file, to be read from its start again.
fn rewound(file: &std::fs::File) -> Result<std::fs::File, String> {
    let mut again = file.try_clone().map_err(|e| e.to_string())?;
    again.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    Ok(again)
}

/// The line for a staging area that stays because it could not be held.
fn not_held(tree: &str) -> String {
    format!("the staging area could not be held under {KEPT_REFS} (its tree is {tree}), so it was not replaced")
}

/// The line for a HEAD that stays at the run's place.
fn head_left(new: &str) -> String {
    let place = shown(target(new).unwrap_or(new));
    format!("an unfinished change: HEAD was left on {place}, because its log does not show that TOOL switched it there")
}

/// Why a take-over ended early.
enum Stop {
    /// Nothing can be taken, for this reason.
    Nothing(String),
    /// As if the gateway had stopped here.
    #[cfg(test)]
    Here,
}

impl From<String> for Stop {
    fn from(why: String) -> Self {
        Stop::Nothing(why)
    }
}

/// Take over the run whose folder is `run_dir`, into the repository whose git
/// folder is `git_dir`. Call only once no process of the run is left.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn take_over(run_dir: &Path, git_dir: &Path) -> Outcome {
    run(run_dir, git_dir, Mode::Apply)
}

/// For a run folder found when the gateway starts: finish a change that had
/// begun, remove TOOL's own leftovers, and hold the run's other commits under
/// `refs/tool-kept`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn recover(run_dir: &Path, git_dir: &Path) -> Outcome {
    run(run_dir, git_dir, Mode::Recover)
}

fn run(run_dir: &Path, git_dir: &Path, mode: Mode) -> Outcome {
    let mut out = Outcome::default();
    let taken = Taking::open(run_dir, git_dir, mode)
        // A run that was begun and cannot be opened now is looked at again.
        .inspect_err(|_| out.unfinished = may_have_begun(run_dir).then_some(UNFINISHED))
        .and_then(|mut t| {
            let all = t.all(&mut out);
            t.mark_rewound(&mut out);
            all
        });
    match taken {
        Ok(()) => {}
        // What was taken and what was not is not known.
        Err(Stop::Nothing(why)) if out.unfinished.is_some() => tracing::warn!(why, "An unfinished change could not be settled"),
        // Never "nothing" once something was applied.
        Err(Stop::Nothing(why)) if out.anything_applied() => {
            out.left_behind.push(format!("the rest of the take-over, which stopped: {why}"))
        }
        Err(Stop::Nothing(why)) => out.nothing_taken = Some(why),
        #[cfg(test)]
        Err(Stop::Here) => return out,
    }
    finish_folder(run_dir, &mut out);
    out
}

/// Whether a take-over of this run has begun, or it cannot be told that none
/// has.
pub(crate) fn may_have_begun(run_dir: &Path) -> bool {
    !matches!(std::fs::symlink_metadata(run_dir.join("takeover.json")), Err(e) if e.kind() == ErrorKind::NotFound)
}

/// What is said of a run that was begun and whose record cannot be read.
pub(crate) fn unopened() -> Outcome {
    Outcome { unfinished: Some(UNFINISHED), ..Default::default() }
}

/// Asked before a command is started: the sentence to show when this git can
/// take nothing over and hold nothing, so that no private folder is made.
pub(crate) fn too_old(tree: &Path) -> Option<&'static str> {
    let said = hardened_git(&GitAt::repo(tree)).ok().and_then(|mut command| {
        command.arg("version").stdin(Stdio::null()).stdout(Stdio::piped());
        finish(command, None, "version", GIT_LIMIT).ok()
    });
    #[cfg(test)]
    let said = GIT_VERSION.get().map(|v| v.as_bytes().to_vec()).or(said);
    // `cat-file --batch-command` came with 2.36.
    let enough = said.is_some_and(|said| at_least(&String::from_utf8_lossy(&said), (2, 36)));
    (!enough).then_some("This git is older than 2.36 or does not say its version, so a command here gets read-only git: nothing it commits could be taken over.")
}

/// Asked when a run starts: the sentence to show when the command gets
/// read-only git instead of a private git folder.
pub(crate) fn why_read_only_git(tree: &Path) -> Option<&'static str> {
    if let Some(why) = too_old(tree) {
        return Some(why);
    }
    let listed = hardened_git(&GitAt::repo(tree)).map_err(|e| e.to_string()).and_then(|mut command| {
        command.args(INCLUDES);
        list_included(command, tree, GIT_LIMIT)
    });
    listed.is_err().then_some("The repository's settings could not be listed, or include a file in a way TOOL cannot follow (such as ~user/ or %(prefix)/), so a command here gets read-only git.")
}

/// Lists the settings with the file each one stands in.
const INCLUDES: [&str; 5] = ["config", "--includes", "--show-origin", "--null", "--list"];

/// The files that `command`, a call with `INCLUDES`, says are included.
fn list_included(mut command: std::process::Command, tree: &Path, limit: Duration) -> Result<Vec<PathBuf>, String> {
    // `~` in a path is what git is told it is.
    let home = command.get_envs().find(|(k, _)| *k == "HOME").and_then(|(_, v)| v.map(PathBuf::from)).or_else(dirs::home_dir);
    command.stdin(Stdio::null()).stdout(Stdio::piped());
    let list = finish(command, None, "config", limit)?;
    let mut files = BTreeSet::new();
    let mut parts = list.split(|b| *b == 0);
    while let (Some(origin), Some(entry)) = (parts.next(), parts.next()) {
        let entry = String::from_utf8_lossy(entry);
        let Some((name, value)) = entry.split_once('\n') else { continue };
        if !(name == "include.path" || name.starts_with("includeif.") && name.ends_with(".path")) {
            continue;
        }
        let origin = String::from_utf8_lossy(origin);
        let Some(from) = origin.strip_prefix("file:") else { continue };
        let file = if let Some(rest) = value.strip_prefix("~/") {
            home.as_ref().map(|h| h.join(rest))
        } else if value.starts_with('~') || value.starts_with("%(") {
            None
        } else {
            // Relative to the folder of the file that includes it.
            tree.join(from).parent().map(|folder| folder.join(value))
        };
        files.insert(file.ok_or_else(|| "the settings include a file in a way TOOL cannot follow".to_string())?);
    }
    Ok(files.into_iter().collect())
}

/// Keep the run's folder for a while when something in it was not taken,
/// otherwise delete it. An unfinished one is left as it is, for the next start.
fn finish_folder(run_dir: &Path, out: &mut Outcome) {
    if out.unfinished.is_some() {
        return;
    }
    if out.for_next_start {
        out.folder_kept = Some(run_dir.to_path_buf());
        return;
    }
    let (Some(root), Some(run)) = (run_dir.parent(), run_dir.file_name().and_then(|n| n.to_str())) else { return };
    if out.anything_left() {
        match git_private::keep(root, run) {
            Ok(()) => out.folder_kept = Some(run_dir.to_path_buf()),
            Err(e) => tracing::warn!(error = %e, "A private git folder could not be marked as kept"),
        }
    } else if let Err(e) = git_private::discard(root, run) {
        tracing::warn!(error = %e, "A private git folder could not be deleted");
    }
}

/// One take-over.
struct Taking<'a> {
    run_dir: &'a Path,
    git_dir: &'a Path,
    tree: &'a Path,
    private: PathBuf,
    /// TOOL's own folder beside the private one, for copies and new files.
    work: PathBuf,
    /// The run's name.
    name: String,
    record: Record,
    mode: Mode,
    journal: Journal,
    /// The journal of an earlier attempt.
    earlier: Option<Journal>,
    /// The new commits whose entries could not be listed.
    unchecked: std::cell::RefCell<BTreeSet<String>>,
    /// A change of this try may be left: it could not be changed back.
    unsettled: bool,
    /// Until when objects may be received.
    deadline: Option<Instant>,
    /// The repository's filter names, for the calls of this take-over.
    filters: FilterList,
}

/// What the command left in the private folder.
struct Left {
    head: String,
    refs: BTreeMap<String, String>,
    /// Names whose value differs from the snapshot.
    changed: Vec<String>,
    stashes: Vec<String>,
    /// The listing of the command's index; `Err` when it cannot be used.
    index: Result<Option<Vec<u8>>, ()>,
    index_changed: bool,
    /// Files of `NEVER_APPLIED` that differ from what was written.
    files_changed: Vec<String>,
    behind: Vec<String>,
    in_progress: bool,
}

impl<'a> Taking<'a> {
    fn open(run_dir: &'a Path, git_dir: &'a Path, mode: Mode) -> Result<Self, Stop> {
        plain_dir(run_dir)?;
        let record_file = run_dir.join("record.json");
        plain_file(&record_file)?;
        // Refuses a record of a version it does not know.
        let record: Record = git_private::read_record(run_dir)?;
        if git_dir.file_name() != Some(std::ffi::OsStr::new(".git")) {
            return Err(Stop::Nothing("the git folder is not the .git folder of a working folder".into()));
        }
        if record.git_dir != git_dir {
            return Err(Stop::Nothing("the run's record is of another repository".into()));
        }
        plain_dir(git_dir)?;
        let tree = git_dir.parent().ok_or_else(|| "the git folder has no folder above it".to_string())?;
        let name = run_dir.file_name().and_then(|n| n.to_str()).filter(|n| safe_word(n) && !n.contains(['/', '.']));
        let name = name.ok_or_else(|| "the run's name cannot be used in a ref".to_string())?.to_string();
        let private = run_dir.join("repo");
        let work = run_dir.join("takeover");
        // A folder with a journal was begun: it is finished, never begun again.
        let journal_file = run_dir.join("takeover.json");
        let earlier: Option<Journal> = match std::fs::symlink_metadata(&journal_file) {
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            _ => {
                plain_file(&journal_file)?;
                let bytes = read_capped(&journal_file, MAX_SMALL)?;
                Some(serde_json::from_slice(&bytes).map_err(|_| "the run's journal cannot be read".to_string())?)
            }
        };
        let mode = if earlier.is_some() { Mode::Recover } else { mode };
        let journal = earlier.clone().unwrap_or(Journal { step: Step::Objects, lock: None, plan: None, unsettled: false });
        Ok(Taking { run_dir, git_dir, tree, private, work, name, record, mode, journal, earlier, deadline: None, unchecked: Default::default(), unsettled: false, filters: Default::default() })
    }

    fn empty_work(&self) -> Result<(), Stop> {
        match std::fs::symlink_metadata(&self.work) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            _ => {
                plain_dir(&self.work)?;
                std::fs::remove_dir_all(&self.work).map_err(|e| format!("the run's work folder could not be emptied: {e}"))?;
            }
        }
        std::fs::create_dir(&self.work).map_err(|e| format!("the run's work folder could not be made: {e}"))?;
        Ok(())
    }

    /// Write `step` into the run's folder, to disk, before it is taken.
    fn step(&mut self, step: Step) -> Result<(), Stop> {
        self.journal.step = step;
        let json = serde_json::to_vec(&self.journal).map_err(|e| e.to_string())?;
        let next = self.run_dir.join("takeover.next");
        let written = std::fs::File::create(&next)
            .and_then(|mut f| f.write_all(&json).and_then(|()| f.sync_all()))
            .and_then(|()| std::fs::rename(&next, self.run_dir.join("takeover.json")));
        #[cfg(unix)]
        let written = written.and_then(|()| std::fs::File::open(self.run_dir)?.sync_all());
        written.map_err(|e| format!("the run's journal could not be written: {e}"))?;
        self.point(step)
    }

    /// A place where a test stops as if the gateway had.
    fn point(&self, _step: Step) -> Result<(), Stop> {
        self.meanwhile(_step);
        #[cfg(test)]
        {
            if _step == Step::Head {
                BEFORE_SWITCH.with_borrow_mut(|f| {
                    if let Some(f) = f {
                        f()
                    }
                });
            }
            #[cfg(unix)]
            if std::env::var("TAKEOVER_KILL_AT").is_ok_and(|at| at == format!("{_step:?}")) {
                // SAFETY: raise has no preconditions.
                unsafe { libc::raise(libc::SIGKILL) };
            }
            if STOP_AT.get() == Some(_step) {
                return Err(Stop::Here);
            }
        }
        Ok(())
    }

    /// A place where a test changes something beside the take-over.
    fn meanwhile(&self, _step: Step) {
        #[cfg(test)]
        {
            let due = MEANWHILE.with_borrow_mut(|m| if m.as_ref().is_some_and(|(at, _)| *at == _step) { m.take() } else { None });
            if let Some((_, happen)) = due {
                happen();
            }
        }
    }

    /// What an earlier attempt had begun.
    fn finish(&mut self, earlier: &Journal, out: &mut Outcome) -> Result<(), Stop> {
        self.remove_unfinished_pack();
        if earlier.unsettled {
            out.left_behind.push("an unfinished change: check `git status` before the next commit".into());
        }
        if let Some(lock) = &earlier.lock {
            // The name the lock was made under.
            remove_own_lock(&self.git_dir.join(format!("tool-index-{}", self.name)), lock);
        }
        let lock_file = self.git_dir.join("index.lock");
        let (Some(plan), true) = (&earlier.plan, matches!(earlier.step, Step::Refs | Step::Others)) else {
            if let Some(lock) = &earlier.lock {
                remove_own_lock(&lock_file, lock);
            }
            return Ok(());
        };
        let ours = earlier.lock.as_ref().is_some_and(|l| lock_id(&lock_file).as_ref() == Some(l));
        let index = self.git_dir.join("index");
        // By its bytes, or by what it lists when git has rewritten it since.
        // `untold`: git could not list it and TOOL's lock is not there, so it
        // is not known whether the new staging area is in.
        let mut untold = None;
        let mut installed = plan.install
            && (earlier.lock.as_ref().is_some_and(|l| file_sha(&index).as_ref() == Some(&l.sha256))
                || match self.owners_listing() {
                    Ok(listed) => listed.map(|l| sha(&l)) == plan.listing,
                    Err(why) => {
                        untold = (!ours).then_some(why);
                        false
                    }
                });
        let (refs, head) = match (self.owners_refs(), self.owners_head()) {
            (Ok(refs), Ok(head)) => (refs, head),
            (Err(why), _) | (_, Err(why)) => {
                // Nothing can be compared. TOOL's lock goes all the same, and
                // the refs go back if git answers by now.
                if let Some(lock) = &earlier.lock {
                    remove_own_lock(&lock_file, lock);
                }
                if earlier.step == Step::Refs && plan.install && !installed && untold.is_none() && self.move_back(plan, out).is_ok() {
                    out.left_behind.push("an unfinished change: it could not be checked, so it was not finished".into());
                    return self.report(plan, installed, out);
                }
                return Err(why);
            }
        };
        let mut finishing = earlier.step == Step::Refs && (ours || installed);
        let odd = plan.refs.iter().find(|(n, old, new)| refs.get(n) != Some(new) && refs.get(n) != old.as_ref());
        let odd_head = plan.head.as_ref().is_some_and(|(old, new)| head != *old && head != *new);
        if finishing && (odd.is_some() || odd_head) {
            let what = odd.map_or("HEAD".to_string(), |o| shown(&o.0));
            out.left_behind.push(format!("an unfinished change: {what} was changed meanwhile, so it was left"));
            finishing = false;
        }
        // The checks made before the lock, asked again, for what is still to do.
        let pending = plan.refs.iter().any(|(n, _, new)| refs.get(n) != Some(new))
            || plan.head.as_ref().is_some_and(|(_, new)| head != *new);
        let mut refused = false;
        if finishing && (pending || plan.install && !installed) {
            // A question git cannot be asked counts as a no, so that the lock
            // and the refs are settled all the same.
            let not_asked = |stop: Stop| {
                match stop {
                    Stop::Nothing(why) => tracing::warn!(why, "An unfinished change could not be checked"),
                    #[cfg(test)]
                    Stop::Here => {}
                }
                "it could not be checked"
            };
            let head = plan.head.iter().map(|(_, new)| new).filter(|new| is_id(new));
            let new: BTreeSet<&str> = plan.refs.iter().map(|(_, _, new)| new).chain(head).map(String::as_str).collect();
            let no = match self.in_the_way(plan) {
                Ok(None) => match self.all_there(&new) {
                    Ok(there) => (!there).then_some("a part of it is not in the repository"),
                    Err(stop) => Some(not_asked(stop)),
                },
                Ok(said) => said,
                Err(stop) => Some(not_asked(stop)),
            };
            if let Some(why) = no {
                let then = if installed { "check `git status`" } else { "it was not finished" };
                out.left_behind.push(format!("an unfinished change: {why}, so {then}"));
                (finishing, refused) = (false, true);
            }
        }
        // Held before the index goes in: without it no index goes in.
        if finishing && plan.install && !installed {
            if let Some(tree) = plan.before.as_deref().filter(|tree| self.hold_index_before(tree).is_none()) {
                out.left_behind.push(not_held(tree));
                (finishing, refused) = (false, true);
            }
        }
        if finishing {
            let lines: String = plan
                .refs
                .iter()
                .filter(|(n, _, new)| refs.get(n) != Some(new))
                .map(|(n, old, new)| match old {
                    Some(old) => format!("update {n} {new} {old}\n"),
                    None => format!("create {n} {new}\n"),
                })
                .collect();
            let done = (lines.is_empty() || self.update_refs(&lines).is_ok())
                && plan.head.as_ref().filter(|(_, new)| head != *new).is_none_or(|(old, new)| self.switch_head(old, new).is_ok());
            if !done {
                out.left_behind.push("an unfinished change, which git did not accept: check `git status`".into());
                finishing = false;
            }
        }
        if ours {
            let wanted = finishing && plan.install;
            if wanted {
                self.meanwhile(Step::Index);
            }
            match &earlier.lock {
                Some(lock) if wanted && self.install_index(lock) => installed = true,
                Some(lock) => {
                    if wanted && lock_id(&lock_file).as_ref() != Some(lock) {
                        out.left_behind.push("an unfinished change: TOOL's index lock was gone, so the staging area was not changed".into());
                    }
                    remove_own_lock(&lock_file, lock);
                }
                None => {}
            }
        } else if earlier.step == Step::Refs && !installed {
            out.left_behind.push("an unfinished change: TOOL's index lock was gone".into());
        }
        // Never the branch moved with the staging area from before: the next
        // commit would take the run's changes out again.
        if earlier.step == Step::Refs && (plan.install || refused) && !installed {
            // Nor moved back under a staging area that may be the new one.
            if let Some(why) = untold {
                return Err(why);
            }
            self.move_back(plan, out)?;
        }
        self.report(plan, installed, out)
    }

    /// Say what of `plan` is in the owner's repository.
    fn report(&self, plan: &Plan, installed: bool, out: &mut Outcome) -> Result<(), Stop> {
        let (refs, head) = (self.owners_refs()?, self.owners_head()?);
        for (name, old, new) in plan.refs.iter().filter(|(n, _, new)| refs.get(n) == Some(new)) {
            self.applied(name, old.as_deref(), new, out);
        }
        if let Some((_, new)) = plan.head.as_ref().filter(|(_, new)| head == *new) {
            out.head = Some(new.clone());
        }
        out.index_updated = installed;
        if let Some(tree) = plan.before.as_deref().filter(|_| installed) {
            out.index_before = self.hold_index_before(tree);
            if out.index_before.is_none() {
                out.left_behind.push(format!("the staging area from before, the tree {tree}, which could not be held under {KEPT_REFS}"));
            }
        }
        Ok(())
    }

    /// What says no to finishing `plan` now.
    fn in_the_way(&self, plan: &Plan) -> Result<Option<&'static str>, Stop> {
        if git_private::operation_in_progress(self.git_dir) {
            return Ok(Some("a merge, rebase, cherry-pick, revert or bisect is not finished"));
        }
        let mut branches: BTreeSet<&str> = plan.refs.iter().map(|(n, ..)| n.as_str()).collect();
        branches.extend(target(&self.record.head));
        if let Some((old, new)) = &plan.head {
            branches.extend([target(old), target(new)].into_iter().flatten());
        }
        if branches.iter().any(|b| self.in_use(b)) {
            return Ok(Some("a rebase or bisect is working on one of its branches"));
        }
        if std::fs::symlink_metadata(self.git_dir.join("worktrees")).is_ok()
            && self.checked_out_elsewhere()?.iter().any(|b| branches.contains(b.as_str()))
        {
            return Ok(Some("one of its branches is checked out in another worktree"));
        }
        let refs = self.owners_refs()?;
        if plan.refs.iter().any(|(n, old, _)| old.is_none() && name_taken(refs.keys(), n)) {
            return Ok(Some("another ref has a new one's short name"));
        }
        Ok(None)
    }

    /// TOOL's lock, which holds the new index, becomes the index: only while
    /// the file of that name is TOOL's own. Tried for a while: another program
    /// may have the index open.
    fn install_index(&self, lock: &LockId) -> bool {
        let lock_file = self.git_dir.join("index.lock");
        let started = Instant::now();
        loop {
            let ours = lock_id(&lock_file).as_ref() == Some(lock);
            if ours && std::fs::rename(&lock_file, self.git_dir.join("index")).is_ok() {
                return true;
            }
            if !ours || started.elapsed() > RENAME_LIMIT {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    /// Move HEAD and the refs of `plan` that are at their new values back,
    /// each only while it still is. What the owner's own state holds in place
    /// (a rebase or bisect, another worktree, HEAD standing on it, or what
    /// HEAD's log shows) stays and is named, and that settles it. `Err` when
    /// git could not be asked or did not take a change.
    fn move_back(&self, plan: &Plan, out: &mut Outcome) -> Result<(), Stop> {
        let back = self.try_move_back(plan, out);
        if !matches!(back, Ok(true)) {
            out.left_behind.push("an unfinished change: check `git status` before the next commit".into());
        }
        back.map(|_| ())
    }

    /// `move_back`; `Ok(true)` when all of it is back.
    fn try_move_back(&self, plan: &Plan, out: &mut Outcome) -> Result<bool, Stop> {
        let (refs, head) = (self.owners_refs()?, self.owners_head()?);
        let back = plan.head.as_ref().filter(|(_, new)| head == *new);
        // Only a switch that HEAD's log shows to be TOOL's, and to be the last
        // thing that happened to HEAD, is undone. Not between branches of
        // which one is gone.
        let logged = match back {
            Some((old, new)) if [old, new].iter().all(|at| target(at).is_none_or(|b| refs.contains_key(b))) => {
                self.head_logged_last(old)?
            }
            _ => false,
        };
        let ours = back.filter(|_| logged);
        if let (Some((_, new)), None) = (back, ours) {
            out.left_behind.push(head_left(new));
        }
        // A switch git does not take is reported after the branches.
        let switched = ours.map_or(Ok(()), |(old, new)| self.switch_head(new, old));
        let head_back = back.is_none() || ours.is_some();
        let elsewhere = self.elsewhere_now()?;
        let head = self.owners_head()?;
        let Some(worked_on) = self.being_worked_on() else {
            return Err(Stop::Nothing("it cannot be told what a rebase or bisect works on".into()));
        };
        let mut lines = String::new();
        let mut stood_on = false;
        // A branch HEAD has come to stand on is not moved.
        let stands_on = target(&head).filter(|name| target(&self.record.head) != Some(*name));
        for (n, old, new) in plan.refs.iter().filter(|(n, _, new)| refs.get(n) == Some(new)) {
            let held = if worked_on.contains(n) {
                Some("a rebase or bisect has it")
            } else if stands_on == Some(n.as_str()) {
                stood_on = true;
                Some("HEAD stands on it")
            } else if elsewhere.contains(n) && target(&head) != Some(n.as_str()) {
                Some("it is checked out in another worktree")
            } else {
                None
            };
            if let Some(why) = held {
                out.left_behind.push(format!("an unfinished change: {} was left where the run put it, because {why}", shown(n)));
                continue;
            }
            lines.push_str(&match old {
                Some(old) => format!("update {n} {old} {new}\n"),
                None => format!("delete {n} {new}\n"),
            });
        }
        if !lines.is_empty() {
            self.update_refs(&lines)?;
        }
        switched?;
        Ok(head_back && !stood_on)
    }

    /// Hold the tree of the owner's staging area: the ref's name, or `None`
    /// when git did not take it.
    fn hold_index_before(&self, tree: &str) -> Option<String> {
        let name = format!("{KEPT_REFS}/{}/index-before", self.name);
        self.update_refs(&format!("update {name} {tree}\n")).is_ok().then_some(name)
    }
    fn applied(&self, name: &str, old: Option<&str>, new: &str, out: &mut Outcome) {
        let change = RefChange { name: name.to_string(), old: old.map(str::to_string), new: new.to_string(), rewound: false };
        if old.is_none() { &mut out.created } else { &mut out.moved }.push(change);
    }

    /// Which of the moved refs no longer contain their old value. Asked at the
    /// end: nothing here needs the lock.
    fn mark_rewound(&self, out: &mut Outcome) {
        for change in &mut out.moved {
            let Some(old) = &change.old else { continue };
            change.rewound = self.git(&[], &["merge-base", "--is-ancestor", old, &change.new], &[]).is_err();
        }
    }

    /// The pack this run was bringing in, when it did not get its index: only
    /// when it holds the beginning of the pack the run made.
    fn remove_unfinished_pack(&self) {
        let pack = self.pack_file();
        if std::fs::symlink_metadata(pack.with_extension("idx")).is_ok() {
            return;
        }
        let (Ok(mut theirs), Ok(mut own)) = (open_plain(&pack), open_plain(&self.work.join("final.pack"))) else { return };
        let (mut a, mut b) = ([0; 65536], [0; 65536]);
        loop {
            let Ok(n) = theirs.read(&mut a) else { return };
            if n == 0 {
                break;
            }
            if own.read_exact(&mut b[..n]).is_err() || a[..n] != b[..n] {
                return;
            }
        }
        drop(theirs);
        if let Err(e) = std::fs::remove_file(&pack) {
            tracing::warn!(error = %e, "An unfinished pack of TOOL's could not be removed");
        }
    }

    fn pack_file(&self) -> PathBuf {
        self.git_dir.join("objects").join("pack").join(format!("pack-tool-{}.pack", self.name))
    }

    fn all(&mut self, out: &mut Outcome) -> Result<(), Stop> {
        if self.mode == Mode::Recover {
            self.remove_left_probe();
        }
        if let Some(earlier) = self.earlier.clone() {
            self.finish(&earlier, out).inspect_err(|_| out.unfinished = Some(UNFINISHED))?;
        }
        // What these hold is not in git, so nothing that refers to it is taken.
        if ["lfs", "annex"].iter().any(|d| std::fs::symlink_metadata(self.private.join(d)).is_ok()) {
            return Err(Stop::Nothing("the command stored files with Git LFS or git-annex".into()));
        }
        check_folder(&self.private, MAX_ENTRIES, MAX_BYTES)?;
        self.empty_work()?;
        let left = self.read_left()?;
        out.left_behind.extend(left.behind.clone());
        self.name_files(&left, out)?;
        self.name_deletions(&left, out);
        // The normal case: nothing to bring over, so nothing is written.
        if left.changed.is_empty() && left.stashes.is_empty() && !left.index_changed && left.head == self.record.head {
            return Ok(());
        }
        if left.changed.len() > MAX_CHANGES || left.stashes.len() > MAX_CHANGES {
            return Err(Stop::Nothing("the command changed too many refs".into()));
        }

        self.step(Step::Objects)?;
        let head_at_start = self.record.head.clone();
        let unit: BTreeSet<&str> = [target(&head_at_start), target(&left.head)].into_iter().flatten().collect();
        let mut look = self.look(&unit)?;
        let (submodules, mut objects) = self.receive(&left, &look, out)?;

        self.step(Step::Kept)?;
        // What was in the repository already may have gone since it was asked
        // for. Asked once more before the first ref moves.
        if !self.all_there(&self.tips(&left))? {
            return Err(Stop::Nothing(NOT_ALL_THERE.into()));
        }
        for (n, id) in left.stashes.iter().enumerate() {
            let command = (!submodules.contains(id)).then(|| format!("git stash store {id}"));
            self.hold(&format!("stash-{}", n + 1), id, Why::Stash, command, out)?;
        }
        if self.mode == Mode::Recover {
            return self.hold_everything(&left, Why::Recovered, &submodules, out);
        }
        let done = self.apply(&left, &unit, &mut look, &submodules, &mut objects, out);
        // What could not be applied is still held.
        if matches!(done, Err(Stop::Nothing(_))) && self.hold_everything(&left, Why::Refused, &submodules, out).is_err() {
            out.left_behind.push("commits of the run that could not be held".into());
        }
        done
    }

    fn apply(
        &mut self,
        left: &Left,
        unit: &BTreeSet<&str>,
        look: &mut Look,
        submodules: &BTreeSet<String>,
        objects: &mut Objects,
        out: &mut Outcome,
    ) -> Result<(), Stop> {
        let in_unit = |n: &String| unit.contains(n.as_str());
        if left.index_changed || left.head != self.record.head || left.changed.iter().any(in_unit) {
            self.can_lock()?;
            self.unit(left, unit, look, submodules, objects, out)?;
        }
        self.step(Step::Others)?;
        // Asked again: a worktree may have been added by now.
        look.elsewhere = self.elsewhere_now()?;
        for name in left.changed.iter().filter(|n| !in_unit(n)) {
            self.one_ref(left, name, look, submodules, out)?;
        }
        Ok(())
    }

    /// The two files of `can_lock`, when a kill left them: empty ones only.
    fn remove_left_probe(&self) {
        for name in [format!("tool-link-{}", self.name), format!("tool-link-{}-2", self.name)] {
            let file = self.git_dir.join(name);
            if std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file() && m.len() == 0) {
                let _ = std::fs::remove_file(file);
            }
        }
    }

    /// The index lock is a hard link: tried out before any of the work that
    /// ends in one.
    fn can_lock(&self) -> Result<(), Stop> {
        let first = self.git_dir.join(format!("tool-link-{}", self.name));
        let second = self.git_dir.join(format!("tool-link-{}-2", self.name));
        let remove = || [&first, &second].map(|f| drop(std::fs::remove_file(f)));
        remove();
        let made = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&first)
            .and_then(|_| std::fs::hard_link(&first, &second));
        remove();
        #[cfg(test)]
        let made = if LINKS_FAIL.get() { Err(std::io::Error::other("no links")) } else { made };
        made.map_err(|e| {
            tracing::warn!(error = %e, "A hard link could not be made");
            Stop::Nothing(NO_HARD_LINKS.into())
        })
    }

    fn read_left(&self) -> Result<Left, Stop> {
        let p = &self.private;
        if std::fs::symlink_metadata(p.join("reftable")).is_ok() {
            return Err(Stop::Nothing("the command changed how refs are stored".into()));
        }
        let head = read_small(&p.join("HEAD"))?.ok_or_else(|| "the command removed HEAD".to_string())?;
        let head = head.trim_end().to_string();
        if !(is_id(&head) || head.strip_prefix("ref: ").is_some_and(|t| t.starts_with("refs/heads/") && valid_name(t))) {
            return Err(Stop::Nothing("HEAD is not in the usual form".into()));
        }
        let refs = private_refs(p)?;
        let names: BTreeSet<&String> = self.record.refs.keys().chain(refs.keys()).collect();
        let changed: Vec<String> =
            names.into_iter().filter(|n| self.record.refs.get(*n) != refs.get(*n)).cloned().collect();

        // Stash entries made during the run: the private folder starts
        // without logs, so every line of this one is the run's.
        let before = self.record.refs.get("refs/stash");
        let mut stashes: Vec<String> = Vec::new();
        let log = read_small(&p.join("logs/refs/stash"))?.unwrap_or_default();
        for id in log.lines().filter_map(|l| l.split(' ').nth(1)).chain(refs.get("refs/stash").map(String::as_str)) {
            if is_id(id) && before.map(String::as_str) != Some(id) && !stashes.iter().any(|s| s == id) {
                stashes.push(id.to_string());
            }
        }

        let index_file = p.join("index");
        let mut same_index = false;
        let index = match std::fs::symlink_metadata(&index_file) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            // The bytes of the owner's own index: it holds nothing to take.
            _ if file_sha(&index_file).is_some_and(|c| file_sha(&self.git_dir.join("index")) == Some(c)) => {
                same_index = true;
                Ok(None)
            }
            _ => {
                let copy = self.work.join("index.command");
                std::fs::write(&copy, read_capped(&index_file, index_limit())?)
                    .map_err(|e| format!("the command's index could not be read: {e}"))?;
                match self.git(&[("GIT_INDEX_FILE", &copy)], &["ls-files", "-s", "-z"], &[]) {
                    Ok(listing) => Ok(Some(listing)),
                    Err(_) => Err(()),
                }
            }
        };
        let index_changed = match &index {
            Ok(listing) => !same_index && listing.as_ref().map(|l| sha(l)) != self.record.index_listing_sha256,
            Err(()) => true,
        };

        let mut files_changed = Vec::new();
        for name in NEVER_APPLIED {
            let now = read_small_bytes(&p.join(name))?.map(|b| sha(&b));
            if now != self.record.files.get(name).cloned() {
                files_changed.push(name.to_string());
            }
        }

        let mut behind = Vec::new();
        let in_progress = git_private::operation_in_progress(p);
        if in_progress {
            behind.push("a merge, rebase, cherry-pick, revert or bisect that was not finished".to_string());
        }
        if std::fs::read_dir(p.join("hooks")).is_ok_and(|mut d| d.next().is_some()) {
            behind.push("hooks".to_string());
        }
        if read_small_bytes(&p.join("shallow"))?.map(|b| sha(&b)) != self.record.files.get("shallow").cloned() {
            behind.push("a change of the shallow history".to_string());
        }
        let unreadable = |e: std::io::Error| format!("the private folder could not be read: {e}");
        for entry in std::fs::read_dir(p).map_err(unreadable)? {
            let name = entry.map_err(unreadable)?.file_name().to_string_lossy().into_owned();
            let known = KNOWN.contains(&name.as_str())
                || ["branches", "remotes"].contains(&name.as_str())
                || name.starts_with("sharedindex.")
                || name.ends_with(".lock")
                // Folders of an unfinished operation are named above.
                || (in_progress && ["rebase-merge", "rebase-apply", "sequencer", "BISECT_LOG", "BISECT_START"].contains(&name.as_str()));
            if !known && behind.len() < MAX_LISTED {
                behind.push(format!("an item named {}", shown(&name)));
            }
        }
        Ok(Left { head, refs, changed, stashes, index, index_changed, files_changed, behind, in_progress })
    }

    /// Name the settings the command set, and the other files it changed. No
    /// command is given for any of them.
    fn name_files(&self, left: &Left, out: &mut Outcome) -> Result<(), Stop> {
        for file in &left.files_changed {
            if !file.starts_with("config") {
                out.name(format!("changes to {file}"), None);
                continue;
            }
            let mut named = 0;
            if self.private.join(file).is_file() {
                let copy = self.work.join("settings");
                std::fs::write(&copy, read_capped(&self.private.join(file), MAX_SMALL)?)
                    .map_err(|e| format!("a settings file could not be read: {e}"))?;
                let copy = copy.to_string_lossy().into_owned();
                // Reading a file as data: includes are not followed.
                let theirs = self.git(&[], &["config", "--file", &copy, "--null", "--list"], &[]);
                let own = self.git(&[], &["config", "--local", "--includes", "--null", "--list"], &[])?;
                let own: BTreeSet<&[u8]> = own.split(|b| *b == 0).collect();
                match theirs {
                    Ok(theirs) => {
                        for entry in theirs.split(|b| *b == 0).filter(|e| !e.is_empty() && !own.contains(e)) {
                            if let Some(what) = setting(entry) {
                                out.name(what, None);
                                named += 1;
                            }
                        }
                    }
                    Err(_) => out.left_behind.push(format!("a {file} that cannot be read")),
                }
            }
            if named == 0 {
                out.name(format!("changes to {file}"), None);
            }
        }
        Ok(())
    }

    fn name_deletions(&self, left: &Left, out: &mut Outcome) {
        for name in &left.changed {
            if left.refs.contains_key(name) || name == "refs/stash" {
                continue;
            }
            let command = |verb: &str, short: &str| safe_word(short).then(|| format!("{verb} {short}"));
            let command = if let Some(short) = name.strip_prefix("refs/heads/") {
                command("git branch -D", short)
            } else if let Some(short) = name.strip_prefix("refs/tags/") {
                command("git tag -d", short)
            } else {
                None
            };
            out.name(format!("deleted {}", shown(name)), command);
        }
        if left.changed.iter().any(|n| n == "refs/stash") && !left.refs.contains_key("refs/stash") {
            out.name("removed stash entries".into(), None);
        }
    }

    /// The owner's repository as it is now: the bytes first, the questions
    /// after, so that equal bytes under the lock mean the answers still hold.
    fn look(&self, unit: &BTreeSet<&str>) -> Result<Look, Stop> {
        // The included files are listed again after reading: one that came to
        // include another in between would not be in the list.
        let mut tries = 0;
        let (state, included) = loop {
            let mut state = self.state(unit, &[])?;
            let included = self.included()?;
            #[cfg(test)]
            BETWEEN_LISTS.with_borrow_mut(|f| {
                if let Some(f) = f {
                    f()
                }
            });
            state.extend(included_state(&included)?);
            if self.included()? == included {
                break (state, included);
            }
            tries += 1;
            if tries == 3 {
                return Err(Stop::Nothing("the settings kept changing while they were read".into()));
            }
        };
        let refs = self.owners_refs()?;
        let elsewhere = self.elsewhere_now()?;
        Ok(Look { state, included, refs, elsewhere })
    }

    /// Receive the command's objects into a folder of the run's own, checked
    /// by git there, and bring what is needed into the repository. A pack is
    /// one unit and the loose objects together are one; units may need each
    /// other, so they are tried again, at most once per unit. Returns the new
    /// commits that add or change a submodule entry, and the process that
    /// answers about objects.
    fn receive(&mut self, left: &Left, look: &Look, out: &mut Outcome) -> Result<(BTreeSet<String>, Objects), Stop> {
        self.deadline = Some(Instant::now() + self.receive_limit());
        let from = self.private.join("objects");
        let loose_folder = self.work.join("loose");
        let incoming = self.work.join("incoming");
        let failed = |e: std::io::Error| format!("the command's objects could not be read: {e}");
        std::fs::create_dir_all(&loose_folder).map_err(failed)?;
        std::fs::create_dir_all(incoming.join("pack")).map_err(failed)?;
        let mut loose = String::new();
        let mut packs = Vec::new();
        for entry in std::fs::read_dir(&from).into_iter().flatten() {
            let entry = entry.map_err(failed)?;
            let Some(first) = entry.file_name().to_str().map(str::to_string) else { continue };
            if first == "pack" {
                for pack in std::fs::read_dir(entry.path()).map_err(failed)? {
                    let path = pack.map_err(failed)?.path();
                    if path.extension().is_some_and(|x| x == "pack") {
                        packs.push(path);
                    }
                }
            } else if first.len() == 2 && is_hex(&first) && entry.path().is_dir() {
                for object in std::fs::read_dir(entry.path()).map_err(failed)? {
                    let object = object.map_err(failed)?;
                    let Some(rest) = object.file_name().to_str().map(str::to_string) else { continue };
                    let id = format!("{first}{rest}");
                    if !is_id(&id) {
                        continue;
                    }
                    std::fs::create_dir_all(loose_folder.join(&first)).map_err(failed)?;
                    let bytes = read_capped(&object.path(), MAX_BYTES)?;
                    std::fs::write(loose_folder.join(&first).join(&rest), bytes).map_err(failed)?;
                    loose.push_str(&id);
                    loose.push('\n');
                }
            }
        }
        packs.sort();
        // `None` is the set of loose objects.
        let mut waiting: Vec<Option<PathBuf>> = packs.into_iter().map(Some).collect();
        if !loose.is_empty() {
            waiting.push(None);
        }
        let env = self.incoming_env();
        let env: Vec<(&str, &Path)> = env.iter().map(|(k, v)| (*k, v.as_path())).collect();
        let mut fed = 0;
        for _ in 0..waiting.len() {
            let before = waiting.len();
            waiting.retain(|unit| {
                let done = match unit {
                    Some(pack) => open_plain(pack).and_then(|file| {
                        fed += file.metadata().map_or(MAX_FED, |m| m.len());
                        if fed > self.fed_limit() {
                            return Err("too much to receive".into());
                        }
                        self.git_streamed(&env, &["index-pack", "--strict", "--stdin"], file, None)
                    }),
                    None => {
                        let pack = self.work.join("loose.pack");
                        self.pack_up(&[("GIT_OBJECT_DIRECTORY", &loose_folder)], loose.as_bytes(), &pack)
                            .and_then(|()| open_plain(&pack))
                            .and_then(|file| self.git_streamed(&env, &["unpack-objects", "--strict", "-q"], file, None))
                    }
                };
                done.is_err()
            });
            if waiting.is_empty() || waiting.len() == before {
                // What did not come in is judged by the completeness check.
                break;
            }
        }
        let mut objects = self.objects(&env)?;

        // Every commit that could be applied or held is there with all it
        // needs, and these are the objects the repository does not reach.
        let tips = self.tips(left);
        let mut names = String::new();
        if !tips.is_empty() {
            let input = beyond(look, tips.iter().copied());
            let listed = self.git(&env, &["rev-list", "--objects", "--stdin"], input.as_bytes());
            let listed = listed.map_err(|_| Stop::Nothing("some of the command's objects are missing or were not accepted".into()))?;
            names = String::from_utf8_lossy(&listed).into_owned();
        }
        let submodules = self.submodule_tips(left, &env, &mut objects)?;
        self.count_unsigned(left, look, &names, &env, &mut objects, out)?;
        self.bring_in(left, names, &mut objects)?;
        self.deadline = None;
        Ok((submodules, objects))
    }

    /// git's environment for the run's own object folder, with the
    /// repository's objects behind it.
    fn incoming_env(&self) -> [(&'static str, PathBuf); 2] {
        [
            ("GIT_OBJECT_DIRECTORY", self.work.join("incoming")),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", self.git_dir.join("objects")),
        ]
    }

    /// `pack-objects` of the objects `names` lists, into the file `to`.
    fn pack_up(&self, env: &[(&str, &Path)], names: &[u8], to: &Path) -> Result<(), String> {
        let list = to.with_extension("list");
        let failed = |e: std::io::Error| format!("the objects could not be packed: {e}");
        std::fs::write(&list, names).map_err(failed)?;
        let file = std::fs::File::create(to).map_err(failed)?;
        self.git_streamed(env, &["pack-objects", "--stdout", "-q"], open_plain(&list)?, Some(file))
    }

    /// The commits the run offers: new branch, tag and note values, stashes and
    /// a detached HEAD.
    fn tips<'t>(&self, left: &'t Left) -> BTreeSet<&'t str> {
        let mut tips: BTreeSet<&str> = left.stashes.iter().map(String::as_str).collect();
        for name in &left.changed {
            if let Some(new) = left.refs.get(name).filter(|v| is_id(v)) {
                tips.insert(new);
            }
        }
        if is_id(&left.head) {
            tips.insert(&left.head);
        }
        tips
    }

    /// Whether all that `tips` reach and no ref reaches is in the repository
    /// itself, without the run's folder. git asks for each object. `Err` when
    /// git could not be asked.
    fn all_there(&self, tips: &BTreeSet<&str>) -> Result<bool, Stop> {
        if tips.is_empty() {
            return Ok(true);
        }
        let input: String = tips.iter().map(|tip| format!("{tip}\n")).collect();
        let args = ["rev-list", "--objects", "--quiet", "--stdin", "--not", "--all"];
        match self.git(&[], &args, input.as_bytes()) {
            Ok(_) => Ok(true),
            Err(why) if why == git_failed("rev-list") => Ok(false),
            Err(why) => Err(why.into()),
        }
    }

    /// Why a commit among those is held.
    fn why_held(&self, id: &str) -> Why {
        match self.unchecked.borrow().contains(id) {
            true => Why::NotChecked,
            false => Why::Submodules,
        }
    }

    /// The new commits that have a submodule entry which the value before (or
    /// else HEAD's, when the run began) does not have, and those whose folders
    /// could not be read, which are noted. Only trees that differ are read.
    fn submodule_tips(&self, left: &Left, env: &[(&str, &Path)], objects: &mut Objects) -> Result<BTreeSet<String>, Stop> {
        let start = match target(&self.record.head) {
            Some(branch) => self.record.refs.get(branch).cloned(),
            None => Some(self.record.head.clone()),
        };
        let mut found = BTreeSet::new();
        for tip in self.tips(left) {
            let name = left.changed.iter().find(|n| left.refs.get(*n).is_some_and(|v| v == tip));
            let base = name.and_then(|n| self.record.refs.get(n)).or(start.as_ref());
            let listed = adds_submodule(objects, base.map(String::as_str), tip);
            #[cfg(test)]
            let listed = match test_failure(&[tip], &[]) {
                Some(_) => Err("a failure of this test".to_string()),
                None => listed,
            };
            let held = listed.unwrap_or_else(|_| {
                self.unchecked.borrow_mut().insert(tip.to_string());
                true
            });
            // An answer that was not read whole leaves the process out of step.
            if self.unchecked.borrow().contains(tip) {
                *objects = self.objects(env)?;
            }
            if held {
                found.insert(tip.to_string());
            }
        }
        Ok(found)
    }

    /// Bring into the repository exactly what is needed: of what the tips reach
    /// and what only the command's staging area names, the objects the
    /// repository does not have. They are put into one pack first, which comes
    /// in loose or as it is by its number of objects and its size.
    fn bring_in(&mut self, left: &Left, listed: String, incoming: &mut Objects) -> Result<(), Stop> {
        let mut owner = self.objects(&[])?;
        let mut names = String::new();
        for line in listed.lines() {
            if owner.info(line.split(' ').next().unwrap_or_default())?.is_none() {
                names.push_str(line);
                names.push('\n');
            }
        }
        if let Ok(Some(listing)) = &left.index {
            for id in staged_ids(listing).lines() {
                // What neither folder has leaves the index not taken.
                if owner.info(id)?.is_none() && incoming.info(id)?.is_some() {
                    names.push_str(id);
                    names.push('\n');
                }
            }
        }
        drop(owner);
        if names.is_empty() {
            return Ok(());
        }
        let env = self.incoming_env();
        let env: Vec<(&str, &Path)> = env.iter().map(|(k, v)| (*k, v.as_path())).collect();
        let pack = self.work.join("final.pack");
        self.pack_up(&env, names.as_bytes(), &pack)?;
        self.put_objects(&pack, &names).map_err(|why| {
            let (line, why) = match why {
                // git's own words are in the log already.
                NotIn::Refused => (CHECK_REFUSED, git_failed("index-pack")),
                NotIn::Unchecked(why) => (NOT_WRITTEN, why),
                NotIn::Unwritten(why) => (self.not_written(left), why),
            };
            tracing::warn!(why, "A take-over's objects did not come into the repository");
            Stop::Nothing(line.into())
        })
    }

    /// The objects of the pack into the repository. The file is opened once:
    /// what is counted, checked and written is read through that one handle.
    fn put_objects(&self, pack: &Path, names: &str) -> Result<(), NotIn> {
        let mut file = open_plain(pack).map_err(NotIn::Unchecked)?;
        let size = file.metadata().map_err(|e| NotIn::Unchecked(e.to_string()))?.len();
        let count = objects_in_pack(&mut file).map_err(NotIn::Unchecked)?;
        // All of it is checked before the first object is written there.
        self.check_pack(rewound(&file).map_err(NotIn::Unchecked)?)?;
        let again = rewound(&file).map_err(NotIn::Unwritten)?;
        let written = if goes_loose(count, size) { self.write_loose(again, names) } else { self.write_pack(again) };
        written.map_err(NotIn::Unwritten)
    }

    /// git's check of the whole pack, as `write_pack` has it, in TOOL's own
    /// folder. For objects that arrive loose this is the only check of
    /// `.gitmodules` and `.gitattributes` content that is made before they are
    /// in the repository (`unpack-objects` ends its own after writing): it
    /// stays.
    fn check_pack(&self, pack: std::fs::File) -> Result<(), NotIn> {
        let folder = self.work.join("checked");
        std::fs::create_dir_all(folder.join("pack")).map_err(|e| NotIn::Unchecked(e.to_string()))?;
        let into = folder.join("pack").join("pack-checked.pack").to_string_lossy().into_owned();
        let objects = self.git_dir.join("objects");
        let env = [("GIT_OBJECT_DIRECTORY", folder.as_path()), ("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects.as_path())];
        let done = self.git_streamed(&env, &["index-pack", "--strict", "--stdin", &into], pack, None);
        #[cfg(test)]
        let done = match CHECK_ENDS.take() {
            Some(why) => Err(why),
            None => done,
        };
        done.map_err(|why| if why == git_failed("index-pack") { NotIn::Refused } else { NotIn::Unchecked(why) })
    }

    /// The pack's objects as loose objects of the repository, flushed to disk
    /// as a pack is, and each of `names` asked for afterwards. git writes what
    /// an object names before the object, so a write that stops leaves nothing
    /// that lacks a part; what nothing points at is git's own to prune.
    fn write_loose(&self, pack: std::fs::File, names: &str) -> Result<(), String> {
        let args = ["-c", "core.fsync=loose-object", "unpack-objects", "--strict", "-q"];
        self.git_streamed(&[], &args, pack, None)?;
        #[cfg(test)]
        if let Some(meanwhile) = AFTER_UNPACK.take() {
            meanwhile();
        }
        let mut owner = self.objects(&[])?;
        for line in names.lines() {
            if owner.info(line.split(' ').next().unwrap_or_default())?.is_none() {
                return Err("an object is not there after it was written".into());
            }
        }
        Ok(())
    }

    /// The pack as one of the repository's.
    fn write_pack(&self, pack: std::fs::File) -> Result<(), String> {
        let into = self.pack_file();
        std::fs::create_dir_all(into.parent().unwrap_or(self.git_dir)).map_err(|e| e.to_string())?;
        let into = into.to_string_lossy().into_owned();
        let done = self.git_streamed(&[], &["index-pack", "--strict", "--stdin", &into], pack, None);
        if done.is_err() {
            self.remove_unfinished_pack();
        }
        done
    }

    /// What the owner is told when the objects did not come in. A commit
    /// in a terminal is named only when the working folder shows the command's
    /// work on the branch it would go to.
    fn not_written(&self, left: &Left) -> &'static str {
        let here = target(&self.record.head);
        let committable = self.mode == Mode::Apply
            && left.head == self.record.head
            && left.stashes.is_empty()
            && left.changed.iter().all(|name| here == Some(name.as_str()));
        if committable {
            NOT_WRITTEN_COMMIT
        } else {
            NOT_WRITTEN
        }
    }

    /// Count the new commits without a signature, from their headers.
    fn count_unsigned(
        &self,
        left: &Left,
        look: &Look,
        listed: &str,
        env: &[(&str, &Path)],
        objects: &mut Objects,
        out: &mut Outcome,
    ) -> Result<(), Stop> {
        // Stash entries are not counted; without any, the list above serves.
        let other;
        let listed = if left.stashes.is_empty() {
            listed
        } else {
            let tips = left.changed.iter().filter_map(|n| left.refs.get(n)).chain([&left.head]).filter(|v| is_id(v));
            let input = beyond(look, tips.map(String::as_str));
            other = String::from_utf8_lossy(&self.git(env, &["rev-list", "--stdin"], input.as_bytes())?).into_owned();
            &other
        };
        // A line with an id alone names a commit; trees and blobs have a path.
        for id in listed.lines().filter(|l| is_id(l)) {
            if let Some((kind, body)) = objects.contents(id)? {
                out.unsigned_commits += usize::from(kind == "commit" && !signed(&body));
            }
        }
        Ok(())
    }

    /// Put `id` under `refs/tool-kept/<run>/<rest>`.
    fn hold(&self, rest: &str, id: &str, why: Why, command: Option<String>, out: &mut Outcome) -> Result<(), Stop> {
        let ref_name = format!("{KEPT_REFS}/{}/{rest}", self.name);
        if out.kept.iter().any(|k| k.ref_name == ref_name && k.id == id) {
            return Ok(());
        }
        match self.update_refs(&format!("update {ref_name} {id}\n")) {
            Ok(()) => out.kept.push(Kept { ref_name, id: id.to_string(), why, command }),
            Err(_) => out.left_behind.push(format!("the commit {id}, which could not be held under {KEPT_REFS}")),
        }
        Ok(())
    }

    /// Hold a ref the command set. No command: applying it is the owner's
    /// decision.
    fn hold_ref(&self, name: &str, id: &str, why: Why, out: &mut Outcome) -> Result<(), Stop> {
        let rest = name.strip_prefix("refs/").unwrap_or(name);
        let usual = ["heads/", "tags/", "notes/", "remotes/"].iter().any(|p| rest.starts_with(p));
        // Apart from TOOL's own names, such as HEAD and stash-N.
        let rest = if usual { rest.to_string() } else { format!("other/{rest}") };
        self.hold(&rest, id, why, None, out)
    }

    /// Hold the commit the command's HEAD stands at.
    fn hold_head(&self, id: &str, why: Why, submodules: &BTreeSet<String>, out: &mut Outcome) -> Result<(), Stop> {
        // Merging it brings the run's commits to where the owner is, when
        // that is what stood in the way. Not for one of `submodules`, which has a
        // submodule change or could not be checked for one.
        let merge = matches!(
            why,
            Why::OwnerMoved
                | Why::IndexLocked
                | Why::MarksOrSparse
                | Why::IndexNotKept
                | Why::InProgress
                | Why::BadIndex
                | Why::Recovered
                | Why::Refused
                | Why::OldGit
                | Why::NameTaken
        );
        let command = (merge && !submodules.contains(id)).then(|| format!("git merge {KEPT_REFS}/{}/HEAD", self.name));
        self.hold("HEAD", id, why, command, out)
    }

    /// After a stop: hold what the repository does not have.
    fn hold_everything(&self, left: &Left, why: Why, submodules: &BTreeSet<String>, out: &mut Outcome) -> Result<(), Stop> {
        let refs = self.owners_refs()?;
        for name in left.changed.iter().filter(|n| *n != "refs/stash") {
            if let Some(id) = left.refs.get(name).filter(|v| is_id(v) && refs.get(name) != Some(v)) {
                self.hold_ref(name, id, why, out)?;
            }
        }
        let head = self.owners_head()?;
        let at = match target(&head) {
            Some(branch) => refs.get(branch).cloned(),
            None => Some(head.clone()),
        };
        if let Some(id) = self.commit_of_head(left).filter(|id| at.as_ref() != Some(id)) {
            self.hold_head(&id, why, submodules, out)?;
        }
        let index = self.owners_listing()?.map(|l| sha(&l));
        let command = left.index.as_ref().ok().and_then(|l| l.as_ref()).map(|l| sha(l));
        if left.index_changed && index != command {
            out.index_left = Some(why);
        }
        Ok(())
    }

    /// The commit the command's HEAD stands at, when the run changed it.
    fn commit_of_head(&self, left: &Left) -> Option<String> {
        let at = |head: &str, refs: &BTreeMap<String, String>| match target(head) {
            Some(branch) => refs.get(branch).cloned(),
            None => Some(head.to_string()),
        };
        let now = at(&left.head, &left.refs).filter(|v| is_id(v))?;
        (Some(&now) != at(&self.record.head, &self.record.refs).as_ref()).then_some(now)
    }

    /// The branches of other worktrees. Without a folder of linked worktrees
    /// there is only this one, and git is not asked.
    fn elsewhere_now(&self) -> Result<BTreeSet<String>, Stop> {
        match std::fs::symlink_metadata(self.git_dir.join("worktrees")) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(BTreeSet::new()),
            _ => self.checked_out_elsewhere(),
        }
    }

    fn checked_out_elsewhere(&self) -> Result<BTreeSet<String>, Stop> {
        let list = self.git(&[], &["worktree", "list", "--porcelain", "-z"], &[])?;
        let mut found = BTreeSet::new();
        let mut worktree = 0;
        for line in String::from_utf8_lossy(&list).split('\0') {
            if line.starts_with("worktree ") {
                worktree += 1;
            } else if let Some(branch) = line.strip_prefix("branch ").filter(|_| worktree > 1) {
                found.insert(branch.to_string());
            }
        }
        Ok(found)
    }

    /// The branches that a rebase or bisect, here or in a linked worktree,
    /// will write or return to. `None` when a file that would say so cannot be
    /// read.
    fn being_worked_on(&self) -> Option<BTreeSet<String>> {
        let mut folders = vec![self.git_dir.to_path_buf()];
        match std::fs::read_dir(self.git_dir.join("worktrees")) {
            Ok(entries) => {
                for entry in entries {
                    folders.push(entry.ok()?.path());
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        let mut found = BTreeSet::new();
        for folder in folders {
            let read = |name: &str| read_small(&folder.join(name)).ok();
            for name in ["rebase-merge/head-name", "rebase-apply/head-name"] {
                if let Some(text) = read(name)? {
                    found.insert(text.trim_end().to_string());
                }
            }
            // The further branches of `rebase --update-refs`.
            if let Some(text) = read("rebase-merge/update-refs")? {
                found.extend(text.lines().filter(|l| l.starts_with("refs/")).map(str::to_string));
            }
            if let Some(text) = read("BISECT_START")? {
                found.insert(format!("refs/heads/{}", text.trim_end()));
            }
        }
        Some(found)
    }

    /// A rebase or bisect has this branch, or it cannot be told.
    fn in_use(&self, name: &str) -> bool {
        self.being_worked_on().is_none_or(|branches| branches.contains(name))
    }

    /// The owner's refs as they are now.
    fn owners_refs(&self) -> Result<BTreeMap<String, String>, Stop> {
        let out = self.git(&[], &["for-each-ref", "--format=%(refname) %(objectname)"], &[])?;
        Ok(String::from_utf8_lossy(&out).lines().filter_map(|l| l.split_once(' ')).map(|(n, i)| (n.into(), i.into())).collect())
    }

    fn owners_head(&self) -> Result<String, Stop> {
        Ok(read_small(&self.git_dir.join("HEAD"))?.unwrap_or_default().trim_end().to_string())
    }

    /// The listing of the owner's index, or `None` when there is none.
    fn owners_listing(&self) -> Result<Option<Vec<u8>>, Stop> {
        let index = self.git_dir.join("index");
        match std::fs::symlink_metadata(&index) {
            Ok(_) => Ok(Some(self.git(&[("GIT_INDEX_FILE", &index)], &["ls-files", "-s", "-z"], &[])?)),
            Err(_) => Ok(None),
        }
    }

    /// The branch that HEAD stands on, the branch it is switched to, HEAD
    /// itself and the staging area are taken together or not at all.
    fn unit(
        &mut self,
        left: &Left,
        unit: &BTreeSet<&str>,
        look: &mut Look,
        submodules: &BTreeSet<String>,
        objects: &mut Objects,
        out: &mut Outcome,
    ) -> Result<(), Stop> {
        let mut result = self.try_unit(left, unit, look, submodules, objects, out)?;
        if result.is_err() {
            self.forget_try(out)?;
        }
        // Something changed while this was being prepared: prepare once more.
        if result == Err(Why::OwnerMoved) {
            *look = self.look(unit)?;
            result = self.try_unit(left, unit, look, submodules, objects, out)?;
            if result.is_err() {
                self.forget_try(out)?;
            }
        }
        let Err(why) = result else { return Ok(()) };
        for name in left.changed.iter().filter(|n| unit.contains(n.as_str())) {
            if let Some(id) = left.refs.get(name).filter(|v| is_id(v)) {
                self.hold_ref(name, id, why, out)?;
            }
        }
        if let Some(id) = self.commit_of_head(left) {
            self.hold_head(&id, why, submodules, out)?;
        }
        if left.index_changed {
            out.index_left = Some(why);
        }
        if why == Why::Submodules {
            out.left_behind.push("a change of a submodule entry, which is not applied".into());
        }
        if why == Why::NotChecked {
            out.left_behind.push("a change that could not be checked for submodule entries, which is not applied".into());
        }
        if left.head != self.record.head {
            let command = target(&left.head)
                .and_then(|t| t.strip_prefix("refs/heads/"))
                .filter(|b| safe_word(b) && !matches!(why, Why::Submodules | Why::NotChecked))
                .map(|b| format!("git switch {b}"));
            out.name("a switch to another branch or commit".into(), command);
        }
        Ok(())
    }

    /// After a try that changed nothing, the journal no longer says that a
    /// change had begun. After a change that could not be undone it stays.
    fn forget_try(&mut self, out: &mut Outcome) -> Result<(), Stop> {
        if self.unsettled {
            out.for_next_start = true;
            self.journal.unsettled = true;
            return self.step(self.journal.step);
        }
        if out.anything_applied() || self.journal.lock.is_none() && self.journal.plan.is_none() {
            return Ok(());
        }
        // Its lock could not be removed: recovery needs the id to remove it.
        let lock_file = self.git_dir.join("index.lock");
        if self.journal.lock.as_ref().is_some_and(|lock| lock_id(&lock_file).as_ref() == Some(lock)) {
            out.for_next_start = true;
            return Ok(());
        }
        (self.journal.lock, self.journal.plan) = (None, None);
        self.step(Step::Kept)
    }

    fn try_unit(
        &mut self,
        left: &Left,
        unit: &BTreeSet<&str>,
        look: &Look,
        submodules: &BTreeSet<String>,
        objects: &mut Objects,
        out: &mut Outcome,
    ) -> Result<Result<(), Why>, Stop> {
        // Everything that can be asked or made ready is, before the lock.
        if left.in_progress || self.record.operation_in_progress {
            return Ok(Err(Why::InProgress));
        }
        let changed: Vec<&String> = left.changed.iter().filter(|n| unit.contains(n.as_str())).collect();
        // A deleted branch is named, and HEAD cannot stand on it.
        if changed.iter().any(|n| !left.refs.get(*n).is_some_and(|v| is_id(v))) {
            return Ok(Err(Why::Refused));
        }
        if unit.iter().any(|b| look.elsewhere.contains(*b)) {
            return Ok(Err(Why::OtherWorktree));
        }
        if unit.iter().any(|b| self.in_use(b)) {
            return Ok(Err(Why::InProgress));
        }
        // Switching a branch is compared and done in one step only by newer git.
        if left.head != self.record.head && target(&left.head).is_some() && !self.can_switch()? {
            out.left_behind.push("the switch of branch: taking it over needs git 2.46 or later".into());
            return Ok(Err(Why::OldGit));
        }
        if left.head != self.record.head && !is_id(&self.record.head) && is_id(&left.head) {
            return Ok(Err(Why::Refused));
        }
        let detached = is_id(&left.head).then_some(&left.head);
        let held: Vec<Why> = changed.iter().filter_map(|n| left.refs.get(*n)).chain(detached).filter(|id| submodules.contains(*id)).map(|id| self.why_held(id)).collect();
        // A change that is known is named before one that could not be told.
        if let Some(first) = held.first() {
            return Ok(Err(if held.contains(&Why::Submodules) { Why::Submodules } else { *first }));
        }
        if self.owners_head()? != self.record.head {
            return Ok(Err(Why::OwnerMoved));
        }
        let refs = &look.refs;
        if unit.iter().any(|b| refs.get(*b) != self.record.refs.get(*b)) {
            return Ok(Err(Why::OwnerMoved));
        }
        if git_private::operation_in_progress(self.git_dir) {
            return Ok(Err(Why::InProgress));
        }
        let ask = left.index_changed;
        let (tree, git_dir) = (self.tree, self.git_dir);
        let command = self.work.join("index.command");
        let index = git_dir.join("index");
        // Questions that only read, none resting on another, asked at once.
        let (owners, command_marks, marks, sparse) = std::thread::scope(|scope| {
            let command_marks =
                scope.spawn(|| Ok(ask && command.exists() && git_private::index_has_marks(tree, &command)?));
            let marks = scope.spawn(|| Ok(ask && index.exists() && git_private::index_has_marks(tree, &index)?));
            let sparse = scope.spawn(|| Ok(ask && git_private::uses_sparse_checkout(tree, git_dir)?));
            (self.owners_listing(), answer(command_marks), answer(marks), answer(sparse))
        });
        let owners = owners?;
        if owners.as_ref().map(|l| sha(l)) != self.record.index_listing_sha256 {
            return Ok(Err(Why::OwnerMoved));
        }
        let mut new_index = None;
        let mut before = None;
        if ask {
            let Ok(listing) = &left.index else { return Ok(Err(Why::BadIndex)) };
            let listing = listing.as_deref().unwrap_or_default();
            if submodule_entries(listing) != submodule_entries(owners.as_deref().unwrap_or_default()) {
                return Ok(Err(Why::Submodules));
            }
            if command_marks.unwrap_or(true) {
                return Ok(Err(Why::BadIndex));
            }
            let Some(file) = self.build_index(listing, owners.as_deref().unwrap_or_default(), objects)? else {
                return Ok(Err(Why::BadIndex));
            };
            new_index = Some(file);
            if marks.map_err(quiet)? || sparse.map_err(quiet)? {
                return Ok(Err(Why::MarksOrSparse));
            }
            before = match self.tree_of_owners_index()? {
                Ok(tree) => tree,
                Err(()) => return Ok(Err(Why::IndexNotKept)),
            };
        }

        let (mut forward, mut plan) = (String::new(), Vec::new());
        for name in &changed {
            let new = &left.refs[*name];
            let old = self.record.refs.get(*name);
            match old {
                Some(old) => {
                    forward.push_str(&format!("update {name} {new} {old}\n"));
                }
                None => {
                    if name_taken(refs.keys(), name) {
                        return Ok(Err(Why::NameTaken));
                    }
                    forward.push_str(&format!("create {name} {new}\n"));
                }
            }
            plan.push(((*name).clone(), old.cloned(), new.clone()));
        }
        let head = (left.head != self.record.head).then(|| (self.record.head.clone(), left.head.clone()));
        // The git calls made under the lock are made ready here, with all
        // that the hardened wrapper asks first.
        // The branches and the switch go in one transaction, so that the lock
        // is held for one git call less. Not when the branch HEAD stands on
        // moves too: git refuses that as two updates of HEAD.
        let standing = target(&self.record.head);
        let together = !plan.is_empty() && !plan.iter().any(|(name, ..)| standing == Some(name.as_str()));
        if let (true, Some((old, new))) = (together, &head) {
            forward.push_str(&switch_lines(old, new));
        }
        let moves = if forward.is_empty() { None } else { Some(self.ready_update()?) };
        let switch = if head.is_some() && !together { Some(self.ready_update()?) } else { None };
        let (state, included) = (look.state.clone(), look.included.clone());
        let listing = new_index.as_ref().and(left.index.as_ref().ok()).and_then(|l| l.as_ref()).map(|l| sha(l));
        let ready = Ready { state, included, plan, head, install: new_index.is_some(), listing, before, forward, moves, switch };
        #[cfg(test)]
        BEFORE_LOCK.with_borrow_mut(|f| {
            if let Some(f) = f {
                f()
            }
        });

        // Held before anything is locked: without it no index goes in.
        let held = match &ready.before {
            Some(tree) => match self.hold_index_before(tree) {
                Some(name) => Some((name, tree.clone())),
                None => {
                    out.left_behind.push(not_held(tree));
                    return Ok(Err(Why::IndexNotKept));
                }
            },
            None => None,
        };
        let not_needed = |taking: &Self| {
            if let Some((name, tree)) = &held {
                let _ = taking.update_refs(&format!("delete {name} {tree}\n"));
            }
        };

        let Some(lock) = self.lock(new_index.as_deref())? else {
            not_needed(self);
            return Ok(Err(Why::IndexLocked));
        };
        let result = self.locked(unit, ready, &lock, out);
        if matches!(result, Ok(Ok(true))) {
            // The index went in: the lock file is now the index.
            out.index_before = held.map(|(name, _)| name);
            return Ok(Ok(()));
        }

        #[cfg(test)]
        if matches!(result, Err(Stop::Here)) {
            return Err(Stop::Here);
        }
        self.unlock(&lock);
        not_needed(self);
        Ok(result?.map(drop))
    }

    /// The bytes of the owner's files that the checks before the lock rest on,
    /// the included settings files among them.
    fn state(&self, unit: &BTreeSet<&str>, included: &[PathBuf]) -> Result<State, Stop> {
        let fixed = ["index", "HEAD", "packed-refs", "config", "config.worktree", "info/sparse-checkout"];
        let mut files: Vec<PathBuf> = fixed.iter().copied().chain(unit.iter().copied()).map(|n| self.git_dir.join(n)).collect();
        for entry in std::fs::read_dir(self.git_dir.join("worktrees")).into_iter().flatten().flatten() {
            files.push(entry.path().join("HEAD"));
        }
        files.sort();
        let mut state = Vec::new();
        for file in files {
            let bytes = match std::fs::symlink_metadata(&file) {
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                _ => Some(read_capped(&file, MAX_INDEX)?),
            };
            state.push((file, bytes));
        }
        state.extend(included_state(included)?);
        Ok(state)
    }

    /// The files that the settings git reads here include, whether they are
    /// there or not.
    fn included(&self) -> Result<Vec<PathBuf>, Stop> {
        let command = self.command(&[], &INCLUDES)?;
        Ok(list_included(command, self.tree, self.limit()?)?)
    }

    /// The owner's staging area as a tree, when it holds something HEAD's
    /// commit does not.
    /// `Err(())` when it cannot be made into a tree, as with unmerged entries.
    fn tree_of_owners_index(&self) -> Result<Result<Option<String>, ()>, Stop> {
        let index = self.git_dir.join("index");
        if std::fs::symlink_metadata(&index).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
            return Ok(Ok(None));
        }
        let copy = self.work.join("index.owner");
        let bytes = read_capped(&index, MAX_INDEX);
        #[cfg(test)]
        let bytes = match test_failure(&["copy-of-the-index"], &[]) {
            Some(_) => Err("a failure of this test".to_string()),
            None => bytes,
        };
        let Ok(bytes) = bytes else { return Ok(Err(())) };
        std::fs::write(&copy, bytes).map_err(|e| e.to_string())?;
        let Ok(tree) = self.git(&[("GIT_INDEX_FILE", &copy)], &["write-tree"], &[]) else { return Ok(Err(())) };
        let tree = String::from_utf8_lossy(&tree).trim().to_string();
        let mut owner = self.objects(&[])?;
        let head = owner.info("HEAD^{tree}")?;
        Ok(Ok((head.as_deref() != Some(&tree)).then_some(tree)))
    }

    /// With the owner's index locked: compare, move the branches, switch HEAD,
    /// put the new index in. `Ok(Ok(true))` when the lock became the index.
    /// When all goes well only files are read, the journal is written and the
    /// prepared git calls run, so that the owner's own git is not held up.
    /// When a call or the rename fails, more git calls undo the change.
    fn locked(
        &mut self,
        unit: &BTreeSet<&str>,
        ready: Ready,
        lock: &LockId,
        out: &mut Outcome,
    ) -> Result<Result<bool, Why>, Stop> {
        let Ready { state, included, plan, head, install, listing, before, forward, moves, switch } = ready;
        if git_private::operation_in_progress(self.git_dir) || unit.iter().any(|b| self.in_use(b)) {
            return Ok(Err(Why::InProgress));
        }
        if self.state(unit, &included)? != state {
            return Ok(Err(Why::OwnerMoved));
        }
        self.journal.plan = Some(Plan { refs: plan.clone(), head: head.clone(), install, listing, before });
        self.step(Step::Refs)?;
        if let Some(command) = moves {
            let logged = self.head_log_len();
            if run_update(command, &forward).is_err() {
                // What is there all the same goes back. HEAD only when the
                // call changed it: the owner may have switched to the same
                // place.
                let part = head.as_ref().filter(|_| switch.is_none());
                let shown_by_log = self.head_logged_since(logged);
                if !self.undo_what_is_there(&plan, part, shown_by_log, out) {
                    self.unsettled = true;
                    return Ok(Err(Why::Refused));
                }
                let refs = self.owners_refs()?;
                let moved = unit.iter().any(|b| refs.get(*b) != self.record.refs.get(*b))
                    || self.owners_head()? != self.record.head;
                return Ok(Err(if moved { Why::OwnerMoved } else { Why::Refused }));
            }
        }
        let (created, moved) = (out.created.len(), out.moved.len());
        for (name, old, new) in &plan {
            self.applied(name, old.as_deref(), new, out);
        }
        if let Some((old, new)) = &head {
            self.point(Step::Head)?;
            // Still to be done when it did not go in with the branches.
            if let Some(command) = switch {
                let logged = self.head_log_len();
                if run_update(command, &switch_lines(old, new)).is_err() {
                    let shown_by_log = self.head_logged_since(logged);
                    self.take_back(&plan, head.as_ref(), shown_by_log, out, created, moved);
                    return Ok(Err(Why::Refused));
                }
            }
            out.head = Some(new.clone());
        }
        // Also where no index goes in: a test can stop after the switch.
        self.point(Step::Index)?;
        if !install {
            return Ok(Ok(false));
        }
        if !self.install_index(lock) {
            // The switch was made: this is after it.
            self.take_back(&plan, head.as_ref(), true, out, created, moved);
            return Ok(Err(Why::IndexLocked));
        }
        out.index_updated = true;
        Ok(Ok(true))
    }

    fn head_log_len(&self) -> u64 {
        std::fs::metadata(self.git_dir.join("logs/HEAD")).map_or(0, |m| m.len())
    }

    /// Whether HEAD's log has a line of this run's calls after its first
    /// `from` bytes. A call that git refused writes none.
    fn head_logged_since(&self, from: u64) -> bool {
        #[cfg(test)]
        if NO_HEAD_LOG.get() {
            return false;
        }
        let reason = format!("\t{}", self.reason());
        self.head_log_from(from).is_some_and(|added| added.split(|b| *b == b'\n').any(|line| line.ends_with(reason.as_bytes())))
    }

    /// Whether the last line of HEAD's log is of this run's calls, starts at
    /// the commit `old` (HEAD before the switch) is at now and ends at the one
    /// HEAD is at now.
    fn head_logged_last(&self, old: &str) -> Result<bool, Stop> {
        let Some(tail) = self.head_log_from(self.head_log_len().saturating_sub(4096)) else { return Ok(false) };
        let Some(line) = tail.split(|b| *b == b'\n').rfind(|line| !line.is_empty()) else { return Ok(false) };
        let commit = |name: &str| self.git(&[], &["rev-parse", "--verify", name], &[]);
        let was = match target(old) {
            Some(branch) => commit(branch)?,
            None => old.as_bytes().to_vec(),
        };
        let at = commit("HEAD")?;
        let mut ids = line.split(|b| *b == b' ');
        let (first, second) = (ids.next(), ids.next());
        let ours = line.ends_with(format!("\t{}", self.reason()).as_bytes());
        Ok(ours && first == Some(was.trim_ascii()) && second == Some(at.trim_ascii()))
    }

    /// HEAD's log after its first `from` bytes; `None` when it cannot be read.
    fn head_log_from(&self, from: u64) -> Option<Vec<u8>> {
        let mut file = open_plain(&self.git_dir.join("logs/HEAD")).ok()?;
        file.seek(SeekFrom::Start(from)).ok()?;
        let mut bytes = Vec::new();
        file.take(MAX_SMALL).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    }

    /// What the reflogs say of a change TOOL made.
    fn reason(&self) -> String {
        format!("TOOL: taken over from run {}", self.name)
    }

    /// After a change that failed or reported a failure: what of it is there
    /// all the same is changed back, HEAD first, or named. `head` is the switch
    /// that was part of it, and `logged` says that TOOL's call made it. `false`
    /// when something may be left.
    fn undo_what_is_there(
        &self,
        plan: &[(String, Option<String>, String)],
        head: Option<&(String, String)>,
        logged: bool,
        out: &mut Outcome,
    ) -> bool {
        let unsure = "an unfinished change: check `git status` before the next commit";
        let stuck = head.is_some_and(|(old, new)| {
            logged && self.owners_head().is_ok_and(|now| now == *new) && self.switch_head(new, old).is_err()
        });
        let mut clean = !stuck;
        // HEAD is read whatever happened above: it may be at the new place
        // without a sign that TOOL put it there.
        let (Ok(refs), Ok(now)) = (self.owners_refs(), self.owners_head()) else {
            out.left_behind.push(unsure.into());
            return false;
        };
        // A branch HEAD has come to stand on is not moved or deleted.
        let stands_on = target(&now).filter(|name| target(&self.record.head) != Some(*name));
        let (left, there): (Vec<_>, Vec<_>) = plan
            .iter()
            .filter(|(name, _, new)| refs.get(name) == Some(new))
            .partition(|(name, ..)| stands_on == Some(name.as_str()));
        for (name, ..) in &left {
            out.left_behind.push(format!("an unfinished change: {} was left where the run put it, because HEAD stands on it", shown(name)));
        }
        if let Some((_, new)) = head {
            let named = left.iter().any(|(name, ..)| target(new) == Some(name.as_str()));
            if !logged && now == *new && !named {
                out.left_behind.push(head_left(new));
                clean = false;
            }
            if stuck && !named {
                let place = shown(target(new).unwrap_or(new));
                out.left_behind.push(format!("an unfinished change: HEAD was left on {place}, because it could not be switched back"));
            }
        }
        let lines: String = there
            .iter()
            .map(|(name, old, new)| match old {
                Some(old) => format!("update {name} {old} {new}\n"),
                None => format!("delete {name} {new}\n"),
            })
            .collect();
        if !lines.is_empty() && self.update_refs(&lines).is_err() {
            let names: Vec<String> = there.iter().map(|(name, _, _)| shown(name)).collect();
            out.left_behind.push(format!("an unfinished change: {} was changed and could not be changed back", names.join(", ")));
            return false;
        }
        let clean = clean && left.is_empty();
        if !clean {
            out.left_behind.push(unsure.into());
        }
        clean
    }

    /// `undo_what_is_there` once `out` lists the change: its lists then say
    /// what is there now.
    fn take_back(
        &mut self,
        plan: &[(String, Option<String>, String)],
        head: Option<&(String, String)>,
        logged: bool,
        out: &mut Outcome,
        created: usize,
        moved: usize,
    ) {
        if !self.undo_what_is_there(plan, head, logged, out) {
            self.unsettled = true;
        }
        let read = (self.owners_refs(), self.owners_head());
        #[cfg(test)]
        let read = match UNREAD_AFTER_UNDO.get() {
            true => (Err(Stop::Here), read.1),
            false => read,
        };
        // Nothing is listed as taken over that may have been put back.
        out.created.truncate(created);
        out.moved.truncate(moved);
        out.head = None;
        let (Ok(refs), Ok(now)) = read else {
            self.unsettled = true;
            out.left_behind.push("an unfinished change: check `git status` before the next commit".into());
            return;
        };
        for (name, old, new) in plan.iter().filter(|(name, _, new)| refs.get(name) == Some(new)) {
            self.applied(name, old.as_deref(), new, out);
        }
        out.head = head.filter(|(_, new)| logged && now == *new).map(|(_, new)| new.clone());
    }

    /// A new index file of TOOL's own with the entries of `listing`, or `None`
    /// when git does not take every one of them as it is.
    fn build_index(&self, listing: &[u8], owners: &[u8], objects: &mut Objects) -> Result<Option<PathBuf>, Stop> {
        let file = self.work.join("index.new");
        let _ = std::fs::remove_file(&file);
        let env: &[(&str, &Path)] = &[("GIT_INDEX_FILE", &file)];
        let protect = ["-c", "core.protectNTFS=true", "-c", "core.protectHFS=true", "-c", "core.splitIndex=false"];
        let with = |args: &[&'static str]| [&protect[..], args].concat();

        // An entry the owner's index has too names what the repository has.
        let owners: BTreeSet<&[u8]> = owners.split(|b| *b == 0).collect();
        let new: Vec<u8> =
            listing.split(|b| *b == 0).filter(|e| !owners.contains(e)).flat_map(|e| e.iter().copied().chain([0])).collect();
        for id in staged_ids(&new).lines() {
            if objects.info(id)?.is_none() {
                return Ok(None);
            }
        }
        if self.git(env, &with(&["update-index", "-z", "--index-info"]), listing).is_err() {
            return Ok(None);
        }        // git leaves out a path it does not accept and still succeeds.
        let built = self.git(env, &["ls-files", "-s", "-z"], &[])?;
        Ok((built == listing).then_some(file))
    }

    /// Take the owner's index lock, with `new_index` as its content (empty
    /// when the index is not going to change). `None` when the lock is held.
    fn lock(&mut self, new_index: Option<&Path>) -> Result<Option<LockId>, Stop> {
        let content = match new_index {
            Some(file) => read_capped(file, MAX_INDEX)?,
            None => format!("TOOL holds this lock for run {}\n", self.name).into_bytes(),
        };
        // Made under another name first, so that it can be written into the
        // record before it is the lock.
        let own = self.git_dir.join(format!("tool-index-{}", self.name));
        let failed = |e: std::io::Error| format!("the index could not be locked: {e}");
        let _ = std::fs::remove_file(&own);
        let written = (|| -> Result<LockId, Stop> {
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&own).map_err(failed)?;
            file.write_all(&content).and_then(|()| file.sync_all()).map_err(failed)?;
            drop(file);
            let id = lock_id(&own).ok_or_else(|| "the index could not be locked".to_string())?;
            self.journal.lock = Some(id.clone());
            self.step(Step::Lock)?;
            Ok(id)
        })();
        let id = match written {
            Ok(id) => id,
            Err(why) => {
                if matches!(why, Stop::Nothing(_)) {
                    let _ = std::fs::remove_file(&own);
                }
                return Err(why);
            }
        };
        // A hard link is made only where no file of that name exists.
        let started = Instant::now();
        let made = loop {
            match std::fs::hard_link(&own, self.git_dir.join("index.lock")) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists && started.elapsed() < LOCK_WAIT => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                made => break made,
            }
        };
        let _ = std::fs::remove_file(&own);
        match made {
            Ok(()) => Ok(Some(id)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(None),
            Err(e) => {
                tracing::warn!(error = %e, "The index lock could not be made");
                Err(Stop::Nothing(NO_HARD_LINKS.into()))
            }
        }
    }

    fn unlock(&self, lock: &LockId) {
        #[cfg(test)]
        if UNLOCK_FAILS.get() {
            return;
        }
        remove_own_lock(&self.git_dir.join("index.lock"), lock);
    }

    /// Whether this git has `symref-update`.
    fn can_switch(&self) -> Result<bool, Stop> {
        let said = self.git(&[], &["version"], &[])?;
        #[cfg(test)]
        if let Some(said) = GIT_VERSION.get() {
            return Ok(knows_symref_update(said));
        }
        Ok(knows_symref_update(&String::from_utf8_lossy(&said)))
    }

    /// HEAD from `old` to `new`, only while it is still `old`. Switching a
    /// branch needs git 2.46 or later.
    fn switch_head(&self, old: &str, new: &str) -> Result<(), Stop> {
        self.update_refs(&switch_lines(old, new))
    }

    /// A branch, tag or note that HEAD does not stand on.
    fn one_ref(
        &self,
        left: &Left,
        name: &str,
        look: &Look,
        submodules: &BTreeSet<String>,
        out: &mut Outcome,
    ) -> Result<(), Stop> {
        // Deletions are named already; stash entries are held already.
        let Some(new) = left.refs.get(name) else { return Ok(()) };
        if name == "refs/stash" {
            return Ok(());
        }
        let applied = ["refs/heads/", "refs/tags/", "refs/notes/"].iter().any(|p| name.starts_with(p));
        if !applied || !is_id(new) {
            out.name(format!("{} set to {}", shown(name), shown(new)), None);
            return Ok(());
        }
        let old = self.record.refs.get(name);
        if submodules.contains(new) {
            let why = self.why_held(new);
            let what = match why {
                Why::NotChecked => "could not be checked for submodule entries",
                _ => "changes a submodule entry",
            };
            out.left_behind.push(format!("{}, which {what} and is not applied", shown(name)));
            return self.hold_ref(name, new, why, out);
        }
        if old.is_some() && name.starts_with("refs/tags/") {
            return self.hold_ref(name, new, Why::TagExists, out);
        }
        if look.elsewhere.contains(name) {
            return self.hold_ref(name, new, Why::OtherWorktree, out);
        }
        if self.in_use(name) {
            return self.hold_ref(name, new, Why::InProgress, out);
        }
        // The owner may have switched onto it meanwhile.
        if target(&self.owners_head()?) == Some(name) {
            return self.hold_ref(name, new, Why::OwnerMoved, out);
        }
        let line = match old {
            Some(old) => format!("update {name} {new} {old}\n"),
            None => format!("create {name} {new}\n"),
        };
        if look.refs.get(name) != old {
            return self.hold_ref(name, new, Why::OwnerMoved, out);
        }
        let others = look.refs.keys().chain(out.created.iter().map(|c| &c.name));
        if old.is_none() && name_taken(others, name) {
            return self.hold_ref(name, new, Why::NameTaken, out);
        }
        // git moves it only while it still has the old value.
        if self.update_refs(&line).is_err() {
            let why = if self.owners_refs()?.get(name) != old { Why::OwnerMoved } else { Why::Refused };
            return self.hold_ref(name, new, why, out);
        }        self.applied(name, old.map(String::as_str), new, out);
        Ok(())
    }
    /// One transaction of `update-ref --stdin`.
    fn update_refs(&self, lines: &str) -> Result<(), Stop> {
        run_update(self.ready_update()?, lines)
    }

    /// The call for `update_refs`, not yet started.
    fn ready_update(&self) -> Result<std::process::Command, Stop> {
        let reason = self.reason();
        let mut command = self.command(&[], &["update-ref", "--create-reflog", "-m", &reason, "--stdin"])?;
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        Ok(command)
    }
    /// The gateway's hardened git in the owner's repository.
    fn command(&self, env: &[(&str, &Path)], args: &[&str]) -> Result<std::process::Command, String> {
        #[cfg(test)]
        CALLS.with_borrow_mut(|c| c.push(verb(args).to_string()));
        let mut command = hardened_git_listed(&GitAt::repo(self.tree), &self.filters).map_err(|e| e.to_string())?;
        let nothing = if cfg!(windows) { "NUL" } else { "/dev/null" };
        command
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_GRAFT_FILE", nothing)
            .env("GIT_COMMITTER_NAME", "TOOL")
            .env("GIT_COMMITTER_EMAIL", "tool@localhost")
            .envs(env.iter().copied())
            .args(args);
        #[cfg(test)]
        CARRIED.with_borrow_mut(|all| all.push(command.get_args().map(|a| a.to_string_lossy().into_owned()).filter(|a| a.starts_with("filter.") && a.ends_with(".clean=")).collect()));
        #[cfg(test)]
        if verb(args) == "unpack-objects" {
            UNPACK_ARGS.set(command.get_args().map(|a| a.to_string_lossy().into_owned()).collect());
        }
        Ok(command)
    }

    /// A process that answers about objects, in the repository or, with
    /// `env`, in the run's own folder.
    fn objects(&self, env: &[(&str, &Path)]) -> Result<Objects, String> {
        self.limit()?;
        Objects::open(self.command(env, &["cat-file", "--batch-command"])?, self.receive_limit())
    }

    fn receive_limit(&self) -> Duration {
        #[cfg(test)]
        if let Some(limit) = LIMITS.get() {
            return limit.receive;
        }
        RECEIVE_LIMIT
    }

    fn fed_limit(&self) -> u64 {
        #[cfg(test)]
        if let Some(limit) = LIMITS.get() {
            return limit.fed;
        }
        MAX_FED
    }

    /// The time one call may take: less while the budget for receiving runs.
    fn limit(&self) -> Result<Duration, String> {
        let Some(deadline) = self.deadline else { return Ok(GIT_LIMIT) };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("receiving the command's objects took too long".into());
        }
        Ok(left.min(GIT_LIMIT))
    }

    fn git(&self, env: &[(&str, &Path)], args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
        let limit = self.limit()?;
        let mut command = self.command(env, args)?;
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        #[cfg(test)]
        let failure = test_failure(args, input);
        #[cfg(test)]
        if failure == Some(false) {
            return Err("a failure of this test".into());
        }
        let done = finish(command, Some(input), verb(args), limit);
        #[cfg(test)]
        if failure == Some(true) {
            return done.and(Err("a failure of this test".into()));
        }
        done
    }

    /// A call that reads a file and writes into one, or nowhere.
    fn git_streamed(
        &self,
        env: &[(&str, &Path)],
        args: &[&str],
        input: std::fs::File,
        output: Option<std::fs::File>,
    ) -> Result<(), String> {
        let limit = self.limit()?;
        let mut command = self.command(env, args)?;
        command.stdin(Stdio::from(input)).stdout(output.map_or_else(Stdio::null, Stdio::from));
        finish(command, None, verb(args), limit).map(drop)
    }
}

/// Limits of one take-over, lowered by a test.
#[cfg(test)]
#[derive(Clone, Copy)]
struct Limits {
    receive: Duration,
    fed: u64,
    index: u64,
    output: u64,
}

fn index_limit() -> u64 {
    #[cfg(test)]
    if let Some(limit) = LIMITS.get() {
        return limit.index;
    }
    MAX_INDEX
}

fn output_limit() -> u64 {
    #[cfg(test)]
    if let Some(limit) = LIMITS.get() {
        return limit.output;
    }
    MAX_OUTPUT
}

/// The git subcommand of an argument list.
fn verb<'a>(args: &[&'a str]) -> &'a str {
    args.iter().skip_while(|a| **a == "-c" || a.contains('=')).find(|a| !a.starts_with('-')).copied().unwrap_or("git")
}

fn finish(
    mut command: std::process::Command,
    input: Option<&[u8]>,
    verb: &str,
    limit: Duration,
) -> Result<Vec<u8>, String> {
    let most = output_limit();
    command.stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("git could not be started: {e}"))?;
    // The command holds the files it was given; they close with it.
    drop(command);
    let writer = match input {
        Some(input) => {
            let mut to = child.stdin.take().ok_or("git takes no input")?;
            let input = input.to_vec();
            // A git that ends early closes its input; its status says why.
            Some(std::thread::spawn(move || drop(to.write_all(&input))))
        }
        None => None,
    };
    let read = |from: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            match from {
                // One byte over the cap tells a cut answer from a whole one.
                Some(from) => from.take(most + 1).read_to_end(&mut bytes).map(|_| bytes),
                None => Ok(bytes),
            }
        })
    };
    let out = read(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = read(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("git could not be waited for: {e}"))? {
            break status;
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("git {verb} did not end in time"));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let text = |t: std::thread::JoinHandle<std::io::Result<Vec<u8>>>| {
        t.join().ok().and_then(Result::ok).ok_or_else(|| format!("git {verb} could not be read"))
    };
    let (out, err) = (text(out)?, text(err)?);
    if !status.success() {
        // git repeats file content in some errors, so its text goes to the
        // log only.
        tracing::warn!(verb, error = %String::from_utf8_lossy(&err).trim(), "git failed");
        return Err(git_failed(verb));
    }
    if out.len() as u64 > most {
        return Err(format!("git {verb} answered more than is read"));
    }
    Ok(out)
}

/// An error that may repeat git's text: logged, and a fixed sentence shown.
fn quiet(error: String) -> String {
    tracing::warn!(error = %error, "A question about the repository failed");
    "git could not be asked about the repository".into()
}

/// What one look at the owner's repository found.
struct Look {
    state: State,
    /// The included settings files, whose bytes are in `state` too.
    included: Vec<PathBuf>,
    refs: BTreeMap<String, String>,
    /// Branches checked out in other worktrees.
    elsewhere: BTreeSet<String>,
}

/// Input for `rev-list --stdin`: from `tips`, without what the owner's refs
/// reach.
fn beyond<'t>(look: &Look, tips: impl Iterator<Item = &'t str>) -> String {
    let mut input: String = tips.map(|t| format!("{t}\n")).collect();
    for id in look.refs.values().filter(|v| is_id(v)) {
        input.push_str(&format!("^{id}\n"));
    }
    input
}

/// One `git cat-file --batch-command`, kept open so that asking about an
/// object starts nothing. It is ended when its time is up.
struct Objects {
    input: Option<std::process::ChildStdin>,
    output: std::io::BufReader<std::process::ChildStdout>,
    done: Option<std::sync::mpsc::Sender<()>>,
    watch: Option<std::thread::JoinHandle<()>>,
}

impl Objects {
    fn open(mut command: std::process::Command, limit: Duration) -> Result<Self, String> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = command.spawn().map_err(|e| format!("git could not be started: {e}"))?;
        drop(command);
        let input = child.stdin.take();
        let output = std::io::BufReader::new(child.stdout.take().ok_or("git has no output")?);
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let watch = std::thread::spawn(move || {
            // Ends the process when its time is up, or once it is let go.
            if wait.recv_timeout(limit).is_err() {
                let _ = child.kill();
            }
            let _ = child.wait();
        });
        Ok(Objects { input, output, done: Some(done), watch: Some(watch) })
    }

    /// The answer's first line: `None` when there is no such object.
    fn ask(&mut self, verb: &str, name: &str) -> Result<Option<(String, String, u64)>, String> {
        use std::io::BufRead;
        let failed = || "git could not be asked about an object".to_string();
        let input = self.input.as_mut().ok_or_else(failed)?;
        writeln!(input, "{verb} {name}").and_then(|()| input.flush()).map_err(|_| failed())?;
        let mut line = String::new();
        self.output.read_line(&mut line).map_err(|_| failed())?;
        let mut words = line.trim_end().split(' ');
        match (words.next(), words.next(), words.next()) {
            (Some(id), Some(kind), Some(size)) if is_id(id) => {
                Ok(Some((id.to_string(), kind.to_string(), size.parse().map_err(|_| failed())?)))
            }
            (Some(_), Some("missing"), None) => Ok(None),
            _ => Err(failed()),
        }
    }

    /// The id of the object `name` names.
    fn info(&mut self, name: &str) -> Result<Option<String>, String> {
        Ok(self.ask("info", name)?.map(|(id, _, _)| id))
    }

    /// The type and content of the object `name` names.
    fn contents(&mut self, name: &str) -> Result<Option<(String, Vec<u8>)>, String> {
        let Some((_, kind, size)) = self.ask("contents", name)? else { return Ok(None) };
        if size > MAX_SMALL {
            return Err("one of the command's commits or folders is too large".into());
        }
        // The content is followed by a line end.
        let mut body = vec![0; size as usize + 1];
        self.output.read_exact(&mut body).map_err(|_| "git could not be asked about an object".to_string())?;
        body.pop();
        Ok(Some((kind, body)))
    }
}

impl Drop for Objects {
    fn drop(&mut self) {
        // git ends when its input closes; then the watch is let go.
        self.input = None;
        let mut rest = [0; 4096];
        while self.output.read(&mut rest).is_ok_and(|n| n > 0) {}
        if let Some(done) = self.done.take() {
            let _ = done.send(());
        }
        if let Some(watch) = self.watch.take() {
            let _ = watch.join();
        }
    }
}

/// Whether the commit or tree `new` names has a submodule entry that `old`
/// does not have at that path. A subtree with the same id in both is not read.
fn adds_submodule(objects: &mut Objects, old: Option<&str>, new: &str) -> Result<bool, String> {
    let mut entries = |name: &str| -> Result<Option<Entries>, String> {
        let Some((kind, body)) = objects.contents(name)? else { return Ok(None) };
        Ok((kind == "tree").then(|| tree_entries(&body)))
    };
    let tree = |id: &str| format!("{id}^{{tree}}");
    let mut waiting = vec![(old.map(tree), tree(new))];
    let mut read = 0;
    while let Some((old, new)) = waiting.pop() {
        read += 1;
        if read > MAX_ENTRIES {
            return Err("the command's folders are too many to check".into());
        }
        // A tag of a blob has no tree, and no entries.
        let Some(new) = entries(&new)? else { continue };
        let old = match old {
            Some(old) => entries(&old)?.unwrap_or_default(),
            None => BTreeMap::new(),
        };
        for (name, (mode, id)) in new {
            let before = old.get(&name);
            if before == Some(&(mode.clone(), id.clone())) {
                continue;
            }
            if mode == b"160000" {
                return Ok(true);
            }
            if mode == b"40000" {
                waiting.push((before.filter(|(m, _)| m == b"40000").map(|(_, id)| id.clone()), id));
            }
        }
    }
    Ok(false)
}

/// Name to mode and id.
type Entries = BTreeMap<Vec<u8>, (Vec<u8>, String)>;

/// The entries of a tree object's content.
fn tree_entries(body: &[u8]) -> Entries {
    let mut entries = BTreeMap::new();
    let mut rest = body;
    while let Some(space) = rest.iter().position(|b| *b == b' ') {
        let Some(end) = rest.iter().position(|b| *b == 0).filter(|end| *end > space && rest.len() > end + 20) else { break };
        entries.insert(rest[space + 1..end].to_vec(), (rest[..space].to_vec(), hex(&rest[end + 1..end + 21])));
        rest = &rest[end + 21..];
    }
    entries
}

/// Whether a commit's headers have a signature. A message can say anything.
fn signed(commit: &[u8]) -> bool {
    commit
        .split(|b| *b == b'\n')
        .take_while(|line| !line.is_empty())
        .any(|line| line.starts_with(b"gpgsig ") || line.starts_with(b"gpgsig-sha256 "))
}

/// The bytes of some of the owner's files, `None` for one that is not there.
type State = Vec<(PathBuf, Option<Vec<u8>>)>;

/// The bytes of included settings files. git follows a link here, so this does.
fn included_state(files: &[PathBuf]) -> Result<State, Stop> {
    let mut state = Vec::new();
    for file in files {
        let bytes = match std::fs::metadata(file) {
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Ok(m) if m.is_file() && m.len() <= MAX_SMALL => Some(std::fs::read(file).map_err(|e| e.to_string())?),
            _ => return Err(Stop::Nothing("an included settings file cannot be read".into())),
        };
        state.push((file.clone(), bytes));
    }
    Ok(state)
}

/// All that is needed with the lock held, made before it.
struct Ready {
    state: State,
    included: Vec<PathBuf>,
    /// Name, value before (`None` for a new one), value after.
    plan: Vec<(String, Option<String>, String)>,
    head: Option<(String, String)>,
    /// The lock holds a new index.
    install: bool,
    listing: Option<String>,
    before: Option<String>,
    /// The lines for `update-ref`.
    forward: String,
    moves: Option<std::process::Command>,
    switch: Option<std::process::Command>,
}

fn run_update(command: std::process::Command, lines: &str) -> Result<(), Stop> {
    #[cfg(test)]
    let failure = test_failure(&["update-ref"], lines.as_bytes());
    #[cfg(test)]
    if failure == Some(false) {
        return Err("a failure of this test".to_string().into());
    }
    finish(command, Some(lines.as_bytes()), "update-ref", GIT_LIMIT)?;
    #[cfg(test)]
    if failure == Some(true) {
        return Err("a failure of this test".to_string().into());
    }
    Ok(())
}

/// Whether the git that says `version` is 2.46 or later.
fn knows_symref_update(version: &str) -> bool {
    at_least(version, (2, 46))
}

fn at_least(version: &str, wanted: (u32, u32)) -> bool {
    let mut numbers = version.split(' ').nth(2).unwrap_or_default().split('.').map(str::parse::<u32>);
    matches!((numbers.next(), numbers.next()), (Some(Ok(major)), Some(Ok(minor))) if (major, minor) >= wanted)
}

/// The `update-ref` lines that take HEAD from `old` to `new`.
fn switch_lines(old: &str, new: &str) -> String {
    match (target(old), target(new)) {
        (Some(old), Some(new)) => format!("option no-deref\nsymref-update HEAD {new} ref {old}\n"),
        (None, Some(new)) => format!("option no-deref\nsymref-update HEAD {new} oid {old}\n"),
        (None, None) => format!("option no-deref\nupdate HEAD {new} {old}\n"),
        // Only on the way back from a switch away from a commit: git has no
        // old value to give for a symbolic HEAD here.
        (Some(_), None) => format!("option no-deref\nupdate HEAD {new}\n"),
    }
}
fn answer<T>(asked: std::thread::ScopedJoinHandle<'_, Result<T, String>>) -> Result<T, String> {
    asked.join().unwrap_or_else(|_| Err("a question about the repository failed".into()))
}

/// The ids an index listing names, one per line. Submodule entries name
/// commits of another repository.
fn staged_ids(listing: &[u8]) -> String {
    let mut ids = String::new();
    for entry in listing.split(|b| *b == 0).filter(|e| !e.is_empty() && !e.starts_with(b"160000 ")) {
        ids.push_str(&String::from_utf8_lossy(entry.split(|b| *b == b' ').nth(1).unwrap_or_default()));
        ids.push('\n');
    }
    ids
}

/// The submodule entries of an index listing: mode, id, stage and path.
fn submodule_entries(listing: &[u8]) -> BTreeSet<&[u8]> {
    listing.split(|b| *b == 0).filter(|e| e.starts_with(b"160000 ")).collect()
}

fn sha(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn file_sha(path: &Path) -> Option<String> {
    read_capped(path, MAX_INDEX).ok().map(|b| sha(&b))
}

/// A file opened once, and checked on the handle.
fn open_plain(path: &Path) -> Result<std::fs::File, String> {
    let failed = |e: std::io::Error| format!("{} could not be read: {e}", path.display());
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(path).map_err(failed)?;
    if !file.metadata().map_err(failed)?.is_file() {
        return Err(format!("{} is not a plain file", path.display()));
    }
    Ok(file)
}
fn remove_own_lock(path: &Path, lock: &LockId) {
    if lock_id(path).as_ref() == Some(lock) {
        if let Err(e) = std::fs::remove_file(path) {
            tracing::warn!(error = %e, "TOOL's own index lock could not be removed");
        }
    }
}

fn lock_id(path: &Path) -> Option<LockId> {
    let meta = std::fs::symlink_metadata(path).ok().filter(|m| m.is_file())?;
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::MetadataExt;
        (meta.creation_time(), 0)
    };
    let bytes = read_capped(path, MAX_BYTES).ok()?;
    Some(LockId { sha256: hex(&Sha256::digest(&bytes)), len: meta.len(), file })
}

/// A link, or (on Windows) any other reparse point.
fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn plain_dir(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !is_link(&m) && owned(&m) => Ok(()),
        _ => Err(format!("{} is not a plain folder of TOOL's user", path.display())),
    }
}

fn plain_file(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && !is_link(&m) && owned(&m) && single(&m) => Ok(()),
        _ => Err(format!("{} is not a plain file of TOOL's user", path.display())),
    }
}

#[cfg(unix)]
fn owned(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions.
    meta.uid() == unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn owned(_: &std::fs::Metadata) -> bool {
    true
}

/// No second name elsewhere for the same file.
#[cfg(unix)]
fn single(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() == 1
}

#[cfg(not(unix))]
fn single(_: &std::fs::Metadata) -> bool {
    true
}

/// The private folder holds plain files and folders only, within the caps.
fn check_folder(private: &Path, max_entries: usize, max_bytes: u64) -> Result<(), String> {
    plain_dir(private)?;
    let (mut entries, mut bytes) = (0, 0);
    let mut folders = vec![private.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let unreadable = |e: std::io::Error| format!("the private folder could not be read: {e}");
        for entry in std::fs::read_dir(&folder).map_err(unreadable)? {
            let path = entry.map_err(unreadable)?.path();
            let meta = std::fs::symlink_metadata(&path).map_err(unreadable)?;
            entries += 1;
            if is_link(&meta) || !(meta.is_dir() || (meta.is_file() && single(&meta))) {
                return Err("the private folder holds a link or a special file".into());
            }
            if meta.is_dir() {
                folders.push(path);
            } else {
                bytes += meta.len();
            }
            if entries > max_entries || bytes > max_bytes {
                return Err("the private folder is too large".into());
            }
        }
    }
    Ok(())
}

fn read_capped(path: &Path, cap: u64) -> Result<Vec<u8>, String> {
    let failed = |e: std::io::Error| format!("{} could not be read: {e}", path.display());
    let mut bytes = Vec::new();
    open_plain(path)?.take(cap + 1).read_to_end(&mut bytes).map_err(failed)?;
    if bytes.len() as u64 > cap {
        return Err(format!("{} is too large", path.display()));
    }
    Ok(bytes)
}

/// A small file of an already checked folder, or `None` when there is none.
fn read_small_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Ok(m) if m.is_file() => read_capped(path, MAX_SMALL).map(Some),
        _ => Err(format!("{} is not a plain file", path.display())),
    }
}

fn read_small(path: &Path) -> Result<Option<String>, String> {
    read_small_bytes(path)?
        .map(|b| String::from_utf8(b).map_err(|_| format!("{} is not text", path.display())))
        .transpose()
}

/// The refs of a private folder in the files format, read as plain files. A
/// loose ref stands over a packed one.
fn private_refs(p: &Path) -> Result<BTreeMap<String, String>, String> {
    let odd = || "the refs are not in the usual form".to_string();
    let mut refs = BTreeMap::new();
    for line in read_small(&p.join("packed-refs"))?.unwrap_or_default().lines() {
        if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
            continue;
        }
        let (id, name) = line.split_once(' ').ok_or_else(odd)?;
        if !is_id(id) || !valid_name(name) {
            return Err(odd());
        }
        refs.insert(name.to_string(), id.to_string());
    }
    let mut folders = vec![("refs".to_string(), p.join("refs"))];
    while let Some((prefix, folder)) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(odd()),
        };
        for entry in entries {
            let entry = entry.map_err(|_| odd())?;
            let name = format!("{prefix}/{}", entry.file_name().to_str().ok_or_else(odd)?);
            if entry.path().is_dir() {
                folders.push((name, entry.path()));
                continue;
            }
            // A lock a stopped command left is not a ref.
            if name.ends_with(".lock") {
                continue;
            }
            if !valid_name(&name) {
                return Err(odd());
            }
            let value = read_small(&entry.path())?.ok_or_else(odd)?.trim_end().to_string();
            if !(is_id(&value) || value.strip_prefix("ref: ").is_some_and(valid_name)) {
                return Err(odd());
            }
            refs.insert(name, value);
        }
    }
    Ok(refs)
}

/// A full ref name as git allows it.
fn valid_name(name: &str) -> bool {
    name.starts_with("refs/")
        && name.len() < 1024
        && !name.contains("..")
        && !name.contains("@{")
        && !name.ends_with('.')
        && !name.chars().any(|c| c.is_control() || " ~^:?*[\\".contains(c))
        && name.split('/').all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

/// A word that means the same in every shell, so that it can stand in a
/// command for the owner to copy.
fn safe_word(word: &str) -> bool {
    !word.is_empty()
        && word.len() <= 200
        && !word.starts_with('-')
        && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
}

/// Text of the command's, bounded, without control characters or marks that
/// turn the reading direction.
fn shown(text: &str) -> String {
    let turns = |c: &char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}');
    let short: String = text.chars().filter(|c| !c.is_control() && !turns(c)).take(200).collect();
    crate::egress::redact_secrets_and_pii(&short).0
}

/// What to call one `name\nvalue` entry of a settings list, unless it is a
/// line TOOL itself writes into a private folder.
fn setting(entry: &[u8]) -> Option<String> {
    let entry = String::from_utf8_lossy(entry);
    let (name, value) = entry.split_once('\n').unwrap_or((&entry, "true"));
    let own = match name {
        "gc.auto" => value == "0",
        "maintenance.auto" | "core.splitindex" | "commit.gpgsign" | "tag.gpgsign" | "tag.forcesignannotated" => value == "false",
        "include.path" | "core.hookspath" | "core.repositoryformatversion" | "extensions.worktreeconfig" => true,
        _ => false,
    };
    (!own).then(|| format!("the setting {} = {}", shown(name), shown(value)))
}

/// The names under which git finds a ref, in lower case: `refs/tags/main` is
/// also `tags/main` and `main`.
fn reached_as(name: &str) -> Vec<String> {
    let lower = name.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("refs/") else { return Vec::new() };
    let mut found = vec![rest.to_string()];
    if let Some(short) = ["heads/", "tags/", "remotes/"].iter().find_map(|p| rest.strip_prefix(p)) {
        found.push(short.to_string());
        // A remote's name alone finds its HEAD.
        if let Some(remote) = short.strip_suffix("/head").filter(|_| rest.starts_with("remotes/")) {
            found.push(remote.to_string());
        }
    }
    found
}

/// A short name of capitals and `_` only is how git writes its own refs.
fn reads_as_special(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("refs/") else { return false };
    let short = ["heads/", "tags/", "remotes/"].iter().find_map(|p| rest.strip_prefix(p)).unwrap_or(rest);
    !short.is_empty() && short.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
}

/// Whether a new ref would be found by a name that finds another one or that
/// git reads as something else, also where names differ in case only.
fn name_taken<'a>(mut others: impl Iterator<Item = &'a String>, name: &str) -> bool {
    let mine = reached_as(name);
    reads_as_special(name)
        || mine.iter().any(|n| SPECIAL_NAMES.iter().any(|s| n.eq_ignore_ascii_case(s)))
        || others.any(|other| other != name && reached_as(other).iter().any(|n| mine.contains(n)))
}

/// The branch a symbolic `HEAD` names.
fn target(head: &str) -> Option<&str> {
    head.strip_prefix("ref: ")
}

fn is_hex(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_id(text: &str) -> bool {
    text.len() == 40 && is_hex(text)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
#[path = "git_takeover/tests.rs"]
mod tests;
