//! The two hook procedures. They run on the watch's thread and do no more than
//! turn a record into an event for the memory: no lock, no allocation, no file
//! and no log. Of a record only the flags, the extra number and the pointer's
//! place are read, one field at a time; the record is never copied whole.

use super::super::memory::{Event, What};
use super::super::{events, Answered, Tracker};
use super::Shared;
use crate::hands::session::SharedClock;
use crate::hands::state::SignAnswer;
use crate::hands::types::Rect;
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
    /// Whether a key may answer the text on the sign.
    keys: events::KeyGate,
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
    let keys = events::KeyGate::default();
    let local_state = Local { tracker, tag, shared, cleared, seen: tick(), keys };
    LOCAL.with(|local| *local.borrow_mut() = Some(local_state));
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
        #[cfg(test)]
        note_for_the_screen_tests(&local.shared, &event);
        local.keys.saw(&event);
        if local.tracker.take_in(event) {
            local.shared.owner_seen();
        }
    });
}

/// A touch or a pen, which the hooks may not have seen.
pub(super) fn a_touch() {
    take(|_| Some(Event { ours: false, injected: false, what: What::Touch }));
}

/// Asks the watch's tracker, which lives with the hooks on this thread.
fn ask(answer: SignAnswer, how: impl FnOnce(&mut Tracker) -> Answered) -> Answered {
    LOCAL.with(|local| match local.try_borrow_mut() {
        Ok(mut local) => match local.as_mut() {
            Some(local) => how(&mut local.tracker),
            None => Answered::Unproven(answer),
        },
        Err(_) => Answered::Unproven(answer),
    })
}

/// A new text is on the sign: what was pressed or clicked before answers
/// nothing of it.
pub(super) fn new_text() {
    LOCAL.with(|local| {
        if let Ok(mut local) = local.try_borrow_mut() {
            if let Some(local) = local.as_mut() {
                local.tracker.new_text();
                local.keys.painted();
            }
        }
    });
}

/// A beat after the text was painted; `all_up` if none of the answering keys is
/// down.
pub(super) fn keys_beat(all_up: bool) {
    LOCAL.with(|local| {
        if let Ok(mut local) = local.try_borrow_mut() {
            if let Some(local) = local.as_mut() {
                local.keys.beat(all_up);
            }
        }
    });
}

/// Whether a key may answer the text on the sign.
pub(super) fn may_answer(held: bool) -> bool {
    LOCAL.with(|local| local.try_borrow().is_ok_and(|l| l.as_ref().is_some_and(|l| l.keys.may_answer(held))))
}

/// An answer key was pressed.
pub(super) fn by_key(answer: SignAnswer) -> Answered {
    ask(answer, |tracker| tracker.by_key(answer))
}

/// A button of the sign was clicked; `area` is where it is on the screen.
pub(super) fn by_click(answer: SignAnswer, area: Rect) -> Answered {
    ask(answer, |tracker| tracker.by_click(answer, area))
}

#[cfg(test)]
fn note_for_the_screen_tests(shared: &Shared, event: &Event) {
    match event.what {
        What::KeyDown => {
            shared.keys_seen.fetch_add(1, SeqCst);
        }
        What::ButtonDown { x, y } => {
            let at = u64::from(x as u32) << 32 | u64::from(y as u32);
            shared.down_at.store(at, SeqCst);
        }
        _ => {}
    }
}

/// For the screen tests, which have no real key: one as if from a keyboard.
#[cfg(test)]
pub(super) fn a_key_from_a_keyboard() {
    take(|_| Some(Event { ours: false, injected: false, what: What::KeyDown }));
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
