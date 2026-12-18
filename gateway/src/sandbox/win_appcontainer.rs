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

use std::ffi::c_void;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::Duration;

type Handle = *mut c_void;
type Bool = i32;
type Psid = *mut c_void;
type Hresult = i32;

const HRESULT_ALREADY_EXISTS: Hresult = 0x800700B7u32 as i32;

const SE_FILE_OBJECT: u32 = 1;
const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
const GRANT_ACCESS: u32 = 1;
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

/// An AppContainer profile and its SID.
///
/// `ephemeral` profiles are deleted on drop (used by tests, so test runs do
/// not leave profiles behind on the machine).
pub struct AppContainer {
    name: String,
    sid: Psid,
    ephemeral: bool,
}

unsafe impl Send for AppContainer {}

impl AppContainer {
    /// Create the profile, or open it if it already exists.
    pub fn open_or_create(name: &str, ephemeral: bool) -> Result<Self, String> {
        let wname = wide_str(name);
        let wdesc = wide_str("harnessd sandboxed tool execution");
        let mut sid: Psid = ptr::null_mut();
        let hr = unsafe {
            CreateAppContainerProfile(wname.as_ptr(), wname.as_ptr(), wdesc.as_ptr(), ptr::null(), 0, &mut sid)
        };
        if hr == HRESULT_ALREADY_EXISTS {
            let hr2 = unsafe { DeriveAppContainerSidFromAppContainerName(wname.as_ptr(), &mut sid) };
            if hr2 != 0 || sid.is_null() {
                return Err(format!("AppContainer profile '{}' exists but its SID could not be derived (HRESULT 0x{:08X}).", name, hr2 as u32));
            }
        } else if hr != 0 || sid.is_null() {
            return Err(format!("Could not create AppContainer profile '{}' (HRESULT 0x{:08X}).", name, hr as u32));
        }
        Ok(Self { name: name.to_string(), sid, ephemeral })
    }

    /// Add an inheritable ACE on `dir` for this AppContainer: read+execute,
    /// plus write+delete when `write` is true. Existing ACEs are kept.
    pub fn grant_dir(&self, dir: &Path, write: bool) -> Result<(), String> {
        let wdir = wide(dir.as_os_str());
        let mut mask = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
        if write {
            mask |= FILE_GENERIC_WRITE | DELETE;
        }
        unsafe {
            let mut old_dacl: *mut c_void = ptr::null_mut();
            let mut sd: *mut c_void = ptr::null_mut();
            let rc = GetNamedSecurityInfoW(
                wdir.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut old_dacl,
                ptr::null_mut(),
                &mut sd,
            );
            if rc != 0 {
                return Err(format!("Could not read workspace permissions for {} (error {}).", dir.display(), rc));
            }
            if old_dacl.is_null() {
                // A null DACL lets every process, including every
                // AppContainer, do anything there. Adding our entry would
                // silently replace it with a restrictive ACL instead, so
                // refuse and let the owner fix the folder.
                LocalFree(sd);
                return Err(format!(
                    "The workspace {} has no access-control list (a \"null DACL\"), which lets every program read and write it. Refusing to use it as a sandbox workspace; give it normal permissions first.",
                    dir.display()
                ));
            }
            let ea = ExplicitAccessW {
                grf_access_permissions: mask,
                grf_access_mode: GRANT_ACCESS,
                grf_inheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
                trustee: TrusteeW {
                    p_multiple_trustee: ptr::null_mut(),
                    multiple_trustee_operation: NO_MULTIPLE_TRUSTEE,
                    trustee_form: TRUSTEE_IS_SID,
                    trustee_type: TRUSTEE_IS_WELL_KNOWN_GROUP,
                    ptstr_name: self.sid as *mut u16,
                },
            };
            let mut new_dacl: *mut c_void = ptr::null_mut();
            let rc = SetEntriesInAclW(1, &ea, old_dacl, &mut new_dacl);
            if rc != 0 {
                LocalFree(sd);
                return Err(format!("Could not build workspace ACL (error {}).", rc));
            }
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
            LocalFree(sd);
            if rc != 0 {
                return Err(format!("Could not grant the sandbox access to {} (error {}).", dir.display(), rc));
            }
        }
        Ok(())
    }

    /// Run `program args...` inside this AppContainer with `cwd` as the
    /// working directory and exactly `env` as the environment.
    ///
    /// The process is created suspended, put in a kill-on-close job object
    /// before it runs any code, and killed if it outlives `timeout`.
    pub fn run(
        &self,
        program: &Path,
        command_line: &str,
        cwd: &Path,
        env: &[(String, String)],
        timeout: Duration,
    ) -> Result<ConfinedOutput, String> {
        unsafe { self.run_inner(program, command_line, cwd, env, timeout) }
    }

    unsafe fn run_inner(
        &self,
        program: &Path,
        command_line: &str,
        cwd: &Path,
        env: &[(String, String)],
        timeout: Duration,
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
        // stdin: child reads from `in_r`; we close `in_w` right away (EOF).
        let (in_r, in_w) = mk_pipe()?;
        let (mut out_r, out_w) = mk_pipe()?;
        let (mut err_r, err_w) = mk_pipe()?;
        drop(in_w);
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
                return Err("Could not place the sandboxed process in its job object; it was killed before running.".into());
            }
        };

        let out_file = std::fs::File::from_raw_handle(out_r.take());
        let err_file = std::fs::File::from_raw_handle(err_r.take());
        let read_all = |mut f: std::fs::File| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = f.read_to_end(&mut buf);
                buf
            })
        };
        let out_t = read_all(out_file);
        let err_t = read_all(err_file);

        if ResumeThread(thread.0) == u32::MAX {
            TerminateProcess(process.0, 1);
        }
        drop(thread);

        let millis = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
        let wait = WaitForSingleObject(process.0, millis);
        let timed_out = wait == WAIT_TIMEOUT;
        if wait != WAIT_OBJECT_0 {
            TerminateProcess(process.0, 1);
            WaitForSingleObject(process.0, 5_000);
        }
        let mut code: u32 = 0;
        let exit_code = if !timed_out && GetExitCodeProcess(process.0, &mut code) != 0 {
            Some(code as i32)
        } else {
            None
        };
        drop(process);
        // Grandchildren could still hold the pipes open. Closing the job
        // (kill-on-close) ends every process left in it, so the readers see
        // EOF. Nothing started by a sandboxed command outlives it.
        drop(job);
        let stdout = out_t.join().unwrap_or_default();
        let stderr = err_t.join().unwrap_or_default();
        Ok(ConfinedOutput { exit_code, stdout, stderr, timed_out })
    }
}

impl Drop for AppContainer {
    fn drop(&mut self) {
        unsafe {
            if !self.sid.is_null() {
                FreeSid(self.sid);
            }
            if self.ephemeral {
                let wname = wide_str(&self.name);
                DeleteAppContainerProfile(wname.as_ptr());
            }
        }
    }
}

/// Delete a profile by name. Returns true if Windows reported success.
pub fn delete_profile(name: &str) -> bool {
    let wname = wide_str(name);
    unsafe { DeleteAppContainerProfile(wname.as_ptr()) == 0 }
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

    const T: Duration = Duration::from_secs(20);

    fn new_profile() -> String {
        format!("harnessd.test.{}", uuid::Uuid::new_v4().simple())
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
        let out = launch_in_appcontainer(profile, true, &mode, ws, parts, T).expect("launch");
        assert!(!profile_exists(profile), "test profile {} was not deleted", profile);
        out
    }

    fn cmd_exe() -> String {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        format!(r"{}\System32\cmd.exe", root)
    }

    #[test]
    fn appcontainer_blocks_reads_outside_workspace() {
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
        let f = fixture();
        // Invalid profile name: profile creation fails, so nothing may run.
        let bad = format!("{}{}", "x".repeat(70), "\\bad");
        let res = launch_in_appcontainer(&bad, true, &SandboxMode::WorkspaceWrite, &f.ws, &["mkdir", "must_not_exist"], T);
        assert!(res.is_err(), "launch with an unusable profile must fail");
        assert!(res.unwrap_err().starts_with("Not run:"));
        assert!(!f.ws.join("must_not_exist").exists());

        // cmd.exe metacharacters in builtin arguments are refused, not run.
        let p = new_profile();
        let res = launch_in_appcontainer(&p, true, &SandboxMode::WorkspaceWrite, &f.ws, &["echo", "hi", "&", "mkdir", "chained"], T);
        assert!(res.is_err());
        assert!(!f.ws.join("chained").exists());
        assert!(!profile_exists(&p));

        // Unknown program: refused.
        let p = new_profile();
        let res = launch_in_appcontainer(&p, true, &SandboxMode::WorkspaceWrite, &f.ws, &["no-such-program-xyz"], T);
        assert!(res.is_err());
        assert!(!profile_exists(&p));
    }

    #[test]
    fn appcontainer_timeout_kills_process() {
        let f = fixture();
        let p = new_profile();
        let start = Instant::now();
        let out = launch_in_appcontainer(
            &p,
            true,
            &SandboxMode::ReadOnly,
            &f.ws,
            &["cmd.exe", "/D", "/C", "for", "/l", "%i", "in", "(1,0,2)", "do", "rem"],
            Duration::from_secs(1),
        )
        .expect("launch");
        assert!(out.timed_out);
        assert!(start.elapsed() < Duration::from_secs(10), "took {:?}", start.elapsed());
        assert!(!profile_exists(&p));
    }

    /// git (on the auto-approved read-only list) must keep working on
    /// Windows: resolved from PATH and actually run inside the container.
    #[test]
    fn git_runs_inside_appcontainer() {
        let f = fixture();
        let ws = std::fs::canonicalize(&f.ws).map(|p| super::super::strip_verbatim_prefix(&p)).unwrap();
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let dirs = super::super::sandbox_search_dirs(&root, &ws);
        let git = match resolve_program("git", &dirs) {
            Ok(g) => g,
            Err(e) => {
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
            return;
        }
        assert_eq!(ver.exit_code, Some(0), "git --version in container: {} {}", text(&ver.stdout), text(&ver.stderr));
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
        let res = launch_in_appcontainer(&p, true, &SandboxMode::ReadOnly, &f.ws, &["planted"], T);
        assert!(res.is_err(), "bare name resolved from the workspace");
        assert!(!profile_exists(&p));
    }

    /// A program started from the user folder that fails gets the
    /// plain-language user-folder explanation appended to its error output.
    #[test]
    fn user_folder_program_failure_says_why() {
        let f = fixture(); // lives under %TEMP%, inside the user profile
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let exe = f.outside.join("tool.exe");
        std::fs::copy(PathBuf::from(&root).join(r"System32\whoami.exe"), &exe).unwrap();
        let exe_s = std::fs::canonicalize(&exe).map(|p| super::super::strip_verbatim_prefix(&p)).unwrap().to_string_lossy().to_string();

        let p = new_profile();
        let out = launch_in_appcontainer(&p, true, &SandboxMode::ReadOnly, &f.ws, &[&exe_s, "/no-such-flag"], T).expect("launch");
        assert_ne!(out.exit_code, Some(0));
        assert!(text(&out.stderr).contains("user folder"), "{}", text(&out.stderr));
        assert!(!profile_exists(&p));
    }
    #[test]
    fn null_dacl_workspace_is_refused() {
        let f = fixture();
        let ws_w = wide(f.ws.as_os_str());
        let rc = unsafe {
            SetNamedSecurityInfoW(ws_w.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        };
        assert_eq!(rc, 0, "could not set a null DACL on the temp workspace");
        let p = new_profile();
        let res = launch_in_appcontainer(&p, true, &SandboxMode::WorkspaceWrite, &f.ws, &["mkdir", "x"], T);
        let err = res.expect_err("null-DACL workspace must be refused");
        assert!(err.contains("null DACL"), "{}", err);
        assert!(!f.ws.join("x").exists());
        assert!(!profile_exists(&p));
    }

    #[test]
    fn quoting_round_trips_simple_args() {
        assert_eq!(quote_arg("abc"), "abc");
        assert_eq!(quote_arg("a b"), "\"a b\"");
        assert_eq!(quote_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_arg(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(quote_arg(""), "\"\"");
        assert!(cmd_builtin_safe("hello"));
        assert!(!cmd_builtin_safe("a&b"));
        assert!(!cmd_builtin_safe("%PATH%"));
    }
}