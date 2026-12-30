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

/// Real linked worktree created with `git worktree add` is accepted by every caller.
#[test]
fn a_linked_worktree_workspace_is_accepted_by_every_caller() {
    let data = tempfile::tempdir().unwrap();
    let main_repo = workspace(data.path(), false);
    let linked = data.path().join("linked-ws");
    git(&main_repo, &["worktree", "add", "-q", "-b", "linked-branch", linked.to_str().unwrap()]);
    std::fs::create_dir_all(linked.join("sub")).unwrap();
    assert!(linked.join(".git").is_file());

    // workspace_head
    assert!(matches!(workspace_head(&linked), Ok(HeadState::Commit(_))));

    // host_git_at (root & subdir) use explicit validated git_dir and work_tree
    let canon_linked = local_canonical(&linked).unwrap();
    for dir in [linked.clone(), linked.join("sub")] {
        let at = host_git_at(&linked, &dir).unwrap();
        assert_eq!(at.dir, dir);
        assert!(at.git_dir.is_some(), "expected explicit git_dir for {dir:?}");
        assert_eq!(at.work_tree.as_deref(), Some(canon_linked.as_path()));
    }

    // confine_repo
    assert!(crate::egress::cred_proxy::handoff::confine_repo(&linked, "").is_ok());
    assert!(crate::egress::cred_proxy::handoff::confine_repo(&linked, "sub").is_ok());

    // DurableStore::create_checkpoint
    let db_dir = tempfile::tempdir().unwrap();
    let store = crate::durable::DurableStore::open(&db_dir.path().join("harness.db")).unwrap();
    let checkpoint = store.create_checkpoint("s", "l", 0, &linked, &linked).unwrap();
    assert!(checkpoint.git_head.is_some(), "expected git_head for linked worktree");

    // create_worktree / list_worktrees / remove_worktree
    let wt = create_worktree(&linked, "linked-task", None).unwrap();
    assert_eq!(wt.branch, "harness/linked-task");
    let list = list_worktrees(&linked).unwrap();
    assert!(list.iter().any(|w| w.task_id == "linked-task"));
    remove_worktree(&linked, "linked-task", true).unwrap();
    let list_after = list_worktrees(&linked).unwrap();
    assert!(!list_after.iter().any(|w| w.task_id == "linked-task"));
}

/// Real submodule created with `git submodule add` (local file protocol) is accepted by every caller.
#[test]
fn a_submodule_workspace_is_accepted_by_every_caller() {
    let data = tempfile::tempdir().unwrap();
    let upstream = data.path().join("upstream");
    std::fs::create_dir_all(&upstream).unwrap();
    git(&upstream, &["init", "-q"]);
    commit(&upstream);

    let parent = data.path().join("parent");
    std::fs::create_dir_all(&parent).unwrap();
    git(&parent, &["init", "-q"]);
    commit(&parent);
    git(
        &parent,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            upstream.to_str().unwrap(),
            "submod",
        ],
    );
    let submod = parent.join("submod");
    std::fs::create_dir_all(submod.join("nested")).unwrap();
    assert!(submod.join(".git").is_file());

    // workspace_head
    assert!(matches!(workspace_head(&submod), Ok(HeadState::Commit(_))));

    // host_git_at (root & subdir) use explicit validated git_dir and work_tree
    let canon_submod = local_canonical(&submod).unwrap();
    for dir in [submod.clone(), submod.join("nested")] {
        let at = host_git_at(&submod, &dir).unwrap();
        assert_eq!(at.dir, dir);
        assert!(at.git_dir.is_some(), "expected explicit git_dir for {dir:?}");
        assert_eq!(at.work_tree.as_deref(), Some(canon_submod.as_path()));
    }

    // confine_repo
    assert!(crate::egress::cred_proxy::handoff::confine_repo(&submod, "").is_ok());
    assert!(crate::egress::cred_proxy::handoff::confine_repo(&submod, "nested").is_ok());

    // DurableStore::create_checkpoint
    let db_dir = tempfile::tempdir().unwrap();
    let store = crate::durable::DurableStore::open(&db_dir.path().join("harness.db")).unwrap();
    let checkpoint = store.create_checkpoint("s", "l", 0, &submod, &submod).unwrap();
    assert!(checkpoint.git_head.is_some(), "expected git_head for submodule");

    // create_worktree / list_worktrees / remove_worktree
    let wt = create_worktree(&submod, "submod-task", None).unwrap();
    assert_eq!(wt.branch, "harness/submod-task");
    let list = list_worktrees(&submod).unwrap();
    assert!(list.iter().any(|w| w.task_id == "submod-task"));
    remove_worktree(&submod, "submod-task", true).unwrap();
    let list_after = list_worktrees(&submod).unwrap();
    assert!(!list_after.iter().any(|w| w.task_id == "submod-task"));
}

/// Forged / unverified `.git` files and tampered `.harness-worktrees/<id>` are refused.
#[test]
fn forged_gitfiles_and_tampered_agent_worktrees_are_refused() {
    let data = tempfile::tempdir().unwrap();
    let other_repo = workspace(data.path(), false);

    // 1. Forged `gitdir:` pointing at another repository's `.git` (no back-pointer).
    let forged = data.path().join("forged");
    std::fs::create_dir_all(&forged).unwrap();
    std::fs::write(
        forged.join(".git"),
        format!("gitdir: {}\n", other_repo.join(".git").display().to_string().replace('\\', "/")),
    )
    .unwrap();
    assert!(workspace_head(&forged).is_err());
    assert!(host_git_at(&forged, &forged).is_err());
    assert!(crate::egress::cred_proxy::handoff::confine_repo(&forged, "").is_err());

    // 2. Missing target in `.git` file.
    let missing = data.path().join("missing");
    std::fs::create_dir_all(&missing).unwrap();
    std::fs::write(missing.join(".git"), "gitdir: does-not-exist\n").unwrap();
    assert!(workspace_head(&missing).is_err());
    assert!(host_git_at(&missing, &missing).is_err());

    // 3. UNC / network path in `.git` file.
    let network = data.path().join("network");
    std::fs::create_dir_all(&network).unwrap();
    std::fs::write(network.join(".git"), "gitdir: //server/share/repo.git\n").unwrap();
    assert!(workspace_head(&network).is_err());
    assert!(host_git_at(&network, &network).is_err());

    // 4. Symlink `.git` file.
    let linked_dotgit = data.path().join("symlinked");
    std::fs::create_dir_all(&linked_dotgit).unwrap();
    let target_file = data.path().join("real-gitfile");
    std::fs::write(
        &target_file,
        format!("gitdir: {}\n", other_repo.join(".git").display().to_string().replace('\\', "/")),
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target_file, linked_dotgit.join(".git")).unwrap();
    #[cfg(windows)]
    {
        // Only run if symlinks are allowed without elevation on this host.
        if std::os::windows::fs::symlink_file(&target_file, linked_dotgit.join(".git")).is_ok() {
            assert!(workspace_head(&linked_dotgit).is_err());
            assert!(host_git_at(&linked_dotgit, &linked_dotgit).is_err());
        }
    }
    #[cfg(unix)]
    {
        assert!(workspace_head(&linked_dotgit).is_err());
        assert!(host_git_at(&linked_dotgit, &linked_dotgit).is_err());
    }

    // 5. Tampered `.harness-worktrees/<id>` whose `.git` points at a valid linked worktree
    // must NEVER fall through to OwnGit::Linked.
    let real_linked = data.path().join("real-linked");
    git(&other_repo, &["worktree", "add", "-q", "-b", "real-linked-b", real_linked.to_str().unwrap()]);
    let wt = PathBuf::from(create_worktree(&other_repo, "tampered", None).unwrap().path);
    let real_linked_git = std::fs::read_to_string(real_linked.join(".git")).unwrap();
    std::fs::write(wt.join(".git"), real_linked_git).unwrap();
    assert!(workspace_head(&wt).is_err(), "tampered agent worktree must be refused");
    assert!(host_git_at(&wt, &wt).is_err(), "tampered agent worktree must be refused");
    assert!(crate::egress::cred_proxy::handoff::confine_repo(&wt, "").is_err());

    // 6. Lexical `..` and mixed-case `.HARNESS-WORKTREES` aliases must NOT fall through.
    let lex_wt = other_repo.join("sub").join("..").join(".harness-worktrees").join("tampered");
    assert!(workspace_head(&lex_wt).is_err(), "lexical .. tampered agent worktree must be refused");
    #[cfg(windows)]
    {
        let mixed_wt = other_repo.join(".HARNESS-WORKTREES").join("tampered");
        assert!(workspace_head(&mixed_wt).is_err(), "mixed-case tampered agent worktree must be refused");
    }

    // 7. Nested agent worktree and forged inner `.git` file inside a linked workspace.
    let nested_wt = PathBuf::from(create_worktree(&real_linked, "nested-ok", None).unwrap().path);
    let nested_at = host_git_at(&real_linked, &nested_wt).unwrap();
    assert_eq!(
        nested_at.git_dir.as_deref().and_then(|p| local_canonical(p).ok()),
        local_canonical(&other_repo.join(".git").join("worktrees").join("nested-ok")).ok(),
        "nested agent worktree must resolve to its own git dir"
    );

    let evil = real_linked.join("evil");
    std::fs::create_dir_all(&evil).unwrap();
    std::fs::write(
        evil.join(".git"),
        format!("gitdir: {}\n", other_repo.join(".git").display().to_string().replace('\\', "/")),
    )
    .unwrap();
    assert!(host_git_at(&real_linked, &evil).is_err(), "forged inner .git inside linked workspace must be refused");
    assert!(crate::egress::cred_proxy::handoff::confine_repo(&real_linked, "evil").is_err());

    // 8. `list_worktrees` on a linked workspace marks the linked workspace itself as `is_main`
    // and keeps the nested agent worktree as non-main with counted dirty files.
    let list = list_worktrees(&real_linked).unwrap();
    let self_entry = list.iter().find(|w| local_canonical(Path::new(&w.path)).ok() == local_canonical(&real_linked).ok()).unwrap();
    assert!(self_entry.is_main, "linked workspace should be marked is_main for itself");
    let main_entry = list.iter().find(|w| local_canonical(Path::new(&w.path)).ok() == local_canonical(&other_repo).ok()).unwrap();
    assert!(!main_entry.is_main, "sibling main repo should not be marked is_main when listing linked workspace");
    let nested_entry = list.iter().find(|w| w.task_id == "nested-ok").unwrap();
    assert!(!nested_entry.is_main);
    assert!(nested_entry.dirty_files.is_some());

    // 9. Sibling collision refusal: `real_linked` cannot remove or clobber `other_repo`'s `shared-id`.
    let sibling_wt = PathBuf::from(create_worktree(&other_repo, "shared-id", None).unwrap().path);
    assert!(sibling_wt.is_dir());
    assert!(create_worktree(&real_linked, "shared-id", None).is_err(), "linked worktree must refuse sibling worktree id");
    assert!(remove_worktree(&real_linked, "shared-id", true).is_err(), "linked worktree must refuse removing sibling worktree");
    assert!(sibling_wt.is_dir(), "sibling worktree must remain untouched");
    remove_worktree(&real_linked, "nested-ok", true).unwrap();
    remove_worktree(&other_repo, "shared-id", true).unwrap();

    // 10. `confine_repo` accepts `real_linked` and rejects an external unrelated repo placed inside it.
    assert!(crate::egress::cred_proxy::handoff::confine_repo(&real_linked, "").is_ok());
    let ext_parent = tempfile::tempdir().unwrap();
    let ext_repo = workspace(ext_parent.path(), false);
    let ext_linked = real_linked.join("ext-linked");
    git(&ext_repo, &["worktree", "add", "-q", "-b", "ext-b", ext_linked.to_str().unwrap()]);
    assert!(
        crate::egress::cred_proxy::handoff::confine_repo(&real_linked, "ext-linked").is_err(),
        "unrelated external linked worktree inside workspace must be rejected by confine_repo"
    );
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
