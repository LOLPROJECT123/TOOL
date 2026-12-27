//! Linux (bubblewrap) and macOS (Seatbelt): a repository's git folders and
//! hooks folders are read-only for a sandboxed command, each as a whole.
//! `git_map` says where they are. The rules bind the command only: nothing
//! is opened, held or changed for anyone else.
//!
//! On Linux a command that may write gets a private git folder in place of the
//! project's `.git`, so that it can commit (`git_private`); what it made is
//! taken over when it has ended (`git_takeover`). The settings and hooks of
//! the repository stay as they are.

use super::git_map::{self, GitMap};
use super::git_private::{self, Seen, Settings};
use super::run_first;
use super::start_check::FOLDER_CHANGED;
use super::git_takeover::{self, Outcome, Why};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

/// What a run that may write in `workspace` keeps read-only, or why it is
/// not started. `home` is the gateway folder the command may also write to.
pub(crate) fn prepare(workspace: &Path, home: Option<&Path>) -> Result<GitMap, String> {
    let map = git_map::scan(workspace).map_err(|e| git_map::refused(&e))?;
    check_workspace(&map)?;
    check_link_targets(&map, home).map_err(|e| git_map::refused(&e))?;
    check_work_tree_folders(&map, cfg!(target_os = "macos"))?;
    Ok(map)
}

/// A missing folder is named as missing: it is in no listing, so only one that
/// is there can be spelled differently.
fn check_work_tree_folders(map: &GitMap, macos: bool) -> Result<(), String> {
    check_hooks_folders(map)?;
    if macos {
        check_spelling(map)?;
    }
    Ok(())
}

/// A workspace that is itself a git folder would be read-only as a whole.
fn check_workspace(map: &GitMap) -> Result<(), String> {
    if map.git_dirs.contains(&map.workspace) {
        return Err(git_map::refused("the folder is itself a git folder: open a folder with a working tree instead"));
    }
    Ok(())
}

/// macOS takes other letter case for a folder, its rules match letters: a
/// kept folder of the work tree is named as the disk spells it.
fn check_spelling(map: &GitMap) -> Result<(), String> {
    let hooks = map.hooks_dirs.iter().map(|d| (d, "the git settings spell"));
    let submodules = map.submodule_dirs.iter().map(|d| (d, "the repository's index spells"));
    for (dir, who) in hooks.chain(submodules).filter(|(d, _)| !map.git_dirs.iter().any(|g| d.starts_with(g))) {
        let mut at = map.workspace.clone();
        for part in dir.strip_prefix(&map.workspace).unwrap_or(dir).components() {
            let exact = std::fs::read_dir(&at).is_ok_and(|mut all| all.any(|e| e.is_ok_and(|e| e.file_name() == part.as_os_str())));
            if !exact {
                return Err(git_map::refused(&format!(
                    "{who} {} differently from the folder on disk: correct the letter case from a normal terminal",
                    dir.strip_prefix(&map.workspace).unwrap_or(dir).display()
                )));
            }
            at.push(part);
        }
    }
    Ok(())
}

/// What a linked hook leads to must not be in the command's own home folder.
fn check_link_targets(map: &GitMap, home: Option<&Path>) -> Result<(), String> {
    let Some(home) = home else { return Ok(()) };
    match map.link_targets.iter().find(|(_, to)| to.starts_with(home)) {
        Some((link, _)) => Err(format!(
            "{} {}; see {}",
            link.strip_prefix(&map.workspace).unwrap_or(link).display(),
            git_map::LINK_FIX,
            git_map::MORE
        )),
        None => Ok(()),
    }
}

/// A hooks folder outside the git folders is kept only when it exists:
/// bubblewrap binds nothing else, and macOS matches a path by its letters
/// while the disk may take other letter case. One inside a git folder is
/// covered with that folder.
fn check_hooks_folders(map: &GitMap) -> Result<(), String> {
    let missing = map.hooks_dirs.iter().find(|d| {
        !map.git_dirs.iter().any(|g| d.starts_with(g)) && !std::fs::symlink_metadata(d).is_ok_and(|m| m.is_dir())
    });
    match missing {
        Some(dir) => Err(git_map::refused(&format!(
            "the folder {} that core.hooksPath, init.templateDir or GIT_TEMPLATE_DIR names does not exist: create it (empty). If this repository is yours, you can instead run the hook tool's own install in a normal terminal. If a command made it, look at its settings and hooks first, or remove it.",
            dir.strip_prefix(&map.workspace).unwrap_or(dir).display()
        ))),
        None => Ok(()),
    }
}

/// What one run cannot change.
struct Kept<'a> {
    /// Git and hooks folders, each as a whole; none lies inside another.
    /// All three lists have parents before children.
    folders: Vec<&'a PathBuf>,
    /// Kept files outside those folders.
    files: Vec<&'a PathBuf>,
    /// The folders above all of these, parents first: they keep their names.
    names: Vec<&'a PathBuf>,
}

fn kept(map: &GitMap) -> Kept<'_> {
    let all: std::collections::BTreeSet<&PathBuf> = map.git_dirs.iter().chain(&map.hooks_dirs).chain(&map.submodule_dirs).collect();
    let mut folders: Vec<&PathBuf> =
        all.iter().copied().filter(|f| !all.iter().any(|a| a != f && f.starts_with(a))).collect();
    let outside = |p: &&PathBuf| !folders.iter().any(|f| p.starts_with(f));
    let mut files: Vec<&PathBuf> = map.files.iter().filter(outside).collect();
    let mut names: Vec<&PathBuf> = map.names.iter().filter(outside).collect();
    for list in [&mut folders, &mut files, &mut names] {
        list.sort_by_key(|p| p.components().count());
    }
    Kept { folders, files, names }
}

const NEW_REPOSITORY_NOTE: &str = "Sandboxed commands cannot make a new repository in the project on macOS. If this repository is yours, make it from a normal terminal. If a command made it, look at its settings and hooks first, or remove it.";
const CROSS_DEVICE_NOTE: &str = "For a sandboxed command, each folder above a git or hooks folder is its own mount: a direct rename or hard link across it fails with \"cross-device\", while `mv` works.";

/// A line to add to a command's output when it shows one of the two refusals
/// that the git note does not cover.
pub(crate) fn note_for_output(map: &GitMap, macos: bool, stdout: &[u8], stderr: &[u8]) -> Option<&'static str> {
    if map.git_dirs.is_empty() && map.hooks_dirs.is_empty() && map.submodule_dirs.is_empty() {
        return None;
    }
    let text = format!("{}\n{}", String::from_utf8_lossy(stdout), String::from_utf8_lossy(stderr)).to_lowercase();
    if macos {
        let new_repository = |l: &str| l.contains("operation not permitted") && (l.contains("/.git:") || l.contains("/.git'"));
        return text.lines().any(new_repository).then_some(NEW_REPOSITORY_NOTE);
    }
    text.contains("cross-device link").then_some(CROSS_DEVICE_NOTE)
}

/// bubblewrap arguments, to follow every other bind. `ws` is the path the
/// workspace is bound at, for writing.
///
/// Each folder above a kept one is bound onto itself, so it keeps its name;
/// then each git and hooks folder is bound read-only, as a whole, so a file
/// replaced in it is covered like the one before. The order matters: a later
/// bind of a folder would undo a read-only bind inside it, so no bind for
/// writing follows a read-only one.
///
/// A file outside those folders is bound alone, which lasts only as long as
/// the file is not replaced. That is accepted for a `.git` file; a settings
/// file in the project cannot be kept, and the command is not started.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn bwrap_args(map: &GitMap, ws: &Path) -> Result<Vec<PathBuf>, String> {
    bwrap_args_with(map, ws, None)
}

/// The same, for a run that has a private git folder. That folder is bound over
/// `.git`, after every bind for writing and before every read-only one. Of the
/// repository's own git folder the command then sees only the objects, at
/// `OBJECTS_AT`, and the hooks, `worktrees` and `modules` in their places,
/// all read-only.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn bwrap_args_with(map: &GitMap, ws: &Path, private: Option<&PrivateRun>) -> Result<Vec<PathBuf>, String> {
    let at = |p: &PathBuf| -> Result<PathBuf, String> {
        p.strip_prefix(&map.workspace)
            .map(|rel| ws.join(rel))
            .map_err(|_| git_map::refused(&format!("{} is not in the workspace", p.display())))
    };
    let kept = kept(map);
    if let Some(file) = kept.files.iter().find(|f| !f.file_name().is_some_and(|n| n == ".git")) {
        return Err(git_map::refused(&format!(
            "{} is a git settings file in the project: move it out of the project from a normal terminal (a file that `.git/config` includes can also go into .git)",
            file.strip_prefix(&map.workspace).unwrap_or(file).display()
        )));
    }
    let mut args = Vec::new();
    let mut bind = |flag: &str, from: PathBuf, to: PathBuf| args.extend([PathBuf::from(flag), from, to]);
    for p in &kept.names {
        bind("--bind", at(p)?, at(p)?);
    }
    if let Some(run) = private {
        let real = &run.git_dir;
        bind("--bind", run.private.clone(), at(real)?);
        bind("--ro-bind", real.join("objects"), PathBuf::from(OBJECTS_AT));
        let mut inside: Vec<PathBuf> = ["hooks", "worktrees", "modules"].iter().map(|n| real.join(n)).collect();
        for dir in map.hooks_dirs.iter().filter(|d| d.starts_with(real)) {
            if !inside.iter().any(|have| dir.starts_with(have)) {
                inside.push(dir.clone());
            }
        }
        for dir in inside.iter().filter(|d| std::fs::symlink_metadata(d).is_ok_and(|m| m.is_dir())) {
            bind("--ro-bind", at(dir)?, at(dir)?);
        }
    }
    let own = private.map(|run| &run.git_dir);
    for p in kept.folders.iter().filter(|p| Some(**p) != own).chain(&kept.files) {
        bind("--ro-bind", at(p)?, at(p)?);
    }
    Ok(args)
}

/// Where a run with a private folder reads the repository's objects.
pub(crate) const OBJECTS_AT: &str = "/run/tool-git/0/objects";
/// How long a private folder is kept when something in it was not taken over.
const KEPT_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Most bytes all kept private folders take together.
const KEPT_CAP: u64 = 2 << 30;
/// What a command that writes to a protected part is told in a run with a
/// private folder, in place of `git_map::NOT_SAVED_NOTE`.
pub(crate) const PRIVATE_RUN_NOTE: &str = "Sandboxed commands cannot change a repository's settings or hooks, or another repository in this folder. Use a normal terminal for those.";

/// The bubblewrap runs of this gateway: which of them has to wait, and which
/// git folders can get a private folder.
///
/// A run's paths are its project folder and everything it keeps, each with
/// which folder or file it was. A run is not started while a writing run is
/// going whose project holds one of its paths and does not keep it. A writing
/// run also waits for a run in a folder inside its project that it does not
/// keep. A git folder gets a private folder only when no command that is still
/// running could have made it: it was there at the launch of every such run
/// that may write it.
#[derive(Default)]
pub(crate) struct Launches {
    /// Numbers listings, runs and ends in the order they happen.
    next: u64,
    /// The runs that are not over.
    alive: Vec<Run>,
    /// Runs that ended after an open listing began, and when.
    ended: Vec<(u64, Run)>,
    /// The listings that are open, by their number.
    open: BTreeSet<u64>,
    /// Git folders that the look after a run has named.
    named: BTreeSet<PathBuf>,
}

/// Which folder or file a path is: device, file number and time of making.
/// `None` when it cannot be told.
type Which = Option<(u64, u64, u128)>;

#[cfg(unix)]
fn which(path: &Path) -> Which {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    let made = meta.created().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
    Some((meta.dev(), meta.ino(), made.map_or(0, |d| d.as_nanos())))
}

/// Elsewhere no run is registered; folders only, for the tests.
#[cfg(not(unix))]
fn which(path: &Path) -> Which {
    super::dir_id(path).ok().map(|id| (id.dev, id.ino, 0))
}

/// One bubblewrap run, as its project was listed for it.
struct Run {
    id: u64,
    writes: bool,
    /// Over, or stopped or out of time with processes not yet seen gone.
    ending: bool,
    workspace: PathBuf,
    git_dirs: BTreeSet<PathBuf>,
    /// The project folder and every project path that bubblewrap is given to
    /// keep.
    paths: BTreeMap<PathBuf, Which>,
}

impl Run {
    fn new<'a>(workspace: &Path, writes: bool, kept: impl IntoIterator<Item = &'a PathBuf>) -> Run {
        let folder = workspace.to_path_buf();
        let all = kept.into_iter().cloned().chain([folder.clone()]);
        let paths = all
            .map(|path| {
                let is = which(&path);
                (path, is)
            })
            .collect();
        Run { id: 0, writes, ending: false, workspace: folder, git_dirs: BTreeSet::new(), paths }
    }

    fn writing(map: &GitMap) -> Run {
        let kept = kept(map);
        let mut run = Run::new(&map.workspace, true, kept.names.into_iter().chain(kept.folders).chain(kept.files));
        run.git_dirs = map.git_dirs.iter().cloned().collect();
        run
    }

    /// Whether `path` lies in this run's project and this run does not keep
    /// what is there.
    fn lacks(&self, path: &Path, is: &Which) -> bool {
        path != self.workspace && path.starts_with(&self.workspace) && self.paths.get(path) != Some(is)
    }

    fn first_lacking<'a>(&self, other: &'a Run) -> Option<&'a Path> {
        other.paths.iter().find(|(path, is)| self.lacks(path, is)).map(|(path, _)| path.as_path())
    }
}

impl Launches {
    fn open_listing(&mut self) -> u64 {
        self.next += 1;
        self.open.insert(self.next);
        self.next
    }

    /// Ended runs are kept only while a listing older than their end is open.
    fn close_listing(&mut self, listing: u64) {
        self.open.remove(&listing);
        let oldest = self.open.first().copied();
        self.ended.retain(|(at, _)| oldest.is_some_and(|oldest| *at > oldest));
    }

    /// Why `run`, listed since `listing`, is not started.
    fn in_the_way(&self, listing: u64, run: &Run) -> Option<String> {
        let ended = self.ended.iter().filter(|(at, _)| *at > listing).map(|(_, run)| run);
        let mut writers = self.alive.iter().chain(ended).filter(|other| other.writes);
        // A path of `run`, not kept in the project of another one.
        let theirs = writers.find_map(|other| Some((other, other.first_lacking(run)?, other.workspace.as_path())));
        let (other, path, project) = theirs.or_else(|| {
            let mut others = self.alive.iter().filter(|_| run.writes);
            others.find_map(|other| {
                // One that started while this one was being listed may keep
                // what this listing did not see yet. Of an older one only the
                // folder it is in counts.
                let path = if other.id > listing {
                    run.first_lacking(other)
                } else {
                    let folder = other.workspace.as_path();
                    other.paths.get(folder).filter(|is| run.lacks(folder, is)).map(|_| folder)
                };
                Some((other, path?, run.workspace.as_path()))
            })
        })?;
        Some(match other.ending {
            true => "Not run: a command here has only just ended. Try again in a moment.".into(),
            false => wait_line(path, project, &run.workspace, &other.workspace),
        })
    }

    fn mark_ending(&mut self, run: u64) {
        if let Some(run) = self.alive.iter_mut().find(|r| r.id == run) {
            run.ending = true;
        }
    }

    fn register(&mut self, mut run: Run) -> u64 {
        self.next += 1;
        run.id = self.next;
        self.alive.push(run);
        self.next
    }

    fn end(&mut self, run: u64) {
        let Some(at) = self.alive.iter().position(|r| r.id == run) else { return };
        let mut run = self.alive.remove(at);
        if run.writes && !self.open.is_empty() {
            run.ending = true;
            self.next += 1;
            self.ended.push((self.next, run));
        }
    }

    fn refusal(&self, git_dir: &Path) -> Option<&'static str> {
        if self.named.contains(git_dir) {
            return Some("the look after an earlier run named its git folder");
        }
        let mut writers = self.alive.iter().filter(|r| r.writes);
        let newer = writers.any(|r| git_dir.starts_with(&r.workspace) && !r.git_dirs.contains(git_dir));
        newer.then_some("its git folder was made while a command that is still running could write there")
    }
}

static LAUNCHES: LazyLock<Mutex<Launches>> = LazyLock::new(Mutex::default);

fn lock(all: &Mutex<Launches>) -> std::sync::MutexGuard<'_, Launches> {
    all.lock().unwrap_or_else(|e| e.into_inner())
}

fn launches() -> std::sync::MutexGuard<'static, Launches> {
    lock(&LAUNCHES)
}

#[cfg(test)]
thread_local! {
    /// How long a test has this thread stay between the check and the
    /// registration of a run.
    static TEST_BEFORE_REGISTER: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
}

/// A listing of a project for a run, from before it begins until the run is
/// registered or given up.
pub(crate) struct Listing(&'static Mutex<Launches>, u64);

impl Listing {
    fn of(all: &'static Mutex<Launches>) -> Listing {
        let number = lock(all).open_listing();
        Listing(all, number)
    }

    /// Registers the writing run that `map` was listed for, or says why it is
    /// not started. The check and the registration are one step. `folder` is
    /// the project folder as `pin_dir` gave it.
    pub(crate) fn launch(self, folder: &Path, map: &GitMap) -> Result<Launched, String> {
        if map.workspace != folder {
            return Err(FOLDER_CHANGED.into());
        }
        self.register(Run::writing(map))
    }

    /// The same for a run that only reads `folder`, which is not resolved
    /// again here.
    pub(crate) fn launch_reading(self, folder: &Path) -> Result<Launched, String> {
        self.register(Run::new(folder, false, []))
    }

    /// Registers a run whose start is looked at, without the waiting rule: a
    /// writing one with its `map`, a reading one without. The listing stays
    /// open for `check`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn register_only(&self, folder: &Path, map: Option<&GitMap>) -> Result<Launched, String> {
        let run = match map {
            Some(map) if map.workspace != folder => return Err(FOLDER_CHANGED.into()),
            Some(map) => Run::writing(map),
            None => Run::new(folder, false, []),
        };
        Ok(Launched(self.0, lock(self.0).register(run)))
    }

    /// The waiting rule for a run that `register_only` took, when its start
    /// cannot be looked at after all.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn check(&self, launched: &Launched) -> Result<(), String> {
        let all = lock(self.0);
        let run = all.alive.iter().find(|run| run.id == launched.1);
        match run.and_then(|run| all.in_the_way(self.1, run)) {
            Some(why) => Err(why),
            None => Ok(()),
        }
    }

    fn register(self, run: Run) -> Result<Launched, String> {
        let mut all = lock(self.0);
        if let Some(why) = all.in_the_way(self.1, &run) {
            return Err(why);
        }
        #[cfg(test)]
        std::thread::sleep(TEST_BEFORE_REGISTER.get());
        let id = all.register(run);
        Ok(Launched(self.0, id))
    }
}

impl Drop for Listing {
    fn drop(&mut self) {
        lock(self.0).close_listing(self.1);
    }
}

/// The sentence for `path`, which is not kept in `project`. `own` and `others`
/// are the folders of the run that asks and of the one in its way.
fn wait_line(path: &Path, project: &Path, own: &Path, others: &Path) -> String {
    const THEN: &str = "Wait until that command has ended, or stop it, then run this again.";
    let below = path.strip_prefix(project).unwrap_or(path);
    let shown = one_line(&short(&below.display().to_string()));
    if path == others {
        format!("Not run: a command is still running in a folder inside this project (`{shown}`). {THEN}")
    } else if agent_copy(below) {
        format!("Not run: a copy of this project for an agent was made while another command is still running here. {THEN}")
    } else if path == own {
        format!("Not run: another command is still running in the project around this folder. {THEN}")
    } else {
        format!("Not run: a repository or hooks folder appeared in this project while another command is still running there (`{shown}`). {THEN}")
    }
}

/// Whether `below` is where TOOL puts its own copies of a project for agents,
/// one such copy, or that copy's `.git`.
fn agent_copy(below: &Path) -> bool {
    let parts: Vec<_> = below.iter().collect();
    parts.first().is_some_and(|first| *first == ".harness-worktrees")
        && (parts.len() <= 2 || (parts.len() == 3 && parts[2] == ".git"))
}

/// Call before the project is listed for a run.
pub(crate) fn listing() -> Listing {
    Listing::of(&LAUNCHES)
}

/// A run, from its launch until it is dropped.
pub(crate) struct Launched(&'static Mutex<Launches>, u64);

impl Launched {
    /// Call when the run was stopped or ran out of time.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn ending(&self) {
        lock(self.0).mark_ending(self.1);
    }
}

/// Keeps a run that was ended registered until its first process is seen gone,
/// for `limit` at most. Where that cannot be seen, for `limit`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn hold_until_gone(held: Launched, first: Option<run_first::First>, limit: Duration) {
    let end = std::time::Instant::now() + limit;
    if !first.is_some_and(|first| first.wait_end(limit).is_ok()) {
        std::thread::sleep(end.saturating_duration_since(std::time::Instant::now()));
    }
    drop(held);
}

/// For a test's run that is registered without the check.
#[cfg(test)]
pub(crate) fn launched(map: &GitMap) -> Launched {
    let id = launches().register(Run::writing(map));
    Launched(&LAUNCHES, id)
}

impl Drop for Launched {
    fn drop(&mut self) {
        lock(self.0).end(self.1);
    }
}

/// For the look after a run: `git_dir` gets no private folder from now on.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn name_git_folder(git_dir: &Path) {
    launches().named.insert(git_dir.to_path_buf());
}

/// Whether a run gets a private folder. `None`: the project has no `.git` of
/// its own, and nothing is said. `Some(Err)` says why there is none. `root`
/// holds the run folders.
pub(crate) fn private_git_dir(map: &GitMap, root: &Path, home: Option<&Path>) -> Option<Result<PathBuf, String>> {
    let git_dir = map.workspace.join(".git");
    let meta = std::fs::symlink_metadata(&git_dir).ok()?;
    if !meta.is_dir() {
        return Some(Err("its .git is a file, as in a linked worktree".into()));
    }
    if root.starts_with(&map.workspace) || home.is_some_and(|h| root.starts_with(h)) {
        return Some(Err("TOOL's data folder is inside a folder the command can write".into()));
    }
    if std::fs::symlink_metadata(git_dir.join("reftable")).is_ok() {
        return Some(Err("it stores its refs as reftable".into()));
    }
    let alternates = std::fs::read_to_string(git_dir.join("objects/info/alternates")).unwrap_or_default();
    let relative = alternates.lines().any(|l| !l.is_empty() && !l.starts_with('#') && !Path::new(l).is_absolute());
    if relative {
        return Some(Err("objects/info/alternates has a relative path".into()));
    }
    if let Some(why) = launches().refusal(&git_dir) {
        return Some(Err(why.into()));
    }
    Some(Ok(git_dir))
}

/// The private folder of one run. One that is dropped before `end` is kept.
pub(crate) struct PrivateRun {
    root: PathBuf,
    name: String,
    /// The repository's own git folder.
    git_dir: PathBuf,
    /// The private git folder.
    private: PathBuf,
    followed: Followed,
    /// What the launcher reports to, held open until the run is over.
    _status: Option<std::fs::File>,
    done: bool,
}

/// What is known of the run's first process.
enum Followed {
    /// No launcher starts this run: only a test's stand-in is run so.
    #[cfg_attr(not(test), allow(dead_code))]
    Not,
    /// One was, and its first process is not held.
    Lost,
    First(run_first::First),
}

impl PrivateRun {
    /// `ws` is the path the workspace is bound at.
    pub(crate) fn start(root: &Path, map: &GitMap, ws: &Path, git_dir: PathBuf) -> Result<Self, String> {
        let name = uuid::Uuid::new_v4().simple().to_string();
        if let Some(proc) = run_first::proc_root() {
            run_first::boot_id(&proc).ok_or("the computer's start could not be read")?;
        }
        let seen = Seen { settings: Settings::Copy, objects: PathBuf::from(OBJECTS_AT), hooks: ws.join(".git/hooks") };
        let private = git_private::snapshot(root, &name, &map.workspace, &git_dir, &seen)?;
        Ok(PrivateRun { root: root.to_path_buf(), name, git_dir, private: private.git_dir, followed: Followed::Lost, _status: None, done: false })
    }

    /// The folder of this run.
    pub(crate) fn folder(&self) -> PathBuf {
        self.root.join(&self.name)
    }

    /// The private git folder.
    #[cfg(test)]
    pub(crate) fn private_git_folder(&self) -> &Path {
        &self.private
    }

    /// Call before the launcher is started: from here on the run is taken over
    /// only once its first process is seen to have ended.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn launching(&mut self) -> Result<(), String> {
        if let Some(proc) = run_first::proc_root() {
            let boot = run_first::boot_id(&proc).ok_or("the computer's start could not be read")?;
            let namespace = run_first::pid_namespace(&proc).ok_or("the process namespace could not be read")?;
            git_private::note(&self.folder(), run_first::NAMESPACE, &namespace)?;
            git_private::note(&self.folder(), run_first::BOOT, &boot)?;
        }
        self.followed = Followed::Lost;
        Ok(())
    }

    /// Takes a handle on the launcher's first process, `pid`, and records it.
    /// Call while the launcher is a child that has not been waited for.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn launched(&mut self, pid: u32, launcher: u32) {
        let Some(proc) = run_first::proc_root() else { return };
        let (first, stat) = match run_first::first_of_launcher(&proc, pid, launcher) {
            Ok(found) => found,
            Err(why) => return tracing::warn!(pid, "{why}"),
        };
        let line = format!("{} {}\n", first.pid, stat.start);
        if let Err(e) = git_private::note(&self.folder(), run_first::PROCESS, &line) {
            tracing::warn!(error = %e, "The first process of a sandboxed run was not recorded");
        }
        self.followed = Followed::First(first);
    }

    /// The first process's number, once it is recorded.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn first_pid(&self) -> Option<u32> {
        match &self.followed {
            Followed::First(first) => Some(first.pid),
            _ => None,
        }
    }

    /// Records the run's first process. Gives what lets the launcher go on,
    /// only when it was recorded and `stop` does not say otherwise.
    #[cfg(target_os = "linux")]
    pub(crate) fn follow(&mut self, report: run_first::Report, launcher: Option<u32>, stop: &dyn Fn() -> bool) -> Option<run_first::Release> {
        let (pid, release) = report.started(stop, run_first::limit());
        self.launched(pid?, launcher?);
        (matches!(self.followed, Followed::First(_)) && !stop()).then_some(release)
    }

    /// What the launcher reports to is held until the run is over.
    #[cfg(target_os = "linux")]
    pub(crate) fn hold(&mut self, status: std::fs::File) {
        self._status = Some(status);
    }

    /// For a test's stand-in, which no launcher starts.
    #[cfg(test)]
    pub(crate) fn no_launcher(&mut self) {
        self.followed = Followed::Not;
    }

    /// The command was never started.
    pub(crate) fn discard(mut self) {
        self.done = true;
        if let Followed::First(first) = &self.followed {
            let _ = first.kill();
        }
        if let Err(e) = git_private::discard(&self.root, &self.name) {
            tracing::warn!(error = %e, "A private git folder could not be deleted");
        }
    }

    /// Call when the run is over. Gives the line for the owner, when there is
    /// something to say.
    /// `exit_code` is `None` when the run did not end with one, as when the
    /// launcher was ended by a signal: its processes may not be gone yet.
    pub(crate) fn end(mut self, timed_out: bool, cancelled: bool, exit_code: Option<i32>) -> Option<String> {
        let folder = self.folder();
        // Seen from outside: nothing of the run is going any more.
        // `over`: whether it is known that nothing of it is going.
        let (unseen, over) = match &self.followed {
            Followed::Not => (None, true),
            Followed::Lost => (Some("its processes could not be followed".to_string()), false),
            Followed::First(first) => match first.wait_end(run_first::limit()) {
                Ok(()) => (None, true),
                // Ended through the handle first, then kept.
                Err(why) => (Some(why), first.kill().and_then(|()| first.wait_end(run_first::limit())).is_ok()),
            },
        };
        let line = match not_taken_over(timed_out, cancelled, exit_code).map(String::from).or(unseen) {
            Some(why) => {
                // One that may still be going is not marked, so no sweep takes
                // its folder: the next start of a gateway looks at it.
                if over {
                    if let Err(e) = git_private::keep(&self.root, &self.name) {
                        tracing::warn!(error = %e, "A private git folder could not be marked as kept");
                    }
                }
                Some(one_line(&format!("Git: nothing was taken over because {why}; kept in {}.", folder.display())))
            }
            None => outcome_line(&git_takeover::take_over(&folder, &self.git_dir)),
        };
        self.done = true;
        git_private::sweep(&self.root, SystemTime::now(), KEPT_FOR, KEPT_CAP);
        line
    }
}

impl Drop for PrivateRun {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let over = match &self.followed {
            Followed::Not => true,
            Followed::Lost => false,
            Followed::First(first) => {
                let _ = first.kill();
                first.wait_end(Duration::from_millis(500)).is_ok()
            }
        };
        // A begun take-over is left for the next start of a gateway.
        if over && !git_takeover::may_have_begun(&self.folder()) {
            if let Err(e) = git_private::keep(&self.root, &self.name) {
                tracing::warn!(error = %e, "A private git folder could not be marked as kept");
            }
        }
    }
}

/// Why a run that is over is not taken over.
fn not_taken_over(timed_out: bool, cancelled: bool, exit_code: Option<i32>) -> Option<&'static str> {
    if cancelled {
        Some("the command was stopped")
    } else if timed_out {
        Some("the command ran out of time")
    } else if exit_code.is_none() {
        Some("the command did not end with an exit code")
    } else {
        None
    }
}

/// The run folders that no run of an earlier gateway process finished with.
/// Call before the first run starts.
pub(crate) fn unfinished_runs(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    let folders = entries.filter_map(Result::ok).filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path());
    folders.filter(|f| std::fs::symlink_metadata(f.join("kept")).is_err()).collect()
}

/// At the start of the gateway: hold the commits of the unfinished runs, delete
/// or mark their folders, and delete what was kept long enough. Gives the
/// lines for the log.
pub(crate) fn end_unfinished_runs(root: &Path, folders: Vec<PathBuf>) -> Vec<String> {
    let mut lines = Vec::new();
    for folder in folders {
        let Some(name) = folder.file_name().and_then(|n| n.to_str()) else { continue };
        // Left as it is for a later start, unless nothing of it is going.
        if let Err(why) = run_first::end_earlier_run(&folder) {
            lines.push(one_line(&format!("Git: a run of an earlier gateway was left as it is because {why}: {}.", folder.display())));
            continue;
        }
        let done = match git_private::read_record(&folder) {
            Ok(record) => {
                let line = outcome_line(&git_takeover::recover(&folder, &record.git_dir));
                lines.extend(line.map(|line| naming(&line, &folder, record.git_dir.parent())));
                Ok(())
            }
            // Begun and not to be opened: left as it is for a later start.
            Err(_) if git_takeover::may_have_begun(&folder) => {
                lines.extend(outcome_line(&git_takeover::unopened()).map(|line| naming(&line, &folder, None)));
                Ok(())
            }
            // Without a record the command was never started.
            Err(_) if has_no_record(&folder) => git_private::discard(root, name),
            Err(_) => git_private::keep(root, name),
        };
        if let Err(e) = done {
            tracing::warn!(error = %e, "A private git folder could not be ended");
        }
    }
    git_private::sweep(root, SystemTime::now(), KEPT_FOR, KEPT_CAP);
    lines
}

/// A line of `end_unfinished_runs` with the run's folder, and the repository
/// where the record told it.
fn naming(line: &str, folder: &Path, repository: Option<&Path>) -> String {
    let repository = repository.map(|at| format!(" Repository: {}.", at.display())).unwrap_or_default();
    one_line(&format!("{line} Run folder: {}.{repository}", folder.display()))
}

/// Write a line of `end_unfinished_runs` to the log: as a warning where the
/// run was not ended.
pub(crate) fn log_start_line(line: &str) {
    if line.starts_with("Git: an unfinished change") || line.starts_with("Git: a run of an earlier gateway was left") {
        tracing::warn!(detail = %line, "Sandbox: a run of an earlier gateway is not ended");
    } else {
        tracing::info!(detail = %line, "Sandbox: ended a run of an earlier gateway");
    }
}

#[cfg(test)]
thread_local! {
    /// What a test has the look for a run's record give.
    pub(crate) static TEST_RECORD_LOOK: std::cell::Cell<Option<std::io::ErrorKind>> = const { std::cell::Cell::new(None) };
}

/// Whether the run's record is not there. A look that fails in another way
/// does not say so.
fn has_no_record(folder: &Path) -> bool {
    let look = std::fs::symlink_metadata(folder.join("record.json"));
    #[cfg(test)]
    let look = TEST_RECORD_LOOK.get().map_or(look, |kind| Err(kind.into()));
    look.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// What to do about a run that cannot commit.
const COMMIT_ELSEWHERE: &str = "If this repository is yours, commit in a normal terminal. If a command made it, look at its settings and hooks first, or remove it.";

/// The line for a run that has no private folder.
pub(crate) fn no_private_line(why: &str) -> String {
    one_line(&format!("Git: no private git folder for this run ({why}), so this command cannot commit. {COMMIT_ELSEWHERE}"))
}

/// The same line where the take-over gives the reason as a sentence of its own.
pub(crate) fn read_only_git_line(sentence: &str) -> String {
    one_line(&format!("Git: {sentence} {COMMIT_ELSEWHERE}"))
}

/// Text on one line, whatever it was made of.
fn one_line(text: &str) -> String {
    text.chars().map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c }).collect()
}

fn short(text: &str) -> String {
    match text.char_indices().nth(200) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_string(),
    }
}

/// The first of a list, and how many more there are.
fn first_of(all: &[String]) -> Option<String> {
    let first = short(all.first()?);
    Some(match all.len() {
        1 => first,
        n => format!("{first} (and {} more)", n - 1),
    })
}

fn reason(why: Why) -> &'static str {
    match why {
        Why::OwnerMoved => "you changed it meanwhile",
        Why::IndexLocked => "another program holds the index lock",
        Why::MarksOrSparse => "your staging area has marks or sparse checkout",
        Why::IndexNotKept => "your staging area could not be kept as it is",
        Why::InProgress => "a merge, rebase or the like is not finished",
        Why::OtherWorktree => "the branch is checked out in another worktree",
        Why::BadIndex => "the command's staging area cannot be used",
        Why::TagExists => "the tag exists already",
        Why::Stash => "a stash entry",
        Why::Refused => "git did not accept it",
        Why::Recovered => "the gateway stopped during the run",
        Why::Submodules => "it adds or changes a submodule entry",
        Why::NotChecked => "it could not be checked for submodule entries",
        // A case added to the take-over without words of its own.
        #[allow(unreachable_patterns)]
        _ => "it could not be applied",
    }
}

/// What the owner is told about a take-over, on one line. `None` when there
/// was nothing to take over.
pub(crate) fn outcome_line(out: &Outcome) -> Option<String> {
    let kept_in = out.folder_kept.as_ref().map(|f| format!(" Kept in {}.", f.display())).unwrap_or_default();
    if let Some(said) = out.unfinished {
        return Some(format!("Git: {said}."));
    }
    if let Some(why) = &out.nothing_taken {
        return Some(one_line(&format!("Git: nothing was taken over: {}.{kept_in}", short(why))));
    }
    let mut taken: Vec<String> = out
        .created
        .iter()
        .chain(&out.moved)
        .map(|r| {
            let name = r.name.strip_prefix("refs/heads/").or_else(|| r.name.strip_prefix("refs/")).unwrap_or(&r.name);
            if r.rewound {
                format!("{name} (moved back)")
            } else {
                name.to_string()
            }
        })
        .collect();
    if out.head.is_some() {
        taken.push("HEAD".into());
    }
    if out.index_updated {
        taken.push("the staging area".into());
    }
    let mut left = Vec::new();
    let held: Vec<String> = out
        .kept
        .iter()
        .map(|k| {
            let command = k.command.as_ref().map(|c| format!(", to use it: `{c}`")).unwrap_or_default();
            format!("{} holds what was not applied ({}{command})", k.ref_name, reason(k.why))
        })
        .collect();
    left.extend(first_of(&held));
    if let Some(why) = out.index_left {
        left.push(format!("your staging area stayed as it was ({})", reason(why)));
    }
    let named: Vec<String> = out
        .not_applied
        .iter()
        .map(|n| match &n.command {
            Some(c) => format!("{}: `{c}`", n.what),
            None => n.what.clone(),
        })
        .collect();
    // The take-over names only so many; `unlisted` says how many more.
    left.extend(named.first().map(|first| match named.len() - 1 + out.unlisted {
        0 => format!("not applied: {}", short(first)),
        more => format!("not applied: {} (and {more} more)", short(first)),
    }));
    left.extend(first_of(&out.left_behind).map(|b| format!("left in the private folder: {b}")));
    // Kept for something that has no words of its own here.
    if left.is_empty() && out.folder_kept.is_some() {
        left.push("not everything was taken over".to_string());
    }

    if taken.is_empty() && left.is_empty() && out.unsigned_commits == 0 {
        return None;
    }
    let mut line = match taken.len() {
        0 => "Git: nothing was taken over.".to_string(),
        n if n > 5 => format!("Git: taken over: {} and {} more.", taken[..5].join(", "), n - 5),
        _ => format!("Git: taken over: {}.", taken.join(", ")),
    };
    if !left.is_empty() {
        line.push_str(&format!(" {}.", left.join("; ")));
    }
    if let Some(held) = &out.index_before {
        line.push_str(&format!(" Your staging area from before is held as {}.", short(held)));
    }
    line.push_str(&kept_in);
    if out.unsigned_commits > 0 {
        line.push_str(&format!(" New commits without a signature: {}.", out.unsigned_commits));
    }
    Some(one_line(&line))
}

/// A string literal of the Seatbelt profile language.
pub(crate) fn quoted(path: &Path) -> Result<String, String> {
    let text = path.to_str().ok_or_else(|| git_map::refused(&format!("{} is not valid text", path.display())))?;
    if text.chars().any(char::is_control) {
        return Err(git_map::refused(&format!("{text:?} contains a control character")));
    }
    Ok(format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// Seatbelt rules. They go last in the profile (later rules win), so that
/// nothing after them allows any of this again.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn seatbelt_rules(map: &GitMap) -> Result<String, String> {
    // New repositories are not made here.
    let mut out = format!(
        "(deny file-write-create file-link (require-all (subpath {}) (regex #\"/\\.[gG][iI][tT]$\")))",
        quoted(&map.workspace)?
    );
    // Kept folders and files are not changed, renamed, removed or given a
    // second name.
    let kept = kept(map);
    for p in &kept.folders {
        out.push_str(&format!("(deny file-write* file-link (subpath {}))", quoted(p)?));
    }
    for p in &kept.files {
        out.push_str(&format!("(deny file-write* file-link (literal {}))", quoted(p)?));
    }
    // The folders above them keep their names.
    for p in &kept.names {
        out.push_str(&format!("(deny file-write-unlink file-write-create (literal {}))", quoted(p)?));
    }
    Ok(out)
}

/// Some macOS versions may not know every rule name used above, and a profile
/// with an unknown name runs nothing and does not say why. So the names are
/// tried once per gateway start, with a small profile.
#[cfg(target_os = "macos")]
pub(crate) fn seatbelt_rules_known() -> Result<(), String> {
    static KNOWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let known = *KNOWN.get_or_init(|| {
        std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", "(version 1)(allow default)(deny file-write* file-link (literal \"/nonexistent\"))", "/usr/bin/true"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    });
    if known {
        Ok(())
    } else {
        Err(git_map::refused("this version of macOS does not accept a sandbox rule TOOL needs for it"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::git_map::tests::git_dir;

    /// A repository with a nested git folder, a hooks folder of the work
    /// tree two folders down, and a `.git` file.
    fn map() -> GitMap {
        let p = |rel: &str| PathBuf::from(format!("/w s/{rel}"));
        GitMap {
            git_dirs: vec![p(".git"), p(".git/modules/m")],
            files: vec![p(".git/config"), p("sub/.git")],
            hooks_dirs: vec![p(".git/hooks"), p("tools/git/hooks")],
            // Not in order, to show that the order is made here.
            names: vec![p("tools/git"), p(".git"), p("sub"), p("tools"), p(".git/modules")],
            workspace: PathBuf::from("/w s"),
            ..Default::default()
        }
    }

    fn words(args: Vec<PathBuf>) -> Vec<String> {
        args.iter().map(|a| a.to_string_lossy().replace('\\', "/")).collect()
    }

    #[test]
    fn bubblewrap_binds_names_first_then_whole_folders() {
        let args = words(bwrap_args(&map(), Path::new("/bound")).unwrap());
        let triples: Vec<String> = args.chunks(3).map(|c| format!("{} {}", c[0], c[1])).collect();
        assert_eq!(
            triples,
            [
                "--bind /bound/sub",
                "--bind /bound/tools",
                "--bind /bound/tools/git",
                "--ro-bind /bound/.git",
                "--ro-bind /bound/tools/git/hooks",
                "--ro-bind /bound/sub/.git",
            ]
        );
    }

    #[test]
    fn a_workspace_that_is_a_git_folder_is_not_accepted() {
        let mut m = map();
        check_workspace(&m).unwrap();
        m.git_dirs.push(m.workspace.clone());
        let said = check_workspace(&m).unwrap_err();
        assert!(said.starts_with("Not run:") && said.contains("itself a git folder"), "{said}");
    }

    #[test]
    fn a_hooks_folder_is_spelled_as_on_disk() {
        let t = tempfile::tempdir().unwrap();
        let ws = t.path().to_path_buf();
        std::fs::create_dir_all(ws.join(".husky").join("_")).unwrap();
        let mut m = GitMap { hooks_dirs: vec![ws.join(".husky").join("_")], workspace: ws.clone(), ..Default::default() };
        check_spelling(&m).unwrap();
        m.hooks_dirs = vec![ws.join(".HUSKY").join("_")];
        let said = check_spelling(&m).unwrap_err();
        assert!(said.starts_with("Not run:") && said.contains("letter case"), "{said}");
    }

    #[test]
    fn a_missing_hooks_folder_is_reported_as_missing() {
        let t = tempfile::tempdir().unwrap();
        let ws = t.path().to_path_buf();
        let m = GitMap { hooks_dirs: vec![ws.join(".husky").join("_")], workspace: ws, ..Default::default() };
        let said = check_work_tree_folders(&m, true).unwrap_err();
        assert!(said.contains("does not exist") && said.contains("create it"), "{said}");
    }

    #[test]
    fn other_refusals_get_their_own_line() {
        let m = map();
        let init = b"fatal: cannot mkdir /w s/new/.git: Operation not permitted";
        let link = b"ln: failed to create hard link 'a' => 'sub/b': Invalid cross-device link";
        assert_eq!(note_for_output(&m, true, b"", init), Some(NEW_REPOSITORY_NOTE));
        assert!(NEW_REPOSITORY_NOTE.contains("If this repository is yours, make it"), "{NEW_REPOSITORY_NOTE}");
        assert_eq!(note_for_output(&m, false, b"", link), Some(CROSS_DEVICE_NOTE));
        assert_eq!(note_for_output(&m, true, b"", b"x: Operation not permitted"), None);
        assert_eq!(note_for_output(&m, false, b"", init), None);
        assert_eq!(note_for_output(&GitMap::default(), false, b"", link), None);
    }

    #[test]
    fn an_included_file_in_the_work_tree_stops_bubblewrap() {
        let mut m = map();
        m.files.push(PathBuf::from("/w s/shared.cfg"));
        let said = bwrap_args(&m, Path::new("/bound")).unwrap_err();
        assert!(said.starts_with("Not run:") && said.contains("shared.cfg is a git settings file in the project"), "{said}");
        // Seatbelt keeps it by its path.
        assert!(seatbelt_rules(&m).unwrap().contains(r#"(literal "/w s/shared.cfg")"#));
    }

    #[test]
    fn seatbelt_rules_cover_whole_folders_and_quote_paths() {
        let mut m = map();
        m.files.push(PathBuf::from("/w s/a\"b\\c (1) [2]/config"));
        let rules = seatbelt_rules(&m).unwrap();
        assert!(rules.contains(r#"(deny file-write* file-link (literal "/w s/a\"b\\c (1) [2]/config"))"#), "{rules}");
        assert!(rules.contains(r#"(deny file-write* file-link (subpath "/w s/.git"))"#), "{rules}");
        assert!(rules.contains(r#"(deny file-write* file-link (subpath "/w s/tools/git/hooks"))"#), "{rules}");
        assert!(!rules.contains(".git/config") && !rules.contains(".git/modules"), "{rules}");
        assert!(rules.contains(r#"(deny file-write-unlink file-write-create (literal "/w s/tools"))"#), "{rules}");
        assert!(rules.contains(r#"(regex #"/\.[gG][iI][tT]$")"#), "{rules}");
        m.files = vec![PathBuf::from("/w s/a\nb")];
        assert!(seatbelt_rules(&m).is_err());
    }

    #[test]
    fn a_linked_hook_into_the_command_home_is_not_accepted() {
        let mut m = map();
        m.link_targets = vec![(PathBuf::from("/w s/.git/hooks/pre-commit"), PathBuf::from("/data/home/x"))];
        let said = check_link_targets(&m, Some(Path::new("/data/home"))).unwrap_err();
        assert!(said.contains("pre-commit") && said.contains(git_map::LINK_FIX), "{said}");
        assert!(said.contains("If TOOL says the hooks folder is a link"), "{said}");
        assert!(check_link_targets(&m, Some(Path::new("/data/other"))).is_ok());
        assert!(check_link_targets(&m, None).is_ok());
    }

    #[test]
    fn a_hooks_folder_of_the_work_tree_must_exist() {
        let t = tempfile::tempdir().unwrap();
        let ws = t.path().to_path_buf();
        git_dir(&ws.join(".git"), "");
        let mut m = GitMap {
            git_dirs: vec![ws.join(".git")],
            hooks_dirs: vec![ws.join(".git").join("hooks")],
            workspace: ws.clone(),
            ..Default::default()
        };
        // Covered with its git folder, and nothing is made.
        check_hooks_folders(&m).unwrap();
        assert!(!ws.join(".git/hooks").exists());
        m.hooks_dirs = vec![ws.join("tools").join("hooks")];
        let said = check_hooks_folders(&m).unwrap_err();
        assert!(said.starts_with("Not run:") && said.contains("tools") && said.contains("create it") && said.contains("install"), "{said}");
        assert!(!ws.join("tools").exists());
    }

    /// The runs of one test.
    fn own() -> &'static Mutex<Launches> {
        Box::leak(Box::default())
    }

    /// A project at `at` as listed: git folders, hooks folders and the folders
    /// that keep their names.
    fn listed(at: &str, git: &[&str], hooks: &[&str], names: &[&str]) -> GitMap {
        let under = |all: &[&str]| -> Vec<PathBuf> { all.iter().map(|rel| Path::new(at).join(rel)).collect() };
        GitMap { workspace: at.into(), git_dirs: under(git), hooks_dirs: under(hooks), names: under(names), ..Default::default() }
    }

    fn started(all: &'static Mutex<Launches>, map: &GitMap) -> Launched {
        Listing::of(all).launch(&map.workspace, map).expect("started")
    }

    fn not_started(listing: Listing, map: &GitMap) -> String {
        listing.launch(&map.workspace, map).err().expect("not started")
    }

    const THEN: &str = "Wait until that command has ended, or stop it, then run this again.";
    const JUST_ENDED: &str = "Not run: a command here has only just ended. Try again in a moment.";

    fn waits_for(path: &str) -> String {
        format!("Not run: a repository or hooks folder appeared in this project while another command is still running there (`{path}`). {THEN}")
    }

    fn around() -> String {
        format!("Not run: another command is still running in the project around this folder. {THEN}")
    }

    fn inside(path: &str) -> String {
        format!("Not run: a command is still running in a folder inside this project (`{path}`). {THEN}")
    }

    #[test]
    fn a_repository_that_appeared_during_a_run_waits_for_that_run() {
        let all = own();
        let running = started(all, &listed("/w", &[".git"], &[], &[]));
        let after = listed("/w", &[".git", "new/.git"], &[], &["new"]);
        assert_eq!(not_started(Listing::of(all), &after), waits_for("new"));
        // A `.git` file that is kept counts too.
        let mut pointer = listed("/w", &[".git"], &[], &[]);
        pointer.files.push("/w/.gitfile".into());
        assert_eq!(not_started(Listing::of(all), &pointer), waits_for(".gitfile"));
        drop(running);
        started(all, &after);
    }

    #[test]
    fn a_hooks_folder_that_appeared_during_a_run_waits_too() {
        let all = own();
        let running = started(all, &listed("/w", &[".git"], &[], &[]));
        let hooks = listed("/w", &[".git"], &["tools"], &[]);
        assert_eq!(not_started(Listing::of(all), &hooks), waits_for("tools"));
        // So does a folder that only keeps its name.
        let name = listed("/w", &[".git"], &[], &["later"]);
        assert_eq!(not_started(Listing::of(all), &name), waits_for("later"));
        drop(running);
        started(all, &hooks);
    }

    #[test]
    fn a_repository_that_was_there_does_not_wait() {
        let all = own();
        let map = listed("/w", &[".git", "sub/.git"], &["tools/hooks"], &["sub", "tools"]);
        let _running = started(all, &map);
        let _again = started(all, &map);
        // Fewer than before. It ends again: it does not keep `sub`.
        drop(started(all, &listed("/w", &[".git"], &[], &[])));
        // A project elsewhere, and one inside this one.
        let _elsewhere = started(all, &listed("/other", &["new/.git"], &[], &["new"]));
        let _inside = started(all, &listed("/w/sub", &[".git"], &[], &[]));
    }

    /// A run in `at`, writing or reading, that keeps nothing of its own.
    fn opened(all: &'static Mutex<Launches>, at: &str, writes: bool) -> Result<Launched, String> {
        match writes {
            true => Listing::of(all).launch(Path::new(at), &listed(at, &[], &[], &[])),
            false => Listing::of(all).launch_reading(Path::new(at)),
        }
    }

    #[test]
    fn a_run_in_a_folder_inside_waits_unless_it_is_kept() {
        let project = listed("/w", &["kept/.git"], &[], &["kept"]);
        for writes in [true, false] {
            // The project's run is going.
            let all = own();
            let _outer = started(all, &project);
            assert!(opened(all, "/w/kept", writes).is_ok());
            assert_eq!(opened(all, "/w/plain", writes).err(), Some(around()));
            // The run inside is going.
            let all = own();
            let _inside = opened(all, "/w/plain", writes).expect("started");
            assert_eq!(not_started(Listing::of(all), &project), inside("plain"));
            started(all, &listed("/w", &[], &[], &["plain"]));
        }
    }

    #[test]
    fn a_copy_for_an_agent_waits_with_its_own_words() {
        let without = listed("/w", &[".git"], &[], &[]);
        let with = listed("/w", &[".git"], &[], &[".harness-worktrees", ".harness-worktrees/a"]);
        let said = "Not run: a copy of this project for an agent was made while another command is still running here. Wait until that command has ended, or stop it, then run this again.";
        let all = own();
        let _running = started(all, &without);
        assert_eq!(not_started(Listing::of(all), &with), said);
        for writes in [true, false] {
            assert_eq!(opened(all, "/w/.harness-worktrees/a", writes).err().as_deref(), Some(said));
        }
        // A copy that was there.
        let all = own();
        let _running = started(all, &with);
        assert!(opened(all, "/w/.harness-worktrees/a", true).is_ok());
        // What appears deeper in a copy is a repository like any other.
        let deeper = listed("/w", &[".git"], &[], &[".harness-worktrees", ".harness-worktrees/a", ".harness-worktrees/a/n"]);
        assert_eq!(not_started(Listing::of(all), &deeper), waits_for(".harness-worktrees/a/n"));
    }

    #[test]
    fn a_reading_run_registers_and_is_forgotten() {
        let all = own();
        let listing = Listing::of(all);
        let reading = opened(all, "/w", false).expect("started");
        assert_eq!(lock(all).alive.len(), 1);
        // It writes nothing: nobody waits for it in the same folder, and it
        // takes no private folder from anyone.
        started(all, &listed("/w", &["new/.git"], &[], &["new"]));
        assert_eq!(lock(all).refusal(Path::new("/w/.git")), None);
        let kept_before = lock(all).ended.len();
        drop(reading);
        assert!(lock(all).alive.is_empty() && lock(all).ended.len() == kept_before);
        drop(listing);
        assert!(lock(all).ended.is_empty());
    }

    #[test]
    fn a_folder_made_again_at_the_same_place_is_new() {
        let t = tempfile::tempdir().unwrap();
        let ws = crate::sandbox::strip_verbatim_prefix(&std::fs::canonicalize(t.path()).unwrap());
        std::fs::create_dir(ws.join("sub")).unwrap();
        let map = GitMap { names: vec![ws.join("sub")], workspace: ws.clone(), ..Default::default() };
        let all = own();
        let _running = started(all, &map);
        // The control: the same folder.
        drop(started(all, &map));
        std::fs::rename(ws.join("sub"), ws.join("aside")).unwrap();
        std::fs::create_dir(ws.join("sub")).unwrap();
        assert_eq!(not_started(Listing::of(all), &map), waits_for("sub"));
    }

    #[test]
    fn a_run_whose_start_is_looked_at_waits_only_when_asked() {
        let all = own();
        let _running = started(all, &listed("/w", &[".git"], &[], &[]));
        let after = listed("/w", &[".git", "new/.git"], &[], &["new"]);
        let listing = Listing::of(all);
        let second = listing.register_only(&after.workspace, Some(&after)).expect("started");
        assert_eq!(listing.check(&second).err(), Some(waits_for("new")));
        // Itself is not in its own way.
        drop(second);
        let same = listed("/w", &[".git"], &[], &[]);
        let again = listing.register_only(&same.workspace, Some(&same)).expect("started");
        assert_eq!(listing.check(&again), Ok(()));
        assert!(listing.register_only(Path::new("/elsewhere"), Some(&same)).is_err());
    }

    #[test]
    fn two_runs_starting_together_agree() {
        let without = listed("/w", &[".git"], &[], &[]);
        let with = listed("/w", &[".git", "new/.git"], &[], &["new"]);
        // Both listings open, registered one after the other, in both orders.
        for (first, second) in [(&without, &with), (&with, &without)] {
            let all = own();
            let (a, b) = (Listing::of(all), Listing::of(all));
            let _running = a.launch(&first.workspace, first).expect("the first");
            assert_eq!(not_started(b, second), waits_for("new"));
        }
        // At the same moment.
        for pair in [[&without, &with], [&with, &without]] {
            let all = own();
            let ready = std::sync::Barrier::new(2);
            let done = std::thread::scope(|scope| {
                pair.map(|map| {
                    let ready = &ready;
                    scope.spawn(move || {
                        let listing = Listing::of(all);
                        TEST_BEFORE_REGISTER.set(Duration::from_millis(200));
                        ready.wait();
                        listing.launch(&map.workspace, map)
                    })
                })
                .map(|run| run.join().unwrap())
            });
            assert_eq!(done.iter().filter(|run| run.is_ok()).count(), 1);
        }
    }

    #[test]
    fn a_run_that_ended_during_the_listing_still_counts() {
        let all = own();
        let running = started(all, &listed("/w", &[".git"], &[], &[]));
        let after = listed("/w", &[".git", "new/.git"], &[], &["new"]);
        let listing = Listing::of(all);
        drop(running);
        assert_eq!(not_started(listing, &after), JUST_ENDED);
        // A listing that began after the end.
        started(all, &after);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_is_judged_by_the_path_it_was_pinned_at() {
        let t = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(t.path()).unwrap();
        let (w, out) = (base.join("w"), base.join("out"));
        let pinned = w.join("inner");
        std::fs::create_dir_all(&pinned).unwrap();
        std::fs::create_dir(&out).unwrap();
        let all = own();
        let _running = started(all, &GitMap { workspace: w.clone(), ..Default::default() });
        std::fs::remove_dir(&pinned).unwrap();
        std::os::unix::fs::symlink(&out, &pinned).unwrap();

        assert_eq!(Listing::of(all).launch_reading(&pinned).err(), Some(around()));
        let map = crate::sandbox::git_map::scan(&pinned).unwrap();
        assert_eq!(map.workspace, out, "the listing follows the link");
        let why = Listing::of(all).launch(&pinned, &map).err().expect("not started");
        assert!(why.starts_with("Not run: the project folder changed"), "{why}");
    }

    #[test]
    fn a_run_that_was_stopped_is_said_to_be_ending() {
        let all = own();
        let running = started(all, &listed("/w", &[".git"], &[], &[]));
        running.ending();
        let after = listed("/w", &[".git", "new/.git"], &[], &["new"]);
        assert_eq!(not_started(Listing::of(all), &after), JUST_ENDED);
    }

    #[test]
    fn a_run_that_was_stopped_is_held_until_its_first_process_is_gone() {
        let limit = Duration::from_millis(500);
        for (case, holds) in [("going", true), ("zombie", false), ("gone", false), ("unreadable", true), ("not held", true)] {
            let proc = tempfile::tempdir().unwrap();
            let stat = proc.path().join("41").join("stat");
            std::fs::create_dir_all(proc.path().join("41")).unwrap();
            let line = |state: &str| format!("41 (x) {state} 7 {}900\n", "0 ".repeat(17));
            std::fs::write(&stat, line("S")).unwrap();
            let first = run_first::First::open(proc.path(), 41).unwrap().expect("a process");
            match case {
                "zombie" => std::fs::write(&stat, line("Z")).unwrap(),
                "gone" => std::fs::remove_file(&stat).unwrap(),
                "unreadable" => {
                    std::fs::remove_file(&stat).unwrap();
                    std::fs::create_dir(&stat).unwrap();
                }
                _ => {}
            }
            let all = own();
            let held = started(all, &listed("/w", &[], &[], &[]));
            let began = std::time::Instant::now();
            hold_until_gone(held, Some(first).filter(|_| case != "not held"), limit);
            assert_eq!(began.elapsed() >= limit, holds, "{case}");
            assert!(lock(all).alive.is_empty(), "{case}");
        }
    }

    #[test]
    fn ended_runs_are_forgotten() {
        let all = own();
        let map = listed("/w", &[".git"], &[], &[]);
        let ended = || lock(all).ended.len();
        drop(started(all, &map));
        assert_eq!(ended(), 0, "no listing is open");

        let older = Listing::of(all);
        drop(started(all, &map));
        let newer = Listing::of(all);
        drop(started(all, &map));
        assert_eq!(ended(), 2);
        drop(older);
        assert_eq!(ended(), 1);
        drop(newer);
        assert_eq!(ended(), 0);

        // A listing is given back when the run is refused, and on a panic.
        let _running = started(all, &map);
        not_started(Listing::of(all), &listed("/w", &["new/.git"], &[], &["new"]));
        let unwound: std::thread::Result<()> = std::panic::catch_unwind(|| {
            let _listing = Listing::of(all);
            panic!("a test's own panic");
        });
        assert!(unwound.is_err() && lock(all).open.is_empty());
    }
}
