//! Checkpoint git references, tested against real throwaway repositories.

use super::*;
use std::collections::BTreeMap;
use std::process::Command;

/// A throwaway folder holding a repository (`repo`), a scratch parent and a
/// database.
struct Env {
    root: PathBuf,
    repo: PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn null_device() -> &'static str {
    if cfg!(windows) {
        "NUL"
    } else {
        "/dev/null"
    }
}

/// Plain git with no user or system config, for setting up and checking.
fn try_git(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", null_device())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git installed")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = try_git(dir, args);
    assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn init(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    git(dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    for (k, v) in [("user.name", "t"), ("user.email", "t@example.invalid"), ("core.autocrlf", "false")] {
        git(dir, &["config", k, v]);
    }
}

fn commit_all(dir: &Path) {
    git(dir, &["add", "-A"]);
    // No upkeep in the background from setting up: it would still be at work
    // while a test reads and compares `.git`.
    git(dir, &["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-q", "-m", "c"]);
}

fn env() -> Env {
    let root = std::env::temp_dir().join(format!("harness_ckpt_{}", Uuid::new_v4()));
    std::fs::create_dir_all(root.join("scratch")).unwrap();
    // The gateway's workspace, beside the database.
    std::fs::create_dir_all(root.join("workspace")).unwrap();
    let repo = root.join("repo");
    init(&repo);
    write(&repo, "a.txt", "one\n");
    write(&repo, "f.dat", "data\n");
    commit_all(&repo);
    Env { root, repo }
}

impl Env {
    fn checkpoint_in(&self, ws: &Path, label: &str) -> RewindCheckpoint {
        let store = DurableStore::open(&self.root.join("db.sqlite")).unwrap();
        store.create_checkpoint("s", label, 0, ws, &self.root.join("workspace")).unwrap()
    }

    fn checkpoint(&self) -> RewindCheckpoint {
        self.checkpoint_in(&self.repo, "label")
    }

    fn head_short(&self) -> String {
        git(&self.repo, &["rev-parse", "--short", "HEAD"])
    }

    /// The checkpoint's commit, after checking it is a stash and not HEAD.
    fn stash_of(&self, cp: &RewindCheckpoint) -> String {
        let id = cp.git_tree_ref.clone().expect("a git reference");
        assert_ne!(Some(&id), cp.git_head.as_ref(), "expected a stash commit, got HEAD");
        assert_eq!(git(&self.repo, &["rev-list", "--parents", "-n1", &id]).split(' ').count(), 3);
        id
    }

    fn assert_head_only(&self, cp: &RewindCheckpoint) {
        assert_eq!(cp.git_head, Some(self.head_short()));
        assert_eq!(cp.git_tree_ref, cp.git_head);
    }

    fn scratch_is_empty(&self) -> bool {
        std::fs::read_dir(self.root.join("scratch")).unwrap().next().is_none()
    }

    fn marker(&self) -> PathBuf {
        self.root.join("marker")
    }

    /// A shell command for git config that writes the marker.
    fn marker_command(&self, then: &str) -> String {
        let marker = self.marker().to_string_lossy().replace('\\', "/");
        format!("sh -c 'echo ran >> \"{marker}\"{then}'")
    }
}

/// `path -> (mode, content)` of every file in a commit.
fn tree(repo: &Path, id: &str) -> BTreeMap<String, (String, String)> {
    git(repo, &["ls-tree", "-r", "-z", id])
        .split('\0')
        .filter(|l| !l.is_empty())
        .map(|line| {
            let (meta, path) = line.split_once('\t').unwrap();
            let mut meta = meta.split(' ');
            let (mode, kind, oid) = (meta.next().unwrap(), meta.next().unwrap(), meta.next().unwrap());
            let content = if kind == "blob" {
                String::from_utf8_lossy(&try_git(repo, &["cat-file", "blob", oid]).stdout).into_owned()
            } else {
                oid.to_string()
            };
            (path.to_string(), (mode.to_string(), content))
        })
        .collect()
}

// ---- hardened settings ------------------------------------------------------

/// Run plain git as the control, then a checkpoint, and compare the marker.
fn assert_hardened_setting(e: &Env, touch: &str) {
    write(&e.repo, touch, "changed for the control\n");
    let _ = try_git(&e.repo, &["stash", "create"]);
    assert!(e.marker().exists(), "control did not fire on this platform");
    std::fs::remove_file(e.marker()).unwrap();

    write(&e.repo, touch, "changed again, for the checkpoint\n");
    let cp = e.checkpoint();
    assert!(!e.marker().exists(), "marker written");
    let id = e.stash_of(&cp);
    assert_eq!(tree(&e.repo, &id)[touch].1, "changed again, for the checkpoint\n");
}

#[test]
fn hardened_settings_cover_clean_filters() {
    let e = env();
    write(&e.repo, ".gitattributes", "*.dat filter=probe\n");
    commit_all(&e.repo);
    git(&e.repo, &["config", "filter.probe.clean", &e.marker_command("; cat")]);
    assert_hardened_setting(&e, "f.dat");
}

#[test]
fn hardened_settings_cover_process_filters() {
    let e = env();
    write(&e.repo, ".gitattributes", "*.dat filter=probe\n");
    commit_all(&e.repo);
    git(&e.repo, &["config", "filter.probe.process", &e.marker_command("")]);
    assert_hardened_setting(&e, "f.dat");
}

#[test]
fn hardened_settings_cover_fsmonitor() {
    let e = env();
    git(&e.repo, &["config", "core.fsmonitor", &e.marker_command("")]);
    assert_hardened_setting(&e, "a.txt");
}

#[test]
fn hardened_settings_cover_hooks() {
    let e = env();
    let hook = e.repo.join(".git/hooks/post-index-change");
    let marker = e.marker().to_string_lossy().replace('\\', "/");
    write(&e.repo, ".git/hooks/post-index-change", &format!("#!/bin/sh\necho ran >> \"{marker}\"\n"));
    #[cfg(unix)]
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    assert!(hook.exists());
    assert_hardened_setting(&e, "a.txt");
}

/// A nested repository recorded in the index, with its own settings.
fn nested_repository_case(filter_key: &str, ignore_in_gitmodules: bool) {
    let e = env();
    let sub = e.repo.join("sub");
    init(&sub);
    write(&sub, ".gitattributes", "*.dat filter=inner\n");
    write(&sub, "f.dat", "a\n");
    commit_all(&sub);
    let mut modules = "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n".to_string();
    if ignore_in_gitmodules {
        modules.push_str("\tignore = none\n");
    } else {
        git(&e.repo, &["config", "submodule.sub.ignore", "none"]);
    }
    write(&e.repo, ".gitmodules", &modules);
    commit_all(&e.repo);
    let then = if filter_key == "clean" { "; cat" } else { "" };
    git(&sub, &["config", &format!("filter.inner.{filter_key}"), &e.marker_command(then)]);

    // Same size, another file time: git has to read the content to compare.
    let touch = |text: &str, secs: u64| {
        write(&sub, "f.dat", text);
        let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        std::fs::File::options().write(true).open(sub.join("f.dat")).unwrap().set_modified(time).unwrap();
    };
    touch("b\n", 1_600_000_000);
    let out = hardened_git(&GitAt::repo(&e.repo)).unwrap().args(["stash", "create", "x"]).output().unwrap();
    assert!(e.marker().exists(), "control did not fire: {}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_file(e.marker()).unwrap();

    touch("c\n", 1_600_000_100);
    write(&e.repo, "a.txt", "two\n");
    let cp = e.checkpoint();
    assert!(!e.marker().exists(), "marker written");
    let files = tree(&e.repo, &e.stash_of(&cp));
    assert_eq!(files["a.txt"].1, "two\n");
    assert_eq!(files["sub"].0, "160000");
}

#[test]
fn nested_repository_clean_filter_gitmodules() {
    nested_repository_case("clean", true);
}

#[test]
fn nested_repository_clean_filter_config() {
    nested_repository_case("clean", false);
}

#[test]
fn nested_repository_process_filter_gitmodules() {
    nested_repository_case("process", true);
}

#[test]
fn nested_repository_process_filter_config() {
    nested_repository_case("process", false);
}

#[test]
fn refused_config_saves_no_reference() {
    let e = env();
    write(&e.repo, "a.txt", "two\n");
    // The hardened settings refuse a repository that defines a hook in config.
    git(&e.repo, &["config", "hook.probe.command", "true"]);
    assert!(hardened_git(&GitAt::repo(&e.repo)).is_err());
    let cp = e.checkpoint();
    assert_eq!((cp.git_head, cp.git_tree_ref), (None, None));
}

// ---- what is captured -----------------------------------------------------

#[test]
fn captures_staged_unstaged_deleted_and_unusual_names() {
    let e = env();
    let odd = ["with space.txt", "it's.txt", "\u{fc}ml\u{e4}ut \u{e9}.txt", "-dash.txt"];
    for name in odd {
        write(&e.repo, name, "old\n");
    }
    for name in ["gone.txt", "removed.txt", "both.txt", "tool.sh", "was_file"] {
        write(&e.repo, name, "old\n");
    }
    commit_all(&e.repo);

    for name in odd {
        write(&e.repo, name, "new content\n");
    }
    write(&e.repo, "staged_new.txt", "brand new\n");
    write(&e.repo, "both.txt", "staged version\n");
    git(&e.repo, &["add", "staged_new.txt", "both.txt"]);
    write(&e.repo, "both.txt", "working version, later\n");
    std::fs::remove_file(e.repo.join("gone.txt")).unwrap();
    git(&e.repo, &["rm", "-q", "removed.txt"]);
    git(&e.repo, &["update-index", "--chmod=+x", "tool.sh"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(e.repo.join("tool.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(e.repo.join("a.txt"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // A tracked file replaced by a folder counts as deleted.
    std::fs::remove_file(e.repo.join("was_file")).unwrap();
    write(&e.repo, "was_file/inside.txt", "untracked\n");
    write(&e.repo, "untracked.txt", "untracked\n");

    let cp = e.checkpoint();
    let id = e.stash_of(&cp);
    let files = tree(&e.repo, &id);
    for name in odd {
        assert_eq!(files[name].1, "new content\n", "{name}");
    }
    assert_eq!(files["staged_new.txt"].1, "brand new\n");
    assert_eq!(files["both.txt"].1, "working version, later\n");
    assert_eq!(files["tool.sh"].0, "100755");
    #[cfg(unix)]
    assert_eq!(files["a.txt"].0, "100755");
    for name in ["gone.txt", "removed.txt", "was_file", "was_file/inside.txt", "untracked.txt"] {
        assert!(!files.contains_key(name), "{name}");
    }
    let staged = tree(&e.repo, &format!("{id}^2"));
    assert_eq!(staged["both.txt"].1, "staged version\n");
    assert_eq!(staged["gone.txt"].1, "old\n");
    assert!(!staged.contains_key("removed.txt"));

    // The result has the stash shape: apply it in a throwaway clone.
    git(&e.repo, &["update-ref", "refs/keep/checkpoint", &id]);
    let clone = e.root.join("clone");
    git(&e.root, &["clone", "-q", "--no-local", "repo", "clone"]);
    for (k, v) in [("user.name", "t"), ("user.email", "t@example.invalid"), ("core.autocrlf", "false")] {
        git(&clone, &["config", k, v]);
    }
    git(&clone, &["fetch", "-q", "origin", "refs/keep/checkpoint"]);
    git(&clone, &["stash", "apply", "--index", &id]);
    assert_eq!(std::fs::read_to_string(clone.join("both.txt")).unwrap(), "working version, later\n");
    assert_eq!(std::fs::read_to_string(clone.join("staged_new.txt")).unwrap(), "brand new\n");
    assert!(!clone.join("gone.txt").exists() && !clone.join("removed.txt").exists());
    assert_eq!(git(&clone, &["show", ":both.txt"]), "staged version");
}

#[test]
fn staged_only_change_is_captured() {
    let e = env();
    write(&e.repo, "a.txt", "staged\n");
    git(&e.repo, &["add", "a.txt"]);
    let id = e.stash_of(&e.checkpoint());
    assert_eq!(tree(&e.repo, &id)["a.txt"].1, "staged\n");
}

#[test]
fn an_edit_in_the_same_instant_as_the_index_is_captured() {
    let e = env();
    git(&e.repo, &["config", "core.trustctime", "false"]);
    let then = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let set = |path: PathBuf| std::fs::File::options().write(true).open(path).unwrap().set_modified(then).unwrap();
    write(&e.repo, "a.txt", "aaaa\n");
    set(e.repo.join("a.txt"));
    git(&e.repo, &["add", "a.txt"]);
    set(e.repo.join(".git/index"));
    // Same size and same file time as the staged version.
    std::fs::write(e.repo.join("a.txt"), "bbbb\n").unwrap();
    set(e.repo.join("a.txt"));
    let id = e.stash_of(&e.checkpoint());
    assert_eq!(tree(&e.repo, &id)["a.txt"].1, "bbbb\n");
}

#[test]
fn label_is_only_ever_the_message() {
    let e = env();
    write(&e.repo, "a.txt", "two\n");
    let cp = e.checkpoint_in(&e.repo, "--help -S -m x");
    let id = e.stash_of(&cp);
    assert_eq!(git(&e.repo, &["log", "-1", "--format=%B", &id]), "--help -S -m x");
    assert_eq!(cp.label, "--help -S -m x");
}

#[test]
fn subfolder_workspace_captures_the_whole_repository() {
    let e = env();
    write(&e.repo, "deep/b.txt", "b\n");
    commit_all(&e.repo);
    write(&e.repo, "a.txt", "two\n");
    write(&e.repo, "deep/b.txt", "bb\n");
    let cp = e.checkpoint_in(&e.repo.join("deep"), "l");
    let files = tree(&e.repo, &e.stash_of(&cp));
    assert_eq!((files["a.txt"].1.as_str(), files["deep/b.txt"].1.as_str()), ("two\n", "bb\n"));
}

#[test]
fn linked_worktree_is_captured_without_touching_the_main_index() {
    let e = env();
    let wt = e.root.join("linked");
    git(&e.repo, &["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()]);
    write(&wt, "a.txt", "from the worktree\n");
    let main_index = std::fs::read(e.repo.join(".git/index")).unwrap();
    let wt_index = std::fs::read(e.repo.join(".git/worktrees/linked/index")).unwrap();
    let id = e.stash_of(&e.checkpoint_in(&wt, "l"));
    assert_eq!(tree(&e.repo, &id)["a.txt"].1, "from the worktree\n");
    assert_eq!(std::fs::read(e.repo.join(".git/index")).unwrap(), main_index);
    assert_eq!(std::fs::read(e.repo.join(".git/worktrees/linked/index")).unwrap(), wt_index);
}

// ---- nothing is changed ----------------------------------------------------

/// HEAD, refs, stash list, index and shared index bytes, and working files.
fn state(repo: &Path) -> Vec<String> {
    let mut out = vec![
        git(repo, &["symbolic-ref", "HEAD"]),
        git(repo, &["rev-parse", "HEAD"]),
        git(repo, &["for-each-ref"]),
        git(repo, &["stash", "list"]),
    ];
    let mut names: Vec<String> = std::fs::read_dir(repo.join(".git"))
        .unwrap()
        .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("index"))
        .collect();
    names.sort();
    for name in names {
        out.push(format!("{name} {:?}", std::fs::read(repo.join(".git").join(&name)).unwrap()));
    }
    for name in ["a.txt", "f.dat", "new.txt"] {
        out.push(format!("{name} {:?}", std::fs::read(repo.join(name)).ok()));
    }
    out
}

fn dirty_with_a_stash(e: &Env) {
    write(&e.repo, "a.txt", "stashed\n");
    git(&e.repo, &["stash", "push", "-q"]);
    write(&e.repo, "new.txt", "staged\n");
    git(&e.repo, &["add", "new.txt"]);
    write(&e.repo, "a.txt", "dirty\n");
}

#[test]
fn a_checkpoint_changes_nothing() {
    let e = env();
    dirty_with_a_stash(&e);
    let before = state(&e.repo);
    let id = e.stash_of(&e.checkpoint());
    assert_eq!(state(&e.repo), before);
    assert_eq!(tree(&e.repo, &id)["a.txt"].1, "dirty\n");
}

#[test]
fn split_index_repository_is_captured_and_left_alone() {
    let e = env();
    git(&e.repo, &["config", "core.splitIndex", "true"]);
    git(&e.repo, &["update-index", "--split-index"]);
    dirty_with_a_stash(&e);
    let before = state(&e.repo);
    assert!(before.iter().any(|s| s.starts_with("sharedindex.")), "control: no shared index");
    let id = e.stash_of(&e.checkpoint());
    assert_eq!(state(&e.repo), before);
    let files = tree(&e.repo, &id);
    assert_eq!((files["a.txt"].1.as_str(), files["new.txt"].1.as_str()), ("dirty\n", "staged\n"));
}

#[test]
fn temporary_folder_is_removed_after_success_and_failure() {
    let e = env();
    let scratch = e.root.join("scratch");
    write(&e.repo, "a.txt", "two\n");
    let (head, tree_ref) = checkpoint_git_refs(&e.repo, &e.repo, "l", &scratch);
    assert_ne!(head, tree_ref);
    assert!(e.scratch_is_empty());
    // A NUL byte makes the very last git command fail.
    let (head, tree_ref) = checkpoint_git_refs(&e.repo, &e.repo, "a\0b", &scratch);
    assert_eq!(head, Some(e.head_short()));
    assert_eq!(tree_ref, head);
    assert!(e.scratch_is_empty());
}

#[test]
fn temporary_folder_inside_the_workspace_is_refused() {
    let e = env();
    write(&e.repo, "a.txt", "two\n");
    let inside = e.repo.join("tmp");
    std::fs::create_dir(&inside).unwrap();
    let (head, tree_ref) = checkpoint_git_refs(&e.repo, &e.repo, "l", &inside);
    assert_eq!(tree_ref, head);
    assert!(std::fs::read_dir(&inside).unwrap().next().is_none());
}

// ---- cases without a stash commit ------------------------------------------

#[test]
fn clean_tree_uses_head() {
    let e = env();
    e.assert_head_only(&e.checkpoint());
}

#[test]
fn unmerged_index_uses_head() {
    let e = env();
    git(&e.repo, &["checkout", "-q", "-b", "side"]);
    write(&e.repo, "a.txt", "side\n");
    commit_all(&e.repo);
    git(&e.repo, &["checkout", "-q", "main"]);
    write(&e.repo, "a.txt", "main\n");
    commit_all(&e.repo);
    assert!(!try_git(&e.repo, &["merge", "side"]).status.success());
    let before = state(&e.repo);
    e.assert_head_only(&e.checkpoint());
    assert_eq!(state(&e.repo), before);
    let (head, tree_ref) = checkpoint_git_refs(&e.repo, &e.repo, "l", &e.root.join("scratch"));
    assert_eq!(head, tree_ref);
    assert!(e.scratch_is_empty());
}

#[test]
fn unborn_head_and_plain_folder_have_no_reference() {
    let e = env();
    let unborn = e.root.join("unborn");
    init(&unborn);
    write(&unborn, "x", "x\n");
    git(&unborn, &["add", "x"]);
    let plain = e.root.join("plain");
    std::fs::create_dir(&plain).unwrap();
    for ws in [unborn, plain] {
        let cp = e.checkpoint_in(&ws, "l");
        assert_eq!((cp.git_head, cp.git_tree_ref), (None, None), "{}", ws.display());
    }
}

#[test]
fn work_tree_must_be_the_repository_folder() {
    let e = env();
    // Another repository with the same history.
    let outside = e.root.join("outside");
    git(&e.root, &["clone", "-q", "--no-local", "repo", "outside"]);
    write(&outside, "a.txt", "other\n");
    git(&e.repo, &["config", "core.worktree", outside.to_str().unwrap()]);
    let (head, tree_ref) = checkpoint_git_refs(&e.repo, &e.repo, "l", &e.root.join("scratch"));
    assert!(head.is_some());
    assert_eq!(head, tree_ref);
}

// ---- links -----------------------------------------------------------------

/// A folder link: a junction on Windows (needs no privilege), else a symlink.
fn link_folder(target: &Path, link: &Path) {
    #[cfg(windows)]
    {
        let out = Command::new("cmd").args(["/D", "/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(out.status.success(), "mklink: {}", String::from_utf8_lossy(&out.stderr));
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn linked_folders_are_not_followed() {
    let e = env();
    write(&e.repo, "d/secret.txt", "inside\n");
    commit_all(&e.repo);
    let outside = e.root.join("outside");
    write(&outside, "secret.txt", "elsewhere\n");
    std::fs::remove_dir_all(e.repo.join("d")).unwrap();
    link_folder(&outside, &e.repo.join("d"));
    let id = git(&e.repo, &["hash-object", "--no-filters", outside.join("secret.txt").to_str().unwrap()]);

    e.checkpoint();
    assert!(!try_git(&e.repo, &["cat-file", "-e", &id]).status.success(), "unexpected object");
}

/// The link text is stored.
#[cfg(unix)]
#[test]
fn symlink_is_stored_as_a_link() {
    let e = env();
    write(&e.root, "outside.txt", "elsewhere\n");
    std::os::unix::fs::symlink("a.txt", e.repo.join("link")).unwrap();
    commit_all(&e.repo);
    std::fs::remove_file(e.repo.join("link")).unwrap();
    std::os::unix::fs::symlink("../outside.txt", e.repo.join("link")).unwrap();
    let id = e.stash_of(&e.checkpoint());
    assert_eq!(tree(&e.repo, &id)["link"], ("120000".to_string(), "../outside.txt".to_string()));
}

/// Creating a file symlink on Windows needs a privilege, so this uses git's
/// own `core.symlinks=false` form of one: a file holding the link text.
#[cfg(windows)]
#[test]
fn symlink_entry_keeps_its_mode_and_link_text() {
    let e = env();
    git(&e.repo, &["config", "core.symlinks", "false"]);
    write(&e.repo, "link", "a.txt");
    let blob = git(&e.repo, &["hash-object", "-w", "link"]);
    git(&e.repo, &["update-index", "--add", "--cacheinfo", &format!("120000,{blob},link")]);
    git(&e.repo, &["commit", "-q", "-m", "link"]);
    write(&e.root, "outside.txt", "elsewhere\n");
    write(&e.repo, "link", "../outside.txt");
    let id = e.stash_of(&e.checkpoint());
    assert_eq!(tree(&e.repo, &id)["link"], ("120000".to_string(), "../outside.txt".to_string()));
}

// ---- guard -----------------------------------------------------------------

/// The source with `#[cfg(test)]` items that have a body removed.
fn without_test_items(source: &str) -> String {
    let mut out = String::new();
    let mut lines = source.lines();
    while let Some(line) = lines.next() {
        if line.trim() != "#[cfg(test)]" {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let indent = &line[..line.len() - line.trim_start().len()];
        let close = format!("{indent}}}");
        for item in lines.by_ref() {
            if item.trim_start().starts_with("#[") {
                continue;
            }
            // `mod x;`, `use ...;` and one-line items end here.
            if item.trim_end().ends_with(';') || item.trim_end().ends_with('}') {
                break;
            }
            for body in lines.by_ref() {
                if body == close {
                    break;
                }
            }
            break;
        }
    }
    out
}

#[test]
fn git_is_only_started_through_the_hardened_wrapper() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let spawns = |code: &str| code.contains("new(\"git\")") || code.contains("command(\"git\")");
    let stash = |code: &str| code.contains("\"stash\"");
    let mut dirs = vec![src.clone()];
    let mut found = Vec::new();
    let mut scanned = 0;
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                if name != "tests" {
                    dirs.push(path);
                }
                continue;
            }
            if !name.ends_with(".rs") || name == "tests.rs" || name.ends_with("_tests.rs") {
                continue;
            }
            scanned += 1;
            let code = without_test_items(&std::fs::read_to_string(&path).unwrap());
            let wrapper = path == src.join("worktrees").join("mod.rs");
            if wrapper {
                assert!(spawns(&code), "control: the scan no longer sees the wrapper's own calls");
            }
            if (spawns(&code) && !wrapper) || stash(&code) {
                found.push(path);
            }
        }
    }
    assert!(scanned > 50, "control: only {scanned} files scanned");
    assert!(found.is_empty(), "start git through worktrees::hardened_git, and do not use stash: {found:?}");
}
