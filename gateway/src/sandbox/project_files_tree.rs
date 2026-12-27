//! A walk of the whole project, one folder at a time, each listed from the
//! folder that is held open.
//!
//! A folder is reached only by its name from the folder that listed it, and
//! what was opened says what it is: links are listed and never gone into. Only
//! the folders from the top to the one being listed are open, and none of them
//! after the walk. Nothing is locked, written or changed.

use std::ffi::OsString;
use std::io;
use std::ops::ControlFlow;
use std::path::Path;

use super::{Child, End, Held, Listed, MAX_DEPTH};

/// One folder of the walk, listed to its end.
pub(crate) struct Level<'a> {
    /// The top's path joined with the listed names.
    pub(crate) path: &'a Path,
    /// The folder, held for the call only.
    pub(crate) held: &'a Held,
    pub(crate) entries: &'a [(OsString, Listed)],
}

/// Why a folder was not listed.
#[derive(Debug)]
pub(crate) enum Not {
    /// Nothing has the name any more.
    Gone,
    /// The system could not open it, or not list it to its end.
    Failed(io::Error),
    /// It has more names than there was room for.
    More,
    /// It lies deeper than the walk holds folders.
    TooDeep,
    /// The name was listed as a folder and is something else.
    Changed,
}

impl Not {
    fn of(e: io::Error) -> Not {
        match e.kind() {
            io::ErrorKind::NotFound => Not::Gone,
            _ => Not::Failed(e),
        }
    }
}

/// What a walk is for.
pub(crate) trait Visit {
    /// How many names the next folder is listed for.
    fn room(&self) -> usize;
    /// Asked before a folder is opened. `false` leaves it alone.
    fn enters(&mut self, _path: &Path) -> bool {
        true
    }
    /// A folder that was opened and listed to its end: the names to go into.
    fn folder(&mut self, level: &Level) -> ControlFlow<(), Vec<OsString>>;
    fn not_listed(&mut self, path: &Path, why: Not) -> ControlFlow<()>;
}

/// Walk `top` and what is below it. A folder is visited first, then the names
/// it returned, the last one first, each with everything below it.
pub(crate) fn walk_tree(top: Held, top_path: &Path, visit: &mut dyn Visit) {
    if visit.enters(top_path) {
        let _ = level(&top, top_path, 0, visit);
    }
}

/// `held` is `below` folders under the top.
fn level(held: &Held, path: &Path, below: usize, visit: &mut dyn Visit) -> ControlFlow<()> {
    let (entries, end) = match held.list_kinds(visit.room()) {
        Ok(listed) => listed,
        Err(e) => return visit.not_listed(path, Not::of(e)),
    };
    match end {
        End::Whole => {}
        End::More => return visit.not_listed(path, Not::More),
        End::Failed(e) => return visit.not_listed(path, Not::of(e)),
    }
    #[cfg(test)]
    super::at(super::Step::Entered, path);
    let into = visit.folder(&Level { path, held, entries: &entries })?;
    drop(entries);
    for name in into.into_iter().rev() {
        let next = path.join(&name);
        if !visit.enters(&next) {
            continue;
        }
        if below == MAX_DEPTH {
            visit.not_listed(&next, Not::TooDeep)?;
            continue;
        }
        // The folder is closed again before the next name.
        match held.child(&name) {
            Ok(Child::Folder(inner)) => level(&inner, &next, below + 1, visit)?,
            Ok(Child::File(_) | Child::Link | Child::Other) => visit.not_listed(&next, Not::Changed)?,
            Err(e) => visit.not_listed(&next, Not::of(e))?,
        }
    }
    ControlFlow::Continue(())
}

#[cfg(test)]
#[path = "project_files_tree_tests.rs"]
mod tests;
