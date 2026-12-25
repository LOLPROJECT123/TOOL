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
