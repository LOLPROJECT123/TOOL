use super::*;
use crate::sandbox::git_private::{snapshot, Private, Seen, Settings};
use crate::sandbox::git_rules::{end_unfinished_runs, unfinished_runs};
use crate::worktrees::FILTER_READS;
use std::process::Command;

fn host_git(args: &[&str], dir: &Path, input: &[u8]) -> std::process::Output {
    // Kept apart from this computer's own global and system settings.
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut child = Command::new("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null)
        .env("XDG_CONFIG_HOME", std::env::temp_dir().join("no-git-settings-here"))
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("git");
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().expect("git")
}

fn done_with(args: &[&str], dir: &Path, input: &[u8]) -> String {
    let out = host_git(args, dir, input);
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// One repository and one run on it.
struct Run {
    _temp: tempfile::TempDir,
    ws: PathBuf,
    git_dir: PathBuf,
    root: PathBuf,
    private: Private,
}

impl Run {
    /// A repository with a commit, a second branch and a tag, after `prepare`.
    fn after(prepare: impl FnOnce(&Path)) -> Run {
        let temp = tempfile::tempdir().unwrap();
        let ws = temp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ws = crate::sandbox::strip_verbatim_prefix(&std::fs::canonicalize(&ws).unwrap());
        done_with(&["init", "-q", "-b", "main"], &ws, &[]);
        for (name, value) in [("user.name", "owner"), ("user.email", "o@example.invalid"), ("core.autocrlf", "false"), ("commit.gpgsign", "false")] {
            done_with(&["config", name, value], &ws, &[]);
        }
        // No housekeeping in the background while the repository is set up: it
        // would go on beside the test. The settings are taken out again below,
        // so the owner's git has it on, as owners do.
        let housekeeping = [("maintenance.auto", "false"), ("gc.auto", "0")];
        for (name, value) in housekeeping {
            done_with(&["config", name, value], &ws, &[]);
        }
        std::fs::write(ws.join("a.txt"), "a\n").unwrap();
        done_with(&["add", "."], &ws, &[]);
        done_with(&["commit", "-qm", "one"], &ws, &[]);
        done_with(&["branch", "side"], &ws, &[]);
        done_with(&["tag", "v1"], &ws, &[]);
        prepare(&ws);
        for (name, _) in housekeeping {
            done_with(&["config", "--unset", name], &ws, &[]);
        }
        let git_dir = ws.join(".git");
        let root = temp.path().join("runs");
        let seen = Seen { settings: Settings::Include, objects: git_dir.join("objects"), hooks: git_dir.join("hooks") };
        let private = snapshot(&root, "run-1", &ws, &git_dir, &seen).unwrap();
        Run { _temp: temp, ws, git_dir, root, private }
    }

    fn new() -> Run {
        Run::after(|_| {})
    }

    /// git as the owner runs it.
    fn owner(&self, args: &[&str]) -> String {
        done_with(args, &self.ws, &[])
    }

    fn command_with(&self, args: &[&str], input: &[u8]) -> String {
        let git_dir = format!("--git-dir={}", self.private.git_dir.display());
        let tree = format!("--work-tree={}", self.ws.display());
        let mut all = vec![git_dir.as_str(), tree.as_str()];
        all.extend_from_slice(args);
        done_with(&all, &self.ws, input)
    }

    /// git as the command runs it.
    fn command(&self, args: &[&str]) -> String {
        self.command_with(args, &[])
    }

    fn commit(&self, file: &str) -> String {
        std::fs::write(self.ws.join(file), format!("{file}\n")).unwrap();
        self.command(&["add", file]);
        self.command(&["commit", "-qm", file]);
        self.command(&["rev-parse", "HEAD"])
    }

    fn take(&self) -> Outcome {
        CALLS.with_borrow_mut(Vec::clear);
        take_over(&self.private.run_dir, &self.git_dir)
    }

    fn id(&self, name: &str) -> String {
        self.owner(&["rev-parse", name])
    }

    /// The owner's repository is in order and takes a commit, which undoes
    /// nothing that a commit of the run made.
    fn usable(&self) {
        assert!(!self.git_dir.join("index.lock").exists(), "no lock is left");
        assert_eq!(self.owner(&["diff", "--cached", "--diff-filter=DM", "--name-only"]), "", "nothing is staged back");
        self.owner(&["fsck", "--connectivity-only"]);
        self.owner(&["commit", "-q", "--allow-empty", "-m", "after"]);
    }
}

fn whys(out: &Outcome) -> Vec<(String, Why)> {
    out.kept.iter().map(|k| (k.ref_name.replace("refs/tool-kept/run-1/", ""), k.why)).collect()
}

fn everything(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            found.extend(everything(&entry.path()));
        } else {
            found.insert(entry.path(), std::fs::read(entry.path()).unwrap());
        }
    }
    found
}

#[test]
fn a_run_that_changed_nothing_writes_nothing() {
    let run = Run::new();
    run.command(&["status"]);
    run.command(&["log", "--oneline"]);
    let before = everything(&run.git_dir);
    let out = run.take();
    assert_eq!(out, Outcome::default());
    let calls = CALLS.with_borrow(Clone::clone);
    assert!(calls.is_empty(), "no git is started: {calls:?}");
    assert_eq!(everything(&run.git_dir), before);
    assert!(!run.private.run_dir.exists(), "the private folder is deleted");
}

#[test]
fn a_commit_is_taken_over() {
    let run = Run::new();
    let new = run.commit("b.txt");
    let old = run.id("main");
    let out = run.take();
    assert_eq!(out.moved, [RefChange { name: "refs/heads/main".into(), old: Some(old.clone()), new: new.clone(), rewound: false }]);
    assert!(out.index_updated && out.kept.is_empty() && out.not_applied.is_empty(), "{out:?}");
    assert_eq!(run.id("main"), new);
    assert_eq!(run.owner(&["status", "--porcelain"]), "");
    let log = run.owner(&["reflog", "show", "main"]);
    assert!(log.contains("taken over from run run-1"), "{log}");
    assert!(!run.private.run_dir.exists());
    run.usable();
}

#[test]
fn new_branches_tags_and_a_switch_are_taken_over() {
    if !switches() {
        // The older git's way is in `an_older_git_keeps_a_switch_aside`.
        return;
    }
    let run = Run::new();
    let main = run.id("main");
    run.command(&["switch", "-qc", "topic"]);
    let new = run.commit("b.txt");
    run.command(&["tag", "-a", "v2", "-m", "v2"]);
    run.command(&["branch", "-f", "side", "topic"]);
    let out = run.take();
    assert_eq!(out.head.as_deref(), Some("ref: refs/heads/topic"), "{out:?}");
    let created: Vec<&str> = out.created.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(created, ["refs/heads/topic", "refs/tags/v2"]);
    assert_eq!(out.moved.len(), 1);
    assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), "refs/heads/topic");
    assert_eq!((run.id("main"), run.id("side"), run.id("v2^{commit}")), (main, new.clone(), new));
    assert_eq!(run.owner(&["status", "--porcelain"]), "");
    run.usable();
}

#[test]
fn deletions_moved_tags_remotes_stashes_and_settings_are_named_only() {
    let run = Run::new();
    let (main, side) = (run.id("main"), run.id("side"));
    for text in ["x\n", "y\n"] {
        std::fs::write(run.ws.join("a.txt"), text).unwrap();
        run.command(&["stash", "push", "-q"]);
    }
    run.command(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    run.command(&["config", "remote.origin.url", "https://example.invalid/r.git"]);
    run.command(&["config", "alias.x", "!echo hi"]);
    let tree = run.command(&["rev-parse", "HEAD^{tree}"]);
    let other = run.command(&["commit-tree", &tree, "-m", "other", "-p", &main]);
    run.command(&["tag", "-f", "v1", &other]);
    run.command(&["branch", "-D", "side"]);
    let out = run.take();
    assert_eq!(run.id("side"), side);
    assert_eq!(run.id("v1"), main);
    assert_eq!(run.owner(&["for-each-ref", "refs/remotes", "refs/stash"]), "");
    assert!(!run.owner(&["config", "--local", "--list"]).contains("remote.origin"));
    assert_eq!(
        whys(&out),
        [("stash-1".into(), Why::Stash), ("stash-2".into(), Why::Stash), ("tags/v1".into(), Why::TagExists)],
        "{out:?}"
    );
    let commands: Vec<&str> = out.not_applied.iter().filter_map(|n| n.command.as_deref()).collect();
    assert!(commands.contains(&"git branch -D side"), "{commands:?}");
    assert!(out.not_applied.iter().any(|n| n.what.contains("refs/remotes/origin/main") && n.command.is_none()), "{out:?}");
    let all = commands.iter().copied().chain(out.kept.iter().filter_map(|k| k.command.as_deref()));
    assert!(all.clone().all(|c| !c.starts_with("git update-ref") && !c.starts_with("git config")), "{out:?}");
    assert!(out.not_applied.iter().any(|n| n.what.contains("remote.origin.url")), "{out:?}");
    assert!(out.not_applied.iter().any(|n| n.what.contains("alias.x")), "the setting is named: {out:?}");
    assert_eq!(out.folder_kept.as_deref(), Some(run.private.run_dir.as_path()));
    assert!(run.private.run_dir.join("kept").exists());
    run.usable();
}

#[test]
fn no_command_is_offered_for_a_name_a_shell_reads_differently() {
    let run = Run::after(|ws| {
        done_with(&["branch", "a;b"], ws, &[]);
    });
    run.command(&["branch", "-D", "a;b"]);
    let out = run.take();
    assert_eq!(out.not_applied, [Named { what: "deleted refs/heads/a;b".into(), command: None }]);
}

/// The run's commit is held, and the owner's refs, HEAD and index are as the
/// owner left them.
fn held(run: &Run, new: &str, why: Why) -> Outcome {
    let state = |run: &Run| {
        (
            run.owner(&["for-each-ref", "refs/heads", "refs/tags"]),
            std::fs::read(run.git_dir.join("HEAD")).unwrap(),
            run.owner(&["ls-files", "-s"]),
        )
    };
    let before = state(run);
    let out = run.take();
    assert_eq!(state(run), before, "{out:?}");
    assert!(out.moved.is_empty() && !out.index_updated && out.head.is_none(), "{out:?}");
    assert_eq!(out.index_left, Some(why), "{out:?}");
    assert!(out.kept.iter().any(|k| k.id == new && k.why == why), "{out:?}");
    assert_eq!(run.id("refs/tool-kept/run-1/HEAD"), new);
    assert!(run.private.run_dir.join("kept").exists());
    out
}

#[test]
fn a_branch_the_owner_moved_stays() {
    let run = Run::new();
    let new = run.commit("b.txt");
    run.owner(&["commit", "-q", "--allow-empty", "-m", "owner"]);
    let out = held(&run, &new, Why::OwnerMoved);
    assert!(out.kept.iter().any(|k| k.command.as_deref() == Some("git merge refs/tool-kept/run-1/HEAD")));
    run.usable();
}

#[test]
fn a_staging_area_the_owner_changed_stays() {
    let run = Run::new();
    let new = run.commit("b.txt");
    std::fs::write(run.ws.join("c.txt"), "c\n").unwrap();
    run.owner(&["add", "c.txt"]);
    held(&run, &new, Why::OwnerMoved);
    run.usable();
}

#[test]
fn a_status_of_the_owners_does_not_count_as_a_change() {
    let run = Run::new();
    let new = run.commit("b.txt");
    let before = std::fs::read(run.git_dir.join("index")).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    std::fs::write(run.ws.join("a.txt"), "a\n").unwrap();
    run.owner(&["status"]);
    assert_ne!(std::fs::read(run.git_dir.join("index")).unwrap(), before, "the index file was rewritten");
    assert!(run.take().index_updated);
    assert_eq!(run.id("main"), new);
}

#[test]
fn another_programs_lock_stays() {
    let run = Run::new();
    let new = run.commit("b.txt");
    std::fs::write(run.git_dir.join("index.lock"), "the owner's").unwrap();
    held(&run, &new, Why::IndexLocked);
    assert_eq!(std::fs::read(run.git_dir.join("index.lock")).unwrap(), b"the owner's");
    recover(&run.private.run_dir, &run.git_dir);
    assert!(run.git_dir.join("index.lock").exists(), "recovery leaves it too");
}

#[test]
fn a_branch_in_another_worktree_stays() {
    let run = Run::new();
    let other = run.ws.parent().unwrap().join("other");
    let side = run.id("side");
    let tree = run.command(&["rev-parse", "HEAD^{tree}"]);
    let new = run.command(&["commit-tree", &tree, "-m", "two", "-p", &side]);
    run.command(&["update-ref", "refs/heads/side", &new]);
    run.owner(&["worktree", "add", "-q", other.to_str().unwrap(), "side"]);
    let out = run.take();
    assert_eq!(whys(&out), [("heads/side".into(), Why::OtherWorktree)], "{out:?}");
    assert_eq!(run.id("side"), side);
}

#[test]
fn an_unfinished_operation_keeps_the_branch() {
    // In the owner's repository.
    let run = Run::new();
    let new = run.commit("b.txt");
    let head = run.id("main");
    std::fs::write(run.git_dir.join("MERGE_HEAD"), format!("{head}\n")).unwrap();
    held(&run, &new, Why::InProgress);
    // In the command's.
    let run = Run::new();
    let new = run.commit("b.txt");
    std::fs::write(run.private.git_dir.join("MERGE_HEAD"), format!("{new}\n")).unwrap();
    let out = held(&run, &new, Why::InProgress);
    assert!(!out.left_behind.is_empty());
}

#[test]
fn marks_and_sparse_checkout_keep_the_staging_area() {
    let run = Run::new();
    let new = run.commit("b.txt");
    run.owner(&["update-index", "--assume-unchanged", "a.txt"]);
    held(&run, &new, Why::MarksOrSparse);
    let run = Run::new();
    let new = run.commit("b.txt");
    run.owner(&["config", "core.sparseCheckout", "true"]);
    held(&run, &new, Why::MarksOrSparse);
}

#[test]
fn an_index_entry_git_does_not_accept_keeps_the_index() {
    for (plain, odd) in [("aaaa", ".git"), ("aaaa", ".GIT"), ("aaaaa", "GIT~1"), ("aa", ".."), ("aaaaaaa", ".g\u{200c}it")] {
        let run = Run::new();
        let new = run.commit("b.txt");
        let blob = run.command_with(&["hash-object", "-w", "--stdin"], b"text\n");
        let entry = format!("100644,{blob},{plain}/h");
        run.command(&["update-index", "--add", "--cacheinfo", &entry]);
        // Written without a checksum, so that the name can be replaced.
        run.command(&["-c", "index.skipHash=true", "update-index", "--index-version", "2", "--force-write-index"]);
        let file = run.private.git_dir.join("index");
        let mut bytes = std::fs::read(&file).unwrap();
        let name = format!("{plain}/h");
        let at = bytes.windows(name.len()).position(|w| w == name.as_bytes()).expect("the entry");
        bytes[at..at + odd.len()].copy_from_slice(odd.as_bytes());
        let end = bytes.len();
        bytes[end - 20..].fill(0);
        std::fs::write(&file, bytes).unwrap();
        let out = held(&run, &new, Why::BadIndex);
        assert!(!run.ws.join(".git/h").exists(), "{out:?}");
        run.usable();
    }
}

fn loose(run: &Run, id: &str) -> PathBuf {
    run.private.git_dir.join("objects").join(&id[..2]).join(&id[2..])
}

fn nothing(run: &Run) {
    let main = run.id("main");
    let out = run.take();
    assert!(out.nothing_taken.is_some(), "{out:?}");
    assert_eq!(run.id("main"), main);
    assert_eq!(run.owner(&["for-each-ref", "refs/tool-kept"]), "");
    assert!(run.private.run_dir.join("kept").exists());
}

#[test]
fn an_object_under_a_wrong_name_is_not_taken() {
    let run = Run::new();
    run.commit("b.txt");
    let blob = run.command(&["rev-parse", "HEAD:b.txt"]);
    let other = run.command_with(&["hash-object", "-w", "--stdin"], b"other\n");
    std::fs::remove_file(loose(&run, &blob)).unwrap();
    std::fs::rename(loose(&run, &other), loose(&run, &blob)).unwrap();
    nothing(&run);
    assert!(!host_git(&["cat-file", "-e", &blob], &run.ws, &[]).status.success());
}

#[test]
fn a_file_that_is_no_object_is_not_taken() {
    let run = Run::new();
    run.commit("b.txt");
    let blob = run.command(&["rev-parse", "HEAD:b.txt"]);
    std::fs::remove_file(loose(&run, &blob)).unwrap();
    std::fs::write(loose(&run, &blob), "not an object").unwrap();
    nothing(&run);
}

#[test]
fn a_tree_that_names_the_git_folder_is_not_taken() {
    let run = Run::after(|ws| {
        done_with(&["config", "fsck.hasDotgit", "ignore"], ws, &[]);
    });
    let blob = run.command_with(&["hash-object", "-w", "--stdin"], b"x\n");
    let tree = run.command_with(&["mktree"], format!("100644 blob {blob}\t.git\n").as_bytes());
    let main = run.id("main");
    let commit = run.command(&["commit-tree", &tree, "-m", "t", "-p", &main]);
    run.command(&["update-ref", "refs/heads/side", &commit]);
    nothing(&run);
}

#[test]
fn a_pack_that_needs_a_loose_object_comes_in() {
    let run = Run::new();
    let new = run.commit("b.txt");
    let tree = run.command(&["rev-parse", "HEAD^{tree}"]);
    let pack = run.private.git_dir.join("objects/pack/pack");
    run.command_with(&["pack-objects", "-q", pack.to_str().unwrap()], format!("{new}\n{tree}\n").as_bytes());
    for id in [&new, &tree] {
        let file = loose(&run, id);
        let mut permissions = std::fs::metadata(&file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        std::fs::set_permissions(&file, permissions).unwrap();
        std::fs::remove_file(file).unwrap();
    }
    let out = run.take();
    assert_eq!(run.id("main"), new, "{out:?}");
    run.usable();
}

#[test]
fn a_private_folder_with_a_link_or_another_ref_format_is_not_read() {
    let run = Run::new();
    run.commit("b.txt");
    let outside = run.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let link = run.private.git_dir.join("refs").join("heads").join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    #[cfg(windows)]
    assert!(Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&outside).output().unwrap().status.success());
    nothing(&run);

    let run = Run::new();
    run.commit("b.txt");
    std::fs::create_dir(run.private.git_dir.join("reftable")).unwrap();
    nothing(&run);
}

#[test]
fn the_private_folder_is_bounded_in_entries_and_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("repo");
    std::fs::create_dir_all(folder.join("objects").join("pack")).unwrap();
    // Two folders and two files, ten bytes together.
    std::fs::write(folder.join("objects").join("pack").join("p"), [0; 6]).unwrap();
    std::fs::write(folder.join("objects").join("loose"), [0; 4]).unwrap();
    assert!(check_folder(&folder, 4, 10).is_ok());
    assert!(check_folder(&folder, 3, 10).is_err());
    assert!(check_folder(&folder, 4, 9).is_err());
}

#[test]
fn a_record_of_an_unknown_version_is_not_used() {
    let run = Run::new();
    run.commit("b.txt");
    let file = run.private.run_dir.join("record.json");
    let mut record: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    record["version"] = 999.into();
    std::fs::write(&file, serde_json::to_vec(&record).unwrap()).unwrap();
    nothing(&run);
}

#[test]
fn a_record_of_another_repository_is_not_used() {
    let run = Run::new();
    run.commit("b.txt");
    let other = Run::new();
    let out = take_over(&run.private.run_dir, &other.git_dir);
    assert_eq!(out.nothing_taken.as_deref(), Some("the run's record is of another repository"), "{out:?}");
}

#[test]
fn commits_without_a_signature_are_counted() {
    let run = Run::new();
    run.commit("b.txt");
    run.commit("c.txt");
    assert_eq!(run.take().unsigned_commits, 2);
}

/// Before the ref step a stop leaves everything as it was; from the ref step
/// on, recovery finishes what was begun.
#[test]
fn a_stop_at_any_step_leaves_the_repository_usable() {
    for step in [Step::Objects, Step::Kept, Step::Lock, Step::Refs, Step::Head, Step::Index, Step::Others] {
        // With and without a switch to another branch.
        for switched in [true, false] {
            if switched && !switches() || step == Step::Head && !switched {
                continue;
            }
            let run = Run::new();
            if switched {
                run.command(&["switch", "-qc", "topic"]);
            }
            let new = run.commit("b.txt");
            run.command(&["branch", "-f", "side", "HEAD"]);
            STOP_AT.set(Some(step));
            run.take();
            STOP_AT.set(None);
            assert!(run.private.run_dir.join("takeover.json").exists(), "{step:?}: the step is recorded");
            run.owner(&["log", "--oneline"]);
            run.owner(&["fsck", "--connectivity-only"]);
            let locked = run.git_dir.join("index.lock").exists();
            assert_eq!(locked, matches!(step, Step::Refs | Step::Head | Step::Index), "{step:?}");
            let out = recover(&run.private.run_dir, &run.git_dir);
            assert!(out.nothing_taken.is_none(), "{step:?}: {out:?}");
            assert!(!run.git_dir.join("tool-index-run-1").exists(), "{step:?}");
            if matches!(step, Step::Refs | Step::Head | Step::Index | Step::Others) {
                assert_eq!(run.id("HEAD"), new, "{step:?}: {out:?}");
                assert_eq!(run.owner(&["status", "--porcelain"]), "", "{step:?}: {out:?}");
                assert!(out.index_updated && !out.moved.is_empty() | !out.created.is_empty(), "{step:?}: {out:?}");
            } else {
                assert!(out.moved.is_empty() && !out.index_updated, "{step:?}: {out:?}");
                assert!(!run.owner(&["for-each-ref", "--contains", &new]).is_empty(), "{step:?}: {out:?}");
            }
            run.usable();
        }
    }
}

/// A repeat of the take-over finishes; it does not begin again.
#[test]
fn a_folder_with_a_journal_is_recovered() {
    let run = Run::new();
    let new = run.commit("b.txt");
    STOP_AT.set(Some(Step::Index));
    run.take();
    STOP_AT.set(None);
    let out = run.take();
    assert!(out.index_updated, "{out:?}");
    assert_eq!((run.id("main"), run.owner(&["status", "--porcelain"])), (new, String::new()));
}

#[test]
fn recovery_stops_where_a_ref_was_changed_meanwhile() {
    let run = Run::new();
    run.commit("b.txt");
    STOP_AT.set(Some(Step::Refs));
    run.take();
    STOP_AT.set(None);
    let tree = run.owner(&["rev-parse", "HEAD^{tree}"]);
    let other = run.owner(&["commit-tree", &tree, "-m", "owner", "-p", "HEAD"]);
    run.owner(&["update-ref", "refs/heads/main", &other]);
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert!(out.left_behind.iter().any(|l| l.contains("changed meanwhile")), "{out:?}");
    assert_eq!(run.id("main"), other);
    assert!(!run.git_dir.join("index.lock").exists());
}

/// A program that holds the index open without letting it be replaced.
#[cfg(windows)]
#[test]
fn an_index_that_cannot_be_replaced_leaves_the_branch_too() {
    use std::os::windows::fs::OpenOptionsExt;
    let run = Run::new();
    let new = run.commit("b.txt");
    let held_open = std::fs::OpenOptions::new().read(true).share_mode(3).open(run.git_dir.join("index")).unwrap();
    let out = held(&run, &new, Why::IndexLocked);
    drop(held_open);
    assert!(out.created.is_empty() && !run.git_dir.join("index.lock").exists(), "{out:?}");
    run.usable();
}

/// A repository with a submodule entry, and at its path a repository that
/// would start a program at every look into it.
#[test]
fn nothing_of_a_repository_at_a_submodules_path_is_started() {
    let marker = |ws: &Path| ws.parent().unwrap().join("started");
    let run = Run::after(|ws| {
        let head = done_with(&["rev-parse", "HEAD"], ws, &[]);
        done_with(&["update-index", "--add", "--cacheinfo", &format!("160000,{head},sub")], ws, &[]);
        done_with(&["commit", "-qm", "sub"], ws, &[]);
        let sub = ws.join("sub");
        std::fs::create_dir(&sub).unwrap();
        done_with(&["init", "-q"], &sub, &[]);
        std::fs::write(sub.join("f"), "f\n").unwrap();
        done_with(&["add", "f"], &sub, &[]);
        done_with(&["commit", "-qm", "f"], &sub, &[]);
        // The entry names what that repository stands at, so only looking at
        // its files tells whether it changed.
        done_with(&["add", "sub"], ws, &[]);
        done_with(&["commit", "-qm", "sub at its head"], ws, &[]);
        let note = format!("echo ran >> '{}'", marker(ws).to_str().unwrap().replace('\\', "/"));
        done_with(&["config", "filter.f.clean", &format!("{note}; cat")], &sub, &[]);
        done_with(&["config", "hook.note.command", &note], &sub, &[]);
        done_with(&["config", "hook.note.event", "post-index-change"], &sub, &[]);
        done_with(&["config", "core.fsmonitor", &note], &sub, &[]);
        std::fs::write(sub.join(".git/info/attributes"), "* filter=f\n").unwrap();
        std::fs::write(sub.join("f"), "g\n").unwrap();
        // The control: the owner's own status starts it.
        done_with(&["status"], ws, &[]);
        assert!(marker(ws).exists(), "the test's settings are in effect");
        std::fs::remove_file(marker(ws)).unwrap();
    });
    assert!(!marker(&run.ws).exists(), "the snapshot starts nothing");
    let new = run.commit("b.txt");
    let _ = std::fs::remove_file(marker(&run.ws));
    let out = run.take();
    assert!(!marker(&run.ws).exists(), "the take-over starts nothing: {out:?}");
    assert!(out.index_updated, "{out:?}");
    assert_eq!(run.id("main"), new);
}

#[test]
fn a_changed_submodule_entry_is_not_applied() {
    // In the staging area only.
    let run = Run::new();
    let head = run.id("HEAD");
    run.command(&["update-index", "--add", "--cacheinfo", &format!("160000,{head},sub")]);
    let out = run.take();
    assert_eq!(out.index_left, Some(Why::Submodules), "{out:?}");
    assert_eq!(run.owner(&["ls-files", "sub"]), "");

    // In a commit only: the staging area is as before.
    let run = Run::new();
    let head = run.id("HEAD");
    run.command(&["update-index", "--add", "--cacheinfo", &format!("160000,{head},sub")]);
    run.command(&["commit", "-qm", "sub"]);
    run.command(&["update-index", "--force-remove", "sub"]);
    let out = run.take();
    assert_eq!(run.id("main"), head, "{out:?}");

    // In a commit on HEAD's branch and in one on another.
    let run = Run::new();
    let head = run.id("HEAD");
    run.command(&["update-index", "--add", "--cacheinfo", &format!("160000,{head},sub")]);
    run.command(&["commit", "-qm", "sub"]);
    let new = run.command(&["rev-parse", "HEAD"]);
    run.command(&["branch", "-f", "side", "HEAD"]);
    let out = run.take();
    assert_eq!((run.id("main"), run.id("side")), (head.clone(), head), "{out:?}");
    assert_eq!(whys(&out), [("heads/main".into(), Why::Submodules), ("HEAD".into(), Why::Submodules), ("heads/side".into(), Why::Submodules)]);
    assert!(out.kept.iter().all(|k| k.id == new && k.command.is_none()), "{out:?}");
    assert!(out.left_behind.iter().any(|l| l.contains("submodule")), "{out:?}");
}

/// Only what is needed comes into the repository, as one pack of the run's.
#[test]
fn the_repository_gets_only_what_is_needed() {
    UNPACK_BELOW_TEST.set(Some(0));
    let run = Run::new();
    let new = run.commit("b.txt");
    let unused = run.command_with(&["hash-object", "-w", "--stdin"], b"unused\n");
    // A pack that is cut off.
    let cut = run.command_with(&["hash-object", "-w", "--stdin"], b"cut\n");
    let base = run.private.git_dir.join("objects/pack/pack");
    let name = run.command_with(&["pack-objects", "-q", base.to_str().unwrap()], format!("{cut}\n").as_bytes());
    let pack = run.private.git_dir.join(format!("objects/pack/pack-{name}.pack"));
    let bytes = std::fs::read(&pack).unwrap();
    let mut permissions = std::fs::metadata(&pack).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&pack, permissions).unwrap();
    std::fs::write(&pack, &bytes[..bytes.len() - 10]).unwrap();
    let out = run.take();
    assert_eq!(run.id("main"), new, "{out:?}");
    for id in [&unused, &cut] {
        assert!(!host_git(&["cat-file", "-e", id], &run.ws, &[]).status.success(), "{id}");
    }
    let mut packs: Vec<String> = std::fs::read_dir(run.git_dir.join("objects/pack"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| !n.ends_with(".rev"))
        .collect();
    packs.sort();
    assert_eq!(packs, ["pack-tool-run-1.idx", "pack-tool-run-1.pack"]);
}

/// The names of the repository's pack files, and how many loose objects it has.
fn stored(run: &Run) -> (Vec<String>, usize) {
    let objects = run.git_dir.join("objects");
    let files = |folder: &Path| -> Vec<String> {
        std::fs::read_dir(folder).into_iter().flatten().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()
    };
    let mut packs: Vec<String> = files(&objects.join("pack")).into_iter().filter(|n| n.ends_with(".pack")).collect();
    packs.sort();
    let loose = files(&objects).iter().filter(|n| n.len() == 2).map(|n| files(&objects.join(n)).len()).sum();
    (packs, loose)
}

#[test]
fn below_a_hundred_objects_come_in_loose_and_from_a_hundred_on_as_a_pack() {
    // A commit of `files` new files is that many objects, its tree and itself.
    for (files, packed) in [(97, false), (98, true)] {
        let run = Run::new();
        for n in 0..files {
            std::fs::write(run.ws.join(format!("n{n}.txt")), format!("{n}\n")).unwrap();
        }
        run.command(&["add", "."]);
        run.command(&["commit", "-qm", "many"]);
        let new = run.command(&["rev-parse", "HEAD"]);
        let (packs, loose) = stored(&run);
        assert!(packs.is_empty(), "{packs:?}");
        let out = run.take();
        assert_eq!(run.id("main"), new, "{out:?}");
        let after = stored(&run);
        let expected = match packed {
            false => (Vec::new(), loose + 99),
            true => (vec!["pack-tool-run-1.pack".to_string()], loose),
        };
        assert_eq!(after, expected, "{files} files: {out:?}");
        // The command left loose objects only, so this check of a whole pack
        // is the one made before the loose ones are written.
        if !packed {
            let calls = CALLS.with_borrow(Clone::clone);
            let checked = calls.iter().position(|c| c == "index-pack");
            let written = calls.iter().rposition(|c| c == "unpack-objects");
            assert!(checked.is_some() && checked < written, "{calls:?}");
            // git is handed the setting that flushes loose objects to disk.
            let args = UNPACK_ARGS.with_borrow(Clone::clone);
            assert!(args.windows(3).any(|w| w == ["-c", "core.fsync=loose-object", "unpack-objects"]), "{args:?}");
        }
        run.usable();
    }
}

#[test]
fn objects_git_cannot_write_take_nothing_over_and_keep_the_run() {
    for (below, switched) in [(UNPACK_BELOW, false), (UNPACK_BELOW, true), (0, false)] {
        UNPACK_BELOW_TEST.set(Some(below));
        let run = Run::new();
        let old = run.id("main");
        if switched {
            run.command(&["switch", "-qc", "topic"]);
        }
        let new = run.commit("b.txt");
        // A file where git needs a folder, for each folder of loose objects
        // that is not there yet, or a folder where the pack's file goes.
        let objects = run.git_dir.join("objects");
        let mut blocked = Vec::new();
        let pack = objects.join("pack").join("pack-tool-run-1.pack");
        if below == 0 {
            std::fs::create_dir_all(&pack).unwrap();
        } else {
            blocked.extend((0..256).map(|n| objects.join(format!("{n:02x}"))).filter(|p| !p.exists()));
        }
        for file in &blocked {
            std::fs::write(file, "").unwrap();
        }
        let out = run.take();
        for file in &blocked {
            std::fs::remove_file(file).unwrap();
        }
        if below == 0 {
            std::fs::remove_dir(&pack).unwrap();
        }
        let line = if switched { NOT_WRITTEN } else { NOT_WRITTEN_COMMIT };
        assert_eq!(out.nothing_taken.as_deref(), Some(line), "{below} {switched}: {out:?}");
        assert!(out.folder_kept.is_some() && out.kept.is_empty() && out.moved.is_empty(), "{out:?}");
        assert_eq!(run.id("main"), old, "{out:?}");
        assert!(!host_git(&["cat-file", "-e", &new], &run.ws, &[]).status.success(), "{out:?}");
        // A second look at the same folder holds the commit.
        let again = recover(&run.private.run_dir, &run.git_dir);
        let held = if switched { "refs/tool-kept/run-1/heads/topic" } else { "refs/tool-kept/run-1/heads/main" };
        assert_eq!(run.id(held), new, "{again:?}");
        assert_eq!(run.id("main"), old, "{again:?}");
        run.owner(&["fsck"]);
        run.usable();
    }
}

#[test]
fn a_small_pack_of_few_objects_comes_in_loose() {
    assert!(goes_loose(99, 32 << 20));
    assert!(!goes_loose(99, (32 << 20) + 1));
    assert!(!goes_loose(100, 32 << 20));
}

#[test]
fn a_few_very_large_objects_come_in_as_a_pack() {
    let run = Run::new();
    // Bytes that do not get smaller when they are packed.
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut bytes = Vec::with_capacity(33 << 20);
    while bytes.len() < 33 << 20 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.extend_from_slice(&state.to_le_bytes());
    }
    std::fs::write(run.ws.join("large.bin"), bytes).unwrap();
    run.command(&["add", "large.bin"]);
    run.command(&["commit", "-qm", "large"]);
    let new = run.command(&["rev-parse", "HEAD"]);
    let (_, loose) = stored(&run);
    let out = run.take();
    assert_eq!(run.id("main"), new, "{out:?}");
    assert_eq!(stored(&run), (vec!["pack-tool-run-1.pack".to_string()], loose), "{out:?}");
    run.usable();
}

#[test]
fn a_set_git_refuses_leaves_no_object_in_the_repository() {
    // With 98 more files the set is over a hundred objects.
    for more in [0, 98] {
        let run = Run::new();
        let old = run.id("main");
        // A submodule name that git's checks do not accept.
        std::fs::write(run.ws.join(".gitmodules"), "[submodule \"..\"]\n\tpath = a\n\turl = ./a\n").unwrap();
        for n in 0..more {
            std::fs::write(run.ws.join(format!("n{n}.txt")), format!("{n}\n")).unwrap();
        }
        run.command(&["add", "."]);
        run.command(&["commit", "-qm", "modules"]);
        let before = stored(&run);
        let out = run.take();
        assert_eq!(out.nothing_taken.as_deref(), Some(CHECK_REFUSED), "{more}: {out:?}");
        assert_eq!(stored(&run), before, "{more}: {out:?}");
        assert_eq!(run.id("main"), old, "{more}: {out:?}");
        run.usable();
    }
}

#[test]
fn a_check_that_could_not_run_is_not_said_to_have_failed() {
    for why in ["git could not be started: a failure of this test", "git index-pack did not end in time"] {
        let run = Run::new();
        let old = run.id("main");
        run.commit("b.txt");
        let before = stored(&run);
        CHECK_ENDS.set(Some(why.to_string()));
        let out = run.take();
        assert!(CHECK_ENDS.with_borrow(Option::is_none), "{out:?}");
        assert_eq!(out.nothing_taken.as_deref(), Some(NOT_WRITTEN), "{why}: {out:?}");
        assert_eq!(stored(&run), before, "{why}: {out:?}");
        assert_eq!(run.id("main"), old, "{why}: {out:?}");
        run.usable();
    }
}

#[test]
fn an_object_missing_after_the_unpack_takes_nothing_over() {
    let run = Run::new();
    let old = run.id("main");
    let new = run.commit("b.txt");
    let object = run.git_dir.join("objects").join(&new[..2]).join(&new[2..]);
    let gone = object.clone();
    AFTER_UNPACK.set(Some(Box::new(move || {
        let mut permissions = std::fs::metadata(&gone).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        std::fs::set_permissions(&gone, permissions).unwrap();
        std::fs::remove_file(&gone).unwrap();
    })));
    let out = run.take();
    assert!(AFTER_UNPACK.with_borrow(Option::is_none), "{out:?}");
    assert!(!object.exists(), "{out:?}");
    assert_eq!(out.nothing_taken.as_deref(), Some(NOT_WRITTEN_COMMIT), "{out:?}");
    assert!(out.folder_kept.is_some() && out.kept.is_empty() && out.moved.is_empty(), "{out:?}");
    assert_eq!(run.id("main"), old, "{out:?}");
    run.usable();
}

#[test]
fn a_tree_git_cannot_write_leaves_the_run_held() {
    let run = Run::new();
    let old = run.id("main");
    run.commit("b.txt");
    FAILING.set(vec![("write-tree".to_string(), false)]);
    let out = run.take();
    assert!(FAILING.with_borrow(Vec::is_empty), "{out:?}");
    assert_eq!(out.index_left, Some(Why::IndexNotKept), "{out:?}");
    assert_eq!(whys(&out), [("heads/main".to_string(), Why::IndexNotKept), ("HEAD".to_string(), Why::IndexNotKept)]);
    assert!(out.folder_kept.is_some(), "{out:?}");
    assert_eq!(run.id("main"), old, "{out:?}");
    assert_eq!(run.owner(&["diff", "--cached", "--name-only"]), "", "{out:?}");
    run.usable();
}

/// Small take-overs leave the owner's git nothing to repack. On Linux only: a
/// hundred take-overs took about eleven minutes on a Windows computer.
#[cfg(target_os = "linux")]
#[test]
fn a_hundred_small_take_overs_add_no_pack_for_the_owners_upkeep_to_repack() {
    let mut run = Run::new();
    let seen = Seen { settings: Settings::Include, objects: run.git_dir.join("objects"), hooks: run.git_dir.join("hooks") };
    for n in 1..=100 {
        if n > 1 {
            run.private = snapshot(&run.root, &format!("run-{n}"), &run.ws, &run.git_dir, &seen).unwrap();
        }
        let new = run.commit(&format!("f{n}.txt"));
        let out = run.take();
        assert_eq!(run.id("main"), new, "{n}: {out:?}");
    }
    let before = stored(&run);
    assert!(before.0.is_empty(), "{:?}", before.0);
    // In the foreground, so that what it does is done when it returns.
    run.owner(&["-c", "maintenance.autoDetach=false", "-c", "gc.autoDetach=false", "maintenance", "run", "--auto"]);
    assert_eq!(stored(&run), before, "the upkeep packed something");
    run.usable();
}

#[test]
fn recovery_removes_the_runs_unfinished_pack_only() {
    UNPACK_BELOW_TEST.set(Some(0));
    for own in [true, false] {
        let run = Run::new();
        run.commit("b.txt");
        STOP_AT.set(Some(Step::Kept));
        run.take();
        STOP_AT.set(None);
        let pack = run.git_dir.join("objects/pack/pack-tool-run-1.pack");
        let bytes = std::fs::read(&pack).unwrap();
        for file in [pack.clone(), pack.with_extension("idx")] {
            let mut permissions = std::fs::metadata(&file).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            std::fs::set_permissions(&file, permissions).unwrap();
        }
        std::fs::remove_file(pack.with_extension("idx")).unwrap();
        let left = if own { bytes[..bytes.len() / 2].to_vec() } else { b"another program's".to_vec() };
        std::fs::write(&pack, &left).unwrap();
        let out = recover(&run.private.run_dir, &run.git_dir);
        if own {
            assert!(out.nothing_taken.is_none() && !out.kept.is_empty(), "{out:?}");
        } else {
            assert_eq!(std::fs::read(&pack).unwrap(), left);
        }
    }
}

#[test]
fn a_rewound_branch_is_said_to_be_rewound() {
    let run = Run::new();
    let tree = run.command(&["rev-parse", "HEAD^{tree}"]);
    let other = run.command(&["commit-tree", &tree, "-m", "no parent"]);
    run.command(&["update-ref", "refs/heads/side", &other]);
    let out = run.take();
    assert!(out.moved.len() == 1 && out.moved[0].rewound, "{out:?}");
}

#[test]
fn a_message_that_looks_like_a_signature_is_not_one() {
    let run = Run::new();
    run.command(&["commit", "-q", "--allow-empty", "-m", "one", "-m", "gpgsig -----BEGIN"]);
    assert_eq!(run.take().unsigned_commits, 1);
}

#[test]
fn a_cut_list_says_how_many_more_there_are() {
    let run = Run::new();
    let file = run.private.git_dir.join("config");
    let mut config = std::fs::read_to_string(&file).unwrap();
    config.push_str("[x]\n");
    for n in 0..60 {
        config.push_str(&format!("\tk{n} = v\n"));
    }
    std::fs::write(&file, config).unwrap();
    let out = run.take();
    assert_eq!((out.not_applied.len(), out.unlisted), (50, 10), "{out:?}");
}

#[test]
fn a_folder_that_holds_something_else_is_kept() {
    let run = Run::new();
    run.commit("b.txt");
    std::fs::create_dir(run.private.git_dir.join("modules")).unwrap();
    let out = run.take();
    assert!(out.index_updated, "{out:?}");
    assert_eq!(out.left_behind, ["an item named modules"]);
    assert!(run.private.run_dir.join("kept").exists());
}

#[test]
fn the_staging_area_from_before_is_held_when_it_is_replaced() {
    let run = Run::after(|ws| {
        std::fs::write(ws.join("c.txt"), "c\n").unwrap();
        done_with(&["add", "c.txt"], ws, &[]);
    });
    run.command(&["reset", "-q"]);
    let out = run.take();
    assert!(out.index_updated, "{out:?}");
    assert_eq!(out.index_before.as_deref(), Some("refs/tool-kept/run-1/index-before"));
    assert!(run.owner(&["ls-tree", "--name-only", "refs/tool-kept/run-1/index-before"]).contains("c.txt"));
}

#[test]
fn a_lock_a_stopped_command_left_is_passed_over() {
    let run = Run::new();
    let new = run.commit("b.txt");
    std::fs::write(run.private.git_dir.join("refs/heads/x.lock"), "").unwrap();
    assert!(run.take().index_updated);
    assert_eq!(run.id("main"), new);
}
#[test]
fn a_head_the_owner_switched_stays() {
    let run = Run::new();
    let new = run.commit("b.txt");
    run.owner(&["symbolic-ref", "HEAD", "refs/heads/side"]);
    held(&run, &new, Why::OwnerMoved);
}

#[test]
fn a_branch_the_owner_switched_to_stays() {
    let run = Run::new();
    let side = run.id("side");
    let tree = run.command(&["rev-parse", "HEAD^{tree}"]);
    let new = run.command(&["commit-tree", &tree, "-m", "two", "-p", &side]);
    run.command(&["update-ref", "refs/heads/side", &new]);
    run.owner(&["switch", "-q", "side"]);
    let out = run.take();
    assert_eq!(whys(&out), [("heads/side".into(), Why::OwnerMoved)], "{out:?}");
    assert_eq!(run.id("side"), side);
}

#[test]
fn a_switch_to_a_branch_in_another_worktree_is_not_made() {
    let run = Run::new();
    run.command(&["switch", "-q", "side"]);
    let new = run.commit("b.txt");
    let other = run.ws.parent().unwrap().join("other");
    run.owner(&["worktree", "add", "-q", other.to_str().unwrap(), "side"]);
    held(&run, &new, Why::OtherWorktree);
}

/// Snapshot, a commit in the private folder, take-over.
#[test]
fn a_commit_made_in_the_private_folder_arrives_and_nothing_else_changes() {
    let run = Run::after(|ws| {
        std::fs::write(ws.join(".git").join("hooks").join("note"), "a hook\n").unwrap();
    });
    let new = run.commit("b.txt");
    let files = everything(&run.git_dir);
    let tree = std::fs::read(run.ws.join("b.txt")).unwrap();
    let out = run.take();
    assert!(out.index_updated && out.moved.len() == 1 && !out.anything_left(), "{out:?}");
    assert_eq!(run.id("main"), new);
    assert_eq!(run.owner(&["cat-file", "-p", "HEAD:b.txt"]), "b.txt");
    assert_eq!(std::fs::read(run.ws.join("b.txt")).unwrap(), tree);
    let after = everything(&run.git_dir);
    let changed: Vec<String> = files
        .keys()
        .chain(after.keys())
        .filter(|path| files.get(*path) != after.get(*path))
        .map(|path| path.strip_prefix(&run.git_dir).unwrap().to_string_lossy().replace('\\', "/"))
        .filter(|path| !path.starts_with("objects/"))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    assert_eq!(changed, ["index", "logs/HEAD", "logs/refs/heads/main", "refs/heads/main"]);
    run.usable();
}
#[test]
fn nothing_is_taken_when_lfs_or_annex_stored_files() {
    for folder in ["lfs", "annex"] {
        let run = Run::new();
        run.commit("b.txt");
        std::fs::create_dir(run.private.git_dir.join(folder)).unwrap();
        let before = everything(&run.git_dir);
        let out = run.take();
        assert!(out.nothing_taken.as_deref().is_some_and(|l| l.contains("git-annex")), "{out:?}");
        assert_eq!(everything(&run.git_dir), before);
        assert!(run.private.run_dir.join("kept").exists());
    }
}

/// git repeats a line it cannot read; that text stays out of what is shown.
#[test]
fn gits_own_error_text_is_not_passed_on() {
    for owners in [true, false] {
        let run = Run::new();
        run.commit("b.txt");
        let folder = if owners { &run.git_dir } else { &run.private.git_dir };
        std::fs::write(folder.join("packed-refs"), "MARKER-7f3a in a line git cannot read\n").unwrap();
        let out = run.take();
        assert!(out.nothing_taken.is_some(), "{out:?}");
        assert!(!format!("{out:?}").contains("MARKER-7f3a"), "{out:?}");
    }
}
#[test]
fn a_repository_that_borrows_objects_from_outside_gets_no_take_over() {
    let run = Run::new();
    run.commit("b.txt");
    let outside = run.ws.parent().unwrap().join("elsewhere");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(run.git_dir.join("objects/info/alternates"), format!("{}\n", outside.to_str().unwrap().replace('\\', "/")))
        .unwrap();
    let before = everything(&run.git_dir);
    let out = run.take();
    assert!(out.nothing_taken.is_some() && out.moved.is_empty(), "{out:?}");
    assert_eq!(everything(&run.git_dir), before);
}

/// Something of the owner's happens while the change is being prepared, the
/// first time only. Returns how often it was prepared.
fn while_preparing(run: &Run, mut first: impl FnMut(&Path) + 'static) -> (Outcome, usize) {
    let count = std::rc::Rc::new(std::cell::Cell::new(0));
    let (seen, ws) = (count.clone(), run.ws.clone());
    BEFORE_LOCK.set(Some(Box::new(move || {
        if seen.get() == 0 {
            first(&ws);
        }
        seen.set(seen.get() + 1);
    })));
    let out = run.take();
    BEFORE_LOCK.set(None);
    (out, count.get())
}

#[test]
fn an_add_of_the_owners_during_the_preparation_wins() {
    let run = Run::new();
    let old = run.id("main");
    let new = run.commit("b.txt");
    let (out, _) = while_preparing(&run, |ws| {
        std::fs::write(ws.join("owner.txt"), "o\n").unwrap();
        done_with(&["add", "owner.txt"], ws, &[]);
    });
    assert_eq!(out.index_left, Some(Why::OwnerMoved), "{out:?}");
    assert_eq!(run.id("main"), old, "{out:?}");
    assert_eq!(run.id("refs/tool-kept/run-1/HEAD"), new);
    assert_eq!(run.owner(&["diff", "--cached", "--name-only"]), "owner.txt");
    assert!(!run.git_dir.join("index.lock").exists());
}

#[test]
fn a_change_of_the_index_bytes_alone_is_prepared_again() {
    let run = Run::new();
    let new = run.commit("b.txt");
    let (out, prepared) = while_preparing(&run, |ws| {
        done_with(&["update-index", "--index-version", "4"], ws, &[]);
    });
    assert!(out.index_updated && prepared == 2, "{prepared}: {out:?}");
    assert_eq!(run.id("main"), new);
}

#[test]
fn a_lock_that_appears_during_the_preparation_stays() {
    let run = Run::new();
    let new = run.commit("b.txt");
    let lock = run.git_dir.join("index.lock");
    let theirs = lock.clone();
    BEFORE_LOCK.set(Some(Box::new(move || std::fs::write(&theirs, "theirs").unwrap())));
    let out = run.take();
    BEFORE_LOCK.set(None);
    assert_eq!(out.index_left, Some(Why::IndexLocked), "{out:?}");
    assert_eq!(std::fs::read_to_string(&lock).unwrap(), "theirs");
    assert_eq!(run.id("refs/tool-kept/run-1/HEAD"), new);
}

/// A stop anywhere after the refs moved, and nothing later that fails, may
/// read as "nothing was taken".
#[test]
fn what_was_applied_is_never_reported_as_nothing_taken() {
    for step in [Step::Head, Step::Index, Step::Others] {
        if step == Step::Head && !switches() {
            continue;
        }
        let run = Run::new();
        if switches() {
            run.command(&["switch", "-qc", "topic"]);
        }
        let new = run.commit("b.txt");
        STOP_AT.set(Some(step));
        run.take();
        STOP_AT.set(None);
        // What comes after the unfinished change cannot be read.
        std::fs::write(run.private.git_dir.join("HEAD"), "not a head\n").unwrap();
        let out = recover(&run.private.run_dir, &run.git_dir);
        assert!(out.nothing_taken.is_none(), "{step:?}: {out:?}");
        assert!(out.created.iter().chain(&out.moved).any(|c| c.new == new) && out.index_updated, "{step:?}: {out:?}");
        assert!(out.left_behind.iter().any(|l| l.contains("the rest of the take-over")), "{step:?}: {out:?}");
    }
}

#[test]
fn receiving_is_bounded_in_time_bytes_index_and_output() {
    let plenty = Limits { receive: RECEIVE_LIMIT, fed: MAX_FED, index: MAX_INDEX, output: MAX_OUTPUT };
    let cases = [
        ("time", Limits { receive: Duration::ZERO, ..plenty }),
        ("index", Limits { index: 10, ..plenty }),
        ("output", Limits { output: 10, ..plenty }),
        ("fed", Limits { fed: 1, ..plenty }),
    ];
    for (what, limits) in cases {
        let run = Run::new();
        run.commit("b.txt");
        // All in one pack, so that the limit on packs is met too.
        run.command(&["repack", "-adlq"]);
        let before = run.id("main");
        LIMITS.set(Some(limits));
        let out = run.take();
        LIMITS.set(None);
        assert!(out.nothing_taken.is_some(), "{what}: {out:?}");
        assert!(out.moved.is_empty() && !out.index_updated, "{what}: {out:?}");
        assert_eq!(run.id("main"), before, "{what}");
        assert!(!run.git_dir.join("index.lock").exists(), "{what}");
    }
}

/// Only the folders that differ are read, and a submodule entry deep down is
/// still found.
#[test]
fn a_submodule_entry_in_a_subfolder_is_found() {
    let run = Run::new();
    let head = run.id("HEAD");
    run.command(&["update-index", "--add", "--cacheinfo", &format!("160000,{head},a/b/sub")]);
    run.command(&["commit", "-qm", "deep"]);
    run.command(&["update-index", "--force-remove", "a/b/sub"]);
    let out = run.take();
    assert_eq!(run.id("main"), head, "{out:?}");
    assert!(out.kept.iter().any(|k| k.why == Why::Submodules), "{out:?}");
}

/// Whether the git these tests run with can switch a branch in a take-over.
fn switches() -> bool {
    let version = done_with(&["version"], Path::new("."), &[]);
    eprintln!("ran with {version}");
    let able = knows_symref_update(&version);
    // A job that sets this is one whose switch tests must run.
    let needed = std::env::var_os("TOOL_TEST_NEEDS_SWITCHES").is_some();
    assert!(able || !needed, "TOOL_TEST_NEEDS_SWITCHES is set, and this git cannot switch: {version}");
    able
}

#[test]
fn an_older_git_keeps_a_switch_aside() {
    assert!(knows_symref_update("git version 2.46.0") && knows_symref_update("git version 3.0.1.windows.1"));
    assert!(!knows_symref_update("git version 2.39.5 (Apple Git-154)") && !knows_symref_update("something else"));
    // A git said to be older, and the one that is there when it is older.
    let mut said = vec![Some("git version 2.39.5 (Apple Git-154)")];
    if !switches() {
        said.push(None);
    }
    for version in said {
        let run = Run::new();
        let old = run.id("main");
        run.command(&["switch", "-qc", "topic"]);
        let new = run.commit("b.txt");
        GIT_VERSION.set(version);
        let out = run.take();
        GIT_VERSION.set(None);
        assert_eq!(out.index_left, Some(Why::OldGit), "{version:?}: {out:?}");
        assert!(out.head.is_none() && out.created.is_empty(), "{version:?}: {out:?}");
        assert!(out.left_behind.iter().any(|l| l.contains("2.46")), "{version:?}: {out:?}");
        assert_eq!((run.id("HEAD"), run.id("refs/tool-kept/run-1/HEAD")), (old, new), "{version:?}");
    }
}

#[test]
fn a_head_switch_that_fails_is_changed_back() {
    if !switches() {
        return;
    }
    // A commit on the switched-to branch goes to git in one transaction with
    // the switch. One on the branch HEAD stands on goes first, and the switch
    // after it: there the owner switches in between.
    for (committed, apart) in [("side", false), ("main", true)] {
        let run = Run::new();
        let old = run.id(committed);
        if !apart {
            run.command(&["switch", "-q", "side"]);
        }
        let new = run.commit("b.txt");
        if apart {
            run.command(&["switch", "-q", "side"]);
        }
        let git_dir = run.git_dir.clone();
        let hook: Box<dyn FnMut()> = Box::new(move || {
            let (file, text) = if apart { ("HEAD", "ref: refs/heads/side\n") } else { ("HEAD.lock", "") };
            std::fs::write(git_dir.join(file), text).unwrap()
        });
        if apart {
            BEFORE_SWITCH.set(Some(hook));
        } else {
            BEFORE_LOCK.set(Some(hook));
        }
        let out = run.take();
        BEFORE_SWITCH.set(None);
        BEFORE_LOCK.set(None);
        let _ = std::fs::remove_file(run.git_dir.join("HEAD.lock"));
        assert!(out.moved.is_empty() && out.head.is_none() && !out.index_updated, "{committed}: {out:?}");
        // The owner's own switch, which TOOL cannot tell from its own without
        // a line in the log: it stays and is named.
        let named = out.left_behind.iter().any(|l| l.contains("HEAD was left on refs/heads/side"));
        assert_eq!(named, apart, "{committed}: {out:?}");
        assert!(apart || out.left_behind.is_empty(), "{committed}: {out:?}");
        if !apart {
            assert_eq!(out.index_left, Some(Why::Refused), "{out:?}");
            assert_eq!(run.id("refs/tool-kept/run-1/HEAD"), new);
        }
        assert_eq!(run.id(committed), old, "{out:?}");
        assert_eq!(run.owner(&["for-each-ref", "--contains", &new, "--count=1", "refs/heads"]), "", "{out:?}");
        assert!(!run.owner(&["for-each-ref", "--contains", &new]).is_empty(), "{committed}: {out:?}");
        let stands_on = if apart { "refs/heads/side" } else { "refs/heads/main" };
        assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), stands_on, "{out:?}");
        run.usable();
    }
}

/// A rebase of `side` stopped at a conflict, and a run that moves `side`.
#[test]
fn a_branch_being_rebased_stays() {
    for end in ["--continue", "--abort"] {
        let run = Run::after(|ws| {
            for (branch, text) in [("side", "side\n"), ("main", "main\n")] {
                done_with(&["switch", "-q", branch], ws, &[]);
                std::fs::write(ws.join("a.txt"), text).unwrap();
                done_with(&["commit", "-qam", branch], ws, &[]);
            }
            done_with(&["switch", "-q", "side"], ws, &[]);
            assert!(!host_git(&["rebase", "main"], ws, &[]).status.success(), "it stops at the conflict");
        });
        let side = run.id("side");
        let tree = run.command(&["rev-parse", "main^{tree}"]);
        let new = run.command(&["commit-tree", &tree, "-m", "run", "-p", "main"]);
        // git in the private folder knows of no rebase there.
        run.command(&["update-ref", "refs/heads/side", &new]);
        let out = run.take();
        assert_eq!(run.id("side"), side, "{out:?}");
        assert!(out.kept.iter().any(|k| k.id == new && k.why == Why::InProgress), "{out:?}");
        if end == "--continue" {
            std::fs::write(run.ws.join("a.txt"), "both\n").unwrap();
            run.owner(&["add", "a.txt"]);
        }
        run.owner(&["-c", "core.editor=true", "rebase", end]);
        assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), "refs/heads/side");
        assert_eq!(run.id("refs/tool-kept/run-1/heads/side"), new);
    }
}

#[test]
fn a_branch_a_rebase_or_bisect_names_stays() {
    let cases = [
        ("rebase-apply/head-name", "refs/heads/side\n"),
        ("worktrees/w/rebase-merge/head-name", "refs/heads/side\n"),
        ("rebase-merge/update-refs", "refs/heads/side\n0\n0\n"),
        ("BISECT_START", "side\n"),
        // A folder where the file would be: it cannot be told.
        ("worktrees/w/BISECT_START/x", ""),
    ];
    for (file, content) in cases {
        let run = Run::new();
        let old = run.id("side");
        let tree = run.command(&["rev-parse", "HEAD^{tree}"]);
        let new = run.command(&["commit-tree", &tree, "-m", "two", "-p", &old]);
        run.command(&["update-ref", "refs/heads/side", &new]);
        let at = run.git_dir.join(file);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, content).unwrap();
        let out = run.take();
        assert_eq!(run.id("side"), old, "{file}: {out:?}");
        assert!(out.kept.iter().any(|k| k.id == new), "{file}: {out:?}");
    }
}

/// The branch moved, the new index not in: recovery moves the branch back.
fn moved_back(run: &Run, old: &str, new: &str, out: &Outcome) {
    assert!(out.moved.is_empty() && !out.index_updated, "{out:?}");
    assert_eq!(run.id("main"), old, "{out:?}");
    assert_eq!(run.id("refs/tool-kept/run-1/HEAD"), new, "{out:?}");
    run.usable();
}

#[test]
fn recovery_moves_back_when_the_owner_removed_the_lock() {
    let run = Run::new();
    let old = run.id("main");
    let new = run.commit("b.txt");
    STOP_AT.set(Some(Step::Index));
    run.take();
    STOP_AT.set(None);
    std::fs::remove_file(run.git_dir.join("index.lock")).unwrap();
    let out = recover(&run.private.run_dir, &run.git_dir);
    moved_back(&run, &old, &new, &out);
}

#[cfg(windows)]
#[test]
fn recovery_moves_back_when_the_index_cannot_be_replaced() {
    use std::os::windows::fs::OpenOptionsExt;
    let run = Run::new();
    let old = run.id("main");
    let new = run.commit("b.txt");
    STOP_AT.set(Some(Step::Index));
    run.take();
    STOP_AT.set(None);
    let held_open = std::fs::OpenOptions::new().read(true).share_mode(3).open(run.git_dir.join("index")).unwrap();
    let out = recover(&run.private.run_dir, &run.git_dir);
    drop(held_open);
    moved_back(&run, &old, &new, &out);
}

#[test]
fn the_staging_area_from_before_is_held_after_a_recovery_too() {
    let run = Run::after(|ws| {
        std::fs::write(ws.join("c.txt"), "c\n").unwrap();
        done_with(&["add", "c.txt"], ws, &[]);
    });
    run.command(&["reset", "-q"]);
    STOP_AT.set(Some(Step::Index));
    run.take();
    STOP_AT.set(None);
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert_eq!(out.index_before.as_deref(), Some("refs/tool-kept/run-1/index-before"), "{out:?}");
    assert!(run.owner(&["ls-tree", "--name-only", "refs/tool-kept/run-1/index-before"]).contains("c.txt"));
}

/// An error late in the take-over, from the lock or the journal.
#[test]
fn an_error_after_the_objects_came_in_still_holds_the_commits() {
    for blocked in ["tool-index", "journal"] {
        let run = Run::new();
        let old = run.id("main");
        let new = run.commit("b.txt");
        let at = match blocked {
            "tool-index" => run.git_dir.join("tool-index-run-1"),
            _ => run.private.run_dir.join("takeover.next"),
        };
        // A folder where the file is to be written.
        BEFORE_LOCK.set(Some(Box::new(move || std::fs::create_dir(&at).unwrap())));
        let out = run.take();
        BEFORE_LOCK.set(None);
        assert!(out.nothing_taken.is_some() && out.moved.is_empty(), "{blocked}: {out:?}");
        assert_eq!((run.id("main"), run.id("refs/tool-kept/run-1/HEAD")), (old, new), "{blocked}: {out:?}");
        assert!(!run.git_dir.join("index.lock").exists(), "{blocked}");
        if blocked == "journal" {
            assert!(!run.git_dir.join("tool-index-run-1").exists(), "{out:?}");
        }
    }
}

/// A commit on the branch HEAD stands on and then a switch go to git one after
/// the other; a stop between the two is finished.
#[test]
fn a_stop_between_the_branch_and_the_switch_is_finished() {
    if !switches() {
        return;
    }
    let run = Run::new();
    let new = run.commit("b.txt");
    run.command(&["switch", "-qc", "topic"]);
    let top = run.commit("c.txt");
    STOP_AT.set(Some(Step::Head));
    run.take();
    STOP_AT.set(None);
    assert_eq!((run.id("main"), run.owner(&["symbolic-ref", "HEAD"])), (new.clone(), "refs/heads/main".into()));
    assert!(run.git_dir.join("index.lock").exists());
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert!(out.index_updated && out.left_behind.is_empty(), "{out:?}");
    assert_eq!(out.head.as_deref(), Some("ref: refs/heads/topic"), "{out:?}");
    assert_eq!((run.id("main"), run.id("topic"), run.owner(&["symbolic-ref", "HEAD"])), (new, top, "refs/heads/topic".into()));
    assert_eq!(run.owner(&["status", "--porcelain"]), "");
    run.usable();
}

/// What the owner can start while the gateway is down.
const IN_THE_WAY: [&str; 3] = ["merge", "bisect", "worktree"];

fn put_in_the_way(run: &Run, what: &str) {
    match what {
        "merge" => std::fs::write(run.git_dir.join("MERGE_HEAD"), format!("{}\n", run.id("v1"))).unwrap(),
        "bisect" => std::fs::write(run.git_dir.join("BISECT_START"), "main\n").unwrap(),
        _ => {
            let other = run.ws.parent().unwrap().join("other");
            run.owner(&["worktree", "add", "-q", "-f", other.to_str().unwrap(), "main"]);
        }
    }
}

#[test]
fn recovery_asks_again_and_puts_the_branch_back() {
    for what in IN_THE_WAY {
        // Stopped before the refs moved, and after.
        for step in [Step::Refs, Step::Index] {
            let run = Run::new();
            let old = run.id("main");
            let new = run.commit("b.txt");
            STOP_AT.set(Some(step));
            run.take();
            STOP_AT.set(None);
            put_in_the_way(&run, what);
            let out = recover(&run.private.run_dir, &run.git_dir);
            assert!(out.left_behind.iter().any(|l| l.contains("it was not finished")), "{what} {step:?}: {out:?}");
            assert!(!out.index_updated, "{what} {step:?}: {out:?}");
            // A bisect has main: once there, it stays where the run put it. A
            // second worktree of the branch this one stands on does not hold it.
            if what == "bisect" && step == Step::Index {
                assert_eq!(run.id("main"), new, "{out:?}");
                let named = |l: &String| l.contains("refs/heads/main") && l.contains("rebase or bisect");
                assert!(out.left_behind.iter().any(named), "{out:?}");
            } else {
                assert!(out.moved.is_empty(), "{what} {step:?}: {out:?}");
                assert_eq!(run.id("main"), old, "{what} {step:?}: {out:?}");
            }
            assert!(!run.git_dir.join("index.lock").exists(), "{what} {step:?}");
        }
    }
}

/// Without a new index there is one too: the branch goes back.
#[test]
fn recovery_asks_again_where_the_index_stays() {
    if !switches() {
        return;
    }
    let run = Run::new();
    let old = run.id("main");
    let tree = run.command(&["rev-parse", "HEAD^{tree}"]);
    let new = run.command(&["commit-tree", &tree, "-m", "same files", "-p", "main"]);
    run.command(&["update-ref", "refs/heads/main", &new]);
    run.command(&["symbolic-ref", "HEAD", "refs/heads/side"]);
    STOP_AT.set(Some(Step::Head));
    run.take();
    STOP_AT.set(None);
    assert_eq!(run.id("main"), new);
    put_in_the_way(&run, "merge");
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert!(out.left_behind.iter().any(|l| l.contains("it was not finished")), "{out:?}");
    assert_eq!((run.id("main"), run.owner(&["symbolic-ref", "HEAD"])), (old, "refs/heads/main".into()), "{out:?}");
}

/// The new index is in, so nothing is moved back: it is said.
#[test]
fn recovery_says_so_when_the_index_is_already_in() {
    let run = Run::new();
    let old = run.id("main");
    run.commit("b.txt");
    STOP_AT.set(Some(Step::Index));
    run.take();
    STOP_AT.set(None);
    std::fs::rename(run.git_dir.join("index.lock"), run.git_dir.join("index")).unwrap();
    run.owner(&["update-ref", "refs/heads/main", &old]);
    put_in_the_way(&run, "merge");
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert!(out.left_behind.iter().any(|l| l.contains("so check `git status`")), "{out:?}");
    assert_eq!(run.id("main"), old, "{out:?}");
}

#[test]
fn a_staging_area_that_cannot_be_held_is_named() {
    let run = Run::after(|ws| {
        std::fs::write(ws.join("c.txt"), "c\n").unwrap();
        done_with(&["add", "c.txt"], ws, &[]);
        // A ref below the name leaves no room for it.
        done_with(&["update-ref", "refs/tool-kept/run-1/index-before/x", "HEAD"], ws, &[]);
    });
    let tree = run.owner(&["write-tree"]);
    run.command(&["reset", "-q"]);
    let out = run.take();
    assert!(!out.index_updated && out.index_before.is_none(), "{out:?}");
    assert_eq!((out.index_left, run.owner(&["write-tree"])), (Some(Why::IndexNotKept), tree.clone()), "{out:?}");
    assert!(out.left_behind.iter().any(|l| l.contains(&tree)), "{tree}: {out:?}");
    assert!(out.folder_kept.is_some(), "{out:?}");
}

#[test]
fn a_git_too_old_for_a_private_folder_is_told_apart() {
    let run = Run::new();
    for (version, old) in [
        ("git version 2.35.7", true),
        ("git version 2.36.0", false),
        ("git version 2.39.5 (Apple Git-154)", false),
        ("git version 2.56.1.windows.2", false),
        ("something else", true),
    ] {
        GIT_VERSION.set(Some(version));
        let said = too_old(&run.ws);
        GIT_VERSION.set(None);
        assert_eq!(said.is_some(), old, "{version}");
    }
    assert_eq!(too_old(&run.ws), None, "the git these tests run with");
}

/// A new branch or tag never takes a short name that is another ref's, nor one
/// git reads as something else.
#[test]
fn a_new_ref_does_not_take_a_short_name() {
    let run = Run::after(|ws| {
        done_with(&["update-ref", "refs/remotes/origin/main", "HEAD"], ws, &[]);
    });
    let head = run.id("HEAD");
    let held = [
        "refs/tags/main",
        "refs/tags/Side",
        "refs/heads/v1",
        "refs/heads/origin/main",
        "refs/tags/ORIGIN/Main",
        "refs/tags/HEAD",
        "refs/heads/fetch_head",
        "refs/heads/RELEASE_ONE",
    ];
    for name in held.iter().copied().chain(["refs/heads/fine", "refs/tags/twin", "refs/heads/twin"]) {
        run.command(&["update-ref", name, &head]);
    }
    let out = run.take();
    let created: Vec<&str> = out.created.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(created, ["refs/heads/fine", "refs/heads/twin"], "{out:?}");
    for name in held.iter().copied().chain(["refs/tags/twin"]) {
        let kept = format!("refs/tool-kept/run-1/{}", name.strip_prefix("refs/").unwrap());
        assert!(out.kept.iter().any(|k| k.ref_name == kept && k.why == Why::NameTaken), "{name}: {out:?}");
    }
}

#[test]
fn a_switch_to_a_new_branch_with_a_taken_name_is_not_made() {
    if !switches() {
        return;
    }
    let run = Run::new();
    run.command(&["switch", "-qc", "v1"]);
    let new = run.commit("b.txt");
    let out = run.take();
    assert_eq!(out.index_left, Some(Why::NameTaken), "{out:?}");
    assert!(out.created.is_empty() && out.head.is_none(), "{out:?}");
    assert_eq!(run.id("refs/tool-kept/run-1/HEAD"), new);
}

/// The included file changes while the change is prepared.
#[test]
fn a_change_of_an_included_settings_file_is_prepared_again() {
    for there in [true, false] {
        let run = Run::after(|ws| {
            // Outside the git folder: one inside it gets no private folder.
            done_with(&["config", "include.path", "../outer.cfg"], ws, &[]);
            std::fs::write(ws.join("outer.cfg"), "[include]\n\tpath = inner.cfg\n").unwrap();
        });
        let inner = run.ws.join("inner.cfg");
        if there {
            std::fs::write(&inner, "[x]\n\ty = 1\n").unwrap();
        }
        let new = run.commit("b.txt");
        let (out, prepared) = while_preparing(&run, |ws| {
            std::fs::write(ws.join("inner.cfg"), "[x]\n\ty = 2\n").unwrap();
        });
        assert!(out.index_updated && prepared == 2, "{there} {prepared}: {out:?}");
        assert_eq!(run.id("main"), new);
    }
}

#[test]
fn an_index_lock_held_for_a_moment_is_waited_for() {
    let run = Run::new();
    let new = run.commit("b.txt");
    let lock = run.git_dir.join("index.lock");
    BEFORE_LOCK.set(Some(Box::new(move || {
        std::fs::write(&lock, "theirs").unwrap();
        let lock = lock.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            std::fs::remove_file(lock).unwrap();
        });
    })));
    let out = run.take();
    BEFORE_LOCK.set(None);
    assert!(out.index_updated, "{out:?}");
    assert_eq!(run.id("main"), new);
}

/// A try that changed nothing is not recovered as one that had begun.
#[test]
fn a_failed_try_is_not_left_in_the_journal() {
    let run = Run::new();
    let new = run.commit("b.txt");
    let theirs = run.git_dir.join("refs/heads/main.lock");
    let lock = theirs.clone();
    BEFORE_LOCK.set(Some(Box::new(move || std::fs::write(&lock, "").unwrap())));
    let out = run.take();
    BEFORE_LOCK.set(None);
    assert_eq!(out.index_left, Some(Why::Refused), "{out:?}");
    std::fs::remove_file(theirs).unwrap();
    let journal = std::fs::read(run.private.run_dir.join("takeover.json")).unwrap();
    let journal: Journal = serde_json::from_slice(&journal).unwrap();
    assert!(journal.plan.is_none() && journal.lock.is_none(), "{journal:?}");
    // The owner brings the branch there themselves.
    run.owner(&["update-ref", "refs/heads/main", &new]);
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert!(out.moved.is_empty(), "{out:?}");
}

#[test]
fn a_disk_without_hard_links_is_found_before_the_work() {
    let run = Run::new();
    let old = run.id("main");
    let new = run.commit("b.txt");
    LINKS_FAIL.set(true);
    let out = run.take();
    LINKS_FAIL.set(false);
    assert!(out.nothing_taken.as_deref().is_some_and(|l| l.contains("hard link")), "{out:?}");
    let calls = CALLS.with_borrow(Clone::clone);
    assert!(!calls.iter().any(|c| c == "update-index" || c == "write-tree"), "{calls:?}");
    assert_eq!((run.id("main"), run.id("refs/tool-kept/run-1/HEAD")), (old, new), "{out:?}");
    let left: Vec<_> = std::fs::read_dir(&run.git_dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(!left.iter().any(|n| n.to_string_lossy().starts_with("tool-") || n == "index.lock"), "{left:?}");
}

/// A switch with no new index is done with the switch: nothing is asked again
/// and nothing goes back.
#[test]
fn a_finished_switch_without_an_index_is_left() {
    if !switches() {
        return;
    }
    let run = Run::new();
    let old = run.id("main");
    run.command(&["symbolic-ref", "HEAD", "refs/heads/side"]);
    STOP_AT.set(Some(Step::Index));
    run.take();
    STOP_AT.set(None);
    assert!(run.git_dir.join("index.lock").exists());
    let other = run.ws.parent().unwrap().join("other");
    run.owner(&["worktree", "add", "-q", other.to_str().unwrap(), "main"]);
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert!(out.left_behind.is_empty(), "{out:?}");
    assert_eq!((run.owner(&["symbolic-ref", "HEAD"]), run.id("main")), ("refs/heads/side".into(), old), "{out:?}");
    assert!(!run.git_dir.join("index.lock").exists());
}

/// The branch switched to, rebased in another worktree while the gateway was
/// down. Also where the owner removed TOOL's lock.
#[test]
fn a_branch_rebased_in_another_worktree_is_not_moved_back() {
    if !switches() {
        return;
    }
    for lock_gone in [false, true] {
        let run = Run::new();
        run.command(&["switch", "-q", "side"]);
        let new = run.commit("b.txt");
        STOP_AT.set(Some(Step::Index));
        run.take();
        STOP_AT.set(None);
        let other = run.ws.parent().unwrap().join("other");
        run.owner(&["worktree", "add", "-q", "--detach", other.to_str().unwrap()]);
        let rebase = run.git_dir.join("worktrees/other/rebase-merge");
        std::fs::create_dir_all(&rebase).unwrap();
        std::fs::write(rebase.join("head-name"), "refs/heads/side\n").unwrap();
        if lock_gone {
            std::fs::remove_file(run.git_dir.join("index.lock")).unwrap();
        }
        let out = recover(&run.private.run_dir, &run.git_dir);
        let named = |l: &String| l.contains("refs/heads/side") && l.contains("rebase or bisect");
        assert!(out.left_behind.iter().any(named), "{lock_gone}: {out:?}");
        // The branch stays; HEAD goes back to where the staging area is from.
        assert_eq!((run.id("side"), run.owner(&["symbolic-ref", "HEAD"])), (new, "refs/heads/main".into()), "{lock_gone}: {out:?}");
        assert!(!run.git_dir.join("index.lock").exists(), "{lock_gone}");
    }
}

#[test]
fn a_new_branch_checked_out_in_another_worktree_is_not_taken_away() {
    if !switches() {
        return;
    }
    let run = Run::new();
    run.command(&["switch", "-qc", "topic"]);
    let new = run.commit("b.txt");
    STOP_AT.set(Some(Step::Index));
    run.take();
    STOP_AT.set(None);
    let other = run.ws.parent().unwrap().join("other");
    run.owner(&["worktree", "add", "-q", "-f", other.to_str().unwrap(), "topic"]);
    let out = recover(&run.private.run_dir, &run.git_dir);
    let named = |l: &String| l.contains("refs/heads/topic") && l.contains("another worktree");
    assert!(out.left_behind.iter().any(named), "{out:?}");
    assert_eq!((run.id("topic"), run.owner(&["symbolic-ref", "HEAD"])), (new, "refs/heads/main".into()), "{out:?}");
    assert!(!run.git_dir.join("index.lock").exists());
}

#[test]
fn a_lock_that_could_not_be_removed_stays_in_the_journal() {
    let run = Run::new();
    run.commit("b.txt");
    let theirs = run.git_dir.join("refs/heads/main.lock");
    let lock = theirs.clone();
    BEFORE_LOCK.set(Some(Box::new(move || std::fs::write(&lock, "").unwrap())));
    UNLOCK_FAILS.set(true);
    let out = run.take();
    UNLOCK_FAILS.set(false);
    BEFORE_LOCK.set(None);
    std::fs::remove_file(theirs).unwrap();
    // Left for the next start, and the command still gets its line.
    assert!(out.folder_kept.is_some() && !out.kept.is_empty(), "{out:?}");
    assert!(!run.private.run_dir.join("kept").exists() && is_unfinished(&run), "{out:?}");
    assert!(run.git_dir.join("index.lock").exists());
    let journal = std::fs::read(run.private.run_dir.join("takeover.json")).unwrap();
    let journal: Journal = serde_json::from_slice(&journal).unwrap();
    assert!(journal.lock.is_some(), "{journal:?}");
    let lines = gateway_start(&run);
    assert!(!run.git_dir.join("index.lock").exists(), "{lines:?}");
    assert!(run.private.run_dir.join("kept").exists() && !is_unfinished(&run), "{lines:?}");
}

#[test]
fn an_include_that_appears_while_the_files_are_read_is_listed() {
    let run = Run::after(|ws| {
        done_with(&["config", "include.path", "../outer.cfg"], ws, &[]);
        std::fs::write(ws.join("outer.cfg"), "[x]\n\ty = 1\n").unwrap();
    });
    let new = run.commit("b.txt");
    let outer = run.ws.join("outer.cfg");
    let read = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = read.clone();
    BETWEEN_LISTS.set(Some(Box::new(move || {
        std::fs::write(&outer, "[include]\n\tpath = inner.cfg\n").unwrap();
        count.set(count.get() + 1);
    })));
    let out = run.take();
    BETWEEN_LISTS.set(None);
    assert!(out.index_updated && read.get() == 2, "{}: {out:?}", read.get());
    assert_eq!(run.id("main"), new);
}
#[test]
fn a_run_gets_read_only_git_where_nothing_could_be_taken_over() {
    let run = Run::new();
    assert_eq!(why_read_only_git(&run.ws), None);
    GIT_VERSION.set(Some("git version 2.34.1"));
    let old = why_read_only_git(&run.ws);
    GIT_VERSION.set(None);
    assert!(old.is_some_and(|l| l.contains("2.36")), "{old:?}");
    run.owner(&["config", "include.path", "%(prefix)/no-such-settings-of-a-test"]);
    let said = why_read_only_git(&run.ws);
    assert!(said.is_some_and(|l| l.contains("cannot follow")), "{said:?}");
}

/// What `can_lock` leaves when the gateway is killed in it.
#[test]
fn recovery_removes_an_empty_probe_file() {
    let run = Run::new();
    let (first, second) = (run.git_dir.join("tool-link-run-1"), run.git_dir.join("tool-link-run-1-2"));
    std::fs::write(&first, "").unwrap();
    std::fs::write(&second, "not TOOL's").unwrap();
    recover(&run.private.run_dir, &run.git_dir);
    assert!(!first.exists() && second.exists());
}

/// The run's commit, on `main`.
fn committed() -> (Run, String) {
    let run = Run::new();
    let new = run.commit("b.txt");
    (run, new)
}

fn fail(calls: &[(&str, bool)]) {
    FAILING.set(calls.iter().map(|(needle, made)| (needle.to_string(), *made)).collect());
}

#[test]
fn a_new_commit_whose_entries_cannot_be_listed_is_held() {
    let (run, new) = committed();
    let before = run.id("main");
    fail(&[(new.as_str(), false)]);
    let out = run.take();
    assert!(FAILING.with_borrow(Vec::is_empty), "the listing was not asked for");
    assert_eq!(run.id("main"), before, "{out:?}");
    assert!(out.kept.iter().any(|k| k.id == new && k.why == Why::NotChecked), "{out:?}");
    assert!(out.left_behind.iter().any(|l| l.contains("could not be checked for submodule entries")), "{out:?}");
    assert!(!out.left_behind.iter().any(|l| l.contains("of a submodule entry")), "{out:?}");
}

#[test]
fn a_tag_of_a_file_is_taken_over() {
    let run = Run::new();
    let blob = run.command_with(&["hash-object", "-w", "--stdin"], b"x\n");
    run.command(&["tag", "file", &blob]);
    let out = run.take();
    assert_eq!(run.id("refs/tags/file"), blob, "{out:?}");
}

#[test]
fn an_unmerged_staging_area_is_left_as_it_is() {
    let run = Run::after(|ws| {
        std::fs::write(ws.join("a.txt"), "stashed\n").unwrap();
        done_with(&["stash", "push", "-q"], ws, &[]);
        std::fs::write(ws.join("a.txt"), "other\n").unwrap();
        done_with(&["commit", "-qam", "two"], ws, &[]);
        assert!(!host_git(&["stash", "pop", "-q"], ws, &[]).status.success(), "a conflict");
    });
    assert_ne!(run.owner(&["ls-files", "-u"]), "");
    std::fs::write(run.ws.join("a.txt"), "resolved\n").unwrap();
    run.command(&["add", "a.txt"]);
    run.command(&["commit", "-qm", "three"]);
    let new = run.command(&["rev-parse", "HEAD"]);
    held(&run, &new, Why::IndexNotKept);
    assert_ne!(run.owner(&["ls-files", "-u"]), "");
}

#[test]
fn a_staging_area_that_cannot_be_copied_is_left_as_it_is() {
    let (run, new) = committed();
    fail(&[("copy-of-the-index", false)]);
    held(&run, &new, Why::IndexNotKept);
    run.usable();
}

#[test]
fn without_the_ref_that_holds_the_old_staging_area_no_new_one_goes_in() {
    let run = Run::after(|ws| {
        std::fs::write(ws.join("c.txt"), "c\n").unwrap();
        done_with(&["add", "c.txt"], ws, &[]);
    });
    let new = run.commit("b.txt");
    fail(&[("index-before", false)]);
    held(&run, &new, Why::IndexNotKept);
    assert_eq!(run.owner(&["for-each-ref", "refs/tool-kept/run-1/index-before"]), "");
}

#[test]
fn a_change_that_reported_a_failure_is_changed_back_or_named() {
    let forward = "update refs/heads/main ";
    for back_fails in [false, true] {
        let (run, new) = committed();
        let before = run.id("main");
        fail(&[(forward, true), (forward, false)][..if back_fails { 2 } else { 1 }]);
        let out = run.take();
        FAILING.set(Vec::new());
        assert!(out.kept.iter().any(|k| k.id == new && k.why == Why::Refused), "{out:?}");
        let named = out.left_behind.iter().any(|l| l.contains("refs/heads/main was changed and could not be changed back"));
        assert_eq!(named, back_fails, "{out:?}");
        assert_eq!(run.id("main"), if back_fails { new } else { before }, "{out:?}");
        assert!(out.moved.is_empty(), "{out:?}");
    }
}

#[test]
fn a_worktree_added_meanwhile_keeps_its_branch() {
    let run = Run::new();
    let other = run.ws.parent().unwrap().join("other");
    let side = run.id("side");
    let tree = run.command(&["rev-parse", "HEAD^{tree}"]);
    let new = run.command(&["commit-tree", &tree, "-m", "two", "-p", &side]);
    run.command(&["update-ref", "refs/heads/side", &new]);
    let ws = run.ws.clone();
    let add = move || {
        done_with(&["worktree", "add", "-q", other.to_str().unwrap(), "side"], &ws, &[]);
    };
    MEANWHILE.set(Some((Step::Others, Box::new(add))));
    let out = run.take();
    assert_eq!(whys(&out), [("heads/side".into(), Why::OtherWorktree)], "{out:?}");
    assert_eq!(run.id("side"), side);
}

/// Another program's lock in place of TOOL's, right before the rename.
fn replace_the_lock(run: &Run) {
    let lock = run.git_dir.join("index.lock");
    let replace = move || {
        std::fs::remove_file(&lock).unwrap();
        std::fs::write(&lock, "another's").unwrap();
    };
    MEANWHILE.set(Some((Step::Index, Box::new(replace))));
}

#[test]
fn a_lock_that_is_no_longer_tools_is_not_made_the_index() {
    let (run, new) = committed();
    replace_the_lock(&run);
    held(&run, &new, Why::IndexLocked);
    assert_eq!(std::fs::read(run.git_dir.join("index.lock")).unwrap(), b"another's");
}

#[test]
fn a_finished_change_does_not_make_another_lock_the_index() {
    let (run, new) = committed();
    let before = run.id("main");
    STOP_AT.set(Some(Step::Index));
    run.take();
    STOP_AT.set(None);
    let index = std::fs::read(run.git_dir.join("index")).unwrap();
    replace_the_lock(&run);
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert_eq!(std::fs::read(run.git_dir.join("index")).unwrap(), index, "{out:?}");
    assert_eq!(std::fs::read(run.git_dir.join("index.lock")).unwrap(), b"another's");
    assert!(!out.index_updated && out.left_behind.iter().any(|l| l.contains("index lock was gone")), "{out:?}");
    // Not left moved with the staging area from before: put back and held.
    assert_eq!(run.id("main"), before, "{out:?}");
    assert!(out.kept.iter().any(|k| k.id == new), "{out:?}");
}

/// Stopped after the old staging area was held and before the new one went in.
#[test]
fn recovery_that_puts_the_index_in_says_where_the_old_one_is_held() {
    for step in [Step::Refs, Step::Index] {
        let run = Run::after(|ws| {
            std::fs::write(ws.join("c.txt"), "c\n").unwrap();
            done_with(&["add", "c.txt"], ws, &[]);
        });
        run.commit("b.txt");
        STOP_AT.set(Some(step));
        run.take();
        STOP_AT.set(None);
        let out = recover(&run.private.run_dir, &run.git_dir);
        assert!(out.index_updated, "{step:?}: {out:?}");
        assert_eq!(out.index_before.as_deref(), Some("refs/tool-kept/run-1/index-before"), "{step:?}: {out:?}");
    }
}

#[test]
fn recovery_that_cannot_hold_the_old_staging_area_puts_no_index_in() {
    let run = Run::after(|ws| {
        std::fs::write(ws.join("c.txt"), "c\n").unwrap();
        done_with(&["add", "c.txt"], ws, &[]);
    });
    let old = run.id("main");
    run.commit("b.txt");
    let tree = run.owner(&["write-tree"]);
    STOP_AT.set(Some(Step::Refs));
    run.take();
    STOP_AT.set(None);
    let index = std::fs::read(run.git_dir.join("index")).unwrap();
    fail(&[("index-before", false)]);
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert!(FAILING.with_borrow(Vec::is_empty), "{out:?}");
    assert!(!out.index_updated && out.index_before.is_none(), "{out:?}");
    assert_eq!(std::fs::read(run.git_dir.join("index")).unwrap(), index, "{out:?}");
    assert_eq!(run.id("main"), old, "{out:?}");
    assert!(out.left_behind.iter().any(|l| l.contains(&tree) && l.contains("not replaced")), "{out:?}");
    assert!(!run.git_dir.join("index.lock").exists());
}

/// The first commit looked at has a folder too large to read, which leaves
/// git's answer half read. The next one is asked about all the same.
#[test]
fn after_a_folder_that_cannot_be_read_the_next_commit_is_still_checked() {
    let run = Run::new();
    let head = run.id("HEAD");
    let blob = run.command_with(&["hash-object", "-w", "--stdin"], b"x\n");
    let name = "n".repeat(200);
    let entries: String = (0..MAX_SMALL / 200 + 1).map(|n| format!("100644 blob {blob}\t{name}{n:07}\n")).collect();
    let large = run.command_with(&["mktree"], entries.as_bytes());
    let small = run.command(&["rev-parse", "HEAD^{tree}"]);
    let commit = |tree: &str, message: String| run.command(&["commit-tree", tree, "-p", &head, "-m", &message]);
    // Commits are looked at in the order of their ids.
    let first = (0..).map(|n| commit(&large, format!("large {n}"))).find(|id| id.as_str() < "8").unwrap();
    let second = (0..).map(|n| commit(&small, format!("small {n}"))).find(|id| *id > first).unwrap();
    run.command(&["update-ref", "refs/heads/large", &first]);
    run.command(&["update-ref", "refs/heads/small", &second]);
    let out = run.take();
    assert_eq!(run.id("small"), second, "{out:?}");
    assert!(out.kept.iter().any(|k| k.id == first && k.why == Why::NotChecked), "{out:?}");
}

#[test]
fn recovery_offers_no_merge_for_a_submodule_change_or_an_unchecked_commit() {
    for unchecked in [false, true] {
        let run = Run::new();
        let new = if unchecked {
            run.commit("b.txt")
        } else {
            let id = run.id("HEAD");
            run.command(&["update-index", "--add", "--cacheinfo", &format!("160000,{id},sub")]);
            run.command(&["commit", "-qm", "sub"]);
            run.command(&["rev-parse", "HEAD"])
        };
        if unchecked {
            fail(&[(new.as_str(), false)]);
        }
        let out = recover(&run.private.run_dir, &run.git_dir);
        assert!(FAILING.with_borrow(Vec::is_empty), "{out:?}");
        let head = out.kept.iter().find(|k| k.ref_name == "refs/tool-kept/run-1/HEAD");
        assert!(head.is_some_and(|k| k.id == new && k.command.is_none()), "{unchecked}: {out:?}");
    }
}

/// `apart`: the branch HEAD stands on moves too, so the switch is a call of
/// its own.
#[test]
fn a_switch_that_reported_a_failure_is_switched_back_first() {
    if !switches() {
        return;
    }
    for apart in [false, true] {
        let run = Run::new();
        let old = run.id("main");
        if apart {
            run.commit("a2.txt");
        }
        run.command(&["switch", "-qc", "topic"]);
        let new = run.commit("b.txt");
        fail(&[("symref-update", true)]);
        let out = run.take();
        assert!(FAILING.with_borrow(Vec::is_empty), "{apart}: {out:?}");
        assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), "refs/heads/main", "{apart}: {out:?}");
        assert_eq!(run.owner(&["for-each-ref", "refs/heads/topic"]), "", "{apart}: {out:?}");
        assert_eq!(run.id("main"), old, "{apart}: {out:?}");
        assert!(out.created.is_empty() && out.moved.is_empty() && out.head.is_none(), "{apart}: {out:?}");
        assert!(out.kept.iter().any(|k| k.id == new), "{apart}: {out:?}");
        run.usable();
    }
}

/// HEAD was switched and nothing shows that TOOL did it.
#[test]
fn a_switch_the_log_does_not_show_is_left_where_it_is() {
    if !switches() {
        return;
    }
    for apart in [false, true] {
        let run = Run::new();
        let old = run.id("main");
        if apart {
            run.commit("a2.txt");
        }
        run.command(&["switch", "-qc", "topic"]);
        let new = run.commit("b.txt");
        fail(&[("symref-update", true)]);
        NO_HEAD_LOG.set(true);
        let out = run.take();
        NO_HEAD_LOG.set(false);
        assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), "refs/heads/topic", "{apart}: {out:?}");
        assert_eq!((run.id("topic"), run.id("main")), (new, old), "{apart}: {out:?}");
        let named = |l: &String| l.contains("refs/heads/topic") && l.contains("HEAD stands on it");
        assert!(out.left_behind.iter().any(named), "{apart}: {out:?}");
        let journal = std::fs::read(run.private.run_dir.join("takeover.json")).unwrap();
        let journal: Journal = serde_json::from_slice(&journal).unwrap();
        assert!(journal.unsettled, "{apart}: {journal:?}");
    }
}

/// `side` has a commit of its own, so that a switch to it changes the files.
fn with_side_apart() -> Run {
    Run::after(|ws| {
        done_with(&["switch", "-q", "side"], ws, &[]);
        std::fs::write(ws.join("s.txt"), "s\n").unwrap();
        done_with(&["add", "s.txt"], ws, &[]);
        done_with(&["commit", "-qm", "on side"], ws, &[]);
        done_with(&["switch", "-q", "main"], ws, &[]);
    })
}

#[test]
fn a_switch_to_an_unchanged_branch_the_log_does_not_show_is_named() {
    if !switches() {
        return;
    }
    for apart in [false, true] {
        let run = with_side_apart();
        let old = run.id("main");
        if apart {
            run.commit("b.txt");
        }
        run.command(&["switch", "-q", "side"]);
        fail(&[("symref-update", true)]);
        NO_HEAD_LOG.set(true);
        let out = run.take();
        NO_HEAD_LOG.set(false);
        assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), "refs/heads/side", "{apart}: {out:?}");
        assert_eq!(run.id("main"), old, "{apart}: {out:?}");
        assert!(out.head.is_none() && out.moved.is_empty(), "{apart}: {out:?}");
        assert!(out.left_behind.iter().any(|l| l.contains("HEAD was left on refs/heads/side")), "{apart}: {out:?}");
        assert!(out.left_behind.iter().any(|l| l.contains("check `git status`")), "{apart}: {out:?}");
        let journal = std::fs::read(run.private.run_dir.join("takeover.json")).unwrap();
        let journal: Journal = serde_json::from_slice(&journal).unwrap();
        assert!(journal.unsettled, "{apart}: {journal:?}");
    }
}

/// The index cannot go in and HEAD cannot be switched back.
#[test]
fn a_branch_head_stays_on_is_not_taken_away_when_the_index_cannot_go_in() {
    if !switches() {
        return;
    }
    for apart in [false, true] {
        let run = Run::new();
        let old = run.id("main");
        if apart {
            run.commit("a2.txt");
        }
        run.command(&["switch", "-qc", "topic"]);
        let new = run.commit("b.txt");
        let git_dir = run.git_dir.clone();
        let happen = move || {
            std::fs::write(git_dir.join("HEAD.lock"), "").unwrap();
            std::fs::remove_file(git_dir.join("index.lock")).unwrap();
            std::fs::write(git_dir.join("index.lock"), "another's").unwrap();
        };
        MEANWHILE.set(Some((Step::Index, Box::new(happen))));
        let out = run.take();
        std::fs::remove_file(run.git_dir.join("HEAD.lock")).unwrap();
        assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), "refs/heads/topic", "{apart}: {out:?}");
        assert_eq!((run.id("topic"), run.id("main")), (new, old), "{apart}: {out:?}");
        let named = |l: &String| l.contains("refs/heads/topic") && l.contains("HEAD stands on it");
        assert!(out.left_behind.iter().any(named), "{apart}: {out:?}");
        let journal = std::fs::read(run.private.run_dir.join("takeover.json")).unwrap();
        let journal: Journal = serde_json::from_slice(&journal).unwrap();
        assert!(journal.unsettled, "{apart}: {journal:?}");
    }
}

/// The index cannot go in, and HEAD cannot be switched back from a branch the
/// run did not change.
#[test]
fn a_head_that_cannot_be_switched_back_is_named() {
    if !switches() {
        return;
    }
    let run = with_side_apart();
    run.command(&["switch", "-q", "side"]);
    let git_dir = run.git_dir.clone();
    let happen = move || {
        std::fs::write(git_dir.join("HEAD.lock"), "").unwrap();
        std::fs::remove_file(git_dir.join("index.lock")).unwrap();
        std::fs::write(git_dir.join("index.lock"), "another's").unwrap();
    };
    MEANWHILE.set(Some((Step::Index, Box::new(happen))));
    let out = run.take();
    std::fs::remove_file(run.git_dir.join("HEAD.lock")).unwrap();
    assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), "refs/heads/side", "{out:?}");
    let named = |l: &String| l.contains("HEAD was left on refs/heads/side") && l.contains("could not be switched back");
    assert!(out.left_behind.iter().any(named), "{out:?}");
    let journal = std::fs::read(run.private.run_dir.join("takeover.json")).unwrap();
    let journal: Journal = serde_json::from_slice(&journal).unwrap();
    assert!(journal.unsettled, "{journal:?}");
}

#[test]
fn what_cannot_be_read_after_an_undo_is_not_listed_as_taken_over() {
    let (run, new) = committed();
    replace_the_lock(&run);
    UNREAD_AFTER_UNDO.set(true);
    let out = run.take();
    UNREAD_AFTER_UNDO.set(false);
    assert!(out.moved.is_empty() && out.created.is_empty() && out.head.is_none(), "{out:?}");
    assert!(out.left_behind.iter().any(|l| l.contains("check `git status`")), "{out:?}");
    assert!(out.kept.iter().any(|k| k.id == new), "{out:?}");
    let journal = std::fs::read(run.private.run_dir.join("takeover.json")).unwrap();
    let journal: Journal = serde_json::from_slice(&journal).unwrap();
    assert!(journal.unsettled, "{journal:?}");
    assert!(!run.private.run_dir.join("kept").exists() && is_unfinished(&run), "{out:?}");
    let lines = gateway_start(&run);
    assert!(run.private.run_dir.join("kept").exists() && !is_unfinished(&run), "{lines:?}");
}

#[test]
fn a_switch_that_cannot_be_read_after_an_undo_is_not_listed() {
    if !switches() {
        return;
    }
    let run = with_side_apart();
    run.command(&["switch", "-q", "side"]);
    replace_the_lock(&run);
    UNREAD_AFTER_UNDO.set(true);
    let out = run.take();
    UNREAD_AFTER_UNDO.set(false);
    assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), "refs/heads/main", "{out:?}");
    assert!(out.head.is_none(), "{out:?}");
}

/// The run moved `main` and switched to a branch at the same commit. TOOL's
/// line for `main` ends at that commit but does not start at it.
#[test]
fn recovery_between_the_calls_needs_the_line_to_start_at_the_old_branch() {
    if !switches() {
        return;
    }
    let run = Run::new();
    let old = run.id("main");
    let new = run.commit("b.txt");
    run.command(&["branch", "-f", "side", "HEAD"]);
    run.command(&["switch", "-q", "side"]);
    STOP_AT.set(Some(Step::Head));
    run.take();
    STOP_AT.set(None);
    std::fs::remove_file(run.git_dir.join("index.lock")).unwrap();
    // Written as a file: `git symbolic-ref` adds its own line to the log.
    std::fs::write(run.git_dir.join("HEAD"), "ref: refs/heads/side\n").unwrap();
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), "refs/heads/side", "{out:?}");
    assert_eq!((run.id("side"), run.id("main")), (new, old), "{out:?}");
    assert!(out.left_behind.iter().any(|l| l.contains("HEAD was left on refs/heads/side")), "{out:?}");
}

/// TOOL's line for `main` starts where `main` is again, and ends elsewhere than
/// HEAD: the owner put `main` back and switched, neither with a line.
#[test]
fn recovery_between_the_calls_needs_the_line_to_end_where_head_is() {
    if !switches() {
        return;
    }
    let run = with_side_apart();
    let old = run.id("main");
    run.commit("b.txt");
    run.command(&["switch", "-q", "side"]);
    STOP_AT.set(Some(Step::Head));
    run.take();
    STOP_AT.set(None);
    std::fs::remove_file(run.git_dir.join("index.lock")).unwrap();
    std::fs::write(run.git_dir.join("refs/heads/main"), format!("{old}\n")).unwrap();
    // Written as a file: `git symbolic-ref` adds its own line to the log.
    std::fs::write(run.git_dir.join("HEAD"), "ref: refs/heads/side\n").unwrap();
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), "refs/heads/side", "{out:?}");
    assert!(out.left_behind.iter().any(|l| l.contains("HEAD was left on refs/heads/side")), "{out:?}");
}

/// Whatever git writes to HEAD's log with the owner's logs off, the switch ends
/// in one of two ways: undone, or left and named with its branch.
#[test]
fn a_failed_switch_with_the_owners_logs_off_ends_undone_or_named() {
    if !switches() {
        return;
    }
    for apart in [false, true] {
        let run = Run::new();
        run.owner(&["config", "core.logAllRefUpdates", "false"]);
        if apart {
            run.commit("a2.txt");
        }
        run.command(&["switch", "-qc", "topic"]);
        let new = run.commit("b.txt");
        fail(&[("symref-update", true)]);
        let out = run.take();
        assert!(FAILING.with_borrow(Vec::is_empty), "{apart}: {out:?}");
        if run.owner(&["symbolic-ref", "HEAD"]) == "refs/heads/main" {
            assert_eq!(run.owner(&["for-each-ref", "refs/heads/topic"]), "", "{apart}: {out:?}");
        } else {
            assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), "refs/heads/topic", "{apart}: {out:?}");
            assert_eq!(run.id("topic"), new, "{apart}: {out:?}");
            let named = |l: &String| l.contains("refs/heads/topic") && l.contains("HEAD stands on it");
            assert!(out.left_behind.iter().any(named), "{apart}: {out:?}");
        }
    }
}

/// The owner goes to the branch of the run themselves after a crash.
#[test]
fn recovery_leaves_head_where_the_owner_went() {
    if !switches() {
        return;
    }
    let run = Run::new();
    run.command(&["switch", "-qc", "topic"]);
    let new = run.commit("b.txt");
    STOP_AT.set(Some(Step::Index));
    run.take();
    STOP_AT.set(None);
    std::fs::remove_file(run.git_dir.join("index.lock")).unwrap();
    run.owner(&["symbolic-ref", "-m", "away", "HEAD", "refs/heads/main"]);
    run.owner(&["symbolic-ref", "-m", "back", "HEAD", "refs/heads/topic"]);
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert_eq!((run.owner(&["symbolic-ref", "HEAD"]), run.id("topic")), ("refs/heads/topic".into(), new), "{out:?}");
    let head = |l: &String| l.contains("HEAD was left on refs/heads/topic");
    let branch = |l: &String| l.contains("refs/heads/topic was left") && l.contains("HEAD stands on it");
    assert!(out.left_behind.iter().any(head) && out.left_behind.iter().any(branch), "{out:?}");
}

/// Stopped between the two calls, where the last line of HEAD's log is TOOL's
/// although the switch to `side` is the owner's.
#[test]
fn recovery_between_the_calls_leaves_the_owners_switch() {
    if !switches() {
        return;
    }
    let run = Run::after(|ws| {
        done_with(&["switch", "-q", "side"], ws, &[]);
        std::fs::write(ws.join("s.txt"), "s\n").unwrap();
        done_with(&["add", "s.txt"], ws, &[]);
        done_with(&["commit", "-qm", "on side"], ws, &[]);
        done_with(&["switch", "-q", "main"], ws, &[]);
    });
    let (old, side) = (run.id("main"), run.id("side"));
    run.commit("b.txt");
    run.command(&["switch", "-q", "side"]);
    STOP_AT.set(Some(Step::Head));
    run.take();
    STOP_AT.set(None);
    std::fs::remove_file(run.git_dir.join("index.lock")).unwrap();
    run.owner(&["symbolic-ref", "HEAD", "refs/heads/side"]);
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert_eq!(run.owner(&["symbolic-ref", "HEAD"]), "refs/heads/side", "{out:?}");
    assert_eq!((run.id("main"), run.id("side")), (old, side), "{out:?}");
    assert!(out.left_behind.iter().any(|l| l.contains("HEAD was left on refs/heads/side")), "{out:?}");
}

#[test]
fn a_change_that_could_not_be_changed_back_stays_in_the_journal() {
    let (run, _) = committed();
    let forward = "update refs/heads/main ";
    fail(&[(forward, true), (forward, false)]);
    run.take();
    let journal = std::fs::read(run.private.run_dir.join("takeover.json")).unwrap();
    let journal: Journal = serde_json::from_slice(&journal).unwrap();
    assert!(journal.plan.is_some() && journal.unsettled, "{journal:?}");
    let out = recover(&run.private.run_dir, &run.git_dir);
    let unsure = "an unfinished change: check `git status` before the next commit";
    assert!(out.left_behind.iter().any(|l| l == unsure), "{out:?}");
    // A journal from before the flag is still read.
    let old: Journal = serde_json::from_str(r#"{"step":"Objects","lock":null,"plan":null}"#).unwrap();
    assert!(!old.unsettled);
}

#[test]
fn no_command_is_given_for_a_switch_to_an_unchecked_commit() {
    if !switches() {
        return;
    }
    let run = Run::new();
    run.command(&["switch", "-qc", "topic"]);
    let new = run.commit("b.txt");
    fail(&[(new.as_str(), false)]);
    let out = run.take();
    assert_eq!(out.index_left, Some(Why::NotChecked), "{out:?}");
    assert!(out.kept.iter().all(|k| k.command.is_none()), "{out:?}");
    assert!(out.not_applied.iter().any(|n| n.what.contains("switch") && n.command.is_none()), "{out:?}");
}

#[cfg(unix)]
#[path = "linux_tests.rs"]
mod linux;

#[test]
fn the_tests_git_reads_no_global_or_system_settings() {
    let run = Run::new();
    let scopes = run.owner(&["config", "--list", "--show-scope"]);
    assert!(scopes.lines().all(|l| l.starts_with("local") || l.starts_with("command")), "{scopes}");
}

/// A repository with a filter driver in its settings.
fn with_a_filter() -> Run {
    Run::after(|ws| {
        done_with(&["config", "filter.x.clean", "cat"], ws, &[]);
    })
}

/// How often git read the filter names in `take`, and what each call carried.
fn reads_of(run: &Run) -> (Outcome, usize, Vec<Vec<String>>) {
    FILTER_READS.set(0);
    CARRIED.with_borrow_mut(Vec::clear);
    let out = run.take();
    (out, FILTER_READS.get(), CARRIED.with_borrow(Clone::clone))
}

#[test]
fn the_filter_names_are_read_once_and_every_call_carries_them() {
    let run = with_a_filter();
    let new = run.commit("b.txt");
    let (out, reads, carried) = reads_of(&run);
    assert_eq!(run.id("main"), new, "{out:?}");
    assert_eq!(reads, 1, "{out:?}");
    assert!(carried.len() > 10 && carried.iter().all(|c| c == &["filter.x.clean="]), "{carried:?}");
}

#[test]
fn the_filter_names_are_read_again_after_the_settings_change() {
    let run = with_a_filter();
    let new = run.commit("b.txt");
    let ws = run.ws.clone();
    MEANWHILE.set(Some((Step::Kept, Box::new(move || {
        done_with(&["config", "filter.y.clean", "cat"], &ws, &[]);
    }))));
    let (out, reads, carried) = reads_of(&run);
    assert_eq!(run.id("main"), new, "{out:?}");
    assert_eq!(reads, 2, "{out:?}");
    assert_eq!(carried.last().unwrap(), &["filter.x.clean=", "filter.y.clean="], "{carried:?}");
}

#[test]
fn settings_that_include_a_file_are_read_before_every_call() {
    let run = Run::after(|ws| {
        // Outside the repository: a file of the git folder cannot be included.
        std::fs::write(ws.parent().unwrap().join("more"), "[filter \"z\"]\n\tclean = cat\n").unwrap();
        done_with(&["config", "includeIf.onbranch:main.path", "../../more"], ws, &[]);
    });
    let new = run.commit("b.txt");
    let (out, reads, carried) = reads_of(&run);
    assert_eq!(run.id("main"), new, "{out:?}");
    assert_eq!(reads, carried.len(), "{out:?}");
    assert!(carried.iter().all(|c| c == &["filter.z.clean="]), "{carried:?}");
}

#[test]
fn a_setting_that_refuses_git_is_seen_during_a_take_over() {
    let run = with_a_filter();
    let old = run.id("main");
    run.commit("b.txt");
    let ws = run.ws.clone();
    MEANWHILE.set(Some((Step::Kept, Box::new(move || {
        done_with(&["config", "hook.h.command", "true"], &ws, &[]);
    }))));
    let out = run.take();
    assert!(MEANWHILE.with_borrow(Option::is_none), "{out:?}");
    assert!(out.moved.is_empty(), "{out:?}");
    assert!(out.nothing_taken.as_deref().is_some_and(|why| why.contains("defines a hook")), "{out:?}");
    run.owner(&["config", "--unset", "hook.h.command"]);
    assert_eq!(run.id("main"), old, "{out:?}");
}

/// A run whose commit has a file that the repository holds already, in an
/// object that no ref reaches; and the file of that object.
fn with_an_object_that_was_there() -> (Run, PathBuf) {
    let run = Run::new();
    let id = run.command_with(&["hash-object", "--stdin"], b"held\n");
    done_with(&["hash-object", "-w", "--stdin"], &run.ws, b"held\n");
    std::fs::write(run.ws.join("b.txt"), "held\n").unwrap();
    run.command(&["add", "b.txt"]);
    run.command(&["commit", "-qm", "two"]);
    let object = run.git_dir.join("objects").join(&id[..2]).join(&id[2..]);
    assert!(object.is_file(), "{id}");
    (run, object)
}

fn remove_object(object: &Path) {
    let mut permissions = std::fs::metadata(object).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(object, permissions).unwrap();
    std::fs::remove_file(object).unwrap();
}

#[test]
fn an_object_that_went_before_the_refs_move_takes_nothing_over() {
    // One that the repository held before, and one that this take-over brought.
    for brought in [false, true] {
        let (run, object) = if brought {
            let run = Run::new();
            run.commit("b.txt");
            let id = run.command(&["rev-parse", "HEAD:b.txt"]);
            let object = run.git_dir.join("objects").join(&id[..2]).join(&id[2..]);
            (run, object)
        } else {
            with_an_object_that_was_there()
        };
        let old = run.id("main");
        let gone = object.clone();
        MEANWHILE.set(Some((Step::Kept, Box::new(move || remove_object(&gone)))));
        let out = run.take();
        assert!(MEANWHILE.with_borrow(Option::is_none) && !object.exists(), "{brought}: {out:?}");
        assert_eq!(out.nothing_taken.as_deref(), Some(NOT_ALL_THERE), "{brought}: {out:?}");
        assert!(out.folder_kept.is_some() && out.kept.is_empty() && out.moved.is_empty(), "{brought}: {out:?}");
        assert_eq!(run.id("main"), old, "{brought}: {out:?}");
    }
}

#[test]
fn an_unfinished_change_is_not_finished_when_an_object_went() {
    let (run, object) = with_an_object_that_was_there();
    let old = run.id("main");
    STOP_AT.set(Some(Step::Refs));
    run.take();
    STOP_AT.set(None);
    assert_eq!(run.id("main"), old);
    remove_object(&object);
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert!(out.left_behind.iter().any(|l| l.contains("not in the repository")), "{out:?}");
    assert_eq!(run.id("main"), old, "{out:?}");
}

/// A take-over that stopped with the branch moved, the new staging area not yet
/// in and TOOL's lock in place; and the branch's value from before.
fn stopped_before_the_index(prepare: impl FnOnce(&Path)) -> (Run, String) {
    let run = Run::after(prepare);
    let old = run.id("main");
    let new = run.commit("b.txt");
    STOP_AT.set(Some(Step::Index));
    run.take();
    STOP_AT.set(None);
    assert_eq!(run.id("main"), new);
    assert!(run.git_dir.join("index.lock").exists());
    (run, old)
}

#[test]
fn an_unfinished_change_is_undone_when_git_cannot_be_asked() {
    // One case for each question that is asked before finishing.
    for (question, worktree) in [("rev-list", false), ("worktree", true)] {
        let (run, old) = stopped_before_the_index(|ws| {
            if worktree {
                done_with(&["worktree", "add", "-q", "../other", "side"], ws, &[]);
            }
        });
        FAILING.set(vec![(question.to_string(), false)]);
        let out = recover(&run.private.run_dir, &run.git_dir);
        assert!(FAILING.with_borrow(Vec::is_empty), "{question}: {out:?}");
        assert!(out.left_behind.iter().any(|l| l.contains("could not be checked")), "{question}: {out:?}");
        assert!(!run.git_dir.join("index.lock").exists(), "{question}: {out:?}");
        assert_eq!(run.id("main"), old, "{question}: {out:?}");
    }
}

/// What the owner is told of a run that could not be settled.
const SAID_OF_UNFINISHED: &str = "Git: an unfinished change could not be checked; a branch may hold the command's commit while your staging area is from before: check `git status` before the next commit.";

/// What a start of the gateway does with the runs it finds unfinished.
fn gateway_start(run: &Run) -> Vec<String> {
    let root = run.private.run_dir.parent().unwrap();
    end_unfinished_runs(root, unfinished_runs(root))
}

fn is_unfinished(run: &Run) -> bool {
    unfinished_runs(run.private.run_dir.parent().unwrap()).contains(&run.private.run_dir)
}

/// The one line of an unfinished run: it names the run's folder, and the
/// repository where the record could be read.
fn assert_says_unfinished(run: &Run, lines: &[String], record_read: bool, case: &str) {
    assert!(lines.len() == 1 && lines[0].starts_with(SAID_OF_UNFINISHED), "{case}: {lines:?}");
    let folder = format!(" Run folder: {}.", run.private.run_dir.display());
    let repository = format!(" Repository: {}.", run.git_dir.parent().unwrap().display());
    assert!(lines[0].contains(&folder), "{case}: {lines:?}");
    assert_eq!(lines[0].contains(&repository), record_read, "{case}: {lines:?}");
}

#[test]
fn a_branch_git_does_not_move_back_is_moved_at_the_next_start() {
    // The owner has something staged, so it is held before the index goes in.
    let (run, old) = stopped_before_the_index(|ws| {
        std::fs::write(ws.join("s.txt"), "s\n").unwrap();
        done_with(&["add", "s.txt"], ws, &[]);
    });
    let new = run.id("main");
    // Holding it, and then moving the branch back.
    FAILING.set(vec![("update-ref".to_string(), false); 2]);
    let lines = gateway_start(&run);
    assert!(FAILING.with_borrow(Vec::is_empty), "{lines:?}");
    assert_eq!(run.id("main"), new, "{lines:?}");
    assert!(!run.private.run_dir.join("kept").exists() && is_unfinished(&run), "{lines:?}");
    let lines = gateway_start(&run);
    assert_eq!(run.id("main"), old, "{lines:?}");
    assert!(run.private.run_dir.join("kept").exists() && !is_unfinished(&run), "{lines:?}");
}

#[test]
fn a_branch_is_not_moved_back_while_the_staging_area_cannot_be_listed() {
    // Where the refs can be read, and where they cannot at first.
    for failing in [&["ls-files"][..], &["ls-files", "for-each-ref"]] {
        let (run, _) = stopped_before_the_index(|_| {});
        let new = run.id("main");
        std::fs::rename(run.git_dir.join("index.lock"), run.git_dir.join("index")).unwrap();
        // Written again in another form: the same entries in other bytes.
        done_with(&["update-index", "--index-version", "4"], &run.ws, &[]);
        FAILING.set(failing.iter().map(|call| (call.to_string(), false)).collect());
        let lines = gateway_start(&run);
        assert!(FAILING.with_borrow(Vec::is_empty), "{failing:?}: {lines:?}");
        assert_eq!(run.id("main"), new, "{failing:?}: {lines:?}");
        assert!(is_unfinished(&run), "{failing:?}: {lines:?}");
        let lines = gateway_start(&run);
        assert_eq!(run.id("main"), new, "{failing:?}: {lines:?}");
        assert!(!is_unfinished(&run), "{failing:?}: {lines:?}");
    }
}

#[test]
fn a_failure_that_has_passed_is_settled_at_once() {
    let (run, old) = stopped_before_the_index(|_| {});
    FAILING.set(vec![("for-each-ref".to_string(), false)]);
    let lines = gateway_start(&run);
    assert!(FAILING.with_borrow(Vec::is_empty), "{lines:?}");
    assert_eq!(run.id("main"), old, "{lines:?}");
    assert!(!run.git_dir.join("index.lock").exists(), "{lines:?}");
    assert!(lines.len() == 1 && lines[0].contains("it could not be checked, so it was not finished"), "{lines:?}");
    assert!(run.private.run_dir.join("kept").exists() && !is_unfinished(&run), "{lines:?}");
}

#[test]
fn a_branch_whose_staging_area_is_in_is_not_moved_back() {
    let (run, _) = stopped_before_the_index(|_| {});
    let new = run.id("main");
    // As the take-over puts it in: the lock becomes the index.
    std::fs::rename(run.git_dir.join("index.lock"), run.git_dir.join("index")).unwrap();
    FAILING.set(vec![("for-each-ref".to_string(), false)]);
    let lines = gateway_start(&run);
    assert!(FAILING.with_borrow(Vec::is_empty), "{lines:?}");
    assert_eq!(run.id("main"), new, "{lines:?}");
    assert!(is_unfinished(&run), "{lines:?}");
}

#[test]
fn a_run_that_could_not_be_settled_is_looked_at_again() {
    let (run, old) = stopped_before_the_index(|_| {});
    let new = run.id("main");
    // Where the refs are, asked before and while they would be put back.
    FAILING.set(vec![("for-each-ref".to_string(), false); 2]);
    let lines = gateway_start(&run);
    assert!(FAILING.with_borrow(Vec::is_empty), "{lines:?}");
    assert_says_unfinished(&run, &lines, true, "refs not read");
    assert_eq!(run.id("main"), new);
    assert!(!run.git_dir.join("index.lock").exists(), "{lines:?}");
    assert!(!run.private.run_dir.join("kept").exists() && is_unfinished(&run), "{lines:?}");
    // No clearing up takes it, however late.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(365 * 24 * 3600);
    git_private::sweep(run.private.run_dir.parent().unwrap(), later, std::time::Duration::ZERO, 0);
    assert!(run.private.run_dir.join("takeover.json").exists());
    let lines = gateway_start(&run);
    assert_eq!(run.id("main"), old, "{lines:?}");
    assert!(run.private.run_dir.join("kept").exists() && !is_unfinished(&run), "{lines:?}");
}

#[test]
fn a_run_stays_unfinished_while_git_cannot_be_asked_at_all() {
    let (run, old) = stopped_before_the_index(|_| {});
    let new = run.id("main");
    let config = run.git_dir.join("config");
    let settings = std::fs::read(&config).unwrap();
    std::fs::write(&config, "[unclosed\n").unwrap();
    for start in 0..2 {
        let lines = gateway_start(&run);
        assert_says_unfinished(&run, &lines, true, "git not asked");
        assert!(!run.git_dir.join("index.lock").exists(), "{start}");
        assert!(!run.private.run_dir.join("kept").exists() && is_unfinished(&run), "{start}");
    }
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert!(out.nothing_taken.is_none() && out.folder_kept.is_none() && out.unfinished.is_some(), "{out:?}");
    std::fs::write(&config, settings).unwrap();
    assert_eq!(run.id("main"), new);
    let lines = gateway_start(&run);
    assert_eq!(run.id("main"), old, "{lines:?}");
    assert!(run.private.run_dir.join("kept").exists() && !is_unfinished(&run), "{lines:?}");
}

/// Two starts that find a run that cannot be opened: it is left as it is, with
/// one line each time.
fn stays_unfinished_over_two_starts(run: &Run, record_read: bool, case: &str) {
    for start in 0..2 {
        let lines = gateway_start(run);
        assert_says_unfinished(run, &lines, record_read, case);
        assert!(!run.private.run_dir.join("kept").exists() && is_unfinished(run), "{case}, start {start}");
    }
}

#[test]
fn a_begun_run_whose_repository_is_away_is_settled_when_it_is_back() {
    let (run, _) = stopped_before_the_index(|_| {});
    let new = run.id("main");
    let away = run.ws.with_file_name("away");
    std::fs::rename(&run.ws, &away).unwrap();
    stays_unfinished_over_two_starts(&run, true, "repository away");
    std::fs::rename(&away, &run.ws).unwrap();
    let lines = gateway_start(&run);
    assert_eq!(run.id("main"), new, "{lines:?}");
    assert!(!run.git_dir.join("index.lock").exists(), "{lines:?}");
    assert!(!is_unfinished(&run), "{lines:?}");
}

#[test]
fn a_begun_run_whose_journal_cannot_be_read_stays_unfinished() {
    let (run, _) = stopped_before_the_index(|_| {});
    let journal = run.private.run_dir.join("takeover.json");
    std::fs::write(&journal, "{").unwrap();
    stays_unfinished_over_two_starts(&run, true, "journal");
    assert_eq!(std::fs::read(&journal).unwrap(), b"{");
}

#[test]
fn a_begun_run_whose_record_cannot_be_read_stays_unfinished() {
    for case in ["unreadable record", "no record"] {
        let (run, _) = stopped_before_the_index(|_| {});
        let record = run.private.run_dir.join("record.json");
        if case == "no record" {
            std::fs::remove_file(&record).unwrap();
        } else {
            std::fs::write(&record, "{").unwrap();
        }
        stays_unfinished_over_two_starts(&run, false, case);
        assert!(run.private.run_dir.join("takeover.json").exists(), "{case}");
    }
}

#[test]
fn a_change_without_a_new_staging_area_is_not_moved_back() {
    let run = Run::new();
    run.command(&["commit", "-q", "--allow-empty", "-m", "empty"]);
    let old = run.id("main");
    STOP_AT.set(Some(Step::Index));
    run.take();
    STOP_AT.set(None);
    let new = run.id("main");
    assert_ne!(new, old);
    FAILING.set(vec![("for-each-ref".to_string(), false)]);
    let lines = gateway_start(&run);
    assert!(FAILING.with_borrow(Vec::is_empty), "{lines:?}");
    assert_eq!(run.id("main"), new, "{lines:?}");
    assert!(is_unfinished(&run), "{lines:?}");
}

#[test]
fn a_change_past_its_refs_is_not_moved_back() {
    let run = Run::new();
    let new = run.commit("b.txt");
    STOP_AT.set(Some(Step::Others));
    run.take();
    STOP_AT.set(None);
    assert_eq!(run.id("main"), new);
    // The staging area has changed since, so it is not the one that went in.
    std::fs::write(run.ws.join("c.txt"), "c\n").unwrap();
    done_with(&["add", "c.txt"], &run.ws, &[]);
    FAILING.set(vec![("for-each-ref".to_string(), false)]);
    let lines = gateway_start(&run);
    assert!(FAILING.with_borrow(Vec::is_empty), "{lines:?}");
    assert_eq!(run.id("main"), new, "{lines:?}");
    assert!(is_unfinished(&run), "{lines:?}");
}
