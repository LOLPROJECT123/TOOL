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
    git(&r, &["commit", "-q", "-m", "one"]);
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
    for at in ["refs/heads", "refs/heads/team/x", "refs/remotes", "objects/pack/sub", "objects/info/sub", "info/sub"] {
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
