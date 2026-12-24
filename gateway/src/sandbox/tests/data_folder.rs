//! TOOL's data folder in a workspace that holds it: empty for a command under
//! bubblewrap. The argument tests run on every system; the real runs need
//! bubblewrap (CI) and say SKIPPED elsewhere.

use crate::sandbox::git_map::tests::{git_dir, write};
use crate::sandbox::*;
use std::path::{Path, PathBuf};

/// A workspace with a repository, a data folder two folders down holding a
/// token, the command's home and a repository of its own.
fn layout() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let ws = t.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = resolved(&ws).unwrap();
    let data = ws.join("share").join("harness");
    let home = data.join("agent-homes").join("one");
    std::fs::create_dir_all(&home).unwrap();
    write(&data.join("auth-token"), "token\n");
    write(&data.join("agent-homes").join("two").join("notes"), "another session's\n");
    git_dir(&ws.join(".git"), "");
    git_dir(&data.join("workspace").join(".git"), "");
    git_dir(&home.join("repo").join(".git"), "");
    (t, ws, data, home)
}

/// The mounts bubblewrap is asked for, in order, as `flag destination`.
fn mounts(mode: SandboxMode, ws: &Path, home: Option<&Path>, git: &GitKept, hidden: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let cmd = build_isolated_command(&SandboxTier::LinuxBubblewrap, &mode, ws, &["true"], &[], home, git, hidden).unwrap().unwrap();
    let args: Vec<PathBuf> = cmd.as_std().get_args().map(PathBuf::from).collect();
    let mut out = Vec::new();
    for (i, a) in args.iter().enumerate() {
        match a.to_str() {
            Some("--bind" | "--ro-bind") => out.push((a.display().to_string(), args[i + 2].clone())),
            Some("--tmpfs" | "--remount-ro") => out.push((a.display().to_string(), args[i + 1].clone())),
            _ => {}
        }
    }
    out
}

/// What the run sees of `path`: the last mount that covers it.
fn last<'a>(mounts: &'a [(String, PathBuf)], path: &Path) -> (&'a str, &'a Path) {
    let (flag, at) = mounts.iter().rev().find(|(f, at)| f != "--remount-ro" && path.starts_with(at)).unwrap();
    (flag, at)
}

#[test]
fn the_data_folder_in_a_workspace_is_empty_in_every_mode() {
    let (_t, ws, data, home) = layout();
    let hidden = hidden_in_workspace(&ws, std::slice::from_ref(&data)).unwrap();
    assert_eq!(hidden, [data.clone()]);

    let map = git_rules::prepare(&ws, Some(&home)).unwrap();
    let git = GitKept { bwrap: git_rules::bwrap_args(&map, &ws).unwrap(), ..Default::default() };
    assert!(git.bwrap.iter().any(|p| p.starts_with(data.join("workspace"))), "the order is not tested");
    for (mode, git, flag) in [
        (SandboxMode::WorkspaceWrite, &git, "--bind"),
        (SandboxMode::ReadOnly, &GitKept::default(), "--ro-bind"),
    ] {
        let m = mounts(mode, &ws, Some(&home), git, &hidden);
        // Nothing of the data folder is bound over the empty one.
        let another = data.join("agent-homes").join("two").join("notes");
        for path in [data.clone(), data.join("auth-token"), another, data.join("workspace").join(".git").join("config")] {
            assert_eq!(last(&m, &path), ("--tmpfs", data.as_path()), "{path:?} {m:?}");
        }
        // The command's home is there, with what is kept in it.
        assert_eq!(last(&m, &home.join("file")), (flag, home.as_path()), "{m:?}");
        if flag == "--bind" {
            assert_eq!(last(&m, &home.join("repo").join(".git").join("config")).0, "--ro-bind", "{m:?}");
        }
        assert_eq!(m.last().unwrap(), &("--remount-ro".to_string(), data.clone()), "{m:?}");
        // The folder above keeps its name, and no bind that allows writing
        // there follows the read-only ones.
        let share = ws.join("share");
        let pinned = m.iter().position(|(f, at)| f == "--bind" && *at == share);
        assert_eq!(pinned.is_some(), flag == "--bind", "{m:?}");
        if let Some(pinned) = pinned {
            assert_eq!(pinned, 1 + m.iter().position(|(_, at)| *at == ws).unwrap(), "{m:?}");
        }
    }
}

#[test]
fn only_a_workspace_that_holds_the_data_folder_is_covered() {
    let (t, ws, data, _home) = layout();
    let of = |ws: &Path, dirs: &[PathBuf]| hidden_in_workspace(ws, dirs);
    let one = std::slice::from_ref(&data);
    // The data folder itself is not a workspace.
    let said = of(&data, one).unwrap_err();
    assert!(said.contains("Open a folder that does not hold TOOL's data folder"), "{said}");
    // A workspace inside it: the rest of it is not mounted at all.
    assert_eq!(of(&data.join("workspace"), one).unwrap(), Vec::<PathBuf>::new());
    // Elsewhere, there or not.
    let other = t.path().join("other");
    assert_eq!(of(&ws, &[other.join("gone")]).unwrap(), Vec::<PathBuf>::new());
    // Every folder that was given, and a folder inside another only once.
    let second = ws.join("second");
    std::fs::create_dir_all(&second).unwrap();
    let all = [data.join("agent-homes"), second.clone(), data.clone()];
    assert_eq!(of(&ws, &all).unwrap(), [second, data.clone()]);
    // In the workspace and not there: nothing could be shown empty.
    let said = of(&ws, &[ws.join("gone")]).unwrap_err();
    assert!(said.contains("is not a folder that is there"), "{said}");
}

#[test]
fn a_data_folder_given_by_a_link_is_covered_where_it_leads() {
    let (t, ws, data, _home) = layout();
    let link = t.path().join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&data, &link).unwrap();
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&data).output().unwrap().status.success());
    assert_eq!(hidden_in_workspace(&ws, std::slice::from_ref(&link)).unwrap(), [data.clone()]);
    // A link that leads nowhere does not say what to cover.
    std::fs::remove_dir_all(&data).unwrap();
    let said = hidden_in_workspace(&ws, std::slice::from_ref(&link)).unwrap_err();
    assert!(said.contains("could not be resolved"), "{said}");
}

#[test]
fn a_list_of_binds_that_is_not_in_threes_is_refused() {
    let (_t, ws, data, _home) = layout();
    let hidden = std::slice::from_ref(&data);
    let bind = [PathBuf::from("--ro-bind"), ws.clone(), ws.clone()];
    assert!(cover_args(hidden, None, "--bind", &bind).is_ok());
    let mut more = vec![PathBuf::from("--as-pid-1")];
    more.extend(bind.iter().cloned());
    assert!(cover_args(hidden, None, "--bind", &more).is_err());
    // Three words that are not a bind.
    let other = [PathBuf::from("--as-pid-1"), ws.clone(), ws];
    assert!(cover_args(hidden, None, "--bind", &other).is_err());
}

#[test]
fn a_data_folder_in_a_system_folder_has_its_own_message() {
    // There on Linux and macOS.
    if !Path::new("/usr").is_dir() || cfg!(windows) {
        return;
    }
    let (_t, ws, _data, _home) = layout();
    let said = hidden_in_workspace(&ws, &[PathBuf::from("/usr/share")]).unwrap_err();
    assert!(said.contains("lies in a system folder"), "{said}");
}

/// A link to a folder: a junction on Windows (needs no extra right).
fn folder_link(link: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap().status.success());
}

#[test]
fn a_link_in_the_workspace_on_the_way_to_the_data_folder_stops_writing_commands() {
    let t = tempfile::tempdir().unwrap();
    let base = resolved(t.path()).unwrap();
    let ws = base.join("ws");
    for dir in [ws.join("real").join("data"), base.join("outside").join("data")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    // In the workspace, leading out of it and to another place in it; above
    // the workspace; and one beside it.
    folder_link(&ws.join("out"), &base.join("outside"));
    folder_link(&ws.join("in"), &ws.join("real"));
    folder_link(&base.join("above"), &base);
    folder_link(&base.join("beside"), &base.join("outside"));
    for mode in [SandboxMode::WorkspaceWrite, SandboxMode::ReadOnly] {
        let writes = mode != SandboxMode::ReadOnly;
        for link in ["out", "in"] {
            let given = [ws.join(link).join("data")];
            for at in [ws.clone(), base.join("above").join("ws")] {
                let said = check_data_folder_links(&mode, &at, &given);
                assert_eq!(said.is_err(), writes, "{link} {mode:?} {said:?}");
                if let Err(said) = said {
                    assert!(said.contains("is a link on the way to TOOL's data folder") && said.contains(link), "{said}");
                }
            }
        }
        for given in [base.join("above").join("ws").join("real").join("data"), base.join("beside").join("data")] {
            assert_eq!(check_data_folder_links(&mode, &ws, std::slice::from_ref(&given)), Ok(()), "{given:?}");
        }
    }
}

#[test]
fn a_link_that_another_link_leads_to_counts_as_well() {
    let t = tempfile::tempdir().unwrap();
    let base = resolved(t.path()).unwrap();
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(base.join("kept").join("data")).unwrap();
    // Outside the workspace to a link inside it, which leads out again.
    folder_link(&ws.join("l2"), &base.join("kept"));
    folder_link(&base.join("d"), &ws.join("l2").join("data"));
    let given = [base.join("d")];
    let said = check_data_folder_links(&SandboxMode::WorkspaceWrite, &ws, &given).unwrap_err();
    assert!(said.contains("is a link on the way to TOOL's data folder") && said.contains("l2"), "{said}");
    assert_eq!(check_data_folder_links(&SandboxMode::ReadOnly, &ws, &given), Ok(()));
    // Links that lead in a circle are not followed for ever.
    folder_link(&base.join("one"), &base.join("two"));
    folder_link(&base.join("two"), &base.join("one"));
    let said = check_data_folder_links(&SandboxMode::WorkspaceWrite, &ws, &[base.join("one").join("x")]).unwrap_err();
    assert!(said.contains("too many links"), "{said}");
}

#[tokio::test]
async fn the_path_given_at_start_is_the_one_checked() {
    let t = tempfile::tempdir().unwrap();
    let base = resolved(t.path()).unwrap();
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(base.join("kept").join("data")).unwrap();
    folder_link(&ws.join("way"), &base.join("kept"));
    register_protected_dir(&ws.join("way").join("data"));
    let opts = RunOptions::new(std::time::Duration::from_secs(5));
    // Refused before the program is looked for.
    let said = run_isolated_opts(&SandboxTier::PolicyOnlyFallback, &SandboxMode::WorkspaceWrite, &ws, &["no-such-program"], &opts)
        .await
        .unwrap_err();
    assert!(said.contains("is a link on the way to TOOL's data folder"), "{said}");
}

#[test]
fn a_workspace_that_holds_the_data_folder_or_is_it_is_told_apart() {
    let t = tempfile::tempdir().unwrap();
    let base = resolved(t.path()).unwrap();
    let ws = base.join("Project");
    let data = ws.join("share").join("harness");
    std::fs::create_dir_all(data.join("workspace")).unwrap();
    std::fs::create_dir_all(base.join("beside")).unwrap();
    folder_link(&base.join("to-project"), &ws);
    folder_link(&base.join("to-data"), &data);
    let of = |ws: &Path, data: &Path| check_workspace_holds_no_data_folder(ws, &[data.to_path_buf()]);
    let refused = |ws: &Path, data: &Path| {
        let said = of(ws, data).expect_err(&format!("{ws:?} {data:?}"));
        assert!(said.contains("Open a folder that does not hold TOOL's data folder"), "{said}");
    };
    // Holds it, is it, and both by a link.
    refused(&ws, &data);
    refused(&data, &data);
    refused(&base.join("to-project"), &data);
    refused(&ws, &base.join("to-data"));
    // A folder of it that is not there yet counts as well.
    refused(&ws, &ws.join("later").join("data"));
    // Lies in it, beside it, and a folder that is not there elsewhere.
    assert_eq!(of(&data.join("workspace"), &data), Ok(()));
    assert_eq!(of(&base.join("beside"), &data), Ok(()));
    assert_eq!(of(&ws, &base.join("gone").join("data")), Ok(()));
    // Other letters for the same folder, where the file system takes them.
    let other = base.join("PROJECT");
    if other.is_dir() {
        refused(&other, &data);
    }
    // A link that leads nowhere does not say where the folder is.
    std::fs::remove_dir_all(&data).unwrap();
    let said = of(&ws, &base.join("to-data")).unwrap_err();
    assert!(said.contains("could not be resolved"), "{said}");
}

/// Through the real entry point, with Seatbelt.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_starts_no_command_in_a_workspace_that_holds_the_data_folder() {
    if !real_sandbox_or_skip("macos_starts_no_command_in_a_workspace_that_holds_the_data_folder") {
        return;
    }
    let tier = expected_os_tier_for_test().unwrap();
    let t = tempfile::tempdir().unwrap();
    let ws = resolved(t.path()).unwrap().join("ws");
    let data = ws.join("data");
    let inside = data.join("workspace");
    std::fs::create_dir_all(&inside).unwrap();
    register_protected_dir(&data);
    let opts = RunOptions::new(std::time::Duration::from_secs(60));
    let parts = ["/bin/sh", "-c", "echo x > made; echo ran"];
    for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
        for at in [&ws, &data] {
            let said = run_isolated_opts(&tier, &mode, at, &parts, &opts).await.unwrap_err();
            assert!(said.contains("Open a folder that does not hold TOOL's data folder"), "{said}");
            assert!(!at.join("made").exists());
        }
    }
    // The default setup: a workspace inside the data folder.
    let out = run_isolated_opts(&tier, &SandboxMode::WorkspaceWrite, &inside, &parts, &opts).await.expect("launch");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ran\n", "{out:?}");
    assert!(inside.join("made").exists());
    println!("SANDBOX_EVIDENCE_DATA_FOLDER os=macos holds=refused is=refused inside=runs");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_command_sees_an_empty_data_folder() {
    if !real_sandbox_or_skip("a_command_sees_an_empty_data_folder") {
        return;
    }
    let tier = expected_os_tier_for_test().unwrap();
    for mode in [SandboxMode::WorkspaceWrite, SandboxMode::ReadOnly] {
        let (_t, ws, data, _) = layout();
        register_protected_dir(&data);
        let home = agent_home_dir(&data, "data-folder").unwrap();
        // A repository in the run's own home: kept like any other.
        git_dir(&home.join("repo").join(".git"), "");
        let name = home.file_name().unwrap().to_string_lossy().into_owned();
        let mut opts = RunOptions::new(std::time::Duration::from_secs(60));
        opts.home = Some(home.clone());
        let script = "cat share/harness/auth-token share/harness/workspace/.git/config; echo x > share/harness/made && echo made; \
                      mv share moved && echo moved; echo z >> \"$HOME/repo/.git/config\" && echo changed; \
                      ls share/harness; ls share/harness/agent-homes; echo y > \"$HOME/own\" && echo own; echo end";
        let out = run_isolated_opts(&tier, &mode, &ws, &["/bin/sh", "-c", script], &opts).await.expect("launch");
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        let writes = mode != SandboxMode::ReadOnly;
        // Only the way to the command's own home is in the empty folder.
        let own = if writes { "own\n" } else { "" };
        assert_eq!(said, format!("agent-homes\n{name}\n{own}end\n"), "{out:?}");
        assert_eq!(std::fs::read_to_string(home.join("repo").join(".git").join("config")).unwrap(), "");
        assert!(!data.join("made").exists() && data.join("auth-token").exists() && !ws.join("moved").exists());
        println!("SANDBOX_EVIDENCE_DATA_FOLDER os=linux mode={mode:?} seen=empty written=refused home=own");
    }
}
