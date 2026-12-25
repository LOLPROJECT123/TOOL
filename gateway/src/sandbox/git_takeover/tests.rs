use super::*;
use crate::sandbox::git_private::{snapshot, Private, Seen, Settings};
use std::process::Command;

fn host_git(args: &[&str], dir: &Path, input: &[u8]) -> std::process::Output {
    let mut child = Command::new("git")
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
        std::fs::write(ws.join("a.txt"), "a\n").unwrap();
        done_with(&["add", "."], &ws, &[]);
        done_with(&["commit", "-qm", "one"], &ws, &[]);
        done_with(&["branch", "side"], &ws, &[]);
        done_with(&["tag", "v1"], &ws, &[]);
        prepare(&ws);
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
    assert!(calls.iter().all(|c| c == "ls-files" || c == "config"), "{calls:?}");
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
            if step == Step::Head && !switched {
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

#[test]
fn recovery_removes_the_runs_unfinished_pack_only() {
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
    STOP_AT.set(Some(Step::Index));
    run.take();
    STOP_AT.set(None);
    let index = std::fs::read(run.git_dir.join("index")).unwrap();
    replace_the_lock(&run);
    let out = recover(&run.private.run_dir, &run.git_dir);
    assert_eq!(std::fs::read(run.git_dir.join("index")).unwrap(), index, "{out:?}");
    assert_eq!(std::fs::read(run.git_dir.join("index.lock")).unwrap(), b"another's");
    assert!(!out.index_updated && out.left_behind.iter().any(|l| l.contains("index lock was gone")), "{out:?}");
    assert_eq!(run.id("main"), new);
}
