//! Windows AppContainer launcher for sandboxed tool commands.
//!
//! A process started inside an AppContainer runs with a "lowbox" token. On
//! top of the normal user access check, every securable it opens must also
//! grant access to the AppContainer's SID (or to ALL APPLICATION PACKAGES).
//! The result, as enforced by Windows rather than by this code:
//!
//! * Files: the child can read only what the workspace ACE grants plus
//!   locations Windows grants to all AppContainers (for example
//!   `C:\Windows` and `C:\Program Files`). It cannot read the user's profile,
//!   other users' files, or arbitrary directories, even though the parent
//!   gateway process can.
//! * Writes: only the workspace, and only when the workspace ACE allows it
//!   (read-only mode grants read + execute only).
//! * Network: no capabilities are granted, so the child gets no outbound
//!   internet, private-network or loopback access.
//!
//! Every launch fails closed: if the profile, the workspace ACE, the process
//! attribute list, or process creation fails, the command is not run at all.
//! There is no fallback to an unconfined launch.

#![cfg(target_os = "windows")]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::OutputTail;

type Handle = *mut c_void;
type Bool = i32;
type Psid = *mut c_void;
type Hresult = i32;

const HRESULT_ALREADY_EXISTS: Hresult = 0x800700B7u32 as i32;

const SE_FILE_OBJECT: u32 = 1;
const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
const GRANT_ACCESS: u32 = 1;
const REVOKE_ACCESS: u32 = 4;
const ACL_SIZE_INFORMATION_CLASS: u32 = 2;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
const SDDL_REVISION_1: u32 = 1;
const ACL_REVISION_DS: u32 = 4;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const SUB_CONTAINERS_AND_OBJECTS_INHERIT: u32 = 3;
const TRUSTEE_IS_SID: u32 = 0;
const TRUSTEE_IS_WELL_KNOWN_GROUP: u32 = 5;
const NO_MULTIPLE_TRUSTEE: u32 = 0;

const FILE_GENERIC_READ: u32 = 0x0012_0089;
const FILE_GENERIC_WRITE: u32 = 0x0012_0116;
const FILE_GENERIC_EXECUTE: u32 = 0x0012_00A0;
const DELETE: u32 = 0x0001_0000;

const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
const CREATE_SUSPENDED: u32 = 0x0000_0004;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
const PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES: usize = 0x0002_0009;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 0x0000_0102;

#[repr(C)]
struct TrusteeW {
    p_multiple_trustee: *mut TrusteeW,
    multiple_trustee_operation: u32,
    trustee_form: u32,
    trustee_type: u32,
    ptstr_name: *mut u16,
}

#[repr(C)]
struct ExplicitAccessW {
    grf_access_permissions: u32,
    grf_access_mode: u32,
    grf_inheritance: u32,
    trustee: TrusteeW,
}

#[repr(C)]
struct SecurityCapabilities {
    app_container_sid: Psid,
    capabilities: *mut c_void,
    capability_count: u32,
    reserved: u32,
}

#[repr(C)]
struct SecurityAttributes {
    n_length: u32,
    lp_security_descriptor: *mut c_void,
    b_inherit_handle: Bool,
}

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    lp_reserved: *mut u16,
    lp_desktop: *mut u16,
    lp_title: *mut u16,
    dw_x: u32,
    dw_y: u32,
    dw_x_size: u32,
    dw_y_size: u32,
    dw_x_count_chars: u32,
    dw_y_count_chars: u32,
    dw_fill_attribute: u32,
    dw_flags: u32,
    w_show_window: u16,
    cb_reserved2: u16,
    lp_reserved2: *mut u8,
    h_std_input: Handle,
    h_std_output: Handle,
    h_std_error: Handle,
}

#[repr(C)]
struct StartupInfoExW {
    startup_info: StartupInfoW,
    lp_attribute_list: *mut c_void,
}

#[repr(C)]
struct ProcessInformation {
    h_process: Handle,
    h_thread: Handle,
    dw_process_id: u32,
    dw_thread_id: u32,
}

#[link(name = "userenv")]
extern "system" {
    fn CreateAppContainerProfile(
        name: *const u16,
        display_name: *const u16,
        description: *const u16,
        capabilities: *const c_void,
        capability_count: u32,
        sid: *mut Psid,
    ) -> Hresult;
    fn DeriveAppContainerSidFromAppContainerName(name: *const u16, sid: *mut Psid) -> Hresult;
    fn DeleteAppContainerProfile(name: *const u16) -> Hresult;
}

#[link(name = "advapi32")]
extern "system" {
    fn FreeSid(sid: Psid) -> *mut c_void;
    fn GetNamedSecurityInfoW(
        object_name: *const u16,
        object_type: u32,
        security_info: u32,
        owner: *mut Psid,
        group: *mut Psid,
        dacl: *mut *mut c_void,
        sacl: *mut *mut c_void,
        security_descriptor: *mut *mut c_void,
    ) -> u32;
    fn SetEntriesInAclW(
        count: u32,
        entries: *const ExplicitAccessW,
        old_acl: *mut c_void,
        new_acl: *mut *mut c_void,
    ) -> u32;
    fn SetNamedSecurityInfoW(
        object_name: *const u16,
        object_type: u32,
        security_info: u32,
        owner: Psid,
        group: Psid,
        dacl: *mut c_void,
        sacl: *mut c_void,
    ) -> u32;
    fn GetAclInformation(acl: *mut c_void, info: *mut c_void, len: u32, class: u32) -> Bool;
    fn InitializeAcl(acl: *mut c_void, len: u32, revision: u32) -> Bool;
    fn AddAce(acl: *mut c_void, revision: u32, start_index: u32, ace_list: *const c_void, len: u32) -> Bool;
    fn GetAce(acl: *mut c_void, index: u32, ace: *mut *mut c_void) -> Bool;
    fn EqualSid(a: Psid, b: Psid) -> Bool;
    fn ConvertSidToStringSidW(sid: Psid, out: *mut *mut u16) -> Bool;
    fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
        sd: *mut c_void,
        revision: u32,
        info: u32,
        out: *mut *mut u16,
        out_len: *mut u32,
    ) -> Bool;
}

#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(mem: *mut c_void) -> *mut c_void;
    fn CreatePipe(read: *mut Handle, write: *mut Handle, attrs: *const SecurityAttributes, size: u32) -> Bool;
    fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> Bool;
    fn InitializeProcThreadAttributeList(list: *mut c_void, count: u32, flags: u32, size: *mut usize) -> Bool;
    fn UpdateProcThreadAttribute(
        list: *mut c_void,
        flags: u32,
        attribute: usize,
        value: *const c_void,
        size: usize,
        previous: *mut c_void,
        return_size: *mut usize,
    ) -> Bool;
    fn DeleteProcThreadAttributeList(list: *mut c_void);
    fn CreateProcessW(
        application_name: *const u16,
        command_line: *mut u16,
        process_attributes: *const c_void,
        thread_attributes: *const c_void,
        inherit_handles: Bool,
        creation_flags: u32,
        environment: *const c_void,
        current_directory: *const u16,
        startup_info: *const StartupInfoExW,
        process_information: *mut ProcessInformation,
    ) -> Bool;
    fn ResumeThread(thread: Handle) -> u32;
    fn TerminateProcess(process: Handle, exit_code: u32) -> Bool;
    fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
    fn GetExitCodeProcess(process: Handle, exit_code: *mut u32) -> Bool;
    fn CloseHandle(handle: Handle) -> Bool;
    fn GetLastError() -> u32;
    fn CreateMutexW(attrs: *const c_void, initial_owner: Bool, name: *const u16) -> Handle;
    fn ReleaseMutex(mutex: Handle) -> Bool;
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn wide_str(s: &str) -> Vec<u16> {
    wide(std::ffi::OsStr::new(s))
}

/// Closes a raw handle on drop unless taken.
struct OwnedHandle(Handle);

impl OwnedHandle {
    fn take(&mut self) -> Handle {
        std::mem::replace(&mut self.0, ptr::null_mut())
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Name prefix of every per-run profile. Crash recovery only ever touches
/// profiles whose name is exactly this prefix plus 32 lowercase hex digits.
pub const RUN_PREFIX: &str = "harnessd.run.";

/// Fixed profile names used by earlier builds of this branch: one SID per
/// sandbox mode, reused for every run, and its workspace ACE never removed.
/// Removed at startup by `cleanup_legacy_profiles`.
pub const LEGACY_NAMES: [&str; 2] = ["harnessd.sandbox.readonly", "harnessd.sandbox.workspace"];

/// Name of the session-wide mutex that serializes every DACL
/// read-modify-write done by any harnessd process of this user session.
/// Without it, two runs (in one gateway, or in two gateways sharing a data
/// folder) can both read the same old DACL and then each write it back with
/// only their own change, dropping the other run's grant or restoring an
/// entry the other run had just removed. A Windows mutex is owned per
/// thread, so it serializes threads of one process as well, and Windows
/// releases it (as "abandoned") if the owning process dies.
const ACL_MUTEX_NAME: &str = "Local\\harnessd.sandbox.acl.v1";
const WAIT_ABANDONED: u32 = 0x0000_0080;
const ACL_LOCK_WAIT_MS: u32 = 120_000;

pub(crate) struct AclLock(Handle);

impl Drop for AclLock {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

pub(super) fn acl_lock() -> Result<AclLock, String> {
    let name = wide_str(ACL_MUTEX_NAME);
    let h = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
    if h.is_null() {
        return Err(format!("Could not open the sandbox permission lock (error {}).", unsafe { GetLastError() }));
    }
    match unsafe { WaitForSingleObject(h, ACL_LOCK_WAIT_MS) } {
        // Abandoned: a previous owner died. Each change is a single
        // SetNamedSecurityInfoW call, and crash recovery re-checks the
        // whole tree, so taking the lock over is safe.
        WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(AclLock(h)),
        other => {
            unsafe {
                CloseHandle(h);
            }
            Err(format!("Timed out waiting for the sandbox permission lock (wait result {}).", other))
        }
    }
}

/// A fresh, unpredictable profile name: `harnessd.run.` + a random v4 UUID
/// (122 bits from the OS random number generator).
pub fn new_run_name() -> String {
    format!("{}{}", RUN_PREFIX, uuid::Uuid::new_v4().simple())
}

/// True only for names `new_run_name` can produce.
pub fn is_run_name(name: &str) -> bool {
    name.strip_prefix(RUN_PREFIX)
        .map(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .unwrap_or(false)
}

/// An AppContainer SID (and the profile name it is derived from).
/// Dropping it frees the SID only; profile deletion is explicit.
pub struct AppContainer {
    name: String,
    sid: Psid,
    /// Jobs of this container that were told to end and still report a
    /// process. Its permissions stay while this is not empty.
    unfinished: Mutex<Vec<Arc<RunJob>>>,
    #[cfg(test)]
    pub(crate) end_test: EndTest,
}

unsafe impl Send for AppContainer {}

/// How long `run` waits for a job to have no process left before it returns
/// an error and leaves the run's permissions in place.
const END_LIMIT: Duration = Duration::from_secs(30);

/// Added to a command's error output when `ConfinedOutput::not_ended`.
pub(super) const NOT_ENDED_NOTE: &str = "TOOL could not confirm that every process of this command has ended. Its permissions stay as they are until they have.\n";

/// Runs started in this workspace report a process left while the flag is
/// set, for tests that go through the launcher.
#[cfg(test)]
pub(crate) static BUSY_WORKSPACE: Mutex<Option<(PathBuf, Arc<AtomicBool>)>> = Mutex::new(None);

#[cfg(test)]
fn test_controls(mut container: AppContainer, ws: &Path) -> AppContainer {
    if let Some((busy_ws, busy)) = &*BUSY_WORKSPACE.lock().unwrap_or_else(|e| e.into_inner()) {
        if busy_ws == ws {
            container.end_test.busy = busy.clone();
            container.end_test.limit_ms.store(300, std::sync::atomic::Ordering::SeqCst);
        }
    }
    container
}

/// Test controls for the wait at the end of a run.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct EndTest {
    /// While set, every job reports one process.
    pub busy: Arc<AtomicBool>,
    /// Replaces `END_LIMIT` when not zero.
    pub limit_ms: std::sync::atomic::AtomicU64,
    /// The job of the last run, kept open so a test can read its count.
    pub last: Mutex<Option<Arc<RunJob>>>,
}

/// The job object of one run.
pub(crate) struct RunJob {
    job: super::win_job::JobGuard,
    #[cfg(test)]
    busy: Arc<AtomicBool>,
}

impl RunJob {
    /// The job's own count of its processes.
    pub(crate) fn processes(&self) -> Option<u32> {
        #[cfg(test)]
        if self.busy.load(Ordering::SeqCst) {
            return Some(1);
        }
        self.job.active_processes()
    }

    /// End everything in the job and wait up to `limit`. True only when the
    /// job reports no process.
    fn end(&self, limit: Duration) -> bool {
        self.job.terminate();
        let started = std::time::Instant::now();
        loop {
            if self.processes() == Some(0) {
                return true;
            }
            if started.elapsed() >= limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Ends the job on every way out of `run_inner`, early returns included.
struct EndOnExit<'a> {
    container: &'a AppContainer,
    job: Option<Arc<RunJob>>,
}

impl EndOnExit<'_> {
    /// True when no process of the job is left. Otherwise the job is kept in
    /// the container's unfinished list.
    fn end(&mut self) -> bool {
        let Some(job) = self.job.take() else { return true };
        #[allow(unused_mut)]
        let mut limit = END_LIMIT;
        #[cfg(test)]
        {
            let ms = self.container.end_test.limit_ms.load(Ordering::SeqCst);
            if ms != 0 {
                limit = Duration::from_millis(ms);
            }
            *self.container.end_test.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(job.clone());
        }
        if job.end(limit) {
            return true;
        }
        self.container.unfinished.lock().unwrap_or_else(|e| e.into_inner()).push(job);
        false
    }
}

impl Drop for EndOnExit<'_> {
    fn drop(&mut self) {
        self.end();
    }
}

/// The security descriptor and DACL of a file or folder.
struct Dacl {
    sd: *mut c_void,
    dacl: *mut c_void,
}

impl Drop for Dacl {
    fn drop(&mut self) {
        if !self.sd.is_null() {
            unsafe {
                LocalFree(self.sd);
            }
        }
    }
}

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_PATH_NOT_FOUND: u32 = 3;

fn read_dacl(dir: &Path) -> Result<Dacl, u32> {
    let wdir = wide(dir.as_os_str());
    let mut d = Dacl { sd: ptr::null_mut(), dacl: ptr::null_mut() };
    let rc = unsafe {
        GetNamedSecurityInfoW(
            wdir.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut d.dacl,
            ptr::null_mut(),
            &mut d.sd,
        )
    };
    if rc != 0 {
        return Err(rc);
    }
    Ok(d)
}

/// For a tree walk: None if `p` is gone or is a reparse point (junction,
/// symbolic link), which is never followed or changed; else Some(is_dir).
fn plain_item(p: &Path) -> Option<bool> {
    use std::os::windows::fs::MetadataExt;
    let md = std::fs::symlink_metadata(p).ok()?;
    if md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    Some(md.is_dir())
}

/// True if `dacl` has an access-allowed or access-denied ACE (explicit or
/// inherited) whose trustee is exactly `sid`.
unsafe fn dacl_has_sid(dacl: *mut c_void, sid: Psid) -> bool {
    if dacl.is_null() {
        return false;
    }
    let mut info = [0u32; 3]; // ACL_SIZE_INFORMATION: AceCount, BytesInUse, BytesFree
    if GetAclInformation(dacl, info.as_mut_ptr() as *mut c_void, 12, ACL_SIZE_INFORMATION_CLASS) == 0 {
        return true; // unknown: let the caller attempt removal
    }
    for i in 0..info[0] {
        let mut ace: *mut c_void = ptr::null_mut();
        if GetAce(dacl, i, &mut ace) == 0 || ace.is_null() {
            continue;
        }
        let ace_type = *(ace as *const u8);
        if ace_type == ACCESS_ALLOWED_ACE_TYPE || ace_type == ACCESS_DENIED_ACE_TYPE {
            // ACE_HEADER (4 bytes) + ACCESS_MASK (4 bytes), then the SID.
            let ace_sid = (ace as *mut u8).add(8) as Psid;
            if EqualSid(ace_sid, sid) != 0 {
                return true;
            }
        }
    }
    false
}

/// The DACL of `path` in SDDL form (used by tests and diagnostics).
pub fn dacl_sddl(path: &Path) -> Result<String, String> {
    let d = read_dacl(path).map_err(|e| format!("GetNamedSecurityInfoW error {}", e))?;
    unsafe {
        let mut out: *mut u16 = ptr::null_mut();
        let mut len = 0u32;
        if ConvertSecurityDescriptorToStringSecurityDescriptorW(d.sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut out, &mut len) == 0 {
            return Err(format!("SDDL conversion failed (error {})", GetLastError()));
        }
        let s = from_wide_ptr(out);
        LocalFree(out as *mut c_void);
        Ok(s)
    }
}

unsafe fn from_wide_ptr(p: *const u16) -> String {
    let mut n = 0usize;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

impl AppContainer {
    fn new(name: String, sid: Psid) -> Self {
        Self {
            name,
            sid,
            unfinished: Mutex::new(Vec::new()),
            #[cfg(test)]
            end_test: EndTest::default(),
        }
    }

    /// True when no job of this container has a process left. Ends again any
    /// that still do.
    pub fn all_ended(&self) -> bool {
        let mut jobs = self.unfinished.lock().unwrap_or_else(|e| e.into_inner());
        jobs.retain(|j| !j.end(Duration::ZERO));
        jobs.is_empty()
    }

    /// Create a new profile. An existing profile with the same name is
    /// refused rather than reused: run names are random, so an existing one
    /// was not created by this run and must not be borrowed.
    pub fn create_new(name: &str) -> Result<Self, String> {
        let wname = wide_str(name);
        let wdesc = wide_str("harnessd sandboxed tool execution (one run)");
        let mut sid: Psid = ptr::null_mut();
        let hr = unsafe {
            CreateAppContainerProfile(wname.as_ptr(), wname.as_ptr(), wdesc.as_ptr(), ptr::null(), 0, &mut sid)
        };
        if hr == HRESULT_ALREADY_EXISTS {
            if !sid.is_null() {
                unsafe {
                    FreeSid(sid);
                }
            }
            return Err(format!("AppContainer profile '{}' already exists and was not created by this run; refusing to reuse it.", name));
        }
        if hr != 0 || sid.is_null() {
            return Err(format!("Could not create AppContainer profile '{}' (HRESULT 0x{:08X}).", name, hr as u32));
        }
        Ok(Self::new(name.to_string(), sid))
    }

    /// The SID Windows derives from a profile name. Works whether or not
    /// the profile exists (the SID is a function of the name alone).
    pub fn derive(name: &str) -> Result<Self, String> {
        let wname = wide_str(name);
        let mut sid: Psid = ptr::null_mut();
        let hr = unsafe { DeriveAppContainerSidFromAppContainerName(wname.as_ptr(), &mut sid) };
        if hr != 0 || sid.is_null() {
            return Err(format!("Could not derive the SID of AppContainer '{}' (HRESULT 0x{:08X}).", name, hr as u32));
        }
        Ok(Self::new(name.to_string(), sid))
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The SID as text (S-1-15-2-...).
    pub fn sid_string(&self) -> String {
        unsafe {
            let mut out: *mut u16 = ptr::null_mut();
            if ConvertSidToStringSidW(self.sid, &mut out) == 0 || out.is_null() {
                return String::new();
            }
            let s = from_wide_ptr(out);
            LocalFree(out as *mut c_void);
            s
        }
    }

    /// Apply one SetEntriesInAclW change for this SID to `dir`, under the
    /// process-wide ACL lock.
    fn modify_dacl(&self, dir: &Path, mode: u32, mask: u32, d: &Dacl) -> Result<(), String> {
        let ea = ExplicitAccessW {
            grf_access_permissions: mask,
            grf_access_mode: mode,
            grf_inheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
            trustee: TrusteeW {
                p_multiple_trustee: ptr::null_mut(),
                multiple_trustee_operation: NO_MULTIPLE_TRUSTEE,
                trustee_form: TRUSTEE_IS_SID,
                trustee_type: TRUSTEE_IS_WELL_KNOWN_GROUP,
                ptstr_name: self.sid as *mut u16,
            },
        };
        let wdir = wide(dir.as_os_str());
        unsafe {
            let mut new_dacl: *mut c_void = ptr::null_mut();
            let rc = SetEntriesInAclW(1, &ea, d.dacl, &mut new_dacl);
            if rc != 0 {
                return Err(format!("Could not build the ACL for {} (error {}).", dir.display(), rc));
            }
            // Also re-applies inheritance to everything below `dir`, so
            // inherited copies of the entry are added or removed with it.
            let rc = SetNamedSecurityInfoW(
                wdir.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                new_dacl,
                ptr::null_mut(),
            );
            LocalFree(new_dacl);
            if rc != 0 {
                return Err(format!("Could not change the permissions of {} (error {}).", dir.display(), rc));
            }
        }
        Ok(())
    }

    /// Add an inheritable ACE on `dir` for this AppContainer: read+execute,
    /// plus write+delete when `write` is true. Existing ACEs are kept.
    pub fn grant_dir(&self, dir: &Path, write: bool) -> Result<(), String> {
        let mut mask = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
        if write {
            mask |= FILE_GENERIC_WRITE | DELETE;
        }
        let _lock = acl_lock()?;
        let d = read_dacl(dir).map_err(|rc| format!("Could not read workspace permissions for {} (error {}).", dir.display(), rc))?;
        if d.dacl.is_null() {
            // A null DACL lets every process, including every AppContainer,
            // do anything there. Adding our entry would silently replace it
            // with a restrictive ACL instead, so refuse and let the owner
            // fix the folder.
            return Err(format!(
                "The workspace {} has no access-control list (a \"null DACL\"), which lets every program read and write it. Refusing to use it as a sandbox workspace; give it normal permissions first.",
                dir.display()
            ));
        }
        self.modify_dacl(dir, GRANT_ACCESS, mask, &d)
    }

    /// Remove every explicit ACE for this SID from `dir` (and, through
    /// inheritance, the copies below it). Nothing else in the DACL changes.
    /// Returns Ok(false) if there was nothing to remove or `dir` is gone.
    pub fn revoke_dir(&self, dir: &Path) -> Result<bool, String> {
        let _lock = acl_lock()?;
        let d = match read_dacl(dir) {
            Ok(d) => d,
            Err(ERROR_FILE_NOT_FOUND) | Err(ERROR_PATH_NOT_FOUND) => return Ok(false),
            Err(rc) => return Err(format!("Could not read permissions of {} (error {}).", dir.display(), rc)),
        };
        if !unsafe { dacl_has_sid(d.dacl, self.sid) } {
            return Ok(false);
        }
        self.modify_dacl(dir, REVOKE_ACCESS, 0, &d)?;
        Ok(true)
    }

    /// Remove every ACE for this SID from `root` and from every item below
    /// it, then check that none is left. Unlike `revoke_dir`, this does not
    /// rely on the root still carrying the entry or on inheritance
    /// propagation having finished: if a gateway died (or propagation
    /// failed) part-way, inherited copies can be left on child items while
    /// the root has none. Items are visited top-down, and each item's DACL is
    /// read just before it is changed, so an item already fixed by its
    /// parent's propagation is not written again.
    ///
    /// Reparse points (junctions, symbolic links) are neither followed nor
    /// changed, so this never reaches outside `root`.
    ///
    /// Ok(n): n items were changed and nothing for this SID remains.
    /// Err: something could not be read or changed, or an entry remains.
    pub fn remove_from_tree(&self, root: &Path) -> Result<usize, String> {
        self.remove_from_tree_except(root, &|_| false)
    }

    /// `remove_from_tree`, leaving the folders `skip` names as they are, with
    /// what is in them: they are restored from their own record.
    pub(super) fn remove_from_tree_except(&self, root: &Path, skip: &dyn Fn(&Path) -> bool) -> Result<usize, String> {
        let _lock = acl_lock()?;
        let mut changed = 0usize;
        let mut errors: Vec<String> = Vec::new();
        let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
        while let Some(p) = queue.pop_front() {
            let Some(is_dir) = plain_item(&p) else { continue };
            if skip(&p) {
                continue;
            }
            match read_dacl(&p) {
                Ok(d) => {
                    if unsafe { dacl_has_sid(d.dacl, self.sid) } {
                        match self.write_without_sid(&p, &d) {
                            Ok(()) => changed += 1,
                            Err(e) => errors.push(e),
                        }
                    }
                }
                Err(ERROR_FILE_NOT_FOUND) | Err(ERROR_PATH_NOT_FOUND) => continue,
                Err(rc) => errors.push(format!("Could not read permissions of {} (error {}).", p.display(), rc)),
            }
            if is_dir {
                match std::fs::read_dir(&p) {
                    Ok(rd) => queue.extend(rd.flatten().map(|e| e.path())),
                    Err(e) => errors.push(format!("Could not list {}: {}", p.display(), e)),
                }
            }
        }
        let left = self.items_with_sid_except(root, skip);
        if !left.is_empty() {
            errors.push(format!(
                "{} item(s) still carry an entry for this sandbox run, first: {}",
                left.len(),
                left[0].display()
            ));
        }
        if errors.is_empty() {
            Ok(changed)
        } else {
            Err(errors.join(" "))
        }
    }

    /// Every item under `root` (root included, reparse points skipped) whose
    /// DACL has an ACE for this SID, or that could not be checked.
    pub fn items_with_sid(&self, root: &Path) -> Vec<PathBuf> {
        self.items_with_sid_except(root, &|_| false)
    }

    /// Those of `folders` with something of this SID in or below them. Only
    /// reads.
    fn folders_with_sid(&self, mut folders: BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
        folders.retain(|f| !self.items_with_sid(f).is_empty());
        folders
    }

    fn items_with_sid_except(&self, root: &Path, skip: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(p) = stack.pop() {
            let Some(is_dir) = plain_item(&p) else { continue };
            if skip(&p) {
                continue;
            }
            match read_dacl(&p) {
                Ok(d) if unsafe { dacl_has_sid(d.dacl, self.sid) } => out.push(p.clone()),
                Ok(_) | Err(ERROR_FILE_NOT_FOUND) | Err(ERROR_PATH_NOT_FOUND) => {}
                Err(_) => out.push(p.clone()),
            }
            if is_dir {
                match std::fs::read_dir(&p) {
                    Ok(rd) => stack.extend(rd.flatten().map(|e| e.path())),
                    Err(_) => out.push(p.clone()),
                }
            }
        }
        out
    }

    /// Rewrite `path`'s DACL with every ACE for this SID left out (explicit
    /// and inherited). SetNamedSecurityInfoW recomputes the inherited part
    /// from the parent and propagates to children.
    fn write_without_sid(&self, path: &Path, d: &Dacl) -> Result<(), String> {
        unsafe {
            let mut info = [0u32; 3];
            if GetAclInformation(d.dacl, info.as_mut_ptr() as *mut c_void, 12, ACL_SIZE_INFORMATION_CLASS) == 0 {
                return Err(format!("Could not inspect the permissions of {}.", path.display()));
            }
            let size = info[1].max(8);
            // u32 storage keeps the ACL 4-byte aligned.
            let mut buf = vec![0u32; (size as usize + 3) / 4];
            let acl = buf.as_mut_ptr() as *mut c_void;
            if InitializeAcl(acl, size, ACL_REVISION_DS) == 0 {
                return Err(format!("Could not build an ACL for {} (error {}).", path.display(), GetLastError()));
            }
            for i in 0..info[0] {
                let mut ace: *mut c_void = ptr::null_mut();
                if GetAce(d.dacl, i, &mut ace) == 0 || ace.is_null() {
                    return Err(format!("Could not read entry {} of {}.", i, path.display()));
                }
                let ace_type = *(ace as *const u8);
                let ace_size = *((ace as *const u8).add(2) as *const u16) as u32;
                let ours = (ace_type == ACCESS_ALLOWED_ACE_TYPE || ace_type == ACCESS_DENIED_ACE_TYPE)
                    && EqualSid((ace as *mut u8).add(8) as Psid, self.sid) != 0;
                if !ours && AddAce(acl, ACL_REVISION_DS, u32::MAX, ace, ace_size) == 0 {
                    return Err(format!("Could not copy entry {} of {} (error {}).", i, path.display(), GetLastError()));
                }
            }
            let wpath = wide(path.as_os_str());
            let rc = SetNamedSecurityInfoW(
                wpath.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                acl,
                ptr::null_mut(),
            );
            if rc != 0 {
                return Err(format!("Could not change the permissions of {} (error {}).", path.display(), rc));
            }
        }
        Ok(())
    }

    /// True if `dir`'s DACL currently has an ACE for this SID.
    pub fn is_granted_on(&self, dir: &Path) -> bool {
        match read_dacl(dir) {
            Ok(d) => unsafe { dacl_has_sid(d.dacl, self.sid) },
            Err(_) => false,
        }
    }

    /// Run `program args...` inside this AppContainer with `cwd` as the
    /// working directory and exactly `env` as the environment.
    ///
    /// The process is created suspended, put in a kill-on-close job object
    /// before it runs any code, and killed if it outlives `timeout`.
    #[allow(dead_code)]
    pub fn run(
        &self,
        program: &Path,
        command_line: &str,
        cwd: &Path,
        env: &[(String, String)],
        timeout: Duration,
    ) -> Result<ConfinedOutput, String> {
        let never = AtomicBool::new(false);
        let tail = OutputTail::new(super::DEFAULT_MAX_OUTPUT);
        self.run_opts(program, command_line, cwd, env, timeout, &never, &tail)
    }

    /// `run`, plus: `cancel` is checked every 50 ms and, once set, ends the
    /// whole job (the command and anything it started); output goes into
    /// `tail` (capped, readable while the command runs).
    #[allow(clippy::too_many_arguments)]
    pub fn run_opts(
        &self,
        program: &Path,
        command_line: &str,
        cwd: &Path,
        env: &[(String, String)],
        timeout: Duration,
        cancel: &AtomicBool,
        tail: &OutputTail,
    ) -> Result<ConfinedOutput, String> {
        self.run_connected(program, command_line, cwd, env, timeout, cancel, tail, None)
    }

    /// `run_opts`, plus: with `pipes`, standard input and output are carried
    /// to and from the caller on that runtime, and standard output is not
    /// kept.
    #[allow(clippy::too_many_arguments)]
    pub fn run_connected(
        &self,
        program: &Path,
        command_line: &str,
        cwd: &Path,
        env: &[(String, String)],
        timeout: Duration,
        cancel: &AtomicBool,
        tail: &OutputTail,
        pipes: Option<(super::ProgramEnds, tokio::runtime::Handle)>,
    ) -> Result<ConfinedOutput, String> {
        let mut out = unsafe { self.run_inner(program, command_line, cwd, env, timeout, cancel, tail, pipes) }?;
        if !out.timed_out && !out.cancelled {
            let insert_at = if out.not_ended && out.stderr.starts_with(NOT_ENDED_NOTE.as_bytes()) {
                NOT_ENDED_NOTE.len()
            } else {
                0
            };
            super::device_probe::prepend_git_shell_notice_bytes(
                &program.to_string_lossy(),
                out.exit_code,
                &out.stdout,
                &mut out.stderr,
                insert_at,
            );
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn run_inner(
        &self,
        program: &Path,
        command_line: &str,
        cwd: &Path,
        env: &[(String, String)],
        timeout: Duration,
        cancel: &AtomicBool,
        tail: &OutputTail,
        pipes: Option<(super::ProgramEnds, tokio::runtime::Handle)>,
    ) -> Result<ConfinedOutput, String> {
        let sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: ptr::null_mut(),
            b_inherit_handle: 1,
        };
        let mk_pipe = || -> Result<(OwnedHandle, OwnedHandle), String> {
            let mut r: Handle = ptr::null_mut();
            let mut w: Handle = ptr::null_mut();
            if CreatePipe(&mut r, &mut w, &sa, 0) == 0 {
                return Err(format!("CreatePipe failed (error {}).", GetLastError()));
            }
            Ok((OwnedHandle(r), OwnedHandle(w)))
        };
        // stdin: child reads from `in_r`. Without a connection we close the
        // writing end right away (EOF). With one we keep it, and it is never
        // inheritable: the pipe is made so, and only `in_r` is then marked.
        let (in_r, in_w) = if pipes.is_none() {
            let (in_r, in_w) = mk_pipe()?;
            drop(in_w);
            (in_r, None)
        } else {
            let mut r: Handle = ptr::null_mut();
            let mut w: Handle = ptr::null_mut();
            if CreatePipe(&mut r, &mut w, ptr::null(), 0) == 0 {
                return Err(format!("CreatePipe failed (error {}).", GetLastError()));
            }
            let (r, w) = (OwnedHandle(r), OwnedHandle(w));
            if SetHandleInformation(r.0, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0 {
                return Err(format!("SetHandleInformation failed (error {}).", GetLastError()));
            }
            (r, Some(w))
        };
        let (mut out_r, out_w) = mk_pipe()?;
        let (mut err_r, err_w) = mk_pipe()?;
        // Our ends must not be inherited.
        SetHandleInformation(out_r.0, HANDLE_FLAG_INHERIT, 0);
        SetHandleInformation(err_r.0, HANDLE_FLAG_INHERIT, 0);

        // Attribute list: AppContainer security capabilities (no
        // capabilities at all) + an explicit inherit list so the child gets
        // only its three std handles, not every inheritable gateway handle.
        let mut size: usize = 0;
        InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &mut size);
        if size == 0 {
            return Err(format!("InitializeProcThreadAttributeList sizing failed (error {}).", GetLastError()));
        }
        let mut attr_buf: Vec<u8> = vec![0u8; size];
        let attr_list = attr_buf.as_mut_ptr() as *mut c_void;
        if InitializeProcThreadAttributeList(attr_list, 2, 0, &mut size) == 0 {
            return Err(format!("InitializeProcThreadAttributeList failed (error {}).", GetLastError()));
        }
        struct AttrListGuard(*mut c_void);
        impl Drop for AttrListGuard {
            fn drop(&mut self) {
                unsafe { DeleteProcThreadAttributeList(self.0) }
            }
        }
        let _attr_guard = AttrListGuard(attr_list);

        let caps = SecurityCapabilities {
            app_container_sid: self.sid,
            capabilities: ptr::null_mut(),
            capability_count: 0,
            reserved: 0,
        };
        if UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
            &caps as *const _ as *const c_void,
            std::mem::size_of::<SecurityCapabilities>(),
            ptr::null_mut(),
            ptr::null_mut(),
        ) == 0
        {
            return Err(format!("Could not attach AppContainer to the process (error {}).", GetLastError()));
        }
        let inherit: [Handle; 3] = [in_r.0, out_w.0, err_w.0];
        if UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            inherit.as_ptr() as *const c_void,
            std::mem::size_of_val(&inherit),
            ptr::null_mut(),
            ptr::null_mut(),
        ) == 0
        {
            return Err(format!("Could not restrict inherited handles (error {}).", GetLastError()));
        }

        let mut si: StartupInfoExW = std::mem::zeroed();
        si.startup_info.cb = std::mem::size_of::<StartupInfoExW>() as u32;
        si.startup_info.dw_flags = STARTF_USESTDHANDLES;
        si.startup_info.h_std_input = in_r.0;
        si.startup_info.h_std_output = out_w.0;
        si.startup_info.h_std_error = err_w.0;
        si.lp_attribute_list = attr_list;

        let wprogram = wide(program.as_os_str());
        let mut wcmd = wide_str(command_line);
        let wcwd = wide(cwd.as_os_str());
        let mut env_block: Vec<u16> = Vec::new();
        for (k, v) in env {
            env_block.extend(std::ffi::OsStr::new(&format!("{}={}", k, v)).encode_wide());
            env_block.push(0);
        }
        env_block.push(0);
        if env.is_empty() {
            env_block.push(0);
        }

        let mut pi: ProcessInformation = std::mem::zeroed();
        let ok = CreateProcessW(
            wprogram.as_ptr(),
            wcmd.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED | CREATE_NO_WINDOW,
            env_block.as_ptr() as *const c_void,
            wcwd.as_ptr(),
            &si,
            &mut pi,
        );
        if ok == 0 {
            return Err(format!(
                "Could not start '{}' inside the AppContainer (error {}). Nothing was run.",
                program.display(),
                GetLastError()
            ));
        }
        let process = OwnedHandle(pi.h_process);
        let thread = OwnedHandle(pi.h_thread);
        // Child has its copies now; drop ours so the pipes reach EOF.
        drop(in_r);
        drop(out_w);
        drop(err_w);

        // Kill-on-close job, assigned while the process is still suspended.
        let job = match super::win_job::JobGuard::new() {
            Some(j) if j.assign_pid(pi.dw_process_id) => j,
            _ => {
                TerminateProcess(process.0, 1);
                WaitForSingleObject(process.0, END_LIMIT.as_millis() as u32);
                return Err("Could not place the sandboxed process in its job object; it was killed before running.".into());
            }
        };
        let mut running = EndOnExit {
            container: self,
            job: Some(Arc::new(RunJob {
                job,
                #[cfg(test)]
                busy: self.end_test.busy.clone(),
            })),
        };

        let out_file = std::fs::File::from_raw_handle(out_r.take());
        let err_file = std::fs::File::from_raw_handle(err_r.take());
        // Readers drain continuously into capped buffers, so a chatty
        // command never blocks on a full pipe and never fills memory.
        let read_all = |f: std::fs::File, buf: std::sync::Arc<std::sync::Mutex<super::CappedBuf>>| {
            std::thread::spawn(move || super::drain_into(f, &buf))
        };
        // A connected run's output goes to the caller and is not kept. A read
        // or write that waits on these pipes returns once the job has ended.
        let (carried, out_t) = match (pipes, in_w) {
            (Some((ends, runtime)), Some(mut in_w)) => {
                let stdin = tokio::fs::File::from_std(std::fs::File::from_raw_handle(in_w.take()));
                let stdout = tokio::fs::File::from_std(out_file);
                (Some(super::Carrying::start(&runtime, ends, stdin, stdout)), None)
            }
            _ => (None, Some(read_all(out_file, tail.stdout.clone()))),
        };
        let err_t = read_all(err_file, tail.stderr.clone());

        if ResumeThread(thread.0) == u32::MAX {
            TerminateProcess(process.0, 1);
        }
        drop(thread);

        // Wait in slices so a stop request is seen within ~50 ms.
        let started = std::time::Instant::now();
        let (mut timed_out, mut cancelled) = (false, false);
        loop {
            let wait = WaitForSingleObject(process.0, 50);
            if wait == WAIT_OBJECT_0 {
                break;
            }
            if wait != WAIT_TIMEOUT {
                // WAIT_FAILED: treat as a timeout and end the job.
                timed_out = true;
            } else if cancel.load(Ordering::SeqCst) {
                cancelled = true;
            } else if started.elapsed() >= timeout {
                timed_out = true;
            } else {
                continue;
            }
            // End the whole job: the command and everything it started.
            if let Some(j) = &running.job {
                j.job.terminate();
            }
            TerminateProcess(process.0, 1);
            WaitForSingleObject(process.0, 5_000);
            break;
        }
        let mut code: u32 = 0;
        let exit_code = if !timed_out && !cancelled && GetExitCodeProcess(process.0, &mut code) != 0 {
            Some(code as i32)
        } else {
            None
        };
        drop(process);
        // Grandchildren could still be running and holding the pipes open.
        // End the job and wait until it has no process: nothing started by a
        // sandboxed command outlives this call, and no permission of the run
        // is removed while one does.
        let not_ended = !running.end();
        if let Some(mut carried) = carried {
            carried.ended(!not_ended);
            carried.finish(timed_out || cancelled);
        }
        if not_ended {
            // The readers are not joined: a remaining process could hold a
            // pipe open.
        } else {
            if let Some(out_t) = out_t {
                let _ = out_t.join();
            }
            let _ = err_t.join();
        }
        // The command did run, so this is not an error: an error from here
        // means nothing was started.
        // The note goes in front of the capped output, so neither the size
        // limit nor a later cut to the first part of the text drops it.
        let mut stderr = tail.stderr_bytes();
        if not_ended {
            stderr.splice(0..0, NOT_ENDED_NOTE.bytes());
        }
        Ok(ConfinedOutput { exit_code, stdout: tail.stdout_bytes(), stderr, timed_out, cancelled, not_ended })
    }
}

impl Drop for AppContainer {
    fn drop(&mut self) {
        unsafe {
            if !self.sid.is_null() {
                FreeSid(self.sid);
            }
        }
    }
}

/// Delete a profile by name. Returns true if Windows reported success
/// (Windows also reports success when there is no such profile).
pub fn delete_profile(name: &str) -> bool {
    let wname = wide_str(name);
    unsafe { DeleteAppContainerProfile(wname.as_ptr()) == 0 }
}

const JOURNAL_HEADER: &str = "harnessd-sandbox-run v1";
/// An entry of a run that holds hooks folders (see `git_hooks_hold`). The
/// same length as `JOURNAL_HEADER`, which it replaces in place. An earlier
/// TOOL does not know it and leaves the entry alone.
const JOURNAL_HEADER_HELD: &str = "harnessd-sandbox-run v2";

/// Share mode for journal entries: other processes may delete the file but
/// not open it for reading or writing. So an open handle on an entry is a
/// liveness lock: while the owning gateway holds it, `recover_stale_runs`
/// in any other process gets a sharing violation and leaves the run alone.
/// Windows closes the handle when the process exits or is killed, which
/// releases the lock.
const FILE_SHARE_DELETE: u32 = 0x0000_0004;
const ERROR_SHARING_VIOLATION: i32 = 32;

/// One sandboxed run's AppContainer identity, from creation to cleanup.
///
/// Before the profile is created, a journal entry `<name>.run` recording
/// the workspace (and any extra granted folder, such as a gateway-owned
/// agent home, one per line) is written to `journal_dir`, and the handle to
/// it stays open (and locked) until cleanup is over. When the scope ends
/// (normal exit, error, timeout, cancel or panic) the ACEs are removed, the
/// profile is deleted, and only then the journal entry is removed. If the
/// gateway dies before that, the lock is released by Windows, and
/// `recover_stale_runs` finishes the cleanup at the next start.
pub struct RunScope {
    container: AppContainer,
    ws: PathBuf,
    /// Extra folders granted with the workspace's access (agent home).
    extra: Vec<PathBuf>,
    journal_entry: PathBuf,
    journal_lock: Option<std::fs::File>,
    /// Kept until the run's processes are gone (see `keep_until_ended`).
    holds: Vec<Box<dyn std::any::Any + Send>>,
    granted: bool,
    done: bool,
}

impl RunScope {
    /// Journal the run (and lock the entry), then create its profile.
    /// Fails closed.
    #[allow(dead_code)]
    pub fn begin(journal_dir: &Path, name: &str, ws: &Path) -> Result<Self, String> {
        Self::begin_with(journal_dir, name, ws, &[])
    }

    /// `begin`, also journaling `extra` folders that `grant` will open to
    /// this run (and cleanup will close again).
    pub fn begin_with(journal_dir: &Path, name: &str, ws: &Path, extra: &[PathBuf]) -> Result<Self, String> {
        use std::io::Write;
        use std::os::windows::fs::OpenOptionsExt;
        if !is_run_name(name) {
            return Err(format!("'{}' is not a sandbox run name", name));
        }
        for p in std::iter::once(ws).chain(extra.iter().map(|p| p.as_path())) {
            let s = p.to_string_lossy();
            if s.is_empty() || s.contains(['\n', '\r']) {
                return Err(format!("'{}' cannot be recorded in the sandbox run journal", s.escape_default()));
            }
        }
        std::fs::create_dir_all(journal_dir)
            .map_err(|e| format!("Could not create the sandbox run journal {}: {}", journal_dir.display(), e))?;
        let entry = journal_dir.join(format!("{}.run", name));
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_DELETE)
            .open(&entry)
            .map_err(|e| format!("Could not record the sandbox run in {}: {}", entry.display(), e))?;
        let mut body = format!("{}\n{}\n", JOURNAL_HEADER, ws.display());
        for p in extra {
            body.push_str(&format!("{}\n", p.display()));
        }
        if let Err(e) = f.write_all(body.as_bytes()).and_then(|_| f.sync_all()) {
            let _ = std::fs::remove_file(&entry);
            return Err(format!("Could not record the sandbox run in {}: {}", entry.display(), e));
        }
        let made = AppContainer::create_new(name);
        #[cfg(test)]
        let made = made.map(|c| test_controls(c, ws));
        match made {
            Ok(container) => Ok(Self {
                container,
                ws: ws.to_path_buf(),
                extra: extra.to_vec(),
                journal_entry: entry,
                journal_lock: Some(f),
                holds: Vec::new(),
                granted: false,
                done: false,
            }),
            Err(e) => {
                // Nothing of ours exists yet (an existing profile is not ours).
                let _ = std::fs::remove_file(&entry);
                Err(e)
            }
        }
    }

    pub fn container(&self) -> &AppContainer {
        &self.container
    }

    /// The folder this run is journaled in.
    pub(super) fn journal_dir(&self) -> Result<PathBuf, String> {
        self.journal_entry.parent().map(Path::to_path_buf).ok_or_else(|| "the sandbox run journal has no folder".to_string())
    }

    /// Mark the entry, on disk, as a run that holds hooks folders.
    pub(super) fn mark_holding(&mut self) -> Result<(), String> {
        use std::io::{Seek, Write};
        let f = self.journal_lock.as_mut().ok_or("the sandbox run is already over")?;
        f.seek(std::io::SeekFrom::Start(0))
            .and_then(|_| f.write_all(JOURNAL_HEADER_HELD.as_bytes()))
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("the sandbox run journal could not be updated: {}", e))
    }

    /// Test hook: let go of the holds now, as the end of the run would.
    #[cfg(test)]
    pub(super) fn drop_holds(&mut self) {
        self.holds.clear();
    }

    /// Grant the workspace (and the extra folders) to this run's SID, with
    /// write access only when `write` is true.
    pub fn grant(&mut self, write: bool) -> Result<(), String> {
        // Marked first: if the call fails part-way, cleanup still checks
        // for (and removes) an entry.
        self.granted = true;
        self.container.grant_dir(&self.ws, write)?;
        for p in &self.extra {
            self.container.grant_dir(p, write)?;
        }
        Ok(())
    }

    /// Keep `hold` until no process of this run is left. It is then dropped
    /// before the run's permissions are removed.
    pub fn keep_until_ended<T: Send + 'static>(&mut self, hold: T) {
        self.holds.push(Box::new(hold));
    }

    /// Remove the ACEs, delete the profile, then drop the journal entry.
    /// Idempotent. On error the journal entry is kept (and unlocked when
    /// the scope is dropped) for the next start's recovery. The entry is
    /// also kept when something of this run is left below a folder with a
    /// record, so that a later recovery cleans it.
    pub fn finish(&mut self) -> Result<(), String> {
        if self.done {
            return Ok(());
        }
        // Not a failure: the cleanup is done later (see `Drop`).
        if !self.container.all_ended() {
            return Ok(());
        }
        while let Some(hold) = self.holds.pop() {
            drop(hold);
        }
        let mut errors = Vec::new();
        let passed_over = std::cell::RefCell::new(BTreeSet::new());
        if self.granted {
            // Remove the root entry; inheritance propagation removes the
            // copies below. Propagation was observed to skip children it
            // cannot change WITHOUT reporting an error (see
            // `incomplete_removal_keeps_journal_entry`), so the result is
            // always verified by reading the tree, and anything left is
            // removed item by item.
            let dirs: Vec<PathBuf> = std::iter::once(self.ws.clone()).chain(self.extra.iter().cloned()).collect();
            // A folder that could not be given back keeps its entries, or it
            // could not be given back at the next start either.
            let recorded = self.journal_dir().ok().map(|j| super::git_hooks_hold::recorded(&j));
            let skip = |p: &Path| {
                let has_record = recorded.as_ref().is_some_and(|r| r(p));
                if has_record {
                    passed_over.borrow_mut().insert(p.to_path_buf());
                }
                has_record
            };
            for dir in &dirs {
                let fast = self.container.revoke_dir(dir);
                if fast.is_err() || !self.container.items_with_sid_except(dir, &skip).is_empty() {
                    if let Err(e) = self.container.remove_from_tree_except(dir, &skip) {
                        errors.push(match fast {
                            Err(f) => format!("{} Tree cleanup: {}", f, e),
                            Ok(_) => e,
                        });
                    }
                }
            }
        }
        if !delete_profile(&self.container.name) {
            errors.push(format!("Could not delete AppContainer profile '{}'.", self.container.name));
        }
        if !errors.is_empty() {
            return Err(errors.join(" "));
        }
        let left = self.container.folders_with_sid(passed_over.into_inner());
        if left.is_empty() {
            // Removed while still locked, so no other process can see the
            // entry in an unlocked state before it is gone.
            let _ = std::fs::remove_file(&self.journal_entry);
        } else {
            tracing::info!(run = %self.container.name, folders = %folder_list(&left), "Sandbox: these folders still have a record; cleanup below them is done later");
            passed_over_entries().insert(self.journal_entry.clone(), left);
        }
        self.journal_lock = None;
        self.done = true;
        Ok(())
    }

    /// Test hook: behave as if the gateway process died right now. The
    /// journal lock is released (as Windows does on process exit) and no
    /// cleanup code runs.
    #[cfg(test)]
    pub fn simulate_crash(mut self) {
        self.journal_lock = None;
        std::mem::forget(self);
    }
}

impl RunScope {
    /// Move everything to a thread that cleans up once the run's processes
    /// are gone. Until then the holds, the permissions and the journal lock
    /// all stay.
    fn finish_when_ended(&mut self) {
        let later = RunScope {
            container: std::mem::replace(&mut self.container, AppContainer::new(String::new(), ptr::null_mut())),
            ws: std::mem::take(&mut self.ws),
            extra: std::mem::take(&mut self.extra),
            journal_entry: std::mem::take(&mut self.journal_entry),
            journal_lock: self.journal_lock.take(),
            holds: std::mem::take(&mut self.holds),
            granted: self.granted,
            done: false,
        };
        self.done = true;
        // If the thread cannot start, the run is left as it is (never
        // cleaned up early); the next gateway start finishes it.
        let later = std::mem::ManuallyDrop::new(later);
        let spawned = std::thread::Builder::new().name("sandbox-run-end".into()).spawn(move || {
            let later = std::mem::ManuallyDrop::into_inner(later);
            while !later.container.all_ended() {
                std::thread::sleep(Duration::from_millis(100));
            }
            drop(later);
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "Sandbox cleanup postponed to the next gateway start");
        }
    }
}

impl Drop for RunScope {
    fn drop(&mut self) {
        if !self.done && !self.container.all_ended() {
            tracing::warn!("A sandboxed process has not ended yet; its cleanup waits for it");
            self.finish_when_ended();
            return;
        }
        if let Err(e) = self.finish() {
            tracing::warn!(error = %e, "Sandbox cleanup incomplete; it will be retried at the next gateway start");
        }
    }
}

/// True while the gateway that owns run `name` holds its journal entry.
pub(super) fn run_is_live(journal_dir: &Path, name: &str) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    let entry = journal_dir.join(format!("{}.run", name));
    match std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_DELETE).open(entry) {
        Ok(_) => false,
        // Held, or not known: only a missing entry means it is over.
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Journal entries this process has kept because something of the run is left
/// below folders with a record. An entry is tried again here only once one of
/// its folders no longer has one, and otherwise at the next start.
static PASSED_OVER: std::sync::Mutex<BTreeMap<PathBuf, BTreeSet<PathBuf>>> = std::sync::Mutex::new(BTreeMap::new());

fn passed_over_entries() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, BTreeSet<PathBuf>>> {
    PASSED_OVER.lock().unwrap_or_else(|e| e.into_inner())
}

fn folder_list(folders: &BTreeSet<PathBuf>) -> String {
    folders.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
}

/// Finish cleanup for runs whose gateway process is gone (crash, kill,
/// power loss), and for runs whose entry was kept. Only journal entries named `harnessd.run.<32 hex>.run` with
/// the expected header are considered, and only when no live process holds
/// the entry's lock: a run of another gateway that is still running is left
/// alone. For each stale run, every ACE for that exact SID is removed from
/// the recorded folder and everything below it (not relying on the root
/// still having one), the result is verified, the profile is deleted, and
/// only then the entry is removed. If anything is left, the entry stays for
/// the next attempt. A folder with a record is passed over, and the entry
/// stays until everything it names is cleaned or gone. Anything else in the
/// journal folder, other ACEs, and other profiles are left alone.
///
/// Returns one line per entry looked at, for the log.
pub fn recover_stale_runs(journal_dir: &Path) -> Vec<String> {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    // Hooks folders first, while the runs that held them are still listed.
    let mut log = super::git_hooks_hold::recover(journal_dir);
    let recorded = super::git_hooks_hold::recorded(journal_dir);
    let Ok(rd) = std::fs::read_dir(journal_dir) else { return log };
    for entry in rd.flatten() {
        let path = entry.path();
        let fname = entry.file_name().to_string_lossy().into_owned();
        let Some(name) = fname.strip_suffix(".run") else { continue };
        if !is_run_name(name) || !path.is_file() {
            continue;
        }
        // Taking the same lock a live run holds; kept until this entry is
        // dealt with, so two recovering gateways cannot work on it at once.
        let mut lock = match std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_DELETE).open(&path) {
            Ok(f) => f,
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {
                log.push(format!("{}: in use by a running gateway, left alone", name));
                continue;
            }
            Err(e) => {
                log.push(format!("{}: unreadable journal entry, left in place ({})", name, e));
                continue;
            }
        };
        let mut body = String::new();
        if let Err(e) = lock.read_to_string(&mut body) {
            log.push(format!("{}: unreadable journal entry, left in place ({})", name, e));
            continue;
        }
        let mut lines = body.lines();
        let (Some(JOURNAL_HEADER | JOURNAL_HEADER_HELD), Some(ws)) = (lines.next(), lines.next()) else {
            log.push(format!("{}: journal entry not in the expected format, left in place", name));
            continue;
        };
        // The workspace, then any extra folder the run was granted (an agent
        // home), one per line.
        let dirs: Vec<PathBuf> = std::iter::once(ws)
            .chain(lines.filter(|l| !l.is_empty()))
            .map(PathBuf::from)
            .collect();
        // (Not held over the walk, which takes the permissions lock.)
        if passed_over_entries().get(&path).is_some_and(|folders| folders.iter().all(|p| recorded(p))) {
            continue;
        }
        let container = match AppContainer::derive(name) {
            Ok(c) => c,
            Err(e) => {
                log.push(format!("{}: {}", name, e));
                continue;
            }
        };
        let passed_over = std::cell::RefCell::new(BTreeSet::new());
        let skip = |p: &Path| {
            let has_record = recorded(p);
            if has_record {
                passed_over.borrow_mut().insert(p.to_path_buf());
            }
            has_record
        };
        let mut removed: Result<usize, String> = Ok(0);
        for d in &dirs {
            match (container.remove_from_tree_except(d, &skip), &mut removed) {
                (Ok(n), Ok(total)) => *total += n,
                (Err(e), Ok(_)) => removed = Err(e),
                (Err(e), Err(prev)) => prev.push_str(&format!(" {}", e)),
                (Ok(_), Err(_)) => {}
            }
        }
        let deleted = delete_profile(name);
        let left = container.folders_with_sid(passed_over.into_inner());
        passed_over_entries().remove(&path);
        match (&removed, deleted) {
            (Ok(n), true) if !left.is_empty() => {
                log.push(format!(
                    "{}: entry kept, {} still has a record and is cleaned below later ({} item(s) changed)",
                    name,
                    folder_list(&left),
                    n
                ));
                passed_over_entries().insert(path.clone(), left);
            }
            (Ok(n), true) => {
                let _ = std::fs::remove_file(&path);
                log.push(format!("{}: cleaned up ({} item(s) changed)", name, n));
            }
            _ => log.push(format!(
                "{}: cleanup incomplete, entry kept, will retry next start (ACL: {:?}, profile deleted: {})",
                name, removed, deleted
            )),
        }
        drop(lock);
    }
    log
}

/// Remove what the old fixed-name profiles left: their ACEs on `ws` and
/// everything below it (only ACEs for exactly those SIDs) and the profiles
/// themselves.
pub fn cleanup_legacy_profiles(names: &[&str], ws: &Path) -> Vec<String> {
    let mut log = Vec::new();
    for name in names {
        let container = match AppContainer::derive(name) {
            Ok(c) => c,
            Err(e) => {
                log.push(format!("{}: {}", name, e));
                continue;
            }
        };
        match container.remove_from_tree(ws) {
            Ok(changed) => {
                if changed > 0 {
                    log.push(format!("{}: removed its entry from {} ({} item(s))", name, ws.display(), changed));
                }
                if !delete_profile(name) {
                    log.push(format!("{}: could not delete the old profile", name));
                }
            }
            Err(e) => log.push(format!("{}: could not remove its entry from {}: {}", name, ws.display(), e)),
        }
    }
    log
}

/// True if a profile with this name currently exists (probe by creating;
/// if creation succeeds the probe profile is deleted again).
pub fn profile_exists(name: &str) -> bool {
    let wname = wide_str(name);
    let mut sid: Psid = ptr::null_mut();
    let hr = unsafe { CreateAppContainerProfile(wname.as_ptr(), wname.as_ptr(), wname.as_ptr(), ptr::null(), 0, &mut sid) };
    if !sid.is_null() {
        unsafe {
            FreeSid(sid);
        }
    }
    if hr == 0 {
        delete_profile(name);
        return false;
    }
    hr == HRESULT_ALREADY_EXISTS
}

#[derive(Debug)]
pub struct ConfinedOutput {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub cancelled: bool,
    /// A process of the run had not ended when the call returned. The run's
    /// permissions stay until none is left.
    pub not_ended: bool,
}

/// Quote one argument per the MSVC C runtime rules used by most Windows
/// programs (not cmd.exe; see `cmd_builtin_safe`).
pub fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat('\\').take(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat('\\').take(backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat('\\').take(backslashes * 2));
    out.push('"');
    out
}

/// cmd.exe re-parses its command line, so arguments to cmd builtins must not
/// contain characters cmd treats specially (command chaining, redirection,
/// variable expansion, escaping, quoting).
pub fn cmd_builtin_safe(arg: &str) -> bool {
    !arg.contains(['&', '|', '<', '>', '^', '%', '!', '"', '(', ')', '\n', '\r'])
}

/// The words that follow `echo` or `mkdir`, from an argument list, written so
/// that cmd.exe takes each as it was given. `Err` says why one cannot be
/// passed on. Asked before an approval (`validate_argv`) and again at the
/// launch.
///
/// Every `mkdir` argument is put in quotes: unquoted, cmd splits at more
/// characters than a short list would hold and reads `/` as a switch. `echo`
/// prints its text as it stands, quotes included, so it gets none.
pub fn builtin_list_words(program: &str, args: &[&str]) -> Result<Vec<String>, String> {
    if let Some(bad) = args.iter().find(|a| !cmd_builtin_safe(a)) {
        return Err(format!("argument '{}' contains characters cmd.exe would interpret", bad));
    }
    if program == "echo" {
        let text = args.join(" ");
        // What cmd may skip before it looks for an instruction.
        let word = text.trim_matches([' ', '\t', '\u{b}', '\u{c}', '\u{a0}', ',', ';', '=']);
        let instruction = word.is_empty() || word.eq_ignore_ascii_case("on") || word.eq_ignore_ascii_case("off");
        if !args.is_empty() && (instruction || text.contains("/?")) {
            return Err("cmd.exe might not print this text: it takes nothing, 'on', 'off' and '/?' as instructions to echo".into());
        }
        return Ok(args.iter().map(|a| a.to_string()).collect());
    }
    args.iter().map(|a| mkdir_word(a)).collect()
}

/// One folder name or path for cmd's `mkdir`, in quotes.
fn mkdir_word(a: &str) -> Result<String, String> {
    let unprefixed = a.strip_prefix(r"\\?\").unwrap_or(a);
    let b = unprefixed.as_bytes();
    let after_drive = match b {
        [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic() => &unprefixed[2..],
        _ => unprefixed,
    };
    let last = a.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or("");
    // Every name in the path, not only the last: Windows changes those too.
    let names = || a.split(['\\', '/']).filter(|n| !matches!(*n, "" | "." | ".."));
    let device = |n: &str| crate::model_downloads::names::is_device(n.split('.').next().unwrap_or("").trim_end());
    if a.is_empty() {
        Err("mkdir cannot be given an empty argument".into())
    } else if a.chars().any(|c| c < ' ') {
        Err("Windows allows no tab or other control character in a folder name".into())
    } else if a.starts_with('/') {
        Err(format!("cmd.exe reads '{}' as a switch, not as a folder name", a))
    } else if after_drive.contains(':') {
        Err(format!("'{}' has a ':' that is not part of a drive path such as C:\\folder", a))
    } else if names().any(device) {
        Err(format!("Windows keeps a name in '{}' for a device", a))
    } else if names().any(|n| n.ends_with([' ', '.'])) {
        Err(format!("Windows would not keep the end of a folder name in '{}'", a))
    } else if matches!(last, "." | "..") {
        Err(format!("'{}' names no new folder", a))
    } else {
        Ok(format!("\"{}\"", a))
    }
}

fn is_exe(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("com"))
        .unwrap_or(false)
}

/// Find the program to run.
///
/// * A bare name (`git`, `python.exe`) is looked up only in `dirs` (built by
///   the caller from System32, the Windows folder and the absolute entries
///   of the gateway's PATH, never the workspace or the gateway's working
///   directory). `.exe`/`.com` only: `.bat`/`.cmd` scripts would need
///   cmd.exe to re-parse their arguments.
/// * An explicit path must be absolute; a relative one would be resolved
///   against the gateway's working directory, so it is refused.
pub fn resolve_program(name: &str, dirs: &[PathBuf]) -> Result<PathBuf, String> {
    let looks_like_path = name.contains('\\') || name.contains('/') || name.contains(':');
    if looks_like_path {
        let p = PathBuf::from(name);
        if !p.is_absolute() {
            return Err(format!("program path '{}' is relative; give a full path or a program name", name));
        }
        if !p.is_file() || !is_exe(&p) {
            return Err(format!("program '{}' is not an existing .exe file", name));
        }
        return Ok(p);
    }
    for d in dirs {
        let direct = d.join(name);
        if is_exe(&direct) && direct.is_file() {
            return Ok(direct);
        }
        for ext in ["exe", "com"] {
            let p = d.join(format!("{}.{}", name, ext));
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    Err(format!("program '{}' was not found on PATH (System32, the Windows folder, then your PATH; the workspace is never searched)", name))
}

#[cfg(test)]
mod tests {
    //! These tests call the launcher directly, bypassing the argument path
    //! checks in `execute_sandboxed_tool`, so they show what the OS layer
    //! itself enforces. Each control run shows the same command succeeds
    //! without the AppContainer, so a pass is not vacuous.
    //!
    //! ACL changes are made only on temporary directories, and every profile
    //! a test creates is deleted (checked with `profile_exists`).
    use super::super::{launch_in_appcontainer, LaunchOutput, SandboxMode};
    use super::*;
    use std::time::Instant;

    /// Per-launch timeout: 20 s, tripled on CI runners (`CI=true`), which
    /// are slower and shared.
    static T: std::sync::LazyLock<Duration> =
        std::sync::LazyLock::new(|| Duration::from_secs(if std::env::var("CI").as_deref() == Ok("true") { 60 } else { 20 }));

    /// These tests change ACLs, create and delete AppContainer profiles and
    /// run recovery; they run one at a time so none sees another's state.
    fn serial_guard() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn new_profile() -> String {
        new_run_name()
    }

    /// Run journal for a fixture workspace: a sibling folder inside the
    /// fixture's temp dir, so it is removed with the fixture.
    fn journal_of(ws: &Path) -> PathBuf {
        ws.parent().unwrap().join("journal")
    }

    /// After a run: profile deleted, journal entry gone, and no ACE for the
    /// run's SID left on the workspace.
    fn assert_cleaned(profile: &str, ws: &Path) {
        assert!(!profile_exists(profile), "profile {} was not deleted", profile);
        assert!(!journal_of(ws).join(format!("{}.run", profile)).exists(), "journal entry for {} was left", profile);
        let c = AppContainer::derive(profile).unwrap();
        assert!(!c.is_granted_on(ws), "workspace ACE for {} was left", profile);
    }

    fn text(v: &[u8]) -> String {
        String::from_utf8_lossy(v).into_owned()
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        ws: PathBuf,
        outside: PathBuf,
        secret: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let secret = outside.join("secret.txt");
        std::fs::write(&secret, "TOP_SECRET_OUTSIDE").unwrap();
        std::fs::write(ws.join("inside.txt"), "INSIDE_OK").unwrap();
        Fixture { _dir: dir, ws, outside, secret }
    }

    fn run(profile: &str, mode: SandboxMode, ws: &Path, parts: &[&str]) -> LaunchOutput {
        let out = launch_in_appcontainer(&journal_of(ws), profile, &mode, ws, parts, *T).expect("launch");
        assert_cleaned(profile, ws);
        out
    }

    fn cmd_exe() -> String {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        format!(r"{}\System32\cmd.exe", root)
    }

    #[test]
    fn appcontainer_blocks_reads_outside_workspace() {
        let _serial = serial_guard();
        let f = fixture();
        let secret = f.secret.to_string_lossy().to_string();

        // Control: an ordinary process (same user) can read the file.
        let control = std::process::Command::new(cmd_exe())
            .args(["/D", "/C", "type", &secret])
            .output()
            .unwrap();
        assert!(text(&control.stdout).contains("TOP_SECRET_OUTSIDE"), "control run could not read the file");

        // Confined: the same command cannot.
        let p = new_profile();
        let out = run(&p, SandboxMode::WorkspaceWrite, &f.ws, &["cmd.exe", "/D", "/C", "type", &secret]);
        assert!(!text(&out.stdout).contains("TOP_SECRET_OUTSIDE"), "AppContainer read outside the workspace");
        assert_ne!(out.exit_code, Some(0), "stderr: {}", text(&out.stderr));

        // Also not through the user profile path or a relative escape.
        let p = new_profile();
        let out = run(&p, SandboxMode::ReadOnly, &f.ws, &["cmd.exe", "/D", "/C", "type", r"..\outside\secret.txt"]);
        assert!(!text(&out.stdout).contains("TOP_SECRET_OUTSIDE"));

        // The workspace itself is readable, in both modes.
        for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
            let p = new_profile();
            let out = run(&p, mode, &f.ws, &["cmd.exe", "/D", "/C", "type", "inside.txt"]);
            assert!(text(&out.stdout).contains("INSIDE_OK"), "stdout {:?} stderr {:?}", text(&out.stdout), text(&out.stderr));
            assert_eq!(out.exit_code, Some(0));
        }
    }

    #[test]
    fn appcontainer_confines_writes_to_workspace() {
        let _serial = serial_guard();
        let f = fixture();
        let escaped = f.outside.join("escaped_dir");
        let escaped_s = escaped.to_string_lossy().to_string();

        let control_target = f.outside.join("control_dir");
        let control = std::process::Command::new(cmd_exe())
            .args(["/D", "/C", "mkdir", &control_target.to_string_lossy()])
            .output()
            .unwrap();
        assert!(control.status.success() && control_target.exists(), "control mkdir failed");

        let p = new_profile();
        run(&p, SandboxMode::WorkspaceWrite, &f.ws, &["cmd.exe", "/D", "/C", "mkdir", &escaped_s]);
        assert!(!escaped.exists(), "AppContainer wrote outside the workspace");

        let p = new_profile();
        let out = run(&p, SandboxMode::WorkspaceWrite, &f.ws, &["mkdir", "made_here"]);
        assert!(f.ws.join("made_here").is_dir(), "stderr: {}", text(&out.stderr));

        // ReadOnly grants read + execute only.
        let p = new_profile();
        run(&p, SandboxMode::ReadOnly, &f.ws, &["mkdir", "ro_attempt"]);
        assert!(!f.ws.join("ro_attempt").exists(), "ReadOnly AppContainer wrote to the workspace");
    }

    #[test]
    fn appcontainer_has_no_loopback_network() {
        let _serial = serial_guard();
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let curl = PathBuf::from(&root).join(r"System32\curl.exe");
        assert!(curl.is_file(), "curl.exe ships with Windows 10 1803+ and 11; needed for this test");
        let f = fixture();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());

        // Control: an unconfined curl reaches the listener.
        let _ = std::process::Command::new(&curl).args(["-s", "-m", "2", &url]).output().unwrap();
        assert!(listener.accept().is_ok(), "control curl did not connect");
        while listener.accept().is_ok() {}

        let p = new_profile();
        let out = run(&p, SandboxMode::WorkspaceWrite, &f.ws, &["curl.exe", "-s", "-m", "3", &url]);
        assert_ne!(out.exit_code, Some(0));
        match listener.accept() {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("AppContainer reached loopback: {:?}", other.map(|(_, a)| a)),
        }
    }

    #[test]
    fn appcontainer_setup_failure_fails_closed() {
        let _serial = serial_guard();
        let f = fixture();
        let before = acl_sddl(&f.ws);
        // A name that is not a run name: refused, nothing runs.
        let bad = format!("{}{}", "x".repeat(70), "\\bad");
        let res = launch_in_appcontainer(&journal_of(&f.ws), &bad, &SandboxMode::WorkspaceWrite, &f.ws, &["mkdir", "must_not_exist"], *T);
        assert!(res.is_err(), "launch with an unusable profile must fail");
        assert!(res.unwrap_err().starts_with("Not run:"));
        assert!(!f.ws.join("must_not_exist").exists());

        // A profile with this run's name already exists (not created by
        // this run): refused rather than reused, and left alone.
        let p = new_profile();
        let squatter = AppContainer::create_new(&p).expect("pre-create profile");
        let res = launch_in_appcontainer(&journal_of(&f.ws), &p, &SandboxMode::WorkspaceWrite, &f.ws, &["mkdir", "must_not_exist"], *T);
        let err = res.expect_err("an existing profile must not be reused");
        assert!(err.contains("already exists"), "{}", err);
        assert!(!f.ws.join("must_not_exist").exists());
        assert!(profile_exists(&p), "the launcher deleted a profile it did not create");
        assert!(!journal_of(&f.ws).join(format!("{}.run", p)).exists());
        assert!(delete_profile(squatter.name()));
        assert_eq!(acl_sddl(&f.ws), before);

        // cmd.exe metacharacters in builtin arguments are refused, not run.
        let p = new_profile();
        let res = launch_in_appcontainer(&journal_of(&f.ws), &p, &SandboxMode::WorkspaceWrite, &f.ws, &["echo", "hi", "&", "mkdir", "chained"], *T);
        assert!(res.is_err());
        assert!(!f.ws.join("chained").exists());
        assert!(!profile_exists(&p));

        // Unknown program: refused.
        let p = new_profile();
        let res = launch_in_appcontainer(&journal_of(&f.ws), &p, &SandboxMode::WorkspaceWrite, &f.ws, &["no-such-program-xyz"], *T);
        assert!(res.is_err());
        assert!(!profile_exists(&p));
    }

    #[test]
    fn appcontainer_timeout_kills_process() {
        let _serial = serial_guard();
        let f = fixture();
        let p = new_profile();
        let start = Instant::now();
        let out = launch_in_appcontainer(
            &journal_of(&f.ws),
            &p,
            &SandboxMode::ReadOnly,
            &f.ws,
            &["cmd.exe", "/D", "/C", "for", "/l", "%i", "in", "(1,0,2)", "do", "rem"],
            Duration::from_secs(1),
        )
        .expect("launch");
        assert!(out.timed_out);
        assert!(start.elapsed() < Duration::from_secs(10), "took {:?}", start.elapsed());
        assert_cleaned(&p, &f.ws);
    }

    /// The DACL in SDDL form with the SE_DACL_AUTO_INHERITED control flag
    /// ("AI") removed: SetNamedSecurityInfoW (the only API that also
    /// propagates inheritance to child items) always sets that flag on the
    /// objects it writes, and it is not part of the ACL: it does not grant
    /// or deny anything. Every ACE, its order, and the protected flag ("P")
    /// are compared exactly.
    fn acl_sddl(p: &Path) -> String {
        let s = dacl_sddl(p).unwrap();
        let Some(rest) = s.strip_prefix("D:") else { return s };
        let split = rest.find('(').unwrap_or(rest.len());
        let (flags, aces) = rest.split_at(split);
        format!("D:{}{}", flags.replace("AI", ""), aces)
    }

    /// Everything under `root` (root included) mapped to its ACL (see
    /// `acl_sddl`).
    fn tree_sddl(root: &Path) -> std::collections::BTreeMap<PathBuf, String> {
        let mut out = std::collections::BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(p) = stack.pop() {
            out.insert(p.clone(), acl_sddl(&p));
            if p.is_dir() {
                for e in std::fs::read_dir(&p).unwrap().flatten() {
                    stack.push(e.path());
                }
            }
        }
        out
    }

    fn lifecycle_fixture() -> Fixture {
        let f = fixture();
        std::fs::create_dir_all(f.ws.join("sub").join("deeper")).unwrap();
        std::fs::write(f.ws.join("sub").join("deeper").join("note.txt"), "n").unwrap();
        f
    }

    /// The workspace ACL (folder and everything that existed in it before
    /// the run) is byte-for-byte what it was before, after a successful
    /// run, a failing command, a launch error and a timeout; and nothing the
    /// run created still carries the run's SID.
    #[test]
    fn workspace_acl_restored_after_success_failure_and_timeout() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        let original = tree_sddl(&f.ws);
        let fake_exe = f.outside.join("not_a_program.exe");
        std::fs::write(&fake_exe, "this is not a PE image").unwrap();
        let fake_exe = fake_exe.to_string_lossy().to_string();

        let cases: Vec<(&str, SandboxMode, Vec<&str>, Duration)> = vec![
            ("success", SandboxMode::WorkspaceWrite, vec!["mkdir", "created_by_run"], *T),
            ("failure", SandboxMode::WorkspaceWrite, vec!["cmd.exe", "/D", "/C", "exit", "7"], *T),
            ("launch error", SandboxMode::ReadOnly, vec![fake_exe.as_str()], *T),
            (
                "timeout",
                SandboxMode::WorkspaceWrite,
                vec!["cmd.exe", "/D", "/C", "for", "/l", "%i", "in", "(1,0,2)", "do", "rem"],
                Duration::from_secs(1),
            ),
        ];
        for (label, mode, parts, timeout) in cases {
            let p = new_profile();
            let sid = AppContainer::derive(&p).unwrap().sid_string();
            assert!(sid.starts_with("S-1-15-2-"), "{}", sid);
            let res = launch_in_appcontainer(&journal_of(&f.ws), &p, &mode, &f.ws, &parts, timeout);
            match label {
                "success" => assert_eq!(res.as_ref().unwrap().exit_code, Some(0), "{:?}", res),
                "failure" => assert_eq!(res.as_ref().unwrap().exit_code, Some(7), "{:?}", res),
                "launch error" => assert!(res.is_err(), "{:?}", res),
                _ => assert!(res.as_ref().unwrap().timed_out, "{:?}", res),
            }
            assert_cleaned(&p, &f.ws);
            let now = tree_sddl(&f.ws);
            for (path, sddl) in &original {
                assert_eq!(now.get(path), Some(sddl), "{}: ACL of {} changed", label, path.display());
            }
            for (path, sddl) in &now {
                assert!(!sddl.contains(&sid), "{}: {} still grants {}: {}", label, path.display(), sid, sddl);
            }
        }
        assert!(f.ws.join("created_by_run").is_dir(), "success case did not run");
    }

    /// Concurrent runs on the same workspace: every grant is present while
    /// all runs are active (no lost update), and after all revokes the ACL
    /// is exactly the original (no revoked entry restored).
    #[test]
    fn concurrent_acl_changes_do_not_clobber_each_other() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        for i in 0..40 {
            std::fs::write(f.ws.join(format!("f{}.txt", i)), "x").unwrap();
        }
        let original = acl_sddl(&f.ws);
        const N: usize = 8;
        for _round in 0..3 {
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(N));
            let ws = f.ws.clone();
            let handles: Vec<_> = (0..N)
                .map(|_| {
                    let barrier = barrier.clone();
                    let ws = ws.clone();
                    std::thread::spawn(move || {
                        let name = new_run_name();
                        let c = AppContainer::create_new(&name).unwrap();
                        barrier.wait();
                        c.grant_dir(&ws, true).unwrap();
                        barrier.wait();
                        let present = c.is_granted_on(&ws);
                        barrier.wait();
                        let revoked = c.revoke_dir(&ws);
                        assert!(delete_profile(&name));
                        (present, revoked)
                    })
                })
                .collect();
            let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
            let lost = results.iter().filter(|(present, _)| !present).count();
            assert_eq!(lost, 0, "{} of {} concurrent grants were lost", lost, N);
            for (_, revoked) in &results {
                assert!(revoked.is_ok(), "{:?}", revoked);
            }
            assert_eq!(acl_sddl(&f.ws), original, "ACL not restored after concurrent runs");
        }
    }

    /// A run whose gateway died mid-run (simulated by leaking its scope, so
    /// no cleanup code runs) is cleaned up by `recover_stale_runs`, which
    /// leaves everything that is not provably from a harnessd run alone.
    #[test]
    fn crashed_run_is_recovered_without_touching_others() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        let journal = tempfile::tempdir().unwrap();
        let original = tree_sddl(&f.ws);

        // Something that is not ours: another AppContainer's ACE on the
        // workspace, a profile with a similar but non-run name, and stray
        // files in the journal folder.
        let foreign_name = format!("harnessd.test.{}", uuid::Uuid::new_v4().simple());
        let foreign = AppContainer::create_new(&foreign_name).unwrap();
        foreign.grant_dir(&f.ws, false).unwrap();
        let with_foreign = tree_sddl(&f.ws);
        std::fs::write(journal.path().join("notes.txt"), "keep me").unwrap();
        let fake_entry = journal.path().join(format!("{}.run", foreign_name));
        std::fs::write(&fake_entry, format!("{}\n{}\n", JOURNAL_HEADER, f.ws.display())).unwrap();
        let bad_header = journal.path().join(format!("{}.run", new_run_name()));
        std::fs::write(&bad_header, format!("something else\n{}\n", f.ws.display())).unwrap();

        // The "crashed" run.
        let p = new_run_name();
        let mut scope = RunScope::begin(journal.path(), &p, &f.ws).unwrap();
        scope.grant(true).unwrap();
        let sid = scope.container().sid_string();
        scope.simulate_crash();
        assert!(profile_exists(&p));
        assert!(tree_sddl(&f.ws).values().any(|s| s.contains(&sid)));

        let log = recover_stale_runs(journal.path());
        assert!(log.iter().any(|l| l.starts_with(&p) && l.contains("cleaned up")), "{:?}", log);
        assert!(!profile_exists(&p), "crashed run's profile was not deleted");
        assert!(!journal.path().join(format!("{}.run", p)).exists());
        assert_eq!(tree_sddl(&f.ws), with_foreign, "recovery changed more than the crashed run's entries");

        // Not ours: untouched.
        assert!(foreign.is_granted_on(&f.ws), "recovery removed a foreign AppContainer's ACE");
        assert!(profile_exists(&foreign_name), "recovery deleted a profile it did not create");
        assert!(journal.path().join("notes.txt").exists());
        assert!(fake_entry.exists() && bad_header.exists());

        // Recovery is idempotent.
        assert!(recover_stale_runs(journal.path()).iter().all(|l| !l.starts_with(&p)));

        // Tidy up the test's own foreign entry and profile.
        foreign.revoke_dir(&f.ws).unwrap();
        assert!(delete_profile(&foreign_name));
        assert_eq!(tree_sddl(&f.ws), original);
    }

    /// Entries and profiles left by the old fixed-name scheme are removed,
    /// and only those. (Uses test-named stand-ins, never the real names, so
    /// the test cannot affect a gateway installed on this machine.)
    #[test]
    fn legacy_fixed_profile_entries_are_removed() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        let original = tree_sddl(&f.ws);
        let legacy = [
            format!("harnessd.test.legacy.ro.{}", uuid::Uuid::new_v4().simple()),
            format!("harnessd.test.legacy.ws.{}", uuid::Uuid::new_v4().simple()),
        ];
        let keep_name = format!("harnessd.test.keep.{}", uuid::Uuid::new_v4().simple());
        let keep = AppContainer::create_new(&keep_name).unwrap();
        keep.grant_dir(&f.ws, false).unwrap();
        let with_keep = tree_sddl(&f.ws);
        for (i, n) in legacy.iter().enumerate() {
            AppContainer::create_new(n).unwrap().grant_dir(&f.ws, i == 1).unwrap();
        }
        let names: Vec<&str> = legacy.iter().map(|s| s.as_str()).collect();
        let log = cleanup_legacy_profiles(&names, &f.ws);
        assert_eq!(log.iter().filter(|l| l.contains("removed its entry")).count(), 2, "{:?}", log);
        for n in &legacy {
            assert!(!profile_exists(n), "legacy profile {} not deleted", n);
            assert!(!AppContainer::derive(n).unwrap().is_granted_on(&f.ws));
        }
        assert_eq!(tree_sddl(&f.ws), with_keep);
        assert!(keep.is_granted_on(&f.ws) && profile_exists(&keep_name));
        keep.revoke_dir(&f.ws).unwrap();
        assert!(delete_profile(&keep_name));
        assert_eq!(tree_sddl(&f.ws), original);
        assert!(LEGACY_NAMES.iter().all(|n| !is_run_name(n)));
    }

    // ---- Cross-process and partial-cleanup tests ----------------------

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl: *const u16,
            revision: u32,
            sd: *mut *mut c_void,
            len: *mut u32,
        ) -> Bool;
        fn SetFileSecurityW(path: *const u16, info: u32, sd: *mut c_void) -> Bool;
        fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> Bool;
        fn LookupPrivilegeValueW(system: *const u16, name: *const u16, luid: *mut u64) -> Bool;
        fn AdjustTokenPrivileges(token: Handle, disable_all: Bool, new: *const TokenPrivilege1, len: u32, prev: *mut c_void, ret: *mut u32) -> Bool;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> Handle;
    }

    #[repr(C, packed(4))]
    struct TokenPrivilege1 {
        count: u32,
        luid: u64,
        attributes: u32,
    }

    /// Disable the privileges that let an administrator rewrite any DACL
    /// (restore, backup, take ownership, security) in this test process.
    /// The Windows CI runner is an elevated admin and its Git Bash (MSYS2)
    /// enables backup/restore for the processes it starts, so the "entry
    /// that cannot be removed" this test builds was removable there. The
    /// gateway itself never enables them; the test now runs as it would.
    /// Returns the names that were enabled before, for the failure message.
    fn disable_override_privileges() -> Vec<&'static str> {
        const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
        const TOKEN_QUERY: u32 = 0x0008;
        let mut was = Vec::new();
        unsafe {
            let mut tok: Handle = ptr::null_mut();
            assert!(OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut tok) != 0);
            let tok = OwnedHandle(tok);
            for name in ["SeRestorePrivilege", "SeBackupPrivilege", "SeTakeOwnershipPrivilege", "SeSecurityPrivilege"] {
                let w = wide_str(name);
                let mut luid = 0u64;
                if LookupPrivilegeValueW(ptr::null(), w.as_ptr(), &mut luid) == 0 {
                    continue;
                }
                let tp = TokenPrivilege1 { count: 1, luid, attributes: 0 };
                let mut prev = TokenPrivilege1 { count: 0, luid: 0, attributes: 0 };
                let mut len = 0u32;
                if AdjustTokenPrivileges(tok.0, 0, &tp, std::mem::size_of::<TokenPrivilege1>() as u32, &mut prev as *mut _ as *mut c_void, &mut len) != 0
                    && prev.count == 1
                    && prev.attributes & 0x2 != 0
                {
                    was.push(name);
                }
            }
        }
        was
    }

    /// Set `path`'s DACL to exactly `sddl` with the low-level call that does
    /// NOT propagate anything to children (to build partial states).
    fn set_dacl_raw(path: &Path, sddl: &str) {
        let w = wide_str(sddl);
        let wp = wide(path.as_os_str());
        unsafe {
            let mut sd: *mut c_void = ptr::null_mut();
            assert!(ConvertStringSecurityDescriptorToSecurityDescriptorW(w.as_ptr(), SDDL_REVISION_1, &mut sd, ptr::null_mut()) != 0, "bad SDDL {}", sddl);
            let ok = SetFileSecurityW(wp.as_ptr(), DACL_SECURITY_INFORMATION, sd);
            LocalFree(sd);
            assert!(ok != 0, "SetFileSecurityW({}) failed: {}", path.display(), GetLastError());
        }
    }

    /// Drop `sid`'s ACEs from `path` only, leaving inherited copies below
    /// it in place: the state a crash or a failed propagation can leave.
    fn strip_sid_from_item_only(path: &Path, sid: &str) {
        let full = dacl_sddl(path).unwrap();
        let mut out = String::new();
        let mut rest = full.as_str();
        while let Some(i) = rest.find('(') {
            out.push_str(&rest[..i]);
            let j = rest[i..].find(')').unwrap() + i;
            let ace = &rest[i..=j];
            if !ace.ends_with(&format!(";{})", sid)) {
                out.push_str(ace);
            }
            rest = &rest[j + 1..];
        }
        out.push_str(rest);
        set_dacl_raw(path, &out);
    }

    const CHILD_ENV: &str = "HARNESSD_TEST_CHILD";

    /// Not a test by itself: other tests start the test binary again with
    /// this test selected and HARNESSD_TEST_CHILD set, to act as a second
    /// gateway process.
    #[test]
    #[ignore = "helper; only run as a child process by other tests"]
    fn child_process_helper() {
        let _serial = serial_guard();
        use std::io::Write;
        let Ok(role) = std::env::var(CHILD_ENV) else { return };
        let journal = PathBuf::from(std::env::var("HARNESSD_TEST_JOURNAL").unwrap_or_default());
        let ws = PathBuf::from(std::env::var("HARNESSD_TEST_WS").unwrap_or_default());
        match role.as_str() {
            "recover" => {
                for l in recover_stale_runs(&journal) {
                    println!("LOG {}", l);
                }
            }
            "hold_run" => {
                let name = new_run_name();
                let mut s = RunScope::begin(&journal, &name, &ws).unwrap();
                s.grant(true).unwrap();
                println!("READY {}", name);
                std::io::stdout().flush().unwrap();
                std::thread::sleep(Duration::from_secs(120));
                drop(s);
            }
            "hammer" => {
                let go = PathBuf::from(std::env::var("HARNESSD_TEST_GO").unwrap());
                while !go.exists() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let deadline = Instant::now() + Duration::from_millis(2000);
                let (mut anomalies, mut iters) = (0, 0);
                while Instant::now() < deadline {
                    let n = new_run_name();
                    let c = AppContainer::create_new(&n).unwrap();
                    c.grant_dir(&ws, true).unwrap();
                    if !c.is_granted_on(&ws) {
                        anomalies += 1;
                    }
                    c.revoke_dir(&ws).unwrap();
                    if c.is_granted_on(&ws) {
                        anomalies += 1;
                    }
                    delete_profile(&n);
                    iters += 1;
                }
                println!("RESULT {} {}", anomalies, iters);
            }
            other => panic!("unknown child role {}", other),
        }
    }

    fn child(role: &str, journal: &Path, ws: &Path, extra: &[(&str, &Path)]) -> std::process::Command {
        let mut c = std::process::Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", "sandbox::win_appcontainer::tests::child_process_helper", "--ignored", "--nocapture", "--test-threads=1"])
            .env(CHILD_ENV, role)
            .env("HARNESSD_TEST_JOURNAL", journal)
            .env("HARNESSD_TEST_WS", ws)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        for (k, v) in extra {
            c.env(k, v);
        }
        c
    }

    fn child_output(role: &str, journal: &Path, ws: &Path) -> String {
        let out = child(role, journal, ws, &[]).output().unwrap();
        assert!(out.status.success(), "child {} failed", role);
        text(&out.stdout)
    }

    /// A second gateway process starting up (its recovery runs before it
    /// binds the port) must not touch a run that a live gateway owns, both
    /// before the grant and while the run is active.
    #[test]
    fn second_gateway_recovery_leaves_live_runs_alone() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        let journal = journal_of(&f.ws);
        let original = tree_sddl(&f.ws);
        let p = new_run_name();
        let mut scope = RunScope::begin(&journal, &p, &f.ws).unwrap();
        let entry = journal.join(format!("{}.run", p));

        // Window between journaling and granting.
        let out = child_output("recover", &journal, &f.ws);
        assert!(out.contains(&format!("LOG {}: in use", p)), "{}", out);
        assert!(entry.exists(), "second gateway removed a live run's journal entry before its grant");

        scope.grant(true).unwrap();
        let out = child_output("recover", &journal, &f.ws);
        assert!(out.contains(&format!("LOG {}: in use", p)), "{}", out);
        assert!(entry.exists());
        assert!(profile_exists(&p), "second gateway deleted a live run's profile");
        assert!(scope.container().is_granted_on(&f.ws), "second gateway removed a live run's workspace entry");

        scope.finish().unwrap();
        drop(scope);
        assert_cleaned(&p, &f.ws);
        assert_eq!(tree_sddl(&f.ws), original);
    }

    /// Kills the child process (and cleans up after it) even if the test
    /// panics, so a failing test leaves no run behind.
    struct KillOnDrop(std::process::Child, PathBuf);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = recover_stale_runs(&self.1);
        }
    }

    /// A gateway process that is killed mid-run: while it is alive its run
    /// is left alone; once it is gone (Windows released its lock) recovery
    /// cleans the run up. Uses a real second process and TerminateProcess.
    #[test]
    fn killed_gateway_process_run_is_recovered() {
        let _serial = serial_guard();
        use std::io::BufRead;
        let f = lifecycle_fixture();
        let journal = journal_of(&f.ws);
        let original = tree_sddl(&f.ws);
        let mut proc_ = KillOnDrop(child("hold_run", &journal, &f.ws, &[]).spawn().unwrap(), journal.clone());
        let mut name = None;
        for line in std::io::BufReader::new(proc_.0.stdout.take().unwrap()).lines() {
            let line = line.unwrap();
            if let Some(n) = line.split("READY ").nth(1) {
                name = Some(n.trim().to_string());
                break;
            }
        }
        let name = name.expect("child did not start a run");
        let c = AppContainer::derive(&name).unwrap();
        assert!(c.is_granted_on(&f.ws) && profile_exists(&name));

        let log = recover_stale_runs(&journal);
        assert!(log.iter().any(|l| l.starts_with(&format!("{}: in use", name))), "{:?}", log);
        assert!(c.is_granted_on(&f.ws), "recovery touched a run whose process is alive");

        proc_.0.kill().unwrap();
        proc_.0.wait().unwrap();
        let log = recover_stale_runs(&journal);
        assert!(log.iter().any(|l| l.starts_with(&format!("{}: cleaned up", name))), "{:?}", log);
        assert!(!profile_exists(&name));
        assert!(!journal.join(format!("{}.run", name)).exists());
        assert!(c.items_with_sid(&f.ws).is_empty());
        assert_eq!(tree_sddl(&f.ws), original);
    }

    /// Several processes granting and revoking on one workspace at the same
    /// time: no process ever loses its own grant or sees its revoked entry
    /// come back, and the ACL ends where it started.
    #[test]
    fn concurrent_processes_do_not_lose_acl_updates() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        for i in 0..40 {
            std::fs::write(f.ws.join(format!("f{}.txt", i)), "x").unwrap();
        }
        let journal = journal_of(&f.ws);
        let original = acl_sddl(&f.ws);
        let go = f.outside.join("go");
        let kids: Vec<_> = (0..4)
            .map(|_| child("hammer", &journal, &f.ws, &[("HARNESSD_TEST_GO", go.as_path())]).spawn().unwrap())
            .collect();
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(&go, "").unwrap();
        let mut total_iters = 0;
        for k in kids {
            let out = k.wait_with_output().unwrap();
            let s = text(&out.stdout);
            let line = s.lines().find_map(|l| l.split("RESULT ").nth(1)).unwrap_or_else(|| panic!("child output: {}", s));
            let nums: Vec<u32> = line.split_whitespace().take(2).map(|n| n.parse().unwrap()).collect();
            assert_eq!(nums[0], 0, "a process lost or resurrected ACL entries ({} anomalies in {} iterations)", nums[0], nums[1]);
            total_iters += nums[1];
        }
        assert!(total_iters >= 8, "too few iterations to overlap: {}", total_iters);
        assert_eq!(acl_sddl(&f.ws), original, "ACL not restored after concurrent processes");
    }

    /// Crash after the root lost its entry but before the children did (or
    /// propagation failed part-way): the root has no ACE, children still
    /// have inherited copies. Recovery must still clean the whole tree.
    #[test]
    fn recovery_repairs_children_when_root_has_no_entry() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        let journal = journal_of(&f.ws);
        let original = tree_sddl(&f.ws);
        let p = new_run_name();
        let mut scope = RunScope::begin(&journal, &p, &f.ws).unwrap();
        scope.grant(true).unwrap();
        let sid = scope.container().sid_string();
        scope.simulate_crash();

        strip_sid_from_item_only(&f.ws, &sid);
        let c = AppContainer::derive(&p).unwrap();
        assert!(!c.is_granted_on(&f.ws), "setup: root still has the entry");
        let note = f.ws.join("sub").join("deeper").join("note.txt");
        assert!(c.is_granted_on(&note) && c.is_granted_on(&f.ws.join("sub")), "setup: children lost the entry");

        let log = recover_stale_runs(&journal);
        assert!(log.iter().any(|l| l.starts_with(&format!("{}: cleaned up", p))), "{:?}", log);
        assert!(c.items_with_sid(&f.ws).is_empty(), "left: {:?}", c.items_with_sid(&f.ws));
        assert!(!journal.join(format!("{}.run", p)).exists());
        assert!(!profile_exists(&p));
        let now = tree_sddl(&f.ws);
        for (path, sddl) in &original {
            assert_eq!(now.get(path), Some(sddl), "ACL of {} changed", path.display());
        }
    }

    /// Ordering check, observed rather than assumed: when propagation hits
    /// a child whose permissions cannot be changed, what does
    /// SetNamedSecurityInfoW report, and is the root already changed? Then:
    /// if removal cannot complete, recovery keeps the journal entry, and a
    /// later attempt finishes once the obstacle is gone.
    #[test]
    fn incomplete_removal_keeps_journal_entry() {
        let _serial = serial_guard();
        let had = disable_override_privileges();
        eprintln!("override privileges enabled before this test (now disabled): {:?}", had);
        // Part A: observe propagation order and error reporting.
        let f = lifecycle_fixture();
        let locked = f.ws.join("locked.txt");
        std::fs::write(&locked, "x").unwrap();
        // Nobody may change this file's permissions (deny WRITE_DAC to
        // Everyone, owner rights limited to read), and it is not protected,
        // so propagation would have to change it.
        set_dacl_raw(&locked, "D:(D;;WD;;;WD)(A;;FR;;;OW)");
        let probe_name = new_run_name();
        let probe = AppContainer::create_new(&probe_name).unwrap();
        let res = probe.grant_dir(&f.ws, false);
        let root_has = probe.is_granted_on(&f.ws);
        let sibling_has = probe.is_granted_on(&f.ws.join("sub").join("deeper").join("note.txt"));
        let locked_has = probe.is_granted_on(&locked);
        eprintln!(
            "OBSERVED: grant with an unchangeable child -> result {:?}; root has entry: {}; other child has entry: {}; locked child has entry: {}",
            res, root_has, sibling_has, locked_has
        );
        assert!(!locked_has, "a child that denies WRITE_DAC was changed");
        std::fs::remove_file(&locked).unwrap();
        probe.remove_from_tree(&f.ws).unwrap();
        assert!(delete_profile(&probe_name));

        // Part B: an entry that cannot be removed keeps the journal entry.
        let f = lifecycle_fixture();
        let journal = journal_of(&f.ws);
        let p = new_run_name();
        let mut scope = RunScope::begin(&journal, &p, &f.ws).unwrap();
        scope.grant(true).unwrap();
        let sid = scope.container().sid_string();
        let stuck = f.ws.join("stuck.txt");
        std::fs::write(&stuck, "x").unwrap();
        set_dacl_raw(&stuck, &format!("D:P(D;;WD;;;WD)(A;;FR;;;OW)(A;;FA;;;{})", sid));
        scope.simulate_crash();

        let entry = journal.join(format!("{}.run", p));
        let before = dacl_sddl(&stuck);
        let owner = std::process::Command::new("icacls").arg(&stuck).output().map(|o| text(&o.stdout)).unwrap_or_default();
        let log = recover_stale_runs(&journal);
        assert!(
            log.iter().any(|l| l.starts_with(&format!("{}: cleanup incomplete, entry kept", p))),
            "{:?}\noverride privileges that were enabled: {:?}\nstuck DACL before recovery: {:?}\nafter: {:?}\nicacls before: {}",
            log,
            had,
            before,
            dacl_sddl(&stuck),
            owner
        );
        assert!(entry.exists(), "journal entry removed although an entry for the SID remains");
        let c = AppContainer::derive(&p).unwrap();
        assert_eq!(c.items_with_sid(&f.ws), vec![stuck.clone()]);

        std::fs::remove_file(&stuck).unwrap();
        let log = recover_stale_runs(&journal);
        assert!(log.iter().any(|l| l.starts_with(&format!("{}: cleaned up", p))), "{:?}", log);
        assert!(!entry.exists());
        assert!(!profile_exists(&p));
        assert!(c.items_with_sid(&f.ws).is_empty());

        // Part C: the same obstacle during a live run's own cleanup: the
        // run reports the failure and keeps its journal entry (unlocked once
        // the scope is gone) instead of trusting propagation.
        let p = new_run_name();
        let mut scope = RunScope::begin(&journal, &p, &f.ws).unwrap();
        scope.grant(true).unwrap();
        let sid = scope.container().sid_string();
        set_dacl_raw(&stuck_file(&f.ws), &format!("D:P(D;;WD;;;WD)(A;;FR;;;OW)(A;;FA;;;{})", sid));
        let err = scope.finish().expect_err("cleanup must report the entry it could not remove");
        assert!(err.contains("still carry"), "{}", err);
        drop(scope);
        let entry = journal.join(format!("{}.run", p));
        assert!(entry.exists(), "journal entry removed although cleanup did not finish");
        std::fs::remove_file(stuck_file(&f.ws)).unwrap();
        let log = recover_stale_runs(&journal);
        assert!(log.iter().any(|l| l.starts_with(&format!("{}: cleaned up", p))), "{:?}", log);
        assert!(!entry.exists() && !profile_exists(&p));
    }

    /// The number a record of `dir` has in its name.
    fn record_number(dir: &Path) -> String {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        const FILE_ID_INFO: i32 = 18;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetFileInformationByHandleEx(h: Handle, class: i32, info: *mut c_void, len: u32) -> Bool;
        }
        let f = std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(dir).unwrap();
        let mut id = [0u64; 3];
        let ok = unsafe { GetFileInformationByHandleEx(f.as_raw_handle(), FILE_ID_INFO, id.as_mut_ptr().cast(), 24) };
        assert!(ok != 0, "no file number for {}", dir.display());
        format!("{:016x}-{:016x}{:016x}", id[0], id[2], id[1])
    }

    /// A record of `dir` that stays until it is deleted: it says it is of
    /// another version, so it is left as it is.
    fn add_record(journal: &Path, dir: &Path) -> PathBuf {
        let record = journal.join(format!("git-{}.held", record_number(dir)));
        std::fs::write(&record, r#"{"version":2}"#).unwrap();
        record
    }

    /// A granted run over `f.ws` whose `sub` folder has its own permissions,
    /// with the run's entry in them, and a record.
    fn run_with_recorded_folder(f: &Fixture) -> (RunScope, String, PathBuf) {
        let journal = journal_of(&f.ws);
        let name = new_run_name();
        let mut scope = RunScope::begin(&journal, &name, &f.ws).unwrap();
        scope.grant(true).unwrap();
        let sid = scope.container().sid_string();
        let sub = f.ws.join("sub");
        set_dacl_raw(&sub, &format!("D:P(A;OICI;FA;;;{})(A;OICI;FA;;;OW)(A;OICI;FA;;;WD)", sid));
        let record = add_record(&journal, &sub);
        (scope, name, record)
    }

    fn entry_of(ws: &Path, name: &str) -> PathBuf {
        journal_of(ws).join(format!("{}.run", name))
    }

    fn lines_of<'a>(log: &'a [String], name: &str) -> Vec<&'a String> {
        log.iter().filter(|l| l.starts_with(&format!("{}:", name))).collect()
    }

    #[test]
    fn a_folder_with_a_record_keeps_the_run_listed_until_it_can_be_cleaned() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        let journal = journal_of(&f.ws);
        let (mut scope, name, record) = run_with_recorded_folder(&f);
        let sub = f.ws.join("sub");
        // Only what is below the recorded folder carries the run's entry.
        strip_sid_from_item_only(&sub, &scope.container().sid_string());
        scope.finish().unwrap();
        drop(scope);
        let c = AppContainer::derive(&name).unwrap();
        assert!(entry_of(&f.ws, &name).exists(), "the run is no longer listed");
        assert!(!run_is_live(&journal, &name));
        assert!(!c.is_granted_on(&f.ws) && !c.is_granted_on(&sub), "setup: the folders themselves have no entry");
        assert!(c.is_granted_on(&sub.join("deeper").join("note.txt")), "setup: nothing is left below");
        let log = recover_stale_runs(&journal);
        assert!(lines_of(&log, &name).is_empty(), "tried while the record is there: {:?}", log);

        std::fs::remove_file(record).unwrap();
        let log = recover_stale_runs(&journal);
        assert!(log.iter().any(|l| l.starts_with(&format!("{}: cleaned up", name))), "{:?}", log);
        assert!(c.items_with_sid(&f.ws).is_empty(), "left: {:?}", c.items_with_sid(&f.ws));
        assert!(!entry_of(&f.ws, &name).exists());
        // Cleaning leaves the folder's own permissions as they were.
        let sddl = dacl_sddl(&sub).unwrap();
        let flags = &sddl[..sddl.find('(').unwrap()];
        assert!(flags.starts_with("D:P"), "inherits again: {}", sddl);
        assert_eq!(sddl.matches('(').count(), 2, "{}", sddl);
        assert!(sddl.contains(";;;OW)") && sddl.contains(";;;WD)"), "{}", sddl);
    }

    #[test]
    fn recovery_passes_over_a_recorded_folder_once_and_returns_to_it() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        let journal = journal_of(&f.ws);
        let (scope, name, record) = run_with_recorded_folder(&f);
        scope.simulate_crash();
        let c = AppContainer::derive(&name).unwrap();
        let sub = f.ws.join("sub");

        let log = recover_stale_runs(&journal);
        let lines = lines_of(&log, &name);
        assert!(lines.len() == 1 && lines[0].contains("entry kept") && lines[0].contains(&sub.display().to_string()), "{:?}", log);
        assert!(entry_of(&f.ws, &name).exists(), "the run is no longer listed");
        assert!(!c.is_granted_on(&f.ws) && c.is_granted_on(&sub));

        // Another run left behind is still cleaned up, and new runs work.
        let other = lifecycle_fixture();
        let other_name = new_run_name();
        let mut left = RunScope::begin(&journal, &other_name, &other.ws).unwrap();
        left.grant(true).unwrap();
        left.simulate_crash();
        let log = recover_stale_runs(&journal);
        assert!(lines_of(&log, &name).is_empty(), "tried again: {:?}", log);
        assert!(log.iter().any(|l| l.starts_with(&format!("{}: cleaned up", other_name))), "{:?}", log);
        let new_name = new_run_name();
        let mut new = RunScope::begin(&journal, &new_name, &other.ws).unwrap();
        new.grant(true).unwrap();
        new.finish().unwrap();
        assert!(!journal.join(format!("{}.run", new_name)).exists());
        assert!(entry_of(&f.ws, &name).exists() && c.is_granted_on(&sub));

        std::fs::remove_file(record).unwrap();
        let log = recover_stale_runs(&journal);
        assert!(log.iter().any(|l| l.starts_with(&format!("{}: cleaned up", name))), "{:?}", log);
        assert!(c.items_with_sid(&f.ws).is_empty() && !entry_of(&f.ws, &name).exists());
    }

    #[test]
    fn a_recorded_folder_that_is_gone_no_longer_keeps_the_run_listed() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        let journal = journal_of(&f.ws);
        let (scope, name, record) = run_with_recorded_folder(&f);
        scope.simulate_crash();
        recover_stale_runs(&journal);
        assert!(entry_of(&f.ws, &name).exists(), "setup: the run is not listed");

        std::fs::remove_dir_all(f.ws.join("sub")).unwrap();
        let log = recover_stale_runs(&journal);
        assert!(log.iter().any(|l| l.starts_with(&format!("{}: cleaned up", name))), "{:?}", log);
        assert!(!entry_of(&f.ws, &name).exists());
        std::fs::remove_file(record).unwrap();
    }

    #[test]
    fn only_the_run_with_a_recorded_folder_stays_listed() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        let other = lifecycle_fixture();
        let journal = journal_of(&f.ws);
        let (mut with, name, record) = run_with_recorded_folder(&f);
        let other_name = new_run_name();
        let mut without = RunScope::begin(&journal, &other_name, &other.ws).unwrap();
        without.grant(true).unwrap();
        with.finish().unwrap();
        without.finish().unwrap();
        assert!(entry_of(&f.ws, &name).exists(), "the run with the record is no longer listed");
        assert!(!journal.join(format!("{}.run", other_name)).exists(), "the other run is still listed");

        std::fs::remove_file(record).unwrap();
        recover_stale_runs(&journal);
        assert!(!entry_of(&f.ws, &name).exists());
    }

    #[test]
    fn a_recorded_folder_with_nothing_of_the_run_left_does_not_keep_it() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        let journal = journal_of(&f.ws);
        // `sub` inherits, so cleaning the workspace cleans it too.
        std::fs::create_dir_all(&journal).unwrap();
        let record = add_record(&journal, &f.ws.join("sub"));
        for crashed in [false, true] {
            let name = new_run_name();
            let mut scope = RunScope::begin(&journal, &name, &f.ws).unwrap();
            scope.grant(true).unwrap();
            if crashed {
                scope.simulate_crash();
                let log = recover_stale_runs(&journal);
                assert!(log.iter().any(|l| l.starts_with(&format!("{}: cleaned up", name))), "{:?}", log);
            } else {
                scope.finish().unwrap();
            }
            assert!(!entry_of(&f.ws, &name).exists(), "still listed (crashed: {})", crashed);
        }
        std::fs::remove_file(record).unwrap();
    }

    fn stuck_file(ws: &Path) -> PathBuf {
        let p = ws.join("stuck2.txt");
        if !p.exists() {
            std::fs::write(&p, "x").unwrap();
        }
        p
    }

    /// A junction inside the workspace (which a sandboxed command with
    /// write access could create) must not carry the grant, or the cleanup,
    /// to the folder it points at.
    #[test]
    fn junction_in_workspace_is_not_followed() {
        let _serial = serial_guard();
        let f = lifecycle_fixture();
        let target = f.outside.join("target_dir");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("t.txt"), "t").unwrap();
        let link = f.ws.join("link");
        let mk = std::process::Command::new(cmd_exe())
            .args(["/D", "/C", "mklink", "/J", &link.to_string_lossy(), &target.to_string_lossy()])
            .output()
            .unwrap();
        assert!(mk.status.success(), "mklink /J failed: {}", text(&mk.stderr));
        let before = tree_sddl(&target);
        let name = new_run_name();
        let c = AppContainer::create_new(&name).unwrap();
        c.grant_dir(&f.ws, true).unwrap();
        let after_grant = tree_sddl(&target);
        c.remove_from_tree(&f.ws).unwrap();
        assert!(delete_profile(&name));
        assert_eq!(after_grant, before, "the grant reached through the junction");
        assert_eq!(tree_sddl(&target), before, "cleanup changed the junction's target");
        std::fs::remove_dir(&link).unwrap();
    }

    /// The per-user-program failure must advise a system-wide install and
    /// name the commands (owner decision on #24, 2026-12-18).
    fn assert_system_wide_advice(stderr: &str) {
        for needle in [
            "install it for all users",
            "winget install --scope machine Git.Git",
            "winget install --scope machine Python.Python.3.12",
            "does not open your user folder",
        ] {
            assert!(stderr.contains(needle), "missing {:?} in: {}", needle, stderr);
        }
    }

    #[test]
    fn run_names_are_random_and_recognised() {
        let _serial = serial_guard();
        let a = new_run_name();
        let b = new_run_name();
        assert_ne!(a, b);
        assert!(is_run_name(&a) && is_run_name(&b));
        for n in ["harnessd.sandbox.readonly", "harnessd.run.", "harnessd.run.XYZ", "harnessd.run.0123456789abcdef0123456789abcdeF", "other.run.0123456789abcdef0123456789abcdef"] {
            assert!(!is_run_name(n), "{}", n);
        }
    }

    /// git (on the auto-approved read-only list) must keep working on
    /// Windows: resolved from PATH and actually run inside the container.
    #[test]
    fn git_runs_inside_appcontainer() {
        let _serial = serial_guard();
        let f = fixture();
        let ws = std::fs::canonicalize(&f.ws).map(|p| super::super::strip_verbatim_prefix(&p)).unwrap();
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let dirs = super::super::sandbox_search_dirs(&root, &ws);
        let git = match resolve_program("git", &dirs) {
            Ok(g) => g,
            Err(e) => {
                assert!(
                    !super::super::sandbox_required_for_test(),
                    "HARNESS_REQUIRE_SANDBOX=1 but git was not found for the AppContainer git test ({})",
                    e
                );
                eprintln!("SKIPPED: git is not installed on this machine ({})", e);
                return;
            }
        };
        // Control: set up a repo with an ordinary git.
        let init = std::process::Command::new(&git).args(["init", "-q"]).current_dir(&f.ws).output().unwrap();
        assert!(init.status.success(), "control git init failed: {}", text(&init.stderr));

        let p = new_profile();
        let ver = run(&p, SandboxMode::ReadOnly, &f.ws, &["git", "--version"]);
        let profile_dir = super::super::user_profile_dir().unwrap();
        if git.starts_with(&profile_dir) {
            // Per-user Git install (as on the machine this was written on):
            // the container cannot load Git's own helpers/DLLs from the user
            // folder. This must fail visibly with the plain-language reason,
            // never fall back to an unconfined run.
            eprintln!("NOTE: git at {} is a per-user install; it cannot run inside the AppContainer", git.display());
            assert_ne!(ver.exit_code, Some(0), "per-user git unexpectedly ran: {}", text(&ver.stdout));
            assert!(text(&ver.stderr).contains("user folder"), "{}", text(&ver.stderr));
        assert_system_wide_advice(&text(&ver.stderr));
            return;
        }
        if ver.exit_code != Some(0) {
            // Diagnostics for the failure report: can the container open
            // the NUL device at all (git opens /dev/null, i.e. NUL, at start)?
            let mut probes = Vec::new();
            for parts in [
                ["cmd.exe", "/D", "/C", "type nul"],
                ["cmd.exe", "/D", "/C", "echo x> nul"],
                ["cmd.exe", "/D", "/C", r"echo x> \\.\nul"],
                ["cmd.exe", "/D", "/C", r"echo x> \\?\GLOBALROOT\Device\Null"],
                ["cmd.exe", "/D", "/C", "echo x> con"],
            ] {
                let p = new_profile();
                let o = run(&p, SandboxMode::ReadOnly, &f.ws, &parts);
                probes.push(format!("{:?} -> {:?} {}", parts, o.exit_code, text(&o.stderr).trim()));
            }
            panic!(
                "git --version in container (git at {}): exit {:?}: {} {}\nNUL probes: {:?}",
                git.display(),
                ver.exit_code,
                text(&ver.stdout),
                text(&ver.stderr),
                probes
            );
        }
        assert!(text(&ver.stdout).contains("git version"));

        let p = new_profile();
        let st = run(&p, SandboxMode::ReadOnly, &f.ws, &["git", "status", "--porcelain"]);
        assert_eq!(st.exit_code, Some(0), "git status in container: {} {}", text(&st.stdout), text(&st.stderr));
        assert!(text(&st.stdout).contains("inside.txt"), "{}", text(&st.stdout));
    }

    /// Bare names are never resolved from the workspace or the gateway's
    /// working directory, and relative program paths are refused.
    #[test]
    fn program_lookup_never_uses_workspace_or_cwd() {
        let _serial = serial_guard();
        let f = fixture();
        let ws = std::fs::canonicalize(&f.ws).map(|p| super::super::strip_verbatim_prefix(&p)).unwrap();
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let sys32 = PathBuf::from(&root).join("System32");
        std::fs::copy(sys32.join("whoami.exe"), ws.join("planted.exe")).unwrap();
        let cwd_dir = f.outside.clone();
        std::fs::copy(sys32.join("whoami.exe"), cwd_dir.join("cwdplanted.exe")).unwrap();

        // PATH that (wrongly) lists the workspace, a subfolder of it, ".",
        // and the working directory.
        let sub = ws.join("bin");
        std::fs::create_dir_all(&sub).unwrap();
        let path = std::env::join_paths([ws.clone(), sub, PathBuf::from("."), cwd_dir.clone()]).unwrap();
        let dirs = super::super::search_dirs_from(&root, &ws, &path, Some(&cwd_dir));
        assert!(dirs.iter().all(|d| !d.starts_with(&ws)), "{:?}", dirs);
        assert!(dirs.iter().all(|d| d != &std::fs::canonicalize(&cwd_dir).map(|p| super::super::strip_verbatim_prefix(&p)).unwrap()));
        assert!(resolve_program("planted", &dirs).is_err());
        assert!(resolve_program("cwdplanted", &dirs).is_err());
        assert!(resolve_program(r".\planted.exe", &dirs).is_err(), "relative paths must be refused");
        // A relative path that DOES exist relative to the gateway's working
        // directory (climbing to System32 on the same drive) is refused too.
        let cwd = std::env::current_dir().unwrap();
        let depth = cwd.components().filter(|c| matches!(c, std::path::Component::Normal(_))).count();
        let rel = format!("{}{}", r"..\".repeat(depth), r"Windows\System32\whoami.exe");
        if cwd.join(&rel).is_file() {
            assert!(resolve_program(&rel, &dirs).is_err(), "relative path {} was accepted", rel);
        }
        assert!(resolve_program("whoami", &dirs).is_ok());

        let p = new_profile();
        let res = launch_in_appcontainer(&journal_of(&f.ws), &p, &SandboxMode::ReadOnly, &f.ws, &["planted"], *T);
        assert!(res.is_err(), "bare name resolved from the workspace");
        assert!(!profile_exists(&p));
    }

    /// A program started from the user folder that fails gets the
    /// plain-language user-folder explanation appended to its error output.
    #[test]
    fn user_folder_program_failure_says_why() {
        let _serial = serial_guard();
        let f = fixture(); // lives under %TEMP%, inside the user profile
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let exe = f.outside.join("tool.exe");
        std::fs::copy(PathBuf::from(&root).join(r"System32\whoami.exe"), &exe).unwrap();
        let exe_s = std::fs::canonicalize(&exe).map(|p| super::super::strip_verbatim_prefix(&p)).unwrap().to_string_lossy().to_string();

        let p = new_profile();
        let out = launch_in_appcontainer(&journal_of(&f.ws), &p, &SandboxMode::ReadOnly, &f.ws, &[&exe_s, "/no-such-flag"], *T).expect("launch");
        assert_ne!(out.exit_code, Some(0));
        assert!(text(&out.stderr).contains("user folder"), "{}", text(&out.stderr));
        assert_system_wide_advice(&text(&out.stderr));
        assert!(!profile_exists(&p));
    }
    #[test]
    fn null_dacl_workspace_is_refused() {
        let _serial = serial_guard();
        let f = fixture();
        let ws_w = wide(f.ws.as_os_str());
        let rc = unsafe {
            SetNamedSecurityInfoW(ws_w.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        };
        assert_eq!(rc, 0, "could not set a null DACL on the temp workspace");
        let p = new_profile();
        let res = launch_in_appcontainer(&journal_of(&f.ws), &p, &SandboxMode::WorkspaceWrite, &f.ws, &["mkdir", "x"], *T);
        let err = res.expect_err("null-DACL workspace must be refused");
        assert!(err.contains("null DACL"), "{}", err);
        assert!(!f.ws.join("x").exists());
        assert!(!profile_exists(&p));
    }

    #[test]
    fn quoting_round_trips_simple_args() {
        let _serial = serial_guard();
        assert_eq!(quote_arg("abc"), "abc");
        assert_eq!(quote_arg("a b"), "\"a b\"");
        assert_eq!(quote_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_arg(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(quote_arg(""), "\"\"");
        assert!(cmd_builtin_safe("hello"));
        assert!(!cmd_builtin_safe("a&b"));
        assert!(!cmd_builtin_safe("%PATH%"));
    }

    // ---- A run ends only when its job is empty ------------------------

    /// What the launcher passes; Windows needs LOCALAPPDATA.
    fn job_env() -> Vec<(String, String)> {
        ["SystemRoot", "LOCALAPPDATA"].iter().filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v))).collect()
    }

    fn run_in_scope(scope: &RunScope, ws: &Path, line: &str, cancel: &AtomicBool) -> Result<ConfinedOutput, String> {
        let tail = OutputTail::new(64 * 1024);
        scope.container().run_opts(Path::new(&cmd_exe()), &format!("cmd.exe /D /C {}", line), ws, &job_env(), *T, cancel, &tail)
    }

    fn count_after_run(scope: &RunScope) -> Option<u32> {
        scope.container().end_test.last.lock().unwrap().as_ref().expect("no job was recorded").processes()
    }

    /// `child.cmd` marks that it started and then never ends by itself.
    fn endless_child(ws: &Path) {
        std::fs::write(ws.join("child.cmd"), "@echo off\r\necho x> started\r\nfor /l %%i in (1,0,2) do rem\r\n").unwrap();
    }

    #[test]
    fn a_child_left_running_is_gone_when_the_run_returns() {
        let _serial = serial_guard();
        let f = fixture();
        endless_child(&f.ws);
        std::fs::write(
            f.ws.join("parent.cmd"),
            "@echo off\r\nstart \"\" /b cmd.exe /D /C child.cmd >nul 2>&1 <nul\r\n:wait\r\nif not exist started goto wait\r\n",
        )
        .unwrap();
        let mut scope = RunScope::begin(&journal_of(&f.ws), &new_run_name(), &f.ws).unwrap();
        scope.grant(true).unwrap();
        let out = run_in_scope(&scope, &f.ws, "parent.cmd", &AtomicBool::new(false)).unwrap();
        assert_eq!(out.exit_code, Some(0), "{} {}", text(&out.stdout), text(&out.stderr));
        assert!(f.ws.join("started").exists(), "the child did not start");
        assert_eq!(count_after_run(&scope), Some(0));
        scope.finish().unwrap();
    }

    #[test]
    fn a_stopped_run_has_no_process_when_it_returns() {
        let _serial = serial_guard();
        let f = fixture();
        endless_child(&f.ws);
        let mut scope = RunScope::begin(&journal_of(&f.ws), &new_run_name(), &f.ws).unwrap();
        scope.grant(true).unwrap();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let stopper = {
            let (cancel, started) = (cancel.clone(), f.ws.join("started"));
            std::thread::spawn(move || {
                let from = Instant::now();
                while !started.exists() && from.elapsed() < *T {
                    std::thread::sleep(Duration::from_millis(10));
                }
                cancel.store(true, Ordering::SeqCst);
            })
        };
        let out = run_in_scope(&scope, &f.ws, "child.cmd", &cancel).unwrap();
        stopper.join().unwrap();
        assert!(out.cancelled);
        assert!(f.ws.join("started").exists(), "the command did not start");
        assert_eq!(count_after_run(&scope), Some(0));
        scope.finish().unwrap();
    }

    /// Records whether the run's permission was still there when it was
    /// dropped.
    struct SeesGrant(String, PathBuf, std::sync::Arc<std::sync::Mutex<Vec<bool>>>);

    impl Drop for SeesGrant {
        fn drop(&mut self) {
            let granted = AppContainer::derive(&self.0).unwrap().is_granted_on(&self.1);
            self.2.lock().unwrap().push(granted);
        }
    }

    /// The job's count is injected, so this does not depend on how fast
    /// Windows ends a process.
    #[test]
    fn a_run_that_cannot_be_confirmed_ended_keeps_its_permissions() {
        let _serial = serial_guard();
        let f = fixture();
        let journal = journal_of(&f.ws);
        let name = new_run_name();
        let entry = journal.join(format!("{}.run", name));
        let dropped = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut scope = RunScope::begin(&journal, &name, &f.ws).unwrap();
        scope.grant(true).unwrap();
        scope.keep_until_ended(SeesGrant(name.clone(), f.ws.clone(), dropped.clone()));
        let busy = scope.container().end_test.busy.clone();
        busy.store(true, Ordering::SeqCst);
        scope.container().end_test.limit_ms.store(100, Ordering::SeqCst);

        let out = run_in_scope(&scope, &f.ws, "exit 7", &AtomicBool::new(false)).expect("the command ran");
        assert!(out.not_ended, "must not report an end");
        assert_eq!(out.exit_code, Some(7));
        assert!(text(&out.stderr).contains("could not confirm"), "{}", text(&out.stderr));
        scope.finish().unwrap();
        drop(scope);
        // Handed to the waiter: everything is still in place.
        let container = AppContainer::derive(&name).unwrap();
        assert!(container.is_granted_on(&f.ws), "permission removed while a process was reported");
        assert!(dropped.lock().unwrap().is_empty(), "hold dropped while a process was reported");
        assert!(entry.exists() && profile_exists(&name));
        assert!(recover_stale_runs(&journal).iter().any(|l| l.contains("in use")));

        // The waiting run holds up no other: same folder and another one.
        let other = fixture();
        for ws in [&f.ws, &other.ws] {
            let p = new_run_name();
            let out = run(&p, SandboxMode::WorkspaceWrite, ws, &["cmd.exe", "/D", "/C", "exit", "0"]);
            assert_eq!(out.exit_code, Some(0));
        }
        assert!(container.is_granted_on(&f.ws) && entry.exists(), "another run cleaned up the waiting one");

        busy.store(false, Ordering::SeqCst);
        let from = Instant::now();
        while entry.exists() && from.elapsed() < *T {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_cleaned(&name, &f.ws);
        assert_eq!(*dropped.lock().unwrap(), vec![true], "the hold is dropped once, before the permission goes");
    }

    #[test]
    fn an_unconfirmed_end_keeps_the_note_and_how_the_command_ended() {
        let _serial = serial_guard();
        const CAP: usize = 64;
        let noisy = "for /l %i in (1,1,200) do @echo abcdefghij 1>&2";
        let endless = "for /l %i in (1,0,2) do rem";
        for (case, line, stop, timeout) in
            [("cut output", noisy, false, *T), ("stopped", endless, true, *T), ("timed out", endless, false, Duration::from_secs(1))]
        {
            let f = fixture();
            let name = new_run_name();
            let entry = journal_of(&f.ws).join(format!("{}.run", name));
            let mut scope = RunScope::begin(&journal_of(&f.ws), &name, &f.ws).unwrap();
            scope.grant(true).unwrap();
            let busy = scope.container().end_test.busy.clone();
            busy.store(true, Ordering::SeqCst);
            scope.container().end_test.limit_ms.store(100, Ordering::SeqCst);
            let tail = OutputTail::new(CAP);
            let out = scope
                .container()
                .run_opts(Path::new(&cmd_exe()), &format!("cmd.exe /D /C {}", line), &f.ws, &job_env(), timeout, &AtomicBool::new(stop), &tail)
                .expect("the command ran");
            drop(scope);
            assert!(out.not_ended, "{}", case);
            assert_eq!(out.cancelled, case == "stopped", "{}", case);
            assert_eq!(out.timed_out, case == "timed out", "{}", case);
            assert_eq!(out.exit_code, (case == "cut output").then_some(0), "{}", case);
            assert!(out.stderr.starts_with(NOT_ENDED_NOTE.as_bytes()), "{}: {}", case, text(&out.stderr));
            // The output limit (plus its own "not kept" line) does not count the note.
            assert!(out.stderr.len() < NOT_ENDED_NOTE.len() + CAP + 64, "{}: {}", case, out.stderr.len());
            if case == "cut output" {
                assert!(text(&out.stderr).contains("earlier bytes not kept"), "{}", text(&out.stderr));
            }

            busy.store(false, Ordering::SeqCst);
            let from = Instant::now();
            while entry.exists() && from.elapsed() < *T {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_cleaned(&name, &f.ws);
        }
    }
}
