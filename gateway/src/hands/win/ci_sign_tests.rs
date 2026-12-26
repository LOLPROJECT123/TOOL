//! Screen tests of the sign and of what ends a session. As in `ci_tests.rs`,
//! each fails at once anywhere but on GitHub's own Windows runner.

use super::super::{Halt, Sign, StopKey, Watch, WinWatch};
use super::{alone, ci_runner, send_moves, started, within, CiRunner};
use crate::hands::fake::FakeClock;
use crate::hands::types::SignView;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const SECOND: Duration = Duration::from_secs(1);

fn view() -> SignView {
    SignView { status: "A test".into(), lines: vec!["of the sign".into()] }
}

fn window(watch: &WinWatch) -> HWND {
    HWND(watch.shared.window.load(SeqCst))
}

/// Shows the view and waits for it to be painted.
fn shown_sign(watch: &WinWatch) {
    let sign = watch.sign();
    assert!(within(SECOND, || sign.show(&view())), "painted");
    assert!(sign.up(), "up once painted");
}

fn post(_: &CiRunner, window: HWND, message: u32, wparam: usize) {
    // SAFETY: a message to the test's own sign.
    unsafe { PostMessageW(window, message, WPARAM(wparam), LPARAM(0)) }.expect("posting");
}

/// Up only while it can be seen where it was put.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_a_sign_not_where_it_was_put_is_not_up() {
    let runner = ci_runner();
    let _one = alone();
    for case in ["hidden", "closed", "moved", "shrunk"] {
        let watch = started(&runner);
        shown_sign(&watch);
        let flags = SWP_NOACTIVATE;
        // SAFETY: changes the test's own sign.
        unsafe {
            match case {
                "hidden" => {
                    let _ = ShowWindow(window(&watch), SW_HIDE);
                }
                "closed" => post(&runner, window(&watch), WM_CLOSE, 0),
                "moved" => SetWindowPos(window(&watch), HWND_TOPMOST, 5, 5, 0, 0, flags | SWP_NOSIZE).expect("moving"),
                _ => SetWindowPos(window(&watch), HWND_TOPMOST, 0, 0, 10, 10, flags | SWP_NOMOVE).expect("shrinking"),
            }
        }
        assert!(within(SECOND, || !watch.sign().up()), "{case}");
    }
    let watch = started(&runner);
    shown_sign(&watch);
    watch.sign().hide();
    assert!(within(SECOND, || !watch.sign().up()));
    println!("HANDS_SIGN_DOWN ok");
}

/// Each of the system's messages ends with its own reason.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_the_systems_messages_end_a_session() {
    let runner = ci_runner();
    let _one = alone();
    for (message, wparam, halt) in [(0x2B1, 7, Halt::Locked), (0x218, 4, Halt::Slept), (0x2B1, 3, Halt::Switched)] {
        let watch = started(&runner);
        post(&runner, window(&watch), message, wparam);
        assert!(within(SECOND, || watch.halted() == Some(halt)), "{halt:?}");
    }
    // The desktop switching, and the lock that follows it.
    let watch = started(&runner);
    // SAFETY: tells the hooks of an event about the test's own sign.
    unsafe { NotifyWinEvent(0x20, window(&watch), 0, 0) };
    assert!(within(SECOND, || watch.halted() == Some(Halt::Switched)));
    post(&runner, window(&watch), 0x2B1, 7);
    assert!(within(SECOND, || watch.halted() == Some(Halt::Locked)));
    drop(watch);

    // Input the watch did not see, then the lock before the next beat: the
    // reason is the lock.
    let watch = started(&runner);
    watch.shared.unhook();
    std::thread::sleep(Duration::from_millis(300));
    assert!(send_moves(&runner));
    post(&runner, window(&watch), 0x2B1, 7);
    assert!(within(SECOND, || watch.halted() == Some(Halt::Locked)));
    println!("HANDS_SYSTEM_EVENTS ok");
}

/// Takes a stop key, as another program would.
struct Taken(i32);

impl Taken {
    fn new(id: i32, key: VIRTUAL_KEY) -> Self {
        let held = HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0);
        // SAFETY: a hot key of the test's own thread, released below.
        unsafe { RegisterHotKey(HWND(0), id, held, u32::from(key.0)) }.expect("the key is free");
        Taken(id)
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        // SAFETY: registered on this thread.
        let _ = unsafe { UnregisterHotKey(HWND(0), self.0) };
    }
}

/// With the first stop key taken the second is used; with both, nothing starts
/// and nothing is left behind.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_a_taken_stop_key() {
    let runner = ci_runner();
    let _one = alone();
    let escape = Taken::new(10, VK_ESCAPE);
    let watch = started(&runner);
    assert_eq!(watch.stop_key(), Some(StopKey::CtrlAltF12));
    drop(watch);

    let other = Taken::new(11, VK_F12);
    let refused = WinWatch::for_ci(&runner, FakeClock::new()).err().map(|why| why.to_string());
    assert_eq!(refused, Some(crate::hands::types::Refusal::NoStopKey.to_string()));
    drop((escape, other));

    let watch = started(&runner);
    assert_eq!(watch.stop_key(), Some(StopKey::CtrlAltEsc));
    drop(watch);
    let class: PCWSTR = w!("harnessd-sign");
    // SAFETY: looks for a window by its class.
    assert_eq!(unsafe { FindWindowW(class, PCWSTR::null()) }.0, 0, "no sign is left");
    println!("HANDS_TAKEN_KEY ok");
}
