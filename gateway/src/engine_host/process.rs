//! The server process and everything it starts. It ends when TOOL stops it
//! and when TOOL itself ends, however TOOL ends:
//!
//! * Windows: a job object that kills its processes when the last handle
//!   closes, which the system does when TOOL's process goes away.
//! * Unix: the server runs under a small `sh` watcher in its own process
//!   group. The watcher reads a pipe only TOOL holds; when the pipe closes it
//!   kills the group. TOOL also closes it once it has waited for the watcher,
//!   so what a server left behind does not stay.

use super::server_log::{offloaded_layers, Lines};
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Output kept while the server runs.
const TAIL_CAP: usize = 16 * 1024;

/// The server's port, set once.
pub(super) type Port = Arc<OnceLock<u16>>;

#[derive(Clone, Default)]
pub(super) struct Tail {
    buf: Arc<Mutex<Vec<u8>>>,
    /// Pipes still being read.
    open: Arc<AtomicUsize>,
    /// Set if stdout is the server's JSON log: the port it names goes here.
    log: Option<Port>,
    /// Layers on the graphics card and in all, from the last line saying so.
    /// Kept apart, as later output pushes the line out of `buf`.
    layers: Arc<Mutex<Option<(u32, u32)>>>,
}

impl Tail {
    pub(super) fn for_log(port: Port) -> Tail {
        Tail { log: Some(port), ..Tail::default() }
    }
    /// The server picks its port and says it in its log.
    pub(super) fn reads_log(&self) -> bool {
        self.log.is_some()
    }
    fn push(&self, bytes: &[u8]) {
        let mut buf = self.buf.lock().unwrap();
        buf.extend_from_slice(bytes);
        let over = buf.len().saturating_sub(TAIL_CAP);
        buf.drain(..over);
    }
    fn note(&self, text: &[u8]) {
        if let Some(found) = String::from_utf8_lossy(text).lines().rev().find_map(offloaded_layers) {
            *self.layers.lock().unwrap() = Some(found);
        }
    }
    pub(super) fn layers(&self) -> Option<(u32, u32)> {
        *self.layers.lock().unwrap()
    }
    pub(super) fn text(&self) -> String {
        String::from_utf8_lossy(&self.buf.lock().unwrap()).into_owned()
    }
    /// Wait for the last lines of an ended process, but not for ever: a
    /// stray process could hold a pipe open.
    pub(super) fn settle(&self) {
        let deadline = Instant::now() + Duration::from_millis(500);
        while self.open.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn follow(&self, mut pipe: impl Read + Send + 'static) {
        let tail = self.clone();
        tail.open.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            // Output is kept as it comes; lines are put together only to be read.
            let mut lines = Lines::default();
            let mut each = |text: &[u8], _: Option<u16>| tail.note(text);
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                tail.push(&chunk[..n]);
                lines.push(&chunk[..n], &mut each);
            }
            lines.end(&mut each);
            tail.open.fetch_sub(1, Ordering::SeqCst);
        });
    }
    /// Like `follow`, a line at a time, so it is read before the output is
    /// trimmed.
    fn follow_log(&self, mut pipe: impl Read + Send + 'static, port: Port) {
        let tail = self.clone();
        tail.open.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            let mut lines = Lines::default();
            let mut each = |text: &[u8], named: Option<u16>| {
                tail.push(text);
                tail.note(text);
                if let Some(named) = named {
                    // The first one stays.
                    let _ = port.set(named);
                }
            };
            let mut chunk = [0u8; 4096];
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                lines.push(&chunk[..n], &mut each);
            }
            lines.end(&mut each);
            tail.open.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

#[cfg(windows)]
pub(super) fn hide_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub(super) fn hide_window(_: &mut Command) {}

/// `$@` is the program and its arguments: nothing is interpreted by the shell.
/// macOS removes `DYLD_*` when it starts `sh`, so it travels under another
/// name and is restored here.
#[cfg(unix)]
const WATCHER: &str = r#"if [ -n "$TOOL_DYLD" ]; then export DYLD_LIBRARY_PATH="$TOOL_DYLD"; unset TOOL_DYLD; fi
exec 3<&0
"$@" </dev/null 3<&- &
server=$!
( cat <&3 >/dev/null; kill -KILL 0 ) >/dev/null 2>&1 &
wait "$server""#;

pub(super) struct Process {
    child: Child,
    #[cfg(windows)]
    job: job::Job,
    /// Set once nothing was seen left. Its ids are not used after that: the
    /// system may give them to another process.
    ended: bool,
    /// Makes the group look occupied.
    #[cfg(test)]
    pub(super) members_left: bool,
    /// How often a signal to end it was sent.
    #[cfg(test)]
    pub(super) signals: u32,
}

impl Process {
    pub(super) fn spawn(
        program: &Path,
        args: &[String],
        mut env: Vec<(String, String)>,
        cwd: &Path,
        tail: &Tail,
    ) -> std::io::Result<Process> {
        #[cfg(windows)]
        let mut cmd = {
            let mut cmd = Command::new(program);
            cmd.args(args).stdin(Stdio::null());
            cmd
        };
        #[cfg(unix)]
        let mut cmd = {
            use std::os::unix::process::CommandExt;
            let shell = if cfg!(target_os = "android") { "/system/bin/sh" } else { "/bin/sh" };
            let mut cmd = Command::new(shell);
            cmd.args(["-c", WATCHER, "tool-engine-watcher"]).arg(program).args(args);
            // Held open by `child` for as long as the server should live.
            cmd.stdin(Stdio::piped()).process_group(0);
            for (k, _) in env.iter_mut() {
                if k == "DYLD_LIBRARY_PATH" {
                    *k = "TOOL_DYLD".into();
                }
            }
            cmd
        };
        cmd.env_clear()
            .envs(env.drain(..))
            .current_dir(cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_window(&mut cmd);
        #[cfg(windows)]
        let job = job::Job::new()?;
        let mut child = cmd.spawn()?;
        #[cfg(windows)]
        if let Err(e) = job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        if let Some(out) = child.stdout.take() {
            match tail.log.clone() {
                Some(port) => tail.follow_log(out, port),
                None => tail.follow(out),
            }
        }
        if let Some(err) = child.stderr.take() {
            tail.follow(err);
        }
        Ok(Process {
            child,
            #[cfg(windows)]
            job,
            ended: false,
            #[cfg(test)]
            members_left: false,
            #[cfg(test)]
            signals: 0,
        })
    }

    /// Checked now, without waiting.
    pub(super) fn is_running(&mut self) -> bool {
        if self.ended {
            return false;
        }
        let status = self.child.try_wait();
        let running = matches!(status, Ok(None));
        #[cfg(unix)]
        if !running {
            let left = self.group_exists();
            if matches!(status, Ok(Some(_))) {
                self.release_helper();
            }
            // Nothing left to signal, ever: the id may be used again.
            if !left {
                self.ended = true;
            }
        }
        running
    }

    /// The watcher leaves a helper in the group that waits for TOOL's pipe to
    /// close and then ends the group. Closing it makes the helper end what is
    /// left, without TOOL signalling an id. Only for a watcher that `try_wait`
    /// has reported as ended.
    #[cfg(unix)]
    fn release_helper(&mut self) {
        drop(self.child.stdin.take());
    }

    /// Is anything left in the server's process group? Its id is the watcher's
    /// pid, and stays ours while the group has a member.
    #[cfg(unix)]
    fn group_exists(&self) -> bool {
        let group = self.child.id() as libc::pid_t;
        // SAFETY: signal 0 sends nothing.
        group > 1
            && (unsafe { libc::killpg(group, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH))
    }

    /// The watcher has been waited for and, on Unix, its group is empty.
    pub(super) fn all_gone(&mut self) -> bool {
        if self.ended {
            return true;
        }
        let reaped = matches!(self.child.try_wait(), Ok(Some(_)));
        // Look first, then close the pipe: what closing it ends is seen at a
        // later call, however fast the helper is.
        #[cfg(unix)]
        let reaped = reaped && {
            let left = self.group_exists();
            self.release_helper();
            !left
        };
        #[cfg(test)]
        let reaped = reaped && !self.members_left;
        self.ended = reaped;
        reaped
    }

    /// The watcher's pid, which is also the group id.
    #[cfg(all(test, unix))]
    pub(super) fn group(&self) -> libc::pid_t {
        self.child.id() as libc::pid_t
    }

    pub(super) fn exit_code(&mut self) -> Option<i32> {
        self.child.try_wait().ok().flatten().and_then(|s| s.code())
    }

    /// End the server and everything it started. Only ever this process.
    /// `false` if it was still running after `limit`.
    pub(super) fn end(&mut self, limit: Duration) -> bool {
        if self.ended || self.all_gone() {
            return true;
        }
        let deadline = Instant::now() + limit;
        #[cfg(windows)]
        self.signal();
        // Until the watcher is waited for, the id is still ours. After that,
        // closing the pipe (`all_gone` did) is what ends the group.
        #[cfg(unix)]
        let mut unsignalled = matches!(self.child.try_wait(), Ok(Some(_)));
        #[cfg(unix)]
        if !unsignalled {
            self.signal();
        }
        let _ = self.child.kill();
        while !self.all_gone() {
            // Every look until close to the limit still saw the group.
            #[cfg(unix)]
            if unsignalled && Instant::now() + limit / 5 >= deadline {
                unsignalled = false;
                self.signal();
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    fn signal(&mut self) {
        #[cfg(windows)]
        self.job.terminate();
        #[cfg(unix)]
        {
            if !self.group_exists() {
                return;
            }
            // SAFETY: killpg only sends a signal. The group has not been seen
            // empty (`ended` is false) and was there a moment ago. While the
            // watcher has not been waited for, the id is ours. Afterwards this
            // is only the last resort of `end`, for a group that stayed although
            // its pipe was closed.
            unsafe { libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL) };
        }
        #[cfg(test)]
        {
            self.signals += 1;
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.end(Duration::from_secs(2));
    }
}

#[cfg(windows)]
mod job {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    type Handle = *mut c_void;
    const EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(job: Handle, class: u32, info: *const c_void, len: u32) -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
        fn CloseHandle(object: Handle) -> i32;
    }

    pub(super) struct Job(Handle);

    // A job handle may be used from any thread.
    unsafe impl Send for Job {}

    impl Job {
        pub(super) fn new() -> std::io::Result<Job> {
            // SAFETY: no attributes and no name; the handle is checked.
            let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
            if handle.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = Job(handle);
            let mut info = ExtendedLimits::default();
            info.basic.limit_flags = KILL_ON_JOB_CLOSE;
            // SAFETY: `info` is the structure this class expects, with its size.
            let ok = unsafe {
                SetInformationJobObject(
                    job.0,
                    EXTENDED_LIMIT_INFORMATION,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<ExtendedLimits>() as u32,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(job)
        }

        pub(super) fn assign(&self, child: &std::process::Child) -> std::io::Result<()> {
            // SAFETY: both handles are live for the duration of the call.
            if unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as Handle) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        pub(super) fn terminate(&self) {
            // SAFETY: the handle is ours and open.
            unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: closed once.
            unsafe { CloseHandle(self.0) };
        }
    }
}
