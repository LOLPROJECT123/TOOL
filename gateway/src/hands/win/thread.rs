//! The watch's thread: sets up, serves its messages, and takes everything down
//! again however it leaves.

use super::super::shown::{self, News};
use super::super::{events, Halt};
use super::{hooks, sign, Shared};
use crate::hands::session::SharedClock;
use crate::hands::types::Refusal;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const STOP_ID: i32 = 1;
const BEAT_MS: u32 = 100;

/// What has been set up, undone when this is dropped: the hooks first, then the
/// sign, the stop key last.
struct Setup {
    shared: Arc<Shared>,
    sign: Option<sign::Sign>,
    beat_timer: usize,
    stop_key: bool,
}

impl Drop for Setup {
    fn drop(&mut self) {
        self.shared.unhook();
        hooks::end();
        self.sign = None;
        self.shared.window.store(0, SeqCst);
        self.shared.sign_up.store(false, SeqCst);
        // SAFETY: the timer and the hot key were set up on this thread.
        unsafe {
            if self.beat_timer != 0 && KillTimer(HWND(0), self.beat_timer).is_err() {
                tracing::warn!("computer control: the watch's timer was not removed");
            }
            if self.stop_key && UnregisterHotKey(HWND(0), STOP_ID).is_err() {
                tracing::warn!("computer control: the stop key was not released");
            }
        }
    }
}

impl Setup {
    /// Ctrl+Alt+Esc, or Ctrl+Alt+F12 if another program has the first.
    fn take_stop_key(&mut self) -> Result<(), Refusal> {
        let held = HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0);
        for (number, key) in [(1, VK_ESCAPE), (2, VK_F12)] {
            // SAFETY: a hot key of this thread, released in `drop`.
            if unsafe { RegisterHotKey(HWND(0), STOP_ID, held, u32::from(key.0)) }.is_ok() {
                self.stop_key = true;
                self.shared.stop_key.store(number, SeqCst);
                return Ok(());
            }
        }
        Err(Refusal::NoStopKey)
    }

    fn set_up(&mut self, clock: SharedClock, tag: usize, tell: SyncSender<News>) -> Result<(), Refusal> {
        // Pointer places are then real pixels.
        // SAFETY: changes how this thread is told of places, nothing else.
        if unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }.0 == 0 {
            return Err(Refusal::NotSeen);
        }
        self.take_stop_key()?;
        // A start that was given up meanwhile installs no hook.
        if self.shared.over() {
            return Err(Refusal::NotSeen);
        }
        hooks::begin(clock, tag, self.shared.clone());
        // SAFETY: the hook procedures live as long as the program; the hooks
        // and the timer are taken down in `drop`.
        unsafe {
            let module = GetModuleHandleW(PCWSTR::null()).map_err(|_| Refusal::NotSeen)?;
            let module = HINSTANCE(module.0);
            let keyboard = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hooks::keyboard), module, 0)
                .map_err(|_| Refusal::NotSeen)?;
            self.shared.keyboard.store(keyboard.0, SeqCst);
            let mouse =
                SetWindowsHookExW(WH_MOUSE_LL, Some(hooks::mouse), module, 0).map_err(|_| Refusal::NotSeen)?;
            self.shared.mouse.store(mouse.0, SeqCst);
            self.sign = Some(sign::Sign::make(module, self.shared.clone(), tell)?);
            self.beat_timer = SetTimer(HWND(0), 0, BEAT_MS, None);
        }
        if self.beat_timer == 0 {
            return Err(Refusal::NotSeen);
        }
        self.shared.beat();
        // The wait for the first tick starts when the watch is ready.
        self.shared.ticked();
        Ok(())
    }

    /// Until asked to leave or dead. Hook calls arrive while this waits for a
    /// message, and the beat's timer ends the wait.
    fn serve(&self) {
        let mut unseen = 0;
        let mut message = MSG::default();
        while !self.shared.over() {
            // SAFETY: a message of our own.
            match unsafe { GetMessageW(&mut message, HWND(0), 0, 0) }.0 {
                0 => return,
                -1 => return self.shared.died(),
                _ => {}
            }
            // The stop key and the timer are the thread's own; the rest is for
            // the sign's window.
            match message.message {
                WM_HOTKEY if message.hwnd.0 == 0 && message.wParam.0 == STOP_ID as usize => {
                    self.shared.ends(Halt::StopKey)
                }
                WM_TIMER if message.hwnd.0 == 0 => {
                    self.beat(&mut unseen);
                    sign::refresh();
                }
                // SAFETY: the message as it came.
                _ => unsafe {
                    DispatchMessageW(&message);
                },
            }
        }
    }

    fn beat(&self, unseen: &mut u32) {
        // A jump between two beats: the computer slept.
        if shown::slept(self.shared.quiet_beat_ms()) {
            self.shared.ends(Halt::Slept);
        }
        self.shared.beat();
        if events::gives_up(self.shared.since_tick_ms()) {
            // Nobody keeps up with the session: everything is given back.
            self.shared.ends(Halt::NotTicked);
            self.shared.died();
        }
        let mut last = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: the record is ours and its size is set.
        let told = unsafe { GetLastInputInfo(&mut last) }.as_bool();
        let missed = match hooks::seen() {
            Some(seen) if told => events::went_unseen(unseen, last.dwTime, seen),
            _ => true,
        };
        if missed {
            // There was input the watch did not see, or it cannot tell.
            self.shared.owner_seen();
            self.shared.died();
        }
    }
}

pub(super) fn run(
    clock: SharedClock,
    tag: usize,
    shared: Arc<Shared>,
    tell: SyncSender<News>,
    ready: SyncSender<Result<(), Refusal>>,
) {
    let mut setup = Setup { shared, sign: None, beat_timer: 0, stop_key: false };
    let outcome = setup.set_up(clock, tag, tell);
    let works = outcome.is_ok();
    // If nobody waits for the answer any more, there is no session to watch.
    if ready.send(outcome).is_ok() && works {
        setup.serve();
    }
}
