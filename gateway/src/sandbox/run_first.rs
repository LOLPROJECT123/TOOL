//! The first process of a sandboxed run with a private git folder, seen from
//! outside (Linux). A run has ended when that process is gone or is a zombie,
//! and nothing of it is taken before that is seen, now or at a later gateway
//! start.

// Runs are followed on Linux only; the rest of this is there for the tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// The files of a run folder that say when and as what it was started. Both
/// are written by TOOL alone; `boot` before the launcher is started.
pub(crate) const BOOT: &str = "boot";
pub(crate) const PROCESS: &str = "process";
/// Which process namespace the numbers in `process` belong to; written with
/// `boot`.
pub(crate) const NAMESPACE: &str = "pidns";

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

/// When the computer was started, to the second.
fn computer_start(proc: &Path) -> Option<SystemTime> {
    let stat = std::fs::read_to_string(proc.join("stat")).ok()?;
    let seconds = stat.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// What names the process namespace this gateway is in.
pub(crate) fn pid_namespace(proc: &Path) -> Option<String> {
    let at = proc.join("self/ns/pid");
    let name = match std::fs::read_link(&at) {
        Ok(to) => to.to_string_lossy().into_owned(),
        // A test's `/proc` has a plain file.
        Err(_) => std::fs::read_to_string(&at).ok()?,
    };
    Some(name.trim().to_string()).filter(|name| !name.is_empty())
}

/// What one look at the launcher's report gave.
pub(crate) enum Next {
    Data(Vec<u8>),
    Nothing,
    End,
}

/// The first process's number, from a report read piece by piece. Given up
/// when `stop` says so, after `limit`, and at its end; only a whole report
/// counts.
pub(crate) fn collect_report(mut next: impl FnMut() -> Next, stop: &dyn Fn() -> bool, limit: Duration) -> Option<u32> {
    let end = Instant::now() + limit;
    let mut report = Vec::new();
    while !report.contains(&b'}') {
        if stop() || Instant::now() >= end || report.len() >= 4096 {
            return None;
        }
        match next() {
            Next::Data(part) => report.extend(part),
            Next::Nothing => {}
            Next::End => return None,
        }
    }
    child_pid(&String::from_utf8_lossy(&report))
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
    ["--json-status-fd", "--block-fd", "--sync-fd"].iter().all(|option| help.contains(option))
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

    /// The folder the process sees as `/`.
    #[cfg(target_os = "linux")]
    pub(crate) fn root_folder(&self) -> PathBuf {
        self.folder.join("root")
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
    pub(crate) fn kill(&self) -> Result<(), String> {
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

/// The launcher's first process, `pid`, held. Call while the launcher is a
/// child that has not been waited for. `Err` says why there is no handle.
pub(crate) fn first_of_launcher(proc: &Path, pid: u32, launcher: u32) -> Result<(First, Stat), &'static str> {
    let Ok(Some(first)) = First::open(proc, pid) else {
        return Err("The first process of a sandboxed run could not be opened");
    };
    match first.stat() {
        Ok(Some(stat)) if stat.parent == launcher => Ok((first, stat)),
        _ => Err("That process is not the sandbox launcher's"),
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
        // Which start it was made in is not said. A file written before this
        // one has nothing going that belongs to it.
        let written = std::fs::metadata(folder.join(BOOT)).and_then(|file| file.modified()).ok();
        return match (written, computer_start(&proc)) {
            (Some(written), Some(start)) if written < start => Ok(()),
            _ => Err("when it was started could not be read".into()),
        };
    }
    // The computer has restarted since.
    if boot.trim() != now {
        return Ok(());
    }
    let here = pid_namespace(&proc).ok_or("the process namespace could not be read")?;
    if std::fs::read_to_string(folder.join(NAMESPACE)).ok().as_deref() != Some(here.as_str()) {
        return Err("it was started in another process namespace, so it is kept until the computer has restarted".into());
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
/// waits for before it goes on to the command. The launcher gets both ends of
/// the second one, so that a gateway that ends first leaves it waiting.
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

    /// The launcher's options for them. `--sync-fd` is kept open by the
    /// launcher's own processes and closed for the command.
    pub(crate) fn options(&self) -> [String; 6] {
        let [status, hold, release] = self.inherited().map(|fd| fd.to_string());
        ["--json-status-fd".into(), status, "--block-fd".into(), hold, "--sync-fd".into(), release]
    }

    /// The descriptors the launcher has to get. They are these files' for as
    /// long as this is not dropped.
    pub(crate) fn inherited(&self) -> [i32; 3] {
        use std::os::fd::AsRawFd;
        [self.status_in.as_raw_fd(), self.hold.as_raw_fd(), self.release.as_raw_fd()]
    }

    /// After the start: the first process's number, when reported, and what
    /// lets the launcher go on. The reading end stays open with `Release`, so
    /// the launcher can go on writing.
    pub(crate) fn started(self, stop: &dyn Fn() -> bool, limit: Duration) -> (Option<u32>, Release) {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        let Report { mut status, status_in, hold, release } = self;
        drop((status_in, hold));
        let fd = status.as_raw_fd();
        let next = || {
            let mut ready = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: one entry, which lives through the call.
            match unsafe { libc::poll(&mut ready, 1, 50) } {
                0 => Next::Nothing,
                n if n < 0 && io::Error::last_os_error().kind() == ErrorKind::Interrupted => Next::Nothing,
                n if n < 0 => Next::End,
                _ => {
                    let mut part = [0; 256];
                    match status.read(&mut part) {
                        Ok(0) => Next::End,
                        Ok(n) => Next::Data(part[..n].to_vec()),
                        Err(e) if e.kind() == ErrorKind::Interrupted => Next::Nothing,
                        Err(_) => Next::End,
                    }
                }
            }
        };
        let pid = collect_report(next, stop, limit);
        (pid, Release { status, release })
    }
}

#[cfg(target_os = "linux")]
pub(crate) struct Release {
    status: std::fs::File,
    release: std::fs::File,
}

#[cfg(target_os = "linux")]
impl Release {
    /// Lets the launcher go on; dropped without this, it never does. Gives what
    /// has to stay open until it is over.
    pub(crate) fn release(mut self) -> std::fs::File {
        use std::io::Write;
        // A launcher that has ended already has no reader left.
        let _ = self.release.write_all(b"g");
        self.status
    }
}
