//! A sandboxed command gets the three standard descriptors and nothing else.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;

/// Where the one-by-one way stops, unless a higher descriptor is open: far
/// above what a gateway has open, and done in milliseconds.
const MOST: libc::rlim_t = 65_536;

/// Every descriptor from 3 on closes when `command`'s program starts, except
/// those in `kept`. The program is not started when this cannot be done.
pub(crate) fn only_standard(command: &mut Command, kept: &[i32]) {
    mark(command, kept, true)
}

fn mark(command: &mut Command, kept: &[i32], at_once: bool) {
    let (kept, end) = (kept.to_vec(), end());
    // SAFETY: the closure makes system calls alone and allocates nothing, so
    // it may run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if !(at_once && all_at_once()?) {
                one_by_one(end)?;
            }
            for &fd in &kept {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// The end for the one-by-one way: the open-file limit, no further than
/// `MOST`, and past every descriptor open now. Read before the fork.
fn end() -> i32 {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: room for the answer.
    let limit = match unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } {
        0 => limit.rlim_cur.min(MOST),
        _ => MOST,
    };
    let open = std::fs::read_dir("/dev/fd")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<i32>().ok())
        .max();
    (limit as i32).max(open.map_or(0, |fd| fd + 1))
}

/// Whether one call of the system did it. `false` where there is no such call.
fn all_at_once() -> io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        let (first, last): (libc::c_uint, libc::c_uint) = (3, libc::c_uint::MAX);
        // SAFETY: numbers only.
        if unsafe { libc::syscall(libc::SYS_close_range, first, last, libc::CLOSE_RANGE_CLOEXEC) } == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        // An older kernel, or one that is not allowed to be asked.
        if !matches!(error.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL | libc::EPERM)) {
            return Err(error);
        }
    }
    Ok(false)
}

fn one_by_one(end: i32) -> io::Result<()> {
    for fd in 3..end {
        // SAFETY: numbers only; most of them are no open descriptor.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EBADF) {
                return Err(error);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    /// A descriptor that a started program gets unless it is marked.
    fn inheritable() -> OwnedFd {
        let file = std::fs::File::open("/dev/null").unwrap();
        // SAFETY: the copy is owned here.
        let copy = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 200) };
        assert!(copy >= 200, "{}", io::Error::last_os_error());
        unsafe { OwnedFd::from_raw_fd(copy) }
    }

    fn listed(mut command: Command) -> Vec<i32> {
        let out = command.arg("/dev/fd").output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).split_ascii_whitespace().filter_map(|n| n.parse().ok()).collect()
    }

    #[test]
    fn a_program_gets_the_standard_descriptors_and_the_ones_kept() {
        let open = inheritable();
        let fd = open.as_raw_fd();
        assert!(listed(Command::new("ls")).contains(&fd), "the descriptor of this test is not handed on");
        for at_once in [true, false] {
            for kept in [false, true] {
                let mut ls = Command::new("ls");
                mark(&mut ls, if kept { std::slice::from_ref(&fd) } else { &[] }, at_once);
                let listed = listed(ls);
                assert_eq!(listed.contains(&fd), kept, "at_once={at_once} kept={kept}: {listed:?}");
                assert!([0, 1, 2].iter().all(|n| listed.contains(n)), "{listed:?}");
            }
        }
    }

    #[test]
    fn a_program_that_cannot_be_started_is_still_reported() {
        for at_once in [true, false] {
            let mut none = Command::new("/no/such/program");
            mark(&mut none, &[], at_once);
            let error = none.spawn().expect_err("there is no such program");
            assert_eq!(error.kind(), io::ErrorKind::NotFound, "at_once={at_once}: {error}");
        }
    }

    #[test]
    fn a_descriptor_that_cannot_be_kept_keeps_the_program_from_starting() {
        let mut ls = Command::new("ls");
        mark(&mut ls, &[MOST as i32 + 1], true);
        let error = ls.spawn().expect_err("started");
        assert_eq!(error.raw_os_error(), Some(libc::EBADF), "{error}");
    }
}
