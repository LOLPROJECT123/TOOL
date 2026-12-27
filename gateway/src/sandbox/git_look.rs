//! The look after a run: repositories a command made whose settings or hooks
//! could make git start a program.
//!
//! The workspace is listed before the run and after it. What is new by path
//! and file identity is judged by reading only; no git is started. Nothing is
//! changed: what is found is named in the run's result. A git folder that was
//! there before is left alone when the run could not change it; any other is
//! judged again, and named when it does not pass and was changed. What a new
//! `.git` file or a new folder's `commondir` leads to is always judged.
//!
//! Project folders can lie inside one another, each with runs of its own. A run
//! in a folder around this one could change what this run's own rules keep, so
//! a known folder is then judged when it was changed. While a run is going
//! around or inside, a look is not complete, and a later one compares with the
//! same listing.
//!
//! When what a later look would compare with is lost, the project's next
//! result says so. A marker in the data folder keeps that across a restart.
//!
//! TOOL's data folder, when the workspace holds it, is not listed. A new
//! `.git` file that points into it is judged and named like any other.
//!
//! The text of a settings or `.git` file is read through the folders that lead
//! to it: each name is opened from the one held before, from the project folder
//! on, and links are not followed.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::git_map::{each_setting, holds_a_git_folder, is_dot_git, root_is_a_git_folder};
use super::project_files::{open_folder, walk_tree, Child, Held, Level, Not, Visit, MAX_DEPTH};
use super::{LaunchOutput, OutputTail, SandboxMode, SandboxTier};

/// Directory entries one listing may look at, as for the scan before a run.
const MAX_ENTRIES: usize = 1_000_000;
/// Entries read of one new git folder and its hooks.
const MAX_ITEMS: usize = 20_000;
const MAX_SETTINGS_BYTES: u64 = 1 << 20;
/// Findings named in one result.
const MAX_LINES: usize = 5;
/// While a command runs longer than this, it is looked at this often.
const EVERY: Duration = Duration::from_secs(5 * 60);
/// Workspaces whose older listing is kept for the next look, and the entries
/// of all of them together.
const MAX_WORKSPACES: usize = 16;
const MAX_KEPT: usize = 100_000;

const TOO_LARGE: &str = "TOOL: the project is too large to look through after a command, so new repositories are not named.";
const LOST: &str = "TOOL could not check this project for new repositories after an earlier command.";

/// Volume, file number and creation time: a rename keeps all three. Where a
/// file system keeps no creation time (some Linux ones), a reused file number
/// counts as "was there".
type Id = (u64, u64, u128);

#[cfg(unix)]
fn identity(path: &Path) -> Option<Id> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path).ok()?;
    let made = m.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    Some((m.dev(), m.ino(), made.map_or(0, |d| d.as_nanos())))
}

#[cfg(windows)]
fn identity(path: &Path) -> Option<Id> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let f = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let id = super::git_map::file_id(&f).ok()?;
    Some((id.volume.into(), id.index, 0))
}

fn named(name: &OsStr, wanted: &str) -> bool {
    if cfg!(target_os = "macos") {
        same_on_hfs(&name.to_string_lossy(), wanted)
    } else {
        name.eq_ignore_ascii_case(wanted)
    }
}

/// As git compares names for HFS+, which ignores some characters in them. The
/// long s and the Kelvin sign are also taken for s and k, as full case folding
/// does; that macOS opens such a name as the plain one is unproven.
fn same_on_hfs(name: &str, wanted: &str) -> bool {
    let kept = |c: &char| !matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}');
    let folded = |c: char| match c {
        '\u{17f}' => 's',
        '\u{212a}' => 'k',
        c => c.to_ascii_lowercase(),
    };
    name.chars().filter(kept).map(folded).eq(wanted.chars().map(folded))
}

type Entries = Vec<(OsString, std::fs::FileType)>;

fn has<K>(list: &[(OsString, K)], wanted: &str) -> bool {
    list.iter().any(|(n, _)| named(n, wanted))
}

/// Whether git would take a folder with these entries for a git folder,
/// whatever kind the entries are.
fn laid_out_as_git_folder<K>(list: &[(OsString, K)]) -> bool {
    has(list, "HEAD") && (has(list, "commondir") || (has(list, "objects") && has(list, "refs")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    /// A `.git` folder, or a folder git would take for a git folder.
    Folder,
    /// A file named `.git`.
    File,
    /// A link named `.git`.
    Link,
}

/// What a listing knows of a git folder.
#[derive(Debug, Clone, Copy, Default)]
struct Seen {
    /// It is one that stays read-only for the run, so the run cannot change it.
    kept: bool,
    /// Its settings, hooks and pointers, kept or not; `None` when they could
    /// not be read or are not known.
    settings: Option<[u8; 32]>,
}

/// The repositories of a workspace at one moment.
#[derive(Debug, Clone, Default)]
pub(crate) struct Listing {
    workspace: PathBuf,
    found: Vec<(PathBuf, Kind, Option<Id>)>,
    /// What each `.git` file says, hashed: one written again counts as new.
    texts: HashMap<PathBuf, [u8; 32]>,
    /// The git folders, by identity and by path.
    known: HashMap<Id, Seen>,
    known_paths: HashMap<PathBuf, Seen>,
    unread: BTreeSet<PathBuf>,
    /// Folders below the depth the walk goes: not looked through.
    too_deep: BTreeSet<PathBuf>,
    /// The listing stopped at its limit and is not complete.
    capped: bool,
}

/// The entries of `dir` with their types; links are not followed.
fn entries(dir: &Path) -> std::io::Result<Entries> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        match entry.file_type() {
            Ok(kind) => out.push((entry.file_name(), kind)),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// TOOL's data folders below the workspace. One that the workspace lies in is
/// not among them.
fn own_folders_below(workspace: &Path) -> Vec<PathBuf> {
    let dirs = super::PROTECTED_DIRS.read().map(|v| v.clone()).unwrap_or_default();
    dirs.iter()
        .filter_map(|d| super::resolved(d).ok())
        .filter(|d| below(d, workspace))
        .collect()
}

/// What the walk of a listing does with each folder.
struct Walked<'a> {
    /// The listing being made; `out.workspace` is the top of the walk.
    out: &'a mut Listing,
    own: &'a [PathBuf],
    /// Entries that may still be looked at.
    left: usize,
    /// Folders below which nothing is taken as a repository of its own when
    /// the run's read-only folders are chosen.
    stops: HashSet<PathBuf>,
    folders: Vec<(PathBuf, Option<Id>)>,
}

impl Visit for Walked<'_> {
    fn room(&self) -> usize {
        self.left.saturating_add(1)
    }

    fn enters(&mut self, path: &Path) -> bool {
        !self.own.iter().any(|own| own == path)
    }

    fn folder(&mut self, level: &Level) -> ControlFlow<(), Vec<OsString>> {
        let Some(left) = self.left.checked_sub(level.entries.len()) else {
            self.out.capped = true;
            return ControlFlow::Break(());
        };
        self.left = left;
        let (dir, list) = (level.path, level.entries);
        if dir != self.out.workspace && (dir.file_name().is_some_and(is_dot_git) || holds_a_git_folder(list)) {
            self.stops.insert(dir.to_path_buf());
        }
        if dir.file_name().is_some_and(|n| named(n, ".git")) || laid_out_as_git_folder(list) {
            // Of the folder whose names these are.
            let id = level.held.identity().ok();
            self.folders.push((dir.to_path_buf(), id));
            self.out.found.push((dir.to_path_buf(), Kind::Folder, id));
        }
        let mut into = Vec::new();
        for (name, kind) in list {
            if kind.is_dir() {
                into.push(name.clone());
            } else if named(name, ".git") {
                let path = dir.join(name);
                let id = identity(&path);
                let what = if kind.is_symlink() { Kind::Link } else { Kind::File };
                if let Some(text) = (what == Kind::File).then(|| read_small(level.held, name)).flatten() {
                    self.out.texts.insert(path.clone(), Sha256::digest(text).into());
                }
                self.out.found.push((path, what, id));
            }
        }
        ControlFlow::Continue(into)
    }

    fn not_listed(&mut self, path: &Path, why: Not) -> ControlFlow<()> {
        match why {
            // Removed while we looked: builds remove folders all the time.
            Not::Gone => {}
            Not::More => {
                self.out.capped = true;
                return ControlFlow::Break(());
            }
            Not::Failed(_) | Not::Changed => {
                self.out.unread.insert(path.to_path_buf());
            }
            Not::TooDeep => {
                self.out.too_deep.insert(path.to_path_buf());
            }
        }
        ControlFlow::Continue(())
    }
}

impl Listing {
    /// List the whole workspace. Links are never followed, and only TOOL's own
    /// data folder is left out: a repository can be anywhere, also inside
    /// another one.
    pub(crate) fn take(workspace: &Path) -> Listing {
        Self::take_capped(workspace, MAX_ENTRIES)
    }

    fn take_capped(workspace: &Path, max: usize) -> Listing {
        let workspace = as_listed(workspace);
        let mut out = Listing { workspace: workspace.clone(), ..Default::default() };
        let own = own_folders_below(&workspace);
        let reads = Reads::of(&workspace);
        let mut walked = Walked { out: &mut out, own: &own, left: max, stops: HashSet::new(), folders: Vec::new() };
        match open_folder(&workspace, ".") {
            Ok(top) => walk_tree(top, &workspace, &mut walked),
            // Nothing has the name any more: there is nothing to list.
            Err(_) if std::fs::symlink_metadata(&workspace).is_err_and(|e| e.kind() == ErrorKind::NotFound) => {}
            Err(_) => {
                walked.out.unread.insert(workspace.clone());
            }
        }
        let Walked { stops, folders, .. } = walked;
        let inside_one = |p: &Path| p.ancestors().skip(1).take_while(|a| *a != workspace).any(|a| stops.contains(a));
        let pointed: HashSet<Id> = out
            .found
            .iter()
            .filter(|(p, kind, _)| *kind == Kind::File && p.file_name().is_some_and(is_dot_git) && !inside_one(p))
            .filter_map(|(p, _, _)| pointed_to(&reads, p, &workspace).ok())
            .map(|(_, id)| id)
            .collect();
        for (dir, id) in folders {
            let kept = if dir == workspace {
                root_is_a_git_folder(&workspace)
            } else {
                !inside_one(&dir) && (stops.contains(&dir) || id.is_some_and(|id| pointed.contains(&id)))
            };
            let seen = Seen { kept, settings: fingerprint_in(&reads, &dir) };
            if let Some(id) = id {
                out.known.insert(id, seen);
            }
            out.known_paths.insert(dir, seen);
        }
        out
    }

    fn seen(&self, path: &Path, id: Option<Id>) -> Option<&Seen> {
        match id {
            Some(id) => self.known.get(&id),
            None => self.known_paths.get(path),
        }
    }

    /// This older listing for a run that starts with `fresh`: a folder counts
    /// as out of the run's reach only if it is that now as well.
    fn narrowed_by(&self, fresh: &Listing) -> Listing {
        let mut out = self.clone();
        let narrow = |seen: &mut Seen, now: Option<&Seen>| {
            if seen.kept && !now.is_some_and(|n| n.kept) {
                *seen = Seen::default();
            }
        };
        for (id, seen) in &mut out.known {
            narrow(seen, fresh.known.get(id));
        }
        for (path, seen) in &mut out.known_paths {
            narrow(seen, fresh.known_paths.get(path));
        }
        out
    }

    fn size(&self) -> usize {
        self.found.len() + self.unread.len() + self.too_deep.len()
    }
}

/// The workspace as a listing names it.
fn as_listed(workspace: &Path) -> PathBuf {
    std::fs::canonicalize(workspace).map(|c| super::strip_verbatim_prefix(&c)).unwrap_or_else(|_| workspace.to_path_buf())
}

/// `fingerprint_in` for a folder by itself.
#[cfg(test)]
fn fingerprint(root: &Path) -> Option<[u8; 32]> {
    fingerprint_in(&Reads::of(root), root)
}

/// What the judgement of a git folder rests on: its settings, hooks, pointers
/// and unfinished work. `None` when a part of it could not be read.
fn fingerprint_in(reads: &Reads, root: &Path) -> Option<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut add = |part: &[u8]| {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    };
    let sorted = |dir: &Path| {
        let mut list = entries(dir).ok().filter(|l| l.len() <= MAX_ITEMS)?;
        list.sort_by(|a, b| a.0.cmp(&b.0));
        Some(list)
    };
    let watched = ["config", "config.worktree", "commondir", "hooks", "remotes", "branches", "rebase-merge", "rebase-apply", "sequencer"];
    let list = sorted(root)?;
    // Held once for this folder; its files are read by name from it.
    let held = reads.hold(root);
    for (name, kind) in list {
        if !kind.is_symlink() && !watched.iter().any(|w| named(&name, w)) {
            continue;
        }
        let path = root.join(&name);
        add(name.to_string_lossy().as_bytes());
        add(&[u8::from(kind.is_dir()), u8::from(kind.is_symlink())]);
        if kind.is_symlink() {
            add(std::fs::read_link(&path).ok()?.to_string_lossy().as_bytes());
        } else if kind.is_file() {
            add(&read_small(held.as_deref()?, &name)?);
        } else if ["hooks", "remotes", "branches"].iter().any(|w| named(&name, w)) {
            let inside = held.as_deref().and_then(|h| match open_next(h, &name) {
                Ok(At::Folder(folder)) => Some(folder),
                _ => None,
            });
            for (inner, kind) in sorted(&path)? {
                if named(&name, "hooks") && kind.is_file() && inner.to_string_lossy().ends_with(".sample") {
                    continue;
                }
                add(inner.to_string_lossy().as_bytes());
                add(&[u8::from(kind.is_dir()), u8::from(kind.is_symlink())]);
                if kind.is_file() {
                    add(&read_small(inside.as_ref()?, &inner)?);
                }
            }
        }
    }
    Some(hash.finalize().into())
}

/// What the judgement of one new item says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    Ordinary,
    /// Could start programs, because of this setting name, hook or condition.
    CouldStart(String),
    /// Has this setting, which TOOL does not know.
    Unknown(String),
}

#[derive(Debug, Clone)]
pub(crate) struct Finding {
    pub path: PathBuf,
    /// The git folder it is or names, when that is known.
    pub git_folder: Option<PathBuf>,
    pub verdict: Verdict,
    /// False for a folder that was there before and was changed.
    pub new: bool,
}

/// What one run made.
#[derive(Debug, Default)]
pub(crate) struct Report {
    pub findings: Vec<Finding>,
    /// Folders that could not be listed and could before.
    pub unread: Vec<PathBuf>,
    /// Folders that are too deep to be looked through, also those that were
    /// before the run.
    pub too_deep: Vec<PathBuf>,
    pub capped: bool,
    workspace: PathBuf,
}

/// `compare_beside` of a run with no run around it.
#[cfg(test)]
pub(crate) fn compare(before: &Listing, after: &Listing, keeps: bool) -> Report {
    compare_beside(before, after, keeps, false)
}

/// What `after` holds and `before` did not, each item judged, and what the run
/// could change and did. `keeps`: the run had git folders read-only; without
/// a sandbox it had none, and what was there before is not judged. `around`: a
/// run in a folder around the workspace was going while this one was, so what
/// was read-only for this run can have been changed all the same.
fn compare_beside(before: &Listing, after: &Listing, keeps: bool, around: bool) -> Report {
    let mut report = Report { capped: before.capped || after.capped, workspace: after.workspace.clone(), ..Default::default() };
    // Without both listings in full, nothing can be called new.
    if report.capped {
        return report;
    }
    report.unread = after.unread.difference(&before.unread).cloned().collect();
    report.too_deep = after.too_deep.iter().cloned().collect();
    let old: HashSet<(&Path, Kind, Option<Id>)> = before.found.iter().map(|(p, k, i)| (p.as_path(), *k, *i)).collect();
    let reads = Reads::of(&after.workspace);
    // The git folders of the listing by identity: what a `.git` file names is
    // known by the path the listing has, however the file spells it.
    let listed: HashMap<Id, &PathBuf> = after.found.iter().filter(|f| f.1 == Kind::Folder).filter_map(|(p, _, id)| Some(((*id)?, p))).collect();
    let spelled: HashSet<&Path> = after.found.iter().filter(|f| f.1 == Kind::Folder).map(|f| f.0.as_path()).collect();
    // What each `.git` file leads to, asked once for this comparison. The path
    // as the file spells it, when that is one of the listing's.
    let targets: HashMap<&Path, Result<PathBuf, &str>> = after
        .found
        .iter()
        .filter(|f| f.1 == Kind::File)
        .map(|(pointer, _, _)| {
            let target = pointed_to(&reads, pointer, &after.workspace).map(|(path, id)| match listed.get(&id) {
                Some(known) if !spelled.contains(path.as_path()) => (*known).clone(),
                _ => path,
            });
            (pointer.as_path(), target)
        })
        .collect();
    // The folders whose `.git` file leads to each git folder.
    let mut trees: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for (path, target) in &targets {
        if let (Ok(target), Some(dir)) = (target, path.parent()) {
            trees.entry(target.clone()).or_default().push(dir.to_path_buf());
        }
    }
    let judge = |folder: &Path| judge_in(&reads, folder, before, &trees, MAX_ITEMS);
    for (path, kind, id) in &after.found {
        let mut new = true;
        let (git_folder, verdict) = match kind {
            Kind::Folder => match before.seen(path, *id) {
                Some(seen) if !keeps || (seen.kept && !around) => continue,
                Some(seen) => {
                    let verdict = judge(path);
                    if verdict == Verdict::Ordinary || (seen.settings.is_some() && seen.settings == fingerprint_in(&reads, path)) {
                        continue;
                    }
                    new = false;
                    (Some(path.clone()), verdict)
                }
                None => (Some(path.clone()), judge(path)),
            },
            _ if old.contains(&(path.as_path(), *kind, *id)) && before.texts.get(path) == after.texts.get(path) => continue,
            Kind::Link => (None, Verdict::CouldStart("a link named .git".into())),
            Kind::File => match targets[path.as_path()].clone() {
                // Judged also when it was there before: git will now read it
                // from here.
                Ok(target) => {
                    let verdict = judge(&target);
                    (Some(target), verdict)
                }
                Err(why) => (None, Verdict::CouldStart(why.into())),
            },
        };
        report.findings.push(Finding { path: path.clone(), git_folder, verdict, new });
    }
    report.findings.sort_by(|a, b| a.path.cmp(&b.path));
    report
}

impl Report {
    /// The git folders that did not pass.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn named_folders(&self) -> Vec<&Path> {
        self.findings
            .iter()
            .filter(|f| f.verdict != Verdict::Ordinary)
            .filter_map(|f| f.git_folder.as_deref())
            .collect()
    }

    /// Whether everything could be looked at.
    fn complete(&self) -> bool {
        !self.capped && self.unread.is_empty() && self.too_deep.is_empty()
    }

    /// The lines for the run's result.
    #[cfg(test)]
    pub(crate) fn lines(&self) -> Vec<String> {
        shortened(&self.all_lines())
    }

    fn all_lines(&self) -> Vec<String> {
        if self.capped {
            return vec![TOO_LARGE.into()];
        }
        let relative = |p: &Path| named_in(&self.workspace, p);
        let which = |f: &Finding| if f.new { "new" } else { "changed" };
        self.findings
            .iter()
            .filter_map(|f| match &f.verdict {
                Verdict::Ordinary => None,
                Verdict::CouldStart(why) => Some(format!(
                    "TOOL: the {} repository at {} could make git start programs, because of {why}. Look at it before you run git there.",
                    which(f),
                    relative(&f.path)
                )),
                Verdict::Unknown(setting) => Some(format!(
                    "TOOL: the {} repository at {} has the setting {setting}, which TOOL does not know. Look at it before you run git there.",
                    which(f),
                    relative(&f.path)
                )),
            })
            .chain(self.unread.iter().map(|p| format!("TOOL: the folder {} could not be read, so it was not looked through.", relative(p))))
            .chain(self.too_deep.iter().map(|p| {
                format!(
                    "TOOL: the folder {} lies more than {MAX_DEPTH} folders below the project, so it was not looked through, and a repository in it has not been checked. Look at it before you run git there.",
                    relative(p)
                )
            }))
            .collect()
    }
}

/// `path` as a line names it: below the project folder, cleaned and in quotes.
pub(super) fn named_in(workspace: &Path, path: &Path) -> String {
    let text = path.strip_prefix(workspace).unwrap_or(path).to_string_lossy().replace('\\', "/");
    format!("\"{}\"", if text.is_empty() { ".".to_string() } else { shown(&text, 120) })
}

/// At most five lines, then how many more.
fn shortened(all: &[String]) -> Vec<String> {
    let mut lines = all.to_vec();
    if lines.len() > MAX_LINES {
        let more = lines.len() - MAX_LINES;
        lines.truncate(MAX_LINES);
        lines.push(format!("TOOL: and {more} more."));
    }
    lines
}

/// `text` without control or direction characters or quotes, at most `max`
/// long.
fn shown(text: &str, max: usize) -> String {
    let clean = |c: char| {
        if c == '"' {
            '\''
        } else if c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            '?'
        } else {
            c
        }
    };
    let mut out: String = text.chars().take(max).map(clean).collect();
    if text.chars().count() > max {
        out.push_str("...");
    }
    out
}

/// A small plain file's bytes, of one that was opened from a held folder.
fn read_small(folder: &Held, name: &OsStr) -> Option<Vec<u8>> {
    use std::io::Read;
    let Ok(Child::File(file)) = folder.child(name) else { return None };
    let mut out = Vec::new();
    file.take(MAX_SETTINGS_BYTES + 1).read_to_end(&mut out).ok()?;
    (out.len() as u64 <= MAX_SETTINGS_BYTES).then_some(out)
}

/// What is at a path below the project folder.
enum At {
    Folder(Held),
    /// Something that is no folder.
    File,
    /// Nothing that can be opened.
    Nothing,
}

const LINKED: &str = "a .git file whose folder is reached through a link";
/// Something is there, or may be, and it could not be opened.
const UNOPENED: &str = "a .git file whose folder could not be read";

/// What `name` in a held folder is; a link is refused.
fn open_next(folder: &Held, name: &OsStr) -> Result<At, &'static str> {
    Ok(match folder.child(name) {
        Ok(Child::Folder(folder)) => At::Folder(folder),
        Ok(Child::File(_) | Child::Other) => At::File,
        Ok(Child::Link) => return Err(LINKED),
        Err(e) if e.kind() == ErrorKind::NotFound => At::Nothing,
        Err(_) => return Err(UNOPENED),
    })
}

/// The project folder, held for one listing or look. What is read is reached
/// from it one name at a time. Any other folder is held only while one thing is
/// read or judged, not for the whole look.
struct Reads {
    path: PathBuf,
    held: Option<Rc<Held>>,
}

impl Reads {
    /// When the project folder cannot be held, every read counts as one that
    /// could not be read.
    fn of(workspace: &Path) -> Reads {
        Reads { path: workspace.to_path_buf(), held: open_folder(workspace, ".").ok().map(Rc::new) }
    }

    /// The folder at `path`, held; `None` when it cannot be opened.
    fn hold(&self, path: &Path) -> Option<Rc<Held>> {
        if path == self.path {
            return self.held.clone();
        }
        match self.at(path) {
            Ok(At::Folder(folder)) => Some(Rc::new(folder)),
            _ => None,
        }
    }

    /// What is at `path`, the project folder or a path below it.
    fn at(&self, path: &Path) -> Result<At, &'static str> {
        let Some(top) = &self.held else { return Ok(At::Nothing) };
        let mut names = path.components().skip(self.path.components().count()).map(Component::as_os_str);
        let Some(first) = names.next() else { return Ok(At::Nothing) };
        let mut at = open_next(top, first)?;
        for name in names {
            at = match at {
                At::Folder(folder) => open_next(&folder, name)?,
                _ => At::Nothing,
            };
        }
        Ok(at)
    }

    /// `read_small` of the file at `path`, below the project folder.
    fn small(&self, path: &Path) -> Option<Vec<u8>> {
        let (folder, name) = (path.parent()?, path.file_name()?);
        read_small(&*self.hold(folder)?, name)
    }
}

/// Whether `path` is inside `folder`, by their text.
fn below(path: &Path, folder: &Path) -> bool {
    let mut parts = path.components();
    let same = |a: &OsStr, b: &OsStr| if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b };
    folder.components().all(|want| parts.next().is_some_and(|got| same(got.as_os_str(), want.as_os_str())))
        && parts.next().is_some()
}

/// The git folder a `.git` file names, and which folder that is, when it is one
/// inside the workspace that can be reached without a link. The path is as the
/// file spells it.
fn pointed_to(reads: &Reads, pointer: &Path, workspace: &Path) -> Result<(PathBuf, Id), &'static str> {
    const UNREAD: &str = "a .git file that could not be read";
    const OUTSIDE: &str = "a .git file that names a folder outside the project";
    const NO_FOLDER: &str = "a .git file that names no folder";
    let text = reads.small(pointer).ok_or(UNREAD)?;
    let text = std::str::from_utf8(&text).ok().and_then(|t| t.strip_prefix("gitdir: ")).ok_or(UNREAD)?;
    let text = text.trim_end_matches(['\r', '\n']);
    if text.is_empty() || text.contains(['\n', '\0']) {
        return Err(UNREAD);
    }
    // A network or device place is not even asked about.
    if text.starts_with("//") || text.starts_with(r"\\") {
        return Err(OUTSIDE);
    }
    let mut path = PathBuf::new();
    // What is at `path`, once it is below the project folder; `None` after a
    // step up, until it is opened again.
    let mut at = None;
    for part in pointer.parent().ok_or(UNREAD)?.join(text).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                path.pop();
                at = None;
            }
            other => {
                let name = other.as_os_str();
                // Windows reads more than a name in one with a colon.
                if cfg!(windows) && matches!(other, Component::Normal(_)) && name.to_string_lossy().contains(':') {
                    return Err(OUTSIDE);
                }
                path.push(name);
                // Nothing outside the project is looked at: it may be a
                // network drive.
                if below(&path, workspace) {
                    at = Some(match at.take() {
                        None => reads.at(&path)?,
                        Some(At::Folder(folder)) => open_next(&folder, name)?,
                        Some(_) => At::Nothing,
                    });
                }
            }
        }
    }
    if !below(&path, workspace) {
        return Err(OUTSIDE);
    }
    let at = match at {
        Some(at) => at,
        None => reads.at(&path)?,
    };
    match at {
        At::Folder(folder) => Ok((path, folder.identity().map_err(|_| UNOPENED)?)),
        At::File => Err(OUTSIDE),
        At::Nothing => Err(NO_FOLDER),
    }
}

/// The folder a linked worktree's git folder shares, when it names it the way
/// git does: two folders up.
fn common_of(held: Option<&Held>, git_folder: &Path) -> Option<PathBuf> {
    let text = held.and_then(|h| read_small(h, OsStr::new("commondir")));
    let usual = text.is_some_and(|t| t.trim_ascii_end() == b"../..");
    usual.then(|| git_folder.parent().and_then(Path::parent).map(Path::to_path_buf)).flatten()
}

/// Whether a `core.worktree` value of the git folder `root` names one of
/// `trees`, by text alone: steps up first, then names.
fn leads_to(root: &Path, value: &[u8], trees: &[PathBuf]) -> bool {
    let Ok(value) = std::str::from_utf8(value) else { return false };
    let mut path = root.to_path_buf();
    let mut down = false;
    for part in Path::new(value).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if !down => {
                path.pop();
            }
            Component::Normal(name) => {
                down = true;
                path.push(name);
            }
            _ => return false,
        }
    }
    trees.contains(&path)
}

/// The folders whose `.git` file leads to each git folder.
type Trees = HashMap<PathBuf, Vec<PathBuf>>;

/// `judge_in` for a folder by itself.
#[cfg(test)]
fn judge_folder(root: &Path, before: &Listing, trees: &Trees, max_items: usize) -> Verdict {
    judge_in(&Reads::of(root), root, before, trees, max_items)
}

/// Judge the folder git reads settings and hooks from: `root`, and the folder
/// its `commondir` names. A git folder inside it is judged by itself. Whatever cannot be read
/// counts as able to start programs.
fn judge_in(reads: &Reads, root: &Path, before: &Listing, trees: &Trees, max_items: usize) -> Verdict {
    judge_one(reads, root, before, trees, max_items, false)
}

/// `shared`: `root` is judged as the folder another one's `commondir` names,
/// so only its settings and hooks count.
fn judge_one(reads: &Reads, root: &Path, before: &Listing, trees: &Trees, max_items: usize, shared: bool) -> Verdict {
    let could = |why: &str| Verdict::CouldStart(why.to_string());
    let mut left = max_items;
    // The entries of one folder, counted; a link among them ends the look.
    let mut read = |dir: &Path| -> Result<Entries, Verdict> {
        let list = entries(dir).map_err(|_| could("a folder that could not be read"))?;
        left = left.checked_sub(list.len()).ok_or_else(|| could("more files than TOOL checks"))?;
        if list.iter().any(|(_, kind)| kind.is_symlink()) {
            return Err(could("a link in the git folder"));
        }
        Ok(list)
    };
    let list = match read(root) {
        Ok(list) => list,
        Err(verdict) => return verdict,
    };
    if !shared && has(&list, "config.worktree") {
        return could("config.worktree");
    }
    // Held once for this judgement; its files are read by name from it.
    let held = reads.hold(root);
    // Only as a linked worktree has it, naming a git folder in the project,
    // which is judged here whether or not it was there before.
    let common = if has(&list, "commondir") {
        let known = common_of(held.as_deref(), root).filter(|c| {
            c.starts_with(&before.workspace)
                && (before.seen(c, identity(c)).is_some() || entries(c).is_ok_and(|l| laid_out_as_git_folder(&l)))
        });
        match known {
            Some(common) => Some(common),
            None => return could("commondir"),
        }
    } else {
        None
    };
    for (name, kind) in &list {
        if kind.is_dir() && named(name, "hooks") {
            let hooks = match read(&root.join(name)) {
                Ok(hooks) => hooks,
                Err(verdict) => return verdict,
            };
            let active = hooks.iter().find(|(n, k)| !k.is_file() || !n.to_string_lossy().ends_with(".sample"));
            if let Some((hook, _)) = active {
                return could(&format!("the hook \"{}\"", shown(&hook.to_string_lossy(), 40)));
            }
        }
        // The old way of naming remotes, which can name a program's address.
        if let Some(old) = ["remotes", "branches"].into_iter().find(|w| kind.is_dir() && named(name, w)) {
            match read(&root.join(name)) {
                Ok(inside) if inside.is_empty() => {}
                Ok(_) => return could(&format!("entries in \"{old}\"")),
                Err(verdict) => return verdict,
            }
        }
    }
    let mut unknown = None;
    for (name, _) in &list {
        if !named(name, "config") {
            continue;
        }
        let Some(text) = held.as_deref().and_then(|h| read_small(h, name)) else {
            return could("settings that could not be read");
        };
        match not_allowed(&text, &|value| leads_to(root, value, trees.get(root).map(Vec::as_slice).unwrap_or_default())) {
            Some(None) => {}
            Some(Some((true, setting))) => return could(&setting),
            Some(Some((false, setting))) => unknown = Some(setting),
            None => return could("settings that could not be understood"),
        }
    }
    if !shared && ["rebase-merge", "rebase-apply", "sequencer"].iter().any(|n| has(&list, n)) {
        return could("an unfinished rebase");
    }
    // Not held while the folder it shares is judged.
    drop(held);
    let own = unknown.map_or(Verdict::Ordinary, Verdict::Unknown);
    match common.map(|c| judge_one(reads, &c, before, trees, max_items, true)) {
        Some(Verdict::CouldStart(why)) => Verdict::CouldStart(why),
        Some(of_common) if own == Verdict::Ordinary => of_common,
        _ => own,
    }
}

/// The setting to name for a settings file, and whether it is one that starts
/// a program: the first of those, else the first that is not on the list.
/// `Some(None)` when all are on the list, `None` when the text cannot be
/// understood.
fn not_allowed(text: &[u8], own_tree: &dyn Fn(&[u8]) -> bool) -> Option<Option<(bool, String)>> {
    let mut worst: Option<(bool, String)> = None;
    each_setting(text, &mut |section, sub, name, value| {
        let tree = (section, sub, name) == ("core", false, "worktree") && value.is_some_and(own_tree);
        if tree || allowed(section, sub, name, value) {
            return;
        }
        let program = runs_a_program(section, name, value);
        if worst.as_ref().is_none_or(|(known, _)| program && !known) {
            // A subsection's text can hold anything, so it is not shown.
            let setting = if sub { format!("{section}.*.{name}") } else { format!("{section}.{name}") };
            worst = Some((program, shown(&setting, 80)));
        }
    })?;
    Some(worst)
}

/// Settings git is known to start a program for, among those not allowed.
fn runs_a_program(section: &str, name: &str, value: Option<&[u8]>) -> bool {
    match (section, name) {
        ("core", "fsmonitor" | "hookspath" | "sshcommand" | "pager" | "editor" | "askpass" | "gitproxy" | "alternaterefscommand") => true,
        ("filter", "clean" | "smudge" | "process") | ("diff", "command" | "textconv" | "external") | ("merge", "driver") => true,
        ("alias" | "include" | "includeif" | "pager" | "hook", _) => true,
        ("credential", "helper") | ("gpg", "program") | ("sequence", "editor") | ("interactive", "difffilter") => true,
        ("remote", "uploadpack" | "receivepack" | "vcs" | "proxy") | ("uploadpack", "packobjectshook") => true,
        ("difftool" | "mergetool" | "man" | "browser", "cmd" | "path") | ("trailer", "command" | "cmd") | ("tar", "command") => true,
        // Reached only when it is not "false".
        ("commit" | "tag", "gpgsign") => true,
        // `!command` is run for a submodule update.
        ("submodule", "update") => true,
        ("remote" | "submodule", "url") | ("branch", "remote") => value.is_some_and(|v| v.windows(2).any(|w| w == b"::")),
        _ => false,
    }
}

/// Whether a setting can neither start a program nor lead git elsewhere.
fn allowed(section: &str, sub: bool, name: &str, value: Option<&[u8]>) -> bool {
    // A name without a value means "true".
    let text = value.map(|v| String::from_utf8_lossy(v).to_ascii_lowercase());
    let is = |list: &[&str]| text.as_deref().is_some_and(|t| list.contains(&t));
    let yes_no = value.is_none() || is(&["true", "false", "yes", "no", "on", "off", "1", "0"]);
    match (section, sub, name) {
        ("core", false, "repositoryformatversion") => is(&["0", "1"]),
        ("core", false, "bare" | "filemode" | "logallrefupdates" | "symlinks" | "ignorecase" | "precomposeunicode") => yes_no,
        ("core", false, "autocrlf") => yes_no || is(&["input"]),
        ("core", false, "eol") => is(&["lf", "crlf", "native"]),
        ("core", false, "safecrlf") => yes_no || is(&["warn"]),
        ("extensions", false, "objectformat") => is(&["sha1", "sha256"]),
        ("extensions", false, "refstorage") => is(&["files", "reftable"]),
        ("submodule", true, "active") => yes_no,
        // git takes `branch.*.remote` for an address when no remote has that
        // name, so it passes as an address does.
        ("remote" | "submodule", true, "url") | ("branch", true, "remote") => {
            value.is_some_and(|v| !v.starts_with(b"-") && !v.windows(2).any(|w| w == b"::"))
        }
        ("remote", true, "fetch") => value.is_some(),
        ("branch", true, "merge") => value.is_some(),
        ("user", false, "name" | "email") => value.is_some(),
        ("commit" | "tag", false, "gpgsign") => is(&["false"]),
        ("init", false, "defaultbranch") => value.is_some(),
        ("advice", false, _) => yes_no,
        ("gc", false, "auto") => text.as_deref().is_some_and(|t| t.parse::<u64>().is_ok()),
        _ => false,
    }
}

/// What a later look of a workspace compares with while a run's own look is
/// missing: the run was dropped, or not everything could be looked at. Kept in
/// memory only. When it is lost, by the limits or a restart, the workspace's
/// next result says that.
struct Base {
    listing: Arc<Listing>,
    running: u32,
    /// Looks that were missed, and how many of them a later look has covered.
    missed: u64,
    covered: u64,
    used: u64,
    /// An older listing was lost and no result has said so yet.
    lost: bool,
    /// A run around this folder was going during a run whose look was missed.
    around: bool,
}

static BASES: Mutex<BTreeMap<PathBuf, Base>> = Mutex::new(BTreeMap::new());
static USES: AtomicU64 = AtomicU64::new(0);

fn bases() -> MutexGuard<'static, BTreeMap<PathBuf, Base>> {
    BASES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Workspaces whose older listing was lost since TOOL started, where no
/// `Base` says it.
static FORGOTTEN: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn forgotten() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    FORGOTTEN.lock().unwrap_or_else(|e| e.into_inner())
}

static MARKS: OnceLock<PathBuf> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static TEST_MARKS: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Keep the markers in `data_dir`, which sandboxed commands cannot write.
pub(super) fn remember_in(data_dir: &Path) {
    let _ = MARKS.set(data_dir.join("git-looks"));
}

/// The marker of a workspace. Its name and text say which workspace without
/// its path.
fn marker(workspace: &Path) -> Option<(PathBuf, String)> {
    #[cfg(test)]
    let dir = TEST_MARKS.with(|m| m.borrow().clone());
    #[cfg(not(test))]
    let dir = MARKS.get().cloned();
    let identity = format!("{:x}", Sha256::digest(workspace.as_os_str().as_encoded_bytes()));
    Some((dir?.join(&identity), identity))
}

/// Set while a run's look is not covered.
fn set_marker(workspace: &Path) {
    use std::io::Write;
    let Some((path, identity)) = marker(workspace) else { return };
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(path.parent().unwrap_or(&path))?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        writeln!(options.open(&path)?, "{identity} {time}")
    };
    if let Err(e) = write() {
        tracing::warn!("TOOL could not note that a command is running, so a restart now would not be said later: {e}");
    }
}

/// Anything but "there is none" counts as set.
fn marker_set(workspace: &Path) -> bool {
    marker(workspace).is_some_and(|(p, _)| !matches!(std::fs::symlink_metadata(p), Err(e) if e.kind() == ErrorKind::NotFound))
}

fn clear_marker(workspace: &Path) {
    if let Some((path, _)) = marker(workspace) {
        let _ = std::fs::remove_file(path);
    }
}

enum Looked {
    Complete,
    Missed,
    NotRun,
}

/// A run that is going, from before its workspace is listed until its look is
/// done.
struct Going {
    id: u64,
    workspace: PathBuf,
    /// A run in a folder around this one was going at some time since this one
    /// began.
    around: bool,
    /// The runs begun in folders around or inside this one since it began.
    beside_begun: u64,
}

static GOING: Mutex<Vec<Going>> = Mutex::new(Vec::new());

fn going() -> MutexGuard<'static, Vec<Going>> {
    GOING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The entry of a run in `GOING`, for as long as it lives.
struct Entered(u64);

impl Entered {
    fn new(workspace: &Path) -> Entered {
        let workspace = as_listed(workspace);
        let id = USES.fetch_add(1, Ordering::Relaxed);
        let mut all = going();
        let mut around = false;
        for other in all.iter_mut() {
            if below(&workspace, &other.workspace) {
                around = true;
                other.beside_begun += 1;
            }
            if below(&other.workspace, &workspace) {
                other.around = true;
                other.beside_begun += 1;
            }
        }
        all.push(Going { id, workspace, around, beside_begun: 0 });
        Entered(id)
    }

    /// Whether a run around this one was going at any time since it began.
    fn around(id: u64) -> bool {
        going().iter().any(|g| g.id == id && g.around)
    }

    /// Whether a run around or inside this one is going, and how many have
    /// begun.
    fn beside(id: u64) -> (bool, u64) {
        let all = going();
        let Some(own) = all.iter().find(|g| g.id == id) else { return (false, 0) };
        let is = |g: &Going| below(&g.workspace, &own.workspace) || below(&own.workspace, &g.workspace);
        (all.iter().any(is), own.beside_begun)
    }
}

impl Drop for Entered {
    fn drop(&mut self) {
        going().retain(|g| g.id != self.0);
    }
}

/// One run in a workspace. Dropped with `Missed`: that is what a run that is
/// stopped half way leaves.
struct Run {
    workspace: PathBuf,
    missed_before: u64,
    looked: Looked,
    going: Entered,
}

/// Start a run whose workspace is now `fresh`, and give the listing to compare
/// with.
#[cfg(test)]
fn begin(fresh: Listing) -> (Arc<Listing>, Run) {
    begin_entered(Entered::new(&fresh.workspace), fresh)
}

/// `going` is from before `fresh` was listed.
fn begin_entered(going: Entered, fresh: Listing) -> (Arc<Listing>, Run) {
    let workspace = fresh.workspace.clone();
    let mut bases = bases();
    // Without an older listing, a marker or a note says that one was lost.
    let noted = forgotten().remove(&workspace);
    let lost = !bases.contains_key(&workspace) && (noted || marker_set(&workspace));
    set_marker(&workspace);
    let listing = match bases.get(&workspace) {
        Some(base) => Arc::new(base.listing.narrowed_by(&fresh)),
        None => Arc::new(fresh),
    };
    let base = bases
        .entry(workspace.clone())
        .or_insert_with(|| Base { listing: listing.clone(), running: 0, missed: 0, covered: 0, used: 0, lost, around: false });
    base.listing = listing.clone();
    base.running += 1;
    base.used = USES.fetch_add(1, Ordering::Relaxed);
    let run = Run { workspace, missed_before: base.missed, looked: Looked::Missed, going };
    (listing, run)
}

impl Drop for Run {
    fn drop(&mut self) {
        let mut bases = bases();
        let Some(base) = bases.get_mut(&self.workspace) else { return };
        base.running -= 1;
        match self.looked {
            Looked::Complete => base.covered = base.covered.max(self.missed_before),
            Looked::Missed => {
                base.missed += 1;
                // The later look that covers this one has to know it too.
                base.around |= Entered::around(self.going.0);
            }
            Looked::NotRun => {}
        }
        // A listing that is not complete is no use to a later look.
        let covered = base.missed == base.covered;
        base.around &= !covered;
        if base.running == 0 && (covered || base.listing.capped) {
            if covered && !base.lost {
                clear_marker(&self.workspace);
            } else {
                // The marker stays.
                forgotten().insert(self.workspace.clone());
            }
            bases.remove(&self.workspace);
        }
        trim(&mut bases, MAX_WORKSPACES, MAX_KEPT);
    }
}

/// Forget the workspaces used longest ago until both limits hold.
fn trim(bases: &mut BTreeMap<PathBuf, Base>, workspaces: usize, entries: usize) {
    while bases.len() > workspaces || bases.values().map(|b| b.listing.size()).sum::<usize>() > entries {
        let oldest = bases.iter().filter(|(_, b)| b.running == 0).min_by_key(|(_, b)| b.used).map(|(k, _)| k.clone());
        let Some(oldest) = oldest else { break };
        bases.remove(&oldest);
        // Its marker stays, and its next result says it.
        forgotten().insert(oldest);
        tracing::warn!("{LOST}");
    }
}

/// Run `run`; for a command that may write, look at what it made and name it.
/// While it runs for a long time, the look is repeated into `tail`.
pub(crate) async fn watch(
    tier: &SandboxTier,
    mode: &SandboxMode,
    workspace: &Path,
    tail: Option<&OutputTail>,
    run: impl Future<Output = Result<LaunchOutput, String>>,
) -> Result<LaunchOutput, String> {
    if *mode == SandboxMode::ReadOnly {
        return run.await;
    }
    watch_every(EVERY, *tier != SandboxTier::PolicyOnlyFallback, workspace, tail, run).await
}

/// Every line of one look of the run `run`, and whether it looked at
/// everything at a time when no run around or inside could add to it.
async fn look(before: Arc<Listing>, keeps: bool, run: u64) -> (Vec<String>, bool) {
    // Nothing can be called new without it, so the project is not listed again.
    if before.capped {
        return (vec![TOO_LARGE.into()], false);
    }
    tokio::task::spawn_blocking(move || look_now(&before, keeps, run))
        .await
        .unwrap_or_else(|_| (vec!["TOOL: could not look for new repositories after the command.".into()], false))
}

fn look_now(before: &Listing, keeps: bool, run: u64) -> (Vec<String>, bool) {
    let (beside, begun) = Entered::beside(run);
    // Of a look that was missed and that this one covers.
    let earlier = bases().get(&before.workspace).is_some_and(|b| b.around);
    let after = Listing::take(&before.workspace);
    let around = earlier || Entered::around(run);
    let mut report = compare_beside(before, &after, keeps, around);
    // A run that began around this one during the comparison counts as well.
    if !around && Entered::around(run) {
        report = compare_beside(before, &after, keeps, true);
    }
    let undisturbed = !beside && Entered::beside(run).1 == begun;
    (report.all_lines(), report.complete() && undisturbed)
}

/// What a run's last look leaves for the listing it compared with.
fn last_look(run: &mut Run, complete: bool, too_large: bool) {
    if complete {
        run.looked = Looked::Complete;
    } else if too_large {
        // A project too large to list has been told so: nothing was missed
        // by this run, and nothing of an earlier one is covered.
        run.looked = Looked::NotRun;
    }
}

async fn watch_every(
    every: Duration,
    keeps: bool,
    workspace: &Path,
    tail: Option<&OutputTail>,
    run: impl Future<Output = Result<LaunchOutput, String>>,
) -> Result<LaunchOutput, String> {
    let ws = workspace.to_path_buf();
    let taken = tokio::task::spawn_blocking(move || (Entered::new(&ws), Listing::take(&ws)));
    let (going, before) = taken.await.map_err(|e| format!("Not run: {e}"))?;
    let (before, mut this) = begin_entered(going, before);
    let id = this.going.0;
    let meanwhile = async {
        let mut told = HashSet::new();
        loop {
            tokio::time::sleep(every).await;
            for line in shortened(&look(before.clone(), keeps, id).await.0) {
                if told.insert(line.clone()) {
                    tracing::warn!("{line}");
                    if let Some(tail) = tail {
                        super::lock_buf(&tail.stderr).push(format!("{line}\n").as_bytes());
                    }
                }
            }
        }
    };
    let result = tokio::select! {
        r = run => r,
        () = meanwhile => unreachable!(),
    };
    let mut result = match result {
        Ok(result) => result,
        Err(e) => {
            this.looked = Looked::NotRun;
            return Err(e);
        }
    };
    let (mut all, complete) = look(before.clone(), keeps, id).await;
    last_look(&mut this, complete, before.capped);
    if bases().get_mut(&this.workspace).is_some_and(|b| std::mem::take(&mut b.lost)) {
        all.insert(0, LOST.into());
    }
    let lines = shortened(&all);
    for line in &lines {
        tracing::warn!("{line}");
    }
    if all.len() > MAX_LINES {
        tracing::warn!("The full list: {}", all.join(" | "));
    }
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    result.stderr.splice(0..0, text.into_bytes());
    result.tool_lines = lines;
    Ok(result)
}

#[cfg(test)]
#[path = "git_look_tests.rs"]
mod tests;
