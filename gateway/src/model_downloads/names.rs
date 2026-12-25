//! Names from outside, the folders made from them, and the free space there.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub const IN_USE: &str = "In use by another TOOL.";

const MAX_OWNER_OR_REPO: usize = 96;
const MAX_FILE_NAME: usize = 200;
/// Free space always left, or 5 % of the disk if that is less.
const RESERVE: u64 = 10_000_000_000;

/// One piece of a path: ASCII letters, digits, `-`, `_` and `.`, not starting
/// or ending with a dot, no `..`, and no Windows device name.
fn piece(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !s.starts_with('.')
        && !s.ends_with('.')
        && !s.contains("..")
        && !is_device(s)
}

/// `CON`, `nul.gguf`, `com1.x`: Windows opens a device for these.
fn is_device(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

/// `owner/name`, both checked.
pub fn repo(s: &str) -> Option<(&str, &str)> {
    let (owner, name) = s.split_once('/')?;
    (piece(owner, MAX_OWNER_OR_REPO) && piece(name, MAX_OWNER_OR_REPO)).then_some((owner, name))
}

/// Why a file of this name is not downloaded, or `None`.
pub fn file_refusal(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".gguf") else {
        return Some("Only .gguf files can be downloaded.");
    };
    if !piece(name, MAX_FILE_NAME) {
        return Some("TOOL cannot use this file name safely.");
    }
    if is_split(stem) {
        return Some("This is one part of a model split over several files. TOOL cannot download those yet.");
    }
    None
}

/// `name-00001-of-00003`
fn is_split(stem: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let Some((left, total)) = stem.rsplit_once("-of-") else { return false };
    let Some((_, part)) = left.rsplit_once('-') else { return false };
    digits(part) && digits(total)
}

/// Text from outside that is shown to the owner: one bounded plain line.
pub fn plain(s: &str, max: usize) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    s.chars().filter(|c| !hidden(*c)).take(max).collect::<String>().trim().to_string()
}

/// A link or a junction, or something that is neither a folder nor missing.
const LINKED: &str =
    "The models folder, or a folder in it, is a link to another place. TOOL does not download through links.";

/// The name `parent` really holds for `name`: a disk that ignores capitals
/// may hold another spelling, and the file check knows files by their path.
fn on_disk(parent: &Path, name: &str) -> String {
    // Elsewhere two spellings are two folders.
    if !cfg!(any(windows, target_os = "macos")) {
        return name.to_string();
    }
    let names: Vec<String> = std::fs::read_dir(parent)
        .map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    if names.iter().any(|n| n == name) {
        return name.to_string();
    }
    names.into_iter().find(|n| n.eq_ignore_ascii_case(name)).unwrap_or_else(|| name.to_string())
}

/// `<data_dir>/models/<owner>/<repo>`, without making it.
pub fn model_dir(data_dir: &Path, owner: &str, repo: &str) -> PathBuf {
    let models = data_dir.join("models");
    let owner = on_disk(&models, owner);
    let repo = on_disk(&models.join(&owner), repo);
    models.join(owner).join(repo)
}

/// Make that folder, one piece at a time, never through a link.
pub fn make_model_dir(data_dir: &Path, owner: &str, repo: &str) -> Result<PathBuf, &'static str> {
    const CANNOT: &str = "TOOL could not make the folder for this model.";
    let dir = model_dir(data_dir, owner, repo);
    let models = data_dir.join("models");
    let owner_dir = dir.parent().ok_or(CANNOT)?.to_path_buf();
    for d in [&models, &owner_dir, &dir] {
        match std::fs::create_dir(d) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(_) => return Err(CANNOT),
        }
        check_dir(d)?;
    }
    let real_models = std::fs::canonicalize(&models).map_err(|_| CANNOT)?;
    if !std::fs::canonicalize(&dir).map_err(|_| CANNOT)?.starts_with(real_models) {
        return Err(LINKED);
    }
    Ok(dir)
}

/// A junction counts as a link here.
fn check_dir(d: &Path) -> Result<(), &'static str> {
    match std::fs::symlink_metadata(d) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Ok(()),
        _ => Err(LINKED),
    }
}

/// Length of a plain file, `None` if there is nothing. Anything else is refused.
pub fn plain_len(path: &Path) -> Result<Option<u64>, &'static str> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(Some(m.len())),
        Ok(_) => Err("The partial file is a link or not a file. TOOL does not use it."),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err("The partial file could not be read."),
    }
}

/// Is anything at all there, a broken link included?
pub fn exists(path: &Path) -> bool {
    !matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == ErrorKind::NotFound)
}

pub fn part_of(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(".part");
    PathBuf::from(s)
}

fn lock_of(dest: &Path) -> PathBuf {
    let mut s = part_of(dest).into_os_string();
    s.push(".lock");
    PathBuf::from(s)
}

/// Hold the download of `dest`, so that a second TOOL on the same data folder
/// leaves it alone. A file beside the `.part` is locked, not the `.part`:
/// Windows would keep the check from reading a locked file.
pub fn lock(dest: &Path) -> Result<File, &'static str> {
    const CANNOT: &str = "TOOL could not lock the download.";
    let path = lock_of(dest);
    plain_len(&path)?;
    let file = OpenOptions::new().write(true).create(true).truncate(false).open(path).map_err(|_| CANNOT)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(IN_USE),
        // A system without file locks: the limit the docs name.
        Err(TryLockError::Error(e)) if e.kind() == ErrorKind::Unsupported => Ok(file),
        Err(_) => Err(CANNOT),
    }
}

/// Does someone else hold it now? Makes nothing.
pub fn locked_elsewhere(dest: &Path) -> bool {
    OpenOptions::new()
        .write(true)
        .open(lock_of(dest))
        .is_ok_and(|f| matches!(f.try_lock(), Err(TryLockError::WouldBlock)))
}

/// The lock file, once no partial file is left.
pub fn drop_lock(dest: &Path) {
    if !exists(&part_of(dest)) {
        let _ = std::fs::remove_file(lock_of(dest));
    }
}

/// Give `part` the name `dest` unless something already has it.
pub fn rename_new(part: &Path, dest: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(part, dest) {
        Ok(()) => {
            let _ = std::fs::remove_file(part);
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(e),
        // A disk without hard links.
        Err(_) => reserve_and_rename(part, dest),
    }
}

/// Take the name with an empty file of our own, then move the part over it.
pub fn reserve_and_rename(part: &Path, dest: &Path) -> std::io::Result<()> {
    OpenOptions::new().write(true).create_new(true).open(dest)?;
    std::fs::rename(part, dest).inspect_err(|_| {
        let _ = std::fs::remove_file(dest);
    })
}

#[derive(Debug, Clone, Copy)]
pub struct Space {
    pub free: u64,
    pub total: u64,
}

impl Space {
    /// Room for `more` bytes and the reserve.
    pub fn holds(&self, more: u64) -> bool {
        self.free >= more.saturating_add(RESERVE.min(self.total / 20))
    }
}

/// The disk `path` is on, asked of the nearest folder that is there.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
pub fn disk_space(path: &Path) -> Option<Space> {
    use std::os::unix::ffi::OsStrExt;
    let at = std::path::absolute(path).ok()?;
    let at = at.ancestors().find(|a| a.is_dir())?;
    let at = std::ffi::CString::new(at.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` is plain numbers, and `at` ends in a zero byte.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(at.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let block = s.f_frsize as u64;
    Some(Space {
        free: (s.f_bavail as u64).saturating_mul(block),
        total: (s.f_blocks as u64).saturating_mul(block),
    })
}

/// The disk `path` is on: the longest mount point its real place starts with.
#[cfg(not(unix))]
pub fn disk_space(path: &Path) -> Option<Space> {
    let at = std::path::absolute(path).ok()?;
    let real = at.ancestors().find_map(|a| std::fs::canonicalize(a).ok())?;
    // A linked data folder is on the disk it points to. Mount points have no `\\?\`.
    let real = real.to_str()?;
    let real = Path::new(real.strip_prefix(r"\\?\").unwrap_or(real));
    sysinfo::Disks::new_with_refreshed_list()
        .list()
        .iter()
        .filter(|d| real.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| Space { free: d.available_space(), total: d.total_space() })
}
