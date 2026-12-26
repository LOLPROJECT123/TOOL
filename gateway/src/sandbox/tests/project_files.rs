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
    #[cfg(unix)]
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
