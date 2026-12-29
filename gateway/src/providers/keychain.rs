use anyhow::{anyhow, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(not(target_os = "windows"))]
use std::process::Stdio;
use std::sync::{Arc, RwLock};

pub const KEYCHAIN_SERVICE_NAME: &str = "harness-byok";

/// Build a sanitized `std::process::Command` with `env_clear()` applied so provider API keys
/// and other sensitive environment variables can NEVER leak into spawned child processes.
pub fn sanitized_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear();
    #[cfg(target_os = "windows")]
    {
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let safe_path = format!(r"{}\System32;{}", sys_root, sys_root);
        cmd.env("SystemRoot", sys_root);
        cmd.env("PATH", safe_path);
    }
    #[cfg(not(target_os = "windows"))]
    {
        cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    }
    cmd
}

/// Pluggable OS keychain backend for BYOK provider API keys.
pub trait KeychainBackend: Send + Sync {
    /// Honest human-readable label of the active storage backend.
    fn label(&self) -> &'static str;
    /// True if secrets persist across process restarts in a real OS keychain.
    fn is_persistent(&self) -> bool;
    /// True if reading a key can make the system ask the owner, for a password
    /// say. Only a store that says it cannot is read without being asked to.
    fn may_ask(&self) -> bool {
        true
    }
    fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()>;
    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>>;
    fn delete_secret(&self, service: &str, account: &str) -> Result<()>;
}

/// A save the key store did not answer to. Asking it again would wait as long.
#[derive(Debug)]
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub struct SaveNotAnswered(pub &'static str);

impl std::fmt::Display for SaveNotAnswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for SaveNotAnswered {}

/// What `security` ends with where there is no such item: the low byte of
/// errSecItemNotFound (-25300).
const MAC_NO_SUCH_ITEM: i32 = 44;

/// The programs some systems' key stores are read with.
#[allow(dead_code)] // Each system runs its own; every one is tested on all.
#[derive(Clone, Copy)]
enum KeyProgram {
    MacSecurity,
    SecretTool,
}

/// What a failed read by one of them means: `Ok(None)` where it says there is
/// no such key, an error where the store could not be read. The error has none
/// of the program's own words.
#[allow(dead_code)]
fn failed_read(program: KeyProgram, code: Option<i32>, stderr: &[u8]) -> Result<Option<String>> {
    let no_such_key = match program {
        KeyProgram::MacSecurity => code == Some(MAC_NO_SUCH_ITEM),
        // It ends without a word; a failure says why.
        KeyProgram::SecretTool => code.is_some() && stderr.is_empty(),
    };
    match (no_such_key, program) {
        (true, _) => Ok(None),
        (false, KeyProgram::MacSecurity) => Err(anyhow!("The macOS keychain could not be read.")),
        (false, KeyProgram::SecretTool) => Err(anyhow!("The Secret Service could not be read.")),
    }
}

/// Clearly-labeled in-memory fallback when no OS keychain is available.
#[derive(Default)]
pub struct MemoryFallbackKeychain {
    store: RwLock<HashMap<(String, String), String>>,
}

impl KeychainBackend for MemoryFallbackKeychain {
    fn label(&self) -> &'static str {
        "memory_only_fallback"
    }

    fn is_persistent(&self) -> bool {
        false
    }

    fn may_ask(&self) -> bool {
        false
    }

    fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()> {
        self.store
            .write()
            .unwrap()
            .insert((service.to_string(), account.to_string()), secret.to_string());
        Ok(())
    }

    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>> {
        Ok(self
            .store
            .read()
            .unwrap()
            .get(&(service.to_string(), account.to_string()))
            .cloned())
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<()> {
        self.store
            .write()
            .unwrap()
            .remove(&(service.to_string(), account.to_string()));
        Ok(())
    }
}

/// Windows Credential Manager backend via direct `advapi32.dll` FFI (zero external crates).
#[cfg(target_os = "windows")]
pub struct WindowsCredentialManager;

#[cfg(target_os = "windows")]
mod win_cred {
    use super::*;
    use std::ffi::c_void;
    use std::ptr;

    const CRED_TYPE_GENERIC: u32 = 1;
    const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
    const ERROR_NOT_FOUND: u32 = 1168;

    #[repr(C)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[repr(C)]
    struct CredentialW {
        flags: u32,
        type_: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: FileTime,
        credential_blob_size: u32,
        credential_blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn CredWriteW(credential: *const CredentialW, flags: u32) -> i32;
        fn CredReadW(
            target_name: *const u16,
            type_: u32,
            flags: u32,
            credential: *mut *mut CredentialW,
        ) -> i32;
        fn CredDeleteW(target_name: *const u16, type_: u32, flags: u32) -> i32;
        fn CredFree(buffer: *mut c_void);
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLastError() -> u32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn target_name(service: &str, account: &str) -> Vec<u16> {
        to_wide(&format!("{}:{}", service, account))
    }

    impl KeychainBackend for WindowsCredentialManager {
        fn label(&self) -> &'static str {
            "windows_credential_manager"
        }

        fn is_persistent(&self) -> bool {
            true
        }

        // The signed-in user's own credentials are read without a prompt.
        fn may_ask(&self) -> bool {
            false
        }

        fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()> {
            let mut target = target_name(service, account);
            let mut user = to_wide(account);
            let mut blob = secret.as_bytes().to_vec();
            let cred = CredentialW {
                flags: 0,
                type_: CRED_TYPE_GENERIC,
                target_name: target.as_mut_ptr(),
                comment: ptr::null_mut(),
                last_written: FileTime {
                    dw_low_date_time: 0,
                    dw_high_date_time: 0,
                },
                credential_blob_size: blob.len() as u32,
                credential_blob: blob.as_mut_ptr(),
                persist: CRED_PERSIST_LOCAL_MACHINE,
                attribute_count: 0,
                attributes: ptr::null_mut(),
                target_alias: ptr::null_mut(),
                user_name: user.as_mut_ptr(),
            };
            let ok = unsafe { CredWriteW(&cred, 0) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                return Err(anyhow!("CredWriteW failed with Win32 error {}", err));
            }
            Ok(())
        }

        fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>> {
            let target = target_name(service, account);
            let mut pcred: *mut CredentialW = ptr::null_mut();
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut pcred) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(None);
                }
                return Err(anyhow!("CredReadW failed with Win32 error {}", err));
            }
            let secret = unsafe {
                let c = &*pcred;
                let slice = if c.credential_blob.is_null() || c.credential_blob_size == 0 {
                    &[]
                } else {
                    std::slice::from_raw_parts(c.credential_blob, c.credential_blob_size as usize)
                };
                let s = String::from_utf8_lossy(slice).to_string();
                CredFree(pcred as *mut c_void);
                s
            };
            Ok(Some(secret))
        }

        fn delete_secret(&self, service: &str, account: &str) -> Result<()> {
            let target = target_name(service, account);
            let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(());
                }
                return Err(anyhow!("CredDeleteW failed with Win32 error {}", err));
            }
            Ok(())
        }
    }
}

/// Format an interactive `/usr/bin/security -i` command line for `add-generic-password`
/// so the secret is sent over stdin and never appears in `argv` / `ps`.
/// Takes only what is read back as it was given: printable ASCII with no space
/// at either end, in a line of at most `MAC_LINE_MAX` bytes. So no newline or
/// NUL byte can start a second interactive command.
pub fn format_macos_security_stdin_add(service: &str, account: &str, secret: &str) -> Result<String> {
    for (name, val) in [("service", service), ("account", account), ("secret", secret)] {
        let printable = val.bytes().all(|b| (b' '..=b'~').contains(&b));
        if !printable || val.starts_with(' ') || val.ends_with(' ') {
            return Err(anyhow!(
                "macOS keychain {} must be printable ASCII with no space at either end",
                name
            ));
        }
    }
    let quote = |s: &str| {
        let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{}\"", escaped)
    };
    let line = format!(
        "add-generic-password -U -s {} -a {} -w {}\n",
        quote(service),
        quote(account),
        quote(secret)
    );
    if line.len() > MAC_LINE_MAX {
        return Err(anyhow!("The macOS keychain cannot keep a key this long."));
    }
    Ok(line)
}

/// The longest line `security` is given, its newline included.
const MAC_LINE_MAX: usize = 4000;

/// How long a save, a read or a removal may take in a key program. A locked
/// key store asks the owner for a password meanwhile.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const CALL_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// How a key program ended and what it said.
#[cfg(any(target_os = "linux", target_os = "macos", all(test, unix)))]
struct Ran {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[cfg(any(target_os = "linux", target_os = "macos", all(test, unix)))]
fn read_aside(
    mut from: impl std::io::Read + Send + 'static,
) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if from.read_to_end(&mut bytes).is_ok() {
            let _ = send.send(bytes);
        }
    });
    receive
}

/// Runs a key program with `args`, giving it `input`. `None` if it could not be
/// run or was not done within `limit`; it is ended then.
#[cfg(any(target_os = "linux", target_os = "macos", all(test, unix)))]
fn run_within(
    mut command: Command,
    args: &[&str],
    input: Option<&[u8]>,
    limit: std::time::Duration,
) -> Option<Ran> {
    use std::io::Write;
    use std::time::{Duration, Instant};
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = command
        .args(args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + limit;
    let stdout = read_aside(child.stdout.take()?);
    let stderr = read_aside(child.stderr.take()?);
    // Written aside, so that a program that does not read holds up nothing past
    // the limit. Closed once written, so that the program sees the end of it.
    let written = match input {
        Some(input) => {
            let (mut pipe, input) = (child.stdin.take()?, input.to_vec());
            let (send, receive) = std::sync::mpsc::channel();
            std::thread::spawn(move || send.send(pipe.write_all(&input).is_ok()));
            Some(receive)
        }
        None => None,
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => break None,
        }
    };
    let Some(status) = status else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let rest = || {
        deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_secs(1))
    };
    // Nothing counts that ended without taking the input.
    if let Some(written) = written {
        if !written.recv_timeout(rest()).unwrap_or(false) {
            return None;
        }
    }
    Some(Ran {
        status,
        stdout: stdout.recv_timeout(rest()).ok()?,
        stderr: stderr.recv_timeout(rest()).ok()?,
    })
}

/// macOS Keychain backend using `/usr/bin/security` with `env_clear()`. Built
/// for the tests on every Unix, with a stand-in program.
#[cfg(any(target_os = "macos", all(test, unix)))]
pub struct MacosKeychain {
    program: &'static str,
    limit: std::time::Duration,
}

#[cfg(any(target_os = "macos", all(test, unix)))]
impl MacosKeychain {
    fn run(&self, args: &[&str], input: Option<&[u8]>) -> Option<Ran> {
        run_within(sanitized_command(self.program), args, input, self.limit)
    }
}

#[cfg(any(target_os = "macos", all(test, unix)))]
impl KeychainBackend for MacosKeychain {
    fn label(&self) -> &'static str {
        "macos_keychain"
    }

    fn is_persistent(&self) -> bool {
        true
    }

    fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()> {
        let name = entry_name(service, account)
            .ok_or_else(|| anyhow!("TOOL saves no key under this name."))?;
        let stdin_cmd = format_macos_security_stdin_add(KEYCHAIN_SERVICE_NAME, &name, secret)?;
        match self.run(&["-i"], Some(stdin_cmd.as_bytes())) {
            Some(ran) if ran.status.success() => Ok(()),
            Some(_) => Err(anyhow!("macOS security -i add-generic-password failed")),
            None => Err(SaveNotAnswered("The macOS keychain did not answer the save.").into()),
        }
    }

    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>> {
        // Nothing is saved under any other name.
        let Some(name) = entry_name(service, account) else {
            return Ok(None);
        };
        let (service, account) = (KEYCHAIN_SERVICE_NAME, name.as_ref());
        let args = ["find-generic-password", "-s", service, "-a", account, "-w"];
        let out = self
            .run(&args, None)
            .ok_or_else(|| anyhow!("The macOS keychain could not be read."))?;
        if !out.status.success() {
            return failed_read(KeyProgram::MacSecurity, out.status.code(), &out.stderr);
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if s.is_empty() {
            Ok(None)
        } else {
            Ok(Some(s))
        }
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<()> {
        // Nothing is saved under any other name, so none is to be removed.
        let Some(name) = entry_name(service, account) else {
            return Ok(());
        };
        let (service, account) = (KEYCHAIN_SERVICE_NAME, name.as_ref());
        let args = ["delete-generic-password", "-s", service, "-a", account];
        match self.run(&args, None) {
            // Removed, or nothing was there.
            Some(ran)
                if ran.status.success() || ran.status.code() == Some(MAC_NO_SUCH_ITEM) =>
            {
                Ok(())
            }
            _ => Err(anyhow!("The macOS keychain did not remove the key.")),
        }
    }
}

/// The folders `secret-tool` is looked for in: the PATH of
/// [`sanitized_command`] outside Windows.
#[allow(dead_code)] // Used on Linux; tested on all systems.
const PROGRAM_FOLDERS: [&str; 3] = ["/usr/local/bin", "/usr/bin", "/bin"];

#[allow(dead_code)]
fn find_secret_tool(is_file: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    PROGRAM_FOLDERS
        .iter()
        .map(|folder| Path::new(folder).join("secret-tool"))
        .find(|path| is_file(path))
}

/// A D-Bus address that names local sockets only: `unix:path=…` or
/// `unix:abstract=…`, each with an optional guid, alone or in a list.
#[allow(dead_code)]
fn local_bus_address(address: &str) -> bool {
    let one = |entry: &str| {
        let Some(pairs) = entry.strip_prefix("unix:") else {
            return false;
        };
        let (mut socket, mut guid) = (false, false);
        for pair in pairs.split(',') {
            let Some((key, value)) = pair.split_once('=') else {
                return false;
            };
            let seen = match key {
                "path" if value.starts_with('/') => &mut socket,
                "abstract" if !value.is_empty() => &mut socket,
                "guid" if !value.is_empty() => &mut guid,
                _ => return false,
            };
            if std::mem::replace(seen, true) {
                return false;
            }
        }
        socket
    };
    address.split(';').all(one)
}

/// What `secret-tool` is given besides the PATH. `folder` is what is at
/// `runtime`: whether it is a folder, and whose. `me` is this user.
#[allow(dead_code)]
fn session_variables(
    bus: Option<&str>,
    runtime: Option<&str>,
    folder: Option<(bool, u32)>,
    me: u32,
) -> Vec<(&'static str, String)> {
    let mut passed = Vec::new();
    if let Some(bus) = bus.filter(|b| local_bus_address(b)) {
        passed.push(("DBUS_SESSION_BUS_ADDRESS", bus.to_string()));
    }
    if let Some(runtime) = runtime.filter(|r| r.starts_with('/') && folder == Some((true, me))) {
        passed.push(("XDG_RUNTIME_DIR", runtime.to_string()));
    }
    passed
}

/// Whether a lookup of a name that nothing is saved under ended as a Secret
/// Service that answers ends it: unsuccessful and without a word.
#[allow(dead_code)]
fn answers_no_such_key(success: bool, code: Option<i32>, stderr: &[u8]) -> bool {
    !success && matches!(failed_read(KeyProgram::SecretTool, code, stderr), Ok(None))
}

/// The names TOOL saves keys under, apart from those of egress rules.
pub(super) const KEY_NAMES: &[&str] = &[
    "claude",
    "gemini",
    "openai",
    "openrouter",
    "opencode",
    "deepseek",
    "minimax",
    "qwen",
    "bedrock",
    "azure_foundry",
    "databricks",
    "openai_compat",
    "ollama_cloud",
];

/// What the name in an egress rule's `egress:<name>` key is made of.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
const RULE_NAME_CHARACTERS: &str = "abcdefghijklmnopqrstuvwxyz0123456789-_.";

/// The name of an entry as it is passed to another program, in TOOL's own
/// text: one off `KEY_NAMES`, or for an egress rule's key the prefix and then
/// the rule's characters, each taken from `RULE_NAME_CHARACTERS`. `None` for
/// any other name. It is built from our own text so that anyone, also a code
/// scanner, can see that no name from a request reaches the command line.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn name_to_pass(name: &str) -> Option<std::borrow::Cow<'static, str>> {
    use crate::egress::cred_proxy::{secret_name_ok, SECRET_PREFIX};
    use std::borrow::Cow;
    if let Some(&known) = KEY_NAMES.iter().find(|&&known| known == name) {
        return Some(Cow::Borrowed(known));
    }
    let rule = name.strip_prefix(SECRET_PREFIX).filter(|r| secret_name_ok(r))?;
    let mut own = SECRET_PREFIX.to_string();
    for character in rule.chars() {
        let at = RULE_NAME_CHARACTERS.find(character)?;
        own.push(char::from(RULE_NAME_CHARACTERS.as_bytes()[at]));
    }
    Some(Cow::Owned(own))
}

/// The name to pass for an entry of TOOL's own, under its one service.
#[cfg(any(target_os = "linux", target_os = "macos", all(test, unix)))]
fn entry_name(service: &str, account: &str) -> Option<std::borrow::Cow<'static, str>> {
    name_to_pass(account).filter(|_| service == KEYCHAIN_SERVICE_NAME)
}

/// The Linux Secret Service, through `secret-tool`. Built for the tests on
/// every Unix, with a stand-in program.
#[cfg(any(target_os = "linux", all(test, unix)))]
mod secret_service {
    use super::*;
    use std::time::Duration;

    /// For the look at start.
    #[cfg(target_os = "linux")]
    const PROBE_LIMIT: Duration = Duration::from_secs(5);

    /// `secret-tool` cuts its input here and still reports success.
    const MAX_KEY_BYTES: usize = 8192;

    pub struct LinuxSecretService {
        pub(super) program: PathBuf,
        pub(super) variables: Vec<(&'static str, String)>,
        pub(super) limit: Duration,
    }

    impl LinuxSecretService {
        /// `None` if the program could not be run or was not done within
        /// `limit`; it is ended then.
        pub(super) fn run(
            &self,
            args: &[&str],
            input: Option<&[u8]>,
            limit: Duration,
        ) -> Option<Ran> {
            let mut command = sanitized_command(self.program.to_str()?);
            command.envs(self.variables.iter().map(|(name, value)| (name, value)));
            run_within(command, args, input, limit)
        }

        /// Looks a name up that nothing can be saved under. Writes nothing.
        pub(super) fn answers(&self, limit: Duration) -> bool {
            let name = uuid::Uuid::new_v4().to_string();
            self.run(
                &["lookup", "service", "harness-byok-probe", "account", &name],
                None,
                limit,
            )
            .is_some_and(|ran| {
                answers_no_such_key(ran.status.success(), ran.status.code(), &ran.stderr)
            })
        }
    }

    impl KeychainBackend for LinuxSecretService {
        fn label(&self) -> &'static str {
            "linux_secret_service"
        }

        fn is_persistent(&self) -> bool {
            true
        }

        fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()> {
            if secret.len() > MAX_KEY_BYTES {
                return Err(anyhow!("The Secret Service cannot keep a key this long."));
            }
            let name = entry_name(service, account)
                .ok_or_else(|| anyhow!("TOOL saves no key under this name."))?;
            let (service, account) = (KEYCHAIN_SERVICE_NAME, name.as_ref());
            let label = format!("{} ({})", service, account);
            let args = [
                "store", "--label", &label, "service", service, "account", account,
            ];
            match self.run(&args, Some(secret.as_bytes()), self.limit) {
                Some(ran) if ran.status.success() => Ok(()),
                Some(_) => Err(anyhow!("The Secret Service did not save the key.")),
                None => Err(SaveNotAnswered("The Secret Service did not save the key.").into()),
            }
        }

        fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>> {
            // Nothing is saved under any other name.
            let Some(name) = entry_name(service, account) else {
                return Ok(None);
            };
            let (service, account) = (KEYCHAIN_SERVICE_NAME, name.as_ref());
            let ran = self
                .run(
                    &["lookup", "service", service, "account", account],
                    None,
                    self.limit,
                )
                .ok_or_else(|| anyhow!("The Secret Service could not be read."))?;
            if !ran.status.success() {
                return failed_read(KeyProgram::SecretTool, ran.status.code(), &ran.stderr);
            }
            let s = String::from_utf8_lossy(&ran.stdout).trim().to_string();
            Ok(Some(s).filter(|s| !s.is_empty()))
        }

        fn delete_secret(&self, service: &str, account: &str) -> Result<()> {
            let not_removed = || anyhow!("The Secret Service did not remove the key.");
            // Nothing is saved under any other name, so none is to be removed.
            let Some(name) = entry_name(service, account) else {
                return Ok(());
            };
            let (service, account) = (KEYCHAIN_SERVICE_NAME, name.as_ref());
            // `clear` sees unlocked entries only, shows no dialog and ends
            // well on a locked key ring. So the key is looked up first, which
            // asks for the unlock. A closed dialog reads as "no such key",
            // which cannot be told apart here.
            let found = {
                let ran = self
                    .run(
                        &["lookup", "service", service, "account", account],
                        None,
                        self.limit,
                    )
                    .ok_or_else(not_removed)?;
                let none =
                    answers_no_such_key(ran.status.success(), ran.status.code(), &ran.stderr);
                if !ran.status.success() && !none {
                    return Err(not_removed());
                }
                // What was read is dropped here.
                !none
            };
            if !found {
                return Ok(());
            }
            match self.run(
                &["clear", "service", service, "account", account],
                None,
                self.limit,
            ) {
                Some(ran) if ran.status.success() => Ok(()),
                _ => Err(not_removed()),
            }
        }
    }

    /// The Secret Service of this user, if it answers.
    #[cfg(target_os = "linux")]
    pub(super) fn found() -> Option<LinuxSecretService> {
        use std::os::unix::fs::MetadataExt;
        let program = find_secret_tool(|path| path.is_file())?;
        let variable = |name| std::env::var(name).ok();
        let runtime = variable("XDG_RUNTIME_DIR");
        let folder = runtime
            .as_deref()
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|m| (m.is_dir(), m.uid()));
        // SAFETY: reads this process's user number.
        let me = unsafe { libc::geteuid() };
        let bus = variable("DBUS_SESSION_BUS_ADDRESS");
        let variables = session_variables(bus.as_deref(), runtime.as_deref(), folder, me);
        let service = LinuxSecretService {
            program,
            variables,
            limit: CALL_LIMIT,
        };
        service.answers(PROBE_LIMIT).then_some(service)
    }
}

/// Select the best available OS keychain backend, falling back cleanly to a clearly-labeled
/// in-memory store when no OS keychain is reachable.
///
/// Test builds always get the in-memory store, so that a test never reads or
/// writes the computer's own keys.
pub fn default_keychain_backend() -> Arc<dyn KeychainBackend> {
    if cfg!(test) {
        return Arc::new(MemoryFallbackKeychain::default());
    }
    system_keychain_backend()
}

fn system_keychain_backend() -> Arc<dyn KeychainBackend> {
    #[cfg(target_os = "windows")]
    {
        Arc::new(WindowsCredentialManager)
    }

    #[cfg(target_os = "macos")]
    {
        const SECURITY: &str = "/usr/bin/security";
        if std::path::Path::new(SECURITY).exists() {
            Arc::new(MacosKeychain {
                program: SECURITY,
                limit: CALL_LIMIT,
            })
        } else {
            Arc::new(MemoryFallbackKeychain::default())
        }
    }

    #[cfg(target_os = "linux")]
    {
        match secret_service::found() {
            Some(service) => Arc::new(service),
            None => Arc::new(MemoryFallbackKeychain::default()),
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        Arc::new(MemoryFallbackKeychain::default())
    }
}

#[cfg(test)]
#[path = "keychain_tests.rs"]
mod secret_service_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_vault_of_a_test_keeps_keys_in_memory_only() {
        let vault = crate::providers::SecretVault::default();
        assert_eq!(vault.storage_backend_label(), "memory_only_fallback");
        assert!(!vault.is_keychain_persistent());
    }

    #[test]
    fn only_item_not_found_is_no_key_for_the_macos_program() {
        let read = |code| failed_read(KeyProgram::MacSecurity, code, b"");
        assert_eq!(read(Some(44)).unwrap(), None);
        // A refused or locked keychain, a usage error, a stop by a signal.
        for code in [Some(36), Some(51), Some(128), Some(2), Some(1), None] {
            assert!(read(code).is_err(), "{code:?}");
        }
    }

    #[test]
    fn a_secret_tool_failure_with_words_is_not_no_key() {
        let read = |code, stderr: &[u8]| failed_read(KeyProgram::SecretTool, code, stderr);
        assert_eq!(read(Some(1), b"").unwrap(), None);
        let said = b"secret-tool: Cannot autolaunch D-Bus: made-up words";
        let failed = read(Some(1), said).unwrap_err().to_string();
        assert_eq!(failed, "The Secret Service could not be read.");
        assert!(read(None, b"").is_err());
    }

    #[test]
    fn macos_security_stdin_formatter_escapes_and_rejects_injection() {
        let cmd = format_macos_security_stdin_add(
            "harness-byok",
            "openai",
            r#"sk-test-"quoted"\key"#,
        )
        .unwrap();
        assert_eq!(
            cmd,
            "add-generic-password -U -s \"harness-byok\" -a \"openai\" -w \"sk-test-\\\"quoted\\\"\\\\key\"\n"
        );
        assert!(format_macos_security_stdin_add("harness-byok", "openai", "bad\nline").is_err());
        assert!(format_macos_security_stdin_add("harness-byok", "openai", "bad\rline").is_err());
        assert!(format_macos_security_stdin_add("harness-byok", "openai", "bad\0nul").is_err());
    }
}
