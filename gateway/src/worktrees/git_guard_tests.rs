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
    git(&r, &["commit", "-q", "-m", "init"]);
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
    for entry in [outside.clone(), "../../../other/.git/objects".to_string(), format!("\"{outside}\"")] {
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

/// The two steps the refusal names, followed on real borrowing clones.
#[test]
fn a_borrowing_clone_works_after_the_steps_in_the_refusal() {
    for how in [&["--shared"][..], &["--reference", "src"][..]] {
        let root = tempfile::tempdir().unwrap();
        let src = repo(root.path(), "src");
        let mut args = vec!["clone", "-q"];
        args.extend(how);
        args.extend(["src", "copy"]);
        git(root.path(), &args);
        let copy = root.path().join("copy");
        assert_refused_with(&copy, root.path(), BORROWED);
        git(&copy, &["repack", "-a", "-d", "-q"]);
        std::fs::remove_file(copy.join(".git/objects/info/alternates")).unwrap();
        std::fs::rename(&src, root.path().join("gone")).unwrap();
        stdout(hardened_git(&GitAt::repo(&copy)).unwrap(), &["fsck", "--full"]);
        assert_eq!(stdout(hardened_git(&GitAt::repo(&copy)).unwrap(), &["show", "HEAD:a.txt"]), "a");
    }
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
