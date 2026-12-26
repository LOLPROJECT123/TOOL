//! Linux (bubblewrap): before a command starts, TOOL looks inside its new
//! sandbox and compares each folder and file it mounted there with the one it
//! looked at before the start.
//!
//! The reading of the arguments and the decision are plain Rust, so that they
//! are tested on every system.

// The check runs on Linux only; the rest of this is there for the tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

const UNREADABLE: &str = "Not run: the sandbox arguments could not be read";

pub(crate) const NOT_CHECKED: &str = "Not run: the sandbox could not be checked while it was being started. Nothing was run. Try again.";

/// One mount that is looked at inside the sandbox.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Bind {
    /// The source; `None` for an empty folder (`--tmpfs`).
    pub(crate) from: Option<PathBuf>,
    pub(crate) to: PathBuf,
    pub(crate) read_only: bool,
}

/// The mounts to look at, read from the finished argument list, so that none is
/// forgotten. `system` are the computer's own folders, which every run gets.
/// Anything that is not known is an error.
pub(crate) fn binds<'a>(args: impl IntoIterator<Item = &'a OsStr>, system: &[&str]) -> Result<Vec<Bind>, String> {
    let unreadable = || UNREADABLE.to_string();
    let mut args = args.into_iter();
    let mut all: Vec<Bind> = Vec::new();
    loop {
        let flag = args.next().and_then(OsStr::to_str).ok_or_else(unreadable)?;
        let mut word = || args.next().map(PathBuf::from).ok_or_else(unreadable);
        match flag {
            "--" => return Ok(all),
            "--unshare-all" | "--die-with-parent" | "--new-session" => {}
            "--proc" | "--dev" | "--chdir" | "--json-status-fd" | "--block-fd" | "--sync-fd" => {
                word()?;
            }
            "--setenv" => {
                word()?;
                word()?;
            }
            "--bind" | "--ro-bind" | "--ro-bind-try" => {
                let (from, to) = (word()?, word()?);
                if flag != "--bind" && from == to && system.iter().any(|s| to.as_os_str() == OsStr::new(s)) {
                    continue;
                }
                // Only the computer's own folders may be missing.
                if flag == "--ro-bind-try" {
                    return Err(unreadable());
                }
                all.push(Bind { from: Some(from), to, read_only: flag == "--ro-bind" });
            }
            "--tmpfs" => {
                let to = word()?;
                if to.as_os_str() != OsStr::new("/tmp") {
                    all.push(Bind { from: None, to, read_only: false });
                }
            }
            "--remount-ro" => {
                let to = word()?;
                let empty = all.iter_mut().find(|b| b.from.is_none() && b.to == to).ok_or_else(unreadable)?;
                empty.read_only = true;
            }
            _ => return Err(unreadable()),
        }
    }
}

/// Whether a later mount lies at or above an earlier one, which then cannot be
/// seen inside the sandbox.
pub(crate) fn covered(binds: &[Bind]) -> bool {
    binds.iter().enumerate().any(|(at, earlier)| binds[at + 1..].iter().any(|later| earlier.to.starts_with(&later.to)))
}

/// Device and file number.
pub(crate) type Id = (u64, u64);

/// What is at a mount's place inside the sandbox.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Look {
    Missing,
    /// A link on the way.
    Link,
    NotMount,
    Mount { id: Id, read_only: bool, tmpfs: bool },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Verdict {
    Ready,
    /// bubblewrap is still at work.
    NotYet,
    Differs,
}

/// `expected` is what was remembered of the source; `None` for an empty folder.
pub(crate) fn judge(read_only: bool, expected: Option<Id>, look: &Look) -> Verdict {
    match *look {
        Look::Link => Verdict::Differs,
        Look::Missing | Look::NotMount => Verdict::NotYet,
        Look::Mount { id, read_only: now, tmpfs } => match expected {
            Some(expected) if id != expected => Verdict::Differs,
            None if !tmpfs => Verdict::NotYet,
            // Mounted first, and made read-only in a second step.
            _ if read_only && !now => Verdict::NotYet,
            _ => Verdict::Ready,
        },
    }
}

/// The line for a run that was stopped before its command was started.
pub(crate) const STOPPED: &str = "Not run: the command was stopped before it started";

/// The line for a project folder that is not the one looked at.
pub(crate) const FOLDER_CHANGED: &str = "Not run: the project folder changed while the command was being started. Nothing was run. Try again.";

/// The line for a mount that is not what was looked at. `from` is its source;
/// `project` are the paths the project folder goes by. Anything outside it,
/// the run's home among that, is not named.
pub(crate) fn changed(from: Option<&Path>, to: &Path, project: &[&Path]) -> String {
    let below = |path: &Path| project.iter().find_map(|f| path.strip_prefix(f).ok().map(Path::to_path_buf));
    let shown = match below(to).or_else(|| from.and_then(below)) {
        Some(below) if below.as_os_str().is_empty() => return FOLDER_CHANGED.to_string(),
        Some(below) => format!("`{}`", plain(&below)),
        None => "a folder the command uses".to_string(),
    };
    format!("Not run: {shown} changed while the command was being started. Nothing was run. Try again.")
}

/// One line of bounded length.
fn plain(path: &Path) -> String {
    let text = path.display().to_string();
    let mut shown: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(200).collect();
    if text.chars().count() > 200 {
        shown.push('…');
    }
    shown
}

#[cfg(target_os = "linux")]
pub(crate) use linux::{bases, follow, remember_for, wanted, Followed};

// What a test sets, on its own thread.
#[cfg(all(test, target_os = "linux"))]
thread_local! {
    /// In place of the trial start's answer.
    pub(crate) static TEST_CHECK: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Done once the sources are remembered, before the start.
    pub(crate) static TEST_REMEMBERED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    /// The look never says ready, for this long.
    pub(crate) static TEST_NEVER_READY: std::cell::Cell<Option<std::time::Duration>> = const { std::cell::Cell::new(None) };
    /// Set by such a look once it is under way: a run's stop.
    pub(crate) static TEST_STOP_IN_LOOK: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> = const { std::cell::RefCell::new(None) };
    /// Done once the look has ended, before its answer is acted on.
    pub(crate) static TEST_FOLLOWED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// A test's look, which is not ready for that long, and what it sets once it is
/// under way.
pub(crate) type Never = (std::time::Duration, Option<std::sync::Arc<std::sync::atomic::AtomicBool>>);

/// What was looked at before the start, read through held descriptors.
#[cfg(target_os = "linux")]
mod linux {
    use super::{Bind, Id, Look, Verdict};
    use crate::sandbox::{descriptors, git_rules, run_first, GitKept, SandboxMode, SandboxTier};
    use std::ffi::CString;
    use std::io::{self, ErrorKind};
    use std::mem::MaybeUninit;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Component, Path, PathBuf};
    use std::time::{Duration, Instant};

    /// A folder that sources of mounts lie in.
    pub(crate) struct Base {
        /// As the sources name it.
        pub(crate) at: PathBuf,
        /// Which folder it has to be.
        pub(crate) id: Id,
        /// The project and the home: a mount below one of them that is a mount
        /// on this computer already cannot be told from the sandbox's own.
        pub(crate) project: bool,
        /// A folder around it that the gateway took down too, and the way from
        /// there: it is then opened from that one and not by its own path.
        pub(crate) outer: Option<(PathBuf, Id, PathBuf)>,
    }

    impl Base {
        fn open(&self) -> Option<OwnedFd> {
            let folder = match &self.outer {
                None => open_folder(&self.at, libc::O_NOFOLLOW).ok()?,
                Some((outer, expected, below)) => {
                    let from = open_folder(outer, libc::O_NOFOLLOW).ok()?;
                    (id(&from).ok()? == *expected).then_some(())?;
                    walk(&from, below).ok()?
                }
            };
            (id(&folder).ok()? == self.id).then_some(folder)
        }
    }

    /// The mounts of one run, each with the source that was looked at. The
    /// descriptors stay open, so a file number cannot come to mean another.
    pub(crate) struct Remembered(pub(super) Vec<(Bind, Option<(OwnedFd, Id)>)>);

    pub(super) enum Walk {
        Missing,
        Link,
        /// Anything else: a name that cannot be opened or is no folder.
        Other,
    }

    fn open_at(folder: RawFd, name: &[u8], flags: i32) -> io::Result<OwnedFd> {
        let name = CString::new(name).map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
        // SAFETY: a name that ends in zero; the descriptor is owned here.
        let fd = unsafe { libc::openat(folder, name.as_ptr(), flags | libc::O_CLOEXEC) };
        match fd < 0 {
            true => Err(io::Error::last_os_error()),
            false => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
        }
    }

    pub(super) fn open_folder(path: &Path, flags: i32) -> io::Result<OwnedFd> {
        open_at(libc::AT_FDCWD, path.as_os_str().as_bytes(), libc::O_PATH | libc::O_DIRECTORY | flags)
    }

    pub(super) fn stat(fd: &OwnedFd) -> io::Result<libc::stat> {
        let mut found = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: an open descriptor and room for the answer.
        match unsafe { libc::fstat(fd.as_raw_fd(), found.as_mut_ptr()) } {
            0 => Ok(unsafe { found.assume_init() }),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// The numbers of what `fd` holds, as the pins have them.
    pub(super) fn id(fd: &OwnedFd) -> io::Result<Id> {
        let found = crate::sandbox::dir_id_of(&std::fs::File::from(fd.try_clone()?))?;
        Ok((found.dev, found.ino))
    }

    fn kind(found: &libc::stat) -> u32 {
        found.st_mode as u32 & libc::S_IFMT as u32
    }

    /// What `below` leads to from `base`, one name at a time, following no
    /// link. The last name may be a folder or an ordinary file.
    pub(super) fn walk(base: &OwnedFd, below: &Path) -> Result<OwnedFd, Walk> {
        let mut at = base.try_clone().map_err(|_| Walk::Other)?;
        let mut names = below.components().peekable();
        while let Some(part) = names.next() {
            let Component::Normal(name) = part else {
                return Err(Walk::Other);
            };
            at = open_at(at.as_raw_fd(), name.as_bytes(), libc::O_PATH | libc::O_NOFOLLOW).map_err(|e| match e.kind() {
                ErrorKind::NotFound => Walk::Missing,
                _ => Walk::Other,
            })?;
            // `O_PATH` opens a link as the link itself.
            let found = stat(&at).map_err(|_| Walk::Other)?;
            let wanted = match names.peek() {
                Some(_) => kind(&found) == libc::S_IFDIR as u32,
                None => [libc::S_IFDIR as u32, libc::S_IFREG as u32].contains(&kind(&found)),
            };
            if kind(&found) == libc::S_IFLNK as u32 {
                return Err(Walk::Link);
            }
            if !wanted {
                return Err(Walk::Other);
            }
        }
        Ok(at)
    }

    /// Whether the descriptor is the root of a mount. `None` when the kernel
    /// cannot say.
    pub(super) fn mount_root(fd: &OwnedFd) -> io::Result<Option<bool>> {
        const MOUNT_ROOT: u64 = 0x2000;
        const BASIC_STATS: u32 = 0x7ff;
        // `struct statx`: 256 bytes, the attributes in the second word and the
        // mask of those the kernel reports in the eighth.
        let mut found = [0u64; 32];
        // SAFETY: an open descriptor, an empty name and room for the answer.
        let done = unsafe { libc::syscall(libc::SYS_statx, fd.as_raw_fd(), c"".as_ptr(), libc::AT_EMPTY_PATH, BASIC_STATS, found.as_mut_ptr()) };
        if done != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((found[7] & MOUNT_ROOT != 0).then_some(found[1] & MOUNT_ROOT != 0))
    }

    /// Looks at the sources of `binds`. `Ok(None)`: this run cannot be checked,
    /// and the waiting rule is used for it. `Err` is the source that is not
    /// what it has to be.
    pub(crate) fn remember(binds: Vec<Bind>, bases: &[Base]) -> Result<Option<Remembered>, PathBuf> {
        // A path with `..` does not say where it leads, like a relative one.
        let unclear = |p: &Path| !p.is_absolute() || p.components().any(|c| c == Component::ParentDir);
        if super::covered(&binds) || binds.iter().any(|b| unclear(&b.to) || b.from.as_deref().is_some_and(unclear)) {
            return Ok(None);
        }
        let mut all = Vec::with_capacity(binds.len());
        for bind in binds {
            let Some(from) = bind.from.clone() else {
                all.push((bind, None));
                continue;
            };
            // The innermost base it lies in.
            let inside = bases.iter().filter(|base| from.starts_with(&base.at));
            let base = inside.max_by_key(|base| base.at.components().count()).ok_or_else(|| from.clone())?;
            let changed = |_| from.clone();
            let folder = base.open().ok_or_else(|| from.clone())?;
            let below = from.strip_prefix(&base.at).map_err(|_| from.clone())?;
            let held = walk(&folder, below).map_err(|_| from.clone())?;
            // A disk or volume that is mounted on a kept folder comes along
            // with the mount of the project.
            let strictly_inside = base.project && !below.as_os_str().is_empty();
            if strictly_inside && mount_root(&held).map_err(changed)? != Some(false) {
                return Ok(None);
            }
            let found = id(&held).map_err(changed)?;
            all.push((bind, Some((held, found))));
        }
        // The same for a place inside them: one that is a mount here comes along
        // too, and would be taken for the sandbox's own.
        let mounted_here = |to: &Path| {
            bases.iter().filter(|base| base.project).any(|base| {
                let Ok(below) = to.strip_prefix(&base.at) else { return false };
                if below.as_os_str().is_empty() {
                    return false;
                }
                let held = base.open().and_then(|folder| walk(&folder, below).ok());
                held.is_some_and(|held| !matches!(mount_root(&held), Ok(Some(false))))
            })
        };
        if all.iter().any(|(bind, _)| mounted_here(&bind.to)) {
            return Ok(None);
        }
        // Each mount has to be found at its own place with numbers of its own.
        let mut numbers = std::collections::BTreeSet::new();
        if !all.iter().filter_map(|(_, held)| held.as_ref()).all(|(_, id)| numbers.insert(*id)) {
            return Ok(None);
        }
        Ok(Some(Remembered(all)))
    }

    /// Which folder the gateway took `given` to be at its first use: looked up
    /// as `pin_dir` took it down. Not `pin_dir_with_id`, which takes down a
    /// folder it does not know: one that is not known here is left out.
    fn pinned(given: &Path) -> Option<Id> {
        let given = std::path::absolute(given).ok()?;
        let pins = crate::sandbox::PINNED_DIRS.lock().unwrap_or_else(|e| e.into_inner());
        pins.get(&given).map(|(_, id)| (id.dev, id.ino))
    }

    /// The folders that sources of a run lie in: the project as bubblewrap is
    /// given it (`ws`) and as `pin_dir` gave it, the home (its path as `pin_dir`
    /// was given it, and as bubblewrap is), and for a private git folder the
    /// folder of TOOL's that holds it. One that was not taken down is left out,
    /// and a source in it then refuses the run.
    pub(crate) fn bases(ws: &Path, project: &Path, home: Option<(&Path, &Path)>, runs: Option<&Path>) -> Vec<Base> {
        // The outermost folder taken down around the project.
        let outer = {
            let pins = crate::sandbox::PINNED_DIRS.lock().unwrap_or_else(|e| e.into_inner());
            let around = pins.values().filter(|(at, _)| at != project && project.starts_with(at));
            let outermost = around.min_by_key(|(at, _)| at.components().count());
            outermost.and_then(|(at, id)| Some((at.clone(), (id.dev, id.ino), project.strip_prefix(at).ok()?.to_path_buf())))
        };
        let mut all = Vec::new();
        let mut add = |at: &Path, id: Option<Id>, in_project: bool, outer: Option<(PathBuf, Id, PathBuf)>| {
            all.extend(id.map(|id| Base { at: at.to_path_buf(), id, project: in_project, outer }));
        };
        add(ws, pinned(ws), true, outer.clone());
        add(project, pinned(ws), true, outer);
        if let Some((given, home)) = home {
            add(home, pinned(given), true, None);
        }
        if let Some(runs) = runs {
            // TOOL's own folder, which is taken down here at its first use.
            let taken = crate::sandbox::pin_dir_with_id(runs).ok().map(|(_, id)| (id.dev, id.ino));
            add(runs, taken, false, None);
        }
        all
    }

    /// Whether this run's start is looked at.
    pub(crate) async fn wanted() -> bool {
        #[cfg(test)]
        if let Some(given) = super::TEST_CHECK.get() {
            return given;
        }
        tokio::task::spawn_blocking(usable).await.unwrap_or(false)
    }

    /// The mounts of a finished `cmd`, looked at.
    pub(crate) fn remember_for(cmd: &std::process::Command, bases: &[Base]) -> Result<Result<Option<Remembered>, PathBuf>, String> {
        Ok(remember(super::binds(cmd.get_args(), &crate::sandbox::BWRAP_SYSTEM)?, bases))
    }

    /// What is at `to` below the folder `root`. `None` when the kernel cannot
    /// say what is a mount.
    fn look_at(root: &OwnedFd, to: &Path) -> Option<Look> {
        let Ok(below) = to.strip_prefix("/") else { return Some(Look::Missing) };
        let held = match walk(root, below) {
            Ok(held) => held,
            Err(Walk::Link) => return Some(Look::Link),
            Err(Walk::Missing | Walk::Other) => return Some(Look::Missing),
        };
        match mount_root(&held) {
            Ok(Some(true)) => {}
            Ok(Some(false)) => return Some(Look::NotMount),
            Ok(None) => return None,
            Err(_) => return Some(Look::Missing),
        }
        let (Ok(id), mut volume, mut system) = (id(&held), MaybeUninit::<libc::statvfs>::uninit(), MaybeUninit::<libc::statfs>::uninit()) else {
            return Some(Look::Missing);
        };
        // SAFETY: an open descriptor and room for each answer.
        let (volume, system) = unsafe {
            if libc::fstatvfs(held.as_raw_fd(), volume.as_mut_ptr()) != 0 || libc::fstatfs(held.as_raw_fd(), system.as_mut_ptr()) != 0 {
                return Some(Look::Missing);
            }
            (volume.assume_init(), system.assume_init())
        };
        let read_only = volume.f_flag as u64 & libc::ST_RDONLY as u64 != 0;
        let tmpfs = system.f_type as i64 == 0x0102_1994;
        Some(Look::Mount { id, read_only, tmpfs })
    }

    /// The end of the looking.
    enum Looked {
        Ready,
        Differs(usize),
        NotChecked(&'static str),
        Stopped,
    }

    /// One round, with one descriptor of the sandbox's root for all of it.
    /// `None`: not yet.
    fn look_once(root: &Path, own: Id, remembered: &Remembered) -> Option<Looked> {
        let root = match open_folder(root, 0) {
            Ok(root) => root,
            Err(e) => {
                let gone = matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH));
                return gone.then_some(Looked::NotChecked("the launcher ended before the command was started"));
            }
        };
        // Nothing is set up yet.
        if id(&root).ok()? == own {
            return None;
        }
        // bubblewrap is still building.
        let mut old = MaybeUninit::<libc::stat>::uninit();
        // SAFETY: an open descriptor, a name that ends in zero and room for the answer.
        let there = unsafe { libc::fstatat(root.as_raw_fd(), c"oldroot".as_ptr(), old.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
        if there == 0 || io::Error::last_os_error().kind() != ErrorKind::NotFound {
            return None;
        }
        let mut ready = true;
        for (at, (bind, held)) in remembered.0.iter().enumerate() {
            let Some(look) = look_at(&root, &bind.to) else {
                return Some(Looked::NotChecked("this kernel cannot say what is a mount"));
            };
            match super::judge(bind.read_only, held.as_ref().map(|(_, id)| *id), &look) {
                Verdict::Differs => return Some(Looked::Differs(at)),
                Verdict::NotYet => ready = false,
                Verdict::Ready => {}
            }
        }
        ready.then_some(Looked::Ready)
    }

    /// `never`: a test's look, which says "not yet".
    fn look(root: &Path, remembered: &Remembered, stop: &dyn Fn() -> bool, never: Option<super::Never>) -> Looked {
        let limit = never.as_ref().map_or_else(run_first::limit, |never| never.0);
        let end = Instant::now() + limit;
        let Ok(own) = open_folder(Path::new("/"), 0).and_then(|root| id(&root)) else {
            return Looked::NotChecked("the gateway's own root could not be looked at");
        };
        loop {
            if stop() {
                return Looked::Stopped;
            }
            if let Some(done) = look_once(root, own, remembered).filter(|_| never.is_none()) {
                return done;
            }
            if let Some((_, Some(under_way))) = &never {
                under_way.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            if Instant::now() >= end {
                return Looked::NotChecked("the mounts were not all there in time");
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// What became of a start.
    pub(crate) enum Followed {
        /// The launcher may go on.
        Go(run_first::Release),
        /// The first process was not reported or recorded.
        Unfollowed,
        /// The line for the caller.
        Differs(String),
        /// Why, for the log.
        NotChecked(&'static str),
        Stopped,
    }

    /// Follows the start that reports on `report`: the first process is taken
    /// down for a private folder, and with `remembered` the sandbox is looked
    /// at before the launcher may go on. `project` are the paths the project
    /// folder goes by.
    /// `never`: a test's look, which is not ready.
    pub(crate) fn follow(
        report: run_first::Report,
        private: Option<&mut git_rules::PrivateRun>,
        remembered: Option<&Remembered>,
        launcher: Option<u32>,
        project: &[PathBuf],
        stop: &dyn Fn() -> bool,
        never: Option<super::Never>,
    ) -> Followed {
        let (pid, release) = match private {
            Some(run) => {
                let release = run.follow(report, launcher, stop);
                (run.first_pid(), release)
            }
            None => {
                let (pid, release) = report.started(stop, run_first::limit());
                (pid, (pid.is_some() && !stop()).then_some(release))
            }
        };
        let Some(release) = release else { return Followed::Unfollowed };
        let Some(remembered) = remembered else { return Followed::Go(release) };
        let first = run_first::proc_root().zip(pid).zip(launcher).ok_or("there is no process to look at");
        let first = match first.and_then(|((proc, pid), launcher)| run_first::first_of_launcher(&proc, pid, launcher)) {
            Ok((first, _)) => first,
            Err(why) => return Followed::NotChecked(why),
        };
        match look(&first.root_folder(), remembered, stop, never) {
            Looked::Ready => Followed::Go(release),
            Looked::Differs(at) => {
                let bind = &remembered.0[at].0;
                let project: Vec<&Path> = project.iter().map(PathBuf::as_path).collect();
                Followed::Differs(super::changed(bind.from.as_deref(), &bind.to, &project))
            }
            Looked::NotChecked(why) => Followed::NotChecked(why),
            Looked::Stopped => Followed::Stopped,
        }
    }

    /// Whether a start can be looked at on this computer: tried once for each
    /// start of the gateway.
    fn usable() -> bool {
        static USABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *USABLE.get_or_init(|| match trial() {
            Ok(()) => true,
            Err(why) => {
                tracing::warn!("Sandbox: the start of a command cannot be looked at, so some commands wait for others: {why}");
                false
            }
        })
    }

    /// One start in folders of TOOL's own, looked at like any other.
    fn trial() -> Result<(), String> {
        if !crate::sandbox::launcher_reports() {
            return Err("the installed bubblewrap cannot report on a run".into());
        }
        #[cfg(not(test))]
        let data = crate::sandbox::PROTECTED_DIRS.read().ok().and_then(|dirs| dirs.first().cloned());
        #[cfg(test)]
        let data = std::fs::canonicalize(std::env::temp_dir()).ok();
        let data = data.ok_or("TOOL's data folder is not known")?;
        let ws = data.join(format!("start-check-{}", uuid::Uuid::new_v4().simple()));
        let made = [ws.clone(), ws.join("kept"), ws.join("empty")];
        let done = made.iter().try_for_each(std::fs::create_dir).map_err(|e| format!("a folder could not be made: {e}"));
        let done = done.and_then(|()| trial_in(&ws));
        for folder in made.iter().rev() {
            let _ = std::fs::remove_dir(folder);
        }
        done
    }

    fn trial_in(ws: &Path) -> Result<(), String> {
        use std::io::Read;
        use std::os::unix::process::CommandExt;
        let report = run_first::Report::new().map_err(|e| e.to_string())?;
        let kept = ws.join("kept");
        let git = GitKept { bwrap: vec!["--ro-bind".into(), kept.clone(), kept], report: report.options().to_vec(), ..Default::default() };
        let empty = [ws.join("empty")];
        let built = crate::sandbox::build_isolated_command(&SandboxTier::LinuxBubblewrap, &SandboxMode::WorkspaceWrite, ws, &["true"], &[], None, &git, &empty)?;
        let mut built = built.ok_or("no launcher")?;
        let cmd = built.as_std_mut();
        cmd.process_group(0);
        descriptors::only_standard(cmd, &report.inherited());
        let found = crate::sandbox::dir_id(ws)?;
        let bases = [Base { at: ws.to_path_buf(), id: (found.dev, found.ino), project: true, outer: None }];
        let remembered = remember_for(cmd, &bases)?
            .map_err(|path| format!("{} could not be looked at", path.display()))?
            .ok_or("a folder of the trial is a mount already")?;
        let mut child = cmd.spawn().map_err(|e| format!("bubblewrap did not start: {e}"))?;
        let mut group = crate::sandbox::unix_group::KillGroupOnDrop(Some(child.id()));
        let folders = [ws.to_path_buf()];
        let followed = follow(report, None, Some(&remembered), Some(child.id()), &folders, &|| false, None);
        let done = match followed {
            Followed::Go(release) => {
                let _status = release.release();
                let end = Instant::now() + run_first::limit();
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) if status.success() => break Ok(()),
                        Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
                        _ => break Err("the trial command did not end well".to_string()),
                    }
                }
            }
            Followed::Differs(line) => Err(line),
            Followed::NotChecked(why) => Err(why.to_string()),
            Followed::Unfollowed | Followed::Stopped => Err("the trial start could not be followed".to_string()),
        };
        // Collected already: its number may come to mean another group.
        if done.is_ok() {
            group.0 = None;
        }
        drop(group);
        let _ = child.wait();
        done.map_err(|why| {
            let mut words = String::new();
            if let Some(errors) = child.stderr.take() {
                let _ = errors.take(4096).read_to_string(&mut words);
            }
            format!("{why}; {}", words.trim())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYSTEM: [&str; 2] = ["/usr", "/bin"];

    fn read(line: &str) -> Result<Vec<Bind>, String> {
        binds(line.split(' ').map(OsStr::new), &SYSTEM)
    }

    fn bind(from: Option<&str>, to: &str, read_only: bool) -> Bind {
        Bind { from: from.map(PathBuf::from), to: to.into(), read_only }
    }

    #[test]
    fn every_known_flag_is_read_with_its_words() {
        let line = "--unshare-all --die-with-parent --new-session --ro-bind /usr /usr --ro-bind-try /bin /bin \
                    --bind /usr /usr --proc /proc --dev /dev --tmpfs /tmp --bind /w /w --ro-bind /w/.git /w/.git --tmpfs /w/data \
                    --bind /run/own /w/.git --remount-ro /w/data --setenv A --bind --json-status-fd 3 --block-fd 4 \
                    --sync-fd 5 --chdir /w -- --bind /x /y";
        let all = read(line).unwrap();
        // A system folder that may be written is looked at like any other.
        let expected = [
            bind(Some("/usr"), "/usr", false),
            bind(Some("/w"), "/w", false),
            bind(Some("/w/.git"), "/w/.git", true),
            bind(None, "/w/data", true),
            bind(Some("/run/own"), "/w/.git", false),
        ];
        assert_eq!(all, expected);
    }

    #[test]
    fn what_is_not_known_refuses_the_run() {
        for line in [
            "--bind-fd 3 /w -- true",
            "--symlink /a /b -- true",
            "--ro-bind-try /w /w -- true",
            "--remount-ro /w -- true",
            "--bind /w",
            "--unshare-all",
        ] {
            assert_eq!(read(line).err().as_deref(), Some(UNREADABLE), "{line}");
        }
    }

    #[test]
    fn a_later_mount_above_an_earlier_one_is_seen() {
        let (w, inner, other) = (bind(Some("/w"), "/w", false), bind(Some("/w/a"), "/w/a", true), bind(Some("/h"), "/h", false));
        assert!(!covered(&[w.clone(), inner.clone(), other.clone()]));
        assert!(covered(&[inner.clone(), w.clone()]));
        assert!(covered(&[other.clone(), w, other]));
    }

    #[test]
    fn only_the_remembered_mount_counts() {
        let mount = |id, read_only, tmpfs| Look::Mount { id, read_only, tmpfs };
        let mine = (1, 2);
        assert_eq!(judge(false, Some(mine), &mount(mine, false, false)), Verdict::Ready);
        assert_eq!(judge(true, Some(mine), &mount(mine, true, false)), Verdict::Ready);
        assert_eq!(judge(false, None, &mount((9, 9), false, true)), Verdict::Ready);
        // A folder that is not a mount does not count, whatever its numbers.
        assert_eq!(judge(false, Some(mine), &Look::NotMount), Verdict::NotYet);
        assert_eq!(judge(false, Some(mine), &Look::Missing), Verdict::NotYet);
        assert_eq!(judge(false, Some(mine), &Look::Link), Verdict::Differs);
        for other in [(1, 3), (2, 2)] {
            assert_eq!(judge(false, Some(mine), &mount(other, false, false)), Verdict::Differs);
            assert_eq!(judge(true, Some(mine), &mount(other, false, false)), Verdict::Differs);
        }
        // Not yet read-only, and not yet the empty folder.
        assert_eq!(judge(true, Some(mine), &mount(mine, false, false)), Verdict::NotYet);
        assert_eq!(judge(false, None, &mount(mine, false, false)), Verdict::NotYet);
        assert_eq!(judge(true, None, &mount(mine, false, true)), Verdict::NotYet);
    }

    #[test]
    fn the_line_names_the_folder_below_the_project() {
        let said = |from: Option<&str>, to: &str| changed(from.map(Path::new), Path::new(to), &[Path::new("/w")]);
        let line = |shown: &str| format!("Not run: {shown} changed while the command was being started. Nothing was run. Try again.");
        assert_eq!(said(Some("/w/new"), "/w/new"), line("`new`"));
        assert_eq!(said(Some("/w"), "/w"), line("the project folder"));
        assert_eq!(said(Some("/w/.git/objects"), "/run/tool-git/0/objects"), line("`.git/objects`"));
        assert_eq!(said(None, "/elsewhere"), line("a folder the command uses"));
        // The run's home is not the project folder.
        assert_eq!(said(Some("/h"), "/h"), line("a folder the command uses"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn remember_follows_no_link() {
        use super::linux::{remember, Base};
        use std::os::unix::fs::{symlink, MetadataExt};
        let t = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(t.path()).unwrap();
        let w = base.join("w");
        std::fs::create_dir_all(w.join("a/b")).unwrap();
        std::fs::write(w.join("a/file"), "").unwrap();
        std::fs::create_dir(base.join("out")).unwrap();
        std::fs::create_dir(base.join("out/b")).unwrap();
        let meta = std::fs::metadata(&w).unwrap();
        let bases = [Base { at: w.clone(), id: (meta.dev(), meta.ino()), project: true, outer: None }];
        let of = |rel: &str| vec![Bind { from: Some(w.join(rel)), to: w.join(rel), read_only: false }];
        // A project inside another is opened from that one: a link on the way
        // there is one too.
        std::fs::create_dir_all(w.join("mid/inner")).unwrap();
        let inner = std::fs::metadata(w.join("mid/inner")).unwrap();
        let nested = [Base {
            at: w.join("mid/inner"),
            id: (inner.dev(), inner.ino()),
            project: true,
            outer: Some((w.clone(), (meta.dev(), meta.ino()), "mid/inner".into())),
        }];
        let inner_found = || remember(of("mid/inner"), &nested).map(|r| r.is_some());
        assert_eq!(inner_found(), Ok(true));
        std::fs::rename(w.join("mid"), w.join("moved")).unwrap();
        symlink(w.join("moved"), w.join("mid")).unwrap();
        assert_eq!(inner_found(), Err(w.join("mid/inner")));
        let found = |rel: &str| remember(of(rel), &bases).map(|r| r.is_some());
        // The controls: a folder and a file.
        assert_eq!(found("a/b"), Ok(true));
        assert_eq!(found("a/file"), Ok(true));
        assert_eq!(remember(of("a/../a/b"), &bases).map(|r| r.is_some()), Ok(false));
        // One source at two places: there are not two folders to find.
        let mut twice = of("a/b");
        twice.push(Bind { to: w.join("elsewhere"), ..twice[0].clone() });
        assert_eq!(remember(twice, &bases).map(|r| r.is_some()), Ok(false));
        std::fs::rename(w.join("a"), w.join("aside")).unwrap();
        symlink(base.join("out"), w.join("a")).unwrap();
        for rel in ["a", "a/b", "a/gone"] {
            assert_eq!(found(rel), Err(w.join(rel)), "{rel}");
        }
        // Another folder where the base was.
        std::fs::rename(&w, base.join("kept")).unwrap();
        std::fs::create_dir(&w).unwrap();
        assert_eq!(found(""), Err(w.join("")));
    }
}
