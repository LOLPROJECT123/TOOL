//! The first process of a sandboxed run with a private git folder, seen from
//! outside (Linux). A run has ended when that process is gone or is a zombie,
//! and nothing of it is taken before that is seen, now or at a later gateway
//! start.

// Runs are followed on Linux only; the rest of this is there for the tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The files of a run folder that say when and as what it was started. Both
/// are written by TOOL alone; `boot` before the launcher is started.
pub(crate) const BOOT: &str = "boot";
pub(crate) const PROCESS: &str = "process";

/// Longest the end of a run's first process is waited for.
const LIMIT: Duration = Duration::from_secs(10);

// The `/proc` a test gives, and its limit, on the test's own thread.
#[cfg(test)]
thread_local! {
    pub(crate) static TEST_PROC: std::cell::RefCell<Option<(PathBuf, Duration)>> = const { std::cell::RefCell::new(None) };
}

/// `/proc`, where there is one to follow runs with.
pub(crate) fn proc_root() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some((given, _)) = TEST_PROC.with(|p| p.borrow().clone()) {
        return Some(given);
    }
    cfg!(target_os = "linux").then(|| PathBuf::from("/proc"))
}

pub(crate) fn limit() -> Duration {
    #[cfg(test)]
    if let Some((_, given)) = TEST_PROC.with(|p| p.borrow().clone()) {
        return given;
    }
    LIMIT
}

/// What names this start of the computer.
pub(crate) fn boot_id(proc: &Path) -> Option<String> {
    let id = std::fs::read_to_string(proc.join("sys/kernel/random/boot_id")).ok()?;
    Some(id.trim().to_string()).filter(|id| !id.is_empty())
}

#[derive(Debug, PartialEq)]
pub(crate) struct Stat {
    pub(crate) state: char,
    pub(crate) parent: u32,
    /// Field 22: when the process started.
    pub(crate) start: u64,
}

/// A line of `/proc/<pid>/stat`. The name, in brackets, may hold spaces and
/// brackets itself, so the fields are counted from the last bracket.
pub(crate) fn parse_stat(line: &str) -> Option<Stat> {
    let mut fields = line.get(line.rfind(')')? + 1..)?.split_ascii_whitespace();
    let state = fields.next()?.chars().next()?;
    let parent = fields.next()?.parse().ok()?;
    let start = fields.nth(17)?.parse().ok()?;
    Some(Stat { state, parent, start })
}

/// The number of the run's first process, from what bubblewrap reports.
pub(crate) fn child_pid(report: &str) -> Option<u32> {
    let after = report.split_once("\"child-pid\"")?.1.trim_start().strip_prefix(':')?.trim_start();
    after.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// Whether the launcher, going by its help text, can say what it started.
pub(crate) fn reports_on_runs(help: &str) -> bool {
    help.contains("--json-status-fd") && help.contains("--block-fd")
}

/// A handle on one process: its open `/proc` folder, which never comes to mean
/// another process that later has the same number.
pub(crate) struct First {
    pub(crate) pid: u32,
    folder: PathBuf,
    #[cfg(target_os = "linux")]
    held: std::fs::File,
}

/// A read that fails in one of these ways says the process is no more.
fn gone(error: &io::Error) -> bool {
    error.kind() == ErrorKind::NotFound || (cfg!(unix) && error.raw_os_error() == Some(3))
}

impl First {
    /// `None` when there is no process with this number.
    pub(crate) fn open(proc: &Path, pid: u32) -> io::Result<Option<First>> {
        let folder = proc.join(pid.to_string());
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let held = match std::fs::File::open(&folder) {
                Ok(held) => held,
                Err(e) if gone(&e) => return Ok(None),
                Err(e) => return Err(e),
            };
            // Read through the handle from here on.
            let folder = PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd()));
            Ok(Some(First { pid, folder, held }))
        }
        #[cfg(not(target_os = "linux"))]
        Ok(folder.is_dir().then_some(First { pid, folder }))
    }

    /// `None` when the process is no more.
    pub(crate) fn stat(&self) -> io::Result<Option<Stat>> {
        match std::fs::read_to_string(self.folder.join("stat")) {
            Ok(line) => parse_stat(&line).map(Some).ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "not a stat line")),
            Err(e) if gone(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Waits until the process is gone or a zombie. `Err` says why that was
    /// not seen.
    pub(crate) fn wait_end(&self, limit: Duration) -> Result<(), String> {
        let end = Instant::now() + limit;
        loop {
            match self.stat() {
                Ok(None) => return Ok(()),
                Ok(Some(stat)) if matches!(stat.state, 'Z' | 'X' | 'x') => return Ok(()),
                Ok(Some(_)) if Instant::now() >= end => return Err("a process of the run is still going".into()),
                Ok(Some(_)) => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(format!("the run's process could not be looked at: {e}")),
            }
        }
    }

    /// SIGKILL, through the handle.
    fn kill(&self) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: a descriptor this owns, no signal information, no flags.
            let done = unsafe {
                libc::syscall(libc::SYS_pidfd_send_signal, self.held.as_raw_fd(), libc::SIGKILL, std::ptr::null::<libc::siginfo_t>(), 0u32)
            };
            match done {
                0 => Ok(()),
                _ => Err(format!("the run's process could not be ended: {}", io::Error::last_os_error())),
            }
        }
        #[cfg(not(target_os = "linux"))]
        Err("the run's process could not be ended".into())
    }
}

/// For a run that an earlier gateway left: ends what is still going of it.
/// `Ok` when nothing of the run is going; `Err` says why it has to be left as
/// it is.
pub(crate) fn end_earlier_run(folder: &Path) -> Result<(), String> {
    let boot = match std::fs::read_to_string(folder.join(BOOT)) {
        Ok(boot) => boot,
        // Never given to the launcher.
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("when it was started could not be read: {e}")),
    };
    let proc = proc_root().ok_or("its processes cannot be looked at here")?;
    let now = boot_id(&proc).ok_or("the computer's start could not be read")?;
    if boot.trim().is_empty() {
        return Err("when it was started could not be read".into());
    }
    // The computer has restarted since.
    if boot.trim() != now {
        return Ok(());
    }
    let (pid, start) = std::fs::read_to_string(folder.join(PROCESS))
        .ok()
        .and_then(|text| {
            // A whole line only.
            let (pid, start) = text.strip_suffix('\n')?.split_once(' ')?;
            Some((pid.parse::<u32>().ok()?, start.parse::<u64>().ok()?))
        })
        .ok_or("its process was not recorded, so it is kept until the computer has restarted")?;
    let unreadable = |e: io::Error| format!("the run's process could not be looked at: {e}");
    let Some(first) = First::open(&proc, pid).map_err(unreadable)? else { return Ok(()) };
    match first.stat().map_err(unreadable)? {
        // Another start time: another process has the number now.
        Some(stat) if stat.start == start && !matches!(stat.state, 'Z' | 'X' | 'x') => {
            first.kill()?;
            first.wait_end(limit())
        }
        _ => Ok(()),
    }
}

/// The two pipes of one start: what the launcher reports, and the byte it
/// waits for before it goes on to the command.
#[cfg(target_os = "linux")]
pub(crate) struct Report {
    status: std::fs::File,
    status_in: std::os::fd::OwnedFd,
    hold: std::os::fd::OwnedFd,
    release: std::fs::File,
}

#[cfg(target_os = "linux")]
impl Report {
    pub(crate) fn new() -> io::Result<Report> {
        use std::os::fd::{FromRawFd, OwnedFd};
        let pipe = || -> io::Result<(OwnedFd, OwnedFd)> {
            let mut ends = [0; 2];
            // SAFETY: room for two descriptors, which are then owned here.
            if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) })
        };
        let (status, status_in) = pipe()?;
        let (hold, release) = pipe()?;
        Ok(Report { status: status.into(), status_in, hold, release: release.into() })
    }

    /// The launcher's options for the two.
    pub(crate) fn options(&self) -> [String; 4] {
        let [status, hold] = self.inherited().map(|fd| fd.to_string());
        ["--json-status-fd".into(), status, "--block-fd".into(), hold]
    }

    /// The descriptors the launcher has to get.
    pub(crate) fn inherited(&self) -> [i32; 2] {
        use std::os::fd::AsRawFd;
        [self.status_in.as_raw_fd(), self.hold.as_raw_fd()]
    }

    /// After the start: the first process's number, when reported, and what
    /// lets the launcher go on. The reading end stays open with `Release`, so
    /// the launcher can go on writing.
    pub(crate) fn started(self) -> (Option<u32>, Release) {
        use std::io::Read;
        let Report { mut status, status_in, hold, release } = self;
        drop((status_in, hold));
        let (mut report, mut part) = (Vec::new(), [0; 256]);
        while !report.contains(&b'}') && report.len() < 4096 {
            match status.read(&mut part) {
                Ok(0) => break,
                Ok(n) => report.extend_from_slice(&part[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        (child_pid(&String::from_utf8_lossy(&report)), Release { status, release })
    }
}

#[cfg(target_os = "linux")]
pub(crate) struct Release {
    status: std::fs::File,
    release: std::fs::File,
}

#[cfg(target_os = "linux")]
impl Release {
    /// Lets the launcher go on. Gives what has to stay open until it is over.
    pub(crate) fn release(mut self) -> std::fs::File {
        use std::io::Write;
        // A launcher that has ended already has no reader left.
        let _ = self.release.write_all(b"g");
        self.status
    }
}
