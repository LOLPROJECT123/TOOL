use anyhow::{anyhow, Result};
use std::collections::HashMap;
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
    fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()>;
    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>>;
    fn delete_secret(&self, service: &str, account: &str) -> Result<()>;
}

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
        // The low byte of errSecItemNotFound (-25300).
        KeyProgram::MacSecurity => code == Some(44),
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
/// Rejects newlines and NUL bytes to prevent interactive command injection.
pub fn format_macos_security_stdin_add(service: &str, account: &str, secret: &str) -> Result<String> {
    for (name, val) in [("service", service), ("account", account), ("secret", secret)] {
        if val.contains('\n') || val.contains('\r') || val.contains('\0') {
            return Err(anyhow!(
                "macOS keychain {} cannot contain newline or NUL characters",
                name
            ));
        }
    }
    let quote = |s: &str| {
        let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{}\"", escaped)
    };
    Ok(format!(
        "add-generic-password -U -s {} -a {} -w {}\n",
        quote(service),
        quote(account),
        quote(secret)
    ))
}

/// macOS Keychain backend using `/usr/bin/security` with `env_clear()`.
#[cfg(target_os = "macos")]
pub struct MacosKeychain;

#[cfg(target_os = "macos")]
impl KeychainBackend for MacosKeychain {
    fn label(&self) -> &'static str {
        "macos_keychain"
    }

    fn is_persistent(&self) -> bool {
        true
    }

    fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()> {
        use std::io::Write;
        let stdin_cmd = format_macos_security_stdin_add(service, account, secret)?;
        let mut child = sanitized_command("/usr/bin/security")
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_cmd.as_bytes())?;
        }
        let status = child.wait()?;
        if !status.success() {
            return Err(anyhow!("macOS security -i add-generic-password failed"));
        }
        Ok(())
    }

    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>> {
        let out = sanitized_command("/usr/bin/security")
            .args(["find-generic-password", "-s", service, "-a", account, "-w"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()?;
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
        let _ = sanitized_command("/usr/bin/security")
            .args(["delete-generic-password", "-s", service, "-a", account])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        Ok(())
    }
}

/// Linux Secret Service backend using `secret-tool` with `env_clear()`.
#[cfg(target_os = "linux")]
pub struct LinuxSecretService;

#[cfg(target_os = "linux")]
impl KeychainBackend for LinuxSecretService {
    fn label(&self) -> &'static str {
        "linux_secret_service"
    }

    fn is_persistent(&self) -> bool {
        true
    }

    fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()> {
        use std::io::Write;
        let mut child = sanitized_command("secret-tool")
            .args([
                "store",
                "--label",
                &format!("{} ({})", service, account),
                "service",
                service,
                "account",
                account,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(secret.as_bytes())?;
        }
        let status = child.wait()?;
        if !status.success() {
            return Err(anyhow!("secret-tool store failed"));
        }
        Ok(())
    }

    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>> {
        let out = sanitized_command("secret-tool")
            .args(["lookup", "service", service, "account", account])
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return failed_read(KeyProgram::SecretTool, out.status.code(), &out.stderr);
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if s.is_empty() {
            Ok(None)
        } else {
            Ok(Some(s))
        }
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<()> {
        let _ = sanitized_command("secret-tool")
            .args(["clear", "service", service, "account", account])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        Ok(())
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
        if std::path::Path::new("/usr/bin/security").exists() {
            Arc::new(MacosKeychain)
        } else {
            Arc::new(MemoryFallbackKeychain::default())
        }
    }

    #[cfg(target_os = "linux")]
    {
        let has_secret_tool = sanitized_command("secret-tool")
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if has_secret_tool {
            Arc::new(LinuxSecretService)
        } else {
            Arc::new(MemoryFallbackKeychain::default())
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        Arc::new(MemoryFallbackKeychain::default())
    }
}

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
