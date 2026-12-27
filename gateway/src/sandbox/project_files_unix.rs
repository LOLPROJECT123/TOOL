//! Linux, macOS and other unix systems: every step opens one name inside a
//! folder that is already open, without letting the system follow a link.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use super::{Child, End, Identity, Listed, Listing, Missing, NotOpened, Refusal, Seen, MAX_DEPTH};
#[cfg(test)]
use super::{at, Step};
use crate::sandbox::{dir_id_of, is_unc_like, pin_dir_with_id, refused_folder, whole_line_or, NOT_THE_SAME_FOLDER};

/// Links followed for one request.
const MAX_LINKS: u32 = 40;
/// How often one name is looked at again when it changes while it is opened.
const MAX_TRIES: u32 = 3;

/// Where a file is or will be: its folder, held open, and its name there.
/// `real` is its path with links followed.
pub(crate) struct Place {
    pub(crate) real: PathBuf,
    folder: File,
    /// One name, or `.` when the request names the held folder itself.
    name: OsString,
    /// The path as asked, for a refusal.
    asked: String,
    /// How far below the project folder `folder` is.
    depth: usize,
}

/// A folder of the project, held open to be listed.
pub(crate) struct Held {
    folder: File,
    /// Its path with links followed.
    pub(crate) real: PathBuf,
    /// How far below the project folder it is.
    pub(super) depth: usize,
}

/// A folder on the way, held open.
struct Level {
    folder: File,
    real: PathBuf,
}

/// What is still to be walked.
enum Part {
    /// A name; `true` when it comes from the text of a link.
    Name(OsString, bool),
    /// `..` in the text of a link.
    Up,
}

enum Kind {
    Folder,
    File,
    Link,
    Other,
}

/// The place of `raw` in `workspace`, for a tool that may write.
/// `before_making` is asked about the real path of every place that is handed
/// back. Folders are made only when `missing` says so, and only after it agreed
/// to the path they lead to; it is also asked before "not found" is answered
/// for a missing folder.
pub(crate) fn place(
    workspace: &Path,
    raw: &str,
    missing: Missing,
    before_making: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<Place, NotOpened> {
    walk(workspace, raw, false, missing, before_making)
}

/// `place` once more, for a tool that read first and writes now.
pub(crate) fn place_again(
    _first: Place,
    workspace: &Path,
    raw: &str,
    before_making: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<Place, NotOpened> {
    place(workspace, raw, Missing::Leave, before_making)
}

/// The folder at `raw`, open to be listed.
pub(crate) fn open_folder(workspace: &Path, raw: &str) -> Result<Held, NotOpened> {
    let place = walk(workspace, raw, false, Missing::Leave, &|_| Ok(()))?;
    let depth = place.depth + usize::from(place.name != ".");
    if depth > MAX_DEPTH {
        return Err(NotOpened::Refused(format!(
            "Failed to resolve path '{}': {}",
            place.asked,
            io::Error::from_raw_os_error(libc::ENAMETOOLONG)
        )));
    }
    // A descriptor of its own, also when the folder is the one already held.
    let folder = open_folder_at(&place.folder, &place.name).map_err(NotOpened::Failed)?;
    Ok(Held { folder, real: place.real, depth })
}

/// An ordinary file, open for reading, and its path. Nothing else is returned.
pub(crate) fn open_to_read(workspace: &Path, raw: &str) -> Result<(File, PathBuf), NotOpened> {
    let place = walk(workspace, raw, true, Missing::Leave, &|_| Ok(()))?;
    let file = place.reader().map_err(NotOpened::from_open)?;
    #[cfg(test)]
    at(Step::Checked, &place.real);
    Ok((file, place.real))
}

fn walk(
    workspace: &Path,
    raw: &str,
    reading: bool,
    missing: Missing,
    before_making: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<Place, NotOpened> {
    // The text first, as `resolve_confined_path` judges it.
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        return Err(NotOpened::Refused("Empty path".into()));
    }
    if trimmed.starts_with('~') || is_unc_like(trimmed) {
        return Err(NotOpened::Refused(format!("Path '{}' escapes workspace boundary.", trimmed)));
    }
    let of_workspace = |e: String| NotOpened::Refused(whole_line_or(e, |e| format!("Workspace {}", e)));
    let (canon, pinned) = pin_dir_with_id(workspace).map_err(of_workspace)?;
    let configured = std::path::absolute(workspace).map_err(NotOpened::Failed)?;
    let outside = || {
        NotOpened::Refused(format!(
            "Blocked workspace escape: path '{}' resolves outside workspace '{}'.",
            trimmed,
            canon.display()
        ))
    };
    let unresolved = |errno: i32| {
        NotOpened::Refused(format!("Failed to resolve path '{}': {}", trimmed, io::Error::from_raw_os_error(errno)))
    };

    // The request relative to the project, `.` and `..` settled in the text.
    let candidate = Path::new(trimmed);
    let joined = if candidate.is_absolute() { candidate.to_path_buf() } else { canon.join(candidate) };
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(NotOpened::Refused(format!("Path '{}' traverses above root.", trimmed)));
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let inside = |path: &Path| below(path, &canon).or_else(|| below(path, &configured));
    let request = inside(&normalized).ok_or_else(outside)?;
    let mut todo: VecDeque<Part> = request
        .components()
        .map(|c| Part::Name(c.as_os_str().to_os_string(), false))
        .collect();

    #[cfg(test)]
    at(Step::Pinned, &canon);
    let changed_folder = || of_workspace(refused_folder(&configured, NOT_THE_SAME_FOLDER));
    let root = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NOCTTY)
        .open(&canon)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP | libc::ENOTDIR) => changed_folder(),
            _ => NotOpened::Failed(e),
        })?;
    if dir_id_of(&root).map_err(NotOpened::Failed)? != pinned {
        return Err(changed_folder());
    }

    let mut levels = vec![Level { folder: root, real: canon.clone() }];
    let (mut links, mut tries) = (0, 0);
    while let Some(part) = todo.pop_front() {
        let (name, linked) = match part {
            Part::Up => {
                if levels.len() == 1 {
                    return Err(outside());
                }
                levels.pop();
                continue;
            }
            Part::Name(name, linked) => (name, linked),
        };
        let last = todo.is_empty();
        let Some(here) = levels.last() else { return Err(outside()) };
        let real = here.real.join(&name);
        let seen = look(&here.folder, &name).map_err(NotOpened::Failed)?;
        #[cfg(test)]
        at(Step::Looked, &real);
        // Set when the name is no longer what it was looked at as.
        let mut again = false;
        match seen {
            Some(Kind::Link) => {
                links += 1;
                if links > MAX_LINKS {
                    return Err(unresolved(libc::ELOOP));
                }
                match link_text(&here.folder, &name) {
                    Ok(text) => {
                        let rest = if text.is_absolute() {
                            let rest = inside(&text).ok_or_else(outside)?;
                            levels.truncate(1);
                            rest
                        } else {
                            text
                        };
                        for c in rest.components().rev() {
                            match c {
                                Component::Normal(n) => todo.push_front(Part::Name(n.to_os_string(), true)),
                                Component::ParentDir => todo.push_front(Part::Up),
                                _ => {}
                            }
                        }
                        tries = 0;
                        continue;
                    }
                    Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOENT)) => again = true,
                    Err(e) => return Err(NotOpened::Failed(e)),
                }
            }
            Some(Kind::Folder) if !last && levels.len() > MAX_DEPTH => return Err(unresolved(libc::ENAMETOOLONG)),
            Some(Kind::Folder) if !last => match open_folder_at(&here.folder, &name) {
                Ok(folder) => {
                    #[cfg(test)]
                    at(Step::Entered, &real);
                    levels.push(Level { folder, real });
                    tries = 0;
                    continue;
                }
                Err(e) if has_changed(&e) => again = true,
                Err(e) => return Err(NotOpened::Failed(e)),
            },
            Some(Kind::Folder | Kind::File) if last => {}
            Some(Kind::Other) if last => return Err(NotOpened::Failed(not_ordinary())),
            Some(_) => return Err(NotOpened::Failed(io::Error::from_raw_os_error(libc::ENOTDIR))),
            None if linked => {
                // A link that leads to nothing.
                return Err(match reading {
                    true => NotOpened::Failed(io::Error::from_raw_os_error(libc::ENOENT)),
                    false => unresolved(libc::ENOENT),
                });
            }
            None if last => {}
            None => {
                // A folder on the way is not there, so nothing after it is.
                let mut full = real.clone();
                for part in &todo {
                    if let Part::Name(n, _) = part {
                        full.push(n);
                    }
                }
                before_making(&full).map_err(NotOpened::Refused)?;
                if missing == Missing::Leave {
                    return Err(NotOpened::Failed(io::Error::from_raw_os_error(libc::ENOENT)));
                }
                // The folders held, and those still to be made: none is made
                // when there would be too many.
                if levels.len() - 1 + todo.len() > MAX_DEPTH {
                    return Err(unresolved(libc::ENAMETOOLONG));
                }
                #[cfg(test)]
                at(Step::BeforeMaking, &real);
                match make_folder(&here.folder, &name).and_then(|()| open_folder_at(&here.folder, &name)) {
                    Ok(folder) => {
                        levels.push(Level { folder, real });
                        tries = 0;
                        continue;
                    }
                    Err(e) if has_changed(&e) || e.kind() == io::ErrorKind::AlreadyExists => again = true,
                    Err(e) => return Err(NotOpened::Failed(e)),
                }
            }
        }
        if again {
            tries += 1;
            if tries >= MAX_TRIES {
                return Err(NotOpened::Refused(changed_while_opening(trimmed)));
            }
            todo.push_front(Part::Name(name, linked));
            continue;
        }
        // The last name: a file, a folder, or nothing yet.
        before_making(&real).map_err(NotOpened::Refused)?;
        return match levels.pop() {
            Some(held) => Ok(Place { real, folder: held.folder, name, asked: trimmed.to_string(), depth: levels.len() }),
            None => Err(outside()),
        };
    }
    // The path ends in a folder that is already held.
    let Some(held) = levels.pop() else { return Err(outside()) };
    before_making(&held.real).map_err(NotOpened::Refused)?;
    Ok(Place { real: held.real, folder: held.folder, name: ".".into(), asked: trimmed.to_string(), depth: levels.len() })
}

/// What follows `base` in `path`; macOS ignores letter case.
fn below(path: &Path, base: &Path) -> Option<PathBuf> {
    let mut parts = path.components();
    for wanted in base.components() {
        let part = parts.next()?;
        let same = match cfg!(target_os = "macos") {
            true => part.as_os_str().eq_ignore_ascii_case(wanted.as_os_str()),
            false => part == wanted,
        };
        if !same {
            return None;
        }
    }
    Some(parts.as_path().to_path_buf())
}

fn changed_while_opening(asked: &str) -> String {
    format!("Path '{asked}' changed while TOOL was opening it. Nothing was read or written. Try again.")
}

fn not_ordinary() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "This is not an ordinary file.")
}

/// Whether opening a name failed because it is something else by now.
fn has_changed(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR | libc::ENOENT))
}

fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file name contained an unexpected NUL byte"))
}

/// `openat`, without following a link at `name` and closed on exec.
fn open_at(folder: &File, name: &OsStr, flags: libc::c_int) -> io::Result<File> {
    let name = c_name(name)?;
    let flags = flags | libc::O_NOFOLLOW | libc::O_NOCTTY | libc::O_CLOEXEC;
    loop {
        // SAFETY: `folder` is open and `name` ends in zero. The mode is read
        // only when a file is made.
        let fd = unsafe { libc::openat(folder.as_raw_fd(), name.as_ptr(), flags, 0o666 as libc::c_uint) };
        if fd >= 0 {
            // SAFETY: `fd` is a new descriptor that nothing else owns.
            return Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }));
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

fn open_folder_at(folder: &File, name: &OsStr) -> io::Result<File> {
    open_at(folder, name, libc::O_RDONLY | libc::O_DIRECTORY)
}

/// An open directory stream, closed when dropped.
struct Stream(*mut libc::DIR);

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the stream is open and closed only here.
        unsafe { libc::closedir(self.0) };
    }
}

impl Held {
    /// The names in the folder, without `.` and `..`, in the system's order:
    /// at most `limit` of them, and how the list ended. `Err` when nothing
    /// could be listed.
    pub(crate) fn list(&self, limit: usize) -> io::Result<Listing> {
        let (names, end) = self.each_name(limit, |name, _| Ok(Some(name)))?;
        Ok(Listing::new(names, limit, end))
    }

    /// As `list`, with what each name is. Where the list does not say, the name
    /// is looked at in the folder; one that is not there any more is left out.
    pub(crate) fn list_kinds(&self, limit: usize) -> io::Result<(Vec<(OsString, Listed)>, End)> {
        let (found, end) = self.each_name(limit, |name, d_type| {
            let kind = match by_entry(d_type).filter(|_| !without_kinds_now()) {
                Some(kind) => kind,
                None => match look(&self.folder, &name)? {
                    Some(Kind::Folder) => Listed::Folder,
                    Some(Kind::File) => Listed::File,
                    Some(Kind::Link) => Listed::Link,
                    Some(Kind::Other) => Listed::Other,
                    None => return Ok(None),
                },
            };
            Ok(Some((name, kind)))
        })?;
        Ok(super::at_most(found, limit, end))
    }

    /// The folder's list, without `.` and `..`, in the system's order, each name
    /// made into what `take` says of it and of the type in its entry. It stops
    /// once it has more than `limit`. An error of `take` ends the list.
    fn each_name<T>(&self, limit: usize, mut take: impl FnMut(OsString, u8) -> io::Result<Option<T>>) -> io::Result<(Vec<T>, End)> {
        // A descriptor of its own: a listing moves its place in the folder.
        let again = OwnedFd::from(open_folder_at(&self.folder, OsStr::new("."))?).into_raw_fd();
        // SAFETY: `again` is an open folder that nothing else owns.
        let stream = unsafe { libc::fdopendir(again) };
        if stream.is_null() {
            let e = io::Error::last_os_error();
            // SAFETY: the stream was not made, so `again` is still ours.
            unsafe { libc::close(again) };
            return Err(e);
        }
        let stream = Stream(stream);
        let mut names = Vec::new();
        loop {
            #[cfg(test)]
            if !names.is_empty() {
                if let Some(e) = super::listing_fails(&self.real) {
                    return Ok((names, End::Failed(e)));
                }
            }
            if names.len() > limit {
                return Ok((names, End::Whole));
            }
            // A null answer is the end unless an error was set.
            clear_error();
            // SAFETY: the stream is open and used by this thread only.
            #[cfg(target_os = "linux")]
            let entry = unsafe { libc::readdir64(stream.0) };
            // SAFETY: the stream is open and used by this thread only.
            #[cfg(not(target_os = "linux"))]
            let entry = unsafe { libc::readdir(stream.0) };
            if entry.is_null() {
                let e = io::Error::last_os_error();
                let end = match e.raw_os_error() {
                    Some(0) => End::Whole,
                    _ => End::Failed(e),
                };
                return Ok((names, end));
            }
            // SAFETY: the entry is valid until the next call, and its name ends
            // in zero.
            let name = unsafe { CStr::from_ptr(std::ptr::addr_of!((*entry).d_name).cast()) }.to_bytes();
            if name != b"." && name != b".." {
                #[cfg(not(any(target_os = "solaris", target_os = "illumos")))]
                // SAFETY: the entry is valid until the next call.
                let d_type = unsafe { std::ptr::addr_of!((*entry).d_type).read() };
                #[cfg(any(target_os = "solaris", target_os = "illumos"))]
                let d_type = libc::DT_UNKNOWN;
                match take(OsString::from_vec(name.to_vec()), d_type) {
                    Ok(Some(found)) => names.push(found),
                    Ok(None) => {}
                    Err(e) => return Ok((names, End::Failed(e))),
                }
            }
        }
    }

    /// Which folder this is: its disk, number and, where the system keeps it,
    /// the time it was made. A rename keeps all three.
    pub(crate) fn identity(&self) -> io::Result<Identity> {
        use std::os::unix::fs::MetadataExt;
        let m = self.folder.metadata()?;
        let made = m.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        Ok((m.dev(), m.ino(), made.map_or(0, |d| d.as_nanos())))
    }

    /// Open `name` in the folder, without following a link there and without
    /// waiting for the other end of a pipe. What is neither a file nor a folder
    /// is not opened; what was opened says what it is.
    pub(crate) fn child(&self, name: &OsStr) -> io::Result<Child> {
        let name = one_name(name)?;
        match look(&self.folder, name)? {
            Some(Kind::Folder | Kind::File) => {}
            Some(Kind::Link) => return Ok(Child::Link),
            Some(Kind::Other) => return Ok(Child::Other),
            None => return Err(io::Error::from_raw_os_error(libc::ENOENT)),
        }
        #[cfg(test)]
        at(Step::Looked, &self.real.join(name));
        let file = match open_at(&self.folder, name, libc::O_RDONLY | libc::O_NONBLOCK) {
            Ok(file) => file,
            Err(e) => {
                return match e.raw_os_error() {
                    Some(libc::ELOOP) => Ok(Child::Link),
                    // A socket, or a device with nothing behind it.
                    Some(libc::ENXIO | libc::ENODEV | libc::EOPNOTSUPP) => Ok(Child::Other),
                    _ => Err(e),
                };
            }
        };
        let kind = file.metadata()?.file_type();
        Ok(if kind.is_dir() {
            Child::Folder(Held { folder: file, real: self.real.join(name), depth: self.depth + 1 })
        } else if kind.is_file() {
            Child::File(file)
        } else {
            Child::Other
        })
    }

    /// What `name` is, for one that could not be opened: looked at in the held
    /// folder, without following a link there. Nothing of it is read.
    pub(super) fn look_at(&self, name: &OsStr) -> io::Result<Seen> {
        Ok(match stat_at(&self.folder, one_name(name)?)? {
            Some(stat) => match kind_of(&stat) {
                Kind::Folder => Seen::Folder,
                Kind::File => Seen::File(u64::try_from(stat.st_size).unwrap_or(0)),
                Kind::Link | Kind::Other => Seen::Other,
            },
            None => Seen::Other,
        })
    }
}

/// What the type in an entry of a list says a name is; `None` when it does not
/// say, as on some disks and network folders.
pub(super) fn by_entry(d_type: u8) -> Option<Listed> {
    match d_type {
        libc::DT_UNKNOWN => None,
        libc::DT_DIR => Some(Listed::Folder),
        libc::DT_REG => Some(Listed::File),
        libc::DT_LNK => Some(Listed::Link),
        _ => Some(Listed::Other),
    }
}

#[cfg(test)]
thread_local! {
    static WITHOUT_KINDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// On this thread, lists say nothing of what a name is while `run` runs.
#[cfg(test)]
pub(super) fn without_kinds<T>(run: impl FnOnce() -> T) -> T {
    WITHOUT_KINDS.with(|w| w.set(true));
    let out = run();
    WITHOUT_KINDS.with(|w| w.set(false));
    out
}

fn without_kinds_now() -> bool {
    #[cfg(test)]
    if WITHOUT_KINDS.with(|w| w.get()) {
        return true;
    }
    false
}

/// Set the system's last error to "none".
fn clear_error() {
    #[cfg(target_os = "linux")]
    // SAFETY: the address of this thread's own error number.
    unsafe {
        *libc::__errno_location() = 0
    };
    #[cfg(any(target_os = "android", target_os = "openbsd", target_os = "netbsd"))]
    // SAFETY: as above.
    unsafe {
        *libc::__errno() = 0
    };
    #[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
    // SAFETY: as above.
    unsafe {
        *libc::__error() = 0
    };
}

/// `name`, when it is one name and not a path.
pub(super) fn one_name(name: &OsStr) -> io::Result<&OsStr> {
    match name.as_bytes() {
        b"" | b"." | b".." => Err(io::Error::from_raw_os_error(libc::EINVAL)),
        bytes if bytes.contains(&b'/') => Err(io::Error::from_raw_os_error(libc::EINVAL)),
        _ => Ok(name),
    }
}

fn make_folder(folder: &File, name: &OsStr) -> io::Result<()> {
    let name = c_name(name)?;
    // SAFETY: `folder` is open and `name` ends in zero.
    match unsafe { libc::mkdirat(folder.as_raw_fd(), name.as_ptr(), 0o777) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// What `name` is in `folder`; `None` when nothing has that name.
fn look(folder: &File, name: &OsStr) -> io::Result<Option<Kind>> {
    Ok(stat_at(folder, name)?.map(|stat| kind_of(&stat)))
}

/// `fstatat` of `name` in `folder`, not following a link there.
fn stat_at(folder: &File, name: &OsStr) -> io::Result<Option<libc::stat>> {
    let name = c_name(name)?;
    // SAFETY: `stat` is plain numbers, for which zero is a value.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `folder` is open, `name` ends in zero and `stat` is writable.
    if unsafe { libc::fstatat(folder.as_raw_fd(), name.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        let e = io::Error::last_os_error();
        return match e.kind() {
            io::ErrorKind::NotFound => Ok(None),
            _ => Err(e),
        };
    }
    Ok(Some(stat))
}

fn kind_of(stat: &libc::stat) -> Kind {
    // The width of a mode differs between systems.
    let kind = u32::from(stat.st_mode) & u32::from(libc::S_IFMT);
    if kind == u32::from(libc::S_IFDIR) {
        Kind::Folder
    } else if kind == u32::from(libc::S_IFREG) {
        Kind::File
    } else if kind == u32::from(libc::S_IFLNK) {
        Kind::Link
    } else {
        Kind::Other
    }
}

/// The text of the link `name` in `folder`.
fn link_text(folder: &File, name: &OsStr) -> io::Result<PathBuf> {
    let name = c_name(name)?;
    let mut text = vec![0u8; 1024];
    loop {
        // SAFETY: `folder` is open, `name` ends in zero and `text` is writable
        // for the length given.
        let n = unsafe { libc::readlinkat(folder.as_raw_fd(), name.as_ptr(), text.as_mut_ptr().cast(), text.len()) };
        let Ok(n) = usize::try_from(n) else {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        };
        if n < text.len() {
            text.truncate(n);
            return Ok(PathBuf::from(OsString::from_vec(text)));
        }
        // The text may have been cut off.
        text.resize(text.len() * 2, 0);
    }
}

impl Place {
    /// Never follows a link, never waits for the other end of a pipe, and hands
    /// back only an ordinary file.
    fn open(&self, flags: libc::c_int) -> io::Result<File> {
        let file = open_at(&self.folder, &self.name, flags | libc::O_NONBLOCK).map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => io::Error::other(Refusal(changed_while_opening(&self.asked))),
            _ => e,
        })?;
        #[cfg(test)]
        at(Step::Opened, &self.real);
        let kind = file.metadata()?.file_type();
        if kind.is_dir() {
            return Err(io::Error::from_raw_os_error(libc::EISDIR));
        }
        if !kind.is_file() {
            return Err(not_ordinary());
        }
        Ok(file)
    }

    fn access(read: bool, write: bool) -> libc::c_int {
        match (read, write) {
            (true, true) => libc::O_RDWR,
            (false, true) => libc::O_WRONLY,
            _ => libc::O_RDONLY,
        }
    }

    /// The file that is there, never emptied by opening it.
    pub(crate) fn open_existing(&self, read: bool, write: bool) -> io::Result<File> {
        self.open(Self::access(read, write))
    }

    /// A new file for writing; fails when anything has the name, a link too.
    pub(crate) fn create_new(&self, read: bool) -> io::Result<File> {
        #[cfg(test)]
        at(Step::BeforeMaking, &self.real);
        self.open(Self::access(read, true) | libc::O_CREAT | libc::O_EXCL)
    }

    /// The file for writing, made when it is not there.
    pub(crate) fn open_or_create(&self, read: bool) -> io::Result<File> {
        for _ in 0..MAX_TRIES {
            match self.open_existing(read, true) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                other => return other,
            }
            match self.create_new(read) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                other => return other,
            }
        }
        Err(io::Error::other(Refusal(changed_while_opening(&self.asked))))
    }

    /// The file, open for reading.
    pub(crate) fn reader(&self) -> io::Result<File> {
        self.open_existing(true, false)
    }
}
