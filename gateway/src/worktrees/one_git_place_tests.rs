//! One place decides which git folder belongs to the workspace.

use super::*;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let done = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@local", "-c", "maintenance.auto=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
}

fn commit(dir: &Path) {
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "c"]);
}

/// A workspace beside the database in a data folder. With `apart`, its git
/// folder is elsewhere and its `.git` is a file.
fn workspace(data: &Path, apart: bool) -> PathBuf {
    let ws = data.join("workspace");
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    let elsewhere = format!("--separate-git-dir={}", data.join("store").display());
    match apart {
        true => git(&ws, &["init", "-q", &elsewhere]),
        false => git(&ws, &["init", "-q"]),
    }
    commit(&ws);
    ws
}

fn refused<T>(result: anyhow::Result<T>) {
    let why = result.err().expect("refused").to_string();
    assert!(why.contains(GIT_FILE), "{why}");
}

/// The same refusal for a folder named in a request; `whose` is how the
/// sentence names the `.git`.
fn folder_refused<T>(result: anyhow::Result<T>, whose: &str) {
    let why = result.err().expect("refused").to_string();
    assert!(why.starts_with(&format!("Not run: {whose} is a file")), "{why}");
}

#[test]
fn a_workspace_whose_git_is_a_file_is_refused_by_every_caller() {
    let data = tempfile::tempdir().unwrap();
    let ws = workspace(data.path(), true);
    assert!(ws.join(".git").is_file());

    // A `.git` folder without a HEAD, which git looks past, changes nothing.
    std::fs::create_dir_all(ws.join("sub/.git")).unwrap();
    assert_eq!(workspace_head(&ws).unwrap_err(), GIT_FILE);
    for dir in [ws.clone(), ws.join("sub")] {
        assert_eq!(host_git_at(&ws, &dir).err().unwrap(), GIT_FILE, "{dir:?}");
    }
    // Also from a folder below, which has no `.git` of its own.
    // There the sentence names the folder above that the `.git` is in.
    let above = format!("the .git in {} (a folder above)", local_canonical(&ws).unwrap().display());
    for (folder, whose) in [(ws.clone(), "this folder's .git"), (ws.join("sub"), above.as_str())] {
        folder_refused(create_worktree(&folder, "t", None), whose);
        folder_refused(list_worktrees(&folder), whose);
        folder_refused(remove_worktree(&folder, "t", true), whose);
        assert!(!folder.join(".harness-worktrees").exists());
    }
    for path in ["", "sub"] {
        refused(crate::egress::cred_proxy::handoff::confine_repo(&ws, path));
    }
    // The database need not stand beside the workspace.
    let elsewhere = tempfile::tempdir().unwrap();
    let store = crate::durable::DurableStore::open(&elsewhere.path().join("harness.db")).unwrap();
    let checkpoint = store.create_checkpoint("s", "l", 0, &ws, &ws).unwrap();
    assert_eq!((checkpoint.git_head, checkpoint.git_tree_ref), (None, None));
}

#[test]
fn a_git_folder_and_a_folder_outside_the_workspace_are_used_as_before() {
    let data = tempfile::tempdir().unwrap();
    let ws = workspace(data.path(), false);
    for dir in [ws.clone(), ws.join("sub")] {
        let at = host_git_at(&ws, &dir).unwrap();
        assert_eq!((at.dir, at.git_dir), (dir, None));
    }
    assert!(matches!(workspace_head(&ws), Ok(HeadState::Commit(_))));

    // What the workspace's `.git` is says nothing about a folder outside it.
    let other = tempfile::tempdir().unwrap();
    let apart = workspace(other.path(), true);
    assert!(host_git_at(&apart, &ws).is_ok());
}

#[test]
fn an_agent_worktree_keeps_its_own_git_folder() {
    let data = tempfile::tempdir().unwrap();
    let ws = workspace(data.path(), false);
    let tree = PathBuf::from(create_worktree(&ws, "t", None).unwrap().path);
    assert!(tree.join(".git").is_file());
    assert!(host_git_at(&ws, &tree).is_ok());
    assert!(host_git_at(&tree, &tree).is_ok());
    assert!(matches!(workspace_head(&tree), Ok(HeadState::Commit(_))));
}

#[test]
fn a_checkpoint_without_the_workspace_folder_reads_no_git() {
    let data = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let repo = workspace(other.path(), false);
    let store = crate::durable::DurableStore::open(&data.path().join("harness.db")).unwrap();
    let checkpoint = store.create_checkpoint("s", "l", 0, &repo, &data.path().join("workspace")).unwrap();
    assert_eq!((checkpoint.git_head, checkpoint.git_tree_ref), (None, None));
}

/// Where the gateway's own code lets git look for the repository, file by
/// file. A new place goes through `host_git_at` instead.
#[test]
fn no_other_host_code_lets_git_look_for_the_repository() {
    let expected: std::collections::BTreeMap<&str, usize> = [
        // `host_git_at` itself, and a helper built only for tests.
        ("worktrees/mod.rs", 2),
        // After `confine_repo`, which asks `host_git_at`.
        ("egress/cred_proxy/handoff.rs", 1),
        ("skill_packs/source.rs", 1),
        // Two are about a repository with a `.git` folder; the third is
        // `git version`, started from the data folder.
        ("sandbox/git_takeover.rs", 3),
        // Reads objects for the scan, in the repository being scanned.
        ("sandbox/git_trees.rs", 1),
    ]
    .into();

    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = std::collections::BTreeMap::new();
    let mut folders = vec![src.clone()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
            if path.is_dir() {
                if !name.ends_with("tests") {
                    folders.push(path);
                }
                continue;
            }
            if !name.ends_with(".rs") || name.ends_with("tests.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
            let code = text.split("\n#[cfg(test)]\nmod tests {").next().unwrap();
            let count = code.matches("GitAt::repo(").count();
            if count > 0 {
                found.insert(name, count);
            }
        }
    }
    let found: std::collections::BTreeMap<&str, usize> = found.iter().map(|(n, c)| (n.as_str(), *c)).collect();
    assert_eq!(found, expected);
}
