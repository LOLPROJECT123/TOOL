//! Submodule folders that are not set up, as the scan lists them. The index
//! is made by the git of this computer: a missing one fails the test.

use super::*;
use std::process::Command;

fn git(folder: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.hooksPath=", "-c", "commit.gpgsign=false"])
        // Every call here sets up: no upkeep in the background, which would
        // still be at work while a test reads or removes objects.
        .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
        .args(args)
        .current_dir(folder)
        .output()
        .expect("git is needed for this test");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn repository(folder: &Path, init: &[&str]) {
    std::fs::create_dir_all(folder).unwrap();
    git(folder, &[&["init", "-q"][..], init].concat());
}

/// An index entry for a submodule; nothing is made in the work tree.
fn submodule(repo: &Path, path: &str, id_len: usize) {
    let entry = format!("160000,{},{path}", "1".repeat(id_len));
    git(repo, &["update-index", "--add", "--cacheinfo", &entry]);
}

fn workspace() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let ws = canonical(t.path()).unwrap().join("ws");
    repository(&ws, &[]);
    (t, ws)
}

fn scan_here(ws: &Path) -> Result<GitMap, String> {
    scan_in(ws, MAX_ENTRIES, &[], Vec::new())
}

fn listed(ws: &Path, list: &[PathBuf]) -> Vec<String> {
    list.iter().map(|p| plain(p.strip_prefix(ws).unwrap())).collect()
}

fn folder(path: PathBuf) {
    std::fs::create_dir_all(path).unwrap();
}

#[test]
fn a_folder_or_file_without_git_is_kept_with_the_folders_above_it() {
    let (_t, ws) = workspace();
    for path in ["vendor/lib", "a-file", "set-up", "left-out"] {
        submodule(&ws, path, 40);
    }
    // Marked as left out, but there: git goes into it like any other.
    git(&ws, &["update-index", "--skip-worktree", "left-out"]);
    folder(ws.join("left-out"));
    folder(ws.join("vendor/lib"));
    std::fs::write(ws.join("a-file"), "text").unwrap();
    repository(&ws.join("set-up"), &[]);
    // A repository below the workspace has its own list.
    repository(&ws.join("deep/er"), &[]);
    submodule(&ws.join("deep/er"), "inner", 40);
    folder(ws.join("deep/er/inner"));

    let map = scan_here(&ws).unwrap();
    assert_eq!(listed(&ws, &map.submodule_dirs), ["a-file", "deep/er/inner", "left-out", "vendor/lib"]);
    let names = listed(&ws, &map.names);
    for above in ["vendor", "deep", "deep/er"] {
        assert!(names.iter().any(|n| n == above), "{above}: {names:?}");
    }
}

#[test]
fn a_missing_folder_or_a_link_is_not_run() {
    let (t, ws) = workspace();
    submodule(&ws, "vendor/lib", 40);
    let line = "Not run: the submodule folder vendor/lib is missing. Make it again as an empty folder. If this repository is yours, run `git submodule update --init vendor/lib` in a normal terminal. If a command made it, look at its settings and hooks first, or remove it.";
    assert_eq!(scan_here(&ws).unwrap_err(), line);
    assert_eq!(refused(line), line);

    folder(ws.join("vendor"));
    folder(t.path().join("elsewhere"));
    let link = ws.join("vendor").join("lib");
    #[cfg(windows)]
    {
        let out = Command::new("cmd.exe").args(["/D", "/C", "mklink", "/J"]).arg(&link).arg(t.path().join("elsewhere")).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(t.path().join("elsewhere"), &link).unwrap();
    assert_eq!(scan_here(&ws).unwrap_err(), line);

    // The same for a link above the place, though it leads out of the project.
    std::fs::remove_dir(&link).or_else(|_| std::fs::remove_file(&link)).unwrap();
    std::fs::remove_dir(ws.join("vendor")).unwrap();
    folder(t.path().join("elsewhere").join("lib"));
    let above = ws.join("vendor");
    #[cfg(windows)]
    {
        let out = Command::new("cmd.exe").args(["/D", "/C", "mklink", "/J"]).arg(&above).arg(t.path().join("elsewhere")).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(t.path().join("elsewhere"), &above).unwrap();
    assert_eq!(scan_here(&ws).unwrap_err(), line);
}

#[test]
fn an_index_that_cannot_be_read_is_not_run() {
    let (_t, ws) = workspace();
    submodule(&ws, "lib", 40);
    folder(ws.join("lib"));
    let index = ws.join(".git/index");
    let whole = std::fs::read(&index).unwrap();
    std::fs::write(&index, &whole[..whole.len() - 1]).unwrap();
    let said = scan_here(&ws).unwrap_err();
    assert!(said.starts_with("Not run: ") && said.contains("index"), "{said}");
    assert!(said.ends_with("If this repository is yours, run `git status` in a normal terminal. If a command made it, look at its settings and hooks first, or remove it."), "{said}");
    std::fs::remove_file(&index).unwrap();
    assert!(scan_here(&ws).unwrap().submodule_dirs.is_empty());
}

#[test]
fn a_sha256_repository_is_read_with_its_own_ids() {
    let (_t, ws) = workspace();
    let repo = ws.join("new-format");
    repository(&repo, &["--object-format=sha256"]);
    submodule(&repo, "lib", 64);
    folder(repo.join("lib"));
    assert_eq!(listed(&ws, &scan_here(&ws).unwrap().submodule_dirs), ["new-format/lib"]);
}

/// The workspace may be one folder of a repository around it.
#[test]
fn the_index_of_a_repository_around_the_workspace_counts() {
    let t = tempfile::tempdir().unwrap();
    let outer = canonical(t.path()).unwrap().join("outer");
    repository(&outer, &[]);
    for path in ["ws/lib", "other/lib"] {
        submodule(&outer, path, 40);
    }
    let ws = outer.join("ws");
    folder(ws.join("lib"));
    assert_eq!(listed(&ws, &scan_here(&ws).unwrap().submodule_dirs), ["lib"]);
    // `ws` itself as a submodule, in place of the one inside it.
    git(&outer, &["update-index", "--force-remove", "ws/lib"]);
    submodule(&outer, "ws", 40);
    let said = scan_here(&ws).unwrap_err();
    assert!(said.starts_with("Not run: this folder is a submodule that is not set up."), "{said}");
}

#[test]
fn an_index_path_is_plain_names_only() {
    for (path, usable) in [("a/b c", true), ("", false), ("../a", false), ("a/../../b", false), ("/a", false), ("a/.git/b", false)] {
        assert_eq!(entry_path(path.as_bytes()).is_some(), usable, "{path}");
    }
}

/// A repository with a sparse index and a cone checkout of `kept` alone.
fn sparse_workspace() -> (tempfile::TempDir, PathBuf) {
    let (t, ws) = workspace();
    for file in ["kept/a", "left/b", "bare/c"] {
        folder(ws.join(file).parent().unwrap().to_path_buf());
        std::fs::write(ws.join(file), file).unwrap();
    }
    git(&ws, &["add", "-A"]);
    submodule(&ws, "left/sub", 40);
    git(&ws, &["commit", "-q", "-m", "c"]);
    git(&ws, &["sparse-checkout", "init", "--cone", "--sparse-index"]);
    git(&ws, &["sparse-checkout", "set", "kept"]);
    (t, ws)
}

#[test]
fn a_left_out_submodule_folder_that_is_missing() {
    let (_t, ws) = sparse_workspace();
    assert!(!ws.join("left").exists());
    let got = scan_here(&ws);
    if cfg!(target_os = "macos") {
        assert!(got.unwrap().submodule_dirs.is_empty());
    } else {
        assert_eq!(
            got.unwrap_err(),
            "Not run: the submodule folder left/sub is left out of this checkout, so TOOL cannot keep it read-only. If this repository is yours, run `git sparse-checkout add left` in a normal terminal. If a command made it, look at its settings and hooks first, or remove it."
        );
    }
    assert!(!ws.join("left").exists(), "the scan made a folder");
    // What the line says to do.
    git(&ws, &["sparse-checkout", "add", "left"]);
    assert_eq!(listed(&ws, &scan_here(&ws).unwrap().submodule_dirs), ["left/sub"]);
}

/// git has one entry for `bare`; the folder is still on disk.
#[test]
fn a_folded_folder_that_is_on_disk_is_walked() {
    let (_t, ws) = sparse_workspace();
    git(&ws, &["sparse-checkout", "add", "left"]);
    let found = git_index::submodules(&ws.join(".git"), git_index::Hash::Sha1).unwrap();
    assert!(found.iter().any(|f| matches!(f, git_index::Found::SparseFolder { path, .. } if path == b"bare/")), "{found:?}");
    repository(&ws.join("bare/inside"), &[]);
    let map = scan_here(&ws).unwrap();
    assert_eq!(listed(&ws, &map.git_dirs), [".git", "bare/inside/.git"]);
    assert_eq!(listed(&ws, &map.submodule_dirs), ["left/sub"]);
}

// ---- Folders folded into one entry ------------------------------------

use crate::sandbox::git_trees::STARTS;

fn file(ws: &Path, path: &str) {
    folder(ws.join(path).parent().unwrap().to_path_buf());
    std::fs::write(ws.join(path), path).unwrap();
}

/// The branch `two` adds a submodule at `place` to what `one` has. Then a
/// sparse checkout of `kept` alone is made at `one`, with the folder above
/// the place left out. `mark` keeps each test's trees its own.
fn about_to_gain_a_submodule(place: &str, mark: &str) -> (tempfile::TempDir, PathBuf) {
    let (t, ws) = workspace();
    let top = place.split('/').next().unwrap();
    file(&ws, "kept/a");
    file(&ws, &format!("{top}/{mark}"));
    git(&ws, &["add", "-A"]);
    git(&ws, &["commit", "-q", "-m", "one"]);
    git(&ws, &["branch", "one"]);
    submodule(&ws, place, 40);
    git(&ws, &["commit", "-q", "-m", "two"]);
    git(&ws, &["branch", "two"]);
    git(&ws, &["reset", "-q", "--hard", "one"]);
    let _ = std::fs::remove_dir(ws.join(place));
    git(&ws, &["sparse-checkout", "init", "--cone", "--sparse-index"]);
    git(&ws, &["sparse-checkout", "set", "kept"]);
    (t, ws)
}

fn folds(ws: &Path, path: &str) -> bool {
    git_index::submodules(&ws.join(".git"), git_index::Hash::Sha1)
        .unwrap()
        .iter()
        .any(|f| matches!(f, git_index::Found::SparseFolder { path: p, .. } if p == path.as_bytes()))
}

/// The command is not started, or on macOS started: never passed over.
fn left_out(ws: &Path, place: &str, above: &str, when: &str) {
    let got = scan_here(ws);
    if cfg!(target_os = "macos") {
        assert!(got.unwrap().submodule_dirs.is_empty(), "{when}");
    } else {
        let line = format!(
            "Not run: the submodule folder {place} is left out of this checkout, so TOOL cannot keep it read-only. If this repository is yours, run `git sparse-checkout add {above}` in a normal terminal. If a command made it, look at its settings and hooks first, or remove it."
        );
        assert_eq!(got.unwrap_err(), line, "{when}");
    }
    // With the folder there, it is kept like any other.
    folder(ws.join(place));
    assert_eq!(listed(ws, &scan_here(ws).unwrap().submodule_dirs), [place], "{when}");
}

/// git leaves the folder folded when a commit that adds a submodule below it
/// is checked out, and still goes into the place.
#[test]
fn a_submodule_below_a_folded_folder_is_found() {
    let mut folded = 0;
    for (n, how) in [
        &["checkout", "-q", "two"][..],
        &["switch", "-q", "two"],
        &["reset", "-q", "--hard", "two"],
        &["merge", "-q", "--ff-only", "two"],
        &["cherry-pick", "two"],
        &["rebase", "-q", "two"],
    ]
    .iter()
    .enumerate()
    {
        let (_t, ws) = about_to_gain_a_submodule("left/sub", &format!("folded-{n}"));
        git(&ws, how);
        folded += usize::from(folds(&ws, "left/"));
        left_out(&ws, "left/sub", "left", &how.join(" "));
    }
    assert!(folded > 0, "this git folded none of them, so nothing was tested");
}

#[test]
fn a_submodule_two_folders_down_a_folded_folder_is_found() {
    let (_t, ws) = about_to_gain_a_submodule("far/a/b/sub", "deep");
    git(&ws, &["reset", "-q", "--hard", "two"]);
    assert!(folds(&ws, "far/"));
    left_out(&ws, "far/a/b/sub", "far/a/b", "two down");
}

#[test]
fn a_folded_folder_without_a_submodule_starts_and_is_listed_once() {
    let (_t, ws) = about_to_gain_a_submodule("left/sub", "none");
    assert!(folds(&ws, "left/"));
    let before = STARTS.with(|s| s.get());
    for _ in 0..2 {
        assert!(scan_here(&ws).unwrap().submodule_dirs.is_empty());
    }
    assert_eq!(STARTS.with(|s| s.get()) - before, 1, "git was not started once, for the first scan");
}

#[test]
fn a_folder_tree_that_is_not_there_is_not_run() {
    let (_t, ws) = about_to_gain_a_submodule("left/sub", "tree-gone");
    let found = git_index::submodules(&ws.join(".git"), git_index::Hash::Sha1).unwrap();
    let id = found
        .iter()
        .find_map(|f| match f {
            git_index::Found::SparseFolder { path, id } if path == b"left/" => Some(id.clone()),
            _ => None,
        })
        .unwrap();
    let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
    let object = ws.join(".git/objects").join(&hex[..2]).join(&hex[2..]);
    let mut permissions = std::fs::metadata(&object).unwrap().permissions();
    permissions.set_readonly(false);
    std::fs::set_permissions(&object, permissions).unwrap();
    std::fs::remove_file(&object).unwrap();
    let said = scan_here(&ws).unwrap_err();
    assert!(said.contains("could not be listed") && said.contains("not in the repository"), "{said}");
    assert!(said.ends_with("If this repository is yours, run `git sparse-checkout reapply --no-sparse-index` in a normal terminal. If a command made it, look at its settings and hooks first, or remove it."), "{said}");
}

#[test]
fn a_folded_folder_with_too_much_below_it_says_what_helps() {
    use std::io::Write;
    let (_t, ws) = workspace();
    file(&ws, "kept/a");
    file(&ws, "left/many");
    git(&ws, &["add", "-A"]);
    git(&ws, &["commit", "-q", "-m", "one"]);
    git(&ws, &["branch", "one"]);
    let mut add = Command::new("git").args(["update-index", "--index-info"]).current_dir(&ws).stdin(std::process::Stdio::piped()).spawn().unwrap();
    let mut input = add.stdin.take().unwrap();
    for i in 0..10_001 {
        writeln!(input, "160000 {}\tleft/sub-{i}", "1".repeat(40)).unwrap();
    }
    drop(input);
    assert!(add.wait().unwrap().success());
    git(&ws, &["commit", "-q", "-m", "two"]);
    git(&ws, &["branch", "two"]);
    // git folds the folder when the commit is checked out in a sparse index.
    git(&ws, &["reset", "-q", "--hard", "one"]);
    git(&ws, &["sparse-checkout", "init", "--cone", "--sparse-index"]);
    git(&ws, &["sparse-checkout", "set", "kept"]);
    git(&ws, &["reset", "-q", "--hard", "two"]);
    assert!(folds(&ws, "left/"));
    let said = scan_here(&ws).unwrap_err();
    assert!(said.starts_with("Not run: what is below") && said.contains("too many submodules"), "{said}");
    assert!(said.ends_with("If this repository is yours, run `git sparse-checkout reapply --no-sparse-index` in a normal terminal. If a command made it, look at its settings and hooks first, or remove it."), "{said}");
}

/// The file of one tree stored under another's id: git hands it out as that
/// tree. A second repository with the real tree is read as it is.
#[test]
fn a_tree_stored_under_another_id_is_not_run_and_not_remembered() {
    let (_t, ws) = about_to_gain_a_submodule("left/sub", "swapped");
    git(&ws, &["reset", "-q", "--hard", "two"]);
    let tree = |name: &str| {
        let out = Command::new("git").args(["rev-parse", name]).current_dir(&ws).output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let at = |id: &str| ws.join(".git/objects").join(&id[..2]).join(&id[2..]);
    let (with, without) = (at(&tree("two:left")), at(&tree("one:left")));
    let mut permissions = std::fs::metadata(&with).unwrap().permissions();
    permissions.set_readonly(false);
    std::fs::set_permissions(&with, permissions).unwrap();
    std::fs::remove_file(&with).unwrap();
    std::fs::copy(&without, &with).unwrap();
    let said = scan_here(&ws).unwrap_err();
    assert!(said.contains("does not fit its id"), "{said}");

    let (_u, other) = about_to_gain_a_submodule("left/sub", "swapped");
    git(&other, &["reset", "-q", "--hard", "two"]);
    left_out(&other, "left/sub", "left", "the real tree");
}

/// `cargo test -- --ignored below_folded --nocapture`
#[test]
#[ignore = "prints how long listing below folded folders takes"]
fn time_to_scan_100_000_files_below_folded_folders() {
    use std::io::Write;
    let (_t, ws) = workspace();
    file(&ws, "kept/a");
    // `fast-import` writes one pack; a commit would write 50,000 files.
    let mut import = Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(&ws)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = import.stdin.take().unwrap();
    let head = "commit refs/heads/fixture\ncommitter t <t@example.invalid> 0 +0000\ndata 1\nc\n";
    write!(input, "{head}M 100644 inline kept/a\ndata 1\nx\n").unwrap();
    for i in 0..100_000 {
        write!(input, "M 100644 inline left-{:02}/folder-{:03}/file-{i}\ndata 1\nx\n", i % 50, i % 997).unwrap();
    }
    drop(input);
    assert!(import.wait().unwrap().success());
    git(&ws, &["symbolic-ref", "HEAD", "refs/heads/fixture"]);
    git(&ws, &["read-tree", "HEAD"]);
    git(&ws, &["sparse-checkout", "init", "--cone", "--sparse-index"]);
    git(&ws, &["sparse-checkout", "set", "kept"]);
    assert!(folds(&ws, "left-00/"));
    for run in ["first", "second", "third"] {
        let t = std::time::Instant::now();
        scan_here(&ws).unwrap();
        println!("100,000 files below 50 folded folders, {run} scan: {:?}", t.elapsed());
    }
}

/// The owner's git shows a tree the way `git replace` says.
#[test]
fn a_replaced_tree_with_a_submodule_is_found() {
    let (_t, ws) = about_to_gain_a_submodule("left/sub", "replaced");
    assert!(scan_here(&ws).unwrap().submodule_dirs.is_empty());
    let read = |args: &[&str], input: &str| {
        use std::io::Write;
        let mut child = Command::new("git")
            .args(args)
            .current_dir(&ws)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap().trim().to_string()
    };
    let old = read(&["rev-parse", "one:left"], "");
    let new = read(&["mktree"], &format!("160000 commit {}\tsub\n", "1".repeat(40)));
    git(&ws, &["replace", &old, &new]);
    let check = |when: &str| {
        let got = scan_here(&ws);
        if cfg!(target_os = "macos") {
            assert!(got.is_ok(), "{when}");
        } else {
            assert!(got.unwrap_err().contains("the submodule folder left/sub is left out"), "{when}");
        }
    };
    check("a loose ref");
    git(&ws, &["pack-refs", "--all"]);
    assert!(!ws.join(".git/refs/replace").join(&old).exists());
    check("a packed ref");
    folder(ws.join("left/sub"));
    assert_eq!(listed(&ws, &scan_here(&ws).unwrap().submodule_dirs), ["left/sub"]);
    // Not remembered: without the replacement nothing is there.
    git(&ws, &["replace", "-d", &old]);
    assert!(scan_here(&ws).unwrap().submodule_dirs.is_empty());
}
