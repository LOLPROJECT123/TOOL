//! What starts computer control on Windows: what rules this computer out, then
//! the claim on it, then the watch.

use super::{WinSign, WinWatch, END_WAITS};
use crate::hands::desk::Sign;
use crate::hands::host::{ruled_out, Arming, Cut, Machine, Parts};
use crate::hands::session::SharedClock;
use crate::hands::types::Refusal;
use crate::hands::watch::{News, Watch};
use std::sync::mpsc::RecvTimeoutError;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTECONTROL, SM_REMOTESESSION};

/// One claim for each sign-in session of Windows.
const CLAIM: PCWSTR = w!("Local\\TOOL-computer-control");

/// This computer.
pub struct Windows;

impl Machine for Windows {
    fn start(&self, arming: Arming, clock: SharedClock) -> Result<Box<dyn Parts>, Refusal> {
        if let Some(why) = ruled_out(elevated(), remote_session()) {
            return Err(why);
        }
        let claim = Claim::take(CLAIM)?;
        let watch = WinWatch::for_owner(arming, clock)?;
        Ok(Box::new(Running::new(watch, claim)))
    }
}

/// The name that says computer control is running. It is only looked for: not
/// owned and never waited for. Closed when dropped.
pub(super) struct Claim(HANDLE);

impl Claim {
    /// Refused if the name is there already, or if it cannot be made.
    pub(super) fn take(name: PCWSTR) -> Result<Self, Refusal> {
        // SAFETY: a named object with the system's default rights, closed in
        // `drop`.
        let handle = unsafe { CreateMutexW(None, false, name) }.map_err(|_| Refusal::InUse)?;
        // A handle comes back for a name that is there already, too.
        // SAFETY: reads what the call above left.
        let there = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let claim = Claim(handle);
        if there {
            Err(Refusal::InUse)
        } else {
            Ok(claim)
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own.
        if unsafe { CloseHandle(self.0) }.is_err() {
            tracing::warn!("computer control: its claim was not closed");
        }
    }
}

/// The parts of a session that runs. The fields are dropped in this order: the
/// claim after the watch.
pub(super) struct Running {
    sign: WinSign,
    watch: WinWatch,
    claim: Claim,
}

impl Running {
    pub(super) fn new(watch: WinWatch, claim: Claim) -> Self {
        Running { sign: watch.sign(), watch, claim }
    }
}

impl Parts for Running {
    fn watch(&self) -> &dyn Watch {
        &self.watch
    }

    fn sign(&self) -> &dyn Sign {
        &self.sign
    }

    fn news(&self) -> Option<News> {
        self.watch.news()
    }

    fn cut(&self) -> Cut {
        let shared = self.watch.shared.clone();
        Box::new(move || shared.give_up())
    }

    fn close(self: Box<Self>) -> bool {
        let Running { sign, watch, claim } = *self;
        watch.shared.stop();
        let left = !matches!(watch.done.recv_timeout(END_WAITS), Err(RecvTimeoutError::Timeout));
        drop((sign, watch));
        if left {
            drop(claim);
        } else {
            // What may still run keeps the claim until TOOL closes.
            std::mem::forget(claim);
        }
        left
    }
}

/// Whether TOOL runs as administrator, or `None` if that cannot be read.
fn elevated() -> Option<bool> {
    let mut token = HANDLE::default();
    // SAFETY: our own process's token, to a handle of our own.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
    let mut elevation = TOKEN_ELEVATION::default();
    let size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
    let mut written = 0;
    let record = std::ptr::addr_of_mut!(elevation).cast();
    // SAFETY: into our own record, with its size.
    let read = unsafe { GetTokenInformation(token, TokenElevation, Some(record), size, &mut written) };
    // SAFETY: the handle opened above.
    if unsafe { CloseHandle(token) }.is_err() {
        tracing::warn!("computer control: a handle was not closed");
    }
    read.ok()?;
    Some(elevation.TokenIsElevated != 0)
}

/// Whether this sign-in is used from another computer.
fn remote_session() -> bool {
    // SAFETY: reads two numbers about the session.
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 || GetSystemMetrics(SM_REMOTECONTROL) != 0 }
}
