//! The two hook procedures. They run on the watch's thread and do no more than
//! turn a record into an event for the memory: no lock, no allocation, no file
//! and no log. Of a record only the flags, the extra number and the pointer's
//! place are read, one field at a time; the record is never copied whole.

use super::super::memory::Event;
use super::super::{events, Tracker};
use super::Shared;
use crate::hands::session::SharedClock;
use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::addr_of;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::Arc;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::WindowsAndMessaging::*;

/// What the watch's thread holds while its hooks are on.
struct Local {
    tracker: Tracker,
    tag: usize,
    shared: Arc<Shared>,
    cleared: u32,
    /// The tick count at the last event a hook saw.
    seen: u32,
}

thread_local! {
    static LOCAL: RefCell<Option<Local>> = const { RefCell::new(None) };
}

fn tick() -> u32 {
    // SAFETY: takes nothing and returns a number.
    unsafe { GetTickCount() }
}

pub(super) fn begin(clock: SharedClock, tag: usize, shared: Arc<Shared>) {
    let tracker = Tracker::new(clock);
    let cleared = shared.cleared.load(SeqCst);
    LOCAL.with(|local| *local.borrow_mut() = Some(Local { tracker, tag, shared, cleared, seen: tick() }));
}

pub(super) fn end() {
    LOCAL.with(|local| *local.borrow_mut() = None);
}

/// The tick count at the last event seen.
pub(super) fn seen() -> Option<u32> {
    LOCAL.with(|local| local.borrow().as_ref().map(|local| local.seen))
}

fn take(read: impl FnOnce(usize) -> Option<Event>) {
    LOCAL.with(|local| {
        let Ok(mut local) = local.try_borrow_mut() else { return };
        let Some(local) = local.as_mut() else { return };
        local.seen = tick();
        let cleared = local.shared.cleared.load(SeqCst);
        if cleared != local.cleared {
            local.cleared = cleared;
            local.tracker.memory.clear();
        }
        let Some(event) = read(local.tag) else { return };
        if local.tracker.take_in(event) {
            local.shared.owner_seen();
        }
    });
}

/// A panic must not leave a procedure Windows calls: the watch is marked dead
/// and its loop is asked to leave.
pub(super) fn guarded(body: impl FnOnce()) {
    if catch_unwind(AssertUnwindSafe(body)).is_err() {
        LOCAL.with(|local| {
            if let Ok(local) = local.try_borrow() {
                if let Some(local) = local.as_ref() {
                    local.shared.died();
                }
            }
        });
        // SAFETY: posts the quit message to this thread.
        unsafe { PostQuitMessage(1) };
    }
}

pub(super) unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        guarded(|| {
            let record = lparam.0 as *const KBDLLHOOKSTRUCT;
            // SAFETY: Windows gives a keyboard hook a pointer to this record,
            // good for the length of the call.
            let (flags, extra) =
                unsafe { (addr_of!((*record).flags).read(), addr_of!((*record).dwExtraInfo).read()) };
            let injected = flags.0 & LLKHF_INJECTED.0 != 0;
            take(|tag| events::keyboard(wparam.0 as u32, injected, extra, tag));
        });
    }
    // SAFETY: hands the event on as it came.
    unsafe { CallNextHookEx(HHOOK(0), code, wparam, lparam) }
}

pub(super) unsafe extern "system" fn mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        guarded(|| {
            let record = lparam.0 as *const MSLLHOOKSTRUCT;
            // SAFETY: Windows gives a mouse hook a pointer to this record, good
            // for the length of the call.
            let (at, flags, extra) = unsafe {
                (
                    addr_of!((*record).pt).read(),
                    addr_of!((*record).flags).read(),
                    addr_of!((*record).dwExtraInfo).read(),
                )
            };
            let injected = flags & LLMHF_INJECTED != 0;
            take(|tag| events::mouse(wparam.0 as u32, at.x, at.y, injected, extra, tag));
        });
    }
    // SAFETY: hands the event on as it came.
    unsafe { CallNextHookEx(HHOOK(0), code, wparam, lparam) }
}
