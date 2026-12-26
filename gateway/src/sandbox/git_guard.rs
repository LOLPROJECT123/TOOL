//! TOOL's file tools work on a repository's files; its git settings and
//! hooks are changed from a normal terminal.
//!
//! Every file-tool write is judged by `check_write` on the real path it goes
//! to (`project_files`, or `resolve_for_write` for a caller that works with a
//! path) and writes the path that was checked. A path is refused when:
//! - a name in it, as written or as resolved, is one git reads as `.git`;
//! - it lies in a folder that is, or would be once written, a git folder
//!   under another name (`HEAD` with `objects` and `refs`, or `HEAD` with
//!   `commondir`), or in the folder that a `.git` file above it points to, or
//!   that folder's `commondir`;
//! - this cannot be decided.
//!
//! `write_file` also leaves an existing file with more than one name (hard
//! link) unchanged, and one that would gain a hidden value's placeholder
//! (`hidden_values`).
//!
//! Every write takes a `Turn`, so one file-tool write runs at a time, and
//! `write_file` can be told to replace only what an agent read (`seen_files`).
//! On Linux and macOS only an ordinary file is written.
//!
//! Reading is not affected.

use std::ffi::OsStr;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use super::project_files::{NotOpened, Place};

pub const REFUSAL: &str = "TOOL keeps a repository's git settings and hooks read-only for its file tools, so this change was not saved. Run it in a normal terminal.";
pub const LINKED_REFUSAL: &str = "This file is linked under more than one name, so TOOL's file tools don't change it in place. Edit it in a normal terminal, or make a copy first.";

/// A `.git` or `commondir` file holds one path.
const MAX_POINTER_BYTES: u64 = 16 * 1024;

/// `resolve_confined_path` for a path that is about to be written.
pub fn resolve_for_write(workspace: &Path, raw: &str) -> Result<PathBuf, String> {
    // Names first: this needs no filesystem call, so the answer is the same
    // whether or not the path can be resolved.
    if has_git_name(unquoted(raw)) {
        return Err(REFUSAL.into());
    }
    let resolved = super::resolve_confined_path(workspace, raw)?;
    check_write(raw, &resolved)?;
    Ok(resolved)
}

/// The one decision: may a file tool write here? `as_written` is the path the
/// request gave; `resolved` has its links followed (for the nearest existing
/// parent) and is the path the caller then writes.
pub fn check_write(as_written: &str, resolved: &Path) -> Result<(), String> {
    let names = has_git_name(unquoted(as_written))
        || resolved.components().any(|c| match c {
            Component::Normal(n) => has_git_name(&n.to_string_lossy()),
            _ => false,
        });
    if names || !matches!(in_git_folder(resolved), Ok(false)) {
        return Err(REFUSAL.into());
    }
    Ok(())
}

/// Held from a check of a file to the end of its write, so one file-tool write
/// runs at a time in this gateway. The guard cannot cross an `.await` in a
/// request handler, and a writer that panicked does not stop later ones.
pub struct Turn {
    _held: MutexGuard<'static, ()>,
}

/// Wait for this writer's turn. Take the turn before the database, never after.
pub fn turn() -> Turn {
    static TURN: Mutex<()> = Mutex::new(());
    Turn { _held: TURN.lock().unwrap_or_else(|e| e.into_inner()) }
}

/// What `write_file` may replace.
pub enum Over {
    /// Whatever is there.
    Any,
    /// Nothing: the file must not exist yet.
    OnlyNew,
    /// A file whose bytes have this SHA-256, or nothing.
    Only(String),
}

/// Write `bytes` to the file at `place`, creating it if it is missing and
/// `over` allows what is there. An existing file is changed only when it has
/// one name: the count is read from the handle that is then written, and so is
/// what `over` and `hidden_values` compare with.
pub(crate) fn write_file(_turn: &Turn, place: &Place, bytes: &[u8], over: &Over) -> Result<(), NotWritten> {
    write_over(At::Place(place), bytes, over, None, super::hidden_values::must_read(bytes), &[])
}

/// SHA-256 of everything `from` still holds, read in pieces.
pub(super) fn hash_of(mut from: impl Read) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut piece = [0u8; 8 * 1024];
    loop {
        match from.read(&mut piece) {
            Ok(0) => break,
            Ok(n) => hash.update(&piece[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The hash of the file at `place` now; `None` when there is none.
pub(super) fn hash_now(place: &Place) -> io::Result<Option<String>> {
    match place.open_existing(true, false) {
        Ok(file) => hash_of(file).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Open `path` without waiting for the other end of a named pipe, and hand back
/// only an ordinary file.
fn open_plain(options: &mut std::fs::OpenOptions, path: &Path) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "This is not an ordinary file."));
    }
    Ok(file)
}

/// Whether `text` holds a placeholder for a hidden value.
pub fn holds_placeholder(text: &str) -> bool {
    super::hidden_values::must_read(text.as_bytes())
}

/// `write_file` for an edit: `bytes` was worked out from the text `from`, which
/// the file must still hold. `typed_mark` says whether the text typed for it
/// holds a placeholder, and `carried` where `bytes` holds hidden text copied
/// from the old file.
pub(crate) fn write_edit_at(
    _turn: &Turn,
    place: &Place,
    bytes: &[u8],
    from: &str,
    typed_mark: bool,
    carried: &[(usize, usize)],
) -> Result<(), NotWritten> {
    write_over(At::Place(place), bytes, &Over::Any, Some(from), typed_mark, carried)
}

/// `write_edit_at` for a caller that takes a path that was already resolved.
pub fn write_edit(
    _turn: &Turn,
    path: &Path,
    bytes: &[u8],
    from: &str,
    typed_mark: bool,
    carried: &[(usize, usize)],
) -> Result<(), NotWritten> {
    write_over(At::Path(path), bytes, &Over::Any, Some(from), typed_mark, carried)
}

/// The file a write goes to.
#[derive(Clone, Copy)]
enum At<'a> {
    Path(&'a Path),
    Place(&'a Place),
}

impl At<'_> {
    fn real(&self) -> &Path {
        match self {
            At::Path(path) => path,
            At::Place(place) => &place.real,
        }
    }

    fn by_path(read: bool) -> std::fs::OpenOptions {
        let mut options = std::fs::OpenOptions::new();
        options.read(read).write(true).truncate(false);
        options
    }

    /// The file that is there, for writing.
    fn existing(&self, read: bool) -> io::Result<std::fs::File> {
        match self {
            At::Path(path) => open_plain(&mut Self::by_path(read), path),
            At::Place(place) => place.open_existing(read, true),
        }
    }

    /// A new file; fails when the name is taken.
    fn new_file(&self, read: bool) -> io::Result<std::fs::File> {
        match self {
            At::Path(path) => open_plain(Self::by_path(read).create_new(true), path),
            At::Place(place) => place.create_new(read),
        }
    }

    /// The file that is there, or a new one.
    fn existing_or_new(&self, read: bool) -> io::Result<std::fs::File> {
        match self {
            At::Path(path) => open_plain(Self::by_path(read).create(true), path),
            At::Place(place) => place.open_or_create(read),
        }
    }
}

fn write_over(
    at: At<'_>,
    bytes: &[u8],
    over: &Over,
    from: Option<&str>,
    typed_mark: bool,
    carried: &[(usize, usize)],
) -> Result<(), NotWritten> {
    let name = at.real().file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let compares = matches!(over, Over::Only(_));
    let read = from.is_some() || typed_mark || compares;
    let opened = match over {
        Over::Any if from.is_none() => at.existing_or_new(read),
        Over::Any | Over::Only(_) => at.existing(read),
        Over::OnlyNew => at.new_file(read),
    };
    // `made`: this call created the file, so there is nothing in it to compare.
    let (mut file, made) = match opened {
        Ok(file) => (file, false),
        // The file that was read is gone, so there is nothing to lose.
        Err(e) if e.kind() == io::ErrorKind::NotFound && compares => {
            let file = at.new_file(read).map_err(|e| match e.kind() {
                io::ErrorKind::AlreadyExists => NotWritten::Changed(name.clone()),
                _ => NotWritten::from_open(e),
            })?;
            (file, true)
        }
        Err(e) => {
            return Err(match e.kind() {
                io::ErrorKind::NotFound if from.is_some() => NotWritten::Changed(name),
                io::ErrorKind::AlreadyExists if matches!(over, Over::OnlyNew) => NotWritten::Unread(name),
                _ => NotWritten::from_open(e),
            })
        }
    };
    if let Over::Only(seen) = over {
        if !made {
            if hash_of(&mut file).map_err(NotWritten::Io)? != *seen {
                return Err(NotWritten::Changed(name));
            }
            file.seek(SeekFrom::Start(0)).map_err(NotWritten::Io)?;
        }
    }
    // Not being able to read the count is a refusal too.
    if !matches!(link_count(&file), Ok(0 | 1)) {
        return Err(NotWritten::Linked);
    }
    if let Some(refused) = super::hidden_values::may_replace(&mut file, &name, bytes, from, typed_mark, carried).map_err(NotWritten::Io)? {
        return Err(refused);
    }
    #[cfg(test)]
    super::project_files::at(super::project_files::Step::Checked, at.real());
    #[cfg(test)]
    pause::here(at.real());
    file.set_len(0).and_then(|_| file.write_all(bytes)).map_err(NotWritten::Io)
}

/// Holds a writer between its compare and its write, for the tests of two
/// writers at once. Only paths a test asked for are held.
#[cfg(test)]
pub(super) mod pause {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

    static ARRIVED: Mutex<Option<HashMap<PathBuf, usize>>> = Mutex::new(None);
    static ANOTHER: Condvar = Condvar::new();

    pub fn watch(path: &Path) {
        ARRIVED.lock().unwrap().get_or_insert_with(HashMap::new).insert(path.to_path_buf(), 0);
    }

    /// Waits until a second writer of `path` is here too, or two seconds.
    pub fn here(path: &Path) {
        let mut arrived = ARRIVED.lock().unwrap();
        match arrived.as_mut().and_then(|a| a.get_mut(path)) {
            Some(n) => *n += 1,
            None => return,
        }
        ANOTHER.notify_all();
        let alone = |a: &mut Option<HashMap<PathBuf, usize>>| a.as_ref().and_then(|a| a.get(path)).is_some_and(|n| *n < 2);
        drop(ANOTHER.wait_timeout_while(arrived, Duration::from_secs(2), alone).unwrap());
    }
}

/// Why `write_file` did not write.
#[derive(Debug)]
pub enum NotWritten {
    Linked,
    /// The file's name.
    HiddenValue(String),
    WouldShow,
    /// The file's name.
    Changed(String),
    /// The file's name.
    Unread(String),
    /// The whole sentence of a path TOOL does not open.
    Refused(String),
    Io(io::Error),
}

impl NotWritten {
    /// From the error of opening the file to be written.
    fn from_open(e: io::Error) -> Self {
        match NotOpened::from_open(e) {
            NotOpened::Refused(why) => NotWritten::Refused(why),
            NotOpened::Failed(e) => NotWritten::Io(e),
        }
    }
}

impl std::fmt::Display for NotWritten {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotWritten::Linked => f.write_str(LINKED_REFUSAL),
            NotWritten::HiddenValue(name) => f.write_str(&super::hidden_values::refusal(name)),
            NotWritten::WouldShow => f.write_str(super::hidden_values::WOULD_SHOW),
            NotWritten::Changed(name) => write!(f, "{name} changed while it was being edited. Read it again."),
            NotWritten::Unread(name) => f.write_str(&super::seen_files::not_read(name)),
            NotWritten::Refused(why) => f.write_str(why),
            NotWritten::Io(e) => e.fmt(f),
        }
    }
}

#[cfg(unix)]
fn link_count(file: &std::fs::File) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink())
}

#[cfg(windows)]
fn link_count(file: &std::fs::File) -> io::Result<u64> {
    use std::os::windows::io::AsRawHandle;
    /// `FILE_STANDARD_INFO`.
    #[repr(C)]
    #[derive(Default)]
    struct StandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        number_of_links: u32,
        delete_pending: u8,
        directory: u8,
    }
    const FILE_STANDARD_INFO_CLASS: i32 = 1;
    extern "system" {
        fn GetFileInformationByHandleEx(h: *mut std::ffi::c_void, class: i32, info: *mut std::ffi::c_void, size: u32) -> i32;
    }
    let mut info = StandardInfo::default();
    let size = std::mem::size_of::<StandardInfo>() as u32;
    // SAFETY: the handle is open and `info` is a writable buffer of `size` bytes.
    let ok = unsafe {
        GetFileInformationByHandleEx(file.as_raw_handle(), FILE_STANDARD_INFO_CLASS, (&mut info as *mut StandardInfo).cast(), size)
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.number_of_links.into())
}

/// The same trimming `resolve_confined_path` applies.
fn unquoted(raw: &str) -> &str {
    raw.trim().trim_matches('"').trim_matches('\'')
}

/// Whether a path as a request wrote it names git data, told by its text.
pub(super) fn names_git_data(raw: &str) -> bool {
    has_git_name(unquoted(raw))
}

fn has_git_name(path: &str) -> bool {
    path.split(['/', '\\']).any(is_git_name)
}

/// git's `is_ntfs_dotgit` and `is_hfs_dotgit`, applied on every system: any
/// case, the short name `git~1`, trailing dots and spaces, a stream suffix,
/// and the characters HFS+ ignores.
pub(crate) fn is_git_name(part: &str) -> bool {
    let shown: String = part.chars().filter(|c| !hfs_ignored(*c)).collect();
    let name = shown.split(':').next().unwrap_or("").trim_end_matches(['.', ' ']);
    name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case("git~1")
}

fn hfs_ignored(c: char) -> bool {
    matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}')
}

/// True when a folder above `target` would be a git folder once `target` is
/// written, or a `.git` file in one of those folders points to a place that
/// holds `target`.
fn in_git_folder(target: &Path) -> io::Result<bool> {
    // The entry of `dir` that leads to `target`; writing makes it exist.
    let mut next = target;
    for dir in target.ancestors().skip(1) {
        let adds = next.file_name();
        next = dir;
        if is_git_folder(dir, adds)? {
            return Ok(true);
        }
        let dot_git = dir.join(".git");
        let Some(meta) = found(std::fs::symlink_metadata(&dot_git))? else { continue };
        // A link named `.git` must lead somewhere for this to be decided, and
        // one that names a network or device place is not looked through.
        if !meta.is_dir() && super::git_map::link_leads_away(&dot_git) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let meta = if meta.is_dir() { meta } else { std::fs::metadata(&dot_git)? };
        if meta.is_dir() {
            continue;
        }
        let text = read_pointer(&dot_git)?;
        let named = text.strip_prefix("gitdir:").ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
        let git_dir = pointed_to(dir, named)?;
        if is_within(target, &git_dir) {
            return Ok(true);
        }
        let commondir = git_dir.join("commondir");
        if found(std::fs::symlink_metadata(&commondir))?.is_some()
            && is_within(target, &pointed_to(&git_dir, &read_pointer(&commondir)?)?)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `dir` is a git folder once it also holds `adds`, the entry the
/// write goes through. Each of the names counts whatever kind of entry it is;
/// a `HEAD` that is neither a file, a folder nor a link is not decided.
fn is_git_folder(dir: &Path, adds: Option<&OsStr>) -> io::Result<bool> {
    // As the filesystem will name it: without a stream suffix or trailing
    // dots and spaces, in any case.
    let adds = adds.map(|n| n.to_string_lossy());
    let adds = adds.as_deref().map(|n| n.split(':').next().unwrap_or("").trim_end_matches(['.', ' ']));
    let added = |name: &str| adds.is_some_and(|a| a.eq_ignore_ascii_case(name));
    let has = |name: &str| Ok::<_, io::Error>(added(name) || found(std::fs::symlink_metadata(dir.join(name)))?.is_some());
    if let Some(head) = found(std::fs::symlink_metadata(dir.join("HEAD")))? {
        let kind = head.file_type();
        if !(kind.is_file() || kind.is_dir() || kind.is_symlink()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    if !has("HEAD")? {
        return Ok(false);
    }
    if has("commondir")? {
        return Ok(true);
    }
    Ok(has("objects")? && has("refs")?)
}

/// `None` when nothing is there; any other failure stays an error.
fn found<T>(r: io::Result<T>) -> io::Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(e),
    }
}

fn read_pointer(file: &Path) -> io::Result<String> {
    // Looked at before it is opened: opening a named pipe would wait for a writer.
    if !std::fs::metadata(file)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut text = String::new();
    std::fs::File::open(file)?.take(MAX_POINTER_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_POINTER_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(text)
}

/// The folder a pointer file names, relative to `base`, links followed for
/// the part that exists.
pub(super) fn pointed_to(base: &Path, named: &str) -> io::Result<PathBuf> {
    let named = named.trim();
    // A network path is never contacted.
    if named.is_empty() || super::is_unc_like(named) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let joined = base.join(named);
    // A link's own text is judged before the link is looked through.
    if super::git_map::link_leads_away(&joined) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if let Some(real) = found(std::fs::canonicalize(&joined))? {
        return Ok(real);
    }
    let mut plain = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                plain.pop();
            }
            other => plain.push(other.as_os_str()),
        }
    }
    let mut missing = Vec::new();
    let mut existing = plain.as_path();
    loop {
        if let Some(mut real) = found(std::fs::canonicalize(existing))? {
            real.extend(missing.iter().rev());
            return Ok(real);
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                existing = parent;
            }
            _ => return Ok(plain.clone()),
        }
    }
}

/// `path` is `dir` or below it, ignoring ASCII case.
fn is_within(path: &Path, dir: &Path) -> bool {
    let mut parts = path.components();
    dir.components()
        .all(|d| parts.next().is_some_and(|p| p.as_os_str().eq_ignore_ascii_case(d.as_os_str())))
}

#[cfg(test)]
#[path = "tests/git_guard.rs"]
mod tests;
