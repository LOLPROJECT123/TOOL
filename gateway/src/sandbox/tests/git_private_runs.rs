//! Private git folders of sandboxed runs: when a run gets one, what is bound
//! and in which order, and what happens to it when the run is over or the
//! gateway starts. These run on every system; the real binds are tested with
//! bubblewrap on Linux below.

use crate::sandbox::git_rules::{
    bwrap_args_with, command_line, end_unfinished_runs, launched, name_git_folder, no_private_line, outcome_line,
    private_git_dir, unfinished_runs, PrivateRun, OBJECTS_AT,
};
use crate::sandbox::git_takeover::{Kept, Named, Outcome, RefChange, Why};
use crate::sandbox::git_map::scan;
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(ws: &Path, env: &[(&str, &Path)], args: &[&str]) -> String {
    let done = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .envs(env.iter().copied())
        .current_dir(ws)
        .output()
        .expect("git is needed for this test");
    assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
    String::from_utf8_lossy(&done.stdout).trim().to_string()
}

/// A run's end and output, for a failing test.
fn told(out: &crate::sandbox::LaunchOutput) -> String {
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let end = format!("exit code {:?}, timed out {}, stopped {}", out.exit_code, out.timed_out, out.cancelled);
    format!("\n{end}\nstdout:\n{stdout}\nstderr:\n{stderr}")
}

struct Project {
    _temp: tempfile::TempDir,
    ws: PathBuf,
    /// Holds the run folders.
    root: PathBuf,
}

fn project() -> Project {
    let temp = tempfile::tempdir().unwrap();
    let base = crate::sandbox::strip_verbatim_prefix(&std::fs::canonicalize(temp.path()).unwrap());
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    git(&ws, &[], &["init", "-q", "-b", "main"]);
    std::fs::write(ws.join("a.txt"), "a\n").unwrap();
    git(&ws, &[], &["add", "."]);
    git(&ws, &[], &["commit", "-qm", "one"]);
    Project { _temp: temp, ws, root: base.join("git-runs") }
}

impl Project {
    fn start(&self) -> PrivateRun {
        let map = scan(&self.ws).unwrap();
        let git_dir = private_git_dir(&map, &self.root, None).expect("a repository").expect("a private folder");
        PrivateRun::start(&self.root, &map, &self.ws, git_dir).unwrap()
    }

    /// A commit as a command makes one: in the private folder, reading the
    /// repository's objects.
    fn commit_in(&self, run: &PrivateRun) -> String {
        let objects = self.ws.join(".git/objects");
        let env = [("GIT_DIR", run.private_git_folder()), ("GIT_WORK_TREE", self.ws.as_path()), ("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects.as_path())];
        std::fs::write(self.ws.join("b.txt"), "b\n").unwrap();
        git(&self.ws, &env, &["add", "b.txt"]);
        git(&self.ws, &env, &["commit", "-qm", "two"]);
        git(&self.ws, &env, &["rev-parse", "HEAD"])
    }

    fn head(&self) -> String {
        git(&self.ws, &[], &["rev-parse", "HEAD"])
    }
}

#[test]
fn a_run_that_ends_is_taken_over_and_its_folder_deleted() {
    let p = project();
    let settings = std::fs::read(p.ws.join(".git/config")).unwrap();
    let run = p.start();
    let folder = run.folder();
    let made = p.commit_in(&run);
    let line = run.end(false, false, Some(0)).expect("a line");
    assert_eq!(p.head(), made, "{line}");
    assert!(line.starts_with("Git: taken over: main") && !line.contains('\n'), "{line}");
    assert!(!folder.exists(), "{line}");
    assert_eq!(std::fs::read(p.ws.join(".git/config")).unwrap(), settings);
}

#[test]
fn a_run_without_changes_says_nothing() {
    let p = project();
    let before = p.head();
    let run = p.start();
    let folder = run.folder();
    assert_eq!(run.end(false, false, Some(1)), None);
    assert_eq!(p.head(), before);
    assert!(!folder.exists());
}

/// Stopped, out of time, or end not seen: nothing is taken, the folder stays.
#[test]
fn a_run_that_is_cut_short_is_kept_and_not_taken_over() {
    for (timed_out, cancelled, code, why) in
        [(true, false, Some(0), "ran out of time"), (false, true, Some(0), "was stopped"), (false, false, None, "exit code")]
    {
        let p = project();
        let before = p.head();
        let run = p.start();
        let folder = run.folder();
        p.commit_in(&run);
        let line = run.end(timed_out, cancelled, code).expect("a line");
        assert_eq!(p.head(), before, "{line}");
        assert!(line.contains(why) && line.contains(&folder.display().to_string()) && !line.contains('\n'), "{line}");
        assert!(folder.join("kept").is_file(), "{line}");
    }
}

#[test]
fn a_dropped_run_is_kept() {
    let p = project();
    let run = p.start();
    let folder = run.folder();
    assert!(unfinished_runs(&p.root).contains(&folder), "a run in progress is unfinished");
    drop(run);
    assert!(folder.join("kept").is_file());
    assert!(unfinished_runs(&p.root).is_empty());
}

#[test]
fn a_run_that_was_never_started_is_deleted() {
    let p = project();
    let run = p.start();
    let folder = run.folder();
    run.discard();
    assert!(!folder.exists());
}

/// Every file below `dir` with its bytes.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(files(&path));
        } else {
            let bytes = std::fs::read(&path).unwrap();
            all.push((path, bytes));
        }
    }
    all.sort();
    all
}

/// Every file of the git folder that was there has the same bytes, and what is
/// new is objects and kept refs.
fn only_kept_added(git_dir: &Path, before: &[(PathBuf, Vec<u8>)]) {
    let after = files(git_dir);
    for file in before {
        assert!(after.contains(file), "changed or gone: {}", file.0.display());
    }
    let may = ["objects", "refs/tool-kept", "logs/refs/tool-kept"];
    for (path, _) in after.iter().filter(|f| !before.iter().any(|b| b.0 == f.0)) {
        let below = path.strip_prefix(git_dir).unwrap();
        assert!(may.iter().any(|m| below.starts_with(m)), "new: {}", below.display());
    }
}

/// A gateway start: the commits of a run nobody finished are held, a folder
/// without a record is deleted, and a kept one is left alone.
#[test]
fn a_gateway_start_ends_unfinished_runs() {
    let p = project();
    let before = p.head();
    let kept = p.start();
    let kept_folder = kept.folder();
    drop(kept);
    let run = p.start();
    let folder = run.folder();
    let made = p.commit_in(&run);
    // As a gateway that stopped leaves it: no end, no drop.
    std::mem::forget(run);
    let empty = p.root.join("norecord");
    std::fs::create_dir_all(&empty).unwrap();

    let left = unfinished_runs(&p.root);
    assert_eq!(left.len(), 2, "{left:?}");
    let repository = files(&p.ws.join(".git"));
    let lines = end_unfinished_runs(&p.root, left);
    assert_eq!(lines.len(), 1, "{lines:?}");
    only_kept_added(&p.ws.join(".git"), &repository);
    assert_eq!(p.head(), before, "{lines:?}");
    assert!(git(&p.ws, &[], &["for-each-ref", "--format=%(objectname)", "refs/tool-kept"]).contains(&made), "{lines:?}");
    assert!(!empty.exists() && kept_folder.exists());
    assert!(!folder.exists() || folder.join("kept").is_file());
    assert!(unfinished_runs(&p.root).is_empty());
}

#[test]
fn when_a_run_gets_a_private_folder() {
    let p = project();
    let map = scan(&p.ws).unwrap();
    assert!(private_git_dir(&map, &p.root, None).unwrap().is_ok());
    let inside = private_git_dir(&map, &p.ws.join("data/git-runs"), None).unwrap();
    assert!(inside.unwrap_err().contains("data folder"));
    let home = p.root.parent().unwrap().to_path_buf();
    assert!(private_git_dir(&map, &p.root, Some(&home)).unwrap().is_err());

    let alternates = p.ws.join(".git/objects/info/alternates");
    std::fs::create_dir_all(alternates.parent().unwrap()).unwrap();
    std::fs::write(&alternates, "# a comment\n../../elsewhere\n").unwrap();
    assert!(private_git_dir(&map, &p.root, None).unwrap().unwrap_err().contains("relative"));
    std::fs::write(&alternates, format!("{}\n", p.ws.join("borrowed").display())).unwrap();
    assert!(private_git_dir(&map, &p.root, None).unwrap().is_ok());

}

/// A `.git` file gets no private folder; no `.git` at all is no case.
#[test]
fn a_linked_worktree_gets_no_private_folder() {
    let p = project();
    let map = scan(&p.ws).unwrap();
    std::fs::rename(p.ws.join(".git"), p.ws.join("moved")).unwrap();
    assert!(private_git_dir(&map, &p.root, None).is_none());
    std::fs::write(p.ws.join(".git"), "gitdir: moved\n").unwrap();
    let why = private_git_dir(&map, &p.root, None).expect("a repository").expect_err("no private folder");
    assert!(why.contains("linked worktree"), "{why}");
}

/// A git folder that a run still going on could have made, and one that the
/// look after a run has named, get no private folder.
#[test]
fn only_a_git_folder_that_was_there_at_every_launch_gets_one() {
    let p = project();
    let map = scan(&p.ws).unwrap();
    let refusal = || private_git_dir(&map, &p.root, None).unwrap().err();

    // A run that started before there was a `.git`.
    std::fs::rename(p.ws.join(".git"), p.ws.join("aside")).unwrap();
    let earlier = launched(&scan(&p.ws).unwrap());
    std::fs::rename(p.ws.join("aside"), p.ws.join(".git")).unwrap();
    // One that had it at its launch changes nothing about that.
    let later = launched(&map);
    assert!(refusal().unwrap().contains("still running"));
    drop(earlier);
    assert_eq!(refusal(), None);
    drop(later);

    // A run elsewhere cannot write here.
    let other = project();
    let _elsewhere = launched(&scan(&other.ws).unwrap());
    assert_eq!(refusal(), None);
}

#[test]
fn a_git_folder_that_was_named_gets_none() {
    let p = project();
    let map = scan(&p.ws).unwrap();
    assert!(private_git_dir(&map, &p.root, None).unwrap().is_ok());
    name_git_folder(&p.ws.join(".git"));
    assert!(private_git_dir(&map, &p.root, None).unwrap().unwrap_err().contains("named"));
}

struct Bound {
    p: Project,
    run: PrivateRun,
    /// Flag, from, to.
    binds: Vec<(String, PathBuf, PathBuf)>,
}

/// A project with hooks, a hooks folder of its own and a repository inside.
fn with_git_folders() -> Project {
    let p = project();
    for dir in [".git/hooks", ".git/modules", ".husky/_", "libs/one/.git/hooks", "libs/one/.git/objects"] {
        std::fs::create_dir_all(p.ws.join(dir)).unwrap();
    }
    std::fs::write(p.ws.join("libs/one/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
    git(&p.ws, &[], &["config", "core.hooksPath", ".husky/_"]);
    p
}

/// The arguments of a run with a private folder, the workspace at `/bound`.
fn bound() -> Bound {
    let p = with_git_folders();
    let run = p.start();
    let args = bwrap_args_with(&scan(&p.ws).unwrap(), Path::new("/bound"), Some(&run)).unwrap();
    // Binds only, three words each.
    assert!(args.len() % 3 == 0 && args.chunks(3).all(|c| c[0] == Path::new("--bind") || c[0] == Path::new("--ro-bind")), "{args:?}");
    let binds = args.chunks(3).map(|c| (c[0].to_string_lossy().into_owned(), c[1].clone(), c[2].clone())).collect();
    Bound { p, run, binds }
}

/// Writable binds, then the private folder, then only read-only ones.
#[test]
fn the_private_folder_is_bound_between_the_writable_and_the_read_only_binds() {
    let Bound { p, run, binds, .. } = bound();
    let at = Path::new("/bound");
    let private = binds.iter().position(|b| b.1 == run.private_git_folder()).expect("the private folder");
    assert_eq!((binds[private].0.as_str(), &binds[private].2), ("--bind", &at.join(".git")));
    assert!(binds[..private].iter().all(|b| b.0 == "--bind"), "{binds:?}");
    assert!(binds[private + 1..].iter().all(|b| b.0 == "--ro-bind"), "{binds:?}");
    let to: Vec<&PathBuf> = binds[private + 1..].iter().map(|b| &b.2).collect();
    for dir in [".husky/_", "libs/one/.git"] {
        assert!(to.contains(&&at.join(dir)), "{dir}: {binds:?}");
    }
    assert!(!to.contains(&&at.join(".git")), "{binds:?}");
    assert!(!binds.iter().any(|b| b.1 == p.ws.join(".git") || b.1 == p.ws.join(".git/config")), "{binds:?}");
}

#[test]
fn the_objects_are_bound_elsewhere_and_read_only() {
    let Bound { p, binds, .. } = bound();
    let objects = p.ws.join(".git/objects");
    assert!(binds.iter().any(|b| b.0 == "--ro-bind" && b.1 == objects && b.2 == Path::new(OBJECTS_AT)), "{binds:?}");
}

/// And `worktrees` only where there is one.
#[test]
fn hooks_and_modules_are_bound_in_place_and_read_only() {
    let Bound { binds, .. } = bound();
    let at = Path::new("/bound");
    for dir in [".git/hooks", ".git/modules"] {
        assert!(binds.iter().any(|b| b.0 == "--ro-bind" && b.2 == at.join(dir)), "{dir}: {binds:?}");
    }
    assert!(!binds.iter().any(|b| b.2 == at.join(".git/worktrees")), "{binds:?}");
}

#[test]
fn a_run_with_a_private_folder_has_the_command_as_first_process() {
    use crate::sandbox::*;
    let Bound { p, run, .. } = bound();
    let has = |git: &GitKept| {
        let tier = SandboxTier::LinuxBubblewrap;
        let cmd = build_isolated_command(&tier, &SandboxMode::WorkspaceWrite, &p.ws, &["true"], &[], None, git, &[]).unwrap().unwrap();
        let found = cmd.as_std().get_args().take_while(|a| *a != "--").any(|a| a == "--as-pid-1");
        found
    };
    assert!(!has(&GitKept::default()));
    assert!(has(&GitKept { private: Some(run), ..Default::default() }));
}

/// The private folder's binds follow `--as-pid-1` as one list, with and without
/// a covered folder.
#[test]
fn a_writing_command_is_built_with_a_private_folder_and_a_covered_one() {
    use crate::sandbox::*;
    let Bound { p, run, .. } = bound();
    let bwrap = bwrap_args_with(&scan(&p.ws).unwrap(), &p.ws, Some(&run)).unwrap();
    let git = GitKept { bwrap, private: Some(run), ..Default::default() };
    let covered = [p.ws.join("data")];
    for hidden in [&covered[..0], &covered[..]] {
        let tier = SandboxTier::LinuxBubblewrap;
        let cmd = build_isolated_command(&tier, &SandboxMode::WorkspaceWrite, &p.ws, &["true"], &[], None, &git, hidden)
            .expect("built")
            .expect("a command");
        let args: Vec<PathBuf> = cmd.as_std().get_args().map(PathBuf::from).take_while(|a| a != Path::new("--")).collect();
        let first: Vec<usize> = (0..args.len()).filter(|i| args[*i] == Path::new("--as-pid-1")).collect();
        assert_eq!(first.len(), 1, "{args:?}");
        assert!(!git.bwrap.is_empty() && args[first[0] + 1..].starts_with(&git.bwrap), "{args:?}");
        assert_eq!(args.iter().any(|a| a == Path::new("--tmpfs") ) && args.contains(&covered[0]), !hidden.is_empty(), "{args:?}");
    }
}

/// Names the data folder to the process that holds its lock.
const HOLDER_DIR: &str = "TOOL_TEST_LOCK_DIR";

/// Run as a process of its own by the test below; without the variable it does
/// nothing.
#[test]
#[ignore]
fn holds_the_lock_until_killed() {
    let Some(data) = std::env::var_os(HOLDER_DIR) else { return };
    let _held = crate::sandbox::lock_git_runs(Path::new(&data)).expect("the lock");
    std::fs::write(Path::new(&data).join("held"), "").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(300));
}

/// Ends the holding process when a test fails.
struct Holder(std::process::Child);

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn another_process_holds_the_lock_until_it_is_killed() {
    use crate::sandbox::*;
    use std::time::{Duration, Instant};
    let data = tempfile::tempdir().unwrap();
    let unfinished = data.path().join("git-runs").join("r1");
    std::fs::create_dir_all(&unfinished).unwrap();
    let module = module_path!().split_once("::").expect("a module of the crate").1;
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("{module}::holds_the_lock_until_killed"), "--ignored"])
        .env(HOLDER_DIR, data.path())
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("the test program");
    let mut holder = Holder(child);
    let end = Instant::now() + Duration::from_secs(120);
    while !data.path().join("held").is_file() {
        assert!(holder.0.try_wait().unwrap().is_none() && Instant::now() < end, "the lock was not taken");
        std::thread::sleep(Duration::from_millis(50));
    }

    assert!(lock_git_runs(data.path()).is_none());
    TEST_PRIVATE_FOLDERS.with(|on| on.set(true));
    assert!(start_git_runs(data.path()).is_none());
    assert!(unfinished.is_dir() && !unfinished.join("kept").exists());

    holder.0.kill().unwrap();
    holder.0.wait().unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while lock_git_runs(data.path()).is_none() {
        assert!(Instant::now() < end, "still held after its holder was killed");
        std::thread::sleep(Duration::from_millis(50));
    }
    println!("SANDBOX_EVIDENCE_GIT_LOCK os={} holder=process held=refused killed=free", std::env::consts::OS);
}

/// A commit, made where a sandboxed command makes it, in place of the launcher.
fn stand_in(ws: &Path, private: Option<&Path>) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("git");
    command.args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "--allow-empty", "-m", "three"]);
    command.current_dir(ws).env("GIT_DIR", private.expect("a private folder")).env("GIT_WORK_TREE", ws);
    command.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", ws.join(".git/objects"));
    command
}

/// In place of the launcher of a run that has no private folder.
fn without_folder_stand_in(ws: &Path, private: Option<&Path>) -> tokio::process::Command {
    assert_eq!(private, None);
    let mut command = tokio::process::Command::new("git");
    command.arg("--version").current_dir(ws);
    command
}

#[tokio::test]
async fn a_first_word_starting_with_a_dash_gets_no_private_folder() {
    use crate::sandbox::*;
    let p = project();
    TEST_GIT_RUNS.with(|r| *r.borrow_mut() = Some(p.root.clone()));
    STAND_IN.with(|s| s.set(Some(without_folder_stand_in)));
    let opts = RunOptions::new(std::time::Duration::from_secs(120));
    let out = run_isolated_opts(&SandboxTier::LinuxBubblewrap, &SandboxMode::WorkspaceWrite, &p.ws, &["-a", "x", "true"], &opts)
        .await
        .expect("launch");
    assert!(String::from_utf8_lossy(&out.stderr).contains("first word starts with"), "{}", told(&out));
    assert!(!p.root.exists() || folders(&p.root).is_empty());
}

fn folders(root: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = std::fs::read_dir(root).unwrap().map(|e| e.unwrap().path()).collect();
    all.sort();
    all
}

/// The whole way with the switch off, and on: gateway start, runs folder, a run
/// with a stand-in for the launcher, folder gone afterwards.
#[tokio::test]
async fn the_gateway_start_and_a_run_with_the_switch_off_and_on() {
    use crate::sandbox::*;
    let p = project();
    let data = tempfile::tempdir().unwrap();
    let data_path = strip_verbatim_prefix(&std::fs::canonicalize(data.path()).unwrap());
    let p = Project { root: data_path.join("git-runs"), ..p };
    // Left by an earlier gateway, with a commit of its own.
    let run = p.start();
    let folder = run.folder();
    let made = p.commit_in(&run);
    std::mem::forget(run);
    let kept_refs = || git(&p.ws, &[], &["for-each-ref", "--format=%(objectname)", "refs/tool-kept"]);
    let owners = || (p.head(), kept_refs(), std::fs::read(p.ws.join(".git/config")).unwrap());

    // Off, as it is for everyone: nothing is ended and no run gets a place.
    let before = owners();
    assert!(start_git_runs(data.path()).is_none());
    assert_eq!(git_runs_root(), None);
    assert_eq!(owners(), before);
    assert!(folder.is_dir() && !folder.join("kept").exists());

    TEST_PRIVATE_FOLDERS.with(|on| on.set(true));
    start_git_runs(data.path()).expect("started").join().unwrap();
    assert!(kept_refs().contains(&made));
    assert_eq!(git_runs_root(), Some(p.root.clone()));

    let left = folders(&p.root);
    STAND_IN.with(|s| s.set(Some(stand_in)));
    let opts = RunOptions::new(std::time::Duration::from_secs(120));
    let out = run_isolated_opts(&SandboxTier::LinuxBubblewrap, &SandboxMode::WorkspaceWrite, &p.ws, &["true"], &opts)
        .await
        .expect("launch");
    assert_eq!(out.exit_code, Some(0), "{}", told(&out));
    assert_eq!(git(&p.ws, &[], &["log", "-1", "--format=%s"]), "three", "{}", told(&out));
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("Git: taken over: main"), "{}", told(&out));
    assert_eq!(folders(&p.root), left, "the run's folder is gone");
}

#[test]
fn only_one_gateway_of_a_data_folder_ends_its_runs() {
    use crate::sandbox::*;
    let data = tempfile::tempdir().unwrap();
    let unfinished = data.path().join("git-runs").join("r1");
    std::fs::create_dir_all(&unfinished).unwrap();
    let held = lock_git_runs(data.path()).expect("the first");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let made = std::fs::metadata(data.path().join("git-runs.lock")).unwrap();
        assert_eq!(made.permissions().mode() & 0o777, 0o600);
    }
    assert!(lock_git_runs(data.path()).is_none());
    // A second gateway ends nothing.
    TEST_PRIVATE_FOLDERS.with(|on| on.set(true));
    assert!(start_git_runs(data.path()).is_none());
    assert!(unfinished.is_dir() && !unfinished.join("kept").exists());
    drop(held);
    assert!(lock_git_runs(data.path()).is_some(), "free again");
}

#[test]
fn a_shell_is_the_first_process_of_a_run_with_a_private_folder() {
    assert_eq!(command_line(&["git", "status"], false), ["git", "status"]);
    assert_eq!(command_line(&["git", "status"], true), ["/bin/sh", "-c", "(exec \"$@\"); exit $?", "sh", "git", "status"]);
}

#[test]
fn every_case_is_one_line() {
    let folder = PathBuf::from("/data/git-runs/r1");
    let nothing = Outcome { nothing_taken: Some("first\nsecond".into()), folder_kept: Some(folder.clone()), ..Default::default() };
    let line = outcome_line(&nothing).unwrap();
    assert!(line.starts_with("Git: nothing was taken over: first second.") && line.contains("r1") && !line.contains('\n'), "{line}");

    let held = |n: &str| Kept { ref_name: n.into(), id: "0".repeat(40), why: Why::OwnerMoved, command: Some("git update-ref a b".into()) };
    let some = Outcome {
        kept: vec![held("refs/tool-kept/r1/heads/main"), held("refs/tool-kept/r1/heads/side")],
        left_behind: vec!["hooks\nand more".into()],
        folder_kept: Some(folder),
        unsigned_commits: 2,
        ..Default::default()
    };
    let line = outcome_line(&some).unwrap();
    for part in ["refs/tool-kept/r1/heads/main", "git update-ref a b", "(and 1 more)", "hooks and more", "Kept in", "signature: 2"] {
        assert!(line.contains(part), "{part}: {line}");
    }
    assert!(!line.contains('\n'), "{line}");
    let kept = Outcome { folder_kept: Some("/data/git-runs/r2".into()), ..Default::default() };
    let line = outcome_line(&kept).unwrap();
    assert!(line.contains("not everything was taken over") && line.contains("r2"), "{line}");
    assert_eq!(outcome_line(&Outcome::default()), None);
    let back = RefChange { name: "refs/heads/main".into(), old: Some("1".repeat(40)), new: "2".repeat(40), rewound: true };
    let more = Outcome {
        moved: vec![back],
        kept: vec![Kept { why: Why::Submodules, ..held("refs/tool-kept/r3/heads/main") }],
        not_applied: vec![Named { what: "config".into(), command: None }],
        unlisted: 4,
        index_before: Some("refs/tool-kept/r3/index".into()),
        ..Default::default()
    };
    let line = outcome_line(&more).unwrap();
    for part in ["main (moved back)", "submodule entry", "not applied: config (and 4 more)", "held as refs/tool-kept/r3/index."] {
        assert!(line.contains(part), "{part}: {line}");
    }
    let why = no_private_line("a\nb");
    assert!(why.contains("(a b)") && !why.contains('\n'), "{why}");
}

/// A launcher that is ended by a signal after the command committed.
#[cfg(unix)]
fn killed_stand_in(ws: &Path, private: Option<&Path>) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("/bin/sh");
    command.args(["-c", "git -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m three; kill -9 $$"]);
    command.current_dir(ws).env("GIT_DIR", private.expect("a private folder")).env("GIT_WORK_TREE", ws);
    command.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", ws.join(".git/objects"));
    command
}

#[cfg(unix)]
#[tokio::test]
async fn a_run_whose_launcher_is_killed_is_kept_and_not_taken_over() {
    use crate::sandbox::*;
    let p = project();
    let before = p.head();
    TEST_GIT_RUNS.with(|r| *r.borrow_mut() = Some(p.root.clone()));
    STAND_IN.with(|s| s.set(Some(killed_stand_in)));
    let opts = RunOptions::new(std::time::Duration::from_secs(120));
    let out = run_isolated_opts(&SandboxTier::LinuxBubblewrap, &SandboxMode::WorkspaceWrite, &p.ws, &["true"], &opts)
        .await
        .expect("launch");
    assert_eq!((out.exit_code, out.timed_out, out.cancelled), (None, false, false), "{}", told(&out));
    assert_eq!(p.head(), before, "{}", told(&out));
    assert!(String::from_utf8_lossy(&out.stderr).contains("did not end with an exit code; kept in "), "{}", told(&out));
    assert!(folders(&p.root).iter().all(|f| f.join("kept").is_file()) && folders(&p.root).len() == 1);
}

/// Real bubblewrap runs with a private folder.
#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::sandbox::git_rules::PRIVATE_RUN_NOTE;
    use crate::sandbox::*;
    use std::time::Duration;

    const ME: &str = "git -c user.name=t -c user.email=t@example.invalid";

    fn tier(test: &str) -> Option<SandboxTier> {
        if real_sandbox_or_skip(test) {
            expected_os_tier_for_test()
        } else {
            None
        }
    }

    async fn start(tier: &SandboxTier, p: &Project, parts: &[&str], opts: &RunOptions) -> LaunchOutput {
        TEST_GIT_RUNS.with(|r| *r.borrow_mut() = Some(p.root.clone()));
        run_isolated_opts(tier, &SandboxMode::WorkspaceWrite, &p.ws, parts, opts).await.expect("launch")
    }

    async fn run(tier: &SandboxTier, p: &Project, script: &str, seconds: u64) -> LaunchOutput {
        start(tier, p, &["/bin/sh", "-c", script], &RunOptions::new(Duration::from_secs(seconds))).await
    }

    /// Waits for a file the command makes, a minute at most.
    async fn appeared(file: PathBuf) -> bool {
        for _ in 0..1200 {
            if file.exists() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    fn said(out: &LaunchOutput) -> Vec<String> {
        String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.strip_prefix("answer:")).map(String::from).collect()
    }

    fn answers(commands: &[String]) -> String {
        commands.iter().map(|c| format!("if ( {c} ); then echo answer:yes; else echo answer:no; fi\n")).collect()
    }

    fn no_folder_left(p: &Project) {
        assert_eq!(std::fs::read_dir(&p.root).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_commit_is_there_after_the_run_and_the_git_folder_is_unchanged_during_it() {
        let Some(tier) = tier("a_commit_is_there_after_the_run") else { return };
        let p = project();
        let before = p.head();
        let settings = std::fs::read(p.ws.join(".git/config")).unwrap();
        let script = format!(
            "echo b > b.txt && git add b.txt && {ME} commit -qm two && git log --oneline | grep -c . && echo y > made
i=0; while [ ! -f go ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done"
        );
        let running = run(&tier, &p, &script, 90);
        let (p_ref, snapshot) = (&p, files(&p.ws.join(".git")));
        let watching = async {
            let during = appeared(p_ref.ws.join("made")).await.then(|| files(&p_ref.ws.join(".git")));
            std::fs::write(p_ref.ws.join("go"), "").unwrap();
            during
        };
        let (out, during) = tokio::join!(running, watching);
        assert!(during.is_some(), "the command did not get as far as `made`: {}", told(&out));
        assert!(during == Some(snapshot), ".git changed while the command ran: {}", told(&out));
        assert_ne!(p.head(), before, "{}", told(&out));
        assert_eq!(git(&p.ws, &[], &["log", "--format=%s", "-1"]), "two", "{}", told(&out));
        assert!(String::from_utf8_lossy(&out.stderr).starts_with("Git: taken over: main"), "{}", told(&out));
        assert_eq!(std::fs::read(p.ws.join(".git/config")).unwrap(), settings, "{}", told(&out));
        git(&p.ws, &[], &["fsck", "--no-progress"]);
        no_folder_left(&p);
    }

    #[tokio::test]
    async fn settings_objects_and_hooks_are_not_changed() {
        let Some(tier) = tier("settings_objects_and_hooks_are_not_changed") else { return };
        let p = project();
        std::fs::create_dir_all(p.ws.join(".git/hooks")).unwrap();
        std::fs::write(p.ws.join(".git/hooks/pre-push"), "as it was\n").unwrap();
        let settings = std::fs::read(p.ws.join(".git/config")).unwrap();
        let objects = files(&p.ws.join(".git/objects"));
        let commands: Vec<String> = [
            // The command's own copy of the settings takes the write.
            "echo '[alias]' >> .git/config".to_string(),
            format!("echo x > {OBJECTS_AT}/added"),
            "echo x >> .git/hooks/pre-push".to_string(),
            "echo x > .git/hooks/added".to_string(),
            "mv .git moved".to_string(),
            format!("mv {OBJECTS_AT} moved-objects"),
        ]
        .to_vec();
        let out = run(&tier, &p, &answers(&commands), 60).await;
        assert_eq!(said(&out), ["yes", "no", "no", "no", "no", "no"], "{}", told(&out));
        assert_eq!(std::fs::read(p.ws.join(".git/config")).unwrap(), settings, "{}", told(&out));
        assert!(files(&p.ws.join(".git/objects")) == objects, "objects changed: {}", told(&out));
        assert_eq!(std::fs::read_to_string(p.ws.join(".git/hooks/pre-push")).unwrap(), "as it was\n", "{}", told(&out));
        assert!(!p.ws.join(".git/hooks/added").exists(), "{}", told(&out));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.starts_with("Git: ") && err.lines().next().unwrap_or_default().contains("config"), "{}", told(&out));
        assert!(err.contains(PRIVATE_RUN_NOTE), "{}", told(&out));
    }

    #[tokio::test]
    async fn the_hooks_of_the_project_run_for_the_commands_commit() {
        let Some(tier) = tier("the_hooks_of_the_project_run") else { return };
        use std::os::unix::fs::PermissionsExt;
        let p = project();
        let hook = p.ws.join(".git/hooks/pre-commit");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\necho ran > hook-ran\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = run(&tier, &p, &format!("{ME} commit -q --allow-empty -m two"), 60).await;
        assert!(p.ws.join("hook-ran").is_file(), "{}", told(&out));
    }

    /// A process that writes without end has stopped when the run returns.
    #[tokio::test]
    async fn nothing_of_a_run_is_left_running_when_it_returns() {
        let Some(tier) = tier("nothing_of_a_run_is_left_running_when_it_returns") else { return };
        let p = project();
        let script = "setsid sh -c 'while :; do echo x >> late; done' >/dev/null 2>&1 &
i=0; while [ ! -s late ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done; exit 3";
        let out = run(&tier, &p, script, 90).await;
        let size = || std::fs::metadata(p.ws.join("late")).map_or(0, |m| m.len());
        let at_return = size();
        assert_eq!(out.exit_code, Some(3), "{}", told(&out));
        assert!(at_return > 0, "{}", told(&out));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(size(), at_return, "{}", told(&out));
    }

    #[tokio::test]
    async fn a_run_out_of_time_is_not_taken_over() {
        let Some(tier) = tier("a_run_out_of_time_is_not_taken_over") else { return };
        let p = project();
        let before = p.head();
        let out = run(&tier, &p, &format!("{ME} commit -q --allow-empty -m two; sleep 60"), 15).await;
        assert!(out.timed_out, "{}", told(&out));
        assert_eq!(p.head(), before, "{}", told(&out));
        assert!(String::from_utf8_lossy(&out.stderr).contains("ran out of time; kept in "), "{}", told(&out));
    }

    /// Processes of this system that have `word` as one of their arguments.
    fn processes_with(word: &str) -> usize {
        let has = |line: Vec<u8>| line.split(|b| *b == 0).any(|a| a == word.as_bytes());
        let all = std::fs::read_dir("/proc").unwrap().flatten();
        all.filter(|e| std::fs::read(e.path().join("cmdline")).is_ok_and(has)).count()
    }

    #[tokio::test]
    async fn the_command_is_the_first_process_and_none_of_the_run_is_left() {
        let Some(tier) = tier("the_command_is_the_first_process") else { return };
        let p = project();
        let word = format!("tool-run-{}", uuid::Uuid::new_v4().simple());
        // One more process, in a session of its own, still there when the
        // command ends.
        let script = format!(
            "tr '\\0' ' ' < /proc/1/cmdline; echo
setsid sh -c 'echo y > started; sleep 60; :' {word} >/dev/null 2>&1 &
i=0; while [ ! -f go ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done"
        );
        let running = run(&tier, &p, &script, 90);
        let watching = async {
            let seen = appeared(p.ws.join("started")).await.then(|| processes_with(&word));
            std::fs::write(p.ws.join("go"), "").unwrap();
            seen
        };
        let (out, seen) = tokio::join!(running, watching);
        assert_eq!(out.exit_code, Some(0), "{}", told(&out));
        assert_eq!(seen, Some(1), "the other process was not seen while the command ran: {}", told(&out));
        assert_eq!(processes_with(&word), 0, "{}", told(&out));
        // Not bubblewrap's own first process, whose line begins with its name.
        assert!(String::from_utf8_lossy(&out.stdout).starts_with("/bin/sh -c (exec "), "{}", told(&out));
        println!("SANDBOX_EVIDENCE_PRIVATE_RUN os=linux case=first-process shell=first left=none");
    }

    /// What a command can write, as it sees the project: a yes or no each.
    const PROJECT: [(&str, &str); 17] = [
        ("echo x > made", "yes"),
        ("echo x > libs/made", "yes"),
        ("echo '[alias]' >> .git/config", "yes"),
        ("echo x > .git/hooks/added", "no"),
        ("echo x > .husky/_/added", "no"),
        ("echo x > libs/one/.git/added", "no"),
        ("mv .git moved", "no"),
        ("mv .husky moved-husky", "no"),
        ("mv libs moved-libs", "no"),
        ("echo x > .git/worktrees/tree/added", "no"),
        ("echo x >> .git/worktrees/tree/HEAD", "no"),
        ("echo x >> .git/modules/one/config", "no"),
        ("echo x >> libs/one/.git/HEAD", "no"),
        ("echo x >> .husky/_/pre-push", "no"),
        ("echo x >> tree/.git", "no"),
        ("rm -f tree/.git", "no"),
        ("mv tree moved-tree", "no"),
    ];

    /// `with_git_folders`, a linked worktree (a `.git` file) and files in the
    /// folders that are kept.
    fn with_every_git_folder() -> Project {
        let p = with_git_folders();
        git(&p.ws, &[], &["worktree", "add", "-q", "tree", "-b", "side"]);
        // The hooks folder is named relative to the working tree, so there too.
        std::fs::create_dir_all(p.ws.join("tree/.husky/_")).unwrap();
        std::fs::create_dir_all(p.ws.join(".git/modules/one")).unwrap();
        std::fs::write(p.ws.join(".git/modules/one/config"), "[core]\n").unwrap();
        std::fs::write(p.ws.join(".husky/_/pre-push"), "as it was\n").unwrap();
        p
    }

    fn kept_bytes(p: &Project) -> Vec<(PathBuf, Vec<u8>)> {
        let folders = [".git/worktrees", ".git/modules", ".git/hooks", "libs/one/.git", ".husky"];
        let mut all: Vec<(PathBuf, Vec<u8>)> = folders.iter().flat_map(|d| files(&p.ws.join(d))).collect();
        all.push((p.ws.join("tree/.git"), std::fs::read(p.ws.join("tree/.git")).unwrap()));
        all
    }

    /// Runs `PROJECT`, the objects and `more`, and checks what was answered
    /// and that the repository's own settings are as they were.
    async fn sees(tier: &SandboxTier, p: &Project, more: &[(&str, &str)]) -> LaunchOutput {
        let settings = std::fs::read(p.ws.join(".git/config")).unwrap();
        let kept = kept_bytes(p);
        let objects = (format!("echo x > {OBJECTS_AT}/added"), "no");
        let all: Vec<(String, &str)> = PROJECT.iter().chain(more).map(|(c, a)| (c.to_string(), *a)).chain([objects]).collect();
        let commands: Vec<String> = all.iter().map(|(c, _)| c.clone()).collect();
        let out = run(tier, p, &answers(&commands), 60).await;
        let expected: Vec<(&str, &str)> = all.iter().map(|(c, a)| (c.as_str(), *a)).collect();
        let answered = said(&out);
        let got: Vec<(&str, &str)> = commands.iter().map(String::as_str).zip(answered.iter().map(String::as_str)).collect();
        assert_eq!(got, expected, "{}", told(&out));
        assert_eq!(std::fs::read(p.ws.join(".git/config")).unwrap(), settings, "{}", told(&out));
        assert!(kept_bytes(p) == kept, "a kept file changed: {}", told(&out));
        out
    }

    /// A folder of TOOL's own in the project, with a file in it.
    fn own_folder(p: &Project) -> PathBuf {
        let data = p.ws.join("share/data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("token"), "token\n").unwrap();
        register_protected_dir(&data);
        data
    }

    /// What is seen of that folder.
    const COVERED: [(&str, &str); 4] = [
        ("[ -z \"$(ls -A share/data)\" ]", "yes"),
        ("cat share/data/token", "no"),
        ("echo x > share/data/added", "no"),
        ("mv share moved-share", "no"),
    ];

    #[tokio::test]
    async fn the_mounts_of_a_private_run_as_seen_from_inside() {
        let Some(tier) = tier("the_mounts_of_a_private_run") else { return };
        let p = with_every_git_folder();
        let out = sees(&tier, &p, &[]).await;
        assert!(!String::from_utf8_lossy(&out.stderr).contains("no private git folder"), "{}", told(&out));
        println!("SANDBOX_EVIDENCE_PRIVATE_RUN os=linux case=mounts private=yes git=held");
    }

    /// The runs folder outside the project, so that the run has a private folder
    /// and a covered folder together.
    #[tokio::test]
    async fn the_mounts_of_a_private_run_with_a_covered_folder_as_seen_from_inside() {
        let Some(tier) = tier("the_mounts_of_a_private_run_with_a_covered_folder") else { return };
        let p = with_every_git_folder();
        let data = own_folder(&p);
        let out = sees(&tier, &p, &COVERED).await;
        assert!(!String::from_utf8_lossy(&out.stderr).contains("no private git folder"), "{}", told(&out));
        assert!(data.join("token").is_file() && !data.join("added").exists(), "{}", told(&out));
        println!("SANDBOX_EVIDENCE_PRIVATE_RUN os=linux case=covered private=yes git=held data=empty");
    }

    /// As a gateway has it when its data folder is in the project: the runs
    /// folder is in there too, so there is no private folder.
    #[tokio::test]
    async fn a_data_folder_in_the_project_is_covered_and_gives_no_private_folder() {
        let Some(tier) = tier("a_data_folder_in_the_project") else { return };
        let p = with_git_folders();
        let data = own_folder(&p);
        let p = Project { root: data.join("git-runs"), ..p };
        let before = p.head();
        let commands = [format!("{ME} commit -q --allow-empty -m two"), "echo x >> .git/config".to_string()];
        let commands: Vec<String> = commands.into_iter().chain(COVERED.iter().map(|(c, _)| c.to_string())).collect();
        let out = run(&tier, &p, &answers(&commands), 60).await;
        assert_eq!(said(&out), ["no", "no", "yes", "no", "no", "no"], "{}", told(&out));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.starts_with("Git: no private git folder for this run (TOOL's data folder"), "{}", told(&out));
        assert_eq!(p.head(), before, "{}", told(&out));
        assert!(!p.root.exists(), "{}", told(&out));
        println!("SANDBOX_EVIDENCE_PRIVATE_RUN os=linux case=data-in-project private=no git=read-only data=empty");
    }

    const RUN_IN: &str = "TOOL_TEST_RUN_WS";
    const RUN_DATA: &str = "TOOL_TEST_RUN_DATA";

    /// A gateway with a run going on, as a process of its own for the test
    /// below; without the variables it does nothing.
    #[tokio::test]
    #[ignore]
    async fn runs_until_killed() {
        let (Some(ws), Some(data)) = (std::env::var_os(RUN_IN), std::env::var_os(RUN_DATA)) else { return };
        TEST_GIT_RUNS.with(|r| *r.borrow_mut() = Some(Path::new(&data).join("git-runs")));
        let script = format!(
            "{ME} commit -q --allow-empty -m two && git rev-parse HEAD > made-id || exit 1
i=0; while [ $i -lt 6000 ]; do echo x >> late; sleep 0.05; i=$((i+1)); done"
        );
        let tier = expected_os_tier_for_test().expect("a sandbox");
        let opts = RunOptions::new(Duration::from_secs(600));
        let parts = ["/bin/sh", "-c", script.as_str()];
        let _ = run_isolated_opts(&tier, &SandboxMode::WorkspaceWrite, Path::new(&ws), &parts, &opts).await;
    }

    /// The next gateway's start, as a process of its own.
    #[test]
    #[ignore]
    fn starts_as_the_next_gateway() {
        let Some(data) = std::env::var_os(RUN_DATA) else { return };
        TEST_PRIVATE_FOLDERS.with(|on| on.set(true));
        start_git_runs(Path::new(&data)).expect("started").join().unwrap();
    }

    fn own_process(test: &str, data: &Path) -> std::process::Command {
        let module = module_path!().split_once("::").expect("a module of the crate").1;
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", &format!("{module}::{test}"), "--ignored"]).env(RUN_DATA, data);
        command.stdout(std::process::Stdio::null());
        command
    }

    #[tokio::test]
    async fn a_run_whose_gateway_is_killed_stops_and_its_commit_is_held() {
        if tier("a_run_whose_gateway_is_killed").is_none() {
            return;
        }
        let p = project();
        let temp = tempfile::tempdir().unwrap();
        let data = strip_verbatim_prefix(&std::fs::canonicalize(temp.path()).unwrap());
        let before = p.head();

        let child = own_process("runs_until_killed", &data).env(RUN_IN, &p.ws).spawn().expect("the test program");
        let mut gateway = Holder(child);
        let size = || std::fs::metadata(p.ws.join("late")).map_or(0, |m| m.len());
        let end = std::time::Instant::now() + Duration::from_secs(120);
        while size() == 0 {
            assert!(gateway.0.try_wait().unwrap().is_none() && std::time::Instant::now() < end, "no run");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        gateway.0.kill().unwrap();
        gateway.0.wait().unwrap();

        // The writer stops, long before its own end.
        let end = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let at = size();
            tokio::time::sleep(Duration::from_secs(1)).await;
            if size() == at {
                break;
            }
            assert!(std::time::Instant::now() < end, "the run goes on after its gateway was killed");
        }

        let made = std::fs::read_to_string(p.ws.join("made-id")).unwrap().trim().to_string();
        let repository = files(&p.ws.join(".git"));
        assert!(own_process("starts_as_the_next_gateway", &data).status().unwrap().success());
        let held = git(&p.ws, &[], &["for-each-ref", "--format=%(objectname)", "refs/tool-kept"]);
        assert!(held.contains(&made), "{made} is not held: {held}");
        assert_eq!(p.head(), before);
        only_kept_added(&p.ws.join(".git"), &repository);
        println!("SANDBOX_EVIDENCE_PRIVATE_RUN os=linux case=gateway-killed run=stopped commit=held");
    }

    /// Without a private folder the git folder is read-only, and one line says
    /// why there is none.
    #[tokio::test]
    async fn a_repository_without_a_private_folder_is_read_only() {
        let Some(tier) = tier("a_repository_without_a_private_folder_is_read_only") else { return };
        let p = project();
        std::fs::create_dir(p.ws.join(".git/lfs")).unwrap();
        let before = p.head();
        let commands = [format!("{ME} commit -q --allow-empty -m two"), "echo x >> .git/config".to_string()];
        let out = run(&tier, &p, &answers(&commands), 60).await;
        assert_eq!(said(&out), ["no", "no"], "{}", told(&out));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.starts_with("Git: no private git folder for this run (") && err.contains("LFS"), "{}", told(&out));
        assert_eq!(p.head(), before, "{}", told(&out));
    }

    /// With and without a private folder a command is the same program, with
    /// the same exit code.
    #[tokio::test]
    async fn a_command_is_the_same_with_and_without_a_private_folder() {
        let Some(tier) = tier("a_command_is_the_same_with_and_without_a_private_folder") else { return };
        let (with, without) = (project(), project());
        std::fs::create_dir(without.ws.join(".git/lfs")).unwrap();
        let opts = RunOptions::new(Duration::from_secs(60));
        // The control: only one of them has the shell as first process.
        let first = ["/bin/sh", "-c", "tr '\\0' ' ' < /proc/1/cmdline"];
        for (p, shell) in [(&with, true), (&without, false)] {
            let out = start(&tier, p, &first, &opts).await;
            assert_eq!(String::from_utf8_lossy(&out.stdout).contains("(exec "), shell, "{}", told(&out));
        }
        // `echo` and `kill` are commands of the shell too.
        let commands: [(&[&str], Option<i32>); 4] = [
            (&["echo", "--version"], Some(0)),
            (&["kill", "--version"], Some(0)),
            (&["/bin/sh", "-c", "exit 200"], Some(200)),
            (&["/bin/sh", "-c", "kill -TERM $$"], Some(143)),
        ];
        for (parts, code) in commands {
            let (a, b) = (start(&tier, &with, parts, &opts).await, start(&tier, &without, parts, &opts).await);
            assert_eq!((a.exit_code, b.exit_code), (code, code), "{parts:?}: {} {}", told(&a), told(&b));
            assert_eq!(String::from_utf8_lossy(&a.stdout), String::from_utf8_lossy(&b.stdout), "{parts:?}: {}", told(&a));
        }
        // `eval` is no program: it runs nothing.
        let out = start(&tier, &with, &["eval", "echo ran"], &opts).await;
        assert!(out.exit_code != Some(0) && !String::from_utf8_lossy(&out.stdout).contains("ran"), "{}", told(&out));
    }

    #[tokio::test]
    async fn a_stopped_run_is_kept_and_not_taken_over() {
        let Some(tier) = tier("a_stopped_run_is_kept_and_not_taken_over") else { return };
        let p = project();
        let before = p.head();
        let opts = RunOptions::new(Duration::from_secs(90));
        let script = format!("{ME} commit -q --allow-empty -m two && echo y > made; sleep 60");
        let parts = ["/bin/sh", "-c", script.as_str()];
        let stopping = async {
            let seen = appeared(p.ws.join("made")).await;
            opts.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            seen
        };
        let (out, seen) = tokio::join!(start(&tier, &p, &parts, &opts), stopping);
        assert!(seen, "the command did not get as far as `made`: {}", told(&out));
        assert!(out.cancelled && out.exit_code.is_none(), "{}", told(&out));
        assert_eq!(p.head(), before, "{}", told(&out));
        assert!(String::from_utf8_lossy(&out.stderr).contains("was stopped; kept in "), "{}", told(&out));
    }
}
