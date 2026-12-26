//! How the file tools reach a file of the project.
//!
//! Linux and macOS (`project_files_unix.rs`): a file is reached one name at a
//! time from the project folder, which is held open. Links are read as text
//! and followed by TOOL. What was opened is checked before anything is read
//! from it or changed. A folder on the way may be renamed while a tool works;
//! the tool keeps to the folders it opened.
//!
//! Windows: the path is resolved (`resolve_confined_path`) and then opened by
//! name.

#[cfg(windows)]
use std::fs::File;
use std::io;
#[cfg(windows)]
use std::path::PathBuf;

#[cfg(unix)]
#[path = "project_files_unix.rs"]
mod system;
#[cfg(unix)]
pub(crate) use system::{open_to_read, place, place_again, Place};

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
#[cfg_attr(windows, allow(dead_code))]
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

/// Where a file is or will be. `real` is its path with links followed.
#[cfg(windows)]
pub(crate) struct Place {
    pub(crate) real: PathBuf,
}

/// Windows: the place of `raw`, after `before_making` has agreed to it.
#[cfg(windows)]
pub(crate) fn place(
    workspace: &std::path::Path,
    raw: &str,
    missing: Missing,
    before_making: &dyn Fn(&std::path::Path) -> Result<(), String>,
) -> Result<Place, NotOpened> {
    let real = super::resolve_confined_path(workspace, raw).map_err(NotOpened::Refused)?;
    before_making(&real).map_err(NotOpened::Refused)?;
    if missing == Missing::MakeFolders {
        if let Some(parent) = real.parent() {
            // A folder that could not be made shows when the file is opened.
            let _ = std::fs::create_dir_all(parent);
        }
    }
    Ok(Place { real })
}

/// Windows: the place worked out before is used again.
#[cfg(windows)]
pub(crate) fn place_again(
    first: Place,
    _workspace: &std::path::Path,
    _raw: &str,
    _before_making: &dyn Fn(&std::path::Path) -> Result<(), String>,
) -> Result<Place, NotOpened> {
    Ok(first)
}

/// Windows: the file at `raw`, open for reading, and its path.
#[cfg(windows)]
pub(crate) fn open_to_read(workspace: &std::path::Path, raw: &str) -> Result<(File, PathBuf), NotOpened> {
    let real = super::resolve_confined_path(workspace, raw).map_err(NotOpened::Refused)?;
    let file = File::open(&real).map_err(NotOpened::Failed)?;
    Ok((file, real))
}

#[cfg(windows)]
impl Place {
    fn options(read: bool, write: bool) -> std::fs::OpenOptions {
        let mut options = std::fs::OpenOptions::new();
        options.read(read).write(write).truncate(false);
        options
    }

    /// The file that is there, never emptied by opening it.
    pub(crate) fn open_existing(&self, read: bool, write: bool) -> io::Result<File> {
        Self::options(read, write).open(&self.real)
    }

    /// A new file for writing; fails when the name is taken.
    pub(crate) fn create_new(&self, read: bool) -> io::Result<File> {
        Self::options(read, true).create_new(true).open(&self.real)
    }

    /// The file for writing, made when it is not there.
    pub(crate) fn open_or_create(&self, read: bool) -> io::Result<File> {
        Self::options(read, true).create(true).open(&self.real)
    }

    /// The file, open for reading.
    pub(crate) fn reader(&self) -> io::Result<File> {
        File::open(&self.real)
    }
}

/// A moment in a tool's work at which a test makes a change in the project.
#[cfg(test)]
#[cfg_attr(windows, allow(dead_code))]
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
    /// The file is open, nothing checked.
    Opened,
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
#[cfg_attr(windows, allow(dead_code))]
pub(crate) struct HookSet;

#[cfg(test)]
impl Drop for HookSet {
    fn drop(&mut self) {
        HOOK.with(|h| h.borrow_mut().take());
    }
}

/// Run `run` at every step of the file tools on this thread.
#[cfg(test)]
#[cfg_attr(windows, allow(dead_code))]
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
