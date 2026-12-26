//! A repository's git folders are changed from a normal terminal; they stay
//! read-only for sandboxed commands (Windows).
//!
//! For the length of a run each git folder, each hooks folder and each `.git`
//! file stops inheriting permissions: it keeps what it had, minus anything
//! that lets an app container change it, plus read and execute for the run.
//! Each folder above one, up to the workspace, stops inheriting too: its
//! content stays writable, the folder itself keeps its name. Nothing is held
//! open and no one else's rights change.
//!
//! The record of a folder (`git-*.held`, in the sandbox run journal) is
//! written before the first change. It names the folder, lists the entries
//! that were copied from the folder above, and the runs holding it: the first
//! changes it, the last one lets it inherit again, and the next start does so
//! for runs whose gateway is gone. All of this happens under the same lock as
//! the workspace grants.

use super::git_map::{self, GitMap, LINK_FIX, MORE, SECOND_NAME_FIX};
use super::project_files::{final_path, make_folder};
use super::win_appcontainer::{acl_lock, recover_stale_runs, run_is_live, AppContainer, RunScope};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{c_void, OsString};
use std::fs::File;
use std::mem::ManuallyDrop;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::FromRawHandle;
use std::path::{Component, Path, PathBuf};
use std::ptr;

type Handle = *mut c_void;
type Bool = i32;

const READ_CONTROL: u32 = 0x0002_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const SHARE_ALL: u32 = 7;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const INVALID_HANDLE: Handle = -1isize as Handle;
const FILE_STANDARD_INFO_CLASS: u32 = 1;
const FILE_ATTRIBUTE_TAG_INFO_CLASS: u32 = 9;
const FILE_ID_INFO_CLASS: u32 = 18;
const EXTENDED_FILE_ID_TYPE: i32 = 2;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
/// The reparse tags that stand for another place (symbolic links, junctions).
const NAME_SURROGATE: u32 = 0x2000_0000;
const FILE_PERSISTENT_ACLS: u32 = 0x8;
const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_PATH_NOT_FOUND: u32 = 3;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_INVALID_DATA: u32 = 13;
/// What `OpenFileById` says of a number that no item has any more.
const ERROR_INVALID_PARAMETER: u32 = 87;

const SE_FILE_OBJECT: u32 = 1;
const DACL_INFO: u32 = 0x4;
const PROTECTED_DACL_INFO: u32 = 0x8000_0000;
const UNPROTECTED_DACL_INFO: u32 = 0x2000_0000;
const SE_DACL_AUTO_INHERITED: u16 = 0x0400;
const SE_DACL_PROTECTED: u16 = 0x1000;

const ACE_ALLOWED: u8 = 0;
const ACE_DENIED: u8 = 1;
const OBJECT_INHERIT: u8 = 1;
const CONTAINER_INHERIT: u8 = 2;
const INHERIT_ONLY: u8 = 8;
const INHERITED: u8 = 0x10;

/// Read and execute: what a run gets on a folder it may only read.
const RUN_MASK: u32 = 0x0012_00A9;
/// What a writing run gets inside a folder above a git folder: the same as on
/// the workspace (read, write, execute, delete).
const WRITE_MASK: u32 = 0x0013_01BF;
/// The same on that folder itself, without delete: it keeps its name.
const KEEP_NAME_MASK: u32 = 0x0012_01BF;
const DELETE_CHILD: u32 = 0x40;
/// Any of these lets the holder change the item, its contents or its
/// permissions.
const WRITE_BITS: u32 = 0x2 | 0x4 | 0x10 | DELETE_CHILD | 0x100 | 0x0001_0000 | 0x0004_0000 | 0x0008_0000 | 0x4000_0000 | 0x1000_0000 | 0x0200_0000;

/// Files and folders in one git folder, object files not counted.
const MAX_ITEMS: usize = 20_000;
/// Files whose second name would be a second way to change the settings.
const SETTINGS_NAMES: [&str; 4] = ["config", "config.worktree", "commondir", "gitdir"];
const RECORD_PREFIX: &str = "git-";
const RECORD_SUFFIX: &str = ".held";
/// Added to the name of a record that could not be read.
const DAMAGED_SUFFIX: &str = ".damaged";
/// In a record's name: the folder did not inherit before the first run. It is
/// in the name so that a damaged record cannot lose it.
const OWN_MARK: &str = ".own";
const RECORD_VERSION: u32 = 1;

#[link(name = "advapi32")]
extern "system" {
    fn GetKernelObjectSecurity(h: Handle, info: u32, sd: *mut c_void, len: u32, needed: *mut u32) -> Bool;
    fn GetSecurityDescriptorControl(sd: *const c_void, control: *mut u16, revision: *mut u32) -> Bool;
    fn GetSecurityDescriptorDacl(sd: *const c_void, present: *mut Bool, dacl: *mut *const u8, defaulted: *mut Bool) -> Bool;
    fn SetSecurityInfo(h: Handle, object_type: u32, info: u32, owner: *const c_void, group: *const c_void, dacl: *const c_void, sacl: *const c_void) -> u32;
    fn ConvertStringSidToSidW(s: *const u16, sid: *mut *mut c_void) -> Bool;
    fn GetLengthSid(sid: *const c_void) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *const c_void, disposition: u32, flags: u32, template: Handle) -> Handle;
    fn OpenFileById(volume: Handle, id: *const FileId, access: u32, share: u32, sa: *const c_void, flags: u32) -> Handle;
    fn CloseHandle(h: Handle) -> Bool;
    fn GetLongPathNameW(short: *const u16, long: *mut u16, length: u32) -> u32;
    fn GetFileInformationByHandleEx(h: Handle, class: i32, info: *mut c_void, len: u32) -> Bool;
    fn GetVolumeInformationByHandleW(h: Handle, name: *mut u16, name_len: u32, serial: *mut u32, component: *mut u32, flags: *mut u32, fs: *mut u16, fs_len: u32) -> Bool;
    fn LocalFree(mem: *mut c_void) -> *mut c_void;
    fn GetLastError() -> u32;
}

/// FILE_ID_DESCRIPTOR with a 128-bit identifier.
#[repr(C)]
struct FileId {
    size: u32,
    kind: i32,
    id: [u8; 16],
}

// ---- Files and their permissions --------------------------------------

/// An open file or folder. Never follows a link: a link is opened as itself.
struct Item(Handle);

impl Drop for Item {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

// A test makes every open by number fail with this error.
#[cfg(test)]
thread_local! {
    static ID_OPEN_ERROR: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn not_opened(what: &str, error: u32) -> String {
    match error {
        ERROR_ACCESS_DENIED => format!("{what} cannot be kept read-only: this account may not change its permissions"),
        _ => format!("{what} could not be opened (error {error})"),
    }
}

/// What an open item is.
struct About {
    /// Volume and file number: the same for as long as the item exists.
    id: String,
    is_dir: bool,
    /// A symbolic link or junction: it stands for another place.
    is_link: bool,
    names: u32,
}

impl Item {
    fn open(path: &Path) -> Result<Item, u32> {
        Item::open_with(path, READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES)
    }

    /// For places that are only looked at.
    fn open_to_read(path: &Path) -> Result<Item, u32> {
        Item::open_with(path, READ_CONTROL | FILE_READ_ATTRIBUTES)
    }

    fn open_with(path: &Path, access: u32) -> Result<Item, u32> {
        let w = wide(path.as_os_str());
        let h = unsafe {
            CreateFileW(
                w.as_ptr(),
                access,
                SHARE_ALL,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE {
            return Err(unsafe { GetLastError() });
        }
        Ok(Item(h))
    }

    /// The item with this number on the volume of `volume`.
    fn open_by_id(volume: &Item, id: &str) -> Result<Item, u32> {
        #[cfg(test)]
        if ID_OPEN_ERROR.with(|e| e.get()) != 0 {
            return Err(ID_OPEN_ERROR.with(|e| e.get()));
        }
        let part = |at: usize| id.get(at..at + 16).and_then(|h| u64::from_str_radix(h, 16).ok());
        let (Some(high), Some(low)) = (part(17), part(33)) else { return Err(ERROR_INVALID_DATA) };
        let mut wanted = FileId { size: std::mem::size_of::<FileId>() as u32, kind: EXTENDED_FILE_ID_TYPE, id: [0; 16] };
        wanted.id[..8].copy_from_slice(&low.to_le_bytes());
        wanted.id[8..].copy_from_slice(&high.to_le_bytes());
        let h = unsafe {
            OpenFileById(
                volume.0,
                &wanted,
                READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES,
                SHARE_ALL,
                ptr::null(),
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            )
        };
        if h == INVALID_HANDLE {
            return Err(unsafe { GetLastError() });
        }
        Ok(Item(h))
    }

    fn info<const N: usize>(&self, class: u32) -> Result<[u64; N], String> {
        let mut buf = [0u64; N];
        let ok = unsafe { GetFileInformationByHandleEx(self.0, class as i32, buf.as_mut_ptr() as *mut c_void, (N * 8) as u32) };
        if ok == 0 {
            return Err(format!("its file system does not identify files (error {})", unsafe { GetLastError() }));
        }
        Ok(buf)
    }

    fn about(&self) -> Result<About, String> {
        // FILE_ID_INFO: volume (u64), file id (16 bytes).
        let id = self.info::<3>(FILE_ID_INFO_CLASS)?;
        // FILE_STANDARD_INFO: two sizes, then the number of names.
        let standard = self.info::<3>(FILE_STANDARD_INFO_CLASS)?;
        // FILE_ATTRIBUTE_TAG_INFO: attributes, then the reparse tag.
        let tagged = self.info::<1>(FILE_ATTRIBUTE_TAG_INFO_CLASS)?[0];
        let (attributes, tag) = (tagged as u32, (tagged >> 32) as u32);
        Ok(About {
            id: format!("{:016x}-{:016x}{:016x}", id[0], id[2], id[1]),
            is_dir: attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
            // Other reparse points (cloud files, say) are ordinary items.
            is_link: attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && tag & NAME_SURROGATE != 0,
            names: standard[2] as u32,
        })
    }

    /// The same handle, to ask with; it stays this item's.
    fn as_file(&self) -> ManuallyDrop<File> {
        // SAFETY: the handle is open as long as `self`, and is not closed here.
        ManuallyDrop::new(unsafe { File::from_raw_handle(self.0) })
    }

    fn keeps_permissions(&self) -> bool {
        let mut flags = 0u32;
        let ok = unsafe {
            GetVolumeInformationByHandleW(self.0, ptr::null_mut(), 0, ptr::null_mut(), ptr::null_mut(), &mut flags, ptr::null_mut(), 0)
        };
        ok != 0 && flags & FILE_PERSISTENT_ACLS != 0
    }
}

/// The part of a security descriptor this module reads and writes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Perms {
    protected: bool,
    auto_inherited: bool,
    /// Each entry as its raw bytes, in order.
    aces: Vec<Vec<u8>>,
}

fn read_perms(item: &Item) -> Result<Perms, String> {
    let err = || format!("its permissions could not be read (error {})", unsafe { GetLastError() });
    unsafe {
        let mut needed = 0u32;
        GetKernelObjectSecurity(item.0, DACL_INFO, ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            return Err(err());
        }
        let mut buf = vec![0u64; (needed as usize + 7) / 8];
        let sd = buf.as_mut_ptr() as *mut c_void;
        if GetKernelObjectSecurity(item.0, DACL_INFO, sd, needed, &mut needed) == 0 {
            return Err(err());
        }
        let (mut control, mut revision) = (0u16, 0u32);
        let (mut present, mut defaulted) = (0, 0);
        let mut acl: *const u8 = ptr::null();
        if GetSecurityDescriptorControl(sd, &mut control, &mut revision) == 0
            || GetSecurityDescriptorDacl(sd, &mut present, &mut acl, &mut defaulted) == 0
        {
            return Err(err());
        }
        if present == 0 || acl.is_null() {
            return Err("it has no access list, which lets every program change it".into());
        }
        // ACL: revision, pad, size (u16), entry count (u16), pad (u16).
        let count = u16::from_le_bytes([*acl.add(4), *acl.add(5)]);
        let mut at = 8usize;
        let mut aces = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let size = u16::from_le_bytes([*acl.add(at + 2), *acl.add(at + 3)]) as usize;
            let ace = std::slice::from_raw_parts(acl.add(at), size).to_vec();
            if ace.len() < 16 || (ace[0] != ACE_ALLOWED && ace[0] != ACE_DENIED) {
                return Err("it has a kind of permission entry TOOL does not handle".into());
            }
            aces.push(ace);
            at += size;
        }
        Ok(Perms { protected: control & SE_DACL_PROTECTED != 0, auto_inherited: control & SE_DACL_AUTO_INHERITED != 0, aces })
    }
}

/// The entries as an ACL in memory (u32 storage keeps it aligned).
fn acl_of(aces: &[Vec<u8>]) -> Result<Vec<u32>, String> {
    let size = 8 + aces.iter().map(|a| a.len()).sum::<usize>();
    if size > u16::MAX as usize {
        return Err("its permission list is too long".into());
    }
    let mut bytes = vec![2u8, 0];
    bytes.extend_from_slice(&(size as u16).to_le_bytes());
    bytes.extend_from_slice(&(aces.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&[0, 0]);
    for a in aces {
        bytes.extend_from_slice(a);
    }
    bytes.resize((size + 3) / 4 * 4, 0);
    Ok(bytes.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
}

/// Set the access list and let Windows pass inheritable entries on to the
/// folder's contents (and, when not protected, take them from its parent).
fn set_inheriting(item: &Item, protected: bool, aces: &[Vec<u8>]) -> Result<(), String> {
    let acl = acl_of(aces)?;
    let info = DACL_INFO | if protected { PROTECTED_DACL_INFO } else { UNPROTECTED_DACL_INFO };
    let rc = unsafe {
        SetSecurityInfo(item.0, SE_FILE_OBJECT, info, ptr::null(), ptr::null(), acl.as_ptr() as *const c_void, ptr::null())
    };
    if rc != 0 {
        return Err(format!("its permissions could not be changed (error {})", rc));
    }
    Ok(())
}

fn sid_bytes(sid: &str) -> Result<Vec<u8>, String> {
    let w = wide(std::ffi::OsStr::new(sid));
    unsafe {
        let mut p: *mut c_void = ptr::null_mut();
        if ConvertStringSidToSidW(w.as_ptr(), &mut p) == 0 {
            return Err(format!("unreadable identifier {}", sid));
        }
        let out = std::slice::from_raw_parts(p as *const u8, GetLengthSid(p) as usize).to_vec();
        LocalFree(p);
        Ok(out)
    }
}

// ---- Entries -------------------------------------------------------------

/// True for app container, capability and "all application packages"
/// identifiers (authority 15): the ones a sandboxed command can use.
fn is_app_sid(sid: &[u8]) -> bool {
    sid.len() >= 8 && sid[2..8] == [0, 0, 0, 0, 0, 15]
}

fn mask_of(ace: &[u8]) -> u32 {
    u32::from_le_bytes([ace[4], ace[5], ace[6], ace[7]])
}

fn is_for(ace: &[u8], sids: &[Vec<u8>]) -> bool {
    sids.iter().any(|s| s.as_slice() == &ace[8..])
}

fn lets_a_sandbox_change(ace: &[u8]) -> bool {
    ace[0] == ACE_ALLOWED && is_app_sid(&ace[8..]) && mask_of(ace) & WRITE_BITS != 0
}


fn entry_for(sid: &[u8], flags: u8, mask: u32) -> Vec<u8> {
    let mut a = vec![ACE_ALLOWED, flags];
    a.extend_from_slice(&((8 + sid.len()) as u16).to_le_bytes());
    a.extend_from_slice(&mask.to_le_bytes());
    a.extend_from_slice(sid);
    a
}

/// The identifier of one app container (eight parts after the authority).
fn is_container_sid(sid: &[u8]) -> bool {
    is_app_sid(sid) && sid.get(1) == Some(&8)
}

/// Identifiers any app container may answer to: all application packages
/// (restricted or not) and capabilities.
fn is_shared_app_sid(sid: &[u8]) -> bool {
    is_app_sid(sid) && !is_container_sid(sid)
}

/// An entry as TOOL writes one for a run.
fn looks_like_a_run_entry(ace: &[u8]) -> bool {
    ace[0] == ACE_ALLOWED
        && is_container_sid(&ace[8..])
        && [RUN_MASK, WRITE_MASK, KEEP_NAME_MASK].contains(&mask_of(ace))
        && ace[1] & INHERITED == 0
}

/// An inherited entry as it reads once copied to the item itself.
fn as_own(ace: &[u8]) -> Vec<u8> {
    let mut a = ace.to_vec();
    a[1] &= !INHERITED;
    a
}

/// What a folder keeps of what it inherited: all but what lets a sandboxed
/// command change it.
fn copies(original: &Perms) -> Vec<Vec<u8>> {
    original.aces.iter().filter(|a| a[1] & INHERITED != 0 && !lets_a_sandbox_change(a)).map(|a| as_own(a)).collect()
}

/// What was set on the item itself.
fn own_entries(perms: &Perms) -> Vec<Vec<u8>> {
    perms.aces.iter().filter(|a| a[1] & INHERITED == 0).cloned().collect()
}

/// `from` with one occurrence of each entry of `take` removed, and the number
/// of entries of `take` that were not there.
fn minus(from: &[Vec<u8>], take: &[Vec<u8>]) -> (Vec<Vec<u8>>, usize) {
    let mut out = from.to_vec();
    let mut missing = 0;
    for t in take {
        match out.iter().position(|a| a == t) {
            Some(i) => {
                out.remove(i);
            }
            None => missing += 1,
        }
    }
    (out, missing)
}

// ---- The record -----------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Kind {
    /// Read-only, with everything in it.
    ReadOnly,
    /// Keeps its name; its content stays as writable as the workspace.
    KeepName,
}

#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    path: PathBuf,
    /// Volume and file number: finds the item wherever it was moved.
    id: String,
    kind: Kind,
    /// It did not inherit before the first run either.
    was_protected: bool,
    /// The inherited entries that were copied to it.
    copied: Vec<Vec<u8>>,
    /// Runs holding it now.
    holders: Vec<String>,
    /// The identifiers of every run that held it since the record was made.
    sids: Vec<Vec<u8>>,
}

fn record_path(journal: &Path, id: &str, was_protected: bool) -> PathBuf {
    let mark = if was_protected { OWN_MARK } else { "" };
    journal.join(format!("{RECORD_PREFIX}{id}{mark}{RECORD_SUFFIX}"))
}

/// The record of the item `id`, whole or damaged; the unmarked name when there
/// is none. A record loses its mark when the owner lets the folder inherit
/// again, so the unmarked one is the newer.
fn find_record(journal: &Path, id: &str) -> PathBuf {
    let [plain, marked] = [false, true].map(|own| record_path(journal, id, own));
    let there = |p: &PathBuf| p.exists() || damaged_path(p).exists();
    if !there(&plain) && there(&marked) {
        marked
    } else {
        plain
    }
}

fn is_marked(record: &Path) -> bool {
    record.file_name().is_some_and(|n| n.to_string_lossy().ends_with(&format!("{OWN_MARK}{RECORD_SUFFIX}")))
}

fn damaged_path(record: &Path) -> PathBuf {
    let mut name = record.as_os_str().to_owned();
    name.push(DAMAGED_SUFFIX);
    PathBuf::from(name)
}

/// The item's number as the name of its record has it.
fn id_in_name(name: &str) -> Option<&str> {
    let rest = name.strip_prefix(RECORD_PREFIX)?;
    let rest = rest.strip_suffix(DAMAGED_SUFFIX).unwrap_or(rest);
    let id = rest.strip_suffix(RECORD_SUFFIX)?;
    Some(id.strip_suffix(OWN_MARK).unwrap_or(id))
}

/// `None` when there is no record. One that cannot be read, or that is not of
/// the item its name says, is set aside.
fn load(path: &Path) -> Result<Option<Record>, String> {
    let body = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("the record {} could not be read: {}", path.display(), e)),
    };
    let version = serde_json::from_slice::<serde_json::Value>(&body).ok().and_then(|v| v.get("version")?.as_u64());
    if version.is_some_and(|v| v != u64::from(RECORD_VERSION)) {
        return Err(format!(
            "the record {} is from another version of TOOL and is left as it is: start the newer TOOL once, then run the command again",
            path.display()
        ));
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let record = serde_json::from_slice::<Record>(&body)
        .ok()
        .filter(|r| r.version == RECORD_VERSION && r.sids.iter().all(|s| is_container_sid(s)))
        .filter(|r| id_in_name(&name) == Some(r.id.as_str()));
    if record.is_none() {
        std::fs::rename(path, damaged_path(path))
            .map_err(|e| format!("the damaged record {} could not be set aside: {}; delete it", path.display(), e))?;
        tracing::warn!(record = %path.display(), "A damaged record was set aside; the next sandboxed command in that repository repairs the folder");
    }
    Ok(record)
}

/// Written whole or not at all, and on disk before this returns.
fn save(path: &Path, record: &Record) -> Result<(), String> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let fail = |e: std::io::Error| format!("the record {} could not be written: {}", path.display(), e);
    let body = serde_json::to_vec(record).map_err(|e| format!("the record could not be written: {}", e))?;
    let mut f = std::fs::File::create(&tmp).map_err(fail)?;
    f.write_all(&body).and_then(|_| f.sync_all()).map_err(fail)?;
    drop(f);
    std::fs::rename(&tmp, path).map_err(fail)
}

// ---- What to keep -----------------------------------------------------------

/// `path` as named in the repository.
fn shown(ws: &Path, path: &Path) -> String {
    path.strip_prefix(ws).unwrap_or(path).display().to_string()
}

fn link_refusal(ws: &Path, path: &Path, what: &str) -> String {
    format!("{} {}; see {}", shown(ws, path), what, MORE)
}

fn lower_parts(path: &Path) -> Vec<String> {
    path.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect()
}

fn is_inside(path: &Path, folder: &Path) -> bool {
    lower_parts(path).starts_with(&lower_parts(folder))
}

fn open_plain(ws: &Path, path: &Path) -> Result<(Item, About), String> {
    open_in_place(ws, path, Item::open)
}

/// Opens `path`, which is not a link, and asks the handle where it is: a folder
/// on the way must not have led anywhere else.
fn open_in_place(ws: &Path, path: &Path, open: fn(&Path) -> Result<Item, u32>) -> Result<(Item, About), String> {
    let item = open(path).map_err(|e| not_opened(&shown(ws, path), e))?;
    let about = item.about()?;
    if about.is_link {
        return Err(link_refusal(ws, path, LINK_FIX));
    }
    let top = Item::open_to_read(ws).map_err(|e| not_opened(&ws.display().to_string(), e))?;
    let asked = |item: &Item| {
        final_path(&item.as_file()).map(|p| lower_parts(&p)).map_err(|e| format!("{} could not be checked: {}", shown(ws, path), e))
    };
    let mut wanted = asked(&top)?;
    wanted.extend(as_windows_reads(path).components().skip(ws.components().count()).map(|c| c.as_os_str().to_string_lossy().to_lowercase()));
    if asked(&item)? != wanted {
        return Err(format!("{} was replaced just now: run the command again", shown(ws, path)));
    }
    Ok((item, about))
}

/// `path` as Windows reads it when it opens it (no dots or spaces at the end of
/// a name), with long names in place of short ones. It goes by names only: a
/// link on the way is not replaced by where it leads.
fn as_windows_reads(path: &Path) -> PathBuf {
    let plain = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut long = vec![0u16; 1024];
    // SAFETY: the path ends in zero and `long` is writable for the length given.
    let n = unsafe { GetLongPathNameW(wide(plain.as_os_str()).as_ptr(), long.as_mut_ptr(), long.len() as u32) } as usize;
    match n {
        0 => plain,
        n if n >= long.len() => plain,
        n => PathBuf::from(OsString::from_wide(&long[..n])),
    }
}

/// `path` as a path below the workspace, every step plain (never a link).
/// Missing folders are made when `make` is set, so that a command cannot.
fn resolve(ws: &Path, path: &Path, make: bool) -> Result<PathBuf, String> {
    let full = if path.is_absolute() { super::strip_verbatim_prefix(path) } else { ws.join(path) };
    if !is_inside(&full, ws) {
        return Err(format!("{} is not inside the workspace", path.display()));
    }
    let mut at = ws.to_path_buf();
    for c in full.components().skip(ws.components().count()) {
        let Component::Normal(name) = c else { return Err(format!("{} is not a plain path", path.display())) };
        at.push(name);
        match std::fs::symlink_metadata(&at) {
            Ok(_) => {}
            Err(e) if make && e.kind() == std::io::ErrorKind::NotFound => {
                // Made as a child of the folder that was checked, not by path.
                let above = at.parent().ok_or_else(|| format!("{} is not a plain path", path.display()))?;
                let (above, _) = open_in_place(ws, above, Item::open_to_read)?;
                // Under the name Windows reads, which is the one looked for next.
                let plain = as_windows_reads(&at);
                let name = plain.file_name().unwrap_or(name);
                make_folder(&above.as_file(), name).map_err(|e| format!("{} could not be made: {}", shown(ws, &at), e))?;
            }
            Err(e) => return Err(format!("{} could not be checked: {}", shown(ws, &at), e)),
        }
        open_plain(ws, &at)?;
    }
    Ok(at)
}

/// The items to make read-only and the folders that keep their names, each
/// list parents first.
struct Plan {
    read_only: Vec<PathBuf>,
    keep_name: Vec<PathBuf>,
}

fn plan(ws: &Path, map: &GitMap) -> Result<Plan, String> {
    let ws_parts = lower_parts(ws);
    let mut found = BTreeSet::new();
    for g in &map.git_dirs {
        found.insert(resolve(ws, g, false)?);
    }
    let covered = |set: &BTreeSet<PathBuf>, p: &Path| set.iter().any(|t| is_inside(p, t));
    for h in &map.hooks_dirs {
        let h = super::strip_verbatim_prefix(h);
        if !covered(&found, &h) {
            found.insert(resolve(ws, &h, true)?);
        }
    }
    for s in &map.submodule_dirs {
        let s = super::strip_verbatim_prefix(s);
        if !covered(&found, &s) {
            found.insert(resolve(ws, &s, false)?);
        }
    }
    for f in &map.files {
        let f = super::strip_verbatim_prefix(f);
        if covered(&found, &f) {
            continue;
        }
        if !f.file_name().is_some_and(|n| n.eq_ignore_ascii_case(".git")) {
            return Err(format!(
                "{} is a git settings file in the project: move it out of the project from a normal terminal (a file that `.git/config` includes can also go into .git)",
                shown(ws, &f)
            ));
        }
        found.insert(resolve(ws, &f, false)?);
    }
    if found.iter().any(|p| lower_parts(p) == ws_parts) {
        return Err("the workspace is itself a git folder: open the folder that holds it".into());
    }
    // Sorted, a folder comes before what is inside it; keeping it covers both.
    let mut read_only: Vec<PathBuf> = Vec::new();
    for p in found {
        if !read_only.iter().any(|t| is_inside(&p, t)) {
            read_only.push(p);
        }
    }
    let mut keep_name = BTreeSet::new();
    for p in &read_only {
        for above in p.ancestors().skip(1) {
            let parts = lower_parts(above);
            if parts.len() <= ws_parts.len() {
                break;
            }
            keep_name.insert(above.to_path_buf());
        }
    }
    Ok(Plan { read_only, keep_name: keep_name.into_iter().collect() })
}

struct Found {
    item: Item,
    about: About,
    path: PathBuf,
}

/// The item and everything in it, parents before children, except what is in
/// a git folder's `objects`. A link is listed as itself and never entered.
fn walk(top: &Path, max: usize, open: fn(&Path) -> Result<Item, u32>) -> Result<Vec<Found>, String> {
    let mut out = Vec::new();
    let mut queue = std::collections::VecDeque::from([top.to_path_buf()]);
    while let Some(path) = queue.pop_front() {
        let item = open(&path).map_err(|e| not_opened(&path.display().to_string(), e))?;
        let about = item.about()?;
        // Git's objects and Git LFS's are not listed or counted.
        let named = |p: &Path, name: &str| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name));
        let in_git_folder = |p: Option<&Path>| p.is_some_and(|g| g.join("HEAD").is_file());
        let objects = named(&path, "objects")
            && (in_git_folder(path.parent()) || path.parent().is_some_and(|l| named(l, "lfs") && in_git_folder(l.parent())));
        if about.is_dir && !about.is_link && !objects {
            let listed = |e: std::io::Error| format!("{} could not be listed: {}", path.display(), e);
            for e in std::fs::read_dir(&path).map_err(listed)? {
                queue.push_back(path.join(e.map_err(listed)?.file_name()));
            }
        }
        out.push(Found { item, about, path });
        if out.len() + queue.len() > max {
            return Err(format!(
                "{} holds more than {} files besides its objects: remove what does not belong there, from a normal terminal. If this repository is yours, run `git gc` in a normal terminal. If a command made it, look at its settings and hooks first, or remove it.",
                top.display(),
                max
            ));
        }
    }
    Ok(out)
}

/// A linked hook's target outside the workspace must give sandboxed programs
/// no way to change it. It is only read.
fn check_outside(target: &Path) -> Result<(), String> {
    let unread = |e: String| format!("leads to a place that could not be checked ({})", e);
    if let Some(parent) = target.parent() {
        let item = Item::open_to_read(parent).map_err(|e| unread(format!("error {}", e)))?;
        if deletes_children(&read_perms(&item).map_err(unread)?) {
            return Err("leads to a place sandboxed programs may replace".into());
        }
    }
    for f in walk(target, MAX_ITEMS, Item::open_to_read).map_err(unread)? {
        if read_perms(&f.item).map_err(unread)?.aces.iter().any(|a| lets_a_sandbox_change(a)) {
            return Err("leads to a place sandboxed programs may change".into());
        }
    }
    Ok(())
}

/// Whether any app container may delete or move what is in this folder.
fn deletes_children(folder: &Perms) -> bool {
    folder.aces.iter().any(|a| a[0] == ACE_ALLOWED && is_app_sid(&a[8..]) && mask_of(a) & DELETE_CHILD != 0)
}

/// Turn down what cannot be kept as it is. Nothing is changed here.
fn check(ws: &Path, plan: &Plan, map: &GitMap, max_items: usize) -> Result<(), String> {
    let hooks: Vec<PathBuf> = map.hooks_dirs.iter().map(|h| super::strip_verbatim_prefix(h)).collect();
    // File identity -> (its number of names, names seen, one of them).
    let mut files = BTreeMap::<String, (u32, u32, PathBuf)>::new();
    for top in &plan.read_only {
        let found = walk(top, max_items, Item::open)?;
        if !found[0].item.keeps_permissions() {
            return Err(format!("the drive of {} keeps no permissions", shown(ws, top)));
        }
        for f in found {
            let in_hooks = hooks.iter().any(|h| is_inside(&f.path, h));
            if f.about.is_link && in_hooks {
                let listed = map.link_targets.iter().find(|(l, _)| lower_parts(&super::strip_verbatim_prefix(l)) == lower_parts(&f.path));
                let Some((_, target)) = listed else {
                    return Err(link_refusal(ws, &f.path, &format!("appeared just now and {}", LINK_FIX)));
                };
                let target = super::strip_verbatim_prefix(target);
                if !is_inside(&target, ws) {
                    check_outside(&target).map_err(|why| format!("{} {}: replace it with a real copy from a normal terminal; see {}", shown(ws, &f.path), why, MORE))?;
                }
            }
            let settings = f.path.file_name().is_some_and(|n| SETTINGS_NAMES.iter().any(|s| n.eq_ignore_ascii_case(s)));
            if !f.about.is_dir && f.about.names > 1 && (in_hooks || settings) {
                let seen = files.entry(f.about.id.clone()).or_insert((f.about.names, 0, f.path.clone()));
                seen.1 += 1;
            }
            // What was set on the item itself does not change with the folder.
            let perms = read_perms(&f.item)?;
            if !f.about.is_link && own_entries(&perms).iter().any(|a| lets_a_sandbox_change(a)) {
                return Err(format!(
                    "{} has a permission of its own that lets sandboxed programs change it: remove it from a normal terminal (Properties > Security)",
                    shown(ws, &f.path)
                ));
            }
        }
    }
    if let Some((_, _, path)) = files.values().find(|(names, seen, _)| seen < names) {
        return Err(link_refusal(ws, path, SECOND_NAME_FIX));
    }
    for path in plan.read_only.iter().chain(&plan.keep_name) {
        let parent = path.parent().ok_or("a git folder has no folder above it")?;
        if deletes_children(&read_perms(&open_plain(ws, parent)?.0)?) {
            return Err(format!("sandboxed programs may delete anything in {}", parent.display()));
        }
    }
    for path in &plan.keep_name {
        let perms = read_perms(&open_plain(ws, path)?.0)?;
        if own_entries(&perms).iter().any(|a| lets_a_sandbox_change(a) && is_shared_app_sid(&a[8..])) {
            return Err(format!(
                "{} has a permission of its own that lets sandboxed programs change it: remove it from a normal terminal (Properties > Security)",
                shown(ws, path)
            ));
        }
    }
    Ok(())
}

// ---- Keeping ----------------------------------------------------------------

// A test stops the work at a numbered step, as if the gateway had died.
#[cfg(test)]
thread_local! {
    static STOP_AT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
const STOPPED: &str = "stopped by a test";

macro_rules! test_stop {
    ($step:expr) => {
        #[cfg(test)]
        if STOP_AT.with(|s| s.get()) == $step {
            return Err(STOPPED.to_string());
        }
    };
}

/// Whether another sandboxed command of this gateway's records is running.
fn others_are_running(journal: &Path, me: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(journal) else { return true };
    entries.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        name.strip_suffix(".run").is_some_and(|run| run != me && run_is_live(journal, run))
    })
}

/// The record of `path` was damaged: let it inherit again, without the run
/// entries and the copies it was left with. `was_protected`: it did not inherit
/// before either, and stays so.
fn repair(item: &Item, was_protected: bool) -> Result<(), String> {
    let now = read_perms(item)?;
    if !now.protected || !now.aces.iter().any(|a| looks_like_a_run_entry(a)) {
        return Ok(());
    }
    let own: Vec<_> = now.aces.iter().filter(|a| !looks_like_a_run_entry(a)).cloned().collect();
    if was_protected {
        return set_inheriting(item, true, &own);
    }
    set_inheriting(item, false, &own)?;
    let inherited: Vec<_> = read_perms(item)?.aces.iter().filter(|a| a[1] & INHERITED != 0).map(|a| as_own(a)).collect();
    let (only_own, _) = minus(&own, &inherited);
    set_inheriting(item, false, &only_own)
}

/// Record what `path` has, with one more run keeping it, and give its number.
/// `None`: it needs no change (it does not inherit already, and only has to
/// keep its name).
fn note_down(journal: &Path, scope: &mut RunScope, ws: &Path, path: &Path, kind: Kind) -> Result<Option<String>, String> {
    let (item, about) = open_plain(ws, path)?;
    // It is given back by this number if it is moved: that has to work.
    if !Item::open_by_id(&item, &about.id).is_ok_and(|i| i.about().is_ok_and(|a| a.id == about.id)) {
        return Err(format!("{} cannot be opened by its number, so it could not be given back", shown(ws, path)));
    }
    let name = scope.container().name().to_string();
    let file = find_record(journal, &about.id);
    let mut record = load(&file)?;
    if record.is_none() && damaged_path(&file).exists() {
        if others_are_running(journal, &name) {
            return Err(format!(
                "TOOL's record of {} was damaged: run the command again when no other sandboxed command is running",
                shown(ws, path)
            ));
        }
        repair(&item, is_marked(&file))?;
        std::fs::remove_file(damaged_path(&file)).map_err(|e| format!("a damaged record could not be removed: {}", e))?;
    }
    let current = read_perms(&item)?;
    if record.is_none() && current.protected {
        // A run entry that is recorded nowhere here: another TOOL with its
        // own data folder keeps it, and could let go at any time.
        if current.aces.iter().any(|a| looks_like_a_run_entry(a)) {
            return Err(format!(
                "another copy of TOOL is already keeping {} read-only; if none is running, open its Properties > Security > Advanced and choose Enable inheritance",
                shown(ws, path)
            ));
        }
        if kind == Kind::KeepName {
            return Ok(None);
        }
    }
    let mut record = record.take().unwrap_or(Record {
        version: RECORD_VERSION,
        path: path.to_path_buf(),
        id: about.id.clone(),
        kind,
        was_protected: current.protected,
        copied: if current.protected { Vec::new() } else { copies(&current) },
        holders: Vec::new(),
        sids: Vec::new(),
    });
    // The owner let it inherit again during another run.
    if !current.protected {
        record.was_protected = false;
        record.copied = copies(&current);
    }
    record.path = path.to_path_buf();
    // Held for a run by both rules: read-only covers keeping the name.
    if kind == Kind::ReadOnly {
        record.kind = Kind::ReadOnly;
    }
    record.holders.push(name);
    record.sids.push(sid_bytes(&scope.container().sid_string())?);
    // On disk before anything changes.
    let target = record_path(journal, &about.id, record.was_protected);
    save(&target, &record)?;
    if target != file {
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("the old record could not be removed: {e}")),
            _ => {}
        }
    }
    Ok(Some(about.id))
}

/// Put `path`, the item `id` that was recorded, in the kept state for the run
/// of `scope`.
fn apply(scope: &RunScope, ws: &Path, path: &Path, id: &str, kind: Kind, write: bool) -> Result<(), String> {
    let (item, about) = open_plain(ws, path)?;
    if about.id != id {
        return Err(format!("{} was replaced just now: run the command again", shown(ws, path)));
    }
    let sid = sid_bytes(&scope.container().sid_string())?;
    let current = read_perms(&item)?;
    let mut list: Vec<Vec<u8>> = match current.protected {
        true => current.aces.clone(),
        false => own_entries(&current).into_iter().chain(copies(&current)).collect(),
    };
    let both = if about.is_dir { OBJECT_INHERIT | CONTAINER_INHERIT } else { 0 };
    match kind {
        Kind::ReadOnly => list.push(entry_for(&sid, both, RUN_MASK)),
        Kind::KeepName if write => {
            list.push(entry_for(&sid, 0, KEEP_NAME_MASK));
            list.push(entry_for(&sid, both | INHERIT_ONLY, WRITE_MASK));
        }
        Kind::KeepName => list.push(entry_for(&sid, both, RUN_MASK)),
    }
    set_inheriting(&item, true, &list)?;
    Ok(())
}

/// Windows can pass over an item it may not change, without an error.
fn verify(ws: &Path, path: &Path) -> Result<(), String> {
    for f in walk(path, MAX_ITEMS, Item::open)? {
        if !f.about.is_link && read_perms(&f.item)?.aces.iter().any(|a| lets_a_sandbox_change(a)) {
            return Err(format!("{} could not be made read-only", shown(ws, &f.path)));
        }
    }
    Ok(())
}

// ---- Letting go --------------------------------------------------------------

/// The item a record names, wherever it is now. `None`: its volume says that
/// it no longer exists. Anything less certain is an error, and the record is
/// kept.
fn locate(record: &Record) -> Result<Option<Item>, String> {
    let at = record.path.display();
    match Item::open(&record.path) {
        Ok(item) if item.about()?.id == record.id => return Ok(Some(item)),
        Ok(_) | Err(ERROR_FILE_NOT_FOUND) | Err(ERROR_PATH_NOT_FOUND) => {}
        Err(e) => return Err(format!("{at} could not be opened (error {e})")),
    }
    // Moved: look it up by its number, on the volume it was on (the number
    // starts with the volume's).
    let volume = record
        .path
        .ancestors()
        .skip(1)
        .filter_map(|a| Item::open_to_read(a).ok())
        .find(|i| i.about().is_ok_and(|a| a.id.get(..17) == record.id.get(..17)));
    let Some(volume) = volume else { return Err(format!("the drive {at} was on is not there")) };
    match Item::open_by_id(&volume, &record.id) {
        Ok(item) if item.about()?.id == record.id => Ok(Some(item)),
        Err(ERROR_FILE_NOT_FOUND) | Err(ERROR_INVALID_PARAMETER) => Ok(None),
        Ok(_) => Err(format!("{at} could not be looked up by its number")),
        Err(e) => Err(format!("{at} could not be looked up (error {e})")),
    }
}

/// Let the item inherit again, and say what was done. Only an item as TOOL left
/// it is changed, and nothing from the record is ever added to it.
fn restore(record: &Record, item: &Item) -> Result<&'static str, String> {
    let now = read_perms(item)?;
    if !now.protected || !now.aces.iter().any(|a| is_for(a, &record.sids)) {
        return Ok("it was changed since; nothing done");
    }
    let own: Vec<_> = now.aces.iter().filter(|a| !is_for(a, &record.sids)).cloned().collect();
    if record.was_protected {
        set_inheriting(item, true, &own)?;
        return Ok("restored");
    }
    let (left, missing) = minus(&own, &record.copied);
    if missing == 0 {
        set_inheriting(item, false, &left)?;
        return Ok("restored");
    }
    // The owner took entries out: what the owner left stays.
    set_inheriting(item, true, &own)?;
    tracing::warn!(
        folder = %record.path.display(),
        "Left without inheritance: permission entries were removed from it while a sandboxed command ran"
    );
    Ok("left without inheritance, as entries were removed from it")
}
/// Drop `run`, and every holder that is gone, from the record. The last one
/// out lets the item inherit again and removes the record.
fn release(journal: &Path, file: &Path, run: Option<&str>) -> Result<String, String> {
    let Some(mut record) = load(file)? else { return Ok(format!("{}: nothing recorded", file.display())) };
    let before = record.holders.clone();
    record.holders.retain(|h| Some(h.as_str()) != run && run_is_live(journal, h));
    let at = record.path.display().to_string();
    if record.holders.is_empty() {
        #[cfg(test)]
        if STOP_AT.with(|s| s.get()) == 4 {
            return Err(STOPPED.to_string());
        }
        let done = match locate(&record)? {
            Some(item) => restore(&record, &item)?,
            None => "it is gone; nothing done",
        };
        std::fs::remove_file(file).map_err(|e| format!("the record of {} could not be removed: {}", at, e))?;
        return Ok(format!("{}: {}", at, done));
    }
    if record.holders != before {
        save(file, &record)?;
        // Take the departed runs' entries off.
        let mut gone = Vec::new();
        for name in before.iter().filter(|h| !record.holders.contains(h)) {
            gone.push(sid_bytes(&AppContainer::derive(name)?.sid_string())?);
        }
        if let Some(item) = locate(&record)? {
            let now = read_perms(&item)?;
            if now.protected {
                let aces: Vec<_> = now.aces.iter().filter(|a| !is_for(a, &gone)).cloned().collect();
                set_inheriting(&item, true, &aces)?;
            }
        }
    }
    Ok(format!("{}: still kept for another run", at))
}

/// What one run keeps; let go of when dropped.
struct Held {
    journal: PathBuf,
    run: String,
    /// The numbers of the recorded items.
    records: Vec<String>,
}

impl Drop for Held {
    fn drop(&mut self) {
        let _lock = match acl_lock() {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(error = %e, "Git folders are restored at the next start");
                return;
            }
        };
        for id in &self.records {
            if let Err(e) = release(&self.journal, &find_record(&self.journal, id), Some(&self.run)) {
                tracing::warn!(error = %e, "A git folder could not be restored yet; it will be retried at the next start");
            }
        }
    }
}

/// A test's stop leaves everything as it is, like a gateway that died.
#[cfg_attr(not(test), allow(unused_variables))] // Dropping it lets go.
fn stopped(held: Held, e: String) -> String {
    #[cfg(test)]
    if e == STOPPED {
        std::mem::forget(held);
    }
    e
}

/// Keep the git folders that `map` lists read-only for the run of `scope`,
/// until no process of that run is left. Call before the workspace grant.
/// `write` says whether the run gets to write in the workspace; `private` are
/// TOOL's own folders. On an error nothing is to be run.
pub(crate) fn hold(scope: &mut RunScope, map: &GitMap, write: bool, private: &[PathBuf]) -> Result<(), String> {
    hold_inner(scope, map, write, private, MAX_ITEMS).map_err(|why| git_map::refused(&why))
}

fn hold_inner(scope: &mut RunScope, map: &GitMap, write: bool, private: &[PathBuf], max_items: usize) -> Result<(), String> {
    let ws = super::strip_verbatim_prefix(&map.workspace);
    let journal = scope.journal_dir()?;
    let holds_tool_data = |dir: &PathBuf| {
        let real = std::fs::canonicalize(dir).map(|p| super::strip_verbatim_prefix(&p)).unwrap_or_else(|_| dir.clone());
        is_inside(&real, &ws)
    };
    if private.iter().chain(std::iter::once(&journal)).any(holds_tool_data) {
        return Err("the workspace holds TOOL's data folder: choose another workspace".into());
    }
    if map.git_dirs.is_empty() && map.hooks_dirs.is_empty() && map.submodule_dirs.is_empty() && map.files.is_empty() {
        return Ok(());
    }
    let mut held = Held { journal: journal.clone(), run: scope.container().name().to_string(), records: Vec::new() };
    let lock = acl_lock()?;
    let plan = plan(&ws, map)?;
    check(&ws, &plan, map, max_items)?;
    let targets: Vec<(&PathBuf, Kind)> = plan
        .read_only
        .iter()
        .map(|p| (p, Kind::ReadOnly))
        .chain(plan.keep_name.iter().map(|p| (p, Kind::KeepName)))
        .collect();
    let mut change = Vec::new();
    for &(path, kind) in &targets {
        match note_down(&journal, scope, &ws, path, kind) {
            // Listed first: a failure part-way is undone when `held` goes.
            Ok(Some(id)) => {
                held.records.push(id.clone());
                change.push((path, kind, id));
            }
            Ok(None) => {}
            Err(e) => return Err(stopped(held, e)),
        }
    }
    // The folders that keep their names are let go of first, parents first.
    held.records.sort_by_key(|id| !load(&find_record(&journal, id)).ok().flatten().is_some_and(|r| r.kind == Kind::KeepName));
    let done = (|| -> Result<(), String> {
        test_stop!(1);
        scope.mark_holding()?;
        test_stop!(2);
        for (path, kind, id) in &change {
            apply(scope, &ws, path, id, *kind, write)?;
            test_stop!(3);
        }
        for (path, kind, _) in &change {
            if *kind == Kind::ReadOnly {
                verify(&ws, path)?;
            }
        }
        Ok(())
    })();
    if let Err(e) = done {
        return Err(stopped(held, e));
    }
    drop(lock);
    scope.keep_until_ended(held);
    Ok(())
}

/// Entries and records that runs of a gateway that died left behind go
/// first, so that they are not taken for the owner's.
pub(crate) fn clean_up_left_overs(journal: &Path) {
    for line in recover_stale_runs(journal) {
        tracing::info!(detail = %line, "Sandbox: cleaned up after an earlier run");
    }
}

/// Whether an item still has a record (one that could not be used yet, or
/// one a live run holds): run cleanup leaves it to that record.
pub(super) fn recorded(journal: &Path) -> impl Fn(&Path) -> bool {
    let ids: BTreeSet<String> = std::fs::read_dir(journal)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| id_in_name(&e.file_name().to_string_lossy()).map(str::to_string))
        .collect();
    move |path| !ids.is_empty() && Item::open_to_read(path).ok().and_then(|i| i.about().ok()).is_some_and(|a| ids.contains(&a.id))
}

/// At start: restore for runs whose gateway is gone. Returns one line per
/// record looked at.
pub(crate) fn recover(journal: &Path) -> Vec<String> {
    let mut log = Vec::new();
    let Ok(rd) = std::fs::read_dir(journal) else { return log };
    let _lock = match acl_lock() {
        Ok(l) => l,
        Err(e) => return vec![e],
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(RECORD_PREFIX) || !name.ends_with(RECORD_SUFFIX) {
            continue;
        }
        match release(journal, &entry.path(), None) {
            Ok(line) => log.push(line),
            Err(e) => log.push(format!("{}: kept for the next start ({})", name, e)),
        }
    }
    log
}

#[cfg(test)]
mod tests {
    //! Permissions are changed only on temporary folders these tests make,
    //! and only through the code under test.
    use super::super::win_appcontainer::new_run_name;
    use super::super::{launch_in_appcontainer, strip_verbatim_prefix, OutputTail, SandboxMode};
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    /// These tests make AppContainer profiles and run recovery; one at a time.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn timeout() -> Duration {
        Duration::from_secs(if std::env::var("CI").as_deref() == Ok("true") { 120 } else { 60 })
    }

    struct Repo {
        _dir: tempfile::TempDir,
        ws: PathBuf,
        journal: PathBuf,
    }

    fn put(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// The smallest layout that counts as a git folder, with one hook.
    fn git_folder(g: &Path, config: &str) {
        put(&g.join("HEAD"), "ref: refs/heads/main\n");
        put(&g.join("config"), config);
        put(&g.join("hooks").join("pre-commit"), "HOOK\n");
        std::fs::create_dir_all(g.join("objects").join("info")).unwrap();
        std::fs::create_dir_all(g.join("refs")).unwrap();
    }

    fn folder() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).map(|p| strip_verbatim_prefix(&p)).unwrap();
        let ws = root.join("ws");
        put(&ws.join("inside.txt"), "IN\n");
        Repo { journal: root.join("journal"), ws, _dir: dir }
    }

    /// A workspace that is a repository.
    fn repo() -> Repo {
        let r = folder();
        git_folder(&r.ws.join(".git"), "[core]\n\tbare = false\n");
        settle(&r);
        r
    }

    /// Repositories below the workspace, a hooks folder in the work tree and a
    /// submodule's `.git` file.
    fn nested_repo() -> Repo {
        let r = folder();
        git_folder(&r.ws.join("a").join("b").join(".git"), "[core]\n\thooksPath = ../.husky/_\n");
        put(&r.ws.join("a").join(".husky").join("_").join("pre-commit"), "H\n");
        put(&r.ws.join("a").join("b").join("old.txt"), "old\n");
        std::fs::create_dir_all(r.ws.join("a").join("empty")).unwrap();
        std::fs::create_dir_all(r.ws.join("plain")).unwrap();
        git_folder(&r.ws.join(".git"), "");
        git_folder(&r.ws.join(".git").join("modules").join("lib"), "");
        put(&r.ws.join("vendor").join("lib").join(".git"), "gitdir: ../../.git/modules/lib\n");
        settle(&r);
        r
    }

    /// What is recorded and changed is where its path says it is. A folder on
    /// the way that leads elsewhere is told by asking the open item.
    #[test]
    fn a_folder_reached_through_a_link_is_refused() {
        let r = folder();
        put(&r.ws.join("kept").join("hooks").join("pre-commit"), "H\n");
        put(&r.ws.join("other").join("hooks").join("pre-commit"), "O\n");
        let planned = r.ws.join("sub").join("hooks");
        std::fs::rename(r.ws.join("kept"), r.ws.join("sub")).unwrap();
        assert!(open_plain(&r.ws, &planned).is_ok());
        // Letter case is not another place.
        assert!(open_plain(&r.ws, &r.ws.join("SUB").join("Hooks")).is_ok());
        std::fs::rename(r.ws.join("sub"), r.ws.join("kept")).unwrap();
        let st = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .args([r.ws.join("sub"), r.ws.join("other")])
            .output()
            .unwrap();
        assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
        let said = open_plain(&r.ws, &planned).map(|_| ()).unwrap_err();
        assert!(said.ends_with("was replaced just now: run the command again"), "{said}");
    }

    /// Windows reads `hooks.` as `hooks`, and a short name as its long one: a
    /// `core.hooksPath` written so names the same folder, and is kept.
    #[test]
    fn a_hooks_path_spelled_another_way_is_kept() {
        extern "system" {
            fn GetShortPathNameW(long: *const u16, short: *mut u16, length: u32) -> u32;
        }
        let _serial = serial();
        let long_name = "a long folder of hooks";
        let mut cases = vec![("a dot at the end", "kept/hooks.".to_string()), ("a space at the end", "\"kept/hooks \"".to_string())];
        cases.extend([("missing, a dot at the end", "made.".to_string()), ("below a dot", "kept./new".to_string())]);
        let mut failed = Vec::new();
        for short in [false, true].into_iter().take(cases.len()) {
            let r = folder();
            put(&r.ws.join("kept").join("hooks").join("pre-commit"), "H\n");
            put(&r.ws.join(long_name).join("pre-commit"), "H\n");
            git_folder(&r.ws.join(".git"), "");
            settle(&r);
            if short {
                let mut name = vec![0u16; 1024];
                // SAFETY: the path ends in zero and `name` is writable.
                let n = unsafe { GetShortPathNameW(wide(r.ws.join(long_name).as_os_str()).as_ptr(), name.as_mut_ptr(), 1024) };
                let name = PathBuf::from(String::from_utf16_lossy(&name[..n as usize]));
                let name = name.file_name().unwrap().to_string_lossy().into_owned();
                if !name.contains('~') {
                    println!("HOOKS_PATH_PROBE a short name -> not tried: no short names on this drive");
                    break;
                }
                cases = vec![("a short name", name)];
            }
            for (what, value) in &cases {
                std::fs::write(r.ws.join(".git").join("config"), format!("[core]\n\thooksPath = {value}\n")).unwrap();
                let mut scope = granted(&r, true);
                let result = keep(&mut scope, &r, true);
                println!("HOOKS_PATH_PROBE {what} {value:?} -> {result:?}");
                if result.is_err() {
                    failed.push(*what);
                }
                drop(scope);
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    /// A run that keeps nothing: the workspace grant itself rewrites how
    /// entries are marked in a new temporary folder.
    fn settle(r: &Repo) {
        drop(granted(r, true));
    }

    fn granted(r: &Repo, write: bool) -> RunScope {
        let mut scope = RunScope::begin(&r.journal, &new_run_name(), &r.ws).unwrap();
        scope.grant(write).unwrap();
        scope
    }

    fn keep(scope: &mut RunScope, r: &Repo, write: bool) -> Result<(), String> {
        hold(scope, &git_map::scan(&r.ws)?, write, &[])
    }

    /// A run as the launcher makes it: kept first, then the grant.
    fn start_mode(r: &Repo, write: bool) -> RunScope {
        let mut scope = RunScope::begin(&r.journal, &new_run_name(), &r.ws).unwrap();
        keep(&mut scope, r, write).unwrap();
        scope.grant(write).unwrap();
        scope
    }

    fn start(r: &Repo) -> RunScope {
        start_mode(r, true)
    }

    fn perms(p: &Path) -> Perms {
        read_perms(&Item::open(p).unwrap()).unwrap()
    }

    type Snapshot = BTreeMap<PathBuf, (bool, Vec<Vec<u8>>)>;

    /// Protection and entries of everything from `root` down, by relative path.
    fn entries(root: &Path) -> Snapshot {
        fn add(root: &Path, p: &Path, out: &mut Snapshot) {
            if p.file_name().is_some_and(|n| n == "helper.exe") {
                return;
            }
            let now = perms(p);
            out.insert(p.strip_prefix(root).unwrap().to_path_buf(), (now.protected, now.aces));
            if std::fs::symlink_metadata(p).unwrap().is_dir() {
                for e in std::fs::read_dir(p).unwrap() {
                    add(root, &e.unwrap().path(), out);
                }
            }
        }
        let mut out = BTreeMap::new();
        add(root, root, &mut out);
        out
    }

    fn records(journal: &Path) -> usize {
        std::fs::read_dir(journal).map(|rd| rd.flatten().filter(|e| e.file_name().to_string_lossy().ends_with(RECORD_SUFFIX)).count()).unwrap_or(0)
    }

    fn record_of(r: &Repo, p: &Path) -> PathBuf {
        find_record(&r.journal, &Item::open(p).unwrap().about().unwrap().id)
    }

    fn system32() -> PathBuf {
        PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())).join("System32")
    }

    fn in_run(scope: &RunScope, ws: &Path, program: &Path, line: &str, extra: &[(&str, &str)]) -> (Option<i32>, String) {
        let mut env: Vec<(String, String)> = ["SystemRoot", "LOCALAPPDATA"]
            .iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
            .collect();
        env.push(("PATH".into(), system32().display().to_string()));
        env.push(("TEMP".into(), ws.display().to_string()));
        env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let tail = OutputTail::new(64 * 1024);
        let out = scope
            .container()
            .run_opts(program, line, ws, &env, timeout(), &AtomicBool::new(false), &tail)
            .expect("launch");
        (out.exit_code, format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }

    fn cmd(scope: &RunScope, ws: &Path, line: &str) -> (Option<i32>, String) {
        in_run(scope, ws, &system32().join("cmd.exe"), &format!("cmd.exe /D /C {}", line), &[])
    }

    /// cmd's `dir` and `del` do not work in a container, so listing, deleting,
    /// renaming and the kinds of access are tried by a copy of this program.
    fn helper(scope: &RunScope, ws: &Path, which: &str) -> String {
        let exe = ws.join("helper.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let line = format!("helper.exe --exact sandbox::git_hooks_hold::tests::{which} --ignored --nocapture --test-threads=1");
        let (code, out) = in_run(scope, ws, &exe, &line, &[("HOOKS_HELPER", "1")]);
        assert_eq!(code, Some(0), "{}", out);
        out
    }

    const ACCESS: [(&str, u32); 8] = [
        ("read", 0x1),
        ("write", 0x2),
        ("append", 0x4),
        ("write-attributes", 0x100),
        ("delete-child", 0x40),
        ("delete", 0x0001_0000),
        ("write-dac", WRITE_DAC),
        ("write-owner", 0x0008_0000),
    ];
    const LOOKED_AT: [&str; 4] = [r".git", r".git\config", r".git\hooks\pre-commit", r".git\refs"];

    #[test]
    #[ignore = "helper; run inside the sandbox by other tests"]
    fn access_helper() {
        if std::env::var("HOOKS_HELPER").is_err() {
            return;
        }
        println!();
        for p in LOOKED_AT {
            for (name, access) in ACCESS {
                let w = wide(std::ffi::OsStr::new(p));
                let h = unsafe {
                    CreateFileW(w.as_ptr(), access, SHARE_ALL, ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, ptr::null_mut())
                };
                println!("ACCESS {} {} {}", p, name, if h == INVALID_HANDLE { "refused" } else { "open" });
                if h != INVALID_HANDLE {
                    unsafe {
                        CloseHandle(h);
                    }
                }
            }
        }
        let gone = std::fs::remove_file(r".git\hooks\pre-commit").is_ok();
        println!("DELETE {}", if gone { "done" } else { "refused" });
    }

    const RENAMES: [(&str, &str); 5] = [("a", "a2"), (r"a\b", r"a\b2"), (r"a\b", "b2"), ("a", r"plain\a"), (r"a\.husky", r"a\.husky2")];

    #[test]
    #[ignore = "helper; run inside the sandbox by other tests"]
    fn rename_helper() {
        if std::env::var("HOOKS_HELPER").is_err() {
            return;
        }
        println!();
        for (from, to) in RENAMES {
            let done = std::fs::rename(from, to).is_ok();
            if done {
                std::fs::rename(to, from).unwrap();
            }
            println!("RENAME {from} {to} {}", if done { "done" } else { "refused" });
        }
        println!("REMOVE {}", if std::fs::remove_dir(r"a\empty").is_ok() { "done" } else { "refused" });
        // What is in those folders stays as writable as before.
        let works = std::fs::write(r"a\b\new.txt", "x").is_ok()
            && std::fs::create_dir_all(r"a\b\made\deeper").is_ok()
            && std::fs::rename(r"a\b\made", r"a\b\made2").is_ok()
            && std::fs::remove_dir_all(r"a\b\made2").is_ok()
            && std::fs::rename(r"a\b\old.txt", r"a\b\old2.txt").is_ok()
            && std::fs::remove_file(r"a\b\old2.txt").is_ok();
        println!("CONTENT {}", if works { "writable" } else { "refused" });
    }

    /// Names, contents and read-only marks of everything in the workspace
    /// except the helper.
    fn state(ws: &Path) -> Vec<String> {
        fn walk(p: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
                let md = e.metadata().unwrap();
                if md.is_dir() {
                    out.push(format!("{}/", e.path().display()));
                    walk(&e.path(), out);
                } else if e.file_name() != "helper.exe" {
                    let text = std::fs::read_to_string(e.path()).unwrap_or_default();
                    out.push(format!("{} {} {:?}", e.path().display(), md.permissions().readonly(), text));
                }
            }
        }
        let mut out = Vec::new();
        walk(ws, &mut out);
        out.sort();
        out
    }

    // ---- What a sandboxed command can do ---------------------------------

    const CHANGES: [&str; 12] = [
        r"echo x>.git\config",
        r"echo x>>.git\config",
        r"echo x>.git\new",
        r"echo x>.git\hooks\new",
        r"copy /y inside.txt .git\hooks\pre-commit",
        r"ren .git\config other",
        r"ren .git .git2",
        r"move .git moved",
        r"rmdir /s /q .git\refs",
        r"mkdir .git\made",
        r"mklink /h other.lnk .git\config",
        r"attrib +r .git\config",
    ];

    #[test]
    fn a_run_reads_the_git_folder_and_cannot_change_it() {
        let _serial = serial();
        // Control: without the rule each of these changes something.
        for line in CHANGES {
            let r = repo();
            let scope = granted(&r, true);
            let before = state(&r.ws);
            let (mut code, mut out) = cmd(&scope, &r.ws, line);
            // Another program may hold a file of the fresh folder for a moment.
            for _ in 1..10 {
                if code == Some(0) || state(&r.ws) != before {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
                (code, out) = cmd(&scope, &r.ws, line);
            }
            assert_ne!(state(&r.ws), before, "control did nothing: {} {:?} {}", line, code, out);
        }
        let r = repo();
        let out = helper(&granted(&r, true), &r.ws, "access_helper");
        assert!(out.contains("DELETE done") && out.contains(r"ACCESS .git\config write open"), "{}", out);

        let r = repo();
        let scope = start(&r);
        let before = state(&r.ws);
        for line in [r"type .git\config", r"type .git\hooks\pre-commit"] {
            let (code, out) = cmd(&scope, &r.ws, line);
            assert_eq!(code, Some(0), "{}: {}", line, out);
        }
        for line in CHANGES {
            let (_, out) = cmd(&scope, &r.ws, line);
            assert_eq!(state(&r.ws), before, "changed by: {} {}", line, out);
        }
        let out = helper(&scope, &r.ws, "access_helper");
        assert!(out.contains("DELETE refused"), "{}", out);
        for p in LOOKED_AT {
            for (name, _) in ACCESS {
                let want = if name == "read" { "open" } else { "refused" };
                assert!(out.contains(&format!("ACCESS {} {} {}", p, name, want)), "{} {}: {}", p, name, out);
            }
        }
        assert_eq!(state(&r.ws), before);
        // The work tree stays writable.
        cmd(&scope, &r.ws, "echo y>made.txt");
        assert!(r.ws.join("made.txt").exists());
    }

    /// Handles as an editor or a file watcher keeps them: a file open without
    /// sharing its removal, and open folders.
    fn open_as_other_programs_do(ws: &Path) -> Vec<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        let mut open = vec![std::fs::OpenOptions::new().read(true).share_mode(1).open(ws.join("a").join("b").join("old.txt")).unwrap()];
        for folder in [ws.join("a"), ws.join("a").join("b"), ws.join("a").join("b").join(".git")] {
            open.push(std::fs::OpenOptions::new().access_mode(0x1).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(folder).unwrap());
        }
        open
    }

    #[test]
    fn folders_above_a_git_folder_keep_their_names() {
        let _serial = serial();
        // Control: without the rule every folder above can be moved.
        let r = nested_repo();
        let out = helper(&granted(&r, true), &r.ws, "rename_helper");
        for (from, to) in RENAMES {
            assert!(out.contains(&format!("RENAME {from} {to} done")), "control: {}", out);
        }
        assert!(out.contains("REMOVE done") && out.contains("CONTENT writable"), "control: {}", out);

        let r = nested_repo();
        // The empty folder is above nothing: a repository is put in it.
        git_folder(&r.ws.join("a").join("empty").join("in").join(".git"), "");
        std::fs::rename(r.ws.join("a").join("empty").join("in"), r.ws.join("a").join("in")).unwrap();
        settle(&r);
        let scope = start(&r);
        // All handles of the test are closed here: any open one below a folder
        // would itself keep that folder's name.
        let out = helper(&scope, &r.ws, "rename_helper");
        for (from, to) in RENAMES {
            assert!(out.contains(&format!("RENAME {from} {to} refused")), "{}", out);
        }
        assert!(out.contains("CONTENT writable"), "{}", out);
    }

    #[test]
    fn open_handles_of_other_programs_do_not_stop_the_rule_or_its_end() {
        let _serial = serial();
        let r = nested_repo();
        let before = entries(&r.ws);
        let open = open_as_other_programs_do(&r.ws);
        let scope = start(&r);
        let (_, out) = cmd(&scope, &r.ws, r"echo x>>a\b\.git\config");
        assert_eq!(std::fs::read_to_string(r.ws.join(r"a\b\.git\config")).unwrap(), "[core]\n\thooksPath = ../.husky/_\n", "{out}");
        drop(scope);
        assert_eq!(entries(&r.ws), before);
        assert_eq!(records(&r.journal), 0);
        drop(open);
    }

    // ---- The owner ---------------------------------------------------------

    fn git(folder: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid", "-c", "core.hooksPath=", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(folder)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
    }

    fn owner_works(ws: &Path, mark: &str) {
        git(ws, &["config", "tool.mark", mark]);
        git(ws, &["config", "extensions.worktreeConfig", "true"]);
        git(ws, &["config", "--worktree", "tool.other", mark]);
        std::fs::write(ws.join(format!("{mark}.txt")), mark).unwrap();
        git(ws, &["add", "."]);
        git(ws, &["commit", "-m", mark]);
        git(ws, &["branch", "gone"]);
        git(ws, &["branch", "-D", "gone"]);
        git(ws, &["gc", "--quiet"]);
        std::fs::rename(ws.join(".git"), ws.join(".git-moved")).unwrap();
        std::fs::rename(ws.join(".git-moved"), ws.join(".git")).unwrap();
    }

    #[test]
    fn the_owner_uses_git_during_a_run_and_after_the_gateway_died() {
        let _serial = serial();
        let r = folder();
        git(&r.ws, &["init", "--quiet"]);
        git(&r.ws, &["add", "."]);
        git(&r.ws, &["commit", "-m", "first"]);
        settle(&r);
        let scope = start(&r);
        owner_works(&r.ws, "during");
        // The settings written meanwhile are read-only too.
        let before = std::fs::read(r.ws.join(".git").join("config")).unwrap();
        for line in [r"echo x>>.git\config", r"echo x>>.git\config.worktree", r"echo x>.git\hooks\new"] {
            cmd(&scope, &r.ws, line);
        }
        assert_eq!(std::fs::read(r.ws.join(".git").join("config")).unwrap(), before);
        assert!(!r.ws.join(".git").join("hooks").join("new").exists());
        scope.simulate_crash();
        owner_works(&r.ws, "after-death");
        recover_stale_runs(&r.journal);
        owner_works(&r.ws, "after-recovery");
        assert_eq!(records(&r.journal), 0);
        assert!(!perms(&r.ws.join(".git")).protected);
        assert!(!perms(&r.ws.join(".git").join("config")).protected);
    }

    // ---- Restoring -----------------------------------------------------------

    #[test]
    fn permissions_are_restored_exactly() {
        let _serial = serial();
        for r in [repo(), nested_repo()] {
            let before = entries(&r.ws);
            for write in [true, false] {
                let scope = start_mode(&r, write);
                assert!(perms(&r.ws.join(".git")).protected);
                drop(scope);
                assert_eq!(entries(&r.ws), before, "write: {write}");
                assert_eq!(records(&r.journal), 0);
            }
        }
    }

    #[test]
    fn a_gateway_that_dies_at_any_step_is_recovered() {
        let _serial = serial();
        for step in 1..=4u8 {
            let r = nested_repo();
            let original = entries(&r.ws);
            let mut scope = RunScope::begin(&r.journal, &new_run_name(), &r.ws).unwrap();
            STOP_AT.with(|s| s.set(step));
            let kept = keep(&mut scope, &r, true);
            if step < 4 {
                assert!(kept.unwrap_err().contains(STOPPED), "step {}", step);
            } else {
                kept.unwrap();
                scope.grant(true).unwrap();
                scope.drop_holds();
            }
            STOP_AT.with(|s| s.set(0));
            scope.simulate_crash();
            assert!(records(&r.journal) > 0, "step {}: no record", step);
            recover_stale_runs(&r.journal);
            assert_eq!(entries(&r.ws), original, "step {}", step);
            assert_eq!(records(&r.journal), 0, "step {}", step);
            recover_stale_runs(&r.journal);
            assert_eq!(entries(&r.ws), original, "step {}, again", step);
        }
    }

    #[test]
    fn what_a_dead_run_left_does_not_stop_the_next_one() {
        let _serial = serial();
        let r = nested_repo();
        let original = entries(&r.ws);
        start(&r).simulate_crash();
        clean_up_left_overs(&r.journal);
        drop(start(&r));
        assert_eq!(entries(&r.ws), original);
        assert_eq!(records(&r.journal), 0);
    }

    #[test]
    fn two_runs_keep_until_the_last_one_ends() {
        let _serial = serial();
        for (first_writes, second_writes) in [(true, true), (true, false), (false, true)] {
            for first_ends_first in [true, false] {
                let case = format!("{first_writes} {second_writes} {first_ends_first}");
                let r = nested_repo();
                let original = entries(&r.ws);
                let a = start_mode(&r, first_writes);
                let b = start_mode(&r, second_writes);
                let (first, second, writes) = if first_ends_first { (a, b, second_writes) } else { (b, a, first_writes) };
                let listed = || {
                    let names = std::fs::read_dir(&r.journal).unwrap().map(|e| e.unwrap().file_name());
                    names.filter(|n| n.to_string_lossy().ends_with(".run")).count()
                };
                drop(first);
                assert_eq!(listed(), 1, "{case}: the run that ended is still listed");
                let (code, out) = cmd(&second, &r.ws, r"type a\b\.git\config");
                assert_eq!(code, Some(0), "{case}: {out}");
                cmd(&second, &r.ws, r"echo x>a\b\.git\new");
                assert!(!r.ws.join(r"a\b\.git\new").exists(), "{case}");
                cmd(&second, &r.ws, r"echo x>a\b\made.txt");
                assert_eq!(r.ws.join(r"a\b\made.txt").exists(), writes, "{case}");
                if writes {
                    std::fs::remove_file(r.ws.join(r"a\b\made.txt")).unwrap();
                }
                drop(second);
                assert_eq!(entries(&r.ws), original, "{case}");
                assert_eq!(records(&r.journal), 0, "{case}");
            }
        }
    }

    #[test]
    fn a_run_that_starts_while_another_ends_is_kept_too() {
        let _serial = serial();
        let r = nested_repo();
        let original = entries(&r.ws);
        for i in 0..12 {
            let ending = start(&r);
            let next = std::thread::scope(|s| {
                let end = s.spawn(move || drop(ending));
                let next = start(&r);
                end.join().unwrap();
                next
            });
            assert!(perms(&r.ws.join(r"a\b\.git")).protected && perms(&r.ws.join("a")).protected, "round {i}");
            drop(next);
            assert_eq!(entries(&r.ws), original, "round {i}");
        }
    }

    #[test]
    fn a_folder_the_owner_renames_is_restored_where_it_is() {
        let _serial = serial();
        let r = nested_repo();
        let before = entries(&r.ws.join("a"));
        let scope = start(&r);
        std::fs::rename(r.ws.join("a"), r.ws.join("renamed")).unwrap();
        // A new folder under the old name is not touched.
        std::fs::create_dir_all(r.ws.join("a")).unwrap();
        drop(scope);
        assert_eq!(entries(&r.ws.join("renamed")), before);
        assert!(!perms(&r.ws.join("a")).protected);
        assert_eq!(records(&r.journal), 0);
    }

    #[test]
    fn a_record_changes_only_a_folder_as_tool_left_it() {
        let _serial = serial();
        let r = repo();
        let g = r.ws.join(".git");
        let container = sid_bytes("S-1-15-2-1-2-3-4-5-6-7").unwrap();
        let owner_only: Vec<_> = copies(&perms(&g));
        // A folder the owner keeps from inheriting, and one that inherits.
        for protected in [true, false] {
            set_inheriting(&Item::open(&g).unwrap(), protected, &if protected { owner_only.clone() } else { Vec::new() }).unwrap();
            let before = entries(&r.ws);
            let mut written = Record {
                version: RECORD_VERSION,
                path: g.clone(),
                id: Item::open(&g).unwrap().about().unwrap().id,
                kind: Kind::ReadOnly,
                was_protected: false,
                copied: owner_only.clone(),
                holders: Vec::new(),
                sids: vec![container.clone()],
            };
            std::fs::create_dir_all(&r.journal).unwrap();
            save(&record_of(&r, &g), &written).unwrap();
            recover(&r.journal);
            assert_eq!(entries(&r.ws), before, "protected: {protected}");
            assert_eq!(records(&r.journal), 0);
            // Identifiers that are not one app container make it damaged.
            written.sids = owner_only.iter().map(|a| a[8..].to_vec()).collect();
            save(&record_of(&r, &g), &written).unwrap();
            recover(&r.journal);
            assert_eq!(entries(&r.ws), before, "protected: {protected}");
            assert!(damaged_path(&record_of(&r, &g)).exists());
            std::fs::remove_file(damaged_path(&record_of(&r, &g))).unwrap();
        }
    }

    #[test]
    fn a_damaged_record_is_set_aside_and_the_folder_repaired() {
        let _serial = serial();
        let r = nested_repo();
        let original = entries(&r.ws);
        start(&r).simulate_crash();
        for e in std::fs::read_dir(&r.journal).unwrap().flatten() {
            if e.file_name().to_string_lossy().ends_with(RECORD_SUFFIX) {
                std::fs::write(e.path(), "{ not a record").unwrap();
            }
        }
        clean_up_left_overs(&r.journal);
        drop(start(&r));
        assert_eq!(entries(&r.ws), original);
        assert_eq!(records(&r.journal), 0);

        // While another command runs, the folder is left and the message says what to do.
        let other = folder();
        let mut running = RunScope::begin(&r.journal, &new_run_name(), &other.ws).unwrap();
        running.grant(false).unwrap();
        std::fs::write(damaged_path(&record_of(&r, &r.ws.join(".git"))), "x").unwrap();
        let mut scope = RunScope::begin(&r.journal, &new_run_name(), &r.ws).unwrap();
        let said = keep(&mut scope, &r, true).unwrap_err();
        assert!(said.contains("run the command again when no other sandboxed command is running"), "{said}");
    }

    fn set_record(file: &Path, change: impl Fn(&mut serde_json::Value)) {
        let mut body: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        change(&mut body);
        std::fs::write(file, serde_json::to_vec(&body).unwrap()).unwrap();
    }

    #[test]
    fn a_record_stays_until_its_volume_says_the_folder_is_gone() {
        let _serial = serial();
        let r = repo();
        let original = entries(&r.ws);
        let g = r.ws.join(".git");
        start(&r).simulate_crash();
        let file = record_of(&r, &g);
        let body = std::fs::read(&file).unwrap();
        // Moved, and the open by number fails for another reason.
        std::fs::rename(&g, r.ws.join("moved")).unwrap();
        ID_OPEN_ERROR.with(|e| e.set(21));
        recover(&r.journal);
        ID_OPEN_ERROR.with(|e| e.set(0));
        assert_eq!(records(&r.journal), 1, "another error");
        // Its volume is not there.
        let nowhere = r.ws.join("nowhere").join(".git");
        let mut elsewhere: Record = serde_json::from_slice(&body).unwrap();
        elsewhere.id = format!("{}{}", "0".repeat(16), &elsewhere.id[16..]);
        elsewhere.path = nowhere;
        let renamed = record_path(&r.journal, &elsewhere.id, false);
        std::fs::remove_file(&file).unwrap();
        save(&renamed, &elsewhere).unwrap();
        recover(&r.journal);
        assert!(renamed.exists(), "no volume");
        std::fs::remove_file(&renamed).unwrap();
        std::fs::write(&file, &body).unwrap();
        recover_stale_runs(&r.journal);
        assert_eq!(records(&r.journal), 0);
        std::fs::rename(r.ws.join("moved"), &g).unwrap();
        assert_eq!(entries(&r.ws), original);

        // Gone for certain: the record goes.
        start(&r).simulate_crash();
        std::fs::remove_dir_all(&g).unwrap();
        recover(&r.journal);
        assert_eq!(records(&r.journal), 0, "gone");
    }

    #[test]
    fn a_folder_that_cannot_be_opened_by_its_number_is_not_run() {
        let _serial = serial();
        let r = repo();
        let map = git_map::scan(&r.ws).unwrap();
        ID_OPEN_ERROR.with(|e| e.set(1));
        assert_refused(&r, &map, "cannot be opened by its number");
        ID_OPEN_ERROR.with(|e| e.set(0));
    }

    #[test]
    fn a_folder_replaced_after_it_was_recorded_is_not_changed() {
        let _serial = serial();
        let r = repo();
        let g = r.ws.join(".git");
        let mut scope = RunScope::begin(&r.journal, &new_run_name(), &r.ws).unwrap();
        let id = note_down(&r.journal, &mut scope, &r.ws, &g, Kind::ReadOnly).unwrap().unwrap();
        std::fs::rename(&g, r.ws.join("earlier")).unwrap();
        std::fs::create_dir(&g).unwrap();
        let before = perms(&g);
        let said = apply(&scope, &r.ws, &g, &id, Kind::ReadOnly, true).unwrap_err();
        assert!(said.contains("was replaced just now"), "{said}");
        assert_eq!(perms(&g), before);
        release(&r.journal, &find_record(&r.journal, &id), Some(scope.container().name())).unwrap();
    }

    #[test]
    fn a_folder_that_could_not_be_given_back_is_given_back_at_the_next_start() {
        let _serial = serial();
        let r = nested_repo();
        let original = entries(&r.ws);
        let scope = start(&r);
        STOP_AT.with(|s| s.set(4));
        drop(scope);
        STOP_AT.with(|s| s.set(0));
        assert!(records(&r.journal) > 0);
        assert!(perms(&r.ws.join(".git")).aces.iter().any(|a| looks_like_a_run_entry(a)), "its entries stay");
        recover_stale_runs(&r.journal);
        assert_eq!(entries(&r.ws), original);
        assert_eq!(records(&r.journal), 0);
    }

    #[test]
    fn an_entry_for_the_creator_above_is_given_back_exactly() {
        let _serial = serial();
        let r = folder();
        let mut aces = own_entries(&perms(&r.ws));
        aces.push(entry_for(&sid_bytes("S-1-3-0").unwrap(), OBJECT_INHERIT | CONTAINER_INHERIT | INHERIT_ONLY, 0x001F_01FF));
        set_inheriting(&Item::open(&r.ws).unwrap(), false, &aces).unwrap();
        git_folder(&r.ws.join(".git"), "");
        settle(&r);
        let original = entries(&r.ws);
        for write in [true, false] {
            drop(start_mode(&r, write));
            assert_eq!(entries(&r.ws), original, "write: {write}");
        }
    }

    #[test]
    fn a_folder_that_did_not_inherit_stays_so_after_a_damaged_record() {
        let _serial = serial();
        let r = repo();
        let g = r.ws.join(".git");
        let kept = copies(&perms(&g));
        set_inheriting(&Item::open(&g).unwrap(), true, &kept).unwrap();
        let original = entries(&r.ws);
        start(&r).simulate_crash();
        for e in std::fs::read_dir(&r.journal).unwrap().flatten() {
            if e.file_name().to_string_lossy().ends_with(RECORD_SUFFIX) {
                std::fs::write(e.path(), "{ not a record").unwrap();
            }
        }
        clean_up_left_overs(&r.journal);
        drop(start(&r));
        assert_eq!(entries(&r.ws), original);
        assert_eq!(records(&r.journal), 0);
    }

    #[test]
    fn a_record_of_another_version_is_left_as_it_is() {
        let _serial = serial();
        let r = repo();
        let original = entries(&r.ws);
        start(&r).simulate_crash();
        let file = record_of(&r, &r.ws.join(".git"));
        set_record(&file, |b| b["version"] = 2.into());
        let body = std::fs::read(&file).unwrap();
        clean_up_left_overs(&r.journal);
        assert_eq!(std::fs::read(&file).unwrap(), body);
        assert!(!damaged_path(&file).exists());
        let mut scope = RunScope::begin(&r.journal, &new_run_name(), &r.ws).unwrap();
        let said = keep(&mut scope, &r, true).unwrap_err();
        assert!(said.contains("another version"), "{said}");
        drop(scope);
        set_record(&file, |b| b["version"] = RECORD_VERSION.into());
        recover_stale_runs(&r.journal);
        assert_eq!(entries(&r.ws), original);
        assert_eq!(records(&r.journal), 0);
    }

    #[test]
    fn a_record_that_is_not_of_the_item_in_its_name_is_set_aside() {
        let _serial = serial();
        let r = repo();
        start(&r).simulate_crash();
        let file = record_of(&r, &r.ws.join(".git"));
        let body = std::fs::read(&file).unwrap();
        set_record(&file, |b| {
            let id = b["id"].as_str().unwrap().to_string();
            b["id"] = format!("{}{}", &id[..17], "0".repeat(32)).into();
        });
        recover(&r.journal);
        assert!(damaged_path(&file).exists());
        std::fs::remove_file(damaged_path(&file)).unwrap();
        std::fs::write(&file, &body).unwrap();
        recover_stale_runs(&r.journal);
        assert_eq!(records(&r.journal), 0);
    }

    #[test]
    fn lfs_objects_are_not_counted_and_cannot_be_changed() {
        let _serial = serial();
        let r = repo();
        for i in 0..30 {
            put(&r.ws.join(format!(r".git\lfs\objects\ab\cd\{i}")), "o");
        }
        let mut scope = RunScope::begin(&r.journal, &new_run_name(), &r.ws).unwrap();
        hold_inner(&mut scope, &git_map::scan(&r.ws).unwrap(), true, &[], 20).unwrap();
        scope.grant(true).unwrap();
        cmd(&scope, &r.ws, r"echo x>.git\lfs\objects\ab\cd\new");
        assert!(!r.ws.join(r".git\lfs\objects\ab\cd\new").exists());
    }

    // ---- Refusals --------------------------------------------------------
    fn assert_refused(r: &Repo, map: &GitMap, text: &str) {
        let before = entries(&r.ws);
        let mut scope = RunScope::begin(&r.journal, &new_run_name(), &r.ws).unwrap();
        let said = hold(&mut scope, map, true, &[]).expect_err(text);
        assert!(said.starts_with("Not run:") && said.contains(text), "{text}: {said}");
        drop(scope);
        assert_eq!(entries(&r.ws), before, "{text}");
        assert_eq!(records(&r.journal), 0, "{text}");
    }

    fn junction(link: &Path, target: &Path) {
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(made.status.success(), "{:?}", made);
    }

    #[test]
    fn what_cannot_be_kept_as_it_is_is_not_run() {
        let _serial = serial();
        // A link that appeared after the list was made.
        let r = repo();
        let map = git_map::scan(&r.ws).unwrap();
        std::fs::create_dir_all(r.ws.join("tools")).unwrap();
        junction(&r.ws.join(r".git\hooks\shared"), &r.ws.join("tools"));
        assert_refused(&r, &map, "appeared just now");
        std::fs::remove_dir(r.ws.join(r".git\hooks\shared")).unwrap();

        // The git folder, and the hooks folder, as links.
        for part in [r".git", r".git\hooks"] {
            let r = repo();
            let map = git_map::scan(&r.ws).unwrap();
            std::fs::rename(r.ws.join(part), r.ws.join("real")).unwrap();
            junction(&r.ws.join(part), &r.ws.join("real"));
            assert!(git_map::scan(&r.ws).is_err(), "{part}");
            if part == ".git" {
                assert_refused(&r, &map, LINK_FIX);
            }
            std::fs::remove_dir(r.ws.join(part)).unwrap();
        }

        // Second names for a hook and for a settings file.
        for file in [r".git\hooks\pre-commit", r".git\config"] {
            let r = repo();
            let map = git_map::scan(&r.ws).unwrap();
            std::fs::hard_link(r.ws.join(file), r.ws.join("second-name")).unwrap();
            assert_refused(&r, &map, SECOND_NAME_FIX);
        }

        // A file with its own entry for sandboxed programs.
        let r = repo();
        let config = r.ws.join(r".git\config");
        let mut aces = vec![entry_for(&sid_bytes("S-1-15-2-1").unwrap(), 0, 0x001F_01FF)];
        aces.extend(own_entries(&perms(&config)));
        set_inheriting(&Item::open(&config).unwrap(), false, &aces).unwrap();
        assert_refused(&r, &git_map::scan(&r.ws).unwrap(), r".git\config has a permission of its own");

        // Too many files besides the objects, which are not counted.
        let r = repo();
        for i in 0..30 {
            put(&r.ws.join(format!(r".git\objects\ab\{i}")), "o");
        }
        let map = git_map::scan(&r.ws).unwrap();
        let mut scope = RunScope::begin(&r.journal, &new_run_name(), &r.ws).unwrap();
        let said = hold_inner(&mut scope, &map, true, &[], 5).unwrap_err();
        assert!(said.contains("more than 5 files"), "{said}");
        hold_inner(&mut scope, &map, true, &[], 20).unwrap();
        drop(scope);

        // A settings file in the work tree, and a workspace that is a git folder.
        let r = folder();
        git_folder(&r.ws.join(".git"), "[include]\n\tpath = ../shared\n");
        put(&r.ws.join("shared"), "[user]\n\tname = x\n");
        settle(&r);
        assert_refused(&r, &git_map::scan(&r.ws).unwrap(), "shared is a git settings file in the project");
        let r = folder();
        git_folder(&r.ws, "[core]\n\tbare = true\n");
        settle(&r);
        assert_refused(&r, &git_map::scan(&r.ws).unwrap(), "is itself a git folder");
    }

    #[test]
    fn a_workspace_that_holds_the_data_of_the_tool_is_not_run() {
        let _serial = serial();
        for with_repository in [true, false] {
            let r = if with_repository { repo() } else { folder() };
            let data = r.ws.join("data");
            std::fs::create_dir_all(&data).unwrap();
            let map = git_map::scan(&r.ws).unwrap();
            let mut scope = RunScope::begin(&r.journal, &new_run_name(), &r.ws).unwrap();
            let said = hold(&mut scope, &map, true, std::slice::from_ref(&data)).unwrap_err();
            assert!(said.contains("holds TOOL's data folder"), "{said}");
            drop(scope);
            // The run journal counts as well.
            let journal = r.ws.join("data").join("runs");
            let mut scope = RunScope::begin(&journal, &new_run_name(), &r.ws).unwrap();
            assert!(hold(&mut scope, &map, true, &[]).unwrap_err().contains("holds TOOL's data folder"));
        }
    }

    // ---- git in the sandbox ------------------------------------------------

    fn copy_folder(from: &Path, to: &Path) {
        let Ok(entries) = std::fs::read_dir(from) else { return };
        std::fs::create_dir_all(to).unwrap();
        for entry in entries {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_folder(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    /// A git that runs in the sandbox: the installed one, or a copy of the
    /// folder `TOOL_TEST_GIT_DIR` names, made in the workspace.
    fn sandbox_git(test: &str, r: &Repo) -> Option<String> {
        let found = match std::env::var_os("TOOL_TEST_GIT_DIR") {
            Some(from) => {
                let to = r.ws.join(".test-git");
                for part in ["cmd", "etc", "ucrt64", "mingw64"] {
                    copy_folder(&Path::new(&from).join(part), &to.join(part));
                }
                to.join(r"cmd\git.exe")
            }
            None => PathBuf::from(std::env::var("ProgramFiles").unwrap_or_default()).join(r"Git\cmd\git.exe"),
        };
        let git = found.to_string_lossy().into_owned();
        let run = launch_in_appcontainer(&r.journal, &new_run_name(), &SandboxMode::ReadOnly, &r.ws, &[&git, "--version"], timeout());
        let why = match run {
            Ok(out) if out.exit_code == Some(0) => return Some(git),
            Ok(out) => String::from_utf8_lossy(&out.stderr).trim().to_string(),
            Err(e) => e,
        };
        assert!(std::env::var_os("CI").is_none(), "{test}: CI needs a git that runs in the sandbox; {why}");
        println!("{test}: SKIPPED, {why}");
        None
    }

    #[test]
    fn git_reads_work_and_changes_are_refused_with_a_plain_line() {
        let _serial = serial();
        let r = folder();
        git(&r.ws, &["init", "--quiet"]);
        git(&r.ws, &["add", "."]);
        git(&r.ws, &["commit", "-m", "first"]);
        let Some(git_path) = sandbox_git("git_reads_work_and_changes_are_refused_with_a_plain_line", &r) else { return };
        std::fs::write(r.ws.join("inside.txt"), "changed\n").unwrap();
        let safe = format!("safe.directory={}", r.ws.display().to_string().replace('\\', "/"));
        let run = |args: &[&str]| {
            let mut parts = vec![git_path.as_str(), "-c", safe.as_str(), "-c", "user.name=T", "-c", "user.email=t@example.invalid"];
            parts.extend_from_slice(args);
            let out = launch_in_appcontainer(&r.journal, &new_run_name(), &SandboxMode::WorkspaceWrite, &r.ws, &parts, timeout()).unwrap();
            (out.exit_code, String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
        };
        for args in [&["status", "--short"][..], &["log", "--oneline"], &["diff"]] {
            let (code, out, err) = run(args);
            assert_eq!(code, Some(0), "{args:?}: {out}{err}");
        }
        assert!(run(&["diff"]).1.contains("+changed"));
        for args in [&["add", "inside.txt"][..], &["commit", "-am", "second"], &["config", "tool.x", "1"], &["branch", "made"]] {
            let (code, out, err) = run(args);
            assert_ne!(code, Some(0), "{args:?}: {out}{err}");
            assert!(err.contains(git_map::NOT_SAVED_NOTE), "{args:?}: {err}");
        }
        assert_eq!(records(&r.journal), 0);
    }

    #[test]
    fn a_submodule_folder_that_is_not_set_up_is_read_only() {
        let _serial = serial();
        let r = folder();
        git(&r.ws, &["init", "--quiet"]);
        let entry = format!("160000,{},vendor/lib", "1".repeat(40));
        git(&r.ws, &["update-index", "--add", "--cacheinfo", &entry]);
        std::fs::create_dir_all(r.ws.join("vendor").join("lib")).unwrap();
        std::fs::create_dir_all(r.ws.join("vendor").join("plain")).unwrap();
        settle(&r);
        let map = git_map::scan(&r.ws).unwrap();
        let kept = plan(&r.ws, &map).unwrap();
        assert!(kept.read_only.contains(&r.ws.join("vendor").join("lib")), "{:?}", kept.read_only);
        assert!(kept.keep_name.contains(&r.ws.join("vendor")), "{:?}", kept.keep_name);

        let scope = start(&r);
        // The control: the same in an ordinary folder.
        assert_eq!(cmd(&scope, &r.ws, r"mkdir vendor\plain\.git").0, Some(0));
        assert_eq!(cmd(&scope, &r.ws, r"echo x> vendor\beside.txt").0, Some(0));
        for line in [r"mkdir vendor\lib\.git", r"echo x> vendor\lib\.git", r"echo x> vendor\lib\added.txt"] {
            let (code, out) = cmd(&scope, &r.ws, line);
            assert_ne!(code, Some(0), "{line}: {out}");
        }
        assert_eq!(std::fs::read_dir(r.ws.join("vendor").join("lib")).unwrap().count(), 0);
        drop(scope);
        std::fs::create_dir(r.ws.join("vendor").join("lib").join("after")).unwrap();
    }

    // ---- Time -----------------------------------------------------------

    #[test]
    #[ignore = "prints how long the rule takes"]
    fn time_to_keep_and_give_back() {
        let _serial = serial();
        for (label, loose, pack_mib) in [("small", 20, 1), ("large pack", 20, 512), ("thousands of loose objects", 8000, 1)] {
            let r = repo();
            for i in 0..loose {
                put(&r.ws.join(format!(r".git\objects\{:02x}\{i:038}", i % 256)), "object");
            }
            put(&r.ws.join(r".git\objects\pack\pack-1.pack"), "");
            std::fs::File::options().write(true).open(r.ws.join(r".git\objects\pack\pack-1.pack")).unwrap().set_len(pack_mib << 20).unwrap();
            settle(&r);
            for _ in 0..3 {
                let t = std::time::Instant::now();
                let map = git_map::scan(&r.ws).unwrap();
                let scanned = t.elapsed();
                let mut scope = RunScope::begin(&r.journal, &new_run_name(), &r.ws).unwrap();
                let t = std::time::Instant::now();
                hold(&mut scope, &map, true, &[]).unwrap();
                let kept = t.elapsed();
                scope.grant(true).unwrap();
                let t = std::time::Instant::now();
                scope.drop_holds();
                println!("{label}: scan {scanned:?}, keep {kept:?}, give back {:?}", t.elapsed());
            }
        }
    }

    /// How long listing takes, per 100,000 entries.
    #[test]
    #[ignore = "prints how long the scan takes"]
    fn time_to_scan() {
        let r = folder();
        for i in 0..100_000 {
            if i % 100 == 0 {
                std::fs::create_dir_all(r.ws.join(format!("d{}", i / 100))).unwrap();
            }
            std::fs::File::create(r.ws.join(format!(r"d{}\f{i}", i / 100))).unwrap();
        }
        for _ in 0..3 {
            let t = std::time::Instant::now();
            git_map::scan(&r.ws).unwrap();
            println!("100,000 files in 1,000 folders: {:?}", t.elapsed());
        }
    }
}
