//! Tests that need a real screen. Built only with the CI feature and run only on
//! GitHub's own Windows runner: each fails at once anywhere else. Each prints a
//! line of its own, which CI looks for.

#[path = "ci_sign_tests.rs"]
mod sign_tests;

use super::{Halt, StopKey, Watch, WinWatch};
use crate::hands::fake::FakeClock;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HINSTANCE, HWND};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::WindowsProgramming::GetUserNameW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Proof that this is GitHub's own runner. Only `ci_runner` makes it.
pub(super) struct CiRunner(());

fn ci_runner() -> CiRunner {
    let set = |name: &str, value: &str| std::env::var(name).is_ok_and(|v| v == value);
    let mut name = [0u16; 257];
    let mut length = name.len() as u32;
    // SAFETY: the buffer is ours and its length is given.
    unsafe { GetUserNameW(PWSTR(name.as_mut_ptr()), &mut length) }.expect("the account's name");
    let account = String::from_utf16_lossy(&name[..(length as usize).saturating_sub(1)]);
    assert!(
        account.eq_ignore_ascii_case("runneradmin")
            && set("GITHUB_ACTIONS", "true")
            && set("RUNNER_ENVIRONMENT", "github-hosted"),
        "this test runs on GitHub's own runner only"
    );
    CiRunner(())
}

/// There is one keyboard, one pointer and one stop key: one test at a time.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A watch that is told of a tick now and then, as a session's watch is, so it
/// does not give up while a test works with it.
struct Kept {
    watch: WinWatch,
    over: Arc<AtomicBool>,
}

impl Deref for Kept {
    type Target = WinWatch;
    fn deref(&self) -> &WinWatch {
        &self.watch
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.over.store(true, SeqCst);
    }
}

/// A running watch whose first beats have passed.
fn started(runner: &CiRunner) -> Kept {
    let watch = WinWatch::for_ci(runner, FakeClock::new()).unwrap_or_else(|why| panic!("{why}"));
    let (shared, over) = (watch.shared.clone(), Arc::new(AtomicBool::new(false)));
    let theirs = over.clone();
    std::thread::spawn(move || {
        while !theirs.load(SeqCst) {
            shared.ticked();
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let watch = Kept { watch, over };
    std::thread::sleep(Duration::from_millis(500));
    assert!(watch.alive(), "the watch beats");
    watch
}

fn elevated() -> bool {
    let mut token = HANDLE::default();
    let mut elevation = TOKEN_ELEVATION::default();
    let size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
    let mut written = 0;
    // SAFETY: our own process's token, read into our own record.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).expect("own token");
        let record = std::ptr::addr_of_mut!(elevation).cast();
        GetTokenInformation(token, TokenElevation, Some(record), size, &mut written).expect("elevation");
        CloseHandle(token).expect("closing the token");
    }
    elevation.TokenIsElevated != 0
}

/// A small window of this test's own, on top, and whether it could be seen.
fn a_window_can_be_shown(_: &CiRunner) -> bool {
    // SAFETY: a window of the system's own "static" class, destroyed here.
    unsafe {
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!(""),
            WS_POPUP | WS_VISIBLE,
            0,
            0,
            50,
            50,
            HWND(0),
            HMENU(0),
            HINSTANCE(0),
            None,
        );
        let seen = window.0 != 0 && IsWindowVisible(window).as_bool();
        if window.0 != 0 {
            DestroyWindow(window).expect("destroying the window");
        }
        seen
    }
}

/// Sends one record of a program's input.
fn send(_: &CiRunner, input: INPUT) -> bool {
    // SAFETY: one record of our own, with its size.
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) == 1 }
}

/// Moves the pointer there and back, so the edge of the screen does not matter.
/// The first move also tells the watch where the pointer is.
fn send_moves(runner: &CiRunner) -> bool {
    [20, -40].into_iter().all(|dx| {
        let mi = MOUSEINPUT { dx, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE, time: 0, dwExtraInfo: 0 };
        send(runner, INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } })
    })
}

/// Presses the keys in turn and lets them go in the other order. Every key is
/// let go, whatever failed before.
fn send_keys(runner: &CiRunner, keys: &[VIRTUAL_KEY]) -> bool {
    let key = |key: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS| {
        let ki = KEYBDINPUT { wVk: key, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 };
        send(runner, INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } })
    };
    let pressed = keys.iter().all(|k| key(*k, KEYBD_EVENT_FLAGS::default()));
    keys.iter().rev().fold(pressed, |ok, k| key(*k, KEYEVENTF_KEYUP) && ok)
}

fn within(limit: Duration, mut holds: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !holds() {
        if start.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// What this runner can do. It prints one line and fails on any "no".
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_first_look() {
    let runner = ci_runner();
    let _one = alone();
    let mut session = 0;
    // SAFETY: our own process number and a number to write to.
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }.expect("session");
    // SAFETY: reads one number about the session.
    let remote = unsafe { GetSystemMetrics(SM_REMOTESESSION) } != 0;
    let watch = WinWatch::for_ci(&runner, FakeClock::new());
    let not_started = watch.as_ref().err().map(ToString::to_string);
    let window = a_window_can_be_shown(&runner);
    let (mut beats, mut sent_move_seen) = (false, false);
    if let Ok(watch) = &watch {
        std::thread::sleep(Duration::from_millis(500));
        beats = watch.alive();
        watch.clear_halt();
        sent_move_seen =
            send_moves(&runner) && within(Duration::from_millis(200), || watch.halted() == Some(Halt::OwnerInput));
    }
    let stop_key = watch.as_ref().ok().and_then(|w| w.stop_key()).map(StopKey::name);
    let ok = beats && stop_key.is_some() && window && sent_move_seen && !remote;
    println!(
        "HANDS_PROBE {{\"ok\":{ok},\"elevated\":{},\"remote\":{remote},\"session\":{session},\
         \"not_started\":\"{}\",\"beats\":{beats},\"stop_key\":\"{}\",\"window\":{window},\
         \"sent_move_seen\":{sent_move_seen}}}",
        elevated(),
        not_started.unwrap_or_default(),
        stop_key.unwrap_or_default(),
    );
    assert!(ok, "see the HANDS_PROBE line");
}

/// The stop key, pressed by a program, leaves the stop's mark.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_the_stop_key_stops() {
    let runner = ci_runner();
    let _one = alone();
    let watch = started(&runner);
    assert_eq!(watch.stop_key(), Some(StopKey::CtrlAltEsc));
    assert!(send_keys(&runner, &[VK_CONTROL, VK_MENU, VK_ESCAPE]));
    assert!(within(Duration::from_millis(200), || watch.halted() == Some(Halt::StopKey)));
    println!("HANDS_STOP_KEY ok");
}

/// With its hooks taken away unnoticed, the next input shows the watch that it
/// does not see any more.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_a_removed_hook_is_noticed() {
    let runner = ci_runner();
    let _one = alone();
    let watch = started(&runner);
    watch.shared.unhook();
    // Long enough that input after it is clearly newer than the last seen.
    std::thread::sleep(Duration::from_millis(300));
    assert!(watch.alive(), "no input, nothing to notice");
    assert!(send_moves(&runner));
    assert!(within(Duration::from_millis(400), || !watch.alive()));
    println!("HANDS_REMOVED_HOOK ok");
}

/// Dropping a watch gives everything back: the next one gets the same stop key.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_an_ended_watch_leaves_nothing() {
    let runner = ci_runner();
    let _one = alone();
    for turn in 1..=2 {
        let watch = started(&runner);
        assert_eq!(watch.stop_key(), Some(StopKey::CtrlAltEsc), "turn {turn}");
        // Quick: the thread read the mark and left. A drop that gave up
        // waiting would take a second.
        let start = Instant::now();
        drop(watch);
        assert!(start.elapsed() < Duration::from_millis(500), "turn {turn}: {:?}", start.elapsed());
    }
    println!("HANDS_TEARDOWN ok");
}
