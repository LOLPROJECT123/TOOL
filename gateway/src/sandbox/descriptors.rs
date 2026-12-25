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
    mark_up_to(command, kept, at_once, end())
}

fn mark_up_to(command: &mut Command, kept: &[i32], at_once: bool, end: Option<i32>) {
    let kept = kept.to_vec();
    // SAFETY: the closure makes system calls alone and allocates nothing, so
    // it may run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if !(at_once && all_at_once()?) {
                // No end that covers every open one: nothing is started.
                one_by_one(end.ok_or_else(|| io::Error::from_raw_os_error(libc::EMFILE))?)?;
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

/// What to say when `error` kept a command from starting because no end covers
/// every open descriptor. `None` for any other failure.
pub(crate) fn not_started(error: &io::Error) -> Option<&'static str> {
    refusal(error, end())
}

fn refusal(error: &io::Error, end: Option<i32>) -> Option<&'static str> {
    (error.raw_os_error() == Some(libc::EMFILE) && end.is_none()).then_some(
        "This command was not started: TOOL could not make sure that none of its own open files reach the command. Start TOOL with an open-file limit of 65536 or less (`ulimit -n 65536`) and try again.",
    )
}

/// The end for the one-by-one way, from the soft open-file limit and the
/// descriptors open now. Read before the fork.
fn end() -> Option<i32> {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: room for the answer.
    let known = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0;
    end_of(known.then_some(limit.rlim_cur), open_now().as_deref())
}

/// The descriptors in `/dev/fd`, or `None` when the whole list cannot be read.
fn open_now() -> Option<Vec<i32>> {
    let names = std::fs::read_dir("/dev/fd").ok()?.map(|entry| Some(entry.ok()?.file_name()));
    names.map(|name| name?.to_str()?.parse().ok()).collect()
}

/// The limit, no further than `MOST`, and past every listed descriptor.
/// Without the list, only a limit that is known and no higher than `MOST` says
/// where to stop.
fn end_of(limit: Option<libc::rlim_t>, listed: Option<&[i32]>) -> Option<i32> {
    match listed {
        Some(listed) => {
            let past = listed.iter().max().map_or(0, |fd| fd.saturating_add(1));
            Some((limit.map_or(MOST, |l| l.min(MOST)) as i32).max(past))
        }
        None => limit.filter(|l| *l <= MOST).map(|l| l as i32),
    }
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
    fn the_one_by_one_way_stops_past_every_open_descriptor() {
        let most = MOST as i32;
        let cases: [(Option<libc::rlim_t>, Option<&[i32]>, Option<i32>); 9] = [
            (Some(1024), Some(&[0, 1, 2]), Some(1024)),
            (Some(1024), Some(&[0, 5000]), Some(5001)),
            (Some(libc::RLIM_INFINITY), Some(&[0, 3]), Some(most)),
            (None, Some(&[70_000]), Some(70_001)),
            (Some(1024), None, Some(1024)),
            (Some(MOST), None, Some(most)),
            (Some(MOST + 1), None, None),
            (Some(libc::RLIM_INFINITY), None, None),
            (None, None, None),
        ];
        for (limit, listed, end) in cases {
            assert_eq!(end_of(limit, listed), end, "{limit:?} {listed:?}");
        }
    }

    #[test]
    fn only_a_start_without_an_end_says_how_to_go_on() {
        let many = io::Error::from_raw_os_error(libc::EMFILE);
        assert!(refusal(&many, None).is_some_and(|why| why.contains("ulimit -n 65536")));
        // A real shortage of descriptors, with a known end, keeps its own text.
        assert_eq!(refusal(&many, Some(1024)), None);
        assert_eq!(refusal(&io::Error::from_raw_os_error(libc::ENOENT), None), None);
    }

    #[test]
    fn without_an_end_the_one_by_one_way_starts_nothing() {
        let mut ls = Command::new("ls");
        mark_up_to(&mut ls, &[], false, None);
        let error = ls.spawn().expect_err("started");
        assert_eq!(error.raw_os_error(), Some(libc::EMFILE), "{error}");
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
