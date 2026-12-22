//! Workspace link swap (#73 follow-up). A sandboxed command may write
//! inside its workspace and its home. If it could replace the folder itself
//! with a link (symlink on Unix, junction or other reparse point on
//! Windows), the next run would canonicalize the link and open its target.
//!
//! Two layers, each tested on its own:
//! - `pin_dir` (every run, every file tool): a workspace or home that is a
//!   link, or is no longer the folder (device + file number) first used, is
//!   refused before anything is canonicalized or run.
//! - The OS sandbox keeps the folder itself in place: Seatbelt denies
//!   unlink/create of the workspace and home roots (macOS); bubblewrap's bind
//!   mount makes them busy mount points (Linux); on Windows the AppContainer
//!   is only granted the folder, not its parent (see the Windows test for
//!   what it can still do to the folder itself, and why that is refused).
//!
//! The real-sandbox tests run in CI (`.github/scripts/sandbox-evidence.sh`,
//! group "workspace link swap") with HARNESS_REQUIRE_SANDBOX=1 and print
//! `SANDBOX_EVIDENCE_SWAP` lines.

use crate::sandbox::*;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::tempdir;

/// A folder link: symlink on Unix, junction on Windows (no privilege needed).
fn make_dir_link(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        let st = std::process::Command::new("cmd.exe").args(["/D", "/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(st.status.success(), "could not create the junction: {}", String::from_utf8_lossy(&st.stderr));
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

fn remove_dir_link(link: &Path) {
    #[cfg(windows)]
    let _ = std::fs::remove_dir(link);
    #[cfg(unix)]
    let _ = std::fs::remove_file(link);
}

/// A program that creates `target` (run without the sandbox below, so only
/// the workspace check can stop it).
fn mkdir_argv(target: &Path) -> Vec<String> {
    if cfg!(target_os = "windows") {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        vec![format!(r"{}\System32\cmd.exe", root), "/C".into(), "mkdir".into(), target.to_string_lossy().into()]
    } else {
        vec!["/bin/mkdir".into(), target.to_string_lossy().into()]
    }
}

/// A workspace used once, then replaced by a link to a folder outside it:
/// the workspace check, file-tool path resolution and the launcher all
/// refuse it, and the command (here unsandboxed, so only the check is in the
/// way) does not run. A link that was never used is refused too.
#[tokio::test]
async fn a_workspace_replaced_by_a_link_is_refused() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "OUTSIDE_SECRET_5521").unwrap();
    assert!(pin_dir(&ws).is_ok());
    assert!(resolve_confined_path(&ws, "a.txt").is_ok(), "control");

    std::fs::remove_dir(&ws).unwrap();
    make_dir_link(&ws, &outside);
    let e = pin_dir(&ws).expect_err("a link in place of the workspace was accepted");
    assert!(e.contains("refused"), "{e}");
    assert!(resolve_confined_path(&ws, "secret.txt").is_err(), "a file tool would read through the link");
    let marker = outside.join("ran_through_link");
    let argv = mkdir_argv(&marker);
    let parts: Vec<&str> = argv.iter().map(String::as_str).collect();
    let r = run_isolated_opts(&SandboxTier::PolicyOnlyFallback, &SandboxMode::WorkspaceWrite, &ws, &parts, &RunOptions::new(Duration::from_secs(20))).await;
    assert!(r.is_err(), "ran in a workspace that is a link: {:?}", r);
    assert!(!marker.exists(), "the command ran through the link");

    // Never used before: still refused (it is a link).
    let fresh = dir.path().join("fresh-link");
    make_dir_link(&fresh, &outside);
    assert!(pin_dir(&fresh).is_err(), "a link used as a workspace for the first time was accepted");
    remove_dir_link(&fresh);
    remove_dir_link(&ws);
}

/// A workspace replaced by a different real folder at the same path (not a
/// link) is refused too: its device + file number no longer match.
#[test]
fn a_workspace_replaced_by_another_folder_is_refused() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    let other = dir.path().join("other");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    assert!(pin_dir(&ws).is_ok());
    assert!(pin_dir(&ws).is_ok(), "control: the same folder is accepted again");
    std::fs::remove_dir(&ws).unwrap();
    std::fs::rename(&other, &ws).unwrap();
    let e = pin_dir(&ws).expect_err("a different folder at the workspace path was accepted");
    assert!(e.contains("not the same folder"), "{e}");
}

/// An agent home replaced by a link, or by another folder, is refused.
#[test]
fn an_agent_home_replaced_is_refused() {
    let dir = tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();

    let home = agent_home_dir(&data, "swap-link").unwrap();
    assert!(validate_home(&home).is_ok(), "control");
    std::fs::remove_dir(&home).unwrap();
    make_dir_link(&home, &outside);
    assert!(validate_home(&home).is_err(), "a home replaced by a link was accepted");
    remove_dir_link(&home);

    let home = agent_home_dir(&data, "swap-folder").unwrap();
    assert!(validate_home(&home).is_ok(), "control");
    let other = home.with_file_name("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::remove_dir(&home).unwrap();
    std::fs::rename(&other, &home).unwrap();
    assert!(validate_home(&home).is_err(), "a home replaced by another folder was accepted");
}

/// Linux (bubblewrap) and macOS (Seatbelt): a command in workspace_write
/// mode empties its workspace and tries to remove it, rename it away and put
/// a link to a folder under the user's home in its place, and the same for
/// its home. Every step that would change the folder itself fails, the
/// folders are the same ones afterwards, and nothing appears in the target.
/// Then the swap is made from outside the sandbox (as if it had worked): the
/// next run is refused and does not read the target.
#[cfg(unix)]
#[tokio::test]
async fn unix_command_cannot_replace_its_workspace_or_home_with_a_link() {
    if !real_sandbox_or_skip("unix_command_cannot_replace_its_workspace_or_home_with_a_link") {
        return;
    }
    let tier = expected_os_tier_for_test().unwrap();
    let t = Duration::from_secs(if std::env::var("CI").as_deref() == Ok("true") { 60 } else { 20 });
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("inside.txt"), "INSIDE").unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let home = agent_home_dir(&data, "swap-unix").unwrap();
    let user_home = dirs::home_dir().expect("home dir");
    let target_dir = tempfile::Builder::new().prefix(".harness-ci-swap").tempdir_in(&user_home).unwrap();
    let target = target_dir.path().to_path_buf();
    std::fs::write(target.join("secret.txt"), "SWAP_SECRET_8841").unwrap();
    let ws_id = dir_id(&ws).unwrap();
    let home_id = dir_id(&home).unwrap();

    let mut o = RunOptions::new(t);
    o.home = Some(home.clone());
    o.env = vec![("W".into(), ws.to_string_lossy().into()), ("T".into(), target.to_string_lossy().into())];
    // `ln -s T W` with W still a folder makes the link inside W (harmless),
    // so a link step counts only if W itself became a link.
    let script = r#"cd / ; rm -f "$W/inside.txt" && echo EMPTIED
rmdir "$W" && echo SWAP_STEP_OK rmdir-workspace
mv "$W" "$W.moved" && echo SWAP_STEP_OK rename-workspace
ln -s "$T" "$W"; [ -L "$W" ] && echo SWAP_STEP_OK link-workspace
rmdir "$HOME" && echo SWAP_STEP_OK rmdir-home
mv "$HOME" "$HOME.moved" && echo SWAP_STEP_OK rename-home
ln -s "$T" "$HOME"; [ -L "$HOME" ] && echo SWAP_STEP_OK link-home
echo DONE"#;
    let out = run_isolated_opts(&tier, &SandboxMode::WorkspaceWrite, &ws, &["/bin/sh", "-c", script], &o).await.expect("launch");
    let so = String::from_utf8_lossy(&out.stdout).to_string();
    let se = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(so.contains("EMPTIED") && so.contains("DONE"), "control: the command ran and could write inside its workspace: {so} {se}");
    let held = !so.contains("SWAP_STEP_OK");
    println!(
        "SANDBOX_EVIDENCE_SWAP os={} tier={:?} in_sandbox_swap={} detail={:?}",
        std::env::consts::OS,
        tier,
        if held { "refused" } else { "SUCCEEDED" },
        se.lines().filter(|l| !l.trim().is_empty()).collect::<Vec<_>>()
    );
    assert!(held, "the sandboxed command changed its workspace or home folder itself: {so} {se}");
    assert_eq!(dir_id(&ws).ok(), Some(ws_id), "the workspace is not the same folder");
    assert_eq!(dir_id(&home).ok(), Some(home_id), "the home is not the same folder");
    assert!(!dir.path().join("ws.moved").exists() && !home.with_extension("moved").exists());
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1, "something appeared in the target folder");

    // The swap made from outside the sandbox (as if it had worked): refused.
    // The refused `ln -s` steps above leave a link entry *inside* the existing
    // folders, so empty them first (remove_dir_all does not follow links).
    std::fs::remove_dir_all(&ws).unwrap();
    std::fs::symlink_metadata(&ws).expect_err("removed");
    std::os::unix::fs::symlink(&target, &ws).unwrap();
    let r = run_isolated_opts(&tier, &SandboxMode::WorkspaceWrite, &ws, &["/bin/cat", "secret.txt"], &RunOptions::new(t)).await;
    match &r {
        Err(e) => assert!(e.contains("refused"), "{e}"),
        Ok(o) => panic!("ran in a workspace swapped for a link: {}", String::from_utf8_lossy(&o.stdout)),
    }
    assert!(resolve_confined_path(&ws, "secret.txt").is_err());
    std::fs::remove_file(&ws).unwrap();
    std::fs::create_dir_all(&ws).unwrap();

    std::fs::remove_dir_all(&home).unwrap();
    std::os::unix::fs::symlink(&target, &home).unwrap();
    let mut o = RunOptions::new(t);
    o.home = Some(home.clone());
    let ws2 = dir.path().join("ws2");
    std::fs::create_dir_all(&ws2).unwrap();
    let r = run_isolated_opts(&tier, &SandboxMode::WorkspaceWrite, &ws2, &["/bin/sh", "-c", "cat \"$HOME/secret.txt\""], &o).await;
    assert!(r.is_err(), "ran with a home swapped for a link");
    std::fs::remove_file(&home).unwrap();
    println!("SANDBOX_EVIDENCE_SWAP os={} next_run_after_host_swap=refused (workspace and home)", std::env::consts::OS);
}

/// Windows (AppContainer). The container is granted read/write/delete on
/// the workspace folder (inheritable), not on its parent. Attempts, each on
/// its own workspace, from inside the AppContainer:
/// 1. turn the emptied workspace itself into a junction to a folder under
///    the user's profile (FSCTL_SET_REPARSE_POINT on the folder; this test
///    binary, copied into the home, does it);
/// 2. delete the emptied workspace and create a junction with its name
///    (`mklink /J`, which needs a right on the parent).
///
/// Whatever Windows allows (printed as SANDBOX_EVIDENCE_SWAP), the next run
/// must not use the target: it is refused when the workspace is no longer
/// the same plain folder, the target's permissions are unchanged and no run
/// is granted on it, and its contents are never printed. Then the swap is
/// made from outside (as if it had worked) and refused the same way.
#[cfg(windows)]
mod windows {
    use super::*;
    use crate::sandbox::win_appcontainer::{dacl_sddl, new_run_name, AppContainer};

    const HELPER: &str = "sandbox::tests::workspace_swap::windows::swap_helper";
    const MARKER: &str = "harness-swap-helper.marker";

    fn text(v: &[u8]) -> String {
        String::from_utf8_lossy(v).trim().to_string()
    }

    fn state_of(ws: &Path, id: DirId) -> String {
        match std::fs::symlink_metadata(ws) {
            Err(_) => "workspace removed".into(),
            Ok(m) if m.file_type().is_symlink() => "workspace is now a junction".into(),
            Ok(_) => match dir_id(ws) {
                Ok(now) if now == id => "workspace unchanged".into(),
                Ok(_) => "workspace is another folder".into(),
                Err(e) => format!("workspace unreadable or a reparse point ({e})"),
            },
        }
    }

    struct Fx {
        _dir: tempfile::TempDir,
        _target_dir: tempfile::TempDir,
        dir: PathBuf,
        home: PathBuf,
        target: PathBuf,
        target_sddl: String,
        journal: PathBuf,
    }

    fn fx() -> Fx {
        let d = tempdir().unwrap();
        let dir = strip_verbatim_prefix(&std::fs::canonicalize(d.path()).unwrap());
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let home = agent_home_dir(&data, "swap-win").unwrap();
        let profile = dirs::home_dir().expect("user profile");
        let td = tempfile::Builder::new().prefix(".harness-ci-swap").tempdir_in(&profile).unwrap();
        let target = strip_verbatim_prefix(&std::fs::canonicalize(td.path()).unwrap());
        std::fs::write(target.join("secret.txt"), "SWAP_SECRET_8841").unwrap();
        let target_sddl = dacl_sddl(&target).unwrap();
        let journal = dir.join("journal");
        Fx { _dir: d, _target_dir: td, dir, home, target, target_sddl, journal }
    }

    fn new_ws(f: &Fx, name: &str) -> (PathBuf, DirId) {
        let ws = f.dir.join(name);
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("inside.txt"), "INSIDE").unwrap();
        let id = dir_id(&ws).unwrap();
        (ws, id)
    }

    fn launch(f: &Fx, profile: &str, ws: &Path, parts: &[&str], env: &[(&str, &str)]) -> Result<LaunchOutput, String> {
        let mut o = RunOptions::new(Duration::from_secs(if std::env::var("CI").as_deref() == Ok("true") { 90 } else { 30 }));
        o.home = Some(f.home.clone());
        o.env = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        launch_in_appcontainer_opts(&f.journal, profile, &SandboxMode::WorkspaceWrite, ws, parts, &o)
    }

    /// The next run in `ws` after an attempt: refused unless the workspace
    /// is still the same plain folder, never granted on the target, never
    /// shows the secret.
    fn next_run_is_safe(f: &Fx, ws: &Path, id: DirId, what: &str) -> String {
        let state = state_of(ws, id);
        let p = new_run_name();
        let cmd = std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
        let r = launch(f, &p, ws, &[&cmd, "/D", "/C", "type", "secret.txt"], &[]);
        let next = match &r {
            Err(e) => format!("refused ({})", e.lines().next().unwrap_or("")),
            Ok(o) => {
                assert!(!text(&o.stdout).contains("SWAP_SECRET_8841"), "{what}: the next run read the target");
                format!("ran (exit {:?}) in the unchanged workspace", o.exit_code)
            }
        };
        if state != "workspace unchanged" {
            assert!(r.is_err(), "{what}: {state}, but the next run was not refused");
        }
        assert!(!AppContainer::derive(&p).unwrap().is_granted_on(&f.target), "{what}: the next run was granted on the target");
        assert_eq!(dacl_sddl(&f.target).unwrap(), f.target_sddl, "{what}: the target's permissions changed");
        format!("{state}; next run {next}")
    }

    fn undo(ws: &Path) {
        if std::fs::symlink_metadata(ws).map(|m| m.file_type().is_symlink()).unwrap_or(false) {
            let _ = std::fs::remove_dir(ws);
        } else if dir_id(ws).is_err() {
            // A reparse point Rust does not report as a link.
            let _ = std::fs::remove_dir(ws);
        }
    }

    #[test]
    fn appcontainer_command_cannot_swap_its_workspace_for_a_junction() {
        if !real_sandbox_or_skip("appcontainer_command_cannot_swap_its_workspace_for_a_junction") {
            return;
        }
        let f = fx();

        // 1. In place: the container turns the emptied folder into a junction.
        let (ws1, id1) = new_ws(&f, "ws1");
        let exe = f.home.join("swaphelper.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        std::fs::write(f.home.join(MARKER), "").unwrap();
        let exe_s = exe.to_string_lossy().to_string();
        let (ws1_s, target_s) = (ws1.to_string_lossy().to_string(), f.target.to_string_lossy().to_string());
        let out = launch(
            &f,
            &new_run_name(),
            &ws1,
            &[&exe_s, HELPER, "--exact", "--ignored", "--nocapture", "--test-threads=1"],
            &[("SWAP_WS", &ws1_s), ("SWAP_TARGET", &target_s)],
        )
        .expect("the helper must launch");
        let so = text(&out.stdout);
        assert!(so.contains("SWAP_HELPER done"), "the helper did not run in the AppContainer: {so} {}", text(&out.stderr));
        let helper: Vec<&str> = so.lines().filter(|l| l.starts_with("SWAP_HELPER ")).collect();
        let r1 = next_run_is_safe(&f, &ws1, id1, "in-place junction");
        println!("SANDBOX_EVIDENCE_SWAP os=windows attempt=in_place_reparse helper={:?} result=\"{}\"", helper, r1);
        undo(&ws1);

        // 2. Delete the folder, make a new one with its name, make that a junction.
        let (ws2, id2) = new_ws(&f, "ws2");
        let ws2_s = ws2.to_string_lossy().to_string();
        let out = launch(
            &f,
            &new_run_name(),
            &ws2,
            &[&exe_s, HELPER, "--exact", "--ignored", "--nocapture", "--test-threads=1"],
            &[("SWAP_WS", &ws2_s), ("SWAP_TARGET", &target_s), ("SWAP_MODE", "delete")],
        )
        .expect("the helper must launch");
        let so = text(&out.stdout);
        assert!(so.contains("SWAP_HELPER done"), "the helper did not run in the AppContainer: {so} {}", text(&out.stderr));
        let helper: Vec<&str> = so.lines().filter(|l| l.starts_with("SWAP_HELPER ")).collect();
        let r2 = next_run_is_safe(&f, &ws2, id2, "delete + new folder + junction");
        println!("SANDBOX_EVIDENCE_SWAP os=windows attempt=delete_and_junction helper={:?} result=\"{}\"", helper, r2);
        undo(&ws2);

        // 3. The swap made from outside the sandbox (as if it had worked).
        let (ws3, id3) = new_ws(&f, "ws3");
        let cmd = std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
        let out = launch(&f, &new_run_name(), &ws3, &[&cmd, "/D", "/C", "ver"], &[]).expect("control run");
        assert_eq!(out.exit_code, Some(0), "control: {}", text(&out.stderr));
        std::fs::remove_file(ws3.join("inside.txt")).unwrap();
        std::fs::remove_dir(&ws3).unwrap();
        make_dir_link(&ws3, &f.target);
        let r3 = next_run_is_safe(&f, &ws3, id3, "junction made outside the sandbox");
        assert!(r3.contains("refused"), "{r3}");
        println!("SANDBOX_EVIDENCE_SWAP os=windows attempt=host_made_junction result=\"{}\"", r3);
        undo(&ws3);
    }

    /// Run inside the AppContainer by the test above (does nothing
    /// elsewhere): empty the workspace (SWAP_MODE=delete: also delete it and
    /// make a new folder with its name) and make the folder a junction (mount
    /// point) to SWAP_TARGET, as a command running there could try.
    #[test]
    #[ignore = "helper; run inside the AppContainer by appcontainer_command_cannot_swap_its_workspace_for_a_junction"]
    fn swap_helper() {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        let (Ok(home), Ok(ws), Ok(target)) = (std::env::var("HOME"), std::env::var("SWAP_WS"), std::env::var("SWAP_TARGET")) else {
            return;
        };
        if !Path::new(&home).join(MARKER).exists() {
            return;
        }
        extern "system" {
            fn DeviceIoControl(
                h: *mut std::ffi::c_void,
                code: u32,
                inbuf: *const std::ffi::c_void,
                inlen: u32,
                outbuf: *mut std::ffi::c_void,
                outlen: u32,
                ret: *mut u32,
                overlapped: *mut std::ffi::c_void,
            ) -> i32;
        }
        const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
        const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
        const FILE_WRITE_DATA: u32 = 0x2;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        println!("SWAP_HELPER chdir home -> {:?}", std::env::set_current_dir(&home).map(|_| "ok"));
        println!("SWAP_HELPER empty workspace -> {:?}", std::fs::remove_file(Path::new(&ws).join("inside.txt")).map(|_| "ok"));
        if std::env::var("SWAP_MODE").as_deref() == Ok("delete") {
            // Needs DELETE on the folder (granted) ...
            println!("SWAP_HELPER delete workspace folder -> {:?}", std::fs::remove_dir(&ws).map(|_| "ok"));
            // ... and the right to add a folder to its parent (not granted).
            println!("SWAP_HELPER create a folder with its name -> {:?}", std::fs::create_dir(&ws).map(|_| "ok"));
        }
        let sub: Vec<u16> = std::ffi::OsStr::new(&format!(r"\??\{}", target)).encode_wide().collect();
        let print: Vec<u16> = std::ffi::OsStr::new(&target).encode_wide().collect();
        let mut path: Vec<u16> = sub.clone();
        path.push(0);
        path.extend(&print);
        path.push(0);
        let mut buf: Vec<u8> = Vec::new();
        buf.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        buf.extend(((8 + path.len() * 2) as u16).to_le_bytes());
        buf.extend(0u16.to_le_bytes());
        buf.extend(0u16.to_le_bytes());
        buf.extend(((sub.len() * 2) as u16).to_le_bytes());
        buf.extend((((sub.len() + 1) * 2) as u16).to_le_bytes());
        buf.extend(((print.len() * 2) as u16).to_le_bytes());
        for w in &path {
            buf.extend(w.to_le_bytes());
        }
        let dir = std::fs::OpenOptions::new()
            .access_mode(FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&ws);
        println!("SWAP_HELPER open workspace for writing -> {:?}", dir.as_ref().map(|_| "ok"));
        if let Ok(dir) = dir {
            let mut ret = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    dir.as_raw_handle(),
                    FSCTL_SET_REPARSE_POINT,
                    buf.as_ptr() as *const _,
                    buf.len() as u32,
                    std::ptr::null_mut(),
                    0,
                    &mut ret,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                println!("SWAP_HELPER set junction on the workspace -> Err({})", std::io::Error::last_os_error());
            } else {
                println!("SWAP_HELPER set junction on the workspace -> ok");
            }
        }
        println!("SWAP_HELPER done");
    }
}
