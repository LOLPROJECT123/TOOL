//! An agent's `file_write` replaces only what that agent read, and its
//! `file_edit` is refused when the file changed since it was read.
//!
//! For each file an agent reads, this keeps the SHA-256 of the bytes it was
//! shown, under its chat and its server-derived name. A write over an existing
//! file needs a record that still matches the file, so the agent is refused
//! when it has not read the file, or the file changed since, whoever changed
//! it. An edit needs no record, but one that no longer matches refuses it. The
//! owner, Code Mode and spec changes are never refused here. Commands in the
//! sandbox and other programs are not held back.
//!
//! An agent is also refused on a file another agent claimed
//! (`crate::agents::file_claims`), at the same places.
//!
//! The records are in memory only: after a restart an earlier read is not
//! known, and no hash of a file is stored in the database. The check is made
//! before the owner is asked (`before_asking`) and again at the write
//! (`may_replace`, `stale_edit`), under the one-writer-at-a-time turn of
//! `git_guard::turn`. Anything that later copies files into a workspace (for
//! example applying an agent's worktree) must take the same turn.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

use super::git_guard::{self, Over};
use super::project_files::{self, Missing, NotOpened};
use super::{redact_persisted, split_file_write, EditCommand, ToolExecRequest};
use crate::db::Database;

/// The status of a refusal over another agent's claim.
pub(super) const CLAIMED: &str = "blocked_file_claimed";
const NOT_CLAIMABLE: &str = "Only a file inside the project that the file tools may write can be claimed.";

/// Records kept for one agent; the oldest is forgotten and the file is read again.
pub const MAX_PER_AGENT: usize = 256;
/// Records kept for all agents together.
pub const MAX_ALL: usize = 8192;

/// (chat, agent, file)
type Key = (String, String, String);

#[derive(Default)]
struct Seen {
    /// (when it was noted, hash)
    records: HashMap<Key, (u64, String)>,
    noted: u64,
}

static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Default::default);

fn seen() -> MutexGuard<'static, Seen> {
    SEEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The server names every agent request `agent:<id>` (see `crate::principal`).
pub(super) fn is_agent(req: &ToolExecRequest) -> bool {
    req.actor.starts_with("agent:")
}

/// One name for one file. `resolved` is the real path the file was reached by
/// (`project_files`), with `..` and links settled. Windows also reads a stream suffix and trailing
/// dots and spaces as the same file, and Windows and macOS ignore letter case.
pub(crate) fn file_key(resolved: &Path) -> String {
    let mut plain = PathBuf::new();
    for part in resolved.components() {
        match part {
            Component::Normal(name) if cfg!(windows) => {
                let name = name.to_string_lossy();
                plain.push(name.split(':').next().unwrap_or("").trim_end_matches(['.', ' ']));
            }
            other => plain.push(other.as_os_str()),
        }
    }
    let key = plain.to_string_lossy().into_owned();
    if cfg!(any(windows, target_os = "macos")) {
        key.to_lowercase()
    } else {
        key
    }
}

fn key(req: &ToolExecRequest, resolved: &Path) -> Key {
    (req.session_id.clone(), req.actor.clone(), file_key(resolved))
}

fn hash(bytes: &[u8]) -> Option<String> {
    git_guard::hash_of(bytes).ok()
}

fn record(req: &ToolExecRequest, resolved: &Path) -> Option<String> {
    seen().records.get(&key(req, resolved)).map(|(_, hash)| hash.clone())
}

/// The agent was shown, or wrote, all of `bytes` as this file.
pub(super) fn note(req: &ToolExecRequest, resolved: &Path, bytes: &[u8]) {
    if !is_agent(req) {
        return;
    }
    let Some(hash) = hash(bytes) else { return };
    let key = key(req, resolved);
    let mut seen = seen();
    if !seen.records.contains_key(&key) {
        let of_agent = |k: &Key| k.0 == key.0 && k.1 == key.1;
        if seen.records.keys().filter(|k| of_agent(k)).count() >= MAX_PER_AGENT {
            forget_oldest(&mut seen, of_agent);
        }
        if seen.records.len() >= MAX_ALL {
            forget_oldest(&mut seen, |_| true);
        }
    }
    seen.noted += 1;
    let now = seen.noted;
    seen.records.insert(key, (now, hash));
}

fn forget_oldest(seen: &mut Seen, among: impl Fn(&Key) -> bool) {
    let oldest = seen.records.iter().filter(|(k, _)| among(k)).min_by_key(|(_, (when, _))| *when).map(|(k, _)| k.clone());
    if let Some(k) = oldest {
        seen.records.remove(&k);
    }
}

/// After an edit: an agent that had read `old` has now read `new`. An edit is
/// not a full read, so any other record is left as it is.
pub(super) fn note_edit(req: &ToolExecRequest, resolved: &Path, old: &[u8], new: &[u8]) {
    if is_agent(req) && record(req, resolved).is_some_and(|seen| Some(seen) == hash(old)) {
        note(req, resolved, new);
    }
}

/// What this request's `file_write` may replace.
pub(super) fn may_replace(req: &ToolExecRequest, resolved: &Path) -> Over {
    if !is_agent(req) {
        return Over::Any;
    }
    record(req, resolved).map_or(Over::OnlyNew, Over::Only)
}

pub(super) fn not_read(name: &str) -> String {
    format!(
        "{} already exists and TOOL has no record that you read it. Read it with the read tool, then write. Nothing was changed.",
        redact_persisted(name)
    )
}

pub(super) fn changed(name: &str) -> String {
    format!("{} changed since you read it. Read it again, then try again. Nothing was changed.", redact_persisted(name))
}

/// Why an edit worked out from `from` is refused: the caller read this file and
/// that is not what it read. A file it has no record of is not refused.
pub(super) fn stale_edit(req: &ToolExecRequest, resolved: &Path, from: &[u8]) -> Option<String> {
    let seen = record(req, resolved)?;
    let name = resolved.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    (Some(seen) != hash(from)).then(|| changed(&name))
}

/// Why an agent may not write `resolved`: another agent claimed it.
pub(super) fn claimed(db: &Database, req: &ToolExecRequest, resolved: &Path) -> Option<String> {
    if !is_agent(req) {
        return None;
    }
    crate::agents::file_claims::refusal(db, &req.session_id, &req.actor, &file_key(resolved))
}

/// The one file `raw` names in `workspace`, reached as a write reaches it:
/// `(file_key, path inside the project)`. The file need not exist. What the
/// file tools do not write, and folders, are refused.
pub(crate) fn claimable(workspace: &Path, raw: &str) -> Result<(String, String), String> {
    let refused = || NOT_CLAIMABLE.to_string();
    if git_guard::names_git_data(raw) {
        return Err(git_guard::REFUSAL.into());
    }
    if raw.ends_with(['/', '\\']) {
        return Err(refused());
    }
    // Where a missing folder leads is only told to this question.
    let led = RefCell::new(None);
    let allowed = |real: &Path| -> Result<(), String> {
        git_guard::check_write(raw, real)?;
        *led.borrow_mut() = Some(real.to_path_buf());
        Ok(())
    };
    let real = match project_files::place(workspace, raw, Missing::Leave, &allowed) {
        Ok(place) => place.real,
        Err(NotOpened::Failed(e)) if e.kind() == std::io::ErrorKind::NotFound => led.take().ok_or_else(refused)?,
        Err(_) => return Err(refused()),
    };
    if real.is_dir() {
        return Err(refused());
    }
    let root = project_files::open_folder(workspace, ".").map_err(|_| refused())?;
    let inside = real.strip_prefix(&root.real).map_err(|_| refused())?;
    let shown: Vec<_> = inside.components().map(|c| c.as_os_str().to_string_lossy()).collect();
    Ok((file_key(&real), shown.join("/")))
}

/// An agent's `file_write` or `file_edit` that would be refused at the write,
/// seen before the owner is asked and before an approval is used up:
/// `(status, reason)`. A path that cannot be resolved or read is left to the
/// write to answer.
pub(super) fn before_asking(db: &Database, workspace: &Path, req: &ToolExecRequest) -> Option<(&'static str, String)> {
    if !is_agent(req) {
        return None;
    }
    let edited;
    let (raw_path, needs_read) = match req.tool_name.as_str() {
        "file_write" => (split_file_write(&req.command).0, true),
        "file_edit" => {
            edited = serde_json::from_str::<EditCommand>(&req.command).ok()?.path;
            (edited.as_str(), false)
        }
        _ => return None,
    };
    if git_guard::names_git_data(raw_path) {
        return None;
    }
    let held = Cell::new(None);
    let allowed = |real: &Path| -> Result<(), String> {
        git_guard::check_write(raw_path, real)?;
        match claimed(db, req, real) {
            Some(why) => {
                held.set(Some(why.clone()));
                Err(why)
            }
            None => Ok(()),
        }
    };
    let placed = project_files::place(workspace, raw_path, Missing::Leave, &allowed);
    // Also for a file, or a folder on the way, that is not there yet.
    if let Some(why) = held.take() {
        return Some((CLAIMED, why));
    }
    let target = placed.ok()?;
    let now = git_guard::hash_now(&target).ok()??;
    let name = target.real.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    match record(req, &target.real) {
        None if needs_read => Some(("blocked_not_read", not_read(&name))),
        Some(seen) if seen != now => Some(("blocked_file_changed", changed(&name))),
        None | Some(_) => None,
    }
}

#[cfg(test)]
#[path = "tests/seen_files.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/claims.rs"]
mod claim_tests;
