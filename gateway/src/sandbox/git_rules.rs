//! Linux (bubblewrap) and macOS (Seatbelt): a repository's git folders and
//! hooks folders are read-only for a sandboxed command, each as a whole.
//! `git_map` says where they are. The rules bind the command only: nothing
//! is opened, held or changed for anyone else.

use super::git_map::{self, GitMap};
use std::path::{Path, PathBuf};

/// What a run that may write in `workspace` keeps read-only, or why it is
/// not started. `home` is the gateway folder the command may also write to.
pub(crate) fn prepare(workspace: &Path, home: Option<&Path>) -> Result<GitMap, String> {
    let map = git_map::scan(workspace).map_err(|e| git_map::refused(&e))?;
    check_workspace(&map)?;
    check_link_targets(&map, home).map_err(|e| git_map::refused(&e))?;
    check_work_tree_folders(&map, cfg!(target_os = "macos"))?;
    Ok(map)
}

/// A missing folder is named as missing: it is in no listing, so only one that
/// is there can be spelled differently.
fn check_work_tree_folders(map: &GitMap, macos: bool) -> Result<(), String> {
    check_hooks_folders(map)?;
    if macos {
        check_spelling(map)?;
    }
    Ok(())
}

/// A workspace that is itself a git folder would be read-only as a whole.
fn check_workspace(map: &GitMap) -> Result<(), String> {
    if map.git_dirs.contains(&map.workspace) {
        return Err(git_map::refused("the folder is itself a git folder: open a folder with a working tree instead"));
    }
    Ok(())
}

/// macOS takes other letter case for a folder, its rules match letters: a
/// kept folder of the work tree is named as the disk spells it.
fn check_spelling(map: &GitMap) -> Result<(), String> {
    let hooks = map.hooks_dirs.iter().map(|d| (d, "core.hooksPath spells"));
    let submodules = map.submodule_dirs.iter().map(|d| (d, "the repository's index spells"));
    for (dir, who) in hooks.chain(submodules).filter(|(d, _)| !map.git_dirs.iter().any(|g| d.starts_with(g))) {
        let mut at = map.workspace.clone();
        for part in dir.strip_prefix(&map.workspace).unwrap_or(dir).components() {
            let exact = std::fs::read_dir(&at).is_ok_and(|mut all| all.any(|e| e.is_ok_and(|e| e.file_name() == part.as_os_str())));
            if !exact {
                return Err(git_map::refused(&format!(
                    "{who} {} differently from the folder on disk: correct the letter case from a normal terminal",
                    dir.strip_prefix(&map.workspace).unwrap_or(dir).display()
                )));
            }
            at.push(part);
        }
    }
    Ok(())
}

/// What a linked hook leads to must not be in the command's own home folder.
fn check_link_targets(map: &GitMap, home: Option<&Path>) -> Result<(), String> {
    let Some(home) = home else { return Ok(()) };
    match map.link_targets.iter().find(|(_, to)| to.starts_with(home)) {
        Some((link, _)) => Err(format!(
            "{} {}; see {}",
            link.strip_prefix(&map.workspace).unwrap_or(link).display(),
            git_map::LINK_FIX,
            git_map::MORE
        )),
        None => Ok(()),
    }
}

/// A hooks folder outside the git folders is kept only when it exists:
/// bubblewrap binds nothing else, and macOS matches a path by its letters
/// while the disk may take other letter case. One inside a git folder is
/// covered with that folder.
fn check_hooks_folders(map: &GitMap) -> Result<(), String> {
    let missing = map.hooks_dirs.iter().find(|d| {
        !map.git_dirs.iter().any(|g| d.starts_with(g)) && !std::fs::symlink_metadata(d).is_ok_and(|m| m.is_dir())
    });
    match missing {
        Some(dir) => Err(git_map::refused(&format!(
            "the hooks folder {} does not exist: create it (empty). If this repository is yours, you can instead run the hook tool's own install in a normal terminal. If a command made it, look at its settings and hooks first, or remove it.",
            dir.strip_prefix(&map.workspace).unwrap_or(dir).display()
        ))),
        None => Ok(()),
    }
}

/// What one run cannot change.
struct Kept<'a> {
    /// Git and hooks folders, each as a whole; none lies inside another.
    /// All three lists have parents before children.
    folders: Vec<&'a PathBuf>,
    /// Kept files outside those folders.
    files: Vec<&'a PathBuf>,
    /// The folders above all of these, parents first: they keep their names.
    names: Vec<&'a PathBuf>,
}

fn kept(map: &GitMap) -> Kept<'_> {
    let all: std::collections::BTreeSet<&PathBuf> = map.git_dirs.iter().chain(&map.hooks_dirs).chain(&map.submodule_dirs).collect();
    let mut folders: Vec<&PathBuf> =
        all.iter().copied().filter(|f| !all.iter().any(|a| a != f && f.starts_with(a))).collect();
    let outside = |p: &&PathBuf| !folders.iter().any(|f| p.starts_with(f));
    let mut files: Vec<&PathBuf> = map.files.iter().filter(outside).collect();
    let mut names: Vec<&PathBuf> = map.names.iter().filter(outside).collect();
    for list in [&mut folders, &mut files, &mut names] {
        list.sort_by_key(|p| p.components().count());
    }
    Kept { folders, files, names }
}

const NEW_REPOSITORY_NOTE: &str = "Sandboxed commands cannot make a new repository in the project on macOS. Make it from a normal terminal.";
const CROSS_DEVICE_NOTE: &str = "For a sandboxed command, each folder above a git or hooks folder is its own mount: a direct rename or hard link across it fails with \"cross-device\", while `mv` works.";

/// A line to add to a command's output when it shows one of the two refusals
/// that the git note does not cover.
pub(crate) fn note_for_output(map: &GitMap, macos: bool, stdout: &[u8], stderr: &[u8]) -> Option<&'static str> {
    if map.git_dirs.is_empty() && map.hooks_dirs.is_empty() && map.submodule_dirs.is_empty() {
        return None;
    }
    let text = format!("{}\n{}", String::from_utf8_lossy(stdout), String::from_utf8_lossy(stderr)).to_lowercase();
    if macos {
        let new_repository = |l: &str| l.contains("operation not permitted") && (l.contains("/.git:") || l.contains("/.git'"));
        return text.lines().any(new_repository).then_some(NEW_REPOSITORY_NOTE);
    }
    text.contains("cross-device link").then_some(CROSS_DEVICE_NOTE)
}

/// bubblewrap arguments, to follow every other bind. `ws` is the path the
/// workspace is bound at, for writing.
///
/// Each folder above a kept one is bound onto itself, so it keeps its name;
/// then each git and hooks folder is bound read-only, as a whole, so a file
/// replaced in it is covered like the one before. The order matters: a later
/// bind of a folder would undo a read-only bind inside it, so no bind for
/// writing follows a read-only one.
///
/// A file outside those folders is bound alone, which lasts only as long as
/// the file is not replaced. That is accepted for a `.git` file; a settings
/// file in the project cannot be kept, and the command is not started.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn bwrap_args(map: &GitMap, ws: &Path) -> Result<Vec<PathBuf>, String> {
    let at = |p: &PathBuf| -> Result<PathBuf, String> {
        p.strip_prefix(&map.workspace)
            .map(|rel| ws.join(rel))
            .map_err(|_| git_map::refused(&format!("{} is not in the workspace", p.display())))
    };
    let kept = kept(map);
    if let Some(file) = kept.files.iter().find(|f| !f.file_name().is_some_and(|n| n == ".git")) {
        return Err(git_map::refused(&format!(
            "{} is a git settings file in the project: move it out of the project from a normal terminal (a file that `.git/config` includes can also go into .git)",
            file.strip_prefix(&map.workspace).unwrap_or(file).display()
        )));
    }
    let mut args = Vec::new();
    for (flag, paths) in [("--bind", &kept.names), ("--ro-bind", &kept.folders), ("--ro-bind", &kept.files)] {
        for p in paths {
            let p = at(p)?;
            args.extend([PathBuf::from(flag), p.clone(), p]);
        }
    }
    Ok(args)
}

/// A string literal of the Seatbelt profile language.
fn quoted(path: &Path) -> Result<String, String> {
    let text = path.to_str().ok_or_else(|| git_map::refused(&format!("{} is not valid text", path.display())))?;
    if text.chars().any(char::is_control) {
        return Err(git_map::refused(&format!("{text:?} contains a control character")));
    }
    Ok(format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// Seatbelt rules. They go last in the profile (later rules win), so that
/// nothing after them allows any of this again.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn seatbelt_rules(map: &GitMap) -> Result<String, String> {
    // New repositories are not made here.
    let mut out = format!(
        "(deny file-write-create file-link (require-all (subpath {}) (regex #\"/\\.[gG][iI][tT]$\")))",
        quoted(&map.workspace)?
    );
    // Kept folders and files are not changed, renamed, removed or given a
    // second name.
    let kept = kept(map);
    for p in &kept.folders {
        out.push_str(&format!("(deny file-write* file-link (subpath {}))", quoted(p)?));
    }
    for p in &kept.files {
        out.push_str(&format!("(deny file-write* file-link (literal {}))", quoted(p)?));
    }
    // The folders above them keep their names.
    for p in &kept.names {
        out.push_str(&format!("(deny file-write-unlink file-write-create (literal {}))", quoted(p)?));
    }
    Ok(out)
}

/// Some macOS versions may not know every rule name used above, and a profile
/// with an unknown name runs nothing and does not say why. So the names are
/// tried once per gateway start, with a small profile.
#[cfg(target_os = "macos")]
pub(crate) fn seatbelt_rules_known() -> Result<(), String> {
    static KNOWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let known = *KNOWN.get_or_init(|| {
        std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", "(version 1)(allow default)(deny file-write* file-link (literal \"/nonexistent\"))", "/usr/bin/true"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    });
    if known {
        Ok(())
    } else {
        Err(git_map::refused("this version of macOS does not accept a sandbox rule TOOL needs for it"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::git_map::tests::git_dir;

    /// A repository with a nested git folder, a hooks folder of the work
    /// tree two folders down, and a `.git` file.
    fn map() -> GitMap {
        let p = |rel: &str| PathBuf::from(format!("/w s/{rel}"));
        GitMap {
            git_dirs: vec![p(".git"), p(".git/modules/m")],
            files: vec![p(".git/config"), p("sub/.git")],
            hooks_dirs: vec![p(".git/hooks"), p("tools/git/hooks")],
            // Not in order, to show that the order is made here.
            names: vec![p("tools/git"), p(".git"), p("sub"), p("tools"), p(".git/modules")],
            workspace: PathBuf::from("/w s"),
            ..Default::default()
        }
    }

    fn words(args: Vec<PathBuf>) -> Vec<String> {
        args.iter().map(|a| a.to_string_lossy().replace('\\', "/")).collect()
    }

    #[test]
    fn bubblewrap_binds_names_first_then_whole_folders() {
        let args = words(bwrap_args(&map(), Path::new("/bound")).unwrap());
        let triples: Vec<String> = args.chunks(3).map(|c| format!("{} {}", c[0], c[1])).collect();
        assert_eq!(
            triples,
            [
                "--bind /bound/sub",
                "--bind /bound/tools",
                "--bind /bound/tools/git",
                "--ro-bind /bound/.git",
                "--ro-bind /bound/tools/git/hooks",
                "--ro-bind /bound/sub/.git",
            ]
        );
    }

    #[test]
    fn a_workspace_that_is_a_git_folder_is_not_accepted() {
        let mut m = map();
        check_workspace(&m).unwrap();
        m.git_dirs.push(m.workspace.clone());
        let said = check_workspace(&m).unwrap_err();
        assert!(said.starts_with("Not run:") && said.contains("itself a git folder"), "{said}");
    }

    #[test]
    fn a_hooks_folder_is_spelled_as_on_disk() {
        let t = tempfile::tempdir().unwrap();
        let ws = t.path().to_path_buf();
        std::fs::create_dir_all(ws.join(".husky").join("_")).unwrap();
        let mut m = GitMap { hooks_dirs: vec![ws.join(".husky").join("_")], workspace: ws.clone(), ..Default::default() };
        check_spelling(&m).unwrap();
        m.hooks_dirs = vec![ws.join(".HUSKY").join("_")];
        let said = check_spelling(&m).unwrap_err();
        assert!(said.starts_with("Not run:") && said.contains("letter case"), "{said}");
    }

    #[test]
    fn a_missing_hooks_folder_is_reported_as_missing() {
        let t = tempfile::tempdir().unwrap();
        let ws = t.path().to_path_buf();
        let m = GitMap { hooks_dirs: vec![ws.join(".husky").join("_")], workspace: ws, ..Default::default() };
        let said = check_work_tree_folders(&m, true).unwrap_err();
        assert!(said.contains("does not exist") && said.contains("create it"), "{said}");
    }

    #[test]
    fn other_refusals_get_their_own_line() {
        let m = map();
        let init = b"fatal: cannot mkdir /w s/new/.git: Operation not permitted";
        let link = b"ln: failed to create hard link 'a' => 'sub/b': Invalid cross-device link";
        assert_eq!(note_for_output(&m, true, b"", init), Some(NEW_REPOSITORY_NOTE));
        assert_eq!(note_for_output(&m, false, b"", link), Some(CROSS_DEVICE_NOTE));
        assert_eq!(note_for_output(&m, true, b"", b"x: Operation not permitted"), None);
        assert_eq!(note_for_output(&m, false, b"", init), None);
        assert_eq!(note_for_output(&GitMap::default(), false, b"", link), None);
    }

    #[test]
    fn an_included_file_in_the_work_tree_stops_bubblewrap() {
        let mut m = map();
        m.files.push(PathBuf::from("/w s/shared.cfg"));
        let said = bwrap_args(&m, Path::new("/bound")).unwrap_err();
        assert!(said.starts_with("Not run:") && said.contains("shared.cfg is a git settings file in the project"), "{said}");
        // Seatbelt keeps it by its path.
        assert!(seatbelt_rules(&m).unwrap().contains(r#"(literal "/w s/shared.cfg")"#));
    }

    #[test]
    fn seatbelt_rules_cover_whole_folders_and_quote_paths() {
        let mut m = map();
        m.files.push(PathBuf::from("/w s/a\"b\\c (1) [2]/config"));
        let rules = seatbelt_rules(&m).unwrap();
        assert!(rules.contains(r#"(deny file-write* file-link (literal "/w s/a\"b\\c (1) [2]/config"))"#), "{rules}");
        assert!(rules.contains(r#"(deny file-write* file-link (subpath "/w s/.git"))"#), "{rules}");
        assert!(rules.contains(r#"(deny file-write* file-link (subpath "/w s/tools/git/hooks"))"#), "{rules}");
        assert!(!rules.contains(".git/config") && !rules.contains(".git/modules"), "{rules}");
        assert!(rules.contains(r#"(deny file-write-unlink file-write-create (literal "/w s/tools"))"#), "{rules}");
        assert!(rules.contains(r#"(regex #"/\.[gG][iI][tT]$")"#), "{rules}");
        m.files = vec![PathBuf::from("/w s/a\nb")];
        assert!(seatbelt_rules(&m).is_err());
    }

    #[test]
    fn a_linked_hook_into_the_command_home_is_not_accepted() {
        let mut m = map();
        m.link_targets = vec![(PathBuf::from("/w s/.git/hooks/pre-commit"), PathBuf::from("/data/home/x"))];
        let said = check_link_targets(&m, Some(Path::new("/data/home"))).unwrap_err();
        assert!(said.contains("pre-commit") && said.contains(git_map::LINK_FIX), "{said}");
        assert!(said.contains("If TOOL says the hooks folder is a link"), "{said}");
        assert!(check_link_targets(&m, Some(Path::new("/data/other"))).is_ok());
        assert!(check_link_targets(&m, None).is_ok());
    }

    #[test]
    fn a_hooks_folder_of_the_work_tree_must_exist() {
        let t = tempfile::tempdir().unwrap();
        let ws = t.path().to_path_buf();
        git_dir(&ws.join(".git"), "");
        let mut m = GitMap {
            git_dirs: vec![ws.join(".git")],
            hooks_dirs: vec![ws.join(".git").join("hooks")],
            workspace: ws.clone(),
            ..Default::default()
        };
        // Covered with its git folder, and nothing is made.
        check_hooks_folders(&m).unwrap();
        assert!(!ws.join(".git/hooks").exists());
        m.hooks_dirs = vec![ws.join("tools").join("hooks")];
        let said = check_hooks_folders(&m).unwrap_err();
        assert!(said.starts_with("Not run:") && said.contains("tools") && said.contains("create it") && said.contains("install"), "{said}");
        assert!(!ws.join("tools").exists());
    }
}
