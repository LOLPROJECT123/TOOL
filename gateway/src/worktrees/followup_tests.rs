//! The common folder given to git, failures and leftovers that are reported,
//! exact worktree names, and links further down the git folder. Local folders
//! only; the machine's own git config is never changed.

use super::*;

fn git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", GIT_NULL_DEVICE)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=T", "-c", "user.email=t@local", "-c", "protocol.file.allow=always"])
        .args(args);
    let o = cmd.output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// A repository with one commit, in a folder under `root`.
fn repo(root: &Path, name: &str) -> PathBuf {
    let r = root.join(name);
    std::fs::create_dir(&r).unwrap();
    git(&r, &["init", "-q"]);
    std::fs::write(r.join("a.txt"), "a\n").unwrap();
    git(&r, &["add", "."]);
    // No upkeep in the background from setting up: it would still be at work
    // while the test writes under `.git` by hand.
    git(&r, &["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-q", "-m", "one"]);
    r
}

fn run(at: &GitAt, args: &[&str]) -> String {
    let o = hardened_git(at).unwrap().args(args).output().unwrap();
    assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn has_branch(repo: &Path, branch: &str) -> bool {
    !git(repo, &["branch", "--list", branch]).is_empty()
}

// ---- the common folder ----------------------------------------------------

#[test]
fn every_repository_git_is_given_the_checked_common_folder() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
    let sub = repo(root.path(), "lib");
    git(&r, &["submodule", "add", "-q", &sub.to_string_lossy().replace('\\', "/"), "dep"]);
    let cases = [
        (GitAt::repo(&r), r.join(".git")),
        (worktree_git_at(&r, &wt).unwrap(), r.join(".git")),
        (GitAt::repo(&r.join("dep")), r.join(".git/modules/dep")),
    ];
    for (at, common) in cases {
        let common = local_canonical(&common).unwrap();
        let cmd = hardened_git(&at).unwrap();
        let set = cmd.get_envs().find(|(k, _)| *k == "GIT_COMMON_DIR").and_then(|(_, v)| v);
        assert_eq!(set.map(PathBuf::from), Some(common.clone()));
        assert_eq!(local_canonical(Path::new(&run(&at, &["rev-parse", "--git-common-dir"]))).unwrap(), common);
        assert_eq!(run(&at, &["rev-parse", "--is-bare-repository"]), "false");
        run(&at, &["status", "--porcelain"]);
    }
    // Neither setting decides anything any more.
    git(&r, &["config", "core.bare", "true"]);
    std::fs::write(r.join("a.txt"), "changed\n").unwrap();
    assert!(run(&GitAt::repo(&r), &["diff", "HEAD"]).contains("+changed"));
}

#[test]
fn a_common_folder_from_the_environment_is_not_passed_on() {
    let given = vec![("GIT_COMMON_DIR".to_string(), "elsewhere".to_string())];
    assert!(crate::sandbox::scrubbed_host_env(given).is_empty());
}

// ---- failures are said ----------------------------------------------------

#[test]
fn a_failed_git_is_an_error_and_the_files_are_not_counted() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    create_worktree(&r, "t", None).unwrap();
    assert_eq!(diff_worktree(&r, "t").unwrap().diff, "");
    std::fs::write(r.join(".git/worktrees/t/index"), "not an index").unwrap();
    let e = diff_worktree(&r, "t").unwrap_err().to_string();
    assert!(e.contains("could not be compared: git diff failed"), "{e}");
    let listed = list_worktrees(&r).unwrap();
    let info = listed.iter().find(|w| w.task_id == "t").unwrap();
    assert_eq!(info.dirty_files, None);
    assert!(info.notice.as_deref().is_some_and(|n| n.starts_with("Changed files were not counted")));
    assert!(serde_json::to_value(info).unwrap()["dirty_files"].is_null());
}

#[test]
fn a_branch_that_stays_is_said_with_the_command_to_remove_it() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
    std::fs::write(r.join(".git/refs/heads/harness/t.lock"), "").unwrap();
    let kept = remove_worktree(&r, "t", false).unwrap().expect("the branch stays");
    assert!(!wt.exists());
    assert!(has_branch(&r, "harness/t"));
    assert_eq!(kept.branch, "harness/t");
    assert!(kept.note().contains("`git branch -D harness/t`"), "{}", kept.note());
}

#[test]
fn a_settings_lock_does_not_keep_the_branch() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    create_worktree(&r, "t", None).unwrap();
    std::fs::write(r.join(".git/config.lock"), "").unwrap();
    assert!(remove_worktree(&r, "t", false).unwrap().is_none());
    assert!(!has_branch(&r, "harness/t"));
}

/// Held as a sandboxed command's run holds it: open, shared for reading only.
#[cfg(windows)]
#[test]
fn a_held_settings_file_does_not_keep_the_branch() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    create_worktree(&r, "t", None).unwrap();
    let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(r.join(".git/config")).unwrap();
    assert!(remove_worktree(&r, "t", false).unwrap().is_none());
    assert!(!has_branch(&r, "harness/t"));
    drop(held);
}

#[test]
fn a_branch_with_its_own_commits_is_kept_without_a_note() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
    std::fs::write(wt.join("new.txt"), "x").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-q", "-m", "work"]);
    assert!(remove_worktree(&r, "t", false).unwrap().is_none());
    assert!(has_branch(&r, "harness/t"));
}

// ---- exact names ----------------------------------------------------------

#[test]
fn only_the_exact_name_of_a_tool_worktree_is_removed() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let wt = PathBuf::from(create_worktree(&r, "a-b", None).unwrap().path);
    // The owner's own worktree, outside `.harness-worktrees`.
    let own = root.path().join("own");
    git(&r, &["worktree", "add", "-q", &own.to_string_lossy(), "-b", "harness/own"]);
    for name in ["A-B", "a/b", "a-b ", "-a-b", "own", "missing"] {
        let e = remove_worktree(&r, name, true).unwrap_err().to_string();
        assert!(e.starts_with("No TOOL worktree has the name"), "{name}: {e}");
    }
    assert!(wt.join("a.txt").exists() && own.join("a.txt").exists());
    assert!(r.join(".git/worktrees/own").is_dir() && has_branch(&r, "harness/own"));
    // The same name as a folder TOOL would use: still the owner's record.
    std::fs::create_dir(worktrees_root(&r).join("own")).unwrap();
    assert!(remove_worktree(&r, "own", true).is_err());
    assert!(r.join(".git/worktrees/own").is_dir() && own.join("a.txt").exists());
    remove_worktree(&r, "a-b", true).unwrap();
}

// ---- links further down ---------------------------------------------------

fn link_folder(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        // mklink reads a forward slash as the start of a switch.
        let (link, target): (PathBuf, PathBuf) = (link.components().collect(), target.components().collect());
        let o = Command::new("cmd.exe").args(["/D", "/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn a_link_further_down_must_stay_in_the_git_folder() {
    for at in ["refs/heads", "refs/heads/team/x", "refs/remotes", "objects/pack/sub", "objects/info/sub", "info/sub", "logs", "logs/refs", "logs/refs/heads", "logs/refs/heads/team/x"] {
        let root = tempfile::tempdir().unwrap();
        let r = repo(root.path(), "repo");
        let link = r.join(".git").join(at);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        // `git init` may have made the folder: moved inside the git folder.
        let inside = r.join(".git").join("moved");
        if link.is_dir() {
            std::fs::rename(&link, &inside).unwrap();
        } else {
            std::fs::create_dir(&inside).unwrap();
        }
        link_folder(&link, &inside);
        assert!(hardened_git(&GitAt::repo(&r)).is_ok(), "{at}: a link that stays inside");

        std::fs::rename(&link, root.path().join("inside-link")).unwrap();
        let outside = root.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        link_folder(&link, &outside);
        let e = hardened_git(&GitAt::repo(&r)).unwrap_err().to_string();
        assert!(e.contains(LINKED_OUT), "{at}: {e}");
    }
}

#[test]
fn a_folder_that_a_link_leads_to_is_looked_through() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let dot = r.join(".git");
    for d in ["moved/deeper", "next"] {
        std::fs::create_dir_all(dot.join(d)).unwrap();
    }
    link_folder(&dot.join("refs/heads/via"), &dot.join("moved"));
    link_folder(&dot.join("moved/deeper/on"), &dot.join("next"));
    // Links that lead in a circle, also back to the git folder itself.
    link_folder(&dot.join("next/back"), &dot.join("moved"));
    link_folder(&dot.join("next/all"), &dot);
    let at = GitAt::repo(&r);
    hardened_git(&at).unwrap();
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    link_folder(&dot.join("next/out"), &outside);
    let e = hardened_git(&at).unwrap_err().to_string();
    assert!(e.contains(LINKED_OUT), "{e}");
}

#[test]
fn links_are_followed_only_so_far() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let dot = r.join(".git");
    for n in 0..40 {
        std::fs::create_dir(dot.join(format!("hop{n}"))).unwrap();
    }
    for n in 0..39 {
        link_folder(&dot.join(format!("hop{n}/next")), &dot.join(format!("hop{}", n + 1)));
    }
    link_folder(&dot.join("refs/heads/via"), &dot.join("hop0"));
    let e = hardened_git(&GitAt::repo(&r)).unwrap_err().to_string();
    assert!(e.contains(TOO_DEEP), "{e}");
}

#[test]
fn a_linked_folder_is_looked_through_again_for_another_repository() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let lib = repo(root.path(), "lib");
    git(&r, &["submodule", "add", "-q", &lib.to_string_lossy().replace('\\', "/"), "dep"]);
    let module = r.join(".git/modules/dep");
    std::fs::create_dir(module.join("moved")).unwrap();
    std::fs::create_dir(r.join(".git/elsewhere")).unwrap();
    // Inside the outer repository, outside the submodule's own git folder.
    link_folder(&module.join("moved/out"), &r.join(".git/elsewhere"));
    link_folder(&r.join(".git/refs/heads/via"), &module.join("moved"));
    link_folder(&module.join("refs/heads/via"), &module.join("moved"));
    let (outer, sub) = (GitAt::repo(&r), GitAt::repo(&r.join("dep")));
    hardened_git(&outer).unwrap();
    let e = hardened_git_with(&sub, &[&outer, &sub], &[], &[]).unwrap_err().to_string();
    assert!(e.contains(LINKED_OUT), "{e}");
}

#[test]
fn the_logs_of_a_worktrees_own_git_folder_are_checked() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
    let logs = r.join(".git/worktrees/t/logs/refs");
    std::fs::create_dir_all(&logs).unwrap();
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    link_folder(&logs.join("x"), &outside);
    let e = hardened_git(&worktree_git_at(&r, &wt).unwrap()).unwrap_err().to_string();
    assert!(e.contains(LINKED_OUT), "{e}");
}

#[test]
fn creating_a_worktree_checks_after_it_has_the_repository_lock() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let link = r.join(".git/refs/out");
    BEFORE_REPO_LOCK.with(|w| *w.borrow_mut() = Some(Box::new(move || link_folder(&link, &outside))));
    let e = create_worktree(&r, "t", None).unwrap_err().to_string();
    assert!(e.contains(LINKED_OUT), "{e}");
    assert!(!worktrees_root(&r).exists() && !has_branch(&r, "harness/t"));
}

#[test]
fn force_is_offered_only_when_changes_are_what_stopped_the_removal() {
    use agent_lifecycle::{cleanup, LeaseError};
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
    let db = crate::db::Database::open(&root.path().join("harness.db")).unwrap();
    db.with_conn(|c| {
        Ok(c.execute(
            "INSERT INTO agent_worktrees (principal_id, task_id, path, branch, created_at) VALUES ('p', 't', ?1, 'harness/t', 0)",
            rusqlite::params![wt.to_string_lossy()],
        )?)
    })
    .unwrap();
    let said = || match cleanup(&db, &r, "t", false) {
        Err(LeaseError::Conflict(m)) => m,
        _ => panic!("the removal should have been stopped"),
    };
    std::fs::write(wt.join("a.txt"), "changed\n").unwrap();
    assert!(said().ends_with("delete it with ?force=true."), "{}", said());
    // Stopped for another reason, with the same changes in it.
    std::fs::write(r.join(".git/worktrees/t/locked"), "mine").unwrap();
    let m = said();
    assert!(m.contains("is locked") && !m.contains("force=true") && !m.contains(".."), "{m}");
}

// ---- a check that was cut short -------------------------------------------

/// A repository whose worktree `t` has its record locked by TOOL and its
/// folder moved to `to`.
fn moved_away(root: &Path, to: &str) -> (PathBuf, PathBuf) {
    let r = repo(root, "repo");
    let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
    std::fs::write(r.join(".git/worktrees/t/locked"), OWN_LOCK).unwrap();
    let aside = wt.with_file_name(to);
    std::fs::rename(&wt, &aside).unwrap();
    (r, aside)
}

#[test]
fn a_folder_that_is_gone_is_given_a_way_out() {
    let root = tempfile::tempdir().unwrap();
    let (r, aside) = moved_away(root.path(), "gone");
    std::fs::remove_dir_all(&aside).unwrap();
    let e = remove_worktree(&r, "t", false).unwrap_err().to_string();
    assert!(e.ends_with("If you deleted the folder, run `git worktree unlock t` in the repository, then remove it again."), "{e}");
    git(&r, &["worktree", "unlock", "t"]);
    remove_worktree(&r, "t", false).unwrap();
    assert!(!r.join(".git/worktrees/t").exists() && !has_branch(&r, "harness/t"));
}

#[cfg(windows)]
#[test]
fn a_lock_that_cannot_be_written_leaves_no_file() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
    TEST_LOCK_WRITE_FAILS.with(|f| f.set(true));
    let e = remove_worktree(&r, "t", false).unwrap_err().to_string();
    assert!(e.starts_with("could not check that the worktree is free to remove"), "{e}");
    assert!(wt.join("a.txt").is_file() && !r.join(".git/worktrees/t/locked").exists());
    remove_worktree(&r, "t", false).unwrap();
}

#[test]
fn a_link_in_place_of_the_git_file_is_not_followed_blindly() {
    let root = tempfile::tempdir().unwrap();
    let (r, aside) = moved_away(root.path(), "t.in-use-check-0");
    std::fs::remove_file(aside.join(".git")).unwrap();
    #[cfg(windows)]
    {
        let target = root.path().join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        link_folder(&aside.join(".git"), &target);
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("//harness.invalid/share/x", aside.join(".git")).unwrap();
    let e = remove_worktree(&r, "t", true).unwrap_err().to_string();
    assert!(e.ends_with("Nothing was removed."), "{e}");
    assert!(e.contains(UNREADABLE) || e.contains(NETWORK_PATH), "{e}");
    assert!(aside.join("a.txt").is_file() && r.join(".git/worktrees/t").is_dir());
}

// ---- one reading of each folder -------------------------------------------

fn folders_read(run: &GitAt, ctx: &[&GitAt]) -> Vec<PathBuf> {
    FOLDERS_READ.with(|r| r.borrow_mut().clear());
    hardened_git_with(run, ctx, &[], &[]).unwrap();
    FOLDERS_READ.with(|r| r.borrow_mut().split_off(0))
}

#[test]
fn each_folder_is_read_once_in_a_command() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
    for n in 0..500 {
        std::fs::create_dir(r.join(format!(".git/refs/heads/d{n}"))).unwrap();
    }
    // Two paths to one folder.
    std::fs::remove_dir(r.join(".git/objects/info")).unwrap();
    link_folder(&r.join(".git/objects/info"), &r.join(".git/objects/pack"));
    let main = GitAt::repo(&r);
    let other = worktree_git_at(&r, &wt).unwrap();
    for (run, ctx) in [(&main, vec![&main]), (&other, vec![&main, &other])] {
        let read = folders_read(run, &ctx);
        let mut seen = std::collections::HashSet::new();
        for dir in &read {
            assert!(seen.insert(folder_id(dir).expect("a folder id")), "read twice: {}", dir.display());
        }
        let many = read.iter().filter(|d| d.parent().is_some_and(|p| p.ends_with("refs/heads"))).count();
        assert!(many >= 500, "{many}");
        // Nothing is kept for the next command.
        assert_eq!(folders_read(run, &ctx).len(), read.len());
    }
}

#[test]
fn two_paths_to_one_folder_are_one_reading_and_two_folders_are_two() {
    let root = tempfile::tempdir().unwrap();
    for (name, file) in [("one", "a"), ("two", "b")] {
        std::fs::create_dir(root.path().join(name)).unwrap();
        std::fs::write(root.path().join(name).join(file), "").unwrap();
    }
    link_folder(&root.path().join("again"), &root.path().join("one"));
    FOLDERS_READ.with(|r| r.borrow_mut().clear());
    let mut folders = Folders::default();
    let names: Vec<_> = ["one", "again", "two"]
        .iter()
        .map(|d| folders.list(&root.path().join(d)).unwrap().iter().map(|e| e.0.clone()).collect::<Vec<_>>())
        .collect();
    assert_eq!(names, [["a"], ["a"], ["b"]]);
    assert_eq!(FOLDERS_READ.with(|r| r.borrow_mut().split_off(0)).len(), 2);
}

#[test]
fn a_repeated_id_alone_does_not_make_two_folders_one() {
    let root = tempfile::tempdir().unwrap();
    let (a, b) = (root.path().join("a"), root.path().join("b"));
    std::fs::create_dir_all(a.join("in_a")).unwrap();
    std::fs::create_dir_all(b.join("in_b")).unwrap();
    let mut folders = Folders::default();
    let first = folders.list(&a).unwrap();
    // As from a file system that gives both folders one id.
    folders.by_id.insert(folder_id(&b).unwrap(), (a.clone(), first));
    let names: Vec<_> = folders.list(&b).unwrap().iter().map(|(n, _)| n.clone()).collect();
    assert_eq!(names, ["in_b"]);
}

#[test]
fn an_answer_that_names_no_folder_is_not_an_id() {
    assert_eq!(usable_id(1, 0), None);
    assert_eq!(usable_id(1, u128::MAX), None);
    assert_eq!(usable_id(1, u128::from(u64::MAX)), None);
    assert_eq!(usable_id(1, 7), Some((1, 7)));
}

// ---- not a repository ------------------------------------------------------

#[test]
fn a_folder_that_is_not_a_repository_gets_no_worktree() {
    let root = tempfile::tempdir().unwrap();
    for (name, empty_git) in [("plain", false), ("headless", true)] {
        let dir = root.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        if empty_git {
            std::fs::create_dir(dir.join(".git")).unwrap();
        }
        let e = create_worktree(&dir, "t", None).unwrap_err().to_string();
        assert_eq!(e, "This folder is not a git repository, so no worktree was made. Run `git init` in it first.");
        assert!(!worktrees_root(&dir).exists(), "{name}");
    }
}

// ---- a `.git` folder under the check's name --------------------------------

#[test]
fn a_git_folder_under_the_checks_name_is_named() {
    let root = tempfile::tempdir().unwrap();
    let (r, aside) = moved_away(root.path(), "t.in-use-check-0");
    std::fs::remove_file(aside.join(".git")).unwrap();
    std::fs::create_dir(aside.join(".git")).unwrap();
    let e = remove_worktree(&r, "t", false).unwrap_err().to_string();
    assert!(e.starts_with("The folder .harness-worktrees/t.in-use-check-0 has a `.git` folder"), "{e}");
    assert!(e.contains("Nothing was removed.") && e.contains(".harness-worktrees/t;"), "{e}");
    assert!(!e.contains(&*root.path().to_string_lossy()), "{e}");
    assert!(aside.join("a.txt").is_file());
    // Doing what it says is enough.
    std::fs::rename(aside.join(".git"), root.path().join("kept-git")).unwrap();
    std::fs::rename(&aside, aside.with_file_name("t")).unwrap();
    remove_worktree(&r, "t", false).unwrap();
    assert!(!r.join(".git/worktrees/t").exists());
}

// ---- removing a branch -----------------------------------------------------

#[test]
fn a_removed_branch_takes_its_settings_and_history_with_it() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    create_worktree(&r, "t-one", None).unwrap();
    git(&r, &["config", "branch.harness/t-one.note", "n"]);
    assert!(r.join(".git/logs/refs/heads/harness/t-one").is_file());
    assert!(remove_worktree(&r, "t-one", false).unwrap().is_none());
    assert!(!has_branch(&r, "harness/t-one"));
    assert!(!r.join(".git/logs/refs/heads/harness/t-one").exists());
    let settings = git(&r, &["config", "--list"]);
    assert!(!settings.contains("branch.harness/t-one."), "{settings}");
}

#[test]
fn a_branch_that_is_a_name_for_another_goes_alone() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    git(&r, &["branch", "other"]);
    git(&r, &["symbolic-ref", "refs/heads/harness/s", "refs/heads/other"]);
    assert!(delete_branch(&GitAt::repo(&r), "harness/s", true).is_none());
    assert!(has_branch(&r, "other"));
    assert!(!has_branch(&r, "harness/s"));
}

#[test]
fn a_branch_that_moves_while_it_is_removed_is_kept() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    create_worktree(&r, "t", None).unwrap();
    let newer = git(&r, &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "newer"]);
    let (at, to) = (r.clone(), newer.clone());
    BEFORE_BRANCH_DELETE.with(|w| {
        *w.borrow_mut() = Some(Box::new(move || {
            git(&at, &["update-ref", "refs/heads/harness/t", &to]);
        }))
    });
    let kept = remove_worktree(&r, "t", true).unwrap().expect("the branch stays");
    assert!(kept.note().contains("changed while it was being removed"), "{}", kept.note());
    assert_eq!(git(&r, &["rev-parse", "refs/heads/harness/t"]), newer);
}

#[test]
fn a_branch_in_use_in_another_worktree_is_kept() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let at = GitAt::repo(&r);
    let own = root.path().join("own");
    git(&r, &["worktree", "add", "-q", &own.to_string_lossy(), "-b", "harness/x"]);
    std::fs::write(own.join("b.txt"), "b\n").unwrap();
    git(&own, &["add", "."]);
    // Setting up too, so with no upkeep in the background.
    git(&own, &["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-q", "-m", "two"]);
    let kept = |branch: &str| {
        let note = delete_branch(&at, branch, true).expect("the branch stays").note();
        assert!(note.contains("is in use by a worktree"), "{note}");
        assert!(has_branch(&r, branch));
    };
    kept("harness/x");
    // Stopped in a rebase, git lists the worktree as detached.
    git(&own, &["-c", "sequence.editor=echo break >", "rebase", "-q", "-i", "HEAD~1"]);
    kept("harness/x");
    git(&r, &["branch", "harness/y"]);
    std::fs::write(r.join(".git/worktrees/own/rebase-merge/update-refs"), "refs/heads/harness/y\n").unwrap();
    kept("harness/y");
    std::fs::remove_file(r.join(".git/worktrees/own/rebase-merge/update-refs")).unwrap();
    git(&own, &["rebase", "--abort"]);
    git(&own, &["bisect", "start"]);
    git(&own, &["checkout", "-q", "--detach"]);
    kept("harness/x");
}

#[test]
fn a_branch_that_cannot_be_looked_up_is_reported() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    git(&r, &["branch", "harness/u"]);
    std::fs::write(r.join(".git/refs/heads/harness/u"), "not a commit\n").unwrap();
    let e = create_worktree(&r, "u", None).unwrap_err().to_string();
    assert_eq!(e, "git could not look up the branch harness/u. Nothing was created.");
    assert!(!worktrees_root(&r).join("u").exists());
    let note = delete_branch(&GitAt::repo(&r), "harness/u", true).expect("it may still be there").note();
    assert!(note.contains("could not be checked, so it was not deleted"), "{note}");
    assert!(r.join(".git/refs/heads/harness/u").is_file());
    // A branch that is not there is not a failure.
    assert!(delete_branch(&GitAt::repo(&r), "harness/none", true).is_none());
}

/// Just before the deletion, a second worktree takes the branch up.
fn taken_up_before_deletion(root: &Path, r: &Path) {
    let (at, own) = (r.to_path_buf(), root.join("late"));
    BEFORE_BRANCH_DELETE.with(|w| {
        *w.borrow_mut() = Some(Box::new(move || {
            git(&at, &["worktree", "add", "-q", &own.to_string_lossy(), "harness/t"]);
        }))
    });
}

#[test]
fn a_branch_taken_up_while_it_is_removed_is_written_back() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    git(&r, &["branch", "harness/t"]);
    let commit = git(&r, &["rev-parse", "harness/t"]);
    taken_up_before_deletion(root.path(), &r);
    let note = delete_branch(&GitAt::repo(&r), "harness/t", true).expect("the branch stays").note();
    assert!(note.contains("is in use by a worktree, so it was kept") && note.contains("(reflog) is gone"), "{note}");
    assert_eq!(git(&r, &["rev-parse", "refs/heads/harness/t"]), commit);
}

#[test]
fn a_branch_that_cannot_be_written_back_is_said_with_its_commit() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    git(&r, &["branch", "harness/t"]);
    let commit = git(&r, &["rev-parse", "harness/t"]);
    taken_up_before_deletion(root.path(), &r);
    let lock = r.join(".git/refs/heads/harness/t.lock");
    BEFORE_BRANCH_RESTORE.with(|w| {
        *w.borrow_mut() = Some(Box::new(move || {
            std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
            std::fs::write(&lock, "").unwrap();
        }))
    });
    let note = delete_branch(&GitAt::repo(&r), "harness/t", true).expect("said").note();
    assert!(note.contains(&format!("`git branch harness/t {commit}`")) && note.contains("could not be confirmed"), "{note}");
}

#[test]
fn writing_a_branch_back_never_replaces_one_of_the_same_name() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    git(&r, &["branch", "harness/t"]);
    let newer = git(&r, &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "newer"]);
    taken_up_before_deletion(root.path(), &r);
    let (at, to) = (r.clone(), newer.clone());
    BEFORE_BRANCH_RESTORE.with(|w| {
        *w.borrow_mut() = Some(Box::new(move || {
            git(&at, &["update-ref", "refs/heads/harness/t", &to]);
        }))
    });
    let note = delete_branch(&GitAt::repo(&r), "harness/t", true).expect("the branch stays").note();
    assert!(note.contains("changed while it was being removed"), "{note}");
    assert_eq!(git(&r, &["rev-parse", "refs/heads/harness/t"]), newer);
}

#[test]
fn a_branch_whose_use_cannot_be_checked_after_deletion_is_written_back() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    git(&r, &["branch", "harness/t"]);
    // A folder where git keeps a file: the check cannot read it.
    let state = r.join(".git/rebase-merge/head-name");
    BEFORE_BRANCH_DELETE.with(|w| *w.borrow_mut() = Some(Box::new(move || std::fs::create_dir_all(&state).unwrap())));
    let note = delete_branch(&GitAt::repo(&r), "harness/t", true).expect("the branch stays").note();
    assert!(note.contains("could not be checked, so it was kept") && note.contains("(reflog) is gone"), "{note}");
    assert!(r.join(".git/refs/heads/harness/t").is_file());
}

#[test]
fn a_branch_in_use_under_another_letter_case_is_kept() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let own = root.path().join("own");
    git(&r, &["worktree", "add", "-q", &own.to_string_lossy(), "-b", "harness/x"]);
    let at = GitAt::repo(&r);
    let record = r.join(".git/worktrees/own");
    std::fs::write(record.join("HEAD"), "ref: refs/heads/Harness/X\n").unwrap();
    assert!(branch_in_use(&at, "harness/x").unwrap(), "checked out");
    // Detached by hand: where letter case matters, `Harness/X` names no branch
    // that git could check out from.
    std::fs::write(record.join("HEAD"), format!("{}\n", git(&r, &["rev-parse", "harness/x"]))).unwrap();
    assert!(!branch_in_use(&at, "harness/x").unwrap(), "detached");
    std::fs::create_dir(record.join("rebase-merge")).unwrap();
    std::fs::write(record.join("rebase-merge/head-name"), "refs/heads/Harness/X\n").unwrap();
    assert!(branch_in_use(&at, "harness/x").unwrap(), "rebasing");
    std::fs::remove_file(record.join("rebase-merge/head-name")).unwrap();
    std::fs::write(record.join("BISECT_START"), "Harness/X\n").unwrap();
    assert!(branch_in_use(&at, "harness/x").unwrap(), "bisecting");
}
