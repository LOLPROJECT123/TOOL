//! Whose line-ending settings a hardened git call follows. Temporary
//! repositories only; what the computer's own config would carry over is given
//! by each test, and no config of the machine is changed.

use super::*;

const KEYS: [&str; 2] = ["core.autocrlf", "core.eol"];
/// What the computer's config carries, and what the project sets against it.
const CARRIED: [&str; 2] = ["true", "crlf"];
const OWN: [&str; 2] = ["false", "lf"];

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .env("GIT_CONFIG_GLOBAL", GIT_NULL_DEVICE)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A repository with one committed file, `a.txt`, and no line-ending setting.
fn repo(root: &Path) -> PathBuf {
    let r = root.join("repo");
    std::fs::create_dir_all(&r).unwrap();
    git(&r, &["init", "-q"]);
    git(&r, &["config", "user.email", "t@local"]);
    git(&r, &["config", "user.name", "T"]);
    std::fs::write(r.join("a.txt"), "a\n").unwrap();
    git(&r, &["-c", "core.autocrlf=false", "add", "."]);
    git(&r, &["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-q", "-m", "init"]);
    r
}

/// What the computer's own config would carry over, for this test's thread.
fn carry() {
    let settings = KEYS.iter().zip(CARRIED).map(|(k, v)| format!("{k}={v}")).collect();
    CARRIED_LINE_ENDS.set(Some(settings));
}

/// The value git uses for `key` in a hardened call; "" for none.
fn used(mut cmd: Command, key: &str) -> String {
    let out = cmd.args(["config", "--get", key]).output().unwrap();
    assert!(matches!(out.status.code(), Some(0 | 1)), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn in_repo(r: &Path) -> [String; 2] {
    KEYS.map(|key| used(hardened_git(&GitAt::repo(r)).unwrap(), key))
}

#[test]
fn a_project_that_sets_neither_key_gets_the_carried_ones() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo(dir.path());
    carry();
    assert_eq!(in_repo(&r), CARRIED);
}

/// Each key by itself: the other one stays the carried one.
#[test]
fn a_key_the_project_sets_at_local_or_worktree_scope_wins() {
    for worktree_scope in [false, true] {
        for set in 0..KEYS.len() {
            let dir = tempfile::tempdir().unwrap();
            let r = repo(dir.path());
            carry();
            if worktree_scope {
                git(&r, &["config", "extensions.worktreeConfig", "true"]);
                git(&r, &["config", "--worktree", KEYS[set], OWN[set]]);
            } else {
                git(&r, &["config", KEYS[set], OWN[set]]);
            }
            let mut expected = CARRIED;
            expected[set] = OWN[set];
            assert_eq!(in_repo(&r), expected, "{} worktree_scope={worktree_scope}", KEYS[set]);
        }
    }
}

#[test]
fn a_key_in_a_file_the_projects_settings_include_wins() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo(dir.path());
    carry();
    std::fs::write(r.join(".git").join("more.cfg"), "[core]\n\tautocrlf = input\n").unwrap();
    git(&r, &["config", "include.path", "more.cfg"]);
    assert_eq!(in_repo(&r), ["input", "crlf"]);
}

/// The files of a copy, and the calls made in it, follow the project.
#[test]
fn a_copy_is_checked_out_and_read_as_the_project_says() {
    for (own, written) in [(Some("false"), "a\n"), (None, "a\r\n")] {
        let dir = tempfile::tempdir().unwrap();
        let r = repo(dir.path());
        if let Some(value) = own {
            git(&r, &["config", "core.autocrlf", value]);
        }
        carry();
        let copy = create_worktree(&r, "copy", None).unwrap();
        let copy = PathBuf::from(copy.path);
        assert_eq!(std::fs::read_to_string(copy.join("a.txt")).unwrap(), written, "{own:?}");
        let at = worktree_git_at(&r, &copy).unwrap();
        assert_eq!(used(hardened_git(&at).unwrap(), "core.autocrlf"), own.unwrap_or("true"));
    }
}

/// Removing runs in the repository, but git checks the files in the copy, so a
/// setting of the copy's own counts there.
#[test]
fn a_clean_copy_with_a_setting_of_its_own_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo(dir.path());
    carry();
    let copy = PathBuf::from(create_worktree(&r, "copy", None).unwrap().path);
    git(&r, &["config", "extensions.worktreeConfig", "true"]);
    git(&copy, &["config", "--worktree", "core.autocrlf", "true"]);
    CARRIED_LINE_ENDS.set(Some(vec!["core.autocrlf=false".to_string()]));
    // Written again, so git reads the file: clean only under the copy's setting.
    std::fs::write(copy.join("a.txt"), "a\r\n").unwrap();
    remove_worktree(&r, "copy", false).unwrap();
    assert!(!copy.exists());
}

/// `run` and `files` are found among the folders read by their value.
fn from(run: &GitAt, files: &GitAt, read: &GitAt) -> Result<(Command, Vec<String>)> {
    hardened_git_from(run, files, &[read], &[], &[], None)
}

#[test]
fn an_equal_folder_given_apart_counts_as_read() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo(dir.path());
    let at = || GitAt::repo(&r);
    assert!(from(&at(), &at(), &at()).is_ok());
}

/// Another folder, another spelling of the folder, or another kind of call on it.
#[test]
fn a_folder_whose_settings_were_not_read_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo(dir.path());
    let read = GitAt::repo(&r);
    let other_kind = GitAt { dir: r.clone(), git_dir: Some(r.join(".git")), work_tree: None };
    for other in [GitAt::repo(dir.path()), GitAt::repo(&r.join(".")), other_kind] {
        for (run, files) in [(&other, &read), (&read, &other)] {
            let refused = from(run, files, &read).unwrap_err().to_string();
            assert!(refused.contains("were not read"), "{other:?}: {refused}");
        }
    }
}

/// Calls that share one read of the settings follow a change of them.
#[test]
fn a_shared_read_follows_a_changed_setting() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo(dir.path());
    carry();
    let (at, list) = (GitAt::repo(&r), FilterList::default());
    let now = || used(hardened_git_listed(&at, &list).unwrap(), "core.autocrlf");
    assert_eq!(now(), "true");
    git(&r, &["config", "core.autocrlf", "false"]);
    assert_eq!(now(), "false");
    assert_eq!(now(), "false");
}
