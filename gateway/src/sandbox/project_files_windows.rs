//! Windows: every step opens one name inside a folder that is already open
//! (`NtCreateFile` with that folder as the root), without letting the system
//! follow a link. A handle tells what was opened and where it is.

use std::collections::VecDeque;
use std::ffi::{c_void, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf};

use super::{Child, End, Identity, Listed, Listing, Missing, NotOpened, Refusal, Seen, MAX_DEPTH};
#[cfg(test)]
use super::{at, Step};
use crate::sandbox::git_map::{file_id, link_says, link_text_of, LinkText};
use crate::sandbox::{
    is_unc_like, pin_dir_with_id, refused_folder, strip_verbatim_prefix, whole_line_or, DirId, NOT_THE_SAME_FOLDER,
};

/// Links followed for one request.
const MAX_LINKS: u32 = 40;
/// How often a name is tried again when something takes it while it is made.
const MAX_TRIES: u32 = 3;

const FILE_NOT_FOUND: i32 = 2;
const PATH_NOT_FOUND: i32 = 3;
const ACCESS_DENIED: i32 = 5;
/// "The filename or extension is too long."
const TOO_LONG: i32 = 206;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
/// Listing a folder; for a file the same right reads its data.
const FILE_LIST_DIRECTORY: u32 = 0x1;

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
/// The tag of a reparse point that stands for another name: a link.
const NAME_SURROGATE: u32 = 0x2000_0000;

const FILE_OPEN: u32 = 1;
const FILE_CREATE: u32 = 2;
const FILE_DIRECTORY_FILE: u32 = 0x1;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
const FILE_OPEN_FOR_BACKUP_INTENT: u32 = 0x4000;
const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const SHARE_ALL: u32 = 7;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: *mut c_void,
    object_name: *const UnicodeString,
    attributes: u32,
    security_descriptor: *const c_void,
    security_quality_of_service: *const c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status: usize,
    information: usize,
}

#[repr(C)]
#[derive(Default)]
struct AttributeTag {
    attributes: u32,
    tag: u32,
}

#[repr(C)]
#[derive(Default)]
struct ByHandleInformation {
    attributes: u32,
    creation: [u32; 2],
    last_access: [u32; 2],
    last_write: [u32; 2],
    volume_serial: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    index_high: u32,
    index_low: u32,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtCreateFile(
        handle: *mut *mut c_void,
        access: u32,
        attributes: *const ObjectAttributes,
        status: *mut IoStatusBlock,
        allocation: *const i64,
        file_attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        extended: *const c_void,
        extended_length: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

extern "system" {
    fn GetFileInformationByHandle(handle: *mut c_void, info: *mut ByHandleInformation) -> i32;
    fn GetFileInformationByHandleEx(handle: *mut c_void, class: i32, info: *mut c_void, size: u32) -> i32;
    fn GetFinalPathNameByHandleW(handle: *mut c_void, path: *mut u16, length: u32, flags: u32) -> u32;
}

/// Where a file is or will be: its folder, held open, and its name there.
/// `real` is its path with links followed, as the system spells it.
pub(crate) struct Place {
    pub(crate) real: PathBuf,
    folder: File,
    /// One name; `None` when the request names the held folder itself.
    name: Option<OsString>,
    /// The path as asked, for a refusal.
    asked: String,
    /// How far below the project folder `folder` is.
    depth: usize,
}

/// A folder of the project, held open to be listed. The handle lets others
/// read, write, rename and delete.
pub(crate) struct Held {
    folder: File,
    /// Its path with links followed, as the system spells it.
    pub(crate) real: PathBuf,
    /// How far below the project folder it is.
    pub(super) depth: usize,
}

/// What is still to be walked.
enum Part {
    /// A name; `true` when it comes from the text of a link.
    Name(OsString, bool),
    /// `..` in the text of a link.
    Up,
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
    walk(workspace, raw, missing, before_making)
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
    let place = walk(workspace, raw, Missing::Leave, &|_| Ok(()))?;
    let depth = place.depth + usize::from(place.name.is_some());
    if depth > MAX_DEPTH {
        return Err(NotOpened::Refused(format!(
            "Failed to resolve path '{}': {}",
            place.asked,
            io::Error::from_raw_os_error(TOO_LONG)
        )));
    }
    // An empty name opens the held folder itself once more.
    let name = place.name.clone().unwrap_or_default();
    let access = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;
    let options = FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT;
    let (folder, attributes) = open_at(&place.folder, &name, access, FILE_OPEN, options)
        .and_then(|folder| past_reparse(&place.folder, &name, folder, access, options))
        .map_err(NotOpened::Failed)?;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(NotOpened::Refused(changed_while_opening(&place.asked)));
    }
    Ok(Held { folder, real: place.real, depth })
}

/// A file, open for reading, and its path.
pub(crate) fn open_to_read(workspace: &Path, raw: &str) -> Result<(File, PathBuf), NotOpened> {
    let place = walk(workspace, raw, Missing::Leave, &|_| Ok(()))?;
    let file = place.reader().map_err(NotOpened::from_open)?;
    #[cfg(test)]
    at(Step::Checked, &place.real);
    Ok((file, place.real))
}

fn walk(
    workspace: &Path,
    raw: &str,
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
    let configured = strip_verbatim_prefix(&std::path::absolute(workspace).map_err(NotOpened::Failed)?);
    let outside = || {
        NotOpened::Refused(format!(
            "Blocked workspace escape: path '{}' resolves outside workspace '{}'.",
            trimmed,
            canon.display()
        ))
    };
    let unresolved = |code: i32| {
        NotOpened::Refused(format!("Failed to resolve path '{}': {}", trimmed, io::Error::from_raw_os_error(code)))
    };
    let elsewhere = || {
        NotOpened::Refused(format!(
            "Path '{}' goes through a link to a network or device place, or through too many links: the file tools work only on this computer's own disks.",
            trimmed
        ))
    };

    // The request relative to the project, `.` and `..` settled in the text.
    let request = canon.join(trimmed);
    let normalized = settle(&request);
    if normalized.components().any(|c| c == Component::ParentDir) {
        return Err(NotOpened::Refused(format!("Path '{}' traverses above root.", trimmed)));
    }
    let inside = |path: &Path| below(path, &canon).or_else(|| below(path, &configured));
    let mut todo: VecDeque<Part> = inside(&normalized)
        .ok_or_else(outside)?
        .components()
        .map(|c| Part::Name(c.as_os_str().to_os_string(), false))
        .collect();

    #[cfg(test)]
    at(Step::Pinned, &canon);
    let changed_folder = || of_workspace(refused_folder(&configured, NOT_THE_SAME_FOLDER));
    let root = open_folder_by_path(&canon).map_err(NotOpened::Failed)?;
    let (attributes, id) = identity(&root).map_err(NotOpened::Failed)?;
    if attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != FILE_ATTRIBUTE_DIRECTORY || id != pinned {
        return Err(changed_folder());
    }

    // Where a handle is, which has to be in the project.
    let within = |handle: &File| {
        let real = final_path(handle).map_err(NotOpened::Failed)?;
        match below(&strip_verbatim_prefix(&real), &canon) {
            Some(_) => Ok(real),
            // What was deleted while it was open is named under `$Deleted`.
            None if real.to_string_lossy().contains(r"\$Extend\$Deleted\") => Err(NotOpened::Refused(changed_while_opening(trimmed))),
            None => Err(outside()),
        }
    };

    let mut folders = vec![root];
    let (mut links, mut tries) = (0, 0);
    while let Some(part) = todo.pop_front() {
        let (name, linked) = match part {
            Part::Up => {
                if folders.len() == 1 {
                    return Err(outside());
                }
                folders.pop();
                continue;
            }
            Part::Name(name, linked) => (name, linked),
        };
        let last = todo.is_empty();
        let Some(here) = folders.last() else { return Err(outside()) };
        let seen = look(here, &name).map_err(NotOpened::Failed)?;
        #[cfg(test)]
        at(Step::Looked, Path::new(&name));
        match seen {
            Some((handle, attributes)) if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                // A link: `look` hands back no other reparse point as one.
                links += 1;
                if links > MAX_LINKS {
                    return Err(elsewhere());
                }
                let text = link_text_of(&handle).map_err(|e| match e.kind() {
                    io::ErrorKind::Unsupported => NotOpened::Refused(format!("Failed to resolve path '{}': {}", trimmed, e)),
                    _ => NotOpened::Failed(e),
                })?;
                match link_says(&text) {
                    LinkText::Elsewhere => return Err(elsewhere()),
                    // A disk mounted at a folder: go on from its root, which has
                    // to be in the project as the system names it.
                    LinkText::MountedVolume => {
                        let root = open_folder_by_path(&verbatim(&text)).map_err(NotOpened::Failed)?;
                        within(&root)?;
                        folders.push(root);
                    }
                    LinkText::Here => {
                        // As Windows does, `..` is taken out of the link's text.
                        let text = settle(&strip_verbatim_prefix(&verbatim(&text)));
                        let rest = if text.is_absolute() || text.has_root() {
                            let rest = inside(&canon.join(&text)).ok_or_else(outside)?;
                            folders.truncate(1);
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
                    }
                }
                tries = 0;
            }
            Some((handle, attributes)) if !last => {
                if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
                    return Err(NotOpened::Failed(io::Error::from_raw_os_error(PATH_NOT_FOUND)));
                }
                if folders.len() > MAX_DEPTH {
                    return Err(unresolved(TOO_LONG));
                }
                #[cfg(test)]
                at(Step::Entered, Path::new(&name));
                folders.push(handle);
                tries = 0;
            }
            // The last name is there: a file or a folder.
            Some((handle, _)) => {
                let real = within(&handle)?;
                return finish(folders, Some(name), real, trimmed, before_making);
            }
            // A link that leads to nothing.
            None if linked => return Err(unresolved(FILE_NOT_FOUND)),
            None if last => {
                let real = within(here)?.join(&name);
                return finish(folders, Some(name), real, trimmed, before_making);
            }
            None => {
                // A folder on the way is not there, so nothing after it is.
                let mut full = within(here)?.join(&name);
                for part in &todo {
                    if let Part::Name(n, _) = part {
                        full.push(n);
                    }
                }
                before_making(&full).map_err(NotOpened::Refused)?;
                if missing == Missing::Leave {
                    return Err(NotOpened::Failed(io::Error::from_raw_os_error(PATH_NOT_FOUND)));
                }
                // The folders held, and those still to be made: none is made
                // when there would be too many.
                if folders.len() - 1 + todo.len() > MAX_DEPTH {
                    return Err(unresolved(TOO_LONG));
                }
                #[cfg(test)]
                at(Step::BeforeMaking, Path::new(&name));
                match make_folder(here, &name) {
                    Ok(folder) => {
                        folders.push(folder);
                        tries = 0;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        tries += 1;
                        if tries >= MAX_TRIES {
                            return Err(NotOpened::Refused(changed_while_opening(trimmed)));
                        }
                        todo.push_front(Part::Name(name, linked));
                    }
                    Err(e) => return Err(NotOpened::Failed(e)),
                }
            }
        }
    }
    // The path ends in a folder that is already held.
    let Some(held) = folders.last() else { return Err(outside()) };
    let real = within(held)?;
    finish(folders, None, real, trimmed, before_making)
}

fn finish(
    mut folders: Vec<File>,
    name: Option<OsString>,
    real: PathBuf,
    asked: &str,
    before_making: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<Place, NotOpened> {
    before_making(&real).map_err(NotOpened::Refused)?;
    match folders.pop() {
        Some(folder) => Ok(Place { real, folder, name, asked: asked.to_string(), depth: folders.len() }),
        None => Err(NotOpened::Failed(io::Error::from_raw_os_error(PATH_NOT_FOUND))),
    }
}

/// The names in a buffer of `FILE_ID_BOTH_DIR_INFO` entries, with what each
/// one is.
fn listed_names(entries: &[u8], names: &mut Vec<(OsString, Listed)>) {
    const ATTRIBUTES: usize = 56;
    const NAME_LENGTH: usize = 60;
    // For a reparse point its tag, else the size of the extended attributes.
    const EA_SIZE: usize = 64;
    const NAME: usize = 104;
    let number = |at: usize| entries.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    let mut start = 0;
    loop {
        let (Some(next), Some(length)) = (number(start), number(start + NAME_LENGTH)) else { return };
        let Some(bytes) = entries.get(start + NAME..start + NAME + length as usize) else { return };
        let wide: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let name = OsString::from_wide(&wide);
        if name != "." && name != ".." {
            let (Some(attributes), Some(tag)) = (number(start + ATTRIBUTES), number(start + EA_SIZE)) else { return };
            // A link is a reparse point that stands for another name, as the
            // standard library tells it; any other goes by the folder attribute.
            let kind = if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && tag & NAME_SURROGATE != 0 {
                Listed::Link
            } else if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                Listed::Folder
            } else {
                Listed::File
            };
            names.push((name, kind));
        }
        if next == 0 {
            return;
        }
        start += next as usize;
    }
}

impl Held {
    /// The names in the folder, without `.` and `..`, in the system's order:
    /// at most `limit` of them, and how the list ended. `Err` when nothing
    /// could be listed.
    pub(crate) fn list(&self, limit: usize) -> io::Result<Listing> {
        let (found, end) = self.list_kinds(limit)?;
        Ok(Listing::new(found.into_iter().map(|(name, _)| name).collect(), limit, end))
    }

    /// As `list`, with what each name is.
    pub(crate) fn list_kinds(&self, limit: usize) -> io::Result<(Vec<(OsString, Listed)>, End)> {
        const ID_BOTH_DIRECTORY_INFO: i32 = 10;
        const ID_BOTH_DIRECTORY_RESTART_INFO: i32 = 11;
        const NO_MORE_FILES: i32 = 18;
        // Whole numbers, so that the entries are aligned.
        let mut buffer = vec![0u64; 8 * 1024];
        let size = buffer.len() * 8;
        let mut names = Vec::new();
        let mut class = ID_BOTH_DIRECTORY_RESTART_INFO;
        loop {
            // SAFETY: the handle is open and `buffer` is writable for `size`.
            let ok = unsafe {
                GetFileInformationByHandleEx(self.folder.as_raw_handle(), class, buffer.as_mut_ptr().cast(), size as u32)
            };
            if ok == 0 {
                let e = io::Error::last_os_error();
                if matches!(e.raw_os_error(), Some(NO_MORE_FILES | FILE_NOT_FOUND)) {
                    return Ok(super::at_most(names, limit, End::Whole));
                }
                return match class == ID_BOTH_DIRECTORY_INFO {
                    true => Ok(super::at_most(names, limit, End::Failed(e))),
                    false => Err(e),
                };
            }
            // SAFETY: the buffer is `size` bytes, all of them set.
            listed_names(unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), size) }, &mut names);
            class = ID_BOTH_DIRECTORY_INFO;
            #[cfg(test)]
            if let Some(e) = super::listing_fails(&self.real) {
                return Ok(super::at_most(names, limit, End::Failed(e)));
            }
            if names.len() > limit {
                return Ok(super::at_most(names, limit, End::Whole));
            }
        }
    }

    /// Which folder this is: its disk and number, both kept over a rename.
    pub(crate) fn identity(&self) -> io::Result<Identity> {
        let id = file_id(&self.folder)?;
        Ok((id.volume.into(), id.index, 0))
    }

    /// Open `name` in the folder, without following a link there.
    pub(crate) fn child(&self, name: &OsStr) -> io::Result<Child> {
        let access = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;
        // Files and folders alike open without backup intent.
        let options = FILE_OPEN_REPARSE_POINT;
        let name = one_name(name)?;
        #[cfg(test)]
        at(Step::Opening, &self.real.join(name));
        let file = open_at(&self.folder, name, access, FILE_OPEN, options)?;
        let (file, attributes) = past_reparse(&self.folder, name, file, access, options)?;
        Ok(if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            Child::Link
        } else if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            Child::Folder(Held { folder: file, real: self.real.join(name), depth: self.depth + 1 })
        } else {
            Child::File(file)
        })
    }

    /// What `name` is, for one that could not be opened: told by a handle
    /// that can read its attributes and nothing else.
    pub(super) fn look_at(&self, name: &OsStr) -> io::Result<Seen> {
        Ok(match look(&self.folder, one_name(name)?)? {
            Some((_, attributes)) if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 => Seen::Other,
            Some((_, attributes)) if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 => Seen::Folder,
            Some((file, _)) => Seen::File(file.metadata()?.len()),
            None => Seen::Other,
        })
    }
}

/// `name`, when it is one name and not a path.
pub(super) fn one_name(name: &OsStr) -> io::Result<&OsStr> {
    let path = name.encode_wide().any(|c| c == u16::from(b'\\') || c == u16::from(b'/'));
    match path || name.is_empty() || name == "." || name == ".." {
        true => Err(io::Error::new(io::ErrorKind::InvalidInput, "not one name")),
        false => Ok(name),
    }
}

/// `path` with `.` taken out, and `..` together with the name before it.
fn settle(path: &Path) -> PathBuf {
    let mut plain: Vec<Component> = Vec::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir if matches!(plain.last(), Some(Component::Normal(_))) => {
                plain.pop();
            }
            other => plain.push(other),
        }
    }
    plain.iter().collect()
}

/// What follows `base` in `path`; letter case is ignored.
fn below(path: &Path, base: &Path) -> Option<PathBuf> {
    let mut parts = path.components();
    for wanted in base.components() {
        if !parts.next()?.as_os_str().eq_ignore_ascii_case(wanted.as_os_str()) {
            return None;
        }
    }
    Some(parts.as_path().to_path_buf())
}

/// `\??\` at the start of a link's text written as `\\?\`.
fn verbatim(text: &Path) -> PathBuf {
    match text.to_str().and_then(|t| t.strip_prefix(r"\??\")) {
        Some(rest) => PathBuf::from(format!(r"\\?\{rest}")),
        None => text.to_path_buf(),
    }
}

fn changed_while_opening(asked: &str) -> String {
    format!("Path '{asked}' changed while TOOL was opening it. Nothing was read or written. Try again.")
}

/// The project folder, or the root of a mounted disk. The only opens by path.
fn open_folder_by_path(path: &Path) -> io::Result<File> {
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// `NtCreateFile` for one name in `folder`, never following a link there.
fn open_at(folder: &File, name: &OsStr, access: u32, disposition: u32, options: u32) -> io::Result<File> {
    let wide: Vec<u16> = name.encode_wide().collect();
    let Ok(length) = u16::try_from(wide.len() * 2) else {
        return Err(io::Error::from_raw_os_error(TOO_LONG));
    };
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "file name contained an unexpected NUL byte"));
    }
    let name = UnicodeString { length, maximum_length: length, buffer: wide.as_ptr() };
    let attributes = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: folder.as_raw_handle(),
        object_name: &name,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: std::ptr::null(),
        security_quality_of_service: std::ptr::null(),
    };
    let mut handle = std::ptr::null_mut();
    let mut status = IoStatusBlock { status: 0, information: 0 };
    // SAFETY: the structures and the name they point to live for the call, and
    // `folder` is open.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &attributes,
            &mut status,
            std::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            SHARE_ALL,
            disposition,
            options | FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null(),
            0,
        )
    };
    if result < 0 {
        // SAFETY: a plain conversion of a number.
        return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(result) } as i32));
    }
    // SAFETY: the call succeeded, so `handle` is new and nothing else owns it.
    Ok(File::from(unsafe { OwnedHandle::from_raw_handle(handle) }))
}

/// Attributes and reparse tag of what is open.
fn attribute_tag(file: &File) -> io::Result<AttributeTag> {
    const FILE_ATTRIBUTE_TAG_INFO: i32 = 9;
    let mut info = AttributeTag::default();
    // SAFETY: the handle is open and `info` is writable for its size.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_ATTRIBUTE_TAG_INFO,
            (&mut info as *mut AttributeTag).cast(),
            std::mem::size_of::<AttributeTag>() as u32,
        )
    };
    match ok {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(info),
    }
}

/// Attributes and identity of what is open, as `dir_id` reads them.
fn identity(file: &File) -> io::Result<(u32, DirId)> {
    let mut info = ByHandleInformation::default();
    // SAFETY: the handle is open and `info` is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let ino = (u64::from(info.index_high) << 32) | u64::from(info.index_low);
    Ok((info.attributes, DirId { dev: u64::from(info.volume_serial), ino }))
}

/// Where the file or folder open as `file` is now: long names, links followed.
pub(crate) fn final_path(file: &File) -> io::Result<PathBuf> {
    let mut path = vec![0u16; 512];
    loop {
        // SAFETY: the handle is open and `path` is writable for the length given.
        let n = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, 0) } as usize;
        if n == 0 {
            return Err(io::Error::last_os_error());
        }
        if n < path.len() {
            path.truncate(n);
            return Ok(PathBuf::from(OsString::from_wide(&path)));
        }
        path.resize(n + 1, 0);
    }
}

/// `file`, opened as the reparse point it may be. A link stays as it is, with
/// its attribute; any other reparse point (a cloud or deduplicated file) is
/// opened again the way every program opens it, and has to be the same item.
fn past_reparse(
    folder: &File,
    name: &OsStr,
    file: File,
    access: u32,
    options: u32,
) -> io::Result<(File, u32)> {
    let seen = attribute_tag(&file)?;
    if seen.attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 || seen.tag & NAME_SURROGATE != 0 {
        return Ok((file, seen.attributes));
    }
    let again = open_at(folder, name, access, FILE_OPEN, options & !FILE_OPEN_REPARSE_POINT)?;
    if identity(&again)?.1 != identity(&file)?.1 {
        return Err(io::Error::other("This item changed while TOOL was opening it."));
    }
    Ok((again, seen.attributes & !FILE_ATTRIBUTE_REPARSE_POINT))
}

/// What `name` is in `folder`, open, with its attributes; `None` when nothing
/// has that name. Only a link keeps the reparse attribute.
fn look(folder: &File, name: &OsStr) -> io::Result<Option<(File, u32)>> {
    let options = FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT;
    match open_at(folder, name, FILE_READ_ATTRIBUTES, FILE_OPEN, options) {
        Ok(file) => past_reparse(folder, name, file, FILE_READ_ATTRIBUTES, options).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// A new folder in `folder`, open; fails when anything has the name.
pub(crate) fn make_folder(folder: &File, name: &OsStr) -> io::Result<File> {
    open_at(folder, name, FILE_READ_ATTRIBUTES, FILE_CREATE, FILE_DIRECTORY_FILE | FILE_OPEN_FOR_BACKUP_INTENT)
}

impl Place {
    /// Never follows a link and never opens a folder.
    fn open(&self, read: bool, write: bool, disposition: u32) -> io::Result<File> {
        let Some(name) = &self.name else { return Err(io::Error::from_raw_os_error(ACCESS_DENIED)) };
        let mut access = FILE_READ_ATTRIBUTES;
        if read {
            access |= GENERIC_READ;
        }
        if write {
            access |= GENERIC_WRITE;
        }
        let options = FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT;
        #[cfg(test)]
        at(Step::Opening, &self.real);
        let file = open_at(&self.folder, name, access, disposition, options)?;
        let (file, attributes) = past_reparse(&self.folder, name, file, access, options)?;
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other(Refusal(changed_while_opening(&self.asked))));
        }
        #[cfg(test)]
        at(Step::Opened, &self.real);
        Ok(file)
    }

    /// The file that is there, never emptied by opening it.
    pub(crate) fn open_existing(&self, read: bool, write: bool) -> io::Result<File> {
        self.open(read, write, FILE_OPEN)
    }

    /// A new file for writing; fails when anything has the name, a link too.
    pub(crate) fn create_new(&self, read: bool) -> io::Result<File> {
        #[cfg(test)]
        at(Step::BeforeMaking, &self.real);
        self.open(read, true, FILE_CREATE)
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
