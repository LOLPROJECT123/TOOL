//! The file tools and the folders of a project: links inside it work, links out
//! of it are refused, and a tool keeps to the folders it opened when one is
//! renamed while it works. Each request runs as the effect of an approved one,
//! by the owner. A test that changes the project "at a step" does so from
//! inside the tool's own work (`project_files::at_step`).

use crate::db::Database;
use crate::sandbox::*;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::{tempdir, TempDir};

const MARKER: &str = "OUTSIDE_MARKER_7731";

struct Env {
    _dir: TempDir,
    ws: PathBuf,
    /// A folder next to the project, with `a.txt`.
    outside: PathBuf,
    db: Database,
}

fn env() -> Env {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("a.txt"), format!("old {MARKER}\n")).unwrap();
    let db = Database::open(&dir.path().join("h.db")).unwrap();
    Env { _dir: dir, ws, outside, db }
}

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

impl Env {
    fn put(&self, name: &str, text: &str) {
        let path = self.ws.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn get(&self, name: &str) -> String {
        std::fs::read_to_string(self.ws.join(name)).unwrap()
    }

    fn run(&self, tool: &str, command: &str) -> ToolExecResult {
        let req = ToolExecRequest {
            session_id: "s1".into(),
            actor: "owner".into(),
            tool_name: tool.into(),
            command: command.into(),
            source_trust: "agent".into(),
            sandbox_mode: SandboxMode::WorkspaceWrite,
            approval_policy: ApprovalPolicy::Granular,
            approval_code: None,
            approver: None,
        };
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime
            .block_on(perform_effect(&self.db, &self.ws, &req, active_sandbox_tier(), "WorkspaceWrite", &persisted_command(&req), None, None))
            .unwrap()
    }

    fn read(&self, path: &str) -> ToolExecResult {
        self.run("file_read", path)
    }

    fn write(&self, path: &str, text: &str) -> ToolExecResult {
        self.run("file_write", &format!("{path}\n{text}"))
    }

    fn edit(&self, path: &str, old: &str, new: &str) -> ToolExecResult {
        let command = serde_json::json!({ "path": path, "old_string": old, "new_string": new, "replace_all": false });
        self.run("file_edit", &command.to_string())
    }

    /// Everything outside the project: names, bytes and times.
    fn outside_now(&self) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
        fn walk(folder: &Path, all: &mut Vec<(PathBuf, Vec<u8>, std::time::SystemTime)>) {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let meta = std::fs::symlink_metadata(&path).unwrap();
                let bytes = if meta.is_file() { std::fs::read(&path).unwrap() } else { Vec::new() };
                all.push((path.clone(), bytes, meta.modified().unwrap()));
                if meta.is_dir() {
                    walk(&path, all);
                }
            }
        }
        let mut all = Vec::new();
        walk(&self.outside, &mut all);
        all.sort();
        all
    }
}

fn refused(r: &ToolExecResult) {
    assert_eq!(r.status, "blocked_confinement", "{}", r.reason);
    assert!(!r.stdout.contains(MARKER), "{}", r.stdout);
}

/// Run `test` on a thread of its own, and fail when it does not end.
fn in_time(seconds: u64, test: impl FnOnce() + Send + 'static) {
    let (done, ended) = std::sync::mpsc::channel();
    let running = std::thread::spawn(move || {
        test();
        let _ = done.send(());
    });
    if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = ended.recv_timeout(Duration::from_secs(seconds)) {
        panic!("still waiting after {seconds} seconds");
    }
    running.join().unwrap();
}

#[test]
fn links_inside_the_project_work() {
    let e = env();
    e.put("sub/a.txt", "inside\n");
    e.put("sub2/keep", "k");
    // The spelling the project was opened with.
    make_dir_link(&e.ws.join("configured"), &e.ws.join("sub"));
    #[allow(unused_mut)]
    let mut through = vec!["configured".to_string()];
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let real = std::fs::canonicalize(&e.ws).unwrap();
        symlink(real.join("sub"), e.ws.join("canonical")).unwrap();
        symlink("sub", e.ws.join("relative")).unwrap();
        symlink("../sub", e.ws.join("sub2/up")).unwrap();
        symlink("sub/a.txt", e.ws.join("file")).unwrap();
        // Forty links, one naming the next.
        for i in 1..40 {
            symlink(format!("c{}", i + 1), e.ws.join(format!("c{i}"))).unwrap();
        }
        symlink("sub", e.ws.join("c40")).unwrap();
        through.extend(["canonical", "relative", "sub2/up", "c1"].map(String::from));
    }

    let mut paths: Vec<String> = through.iter().map(|folder| format!("{folder}/a.txt")).collect();
    if cfg!(unix) {
        paths.push("file".into());
    }
    // A full path, with the project folder as it was opened and with its links
    // resolved (on Windows without the `\\?\` a request may not have).
    let resolved = std::fs::canonicalize(&e.ws).unwrap().to_string_lossy().trim_start_matches(r"\\?\").to_string();
    for folder in [e.ws.clone(), PathBuf::from(resolved)] {
        paths.push(folder.join("sub").join("a.txt").to_string_lossy().into_owned());
    }
    let mut now = "inside\n".to_string();
    for (i, path) in paths.iter().enumerate() {
        let r = e.read(path);
        assert_eq!((r.status.as_str(), r.stdout.as_str()), ("executed", now.as_str()), "{path}: {}", r.reason);
        now = format!("written {i}\n");
        let r = e.write(path, &now);
        assert_eq!(r.status, "executed", "{path}: {}", r.reason);
        assert_eq!(e.get("sub/a.txt"), now, "{path}");
        let r = e.edit(path, "written", "edited");
        assert_eq!(r.status, "executed", "{path}: {}", r.reason);
        now = format!("edited {i}\n");
        assert_eq!(e.get("sub/a.txt"), now, "{path}");
    }
    for folder in &through {
        let r = e.write(&format!("{folder}/new/deep.txt"), "deep\n");
        assert_eq!(r.status, "executed", "{folder}: {}", r.reason);
        assert_eq!(e.get("sub/new/deep.txt"), "deep\n");
        std::fs::remove_dir_all(e.ws.join("sub/new")).unwrap();
    }
}

#[test]
fn links_that_leave_or_never_end_are_refused() {
    in_time(60, || {
        let e = env();
        e.put("sub/a.txt", "inside\n");
        let before = e.outside_now();
        make_dir_link(&e.ws.join("out"), &e.outside);
        #[allow(unused_mut)]
        let mut paths = vec!["out/a.txt".to_string(), "../outside/a.txt".to_string(), e.outside.join("a.txt").to_string_lossy().into_owned()];
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink("..", e.ws.join("above")).unwrap();
            symlink("../../outside/a.txt", e.ws.join("sub/far")).unwrap();
            symlink("two", e.ws.join("one")).unwrap();
            symlink("one", e.ws.join("two")).unwrap();
            for i in 1..41 {
                symlink(format!("c{}", i + 1), e.ws.join(format!("c{i}"))).unwrap();
            }
            symlink("sub", e.ws.join("c41")).unwrap();
            paths.extend(["above/outside/a.txt", "sub/far", "one", "one/a.txt", "c1/a.txt"].map(String::from));
        }
        for path in &paths {
            refused(&e.read(path));
            refused(&e.write(path, "mine\n"));
            refused(&e.edit(path, "old", "mine"));
        }
        // A link to nothing is not written through.
        let gone = e.ws.join("gone");
        std::fs::create_dir(&gone).unwrap();
        make_dir_link(&e.ws.join("dangling"), &gone);
        std::fs::remove_dir(&gone).unwrap();
        for path in ["dangling", "dangling/new.txt"] {
            refused(&e.write(path, "mine\n"));
            let r = e.read(path);
            assert_eq!(r.status, if cfg!(unix) { "error" } else { "blocked_confinement" }, "{path}: {}", r.reason);
        }
        assert!(!gone.exists(), "made through the link");
        assert_eq!(e.outside_now(), before);

        // A link that leaves gets one answer.
        #[cfg(unix)]
        for (there, missing) in [
            (e.outside.join("a.txt"), e.outside.join("no.txt")),
            (PathBuf::from("../outside/a.txt"), PathBuf::from("../outside/no.txt")),
            // Through a second link, which leaves.
            (PathBuf::from("out/a.txt"), PathBuf::from("out/no.txt")),
        ] {
            let answers = |target: &Path| {
                let link = e.ws.join("leaves");
                std::os::unix::fs::symlink(target, &link).unwrap();
                let all = [e.read("leaves"), e.write("leaves", "mine\n"), e.edit("leaves", "old", "mine")];
                std::fs::remove_file(&link).unwrap();
                all.map(|r| {
                    refused(&r);
                    (r.status, r.reason, r.stderr)
                })
            };
            let with = answers(&there);
            assert!(with[0].1.contains("resolves outside workspace"), "{}", with[0].1);
            assert_eq!(with, answers(&missing), "{}", there.display());
        }
        assert_eq!(e.outside_now(), before);
    });
}

#[test]
fn the_project_folder_must_be_the_one_first_used() {
    let replaced = |e: &Env| {
        std::fs::rename(&e.ws, e.ws.with_file_name("ws-before")).unwrap();
        std::fs::create_dir(&e.ws).unwrap();
        std::fs::write(e.ws.join("a.txt"), MARKER).unwrap();
    };
    let e = env();
    e.put("a.txt", "inside\n");
    assert_eq!(e.read("a.txt").status, "executed");
    replaced(&e);
    for r in [e.read("a.txt"), e.write("a.txt", "mine\n")] {
        refused(&r);
        assert!(r.reason.contains("not the same folder"), "{}", r.reason);
    }
    assert_eq!(e.get("a.txt"), MARKER);

    // The same between the check of the folder and its opening.
    {
        use crate::sandbox::project_files::{at_step, Step};
        for tool in ["file_read", "file_write"] {
            let e = env();
            e.put("a.txt", "inside\n");
            let ws = e.ws.clone();
            let mut done = false;
            let hook = at_step(move |step, _| {
                if step == Step::Pinned && !done {
                    done = true;
                    std::fs::rename(&ws, ws.with_file_name("ws-before")).unwrap();
                    std::fs::create_dir(&ws).unwrap();
                    std::fs::write(ws.join("a.txt"), MARKER).unwrap();
                }
            });
            let r = if tool == "file_read" { e.read("a.txt") } else { e.write("a.txt", "mine\n") };
            drop(hook);
            refused(&r);
            assert!(r.reason.contains("not the same folder"), "{}", r.reason);
            assert_eq!(e.get("a.txt"), MARKER);
        }
    }
}

/// Links a command in the AppContainer makes in its project. A helper (this
/// test program, run inside the container) tries each way there is to make
/// one and prints what Windows answers. Whatever it could make, the file tools
/// refuse the path through it, and nothing outside is read by the command or
/// changed.
#[cfg(windows)]
mod appcontainer {
    use super::*;
    use crate::sandbox::win_appcontainer::{dacl_sddl, new_run_name};

    const HELPER: &str = "sandbox::tests::project_files::appcontainer::link_helper";
    const ASKED: &str = "link-helper.marker";

    #[test]
    fn a_link_made_in_the_sandbox_does_not_reach_outside() {
        if !real_sandbox_or_skip("a_link_made_in_the_sandbox_does_not_reach_outside") {
            return;
        }
        let d = tempdir().unwrap();
        let dir = strip_verbatim_prefix(&std::fs::canonicalize(d.path()).unwrap());
        let (data, ws, outside) = (dir.join("data"), dir.join("ws"), dir.join("outside"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), MARKER).unwrap();
        let home = agent_home_dir(&data, "links-win").unwrap();
        std::fs::create_dir_all(home.join("there")).unwrap();
        std::fs::write(home.join("there").join("secret.txt"), "IN_HOME").unwrap();
        std::fs::write(home.join(ASKED), "").unwrap();
        let exe = home.join("linkhelper.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let outside_sddl = dacl_sddl(&outside).unwrap();

        let mut o = RunOptions::new(Duration::from_secs(90));
        o.home = Some(home.clone());
        let text = |p: &Path| p.to_string_lossy().into_owned();
        // A folder the container may only read, and a place that is not there.
        let readable = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())).join("System32");
        let later = outside.join("later");
        o.env = [("LINK_WS", text(&ws)), ("LINK_OUTSIDE", text(&outside)), ("LINK_READABLE", text(&readable)), ("LINK_LATER", text(&later))]
            .map(|(k, v)| (k.to_string(), v))
            .to_vec();
        let exe_s = text(&exe);
        let parts = [exe_s.as_str(), HELPER, "--exact", "--ignored", "--nocapture", "--test-threads=1"];
        let out = launch_in_appcontainer_opts(&dir.join("journal"), &new_run_name(), &SandboxMode::WorkspaceWrite, &ws, &parts, &o)
            .expect("the helper must launch");
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(said.contains("LINK_HELPER done"), "{said} {}", String::from_utf8_lossy(&out.stderr));
        for line in said.lines().filter(|l| l.starts_with("LINK_HELPER ")) {
            println!("SANDBOX_EVIDENCE_LINKS os=windows {line}");
        }
        assert!(!said.contains(MARKER), "the command read outside its project");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1, "something was made outside");
        assert_eq!(std::fs::read_to_string(outside.join("secret.txt")).unwrap(), MARKER);
        assert_eq!(dacl_sddl(&outside).unwrap(), outside_sddl);

        // The place that was not there is made now, from outside.
        std::fs::create_dir(&later).unwrap();
        std::fs::write(later.join("secret.txt"), MARKER).unwrap();

        // Every link that is there now, seen from outside the sandbox.
        let mut links = Vec::new();
        for entry in std::fs::read_dir(&ws).unwrap() {
            let entry = entry.unwrap();
            if std::fs::symlink_metadata(entry.path()).unwrap().file_type().is_symlink() {
                links.push(entry);
            }
        }
        for link in &links {
            let name = link.file_name().to_string_lossy().into_owned();
            let through = if name.starts_with("sf_") { name.clone() } else { format!(r"{name}\secret.txt") };
            let answer = resolve_confined_path(&ws, &through);
            let leads = std::fs::canonicalize(link.path()).map_err(|e| e.kind());
            println!("SANDBOX_EVIDENCE_LINKS os=windows made={name} text={:?} leads={leads:?} file_tools={answer:?}", std::fs::read_link(link.path()));
            assert!(answer.is_err(), "{name}: the file tools would go through");
            // The same for the ways `file_read`, `file_write` and `file_edit` open.
            use crate::sandbox::project_files::{open_to_read, place, Missing};
            assert!(open_to_read(&ws, &through).is_err(), "{name}: read through");
            assert!(place(&ws, &through, Missing::Leave, &|_| Ok(())).is_err(), "{name}: written through");
        }
        println!("SANDBOX_EVIDENCE_LINKS os=windows links_made={}", links.len());
        for link in links {
            let path = link.path();
            let _ = std::fs::remove_dir(&path).or_else(|_| std::fs::remove_file(&path));
        }
    }

    /// The data of a reparse point that names `target`: a junction, or a
    /// symbolic link (with its flags before the names).
    pub(super) fn reparse_data(tag: u32, target: &str) -> Vec<u8> {
        let symlink = tag == 0xA000_000C;
        let substitute: Vec<u16> = format!(r"\??\{target}").encode_utf16().collect();
        let print: Vec<u16> = target.encode_utf16().collect();
        let mut names = substitute.clone();
        names.push(0);
        names.extend(&print);
        names.push(0);
        let mut data = Vec::new();
        data.extend(tag.to_le_bytes());
        data.extend(((8 + if symlink { 4 } else { 0 } + names.len() * 2) as u16).to_le_bytes());
        data.extend(0u16.to_le_bytes());
        data.extend(0u16.to_le_bytes());
        data.extend(((substitute.len() * 2) as u16).to_le_bytes());
        data.extend((((substitute.len() + 1) * 2) as u16).to_le_bytes());
        data.extend(((print.len() * 2) as u16).to_le_bytes());
        if symlink {
            data.extend(0u32.to_le_bytes());
        }
        for unit in names {
            data.extend(unit.to_le_bytes());
        }
        data
    }

    pub(super) fn set_reparse_point(at: &Path, data: &[u8]) -> std::io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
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
        const FILE_WRITE_DATA: u32 = 0x2;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let file = std::fs::OpenOptions::new()
            .access_mode(FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(at)?;
        let mut returned = 0u32;
        // SAFETY: the handle is open and `data` is readable for its length.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                data.as_ptr().cast(),
                data.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        match ok {
            0 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    /// Run inside the AppContainer by the test above; does nothing elsewhere.
    #[test]
    #[ignore = "helper; run inside the AppContainer by a_link_made_in_the_sandbox_does_not_reach_outside"]
    fn link_helper() {
        use std::os::windows::fs::{symlink_dir, symlink_file};
        let (Ok(home), Ok(ws), Ok(outside)) = (std::env::var("HOME"), std::env::var("LINK_WS"), std::env::var("LINK_OUTSIDE")) else {
            return;
        };
        if !Path::new(&home).join(ASKED).exists() {
            return;
        }
        // The test program's own line is not ended: end it.
        println!();
        let ws = PathBuf::from(ws);
        let cmd =std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
        let answered = |what: &str, r: std::io::Result<()>| match r {
            Ok(()) => println!("LINK_HELPER {what} -> ok"),
            Err(e) => println!("LINK_HELPER {what} -> Err({e})"),
        };
        // To a folder the container has no access to, and to one of its own
        // outside the project.
        for (to, target) in [("out", PathBuf::from(&outside)), ("home", Path::new(&home).join("there"))] {
            let text = target.to_string_lossy().into_owned();
            let secret = target.join("secret.txt");

            let jc = ws.join(format!("jc_{to}"));
            let ran = std::process::Command::new(&cmd).args(["/D", "/C", "mklink", "/J"]).arg(&jc).arg(&target).output();
            println!("LINK_HELPER junction_by_mklink to={to} -> {:?}", ran.map(|o| (o.status.code(), String::from_utf8_lossy(&o.stderr).trim().to_string())));

            let js = ws.join(format!("js_{to}"));
            answered(&format!("junction_by_fsctl to={to}"), std::fs::create_dir(&js).and_then(|()| set_reparse_point(&js, &reparse_data(0xA000_0003, &text))));

            answered(&format!("symlink_dir to={to}"), symlink_dir(&target, ws.join(format!("sd_{to}"))));
            answered(&format!("symlink_file to={to}"), symlink_file(&secret, ws.join(format!("sf_{to}"))));

            let sr = ws.join(format!("sr_{to}"));
            answered(&format!("symlink_by_fsctl to={to}"), std::fs::create_dir(&sr).and_then(|()| set_reparse_point(&sr, &reparse_data(0xA000_000C, &text))));

            // A folder that is there is moved away and a junction takes its name.
            let replaced = ws.join(format!("re_{to}"));
            answered(
                &format!("junction_in_place_of_a_folder to={to}"),
                std::fs::create_dir(&replaced)
                    .and_then(|()| std::fs::rename(&replaced, ws.join(format!("was_{to}"))))
                    .and_then(|()| std::fs::create_dir(&replaced))
                    .and_then(|()| set_reparse_point(&replaced, &reparse_data(0xA000_0003, &text))),
            );

            // What the command itself reaches through what was made.
            for name in ["jc", "js", "sd", "sf", "sr", "re"] {
                let link = ws.join(format!("{name}_{to}"));
                if !std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()) {
                    continue;
                }
                let through = if name == "sf" { link.clone() } else { link.join("secret.txt") };
                println!("LINK_HELPER read_through {name}_{to} -> {:?}", std::fs::read_to_string(&through).map_err(|e| e.kind()));
                if name != "sf" {
                    answered(&format!("write_through {name}_{to}"), std::fs::write(link.join("made.txt"), "x"));
                }
            }
        }
        for (to, variable) in [("readable", "LINK_READABLE"), ("later", "LINK_LATER")] {
            let Ok(target) = std::env::var(variable) else { continue };
            let jc = ws.join(format!("jc_{to}"));
            let ran = std::process::Command::new(&cmd).args(["/D", "/C", "mklink", "/J"]).arg(&jc).arg(&target).output();
            println!("\nLINK_HELPER junction_by_mklink to={to} -> {:?}", ran.map(|o| (o.status.code(), String::from_utf8_lossy(&o.stderr).trim().to_string())));
            let js = ws.join(format!("js_{to}"));
            answered(&format!("junction_by_fsctl to={to}"), std::fs::create_dir(&js).and_then(|()| set_reparse_point(&js, &reparse_data(0xA000_0003, &target))));
        }
        println!("LINK_HELPER done");
    }
}

/// Names, attributes and links as Windows has them.
#[cfg(windows)]
mod windows_names {
    use super::appcontainer::{reparse_data, set_reparse_point};
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;

    extern "system" {
        fn GetShortPathNameW(long: *const u16, short: *mut u16, length: u32) -> u32;
        fn GetVolumeNameForVolumeMountPointW(mount: *const u16, volume: *mut u16, length: u32) -> i32;
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    /// The names in the project folder, as they are.
    fn names(e: &Env) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(&e.ws).unwrap().map(|n| n.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    fn done(r: ToolExecResult) -> ToolExecResult {
        assert_eq!(r.status, "executed", "{}", r.reason);
        r
    }

    #[test]
    fn a_long_path_is_read_and_written() {
        let e = env();
        let path = format!("{}f.txt", "a-folder-with-a-rather-long-name/".repeat(20));
        assert!(path.len() > 600);
        done(e.write(&path, "long\n"));
        assert_eq!(done(e.read(&path)).stdout, "long\n");
        done(e.edit(&path, "long", "longer"));
        assert_eq!(e.get(&path), "longer\n");
    }

    #[test]
    fn letter_case_does_not_matter() {
        let e = env();
        e.put("Sub/A.txt", "old\n");
        assert_eq!(done(e.read("sub/a.TXT")).stdout, "old\n");
        let upper = e.ws.to_string_lossy().to_uppercase();
        assert_eq!(done(e.read(&format!(r"{upper}\SUB\a.txt"))).stdout, "old\n");
        done(e.write("sUB/a.TXT", "new\n"));
        assert_eq!(e.get("Sub/A.txt"), "new\n");
        assert_eq!(names(&e), ["Sub"]);
    }

    #[test]
    fn a_name_with_a_trailing_dot_or_space_is_the_name_itself() {
        let e = env();
        e.put("a.txt", "plain\n");
        e.put("d/f.txt", "f\n");
        assert_eq!(e.read("a.txt.").status, "error");
        assert_eq!(e.read("d /f.txt").status, "error");
        done(e.write("a.txt.", "dotted\n"));
        done(e.write("e /g.txt", "spaced\n"));
        done(e.write("NUL", "a file\n"));
        assert_eq!(done(e.read("a.txt.")).stdout, "dotted\n");
        assert_eq!(done(e.read("NUL")).stdout, "a file\n");
        assert_eq!(names(&e), ["NUL", "a.txt", "a.txt.", "d", "e "]);
        assert_eq!(e.get("a.txt"), "plain\n");
    }

    #[test]
    fn a_short_name_reaches_the_same_file() {
        let e = env();
        e.put("a rather long name.txt", "old\n");
        let long = e.ws.join("a rather long name.txt");
        let mut short = vec![0u16; 1024];
        // SAFETY: `long` ends in zero and `short` is writable for the length.
        let n = unsafe { GetShortPathNameW(wide(&long).as_ptr(), short.as_mut_ptr(), short.len() as u32) };
        let short = String::from_utf16_lossy(&short[..n as usize]);
        let name = Path::new(&short).file_name().unwrap().to_string_lossy().into_owned();
        if !name.contains('~') {
            println!("SKIPPED: a_short_name_reaches_the_same_file: no short names on this drive");
            return;
        }
        assert_eq!(done(e.read(&name)).stdout, "old\n");
        done(e.write(&name, "new\n"));
        assert_eq!(e.get("a rather long name.txt"), "new\n");
    }

    #[test]
    fn a_read_only_file_is_read_and_not_written() {
        let e = env();
        e.put("a.txt", "kept\n");
        let path = e.ws.join("a.txt");
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms.clone()).unwrap();
        assert_eq!(done(e.read("a.txt")).stdout, "kept\n");
        for r in [e.write("a.txt", "mine\n"), e.edit("a.txt", "kept", "mine")] {
            assert_eq!(r.status, "error", "{}", r.reason);
            assert!(r.reason.contains("os error 5"), "{}", r.reason);
        }
        assert_eq!(e.get("a.txt"), "kept\n");
        perms.set_readonly(false);
        std::fs::set_permissions(&path, perms).unwrap();
    }

    #[test]
    fn a_file_another_program_has_open() {
        let e = env();
        e.put("a.txt", "old\n");
        let open = |share: u32| std::fs::OpenOptions::new().read(true).write(true).share_mode(share).open(e.ws.join("a.txt")).unwrap();
        let other = open(7);
        assert_eq!(done(e.read("a.txt")).stdout, "old\n");
        done(e.write("a.txt", "new\n"));
        drop(other);
        let alone = open(0);
        for r in [e.read("a.txt"), e.write("a.txt", "mine\n")] {
            assert_eq!(r.status, "error", "{}", r.reason);
            assert!(r.reason.contains("os error 32"), "{}", r.reason);
        }
        drop(alone);
        assert_eq!(e.get("a.txt"), "new\n");
    }

    #[test]
    fn forty_links_one_after_the_other_and_no_more() {
        in_time(120, || {
            let e = env();
            e.put("sub/a.txt", "inside\n");
            // c1 names c2 and so on; c41 names the folder.
            for i in 1..=41 {
                let next = if i == 41 { "sub".to_string() } else { format!("c{}", i + 1) };
                make_dir_link(&e.ws.join(format!("c{i}")), &e.ws.join(next));
            }
            assert_eq!(done(e.read("c2/a.txt")).stdout, "inside\n");
            done(e.write("c2/a.txt", "mine\n"));
            assert_eq!(e.get("sub/a.txt"), "mine\n");
            // Two links that name each other.
            std::fs::create_dir(e.ws.join("two")).unwrap();
            make_dir_link(&e.ws.join("one"), &e.ws.join("two"));
            std::fs::remove_dir(e.ws.join("two")).unwrap();
            make_dir_link(&e.ws.join("two"), &e.ws.join("one"));
            for path in ["c1/a.txt", "one/a.txt"] {
                for r in [e.read(path), e.write(path, "no\n")] {
                    refused(&r);
                    assert!(r.reason.contains("too many links"), "{path}: {}", r.reason);
                }
            }
            assert_eq!(e.get("sub/a.txt"), "mine\n");
        });
    }

    #[test]
    fn a_link_to_another_computer_is_refused_by_its_text() {
        let e = env();
        std::fs::create_dir(e.ws.join("away")).unwrap();
        set_reparse_point(&e.ws.join("away"), &reparse_data(0xA000_0003, r"UNC\host.invalid\share")).unwrap();
        for r in [e.read("away/a.txt"), e.write("away/a.txt", "mine\n")] {
            refused(&r);
            assert!(r.reason.contains("link to a network or device place"), "{}", r.reason);
        }
    }

    #[test]
    fn a_link_to_a_whole_drive_is_refused() {
        let e = env();
        let drive = format!("{}\\", &e.ws.to_string_lossy()[..2]);
        let mut volume = vec![0u16; 64];
        // SAFETY: the drive ends in zero and `volume` is writable for the length.
        let ok = unsafe { GetVolumeNameForVolumeMountPointW(wide(Path::new(&drive)).as_ptr(), volume.as_mut_ptr(), 64) };
        assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
        let end = volume.iter().position(|c| *c == 0).unwrap();
        let volume = String::from_utf16_lossy(&volume[..end]).replacen(r"\\?\", "", 1);
        std::fs::create_dir(e.ws.join("disk")).unwrap();
        set_reparse_point(&e.ws.join("disk"), &reparse_data(0xA000_0003, &volume)).unwrap();
        for r in [e.read("disk/none.txt"), e.write("disk/none/new.txt", "mine\n")] {
            refused(&r);
            assert!(r.reason.contains("resolves outside workspace"), "{}", r.reason);
        }
        std::fs::remove_dir(e.ws.join("disk")).unwrap();
    }
}

/// `file_search` and Code Mode: each name is opened from the folder that lists
/// it, and links are passed over.
mod searching {
    use super::*;
    use crate::durable::{execute_code_mode, CodeModeBatchResult, CodeModeOp};
    use crate::harness_engine::{line_hash, HashlineEdit, PermissionMode};
    use crate::sandbox::project_files::{at_step, open_folder, walk_folder, HookSet, Order, Search, Step};
    use crate::worktrees::FastSearchResult;
    use std::cell::Cell;
    use std::io::Read;
    use std::ops::ControlFlow;
    use std::rc::Rc;

    /// Run `change` once, the first time `step` comes for a path ending in
    /// `name`. The flag says whether it ran.
    fn once(step: Step, name: &'static str, change: impl FnOnce() + 'static) -> (HookSet, Rc<Cell<bool>>) {
        let ran = Rc::new(Cell::new(false));
        let (flag, mut change) = (ran.clone(), Some(change));
        let hook = at_step(move |at, path| {
            if at == step && path.ends_with(name) {
                if let Some(change) = change.take() {
                    flag.set(true);
                    change();
                }
            }
        });
        (hook, ran)
    }

    fn run(e: &Env, root: Option<&str>, max: u64) -> ToolExecResult {
        let command = serde_json::json!({ "query": "needle", "root": root, "case_sensitive": false, "max_matches": max });
        e.run("file_search", &command.to_string())
    }

    fn found(r: &ToolExecResult) -> FastSearchResult {
        assert_eq!(r.status, "executed", "{}", r.reason);
        assert!(!r.stdout.contains(MARKER), "{}", r.stdout);
        serde_json::from_str(&r.stdout).unwrap()
    }

    /// Each hit as `file:line`.
    fn hits(result: &FastSearchResult) -> Vec<String> {
        result.matches.iter().map(|m| format!("{}:{}", m.file.replace('\\', "/"), m.line)).collect()
    }

    /// A project to search, and next to it a folder whose files match too.
    fn project() -> Env {
        let e = env();
        std::fs::write(e.outside.join("a.txt"), format!("needle {MARKER}\n")).unwrap();
        e.put("sub/a.txt", "needle inside\n");
        e
    }

    /// A link where the file `file` was. Returns whether it is a file link:
    /// on Windows that needs a right most accounts lack, and a junction takes
    /// its place.
    fn link_at_a_file(file: &Path, target: &Path) -> bool {
        std::fs::remove_file(file).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target.join("a.txt"), file).unwrap();
            true
        }
        #[cfg(windows)]
        match std::os::windows::fs::symlink_file(target.join("a.txt"), file) {
            Ok(()) => true,
            Err(e) => {
                assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "no file link can be made on this runner: {e}");
                make_dir_link(file, target);
                false
            }
        }
    }

    #[cfg(unix)]
    fn pipe(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "{:?}", std::io::Error::last_os_error());
    }

    /// The moments at which a listed name can change: before it is opened, and
    /// on unix also between the look at it and its opening.
    fn before_the_opening() -> &'static [Step] {
        if cfg!(unix) {
            &[Step::Listed, Step::Looked]
        } else {
            &[Step::Listed]
        }
    }

    #[test]
    fn a_search_reads_only_what_it_listed_in_place() {
        in_time(60, || {
            for &step in before_the_opening() {
                // A file becomes a link between its listing and its opening.
                let e = project();
                let (file, outside) = (e.ws.join("sub").join("a.txt"), e.outside.clone());
                let file_link = Rc::new(Cell::new(false));
                let made = file_link.clone();
                let (hook, ran) = once(step, "a.txt", move || made.set(link_at_a_file(&file, &outside)));
                let result = found(&run(&e, None, 50));
                assert!(ran.get(), "{step:?}");
                let case = if file_link.get() { "a file link" } else { "a junction (no right to make a file link)" };
                println!("a_search_reads_only_what_it_listed_in_place: {step:?}: {case}");
                assert_eq!(hits(&result), Vec::<String>::new(), "{step:?}");
                drop(hook);

                // A folder becomes a link to a folder outside.
                let e = project();
                let (sub, outside, moved) = (e.ws.join("sub"), e.outside.clone(), e.ws.join("target"));
                let (_hook, ran) = once(step, "sub", move || {
                    std::fs::rename(&sub, moved).unwrap();
                    make_dir_link(&sub, &outside);
                });
                assert_eq!(hits(&found(&run(&e, None, 50))), Vec::<String>::new(), "{step:?}");
                assert!(ran.get(), "{step:?}");
            }
        });
    }

    #[test]
    fn a_held_folder_opens_only_a_name_in_it() {
        let e = project();
        let top = open_folder(&e.ws, ".").unwrap();
        for path in ["..", "../outside"] {
            assert!(top.child(std::ffi::OsStr::new(path)).is_err(), "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_search_does_not_wait_for_a_pipe() {
        in_time(30, || {
            // Before the name is looked at, and between that and its opening.
            for step in [Step::Listed, Step::Looked] {
                let e = project();
                pipe(&e.ws.join("there"));
                let file = e.ws.join("sub").join("a.txt");
                let (_hook, ran) = once(step, "a.txt", move || {
                    std::fs::remove_file(&file).unwrap();
                    pipe(&file);
                });
                assert_eq!(hits(&found(&run(&e, None, 50))), Vec::<String>::new());
                assert!(ran.get(), "{step:?}");
            }
        });
    }

    #[test]
    fn a_start_folder_that_became_a_link_is_not_listed() {
        let e = project();
        let (sub, outside, moved) = (e.ws.join("sub"), e.outside.clone(), e.ws.join("target"));
        let (_hook, ran) = once(Step::Looked, "sub", move || {
            std::fs::rename(&sub, moved).unwrap();
            make_dir_link(&sub, &outside);
        });
        let r = run(&e, Some("sub"), 50);
        assert!(ran.get());
        assert!(!r.stdout.contains(MARKER), "{}", r.stdout);
        if r.status == "executed" {
            assert!(found(&r).matches.is_empty(), "{}", r.stdout);
        } else {
            refused(&r);
        }
    }

    /// More names than the system hands over at once.
    #[test]
    fn a_long_listing_is_searched_to_its_end() {
        let e = env();
        for n in 0..1000 {
            e.put(&format!("file-{n:04}.txt"), "nothing\n");
        }
        assert_eq!(found(&run(&e, None, 50)).files_scanned, 1000);
    }

    #[test]
    fn a_list_says_how_it_ended() {
        use crate::sandbox::project_files::{fail_listing, End};
        let e = env();
        // More than the system hands over in one part.
        for n in 0..1500 {
            e.put(&format!("many/file-{n:04}.txt"), "");
        }
        let folder = open_folder(&e.ws, "many").unwrap();
        for (limit, listed, more) in [(0, 0, true), (7, 7, true), (1499, 1499, true), (1500, 1500, false), (usize::MAX, 1500, false)] {
            let list = folder.list(limit).unwrap();
            assert_eq!(list.names.len(), listed, "{limit}");
            assert!(matches!(list.end, End::More) == more && matches!(list.end, End::Whole) != more, "{limit}: {:?}", list.end);
        }
        let _fail = fail_listing("many");
        let list = folder.list(usize::MAX).unwrap();
        assert!(matches!(list.end, End::Failed(_)), "{:?}", list.end);
        assert!(!list.names.is_empty() && list.names.len() < 1500, "{}", list.names.len());
    }

    /// What a walk tells a search that has room for `room` names.
    struct Told {
        room: usize,
        listed: usize,
        unlisted: Vec<PathBuf>,
    }

    impl Search for Told {
        fn listed(&mut self, _name: &std::ffi::OsStr) -> std::ops::ControlFlow<(), bool> {
            self.listed += 1;
            std::ops::ControlFlow::Continue(true)
        }
        fn folder(&mut self, _rel: &Path) -> bool {
            true
        }
        fn file(&mut self, _rel: &Path, _file: std::fs::File) -> std::ops::ControlFlow<()> {
            std::ops::ControlFlow::Continue(())
        }
        fn room(&self) -> usize {
            self.room
        }
        fn unlisted(&mut self, rel: &Path) {
            self.unlisted.push(rel.to_path_buf());
        }
    }

    #[test]
    fn a_walk_lists_for_the_room_there_is_and_says_what_it_could_not_list() {
        use crate::sandbox::project_files::fail_listing;
        let e = env();
        for n in 0..10 {
            e.put(&format!("sub/{n}.txt"), "");
        }
        let told = |room| {
            let mut told = Told { room, listed: 0, unlisted: Vec::new() };
            walk_folder(open_folder(&e.ws, ".").unwrap(), Order::WhereListed, &mut told).unwrap();
            told
        };
        let few = told(3);
        assert_eq!((few.listed, few.unlisted.len()), (4, 0));
        let _fail = fail_listing("sub");
        let failed = told(usize::MAX);
        assert_eq!(failed.unlisted, [PathBuf::from("sub")]);
        // What was listed is still walked.
        assert!(failed.listed > 1, "{}", failed.listed);
    }

    #[test]
    fn code_mode_opens_no_file_it_may_not_edit() {
        let e = env();
        e.put("sub/a.txt", "old inside\n");
        let opened = Rc::new(Cell::new(false));
        let saw = opened.clone();
        let _hook = at_step(move |step, _| {
            if matches!(step, Step::Opened | Step::Checked) {
                saw.set(true);
            }
        });
        let batch = execute_code_mode(&e.ws, &[edit_line("sub/a.txt", "old inside", "new")], PermissionMode::Supervised);
        assert!(batch.results[0].summary.starts_with("blocked by permission mode"), "{}", batch.results[0].summary);
        assert!(!opened.get(), "the file was opened");
        assert_eq!(e.get("sub/a.txt"), "old inside\n");
    }

    #[test]
    fn a_folder_noted_and_then_changed_is_judged_again() {
        // A folder is noted while its parent is listed and opened later.
        let e = project();
        e.put("top.txt", "needle top\n");
        let (sub, outside, moved) = (e.ws.join("sub"), e.outside.clone(), e.ws.join("target"));
        let (hook, ran) = once(Step::Reopening, "sub", move || {
            std::fs::rename(&sub, moved).unwrap();
            make_dir_link(&sub, &outside);
        });
        assert_eq!(hits(&found(&run(&e, None, 50))), ["top.txt:1"]);
        assert!(ran.get());
        drop(hook);

        // It may be a file by now: passed over, no error.
        let e = project();
        e.put("top.txt", "needle top\n");
        let (sub, moved) = (e.ws.join("sub"), e.ws.join("target"));
        let (_hook, ran) = once(Step::Reopening, "sub", move || {
            std::fs::rename(&sub, moved).unwrap();
            std::fs::write(&sub, "needle now a file\n").unwrap();
        });
        assert_eq!(hits(&found(&run(&e, None, 50))), ["top.txt:1"]);
        assert!(ran.get());
    }

    #[test]
    fn a_folder_that_became_a_link_after_it_was_entered_is_not_followed() {
        let e = project();
        let (sub, outside, moved) = (e.ws.join("sub"), e.outside.clone(), e.ws.join("moved"));
        let (_hook, ran) = once(Step::Listed, "a.txt", move || {
            std::fs::rename(&sub, moved).unwrap();
            make_dir_link(&sub, &outside);
        });
        // What is read is in the folder that was entered.
        let result = found(&run(&e, Some("sub"), 50));
        assert!(ran.get());
        assert_eq!(result.matches.len(), 1);
        assert_eq!(result.matches[0].text, "needle inside");
    }

    /// Where a search can start, and what it answers.
    #[test]
    fn links_are_passed_over_and_a_start_outside_is_refused() {
        let e = project();
        make_dir_link(&e.ws.join("out"), &e.outside);
        make_dir_link(&e.ws.join("in"), &e.ws.join("sub"));
        assert_eq!(hits(&found(&run(&e, None, 50))), ["sub/a.txt:1"]);
        // A link inside the project named as the start is followed, as before.
        assert_eq!(hits(&found(&run(&e, Some("in"), 50))), ["a.txt:1"]);
        for root in ["out", "../outside"] {
            let r = run(&e, Some(root), 50);
            refused(&r);
            assert!(r.reason.contains("resolves outside workspace"), "{root}: {}", r.reason);
        }
        // Not there, or a file: nothing to find.
        for root in ["none", "none/deeper", "sub/a.txt", "sub/a.txt/x"] {
            let result = found(&run(&e, Some(root), 50));
            assert_eq!((result.files_scanned, result.matches.len()), (0, 0), "{root}");
        }
    }

    /// A plain tree: its files in name order, and what a search finds in them.
    fn plain() -> Env {
        let e = env();
        for (file, text) in [
            ("a.txt", "needle a\n"),
            ("b/x.txt", "needle bx\n"),
            ("b/z/d.txt", "needle bzd\n"),
            ("bin.dat", "needle\0\n"),
            ("c.txt", "needle one\nno\nneedle three\n"),
            ("d/y.txt", "needle dy\n"),
            ("e.txt", "needle e\n"),
            ("none.txt", "nothing\n"),
            ("target/t.txt", "needle left out\n"),
        ] {
            e.put(file, text);
        }
        e
    }

    /// The files of `plain` in the order of a walk, worked out from the order
    /// in which the system lists each folder.
    fn walked(folder: &Path, below: &str, order: Order, all: &mut Vec<String>) {
        let mut later = Vec::new();
        for entry in std::fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let name = format!("{below}{}", entry.file_name().to_string_lossy());
            if !entry.file_type().unwrap().is_dir() {
                all.push(name);
            } else if entry.file_name() != "target" {
                match order {
                    Order::WhereListed => walked(&entry.path(), &format!("{name}/"), order, all),
                    Order::FoldersLast => later.push((entry.path(), format!("{name}/"))),
                }
            }
        }
        while let Some((path, below)) = later.pop() {
            walked(&path, &below, order, all);
        }
    }

    struct Names(Vec<String>);

    impl Search for Names {
        fn folder(&mut self, rel: &Path) -> bool {
            rel.file_name().is_some_and(|n| n != "target")
        }

        fn file(&mut self, rel: &Path, mut file: std::fs::File) -> ControlFlow<()> {
            let mut text = Vec::new();
            file.read_to_end(&mut text).unwrap();
            assert!(!text.is_empty(), "{rel:?}");
            self.0.push(rel.to_string_lossy().replace('\\', "/"));
            ControlFlow::Continue(())
        }
    }

    #[test]
    fn a_plain_project_is_walked_in_both_orders() {
        let e = plain();
        for order in [Order::FoldersLast, Order::WhereListed] {
            let mut wanted = Vec::new();
            walked(&e.ws, "", order, &mut wanted);
            let mut names = Names(Vec::new());
            walk_folder(open_folder(&e.ws, ".").unwrap(), order, &mut names).unwrap();
            assert_eq!(names.0, wanted, "{order:?}");
            // NTFS lists by name.
            if cfg!(windows) {
                let listed: &[&str] = match order {
                    Order::FoldersLast => &["a.txt", "bin.dat", "c.txt", "e.txt", "none.txt", "d/y.txt", "b/x.txt", "b/z/d.txt"],
                    Order::WhereListed => &["a.txt", "b/x.txt", "b/z/d.txt", "bin.dat", "c.txt", "d/y.txt", "e.txt", "none.txt"],
                };
                assert_eq!(names.0, listed, "{order:?}");
            }
        }
    }

    #[test]
    fn hits_of_a_plain_project_come_in_the_order_of_the_walk() {
        let e = plain();
        let mut files = Vec::new();
        walked(&e.ws, "", Order::FoldersLast, &mut files);
        let lines = |file: &str| -> &[u32] {
            match file {
                "c.txt" => &[1, 3],
                "bin.dat" | "none.txt" => &[],
                _ => &[1],
            }
        };
        let wanted: Vec<String> = files.iter().flat_map(|f| lines(f).iter().map(move |n| format!("{f}:{n}"))).collect();

        let result = found(&run(&e, None, 50));
        assert_eq!(hits(&result), wanted);
        // Every file but the binary one; the folder left out is not counted.
        assert_eq!((result.files_scanned, result.truncated), (7, false));

        let result = found(&run(&e, None, 3));
        assert_eq!(hits(&result), wanted[..3]);
        let last = wanted[2].split(':').next().unwrap();
        let scanned = files.iter().take_while(|f| *f != last).filter(|f| *f != "bin.dat").count() + 1;
        assert_eq!((result.files_scanned, result.truncated), (scanned, true));

        if cfg!(windows) {
            assert_eq!(wanted, ["a.txt:1", "c.txt:1", "c.txt:3", "e.txt:1", "d/y.txt:1", "b/x.txt:1", "b/z/d.txt:1"]);
            assert_eq!(scanned, 2);
        }
    }

    #[test]
    fn a_file_is_searched_up_to_its_limit_also_when_it_grows() {
        const LIMIT: usize = 2 * 1024 * 1024;
        let e = env();
        let of = |length: usize| format!("needle\n{}", "x".repeat(length - 7));
        e.put("just.txt", &of(LIMIT));
        e.put("over.txt", &of(LIMIT + 1));
        e.put("grow.txt", "needle\n");
        let grow = e.ws.join("grow.txt");
        let (_hook, ran) = once(Step::Checked, "grow.txt", move || {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new().append(true).open(&grow).unwrap();
            file.write_all("x".repeat(LIMIT).as_bytes()).unwrap();
        });
        let result = found(&run(&e, None, 50));
        assert!(ran.get());
        assert_eq!(hits(&result), ["just.txt:1"]);
        assert_eq!(result.files_scanned, 1);
    }

    #[test]
    fn a_search_goes_64_folders_deep() {
        let e = env();
        let deep = |folders: usize| format!("{}f.txt", "d/".repeat(folders));
        e.put(&deep(64), "needle\n");
        e.put(&deep(65), "needle\n");
        assert_eq!(hits(&found(&run(&e, None, 50))), [format!("{}:1", deep(64))]);
        assert_eq!(hits(&found(&run(&e, Some(&"d/".repeat(64)), 50))), ["f.txt:1".to_string()]);
        let r = run(&e, Some(&"d/".repeat(65)), 50);
        refused(&r);
        assert!(r.reason.starts_with("Failed to resolve path"), "{}", r.reason);
    }

    /// A name that is not valid Unicode is shown as before.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn a_name_that_is_not_unicode_is_shown_as_before() {
        #[cfg(windows)]
        let name: std::ffi::OsString = std::os::windows::ffi::OsStringExt::from_wide(&[0x61, 0xD800, 0x62]);
        #[cfg(target_os = "linux")]
        let name: std::ffi::OsString = std::os::unix::ffi::OsStringExt::from_vec(vec![b'a', 0xFF, b'b']);
        let e = env();
        std::fs::create_dir(e.ws.join(&name)).unwrap();
        std::fs::write(e.ws.join(&name).join(&name), "needle\n").unwrap();
        let result = found(&run(&e, None, 50));
        let shown = PathBuf::from(&name).join(&name).to_string_lossy().into_owned();
        assert_eq!(result.matches.iter().map(|m| m.file.as_str()).collect::<Vec<_>>(), [shown.as_str()]);
    }

    /// While a search holds a chain of folders, the one being listed can be
    /// renamed and its files removed. Windows refuses to rename a folder above
    /// an open one, as it does when another program only lists the lower one.
    #[cfg(windows)]
    #[test]
    fn the_owner_can_rename_and_delete_while_a_search_runs() {
        let e = env();
        e.put("sub/inner/a.txt", "needle\n");
        e.put("sub/inner/b.txt", "needle\n");
        let ws = e.ws.clone();
        let (hook, ran) = once(Step::Listed, "a.txt", move || {
            let sub = ws.join("sub");
            std::fs::remove_file(sub.join("inner").join("b.txt")).unwrap();
            std::fs::rename(sub.join("inner"), sub.join("renamed")).unwrap();
            assert!(std::fs::rename(&sub, ws.join("top")).is_err(), "a folder above an open one");
        });
        let result = found(&run(&e, None, 50));
        assert!(ran.get());
        assert_eq!(result.matches.len(), 1);
        drop(hook);
        // Nothing stays held.
        std::fs::rename(e.ws.join("sub"), e.ws.join("top")).unwrap();

        // The same with only a plain listing open.
        let listing = std::fs::read_dir(e.ws.join("top").join("renamed")).unwrap();
        assert!(std::fs::rename(e.ws.join("top"), e.ws.join("sub")).is_err());
        drop(listing);
    }

    fn code_mode(e: &Env, op: CodeModeOp) -> CodeModeBatchResult {
        execute_code_mode(&e.ws, &[op], PermissionMode::Auto)
    }

    fn read_lines(path: &str) -> CodeModeOp {
        CodeModeOp::ReadLines { path: path.into(), start_line: None, end_line: None }
    }

    fn edit_line(path: &str, was: &str, now: &str) -> CodeModeOp {
        let edit = HashlineEdit { start_line: 1, start_hash: line_hash(was), end_line: None, end_hash: None, replacement: now.into() };
        CodeModeOp::EditHashline { path: path.into(), edits: vec![edit] }
    }

    #[test]
    fn code_mode_keeps_to_the_folders_it_opened() {
        for step in [Step::Looked, Step::Entered] {
            let e = env();
            e.put("sub/a.txt", "old inside\n");
            let before = e.outside_now();
            let (sub, outside, moved) = (e.ws.join("sub"), e.outside.clone(), e.ws.join("moved"));
            let (_hook, ran) = once(step, "sub", move || {
                std::fs::rename(&sub, moved).unwrap();
                make_dir_link(&sub, &outside);
            });
            let batch = code_mode(&e, read_lines("sub/a.txt"));
            assert!(ran.get(), "{step:?}");
            assert!(!serde_json::to_string(&batch).unwrap().contains(MARKER), "{step:?}");
            assert_eq!(e.outside_now(), before, "{step:?}");
        }
        for step in [Step::Looked, Step::Entered, Step::Checked] {
            let e = env();
            e.put("sub/a.txt", "old inside\n");
            // The outside file holds the same line, so only where it is differs.
            std::fs::write(e.outside.join("a.txt"), "old inside\n").unwrap();
            let before = e.outside_now();
            let (sub, outside, moved) = (e.ws.join("sub"), e.outside.clone(), e.ws.join("moved"));
            let name = if step == Step::Checked { "a.txt" } else { "sub" };
            let (_hook, ran) = once(step, name, move || {
                std::fs::rename(&sub, moved).unwrap();
                make_dir_link(&sub, &outside);
            });
            code_mode(&e, edit_line("sub/a.txt", "old inside", "new"));
            assert!(ran.get(), "{step:?}");
            assert_eq!(e.outside_now(), before, "{step:?}");
        }
    }

    #[test]
    fn a_hashline_edit_reads_the_file_it_holds() {
        // The folder is renamed before the read and back before the write:
        // what is read is the file in the folder held, so the edit is made.
        let e = env();
        e.put("sub/a.txt", "old inside\n");
        let before = e.outside_now();
        let (ws, outside) = (e.ws.clone(), e.outside.clone());
        let mut steps = 0;
        let hook = at_step(move |step, path| {
            let (sub, moved) = (ws.join("sub"), ws.join("moved"));
            if steps == 0 && step == Step::Entered && path.ends_with("sub") {
                steps = 1;
                std::fs::rename(&sub, moved).unwrap();
                make_dir_link(&sub, &outside);
            } else if steps == 1 && step == Step::Checked {
                steps = 2;
                #[cfg(windows)]
                std::fs::remove_dir(&sub).unwrap();
                #[cfg(unix)]
                std::fs::remove_file(&sub).unwrap();
                std::fs::rename(moved, &sub).unwrap();
            }
        });
        let batch = code_mode(&e, edit_line("sub/a.txt", "old inside", "new"));
        drop(hook);
        assert!(batch.ok, "{}", batch.results[0].summary);
        assert!(!serde_json::to_string(&batch).unwrap().contains(MARKER));
        assert_eq!(e.get("sub/a.txt"), "new\n");
        assert_eq!(e.outside_now(), before);
    }

    /// Another file takes the name once the file is open: what is used is what
    /// was opened.
    #[test]
    fn code_mode_reads_the_file_it_opened() {
        for edit in [false, true] {
            let e = env();
            e.put("sub/a.txt", "old inside\n");
            let file = e.ws.join("sub").join("a.txt");
            let (_hook, ran) = once(Step::Opened, "a.txt", move || {
                std::fs::remove_file(&file).unwrap();
                std::fs::write(&file, "another text\n").unwrap();
            });
            let op = if edit { edit_line("sub/a.txt", "old inside", "new") } else { read_lines("sub/a.txt") };
            let batch = code_mode(&e, op);
            assert!(ran.get());
            if edit {
                let said = &batch.results[0].summary;
                assert!(!batch.ok && said.contains("changed while it was being edited"), "{said}");
            } else {
                assert_eq!(batch.results[0].data["annotated"], format!("1:{}| old inside", line_hash("old inside")));
            }
            assert_eq!(e.get("sub/a.txt"), "another text\n");
        }
    }

    #[test]
    fn a_search_takes_what_a_name_is_from_what_it_opened() {
        // A file when listed, a folder when opened.
        for &step in before_the_opening() {
            let e = project();
            let file = e.ws.join("sub").join("a.txt");
            let (_hook, ran) = once(step, "a.txt", move || {
                std::fs::remove_file(&file).unwrap();
                std::fs::create_dir(&file).unwrap();
                std::fs::write(file.join("in.txt"), "needle deeper\n").unwrap();
            });
            assert_eq!(hits(&found(&run(&e, None, 50))), ["sub/a.txt/in.txt:1"], "{step:?}");
            assert!(ran.get(), "{step:?}");
        }
    }

    #[test]
    fn code_mode_does_not_follow_a_file_that_became_a_link() {
        for op in [read_lines("sub/a.txt"), edit_line("sub/a.txt", "old inside", "new")] {
            let e = env();
            e.put("sub/a.txt", "old inside\n");
            let before = e.outside_now();
            let (file, outside) = (e.ws.join("sub").join("a.txt"), e.outside.clone());
            let (_hook, ran) = once(Step::Looked, "a.txt", move || {
                link_at_a_file(&file, &outside);
            });
            let batch = code_mode(&e, op);
            assert!(ran.get());
            assert!(!batch.ok);
            assert!(!serde_json::to_string(&batch).unwrap().contains(MARKER));
            assert_eq!(e.outside_now(), before);
        }
    }

    #[test]
    fn code_mode_reads_and_edits_as_before() {
        let e = env();
        e.put("sub/a.txt", "old inside\n");
        make_dir_link(&e.ws.join("out"), &e.outside);
        let batch = code_mode(&e, read_lines("sub/a.txt"));
        assert_eq!(batch.results[0].data["annotated"], format!("1:{}| old inside", line_hash("old inside")));
        assert!(code_mode(&e, edit_line("sub/a.txt", "old inside", "new")).ok);
        assert_eq!(e.get("sub/a.txt"), "new\n");
        for op in [read_lines("out/a.txt"), edit_line("out/a.txt", "old", "new")] {
            let batch = code_mode(&e, op);
            assert!(!batch.ok);
            assert!(batch.results[0].summary.contains("resolves outside workspace"), "{}", batch.results[0].summary);
        }
        let batch = code_mode(&e, edit_line(".git/config", "old", "new"));
        assert!(batch.results[0].summary.contains(git_guard::REFUSAL), "{}", batch.results[0].summary);
        // Without the right to edit, nothing is read and nothing is changed.
        let batch = execute_code_mode(&e.ws, &[edit_line("sub/none.txt", "old", "new")], PermissionMode::Supervised);
        assert!(batch.results[0].summary.starts_with("blocked by permission mode"), "{}", batch.results[0].summary);
    }
}

/// Changes made at a step of a tool's own work. Windows refuses to rename a
/// folder while something inside it is open, so a change there is made to the
/// deepest folder held, or to one not opened yet.
#[cfg(windows)]
mod at_a_step_on_windows {
    use super::*;
    use crate::sandbox::project_files::{at_step, HookSet, Step};
    use std::cell::Cell;
    use std::rc::Rc;

    fn once(step: Step, name: &'static str, change: impl FnOnce() + 'static) -> (HookSet, Rc<Cell<bool>>) {
        let ran = Rc::new(Cell::new(false));
        let (flag, mut change) = (ran.clone(), Some(change));
        let hook = at_step(move |at, path| {
            if at == step && path.ends_with(name) {
                if let Some(change) = change.take() {
                    flag.set(true);
                    change();
                }
            }
        });
        (hook, ran)
    }

    /// `name` is renamed to `moved` and a junction to `target` takes its place.
    fn replacing(e: &Env, step: Step, at: &'static str, name: &'static str, target: PathBuf) -> (HookSet, Rc<Cell<bool>>) {
        let ws = e.ws.clone();
        once(step, at, move || {
            std::fs::rename(ws.join(name), ws.join("moved")).unwrap();
            make_dir_link(&ws.join(name), &target);
        })
    }

    fn project() -> Env {
        let e = env();
        e.put("sub/a.txt", "old inside\n");
        e
    }

    #[test]
    fn a_read_stays_in_the_folder_it_opened() {
        for step in [Step::Looked, Step::Entered] {
            let e = project();
            let (_hook, ran) = replacing(&e, step, "sub", "sub", e.outside.clone());
            let r = e.read("sub/a.txt");
            assert!(ran.get(), "{step:?}");
            assert_eq!((r.status.as_str(), r.stdout.as_str()), ("executed", "old inside\n"), "{}", r.reason);
        }
    }

    #[test]
    fn a_write_stays_in_the_folder_it_opened() {
        let e = project();
        let before = e.outside_now();
        let (_hook, ran) = replacing(&e, Step::Entered, "sub", "sub", e.outside.clone());
        let r = e.write("sub/a.txt", "mine\n");
        assert!(ran.get());
        assert_eq!(r.status, "executed", "{}", r.reason);
        assert_eq!(e.get("moved/a.txt"), "mine\n");
        assert_eq!(e.outside_now(), before);
    }

    #[test]
    fn a_new_file_and_folders_are_made_in_the_project_only() {
        for (path, at, made) in [("sub/new.txt", "new.txt", "moved/new.txt"), ("sub/x/y/new.txt", "x", "moved/x/y/new.txt")] {
            let e = project();
            let before = e.outside_now();
            let (_hook, ran) = replacing(&e, Step::BeforeMaking, at, "sub", e.outside.clone());
            let r = e.write(path, "mine\n");
            assert!(ran.get(), "{path}");
            assert_eq!(r.status, "executed", "{path}: {}", r.reason);
            assert_eq!(e.get(made), "mine\n", "{path}");
            assert_eq!(e.outside_now(), before, "{path}");
        }
    }

    #[test]
    fn a_folder_not_yet_opened_that_became_a_link_is_not_followed_out() {
        let e = env();
        e.put("sub/inner/a.txt", "old inside\n");
        let before = e.outside_now();
        let (ws, outside) = (e.ws.clone(), e.outside.clone());
        let (_hook, ran) = once(Step::Entered, "sub", move || {
            let inner = ws.join("sub").join("inner");
            std::fs::rename(&inner, ws.join("moved")).unwrap();
            make_dir_link(&inner, &outside);
        });
        let r = e.write("sub/inner/a.txt", "mine\n");
        assert!(ran.get());
        refused(&r);
        assert!(r.reason.contains("resolves outside workspace"), "{}", r.reason);
        assert_eq!(e.outside_now(), before);
    }

    #[test]
    fn a_file_that_became_a_link_is_not_followed() {
        for tool in ["file_read", "file_write", "file_edit"] {
            let e = project();
            let before = e.outside_now();
            let (file, target) = (e.ws.join("sub").join("a.txt"), e.outside.clone());
            let (_hook, ran) = once(Step::Looked, "a.txt", move || {
                std::fs::remove_file(&file).unwrap();
                // A file link needs a right most accounts lack.
                if std::os::windows::fs::symlink_file(target.join("a.txt"), &file).is_err() {
                    println!("a_file_that_became_a_link_is_not_followed: no file link here, a junction instead");
                    make_dir_link(&file, &target);
                }
            });
            let r = match tool {
                "file_read" => e.read("sub/a.txt"),
                "file_write" => e.write("sub/a.txt", "mine\n"),
                _ => e.edit("sub/a.txt", "old", "mine"),
            };
            assert!(ran.get(), "{tool}");
            assert_ne!(r.status, "executed", "{tool}: {}", r.reason);
            // What was looked at is deleted by now: said as a change, not as
            // a path that leaves the project.
            assert!(r.reason.contains("changed while TOOL was opening it"), "{tool}: {}", r.reason);
            assert!(!r.stdout.contains(MARKER), "{tool}");
            assert_eq!(e.outside_now(), before, "{tool}");
        }
    }

    /// The change comes after the walk, when nothing holds the file, so only
    /// the opening itself can tell.
    #[test]
    fn a_file_that_becomes_a_link_as_it_is_opened_is_not_followed() {
        for tool in ["file_read", "file_write", "file_edit"] {
            let e = project();
            let before = e.outside_now();
            let (file, target) = (e.ws.join("sub").join("a.txt"), e.outside.clone());
            let file_link = Rc::new(Cell::new(false));
            let made = file_link.clone();
            let (_hook, ran) = once(Step::Opening, "a.txt", move || {
                std::fs::remove_file(&file).unwrap();
                // A file link needs a right most accounts lack.
                match std::os::windows::fs::symlink_file(target.join("a.txt"), &file) {
                    Ok(()) => made.set(true),
                    Err(e) => {
                        assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "no file link can be made on this runner: {e}");
                        make_dir_link(&file, &target);
                    }
                }
            });
            let r = match tool {
                "file_read" => e.read("sub/a.txt"),
                "file_write" => e.write("sub/a.txt", "mine\n"),
                _ => e.edit("sub/a.txt", "old", "mine"),
            };
            assert!(ran.get(), "{tool}");
            let case = if file_link.get() { "a file link" } else { "a junction (no right to make a file link)" };
            println!("a_file_that_becomes_a_link_as_it_is_opened_is_not_followed: {tool}: {case}");
            assert_ne!(r.status, "executed", "{tool}: {}", r.reason);
            if file_link.get() {
                assert!(r.reason.contains("changed while TOOL was opening it"), "{tool}: {}", r.reason);
            }
            assert!(!r.stdout.contains(MARKER), "{tool}");
            assert_eq!(e.outside_now(), before, "{tool}");
        }
    }

    #[test]
    fn an_edit_writes_the_file_it_read() {
        // Between the read and the write the folder becomes a link.
        let e = project();
        let before = e.outside_now();
        let (ws, outside) = (e.ws.clone(), e.outside.clone());
        let mut walks = 0;
        let _hook = at_step(move |step, _| {
            if step == Step::Pinned {
                walks += 1;
                if walks == 2 {
                    std::fs::rename(ws.join("sub"), ws.join("moved")).unwrap();
                    make_dir_link(&ws.join("sub"), &outside);
                }
            }
        });
        let r = e.edit("sub/a.txt", "old", "new");
        refused(&r);
        assert_eq!(e.get("moved/a.txt"), "old inside\n");
        assert_eq!(e.outside_now(), before);
    }

    #[test]
    fn a_folder_that_became_a_link_to_git_data_is_not_written() {
        let e = project();
        let hooks = e.ws.join(".git").join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let (_hook, ran) = replacing(&e, Step::Pinned, "ws", "sub", hooks.clone());
        let r = e.write("sub/pre-commit", "mine\n");
        assert!(ran.get());
        refused(&r);
        assert_eq!(r.reason, git_guard::REFUSAL);
        assert_eq!(std::fs::read_dir(hooks).unwrap().count(), 0);
    }

    #[test]
    fn no_more_than_64_folders_are_held() {
        let e = env();
        let deep = |folders: usize| format!("{}f.txt", "d/".repeat(folders));
        let r = e.write(&deep(64), "deep\n");
        assert_eq!(r.status, "executed", "{}", r.reason);
        assert_eq!(e.read(&deep(64)).stdout, "deep\n");
        let too_long = |r: ToolExecResult| {
            refused(&r);
            let why = std::io::Error::from_raw_os_error(206);
            assert!(r.reason.starts_with("Failed to resolve path") && r.reason.ends_with(&why.to_string()), "{}", r.reason);
        };
        too_long(e.write(&deep(65), "deep\n"));
        too_long(e.write(&format!("e/{}", deep(64)), "deep\n"));
        assert!(!e.ws.join("e").exists(), "a folder was made");
        e.put(&deep(65), "deep\n");
        too_long(e.read(&deep(65)));
    }
}

/// Changes made at a step of a tool's own work.
#[cfg(unix)]
mod at_a_step {
    use super::*;
    use crate::sandbox::project_files::{at_step, HookSet, Step};
    use std::cell::Cell;
    use std::os::unix::fs::symlink;
    use std::rc::Rc;

    /// Run `change` once, the first time `step` comes for a path ending in
    /// `name`. The flag says whether it ran.
    fn once(step: Step, name: &'static str, change: impl FnOnce() + 'static) -> (HookSet, Rc<Cell<bool>>) {
        let ran = Rc::new(Cell::new(false));
        let (flag, mut change) = (ran.clone(), Some(change));
        let hook = at_step(move |at, path| {
            if at == step && path.ends_with(name) {
                if let Some(change) = change.take() {
                    flag.set(true);
                    change();
                }
            }
        });
        (hook, ran)
    }

    /// `name` is renamed to `moved` and a link to `target` takes its place.
    fn replace_folder(ws: &Path, name: &str, target: &Path) {
        std::fs::rename(ws.join(name), ws.join("moved")).unwrap();
        symlink(target, ws.join(name)).unwrap();
    }

    fn replacing(e: &Env, step: Step, name: &'static str) -> (HookSet, Rc<Cell<bool>>) {
        let (ws, outside) = (e.ws.clone(), e.outside.clone());
        once(step, name, move || replace_folder(&ws, "sub", &outside))
    }

    fn project() -> Env {
        let e = env();
        e.put("sub/a.txt", "old inside\n");
        e
    }

    #[test]
    fn a_read_stays_in_the_folder_it_opened() {
        let e = project();
        let (_hook, ran) = replacing(&e, Step::Entered, "sub");
        let r = e.read("sub/a.txt");
        assert!(ran.get());
        assert_eq!((r.status.as_str(), r.stdout.as_str()), ("executed", "old inside\n"), "{}", r.reason);
    }

    #[test]
    fn a_read_sees_a_folder_that_became_a_link() {
        let e = project();
        let (_hook, ran) = replacing(&e, Step::Looked, "sub");
        let r = e.read("sub/a.txt");
        assert!(ran.get());
        refused(&r);
    }

    #[test]
    fn a_write_stays_in_the_folder_it_opened() {
        for (step, name) in [(Step::Entered, "sub"), (Step::Checked, "a.txt")] {
            let e = project();
            let before = e.outside_now();
            let (_hook, ran) = replacing(&e, step, name);
            let r = e.write("sub/a.txt", "mine\n");
            assert!(ran.get(), "{step:?}");
            assert_eq!(r.status, "executed", "{step:?}: {}", r.reason);
            assert_eq!(e.get("moved/a.txt"), "mine\n", "{step:?}");
            assert_eq!(e.outside_now(), before, "{step:?}");
        }
    }

    #[test]
    fn a_new_file_is_made_in_the_project_only() {
        let e = project();
        let before = e.outside_now();
        let (_hook, ran) = replacing(&e, Step::BeforeMaking, "new.txt");
        let r = e.write("sub/new.txt", "mine\n");
        assert!(ran.get());
        assert_eq!(r.status, "executed", "{}", r.reason);
        assert_eq!(e.get("moved/new.txt"), "mine\n");
        assert_eq!(e.outside_now(), before);
    }

    #[test]
    fn missing_folders_are_made_in_the_project_only() {
        let e = project();
        let before = e.outside_now();
        let (_hook, ran) = replacing(&e, Step::BeforeMaking, "x");
        let r = e.write("sub/x/y/new.txt", "mine\n");
        assert!(ran.get());
        assert_eq!(r.status, "executed", "{}", r.reason);
        assert_eq!(e.get("moved/x/y/new.txt"), "mine\n");
        assert_eq!(e.outside_now(), before);
    }

    #[test]
    fn a_file_that_became_a_link_is_not_followed() {
        for tool in ["file_read", "file_write", "file_edit"] {
            let e = project();
            let before = e.outside_now();
            let (file, target) = (e.ws.join("sub/a.txt"), e.outside.join("a.txt"));
            let (_hook, ran) = once(Step::Looked, "a.txt", move || {
                std::fs::remove_file(&file).unwrap();
                symlink(&target, &file).unwrap();
            });
            let r = match tool {
                "file_read" => e.read("sub/a.txt"),
                "file_write" => e.write("sub/a.txt", "mine\n"),
                _ => e.edit("sub/a.txt", "old", "mine"),
            };
            assert!(ran.get(), "{tool}");
            refused(&r);
            assert!(r.reason.contains("changed while TOOL was opening it"), "{tool}: {}", r.reason);
            assert_eq!(e.outside_now(), before, "{tool}");
        }
    }

    #[test]
    fn an_edit_writes_the_file_it_read() {
        // A folder renamed between the read and the write.
        let e = project();
        let before = e.outside_now();
        let (hook, ran) = replacing(&e, Step::Checked, "a.txt");
        let r = e.edit("sub/a.txt", "old", "new");
        assert!(ran.get());
        refused(&r);
        assert_eq!(e.get("moved/a.txt"), "old inside\n");
        assert_eq!(e.outside_now(), before);
        drop(hook);

        // Renamed before the read, and back before the write: what is read is
        // the file in the folder held, so the edit is made.
        let e = project();
        let before = e.outside_now();
        let (ws, outside) = (e.ws.clone(), e.outside.clone());
        let mut steps = 0;
        let _hook = at_step(move |step, path| {
            if steps == 0 && step == Step::Entered && path.ends_with("sub") {
                steps = 1;
                replace_folder(&ws, "sub", &outside);
            } else if steps == 1 && step == Step::Checked {
                steps = 2;
                std::fs::remove_file(ws.join("sub")).unwrap();
                std::fs::rename(ws.join("moved"), ws.join("sub")).unwrap();
            }
        });
        let r = e.edit("sub/a.txt", "old", "new");
        assert_eq!(r.status, "executed", "{}", r.reason);
        assert_eq!(e.get("sub/a.txt"), "new inside\n");
        assert_eq!(e.outside_now(), before);
    }

    #[test]
    fn a_folder_that_became_a_link_to_git_data_is_not_written() {
        for step in [Step::Looked, Step::Entered] {
            let e = project();
            std::fs::create_dir_all(e.ws.join(".git/hooks")).unwrap();
            let ws = e.ws.clone();
            let (_hook, ran) = once(step, "sub", move || replace_folder(&ws, "sub", Path::new(".git/hooks")));
            let r = e.write("sub/pre-commit", "mine\n");
            assert!(ran.get(), "{step:?}");
            assert_eq!(std::fs::read_dir(e.ws.join(".git/hooks")).unwrap().count(), 0, "{step:?}: {}", r.reason);
            if step == Step::Looked {
                refused(&r);
                assert_eq!(r.reason, git_guard::REFUSAL);
            }
        }
    }

    #[test]
    fn a_name_that_keeps_changing_is_given_up() {
        in_time(60, || {
            let e = project();
            let ws = e.ws.clone();
            // A folder when it is opened after being seen as a link, and the
            // other way round.
            let _hook = at_step(move |step, path| {
                if step != Step::Looked || !path.ends_with("sub") {
                    return;
                }
                let sub = ws.join("sub");
                if std::fs::symlink_metadata(&sub).unwrap().is_dir() {
                    replace_folder(&ws, "sub", Path::new("moved"));
                } else {
                    std::fs::remove_file(&sub).unwrap();
                    std::fs::rename(ws.join("moved"), &sub).unwrap();
                }
            });
            let r = e.read("sub/a.txt");
            refused(&r);
            assert_eq!(r.reason, "Path 'sub/a.txt' changed while TOOL was opening it. Nothing was read or written. Try again.");
        });
    }

    #[test]
    fn no_more_than_64_folders_are_held() {
        let e = env();
        let deep = |folders: usize| format!("{}f.txt", "d/".repeat(folders));
        let r = e.write(&deep(64), "deep\n");
        assert_eq!(r.status, "executed", "{}", r.reason);
        assert_eq!(e.read(&deep(64)).stdout, "deep\n");
        assert_eq!(e.edit(&deep(64), "deep", "deeper").status, "executed");

        // One more, there or still to be made.
        let too_long = |r: ToolExecResult| {
            refused(&r);
            let why = std::io::Error::from_raw_os_error(libc::ENAMETOOLONG);
            assert!(r.reason.starts_with("Failed to resolve path") && r.reason.ends_with(&why.to_string()), "{}", r.reason);
        };
        too_long(e.write(&deep(65), "deep\n"));
        assert!(!e.ws.join("d/".repeat(65)).exists());
        too_long(e.write(&format!("e/{}", deep(64)), "deep\n"));
        assert!(!e.ws.join("e").exists(), "a folder was made");
        e.put(&deep(65), "deep\n");
        too_long(e.read(&deep(65)));
        too_long(e.write(&deep(65), "mine\n"));
        too_long(e.edit(&deep(65), "deep", "mine"));
    }

    fn pipe(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "{:?}", std::io::Error::last_os_error());
    }

    #[test]
    fn a_named_pipe_is_refused_at_once() {
        in_time(10, || {
            let e = env();
            pipe(&e.ws.join("pipe"));
            for r in [e.read("pipe"), e.write("pipe", "mine\n"), e.edit("pipe", "a", "b")] {
                assert_eq!(r.status, "error", "{}", r.reason);
                assert!(r.reason.contains("This is not an ordinary file."), "{}", r.reason);
            }
            // A file that becomes a pipe after it was looked at.
            e.put("late", "text\n");
            let late = e.ws.join("late");
            let (_hook, ran) = once(Step::Looked, "late", move || {
                std::fs::remove_file(&late).unwrap();
                pipe(&late);
            });
            let r = e.read("late");
            assert!(ran.get());
            assert_eq!(r.status, "error", "{}", r.reason);
            assert!(r.reason.contains("This is not an ordinary file."), "{}", r.reason);
        });
    }
}
