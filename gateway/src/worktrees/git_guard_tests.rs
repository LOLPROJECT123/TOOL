//! What `hardened_git` fixes for the git process, and what it refuses before
//! git is started. Local folders only; the machine's own git config is never
//! changed.

use super::*;

fn plain_git(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).env("GIT_CONFIG_GLOBAL", GIT_NULL_DEVICE).env("GIT_CONFIG_NOSYSTEM", "1");
    c
}

fn git(dir: &Path, args: &[&str]) {
    let o = plain_git(dir).args(args).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
}

fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// A repository with one commit, in a folder under `root`.
fn repo(root: &Path, name: &str) -> PathBuf {
    let r = root.join(name);
    std::fs::create_dir_all(&r).unwrap();
    git(&r, &["init", "-q"]);
    for (k, v) in [("user.email", "t@local"), ("user.name", "T"), ("core.autocrlf", "false")] {
        git(&r, &["config", k, v]);
    }
    std::fs::write(r.join("a.txt"), "a\n").unwrap();
    git(&r, &["add", "."]);
    // No upkeep in the background: it drops a hand-made worktree entry that leads nowhere.
    git(&r, &["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-q", "-m", "init"]);
    r
}

fn add_config(repo: &Path, text: &[u8]) {
    use std::io::Write;
    std::fs::OpenOptions::new().append(true).open(repo.join(".git").join("config")).unwrap().write_all(text).unwrap();
}

fn stdout(mut cmd: Command, args: &[&str]) -> String {
    let o = cmd.args(args).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim_end_matches(['\n', '\r']).to_string()
}

fn refusal(dir: &Path) -> String {
    match hardened_git(&GitAt::repo(dir)) {
        Ok(_) => panic!("not refused"),
        Err(e) => e.to_string(),
    }
}

fn safe_values(cmd: &Command) -> Vec<String> {
    cmd.get_args().filter_map(|a| a.to_str()?.strip_prefix("safe.directory=").map(str::to_string)).collect()
}

// ---- safe.directory -------------------------------------------------------

#[test]
fn safe_directory_is_only_ever_the_folder_the_command_runs_in() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let here = fwd(&local_canonical(&r).unwrap());
    let other = fwd(&root.path().join("other"));
    let parent = fwd(&local_canonical(root.path()).unwrap());
    let value = |entries: &[&str]| {
        let entries: Vec<String> = entries.iter().map(|e| e.to_string()).collect();
        let (cmd, _) = hardened_git_with(&GitAt::repo(&r), &[&GitAt::repo(&r)], &entries, &[]).unwrap();
        safe_values(&cmd)
    };
    for covering in [vec!["*", other.as_str()], vec![here.as_str()], vec![fwd(&r).as_str()], vec![format!("{parent}/*").as_str()]] {
        assert_eq!(value(&covering), vec![here.clone()], "{covering:?}");
    }
    for unrelated in [vec![], vec![other.as_str()], vec![parent.as_str()], vec![format!("{other}/*").as_str()], vec!["//127.0.0.1/share"]] {
        assert_eq!(value(&unrelated), Vec::<String>::new(), "{unrelated:?}");
    }
    // A folder inside the repository: the repository's own folder is named.
    let sub = r.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let (cmd, _) = hardened_git_with(&GitAt::repo(&sub), &[&GitAt::repo(&sub)], &["*".to_string()], &[]).unwrap();
    assert_eq!(safe_values(&cmd), vec![here]);
}

/// git's own test switch makes it treat every folder as another user's.
#[test]
fn another_users_repository_has_its_config_read_or_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let marker = root.path().join("ran");
    std::fs::write(r.join(".gitattributes"), "*.txt filter=probe\n").unwrap();
    add_config(&r, format!("[filter \"probe\"]\n\tclean = \"echo x > '{}'; cat\"\n", fwd(&marker)).as_bytes());
    std::fs::write(r.join("a.txt"), "changed\n").unwrap();
    let env = [("GIT_TEST_ASSUME_DIFFERENT_OWNER".to_string(), "1".to_string())];

    let _ = plain_git(&r).envs(env.iter().cloned()).args(["-c", "safe.directory=*", "diff", "HEAD"]).output().unwrap();
    assert!(marker.exists(), "control: the filter runs in plain git");
    std::fs::remove_file(&marker).unwrap();

    let at = GitAt::repo(&r);
    let (cmd, filters) = hardened_git_with(&at, &[&at], &["*".to_string()], &env).unwrap();
    assert_eq!(filters, vec!["probe".to_string()]);
    assert!(stdout(cmd, &["diff", "HEAD"]).contains("+changed"));
    assert!(!marker.exists(), "the filter ran");

    let e = hardened_git_with(&at, &[&at], &[], &env).map(|_| ()).unwrap_err().to_string();
    assert!(e.contains("did not read this repository's config"), "{e}");
    assert!(!e.contains(&*root.path().file_name().unwrap().to_string_lossy()), "{e}");
    assert!(!marker.exists());
}

// ---- hooks ----------------------------------------------------------------

#[test]
fn every_hook_event_is_switched_off_with_a_plain_setting() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let args: Vec<String> = hardened_git(&GitAt::repo(&r)).unwrap().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    for event in HOOK_EVENTS {
        let setting = format!("hook.{event}.enabled=false");
        assert!(args.windows(2).any(|w| w[0] == "-c" && w[1] == setting), "{setting}");
    }
    assert!(args.contains(&format!("core.hooksPath={}", git_no_such_dir())));
}

/// The fixed settings alone stop a hook, whatever the config file says.
#[test]
fn a_config_hook_does_not_run() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let marker = root.path().join("ran");
    let mut cmd = hardened_git(&GitAt::repo(&r)).unwrap();
    add_config(&r, format!("[hook \"probe\"]\n\tevent = reference-transaction\n\tcommand = \"echo x > '{}'\"\n", fwd(&marker)).as_bytes());
    let o = cmd.args(["branch", "quiet"]).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!marker.exists(), "the hook ran");
}

// ---- filter names ---------------------------------------------------------

#[test]
fn odd_filter_names_are_switched_off() {
    let long = "n".repeat(300);
    for name in ["a b", "a.b.c", "x=y", "a=b.c d", "MiXed", "tab\there", "q'uote", "\u{e9}t\u{e9}", long.as_str()] {
        let root = tempfile::tempdir().unwrap();
        let r = repo(root.path(), "repo");
        let marker = root.path().join("ran");
        add_config(&r, format!("[filter \"{name}\"]\n\tclean = \"echo x > '{}'; cat\"\n\trequired = true\n", fwd(&marker)).as_bytes());
        std::fs::write(r.join(".gitattributes"), format!("*.txt filter={name}\n")).unwrap();
        std::fs::write(r.join("a.txt"), "changed\n").unwrap();
        let cmd = hardened_git(&GitAt::repo(&r)).unwrap();
        assert_eq!(stdout(cmd, &["config", "--get", &format!("filter.{name}.clean")]), "", "{name:?}");
        let cmd = hardened_git(&GitAt::repo(&r)).unwrap();
        stdout(cmd, &["diff", "HEAD"]);
        assert!(!marker.exists(), "{name:?} ran");
    }
}

#[test]
fn filter_names_that_differ_only_in_case_are_both_switched_off() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    add_config(&r, b"[filter \"Probe\"]\n\tclean = cat\n[filter \"probe\"]\n\tclean = cat\n");
    for name in ["Probe", "probe"] {
        let cmd = hardened_git(&GitAt::repo(&r)).unwrap();
        assert_eq!(stdout(cmd, &["config", "--get", &format!("filter.{name}.clean")]), "", "{name}");
    }
}

#[test]
fn unreadable_filter_names_are_refused() {
    for config in [&b"[filter \"two\nlines\"]\n\tclean = cat\n"[..], &b"[filter \"\xff\xfe\"]\n\tclean = cat\n"[..]] {
        let root = tempfile::tempdir().unwrap();
        let r = repo(root.path(), "repo");
        add_config(&r, config);
        assert!(refusal(&r).starts_with("Not run:"));
    }
}

/// A name too long for a command line stops the command from starting.
#[test]
fn a_very_long_filter_name_never_runs() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let marker = root.path().join("ran");
    let name = "n".repeat(20_000);
    add_config(&r, format!("[filter \"{name}\"]\n\tclean = \"echo x > '{}'; cat\"\n", fwd(&marker)).as_bytes());
    std::fs::write(r.join(".gitattributes"), format!("*.txt filter={name}\n")).unwrap();
    std::fs::write(r.join("a.txt"), "changed\n").unwrap();
    if let Ok(mut cmd) = hardened_git(&GitAt::repo(&r)) {
        let _ = cmd.args(["diff", "HEAD"]).output();
    }
    assert!(!marker.exists());
}

// ---- network and device paths --------------------------------------------

const SHARE: &str = "//127.0.0.1/harnessd-none";

#[test]
fn network_and_device_paths_are_told_from_local_ones() {
    for p in [r"\\host\share", "//host/share", r"/\host\share", r"\\.\pipe\x", r"\\?\UNC\host\share", r"\\?\GLOBALROOT\Device", r"\??\UNC\host\share", "//?/UNC/host/share"] {
        assert!(is_network_path(p), "{p}");
    }
    for p in [r"\\?\C:\Users", "//?/C:/Users", r"\??\C:\x", r"\\?\Volume{0000}\x", r"C:\x", "/home/x", r"\x", "x/y", ""] {
        assert!(!is_network_path(p), "{p}");
    }
}

#[test]
fn a_network_repository_or_worktree_is_refused_before_git_starts() {
    for dir in [r"\\127.0.0.1\harnessd-none", SHARE, r"\\.\harnessd-none", r"\\?\UNC\127.0.0.1\harnessd-none"] {
        let dir = Path::new(dir);
        let mut errors = vec![
            refusal(dir),
            workspace_head(dir).unwrap_err(),
            create_worktree(dir, "t", None).unwrap_err().to_string(),
            diff_worktree(dir, "t").unwrap_err().to_string(),
            remove_worktree(dir, "t", true).unwrap_err().to_string(),
            list_worktrees(dir).unwrap_err().to_string(),
        ];
        errors.push(worktree_git_at(dir, &worktrees_root(dir).join("t")).unwrap_err().to_string());
        for e in errors {
            assert!(e.contains(NETWORK_PATH), "{dir:?}: {e}");
        }
    }
}

#[test]
fn a_network_path_in_the_git_data_is_refused_before_git_starts() {
    let cases: [(&str, String); 3] = [
        (".git/commondir", format!("{SHARE}\n")),
        (".git/objects/info/alternates", format!("{SHARE}\n")),
        (".git/worktrees/w/gitdir", format!("{SHARE}/.git\n")),
    ];
    for (file, text) in cases {
        let root = tempfile::tempdir().unwrap();
        let r = repo(root.path(), "repo");
        let file = r.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        let e = refusal(&r);
        assert!(e.contains(NETWORK_PATH), "{file:?}: {e}");
    }
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(".git"), format!("gitdir: {SHARE}\n")).unwrap();
    assert!(refusal(root.path()).contains(NETWORK_PATH));
}

#[cfg(unix)]
#[test]
fn a_link_to_a_network_path_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    std::fs::remove_dir_all(r.join(".git").join("info")).unwrap();
    std::os::unix::fs::symlink(SHARE, r.join(".git").join("info")).unwrap();
    assert!(refusal(&r).contains(NETWORK_PATH));
}

#[test]
fn a_local_path_in_its_canonical_form_works() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let canon = std::fs::canonicalize(&r).unwrap();
    stdout(hardened_git(&GitAt::repo(&canon)).unwrap(), &["status", "--porcelain"]);
}

#[test]
fn the_work_tree_is_the_folder_holding_dot_git_whatever_the_config_says() {
    let root = tempfile::tempdir().unwrap();
    for (i, elsewhere) in [SHARE.to_string(), fwd(root.path())].iter().enumerate() {
        let r = repo(root.path(), &format!("repo-{i}"));
        git(&r, &["config", "core.worktree", elsewhere]);
        let top = stdout(hardened_git(&GitAt::repo(&r)).unwrap(), &["rev-parse", "--show-toplevel"]);
        assert_eq!(local_canonical(Path::new(&top)).unwrap(), local_canonical(&r).unwrap());
    }
}

// ---- alternates and commondir --------------------------------------------

/// An object that exists only in another repository, and that repository.
fn outside_object(root: &Path) -> (PathBuf, String) {
    let other = repo(root, "other");
    std::fs::write(other.join("s"), "outside\n").unwrap();
    let oid = stdout(plain_git(&other), &["hash-object", "-w", "s"]);
    (other, oid)
}

fn assert_refused_with(dir: &Path, root: &Path, reason: &str) {
    let e = refusal(dir);
    assert!(e.contains(reason), "{e}");
    assert!(!e.contains(&*root.file_name().unwrap().to_string_lossy()), "{e}");
}

#[test]
fn alternates_outside_the_repository_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let (other, oid) = outside_object(root.path());
    let alternates = r.join(".git/objects/info/alternates");
    let outside = fwd(&other.join(".git").join("objects"));
    // The last one steps back after a named folder.
    let back = "info/../../../../other/.git/objects".to_string();
    for entry in [outside.clone(), "../../../other/.git/objects".to_string(), format!("\"{outside}\""), back] {
        std::fs::write(&alternates, format!("# note\n{entry}\n")).unwrap();
        assert_refused_with(&r, root.path(), BORROWED);
    }
    // Reached through a second alternates file that is itself inside.
    let inner = r.join(".git").join("more");
    std::fs::create_dir_all(inner.join("info")).unwrap();
    std::fs::write(inner.join("info").join("alternates"), format!("{outside}\n")).unwrap();
    std::fs::write(&alternates, "../more\n").unwrap();
    assert_refused_with(&r, root.path(), BORROWED);

    std::fs::remove_file(inner.join("info").join("alternates")).unwrap();
    // Inside, but by way of a step back.
    std::fs::write(&alternates, "info/../../more\n").unwrap();
    assert_refused_with(&r, root.path(), BORROWED);
    std::fs::write(&alternates, "../more\n").unwrap();
    let out = hardened_git(&GitAt::repo(&r)).unwrap().args(["cat-file", "-e", &oid]).output().unwrap();
    assert!(!out.status.success(), "an alternate inside the repository is allowed, and holds nothing from outside");
}

#[test]
fn a_commondir_outside_the_repository_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let (other, _) = outside_object(root.path());
    std::fs::write(r.join(".git").join("commondir"), format!("{}\n", fwd(&other.join(".git")))).unwrap();
    assert_refused_with(&r, root.path(), OUTSIDE);
}

#[test]
fn a_linked_worktree_and_a_submodule_work() {
    let root = tempfile::tempdir().unwrap();
    let main = repo(root.path(), "main");
    let linked = root.path().join("linked");
    git(&main, &["worktree", "add", "-q", "-b", "side", &fwd(&linked)]);
    let lib = repo(root.path(), "lib");
    git(&main, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &fwd(&lib), "sub"]);
    for dir in [linked, main.join("sub")] {
        std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
        let status = stdout(hardened_git(&GitAt::repo(&dir)).unwrap(), &["status", "--porcelain"]);
        assert_eq!(status, " M a.txt", "{dir:?}");
        let top = stdout(hardened_git(&GitAt::repo(&dir)).unwrap(), &["rev-parse", "--show-toplevel"]);
        assert_eq!(local_canonical(Path::new(&top)).unwrap(), local_canonical(&dir).unwrap());
    }
}

/// Every file under `dir` with its bytes.
fn snapshot(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(folder) = todo.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                todo.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                files.insert(path, bytes);
            }
        }
    }
    files
}

/// A clone in `copy` that borrows its objects from `src`.
fn borrowing_clone(root: &Path, how: &[&str]) -> (PathBuf, PathBuf) {
    let src = repo(root, "src");
    let mut args = vec!["clone", "-q"];
    args.extend(how);
    args.extend(["src", "copy"]);
    git(root, &args);
    (src, root.join("copy"))
}

/// The command the refusal names, run in plain git on real borrowing clones.
#[test]
fn the_copy_the_refusal_describes_is_complete_and_leaves_the_original() {
    for how in [&["--shared"][..], &["--reference", "src"][..]] {
        let root = tempfile::tempdir().unwrap();
        let (src, borrowing) = borrowing_clone(root.path(), how);
        // No upkeep in the background: the folder is compared below.
        let upkeep_off = ["-c", "maintenance.auto=false", "-c", "gc.auto=0"];
        let commit = [&upkeep_off[..], &["-c", "user.name=T", "-c", "user.email=t@local", "commit", "-q", "-m", "more"]].concat();
        git(&borrowing, &["checkout", "-q", "-b", "side"]);
        std::fs::write(borrowing.join("side.txt"), "side\n").unwrap();
        git(&borrowing, &["add", "."]);
        git(&borrowing, &commit);
        let side = stdout(plain_git(&borrowing), &["rev-parse", "HEAD"]);
        git(&borrowing, &["checkout", "-q", "-"]);
        // What the message says is and is not copied.
        git(&borrowing, &["tag", "v1", "side"]);
        std::fs::write(borrowing.join("a.txt"), "stashed\n").unwrap();
        git(&borrowing, &["-c", "user.name=T", "-c", "user.email=t@local", "stash", "-q"]);
        std::fs::write(borrowing.join("untracked.txt"), "x").unwrap();
        git(&borrowing, &["config", "core.probe", "yes"]);
        assert_refused_with(&borrowing, root.path(), BORROWED);
        let before = snapshot(&borrowing);

        let command = BORROWED.split('`').nth(1).unwrap();
        let args: Vec<&str> = command
            .strip_prefix("git ")
            .unwrap()
            .replace("<this folder>", "copy")
            .replace("<new folder>", "complete")
            .leak()
            .split(' ')
            .collect();
        git(root.path(), &args);
        assert!(snapshot(&borrowing) == before, "the original changed");

        let complete = root.path().join("complete");
        assert!(!complete.join(".git/objects/info/alternates").exists());
        std::fs::rename(&src, root.path().join("src-gone")).unwrap();
        std::fs::rename(&borrowing, root.path().join("copy-gone")).unwrap();
        git(&complete, &["fsck", "--full"]);
        let run = || hardened_git(&GitAt::repo(&complete)).unwrap();
        assert_eq!(stdout(run(), &["rev-parse", "origin/side"]), side);
        assert_eq!(stdout(run(), &["show", "origin/side:side.txt"]), "side");
        assert_eq!(stdout(run(), &["show", "HEAD:a.txt"]), "a");
        assert_eq!(stdout(run(), &["rev-parse", "v1"]), side);
        assert_eq!(stdout(run(), &["for-each-ref", "refs/stash"]), "");
        assert!(!complete.join("untracked.txt").exists());
        assert!(!run().args(["config", "--get", "core.probe"]).output().unwrap().status.success());
        let origin = stdout(run(), &["remote", "get-url", "origin"]);
        assert_eq!(Path::new(&origin).file_name(), borrowing.file_name(), "{origin}");
    }
}

#[test]
fn a_refused_repository_gets_no_worktree_folder() {
    let root = tempfile::tempdir().unwrap();
    let (_, copy) = borrowing_clone(root.path(), &["--shared"]);
    let e = create_worktree(&copy, "t", None).unwrap_err().to_string();
    assert!(e.contains(BORROWED), "{e}");
    assert!(!worktrees_root(&copy).exists());
}

// ---- links in the git folder ----------------------------------------------

/// A folder link: a junction on Windows (no privilege needed), a symlink
/// elsewhere.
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

/// Move `from` to `to` and leave a link to it behind.
fn move_and_link(from: &Path, to: &Path) {
    std::fs::create_dir_all(from).unwrap();
    std::fs::rename(from, to).unwrap();
    link_folder(from, to);
}

#[test]
fn a_git_folder_linked_to_the_outside_is_refused() {
    for name in ["objects", "objects/pack", "objects/info", "info", "refs"] {
        let root = tempfile::tempdir().unwrap();
        let r = repo(root.path(), "repo");
        move_and_link(&r.join(".git").join(name), &root.path().join("moved"));
        assert_refused_with(&r, root.path(), LINKED_OUT);
    }
}

#[test]
fn a_link_that_stays_in_the_git_folder_works() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    for (name, to) in [("objects/pack", "packs-moved"), ("info", "info-moved")] {
        move_and_link(&r.join(".git").join(name), &r.join(".git").join(to));
    }
    std::fs::write(r.join("a.txt"), "changed\n").unwrap();
    assert_eq!(stdout(hardened_git(&GitAt::repo(&r)).unwrap(), &["status", "--porcelain"]), " M a.txt");
}

#[test]
fn hooks_linked_into_the_work_tree_are_accepted_and_do_not_run() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    move_and_link(&r.join(".git").join("hooks"), &r.join("hooks"));
    let marker = root.path().join("ran");
    let hook = r.join("hooks").join("reference-transaction");
    std::fs::write(&hook, format!("#!/bin/sh\necho x > '{}'\n", fwd(&marker))).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    git(&r, &["branch", "control"]);
    assert!(marker.exists(), "control: plain git runs the linked hook");
    std::fs::remove_file(&marker).unwrap();
    stdout(hardened_git(&GitAt::repo(&r)).unwrap(), &["branch", "quiet"]);
    assert!(!marker.exists(), "the hook ran");
}

#[cfg(unix)]
#[test]
fn a_git_file_linked_to_the_outside_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let outside = root.path().join("config");
    std::fs::rename(r.join(".git/config"), &outside).unwrap();
    std::os::unix::fs::symlink(&outside, r.join(".git/config")).unwrap();
    assert_refused_with(&r, root.path(), LINKED_OUT);
}

#[test]
fn a_plain_file_among_the_registered_worktrees_is_ignored() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    std::fs::create_dir_all(r.join(".git/worktrees")).unwrap();
    std::fs::write(r.join(".git/worktrees/.DS_Store"), "x").unwrap();
    stdout(hardened_git(&GitAt::repo(&r)).unwrap(), &["status", "--porcelain"]);
}

// ---- the repository git uses is the one checked ---------------------------

/// A repository borrowing from another, so that it is refused once checked.
fn borrowing_repo(root: &Path) -> PathBuf {
    let (other, _) = outside_object(root);
    let r = repo(root, "repo");
    std::fs::write(r.join(".git/objects/info/alternates"), format!("{}\n", fwd(&other.join(".git/objects")))).unwrap();
    r
}

#[test]
fn a_git_folder_with_an_unusual_head_is_checked() {
    let id = "1".repeat(40);
    for head in [format!("{id} x\n").into_bytes(), b"ref: refs/heads/\xff\n".to_vec(), b"junk".to_vec()] {
        let root = tempfile::tempdir().unwrap();
        let r = borrowing_repo(root.path());
        std::fs::write(r.join(".git/HEAD"), head).unwrap();
        assert_refused_with(&r, root.path(), BORROWED);
    }
}

#[test]
fn a_git_file_is_read_as_git_reads_it() {
    let root = tempfile::tempdir().unwrap();
    let r = borrowing_repo(root.path());
    std::fs::rename(r.join(".git"), r.join("data\u{a0}")).unwrap();
    std::fs::write(r.join(".git"), "gitdir: data\u{a0}\r\n").unwrap();
    assert_refused_with(&r, root.path(), BORROWED);
    assert_eq!(gitfile_target("gitdir:  a \r\n"), Some(" a "));
    for text in ["gitdir:a", " gitdir: a", "gitdir: \n", "gitdir: a\0b"] {
        assert_eq!(gitfile_target(text), None, "{text:?}");
    }
}

#[test]
fn a_git_file_pointing_nowhere_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let outer = repo(root.path(), "outer");
    let inner = outer.join("inner");
    std::fs::create_dir(&inner).unwrap();
    std::fs::write(inner.join(".git"), "gitdir: missing\n").unwrap();
    assert_refused_with(&inner, root.path(), NO_GITDIR);
}

#[test]
fn git_never_searches_above_a_git_folder() {
    let root = tempfile::tempdir().unwrap();
    let outer = repo(root.path(), "outer");
    let inner = outer.join("inner");
    std::fs::create_dir_all(inner.join(".git")).unwrap();
    std::fs::write(inner.join(".git/HEAD"), "ref: refs/heads/x\n").unwrap();
    std::fs::write(inner.join(".git/commondir"), ".\n").unwrap();
    let out = hardened_git(&GitAt::repo(&inner)).unwrap().args(["rev-parse", "--show-toplevel"]).output().unwrap();
    assert!(!out.status.success(), "git used {}", String::from_utf8_lossy(&out.stdout));
}

#[test]
fn a_path_git_cannot_be_held_to_is_refused_only_inside_another_repository() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join(format!("a{LIST_SEPARATOR}b"));
    std::fs::create_dir(&folder).unwrap();
    let r = repo(&folder, "repo");
    stdout(hardened_git(&GitAt::repo(&r)).unwrap(), &["status", "--porcelain"]);
    git(root.path(), &["init", "-q"]);
    assert_refused_with(&r, root.path(), "cannot be kept out of the repository above it");
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn a_path_that_is_not_unicode_is_refused() {
    #[cfg(windows)]
    let odd = <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&[0x61, 0xD800]);
    #[cfg(target_os = "linux")]
    let odd = <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(vec![0x61, 0xff]);
    let root = tempfile::tempdir().unwrap();
    let r = root.path().join(odd);
    std::fs::rename(repo(root.path(), "repo"), &r).unwrap();
    let sub = r.join("sub");
    std::fs::create_dir(&sub).unwrap();
    for dir in [&r, &sub] {
        assert_refused_with(dir, root.path(), NOT_UNICODE);
    }
}

// ---- a worktree in use ----------------------------------------------------

/// A repository with a worktree `t` of several files.
#[cfg(windows)]
fn repo_with_worktree(root: &Path) -> (PathBuf, PathBuf) {
    let r = repo(root, "repo");
    for i in 0..3 {
        std::fs::create_dir_all(r.join(format!("d{i}"))).unwrap();
        std::fs::write(r.join(format!("d{i}/f")), "x").unwrap();
    }
    git(&r, &["add", "."]);
    git(&r, &["-c", "user.name=T", "-c", "user.email=t@local", "commit", "-q", "-m", "more"]);
    let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
    (r, wt)
}

#[cfg(windows)]
#[test]
fn removing_a_worktree_in_use_says_so_and_removes_nothing() {
    use std::os::windows::fs::OpenOptionsExt;
    for held in [".git", "d1/f", "", "d1"] {
        let root = tempfile::tempdir().unwrap();
        let (r, wt) = repo_with_worktree(root.path());
        // Left by an earlier check that did not finish.
        let left = wt.with_file_name("t.in-use-check-0");
        std::fs::create_dir(&left).unwrap();
        std::fs::write(left.join("kept"), "x").unwrap();
        let before = snapshot(&wt);

        // A file held open (shared for reading only), or a running program
        // whose current folder is the worktree or a folder in it.
        let mut file = None;
        let mut child = None;
        if held.ends_with('f') || held == ".git" {
            file = Some(std::fs::OpenOptions::new().read(true).share_mode(1).open(wt.join(held)).unwrap());
        } else {
            let mut ping = Command::new("ping");
            ping.args(["-n", "600", "127.0.0.1"]).current_dir(wt.join(held)).stdout(std::process::Stdio::piped());
            let mut running = ping.spawn().unwrap();
            // It holds its current folder once it has started to write.
            std::io::Read::read_exact(running.stdout.as_mut().unwrap(), &mut [0]).unwrap();
            child = Some(running);
        }
        let results = [false, true].map(|force| remove_worktree(&r, "t", force).map_err(|e| e.to_string()));
        let after = snapshot(&wt);
        let listed = list_worktrees(&r).unwrap().len();
        drop(file);
        if let Some(mut c) = child {
            c.kill().unwrap();
            c.wait().unwrap();
        }

        // The outermost message is what the API returns.
        for result in results {
            assert_eq!(result.unwrap_err(), IN_USE, "{held:?}");
        }
        assert!(after == before, "{held:?}: files changed");
        assert_eq!(listed, 2, "{held:?}");
        remove_worktree(&r, "t", false).unwrap();
        assert!(!wt.exists(), "{held:?}");
        assert_eq!(std::fs::read(left.join("kept")).unwrap(), b"x");
    }
}

#[test]
fn a_worktree_git_has_no_data_for_is_named_and_left_alone() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
    std::fs::rename(r.join(".git/worktrees/t"), root.path().join("record")).unwrap();
    let before = snapshot(&wt);
    let errors = [remove_worktree(&r, "t", true).unwrap_err(), create_worktree(&r, "t", None).map(|_| ()).unwrap_err()];
    for e in errors.map(|e| e.to_string()) {
        assert!(e.contains(".harness-worktrees/t. Save anything you need"), "{e}");
        assert!(!e.contains(&*root.path().file_name().unwrap().to_string_lossy()), "{e}");
    }
    assert!(snapshot(&wt) == before);
}

// ---- a check that could not give the name back ----------------------------

/// The commit that exists only on the branch of the worktree `t`.
fn work_in(wt: &Path) -> String {
    std::fs::write(wt.join("done.txt"), "committed\n").unwrap();
    git(wt, &["add", "."]);
    git(wt, &["-c", "user.name=T", "-c", "user.email=t@local", "commit", "-q", "-m", "work"]);
    stdout(plain_git(wt), &["rev-parse", "HEAD"])
}

/// Git's record and the branch are still there, with the commit.
fn work_is_kept(r: &Path, commit: &str) {
    assert!(r.join(".git/worktrees/t/gitdir").is_file(), "git's record is gone");
    assert_eq!(stdout(plain_git(r), &["rev-parse", "harness/t"]), commit);
}

/// Remove `t` while a file in the folder is held open from the moment it has
/// its other name, so that it cannot be renamed back. Returns the handle.
#[cfg(windows)]
fn remove_with_the_name_stuck(r: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    let held = std::rc::Rc::new(std::cell::RefCell::new(None));
    let taken = held.clone();
    TEST_WINDOW.with(|w| {
        *w.borrow_mut() = Some(Box::new(move |aside: &Path| {
            let file = std::fs::OpenOptions::new().read(true).share_mode(1).open(aside.join("a.txt")).unwrap();
            *taken.borrow_mut() = Some(file);
        }))
    });
    let e = remove_worktree(r, "t", false).unwrap_err().to_string();
    TEST_WINDOW.with(|w| *w.borrow_mut() = None);
    assert!(e.contains("it is now at .harness-worktrees/t.in-use-check-0"), "{e}");
    assert!(e.ends_with("Rename it back to .harness-worktrees/t, then try again."), "{e}");
    let file = held.borrow_mut().take();
    file.unwrap()
}

#[cfg(windows)]
#[test]
fn a_folder_that_keeps_the_other_name_keeps_its_record_and_branch() {
    let root = tempfile::tempdir().unwrap();
    let (r, wt) = repo_with_worktree(root.path());
    let other = create_worktree(&r, "b", None).unwrap();
    let commit = work_in(&wt);
    std::fs::write(wt.join("a.txt"), "not committed\n").unwrap();
    let held = remove_with_the_name_stuck(&r);
    let aside = wt.with_file_name("t.in-use-check-0");
    work_is_kept(&r, &commit);

    for force in [true, false] {
        let e = remove_worktree(&r, "t", force).unwrap_err().to_string();
        assert!(e.ends_with("then try again."), "{e}");
        work_is_kept(&r, &commit);
    }
    // Removing another worktree prunes; the locked record stays.
    remove_worktree(&r, "b", false).unwrap();
    assert!(!Path::new(&other.path).exists());
    work_is_kept(&r, &commit);
    let e = create_worktree(&r, "t", None).map(|_| ()).unwrap_err().to_string();
    assert!(e.ends_with("then try again."), "{e}");
    work_is_kept(&r, &commit);
    assert_eq!(std::fs::read_to_string(aside.join("a.txt")).unwrap(), "not committed\n");

    // Freed: the next removal renames it back and goes on as usual.
    drop(held);
    let e = remove_worktree(&r, "t", false).unwrap_err().to_string();
    assert!(e.starts_with("git worktree remove failed"), "{e}");
    assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "not committed\n");
    assert!(!aside.exists() && !r.join(".git/worktrees/t/locked").exists());
    work_is_kept(&r, &commit);
    remove_worktree(&r, "t", true).unwrap();
    assert!(!wt.exists());
}

/// What an interrupted check leaves, on every system: the lock and the folder
/// under its other name. A folder renamed away for good is waited for.
#[test]
fn an_interrupted_check_is_put_right_or_waited_for() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
    let commit = work_in(&wt);
    std::fs::write(r.join(".git/worktrees/t/locked"), OWN_LOCK).unwrap();
    let elsewhere = root.path().join("elsewhere");
    std::fs::rename(&wt, &elsewhere).unwrap();
    let e = remove_worktree(&r, "t", true).unwrap_err().to_string();
    assert!(e.contains("Rename it back to .harness-worktrees/t, then try again."), "{e}");
    work_is_kept(&r, &commit);

    std::fs::rename(&elsewhere, wt.with_file_name("t.in-use-check-0")).unwrap();
    let e = create_worktree(&r, "t", None).map(|_| ()).unwrap_err().to_string();
    assert!(e.contains("already exists"), "{e}");
    assert!(wt.join("done.txt").is_file() && !r.join(".git/worktrees/t/locked").exists());
    remove_worktree(&r, "t", true).unwrap();
}

#[test]
fn an_owners_lock_is_respected_also_with_force() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
    let commit = work_in(&wt);
    for reason in ["on a USB stick", ""] {
        std::fs::write(r.join(".git/worktrees/t/locked"), reason).unwrap();
        for force in [false, true] {
            let e = remove_worktree(&r, "t", force).unwrap_err().to_string();
            assert!(e.contains("is locked with `git worktree lock`"), "{e}");
            work_is_kept(&r, &commit);
            assert!(wt.join("done.txt").is_file());
            assert_eq!(std::fs::read_to_string(r.join(".git/worktrees/t/locked")).unwrap(), reason);
        }
    }
}

#[cfg(windows)]
#[test]
fn create_and_remove_hold_the_repository_while_a_folder_has_its_other_name() {
    let root = tempfile::tempdir().unwrap();
    let (r, wt) = repo_with_worktree(root.path());
    let free = std::rc::Rc::new(std::cell::Cell::new(None));
    let (seen, repo_path) = (free.clone(), r.clone());
    TEST_WINDOW.with(|w| *w.borrow_mut() = Some(Box::new(move |_: &Path| seen.set(Some(repo_lock(&repo_path).try_lock().is_ok())))));
    remove_worktree(&r, "t", false).unwrap();
    TEST_WINDOW.with(|w| *w.borrow_mut() = None);
    assert_eq!(free.get(), Some(false), "another create or remove could run during the check");
    assert!(!wt.exists());
}

#[test]
fn two_removals_at_once_keep_the_record_until_one_has_removed_the_folder() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    for _ in 0..5 {
        let wt = PathBuf::from(create_worktree(&r, "t", None).unwrap().path);
        std::fs::write(wt.join("a.txt"), "not committed\n").unwrap();
        let both = [false, false].map(|_| {
            let r = r.clone();
            std::thread::spawn(move || remove_worktree(&r, "t", false).map_err(|e| e.to_string()))
        });
        for one in both.map(|t| t.join().unwrap()) {
            let e = one.unwrap_err();
            assert!(e.starts_with("git worktree remove failed"), "{e}");
        }
        assert!(r.join(".git/worktrees/t/gitdir").is_file() && wt.join("a.txt").is_file());
        remove_worktree(&r, "t", true).unwrap();
    }
}

#[test]
fn a_branch_left_by_an_earlier_worktree_is_named() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    git(&r, &["branch", "harness/t"]);
    let e = create_worktree(&r, "t", None).map(|_| ()).unwrap_err().to_string();
    assert!(e.contains("`git branch -D harness/t`"), "{e}");
    assert!(!worktrees_root(&r).join("t").exists());
}

// ---- unusual but normal repositories --------------------------------------

#[test]
fn a_config_without_a_format_version_is_accepted() {
    for config in ["[core]\n\tbare = false\n", "[remote \"o\"]\n\turl = x\n", "# nothing here\n[core]\n", ""] {
        let root = tempfile::tempdir().unwrap();
        let r = repo(root.path(), "repo");
        std::fs::write(r.join(".git").join("config"), config).unwrap();
        std::fs::write(r.join("a.txt"), "changed\n").unwrap();
        assert!(stdout(hardened_git(&GitAt::repo(&r)).unwrap(), &["diff", "HEAD"]).contains("+changed"), "{config:?}");
    }
    // The same when another user owns it: read if trusted, else refused.
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    std::fs::write(r.join(".git").join("config"), "[core]\n\tbare = false\n").unwrap();
    let env = [("GIT_TEST_ASSUME_DIFFERENT_OWNER".to_string(), "1".to_string())];
    let at = GitAt::repo(&r);
    assert!(hardened_git_with(&at, &[&at], &["*".to_string()], &env).is_ok());
    assert!(hardened_git_with(&at, &[&at], &[], &env).is_err());
}

#[test]
fn a_subfolder_of_a_repository_with_spaces_and_other_letters_works() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "my r\u{e9}po \u{fc} \u{4e2d}");
    let sub = r.join("sub folder \u{f1}");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(r.join("a.txt"), "changed\n").unwrap();
    let at = GitAt::repo(&sub);
    let (cmd, _) = hardened_git_with(&at, &[&at], &["*".to_string()], &[]).unwrap();
    assert_eq!(safe_values(&cmd), vec![git_form(&std::fs::canonicalize(&r).unwrap().to_string_lossy())]);
    assert_eq!(stdout(cmd, &["status", "--porcelain"]), " M a.txt");
    let top = stdout(hardened_git(&at).unwrap(), &["rev-parse", "--show-toplevel"]);
    assert_eq!(local_canonical(Path::new(&top)).unwrap(), local_canonical(&r).unwrap());
}

/// Every list is also given to git itself, which must agree.
#[test]
fn safe_directory_entries_match_as_git_matches_them() {
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "repo");
    let here = git_form(&std::fs::canonicalize(&r).unwrap().to_string_lossy());
    let above = git_form(&std::fs::canonicalize(root.path()).unwrap().to_string_lossy());
    let top_of_tree = above.rsplit_once('/').unwrap().0.to_string();
    let (all, parent, above_parent, below) = ("*".to_string(), format!("{above}/*"), format!("{top_of_tree}/*"), format!("{here}/*"));
    let none = String::new();
    let lists = [
        vec![&all], vec![&here], vec![&parent], vec![&above_parent], vec![&above], vec![&below],
        vec![&all, &none], vec![&here, &none], vec![&none, &here], vec![&here, &none, &above],
    ];
    let config = root.path().join("global.cfg");
    for list in lists {
        std::fs::write(&config, "").unwrap();
        let run = |args: &[&str]| plain_git(&r).env("GIT_CONFIG_GLOBAL", &config).args(args).output().unwrap();
        for entry in &list {
            assert!(run(&["config", "--global", "--add", "safe.directory", entry]).status.success());
        }
        let out = run(&["config", "--global", "--null", "--get-all", "safe.directory"]);
        let mut entries = Vec::new();
        add_safe_entries(&mut entries, &String::from_utf8(out.stdout).unwrap());
        let git_accepts = plain_git(&r)
            .env("GIT_CONFIG_GLOBAL", &config)
            .env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1")
            .args(["rev-parse", "--git-dir"])
            .output()
            .unwrap()
            .status
            .success();
        assert_eq!(safe_directory_for(&entries, &r).is_some(), git_accepts, "{list:?}");
    }
}

/// Drive letters are local, also `subst` and mapped network drives: canonicalize
/// gives the latter a `UNC` form, and the drive letter is kept then.
#[test]
fn windows_path_forms() {
    assert_eq!(plain_form(r"\\?\C:\a b"), Some(PathBuf::from(r"C:\a b")));
    assert_eq!(plain_form(r"\\?\UNC\host\share\x"), None);
    assert!(!is_network_path(r"Z:\repo"));
    let slashed = |s: &str| if cfg!(windows) { s.replace('\\', "/") } else { s.to_string() };
    assert_eq!(git_form(r"\\?\C:\a"), slashed(r"C:\a"));
    assert_eq!(git_form(r"\\?\UNC\host\share"), slashed(r"\\host\share"));
}

#[cfg(windows)]
#[test]
fn short_names_and_letter_case_name_the_same_folder() {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    extern "system" {
        fn GetShortPathNameW(long: *const u16, short: *mut u16, len: u32) -> u32;
    }
    let root = tempfile::tempdir().unwrap();
    let r = repo(root.path(), "A Longer Folder Name");
    let long: Vec<u16> = r.as_os_str().encode_wide().chain([0]).collect();
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetShortPathNameW(long.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    assert!(n > 0 && n < buf.len());
    // The same as the long name where the volume keeps no short names.
    let short = PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]));
    let upper = PathBuf::from(r.to_string_lossy().to_uppercase());
    let value = git_form(&std::fs::canonicalize(&r).unwrap().to_string_lossy());
    for dir in [&r, &short, &upper] {
        for entry in [&r, &short, &upper] {
            assert_eq!(safe_directory_for(&[fwd(entry)], dir), Some(value.clone()), "{dir:?} {entry:?}");
        }
        std::fs::write(r.join("a.txt"), "changed\n").unwrap();
        assert_eq!(stdout(hardened_git(&GitAt::repo(dir)).unwrap(), &["status", "--porcelain"]), " M a.txt", "{dir:?}");
    }
}
