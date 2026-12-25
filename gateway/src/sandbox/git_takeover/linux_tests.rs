//! What has to hold on Linux before the take-over is switched on. A real
//! sandboxed run is not part of these: the command's git is run against the
//! private folder, as the sandbox lets it.

use super::*;
use std::os::unix::process::ExitStatusExt;
use std::sync::atomic::{AtomicBool, Ordering};

/// Holds on every git, also one too old for a private folder.
#[test]
fn on_this_git_the_launch_is_answered_by_its_version() {
    let version = done_with(&["version"], Path::new("."), &[]);
    let run = Run::new();
    assert_eq!(why_read_only_git(&run.ws).is_none(), at_least(&version, (2, 36)), "{version}");
}

/// The take-over's own process, for the test below. Does nothing without the
/// variables that test sets.
#[test]
fn a_child_that_takes_over() {
    let (Ok(run_dir), Ok(git_dir)) = (std::env::var("TAKEOVER_CHILD"), std::env::var("TAKEOVER_GIT_DIR")) else {
        return;
    };
    take_over(Path::new(&run_dir), Path::new(&git_dir));
}

/// Killed with no chance to clean up, then recovered.
#[test]
fn a_real_kill_at_each_step_is_recovered() {
    for step in [Step::Kept, Step::Lock, Step::Refs, Step::Head, Step::Index, Step::Others] {
        if step == Step::Head && !switches() {
            continue;
        }
        let run = Run::new();
        let old = run.id("main");
        let new = run.commit("b.txt");
        // Between the two calls there is only one with a commit on the branch
        // HEAD stands on and a switch after it.
        let top = (step == Step::Head).then(|| {
            run.command(&["switch", "-qc", "topic"]);
            run.commit("c.txt")
        });
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["sandbox::git_takeover::tests::linux::a_child_that_takes_over", "--exact", "--nocapture"])
            .env("TAKEOVER_CHILD", &run.private.run_dir)
            .env("TAKEOVER_GIT_DIR", &run.git_dir)
            .env("TAKEOVER_KILL_AT", format!("{step:?}"))
            .status()
            .unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{step:?}: {status}");
        run.owner(&["fsck", "--connectivity-only"]);
        let out = recover(&run.private.run_dir, &run.git_dir);
        assert!(out.nothing_taken.is_none(), "{step:?}: {out:?}");
        assert!(!run.git_dir.join("tool-index-run-1").exists(), "{step:?}");
        if matches!(step, Step::Kept | Step::Lock) {
            assert_eq!(run.id("main"), old, "{out:?}");
            assert!(!run.owner(&["for-each-ref", "--contains", &new]).is_empty(), "{out:?}");
        } else {
            assert_eq!(run.id("main"), new, "{step:?}: {out:?}");
            assert_eq!(run.id("HEAD"), top.unwrap_or(new), "{step:?}: {out:?}");
            assert_eq!(run.owner(&["status", "--porcelain"]), "", "{step:?}: {out:?}");
        }
        run.usable();
    }
}

/// The owner keeps working while runs are taken over.
#[test]
fn the_owners_git_is_not_damaged_beside_a_hundred_take_overs() {
    use std::sync::{Arc, Condvar, Mutex};

    struct GateState {
        stop: bool,
        want_pause: bool,
        is_paused: bool,
        owner_done: bool,
        owner_steps: u64,
    }
    struct Gate {
        state: Mutex<GateState>,
        cv: Condvar,
    }
    struct OwnerExit {
        gate: Arc<Gate>,
    }
    impl Drop for OwnerExit {
        fn drop(&mut self) {
            let mut s = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
            s.owner_done = true;
            s.is_paused = true;
            self.gate.cv.notify_all();
        }
    }
    struct OwnerGuard {
        gate: Arc<Gate>,
        handle: Option<std::thread::JoinHandle<(Vec<String>, Vec<String>)>>,
    }
    impl OwnerGuard {
        fn finish(mut self) -> (Vec<String>, Vec<String>) {
            {
                let mut s = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
                s.stop = true;
                s.want_pause = false;
                self.gate.cv.notify_all();
            }
            self.handle.take().unwrap().join().unwrap()
        }
    }
    impl Drop for OwnerGuard {
        fn drop(&mut self) {
            if let Some(h) = self.handle.take() {
                {
                    let mut s = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
                    s.stop = true;
                    s.want_pause = false;
                    self.gate.cv.notify_all();
                }
                let _ = h.join();
            }
        }
    }

    let run = Run::new();
    let gate = Arc::new(Gate {
        state: Mutex::new(GateState {
            stop: false,
            want_pause: false,
            is_paused: false,
            owner_done: false,
            owner_steps: 0,
        }),
        cv: Condvar::new(),
    });
    let (ws, owner_gate) = (run.ws.clone(), gate.clone());
    let handle = std::thread::spawn(move || {
        let _exit = OwnerExit { gate: owner_gate.clone() };
        let (mut added, mut committed) = (Vec::new(), Vec::new());
        for n in 0.. {
            {
                let mut s = owner_gate.state.lock().unwrap_or_else(|e| e.into_inner());
                while !s.stop && s.want_pause {
                    s.is_paused = true;
                    owner_gate.cv.notify_all();
                    s = owner_gate.cv.wait(s).unwrap_or_else(|e| e.into_inner());
                }
                s.is_paused = false;
                if s.stop {
                    break;
                }
                s.owner_steps += 1;
                owner_gate.cv.notify_all();
            }
            let file = format!("owner-{n}.txt");
            std::fs::write(ws.join(&file), "o\n").unwrap();
            // A take-over may hold a lock at that moment, or a run that began
            // after the add may have taken the file into its own commit.
            let may_fail = |out: std::process::Output| {
                let said = String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
                assert!(out.status.success() || said.contains("lock") || said.contains("nothing"), "{said}");
                out.status.success()
            };
            may_fail(host_git(&["status", "--porcelain"], &ws, &[]));
            if may_fail(host_git(&["add", &file], &ws, &[])) {
                added.push(file.clone());
                if may_fail(host_git(&["commit", "-qm", &file], &ws, &[])) {
                    committed.push(done_with(&["log", "-1", "--format=%H", "--", &file], &ws, &[]));
                }
            }
        }
        (added, committed)
    });
    // Declared after `run` so the owner thread joins before `run`'s temp dir is dropped on unwind.
    let guard = OwnerGuard { gate: gate.clone(), handle: Some(handle) };
    let seen = Seen { settings: Settings::Include, objects: run.git_dir.join("objects"), hooks: run.git_dir.join("hooks") };
    let mut made = Vec::new();
    let mut last_steps = 0u64;
    for n in 1..=100 {
        {
            let mut s = gate.state.lock().unwrap_or_else(|e| e.into_inner());
            while !s.owner_done && s.owner_steps <= last_steps {
                s = gate.cv.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            if s.owner_done {
                break;
            }
            s.want_pause = true;
            while !s.owner_done && !s.is_paused {
                s = gate.cv.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            if s.owner_done {
                s.want_pause = false;
                gate.cv.notify_all();
                break;
            }
        }
        let name = format!("loop-{n}");
        let private = snapshot(&run.root, &name, &run.ws, &run.git_dir, &seen)
            .unwrap_or_else(|e| panic!("loop-{n} snapshot failed: {e}"));
        {
            let mut s = gate.state.lock().unwrap_or_else(|e| e.into_inner());
            last_steps = s.owner_steps;
            s.want_pause = false;
            gate.cv.notify_all();
        }
        let git_dir = format!("--git-dir={}", private.git_dir.display());
        let tree = format!("--work-tree={}", run.ws.display());
        let command = |args: &[&str]| done_with(&[&[git_dir.as_str(), tree.as_str()][..], args].concat(), &run.ws, &[]);
        let file = format!("run-{n}.txt");
        std::fs::write(run.ws.join(&file), "r\n").unwrap();
        command(&["add", &file]);
        command(&["commit", "-qm", &file]);
        made.push(command(&["rev-parse", "HEAD"]));
        take_over(&private.run_dir, &run.git_dir);
    }
    let (added, committed) = guard.finish();
    assert_eq!(made.len(), 100, "all 100 runs must be taken over");
    assert!(!committed.is_empty(), "the owner's git never got through");
    assert!(!run.git_dir.join("index.lock").exists());
    run.owner(&["fsck", "--connectivity-only"]);
    // Nothing the owner staged is gone.
    for file in &added {
        let staged = host_git(&["ls-files", "--error-unmatch", file], &run.ws, &[]).status.success();
        let head = format!("HEAD:{file}");
        assert!(staged || host_git(&["cat-file", "-e", &head], &run.ws, &[]).status.success(), "{file} is gone");
    }
    for id in &committed {
        run.owner(&["merge-base", "--is-ancestor", id, "HEAD"]);
    }
    for id in &made {
        assert!(!run.owner(&["for-each-ref", "--contains", id]).is_empty(), "a run's commit is gone: {id}");
    }
}

#[test]
fn a_private_folder_with_a_second_name_a_pipe_or_a_socket_is_not_read() {
    for what in ["hard link", "pipe", "socket"] {
        let run = Run::new();
        run.commit("b.txt");
        let at = run.private.git_dir.join("odd");
        let _socket = match what {
            "hard link" => {
                std::fs::hard_link(run.ws.join("a.txt"), &at).unwrap();
                None
            }
            "pipe" => {
                let path = std::ffi::CString::new(at.to_str().unwrap()).unwrap();
                // SAFETY: a path that ends in a zero byte.
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
                None
            }
            _ => Some(std::os::unix::net::UnixListener::bind(&at).unwrap()),
        };
        nothing(&run);
    }
}

/// A hook file on every ref change does not run for TOOL's calls.
#[test]
fn a_hook_file_does_not_run_for_the_take_over() {
    use std::os::unix::fs::PermissionsExt;
    let run = Run::new();
    let new = run.commit("b.txt");
    let marker = run.root.join("by-file");
    let hook = run.git_dir.join("hooks/reference-transaction");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, format!("#!/bin/sh\necho ran >> '{}'\n", marker.display())).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    // The control: the owner's own change of a ref starts the file.
    run.owner(&["update-ref", "refs/control", "HEAD"]);
    assert!(marker.exists(), "the hook is in effect");
    std::fs::remove_file(&marker).unwrap();
    let out = run.take();
    assert!(out.index_updated, "{out:?}");
    assert_eq!(run.id("main"), new);
    assert!(!marker.exists(), "{out:?}");
}

/// With a hook named in the settings no git of TOOL's runs there: nothing is
/// taken over, and the line names the hook.
#[test]
fn a_hook_setting_stops_the_take_over_and_does_not_run() {
    let run = Run::new();
    run.commit("b.txt");
    let marker = run.root.join("by-setting");
    run.owner(&["config", "hook.note.command", &format!("echo ran >> '{}'", marker.display())]);
    run.owner(&["config", "hook.note.event", "reference-transaction"]);
    // The control: the owner's own change of a ref runs it, on a git that has
    // hooks from settings (2.54 and later).
    run.owner(&["update-ref", "refs/control", "HEAD"]);
    let version = done_with(&["version"], Path::new("."), &[]);
    assert_eq!(marker.exists(), at_least(&version, (2, 54)), "{version}");
    let _ = std::fs::remove_file(&marker);
    let main = run.id("main");
    let out = run.take();
    assert!(out.nothing_taken.as_deref().is_some_and(|l| l.contains("defines a hook (hook.note.")), "{out:?}");
    assert_eq!(run.id("main"), main, "{out:?}");
    assert_eq!(run.owner(&["for-each-ref", "refs/tool-kept"]), "", "{out:?}");
    assert!(!marker.exists(), "{out:?}");
}
#[test]
fn what_a_run_can_do_with_git_arrives_or_is_held() {
    // A commit, an amend, a new branch and a new tag.
    let run = Run::new();
    let old = run.id("main");
    run.commit("b.txt");
    run.command(&["commit", "-q", "--amend", "-m", "amended"]);
    let new = run.command(&["rev-parse", "HEAD"]);
    run.command(&["branch", "feature"]);
    run.command(&["tag", "v2"]);
    let out = run.take();
    assert!(out.index_updated && out.kept.is_empty(), "{out:?}");
    assert_eq!((run.id("main"), run.id("feature"), run.id("v2")), (new.clone(), new.clone(), new), "{out:?}");
    assert_ne!(run.id("main"), old);
    run.usable();

    // An amend of the commit the run began with is said to rewind.
    let run = Run::new();
    run.command(&["commit", "-q", "--amend", "-m", "other words"]);
    let out = run.take();
    assert!(out.moved.iter().any(|c| c.rewound), "{out:?}");

    // A switch to a branch that is there, and to a new one.
    if switches() {
        for existing in [true, false] {
            let run = Run::after(|ws| {
                done_with(&["switch", "-q", "side"], ws, &[]);
                std::fs::write(ws.join("s.txt"), "s\n").unwrap();
                done_with(&["add", "s.txt"], ws, &[]);
                done_with(&["commit", "-qm", "on side"], ws, &[]);
                done_with(&["switch", "-q", "main"], ws, &[]);
            });
            let branch = if existing { "side" } else { "topic" };
            run.command(&["switch", if existing { "-q" } else { "-qc" }, branch]);
            let new = run.commit("b.txt");
            let out = run.take();
            assert_eq!(out.head.as_deref(), Some(format!("ref: refs/heads/{branch}").as_str()), "{out:?}");
            assert_eq!(run.id("HEAD"), new, "{out:?}");
            assert_eq!(run.owner(&["status", "--porcelain"]), "", "{out:?}");
            run.usable();
        }
    } else {
        let run = Run::new();
        run.command(&["switch", "-qc", "topic"]);
        run.commit("b.txt");
        let out = run.take();
        assert_eq!(out.index_left, Some(Why::OldGit), "{out:?}");
        assert!(out.head.is_none() && out.created.is_empty(), "{out:?}");
    }

    // A stash is held, with the command that brings it back.
    let run = Run::new();
    std::fs::write(run.ws.join("a.txt"), "changed\n").unwrap();
    run.command(&["stash"]);
    let out = run.take();
    let held = out.kept.iter().find(|k| k.why == Why::Stash).unwrap_or_else(|| panic!("{out:?}"));
    run.owner(&["stash", "store", &held.id]);
    run.owner(&["stash", "pop", "-q"]);
    assert_eq!(std::fs::read_to_string(run.ws.join("a.txt")).unwrap(), "changed\n");
}

/// How long the owner's index is locked with 100,000 files. It may stay
/// ignored: it is a measurement, not a check. Run it by name with
/// `--ignored --nocapture`.
#[test]
#[ignore = "a measurement with 100,000 files, run by name"]
fn the_time_under_the_lock_with_a_hundred_thousand_files() {
    let run = Run::after(|ws| {
        for folder in 0..100 {
            let folder = ws.join(format!("d{folder}"));
            std::fs::create_dir(&folder).unwrap();
            for file in 0..1000 {
                std::fs::write(folder.join(format!("f{file}")), format!("{file}\n")).unwrap();
            }
        }
        done_with(&["add", "."], ws, &[]);
        done_with(&["commit", "-qm", "many"], ws, &[]);
    });
    run.commit("b.txt");
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let (lock, stop) = (run.git_dir.join("index.lock"), done.clone());
    let watch = std::thread::spawn(move || {
        let (mut from, mut to) = (None, None);
        while !stop.load(Ordering::Relaxed) {
            if lock.exists() {
                from.get_or_insert_with(Instant::now);
                to = Some(Instant::now());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        from.zip(to).map(|(from, to)| to - from)
    });
    let out = run.take();
    done.store(true, Ordering::Relaxed);
    assert!(out.index_updated, "{out:?}");
    println!("the index was locked for {:?}", watch.join().unwrap().expect("the lock was seen"));
}
