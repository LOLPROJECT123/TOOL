pub mod agent_apply;
pub mod agent_lifecycle;

use crate::harness_engine::line_hash;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use crate::sandbox::{LaunchOutput, SandboxMode, SandboxTier};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub task_id: String,
    pub path: String,
    pub branch: String,
    pub head: String,
    /// `None` (null) when the files were not counted; `notice` says why.
    pub dirty_files: Option<usize>,
    pub is_main: bool,
    /// Plain-language note, e.g. that git filters (LFS, git-crypt) were not applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeDiff {
    pub task_id: String,
    pub path: String,
    pub stat: String,
    pub diff: String,
    pub changed_files: Vec<String>,
    /// Plain-language note, e.g. that git filters (LFS, git-crypt) were not applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// Sanitize task_id so it is safe as a git branch suffix and directory name.
pub fn sanitize_task_id(raw: &str) -> Result<String> {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-').to_string();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(anyhow!("Invalid task_id '{}': must be 1..64 safe chars", raw));
    }
    Ok(trimmed)
}

fn worktrees_root(repo_path: &Path) -> PathBuf {
    repo_path.join(".harness-worktrees")
}

/// Where a host-side git command runs. For a linked worktree under
/// `.harness-worktrees` the git dir and work tree are passed explicitly
/// (`--git-dir=<repo>/.git/worktrees/<id> --work-tree=<wt>`), so the
/// worktree's own `.git` (which whoever works in the worktree can replace)
/// is never read.
#[derive(Debug, Clone)]
pub(crate) struct GitAt {
    dir: PathBuf,
    git_dir: Option<PathBuf>,
    work_tree: Option<PathBuf>,
}

/// The same kind and the paths exactly as written: `Path`'s own comparison
/// would also take `a/./b` and `a/b/` for `a/b`.
impl PartialEq for GitAt {
    fn eq(&self, other: &Self) -> bool {
        let opt = |p: &Option<PathBuf>| p.as_ref().map(|g| g.as_os_str().to_owned());
        self.dir.as_os_str() == other.dir.as_os_str()
            && opt(&self.git_dir) == opt(&other.git_dir)
            && opt(&self.work_tree) == opt(&other.work_tree)
    }
}

impl GitAt {
    /// The repository itself (its `.git` is discovered as usual).
    pub(crate) fn repo(dir: &Path) -> Self {
        GitAt { dir: dir.to_path_buf(), git_dir: None, work_tree: None }
    }
    pub(crate) fn explicit_git_dir(&self) -> Option<&Path> {
        self.git_dir.as_deref()
    }
    fn push_location(&self, cmd: &mut Command) {
        if let Some(g) = &self.git_dir {
            let mut a = std::ffi::OsString::from("--git-dir=");
            a.push(g);
            let mut w = std::ffi::OsString::from("--work-tree=");
            w.push(self.work_tree.as_deref().unwrap_or(&self.dir));
            cmd.arg(a).arg(w);
        }
        cmd.arg("-C").arg(&self.dir);
    }
}

/// True for symlinks and (on Windows) junctions, which Rust reports as symlinks.
fn is_link(p: &Path) -> bool {
    std::fs::symlink_metadata(p).map(|m| m.file_type().is_symlink()).unwrap_or(false)
}

/// The common git directory holding `worktrees/` for `repo_path`.
/// For an ordinary repository this is `<repo>/.git`; for a validated linked
/// worktree or submodule workspace it is `common_dir(&git_dir)`.
fn repo_common_git_dir(repo_path: &Path) -> Result<PathBuf> {
    match own_git(repo_path).map_err(|e| anyhow!("Not run: {}.", e))? {
        OwnGit::None => Err(anyhow!("This folder is not a git repository.")),
        OwnGit::Folder => Ok(repo_path.join(".git")),
        OwnGit::AgentWorktree(at) | OwnGit::Linked(at) => {
            let gd = at.git_dir.ok_or_else(|| anyhow!("Not run: missing git dir."))?;
            common_dir(&gd).map_err(|e| anyhow!("Not run: {}.", e))
        }
    }
}

/// Trusted git dir of `<repo>/.harness-worktrees/<id>`: `<common>/worktrees/<id>`
/// (this worktree's own, by name). Requires: the root and the worktree are
/// not links, the worktree resolves directly under the root, and its `.git`
/// is a file whose `gitdir:` resolves to exactly that directory.
pub(crate) fn worktree_git_at(repo_path: &Path, wt_path: &Path) -> Result<GitAt> {
    refuse_network(repo_path)?;
    refuse_network(wt_path)?;
    let root = worktrees_root(repo_path);
    let name = wt_path
        .file_name()
        .filter(|_| wt_path.parent() == Some(root.as_path()))
        .ok_or_else(|| anyhow!("{} is not a folder directly in {}", wt_path.display(), root.display()))?;
    if is_link(&root) || is_link(wt_path) {
        return Err(anyhow!("the worktree folder goes through a link"));
    }
    let canon_root = local_canonical(&root).map_err(|_| anyhow!("the worktree folder is missing"))?;
    let canon_repo = local_canonical(repo_path).map_err(|_| anyhow!("the workspace is missing"))?;
    if canon_root != canon_repo.join(".harness-worktrees") {
        return Err(anyhow!("the worktree folder does not resolve inside the workspace"));
    }
    let canon_wt = local_canonical(wt_path).map_err(|_| anyhow!("the worktree is missing"))?;
    if canon_wt.parent() != Some(canon_root.as_path()) || !canon_wt.is_dir() {
        return Err(anyhow!("the worktree does not resolve inside the worktree folder"));
    }
    let common = repo_common_git_dir(repo_path)?;
    let canon_common = local_canonical(&common).map_err(|_| anyhow!("the workspace's git data is missing"))?;
    let admin = common.join("worktrees").join(name);
    let canon_admin = local_canonical(&admin).map_err(|_| anyhow!("the worktree's git data is missing"))?;
    if canon_admin.parent() != Some(canon_common.join("worktrees").as_path()) {
        return Err(anyhow!("the worktree's git data is outside this workspace"));
    }
    let dotgit = wt_path.join(".git");
    let meta = std::fs::symlink_metadata(&dotgit).map_err(|_| anyhow!("the worktree has no .git file"))?;
    if !meta.is_file() {
        return Err(anyhow!("the worktree's .git is not a file"));
    }
    let text = std::fs::read_to_string(&dotgit).map_err(|_| anyhow!("the worktree's .git file is unreadable"))?;
    let target = text
        .trim()
        .strip_prefix("gitdir:")
        .map(str::trim)
        .ok_or_else(|| anyhow!("the worktree's .git file has an unknown format"))?;
    if is_network_path(target) {
        return Err(anyhow!("{}", NETWORK_PATH));
    }
    let target = Path::new(target);
    let target = if target.is_absolute() { target.to_path_buf() } else { wt_path.join(target) };
    if local_canonical(&target).ok().as_deref() != Some(canon_admin.as_path()) {
        return Err(anyhow!("the worktree's .git file does not point at its own git data"));
    }
    Ok(GitAt { dir: wt_path.to_path_buf(), git_dir: Some(admin), work_tree: None })
}

/// Refuse a repository or worktree path that is, or links to, a network or
/// device path, before anything accesses it.
fn refuse_network(p: &Path) -> Result<()> {
    local_path(p).map(drop).map_err(|e| anyhow!("Not run: {}.", e))
}

/// Remove a link itself, never its target (symlink to a file or folder, or a junction).
fn remove_link(p: &Path) -> std::io::Result<()> {
    std::fs::remove_file(p).or_else(|_| std::fs::remove_dir(p))
}

/// Put back the `.git` file of a worktree from trusted metadata
/// (`<repo>/.git/worktrees/<id>`), removing whatever replaced it without
/// following links. Only for folders directly in `.harness-worktrees` that
/// are not links themselves and whose git data exists.
fn restore_dotgit(repo_path: &Path, wt_path: &Path) -> Result<()> {
    let root = worktrees_root(repo_path);
    let name = wt_path.file_name().filter(|_| wt_path.parent() == Some(root.as_path())).ok_or_else(|| anyhow!("not a harness worktree"))?;
    if is_link(&root) || is_link(wt_path) {
        return Err(anyhow!("the worktree folder goes through a link"));
    }
    let common = repo_common_git_dir(repo_path)?;
    let admin = common.join("worktrees").join(name);
    if !admin.is_dir() || is_link(&admin) {
        return Err(anyhow!("the worktree's git data is missing"));
    }
    let name_str = name.to_string_lossy();
    if !records_worktree(repo_path, &admin, &name_str) {
        return Err(anyhow!("the worktree's git data belongs to another workspace"));
    }
    let dotgit = wt_path.join(".git");
    if let Ok(m) = std::fs::symlink_metadata(&dotgit) {
        if m.file_type().is_symlink() {
            remove_link(&dotgit)?;
        } else if m.is_dir() {
            // Does not follow links inside (std removes links, not targets).
            std::fs::remove_dir_all(&dotgit)?;
        } else {
            std::fs::remove_file(&dotgit)?;
        }
    }
    let admin_abs = std::path::absolute(&admin)?;
    let text = admin_abs.to_string_lossy().replace('\\', "/");
    std::fs::write(&dotgit, format!("gitdir: {}\n", text))?;
    Ok(())
}

/// A worktree folder that git no longer has data for. Only its owner knows
/// what is still worth keeping, so nothing in it is touched.
fn no_git_data(id: &str) -> anyhow::Error {
    anyhow!("git has no data for the worktree folder .harness-worktrees/{id}. Save anything you need from it, then delete it by hand. Nothing was removed.")
}

/// One create or remove at a time per repository: each moves through states
/// the other must not see. Held only inside these synchronous functions, so it
/// ends with them, whatever happens to the request that called.
fn repo_lock(repo_path: &Path) -> std::sync::Arc<std::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<std::sync::Mutex<()>>>>> =
        std::sync::OnceLock::new();
    let key = repo_common_git_dir(repo_path)
        .ok()
        .and_then(|c| local_canonical(&c).ok())
        .or_else(|| local_canonical(repo_path).ok())
        .unwrap_or_else(|| repo_path.to_path_buf());
    let mut locks = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner());
    locks.entry(key).or_default().clone()
}

/// The text in git's `locked` file of a worktree while TOOL checks it. git's
/// `prune` leaves a locked worktree's record alone.
const OWN_LOCK: &str = "TOOL: checking that this worktree is free to remove";

/// The reason in git's `locked` file, when there is one.
fn lock_reason(admin: &Path) -> Option<String> {
    match std::fs::read_to_string(admin.join("locked")) {
        Ok(text) => Some(text.trim().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        // Present but unreadable: treated as somebody else's.
        Err(_) => Some(String::new()),
    }
}

#[cfg(test)]
thread_local! {
    /// Makes this thread's next write of the lock's text fail, as on a full disk.
    static TEST_LOCK_WRITE_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Write TOOL's `locked` file, never over one that is already there.
fn write_own_lock(admin: &Path) -> std::io::Result<()> {
    let path = admin.join("locked");
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    let written = std::io::Write::write_all(&mut file, OWN_LOCK.as_bytes());
    #[cfg(test)]
    let written = match TEST_LOCK_WRITE_FAILS.with(|f| f.replace(false)) {
        true => Err(std::io::Error::other("no space left")),
        false => written,
    };
    if written.is_err() {
        // An empty file would read as the owner's lock from then on.
        drop(file);
        let _ = std::fs::remove_file(&path);
    }
    written
}

/// A worktree folder left under another name by a check.
fn renamed_away(id: &str, now: Option<&str>) -> anyhow::Error {
    let at = now.map(|n| format!("; it is now at .harness-worktrees/{n}")).unwrap_or_default();
    // With no folder under either name, only the owner can say it is gone.
    let gone = match now {
        Some(_) => String::new(),
        None => format!(" If you deleted the folder, run `git worktree unlock {id}` in the repository, then remove it again."),
    };
    anyhow!("the worktree folder could not be given its name back{at}. Nothing was removed. Rename it back to .harness-worktrees/{id}, then try again.{gone}")
}

/// Before a worktree is created or removed: a folder that a check left under
/// its other name is renamed back, and TOOL's own left-over lock goes once the
/// folder is under its own name again.
fn settle_check(repo_path: &Path, wt_path: &Path, admin: &Path, id: &str) -> Result<()> {
    if !admin.is_dir() {
        return Ok(());
    }
    if !records_worktree(repo_path, admin, id) {
        return Err(anyhow!("Worktree name '{}' is already in use by another worktree in this repository. Nothing was changed.", id));
    }
    let ours = lock_reason(admin).as_deref() == Some(OWN_LOCK);
    if std::fs::symlink_metadata(wt_path).is_err() {
        let prefix = format!("{id}.in-use-check-");
        let asides: Vec<PathBuf> = std::fs::read_dir(wt_path.parent().unwrap_or(wt_path))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix) && e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        // The one whose `.git` names this record; a lock of ours vouches for
        // a single one without it.
        let record = format!("/worktrees/{id}");
        let mut named = None;
        let mut own_git_folder = None;
        for p in &asides {
            if std::fs::symlink_metadata(p.join(".git")).is_ok_and(|m| m.is_dir()) {
                own_git_folder = p.file_name().map(|n| n.to_string_lossy().into_owned());
                continue;
            }
            // Read as every git control file is: never through a network path.
            let text = read_git_file(&p.join(".git")).map_err(|e| anyhow!("{e}. Nothing was removed."))?;
            if text.is_some_and(|t| t.trim_end().ends_with(&record)) {
                named = Some(p);
                break;
            }
        }
        if let (None, Some(name)) = (named, own_git_folder) {
            return Err(anyhow!(
                "The folder .harness-worktrees/{name} has a `.git` folder where a worktree has a `.git` file. Nothing was removed. If it is your worktree, move that `.git` folder somewhere else (it may hold commits) and rename the folder to .harness-worktrees/{id}; if it is not, move it out of .harness-worktrees. Then try again."
            ));
        }
        let aside = named.or_else(|| asides.first().filter(|_| ours && asides.len() == 1));
        match aside {
            Some(aside) => {
                if std::fs::rename(aside, wt_path).is_err() {
                    let name = aside.file_name().map(|n| n.to_string_lossy().into_owned());
                    return Err(renamed_away(id, name.as_deref()));
                }
            }
            None if ours => return Err(renamed_away(id, None)),
            None => return Ok(()),
        }
    }
    if ours && wt_path.is_dir() && !is_link(wt_path) {
        std::fs::remove_file(admin.join("locked")).context("could not unlock the worktree; nothing was removed")?;
    }
    Ok(())
}

/// Windows: `git worktree remove` drops its own record before it has removed
/// the folder, so a program using the folder would leave it half removed. A
/// folder that can be renamed away and straight back is not in use. While it
/// has the other name, git's own lock keeps its record.
fn check_not_in_use(wt_path: &Path, id: &str, admin: &Path) -> Result<()> {
    // A name no task can have (ids hold no `.`) and that nothing has yet.
    let (name, aside) = (0..1000)
        .map(|n| format!("{id}.in-use-check-{n}"))
        .map(|name| (name.clone(), wt_path.with_file_name(name)))
        .find(|(_, p)| matches!(std::fs::symlink_metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound))
        .ok_or_else(|| anyhow!("could not check that the worktree is free to remove; nothing was removed"))?;
    write_own_lock(admin).context("could not check that the worktree is free to remove; nothing was removed")?;
    let unlock = || {
        let _ = std::fs::remove_file(admin.join("locked"));
    };
    if let Err(e) = std::fs::rename(wt_path, &aside) {
        unlock();
        // Windows: 5 is "access denied", 32 "used by another process".
        let context = match e.raw_os_error() {
            Some(5 | 32) => IN_USE,
            _ => "could not check that the worktree is free to remove; nothing was removed",
        };
        return Err(anyhow::Error::new(e).context(context));
    }
    #[cfg(test)]
    test_window(&aside);
    let mut back = std::fs::rename(&aside, wt_path);
    for _ in 0..20 {
        if back.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        back = std::fs::rename(&aside, wt_path);
    }
    // A folder that keeps the other name keeps the lock too.
    back.map_err(|_| renamed_away(id, Some(&name)))?;
    unlock();
    Ok(())
}

#[cfg(test)]
type TestWindow = std::cell::RefCell<Option<Box<dyn FnMut(&Path)>>>;

#[cfg(test)]
thread_local! {
    /// Run by the in-use check of this thread while the folder has its other name.
    static TEST_WINDOW: TestWindow = TestWindow::default();
}

#[cfg(test)]
fn test_window(aside: &Path) {
    TEST_WINDOW.with(|w| {
        if let Some(run) = w.borrow_mut().as_mut() {
            run(aside)
        }
    });
}

/// The null device, as git on this platform accepts it.
const GIT_NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// An absolute path that never exists and is never inside a repository.
/// HOME, XDG_CONFIG_HOME, core.hooksPath and the gpg programs point here.
/// Same choice as `no_such_dir` in PR #92's `sandbox/git_readonly.rs`
/// (follow-up: share it once both are merged).
fn git_no_such_dir() -> String {
    if cfg!(windows) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        format!(r"{}\System32\harnessd-no-home", root)
    } else {
        // Not /dev/null: that exists (as a device), so "never exists" did
        // not hold. Creating /nonexistent needs root.
        "/nonexistent/harnessd-no-home".into()
    }
}

/// Git variables that inject config from the environment. The scrubbed
/// host env never passes them (they are not on `HOST_ENV_ALLOW`); listed so
/// the hardened env test can prove it.
#[cfg_attr(not(test), allow(dead_code))]
const GIT_ENV_CONFIG_INJECTION: &[&str] = &["GIT_CONFIG", "GIT_CONFIG_COUNT", "GIT_CONFIG_PARAMETERS"];

/// Environment for host-side git: no global, XDG or system config, and
/// HOME (USERPROFILE/HOMEDRIVE/HOMEPATH on Windows) moved to a folder that
/// never exists, because git older than 2.32 ignores GIT_CONFIG_GLOBAL and
/// would read `$HOME/.gitconfig`.
fn hardened_git_env() -> Vec<(String, String)> {
    let home = git_no_such_dir();
    let mut env: Vec<(String, String)> = vec![
        ("GIT_CONFIG_GLOBAL".into(), GIT_NULL_DEVICE.into()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_CONFIG_SYSTEM".into(), GIT_NULL_DEVICE.into()),
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
        ("XDG_CONFIG_HOME".into(), home.clone()),
        ("HOME".into(), home.clone()),
    ];
    if cfg!(windows) {
        env.push(("USERPROFILE".into(), home.clone()));
        if let Some((drive, path)) = home.split_once(':') {
            env.push(("HOMEDRIVE".into(), format!("{}:", drive)));
            env.push(("HOMEPATH".into(), path.to_string()));
        }
    }
    env
}

/// Every hook event git knows (`githooks`). Each gets
/// `hook.<event>.enabled=false`: hooks defined in config ignore
/// `core.hooksPath`. A git without that setting ignores it.
const HOOK_EVENTS: &[&str] = &[
    "applypatch-msg", "pre-applypatch", "post-applypatch", "pre-commit", "pre-merge-commit",
    "prepare-commit-msg", "commit-msg", "post-commit", "pre-rebase", "post-checkout", "post-merge",
    "pre-push", "pre-receive", "update", "proc-receive", "post-receive", "post-update",
    "reference-transaction", "push-to-checkout", "pre-auto-gc", "post-rewrite", "sendemail-validate",
    "fsmonitor-watchman", "p4-changelist", "p4-prepare-changelist", "p4-post-changelist",
    "p4-pre-submit", "post-index-change",
];

/// `-c` overrides for every config key the worktree git commands here could
/// use to start a program: fsmonitor, hooks (post-checkout and
/// reference-transaction run on `worktree add` / `branch -d`), gpg, and
/// submodule recursion. `diff` callers also pass `--no-ext-diff
/// --no-textconv`.
fn hardened_git_overrides() -> Vec<String> {
    let none = git_no_such_dir();
    let mut overrides = vec![
        "core.fsmonitor=false".into(),
        format!("core.hooksPath={}", none),
        "safe.bareRepository=explicit".into(),
        "submodule.recurse=false".into(),
        "status.submoduleSummary=false".into(),
        "log.showSignature=false".into(),
        format!("gpg.program={}", none),
        format!("gpg.ssh.program={}", none),
        format!("gpg.x509.program={}", none),
    ];
    overrides.extend(HOOK_EVENTS.iter().map(|event| format!("hook.{}.enabled=false", event)));
    overrides
}

/// True for paths that may be resolved on another computer or name a
/// device: two leading separators in any mix (`\\host\share`, `//host`,
/// `\\.\name`, `\\?\UNC\...`) or the NT prefix `\??\`. The verbatim form of a
/// local drive or volume (`\\?\C:\...`, which `canonicalize` returns on
/// Windows) is local. Pure string check: nothing is accessed.
fn is_network_path(p: &str) -> bool {
    let b = p.as_bytes();
    let sep = |c: u8| c == b'/' || c == b'\\';
    let two = b.len() >= 2 && sep(b[0]) && sep(b[1]);
    let nt = b.len() >= 4 && sep(b[0]) && b[1] == b'?' && b[2] == b'?' && sep(b[3]);
    if !two && !nt {
        return false;
    }
    let verbatim = nt || (b.len() >= 4 && b[2] == b'?' && sep(b[3]));
    let rest = &b[b.len().min(4)..];
    let drive = rest.len() >= 2 && rest[0].is_ascii_alphabetic() && rest[1] == b':';
    !(verbatim && (drive || rest.starts_with(b"Volume{")))
}

const NETWORK_PATH: &str = "a repository path is a network or device path";
const UNREADABLE: &str = "a file in the repository's git folder could not be read";
const NO_GITDIR: &str = "a .git file points at a folder that is missing";
const NOT_UNICODE: &str = "a repository path is not valid Unicode";
const LINKED_OUT: &str = "the repository's git data is linked to a folder outside it";
const IN_USE: &str = "could not remove the worktree: a program is still using it, or TOOL may not change the folder. If a command is running there, try again when it has ended.";
const OUTSIDE: &str = "the repository's git data points outside the repository";
const BORROWED: &str = "the repository borrows git objects from outside itself (objects/info/alternates). In a terminal, make a separate copy with `git clone --no-local <this folder> <new folder>` and open that in TOOL. It has what is committed on your branches and tags (branches not checked out appear as origin/<name>). Not copied: stashes, uncommitted and ignored files, and local git settings, so keep this folder. In the copy, `origin` is this folder";

/// `p` made absolute, with every link on the way checked *before* it is
/// followed, so that a network or device path is refused without being
/// accessed. Parts that do not exist are kept as written. A path that is not
/// valid Unicode is refused: it could not be handled as written.
fn local_path(p: &Path) -> std::result::Result<PathBuf, String> {
    let checked = |p: &Path| match p.to_str() {
        None => Err(NOT_UNICODE.to_string()),
        Some(text) if is_network_path(text) => Err(NETWORK_PATH.to_string()),
        Some(_) => Ok(()),
    };
    checked(p)?;
    let mut todo = std::path::absolute(p).map_err(|_| UNREADABLE.to_string())?;
    checked(&todo)?;
    // One round per link followed.
    for _ in 0..32 {
        let parts: Vec<std::path::Component> = todo.components().collect();
        let mut done = PathBuf::new();
        let mut link = None;
        for (i, part) in parts.iter().enumerate() {
            match part {
                std::path::Component::ParentDir => {
                    done.pop();
                }
                std::path::Component::Normal(name) => {
                    done.push(name);
                    if is_link(&done) {
                        let target = std::fs::read_link(&done).map_err(|_| UNREADABLE.to_string())?;
                        checked(&target)?;
                        done.pop();
                        let mut next = done.join(target);
                        next.extend(&parts[i + 1..]);
                        link = Some(next);
                        break;
                    }
                }
                other => done.push(other.as_os_str()),
            }
        }
        match link {
            Some(next) => todo = next,
            None => return Ok(done),
        }
    }
    Err("a repository path has too many links".into())
}

/// A canonical path without the Windows `\\?\` prefix; `None` for the form
/// canonicalize gives a mapped network drive (`\\?\UNC\...`), where the drive
/// letter is kept instead.
fn plain_form(canonical: &str) -> Option<PathBuf> {
    if is_network_path(canonical) {
        return None;
    }
    Some(PathBuf::from(match canonical.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest,
        _ => canonical,
    }))
}

/// `local_path`, then the canonical form (see `plain_form`).
fn local_canonical(p: &Path) -> std::result::Result<PathBuf, String> {
    let local = local_path(p)?;
    let c = std::fs::canonicalize(&local).map_err(|_| "a repository path is missing".to_string())?;
    Ok(plain_form(c.to_str().ok_or(NOT_UNICODE)?).unwrap_or(local))
}

/// A small git control file, or `None` when it does not exist.
fn read_git_file(p: &Path) -> std::result::Result<Option<String>, String> {
    let p = local_path(p)?;
    match std::fs::metadata(&p) {
        // `NotADirectory`: a plain file where a folder was looked for.
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => Ok(None),
        Ok(m) if m.is_file() && m.len() <= 64 * 1024 => {
            std::fs::read_to_string(&p).map(Some).map_err(|_| UNREADABLE.to_string())
        }
        _ => Err(UNREADABLE.into()),
    }
}

/// The path in a `.git` file, read as git reads it: after `gitdir: `, with only
/// line ends removed from the end.
fn gitfile_target(text: &str) -> Option<&str> {
    text.strip_prefix("gitdir: ").map(|t| t.trim_end_matches(['\r', '\n'])).filter(|t| !t.is_empty() && !t.contains('\0'))
}

/// Whether this `.git` folder is where the search for the repository ends: any
/// folder with a `HEAD` entry, whatever it holds. git is kept from searching
/// further up (see `ceiling`).
fn has_head(dir: &Path) -> bool {
    !matches!(std::fs::symlink_metadata(dir.join("HEAD")), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// What separates the folders in `GIT_CEILING_DIRECTORIES`, which has no way
/// to quote it.
const LIST_SEPARATOR: char = if cfg!(windows) { ';' } else { ':' };

/// The folder git may not search: the one holding `top`, so that the
/// repository git uses is the one checked here. `None` at a drive or file
/// system root, and when the path cannot be written in the list.
fn ceiling(top: &Path) -> Option<&Path> {
    top.parent().filter(|p| !p.to_string_lossy().contains(LIST_SEPARATOR))
}

/// The work tree and git dir git will use for `at`; `None` when there is no
/// repository here (git then reports that itself).
fn discover(at: &GitAt) -> std::result::Result<Option<(PathBuf, PathBuf)>, String> {
    let dir = local_path(&at.dir)?;
    if let Some(git_dir) = &at.git_dir {
        let top = match &at.work_tree {
            Some(wt) => local_path(wt)?,
            None => dir,
        };
        return Ok(Some((top, local_path(git_dir)?)));
    }
    if !dir.is_dir() {
        return Ok(None);
    }
    let dir = local_canonical(&dir)?;
    for top in dir.ancestors() {
        let dotgit = top.join(".git");
        let found = local_path(&dotgit)?;
        match std::fs::metadata(&found) {
            Ok(m) if m.is_file() => {
                let text = read_git_file(&found)?.unwrap_or_default();
                let target = gitfile_target(&text).ok_or_else(|| "a .git file has an unknown format".to_string())?;
                if is_network_path(target) {
                    return Err(NETWORK_PATH.into());
                }
                let git_dir = local_path(&top.join(target))?;
                if !git_dir.is_dir() {
                    return Err(NO_GITDIR.into());
                }
                return Ok(Some((top.to_path_buf(), git_dir)));
            }
            Ok(m) if m.is_dir() && has_head(&found) => return Ok(Some((top.to_path_buf(), found))),
            _ => {}
        }
    }
    Ok(None)
}

/// The folder git stores objects and refs in: `git_dir` itself, or for a
/// linked worktree the repository that `git_dir` is under (`worktrees/<id>`).
fn common_dir(git_dir: &Path) -> std::result::Result<PathBuf, String> {
    let own = local_canonical(git_dir)?;
    let Some(text) = read_git_file(&own.join("commondir"))? else {
        return Ok(own);
    };
    let target = text.trim_end_matches(['\n', '\r']);
    if is_network_path(target) {
        return Err(NETWORK_PATH.into());
    }
    let common = local_canonical(&own.join(target))?;
    let registered = own.parent().filter(|p| p.file_name().is_some_and(|n| n == "worktrees")).and_then(Path::parent);
    if common == own || registered == Some(common.as_path()) {
        Ok(common)
    } else {
        Err(OUTSIDE.into())
    }
}

/// Every `objects/info/alternates` entry, followed as git follows them, must
/// stay inside the repository's own folders.
fn check_alternates(objects: &Path, own: &[&Path], depth: usize) -> std::result::Result<(), String> {
    let Some(text) = read_git_file(&objects.join("info").join("alternates"))? else {
        return Ok(());
    };
    // One entry per line feed, as git splits them.
    for line in text.split('\n').filter(|l| !l.is_empty() && !l.starts_with('#')) {
        // git also accepts C-style quoting, which is not decoded here. A `..`
        // after a named part could mean another folder to git than here.
        let steps_back = Path::new(line)
            .components()
            .skip_while(|c| !matches!(c, std::path::Component::Normal(_)))
            .any(|c| c == std::path::Component::ParentDir);
        if depth >= 5 || line.starts_with('"') || steps_back {
            return Err(BORROWED.into());
        }
        if is_network_path(line) {
            return Err(NETWORK_PATH.into());
        }
        let target = local_canonical(&objects.join(line)).map_err(|e| if e == NETWORK_PATH { e } else { BORROWED.into() })?;
        if !own.iter().any(|o| target.starts_with(o)) {
            return Err(BORROWED.into());
        }
        check_alternates(&target, own, depth + 1)?;
    }
    Ok(())
}

/// A file system that has no id for a folder answers with zero (on Unix, and on
/// Windows where it also means "not supported") or with all ones, in 64 or 128
/// bits. None of these says which folder it is.
fn usable_id(volume: u64, id: u128) -> Option<(u64, u128)> {
    (id != 0 && id != u128::from(u64::MAX) && id != u128::MAX).then_some((volume, id))
}

/// Which folder a path leads to: its volume and file id, not its text.
/// `None` when the file system does not tell.
#[cfg(windows)]
fn folder_id(path: &Path) -> Option<(u64, u128)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    #[derive(Default)]
    struct FileIdInfo {
        volume: u64,
        id: [u8; 16],
    }
    extern "system" {
        fn GetFileInformationByHandleEx(h: *mut std::ffi::c_void, class: i32, info: *mut std::ffi::c_void, size: u32) -> i32;
    }
    const FILE_ID_INFO_CLASS: i32 = 18;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let f = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).ok()?;
    let mut info = FileIdInfo::default();
    let size = std::mem::size_of::<FileIdInfo>() as u32;
    // SAFETY: the handle is open and `info` has the size that is passed.
    if unsafe { GetFileInformationByHandleEx(f.as_raw_handle(), FILE_ID_INFO_CLASS, (&mut info as *mut FileIdInfo).cast(), size) } == 0 {
        return None;
    }
    usable_id(info.volume, u128::from_le_bytes(info.id))
}

#[cfg(unix)]
fn folder_id(path: &Path) -> Option<(u64, u128)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    usable_id(m.dev(), m.ino() as u128)
}

#[derive(Clone, Copy, PartialEq)]
enum EntryKind {
    /// Junctions count as links.
    Link,
    Folder,
    Other,
}

type Listing = std::rc::Rc<Vec<(std::ffi::OsString, EntryKind)>>;

#[cfg(test)]
thread_local! {
    /// Every folder the checks on this thread have read.
    static FOLDERS_READ: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The folders one command's checks have read. Each is read once; nothing is
/// kept for the next command.
#[derive(Default)]
struct Folders {
    by_path: std::collections::HashMap<PathBuf, Listing>,
    /// The listing of each folder id, and the folder it was read from.
    by_id: std::collections::HashMap<(u64, u128), (PathBuf, Listing)>,
    /// Folders that links lead to, already looked through for the repository
    /// being checked.
    looked_through: std::collections::HashSet<PathBuf>,
}

impl Folders {
    /// The entries of `dir`; a folder that is not there has none.
    fn list(&mut self, dir: &Path) -> std::result::Result<Listing, String> {
        if let Some(listing) = self.by_path.get(dir) {
            return Ok(listing.clone());
        }
        let id = folder_id(dir);
        if let Some((read, listing)) = id.and_then(|id| self.by_id.get(&id)) {
            // Some mapped drives and FUSE file systems may repeat an id, so
            // the two paths must also lead to the same place.
            if local_canonical(read).is_ok_and(|read| local_canonical(dir) == Ok(read)) {
                let listing = listing.clone();
                self.by_path.insert(dir.to_path_buf(), listing.clone());
                return Ok(listing);
            }
        }
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Listing::default()),
            Err(_) => return Err(UNREADABLE.into()),
        };
        #[cfg(test)]
        FOLDERS_READ.with(|read| read.borrow_mut().push(dir.to_path_buf()));
        let mut listing = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| UNREADABLE.to_string())?;
            let kind = entry.file_type().map_err(|_| UNREADABLE.to_string())?;
            let kind = if kind.is_symlink() {
                EntryKind::Link
            } else if kind.is_dir() {
                EntryKind::Folder
            } else {
                EntryKind::Other
            };
            listing.push((entry.file_name(), kind));
        }
        let listing = Listing::new(listing);
        self.by_path.insert(dir.to_path_buf(), listing.clone());
        if let Some(id) = id {
            self.by_id.entry(id).or_insert_with(|| (dir.to_path_buf(), listing.clone()));
        }
        Ok(listing)
    }
}

const TOO_DEEP: &str = "the repository's git folder is nested too deep";

/// A link directly in `dir` must lead into one of the repository's own git
/// folders `own`, and a folder it leads to is looked through for the same.
/// With `git_folder`, `hooks` is left alone: no hook is run. `depth` counts
/// the folders and links gone through.
fn check_links(folders: &mut Folders, dir: &Path, own: &[&Path], git_folder: bool, depth: usize) -> std::result::Result<(), String> {
    for (name, kind) in folders.list(dir)?.iter() {
        if (git_folder && name == "hooks") || *kind != EntryKind::Link {
            continue;
        }
        let target = local_path(&dir.join(name))?;
        // A target that does not exist is judged by its path.
        let target = local_canonical(&target).unwrap_or(target);
        if !own.iter().any(|o| target.starts_with(o)) {
            return Err(LINKED_OUT.into());
        }
        // Each once, so links that lead in a circle end.
        if target.is_dir() && folders.looked_through.insert(target.clone()) {
            let git_folder = own.contains(&target.as_path());
            check_links_below(folders, &target, own, git_folder, depth + 1)?;
        }
    }
    Ok(())
}

/// `check_links` for `dir` and every folder under it.
fn check_links_below(folders: &mut Folders, dir: &Path, own: &[&Path], git_folder: bool, depth: usize) -> std::result::Result<(), String> {
    if depth > 32 {
        return Err(TOO_DEEP.into());
    }
    check_links(folders, dir, own, git_folder, depth)?;
    for (name, kind) in folders.list(dir)?.iter() {
        // Real folders only; links were judged above.
        if *kind == EntryKind::Folder && !(git_folder && name == "hooks") {
            check_links_below(folders, &dir.join(name), own, false, depth + 1)?;
        }
    }
    Ok(())
}
/// What `check_repository` settled, then fixed for every git command.
struct Checked {
    top: PathBuf,
    /// The folder of objects, refs and settings that was checked; `None` when
    /// the git folder is missing or broken.
    common: Option<PathBuf>,
}

/// Checks made before git is started in a repository.
fn check_repository(at: &GitAt, folders: &mut Folders) -> std::result::Result<Option<Checked>, String> {
    let Some((top, git_dir)) = discover(at)? else {
        return Ok(None);
    };
    // git cannot be kept out of the folders above: refuse if there is a
    // repository it could find there.
    if at.git_dir.is_none() && ceiling(&top).is_none() && top.ancestors().skip(1).any(|a| std::fs::symlink_metadata(a.join(".git")).is_ok()) {
        return Err(format!("a folder name on the repository's path contains `{}`, so git cannot be kept out of the repository above it", LIST_SEPARATOR));
    }
    // A git dir that is missing or broken is for git to report.
    if !local_path(&git_dir)?.is_dir() {
        return Ok(Some(Checked { top, common: None }));
    }
    let common = common_dir(&git_dir)?;
    // Links inside the git folders that git would follow.
    let own_git = local_canonical(&git_dir)?;
    let own: [&Path; 2] = [&own_git, &common];
    // What may be linked to differs between repositories.
    folders.looked_through.clear();
    for dir in [own_git.clone(), common.clone()] {
        check_links(folders, &dir, &own, true, 0)?;
    }
    // And one level further down, where git also reads.
    for name in ["objects", "objects/pack", "objects/info", "info"] {
        check_links(folders, &common.join(name), &own, false, 0)?;
    }
    for dir in [&own_git, &common] {
        check_links_below(folders, &dir.join("refs"), &own, false, 0)?;
        check_links(folders, &dir.join("logs"), &own, false, 0)?;
        check_links_below(folders, &dir.join("logs/refs"), &own, false, 0)?;
    }
    // git looks at every registered worktree (`worktree list`, `prune`).
    let registered = local_path(&common.join("worktrees"))?;
    for (name, _) in folders.list(&registered)?.iter() {
        let record = registered.join(name);
        if let Some(text) = read_git_file(&record.join("gitdir"))? {
            let target = text.trim_end_matches(['\n', '\r']);
            if is_network_path(target) {
                return Err(NETWORK_PATH.into());
            }
            local_path(&record.join(target))?;
        }
    }
    let objects = local_path(&common.join("objects"))?;
    let canon_top = local_canonical(&top)?;
    check_alternates(&objects, &[&common, &canon_top], 0)?;
    Ok(Some(Checked { top, common: Some(common) }))
}

/// One scope's `git config --null --get-all safe.directory` output added to
/// `list`, as git reads it: an empty entry clears what came before.
fn add_safe_entries(list: &mut Vec<String>, output: &str) {
    for entry in output.split_terminator('\0') {
        if entry.is_empty() {
            list.clear();
        } else {
            list.push(entry.to_string());
        }
    }
}

/// A path the way git writes it: no `\\?\` prefix, and `/` on Windows.
fn git_form(p: &str) -> String {
    let p = match (p.strip_prefix(r"\\?\UNC\"), p.strip_prefix(r"\\?\")) {
        (Some(share), _) => format!(r"\\{}", share),
        (None, Some(rest)) => rest.to_string(),
        _ => p.to_string(),
    };
    if cfg!(windows) { p.replace('\\', "/") } else { p }
}

/// The one `safe.directory` value to pass for a command in `top`: `top`
/// itself, when an entry of the user's own config covers it (the folder, a
/// `parent/*` entry, or `*`). Entries are never passed on as written.
fn safe_directory_for(entries: &[String], top: &Path) -> Option<String> {
    // Windows compares these without regard to letter case, as git does there.
    let norm = |p: &str| {
        let p = git_form(p);
        let p = if cfg!(windows) { p.to_lowercase() } else { p };
        p.trim_end_matches('/').to_string()
    };
    let canonical = |p: &Path| local_path(p).ok().and_then(|p| std::fs::canonicalize(p).ok()).map(|c| c.to_string_lossy().into_owned());
    // An entry as written and, when it is a local folder, as it resolves.
    let forms = |e: &str| {
        let mut forms = vec![norm(e)];
        if !is_network_path(e) && Path::new(e).is_absolute() {
            forms.extend(canonical(Path::new(e)).map(|c| norm(&c)));
        }
        forms
    };
    let value = git_form(&canonical(top)?);
    let folders = [norm(&value), norm(&top.to_string_lossy())];
    let covered = entries.iter().any(|e| {
        if e == "*" {
            return true;
        }
        match e.strip_suffix("/*") {
            Some(parent) => forms(parent).iter().any(|p| folders.iter().any(|f| f.starts_with(&format!("{}/", p)))),
            None => forms(e).iter().any(|p| folders.contains(p)),
        }
    });
    covered.then_some(value)
}

/// What is fixed for every git process started in a repository, the config
/// reads as well as the command: location, work tree, common folder and
/// `safe.directory`.
fn place_git(cmd: &mut Command, at: &GitAt, checked: Option<&Checked>, safe: &[String]) {
    at.push_location(cmd);
    let Some(Checked { top, common }) = checked else { return };
    if let Some(common) = common {
        // git then does not work it out again from what is on disk.
        cmd.env("GIT_COMMON_DIR", common);
    }
    if at.git_dir.is_none() {
        // Wins over `core.worktree` in the repository's config.
        cmd.env("GIT_WORK_TREE", top);
        if let Some(parent) = ceiling(top) {
            cmd.env("GIT_CEILING_DIRECTORIES", parent);
        }
    }
    if let Some(value) = safe_directory_for(safe, top) {
        cmd.arg("-c").arg(format!("safe.directory={}", value));
    }
}

/// Read-only `git config` (reading config never starts a program).
/// `Ok(None)` when no key matched; `Err` on any other failure.
fn git_config_read(dir: Option<(&GitAt, Option<&Checked>, &[String])>, scope: &[&str], args: &[&str], env: &[(String, String)]) -> std::result::Result<Option<Vec<u8>>, String> {
    let mut cmd = crate::sandbox::scrubbed_host_command("git");
    cmd.envs(env.iter().cloned()).arg("--no-pager");
    match dir {
        Some((at, checked, safe)) => place_git(&mut cmd, at, checked, safe),
        None => {
            cmd.current_dir(std::env::temp_dir());
        }
    }
    let out = cmd.arg("config").args(scope).args(args).output().map_err(|e| format!("git could not be started: {}", e))?;
    match out.status.code() {
        Some(0) => Ok(Some(out.stdout)),
        Some(1) => Ok(None),
        _ => Err(format!("git config could not be read: {}", String::from_utf8_lossy(&out.stderr).trim())),
    }
}

/// Settings carried over from the user's own global/system git config,
/// which the hardened commands otherwise ignore: line-ending handling and
/// `safe.directory` (see `safe_directory_for`). Plus the names of global filter drivers (Git LFS,
/// git-crypt, ...), which are NOT applied and are reported to the user.
/// A line-ending setting is passed on only where the repository and the
/// worktree set none of their own (`RepoSays::line_ends`).
struct GlobalCarryover {
    overrides: Vec<String>,
    safe_directories: Vec<String>,
    filter_names: Vec<String>,
}

/// The line-ending settings that are carried over, and the values taken.
const LINE_END_SETTINGS: [(&str, &[&str]); 2] =
    [("core.autocrlf", &["true", "false", "input"]), ("core.eol", &["lf", "crlf", "native"])];

#[cfg(test)]
thread_local! {
    /// Carried line-ending settings for this thread, in place of this
    /// computer's own.
    static CARRIED_LINE_ENDS: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// `key=value` for each line-ending setting of the user's own config.
fn carried_line_ends() -> Vec<String> {
    #[cfg(test)]
    if let Some(carried) = CARRIED_LINE_ENDS.with_borrow(Clone::clone) {
        return carried;
    }
    global_carryover().overrides.clone()
}

/// A read of the user's own global or system config; `None` carries nothing.
fn global_read(scope: &str, args: &[&str]) -> Option<String> {
    String::from_utf8(git_config_read(None, &[scope], args, &[]).ok()??).ok()
}

fn global_carryover() -> &'static GlobalCarryover {
    static CARRY: std::sync::OnceLock<GlobalCarryover> = std::sync::OnceLock::new();
    CARRY.get_or_init(|| {
        let mut overrides = Vec::new();
        let mut filter_names = Vec::new();
        for (key, allowed) in LINE_END_SETTINGS {
            // Global overrides system, as in git.
            for scope in ["--global", "--system"] {
                if let Some(v) = global_read(scope, &["--get", key]) {
                    let v = v.trim().to_ascii_lowercase();
                    if allowed.contains(&v.as_str()) {
                        // `-c` wins over the repository: see `hardened_git_from`.
                        overrides.push(format!("{}={}", key, v));
                    }
                    break;
                }
            }
        }
        let mut safe_directories: Vec<String> = Vec::new();
        // System first, as git reads them.
        for scope in ["--system", "--global"] {
            if let Some(v) = global_read(scope, &["--null", "--path", "--get-all", "safe.directory"]) {
                add_safe_entries(&mut safe_directories, &v);
            }
            if let Some(v) = global_read(scope, &["--null", "--name-only", "--get-regexp", r"^filter\."]) {
                filter_names.extend(v.split('\0').filter_map(filter_name_of));
            }
        }
        filter_names.sort();
        filter_names.dedup();
        GlobalCarryover { overrides, safe_directories, filter_names }
    })
}

/// `filter.<name>.<key>` -> `<name>`. The empty name (`[filter ""]`,
/// key `filter..clean`) is a real driver, selected by `filter=` in
/// .gitattributes, so it is returned too. Only `filter.<key>` (no name at
/// all) is not a driver.
fn filter_name_of(key: &str) -> Option<String> {
    let key = key.trim_matches(['\n', '\r']);
    let (name, _) = key.strip_prefix("filter.")?.rsplit_once('.')?;
    Some(name.to_string())
}

/// What the repository's own settings say that a hardened call has to heed.
#[derive(Debug, Clone, Default)]
struct RepoSays {
    /// Filter driver names, to empty.
    filters: Vec<String>,
    /// Of `LINE_END_SETTINGS`, the keys set by the repository or the worktree
    /// (their included files too). git reads those itself.
    line_ends: Vec<String>,
}

/// What git would read in `dir` (with that worktree's conditional includes
/// and `config.worktree`): program-starting config as the filter driver names
/// to empty, or `Err` (refuse) for anything that cannot be neutralised
/// (config-based hooks, `hook.<name>.command`, which ignore core.hooksPath;
/// unreadable config; non-UTF-8 names), and which line-ending settings it has
/// of its own.
#[cfg(test)]
fn repo_filter_drivers(dir: &Path) -> std::result::Result<Vec<String>, String> {
    repo_filter_drivers_at(&GitAt::repo(dir))
}

#[cfg(test)]
fn repo_filter_drivers_at(at: &GitAt) -> std::result::Result<Vec<String>, String> {
    let checked = check_repository(at, &mut Folders::default())?;
    read_filter_drivers(at, checked.as_ref(), &global_carryover().safe_directories, &hardened_git_env()).map(|says| says.filters)
}

fn read_filter_drivers(at: &GitAt, checked: Option<&Checked>, safe: &[String], env: &[(String, String)]) -> std::result::Result<RepoSays, String> {
    // Every key, each with its scope: a key from the repository itself shows
    // that git really read its config. Without that, "no filters" would not
    // mean anything.
    let args = ["--null", "--show-scope", "--name-only", "--get-regexp", "."];
    let out = git_config_read(Some((at, checked, safe)), &[], &args, env)?.unwrap_or_default();
    let text = String::from_utf8_lossy(&out);
    let fields: Vec<&str> = text.split_terminator('\0').collect();
    let (mut names, mut keys, mut read) = (Vec::new(), Vec::new(), false);
    let mut line_ends = Vec::new();
    for pair in fields.chunks_exact(2) {
        let key = pair[1].trim_matches(['\n', '\r']);
        let own = matches!(pair[0], "local" | "worktree");
        read |= own;
        if own && LINE_END_SETTINGS.iter().any(|(k, _)| *k == key) {
            line_ends.push(key.to_string());
        }
        if key.starts_with("filter.") || key.starts_with("hook.") {
            // Such a name could not be overridden reliably.
            if key.contains(char::REPLACEMENT_CHARACTER) {
                return Err("the repository's git config has names that are not valid UTF-8".into());
            }
            keys.push(key);
        }
    }
    if !read && !has_no_settings(at)? {
        return Err("git did not read this repository's config. If another user owns the folder, add it to safe.directory in your git settings, then restart TOOL".into());
    }
    for key in keys {
        if key.starts_with("hook.") {
            return Err(format!(
                "the repository's git config defines a hook ({}) that git would run, which this gateway cannot switch off; remove it from the repository's .git/config so that TOOL can run git there",
                key
            ));
        }
        if let Some(n) = filter_name_of(key) {
            names.push(n);
        }
    }
    names.sort();
    names.dedup();
    Ok(RepoSays { filters: names, line_ends })
}

#[cfg(test)]
thread_local! {
    /// How often a `FilterList` had git read the names.
    pub(crate) static FILTER_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The filter driver names (and own line-ending settings) of one repository,
/// for calls that follow each other. git reads them before the first of those
/// calls, and again when the repository's settings files are not the bytes they
/// were then. Where the settings include another file, which may depend on the
/// branch, git reads them before every call.
#[derive(Default)]
pub(crate) struct FilterList(std::cell::RefCell<Option<(SettingsBytes, RepoSays)>>);

/// The repository's `config` and `config.worktree`.
type SettingsBytes = [Option<String>; 2];

/// `None` when the two files do not say all that git would read.
fn settings_bytes(at: &GitAt) -> Option<SettingsBytes> {
    let (_, git_dir) = discover(at).ok()??;
    let common = common_dir(&git_dir).ok()?;
    let files = [read_git_file(&common.join("config")).ok()?, read_git_file(&git_dir.join("config.worktree")).ok()?];
    let includes = files.iter().flatten().any(|text| text.to_ascii_lowercase().contains("[include"));
    (!includes).then_some(files)
}

impl FilterList {
    fn names(&self, at: &GitAt, read: impl FnOnce() -> std::result::Result<RepoSays, String>) -> std::result::Result<RepoSays, String> {
        // Taken before git reads: a change meanwhile shows at the next call.
        let now = settings_bytes(at);
        if let (Some(now), Some((then, says))) = (&now, &*self.0.borrow()) {
            if now == then {
                return Ok(says.clone());
            }
        }
        #[cfg(test)]
        FILTER_READS.set(FILTER_READS.get() + 1);
        let says = read()?;
        *self.0.borrow_mut() = now.map(|now| (now, says.clone()));
        Ok(says)
    }
}

/// Whether there is nothing git could have read: no repository here, or a
/// config file that is missing or holds only comments and section headers.
fn has_no_settings(at: &GitAt) -> std::result::Result<bool, String> {
    let Some((_, git_dir)) = discover(at)? else {
        return Ok(true);
    };
    if !local_path(&git_dir)?.is_dir() {
        return Ok(true);
    }
    let text = read_git_file(&common_dir(&git_dir)?.join("config"))?.unwrap_or_default();
    Ok(text.trim_start_matches('\u{feff}').lines().map(str::trim).all(|l| {
        let header = l.starts_with('[') && l.find(']') == Some(l.len() - 1);
        l.is_empty() || l.starts_with('#') || l.starts_with(';') || header
    }))
}

/// Plain-language note for results produced with filters switched off.
fn filter_notice(repo_filters: &[String]) -> Option<String> {
    let mut all: Vec<String> = repo_filters.to_vec();
    all.extend(global_carryover().filter_names.iter().cloned());
    all.sort();
    all.dedup();
    (!all.is_empty()).then(|| {
        format!(
            "Git filters ({}) were not applied, for safety: files they handle (for example Git LFS or git-crypt files) appear in their stored form, not their working form.",
            all.iter().map(|n| if n.is_empty() { "\"\"" } else { n.as_str() }).collect::<Vec<_>>().join(", ")
        )
    })
}

/// Host-side git (`git -C <run_dir> ...`) with the repository's ability to
/// start programs switched off: hardened env (no global/system config, no
/// lazy fetch, no transport protocols), the `-c` overrides above, and every
/// clean/smudge/process filter driver visible from any of `ctx_dirs`
/// emptied (git treats an empty filter command as no filter). `ctx_dirs`
/// must include every worktree whose config git will read (conditional
/// includes and `config.worktree` differ per worktree).
fn hardened_git_ctx(run: &GitAt, ctx: &[&GitAt]) -> Result<(Command, Vec<String>)> {
    hardened_git_with(run, ctx, &global_carryover().safe_directories, &[])
}

/// `hardened_git_ctx` with the user's `safe.directory` entries and extra
/// environment given by the caller (tests).
fn hardened_git_with(run: &GitAt, ctx: &[&GitAt], safe: &[String], extra_env: &[(String, String)]) -> Result<(Command, Vec<String>)> {
    hardened_git_from(run, run, ctx, safe, extra_env, None)
}

/// `hardened_git_with`, the filter names taken from `list` where one is
/// given. `list` is of one repository: `ctx` holds that one only. `files` is
/// the worktree whose files git checks, so whose own line-ending settings
/// count. `run` and `files` are both in `ctx`.
fn hardened_git_from(run: &GitAt, files: &GitAt, ctx: &[&GitAt], safe: &[String], extra_env: &[(String, String)], list: Option<&FilterList>) -> Result<(Command, Vec<String>)> {
    let not_run = |e: String| anyhow!("Not run: {}.", e);
    let mut read_env = hardened_git_env();
    read_env.extend_from_slice(extra_env);
    let mut filters = Vec::new();
    let (mut of_run, mut own_line_ends) = (None, None);
    let mut folders = Folders::default();
    for d in ctx {
        let checked = check_repository(d, &mut folders).map_err(not_run)?;
        let read = || read_filter_drivers(d, checked.as_ref(), safe, &read_env);
        let says = match list {
            Some(list) => list.names(d, read),
            None => read(),
        };
        let says = says.map_err(not_run)?;
        filters.extend(says.filters);
        if *d == files {
            own_line_ends = Some(says.line_ends);
        }
        if *d == run {
            of_run = Some(checked);
        }
    }
    let (Some(checked), Some(own_line_ends)) = (of_run, own_line_ends) else {
        return Err(not_run("the settings of the folder it works on were not read".into()));
    };
    filters.sort();
    filters.dedup();
    let mut cmd = crate::sandbox::scrubbed_host_command("git");
    cmd.envs(hardened_git_env())
        // No on-demand fetch of missing objects (partial clones) and no
        // transport at all, so a promisor remote such as `ext::` cannot run.
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .envs(extra_env.iter().cloned())
        .arg("--no-pager");
    place_git(&mut cmd, run, checked.as_ref(), safe);
    // `-c` wins over the repository's config, so a carried line-ending setting
    // is left out where the repository has its own, as git orders them.
    let carried = carried_line_ends().into_iter().filter(|kv| {
        !own_line_ends.iter().any(|key| kv.split_once('=').is_some_and(|(k, _)| k == key))
    });
    for kv in hardened_git_overrides().into_iter().chain(carried) {
        cmd.arg("-c").arg(kv);
    }
    // `-c` splits at the first '=', so names containing one go through
    // GIT_CONFIG_COUNT (git 2.31+) instead.
    let mut env_overrides: Vec<(String, String)> = Vec::new();
    for name in &filters {
        for (key, value) in [("clean", ""), ("smudge", ""), ("process", ""), ("required", "false")] {
            if name.contains('=') {
                env_overrides.push((format!("filter.{}.{}", name, key), value.to_string()));
            } else {
                cmd.arg("-c").arg(format!("filter.{}.{}={}", name, key, value));
            }
        }
    }
    if !env_overrides.is_empty() {
        cmd.env("GIT_CONFIG_COUNT", env_overrides.len().to_string());
        for (i, (k, v)) in env_overrides.into_iter().enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{}", i), k).env(format!("GIT_CONFIG_VALUE_{}", i), v);
        }
    }
    Ok((cmd, filters))
}

/// `hardened_git_ctx` for a command whose config context is `dir` itself.
/// Also used by the egress handoff file list (#37).
pub(crate) fn hardened_git(at: &GitAt) -> Result<Command> {
    hardened_git_ctx(at, &[at]).map(|(c, _)| c)
}

/// `hardened_git` for one of several calls in the same repository that follow
/// each other, with their `list`. The repository is checked for every call.
pub(crate) fn hardened_git_listed(at: &GitAt, list: &FilterList) -> Result<Command> {
    hardened_git_from(at, at, &[at], &global_carryover().safe_directories, &[], Some(list)).map(|(c, _)| c)
}

/// The command that prints every `core.hooksPath` in force for `folder`, one
/// after the other, each ended with a NUL. It reads that one setting and can
/// be asked nothing else.
///
/// Not `hardened_git`: that leaves out the system's and the user's settings
/// and sets a `core.hooksPath` of its own, and those settings are what is
/// asked for here. `git config` only reads files: it runs no hook, filter,
/// fsmonitor or pager, so nothing those settings name is started.
fn hooks_path_query(folder: &Path) -> Result<Command> {
    let at = folder_git_at(folder)?;
    let mut cmd = crate::sandbox::scrubbed_host_command("git");
    cmd.arg("--no-pager");
    at.push_location(&mut cmd);
    cmd.args(["config", "--includes", "--null", "--path", "--get-all", "core.hooksPath"]);
    Ok(cmd)
}

#[cfg(test)]
thread_local! {
    /// Run once before `create_worktree` waits for the repository lock.
    static BEFORE_REPO_LOCK: BeforeBranchDelete = BeforeBranchDelete::default();
}

/// Create an isolated git worktree on branch `harness/<task_id>` (T3 Code & Orca pattern).
pub fn create_worktree(
    repo_path: &Path,
    task_id: &str,
    base_ref: Option<&str>,
) -> Result<WorktreeInfo> {
    let safe_id = sanitize_task_id(task_id)?;
    let root = worktrees_root(repo_path);
    refuse_network(&root)?;
    let lock = repo_lock(repo_path);
    #[cfg(test)]
    if let Some(run) = BEFORE_REPO_LOCK.with(|w| w.borrow_mut().take()) {
        run()
    }
    let _held = lock.lock().unwrap_or_else(|p| p.into_inner());
    // Checked once the lock is held, and before anything is created, so a
    // refusal leaves no folder.
    let repo_at = folder_git_at(repo_path)?;
    let (mut add, _) = hardened_git_ctx(&repo_at, &[&repo_at])?;
    if discover(&repo_at).map_err(|e| anyhow!("Not run: {e}."))?.is_none() {
        return Err(anyhow!("This folder is not a git repository, so no worktree was made. Run `git init` in it first."));
    }
    let common = repo_common_git_dir(repo_path)?;
    let admin = common.join("worktrees").join(&safe_id);
    std::fs::create_dir_all(&root).context("create .harness-worktrees dir")?;
    let wt_path = root.join(&safe_id);
    if admin.exists() && !records_worktree(repo_path, &admin, &safe_id) {
        return Err(anyhow!("Worktree name '{}' is already in use by another worktree in this repository. Use another name. Nothing was created.", safe_id));
    }
    settle_check(repo_path, &wt_path, &admin, &safe_id)?;
    if wt_path.exists() {
        if !admin.is_dir() && common.is_dir() {
            return Err(no_git_data(&safe_id));
        }
        return Err(anyhow!(
            "Worktree '{}' already exists at {}",
            safe_id,
            wt_path.display()
        ));
    }

    let branch = format!("harness/{}", safe_id);
    let base = base_ref.unwrap_or("HEAD");
    let left = branch_commit(&repo_at, &branch).map_err(|e| anyhow!("{}. Nothing was created.", e.to_string().trim_end_matches('.')))?;
    if left.is_some() {
        return Err(anyhow!(
            "The branch {branch} of an earlier worktree is still there. Keep any work on it that you need, then run `git branch -D {branch}` in the repository, or use another name. Nothing was created."
        ));
    }

    // Two steps, so the checkout's filters are found with the new
    // worktree's own config (includeIf onbranch/gitdir, config.worktree):
    // 1) add without checkout, 2) check out inside the new worktree.
    let out = add
        .args(["worktree", "add", "--no-checkout", "-b", &branch])
        .arg(&wt_path)
        .arg(base)
        .output()
        .context("failed to execute git worktree add")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!("git worktree add failed: {}", stderr.trim()));
    }
    let checkout = worktree_git_at(repo_path, &wt_path).and_then(|wt_at| hardened_git_ctx(&wt_at, &[&repo_at, &wt_at])).and_then(|(mut c, filters)| {
        let o = c.args(["reset", "--hard", "--quiet", "HEAD"]).output().context("failed to execute git reset")?;
        if o.status.success() {
            Ok(filters)
        } else {
            Err(anyhow!("checking out the new worktree failed: {}", String::from_utf8_lossy(&o.stderr).trim()))
        }
    });
    let filters = match checkout {
        Ok(f) => f,
        Err(e) => {
            // Undo the half-made worktree; nothing was checked out.
            if let Ok((mut rm, _)) = hardened_git_ctx(&repo_at, &[&repo_at]) {
                let _ = rm.args(["worktree", "remove", "--force"]).arg(&wt_path).output();
            }
            return Err(match delete_branch(&repo_at, &branch, true) {
                Some(kept) => anyhow::Error::msg(FailedCreate { why: format!("{:#}", e), kept }),
                None => e,
            });
        }
    };

    let head = worktree_git_at(repo_path, &wt_path).ok().and_then(|a| git_rev_parse_head(&a)).unwrap_or_default();
    Ok(WorktreeInfo {
        task_id: safe_id,
        path: wt_path.to_string_lossy().to_string(),
        branch,
        head,
        dirty_files: Some(0),
        is_main: false,
        notice: filter_notice(&filters),
    })
}

/// The git state an approval is bound to (#27, approval hash v3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadState {
    /// The workspace has no `.git` of its own. Parent folders are not
    /// searched: a repository above the workspace is not the workspace's.
    NotARepo,
    /// A repository whose current branch has no commit yet (the ref name).
    Unborn(String),
    /// Full object id of the commit HEAD points at.
    Commit(String),
}

impl HeadState {
    /// What goes into the approval hash. Distinct prefixes, so the three
    /// cases can never collide.
    pub fn hash_marker(&self) -> String {
        match self {
            HeadState::NotARepo => "no-git".into(),
            HeadState::Unborn(r) => format!("git-unborn:{}", r),
            HeadState::Commit(sha) => format!("git:{}", sha),
        }
    }
    /// What approval summaries show: the short commit, or a plain marker.
    pub fn display(&self) -> Option<String> {
        match self {
            HeadState::NotARepo => None,
            HeadState::Unborn(_) => Some("HEAD (no commits yet)".into()),
            HeadState::Commit(sha) => Some(format!("HEAD {}", &sha[..12.min(sha.len())])),
        }
    }
}

/// Why a workspace whose `.git` is a file is not used.
pub(crate) const GIT_FILE: &str = "the workspace's .git is a file, as in a linked worktree or a submodule, which TOOL does not use yet (open a normal clone instead)";

/// What a workspace's own `.git` is.
enum OwnGit {
    /// The workspace has no `.git` of its own.
    None,
    /// An ordinary `.git` folder.
    Folder,
    /// An agent worktree made here, with its checked git dir.
    AgentWorktree(GitAt),
    /// A validated linked worktree or submodule workspace.
    Linked(GitAt),
}

/// Read `core.worktree` directly from `<git_dir>/config` using scrubbed
/// `git config --file` (no hooks, filters, includes, or global/system config).
fn read_core_worktree(config_path: &Path) -> std::result::Result<Option<String>, String> {
    let mut cmd = crate::sandbox::scrubbed_host_command("git");
    cmd.envs(hardened_git_env())
        .arg("--no-pager")
        .arg("config")
        .arg("--file")
        .arg(config_path)
        .args(["--null", "--get", "core.worktree"]);
    let out = cmd.output().map_err(|e| format!("git could not be started: {}", e))?;
    match out.status.code() {
        Some(0) => {
            let s = String::from_utf8(out.stdout).map_err(|_| NOT_UNICODE.to_string())?;
            let val = s.trim_end_matches('\0');
            if val.is_empty() || val.contains('\0') {
                Ok(None)
            } else {
                Ok(Some(val.to_string()))
            }
        }
        Some(1) => Ok(None),
        _ => Err(format!("git config could not be read: {}", String::from_utf8_lossy(&out.stderr).trim())),
    }
}

/// Validate a workspace whose `.git` is a regular file outside
/// `.harness-worktrees`. Only accepts a linked worktree or a submodule whose
/// git dir proves a matching back-pointer to `ws`.
fn validate_linked_workspace_git(ws: &Path) -> std::result::Result<GitAt, String> {
    local_path(ws)?;
    let canon_ws = local_canonical(ws)?;
    let dotgit = ws.join(".git");
    if is_link(&dotgit) {
        return Err("the workspace's .git is a link".into());
    }
    let text = read_git_file(&dotgit)?.ok_or_else(|| GIT_FILE.to_string())?;
    let target = gitfile_target(&text).ok_or_else(|| GIT_FILE.to_string())?;
    if is_network_path(target) {
        return Err(NETWORK_PATH.into());
    }
    let git_dir_raw = canon_ws.join(target);
    local_path(&git_dir_raw)?;
    if is_link(&git_dir_raw) {
        return Err(GIT_FILE.to_string());
    }
    let git_dir = local_canonical(&git_dir_raw)?;
    if !git_dir.is_dir() || is_link(&git_dir) || !has_head(&git_dir) {
        return Err(GIT_FILE.to_string());
    }

    let read_regular = |p: &Path| -> Option<String> {
        let meta = std::fs::symlink_metadata(p).ok()?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return None;
        }
        let s = read_git_file(p).ok()??;
        let trimmed = s.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() || trimmed.contains('\0') {
            return None;
        }
        Some(trimmed.to_string())
    };

    let canon_dotgit = local_canonical(&canon_ws.join(".git")).ok();

    // Proof A: Linked worktree (`<git_dir>/gitdir` -> `<ws>/.git`,
    // `<git_dir>/commondir` -> `<common>` with `git_dir.parent() == <common>/worktrees`).
    let is_linked_worktree = (|| {
        let p = read_regular(&git_dir.join("gitdir"))?;
        let c = read_regular(&git_dir.join("commondir"))?;
        if is_network_path(&p) || is_network_path(&c) {
            return None;
        }
        let back = local_canonical(&git_dir.join(p)).ok()?;
        if canon_dotgit.as_deref() != Some(back.as_path()) {
            return None;
        }
        let common_raw = git_dir.join(c);
        if is_link(&common_raw) {
            return None;
        }
        let common = local_canonical(&common_raw).ok()?;
        if !common.is_dir() || is_link(&common) {
            return None;
        }
        (git_dir.parent() == Some(common.join("worktrees").as_path())).then_some(())
    })()
    .is_some();

    // Proof B: Submodule (`<git_dir>/config` is a regular non-symlink file,
    // `<git_dir>/objects` is a dir or valid `commondir`, and `core.worktree`
    // in `<git_dir>/config` resolves to `canon_ws`).
    let is_submodule = if is_linked_worktree {
        false
    } else {
        (|| {
            let cfg_path = git_dir.join("config");
            let meta = std::fs::symlink_metadata(&cfg_path).ok()?;
            if !meta.is_file() || meta.file_type().is_symlink() {
                return None;
            }
            let has_objects = git_dir.join("objects").is_dir()
                || common_dir(&git_dir).ok().is_some_and(|c| c.join("objects").is_dir());
            if !has_objects {
                return None;
            }
            let wt = read_core_worktree(&cfg_path).ok()??;
            if is_network_path(&wt) {
                return None;
            }
            let resolved = local_canonical(&git_dir.join(wt)).ok()?;
            (resolved == canon_ws).then_some(())
        })()
        .is_some()
    };

    if is_linked_worktree || is_submodule {
        Ok(GitAt {
            dir: ws.to_path_buf(),
            git_dir: Some(git_dir),
            work_tree: Some(canon_ws),
        })
    } else {
        Err(GIT_FILE.to_string())
    }
}

/// If `p`'s immediate parent is named `.harness-worktrees` (ASCII
/// case-insensitive), return that parent's parent (the owning repo path).
fn harness_worktree_parent(p: &Path) -> Option<PathBuf> {
    let parent = p.parent()?;
    if parent
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case(".harness-worktrees"))
    {
        return parent.parent().map(Path::to_path_buf);
    }
    None
}

/// Which git folder belongs to the workspace `ws`: the one place that
/// decides it. `Err` says why the workspace's git is not used.
fn own_git(ws: &Path) -> std::result::Result<OwnGit, String> {
    local_path(ws)?;
    let meta = match std::fs::symlink_metadata(ws.join(".git")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(OwnGit::None),
        Err(e) => return Err(format!("the workspace's .git could not be checked ({})", e)),
        Ok(m) => m,
    };
    if meta.file_type().is_symlink() {
        Err("the workspace's .git is a link".into())
    } else if meta.is_dir() {
        Ok(OwnGit::Folder)
    } else if meta.is_file() {
        // Agent worktrees made here (`<repo>/.harness-worktrees/<id>`) are
        // strictly checked against their trusted admin dir and never fall
        // through to `OwnGit::Linked`. Check both raw and canonical paths
        // (covers lexical `..`, symlinks/junctions, and mixed case).
        if let Some(repo) = harness_worktree_parent(ws) {
            return worktree_git_at(&repo, ws).map(OwnGit::AgentWorktree).map_err(|e| e.to_string());
        }
        let canon_ws = local_canonical(ws)?;
        if let Some(repo) = harness_worktree_parent(&canon_ws) {
            return worktree_git_at(&repo, &canon_ws).map(OwnGit::AgentWorktree).map_err(|e| e.to_string());
        }
        validate_linked_workspace_git(ws).map(OwnGit::Linked)
    } else {
        Err("the workspace's .git is neither a folder nor a file".into())
    }
}

/// The nearest folder, from `ws` upward, that holds a `.git` git would stop
/// at: the one whose git `ws` is part of. `ws` itself when there is none.
fn git_holder(ws: &Path) -> std::result::Result<PathBuf, String> {
    local_path(ws)?;
    let Ok(start) = local_canonical(ws) else { return Ok(ws.to_path_buf()) };
    let holds = |folder: &Path| {
        let dotgit = folder.join(".git");
        match std::fs::symlink_metadata(&dotgit) {
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
            // Git looks past a folder without a HEAD.
            Ok(m) => !m.is_dir() || has_head(&dotgit),
        }
    };
    Ok(start.ancestors().find(|a| holds(a)).unwrap_or(&start).to_path_buf())
}

/// Where host git runs for `dir`, a folder in or around the workspace `ws`.
/// For a folder in the workspace, the `.git` the workspace is part of
/// (`git_holder`) must be one that is used (`own_git`); git then finds the
/// repository from `dir` as usual.
pub(crate) fn host_git_at(ws: &Path, dir: &Path) -> std::result::Result<GitAt, String> {
    local_path(dir)?;
    let holder = git_holder(ws)?;
    let own = own_git(&holder);
    let outside = matches!((local_canonical(ws), local_canonical(dir)), (Ok(ws), Ok(dir)) if !dir.starts_with(&ws));
    if !outside {
        if let Err(why) = &own {
            // The `.git` in question may be a folder above's: say which.
            return Err(match local_canonical(ws) {
                Ok(ws) if ws != holder => {
                    why.replace("the workspace's .git", &format!("the .git in {} (a folder above)", holder.display()))
                }
                _ => why.clone(),
            });
        }
        let dir_holder = git_holder(dir)?;
        let effective = if dir_holder == holder { own } else { own_git(&dir_holder) };
        match effective {
            Ok(OwnGit::Linked(at) | OwnGit::AgentWorktree(at)) => {
                let work_tree = at.work_tree.or_else(|| (dir_holder != holder).then_some(dir_holder));
                return Ok(GitAt {
                    dir: dir.to_path_buf(),
                    git_dir: at.git_dir,
                    work_tree,
                });
            }
            Ok(OwnGit::Folder | OwnGit::None) => {}
            Err(why) => return Err(why),
        }
    }
    Ok(GitAt::repo(dir))
}

/// `host_git_at` for a folder named in a request, which need not be the
/// gateway's workspace.
fn folder_git_at(folder: &Path) -> Result<GitAt> {
    host_git_at(folder, folder).map_err(|why| anyhow!("Not run: {}.", why.replace("the workspace's .git", "this folder's .git")))
}

/// Read the workspace's HEAD with the same hardened host git the worktree
/// code uses (no hooks, filters, fsmonitor, global config or transports).
/// `Err` (the caller refuses to run) when the workspace is a repository but
/// HEAD cannot be read, or its git is not used (`own_git`).
pub fn workspace_head(ws: &Path) -> std::result::Result<HeadState, String> {
    let at = match own_git(ws)? {
        OwnGit::None => return Ok(HeadState::NotARepo),
        // Explicit git dir: a broken `.git` must fail here, not make git
        // search the parent folders and read some other repository's HEAD.
        OwnGit::Folder => GitAt { dir: ws.to_path_buf(), git_dir: Some(ws.join(".git")), work_tree: None },
        OwnGit::AgentWorktree(at) | OwnGit::Linked(at) => at,
    };
    let run = |args: &[&str]| -> std::result::Result<std::process::Output, String> {
        hardened_git(&at)
            .map_err(|e| e.to_string())?
            .args(args)
            .output()
            .map_err(|e| format!("git could not be started ({})", e))
    };
    let o = run(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?;
    if o.status.success() {
        let sha = String::from_utf8_lossy(&o.stdout).trim().to_ascii_lowercase();
        if matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(HeadState::Commit(sha));
        }
        return Err("git returned something that is not a commit id for HEAD".into());
    }
    // Unborn: HEAD names a branch that does not exist yet.
    let s = run(&["symbolic-ref", "--quiet", "HEAD"])?;
    if s.status.success() {
        let refname = String::from_utf8_lossy(&s.stdout).trim().to_string();
        if refname.starts_with("refs/heads/") && !refname.chars().any(|c| c.is_control()) {
            let exists = run(&["show-ref", "--verify", "--quiet", &refname])?;
            if exists.status.code() == Some(1) {
                return Ok(HeadState::Unborn(refname));
            }
        }
    }
    Err("it is a git repository but its HEAD could not be read".into())
}

fn git_rev_parse_head(at: &GitAt) -> Option<String> {
    let out = hardened_git(at).ok()?.args(["rev-parse", "--short", "HEAD"]).output().ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        None
    }
}

/// Changed-file count and the filter notice, or `Err` with the reason the
/// worktree was not inspected.
fn git_dirty_count(at: &GitAt) -> std::result::Result<(usize, Option<String>), String> {
    let (mut cmd, filters) = hardened_git_ctx(at, &[at]).map_err(|e| e.to_string())?;
    let o = cmd.args(["status", "--porcelain", "--ignore-submodules=all"]).output().map_err(|e| e.to_string())?;
    if !o.status.success() {
        return Err(String::from_utf8_lossy(&o.stderr).trim().to_string());
    }
    let n = String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.trim().is_empty()).count();
    Ok((n, filter_notice(&filters)))
}

/// List all active git worktrees for `repo_path`.
pub fn list_worktrees(repo_path: &Path) -> Result<Vec<WorktreeInfo>> {
    let repo_at = folder_git_at(repo_path)?;
    let out = hardened_git(&repo_at)?
        .args(["worktree", "list", "--porcelain"])
        .output()
        .context("failed to execute git worktree list")?;

    if !out.status.success() {
        return Err(anyhow!(
            "git worktree list failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let mut results = Vec::new();
    let mut cur_path: Option<String> = None;
    let mut cur_head = String::new();
    let mut cur_branch = String::new();

    let canon_repo = local_canonical(repo_path).ok();
    let flush = |results: &mut Vec<WorktreeInfo>,
                 path_opt: &mut Option<String>,
                 head: &mut String,
                 branch: &mut String| {
        if let Some(p) = path_opt.take() {
            let pb = PathBuf::from(&p);
            let is_main = match (&canon_repo, local_canonical(&pb).ok()) {
                (Some(r), Some(p)) => r == &p,
                _ => pb == repo_path,
            };
            let task_id = pb
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "main".to_string());
            // The main worktree is the repository; any other is inspected only
            // if it is a harness worktree whose .git file checks out, and then
            // with its trusted git dir (never its own .git).
            let at = if is_main {
                Ok(GitAt { dir: repo_at.dir.clone(), git_dir: repo_at.git_dir.clone(), work_tree: repo_at.work_tree.clone() })
            } else {
                let candidate = worktrees_root(repo_path).join(&task_id);
                let same = matches!((std::fs::canonicalize(&pb), std::fs::canonicalize(&candidate)), (Ok(a), Ok(b)) if a == b);
                if same {
                    worktree_git_at(repo_path, &candidate).map_err(|e| e.to_string())
                } else {
                    Err("it is not in this workspace's .harness-worktrees folder".to_string())
                }
            };
            let (dirty_files, notice) = match at.and_then(|a| git_dirty_count(&a)) {
                Ok((n, notice)) => (Some(n), notice),
                Err(e) => (None, Some(format!("Changed files were not counted: {}", e))),
            };
            results.push(WorktreeInfo {
                task_id,
                path: p,
                branch: branch.trim_start_matches("refs/heads/").to_string(),
                head: head.chars().take(8).collect(),
                dirty_files,
                is_main,
                notice,
            });
            head.clear();
            branch.clear();
        }
    };

    for line in text.lines() {
        if line.trim().is_empty() {
            flush(&mut results, &mut cur_path, &mut cur_head, &mut cur_branch);
        } else if let Some(rest) = line.strip_prefix("worktree ") {
            flush(&mut results, &mut cur_path, &mut cur_head, &mut cur_branch);
            cur_path = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("HEAD ") {
            cur_head = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("branch ") {
            cur_branch = rest.trim().to_string();
        }
    }
    flush(&mut results, &mut cur_path, &mut cur_head, &mut cur_branch);
    Ok(results)
}

/// Inspect unified diff + file list for an isolated worktree before merging.
pub fn diff_worktree(repo_path: &Path, task_id: &str) -> Result<WorktreeDiff> {
    let safe_id = sanitize_task_id(task_id)?;
    let wt_path = worktrees_root(repo_path).join(&safe_id);
    refuse_network(&wt_path)?;
    if !wt_path.exists() {
        return Err(anyhow!("Worktree '{}' not found", safe_id));
    }
    let wt_at = worktree_git_at(repo_path, &wt_path).map_err(|e| anyhow!("Worktree '{}' was not inspected: {}.", safe_id, e))?;
    let git = || hardened_git_ctx(&wt_at, &[&wt_at]);

    // Any failure is an error: empty output must mean "no changes".
    let run = |args: &[&str]| -> Result<(std::process::Output, Vec<String>)> {
        let (mut cmd, filters) = git()?;
        let out = cmd.args(args).output().context("git could not be started")?;
        if !out.status.success() {
            return Err(anyhow!("Worktree '{}' could not be compared: git {} failed: {}", safe_id, args[0], String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok((out, filters))
    };
    let (stat_out, _) = run(&["diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all", "--stat", "HEAD"])?;
    let (diff_out, _) = run(&["diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all", "HEAD"])?;
    let (status_out, filters) = run(&["status", "--porcelain", "--ignore-submodules=all"])?;

    let changed_files: Vec<String> = String::from_utf8_lossy(&status_out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
        .collect();

    Ok(WorktreeDiff {
        task_id: safe_id,
        path: wt_path.to_string_lossy().to_string(),
        stat: String::from_utf8_lossy(&stat_out.stdout).to_string(),
        diff: String::from_utf8_lossy(&diff_out.stdout).to_string(),
        changed_files,
        notice: filter_notice(&filters),
    })
}

/// git would not remove a worktree, without force, because it holds changes
/// that are not committed.
#[derive(Debug)]
pub struct UncommittedChanges(String);

impl std::fmt::Display for UncommittedChanges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UncommittedChanges {}

/// A branch TOOL meant to delete that is still there.
#[derive(Debug, Clone)]
pub struct KeptBranch {
    pub branch: String,
    why: Kept,
}

#[derive(Debug, Clone)]
enum Kept {
    NotDeleted,
    NotChecked,
    Changed,
    InUse,
    /// Deleted, then written back: `in_use` is false when whether a worktree
    /// uses it could not be told.
    WrittenBack { in_use: bool },
    /// Deleted, and writing it back could not be confirmed: the commit it had.
    NotRestored(String),
}

impl KeptBranch {
    pub fn note(&self) -> String {
        let b = &self.branch;
        match &self.why {
            Kept::NotDeleted => format!("The branch {b} could not be deleted and is still there. To delete it, run `git branch -D {b}` in the repository."),
            Kept::NotChecked => format!("The branch {b} could not be checked, so it was not deleted. Look at it in the repository before you delete it."),
            Kept::Changed => format!("The branch {b} changed while it was being removed, so it was kept. Look at its commits before you delete it."),
            Kept::InUse => format!("The branch {b} is in use by a worktree, so it was kept."),
            Kept::WrittenBack { in_use: true } => format!("The branch {b} is in use by a worktree, so it was kept. Its earlier history (reflog) is gone."),
            Kept::WrittenBack { in_use: false } => format!("The branch {b} could not be checked, so it was kept. Its earlier history (reflog) is gone."),
            Kept::NotRestored(commit) => format!("The branch {b} may be in use by a worktree. It was deleted, and writing it back could not be confirmed. If it is missing, run `git branch {b} {commit}` in the repository."),
        }
    }
}

/// A failed creation that also left its branch behind.
#[derive(Debug)]
pub struct FailedCreate {
    pub why: String,
    pub kept: KeptBranch,
}

impl std::fmt::Display for FailedCreate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}. {}", self.why.trim_end_matches('.'), self.kept.note())
    }
}

/// The commit a local branch points at; `Ok(None)` only when git says there
/// is no such branch.
fn branch_commit(repo_at: &GitAt, branch: &str) -> Result<Option<String>> {
    let out = hardened_git(repo_at)?
        .args(["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")])
        .output()
        .context("failed to execute git rev-parse")?;
    if out.status.success() {
        Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_string()))
    } else if out.status.code() == Some(1) && out.stderr.is_empty() {
        Ok(None)
    } else {
        // git's own message can hold full paths.
        Err(anyhow!("git could not look up the branch {branch}"))
    }
}

/// Whether a worktree has `branch` checked out, or is rebasing or bisecting it.
/// Letter case is ignored, so that more is kept rather than less.
fn branch_in_use(repo_at: &GitAt, branch: &str) -> Result<bool> {
    let full = format!("refs/heads/{branch}").to_lowercase();
    let short = branch.to_lowercase();
    let out = hardened_git(repo_at)?.args(["worktree", "list", "--porcelain"]).output().context("failed to execute git worktree list")?;
    if !out.status.success() {
        return Err(anyhow!("git could not list the worktrees"));
    }
    if String::from_utf8_lossy(&out.stdout).lines().any(|l| l.strip_prefix("branch ").is_some_and(|b| b.to_lowercase() == full)) {
        return Ok(true);
    }
    // While it rebases or bisects, git lists a worktree as detached.
    let common = check_repository(repo_at, &mut Folders::default())
        .map_err(|e| anyhow!(e))?
        .and_then(|c| c.common)
        .ok_or_else(|| anyhow!("the repository's git folder was not found"))?;
    let mut git_dirs = vec![common.clone()];
    git_dirs.extend(Folders::default().list(&common.join("worktrees")).map_err(|e| anyhow!(e))?.iter().map(|(name, _)| common.join("worktrees").join(name)));
    for dir in git_dirs {
        for state in ["rebase-merge/head-name", "rebase-apply/head-name", "rebase-merge/update-refs", "BISECT_START"] {
            let text = read_git_file(&dir.join(state)).map_err(|e| anyhow!(e))?.unwrap_or_default();
            // BISECT_START holds the short name.
            if text.lines().map(str::to_lowercase).any(|l| l == full || (state == "BISECT_START" && l == short)) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
type BeforeBranchDelete = std::cell::RefCell<Option<Box<dyn FnOnce()>>>;

#[cfg(test)]
thread_local! {
    /// Run once between looking up a branch and deleting it.
    static BEFORE_BRANCH_DELETE: BeforeBranchDelete = BeforeBranchDelete::default();
    /// Run once before a deleted branch is written back.
    static BEFORE_BRANCH_RESTORE: BeforeBranchDelete = BeforeBranchDelete::default();
}

/// Delete `branch`; without `force` only if its commits are in HEAD, and it
/// is otherwise kept on purpose. Returned when it is still there, or may be,
/// and was meant to go.
fn delete_branch(repo_at: &GitAt, branch: &str, force: bool) -> Option<KeptBranch> {
    let kept = |why| Some(KeptBranch { branch: branch.to_string(), why });
    let commit = match branch_commit(repo_at, branch) {
        Ok(Some(commit)) => commit,
        Ok(None) => return None,
        Err(_) => return kept(Kept::NotChecked),
    };
    if !force {
        let merged = hardened_git(repo_at).ok().and_then(|mut c| c.args(["merge-base", "--is-ancestor", &commit, "HEAD"]).output().ok());
        match merged.and_then(|o| o.status.code()) {
            Some(0) => {}
            Some(1) => return None,
            _ => return kept(Kept::NotChecked),
        }
    }
    // `update-ref` does not look at this, unlike `git branch -D`.
    match branch_in_use(repo_at, branch) {
        Ok(false) => {}
        Ok(true) => return kept(Kept::InUse),
        Err(_) => return kept(Kept::NotChecked),
    }
    #[cfg(test)]
    if let Some(run) = BEFORE_BRANCH_DELETE.with(|w| w.borrow_mut().take()) {
        run()
    }
    // Only while it still points at the commit that was checked, and never
    // through a symbolic ref to another branch.
    if let Ok(mut c) = hardened_git(repo_at) {
        let _ = c.args(["update-ref", "--no-deref", "-d", &format!("refs/heads/{branch}"), &commit]).output();
    }
    match branch_commit(repo_at, branch) {
        Ok(None) => {}
        Ok(Some(now)) if now != commit => return kept(Kept::Changed),
        Ok(Some(_)) => return kept(Kept::NotDeleted),
        Err(_) => return kept(Kept::NotChecked),
    }
    // A worktree may have taken the branch up since it was checked.
    let used = branch_in_use(repo_at, branch);
    if !matches!(used, Ok(false)) {
        #[cfg(test)]
        if let Some(run) = BEFORE_BRANCH_RESTORE.with(|w| w.borrow_mut().take()) {
            run()
        }
        // Only if there is still no branch of this name.
        let wrote = hardened_git(repo_at)
            .ok()
            .and_then(|mut c| c.args(["update-ref", &format!("refs/heads/{branch}"), &commit, ""]).output().ok())
            .is_some_and(|o| o.status.success());
        return match (branch_commit(repo_at, branch), wrote) {
            (Ok(Some(_)), true) => kept(Kept::WrittenBack { in_use: used.is_ok() }),
            // Someone else made it again.
            (Ok(Some(_)), false) => kept(Kept::Changed),
            _ => kept(Kept::NotRestored(commit)),
        };
    }
    // Its settings go too, as with `git branch -D`. git says so when there are
    // none; settings it cannot write stay.
    if let Ok(mut c) = hardened_git(repo_at) {
        let _ = c.args(["config", "--remove-section", &format!("branch.{branch}")]).output();
    }
    None
}

/// Whether git's record `admin` is that of the worktree `id` in
/// `repo_path`'s own `.harness-worktrees`.
fn records_worktree(repo_path: &Path, admin: &Path, id: &str) -> bool {
    let Ok(expected) = local_canonical(repo_path)
        .map(|r| r.join(".harness-worktrees").join(id).join(".git"))
    else {
        return false;
    };
    let Some(text) = read_git_file(&admin.join("gitdir")).ok().flatten() else {
        return false;
    };
    let target = text.trim_end_matches(['\n', '\r']);
    if target.is_empty() || is_network_path(target) {
        return false;
    }
    let raw = admin.join(target);
    // Do NOT follow a link at `<wt>` or `<wt>/.git`: a tampered worktree whose
    // `.git` (or folder itself) was replaced by a link to another folder must
    // still be recognized as this worktree's record so `remove_worktree` can
    // unlink it safely.
    let norm = |p: &Path| {
        let mut out = PathBuf::new();
        for c in p.components() {
            match c {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other.as_os_str()),
            }
        }
        let s = out.to_string_lossy().replace('\\', "/");
        if cfg!(windows) { s.to_lowercase() } else { s }
    };
    let Some(raw_abs) = std::path::absolute(&raw).ok() else {
        return false;
    };
    if norm(&raw_abs) == norm(&expected) {
        return true;
    }
    if let Ok(resolved) = local_canonical(&raw) {
        return resolved == expected;
    }
    false
}

/// Cleanly remove an isolated worktree and its temporary branch. `task_id` is
/// the worktree's exact name. The branch is returned when it could not be
/// deleted.
pub fn remove_worktree(repo_path: &Path, task_id: &str, force: bool) -> Result<Option<KeptBranch>> {
    let unknown = || anyhow!("No TOOL worktree has the name '{}'. Nothing was removed.", task_id);
    let safe_id = sanitize_task_id(task_id)?;
    if safe_id != task_id {
        return Err(unknown());
    }
    let wt_path = worktrees_root(repo_path).join(&safe_id);
    refuse_network(&wt_path)?;
    let repo_at = folder_git_at(repo_path)?;
    let common = repo_common_git_dir(repo_path).unwrap_or_else(|_| repo_path.join(".git"));
    let admin = common.join("worktrees").join(&safe_id);
    let lock = repo_lock(repo_path);
    let _held = lock.lock().unwrap_or_else(|p| p.into_inner());
    // The owner's `git worktree lock` is respected, also with `force`.
    if admin.exists() && !records_worktree(repo_path, &admin, &safe_id) {
        return Err(unknown());
    }
    if admin.is_dir() && lock_reason(&admin).is_some_and(|reason| reason != OWN_LOCK) {
        return Err(anyhow!("Worktree '{}' is locked with `git worktree lock`. Unlock it first, then try again. Nothing was removed.", safe_id));
    }
    settle_check(repo_path, &wt_path, &admin, &safe_id)?;
    let present = std::fs::symlink_metadata(&wt_path).is_ok();
    if !present && !admin.exists() {
        return Err(unknown());
    }
    if present && (is_link(&worktrees_root(repo_path)) || is_link(&wt_path)) {
        // A link put in place of the worktree: remove the link itself
        // (never its target); `prune` below forgets the worktree.
        if is_link(&worktrees_root(repo_path)) {
            return Err(anyhow!("{} is a link; remove it by hand. Nothing was removed.", worktrees_root(repo_path).display()));
        }
        remove_link(&wt_path).context("could not remove the link")?;
    } else if present {
        if !admin.is_dir() {
            return Err(no_git_data(&safe_id));
        }
        if cfg!(windows) {
            check_not_in_use(&wt_path, &safe_id, &admin)?;
        }
        // If its .git was replaced, put the trusted one back first: git
        // refuses to remove a worktree whose .git does not match, and the
        // worktree's own .git must never be read.
        // Always rewritten, even when it passes the check: git's own parser
        // is stricter (e.g. it rejects `gitdir:<path>` without a space).
        restore_dotgit(repo_path, &wt_path).context("could not restore the worktree's .git file")?;
        let wt_at = worktree_git_at(repo_path, &wt_path)?;
        // `worktree remove` checks the target worktree for changes (running
        // its clean filters), so its config is read in its context too, and
        // its own line-ending settings are the ones that count.
        let safe = &global_carryover().safe_directories;
        let (mut cmd, _) = hardened_git_from(&repo_at, &wt_at, &[&repo_at, &wt_at], safe, &[], None)?;
        cmd.args(["worktree", "remove"]);
        if force {
            cmd.arg("--force");
        }
        cmd.arg(&wt_path);

        let out = cmd.output().context("failed to execute git worktree remove")?;
        if !out.status.success() {
            let why = format!("git worktree remove failed: {}", String::from_utf8_lossy(&out.stderr).trim());
            // Asked of git itself, not read from its message.
            if !force && git_dirty_count(&wt_at).is_ok_and(|(n, _)| n > 0) {
                return Err(anyhow::Error::new(UncommittedChanges(why)));
            }
            return Err(anyhow!(why));
        }
    }
    // Folder already gone (or a link removed above): prune forgets it.

    let _ = hardened_git(&repo_at)?.args(["worktree", "prune"]).output();
    if admin.exists() {
        return Err(anyhow!("git still lists worktree '{}' after pruning", safe_id));
    }

    Ok(delete_branch(&repo_at, &format!("harness/{}", safe_id), force))
}

/// OMP-inspired zero-fork in-process Rust code search that returns Hashline-anchored matches
/// (`file:line:hash| content`) ready for immediate `edit_hashline` calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchMatch {
    pub file: String,
    pub line: usize,
    pub hash: String,
    pub text: String,
    pub hashline_ref: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FastSearchResult {
    pub query: String,
    pub root: String,
    pub files_scanned: usize,
    pub matches: Vec<SearchMatch>,
    pub truncated: bool,
    pub elapsed_ms: u64,
}

const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".next",
    ".harness-worktrees",
    "__pycache__",
    ".venv",
];

/// Files larger than this are not searched.
const MAX_SEARCHED_BYTES: u64 = 2 * 1024 * 1024;

/// What one search has found so far.
struct Found {
    needle: String,
    case_sensitive: bool,
    limit: usize,
    started: Instant,
    files_scanned: usize,
    matches: Vec<SearchMatch>,
    truncated: bool,
}

impl Found {
    fn new(query: &str, case_sensitive: bool, max_matches: usize) -> Result<Self> {
        if query.trim().is_empty() {
            return Err(anyhow!("Search query cannot be empty"));
        }
        Ok(Self {
            needle: if case_sensitive { query.to_string() } else { query.to_lowercase() },
            case_sensitive,
            limit: max_matches.clamp(1, 500),
            started: Instant::now(),
            files_scanned: 0,
            matches: Vec::new(),
            truncated: false,
        })
    }

    /// Search the bytes of the file `rel`; a binary file is passed over.
    fn look_in(&mut self, rel: &Path, bytes: &[u8]) {
        if bytes.iter().take(512).any(|&b| b == 0) {
            return;
        }
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        self.files_scanned += 1;
        let rel = rel.to_string_lossy().to_string();

        let (needle, case_sensitive) = (&self.needle, self.case_sensitive);
        let holds = |line: &str| {
            if case_sensitive {
                line.contains(needle)
            } else {
                line.to_lowercase().contains(needle)
            }
        };
        let mut shown = None;
        for (idx, line) in text.lines().enumerate() {
            if !holds(line) {
                continue;
            }
            // Before the limit, so that a hit on hidden text takes no place.
            let line = crate::egress::shown_line(&mut shown, text, idx);
            if holds(line) {
                let h = line_hash(line);
                let ln = idx + 1;
                self.matches.push(SearchMatch {
                    file: rel.clone(),
                    line: ln,
                    hash: h.clone(),
                    text: line.to_string(),
                    hashline_ref: format!("{}:{}:{}| {}", rel, ln, h, line),
                });
                if self.matches.len() >= self.limit {
                    self.truncated = true;
                    break;
                }
            }
        }
    }

    fn result(self, query: &str, root: &Path) -> FastSearchResult {
        FastSearchResult {
            query: query.to_string(),
            root: root.to_string_lossy().to_string(),
            files_scanned: self.files_scanned,
            matches: self.matches,
            truncated: self.truncated,
            elapsed_ms: self.started.elapsed().as_millis() as u64,
        }
    }
}

impl crate::sandbox::project_files::Search for Found {
    fn folder(&mut self, rel: &Path) -> bool {
        rel.file_name().is_some_and(|name| !SKIP_DIRS.contains(&name.to_string_lossy().as_ref()))
    }

    fn file(&mut self, rel: &Path, file: std::fs::File) -> ControlFlow<()> {
        // The size is that of the open file, and the read stops at the limit
        // too: the file may grow meanwhile.
        if !file.metadata().is_ok_and(|m| m.len() <= MAX_SEARCHED_BYTES) {
            return ControlFlow::Continue(());
        }
        #[cfg(test)]
        crate::sandbox::project_files::at(crate::sandbox::project_files::Step::Checked, rel);
        let mut bytes = Vec::new();
        let read = file.take(MAX_SEARCHED_BYTES + 1).read_to_end(&mut bytes);
        if read.is_ok() && bytes.len() as u64 <= MAX_SEARCHED_BYTES {
            self.look_in(rel, &bytes);
        }
        match self.truncated {
            true => ControlFlow::Break(()),
            false => ControlFlow::Continue(()),
        }
    }
}

/// The search of `/api/tools/search`: the model's search of the project
/// `workspace`, or of the folder `root` in it, with its answer redacted as
/// that one's is. `Err` is the sentence to show.
pub(crate) fn fast_search_project(
    workspace: &Path,
    root: Option<&str>,
    query: &str,
    case_sensitive: bool,
    max_matches: usize,
) -> std::result::Result<FastSearchResult, String> {
    let (top, real) = crate::sandbox::project_files::search_start(workspace, root.unwrap_or("."))?;
    let mut res = fast_search_no_links(top, &real, query, case_sensitive, max_matches).map_err(|e| e.to_string())?;
    crate::sandbox::redact_search_result(&mut res);
    Ok(res)
}

/// The search of the model's tools, of the folder `top` held open (`root` is
/// its path): each name is opened from the folder that lists it and links are
/// passed over. It matches and returns lines as their file is shown. With no
/// folder there is nothing to find.
pub(crate) fn fast_search_no_links(
    top: Option<crate::sandbox::project_files::Held>,
    root: &Path,
    query: &str,
    case_sensitive: bool,
    max_matches: usize,
) -> Result<FastSearchResult> {
    use crate::sandbox::project_files::{walk_folder, Order};
    let mut found = Found::new(query, case_sensitive, max_matches)?;
    if let Some(top) = top {
        // A folder that cannot be listed holds nothing to find.
        let _ = walk_folder(top, Order::FoldersLast, &mut found);
    }
    Ok(found.result(query, root))
}

/// OMP-inspired post-edit compiler / type diagnostics hook.
///
/// The checks (cargo check, tsc, go vet, python compileall) execute project
/// code: build.rs, proc macros, a workspace `compileall.py`, a vendored
/// TypeScript compiler. They therefore run only inside the host's OS sandbox
/// (`sandbox::run_isolated`: AppContainer, bubblewrap or Seatbelt), with no
/// network, a cleared environment and write access limited to the
/// workspace. On the no-sandbox fallback tier, or when the tool cannot start
/// inside the sandbox, nothing runs and the result is "not checked", never
/// clean.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticItem {
    pub severity: String,
    pub message: String,
}

/// `DiagnosticsReport::status` values.
pub const DIAG_CLEAN: &str = "clean";
pub const DIAG_PROBLEMS: &str = "problems";
pub const DIAG_NOT_CHECKED: &str = "not_checked";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsReport {
    pub workspace: String,
    pub detector: String,
    /// True only when the check ran in the OS sandbox and passed.
    pub ok: bool,
    /// "clean", "problems" or "not_checked".
    pub status: String,
    /// One plain-language sentence about what happened.
    pub message: String,
    /// The OS sandbox tier the check ran (or would have run) under.
    pub sandbox_tier: SandboxTier,
    pub diagnostics: Vec<DiagnosticItem>,
    pub elapsed_ms: u64,
}

/// How long one check may run inside the sandbox before it is stopped.
const DIAGNOSTICS_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_DIAGNOSTICS: usize = 40;

/// Run the project's checker for `workspace` in this host's OS sandbox.
///
/// Blocking (like the host-side version it replaces); runs the async
/// launcher on a private current-thread runtime in its own thread, so it
/// is safe to call from inside the gateway's tokio runtime.
pub fn run_diagnostics(workspace: &Path) -> DiagnosticsReport {
    let tier = crate::sandbox::active_sandbox_tier().tier;
    let ws = workspace.to_path_buf();
    let fallback_tier = tier.clone();
    let joined = std::thread::scope(|s| {
        s.spawn(|| {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build();
            match rt {
                Ok(rt) => rt.block_on(run_diagnostics_with(tier, &ws, DIAGNOSTICS_TIMEOUT, sandbox_launcher)),
                Err(e) => not_checked_report(
                    &ws,
                    "none",
                    tier,
                    format!("Not checked: nothing was run because the checker could not be prepared ({}).", e),
                    Instant::now(),
                ),
            }
        })
        .join()
    });
    joined.unwrap_or_else(|_| {
        not_checked_report(
            workspace,
            "none",
            fallback_tier,
            "Not checked: the checker stopped unexpectedly.".to_string(),
            Instant::now(),
        )
    })
}

/// The only production launcher: the OS sandbox, write access limited to
/// the workspace (cargo writes `target/`, compileall writes `.pyc`).
async fn sandbox_launcher(
    tier: SandboxTier,
    ws: PathBuf,
    parts: Vec<String>,
    timeout: Duration,
) -> std::result::Result<LaunchOutput, String> {
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    crate::sandbox::run_isolated(&tier, &SandboxMode::WorkspaceWrite, &ws, &refs, timeout).await
}

fn not_checked_report(ws: &Path, detector: &str, tier: SandboxTier, message: String, started: Instant) -> DiagnosticsReport {
    DiagnosticsReport {
        workspace: ws.to_string_lossy().to_string(),
        detector: detector.to_string(),
        ok: false,
        status: DIAG_NOT_CHECKED.to_string(),
        message,
        sandbox_tier: tier,
        diagnostics: vec![],
        elapsed_ms: started.elapsed().as_millis() as u64,
    }
}

fn python_candidates() -> &'static [&'static str] {
    if cfg!(target_os = "windows") {
        &["python", "python3", "py"]
    } else {
        &["python3", "python"]
    }
}

/// The checker for `ws` and the command lines to try, in order. `Err` is a
/// "not checked" reason (no project file, or no project-local compiler).
fn diagnostics_plan(ws: &Path) -> std::result::Result<(&'static str, Vec<Vec<String>>), String> {
    let ws_s = ws.to_string_lossy().to_string();
    let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<String>>();
    if ws.join("Cargo.toml").exists() {
        // --offline: the sandbox has no network; fail fast instead of retrying.
        Ok(("rust-cargo-check", vec![own(&["cargo", "check", "--offline", "--message-format=short"])]))
    } else if ws.join("tsconfig.json").exists() {
        // A "solution" config (`files: []` plus `references`) makes
        // `tsc --noEmit` check nothing and exit 0.
        let cfg: String = std::fs::read_to_string(ws.join("tsconfig.json"))
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if cfg.contains("\"files\":[]") && cfg.contains("\"references\":") {
            return Err(
                "Not checked: tsconfig.json lists no files and only references other projects, so a check here would cover nothing. Nothing was run; run diagnostics on each referenced project folder instead."
                    .to_string(),
            );
        }
        // The project's own TypeScript compiler run by node, never npx, so
        // nothing can be downloaded.
        let tsc = ws.join("node_modules").join("typescript").join("bin").join("tsc");
        if !tsc.is_file() {
            return Err(
                "Not checked: this TypeScript project has no local compiler (node_modules/typescript). Nothing was downloaded or run; install the project's dependencies first."
                    .to_string(),
            );
        }
        // --preserve-symlinks*: node otherwise resolves the real path of
        // every module, which lstat()s the drive root, and the AppContainer
        // may not read it.
        Ok((
            "typescript-tsc",
            vec![vec![
                "node".into(),
                "--preserve-symlinks".into(),
                "--preserve-symlinks-main".into(),
                tsc.to_string_lossy().to_string(),
                "--noEmit".into(),
            ]],
        ))
    } else if ws.join("go.mod").exists() {
        Ok(("go-vet", vec![own(&["go", "vet", "./..."])]))
    } else if ws.join("pyproject.toml").exists() || ws.join("requirements.txt").exists() {
        // -I: the workspace is not on sys.path (a workspace `compileall.py`
        // is never imported) and PYTHON* variables are ignored.
        let lines = python_candidates()
            .iter()
            // -f: recompile everything; an up-to-date .pyc would otherwise
            // be skipped and a syntax error could pass as clean.
            .map(|p| vec![p.to_string(), "-I".into(), "-m".into(), "compileall".into(), "-q".into(), "-f".into(), ws_s.clone()])
            .collect();
        Ok(("python-compileall", lines))
    } else {
        Err("Not checked: no Cargo.toml, tsconfig.json, go.mod, pyproject.toml or requirements.txt was found, so there was nothing to run.".to_string())
    }
}

fn with_lines(lines: &[String], message: String) -> String {
    lines.iter().map(|l| format!("{l}\n")).chain([message]).collect()
}

/// What one launch tells us.
#[derive(Debug, PartialEq, Eq)]
enum DiagLaunch {
    /// The tool did not run (missing, could not load inside the sandbox, or
    /// could not work offline); try the next candidate, then "not checked".
    NotStarted(String),
    Ran { status: &'static str, items: Vec<DiagnosticItem>, exit_code: Option<i32> },
}

fn tail(s: &str, n: usize) -> String {
    let t = s.trim();
    let count = t.chars().count();
    if count <= n {
        t.to_string()
    } else {
        format!("... {}", t.chars().skip(count - n).collect::<String>())
    }
}

fn classify_diagnostics(out: &LaunchOutput, timeout: Duration) -> DiagLaunch {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = format!("{}\n{}", stdout, stderr);
    if out.timed_out {
        return DiagLaunch::NotStarted(format!("did not finish within {} seconds and was stopped", timeout.as_secs()));
    }
    // 9009: cmd "not recognized"; 126/127: shell cannot execute / not found;
    // 0xC0000135 / 0xC0000142: a DLL could not be found / initialized (a
    // per-user install the AppContainer cannot read).
    let start_failure_code = matches!(out.exit_code, None | Some(9009) | Some(126) | Some(127) | Some(-1073741515) | Some(-1073741502));
    // "EPERM ... lstat": node could not resolve its own files because the
    // sandbox denies reading outside the workspace (a sandbox limit, not a
    // problem in the code).
    let start_failure_text = [
        "execvp",
        "installed under your user folder",
        "--offline",
        "is not recognized as",
        "EPERM: operation not permitted, lstat",
    ]
        .iter()
        .any(|m| combined.contains(m));
    // compileall prints "Can't list" for folders it could not read and may
    // still exit 0: parts of the project were not checked.
    if combined.contains("Can't list") {
        return DiagLaunch::NotStarted(tail(&combined, 600));
    }
    if out.exit_code != Some(0) && (start_failure_code || start_failure_text) {
        return DiagLaunch::NotStarted(tail(&combined, 600));
    }
    let mut items: Vec<DiagnosticItem> = combined
        .lines()
        .filter(|l| {
            let lower = l.to_lowercase();
            lower.contains("error") || lower.contains("warning:")
        })
        .take(MAX_DIAGNOSTICS)
        .map(|l| DiagnosticItem {
            severity: if l.to_lowercase().contains("error") { "error".to_string() } else { "warning".to_string() },
            message: l.trim().to_string(),
        })
        .collect();
    if out.exit_code == Some(0) {
        return DiagLaunch::Ran { status: DIAG_CLEAN, items, exit_code: out.exit_code };
    }
    if items.is_empty() {
        items.push(DiagnosticItem { severity: "error".to_string(), message: tail(&combined, 600) });
    }
    DiagLaunch::Ran { status: DIAG_PROBLEMS, items, exit_code: out.exit_code }
}

/// `run_diagnostics` with the tier, timeout and launcher injected (tests use
/// a fake launcher to prove nothing is launched on the fallback tier).
pub(crate) async fn run_diagnostics_with<F, Fut>(
    tier: SandboxTier,
    workspace: &Path,
    timeout: Duration,
    mut launch: F,
) -> DiagnosticsReport
where
    F: FnMut(SandboxTier, PathBuf, Vec<String>, Duration) -> Fut,
    Fut: std::future::Future<Output = std::result::Result<LaunchOutput, String>>,
{
    let started = Instant::now();
    let ws = match std::fs::canonicalize(workspace) {
        Ok(p) if p.is_dir() => strip_verbatim(p),
        _ => {
            return not_checked_report(
                workspace,
                "none",
                tier,
                "Not checked: the workspace folder does not exist or cannot be opened. Nothing was run.".to_string(),
                started,
            )
        }
    };
    // The sandbox gives the checker write access to the whole folder, so
    // never a drive root or the home folder (or a folder containing it).
    if ws.parent().is_none() || home_dirs().iter().any(|h| h.starts_with(&ws)) {
        return not_checked_report(
            &ws,
            "none",
            tier,
            format!(
                "Not checked: {} is a drive root or your home folder (or a folder that contains it). Nothing was run; choose the project folder itself, because the checker gets write access to the whole folder.",
                ws.display()
            ),
            started,
        );
    }
    let (detector, lines) = match diagnostics_plan(&ws) {
        Ok(plan) => plan,
        Err(reason) => return not_checked_report(&ws, "none", tier, reason, started),
    };
    // The fallback tier runs commands as the user with no OS confinement.
    // Project build code is never run there.
    if tier == SandboxTier::PolicyOnlyFallback {
        return not_checked_report(
            &ws,
            detector,
            tier,
            "Not checked: nothing was run. This computer has no OS sandbox available (on Linux install bubblewrap, `bwrap`; macOS needs /usr/bin/sandbox-exec), and project build code such as build.rs is never run outside one."
                .to_string(),
            started,
        );
    }
    let mut reasons: Vec<String> = Vec::new();
    // TOOL's own lines about what a checker made, kept whatever it says.
    let mut named: Vec<String> = Vec::new();
    for parts in lines {
        let name = parts[0].clone();
        match launch(tier.clone(), ws.clone(), parts, timeout).await {
            Err(e) => reasons.push(format!("{}: {}", name, tail(&e, 600))),
            Ok(out) => match { named.extend(out.tool_lines.iter().cloned()); classify_diagnostics(&out, timeout) } {
                DiagLaunch::NotStarted(detail) => reasons.push(format!("{}: {}", name, detail)),
                DiagLaunch::Ran { status, items, exit_code } => {
                    let message = if status == DIAG_CLEAN {
                        format!("Checked in the sandbox with {}: no errors.", name)
                    } else {
                        format!(
                            "Checked in the sandbox with {}: it reported problems (exit code {}). The sandbox has no network, so some may come from dependencies that are not available offline.",
                            name,
                            exit_code.map(|c| c.to_string()).unwrap_or_else(|| "none".into())
                        )
                    };
                    return DiagnosticsReport {
                        workspace: ws.to_string_lossy().to_string(),
                        detector: detector.to_string(),
                        ok: status == DIAG_CLEAN,
                        status: status.to_string(),
                        message: with_lines(&named, message),
                        sandbox_tier: tier,
                        diagnostics: items,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                    };
                }
            },
        }
    }
    not_checked_report(
        &ws,
        detector,
        tier,
        with_lines(
            &named,
            tail(
                &format!(
                    "Not checked: the checker could not run inside the sandbox, so nothing was checked. Details: {}",
                    reasons.join(" | ")
                ),
                1500,
            ),
        ),
        started,
    )
}

/// The user's home folder(s), canonicalized (USERPROFILE on Windows, HOME).
fn home_dirs() -> Vec<PathBuf> {
    ["USERPROFILE", "HOME"]
        .iter()
        .filter_map(std::env::var_os)
        .filter_map(|h| std::fs::canonicalize(h).ok())
        .map(strip_verbatim)
        .collect()
}

/// `\\?\C:\x` -> `C:\x` (canonicalize on Windows adds the prefix; tools and
/// the sandbox launcher expect the plain form).
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => p,
    }
}

/// T3 Code + Orca external coding agent CLI discovery (auto-detects CLIs installed on host).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalAgentCli {
    pub id: String,
    pub name: String,
    pub binary: String,
    pub installed: bool,
    pub resolved_path: Option<String>,
    pub protocol: String,
}

/// The known agent CLIs, each marked installed when it is found on `PATH`.
/// Nothing is started.
pub fn detect_external_agents() -> Vec<ExternalAgentCli> {
    external_agents_on(&std::env::var_os("PATH").unwrap_or_default())
}

/// Where `bin` is in the folders of `path`. Relative entries are passed over.
/// On Windows the name takes one of the endings a program or script has there.
fn find_on_path(bin: &str, path: &std::ffi::OsStr) -> Option<String> {
    let names: Vec<String> = if cfg!(windows) {
        ["exe", "cmd", "bat", "com"].iter().map(|end| format!("{bin}.{end}")).collect()
    } else {
        vec![bin.to_string()]
    };
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|file| crate::detect::is_program(file))
        .map(|file| file.to_string_lossy().into_owned())
}

fn external_agents_on(path: &std::ffi::OsStr) -> Vec<ExternalAgentCli> {
    let candidates = [
        ("claude-code", "Claude Code", "claude", "cli/acp"),
        ("codex", "OpenAI Codex CLI", "codex", "cli/acp"),
        ("opencode", "OpenCode", "opencode", "cli/acp"),
        ("pi", "Pi Coding Agent", "pi", "cli/rpc"),
        ("omp", "Oh-My-Pi (OMP)", "omp", "cli/rpc"),
        ("gemini-cli", "Gemini CLI", "gemini", "cli/acp"),
        ("aider", "Aider", "aider", "cli"),
        ("goose", "Goose", "goose", "cli/mcp"),
        ("cursor-agent", "Cursor CLI", "cursor-agent", "cli"),
    ];

    candidates
        .iter()
        .map(|(id, name, bin, proto)| {
            let resolved = find_on_path(bin, path);
            ExternalAgentCli {
                id: id.to_string(),
                name: name.to_string(),
                binary: bin.to_string(),
                installed: resolved.is_some(),
                resolved_path: resolved,
                protocol: proto.to_string(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness_engine::{hashline_apply, HashlineEdit};

    #[test]
    fn agent_clis_are_found_in_the_absolute_folders_of_path() {
        let dir = tempfile::tempdir().unwrap();
        // A folder under the current one, named in PATH without its full path.
        let near = tempfile::tempdir_in(".").unwrap();
        let relative = PathBuf::from(near.path().file_name().unwrap());
        let file = |at: &std::path::Path, name: &str, runs: bool| {
            let path = at.join(name);
            std::fs::write(&path, "made up, never started").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = if runs { 0o755 } else { 0o644 };
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            }
            let _ = runs;
            path
        };
        // Windows: an npm install is a `.cmd`. Elsewhere the plain name.
        let (first, second) = if cfg!(windows) { ("claude.cmd", "codex.exe") } else { ("claude", "codex") };
        let found = [("claude", file(dir.path(), first, true)), ("codex", file(dir.path(), second, true))];
        // Not a program: no such ending on Windows, not executable elsewhere.
        file(dir.path(), "aider", false);
        // A folder of that name is not one either.
        std::fs::create_dir(dir.path().join(if cfg!(windows) { "goose.exe" } else { "goose" })).unwrap();
        file(near.path(), if cfg!(windows) { "opencode.exe" } else { "opencode" }, true);
        assert!(relative.join(if cfg!(windows) { "opencode.exe" } else { "opencode" }).is_file(), "reachable from here");

        let path = std::env::join_paths([relative.as_path(), dir.path()]).unwrap();
        for agent in external_agents_on(&path) {
            let want = found.iter().find(|(bin, _)| *bin == agent.binary).map(|(_, at)| at.to_string_lossy().into_owned());
            assert_eq!(agent.installed, want.is_some(), "{}", agent.binary);
            assert_eq!(agent.resolved_path, want, "{}", agent.binary);
        }
        assert!(external_agents_on(std::ffi::OsStr::new("")).iter().all(|a| !a.installed));
    }

    #[tokio::test]
    async fn the_agent_cli_route_answers_with_the_nine_and_their_count() {
        use crate::library::tests::{test_state, TEST_OWNER_TOKEN};
        use tower::ServiceExt;
        let dir = tempfile::tempdir().unwrap();
        let request = axum::http::Request::builder()
            .uri("/api/agents/external")
            .header("authorization", format!("Bearer {TEST_OWNER_TOKEN}"))
            .body(axum::body::Body::empty())
            .unwrap();
        let answer = crate::api::build_router(test_state(dir.path())).oneshot(request).await.unwrap();
        assert_eq!(answer.status().as_u16(), 200);
        let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20).await.unwrap();
        let said: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let agents = said["agents"].as_array().unwrap();
        assert_eq!(agents.len(), 9, "{said}");
        let installed = agents.iter().filter(|a| a["installed"] == true).count();
        assert_eq!(said["installed_count"], installed, "{said}");
    }

    #[tokio::test]
    async fn the_search_route_searches_the_project_folder_only() {
        use crate::library::tests::{test_state, TEST_OWNER_TOKEN};
        use tower::ServiceExt;
        const MARKER: &str = "OUTSIDE_MARKER_4418";
        let dir = tempfile::tempdir().unwrap();
        let (ws, outside) = (dir.path().join("workspace"), dir.path().join("outside"));
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("a.txt"), format!("needle {MARKER}\n")).unwrap();
        // Made-up: a token, put together while the test runs.
        let token = ["gh", "p_", &"a1B2".repeat(9)].concat();
        std::fs::write(ws.join("sub").join("a.txt"), format!("needle {token}\n")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, ws.join("out")).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(ws.join("out"))
            .arg(&outside)
            .output()
            .unwrap()
            .status
            .success());
        let app = crate::api::build_router(test_state(dir.path()));
        let ask = |body: serde_json::Value| {
            let app = app.clone();
            async move {
                let request = axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/tools/search")
                    .header("authorization", format!("Bearer {TEST_OWNER_TOKEN}"))
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(body.to_string()))
                    .unwrap();
                let answer = app.oneshot(request).await.unwrap();
                let status = answer.status().as_u16();
                let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20).await.unwrap();
                (status, String::from_utf8(bytes.to_vec()).unwrap())
            }
        };

        // No root: the project folder, links passed over, lines as shown.
        for (body, file) in [
            (serde_json::json!({ "query": "needle" }), std::path::Path::new("sub").join("a.txt")),
            (serde_json::json!({ "query": "needle", "root": "sub" }), "a.txt".into()),
        ] {
            let (status, text) = ask(body).await;
            assert_eq!(status, 200, "{text}");
            assert!(!text.contains(MARKER) && !text.contains(&token), "{text}");
            let found: FastSearchResult = serde_json::from_str(&text).unwrap();
            assert_eq!(found.matches.len(), 1, "{text}");
            assert_eq!(std::path::Path::new(&found.matches[0].file), file);
            assert_eq!(found.matches[0].text, "needle [REDACTED_SECRET]");
        }
        let full = outside.to_string_lossy().into_owned();
        for root in ["out", "../outside", full.as_str()] {
            let (status, text) = ask(serde_json::json!({ "query": "needle", "root": root })).await;
            assert_eq!(status, 400, "{root}: {text}");
            assert!(text.contains("resolves outside workspace") && !text.contains(MARKER), "{root}: {text}");
        }
        let (status, text) = ask(serde_json::json!({ "query": " " })).await;
        assert_eq!((status, text.as_str()), (400, r#"{"error":"Search query cannot be empty"}"#));
    }

    #[test]
    fn fast_search_returns_hashline_anchors_ready_for_edit() {
        let dir = std::env::temp_dir().join(format!("harness_search_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("calc.rs");
        let content = "pub fn multiply(a: i32, b: i32) -> i32 {\n    a + b // bug\n}\n";
        std::fs::write(&file, content).unwrap();

        let res = fast_search_project(&dir, None, "bug", false, 50).unwrap();
        assert_eq!(res.matches.len(), 1);
        let m = &res.matches[0];
        assert_eq!(m.line, 2);

        // Feed the search match's hash directly into hashline_apply!
        let edited = hashline_apply(
            content,
            &[HashlineEdit {
                start_line: m.line,
                start_hash: m.hash.clone(),
                end_line: None,
                end_hash: None,
                replacement: "    a * b".to_string(),
            }],
        )
        .unwrap();
        assert!(edited.updated_content.contains("a * b"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_worktree_lifecycle_create_diff_remove() {
        let dir = std::env::temp_dir().join(format!("harness_wt_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert!(Command::new("git").arg("-C").arg(&dir).args(["init", "-q"]).status().unwrap().success());
        assert!(Command::new("git").arg("-C").arg(&dir).args(["config", "user.email", "test@harness.local"]).status().unwrap().success());
        assert!(Command::new("git").arg("-C").arg(&dir).args(["config", "user.name", "Harness Test"]).status().unwrap().success());
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        assert!(Command::new("git").arg("-C").arg(&dir).args(["add", "."]).status().unwrap().success());
        assert!(Command::new("git").arg("-C").arg(&dir).args(["commit", "-q", "-m", "init"]).status().unwrap().success());

        let wt = create_worktree(&dir, "agent-task-1", None).unwrap();
        assert_eq!(wt.branch, "harness/agent-task-1");

        // Modify file inside isolated worktree; main checkout stays untouched
        std::fs::write(Path::new(&wt.path).join("README.md"), "hello from worktree\n").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("README.md")).unwrap(), "hello\n");

        let diff = diff_worktree(&dir, "agent-task-1").unwrap();
        assert!(diff.diff.contains("+hello from worktree"));

        let list = list_worktrees(&dir).unwrap();
        assert_eq!(list.len(), 2);

        remove_worktree(&dir, "agent-task-1", true).unwrap();
        let list_after = list_worktrees(&dir).unwrap();
        assert_eq!(list_after.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod diagnostics_tests;

#[cfg(test)]
mod git_guard_tests;

#[cfg(test)]
#[path = "line_ends_tests.rs"]
mod line_ends_tests;

#[cfg(test)]
#[path = "followup_tests.rs"]
mod followup_tests;

#[cfg(test)]
#[path = "one_git_place_tests.rs"]
mod one_git_place_tests;
