//! What answers the sign: the two answer keys and clicks, and the reports of
//! touch and pen. Part of the sign's window, on the watch's thread.

use super::super::super::shown::{self, News};
use super::super::super::{events, Answered, Halt};
use super::super::hooks;
use super::{ends, state};
use crate::hands::state::SignAnswer;
use crate::hands::types::{Rect, SignView};
use std::sync::atomic::Ordering::SeqCst;
use windows::Win32::Foundation::{HWND, LPARAM, POINT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::*;

const YES_KEY: i32 = 2;
const NO_KEY: i32 = 3;

/// Takes Ctrl+Alt+Enter and Ctrl+Alt+Backspace, both or neither.
fn take_keys(window: HWND) -> bool {
    let held = HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0);
    let taken = [(YES_KEY, VK_RETURN), (NO_KEY, VK_BACK)]
        .into_iter()
        // SAFETY: a hot key of our own window, given back below.
        .all(|(id, key)| unsafe { RegisterHotKey(window, id, held, u32::from(key.0)) }.is_ok());
    if !taken {
        give_keys_back(window);
    }
    taken
}

/// Gives them back to the owner's programs. One that was not taken only gives
/// an error.
pub(super) fn give_keys_back(window: HWND) {
    for id in [YES_KEY, NO_KEY] {
        // SAFETY: a hot key of our own window.
        let _ = unsafe { UnregisterHotKey(window, id) };
    }
}

/// The answer keys are taken only while there is a question to answer, so that
/// the owner's programs have them for the rest of the session.
pub(super) fn keys_for(window: HWND, view: Option<&SignView>) {
    // With no window the two keys would be taken for the thread.
    if window.0 == 0 {
        return;
    }
    let question = view.is_some_and(|v| v.yes.is_some() || v.no.is_some());
    let Some(taken) = state(|s| s.keys) else { return };
    if question == taken {
        return;
    }
    if question && !take_keys(window) {
        ends(Halt::KeysTaken);
        return;
    }
    if !question {
        give_keys_back(window);
    }
    state(|s| s.keys = question);
}

/// Touch screen and pen: what they do may not reach the hooks.
const DIGITIZERS: [u16; 2] = [0x04, 0x02];

/// Asks Windows to say when a touch screen or a pen is used, or to stop.
pub(super) fn report_digitizers(window: HWND, on: bool) -> bool {
    let flags = if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE };
    let target = if on { window } else { HWND(0) };
    let devices = DIGITIZERS.map(|usage| RAWINPUTDEVICE {
        usUsagePage: 0x0D,
        usUsage: usage,
        dwFlags: flags,
        hwndTarget: target,
    });
    // SAFETY: two records of our own, with their size.
    unsafe { RegisterRawInputDevices(&devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32) }.is_ok()
}

/// A report from a touch screen or a pen. Only its header is read, never what
/// the device says.
pub(super) fn digitizer(report: LPARAM) {
    let mut header = RAWINPUTHEADER::default();
    let size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    let mut length = size;
    let into = std::ptr::addr_of_mut!(header).cast();
    // SAFETY: the header is ours and its length is given.
    let read = unsafe { GetRawInputData(HRAWINPUT(report.0), RID_HEADER, Some(into), &mut length, size) };
    // A report that cannot be read counts as a touch too.
    if read != size || header.dwType == RIM_TYPEHID.0 {
        hooks::a_touch();
    }
}

/// Whether this key is down now.
fn down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: reads whether one key is down.
    unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 }
}

/// Whether none of the keys that answer is down.
pub(super) fn answer_keys_are_up() -> bool {
    ![VK_CONTROL, VK_MENU, VK_RETURN, VK_BACK].into_iter().any(down)
}

/// Whether there was input the hooks have not seen. Once is enough before a
/// proof.
fn input_unseen() -> bool {
    let mut last = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: the record is ours and its size is set.
    let told = unsafe { GetLastInputInfo(&mut last) }.as_bool();
    match hooks::seen() {
        Some(seen) if told => events::went_unseen(&mut 1, last.dwTime, seen),
        _ => true,
    }
}

/// Whether anything may be proved now: the hooks have seen all input, and no
/// mark that ends the session is set.
fn may_prove() -> bool {
    if input_unseen() {
        state(|s| {
            s.shared.owner_seen();
            s.shared.died();
        });
        return false;
    }
    state(|s| s.shared.halt.load(SeqCst) == 0) == Some(true)
}

/// Passes on what a key or click answered, or that it proves nothing.
fn answered(answer: SignAnswer, proven: Answered, may: bool) {
    let answered = if may { proven } else { Answered::Unproven(answer) };
    state(|s| {
        let _ = s.tell.try_send(News::Answer(answered));
    });
}

pub(super) fn click(window: HWND, x: i32, y: i32) {
    let hit = state(|s| shown::button_at(&s.buttons, x, y).cloned()).flatten().and_then(|button| {
        let mut corner = POINT { x: button.area.x, y: button.area.y };
        // SAFETY: our own window and point.
        let told = unsafe { ClientToScreen(window, &mut corner) }.as_bool();
        told.then(|| (button.answer, Rect { x: corner.x, y: corner.y, ..button.area }))
    });
    // Every click is asked about, so that one that answers nothing is used up.
    let (answer, area) = hit.unwrap_or((SignAnswer::End, Rect { x: 0, y: 0, width: 0, height: 0 }));
    let may = may_prove();
    let proven = hooks::by_click(answer, area);
    if hit.is_some() {
        answered(answer, proven, may);
    }
}

/// One of the two answer keys arrived. Its keys have to be down now, so that a
/// message some program posted proves nothing, and what `KeyGate` asks for has
/// to hold.
pub(super) fn answer_key(id: i32) {
    let (key, yes) = match id {
        YES_KEY => (VK_RETURN, true),
        NO_KEY => (VK_BACK, false),
        _ => return,
    };
    // Only what has been painted can be answered by a key.
    let offered = state(|s| {
        #[cfg(test)]
        s.shared.keys_at_answer.store(s.shared.keys_seen.load(SeqCst), SeqCst);
        let wanted = if yes { s.view.as_ref()?.yes } else { s.view.as_ref()?.no }?;
        s.buttons.iter().any(|b| b.answer == wanted).then_some(wanted)
    })
    .flatten();
    let answer = offered.unwrap_or(SignAnswer::End);
    let held = [VK_CONTROL, VK_MENU, key].into_iter().all(down);
    let may = may_prove() && hooks::may_answer(held);
    // Asked about whether or not it answers, so that the key is used up.
    let proven = hooks::by_key(answer);
    if offered.is_some() {
        answered(answer, proven, may);
    }
}
