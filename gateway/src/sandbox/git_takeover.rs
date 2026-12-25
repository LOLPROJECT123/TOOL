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
use crate::worktrees::{hardened_git, GitAt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read, Write};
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
/// Most bytes of the run's index file.
const MAX_INDEX: u64 = 256 << 20;
/// Most bytes read from one git call.
const MAX_OUTPUT: u64 = 512 << 20;
/// How long a program may hold the index open before the change is undone.
const RENAME_LIMIT: Duration = Duration::from_secs(2);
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Plan {
    /// Name, value before (`None` for a new one), value after.
    refs: Vec<(String, Option<String>, String)>,
    head: Option<(String, String)>,
    /// The lock holds a new index.
    install: bool,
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
    let taken = Taking::open(run_dir, git_dir, mode).and_then(|mut t| {
        let all = t.all(&mut out);
        t.mark_rewound(&mut out);
        all
    });
    match taken {
        Ok(()) => {}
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

/// Keep the run's folder for a while when something in it was not taken,
/// otherwise delete it.
fn finish_folder(run_dir: &Path, out: &mut Outcome) {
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
    /// Until when objects may be received.
    deadline: Option<Instant>,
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
        let journal = earlier.clone().unwrap_or(Journal { step: Step::Objects, lock: None, plan: None });
        Ok(Taking { run_dir, git_dir, tree, private, work, name, record, mode, journal, earlier, deadline: None, unchecked: Default::default() })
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
        if STOP_AT.get() == Some(_step) {
            return Err(Stop::Here);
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
        let installed = plan.install
            && earlier.lock.as_ref().is_some_and(|l| file_sha(&index).as_ref() == Some(&l.sha256));
        let refs = self.owners_refs()?;
        let head = self.owners_head()?;
        let finishing = earlier.step == Step::Refs && (ours || installed);
        let odd = plan.refs.iter().find(|(n, old, new)| refs.get(n) != Some(new) && refs.get(n) != old.as_ref());
        let odd_head = plan.head.as_ref().is_some_and(|(old, new)| head != *old && head != *new);
        let mut finishing = if finishing && (odd.is_some() || odd_head) {
            let what = odd.map_or("HEAD".to_string(), |o| shown(&o.0));
            out.left_behind.push(format!("an unfinished change: {what} was changed meanwhile, so it was left"));
            false
        } else {
            finishing
        };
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
        let (refs, head) = (self.owners_refs()?, self.owners_head()?);
        for (name, old, new) in plan.refs.iter().filter(|(n, _, new)| refs.get(n) == Some(new)) {
            self.applied(name, old.as_deref(), new, out);
        }
        if let Some((_, new)) = plan.head.as_ref().filter(|(_, new)| head == *new) {
            out.head = Some(new.clone());
        }
        out.index_updated = installed;
        if ours {
            let all_there = plan.refs.iter().all(|(n, _, new)| refs.get(n) == Some(new))
                && plan.head.as_ref().is_none_or(|(_, new)| head == *new);
            let wanted = finishing && all_there && plan.install;
            if wanted {
                self.meanwhile(Step::Index);
            }
            let still = earlier.lock.as_ref().is_some_and(|l| lock_id(&lock_file).as_ref() == Some(l));
            if wanted && still && std::fs::rename(&lock_file, &index).is_ok() {
                out.index_updated = true;
            } else if let Some(lock) = &earlier.lock {
                remove_own_lock(&lock_file, lock);
            }
            if wanted && !still {
                out.left_behind.push("an unfinished change: TOOL's index lock was gone, so the staging area was not changed".into());
            }
        } else if earlier.step == Step::Refs && !installed {
            out.left_behind.push("an unfinished change: TOOL's index lock was gone, so nothing more was changed".into());
        }
        Ok(())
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
        if let Some(earlier) = self.earlier.clone() {
            self.finish(&earlier, out)?;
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
        let submodules = self.receive(&left)?;
        self.count_unsigned(&left, out)?;
        self.bring_in(&left)?;

        self.step(Step::Kept)?;
        for (n, id) in left.stashes.iter().enumerate() {
            let command = (!submodules.contains(id)).then(|| format!("git stash store {id}"));
            self.hold(&format!("stash-{}", n + 1), id, Why::Stash, command, out)?;
        }
        if self.mode == Mode::Recover {
            return self.hold_everything(&left, out);
        }

        let elsewhere = self.checked_out_elsewhere()?;
        let head_at_start = self.record.head.clone();
        let unit: BTreeSet<&str> = [target(&head_at_start), target(&left.head)].into_iter().flatten().collect();
        let in_unit = |n: &String| unit.contains(n.as_str());
        if left.index_changed || left.head != self.record.head || left.changed.iter().any(in_unit) {
            self.unit(&left, &unit, &elsewhere, &submodules, out)?;
        }

        self.step(Step::Others)?;
        // Asked again: a worktree may have been added by now.
        let elsewhere = self.checked_out_elsewhere()?;
        for name in left.changed.iter().filter(|n| !in_unit(n)) {
            self.one_ref(&left, name, &elsewhere, &submodules, out)?;
        }
        Ok(())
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
        let index = match std::fs::symlink_metadata(&index_file) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            _ => {
                let copy = self.work.join("index.command");
                std::fs::write(&copy, read_capped(&index_file, MAX_INDEX)?)
                    .map_err(|e| format!("the command's index could not be read: {e}"))?;
                match self.git(&[("GIT_INDEX_FILE", &copy)], &["ls-files", "-s", "-z"], &[]) {
                    Ok(listing) => Ok(Some(listing)),
                    Err(_) => Err(()),
                }
            }
        };
        let index_changed = match &index {
            Ok(listing) => listing.as_ref().map(|l| sha(l)) != self.record.index_listing_sha256,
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

    /// Receive the command's objects into a folder of the run's own, checked
    /// by git there. A pack is one unit and the loose objects together are one;
    /// units may need each other, so they are tried again, at most once per
    /// unit. Returns the new commits that add or change a submodule entry.
    fn receive(&mut self, left: &Left) -> Result<BTreeSet<String>, Stop> {
        self.deadline = Some(Instant::now() + RECEIVE_LIMIT);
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
                        if fed > MAX_FED {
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
        self.complete(left, &env)?;
        self.submodule_tips(left, &env)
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

    /// Every commit that could be applied or held is there with all it needs.
    fn complete(&self, left: &Left, env: &[(&str, &Path)]) -> Result<(), Stop> {
        let tips = self.tips(left);
        if tips.is_empty() {
            return Ok(());
        }
        let input = self.beyond_the_owners(tips.into_iter())?;
        self.git(env, &["rev-list", "--objects", "--quiet", "--stdin"], input.as_bytes())
            .map(drop)
            .map_err(|_| Stop::Nothing("some of the command's objects are missing or were not accepted".into()))
    }

    /// Why a commit among those is held.
    fn why_held(&self, id: &str) -> Why {
        match self.unchecked.borrow().contains(id) {
            true => Why::NotChecked,
            false => Why::Submodules,
        }
    }

    /// The new commits whose tree has a submodule entry that the value before
    /// (or else HEAD's, when the run began) does not have.
    fn submodule_tips(&self, left: &Left, env: &[(&str, &Path)]) -> Result<BTreeSet<String>, Stop> {
        let start = match target(&self.record.head) {
            Some(branch) => self.record.refs.get(branch).cloned(),
            None => Some(self.record.head.clone()),
        };
        // `None`: the entries could not be listed.
        let entries = |id: &str| -> Option<BTreeSet<Vec<u8>>> {
            match self.git(env, &["ls-tree", "-r", "-z", id], &[]) {
                Ok(out) => Some(out.split(|b| *b == 0).filter(|e| e.starts_with(b"160000 ")).map(<[u8]>::to_vec).collect()),
                // A tag of a blob has no tree, and no entries.
                Err(_) => {
                    let kind = self.git(env, &["cat-file", "-t", &format!("{id}^{{}}")], &[]);
                    kind.is_ok_and(|k| k.starts_with(b"blob")).then(BTreeSet::new)
                }
            }
        };
        let mut found = BTreeSet::new();
        for tip in self.tips(left) {
            let name = left.changed.iter().find(|n| left.refs.get(*n).is_some_and(|v| v == tip));
            let base = name.and_then(|n| self.record.refs.get(n)).or(start.as_ref());
            let base = base.and_then(|b| entries(b)).unwrap_or_default();
            let listed = entries(tip);
            if listed.is_none() {
                self.unchecked.borrow_mut().insert(tip.to_string());
            }
            if listed.is_none_or(|new| !new.is_subset(&base)) {
                found.insert(tip.to_string());
            }
        }
        Ok(found)
    }

    /// Bring into the repository one pack of exactly what is needed: what the
    /// tips reach and the owner's refs do not, and what only the command's
    /// staging area names.
    fn bring_in(&mut self, left: &Left) -> Result<(), Stop> {
        let env = self.incoming_env();
        let env: Vec<(&str, &Path)> = env.iter().map(|(k, v)| (*k, v.as_path())).collect();
        let tips = self.tips(left);
        let mut names = Vec::new();
        if !tips.is_empty() {
            let input = self.beyond_the_owners(tips.into_iter())?;
            names = self.git(&env, &["rev-list", "--objects", "--stdin"], input.as_bytes())?;
        }
        if let Ok(Some(listing)) = &left.index {
            let staged = staged_ids(listing);
            let found = self.git(&[], &["cat-file", "--batch-check"], staged.as_bytes())?;
            for line in String::from_utf8_lossy(&found).lines() {
                if let Some(id) = line.strip_suffix(" missing") {
                    // What neither folder has leaves the index not taken.
                    if self.git(&env, &["cat-file", "-e", id], &[]).is_ok() {
                        names.extend(format!("{id}\n").bytes());
                    }
                }
            }
        }
        self.deadline = None;
        // Only what the repository does not have: a repeat brings nothing twice.
        let lines = String::from_utf8_lossy(&names).into_owned();
        let ids: String = lines.lines().map(|l| format!("{}\n", l.split(' ').next().unwrap_or_default())).collect();
        let found = self.git(&[], &["cat-file", "--batch-check"], ids.as_bytes())?;
        let missing: BTreeSet<&str> =
            std::str::from_utf8(&found).unwrap_or_default().lines().filter_map(|l| l.strip_suffix(" missing")).collect();
        let names: String =
            lines.lines().filter(|l| l.split(' ').next().is_some_and(|id| missing.contains(id))).map(|l| format!("{l}\n")).collect();
        if names.is_empty() {
            return Ok(());
        }
        let pack = self.work.join("final.pack");
        self.pack_up(&env, names.as_bytes(), &pack)?;
        let into = self.pack_file();
        std::fs::create_dir_all(into.parent().unwrap_or(self.git_dir)).map_err(|e| e.to_string())?;
        let into = into.to_string_lossy().into_owned();
        if let Err(why) = self.git_streamed(&[], &["index-pack", "--strict", "--stdin", &into], open_plain(&pack)?, None) {
            self.remove_unfinished_pack();
            return Err(why.into());
        }
        Ok(())
    }

    fn count_unsigned(&self, left: &Left, out: &mut Outcome) -> Result<(), Stop> {
        let env = self.incoming_env();
        let env: Vec<(&str, &Path)> = env.iter().map(|(k, v)| (*k, v.as_path())).collect();
        let tips = left.changed.iter().filter_map(|n| left.refs.get(n)).chain([&left.head]).filter(|v| is_id(v));
        let input = self.beyond_the_owners(tips.map(String::as_str))?;
        let ids = self.git(&env, &["rev-list", "--stdin"], input.as_bytes())?;
        if ids.is_empty() {
            return Ok(());
        }
        out.unsigned_commits = unsigned(&self.git(&env, &["cat-file", "--batch"], &ids)?);
        Ok(())
    }

    /// Input for `rev-list --stdin`: from `tips`, without what the owner's
    /// refs reach.
    fn beyond_the_owners<'t>(&self, tips: impl Iterator<Item = &'t str>) -> Result<String, Stop> {
        let mut input: String = tips.map(|t| format!("{t}\n")).collect();
        for id in self.owners_refs()?.values() {
            input.push_str(&format!("^{id}\n"));
        }
        Ok(input)
    }

    /// Put `id` under `refs/tool-kept/<run>/<rest>`.
    fn hold(&self, rest: &str, id: &str, why: Why, command: Option<String>, out: &mut Outcome) -> Result<(), Stop> {
        let ref_name = format!("{KEPT_REFS}/{}/{rest}", self.name);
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
    fn hold_head(&self, id: &str, why: Why, out: &mut Outcome) -> Result<(), Stop> {
        // Merging it brings the run's commits to where the owner is, when
        // that is what stood in the way.
        let merge = matches!(
            why,
            Why::OwnerMoved | Why::IndexLocked | Why::MarksOrSparse | Why::IndexNotKept | Why::InProgress | Why::BadIndex | Why::Recovered | Why::Refused
        );
        let command = merge.then(|| format!("git merge {KEPT_REFS}/{}/HEAD", self.name));
        self.hold("HEAD", id, why, command, out)
    }

    /// After a stop: hold what the repository does not have.
    fn hold_everything(&self, left: &Left, out: &mut Outcome) -> Result<(), Stop> {
        let refs = self.owners_refs()?;
        for name in left.changed.iter().filter(|n| *n != "refs/stash") {
            if let Some(id) = left.refs.get(name).filter(|v| is_id(v) && refs.get(name) != Some(v)) {
                self.hold_ref(name, id, Why::Recovered, out)?;
            }
        }
        let head = self.owners_head()?;
        let at = match target(&head) {
            Some(branch) => refs.get(branch).cloned(),
            None => Some(head.clone()),
        };
        if let Some(id) = self.commit_of_head(left).filter(|id| at.as_ref() != Some(id)) {
            self.hold_head(&id, Why::Recovered, out)?;
        }
        let index = self.owners_listing()?.map(|l| sha(&l));
        let command = left.index.as_ref().ok().and_then(|l| l.as_ref()).map(|l| sha(l));
        if left.index_changed && index != command {
            out.index_left = Some(Why::Recovered);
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
        elsewhere: &BTreeSet<String>,
        submodules: &BTreeSet<String>,
        out: &mut Outcome,
    ) -> Result<(), Stop> {
        let Err(why) = self.try_unit(left, unit, elsewhere, submodules, out)? else { return Ok(()) };
        for name in left.changed.iter().filter(|n| unit.contains(n.as_str())) {
            if let Some(id) = left.refs.get(name).filter(|v| is_id(v)) {
                self.hold_ref(name, id, why, out)?;
            }
        }
        if let Some(id) = self.commit_of_head(left) {
            self.hold_head(&id, why, out)?;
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

    fn try_unit(
        &mut self,
        left: &Left,
        unit: &BTreeSet<&str>,
        elsewhere: &BTreeSet<String>,
        submodules: &BTreeSet<String>,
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
        if unit.iter().any(|b| elsewhere.contains(*b)) {
            return Ok(Err(Why::OtherWorktree));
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
        let seen = self.seen()?;
        let owners = self.owners_listing()?;
        if owners.as_ref().map(|l| sha(l)) != self.record.index_listing_sha256 {
            return Ok(Err(Why::OwnerMoved));
        }
        let mut new_index = None;
        let mut before = None;
        if left.index_changed {
            let Ok(listing) = &left.index else { return Ok(Err(Why::BadIndex)) };
            let listing = listing.as_deref().unwrap_or_default();
            if submodule_entries(listing) != submodule_entries(owners.as_deref().unwrap_or_default()) {
                return Ok(Err(Why::Submodules));
            }
            let Some(file) = self.build_index(listing)? else { return Ok(Err(Why::BadIndex)) };
            new_index = Some(file);
            if seen.marks {
                return Ok(Err(Why::MarksOrSparse));
            }
            before = match self.tree_of_owners_index()? {
                Ok(tree) => tree,
                Err(()) => return Ok(Err(Why::IndexNotKept)),
            };
        }
        if seen.sparse && left.index_changed {
            return Ok(Err(Why::MarksOrSparse));
        }

        // Held before anything is locked: without it no index goes in.
        let held = before.map(|tree| (format!("{KEPT_REFS}/{}/index-before", self.name), tree));
        if let Some((name, tree)) = &held {
            if self.update_refs(&format!("update {name} {tree}\n")).is_err() {
                return Ok(Err(Why::IndexNotKept));
            }
        }
        let not_needed = |taking: &Self| {
            if let Some((name, tree)) = &held {
                let _ = taking.update_refs(&format!("delete {name} {tree}\n"));
            }
        };

        let Some(lock) = self.lock(new_index.as_deref())? else {
            not_needed(self);
            return Ok(Err(Why::IndexLocked));
        };
        let result = self.locked(left, unit, &changed, new_index.is_some(), &lock, &seen, out);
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

    /// What is asked of the owner's repository before the lock, with the bytes
    /// of the files the answers came from.
    fn seen(&self) -> Result<Seen, Stop> {
        let index = self.git_dir.join("index");
        let marks = std::fs::symlink_metadata(&index).is_ok() && git_private::index_has_marks(self.tree, &index).map_err(quiet)?;
        Ok(Seen {
            index: file_sha(&index),
            settings: [file_sha(&self.git_dir.join("config")), file_sha(&self.git_dir.join("config.worktree"))],
            marks,
            sparse: git_private::uses_sparse_checkout(self.tree, self.git_dir).map_err(quiet)?,
        })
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
        let head = self.git(&[], &["rev-parse", "HEAD^{tree}"], &[]).unwrap_or_default();
        Ok(Ok((tree != head).then(|| String::from_utf8_lossy(&tree).trim().to_string())))
    }

    /// With the owner's index locked: compare, move the branches, switch HEAD,
    /// put the new index in. `Ok(Ok(true))` when the lock became the index.
    fn locked(
        &mut self,
        left: &Left,
        unit: &BTreeSet<&str>,
        changed: &[&String],
        install: bool,
        lock: &LockId,
        seen: &Seen,
        out: &mut Outcome,
    ) -> Result<Result<bool, Why>, Stop> {
        // Asked again in the owner's repository, now that no index can change.
        if self.owners_head()? != self.record.head {
            return Ok(Err(Why::OwnerMoved));
        }
        let refs = self.owners_refs()?;
        if unit.iter().any(|b| refs.get(*b) != self.record.refs.get(*b)) {
            return Ok(Err(Why::OwnerMoved));
        }
        if git_private::operation_in_progress(self.git_dir) {
            return Ok(Err(Why::InProgress));
        }
        // Unchanged bytes give the answers they gave.
        let index = self.git_dir.join("index");
        if file_sha(&index) != seen.index {
            if self.owners_listing()?.map(|l| sha(&l)) != self.record.index_listing_sha256 {
                return Ok(Err(Why::OwnerMoved));
            }
            if install && seen.index.is_some() && git_private::index_has_marks(self.tree, &index).map_err(quiet)? {
                return Ok(Err(Why::MarksOrSparse));
            }
        }
        let settings = [file_sha(&self.git_dir.join("config")), file_sha(&self.git_dir.join("config.worktree"))];
        if install && settings != seen.settings && git_private::uses_sparse_checkout(self.tree, self.git_dir).map_err(quiet)? {
            return Ok(Err(Why::MarksOrSparse));
        }
        let elsewhere = self.checked_out_elsewhere()?;
        if unit.iter().any(|b| elsewhere.contains(*b)) {
            return Ok(Err(Why::OtherWorktree));
        }

        let (mut forward, mut back, mut plan) = (String::new(), String::new(), Vec::new());
        for name in changed {
            let new = &left.refs[*name];
            let old = self.record.refs.get(*name);
            match old {
                Some(old) => {
                    forward.push_str(&format!("update {name} {new} {old}\n"));
                    back.push_str(&format!("update {name} {old} {new}\n"));
                }
                None => {
                    if clashes(&refs, name) {
                        return Ok(Err(Why::Refused));
                    }
                    forward.push_str(&format!("create {name} {new}\n"));
                    back.push_str(&format!("delete {name} {new}\n"));
                }
            }
            plan.push(((*name).clone(), old.cloned(), new.clone()));
        }
        let head = (left.head != self.record.head).then(|| (self.record.head.clone(), left.head.clone()));
        self.journal.plan = Some(Plan { refs: plan.clone(), head: head.clone(), install });
        self.step(Step::Refs)?;
        // From here to the end nothing returns early: what was changed is
        // either completed or changed back.
        if !forward.is_empty() && self.update_refs(&forward).is_err() {
            self.undo_what_is_there(&plan, out);
            return Ok(Err(Why::Refused));
        }
        let (created, moved) = (out.created.len(), out.moved.len());
        for (name, old, new) in &plan {
            self.applied(name, old.as_deref(), new, out);
        }
        if let Some((old, new)) = &head {
            self.point(Step::Head)?;
            if self.switch_head(old, new).is_err() {
                self.change_back(&back, None, out, created, moved);
                return Ok(Err(Why::Refused));
            }
            out.head = Some(new.clone());
        }
        if !install {
            return Ok(Ok(false));
        }
        self.point(Step::Index)?;
        let started = Instant::now();
        let lock_file = self.git_dir.join("index.lock");
        loop {
            // Only TOOL's own lock is made the index.
            let ours = lock_id(&lock_file).as_ref() == Some(lock);
            if ours && std::fs::rename(&lock_file, &index).is_ok() {
                break;
            }
            // Otherwise a program has the index open.
            if !ours || started.elapsed() > RENAME_LIMIT {
                self.change_back(&back, head.as_ref(), out, created, moved);
                return Ok(Err(Why::IndexLocked));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        out.index_updated = true;
        Ok(Ok(true))
    }

    /// After a change of refs that reported a failure: what of it is there all
    /// the same is changed back, or named.
    fn undo_what_is_there(&self, plan: &[(String, Option<String>, String)], out: &mut Outcome) {
        let Ok(refs) = self.owners_refs() else {
            out.left_behind.push("an unfinished change: check `git status` before the next commit".into());
            return;
        };
        let there: Vec<_> = plan.iter().filter(|(name, _, new)| refs.get(name) == Some(new)).collect();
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
        }
    }

    /// Undo what `locked` had changed, and say so when that is not possible.
    fn change_back(&self, back: &str, head: Option<&(String, String)>, out: &mut Outcome, created: usize, moved: usize) {
        let head_back = head.is_none_or(|(old, new)| self.switch_head(new, old).is_ok());
        let refs_back = head_back && (back.is_empty() || self.update_refs(back).is_ok());
        if refs_back {
            out.created.truncate(created);
            out.moved.truncate(moved);
            out.head = None;
        } else {
            out.left_behind.push("an unfinished change: check `git status` before the next commit".into());
        }
    }

    /// A new index file of TOOL's own with the entries of `listing`, or `None`
    /// when git does not take every one of them as it is.
    fn build_index(&self, listing: &[u8]) -> Result<Option<PathBuf>, Stop> {
        let file = self.work.join("index.new");
        let env: &[(&str, &Path)] = &[("GIT_INDEX_FILE", &file)];
        let protect = ["-c", "core.protectNTFS=true", "-c", "core.protectHFS=true", "-c", "core.splitIndex=false"];
        let with = |args: &[&'static str]| [&protect[..], args].concat();
        let command = self.work.join("index.command");
        if command.exists() && git_private::index_has_marks(self.tree, &command).unwrap_or(true) {
            return Ok(None);
        }
        let found = self.git(&[], &["cat-file", "--batch-check"], staged_ids(listing).as_bytes())?;
        if String::from_utf8_lossy(&found).lines().any(|l| l.ends_with(" missing")) {
            return Ok(None);
        }
        self.git(env, &with(&["read-tree", "--empty"]), &[])?;
        if self.git(env, &with(&["update-index", "-z", "--index-info"]), listing).is_err() {
            return Ok(None);
        }
        // git leaves out a path it does not accept and still succeeds.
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
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&own).map_err(failed)?;
        file.write_all(&content).and_then(|()| file.sync_all()).map_err(failed)?;
        drop(file);
        let id = lock_id(&own).ok_or_else(|| "the index could not be locked".to_string())?;
        self.journal.lock = Some(id.clone());
        self.step(Step::Lock)?;
        // A hard link is made only where no file of that name exists.
        let made = std::fs::hard_link(&own, self.git_dir.join("index.lock"));
        let _ = std::fs::remove_file(&own);
        Ok(made.is_ok().then_some(id))
    }

    fn unlock(&self, lock: &LockId) {
        remove_own_lock(&self.git_dir.join("index.lock"), lock);
    }

    /// HEAD from `old` to `new`, only while it is still `old`. Switching a
    /// branch needs git 2.46 or later.
    fn switch_head(&self, old: &str, new: &str) -> Result<(), Stop> {
        let input = match (target(old), target(new)) {
            (Some(old), Some(new)) => format!("option no-deref\nsymref-update HEAD {new} ref {old}\n"),
            (None, Some(new)) => format!("option no-deref\nsymref-update HEAD {new} oid {old}\n"),
            (None, None) => format!("option no-deref\nupdate HEAD {new} {old}\n"),
            // Only on the way back from a switch away from a commit: git has
            // no old value to give for a symbolic HEAD here.
            (Some(_), None) => format!("option no-deref\nupdate HEAD {new}\n"),
        };
        self.update_refs(&input)
    }

    /// A branch, tag or note that HEAD does not stand on.
    fn one_ref(
        &self,
        left: &Left,
        name: &str,
        elsewhere: &BTreeSet<String>,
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
        if elsewhere.contains(name) {
            return self.hold_ref(name, new, Why::OtherWorktree, out);
        }
        // The owner may have switched onto it meanwhile.
        if target(&self.owners_head()?) == Some(name) {
            return self.hold_ref(name, new, Why::OwnerMoved, out);
        }
        let line = match old {
            Some(old) => format!("update {name} {new} {old}\n"),
            None => format!("create {name} {new}\n"),
        };
        let refs = self.owners_refs()?;
        if refs.get(name) != old {
            return self.hold_ref(name, new, Why::OwnerMoved, out);
        }
        if (old.is_none() && clashes(&refs, name)) || self.update_refs(&line).is_err() {
            return self.hold_ref(name, new, Why::Refused, out);
        }
        self.applied(name, old.map(String::as_str), new, out);
        Ok(())
    }
    /// One transaction of `update-ref --stdin`, with a reflog entry that names
    /// the run.
    fn update_refs(&self, lines: &str) -> Result<(), Stop> {
        let reason = format!("TOOL: taken over from run {}", self.name);
        self.git(&[], &["update-ref", "--create-reflog", "-m", &reason, "--stdin"], lines.as_bytes())?;
        Ok(())
    }

    /// The gateway's hardened git in the owner's repository.
    fn command(&self, env: &[(&str, &Path)], args: &[&str]) -> Result<std::process::Command, String> {
        #[cfg(test)]
        CALLS.with_borrow_mut(|c| c.push(verb(args).to_string()));
        let mut command = hardened_git(&GitAt::repo(self.tree)).map_err(|e| e.to_string())?;
        let nothing = if cfg!(windows) { "NUL" } else { "/dev/null" };
        command
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_GRAFT_FILE", nothing)
            .env("GIT_COMMITTER_NAME", "TOOL")
            .env("GIT_COMMITTER_EMAIL", "tool@localhost")
            .envs(env.iter().copied())
            .args(args);
        Ok(command)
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
                Some(from) => from.take(MAX_OUTPUT + 1).read_to_end(&mut bytes).map(|_| bytes),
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
        return Err(format!("git {verb} failed"));
    }
    if out.len() as u64 > MAX_OUTPUT {
        return Err(format!("git {verb} answered more than is read"));
    }
    Ok(out)
}

/// An error that may repeat git's text: logged, and a fixed sentence shown.
fn quiet(error: String) -> String {
    tracing::warn!(error = %error, "A question about the repository failed");
    "git could not be asked about the repository".into()
}

/// What was asked of the owner's repository before the lock.
struct Seen {
    index: Option<String>,
    settings: [Option<String>; 2],
    marks: bool,
    sparse: bool,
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

/// How many commits of a `cat-file --batch` answer have no signature header.
/// Only the headers count: a message can say anything.
fn unsigned(batch: &[u8]) -> usize {
    let mut rest = batch;
    let mut count = 0;
    while let Some(end) = rest.iter().position(|b| *b == b'\n') {
        let size = String::from_utf8_lossy(&rest[..end]).rsplit(' ').next().and_then(|s| s.parse::<usize>().ok());
        let Some(size) = size else { break };
        let body = rest.get(end + 1..).unwrap_or_default();
        let body = &body[..size.min(body.len())];
        let signed = body
            .split(|b| *b == b'\n')
            .take_while(|line| !line.is_empty())
            .any(|line| line.starts_with(b"gpgsig ") || line.starts_with(b"gpgsig-sha256 "));
        count += usize::from(!signed);
        rest = rest.get(end + 1 + size + 1..).unwrap_or_default();
    }
    count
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

/// Whether a new ref would be the same file as another one where names differ
/// in case only.
fn clashes(refs: &BTreeMap<String, String>, name: &str) -> bool {
    refs.keys().any(|n| n != name && n.eq_ignore_ascii_case(name))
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
