//! Paths that name a place on a network share.

use super::*;

/// What becomes of a path that has the verbatim prefix.
const STRIPPED: [(&str, &str); 3] = [
    (r"\\?\C:\proj\a", r"C:\proj\a"),
    (r"\\?\UNC\nowhere.invalid\share\proj", r"\\nowhere.invalid\share\proj"),
    (r"\\?\D:\", r"D:\"),
];

/// Forms that have no other way to be written in full.
const AS_THEY_ARE: [&str; 6] = [
    r"\\?\Volume{0}\x",
    r"\\?\GLOBALROOT\Device\x",
    r"\\?\C:",
    r"\\nowhere.invalid\share",
    r"C:\proj",
    "relative/proj",
];

#[test]
fn the_verbatim_prefix_goes_only_where_a_full_path_is_left() {
    for (given, plain) in STRIPPED {
        assert_eq!(strip_verbatim_prefix(Path::new(given)).to_str(), Some(plain), "{given}");
    }
    for given in AS_THEY_ARE {
        assert_eq!(strip_verbatim_prefix(Path::new(given)).to_str(), Some(given), "{given}");
    }
}

#[cfg(windows)]
#[test]
fn a_full_path_stays_full_without_its_prefix() {
    for given in STRIPPED.iter().map(|(given, _)| *given).chain(AS_THEY_ARE) {
        let given = Path::new(given);
        if given.is_absolute() {
            assert!(strip_verbatim_prefix(given).is_absolute(), "{}", given.display());
        }
    }
}

#[test]
fn a_share_is_told_from_its_text() {
    for share in [
        r"\\nowhere.invalid\share",
        "//nowhere.invalid/share/x",
        r"\\?\UNC\nowhere.invalid\share",
        r"\\.\unc\nowhere.invalid\share",
    ] {
        assert!(names_a_share(Path::new(share)), "{share}");
    }
    for other in [
        r"C:\x",
        r"\\?\C:\x",
        r"\\?\Volume{0}\x",
        r"\\?\GLOBALROOT\Device\x",
        r"\\.\pipe\x",
        r"UNC\nowhere.invalid\share",
        r"\x",
        "x/y",
    ] {
        assert!(!names_a_share(Path::new(other)), "{other}");
    }
}

#[test]
fn a_project_on_a_share_gets_one_plain_sentence() {
    assert_eq!(
        share_refusal(Path::new(r"\\nowhere.invalid\share\proj")).as_deref(),
        Some(
            r"Not run: this project is in a network share or WSL folder (`\\nowhere.invalid\share\proj`). Sandboxed commands work only in a folder on this computer's own disks: copy or clone the project to a local folder and open that."
        )
    );
    assert!(share_refusal(Path::new(r"\\wsl.localhost\distro\proj")).is_some());
    assert!(share_refusal(Path::new(r"\\wsl$\distro\proj")).is_some());
    assert_eq!(share_refusal(Path::new(r"C:\proj")), None);
}

#[test]
fn a_whole_line_is_not_worded_again() {
    let wrap = |why: String| format!("Workspace {why}");
    assert_eq!(whole_line_or("Not run: as it is.", wrap), "Not run: as it is.");
    assert_eq!(whole_line_or("gone", wrap), "Workspace gone");
}

/// Told by the text: neither the folder nor the drive is looked at.
#[cfg(windows)]
#[test]
fn a_project_named_through_a_share_is_not_pinned() {
    let _drive = git_map::RemoteDrive::new(b'Q');
    for named in [r"\\nowhere.invalid\share\proj", r"Q:\proj"] {
        assert_eq!(pin_dir(Path::new(named)), Err(share_sentence(Path::new(named))), "{named}");
    }
}

thread_local! {
    /// What a test says a project folder resolves to, as the system words it.
    pub(super) static LEADS_TO: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// A local name that resolves to a share, as a junction or a mapped drive does.
#[cfg(windows)]
#[test]
fn a_project_that_leads_to_a_share_is_not_pinned() {
    let folder = tempfile::tempdir().unwrap();
    LEADS_TO.set(Some(PathBuf::from(r"\\?\UNC\nowhere.invalid\share\proj")));
    let said = pin_dir(folder.path());
    LEADS_TO.set(None);
    assert_eq!(said, Err(share_sentence(Path::new(r"\\nowhere.invalid\share\proj"))));
}

#[cfg(windows)]
#[tokio::test]
async fn the_share_sentence_reaches_file_tools_and_runs_as_it_is() {
    let ws = Path::new(r"\\nowhere.invalid\share\proj");
    let sentence = share_sentence(ws);
    assert_eq!(resolve_confined_path(ws, "a.txt"), Err(sentence.clone()));
    let tier = active_sandbox_tier();
    let opts = RunOptions::new(std::time::Duration::from_secs(5));
    let run = run_isolated_opts(&tier.tier, &SandboxMode::ReadOnly, ws, &["echo", "a"], &opts).await;
    assert_eq!(run.err(), Some(sentence));
}
#[cfg(windows)]
#[test]
fn the_search_folders_leave_network_entries_out() {
    let folder = tempfile::tempdir().unwrap();
    let ws = folder.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let root = std::env::var("SystemRoot").unwrap();
    let path = std::env::join_paths([r"\\nowhere.invalid\share\bin", r"\\?\UNC\nowhere.invalid\share", "relative", &root]).unwrap();
    let dirs = search_dirs_from(&root, &ws, &path, None);
    assert!(dirs.iter().all(|d| d.is_absolute() && !names_a_share(d)), "{dirs:?}");
    assert_eq!(git_map::asked_of_the_network(), Vec::<PathBuf>::new());
}

#[cfg(windows)]
#[test]
fn a_data_folder_on_a_share_gets_one_plain_sentence() {
    let said = register_agent_homes_root(Path::new(r"\\nowhere.invalid\share\data")).unwrap_err().to_string();
    assert_eq!(
        said,
        r"Not run: TOOL's data folder is in a network share or WSL folder (`\\nowhere.invalid\share\data`). Sandboxed commands need it on this computer's own disks: set HARNESS_DATA_DIR to a local folder, then restart TOOL."
    );
}

/// A volume by a number that no disk has.
#[cfg(windows)]
const VOLUME: &str = r"\\?\Volume{00000000-0000-0000-0000-000000000000}\";

#[cfg(windows)]
const REFUSED: &str = "goes through a link to a network or device place, or through too many links: the file tools work only on this computer's own disks.";

#[cfg(windows)]
#[test]
fn a_links_text_tells_where_it_leads() {
    use git_map::LinkText::{Elsewhere, Here, MountedVolume};
    let _drive = git_map::RemoteDrive::new(b'Q');
    let below = format!("{VOLUME}folder");
    let nt = VOLUME.replacen(r"\\?\", r"\??\", 1);
    for (text, says) in [
        (r"\\nowhere.invalid\share", Elsewhere),
        (r"\\?\UNC\nowhere.invalid\share", Elsewhere),
        (r"\\.\pipe\x", Elsewhere),
        (VOLUME, MountedVolume),
        (nt.as_str(), MountedVolume),
        (below.as_str(), Elsewhere),
        (r"C:\folder", Here),
        (r"\\?\C:\folder", Here),
        (r"..\folder", Here),
        (r"Q:\folder", Elsewhere),
    ] {
        assert_eq!(git_map::link_says(Path::new(text)), says, "{text}");
    }
}

/// Makes `link` a junction to `target`, which need not be there.
#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let made = std::process::Command::new("cmd.exe").args(["/D", "/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
}

#[cfg(windows)]
fn plain_temp() -> (tempfile::TempDir, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let real = strip_verbatim_prefix(&std::fs::canonicalize(folder.path()).unwrap());
    (folder, real)
}

/// A symbolic link needs a right that a junction does not.
#[cfg(windows)]
#[test]
fn a_link_to_a_share_is_not_looked_through() {
    let (_folder, ws) = plain_temp();
    if std::os::windows::fs::symlink_dir(r"\\nowhere.invalid\share", ws.join("away")).is_err() {
        println!("SKIPPED a_link_to_a_share_is_not_looked_through: this account cannot make links here");
        return;
    }
    assert!(git_map::link_leads_away(&ws.join("away").join("a.txt")));
    for path in ["away", "away/a.txt"] {
        assert_eq!(resolve_confined_path(&ws, path), Err(format!("Path '{path}' {REFUSED}")));
    }
    assert!(git_guard::pointed_to(&ws, "away/repo.git").is_err());
}

/// A link to a folder on this computer is followed as before.
#[cfg(windows)]
#[test]
fn a_link_to_a_local_folder_is_followed() {
    let (_folder, ws) = plain_temp();
    std::fs::create_dir(ws.join("real")).unwrap();
    std::fs::write(ws.join("real").join("a.txt"), "a").unwrap();
    junction(&ws.join("near"), &ws.join("real"));
    assert!(!git_map::link_leads_away(&ws.join("near").join("a.txt")));
    assert!(resolve_confined_path(&ws, "near/a.txt").is_ok());
}

/// The text of a junction stands in for a mounted volume's: it is gone through,
/// and where it ends up is still held against the workspace.
#[cfg(windows)]
#[test]
fn a_mounted_volume_is_gone_through_and_still_held_to_the_workspace() {
    let (_folder, base) = plain_temp();
    let (ws, outside) = (base.join("ws"), base.join("outside"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("a.txt"), "a").unwrap();
    junction(&ws.join("mnt"), &outside);
    let _text = git_map::ToldText::new(ws.join("mnt"), VOLUME);
    assert!(!git_map::link_leads_away(&ws.join("mnt").join("a.txt")));
    let said = resolve_confined_path(&ws, "mnt/a.txt").unwrap_err();
    assert!(said.starts_with("Blocked workspace escape"), "{said}");
    // Also when a link leads to the mounted volume.
    junction(&ws.join("to-mnt"), &ws.join("mnt"));
    assert!(!git_map::link_leads_away(&ws.join("to-mnt").join("a.txt")));
}

/// Windows takes `..` out of the text, so the link before it is not gone
/// through.
#[cfg(windows)]
#[test]
fn a_step_back_over_a_link_stays_where_the_link_is() {
    let (_folder, base) = plain_temp();
    std::fs::create_dir_all(base.join("other").join("deep")).unwrap();
    junction(&base.join("lnk"), &base.join("other").join("deep"));
    assert_eq!(strip_verbatim_prefix(&git_guard::pointed_to(&base, "lnk/..").unwrap()), base);
    let _text = git_map::ToldText::new(base.join("lnk"), r"\\nowhere.invalid\share");
    assert!(git_map::link_leads_away(&base.join("lnk").join("a")));
    // Nor does the check of a pointer file look through it.
    assert!(git_guard::pointed_to(&base, "lnk/a").is_err());
    assert!(!git_map::link_leads_away(&base.join("lnk").join("..").join("a")));
}

/// Linux and macOS go through the link first.
#[cfg(unix)]
#[test]
fn a_step_back_over_a_link_leaves_from_where_it_leads() {
    let folder = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(folder.path()).unwrap();
    std::fs::create_dir_all(base.join("other").join("deep")).unwrap();
    std::os::unix::fs::symlink(base.join("other").join("deep"), base.join("lnk")).unwrap();
    assert_eq!(git_guard::pointed_to(&base, "lnk/..").unwrap(), base.join("other"));
}

#[cfg(windows)]
#[test]
fn links_that_name_each_other_are_refused() {
    let (_folder, ws) = plain_temp();
    junction(&ws.join("a"), &ws.join("b"));
    junction(&ws.join("b"), &ws.join("a"));
    assert_eq!(resolve_confined_path(&ws, "a/x.txt"), Err(format!("Path 'a/x.txt' {REFUSED}")));
}
