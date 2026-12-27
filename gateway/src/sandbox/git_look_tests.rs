//! Temporary folders only; the machine's own git config is never changed.

use super::*;
use crate::sandbox::{run_isolated_opts, RunOptions, SandboxTier};

fn project() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(t.path()).map(|c| crate::sandbox::strip_verbatim_prefix(&c)).unwrap();
    let ws = ws.join("project");
    std::fs::create_dir(&ws).unwrap();
    (t, ws)
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The smallest layout git reads settings from.
fn git_folder(g: &Path, config: &str) {
    write(&g.join("HEAD"), "ref: refs/heads/main\n");
    write(&g.join("config"), config);
    std::fs::create_dir_all(g.join("objects/info")).unwrap();
    std::fs::create_dir_all(g.join("refs/heads")).unwrap();
}

/// Real git that reads no settings of the machine it runs on.
fn plain_git(dir: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("git");
    c.current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
        .env("GIT_CONFIG_NOSYSTEM", "1");
    c
}

/// Whether git can start a shell there, for the message of a failed proof.
fn shell_probe(dir: &Path) -> String {
    match plain_git(dir).args(["-c", "alias.probe=!echo a shell ran", "probe"]).output() {
        Ok(o) => {
            let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            format!("{}: {out}{err}", o.status)
        }
        Err(e) => format!("git did not start: {e}"),
    }
}

fn git(dir: &Path, args: &[&str]) {
    let o = plain_git(dir)
        // Else a commit leaves git tidying up behind it, and that removes the
        // made-up worktree folders of these tests while they run.
        .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
        .args(["-c", "user.name=T", "-c", "user.email=t@local", "-c", "protocol.file.allow=always"])
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
}

/// What `make` leaves behind, as the lines of a result.
fn after(ws: &Path, make: impl FnOnce()) -> Vec<String> {
    let before = Listing::take(ws);
    make();
    compare(&before, &Listing::take(ws), true).lines()
}

fn one(lines: &[String], path: &str, why: &str) {
    let wanted = format!("TOOL: the new repository at \"{path}\" could make git start programs, because of {why}.");
    assert!(lines.len() == 1 && lines[0].starts_with(&wanted), "{path} {why}: {lines:?}");
}

const PROGRAM: &str = "[core]\n\tfsmonitor = secret-program --token=abc\n";

#[test]
fn what_git_itself_makes_is_not_mentioned() {
    let (_t, ws) = project();
    let lines = after(&ws, || {
        git(&ws, &["init", "-q", "fresh"]);
        std::fs::write(ws.join("fresh/a.txt"), "a\n").unwrap();
        git(&ws.join("fresh"), &["add", "."]);
        git(&ws.join("fresh"), &["commit", "-q", "-m", "one"]);
        git(&ws.join("fresh"), &["config", "user.email", "t@local"]);
        git(&ws.join("fresh"), &["branch", "config"]);
        git(&ws.join("fresh"), &["branch", "hooks/x"]);
        git(&ws, &["clone", "-q", "fresh", "copy"]);
        git(&ws, &["init", "-q", "--bare", "bare.git"]);
        git(&ws.join("fresh"), &["worktree", "add", "-q", "../beside"]);
    });
    assert!(lines.is_empty(), "{lines:?}");
}

#[test]
fn a_linked_worktree_is_judged_with_its_new_repository() {
    let (_t, ws) = project();
    let lines = after(&ws, || {
        git(&ws, &["init", "-q", "fresh"]);
        git(&ws.join("fresh"), &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&ws.join("fresh"), &["worktree", "add", "-q", "../beside"]);
        git(&ws.join("fresh"), &["config", "core.fsmonitor", "x"]);
    });
    // What shares the settings is named too: git would read them from there.
    let named: Vec<&str> = lines.iter().filter_map(|l| l.split('"').nth(1)).collect();
    assert_eq!(named, ["beside/.git", "fresh/.git", "fresh/.git/worktrees/beside"], "{lines:?}");
    assert!(lines.iter().all(|l| l.contains("core.fsmonitor")), "{lines:?}");
}

#[test]
fn what_was_there_before_is_never_judged() {
    let (_t, ws) = project();
    git_folder(&ws.join("old/.git"), PROGRAM);
    git_folder(&ws.join("old-bare"), PROGRAM);
    write(&ws.join("old-pointer/.git"), "gitdir: ../nowhere\n");
    let lines = after(&ws, || {
        std::fs::write(ws.join("old/.git/index"), "x").unwrap();
        // The owner moved them.
        std::fs::rename(ws.join("old"), ws.join("moved")).unwrap();
        std::fs::create_dir(ws.join("deeper")).unwrap();
        std::fs::rename(ws.join("old-bare"), ws.join("deeper/bare")).unwrap();
    });
    assert!(lines.is_empty(), "{lines:?}");
}

#[test]
fn a_new_repository_is_named_by_the_setting_and_never_its_value() {
    let (_t, ws) = project();
    let lines = after(&ws, || git_folder(&ws.join("sub/.git"), PROGRAM));
    one(&lines, "sub/.git", "core.fsmonitor");
    assert!(!lines[0].contains("secret") && !lines[0].contains("abc"), "{lines:?}");

    let lines = after(&ws, || git_folder(&ws.join("named/.git"), "[filter \"https://key@host\"]\n\tclean = x\n"));
    one(&lines, "named/.git", "filter.*.clean");
}

#[test]
fn a_folder_replaced_at_the_same_place_is_judged() {
    let (_t, ws) = project();
    git_folder(&ws.join("sub/.git"), "");
    let lines = after(&ws, || {
        // Made while the old one still exists, so it cannot take its number.
        git_folder(&ws.join("sub/new"), PROGRAM);
        std::fs::remove_dir_all(ws.join("sub/.git")).unwrap();
        std::fs::rename(ws.join("sub/new"), ws.join("sub/.git")).unwrap();
    });
    one(&lines, "sub/.git", "core.fsmonitor");
}

#[test]
fn hooks_and_redirections_are_named() {
    let cases: [(&str, &str, &str); 5] = [
        ("hooks/pre-commit", "#!/bin/sh\n", "the hook \"pre-commit\""),
        ("config.worktree", "", "config.worktree"),
        ("commondir", "../../elsewhere\n", "commondir"),
        ("config", "[core\n", "settings that could not be understood"),
        ("rebase-merge/git-rebase-todo", "exec x\n", "an unfinished rebase"),
    ];
    for (file, text, why) in cases {
        let (_t, ws) = project();
        let lines = after(&ws, || {
            git_folder(&ws.join("sub/.git"), "");
            write(&ws.join("sub/.git/hooks/pre-push.sample"), "#!/bin/sh\n");
            write(&ws.join("sub/.git").join(file), text);
        });
        one(&lines, "sub/.git", why);
    }
}

#[test]
fn a_new_bare_folder_is_judged() {
    let (_t, ws) = project();
    std::fs::create_dir(ws.join("data")).unwrap();
    // An old folder that the command turns into a repository.
    let lines = after(&ws, || git_folder(&ws.join("data"), PROGRAM));
    one(&lines, "data", "core.fsmonitor");
}

#[test]
fn a_project_folder_made_into_a_repository_is_judged() {
    let (_t, ws) = project();
    let lines = after(&ws, || git_folder(&ws, PROGRAM));
    one(&lines, ".", "core.fsmonitor");
}

#[test]
fn only_a_path_below_the_project_counts_as_inside() {
    let ws = Path::new(if cfg!(windows) { r"C:\a\ws" } else { "/a/ws" });
    assert!(below(&ws.join("x/y"), ws));
    for outside in [ws.to_path_buf(), ws.with_file_name("ws2").join("x"), ws.parent().unwrap().to_path_buf()] {
        assert!(!below(&outside, ws), "{}", outside.display());
    }
}

#[test]
fn a_repository_hidden_in_an_ordinary_looking_place_is_found() {
    let (_t, ws) = project();
    git_folder(&ws.join("looks-bare"), "");
    for place in ["node_modules/pkg", "target/debug", "looks-bare/inner"] {
        let lines = after(&ws, || git_folder(&ws.join(place).join(".git"), PROGRAM));
        one(&lines, &format!("{place}/.git"), "core.fsmonitor");
    }
}

#[test]
fn a_git_file_is_judged_by_the_folder_it_names() {
    let (t, ws) = project();
    git_folder(&ws.join("old-store"), PROGRAM);
    git_folder(&t.path().join("outside"), "");
    // Names a folder that was there before: it is judged all the same.
    let lines = after(&ws, || write(&ws.join("a/.git"), "gitdir: ../old-store\n"));
    one(&lines, "a/.git", "core.fsmonitor");
    // A new folder that only a `.git` file leads git to.
    let lines = after(&ws, || {
        write(&ws.join("store/config"), PROGRAM);
        write(&ws.join("store/HEAD"), "ref: refs/heads/main\n");
        write(&ws.join("b/.git"), "gitdir: ../store\n");
    });
    one(&lines, "b/.git", "core.fsmonitor");
    for (name, text, why) in [
        ("c", "gitdir: ../../outside\n", "a .git file that names a folder outside the project"),
        ("d", "gitdir: //server.invalid/share\n", "a .git file that names a folder outside the project"),
        ("e", "gitdir: ../nowhere\n", "a .git file that names no folder"),
        ("f", "something else\n", "a .git file that could not be read"),
    ] {
        let lines = after(&ws, || write(&ws.join(name).join(".git"), text));
        one(&lines, &format!("{name}/.git"), why);
    }
}

fn folder_link(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        let (link, target): (PathBuf, PathBuf) = (link.components().collect(), target.components().collect());
        let o = std::process::Command::new("cmd.exe").args(["/D", "/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn links_are_named_and_never_followed() {
    let (t, ws) = project();
    let outside = t.path().join("outside");
    git_folder(&outside.join("deep/.git"), PROGRAM);
    std::fs::create_dir(ws.join("a")).unwrap();
    let lines = after(&ws, || folder_link(&ws.join("a/.git"), &outside));
    one(&lines, "a/.git", "a link named .git");
    // Named by a `.git` file, by way of a link.
    let lines = after(&ws, || {
        folder_link(&ws.join("via"), &outside);
        write(&ws.join("c/.git"), "gitdir: ../via/deep/.git\n");
    });
    one(&lines, "c/.git", "a .git file whose folder is reached through a link");
    // Not listed through.
    let lines = after(&ws, || folder_link(&ws.join("away"), &outside));
    assert!(lines.is_empty(), "{lines:?}");
    // Nor read through, inside a new git folder.
    let lines = after(&ws, || {
        git_folder(&ws.join("b/.git"), "");
        folder_link(&ws.join("b/.git/hooks"), &outside);
    });
    one(&lines, "b/.git", "a link in the git folder");
}

#[test]
fn only_listed_settings_with_the_right_values_pass() {
    let pass = [
        "[core]\n repositoryformatversion = 0\n filemode = false\n bare\n autocrlf = input\n eol = lf\n safecrlf = warn\n",
        "[remote \"origin\"]\n url = https://host/x.git\n fetch = +refs/heads/*:refs/remotes/origin/*\n",
        "[branch \"main\"]\n remote = origin\n merge = refs/heads/main\n[user]\n name = A\n email = a@b\n",
        "[commit]\n gpgsign = false\n[tag]\n gpgsign = false\n[init]\n defaultBranch = main\n[advice]\n detachedHead = false\n[gc]\n auto = 0\n",
        "[extensions]\n objectformat = sha256\n refstorage = files\n# a comment\n",
    ];
    for text in pass {
        assert_eq!(not_allowed(text.as_bytes(), &|_| false), Some(None), "{text}");
    }
    for (text, name) in [
        ("[core]\n hookspath = x\n", "core.hookspath"),
        ("[core]\n worktree = ..\n", "core.worktree"),
        ("[core]\n bare = maybe\n", "core.bare"),
        ("[core \"x\"]\n bare = true\n", "core.*.bare"),
        ("[remote \"o\"]\n url = ext::sh -c x\n", "remote.*.url"),
        ("[remote \"o\"]\n url = -x\n", "remote.*.url"),
        ("[branch \"main\"]\n remote = ext::sh -c x\n", "branch.*.remote"),
        ("[branch \"main\"]\n remote = -x\n", "branch.*.remote"),
        ("[remote \"o\"]\n uploadpack = x\n", "remote.*.uploadpack"),
        ("[commit]\n gpgsign = true\n", "commit.gpgsign"),
        ("[include]\n path = x\n", "include.path"),
        ("[alias]\n st = !x\n", "alias.st"),
        ("[gc]\n auto = x\n", "gc.auto"),
    ] {
        let (program, shown) = not_allowed(text.as_bytes(), &|_| false).flatten().expect(text);
        assert_eq!(shown, name, "{text}");
        let starts = ["core.hookspath", "remote.*.uploadpack", "commit.gpgsign", "include.path", "alias.st"];
        assert_eq!(program, starts.contains(&name) || text.contains("ext::"), "{text}");
    }
    // A program setting is named before one that is merely unknown.
    let both = not_allowed(b"[core]\n abbrev = 8\n pager = x\n", &|_| false);
    assert_eq!(both, Some(Some((true, "core.pager".to_string()))));
}

#[test]
fn a_setting_that_is_merely_unknown_is_said_as_that() {
    let (_t, ws) = project();
    let lines = after(&ws, || git_folder(&ws.join("sub/.git"), "[core]\n abbrev = 8\n"));
    assert!(lines.len() == 1 && lines[0].starts_with("TOOL: the new repository at \"sub/.git\" has the setting core.abbrev, which TOOL does not know."), "{lines:?}");
}

#[test]
fn a_submodule_is_named_only_when_its_folder_could_start_programs() {
    let (_t, ws) = project();
    git(&ws, &["init", "-q", "lib"]);
    git(&ws.join("lib"), &["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&ws, &["init", "-q", "app"]);
    let lines = after(&ws, || git(&ws.join("app"), &["submodule", "add", "-q", "../lib", "dep"]));
    assert!(lines.is_empty(), "{lines:?}");
    // A new pointer to it, once its folder has a hook.
    write(&ws.join("app/.git/modules/dep/hooks/pre-commit"), "x");
    let lines = after(&ws, || write(&ws.join("other/.git"), "gitdir: ../app/.git/modules/dep\n"));
    one(&lines, "other/.git", "the hook \"pre-commit\"");
    // A work tree that no `.git` file leads from is not the usual layout.
    let lines = after(&ws, || git_folder(&ws.join("x/.git"), "[core]\n\tworktree = ../../app\n"));
    assert!(lines.len() == 1 && lines[0].contains("has the setting core.worktree"), "{lines:?}");
}

#[test]
fn a_head_with_a_commondir_is_a_git_folder() {
    let (_t, ws) = project();
    let lines = after(&ws, || {
        write(&ws.join("shared/config"), PROGRAM);
        std::fs::create_dir_all(ws.join("shared/objects")).unwrap();
        std::fs::create_dir_all(ws.join("shared/refs")).unwrap();
        write(&ws.join("sub/HEAD"), "ref: refs/heads/main\n");
        write(&ws.join("sub/commondir"), "../shared\n");
    });
    one(&lines, "sub", "commondir");
    // Two folders up, as git writes it, but no git folder is there.
    let lines = after(&ws, || {
        write(&ws.join("plain/config"), PROGRAM);
        write(&ws.join("plain/a/b/HEAD"), "ref: refs/heads/main\n");
        write(&ws.join("plain/a/b/commondir"), "../..\n");
    });
    one(&lines, "plain/a/b", "commondir");
}

#[test]
fn objects_and_refs_of_any_kind_make_a_git_folder() {
    let (t, ws) = project();
    let outside = t.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let lines = after(&ws, || {
        write(&ws.join("linked/HEAD"), "ref: refs/heads/main\n");
        write(&ws.join("linked/config"), PROGRAM);
        folder_link(&ws.join("linked/objects"), &outside);
        folder_link(&ws.join("linked/refs"), &outside);
    });
    one(&lines, "linked", "a link in the git folder");
    let lines = after(&ws, || {
        for name in ["HEAD", "objects", "refs"] {
            write(&ws.join("files").join(name), "");
        }
        write(&ws.join("files/config"), PROGRAM);
    });
    one(&lines, "files", "core.fsmonitor");
}

#[test]
fn a_git_folder_inside_another_new_one_is_judged_by_itself() {
    for inner in ["server/logs", "server/refs/x", "server/objects/.git", "server/objects/ab"] {
        let (_t, ws) = project();
        let lines = after(&ws, || {
            git_folder(&ws.join("server"), "");
            git_folder(&ws.join(inner), PROGRAM);
        });
        one(&lines, inner, "core.fsmonitor");
    }
}

#[test]
fn names_are_compared_as_git_compares_them_for_hfs() {
    assert!(same_on_hfs(".G\u{200c}it", ".git") && same_on_hfs("\u{feff}HEAD", "head"));
    assert!(!same_on_hfs(".g it", ".git") && !same_on_hfs(".gitx", ".git"));
}

#[test]
fn what_cannot_be_read_or_counted_does_not_pass() {
    let (_t, ws) = project();
    let folder = ws.join("sub/.git");
    git_folder(&folder, "");
    let before = Listing::default();
    assert_eq!(judge_folder(&folder, &before, &Default::default(), MAX_ITEMS), Verdict::Ordinary);
    assert_eq!(judge_folder(&folder, &before, &Default::default(), 3), Verdict::CouldStart("more files than TOOL checks".into()));
    assert!(matches!(judge_folder(&ws.join("missing"), &before, &Default::default(), MAX_ITEMS), Verdict::CouldStart(_)));
    write(&folder.join("config"), &"# x\n".repeat(300_000));
    assert_eq!(judge_folder(&folder, &before, &Default::default(), MAX_ITEMS), Verdict::CouldStart("settings that could not be read".into()));
}

#[test]
fn a_project_too_large_to_list_is_said() {
    let (_t, ws) = project();
    let small = |ws: &Path| Listing::take_capped(ws, 3);
    let before = small(&ws);
    for n in 0..5 {
        write(&ws.join(format!("f{n}")), "");
    }
    assert_eq!(compare(&before, &small(&ws), true).lines(), [TOO_LARGE]);
    // Also when only the listing before stopped short.
    assert_eq!(compare(&small(&ws), &Listing::take(&ws), true).lines(), [TOO_LARGE]);
}

#[test]
fn at_most_five_are_named_and_paths_are_cleaned_and_shortened() {
    let (_t, ws) = project();
    let lines = after(&ws, || {
        for n in 0..8 {
            git_folder(&ws.join(format!("r{n}/.git")), PROGRAM);
        }
    });
    assert_eq!(lines.len(), 6, "{lines:?}");
    assert_eq!(lines[5], "TOOL: and 3 more.");
    assert_eq!(shown("a\u{1b}[31m\u{202e}b\n", 40), "a?[31m?b?");
    assert_eq!(shown(&"x".repeat(100), 10), "xxxxxxxxxx...");
}

#[test]
fn the_folders_that_did_not_pass_are_listed() {
    let (_t, ws) = project();
    let before = Listing::take(&ws);
    git_folder(&ws.join("bad/.git"), PROGRAM);
    git_folder(&ws.join("good/.git"), "");
    let report = compare(&before, &Listing::take(&ws), true);
    assert_eq!(report.findings.len(), 2);
    assert_eq!(report.named_folders(), [ws.join("bad/.git")]);
}

/// A real command through the launcher: the hook comes from a template.
async fn init_with_a_hook(mode: SandboxMode) -> String {
    let (t, ws) = project();
    let template = t.path().join("template");
    write(&template.join("hooks/pre-commit"), "#!/bin/sh\n");
    let template = format!("--template={}", template.to_string_lossy());
    let out = run_isolated_opts(
        &SandboxTier::PolicyOnlyFallback,
        &mode,
        &ws,
        &["git", "init", "-q", &template, "made"],
        &RunOptions::new(Duration::from_secs(120)),
    )
    .await
    .unwrap();
    assert_eq!(out.exit_code, Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[tokio::test]
async fn a_run_that_may_write_names_what_it_made() {
    let text = init_with_a_hook(SandboxMode::WorkspaceWrite).await;
    assert!(text.starts_with("TOOL: the new repository at \"made/.git\" could make git start programs, because of the hook \"pre-commit\"."), "{text}");
    let text = init_with_a_hook(SandboxMode::ReadOnly).await;
    assert!(!text.contains("TOOL:"), "{text}");
}

#[tokio::test]
async fn a_long_command_is_looked_at_while_it_runs() {
    let (_t, ws) = project();
    let tail = OutputTail::new(1 << 16);
    let seen = tail.clone();
    let root = ws.clone();
    // Makes a repository, then ends only once a look has named it.
    let run = async move {
        git_folder(&root.join("sub/.git"), PROGRAM);
        let started = std::time::Instant::now();
        while seen.stderr_bytes().is_empty() {
            assert!(started.elapsed() < Duration::from_secs(60), "no look while the command ran");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(finished())
    };
    let out = watch_every(Duration::from_millis(100), true, &ws, Some(&tail), run).await.unwrap();
    assert!(out.tool_lines.len() == 1 && out.tool_lines[0].contains("sub/.git"), "{:?}", out.tool_lines);
    assert!(String::from_utf8_lossy(&out.stderr).contains("sub/.git"));
    let live = String::from_utf8_lossy(&tail.stderr_bytes()).into_owned();
    assert_eq!(live.matches("sub/.git").count(), 1, "{live}");
}

fn finished() -> LaunchOutput {
    LaunchOutput { exit_code: Some(0), stdout: Vec::new(), stderr: Vec::new(), timed_out: false, cancelled: false, tool_lines: Vec::new() }
}

/// Two runs, one after the other: a folder the second could change is judged
/// again.
#[test]
fn a_folder_that_was_not_read_only_is_judged_again() {
    let (_t, ws) = project();
    let lines = after(&ws, || {
        for name in ["HEAD", "objects", "refs"] {
            write(&ws.join("x").join(name), "");
        }
    });
    assert!(lines.is_empty(), "{lines:?}");
    let before = Listing::take(&ws);
    for name in ["objects", "refs"] {
        std::fs::remove_file(ws.join("x").join(name)).unwrap();
        std::fs::create_dir(ws.join("x").join(name)).unwrap();
    }
    write(&ws.join("x/config"), PROGRAM);
    let lines = compare(&before, &Listing::take(&ws), true).lines();
    assert!(lines.len() == 1 && lines[0].starts_with("TOOL: the changed repository at \"x\" could"), "{lines:?}");
    // Without a sandbox nothing is read-only, and what was there stays unjudged.
    assert!(compare(&before, &Listing::take(&ws), false).lines().is_empty());
}

#[test]
fn an_unchanged_or_read_only_folder_is_left_alone() {
    let (_t, ws) = project();
    // Laid out for git but not of the read-only kind, and not passing.
    for name in ["HEAD", "objects", "refs"] {
        write(&ws.join("odd").join(name), "");
    }
    write(&ws.join("odd/config"), PROGRAM);
    // Read-only for a run, and changed by the owner while it runs.
    git_folder(&ws.join("own/.git"), "");
    let lines = after(&ws, || {
        write(&ws.join("odd/index"), "x");
        write(&ws.join("own/.git/config"), PROGRAM);
    });
    assert!(lines.is_empty(), "{lines:?}");
    // A new `.git` file that leads git to the odd folder is named.
    let lines = after(&ws, || write(&ws.join("a/.git"), "gitdir: ../odd\n"));
    one(&lines, "a/.git", "core.fsmonitor");
    // Each part of what is compared counts as a change.
    for part in ["hooks/x.sample/y", "remotes/r", "commondir", "rebase-merge/a"] {
        let before = fingerprint(&ws.join("odd"));
        write(&ws.join("odd").join(part), "z");
        assert_ne!(before, fingerprint(&ws.join("odd")), "{part}");
    }
}

#[test]
fn old_remote_files_and_submodule_commands_are_named() {
    for (file, why) in [("remotes/origin", "entries in \"remotes\""), ("branches/origin", "entries in \"branches\"")] {
        let (_t, ws) = project();
        let lines = after(&ws, || {
            git_folder(&ws.join("sub/.git"), "");
            std::fs::create_dir_all(ws.join("sub/.git/hooks")).unwrap();
            write(&ws.join("sub/.git").join(file), "URL: x\n");
        });
        one(&lines, "sub/.git", why);
    }
    let found = not_allowed(b"[submodule \"a\"]\n update = !x\n", &|_| false);
    assert_eq!(found, Some(Some((true, "submodule.*.update".to_string()))));
    assert!(named(std::ffi::OsStr::new("Config"), "config"));
    assert!(same_on_hfs("hoo\u{212a}\u{17f}", "hooks"));
}

/// A run that writes a repository and is then stopped half way.
async fn dropped_run(ws: &Path, name: &str) {
    let folder = ws.join(name);
    let run = async move {
        git_folder(&folder, PROGRAM);
        std::future::pending::<Result<LaunchOutput, String>>().await
    };
    let stopped = tokio::time::timeout(Duration::from_secs(2), watch_every(EVERY, true, ws, None, run)).await;
    assert!(stopped.is_err());
}

async fn quiet_run(ws: &Path) -> Vec<String> {
    watch_every(EVERY, true, ws, None, async { Ok(finished()) }).await.unwrap().tool_lines
}

#[tokio::test]
async fn what_a_dropped_run_made_is_named_by_the_next_look() {
    let (_t, ws) = project();
    dropped_run(&ws, "sub/.git").await;
    // A command that did not run does not use it up.
    let refused = watch_every(EVERY, true, &ws, None, async { Err("Not run".to_string()) }).await;
    assert!(refused.is_err());
    let lines = quiet_run(&ws).await;
    assert!(lines.len() == 1 && lines[0].contains("sub/.git"), "{lines:?}");
    // Looked at: the next run starts from what is there.
    assert!(quiet_run(&ws).await.is_empty());
    git_folder(&ws.join("the-owners/.git"), PROGRAM);
    assert!(quiet_run(&ws).await.is_empty());
}

#[tokio::test]
async fn a_look_beside_a_run_that_is_dropped_later_does_not_clear_it() {
    let (_t, ws) = project();
    let (first, one_run) = begin(Listing::take(&ws));
    let (_, mut other) = begin(Listing::take(&ws));
    git_folder(&ws.join("sub/.git"), PROGRAM);
    // The second run looks and returns; the first is dropped after that.
    other.looked = Looked::Complete;
    drop(other);
    drop(one_run);
    assert_eq!(compare(&first, &Listing::take(&ws), true).findings.len(), 1);
    assert_eq!(quiet_run(&ws).await.len(), 1);
    assert!(quiet_run(&ws).await.is_empty());
}

/// The other order: the run beside it returns after the drop.
#[tokio::test]
async fn a_drop_during_a_look_beside_it_is_not_covered_by_that_look() {
    let (_t, ws) = project();
    let (_, one_run) = begin(Listing::take(&ws));
    let (_, mut other) = begin(Listing::take(&ws));
    drop(one_run);
    // Made after the second run looked, by what the first left behind.
    other.looked = Looked::Complete;
    drop(other);
    git_folder(&ws.join("sub/.git"), PROGRAM);
    assert_eq!(quiet_run(&ws).await.len(), 1);
}

#[tokio::test]
async fn what_could_not_be_looked_at_keeps_the_older_listing() {
    let (_t, ws) = project();
    let (_, mut run) = begin(Listing::take(&ws));
    git_folder(&ws.join("sub/.git"), PROGRAM);
    // As for a look that stopped short.
    run.looked = Looked::Missed;
    drop(run);
    assert_eq!(quiet_run(&ws).await.len(), 1);
}

#[test]
fn a_run_stopped_at_its_limit_keeps_tools_lines() {
    let out = LaunchOutput { tool_lines: vec!["TOOL: a line".into()], timed_out: true, ..finished() };
    assert_eq!(crate::sandbox::timed_out_text(&out), "TOOL: a line\nCommand timed out after 10s");
}

/// The lines of a run in `ws` during which `make` happens.
async fn run_that(ws: &Path, make: impl FnOnce()) -> Vec<String> {
    let run = async {
        make();
        Ok(finished())
    };
    watch_every(EVERY, true, ws, None, run).await.unwrap().tool_lines
}

/// A project with a copy of its own inside, as for an agent.
fn project_with_a_copy() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let (t, ws) = project();
    TEST_MARKS.with(|m| *m.borrow_mut() = Some(t.path().join("marks")));
    let copy = ws.join("copy");
    std::fs::create_dir(&copy).unwrap();
    (t, ws, copy)
}

fn names(lines: &[String], path: &str) -> bool {
    lines.len() == 1 && lines[0].contains(path) && lines[0].contains("core.fsmonitor")
}

#[tokio::test]
async fn while_a_run_inside_is_going_the_older_listing_stays() {
    let (_t, ws, copy) = project_with_a_copy();
    // A run without an end.
    let (_, inner) = begin(Listing::take(&copy));
    let lines = run_that(&ws, || git_folder(&ws.join("copy/made/.git"), PROGRAM)).await;
    assert!(names(&lines, "copy/made/.git"), "{lines:?}");
    // Compared with the same listing again, and nothing is said to be lost.
    let lines = quiet_run(&ws).await;
    assert!(names(&lines, "copy/made/.git"), "{lines:?}");
    assert!(bases().contains_key(&ws) && marker_set(&ws));
    drop(inner);
    let lines = quiet_run(&ws).await;
    assert!(names(&lines, "copy/made/.git"), "{lines:?}");
    assert!(!bases().contains_key(&ws) && !marker_set(&ws));
    assert!(quiet_run(&ws).await.is_empty());
}

/// Runs a look of `run` in which `at_first_open` happens during the listing.
fn look_during(before: &Listing, run: &Run, at_first_open: impl FnOnce() + 'static) -> bool {
    use crate::sandbox::project_files::{at_step, Step};
    let step = if cfg!(windows) { Step::Opening } else { Step::Looked };
    let mut change = Some(at_first_open);
    let _hook = at_step(move |at, _| {
        if at == step {
            if let Some(change) = change.take() {
                change();
            }
        }
    });
    look_now(before, true, run.going.0).1
}

#[test]
fn a_look_is_complete_only_without_a_run_around_during_it() {
    let (_t, ws, copy) = project_with_a_copy();
    git_folder(&copy.join(".git"), "");
    let (before, run) = begin(Listing::take(&copy));
    // Begun and ended before the look: it changes nothing.
    drop(Entered::new(&ws));
    assert!(look_now(&before, true, run.going.0).1);
    // Begun, and ended, while the look was going.
    let outer = ws.clone();
    assert!(!look_during(&before, &run, move || drop(Entered::new(&outer))));
    // Going as the look begins.
    let outer = Entered::new(&ws);
    assert!(!look_now(&before, true, run.going.0).1);
    drop(outer);
    assert!(look_now(&before, true, run.going.0).1);
}

#[test]
fn a_run_around_that_begins_during_the_comparison_counts() {
    use crate::sandbox::project_files::{at_step, Step};
    let (_t, ws, copy) = project_with_a_copy();
    git_folder(&copy.join(".git"), "");
    let (before, run) = begin(Listing::take(&copy));
    write(&copy.join(".git/config"), PROGRAM);
    // Something new, so that the comparison opens files too.
    git_folder(&copy.join("made/.git"), "");
    let step = if cfg!(windows) { Step::Opening } else { Step::Looked };
    // How often the listing alone opens something.
    let opens = std::rc::Rc::new(std::cell::Cell::new(0));
    {
        let seen = opens.clone();
        let _hook = at_step(move |at, _| seen.set(seen.get() + usize::from(at == step)));
        Listing::take(&copy);
    }
    let (mut left, mut outer) = (opens.get() + 1, None);
    let _hook = at_step(move |at, _| {
        if at == step && left > 0 {
            left -= 1;
            if left == 0 {
                outer = Some(Entered::new(&ws));
            }
        }
    });
    let (lines, complete) = look_now(&before, true, run.going.0);
    assert!(names(&lines, ".git"), "{lines:?}");
    assert!(!complete);
}

#[tokio::test]
async fn a_missed_look_with_a_run_around_is_covered_by_one_that_knows_it() {
    let (_t, ws, copy) = project_with_a_copy();
    git_folder(&copy.join(".git"), "");
    let outer = Entered::new(&ws);
    // The copy's run is dropped half way, after the change.
    let (_, run) = begin(Listing::take(&copy));
    write(&copy.join(".git/config"), PROGRAM);
    drop(run);
    drop(outer);
    let lines = quiet_run(&copy).await;
    assert!(names(&lines, ".git"), "{lines:?}");
    // Covered: the next run starts from what is there.
    assert!(!bases().contains_key(&copy));
    assert!(quiet_run(&copy).await.is_empty());
}

#[test]
fn a_look_is_complete_only_without_a_run_inside_during_it() {
    let (_t, ws, copy) = project_with_a_copy();
    git_folder(&ws.join(".git"), "");
    let (before, run) = begin(Listing::take(&ws));
    // Begun and ended before the look: it changes nothing.
    drop(Entered::new(&copy));
    assert!(look_now(&before, true, run.going.0).1);
    // Begun, and ended, while the look was going.
    let inner = copy.clone();
    assert!(!look_during(&before, &run, move || drop(Entered::new(&inner))));
    // Going as the look begins.
    let inner = Entered::new(&copy);
    assert!(!look_now(&before, true, run.going.0).1);
    drop(inner);
    assert!(look_now(&before, true, run.going.0).1);
    // A run beside the copy, in the same folder or in another project, does not count.
    let (_other, elsewhere) = project();
    let _beside = (Entered::new(&ws), Entered::new(&elsewhere));
    assert!(look_now(&before, true, run.going.0).1);
}

/// The settings of the copy's own repository, changed by something else while
/// the copy's run was going.
async fn copy_run_beside_the_project(at_begin: bool, before: &str, after: &str) -> Vec<String> {
    let (_t, ws, copy) = project_with_a_copy();
    git_folder(&copy.join(".git"), before);
    let outer = at_begin.then(|| Entered::new(&ws));
    run_that(&copy, || {
        // One that begins and ends during the copy's run counts the same.
        drop(outer.unwrap_or_else(|| Entered::new(&ws)));
        write(&copy.join(".git/config"), after);
    })
    .await
}

#[tokio::test]
async fn with_a_run_around_a_changed_kept_folder_is_named() {
    for at_begin in [true, false] {
        let lines = copy_run_beside_the_project(at_begin, "", PROGRAM).await;
        assert!(names(&lines, ".git"), "{at_begin}: {lines:?}");
        // Unchanged, or changed to what is ordinary: no line.
        let lines = copy_run_beside_the_project(at_begin, PROGRAM, PROGRAM).await;
        assert!(lines.is_empty(), "{at_begin}: {lines:?}");
        let lines = copy_run_beside_the_project(at_begin, "", "[user]\n\tname = T\n").await;
        assert!(lines.is_empty(), "{at_begin}: {lines:?}");
    }
}

#[tokio::test]
async fn without_a_run_around_a_kept_folder_is_left_alone() {
    let (_t, ws, copy) = project_with_a_copy();
    git_folder(&copy.join(".git"), "");
    // A run around that had ended before this one began.
    drop(Entered::new(&ws));
    let lines = run_that(&copy, || write(&copy.join(".git/config"), PROGRAM)).await;
    assert!(lines.is_empty(), "{lines:?}");
}

/// The older listing does not leave a folder alone that this run can change.
#[tokio::test]
async fn a_folder_that_lost_its_read_only_layout_is_judged_with_the_older_listing() {
    let (_t, ws) = project();
    git_folder(&ws.join("bare"), "");
    let (_, missed) = begin(Listing::take(&ws));
    drop(missed);
    std::fs::remove_dir_all(ws.join("bare/objects")).unwrap();
    write(&ws.join("bare/objects"), "");
    let (before, _run) = begin(Listing::take(&ws));
    write(&ws.join("bare/config"), PROGRAM);
    let lines = compare(&before, &Listing::take(&ws), true).lines();
    assert!(lines.len() == 1 && lines[0].contains("\"bare\""), "{lines:?}");
}

/// The data folder inside a project is not looked through; a project inside
/// the data folder is.
#[test]
fn tools_data_folder_is_not_looked_through() {
    let (_t, ws) = project();
    let data = ws.join("app/data");
    std::fs::create_dir_all(&data).unwrap();
    crate::sandbox::register_protected_dir(&data);
    let before = Listing::take(&ws);
    git_folder(&data.join("home/.git"), PROGRAM);
    assert!(compare(&before, &Listing::take(&ws), true).lines().is_empty());
    let inside = data.join("workspaces/one");
    std::fs::create_dir_all(&inside).unwrap();
    let before = Listing::take(&inside);
    git_folder(&inside.join("sub/.git"), PROGRAM);
    assert_eq!(compare(&before, &Listing::take(&inside), true).lines().len(), 1);
    // A pointer into the data folder is named by where it is.
    let before = Listing::take(&ws);
    write(&ws.join("lib/.git"), "gitdir: ../app/data/home/.git\n");
    let lines = compare(&before, &Listing::take(&ws), true).lines();
    assert!(lines.len() == 1 && lines[0].contains("\"lib/.git\""), "{lines:?}");
}

/// The program setting runs this file, which TOOL's look must not do.
fn made_up_program(t: &Path) -> (PathBuf, String) {
    let proof = t.join("ran");
    let text = proof.to_string_lossy().replace('\\', "/");
    let config = format!("[core]\n\tfsmonitor = \"echo x > '{text}'; false\"\n");
    (proof, config)
}

/// Real git reads the folder through the new pointer, and so the look names it.
#[test]
fn what_a_new_pointer_leads_to_is_judged_even_when_it_was_there() {
    for by_commondir in [false, true] {
        let (t, ws) = project();
        let (proof, config) = made_up_program(t.path());
        // A folder laid out as a git folder that is read-only for a run, and
        // one two folders up that is not.
        git(&ws, &["init", "-q", "store"]);
        git(&ws.join("store"), &["commit", "-q", "--allow-empty", "-m", "one"]);
        let shared = ws.join("store/.git");
        std::fs::write(shared.join("config"), format!("[core]\n\trepositoryformatversion = 0\n{config}")).unwrap();
        let under = if by_commondir { "store/.git/worktrees/w" } else { "a" };
        let lines = after(&ws, || {
            if by_commondir {
                write(&ws.join(under).join("HEAD"), "ref: refs/heads/main\n");
                write(&ws.join(under).join("commondir"), "../..\n");
                write(&ws.join(under).join("gitdir"), "x\n");
            } else {
                write(&ws.join("a/.git"), "gitdir: ../store/.git\n");
            }
        });
        let said = if by_commondir { under.to_string() } else { format!("{under}/.git") };
        one(&lines, &said, "core.fsmonitor");
        assert!(!proof.exists());
        let from = if by_commondir { ws.join(under) } else { ws.join("a") };
        let mut c = plain_git(&from);
        // git then says on stderr what it ran and how that ended.
        c.env("GIT_TRACE", "1").env("GIT_TRACE_FSMONITOR", "1");
        if by_commondir {
            c.env("GIT_DIR", &from).env("GIT_WORK_TREE", &ws);
        }
        let o = c.args(["status", "--porcelain"]).output().unwrap();
        assert!(
            proof.exists(),
            "git reads the settings from there (by commondir: {by_commondir}): {}: {}\nshell probe: {}",
            o.status,
            String::from_utf8_lossy(&o.stderr),
            shell_probe(&from)
        );
    }
}

/// A shared folder that the run does not keep read-only, named by a new one.
#[test]
fn a_new_commondir_to_an_old_loose_folder_is_judged() {
    let (_t, ws) = project();
    // `HEAD` as a folder: not one of the folders a run keeps read-only.
    for part in ["HEAD", "objects", "refs"] {
        std::fs::create_dir_all(ws.join("x").join(part)).unwrap();
    }
    write(&ws.join("x/config"), PROGRAM);
    let lines = after(&ws, || {
        write(&ws.join("x/w/in/HEAD"), "ref: refs/heads/main\n");
        write(&ws.join("x/w/in/commondir"), "../..\n");
    });
    one(&lines, "x/w/in", "core.fsmonitor");
}

#[test]
fn an_ordinary_worktree_submodule_or_separate_git_folder_gives_no_line() {
    let (_t, ws) = project();
    git(&ws, &["init", "-q", "lib"]);
    git(&ws.join("lib"), &["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&ws, &["init", "-q", "app"]);
    git(&ws.join("app"), &["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&ws.join("app"), &["submodule", "add", "-q", "../lib", "dep"]);
    git(&ws.join("app"), &["commit", "-q", "-m", "two"]);
    let lines = after(&ws, || git(&ws.join("app"), &["worktree", "add", "-q", "../tree"]));
    assert!(lines.is_empty(), "{lines:?}");
    let lines = after(&ws, || git(&ws.join("tree"), &["submodule", "update", "--init", "-q"]));
    assert!(lines.is_empty(), "{lines:?}");
    let lines = after(&ws, || git(&ws, &["init", "-q", "--separate-git-dir=elsewhere", "third"]));
    assert!(lines.is_empty(), "{lines:?}");
}

#[test]
fn a_git_file_written_again_is_new() {
    let (_t, ws) = project();
    git_folder(&ws.join("good"), "");
    git_folder(&ws.join("old-store"), PROGRAM);
    write(&ws.join("a/.git"), "gitdir: ../good\n");
    let lines = after(&ws, || std::fs::write(ws.join("a/.git"), "gitdir: ../old-store\n").unwrap());
    one(&lines, "a/.git", "core.fsmonitor");
}

fn lost_lines(lines: &[String]) -> usize {
    lines.iter().filter(|l| *l == LOST).count()
}

#[tokio::test]
async fn a_listing_forgotten_at_the_limits_is_said_once() {
    let (_t, ws) = project();
    dropped_run(&ws, "sub/.git").await;
    let base = bases().remove(&ws).unwrap();
    let mut one_kept = BTreeMap::from([(ws.clone(), base)]);
    trim(&mut one_kept, 0, 0);
    assert!(forgotten().contains(&ws));
    // A command that did not run does not use it up.
    assert!(watch_every(EVERY, true, &ws, None, async { Err("Not run".to_string()) }).await.is_err());
    assert_eq!(lost_lines(&quiet_run(&ws).await), 1);
    assert_eq!(lost_lines(&quiet_run(&ws).await), 0);
    assert!(!forgotten().contains(&ws));
}

#[tokio::test]
async fn a_dropped_run_in_a_project_too_large_is_said_later() {
    let (_t, ws) = project();
    write(&ws.join("a"), "");
    let (_, run) = begin(Listing::take_capped(&ws, 0));
    drop(run);
    assert_eq!(lost_lines(&quiet_run(&ws).await), 1);
}

#[tokio::test]
async fn a_look_of_a_project_too_large_to_list_does_not_cover_an_earlier_one() {
    let (_t, ws) = project();
    write(&ws.join("a"), "");
    let too_large = || begin(Listing::take_capped(&ws, 0)).1;
    // With no earlier missed look, nothing is said later.
    let mut run = too_large();
    last_look(&mut run, false, true);
    drop(run);
    assert_eq!(lost_lines(&quiet_run(&ws).await), 0);
    // With one, it stays uncovered and the next result says so.
    let mut going = too_large();
    drop(too_large());
    let mut later = too_large();
    for run in [&mut later, &mut going] {
        last_look(run, false, true);
    }
    drop((later, going));
    assert_eq!(lost_lines(&quiet_run(&ws).await), 1);
}

/// A restart keeps only the marker.
#[tokio::test]
async fn a_restart_is_said_once_through_the_marker() {
    let (t, ws) = project();
    let marks = t.path().join("data/git-looks");
    TEST_MARKS.with(|m| *m.borrow_mut() = Some(marks.clone()));
    let count = || std::fs::read_dir(&marks).map_or(0, |d| d.count());
    assert!(quiet_run(&ws).await.is_empty());
    assert_eq!(count(), 0, "a covered look clears it");
    dropped_run(&ws, "sub/.git").await;
    assert_eq!(count(), 1);
    let (path, identity) = marker(&ws).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with(&identity) && !text.contains("project"), "{text}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // The restart.
    bases().remove(&ws);
    assert!(marker_set(&ws));
    assert_eq!(lost_lines(&quiet_run(&ws).await), 1);
    assert_eq!(count(), 0);
    assert_eq!(lost_lines(&quiet_run(&ws).await), 0);
    // A marker that cannot be read counts as set.
    std::fs::create_dir_all(&path).unwrap();
    assert_eq!(lost_lines(&quiet_run(&ws).await), 1);
    TEST_MARKS.with(|m| *m.borrow_mut() = None);
}

/// What a listing takes for read-only has to be what the run keeps so.
#[test]
fn every_folder_taken_as_read_only_is_one_the_scan_keeps() {
    let (_t, ws) = project();
    git(&ws, &["init", "-q", "lib"]);
    git(&ws.join("lib"), &["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&ws, &["init", "-q"]);
    git(&ws, &["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&ws, &["submodule", "add", "-q", "./lib", "dep"]);
    git(&ws, &["worktree", "add", "-q", "tree"]);
    git(&ws, &["init", "-q", "--separate-git-dir=elsewhere", "third"]);
    git(&ws, &["init", "-q", "--bare", "bare.git"]);
    git_folder(&ws.join("deep/er/plain-store"), "");
    git_folder(&ws.join("bare.git/inside"), "");
    write(&ws.join("p/.git"), "gitdir: ../bare.git/inside\n");
    let (_o, bare) = project();
    git(&bare, &["init", "-q", "--bare"]);
    git(&bare, &["init", "-q", "nested"]);
    for (ws, least) in [(ws, 5), (bare, 1)] {
        let listing = Listing::take(&ws);
        let map = crate::sandbox::git_map::scan(&ws).unwrap();
        let kept: Vec<&PathBuf> = listing.known_paths.iter().filter(|(_, s)| s.kept).map(|(p, _)| p).collect();
        assert!(kept.len() >= least, "{kept:?}");
        for folder in kept {
            assert!(map.git_dirs.iter().any(|g| folder.starts_with(g)), "{folder:?} is not in {:?}", map.git_dirs);
        }
    }
}

#[test]
fn the_kept_listings_are_limited() {
    let base = |used, running, size: usize| Base {
        listing: Arc::new(Listing { found: vec![(PathBuf::new(), Kind::Folder, None); size], ..Default::default() }),
        running,
        missed: 1,
        covered: 0,
        used,
        lost: false,
        around: false,
    };
    let mut bases = BTreeMap::new();
    for (name, used, running, size) in [("a", 1, 0, 1), ("b", 2, 1, 1), ("c", 3, 0, 1), ("d", 4, 0, 5)] {
        bases.insert(PathBuf::from(name), base(used, running, size));
    }
    trim(&mut bases, 3, 100);
    assert_eq!(bases.keys().map(|k| k.to_string_lossy().into_owned()).collect::<Vec<_>>(), ["b", "c", "d"]);
    // By size too, and never one that is in use.
    trim(&mut bases, 3, 6);
    assert_eq!(bases.len(), 2);
    trim(&mut bases, 0, 0);
    assert_eq!(bases.keys().next().unwrap(), Path::new("b"));
}

/// The lines of a look in which `change` is made at the moment the look is
/// about to open `name` for the `nth` time, the listings already taken.
fn after_changing_at(ws: &Path, make: impl FnOnce(), name: &str, nth: usize, change: impl FnOnce() + 'static) -> Vec<String> {
    use crate::sandbox::project_files::{at_step, Step};
    let before = Listing::take(ws);
    make();
    let after = Listing::take(ws);
    let wanted = ws.join(name);
    let step = if cfg!(windows) { Step::Opening } else { Step::Looked };
    let left = std::rc::Rc::new(std::cell::Cell::new(nth));
    let seen = left.clone();
    let mut change = Some(change);
    let _hook = at_step(move |at, path| {
        if at == step && seen.get() > 0 && path.ends_with(wanted.file_name().unwrap()) && same_end(path, &wanted) {
            seen.set(seen.get() - 1);
            if seen.get() == 0 {
                (change.take().unwrap())();
            }
        }
    });
    let lines = compare(&before, &after, true).lines();
    assert_eq!(left.get(), 0, "{name} was not opened {nth} times: {lines:?}");
    lines
}

/// Whether two paths of the project end in the same two names. The held path
/// may be spelled unlike the one the test made.
fn same_end(a: &Path, b: &Path) -> bool {
    let end = |p: &Path| p.components().rev().take(2).map(|c| c.as_os_str().to_ascii_lowercase()).collect::<Vec<_>>();
    end(a) == end(b)
}

/// A link at `link` to `target`; where no file link can be made, a junction to
/// the folder of `target`.
fn link_to_file(link: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    if let Err(e) = std::os::windows::fs::symlink_file(target, link) {
        assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "no file link can be made on this runner: {e}");
        println!("no file link here, a junction instead");
        folder_link(link, target.parent().unwrap());
    }
}

/// A listing of `ws` in which `change` is made at `step` for the first path
/// that ends in `name`.
fn listed_changing_at(ws: &Path, step: crate::sandbox::project_files::Step, name: &str, change: impl FnOnce() + 'static) -> Listing {
    let (wanted, mut change) = (ws.join(name), Some(change));
    let _hook = crate::sandbox::project_files::at_step(move |at, path| {
        if at == step && path.ends_with(wanted.file_name().unwrap()) && same_end(path, &wanted) {
            if let Some(change) = change.take() {
                change();
            }
        }
    });
    Listing::take(ws)
}

/// The moment a folder is about to be opened.
fn before_opening() -> crate::sandbox::project_files::Step {
    use crate::sandbox::project_files::Step;
    if cfg!(windows) {
        Step::Opening
    } else {
        Step::Looked
    }
}

#[test]
fn a_folder_that_became_a_link_is_unread_and_not_listed() {
    let (t, ws) = project();
    let outside = t.path().join("outside");
    git_folder(&outside.join(".git"), PROGRAM);
    write(&ws.join("sub/file"), "");
    let (sub, aside) = (ws.join("sub"), ws.join("aside"));
    let listing = listed_changing_at(&ws, before_opening(), "project/sub", move || {
        std::fs::rename(&sub, &aside).unwrap();
        folder_link(&sub, &outside);
    });
    assert_eq!(listing.unread.iter().collect::<Vec<_>>(), [&ws.join("sub")]);
    assert!(listing.found.is_empty(), "{:?}", listing.found);
}

#[test]
fn a_folder_that_went_away_leaves_a_listing_complete() {
    let (_t, ws) = project();
    write(&ws.join("sub/file"), "");
    let sub = ws.join("sub");
    let listing = listed_changing_at(&ws, before_opening(), "project/sub", move || std::fs::remove_dir_all(&sub).unwrap());
    assert!(listing.unread.is_empty() && !listing.capped, "{:?}", listing.unread);
}

#[test]
fn a_folder_not_listed_to_its_end_is_unread() {
    let (_t, ws) = project();
    write(&ws.join("sub/file"), "");
    write(&ws.join("sub/other"), "");
    let _failing = crate::sandbox::project_files::fail_listing("sub");
    assert_eq!(Listing::take(&ws).unread.into_iter().collect::<Vec<_>>(), [ws.join("sub")]);
}

#[test]
fn a_project_folder_that_is_gone_gives_an_empty_listing() {
    let (_t, ws) = project();
    std::fs::remove_dir(&ws).unwrap();
    let listing = Listing::take(&ws);
    assert!(listing.unread.is_empty() && listing.found.is_empty() && !listing.capped, "{:?}", listing.unread);
}

#[test]
fn a_project_folder_that_cannot_be_opened_is_unread() {
    let (t, ws) = project();
    let other = t.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let (from, aside) = (ws.clone(), t.path().join("aside"));
    // A link has the name once the folder has been looked at.
    let listing = listed_changing_at(&ws, crate::sandbox::project_files::Step::Pinned, "", move || {
        std::fs::rename(&from, &aside).unwrap();
        folder_link(&from, &other);
    });
    assert_eq!(listing.unread.into_iter().collect::<Vec<_>>(), [ws.clone()]);
}

/// The line about a folder that is too deep to be looked through.
fn too_deep(ws: &Path, folders: usize) -> String {
    format!(
        "TOOL: the folder {} lies more than 64 folders below the project, so it was not looked through, and a repository in it has not been checked. Look at it before you run git there.",
        named_in(ws, &ws.join("d/".repeat(folders)))
    )
}

#[test]
fn a_folder_too_deep_before_and_after_a_run_is_still_named() {
    let (_t, ws) = project();
    std::fs::create_dir_all(ws.join("d/".repeat(65))).unwrap();
    let report = compare(&Listing::take(&ws), &Listing::take(&ws), true);
    assert_eq!(report.lines(), [too_deep(&ws, 65)]);
    assert!(!report.complete());
}

#[test]
fn the_identity_of_a_git_folder_is_the_opened_folders() {
    let (_t, ws) = project();
    let (made, old) = (ws.join("r/.git"), ws.join("r/old"));
    git_folder(&made, "");
    let (from, to) = (made.clone(), old.clone());
    let listing = listed_changing_at(&ws, crate::sandbox::project_files::Step::Entered, "r/.git", move || {
        std::fs::rename(&from, &to).unwrap();
        git_folder(&from, "");
    });
    let of_listed = listing.found.iter().find(|f| f.0 == made).unwrap().2;
    assert_eq!(of_listed, identity(&old));
    assert_ne!(of_listed, identity(&made));
}

#[test]
fn a_settings_file_that_became_a_link_is_not_read() {
    let (t, ws) = project();
    let outside = t.path().join("outside/config");
    write(&outside, "[core]\n\tpager = x\n");
    let config = ws.join("sub/.git/config");
    let lines = after_changing_at(&ws, || git_folder(&ws.join("sub/.git"), ""), ".git/config", 1, move || {
        std::fs::remove_file(&config).unwrap();
        link_to_file(&config, &outside);
    });
    one(&lines, "sub/.git", "settings that could not be read");
    assert!(!lines[0].contains("pager"), "{lines:?}");
}

#[test]
fn a_git_file_that_became_a_link_names_no_folder() {
    let (t, ws) = project();
    git_folder(&ws.join("plain"), "");
    git_folder(&ws.join("store"), PROGRAM);
    let outside = t.path().join("outside/pointer");
    write(&outside, "gitdir: ../store\n");
    let pointer = ws.join("a/.git");
    let lines = after_changing_at(&ws, || write(&ws.join("a/.git"), "gitdir: ../plain\n"), "a/.git", 1, move || {
        std::fs::remove_file(&pointer).unwrap();
        link_to_file(&pointer, &outside);
    });
    one(&lines, "a/.git", "a .git file that could not be read");
}

/// A folder on the way to a settings file.
#[test]
fn a_folder_on_the_way_that_became_a_link_is_not_entered() {
    let (t, ws) = project();
    let outside = t.path().join("outside");
    git_folder(&outside.join(".git"), "[core]\n\tpager = x\n");
    let (sub, aside) = (ws.join("sub"), ws.join("aside"));
    let lines = after_changing_at(&ws, || git_folder(&ws.join("sub/.git"), ""), "project/sub", 1, move || {
        std::fs::rename(&sub, &aside).unwrap();
        folder_link(&sub, &outside);
    });
    one(&lines, "sub/.git", "settings that could not be read");
    assert!(!lines[0].contains("pager"), "{lines:?}");
}

/// The same for a part of what a `.git` file names: at the look for it, and at
/// the judgement of what it names.
#[test]
fn a_folder_a_git_file_leads_through_that_became_a_link_is_not_entered() {
    for nth in [1, 2] {
        let (t, ws) = project();
        let outside = t.path().join("outside");
        write(&outside.join("store/config"), "[core]\n\tpager = x\n");
        write(&ws.join("way/store/config"), PROGRAM);
        let (way, aside) = (ws.join("way"), ws.join("aside"));
        let lines = after_changing_at(&ws, || write(&ws.join("c/.git"), "gitdir: ../way/store\n"), "project/way", nth, move || {
            std::fs::rename(&way, &aside).unwrap();
            folder_link(&way, &outside);
        });
        let why = if nth == 1 { "a .git file whose folder is reached through a link" } else { "settings that could not be read" };
        one(&lines, "c/.git", why);
        assert!(!lines[0].contains("pager"), "{lines:?}");
    }
}

#[test]
fn a_folder_that_cannot_be_opened_is_said_as_that() {
    let (_t, ws) = project();
    // Longer than any file system takes, so asking for it fails.
    let name = "n".repeat(300);
    let lines = after(&ws, || write(&ws.join("a/.git"), &format!("gitdir: ../{name}\n")));
    one(&lines, "a/.git", "a .git file whose folder could not be read");
}

#[cfg(windows)]
#[test]
fn a_git_file_with_a_trailing_dot_names_no_folder() {
    let (_t, ws) = project();
    let lines = after(&ws, || {
        git_folder(&ws.join("store"), PROGRAM);
        write(&ws.join("a/.git"), "gitdir: ../store.\n");
    });
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("repository at \"store\"") && l.contains("core.fsmonitor")), "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("repository at \"a/.git\"") && l.contains("a .git file that names no folder")), "{lines:?}");
}

/// Two listed folders can be one and the same, as with a folder mounted twice.
#[test]
fn of_two_listed_folders_that_are_one_the_path_as_written_is_taken() {
    let (_t, ws) = project();
    let before = Listing::take(&ws);
    git_folder(&ws.join("store"), "");
    write(&ws.join("a/.git"), "gitdir: ../store\n");
    let mut after = Listing::take(&ws);
    let store = after.found.iter().find(|f| f.1 == Kind::Folder).unwrap().clone();
    after.found.push((ws.join("other"), Kind::Folder, store.2));
    let report = compare(&before, &after, true);
    let pointer = report.findings.iter().find(|f| f.path == ws.join("a/.git")).unwrap();
    assert_eq!(pointer.git_folder, Some(ws.join("store")));
}

#[test]
fn a_change_inside_a_file_the_fingerprint_reads_changes_it() {
    let (_t, ws) = project();
    let folder = ws.join("g");
    git_folder(&folder, "");
    for part in ["config", "hooks/pre-commit"] {
        write(&folder.join(part), "one\n");
        let before = fingerprint(&folder);
        write(&folder.join(part), "two\n");
        assert!(before.is_some() && before != fingerprint(&folder), "{part}");
    }
}

#[test]
fn without_the_project_folder_held_nothing_is_read() {
    let (_t, ws) = project();
    git_folder(&ws.join("store"), "");
    write(&ws.join("a/.git"), "gitdir: ../store\n");
    let reads = Reads { path: ws.clone(), held: None };
    assert!(reads.small(&ws.join("store/config")).is_none());
    assert_eq!(pointed_to(&reads, &ws.join("a/.git"), &ws).err(), Some("a .git file that could not be read"));
    let verdict = judge_in(&reads, &ws.join("store"), &Listing::take(&ws), &Default::default(), MAX_ITEMS);
    assert_eq!(verdict, Verdict::CouldStart("settings that could not be read".into()));
    assert!(fingerprint_in(&reads, &ws.join("store")).is_none());
}

#[test]
fn a_name_listed_as_a_file_that_is_a_folder_counts_as_not_read() {
    let (_t, ws) = project();
    let config = ws.join("sub/.git/config");
    let lines = after_changing_at(&ws, || git_folder(&ws.join("sub/.git"), ""), ".git/config", 1, move || {
        std::fs::remove_file(&config).unwrap();
        std::fs::create_dir(&config).unwrap();
    });
    one(&lines, "sub/.git", "settings that could not be read");
}

/// Nothing waits for the other end of a pipe.
#[cfg(unix)]
#[test]
fn a_settings_file_that_became_a_pipe_counts_as_not_read() {
    let (_t, ws) = project();
    let config = ws.join("sub/.git/config");
    let lines = after_changing_at(&ws, || git_folder(&ws.join("sub/.git"), ""), ".git/config", 1, move || {
        std::fs::remove_file(&config).unwrap();
        let name = std::ffi::CString::new(config.into_os_string().into_encoded_bytes()).unwrap();
        // SAFETY: `name` ends in zero.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    });
    one(&lines, "sub/.git", "settings that could not be read");
}

/// A git folder is known by which folder it is: a submodule's work tree stays
/// the usual layout when its `.git` file writes other letters.
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn a_git_file_naming_its_folder_in_other_case_is_judged_as_before() {
    let (_t, ws) = project();
    let lines = after(&ws, || {
        git_folder(&ws.join("modules/store"), "[core]\n\tworktree = ../../dep\n");
        write(&ws.join("dep/.git"), "gitdir: ../Modules/STORE\n");
    });
    assert!(lines.is_empty(), "{lines:?}");
}

#[cfg(windows)]
#[test]
fn a_git_file_with_a_colon_in_a_part_names_no_folder() {
    let (_t, ws) = project();
    git_folder(&ws.join("store"), "");
    let lines = after(&ws, || write(&ws.join("a/.git"), "gitdir: ../store::$INDEX_ALLOCATION\n"));
    one(&lines, "a/.git", "a .git file that names a folder outside the project");
}

/// A repository made `folders` below the project, with a `.git` file beside
/// it that names another one.
fn repository_below(ws: &Path, folders: usize) {
    let deep = ws.join("d/".repeat(folders));
    git_folder(&deep.join("sub/.git"), PROGRAM);
    git_folder(&deep.join("store"), "");
    write(&deep.join("a/.git"), "gitdir: ../store\n");
}

#[test]
fn a_repository_at_the_depth_the_walk_goes_is_judged() {
    let (_t, ws) = project();
    // Its deepest folder, `sub/.git/objects/info`, is 64 below the project.
    let lines = after(&ws, || repository_below(&ws, 60));
    // The path is shortened in the line.
    assert!(lines.len() == 1 && lines[0].starts_with("TOOL: the new repository at \"d/d/d/") && lines[0].contains("core.fsmonitor"), "{lines:?}");
}

#[test]
fn a_repository_below_the_depth_the_walk_goes_is_named_and_not_judged() {
    let (_t, ws) = project();
    let lines = after(&ws, || repository_below(&ws, 70));
    assert_eq!(lines, [too_deep(&ws, 65)]);
    let said = crate::sandbox::git_map::scan(&ws).map(|_| ()).unwrap_err();
    assert!(said.contains("is nested more than 64 folders below the project"), "{said}");
}
