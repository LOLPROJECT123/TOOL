//! The walk itself. Temporary folders only.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::*;
use crate::sandbox::git_map::tests::{file_link, folder_link};
use crate::sandbox::project_files::open_folder;

/// Every folder of a walk with its names, and every folder that was not listed.
#[derive(Default)]
struct Noted {
    /// Names asked of each folder; 0 for all.
    room: usize,
    listed: Vec<(PathBuf, BTreeMap<String, Listed>)>,
    not: Vec<(PathBuf, &'static str)>,
}

impl Visit for Noted {
    fn room(&self) -> usize {
        match self.room {
            0 => usize::MAX,
            room => room,
        }
    }

    fn folder(&mut self, level: &Level) -> ControlFlow<(), Vec<OsString>> {
        let names = level.entries.iter().map(|(n, k)| (n.to_string_lossy().into_owned(), *k));
        self.listed.push((level.path.to_path_buf(), names.collect()));
        ControlFlow::Continue(level.entries.iter().filter(|(_, k)| k.is_dir()).map(|(n, _)| n.clone()).collect())
    }

    fn not_listed(&mut self, path: &Path, why: Not) -> ControlFlow<()> {
        let why = match why {
            Not::Gone => "gone",
            Not::Failed(_) => "failed",
            Not::More => "more",
            Not::TooDeep => "too deep",
            Not::Changed => "changed",
        };
        self.not.push((path.to_path_buf(), why));
        ControlFlow::Continue(())
    }
}

fn project() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(t.path()).map(|c| crate::sandbox::strip_verbatim_prefix(&c)).unwrap();
    let ws = ws.join("project");
    std::fs::create_dir(&ws).unwrap();
    (t, ws)
}

fn walked(top: &Path, mut noted: Noted) -> Noted {
    walk_tree(open_folder(top, ".").unwrap(), top, &mut noted);
    noted
}

#[test]
fn every_folder_is_listed_once_with_what_its_names_are() {
    let (t, ws) = project();
    let beside = t.path().join("beside");
    std::fs::create_dir_all(beside.join("in")).unwrap();
    std::fs::create_dir_all(ws.join("a/b")).unwrap();
    std::fs::write(ws.join("a/file"), "x").unwrap();
    folder_link(&ws.join("a/to-folder"), &beside);
    let linked = file_link(&ws.join("a/to-file"), "file");
    let noted = walked(&ws, Noted::default());
    let paths: Vec<&PathBuf> = noted.listed.iter().map(|(p, _)| p).collect();
    assert_eq!(paths, [&ws, &ws.join("a"), &ws.join("a").join("b")]);
    let a = &noted.listed[1].1;
    assert_eq!((a["b"], a["file"], a["to-folder"]), (Listed::Folder, Listed::File, Listed::Link), "{a:?}");
    if linked {
        assert_eq!(a["to-file"], Listed::Link, "{a:?}");
    }
    assert!(noted.not.is_empty(), "{:?}", noted.not);
}

#[cfg(windows)]
#[test]
fn a_junction_is_listed_as_a_link() {
    let (t, ws) = project();
    std::fs::create_dir(t.path().join("beside")).unwrap();
    folder_link(&ws.join("junction"), &t.path().join("beside"));
    let noted = walked(&ws, Noted::default());
    assert_eq!(noted.listed.len(), 1);
    assert_eq!(noted.listed[0].1["junction"], Listed::Link);
}

#[test]
fn a_folder_with_more_names_than_there_is_room_for_is_not_listed_to_its_end() {
    let (_t, ws) = project();
    for n in 0..4 {
        std::fs::write(ws.join(format!("f{n}")), "").unwrap();
    }
    let noted = walked(&ws, Noted { room: 3, ..Default::default() });
    assert!(noted.listed.is_empty());
    assert_eq!(noted.not, [(ws.clone(), "more")]);
    assert_eq!(walked(&ws, Noted { room: 4, ..Default::default() }).listed.len(), 1);
}

#[test]
fn folders_below_the_depth_the_walk_holds_are_not_opened() {
    let (_t, ws) = project();
    std::fs::create_dir_all(ws.join("d/".repeat(MAX_DEPTH + 2))).unwrap();
    let noted = walked(&ws, Noted::default());
    // The top and `MAX_DEPTH` below it.
    assert_eq!(noted.listed.len(), MAX_DEPTH + 1);
    assert_eq!(noted.not.iter().map(|(_, why)| *why).collect::<Vec<_>>(), ["too deep"]);
}

#[test]
fn no_folder_stays_open_after_a_walk() {
    let (t, ws) = project();
    std::fs::create_dir_all(ws.join("a/b/c")).unwrap();
    assert_eq!(walked(&ws, Noted::default()).listed.len(), 4);
    // Windows refuses to rename a folder while one below it is open.
    let moved = t.path().join("moved");
    std::fs::rename(&ws, &moved).unwrap();
    #[cfg(target_os = "linux")]
    {
        assert_eq!(walked(&moved, Noted::default()).listed.len(), 4);
        let below = std::fs::canonicalize(&moved).unwrap();
        let open: Vec<PathBuf> = std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|fd| std::fs::read_link(fd.unwrap().path()).ok())
            .filter(|target| target.starts_with(&below))
            .collect();
        assert!(open.is_empty(), "{open:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_list_without_kinds_asks_each_name() {
    let (t, ws) = project();
    std::fs::create_dir_all(ws.join("folder")).unwrap();
    std::fs::write(ws.join("file"), "").unwrap();
    folder_link(&ws.join("link"), t.path());
    let with = walked(&ws, Noted::default()).listed;
    let without = crate::sandbox::project_files::system::without_kinds(|| walked(&ws, Noted::default()).listed);
    assert_eq!(with, without);
    assert_eq!(with[0].1.len(), 3);
}

#[cfg(unix)]
#[test]
fn the_type_in_an_entry_says_what_a_name_is() {
    use crate::sandbox::project_files::system::by_entry;
    assert_eq!(by_entry(libc::DT_DIR), Some(Listed::Folder));
    assert_eq!(by_entry(libc::DT_REG), Some(Listed::File));
    assert_eq!(by_entry(libc::DT_LNK), Some(Listed::Link));
    assert_eq!(by_entry(libc::DT_FIFO), Some(Listed::Other));
    assert_eq!(by_entry(libc::DT_UNKNOWN), None);
}
