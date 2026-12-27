//! The sign's window, on the watch's thread. It has no name and no window text:
//! the words and the buttons are only painted. Messages about the session reach
//! it too, and the two answer keys while there is a question.

use super::super::shown::{self, News};
use super::super::Halt;
use super::{hooks, Shared};
use crate::hands::state::SignAnswer;
use crate::hands::types::{Refusal, SignView};
use std::cell::RefCell;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, OnceLock};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, WTSUnRegisterSessionNotification};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

#[path = "sign_answers.rs"]
mod answers;
use answers::{answer_key, answer_keys_are_up, click, digitizer, give_keys_back, keys_for, report_digitizers};

const CLASS: PCWSTR = w!("harnessd-sign");
const DESKTOP_SWITCH: u32 = 0x20;
const THIS_SESSION: u32 = 0;

struct State {
    window: HWND,
    shared: Arc<Shared>,
    /// The number of the text the window has, and the text.
    number: u64,
    view: Option<SignView>,
    /// Where the window was put, to see that it is still there.
    placed: RECT,
    /// Whether it has been painted since it was last hidden.
    on_screen: bool,
    tell: SyncSender<News>,
    /// As painted last.
    buttons: Vec<shown::Button>,
    /// Whether the two answer keys are taken.
    keys: bool,
    /// Whether the gateway has been told that the card was read.
    told_read: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Reads or changes the state. The borrow ends before any call to Windows that
/// can come back into the window's procedure.
fn state<T>(with: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with(|state| state.try_borrow_mut().ok()?.as_mut().map(with))
}

/// The window and what hangs on it. Dropping it takes all of it down; the
/// window's class stays for the next one.
pub(super) struct Sign {
    window: HWND,
    switches: HWINEVENTHOOK,
    told_of_sessions: bool,
    /// Whether touch and pen are reported.
    digitizers: bool,
}

impl Drop for Sign {
    fn drop(&mut self) {
        // SAFETY: each was set up on this thread.
        unsafe {
            if self.digitizers && !report_digitizers(self.window, false) {
                tracing::warn!("computer control: touch reports were not stopped");
            }
            give_keys_back(self.window);
            if self.switches.0 != 0 && !UnhookWinEvent(self.switches).as_bool() {
                tracing::warn!("computer control: the desktop hook was not removed");
            }
            if self.told_of_sessions && WTSUnRegisterSessionNotification(self.window).is_err() {
                tracing::warn!("computer control: session messages were not stopped");
            }
            STATE.with(|state| *state.borrow_mut() = None);
            if self.window.0 != 0 && DestroyWindow(self.window).is_err() {
                tracing::warn!("computer control: the sign's window was already gone");
            }
        }
    }
}

/// Registers the window's class, once for the whole program.
fn class_is_there(instance: HINSTANCE) -> bool {
    static CLASS_MADE: OnceLock<bool> = OnceLock::new();
    *CLASS_MADE.get_or_init(|| {
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            // SAFETY: one of the system's own cursors, which is never freed.
            hCursor: unsafe { LoadCursorW(HINSTANCE(0), IDC_ARROW) }.unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        // SAFETY: the record and its procedure live as long as the program.
        unsafe { RegisterClassExW(&class) != 0 }
    })
}

impl Sign {
    pub(super) fn make(instance: HINSTANCE, shared: Arc<Shared>, tell: SyncSender<News>) -> Result<Self, Refusal> {
        if !class_is_there(instance) {
            return Err(Refusal::NoSign);
        }
        let mut sign =
            Sign { window: HWND(0), switches: HWINEVENTHOOK(0), told_of_sessions: false, digitizers: false };
        // SAFETY: a window of the class above, on this thread; all that is set
        // up here is taken down in `drop`.
        unsafe {
            sign.window = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                CLASS,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                shown::WIDTH,
                0,
                HWND(0),
                HMENU(0),
                instance,
                None,
            );
            if sign.window.0 == 0 || SetLayeredWindowAttributes(sign.window, COLORREF(0), 245, LWA_ALPHA).is_err() {
                return Err(Refusal::NoSign);
            }
            WTSRegisterSessionNotification(sign.window, THIS_SESSION).map_err(|_| Refusal::NotSeen)?;
            sign.told_of_sessions = true;
            sign.switches = SetWinEventHook(DESKTOP_SWITCH, DESKTOP_SWITCH, None, Some(switched), 0, 0, 0);
        }
        if sign.switches.0 == 0 {
            return Err(Refusal::NotSeen);
        }
        sign.digitizers = report_digitizers(sign.window, true);
        shown::touch_watched(sign.digitizers)?;
        let window = sign.window;
        shared.window.store(window.0, SeqCst);
        let state = State {
            window,
            shared,
            number: 0,
            view: None,
            placed: RECT::default(),
            on_screen: false,
            tell,
            buttons: Vec::new(),
            keys: false,
            told_read: false,
        };
        STATE.with(|cell| *cell.borrow_mut() = Some(state));
        Ok(sign)
    }
}

/// Takes up a new text if there is one, and says whether the sign can be seen.
/// Called at each beat.
pub(super) fn refresh() {
    let Some((window, shared)) = state(|s| (s.window, s.shared.clone())) else { return };
    // The window is gone. With no window, some calls below would mean every
    // window, or this thread.
    if window.0 == 0 {
        return;
    }
    let (number, view) = {
        let wanted = shared.wanted();
        (wanted.number, wanted.view.clone())
    };
    let new = state(|s| {
        let new = s.number != number;
        if new {
            (s.number, s.view) = (number, view.clone());
            s.on_screen &= view.is_some();
            // What was painted answers nothing of the new text.
            s.buttons.clear();
        }
        new
    });
    if new == Some(true) {
        keys_for(window, view.as_ref());
        // SAFETY: our own window.
        unsafe {
            if let Some(view) = &view {
                place(window, view);
                let _ = InvalidateRect(window, None, true);
            } else {
                let _ = ShowWindow(window, SW_HIDE);
                shared.painted.store(number, SeqCst);
            }
        }
    }
    if shared.painted.load(SeqCst) == number {
        hooks::keys_beat(answer_keys_are_up());
    }
    shared.sign_up.store(up(window), SeqCst);
}

/// Painted, and seen where it was put.
fn up(window: HWND) -> bool {
    let Some((on_screen, placed)) = state(|s| (s.on_screen, s.placed)) else { return false };
    on_screen && can_be_seen(window, &placed)
}

fn words(view: &SignView) -> String {
    std::iter::once(&view.status).chain(&view.lines).cloned().collect::<Vec<_>>().join("\n\n")
}

/// Runs `with` while the sign's font, sized for the screen, is the one of `on`.
fn with_font<T>(on: HDC, dpi: u32, with: impl FnOnce() -> T) -> T {
    // SAFETY: a font made here, put back and deleted here.
    unsafe {
        let font = CreateFontW(
            -shown::scaled(shown::FONT_HEIGHT, dpi),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET.0),
            u32::from(OUT_DEFAULT_PRECIS.0),
            u32::from(CLIP_DEFAULT_PRECIS.0),
            u32::from(CLEARTYPE_QUALITY.0),
            u32::from(FF_DONTCARE.0),
            w!("Segoe UI"),
        );
        let before = SelectObject(on, font);
        let done = with();
        SelectObject(on, before);
        let _ = DeleteObject(font);
        done
    }
}

/// At the top, in the middle of the main screen, as high as its text needs,
/// without taking the keyboard.
fn place(window: HWND, view: &SignView) {
    // SAFETY: our own window and its device, given back here.
    unsafe {
        let dpi = GetDpiForWindow(window);
        let (wide, high) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let width = shown::scaled(shown::WIDTH, dpi).min(wide);
        let margin = shown::scaled(shown::MARGIN, dpi);
        let on = GetDC(window);
        let mut body = RECT { left: margin, top: 0, right: width - margin, bottom: 0 };
        let needs = with_font(on, dpi, || text(on, &words(view), &mut body, DT_CALCRECT));
        ReleaseDC(window, on);
        let (x, height) = ((wide - width) / 2, shown::height(needs, high, dpi));
        state(|s| s.placed = RECT { left: x, top: 0, right: x + width, bottom: height });
        if SetWindowPos(window, HWND_TOPMOST, x, 0, width, height, SWP_NOACTIVATE | SWP_SHOWWINDOW).is_err() {
            tracing::warn!("computer control: the sign could not be placed");
        }
    }
}

fn can_be_seen(window: HWND, placed: &RECT) -> bool {
    let mut cloaked = 0u32;
    let mut area = RECT::default();
    // SAFETY: reads about our own window into our own values.
    unsafe {
        let size = std::mem::size_of::<u32>() as u32;
        IsWindowVisible(window).as_bool()
            && !IsIconic(window).as_bool()
            && GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0
            && DwmGetWindowAttribute(window, DWMWA_CLOAKED, std::ptr::addr_of_mut!(cloaked).cast(), size).is_ok()
            && cloaked == 0
            && GetWindowRect(window, &mut area).is_ok()
            && area == *placed
            && MonitorFromRect(&area, MONITOR_DEFAULTTONULL).0 != 0
    }
}

/// Draws `text` into `area`, or only measures it; the height it takes.
fn text(on: HDC, text: &str, area: &mut RECT, more: DRAW_TEXT_FORMAT) -> i32 {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: our own text and area, on the device we were given to paint on.
    unsafe { DrawTextW(on, &mut wide, area, DT_WORDBREAK | DT_NOPREFIX | more) }
}

fn fill(on: HDC, area: &RECT, colour: u32) {
    // SAFETY: a brush made, used and deleted here.
    unsafe {
        let brush = CreateSolidBrush(COLORREF(colour));
        FillRect(on, area, brush);
        let _ = DeleteObject(brush);
    }
}

fn paint(window: HWND) {
    let held = state(|s| (s.number, s.view.clone(), s.shared.clone()));
    let mut record = PAINTSTRUCT::default();
    // SAFETY: inside this window's paint message; ended below.
    let on = unsafe { BeginPaint(window, &mut record) };
    let mut painted = None;
    if let Some((number, Some(view), shared)) = held {
        let mut client = RECT::default();
        // SAFETY: our own window.
        if unsafe { GetClientRect(window, &mut client) }.is_ok() {
            fill(on, &client, 0x0020_2020);
            // SAFETY: the colours of the device we paint on; reads our window.
            let dpi = unsafe {
                SetTextColor(on, COLORREF(0x00FF_FFFF));
                SetBkMode(on, TRANSPARENT);
                GetDpiForWindow(window)
            };
            let margin = shown::scaled(shown::MARGIN, dpi);
            let room = shown::room(client.bottom, dpi);
            let mut body = RECT { left: margin, top: margin, right: client.right - margin, bottom: margin + room };
            let (drawn, whole, buttons) = with_font(on, dpi, || {
                let words = words(&view);
                let needs = text(on, &words, &mut body.clone(), DT_CALCRECT);
                let drawn = text(on, &words, &mut body, DRAW_TEXT_FORMAT(0));
                let whole = needs > 0 && needs <= room;
                let buttons = shown::buttons(&view, client.bottom, whole, dpi);
                for button in &buttons {
                    let a = &button.area;
                    let mut on_it = RECT { left: a.x, top: a.y, right: a.x + a.width, bottom: a.y + a.height };
                    fill(on, &on_it, 0x0060_4020);
                    on_it.top += shown::scaled(9, dpi);
                    text(on, button.label, &mut on_it, DT_CENTER);
                }
                (drawn, whole, buttons)
            });
            if drawn > 0 {
                painted = Some((number, view.yes, shared, buttons, whole));
            }
        }
    }
    // SAFETY: ends what was begun above.
    unsafe {
        let _ = EndPaint(window, &record);
    }
    let Some((number, yes, shared, buttons, whole)) = painted else { return };
    // The first paint of a new text: what came before answers nothing of it,
    // and this is done before its buttons can be used.
    if shared.painted.load(SeqCst) != number {
        hooks::new_text();
        state(|s| s.told_read = false);
    }
    state(|s| (s.buttons, s.on_screen) = (buttons, true));
    // Up before painted, so that who asks finds both.
    shared.sign_up.store(up(window), SeqCst);
    shared.painted.store(number, SeqCst);
    if let Some(SignAnswer::Yes(id)) = yes {
        let seen = shared.sign_up.load(SeqCst);
        state(|s| {
            // A full channel drops it; the card then stays unread.
            if whole && seen && !s.told_read {
                s.told_read = s.tell.try_send(News::Read(id)).is_ok();
            }
        });
    }
}

fn ends(halt: Halt) {
    state(|s| s.shared.ends(halt));
}

/// The window is gone, whoever closed it.
fn destroyed() {
    state(|s| {
        (s.window, s.on_screen) = (HWND(0), false);
        s.shared.window.store(0, SeqCst);
        s.shared.sign_up.store(false, SeqCst);
    });
}

/// What this window does about a message, or `None` for the system's usual.
fn handle(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    match message {
        WM_PAINT => paint(window),
        WM_DESTROY => destroyed(),
        WM_LBUTTONUP => click(window, i32::from(lparam.0 as i16), i32::from((lparam.0 >> 16) as i16)),
        WM_HOTKEY => answer_key(wparam.0 as i32),
        WM_INPUT => {
            digitizer(lparam);
            // The system's own handling frees the report.
            return None;
        }
        #[cfg(test)]
        WM_APP => hooks::a_key_from_a_keyboard(),
        // Another screen size or scaling: the next beat places and paints again.
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            state(|s| s.number = u64::MAX);
        }
        WM_MOUSEACTIVATE => return Some(LRESULT(MA_NOACTIVATE as isize)),
        _ => {
            if let Some(halt) = shown::system_halt(message, wparam.0) {
                ends(halt);
            }
            return None;
        }
    }
    Some(LRESULT(0))
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let mut handled = None;
    hooks::guarded(|| handled = handle(window, message, wparam, lparam));
    // SAFETY: hands the message on as it came.
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(window, message, wparam, lparam) })
}

unsafe extern "system" fn switched(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    hooks::guarded(|| ends(Halt::Switched));
}
