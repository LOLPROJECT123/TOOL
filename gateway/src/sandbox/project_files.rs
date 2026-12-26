//! How the file tools reach a file of the project.
//!
//! A file is reached one name at a time from the project folder, which is held
//! open. Links are read as text and followed by TOOL. What was opened is
//! checked before anything is read from it or changed. A folder on the way may
//! be renamed while a tool works (where the system allows it); the tool keeps
//! to the folders it opened.
//!
//! Linux and macOS: `project_files_unix.rs`. Windows:
//! `project_files_windows.rs`.

use std::io;

#[cfg(unix)]
#[path = "project_files_unix.rs"]
mod system;
#[cfg(windows)]
#[path = "project_files_windows.rs"]
mod system;
#[cfg(windows)]
pub(crate) use system::{final_path, make_folder};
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
