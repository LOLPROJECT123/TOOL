//! What has to hold on Linux before the take-over is switched on. A real
//! sandboxed run is not part of these: the command's git is run against the
//! private folder, as the sandbox lets it.

use super::*;
use std::os::unix::process::ExitStatusExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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

/// Written past the test harness's capture, so that it is in the log at once.
fn tell(text: &str) {
    std::io::Write::write_all(&mut std::io::stderr(), format!("{text}\n").as_bytes()).unwrap();
}

/// `text`, cut to at most `most` characters.
fn cut(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

/// What `objects/` holds: each folder of loose objects with its count, the
/// packs with their sizes and ages, whether housekeeping holds its lock, and
/// what `gc.pid` beside `objects/` says.
fn objects_listing(objects: &Path) -> String {
    let (mut loose, mut packs) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(objects).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.len() == 2 {
            let count = std::fs::read_dir(entry.path()).map_or(0, |files| files.count());
            loose.push(format!("{name}:{count}"));
        }
    }
    for entry in std::fs::read_dir(objects.join("pack")).into_iter().flatten().flatten() {
        let (size, age) = entry.metadata().map_or((0, None), |meta| {
            (meta.len(), meta.modified().ok().and_then(|at| at.elapsed().ok()))
        });
        packs.push(format!("{} {size} bytes, written {age:?} ago", entry.file_name().to_string_lossy()));
    }
    loose.sort();
    packs.sort();
    packs.truncate(60);
    let lock = objects.join("maintenance.lock").exists();
    let gc = std::fs::read_to_string(objects.with_file_name("gc.pid")).ok();
    format!("objects/: {}\npack/:\n{}\nmaintenance.lock: {lock}\ngc.pid: {gc:?}", loose.join(" "), packs.join("\n"))
}

/// Whether the owner's housekeeping is still at work. An older git's `gc` goes on
/// in the background after `maintenance.lock` is gone, with `gc.log.lock` and
/// `gc.pid` of its own. A `gc.pid` whose process is gone says nothing.
fn housekeeping_runs(git_dir: &Path) -> bool {
    let gc = std::fs::read_to_string(git_dir.join("gc.pid")).ok().is_some_and(|text| {
        let pid = text.split_whitespace().next().and_then(|word| word.parse::<i32>().ok());
        // SAFETY: signal 0 sends nothing, it only asks whether the process is there.
        pid.is_some_and(|pid| pid > 0 && unsafe { libc::kill(pid, 0) } == 0)
    });
    gc || git_dir.join("objects/maintenance.lock").exists() || git_dir.join("gc.log.lock").exists()
}

/// Whether this line of a trace file is its process ending.
fn is_atexit(line: &str) -> bool {
    line.contains("\"event\":\"atexit\"")
}

/// The trace lines of the owner's git processes that wrote since `since` or
/// have not ended, its background ones among them: how each began, and its last
/// lines. One has ended when its last line is `atexit`: the housekeeping that
/// goes on in the background writes into its parent's file after that one.
fn processes_since(trace: &Path, since: std::time::SystemTime) -> String {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(trace).into_iter().flatten().flatten() {
        let text = String::from_utf8_lossy(&std::fs::read(entry.path()).unwrap_or_default()).into_owned();
        let ended = text.lines().last().is_some_and(is_atexit);
        let Ok(at) = entry.metadata().and_then(|meta| meta.modified()) else { continue };
        // A second earlier: a file's time is coarser than the clock.
        if !ended || at + Duration::from_secs(1) >= since {
            found.push((!ended, at, entry.file_name().to_string_lossy().into_owned(), text));
        }
    }
    // Those not ended first, then the newest.
    found.sort();
    let mut said = format!("{} processes wrote a trace since the command began or have not ended", found.len());
    for (running, _, name, text) in found.iter().rev().take(40) {
        let lines: Vec<&str> = text.lines().collect();
        said.push_str(&format!("\n-- {name} (ended: {})", !running));
        let start = lines.iter().position(|line| line.contains("\"event\":\"start\""));
        let last = lines.len().saturating_sub(4);
        for line in start.filter(|at| *at < last).into_iter().chain(last..lines.len()) {
            said.push_str(&format!("\n{}", cut(lines[line], 400)));
        }
    }
    said
}

/// The errors in the traces of the processes the owner's commands started (the
/// session id of such a one has a `/`), the housekeeping among them.
fn housekeeping_errors(trace: &Path) -> String {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(trace).into_iter().flatten().flatten() {
        let text = String::from_utf8_lossy(&std::fs::read(entry.path()).unwrap_or_default()).into_owned();
        for line in text.lines().filter(|line| line.contains("\"event\":\"error\"")) {
            let session = line.split("\"sid\":\"").nth(1).and_then(|rest| rest.split('"').next());
            if session.is_some_and(|id| id.contains('/')) {
                found.push(cut(line, 400));
            }
        }
    }
    found.sort();
    let mut said = format!("{} error events in the traces of the owner's background housekeeping", found.len());
    for line in found.iter().take(40) {
        said.push_str(&format!("\n{line}"));
    }
    said
}

/// The owner keeps working while runs are taken over.
#[test]
fn the_owners_git_is_not_damaged_beside_a_hundred_take_overs() {
    /// Ends the owner's loop, also when the test fails: the loop is waited for
    /// before the repository is removed.
    struct Halt<'a>(&'a AtomicBool);
    impl Drop for Halt<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let run = Run::new();
    let stop = AtomicBool::new(false);
    let (ws, stopped) = (&run.ws, &stop);
    // The owner starts no command while a private folder is being made, and
    // works without a pause at every other time.
    let (gate, making) = (std::sync::Mutex::new(()), AtomicBool::new(false));
    // Goes up when a command of the owner's starts and when it ends.
    let steps = AtomicUsize::new(0);
    let closed = || gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // The owner's git as owners have it: a commit starts housekeeping in the
    // background (`git maintenance run --auto`), which may pack the refs or
    // lock a file later, also while a private folder is made. The snapshot reads
    // again, and the owner's commands may find a lock. Every process of the
    // owner's, those in the background too, writes a trace into `trace`.
    let trace = run.ws.with_file_name("owner-trace");
    std::fs::create_dir(&trace).unwrap();
    let owner_git = |args: &[&str]| {
        Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
            .args(args)
            .current_dir(ws)
            .env("GIT_TRACE2_EVENT", &trace)
            .output()
            .expect("git")
    };
    // `Err` is the command that failed, with what was seen at that moment.
    let git = |args: &[&str]| {
        while making.load(Ordering::SeqCst) && !stopped.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let _gate = closed();
        let began = std::time::SystemTime::now();
        steps.fetch_add(1, Ordering::SeqCst);
        let out = owner_git(args);
        steps.fetch_add(1, Ordering::SeqCst);
        if out.status.success() {
            return Ok(Some(String::from_utf8_lossy(&out.stdout).trim_end().to_string()));
        }
        let said = String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
        // A take-over or the housekeeping may hold a lock at that moment, or a
        // run that began after the add may have taken the file into its own
        // commit. A file or folder that went away is neither, and `log` takes no
        // lock: its failure is never one of these.
        let gone = said.contains("Invalid argument") || said.contains("No such file or directory");
        if args[0] != "log" && !gone && (said.contains("lock") || said.contains("nothing")) {
            return Ok(None);
        }
        let failure = format!("the owner's `git {}` failed, {}:\n{said}", args.join(" "), out.status);
        // Before anything else changes what is there.
        let listing = objects_listing(&run.git_dir.join("objects"));
        let processes = processes_since(&trace, began);
        let settings = owner_git(&["config", "--get-regexp", "^(maintenance|gc|core\\.fsync)"]);
        let settings = String::from_utf8_lossy(&settings.stdout).into_owned();
        tell(&format!("{failure}\n{listing}\n{processes}\nsettings:\n{settings}"));
        Err((failure, args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>()))
    };
    let work = || {
        let (mut added, mut committed) = (Vec::new(), Vec::new());
        let failed = 'work: {
            for n in 0.. {
                if stopped.load(Ordering::Relaxed) {
                    break;
                }
                let file = format!("owner-{n}.txt");
                std::fs::write(ws.join(&file), "o\n").unwrap();
                if let Err(failed) = git(&["status", "--porcelain"]) {
                    break 'work Some(failed);
                }
                match git(&["add", &file]) {
                    Ok(Some(_)) => added.push(file.clone()),
                    Ok(None) => continue,
                    Err(failed) => break 'work Some(failed),
                }
                match git(&["commit", "-qm", &file]) {
                    Ok(Some(_)) => {}
                    Ok(None) => continue,
                    Err(failed) => break 'work Some(failed),
                }
                match git(&["log", "-1", "--format=%H", "--", &file]) {
                    Ok(id) => committed.extend(id),
                    Err(failed) => break 'work Some(failed),
                }
            }
            None
        };
        (added, committed, failed)
    };
    let (made, added, committed, failed, rounds, overlapped) = std::thread::scope(|scope| {
        let owner = scope.spawn(work);
        let _halt = Halt(&stop);
        let seen = Seen { settings: Settings::Include, objects: run.git_dir.join("objects"), hooks: run.git_dir.join("hooks") };
        let mut made = Vec::new();
        // How many take-overs a command of the owner's started or ended in.
        let mut overlapped = 0;
        // How many applied the run's commit to a branch, and how many held one.
        let (mut applied, mut held) = (0, 0);
        // At least a hundred, and on until the owner's git has run during
        // enough of them: how often it does depends on the computer. The limits
        // are for the rounds after the hundredth.
        let (from, mut rounds) = (Instant::now(), 0);
        while !owner.is_finished()
            && (rounds < 100 || overlapped < 50 && rounds < 500 && from.elapsed() < Duration::from_secs(600))
        {
            rounds += 1;
            let n = rounds;
            let name = format!("loop-{n}");
            making.store(true, Ordering::SeqCst);
            let private = {
                let _gate = closed();
                snapshot(&run.root, &name, &run.ws, &run.git_dir, &seen)
            };
            making.store(false, Ordering::SeqCst);
            let private = private.unwrap_or_else(|why| panic!("no private folder for {name}: {why}"));
            let git_dir = format!("--git-dir={}", private.git_dir.display());
            let tree = format!("--work-tree={}", run.ws.display());
            let command = |args: &[&str]| done_with(&[&[git_dir.as_str(), tree.as_str()][..], args].concat(), &run.ws, &[]);
            let file = format!("run-{n}.txt");
            std::fs::write(run.ws.join(&file), "r\n").unwrap();
            command(&["add", &file]);
            command(&["commit", "-qm", &file]);
            made.push(command(&["rev-parse", "HEAD"]));
            let before = steps.load(Ordering::SeqCst);
            let out = take_over(&private.run_dir, &run.git_dir);
            applied += usize::from(!out.moved.is_empty());
            held += usize::from(!out.kept.is_empty());
            overlapped += usize::from(steps.load(Ordering::SeqCst) != before);
        }
        // Written past the test harness's capture: the log of a passing run has it.
        let counts = format!("of {rounds} take-overs: the owner's git ran during {overlapped}, {applied} applied, {held} ended as held\n");
        std::io::Write::write_all(&mut std::io::stderr(), counts.as_bytes()).unwrap();
        stop.store(true, Ordering::Relaxed);
        let (added, committed, failed) = owner.join().unwrap();
        (made, added, committed, failed, rounds, overlapped)
    });
    let counts = format!("beside them the owner made {} commits\n", committed.len());
    std::io::Write::write_all(&mut std::io::stderr(), counts.as_bytes()).unwrap();
    // What follows is checked also after a command of the owner's failed, once
    // the housekeeping in the background has ended.
    let since = Instant::now();
    while housekeeping_runs(&run.git_dir) && since.elapsed() < Duration::from_secs(120) {
        std::thread::sleep(Duration::from_millis(100));
    }
    tell(&housekeeping_errors(&trace));
    // After a failed command the test fails below, commits or none.
    assert!(failed.is_some() || !committed.is_empty(), "the owner's git never got through");
    assert!(!run.git_dir.join("index.lock").exists());
    let mut locks = Vec::new();
    let mut folders = vec![run.git_dir.clone()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(entry.path());
            } else if entry.path().extension().is_some_and(|end| end == "lock") {
                locks.push(entry.path());
            }
        }
    }
    assert!(locks.is_empty(), "a lock is left: {locks:?}");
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
    if let Some((failure, args)) = failed {
        // Only to know: the test has failed either way.
        let again = owner_git(&args.iter().map(String::as_str).collect::<Vec<_>>());
        let said = String::from_utf8_lossy(&again.stderr).into_owned() + &String::from_utf8_lossy(&again.stdout);
        tell(&format!("the same command run again: {}\n{}", again.status, cut(&said, 2000)));
        panic!("after {rounds} take-overs, {failure}");
    }
    assert!(
        rounds >= 100 && overlapped >= 50,
        "no overlap: the owner's git ran during {overlapped} of {rounds} take-overs"
    );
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
