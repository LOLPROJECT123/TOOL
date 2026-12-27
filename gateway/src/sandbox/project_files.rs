//! How the file tools reach a file of the project.
//!
//! A file is reached one name at a time from the project folder, which is held
//! open. Links are read as text and followed by TOOL. What was opened is
//! checked before anything is read from it or changed. A folder on the way may
//! be renamed while a tool works (where the system allows it); the tool keeps
//! to the folders it opened.
//!
//! A search walks the project the same way (`walk_folder`): each name it
//! lists is opened from the folder it holds, and what was opened says what it
//! is. Links are passed over.
//!
//! Linux and macOS: `project_files_unix.rs`. Windows:
//! `project_files_windows.rs`.

use std::ffi::{OsStr, OsString};
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

/// Folders held open below the project folder.
pub(crate) const MAX_DEPTH: usize = 64;

#[cfg(unix)]
#[path = "project_files_unix.rs"]
mod system;
#[cfg(windows)]
#[path = "project_files_windows.rs"]
mod system;
#[cfg(windows)]
pub(crate) use system::{final_path, make_folder};
pub(crate) use system::{open_folder, open_to_read, place, place_again, Held, Place};

/// The walk that lists a project through the folders it holds, for the look
/// for repositories.
#[path = "project_files_tree.rs"]
mod tree;
pub(crate) use tree::{walk_tree, Level, Not, Visit};

/// What a name in a held folder is, by the folder's own list. Nothing of it
/// was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Listed {
    Folder,
    File,
    Link,
    /// A pipe, a device and the like.
    #[cfg_attr(windows, allow(dead_code))]
    Other,
}

impl Listed {
    pub(crate) fn is_dir(&self) -> bool {
        *self == Listed::Folder
    }

    pub(crate) fn is_file(&self) -> bool {
        *self == Listed::File
    }

    pub(crate) fn is_symlink(&self) -> bool {
        *self == Listed::Link
    }
}

/// What one name in a held folder is, told by what was opened.
pub(crate) enum Child {
    /// An ordinary file, open for reading.
    File(std::fs::File),
    /// A folder, held open.
    Folder(Held),
    Link,
    /// A pipe, a device and the like.
    #[cfg_attr(windows, allow(dead_code))]
    Other,
}

/// The order in which a search meets files and folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Order {
    /// The files of a folder first, then its folders, the one listed last
    /// first.
    FoldersLast,
    /// Into a folder where it is listed.
    WhereListed,
}

/// Which folder a held one is, as the system tells it: disk, number, and on
/// unix the time it was made.
pub(crate) type Identity = (u64, u64, u128);

/// How a list of names ended.
#[derive(Debug)]
pub(crate) enum End {
    /// Every name of the folder is in the list.
    Whole,
    /// The folder has more names than were asked for.
    More,
    /// The system reported an error part way: names may be missing.
    Failed(#[allow(dead_code)] io::Error),
}

/// The names of a folder and how the list ended.
pub(crate) struct Listing {
    pub(crate) names: Vec<OsString>,
    pub(crate) end: End,
}

impl Listing {
    /// At most `limit` of `names`; `More` when some were left out.
    fn new(names: Vec<OsString>, limit: usize, end: End) -> Self {
        let (names, end) = at_most(names, limit, end);
        Listing { names, end }
    }
}

/// At most `limit` of `found`; `More` when some were left out.
fn at_most<T>(mut found: Vec<T>, limit: usize, end: End) -> (Vec<T>, End) {
    let end = match end {
        End::Whole if found.len() > limit => End::More,
        end => end,
    };
    found.truncate(limit);
    (found, end)
}

/// What a name is, asked without the right to read it.
pub(crate) enum Seen {
    Folder,
    /// An ordinary file, with its size.
    File(u64),
    Other,
}

/// What a search does with what a walk meets. `rel` is the path below the
/// folder the walk started at.
pub(crate) trait Search {
    /// A name was listed, nothing of it opened. `false` leaves it alone,
    /// `Break` ends the walk.
    fn listed(&mut self, _name: &OsStr) -> ControlFlow<(), bool> {
        ControlFlow::Continue(true)
    }
    /// Whether to go into this folder.
    fn folder(&mut self, rel: &Path) -> bool;
    /// An ordinary file, open for reading. `Break` ends the walk.
    fn file(&mut self, rel: &Path, file: std::fs::File) -> ControlFlow<()>;
    /// Whether the content of the file at `rel` is wanted, asked before it is
    /// opened. A file whose content is not wanted goes to `unopened`.
    fn reads(&self, _rel: &Path) -> bool {
        true
    }
    /// An ordinary file that was not opened for reading, because its content
    /// is not wanted or because it could not be: its name and size. `Break`
    /// ends the walk.
    fn unopened(&mut self, _rel: &Path, _size: u64) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }
    /// How many names the next folder is listed for.
    fn room(&self) -> usize {
        usize::MAX
    }
    /// A folder that could not be opened, or not listed to its end.
    fn unlisted(&mut self, _rel: &Path) {}
}

/// Walk what is below `top`. Only the folders from `top` to the one being
/// listed are held. `Err` means that `top` itself could not be listed.
pub(crate) fn walk_folder(top: Held, order: Order, search: &mut dyn Search) -> io::Result<()> {
    let names = names_to_walk(&top, Path::new(""), search)?;
    let _ = walk_names(&top, Path::new(""), names, order, search);
    Ok(())
}

fn walk_names(folder: &Held, rel: &Path, names: Vec<OsString>, order: Order, search: &mut dyn Search) -> ControlFlow<()> {
    // Folders to go into after the files. Only their names are kept.
    let mut later = Vec::new();
    for name in names {
        if !search.listed(&name)? {
            continue;
        }
        let path = rel.join(&name);
        #[cfg(test)]
        at(Step::Listed, &folder.real.join(&name));
        // Where no content is wanted only a folder is opened.
        if !search.reads(&path) {
            match folder.look_at(&name) {
                Ok(Seen::File(size)) => {
                    search.unopened(&path, size)?;
                    continue;
                }
                Ok(Seen::Folder) => {}
                Ok(Seen::Other) | Err(_) => continue,
            }
        }
        match folder.child(&name) {
            Ok(Child::File(file)) => {
                #[cfg(test)]
                at(Step::Opened, &folder.real.join(&name));
                search.file(&path, file)?
            }
            Ok(Child::Folder(inner)) if inner.depth <= MAX_DEPTH && search.folder(&path) => match order {
                Order::WhereListed => walk_held(&inner, &path, order, search)?,
                Order::FoldersLast => later.push(name),
            },
            Ok(Child::Folder(_) | Child::Link | Child::Other) => {}
            Err(_) => match folder.look_at(&name) {
                Ok(Seen::Folder) => search.unlisted(&path),
                Ok(Seen::File(size)) => search.unopened(&path, size)?,
                Ok(Seen::Other) | Err(_) => {}
            },
        }
    }
    while let Some(name) = later.pop() {
        #[cfg(test)]
        at(Step::Reopening, &folder.real.join(&name));
        // Opened again, and judged again: it may be something else by now.
        match folder.child(&name) {
            Ok(Child::Folder(inner)) => walk_held(&inner, &rel.join(&name), order, search)?,
            Ok(_) => {}
            Err(_) => {
                if let Ok(Seen::Folder) = folder.look_at(&name) {
                    search.unlisted(&rel.join(&name));
                }
            }
        }
    }
    ControlFlow::Continue(())
}

fn walk_held(folder: &Held, rel: &Path, order: Order, search: &mut dyn Search) -> ControlFlow<()> {
    match names_to_walk(folder, rel, search) {
        Ok(names) => walk_names(folder, rel, names, order, search),
        Err(_) => {
            search.unlisted(rel);
            ControlFlow::Continue(())
        }
    }
}

/// The names a search meets in `folder`. A list that stopped part way is
/// searched as far as it goes, and the search is told.
fn names_to_walk(folder: &Held, rel: &Path, search: &mut dyn Search) -> io::Result<Vec<OsString>> {
    let listing = folder.list(search.room())?;
    if let End::Failed(_) = listing.end {
        search.unlisted(rel);
    }
    Ok(listing.names)
}

/// The folder a search starts at, held, and its path. No folder when there is
/// none at `raw` to list: the search then finds nothing. `Err` is a refusal.
pub(crate) fn search_start(workspace: &Path, raw: &str) -> Result<(Option<Held>, PathBuf), String> {
    match open_folder(workspace, raw) {
        Ok(top) => {
            let real = top.real.clone();
            Ok((Some(top), real))
        }
        Err(NotOpened::Refused(why)) => Err(why),
        // Not there, or not a folder: judged and named as a path, and nothing
        // is read.
        Err(NotOpened::Failed(_)) => Ok((None, crate::sandbox::resolve_confined_path(workspace, raw)?)),
    }
}

/// What happens when folders on the way to a file are not there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Missing {
    /// Nothing is made.
    Leave,
    /// The folders are made (`file_write` only).
    MakeFolders,
}

/// Why nothing was opened.
#[derive(Debug)]
pub(crate) enum NotOpened {
    /// TOOL does not open this: the whole sentence to show.
    Refused(String),
    /// The system could not: not found, no permission, and the like.
    Failed(io::Error),
}

/// Carried by the `io::Error` of an open that TOOL refuses: the whole sentence.
#[derive(Debug)]
pub(crate) struct Refusal(pub(crate) String);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

impl NotOpened {
    /// From the error of opening a `Place`.
    pub(crate) fn from_open(e: io::Error) -> Self {
        match e.get_ref().and_then(|inner| inner.downcast_ref::<Refusal>()) {
            Some(refusal) => NotOpened::Refused(refusal.0.clone()),
            None => NotOpened::Failed(e),
        }
    }
}

impl std::fmt::Display for NotOpened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotOpened::Refused(why) => f.write_str(why),
            NotOpened::Failed(e) => e.fmt(f),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    /// What is opened below a held folder is one name, never a path.
    #[test]
    fn only_one_name_is_taken_as_a_name() {
        for not_one in ["", ".", "..", "a/b"] {
            assert!(super::system::one_name(OsStr::new(not_one)).is_err(), "{not_one:?}");
        }
        // A backslash is part of a name except on Windows.
        assert_eq!(super::system::one_name(OsStr::new(r"a\b")).is_err(), cfg!(windows));
        assert!(super::system::one_name(OsStr::new("a.txt")).is_ok());
    }
}

/// A moment in a tool's work at which a test makes a change in the project.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// The project folder was checked, not yet opened.
    Pinned,
    /// A name was looked at, not yet opened.
    Looked,
    /// A folder was opened, nothing in it looked at.
    Entered,
    /// The folder is held, the new file or folder not yet made.
    BeforeMaking,
    /// The folder is held, the file in it about to be opened (Windows).
    #[cfg_attr(unix, allow(dead_code))]
    Opening,
    /// The file is open, nothing checked.
    Opened,
    /// A search listed a name, nothing of it opened.
    Listed,
    /// A search is about to open again a folder it noted.
    Reopening,
    /// All checks are done, nothing emptied or returned.
    Checked,
}

#[cfg(test)]
type Hook = Box<dyn FnMut(Step, &std::path::Path)>;

#[cfg(test)]
thread_local! {
    static HOOK: std::cell::RefCell<Option<Hook>> = const { std::cell::RefCell::new(None) };
}

/// Removes the hook of `at_step` when the test ends.
#[cfg(test)]
pub(crate) struct HookSet;

#[cfg(test)]
impl Drop for HookSet {
    fn drop(&mut self) {
        HOOK.with(|h| h.borrow_mut().take());
    }
}

#[cfg(test)]
thread_local! {
    static FAIL_LISTING: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// On this thread, listings of a folder whose path ends in `folder` stop with
/// an error part way, until the result is dropped.
#[cfg(test)]
pub(crate) fn fail_listing(folder: &str) -> FailedListing {
    FAIL_LISTING.with(|f| *f.borrow_mut() = Some(PathBuf::from(folder)));
    FailedListing
}

#[cfg(test)]
pub(crate) struct FailedListing;

#[cfg(test)]
impl Drop for FailedListing {
    fn drop(&mut self) {
        FAIL_LISTING.with(|f| f.borrow_mut().take());
    }
}

#[cfg(test)]
fn listing_fails(path: &Path) -> Option<io::Error> {
    FAIL_LISTING.with(|f| f.borrow().as_ref().filter(|folder| path.ends_with(folder)).map(|_| io::Error::other("made to fail")))
}

/// Run `run` at every step of the file tools on this thread.
#[cfg(test)]
pub(crate) fn at_step(run: impl FnMut(Step, &std::path::Path) + 'static) -> HookSet {
    HOOK.with(|h| *h.borrow_mut() = Some(Box::new(run)));
    HookSet
}

#[cfg(test)]
pub(crate) fn at(step: Step, path: &std::path::Path) {
    let run = HOOK.with(|h| h.borrow_mut().take());
    if let Some(mut run) = run {
        run(step, path);
        HOOK.with(|h| *h.borrow_mut() = Some(run));
    }
}
