//! Screen tests of the sign and of what ends a session. As in `ci_tests.rs`,
//! each fails at once anywhere but on GitHub's own Windows runner.

use super::super::super::{shown, Answered};
use super::super::machine::{Claim, Running};
use super::super::{Halt, News, Sign, StopKey, Watch, WinWatch, Windows};
use super::{alone, ci_runner, elevated, send, send_keys, send_moves, started, within, CiRunner};
use crate::hands::fake::FakeClock;
use crate::hands::host::{Arming, Hands, Machine, Parts};
use crate::hands::session::SharedClock;
use crate::hands::state::SignAnswer;
use crate::hands::types::{Refusal, SignView};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const SECOND: Duration = Duration::from_secs(1);

fn view(yes: Option<SignAnswer>) -> SignView {
    SignView { status: "A test".into(), lines: vec!["of the sign".into()], yes, no: None }
}

fn window(watch: &WinWatch) -> HWND {
    HWND(watch.shared.window.load(SeqCst))
}

/// Shows the view and waits for it to be painted.
fn shown_sign(watch: &WinWatch, view: &SignView) {
    let sign = watch.sign();
    assert!(within(SECOND, || sign.show(view)), "painted");
    assert!(sign.up(), "up once painted");
}

fn answered(watch: &WinWatch) -> Answered {
    let mut told = None;
    within(SECOND, || {
        told = watch.news();
        matches!(told, Some(News::Answer(_)))
    });
    match told {
        Some(News::Answer(answered)) => answered,
        _ => panic!("no answer"),
    }
}

fn unproven(answered: &Answered, answer: SignAnswer) -> bool {
    matches!(answered, Answered::Unproven(a) if *a == answer)
}

/// As if the owner had just pressed a key: returns once the hook's memory has
/// it.
fn a_real_key(runner: &CiRunner, watch: &WinWatch) {
    let before = watch.shared.keys_seen.load(SeqCst);
    post(runner, window(watch), WM_APP, 0);
    assert!(within(SECOND, || watch.shared.keys_seen.load(SeqCst) > before), "noted");
}

/// A program's keys prove nothing, and the hook has seen them before their hot
/// key is handled.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_sent_keys_answer_nothing() {
    let runner = ci_runner();
    let _one = alone();
    let watch = started(&runner);
    shown_sign(&watch, &view(Some(SignAnswer::Start)));
    a_real_key(&runner, &watch);
    let before = watch.shared.keys_seen.load(SeqCst);
    assert!(send_keys(&runner, &[VK_CONTROL, VK_MENU, VK_RETURN]));
    assert!(unproven(&answered(&watch), SignAnswer::Start));
    let at_answer = watch.shared.keys_at_answer.load(SeqCst);
    assert!(at_answer >= before + 3, "the hook came after the hot key: {before} {at_answer}");
    assert!(watch.alive());
    println!("HANDS_ANSWER_KEYS ok");
}

/// A hot key message with no key down proves nothing, although the memory holds
/// a key that would.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_a_posted_hot_key_answers_nothing() {
    let runner = ci_runner();
    let _one = alone();
    let watch = started(&runner);
    shown_sign(&watch, &view(Some(SignAnswer::Start)));
    // A few beats, so that only the keys not being down can refuse here.
    std::thread::sleep(Duration::from_millis(250));
    a_real_key(&runner, &watch);
    post(&runner, window(&watch), WM_HOTKEY, 2);
    assert!(unproven(&answered(&watch), SignAnswer::Start));
    assert!(watch.alive());
    println!("HANDS_POSTED_KEY ok");
}

/// A program's click on Yes proves nothing, and the hook is told the same place
/// as the test clicked.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_a_sent_click_answers_nothing() {
    let runner = ci_runner();
    let _one = alone();
    // SAFETY: how this thread is told of places, nothing else.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let watch = started(&runner);
    let yes = SignAnswer::Yes(Uuid::new_v4());
    let card = view(Some(yes));
    shown_sign(&watch, &card);
    let mut area = RECT::default();
    // SAFETY: the test's own sign, into our record.
    let dpi = unsafe {
        GetWindowRect(window(&watch), &mut area).expect("the sign's place");
        GetDpiForWindow(window(&watch))
    };
    let button = shown::buttons(&card, area.bottom - area.top, true, dpi).remove(0).area;
    let (x, y) = (area.left + button.x + button.width / 2, area.top + button.y + button.height / 2);
    // SAFETY: moves the runner's own pointer.
    unsafe { SetCursorPos(x, y) }.expect("the pointer");
    for flags in [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP] {
        let mi = MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 };
        assert!(send(&runner, INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } }));
    }
    assert!(unproven(&answered(&watch), yes));
    let at = watch.shared.down_at.load(SeqCst);
    assert_eq!(((at >> 32) as i32, at as i32), (x, y));
    assert!(watch.alive());
    println!("HANDS_SIGN_CLICK ok");
}

/// The answer keys are the owner's own again as soon as there is no question,
/// and a session cannot go on when another program has one.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_answer_keys_are_taken_only_for_a_question() {
    let runner = ci_runner();
    let _one = alone();
    let watch = started(&runner);
    shown_sign(&watch, &view(Some(SignAnswer::Start)));
    shown_sign(&watch, &view(None));
    let enter = Taken::new(12, VK_RETURN);
    let back = Taken::new(13, VK_BACK);
    drop(back);
    assert_eq!(watch.halted(), None);
    let question = view(Some(SignAnswer::Continue));
    watch.sign().show(&question);
    assert!(within(SECOND, || watch.halted() == Some(Halt::KeysTaken)));
    drop(enter);
    println!("HANDS_KEYS_GIVEN_BACK ok");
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
        shown_sign(&watch, &view(None));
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
    shown_sign(&watch, &view(None));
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

/// Told of no tick for two seconds, the watch gives up by itself: its sign
/// goes, the keys are the owner's again and it says why.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_an_unticked_watch_gives_up() {
    let runner = ci_runner();
    let _one = alone();
    let watch = WinWatch::for_ci(&runner, FakeClock::new()).unwrap_or_else(|why| panic!("{why}"));
    shown_sign(&watch, &view(Some(SignAnswer::Continue)));
    // Longer than the limit, with ticks: it stays.
    for _ in 0..25 {
        watch.ticked();
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(watch.alive() && watch.sign().up(), "ticked, so it stays");
    watch.ticked();
    let last = Instant::now();
    assert!(within(SECOND * 3, || watch.done.try_recv().is_ok()), "its thread left");
    assert!(last.elapsed() >= Duration::from_millis(1900), "not early: {:?}", last.elapsed());
    assert_eq!(watch.halted(), Some(Halt::NotTicked));
    assert!(!watch.alive() && !watch.sign().up());
    assert_eq!(window(&watch).0, 0, "no sign is left");
    // The stop key and the answer keys can be taken again.
    drop((Taken::new(10, VK_ESCAPE), Taken::new(12, VK_RETURN), Taken::new(13, VK_BACK)));
    println!("HANDS_UNTICKED ok");
}

/// CI's runner runs as administrator, so what the owner would start is refused
/// there, and the name that says it runs can be claimed once.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_an_elevated_start_is_refused() {
    let runner = ci_runner();
    let _one = alone();
    assert!(elevated(), "the runner is elevated");
    let hands = Hands::new(Box::new(Windows));
    let _ended = Ended(&hands);
    assert_eq!(hands.try_the_stop(1), Err(Refusal::Administrator));
    assert_eq!(a_sign(&runner), 0, "nothing was started");

    let name = w!("Local\\TOOL-ci-claim");
    let first = Claim::take(name).unwrap_or_else(|why| panic!("{why}"));
    assert_eq!(Claim::take(name).err(), Some(Refusal::InUse));
    drop(first);
    assert!(Claim::take(name).is_ok(), "given back");
    println!("HANDS_ELEVATED ok");
}

/// Ends a session also where a test fails, so the next tests find no sign,
/// stop key or claim of it.
struct Ended<'a>(&'a Hands);

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

/// The window of a sign, or 0.
fn a_sign(_: &CiRunner) -> isize {
    // SAFETY: looks for a window by its class.
    unsafe { FindWindowW(w!("harnessd-sign"), PCWSTR::null()) }.0
}

/// The screen tests' own watch, run by the session's thread as the owner's is.
struct OnTheRunner;

impl Machine for OnTheRunner {
    fn start(&self, _: Arming, clock: SharedClock) -> Result<Box<dyn Parts>, Refusal> {
        let claim = Claim::take(w!("Local\\TOOL-ci-claim"))?;
        let watch = WinWatch::for_ci(&ci_runner(), clock)?;
        Ok(Box::new(Running::new(watch, claim)))
    }
}

/// Measures how long this program was not run: a thread that sleeps 20 ms in a
/// loop. What it returns ends the thread and gives its largest gap.
fn stall_meter() -> impl FnOnce() -> Duration {
    let stop = Arc::new(AtomicBool::new(false));
    let told = stop.clone();
    let thread = std::thread::spawn(move || {
        let (mut last, mut most) = (Instant::now(), Duration::ZERO);
        loop {
            std::thread::sleep(Duration::from_millis(20));
            let now = Instant::now();
            most = most.max(now - last);
            last = now;
            if told.load(SeqCst) {
                return most;
            }
        }
    });
    move || {
        stop.store(true, SeqCst);
        thread.join().expect("the meter")
    }
}

/// A gap from which the computer may have been too slow for the session.
const STALL: Duration = Duration::from_millis(200);

/// The sign of a started session stays past the watch's own limit, and the end
/// of the program leaves no sign and no key taken.
///
/// A try is not judged, and made again, only where the session ended because it
/// fell behind or could not see its input and this program was held up too.
#[test]
#[ignore = "needs a real screen: CI's own step runs it"]
fn hands_ci_a_session_leaves_nothing() {
    let runner = ci_runner();
    let _one = alone();
    for _ in 0..3 {
        let hands = Hands::new(Box::new(OnTheRunner));
        let _ended = Ended(&hands);
        let meter = stall_meter();
        let tried = catch_unwind(AssertUnwindSafe(|| a_session(&runner, &hands)));
        let stall = meter();
        let Err(failed) = tried else {
            println!("HANDS_SESSION ok");
            return;
        };
        match hands.read().1 {
            Some(why @ (Refusal::FellBehind | Refusal::NotSeen)) if stall >= STALL => {
                println!("HANDS_SESSION not judged: {why:?}, stall {} ms", stall.as_millis());
            }
            _ => resume_unwind(failed),
        }
    }
    panic!("not judged three times");
}

fn a_session(runner: &CiRunner, hands: &Hands) {
    let name = w!("Local\\TOOL-ci-claim");
    assert_eq!(hands.try_the_stop(1), Ok(()));
    assert_eq!(Claim::take(name).err(), Some(Refusal::InUse), "the session holds it");
    assert_ne!(a_sign(runner), 0, "the sign is there");
    std::thread::sleep(Duration::from_millis(2500));
    // Before the next start below, which would replace why it ended.
    assert_eq!(hands.read(), ("waiting", None));
    assert_ne!(a_sign(runner), 0, "the ticks reach the watch");
    assert_eq!(hands.try_the_stop(1), Err(Refusal::AlreadyOn));
    hands.shutdown();
    assert_eq!(a_sign(runner), 0, "no sign is left");
    assert!(Claim::take(name).is_ok(), "given back");
    drop((Taken::new(10, VK_ESCAPE), Taken::new(12, VK_RETURN), Taken::new(13, VK_BACK)));
    assert_eq!(hands.try_the_stop(1), Err(Refusal::Off));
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
