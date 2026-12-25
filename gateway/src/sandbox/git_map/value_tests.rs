//! What the settings values make the scan keep or refuse.

use super::tests::{file_link, folder_link, git_dir, write};
use super::*;
use std::ffi::OsString;
use std::process::Command;

fn workspace() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let ws = canonical(t.path()).unwrap().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    (t, ws)
}

fn git(folder: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(folder).output().expect("git is needed for this test");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A path as a settings file has it.
fn value(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn kept(ws: &Path, outer: &[PathBuf]) -> Vec<String> {
    let map = scan_in(ws, MAX_ENTRIES, outer, Vec::new()).unwrap();
    map.hooks_dirs.iter().map(|p| value(p.strip_prefix(&map.workspace).unwrap())).collect()
}

/// The server of a share is not asked which folder a place on it is.
#[cfg(windows)]
#[test]
fn a_place_on_a_share_is_outside_by_its_text() {
    let (_t, ws) = workspace();
    let top = folder_key(&ws).unwrap();
    for place in [r"\\nowhere.invalid\share\hooks", r"\\?\UNC\nowhere.invalid\share\hooks"] {
        assert!(matches!(lies_in(Path::new(place), top), Ok(false)), "{place}");
    }
    assert_eq!(ASKED.take(), Vec::<PathBuf>::new());
}

/// What one of the project's files writes, by the file and its text.
#[cfg(windows)]
const PROJECT_VALUES: [(&str, &str, &str); 10] = [
    ("sub/.git", "gitdir: //nowhere.invalid/share/x\n", "`gitdir`"),
    ("sub/.git", "gitdir: \\\\nowhere.invalid\\share\\x\n", "`gitdir`"),
    ("sub/.git", "gitdir: Q:/repo/.git\n", "`gitdir`"),
    (".git/commondir", "//nowhere.invalid/share/x\n", "`commondir`"),
    (".git/worktrees/w/gitdir", "//nowhere.invalid/share/x/.git\n", "`gitdir`"),
    (".git/config", "[include]\n\tpath = //nowhere.invalid/share/inc\n", "`include.path`"),
    (".git/config", "[core]\n\thooksPath = //nowhere.invalid/share/hooks\n", "`core.hooksPath`"),
    (".git/config", "[core]\n\thooksPath = Q:/hooks\n", "`core.hooksPath`"),
    (".git/config", "[init]\n\ttemplateDir = //nowhere.invalid/share/tpl\n", "`init.templateDir`"),
    (".git/config", "[core]\n\tworktree = //nowhere.invalid/share/x\n\thooksPath = hooks\n", "`core.worktree`"),
];

#[cfg(windows)]
#[test]
fn a_network_place_written_in_the_project_is_turned_down_by_its_text() {
    let _drive = RemoteDrive::new(b'Q');
    for (file, text, what) in PROJECT_VALUES {
        let (_t, ws) = workspace();
        write(&ws.join(file), text);
        let said = scan_in(&ws, 100, &[], Vec::new()).unwrap_err();
        assert!(said.starts_with(&format!("Not run: {what} names a network or device place.")), "{text:?}: {said}");
        assert_eq!(ASKED.take(), Vec::<PathBuf>::new(), "{text:?}");
    }
}

/// The owner's own settings, outside the project, may name such a place.
#[cfg(windows)]
#[test]
fn the_owners_own_settings_may_name_a_share() {
    let (t, ws) = workspace();
    write(&ws.join(".git/config"), "");
    let owners = canonical(t.path()).unwrap().join("owners");
    write(&owners, "[core]\n\thooksPath = //nowhere.invalid/share/hooks\n");
    scan_in(&ws, 100, std::slice::from_ref(&owners), Vec::new()).unwrap();
    ASKED.take();
}

/// The `.git` file names a local folder, and that folder names the share.
#[cfg(windows)]
#[test]
fn a_repository_on_a_share_is_not_left_unread() {
    let _drive = RemoteDrive::new(b'Q');
    for named in ["//nowhere.invalid/share/repo.git\n", "Q:/repo.git\n"] {
        let (t, ws) = workspace();
        let away = canonical(t.path()).unwrap().join("repo");
        write(&away.join("commondir"), named);
        write(&ws.join(".git"), &format!("gitdir: {}\n", value(&away)));
        let said = scan_in(&ws, 100, &[], Vec::new()).unwrap_err();
        assert!(said.starts_with("Not run: the repository of this project is in a network share or WSL folder ("), "{said}");
        assert!(said.ends_with("clone the repository to a local disk and open that."), "{said}");
        assert!(!said.contains('/'), "{said}");
        assert_eq!(ASKED.take(), Vec::<PathBuf>::new(), "{named}");
    }
}

/// The repository the project's `.git` file leads to lies outside the project,
/// and its settings are the project's all the same.
#[cfg(windows)]
#[test]
fn the_settings_the_projects_git_file_leads_to_are_the_projects() {
    let (t, ws) = workspace();
    let away = canonical(t.path()).unwrap().join("repo");
    write(&away.join("config"), "[core]\n\thooksPath = //nowhere.invalid/share/hooks\n");
    write(&ws.join(".git"), &format!("gitdir: {}\n", value(&away)));
    let said = scan_in(&ws, 100, &[], Vec::new()).unwrap_err();
    assert!(said.starts_with("Not run: `core.hooksPath` names a network or device place."), "{said}");
    assert_eq!(ASKED.take(), Vec::<PathBuf>::new());
}

#[test]
fn the_template_folder_is_kept_like_a_hooks_folder() {
    let (t, ws) = workspace();
    git(&ws, &["init", "-q"]);
    write(&ws.join("tpl/hooks/post-checkout"), "#!/bin/sh\n");
    git(&ws, &["config", "init.templateDir", &value(&ws.join("tpl"))]);
    assert_eq!(kept(&ws, &[]), [".git/hooks", "tpl"]);

    // git copies from the folder that the owner's settings file names into a
    // repository it makes.
    let owners = t.path().join("owners");
    write(&owners, &format!("[init]\n\ttemplateDir = {}\n", value(&ws.join("tpl"))));
    let made = Command::new("git").args(["init", "-q", "made"]).current_dir(&ws).env("GIT_CONFIG_GLOBAL", &owners).env_remove("GIT_TEMPLATE_DIR").status();
    assert!(made.expect("git is needed for this test").success());
    assert!(ws.join("made/.git/hooks/post-checkout").is_file());

    // In a folder where no repository is yet.
    let (_u, plain) = workspace();
    // Each of these means no template.
    for none in ["", "/dev/null"] {
        write(&owners, &format!("[init]\n\ttemplateDir = {none}\n"));
        assert!(kept(&plain, std::slice::from_ref(&owners)).is_empty(), "{none:?}");
    }

    git(&ws, &["config", "init.templateDir", &value(&ws)]);
    let said = scan(&ws).unwrap_err();
    assert!(said.contains("init.templateDir names a folder that holds the whole workspace"), "{said}");
}

/// git takes a relative one from the folder the new repository is made in, so
/// no list of folders holds it.
#[test]
fn a_relative_template_folder_is_refused() {
    let (t, ws) = workspace();
    git_dir(&ws.join(".git"), "");
    write(&ws.join("sub/tpl/hooks/post-checkout"), "#!/bin/sh\n");
    let owners = t.path().join("owners");
    write(&owners, "[init]\n\ttemplateDir = tpl\n");
    let made = Command::new("git").args(["init", "-q", "sub"]).current_dir(&ws).env("GIT_CONFIG_GLOBAL", &owners).env_remove("GIT_TEMPLATE_DIR").status();
    assert!(made.expect("git is needed for this test").success());
    assert!(ws.join("sub/.git/hooks/post-checkout").is_file(), "what git does");
    std::fs::remove_dir_all(ws.join("sub/.git")).unwrap();

    let outer = scan_in(&ws, 100, std::slice::from_ref(&owners), Vec::new()).unwrap_err();
    git_dir(&ws.join(".git"), "[init]\n\ttemplateDir = :(optional)tpl\n");
    let own = scan_in(&ws, 100, &[], Vec::new()).unwrap_err();
    for said in [outer, own] {
        assert!(said.contains("init.templateDir is a relative path") && said.contains("write it in full, or remove the line"), "{said}");
    }

}

/// `GIT_TEMPLATE_DIR` of the gateway, judged like a settings value.
#[test]
fn the_template_variable_counts_like_a_value() {
    let (_t, ws) = workspace();
    git_dir(&ws.join(".git"), "");
    write(&ws.join("sub/tpl/hooks/post-checkout"), "#!/bin/sh\n");
    let with = |v: &str| scan_full(&ws, 100, &[], Vec::new(), Some(v.into()), true);
    assert_eq!(with(&value(&ws.join("sub/tpl"))).unwrap().hooks_dirs.len(), 2);
    assert_eq!(with("").unwrap().hooks_dirs.len(), 1);
    let said = with("tpl").unwrap_err();
    assert!(said.contains("GIT_TEMPLATE_DIR is a relative path") && said.contains("unset it, then restart TOOL"), "{said}");
    // A changed copy of it would name another folder.
    #[cfg(windows)]
    let odd: OsString = std::os::windows::ffi::OsStringExt::from_wide(&[b'C' as u16, b':' as u16, b'/' as u16, 0xd800]);
    #[cfg(unix)]
    let odd: OsString = std::os::unix::ffi::OsStringExt::from_vec(vec![b'/', 0xff]);
    let said = scan_full(&ws, 100, &[], Vec::new(), Some(odd), true).unwrap_err();
    assert!(said.contains("GIT_TEMPLATE_DIR is not valid text"), "{said}");
}

#[test]
fn the_optional_prefix_is_not_part_of_the_folder() {
    let (_t, ws) = workspace();
    let config = format!(
        "[core]\n\thooksPath = :(optional)hk\n[init]\n\ttemplateDir = :(optional){}\n",
        value(&ws.join("tpl"))
    );
    git_dir(&ws.join(".git"), &config);
    for folder in ["hk", "tpl"] {
        std::fs::create_dir_all(ws.join(folder)).unwrap();
    }
    let hooks = kept(&ws, &[]);
    for folder in ["hk", "tpl"] {
        assert!(hooks.contains(&folder.to_string()), "{hooks:?}");
    }
}

/// git takes an optional folder as soon as it is there, so one that a command
/// could make is not made for it: the run stops.
#[test]
fn a_missing_optional_folder_in_the_project_stops_the_run() {
    let (t, ws) = workspace();
    let outside = value(&canonical(t.path()).unwrap().join("not-there"));
    for (config, setting) in [
        ("[core]\n\thooksPath = :(optional)deep/hk\n".to_string(), "core.hooksPath"),
        (format!("[init]\n\ttemplateDir = :(optional){}\n", value(&ws.join("tpl"))), "init.templateDir"),
    ] {
        git_dir(&ws.join(".git"), &config);
        let said = scan_in(&ws, 100, &[], Vec::new()).unwrap_err();
        assert!(said.starts_with(setting) && said.contains("optional folder that is not there"), "{said}");
        assert!(said.contains("Take `:(optional)` out of the line, or make the folder yourself"), "{said}");
        assert!(!ws.join("deep").exists() && !ws.join("tpl").exists());
    }
    // Where no command can make it, it is left out.
    for folder in [outside.clone(), ".git/nothing".to_string()] {
        git_dir(&ws.join(".git"), &format!("[core]\n\thooksPath = :(optional){folder}\n"));
        scan_in(&ws, 100, &[], Vec::new()).unwrap();
    }
}

#[test]
fn a_missing_settings_file_in_the_project_is_refused_by_name() {
    let (t, ws) = workspace();
    let outside = canonical(t.path()).unwrap().join("nowhere");
    for name in ["GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM", "XDG_CONFIG_HOME"] {
        let home = outside.join("home");
        let vars = |k: &str, at: &Path| match k {
            "HOME" => Some(home.clone().into_os_string()),
            _ => (k == name).then(|| at.as_os_str().to_os_string()),
        };
        let scanned = |at: &Path| unix_settings_files(&|k| vars(k, at), &[], &ws);
        let said = scanned(&ws.join("not/yet")).unwrap_err();
        assert!(said.starts_with(name) && said.contains("not there and would be made in this project"), "{said}");
        assert!(said.contains("not/yet") && said.contains("unset the variable"), "{said}");
        assert_eq!(said.contains("create it"), !cfg!(windows), "{said}");
        #[cfg(windows)]
        {
            let at = ws.join("not/yet");
            let env = |k: &str| vars(k, &at);
            let computer = Computer { var: &env, path: vec![], installed: vec![], homes: vec![] };
            assert_eq!(windows_settings_files(&computer, &ws).unwrap_err(), said);
        }
        assert!(scanned(&outside).unwrap().is_empty(), "{name}");
    }
    // A file that is there is read and kept.
    write(&ws.join("cfg/git/config"), "");
    let env = |k: &str| match k {
        "HOME" => Some(outside.join("home").into_os_string()),
        _ => (k == "XDG_CONFIG_HOME").then(|| ws.join("cfg").into_os_string()),
    };
    assert_eq!(unix_settings_files(&env, &[], &ws).unwrap().len(), 1);
}

/// git reads a settings file as soon as it is there, wherever links lead to it.
#[test]
fn a_usual_settings_file_that_could_be_made_in_the_project_is_refused() {
    let (t, ws) = workspace();
    let base = canonical(t.path()).unwrap();
    write(&ws.join("dots/ignore"), "");
    let listed = |home: &Path| {
        let env = |k: &str| (k == "HOME").then(|| home.as_os_str().to_os_string());
        unix_settings_files(&env, &[], &ws)
    };
    for (n, what) in ["a folder link to a folder without the file", "a folder link to nothing", "a file link to nothing"]
        .iter()
        .enumerate()
    {
        for inside in [true, false] {
            let home = base.join(format!("home{n}{inside}"));
            std::fs::create_dir_all(home.join(".config")).unwrap();
            write(&home.join(".gitconfig"), "");
            let into = if inside { ws.clone() } else { base.join("elsewhere") };
            std::fs::create_dir_all(into.join("dots")).unwrap();
            match n {
                0 => folder_link(&home.join(".config/git"), &into.join("dots")),
                // Made and then taken away, for a link that needs its target.
                1 => {
                    std::fs::create_dir_all(into.join("gone")).unwrap();
                    folder_link(&home.join(".config/git"), &into.join("gone"));
                    std::fs::remove_dir(into.join("gone")).unwrap();
                }
                _ => {
                    std::fs::create_dir_all(home.join(".config/git")).unwrap();
                    std::fs::remove_file(home.join(".gitconfig")).unwrap();
                    if !file_link(&home.join(".gitconfig"), into.join("later").to_str().unwrap()) {
                        continue;
                    }
                    write(&home.join(".config/git/config"), "");
                }
            }
            match listed(&home) {
                Err(said) => assert!(inside && said.contains("would be made in this project"), "{what} {inside}: {said}"),
                Ok(_) => assert!(!inside, "{what} was taken"),
            }
        }
    }
    // The home folder as the project: its settings files would be made in it.
    let said = listed(&ws).unwrap_err();
    assert!(said.contains(".gitconfig") && said.contains("open a project folder that does not hold that place"), "{said}");
    // On Windows too.
    #[cfg(windows)]
    {
        let none = |_: &str| None;
        let computer = Computer { var: &none, path: vec![], installed: vec![], homes: vec![ws.clone()] };
        assert_eq!(windows_settings_files(&computer, &ws).unwrap_err(), said);
    }
}

#[test]
fn without_home_the_home_folder_counts() {
    let home = canonical(&home_folders()[0]).unwrap();
    match unix_settings_files(&|_| None, &[], &home) {
        Ok(files) => assert!(files.iter().any(|f| f.ends_with(".gitconfig") || f.ends_with("config")), "{files:?}"),
        Err(said) => assert!(said.contains("git looks for your settings in"), "{said}"),
    }
}

/// An older git takes `:(optional)` for part of a folder's name.
#[test]
fn the_optional_prefix_is_read_as_the_git_in_use_reads_it() {
    for (text, reads) in [
        ("git version 2.52.0\n", true),
        ("git version 2.56.1.windows.2\n", true),
        ("git version 3.0\n", true),
        ("git version 2.51.9\n", false),
        ("git version 1.99.0\n", false),
        ("git version unknown\n", false),
        ("", false),
    ] {
        assert_eq!(version_reads_optional(text), reads, "{text:?}");
    }
    let (_t, ws) = workspace();
    git_dir(&ws.join(".git"), "[core]\n\thooksPath = :(optional)hk\n");
    std::fs::create_dir_all(ws.join("hk")).unwrap();
    let has_hk = |reads| {
        let map = scan_full(&ws, 100, &[], Vec::new(), None, reads);
        map.is_ok_and(|m| m.hooks_dirs.contains(&ws.join("hk")))
    };
    assert!(has_hk(true));
    assert!(!has_hk(false));
}

#[test]
fn one_older_or_silent_git_keeps_the_literal_reading() {
    let gits = [PathBuf::from("new"), PathBuf::from("other")];
    let with = |other: Option<&str>| {
        let ask = |git: &Path| match git.to_str() {
            Some("new") => Some("git version 2.53.0\n".to_string()),
            _ => other.map(str::to_string),
        };
        all_read_optional(&gits, &ask)
    };
    assert!(with(Some("git version 2.52.0\n")));
    assert!(!with(Some("git version 2.51.0\n")));
    assert!(!with(None));
    assert!(!all_read_optional(&[], &|_| Some("git version 2.53.0".into())));
}

/// Every installation is asked, and a program in the project is not started.
#[cfg(windows)]
#[test]
fn every_installed_git_outside_the_project_is_asked() {
    let (t, ws) = workspace();
    let base = canonical(t.path()).unwrap();
    for git in ["one/cmd/git.exe", "one/mingw64/bin/git.exe", "two/bin/git.exe", "shim/git.exe"] {
        write(&base.join(git), "");
    }
    write(&ws.join("tools/cmd/git.exe"), "");
    let none = |_: &str| None;
    let computer = Computer {
        var: &none,
        path: vec![base.join("shim"), ws.join("tools/cmd")],
        installed: vec![base.join("one"), base.join("two"), ws.join("tools")],
        homes: vec![],
    };
    let found: Vec<String> = windows_gits(&computer, &ws)
        .unwrap()
        .iter()
        .map(|p| value(p.strip_prefix(&base).unwrap()))
        .collect();
    assert_eq!(found, ["one/cmd/git.exe", "one/mingw64/bin/git.exe", "shim/git.exe", "two/bin/git.exe"]);
}

#[test]
fn the_second_look_names_its_cause() {
    let (t, ws) = workspace();
    for n in ["a", "b", "c"] {
        write(&ws.join(n), "");
    }
    let mut scan = Scan { ws: ws.clone(), max: 1, ..Default::default() };
    scan.watched.insert((0, 0), t.path().join("owners"));
    let said = scan.check_second_names().unwrap_err();
    assert!(said.contains("owners has a second name") && said.contains("plain copy"), "{said}");

    assert!(long_look_line("owners", std::time::Duration::from_secs(1)).is_none());
    let line = long_look_line("owners", std::time::Duration::from_secs(23)).unwrap();
    assert!(line.contains("owners") && line.contains("23 s") && line.contains("plain copy"), "{line}");
}

/// git reads such a file from each repository's top folder.
#[test]
fn a_relative_settings_variable_is_named_and_refused() {
    let (_w, ws) = workspace();
    for name in ["GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM", "XDG_CONFIG_HOME"] {
        let env = |k: &str| (k == name).then(|| OsString::from("rel.cfg"));
        let said = unix_settings_files(&env, &[], &ws).unwrap_err();
        assert!(said.starts_with(name) && said.contains("relative path"), "{said}");
        #[cfg(windows)]
        {
            let computer = Computer { var: &env, path: vec![], installed: vec![], homes: vec![] };
            assert_eq!(windows_settings_files(&computer, &ws).unwrap_err(), said);
            // A root without a drive: which file it is depends on the repository.
            let env = |k: &str| (k == name).then(|| OsString::from("\\rooted.cfg"));
            let computer = Computer { var: &env, path: vec![], installed: vec![], homes: vec![] };
            assert_eq!(windows_settings_files(&computer, &ws).unwrap_err(), said);
        }
    }
    let none = |k: &str| (k == "GIT_CONFIG_GLOBAL").then(|| OsString::from("/dev/null"));
    assert!(unix_settings_files(&none, &[], &ws).is_ok());
}

#[cfg(windows)]
#[test]
fn a_drive_without_a_separator_is_refused() {
    let (_t, ws) = workspace();
    for config in [
        "[core]\n\thooksPath = C:hooks\n",
        "[init]\n\ttemplateDir = c:tpl\n",
        "[include]\n\tpath = C:more\n",
        "[core]\n\thooksPath = h\n\tworktree = C:tree\n",
    ] {
        git_dir(&ws.join(".git"), config);
        let said = scan_in(&ws, 100, &[], Vec::new()).unwrap_err();
        assert!(said.contains("drive without a folder separator"), "{config}: {said}");
        assert!(said.contains("config"), "the file is named: {said}");
    }
}

#[test]
fn the_last_core_worktree_counts_as_in_git() {
    let (_t, ws) = workspace();
    let repo = ws.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    for folder in ["first", "last", "included"] {
        std::fs::create_dir_all(ws.join(folder)).unwrap();
    }
    // Relative values count from the git folder.
    let beside = |name: &str| value(&ws.join(name));
    let config = std::fs::read_to_string(repo.join(".git/config")).unwrap();
    write(&repo.join(".git/more"), &format!("[core]\n\tworktree = {}\n", beside("included")));
    write(
        &repo.join(".git/config"),
        &format!(
            "{config}[core]\n\tworktree = {}\n\tworktree = {}\n\thooksPath = h\n[include]\n\tpath = more\n",
            beside("first"),
            beside("last")
        ),
    );
    let git_dir = value(&repo.join(".git"));
    let tree = git(&ws.join("first"), &[&format!("--git-dir={git_dir}"), "rev-parse", "--show-toplevel"]);
    assert_eq!(canonical(Path::new(&tree)).unwrap(), canonical(&ws.join("last")).unwrap(), "what git does");
    let hooks = kept(&ws, &[]);
    assert!(hooks.contains(&"last/h".to_string()), "{hooks:?}");
    assert!(!hooks.iter().any(|h| h == "first/h" || h == "included/h"), "{hooks:?}");
}

/// The owner's terminal may not have the variables TOOL was started with.
#[test]
fn a_settings_variable_takes_no_usual_file_away() {
    let (t, ws) = workspace();
    git_dir(&ws.join(".git"), "");
    let base = canonical(t.path()).unwrap();
    let (home, xdg, global) = (base.join("home"), base.join("xdg"), base.join("global"));
    let hooks = |file: &Path, folder: &str| write(file, &format!("[core]\n\thooksPath = {}\n", value(&ws.join(folder))));
    let listed = |global: &str| {
        let vars = [
            ("HOME", value(&home)),
            ("XDG_CONFIG_HOME", value(&xdg)),
            ("GIT_CONFIG_GLOBAL", global.to_string()),
            ("GIT_CONFIG_SYSTEM", value(&base.join("system-var"))),
        ];
        let env = |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v));
        kept(&ws, &unix_settings_files(&env, &[base.join("system")], &ws).unwrap())
    };
    write(&global, "");
    hooks(&home.join(".gitconfig"), "h-home");
    assert_eq!(listed(&value(&global)), [".git/hooks", "h-home"]);
    std::fs::remove_file(home.join(".gitconfig")).unwrap();
    hooks(&xdg.join("git/config"), "h-xdg");
    assert_eq!(listed(&value(&global)), [".git/hooks", "h-xdg"]);
    hooks(&home.join(".gitconfig"), "h-home");
    hooks(&global, "h-global");
    assert_eq!(listed(&value(&global)), [".git/hooks", "h-global", "h-home", "h-xdg"]);
    for none in [String::new(), "/dev/null".to_string(), value(&base.join("missing"))] {
        assert_eq!(listed(&none), [".git/hooks", "h-home", "h-xdg"], "{none:?}");
    }
    // Both system files, and both XDG places.
    hooks(&base.join("system"), "h-system");
    hooks(&base.join("system-var"), "h-system-var");
    hooks(&home.join(".config/git/config"), "h-home-xdg");
    assert_eq!(
        listed(&value(&global)),
        [".git/hooks", "h-global", "h-home", "h-home-xdg", "h-system", "h-system-var", "h-xdg"]
    );
}

#[test]
fn a_second_name_of_an_outside_settings_file_in_the_project_is_refused() {
    let (t, ws) = workspace();
    git_dir(&ws.join(".git"), "");
    let base = canonical(t.path()).unwrap();
    let (owners, included) = (base.join("owners"), base.join("included"));
    write(&owners, "[include]\n\tpath = included\n");
    write(&included, "");
    let scanned = || scan_in(&ws, 100, std::slice::from_ref(&owners), Vec::new());
    // More names, all outside: nothing to keep a command from.
    std::fs::hard_link(&owners, base.join("elsewhere")).unwrap();
    scanned().unwrap();
    std::fs::create_dir_all(ws.join("deep/er")).unwrap();
    for (file, what) in [(&owners, "owners"), (&included, "included")] {
        let name = ws.join("deep/er/notes");
        std::fs::hard_link(file, &name).unwrap();
        let said = scanned().unwrap_err();
        assert!(said.starts_with("Not run: ") && said.contains("notes is a second name") && said.contains(what), "{said}");
        std::fs::remove_file(&name).unwrap();
    }
    scanned().unwrap();
}

#[test]
fn a_slow_listing_says_first_to_run_the_command_again() {
    let said = |why: &str| not_listed(Path::new("index"), why, "git smaller");
    let slow = said("git took too long to list the folder trees (more than 10 seconds)");
    assert!(slow.contains("seconds). Run the command again; TOOL goes on where it stopped. If this repository is yours, run `git smaller`"), "{slow}");
    let large = said("there are too many submodules below a folder");
    assert!(large.starts_with("Not run: ") && !large.contains("again") && large.contains("run `git smaller`"), "{large}");
    let other = said("a folder tree is damaged");
    assert!(!other.contains("git smaller"), "{other}");
}

/// Each note that sends the owner to git says whose repository that is for.
#[test]
fn the_note_about_a_refused_change_says_whose_repository() {
    for part in ["If this repository is yours, commit from a normal terminal.", "If a command made it, look at its settings and hooks first, or remove it."] {
        assert!(NOT_SAVED_NOTE.contains(part), "{NOT_SAVED_NOTE}");
    }
}

fn listings() -> Vec<PathBuf> {
    LISTINGS.with(|l| l.take())
}

/// No folder above the project is listed to tell where a file would be made, so
/// the time does not depend on how much such a folder holds. Listings are
/// counted, so a few files are enough.
#[test]
fn a_crowded_folder_above_the_project_is_not_listed() {
    let (t, _) = workspace();
    let many = canonical(t.path()).unwrap().join("many");
    let ws = many.join("project");
    for n in 0..3 {
        write(&many.join(format!("f{n}")), "");
    }
    git_dir(&ws.join(".git"), &format!("[core]\n\thooksPath = :(optional){}\n", value(&many.join("no-hooks"))));
    let env = |k: &str| (k == "HOME").then(|| many.join("home").into_os_string());
    listings();
    unix_settings_files(&env, &[], &ws).unwrap();
    #[cfg(windows)]
    {
        let computer = Computer { var: &env, path: vec![], installed: vec![], homes: vec![many.join("home")] };
        windows_settings_files(&computer, &ws).unwrap();
        windows_gits(&computer, &ws).unwrap();
    }
    scan_full(&ws, 100, &[], Vec::new(), None, true).unwrap();
    let listed = listings();
    if cfg!(target_os = "macos") {
        let once: BTreeSet<&PathBuf> = listed.iter().collect();
        assert_eq!(once.len(), listed.len(), "{listed:?}");
    } else {
        assert!(listed.is_empty(), "{listed:?}");
    }
    // A name that is not there asks for no listing of the folder it would be in.
    as_disk_spells(&many.join("missing/deeper"));
    assert!(listings().iter().all(|f| !f.starts_with(&many)));
    // A listing is counted where there is one.
    as_disk_spells(&many.join("f0"));
    assert!(listings().contains(&many));
}

#[test]
fn only_a_settings_file_that_would_be_made_in_the_project_stops_the_run() {
    let (t, _) = workspace();
    let base = canonical(t.path()).unwrap();
    let ws = base.join("up/ws");
    std::fs::create_dir_all(&ws).unwrap();
    let with = |ws: &Path, file: PathBuf| {
        let env = |k: &str| match k {
            "HOME" => Some(base.join("home").into_os_string()),
            _ => (k == "GIT_CONFIG_GLOBAL").then(|| file.clone().into_os_string()),
        };
        unix_settings_files(&env, &[], ws)
    };
    with(&ws, base.join("up/beside.cfg")).unwrap();
    with(&ws, base.join("above.cfg")).unwrap();
    with(&ws, base.join("up/ws-and-more/x.cfg")).unwrap();
    assert!(with(&ws, ws.join("inside.cfg")).is_err());
    assert!(with(&ws, ws.join("not/there/inside.cfg")).is_err());
    // Through a link above the project.
    folder_link(&base.join("link"), &base.join("up"));
    assert!(with(&ws, base.join("link/ws/inside.cfg")).is_err());
    assert!(with(&base.join("link/ws"), ws.join("inside.cfg")).is_err());
    with(&ws, base.join("link/beside.cfg")).unwrap();
    // In other letters, for the project, the file and a folder above.
    #[cfg(any(windows, target_os = "macos"))]
    {
        assert!(with(&ws, base.join("UP/WS/inside.cfg")).is_err());
        assert!(with(&base.join("Up/Ws"), ws.join("inside.cfg")).is_err());
        git_dir(&ws.join(".git"), &format!("[core]\n\thooksPath = :(optional){}\n", value(&base.join("UP/WS/hk"))));
        assert!(scan_full(&ws, 100, &[], Vec::new(), None, true).is_err());
    }
}

/// A folder may have a second, short name.
#[cfg(windows)]
#[test]
fn a_short_name_leads_to_the_same_folder() {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    extern "system" {
        fn GetShortPathNameW(long: *const u16, short: *mut u16, len: u32) -> u32;
    }
    let (t, _) = workspace();
    let ws = canonical(t.path()).unwrap().join("a folder with a long name");
    std::fs::create_dir_all(&ws).unwrap();
    let long: Vec<u16> = ws.as_os_str().encode_wide().chain([0]).collect();
    let mut short = [0u16; 600];
    // SAFETY: a terminated string and a buffer of the length given.
    let len = unsafe { GetShortPathNameW(long.as_ptr(), short.as_mut_ptr(), 600) } as usize;
    let short = PathBuf::from(OsString::from_wide(&short[..len]));
    if short.file_name() == ws.file_name() {
        println!("this disk makes no short names");
        return;
    }
    let here = folder_key(&ws).unwrap();
    assert!(lies_in(&short.join("not/there"), here).unwrap());
    assert_eq!(as_disk_spells(&short).file_name(), short.file_name());
}

#[test]
fn an_identity_that_cannot_be_read_is_refused() {
    let (t, ws) = workspace();
    let base = canonical(t.path()).unwrap();
    let git = ws.join(".git");
    git_dir(&git, "");
    std::fs::create_dir_all(base.join("locked")).unwrap();
    let unreadable = |p: Option<PathBuf>| TOLD.with(|t| *t.borrow_mut() = p.map(|p| (p, None)));
    let git_dirs = BTreeSet::from([git.clone()]);
    let here = folder_key(&ws).unwrap();
    // Outside the project, but not provably.
    unreadable(Some(base.join("locked")));
    let outside = base.join("locked/x.cfg");
    let said = could_be_made_in(&outside, here).unwrap_err();
    assert!(said.contains("could not be read") && said.contains("locked"), "{said}");
    assert!(said.contains("read access") && said.contains("restart TOOL"), "{said}");
    // Found in the project all the same.
    unreadable(Some(ws.join("sub")));
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    assert!(could_be_made_in(&ws.join("sub/x.cfg"), here).unwrap());
    unreadable(Some(ws.clone()));
    assert!(none_could_be_made(&[outside], &[], &ws).is_err());
    assert!(could_be_made(&ws.join("hk"), &ws, &git_dirs).is_err());
    // Whether it lies in a git folder cannot be told either.
    unreadable(Some(git.clone()));
    assert!(could_be_made(&ws.join("hk"), &ws, &git_dirs).is_err());
    unreadable(None);
    assert!(could_be_made(&ws.join("hk"), &ws, &git_dirs).unwrap());
    assert!(!could_be_made(&git.join("hk"), &ws, &git_dirs).unwrap());
}

#[test]
fn a_folder_without_a_number_is_not_told_apart_on_the_projects_disk() {
    let (t, ws) = workspace();
    let base = canonical(t.path()).unwrap();
    let other = base.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let here = folder_key(&ws).unwrap();
    let answer = |at: &Path, key: Key| TOLD.with(|t| *t.borrow_mut() = Some((at.to_path_buf(), Some(key))));
    for none in [0, u64::MAX] {
        answer(&other, (here.0, none));
        let said = could_be_made_in(&other.join("x.cfg"), here).unwrap_err();
        assert!(said.contains("no numbers that TOOL can use") && said.contains("on another disk"), "{none}: {said}");
        // On another volume it is another folder all the same.
        answer(&other, (here.0.wrapping_add(1), none));
        assert!(!could_be_made_in(&other.join("x.cfg"), here).unwrap());
        // The project's own.
        answer(&ws, (here.0, none));
        let said = none_could_be_made(&[], &[], &ws).unwrap_err();
        assert!(said.contains("gives folders no numbers"), "{none}: {said}");
    }
    TOLD.with(|t| *t.borrow_mut() = None);
}

/// The message around a sentence adds no second full stop.
#[test]
fn a_refusal_ends_in_one_full_stop() {
    for reason in ["open another folder.", "open another folder"] {
        let said = refused(reason);
        assert!(said.ends_with("(open another folder)."), "{said}");
    }
}

/// Where a drive is not there, nothing can be told about a file on it.
#[cfg(windows)]
#[test]
fn a_missing_drive_is_named() {
    let (_t, ws) = workspace();
    let Some(drive) = ('D'..='Z').rev().map(|c| PathBuf::from(format!("{c}:\\"))).find(|d| !d.exists()) else { return };
    let name = value(&drive);
    let file = could_be_made_in(&drive.join("home/.gitconfig"), folder_key(&ws).unwrap()).unwrap_err();
    let folder = could_be_made(&drive.join("hooks"), &ws, &BTreeSet::new()).unwrap_err().say();
    for said in [file, folder] {
        assert!(said.contains(&format!("the drive {name} is not there")) && said.contains("setting that names it (HOME, or HOMEDRIVE and HOMEPATH)"), "{said}");
    }
}

/// Windows and macOS take other letter case for a name.
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn a_path_is_named_as_the_disk_spells_it() {
    let (_t, ws) = workspace();
    write(&ws.join("Sub/File"), "");
    let written = ws.join("sUB").join("fILE");
    assert_eq!(as_disk_spells(&written), as_disk_spells(&ws).join("Sub").join("File"));
    assert_eq!(spelled_for(&ws, &written), ws.join("Sub").join("File"));
    // What is not there stays as written.
    assert_eq!(spelled_for(&ws, &ws.join("sub/Not/There")), ws.join("Sub").join("Not").join("There"));
}
