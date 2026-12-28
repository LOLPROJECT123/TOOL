//! The session and its thread on a stand-in computer: nothing is read and
//! nothing is put on a screen.

use super::*;
use crate::hands::fake::{FakeClock, FakeSign};
use crate::hands::rig::{in_state, on};
use crate::hands::types_tests::sources;
use crate::hands::watch::stand_in::FakeWatch;
use crate::hands::watch::{Answered, Halt};
use std::sync::atomic::AtomicU32;

fn millis(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// What a test sets and counts on the stand-in computer.
struct World {
    /// The session's clock: it stands still unless a test moves it, so a slow
    /// computer does not make a tick old.
    clock: Arc<FakeClock>,
    /// Looked at as the parts are dropped.
    session: Mutex<Option<Arc<Mutex<Session>>>>,
    off_at_drop: AtomicBool,
    /// Asking the sign for news does not return for this long.
    hangs: Mutex<Duration>,
    watch: Arc<FakeWatch>,
    sign: FakeSign,
    /// What the next start is refused with.
    refused: Mutex<Option<Refusal>>,
    /// What the sign has to tell, given when it is next asked: the answer and
    /// whether a real key gave it.
    press: Mutex<Option<(SignAnswer, bool)>>,
    /// Asking the sign for news fails the thread.
    fails: AtomicBool,
    start_takes: Mutex<Duration>,
    close_takes: Mutex<Duration>,
    close_fails: AtomicBool,
    /// The sign says it is up and never that it has painted.
    hollow: AtomicBool,
    hollow_sign: Hollow,
    starts: AtomicU32,
    dropped: AtomicU32,
    cuts: Arc<AtomicU32>,
}

impl World {
    fn new() -> Arc<Self> {
        Arc::new(World {
            clock: FakeClock::new(),
            session: Mutex::default(),
            off_at_drop: AtomicBool::new(false),
            hangs: Mutex::default(),
            watch: FakeWatch::new(),
            sign: FakeSign::default(),
            refused: Mutex::default(),
            press: Mutex::default(),
            fails: AtomicBool::new(false),
            start_takes: Mutex::default(),
            close_takes: Mutex::default(),
            close_fails: AtomicBool::new(false),
            hollow: AtomicBool::new(false),
            hollow_sign: Hollow::default(),
            starts: AtomicU32::new(0),
            dropped: AtomicU32::new(0),
            cuts: Arc::default(),
        })
    }
    fn ticks(&self) -> u32 {
        self.watch.0.lock().unwrap().ticks
    }
    fn dropped(&self) -> u32 {
        self.dropped.load(SeqCst)
    }
    fn press(&self, answer: SignAnswer, real: bool) {
        *self.press.lock().unwrap() = Some((answer, real));
    }
    /// Paints nothing until a moment has passed, in which the session's clock
    /// moves on by `on_the_clock`.
    fn paints_late(self: &Arc<Self>, on_the_clock: Duration) -> std::thread::JoinHandle<u32> {
        self.sign.not_painted(true);
        let world = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(millis(300));
            world.clock.advance(on_the_clock);
            let ticks = world.ticks();
            world.sign.not_painted(false);
            ticks
        })
    }
}

/// Counts how often it is told to hide.
#[derive(Default)]
struct Hollow(AtomicU32);

impl Sign for Hollow {
    fn show(&self, _: &SignView) -> bool {
        false
    }
    fn hide(&self) {
        self.0.fetch_add(1, SeqCst);
    }
    fn up(&self) -> bool {
        true
    }
}

struct Fake(Arc<World>);
struct FakeParts(Arc<World>);

impl Machine for Fake {
    fn start(&self, _: Arming, _: SharedClock) -> Result<Box<dyn Parts>, Refusal> {
        self.0.starts.fetch_add(1, SeqCst);
        let takes = *self.0.start_takes.lock().unwrap();
        std::thread::sleep(takes);
        match self.0.refused.lock().unwrap().clone() {
            Some(why) => Err(why),
            None => Ok(Box::new(FakeParts(self.0.clone()))),
        }
    }
}

impl Parts for FakeParts {
    fn watch(&self) -> &dyn Watch {
        &*self.0.watch
    }
    fn sign(&self) -> &dyn Sign {
        if self.0.hollow.load(SeqCst) {
            &self.0.hollow_sign
        } else {
            &self.0.sign
        }
    }
    fn news(&self) -> Option<News> {
        assert!(!self.0.fails.load(SeqCst), "the stand-in fails here");
        let hangs = std::mem::take(&mut *self.0.hangs.lock().unwrap());
        std::thread::sleep(hangs);
        let (answer, real) = self.0.press.lock().unwrap().take()?;
        Some(News::Answer(if real {
            // A moment after the sign showed what it answers.
            self.0.clock.advance(millis(1));
            Answered::Real(FakeWatch::real(answer, self.0.clock.now()))
        } else {
            Answered::Unproven(answer)
        }))
    }
    fn cut(&self) -> Cut {
        let cuts = self.0.cuts.clone();
        Box::new(move || {
            cuts.fetch_add(1, SeqCst);
        })
    }
    fn close(self: Box<Self>) -> bool {
        let takes = *self.0.close_takes.lock().unwrap();
        std::thread::sleep(takes);
        !self.0.close_fails.load(SeqCst)
    }
}

impl Drop for FakeParts {
    fn drop(&mut self) {
        if let Some(session) = self.0.session.lock().unwrap().as_ref() {
            let off = match session.try_lock() {
                Ok(held) => matches!(held.state(), State::Off),
                Err(TryLockError::Poisoned(failed)) => matches!(failed.into_inner().state(), State::Off),
                Err(TryLockError::WouldBlock) => false,
            };
            self.0.off_at_drop.store(off, SeqCst);
        }
        self.0.dropped.fetch_add(1, SeqCst);
    }
}

fn hands() -> (Arc<Hands>, Arc<World>) {
    let world = World::new();
    let hands = Arc::new(Hands::with_clock(Box::new(Fake(world.clone())), world.clock.clone()));
    *world.session.lock().unwrap() = Some(hands.session.clone());
    (hands, world)
}

fn within(limit: Duration, mut holds: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !holds() {
        if start.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(millis(10));
    }
    true
}

fn end(hands: &Hands) {
    locked(&hands.session).end(None);
}

#[test]
fn a_start_waits_for_the_paint_without_a_tick() {
    let (hands, world) = hands();
    let painter = world.paints_late(millis(300));
    assert_eq!(hands.try_the_stop(1), Ok(()));
    assert_eq!(painter.join().unwrap(), 0, "no tick before the paint");
    assert!(world.ticks() >= 1);
    assert_eq!(hands.read(), ("waiting", None));
    assert_eq!(world.dropped(), 0);
}

#[test]
fn a_start_given_in_the_first_round_after_a_late_paint_is_taken() {
    let (hands, world) = hands();
    let painter = world.paints_late(millis(700));
    world.press(SignAnswer::Start, true);
    assert_eq!(hands.try_the_stop(1), Ok(()));
    painter.join().unwrap();
    // The quiet time of the hand-back passes once the start is taken. The sign
    // is asked, not `read`, so nothing is checked between that and a tick.
    let says = |status: &str| world.sign.status().as_deref() == Some(status);
    assert!(within(secs(5), || says(GOES_ON)), "{:?}", hands.read());
    {
        // Between two ticks: one that is under way would be dated two seconds back.
        let _no_tick = locked(&hands.session);
        world.clock.advance(secs(2));
    }
    assert!(within(secs(5), || says("On: nothing to control")), "{:?}", world.sign.status());
    assert_eq!(hands.read(), ("on", None));
    // An end from the sign ends the parts too.
    world.press(SignAnswer::End, false);
    assert!(within(secs(2), || world.dropped() == 1));
    assert_eq!(hands.read(), ("off", None));
}

#[test]
fn an_unproven_start_changes_nothing() {
    let (hands, world) = hands();
    assert_eq!(hands.try_the_stop(1), Ok(()));
    world.press(SignAnswer::Start, false);
    assert!(within(secs(1), || world.press.lock().unwrap().is_none()));
    std::thread::sleep(millis(300));
    assert_eq!(hands.read(), ("waiting", None));
}

#[test]
fn a_sign_never_painted_ends_the_start_and_its_parts() {
    let (hands, world) = hands();
    world.sign.not_painted(true);
    // The wait for the paint is real time, not the session's.
    let started = Instant::now();
    assert_eq!(hands.try_the_stop(1), Err(Refusal::NoSign));
    assert!(started.elapsed() >= PAINT_WAITS);
    assert_eq!(world.dropped(), 1);
    assert_eq!(hands.read(), ("off", Some(Refusal::NoSign)));
}

#[test]
fn a_sign_that_is_up_but_never_painted_ends_the_start_too() {
    let (hands, world) = hands();
    world.hollow.store(true, SeqCst);
    assert_eq!(hands.try_the_stop(1), Err(Refusal::NoSign));
    assert_eq!(world.dropped(), 1);
    assert!(world.hollow_sign.0.load(SeqCst) > 0, "it is told to hide");
}

#[test]
fn a_session_left_by_a_thread_that_failed_with_it_is_ended() {
    let (hands, _) = hands();
    let mut r = on();
    std::mem::swap(&mut *locked(&hands.session), &mut r.s);
    let session = hands.session.clone();
    let failed = std::thread::spawn(move || {
        let _held = session.lock().unwrap();
        panic!("the stand-in fails here");
    });
    assert!(failed.join().is_err());
    let held = locked(&hands.session);
    assert_eq!((held.state(), held.notice()), (&State::Off, Some(&Refusal::FellBehind)));
    drop(held);
    assert!(!hands.session.is_poisoned());
}

#[test]
fn the_end_of_the_program_while_the_watch_starts_arms_nothing() {
    let (hands, world) = hands();
    *world.start_takes.lock().unwrap() = millis(600);
    let starting = {
        let hands = hands.clone();
        std::thread::spawn(move || hands.try_the_stop(1))
    };
    assert!(within(secs(1), || world.starts.load(SeqCst) == 1));
    hands.shutdown();
    assert_eq!(starting.join().unwrap(), Err(Refusal::Off));
    assert_eq!((world.dropped(), world.sign.status()), (1, None));
}

#[test]
fn a_refused_start_tells_only_a_session_that_is_off() {
    let mut r = on();
    r.s.refused(Refusal::InUse);
    assert_eq!(r.s.notice(), None);
    r.s.end(None);
    r.s.refused(Refusal::InUse);
    assert_eq!(r.s.notice(), Some(&Refusal::InUse));
}

#[test]
fn a_halt_during_the_wait_gives_its_own_reason_at_once() {
    let (hands, world) = hands();
    world.sign.not_painted(true);
    world.watch.set(|w| w.halt = Some(Halt::Locked));
    let started = Instant::now();
    assert_eq!(hands.try_the_stop(1), Err(Refusal::EndedLocked));
    assert!(started.elapsed() < PAINT_WAITS);
    assert_eq!(world.dropped(), 1);
}

#[test]
fn each_refused_start_says_why_and_leaves_nothing() {
    for why in [
        Refusal::Administrator,
        Refusal::RemoteSession,
        Refusal::InUse,
        Refusal::NoStopKey,
        Refusal::NoSign,
        Refusal::NotSeen,
        Refusal::NoTouchReports,
    ] {
        let (hands, world) = hands();
        *world.refused.lock().unwrap() = Some(why.clone());
        assert_eq!(hands.try_the_stop(1), Err(why.clone()));
        assert_eq!(hands.read(), ("off", Some(why)));
        assert_eq!(world.dropped(), 0);
    }
}

#[test]
fn there_is_one_drive_at_a_time() {
    let (hands, world) = hands();
    let both: Vec<_> = (0..2)
        .map(|_| {
            let hands = hands.clone();
            std::thread::spawn(move || hands.try_the_stop(1))
        })
        .collect();
    let mut both: Vec<_> = both.into_iter().map(|t| t.join().unwrap()).collect();
    both.sort_by_key(Result::is_err);
    assert_eq!(both, [Ok(()), Err(Refusal::AlreadyOn)]);
    assert_eq!(hands.try_the_stop(1), Err(Refusal::AlreadyOn));
    assert_eq!((world.starts.load(SeqCst), world.dropped()), (1, 0));
}

#[test]
fn a_start_waits_a_second_for_the_drive_before_it() {
    let (hands, world) = hands();
    assert_eq!(hands.try_the_stop(1), Ok(()));
    *world.close_takes.lock().unwrap() = millis(400);
    end(&hands);
    assert_eq!(hands.try_the_stop(1), Ok(()));
    assert_eq!(world.dropped(), 1, "the parts before went first");

    *world.close_takes.lock().unwrap() = millis(1800);
    end(&hands);
    std::thread::sleep(millis(200));
    // Reading does not wait for parts that are being ended.
    let asked = Instant::now();
    assert_eq!(hands.read(), ("off", None));
    assert!(asked.elapsed() < millis(200));
    assert_eq!(hands.try_the_stop(1), Err(Refusal::AlreadyOn));
    assert_eq!(world.starts.load(SeqCst), 2);
}

#[test]
fn a_watch_that_did_not_stop_means_no_new_start() {
    let (hands, world) = hands();
    assert_eq!(hands.try_the_stop(1), Ok(()));
    world.close_fails.store(true, SeqCst);
    end(&hands);
    assert!(within(secs(2), || hands.stuck.load(SeqCst)));
    assert_eq!(hands.read(), ("off", Some(Refusal::WatchStuck)));
    assert_eq!(hands.try_the_stop(1), Err(Refusal::WatchStuck));
    assert_eq!(world.starts.load(SeqCst), 1);
}

#[test]
fn the_end_of_the_program_ends_the_session_and_its_parts() {
    let (hands, world) = hands();
    assert_eq!(hands.try_the_stop(1), Ok(()));
    hands.shutdown();
    assert_eq!(world.dropped(), 1, "waited for");
    assert_eq!(world.cuts.load(SeqCst), 0);
    assert_eq!(hands.read(), ("off", None));
    assert_eq!(hands.try_the_stop(1), Err(Refusal::Off));
    assert_eq!(world.starts.load(SeqCst), 1, "nothing is started after it");
}

#[test]
fn the_end_of_the_program_does_not_wait_for_a_thread_that_hangs() {
    let (hands, world) = hands();
    assert_eq!(hands.try_the_stop(1), Ok(()));
    *world.close_takes.lock().unwrap() = secs(6);
    let asked = Instant::now();
    hands.shutdown();
    assert!(asked.elapsed() < secs(4), "{:?}", asked.elapsed());
    assert_eq!(world.cuts.load(SeqCst), 1, "the hooks are taken off from outside");
    assert!(hands.stuck.load(SeqCst));
}

#[test]
fn a_thread_that_hangs_with_the_session_leaves_it_unknown() {
    let (hands, world) = hands();
    assert_eq!(hands.try_the_stop(1), Ok(()));
    *world.hangs.lock().unwrap() = secs(6);
    assert!(within(secs(2), || world.hangs.lock().unwrap().is_zero()));
    // Not known, and no reason yet.
    assert_eq!(hands.read(), ("unknown", None));
    let asked = Instant::now();
    hands.shutdown();
    assert!(asked.elapsed() < secs(5), "{:?}", asked.elapsed());
    assert_eq!(world.cuts.load(SeqCst), 1);
    assert!(hands.stuck.load(SeqCst));
    assert_eq!(hands.read(), ("unknown", Some(Refusal::WatchStuck)));
    // A thread that goes on after all ends the session.
    assert!(within(secs(10), || world.dropped() == 1));
    assert!(world.off_at_drop.load(SeqCst));
    assert_eq!(hands.read(), ("off", Some(Refusal::WatchStuck)));
}

#[test]
fn the_end_of_the_program_during_a_start_ends_it() {
    let (hands, world) = hands();
    world.sign.not_painted(true);
    let starting = {
        let hands = hands.clone();
        std::thread::spawn(move || hands.try_the_stop(1))
    };
    assert!(within(secs(1), || matches!(hands.read().0, "waiting")));
    hands.shutdown();
    assert_eq!(starting.join().unwrap(), Err(Refusal::Off));
    assert_eq!(world.dropped(), 1);
}

#[test]
fn a_thread_that_fails_ends_the_session() {
    let (hands, world) = hands();
    assert_eq!(hands.try_the_stop(1), Ok(()));
    world.fails.store(true, SeqCst);
    assert!(within(secs(2), || world.dropped() == 1));
    assert!(world.off_at_drop.load(SeqCst), "off before its parts go");
    assert_eq!(hands.read(), ("off", Some(Refusal::FellBehind)));
    world.fails.store(false, SeqCst);
    assert_eq!(hands.try_the_stop(1), Ok(()), "and the next one starts");
}

#[test]
fn reading_a_session_with_an_old_tick_does_not_say_on() {
    for (age, expected) in [(500, ("on", None)), (501, ("off", Some(Refusal::FellBehind)))] {
        let (hands, _) = hands();
        let mut r = on();
        std::mem::swap(&mut *locked(&hands.session), &mut r.s);
        r.clock.advance(millis(age));
        assert_eq!(hands.read(), expected, "{age} ms");
    }
    // Armed, the start may still be waiting for the paint.
    for (age, expected) in [(1500, ("waiting", None)), (1501, ("off", Some(Refusal::FellBehind)))] {
        let (hands, _) = hands();
        let mut r = in_state("armed");
        std::mem::swap(&mut *locked(&hands.session), &mut r.s);
        r.clock.advance(millis(age));
        assert_eq!(hands.read(), expected, "armed, {age} ms");
    }
}

#[test]
fn a_computer_is_ruled_out_unless_it_is_known_not_to_be() {
    assert_eq!(ruled_out(Some(false), false), None);
    assert_eq!(ruled_out(Some(false), true), Some(Refusal::RemoteSession));
    for elevated in [Some(true), None] {
        for remote in [false, true] {
            assert_eq!(ruled_out(elevated, remote), Some(Refusal::Administrator), "{elevated:?} {remote}");
        }
    }
}

#[test]
fn a_test_build_has_no_real_machine() {
    let hands = Hands::new(this_machine());
    assert_eq!(hands.try_the_stop(1), Err(Refusal::NotBuiltHere(THIS)));
}

/// How often each product file names `word`.
fn named(word: &str) -> Vec<(String, usize)> {
    let mut found: Vec<_> = sources()
        .into_iter()
        // Neither the tests nor what stands in for the computer in them.
        .filter(|(file, _)| !file.ends_with("_tests.rs") && !["rig.rs", "fake.rs", "samples.rs"].contains(&file.as_str()))
        .map(|(file, text)| (file, text.matches(word).count()))
        .filter(|(_, count)| *count > 0)
        .collect();
    found.sort_unstable();
    found
}

#[test]
fn a_session_is_armed_and_its_machine_started_in_one_place() {
    let here = |n: usize| ("host.rs".to_string(), n);
    // Put together here so this file does not name them itself.
    assert_eq!(named(concat!(".ar", "m(")), [here(1)]);
    assert_eq!(named(concat!(".start(Arm", "ing(())")), [here(1)]);
    // The declaration and the one that is made.
    assert_eq!(named(concat!("Arm", "ing(())")), [here(2)]);
    // Nothing calls it yet; no route does.
    assert_eq!(named(concat!("try_the_", "stop(")), [here(1)]);
    let maker = concat!("for_", "owner(");
    assert_eq!(named(maker), [("win/machine.rs".to_string(), 1), ("win/mod.rs".to_string(), 1)]);
}

/// What the start on Windows calls on, and in which order: no test runs it
/// past its refusals.
#[test]
fn the_windows_machine_refuses_then_claims_then_starts() {
    let machine = include_str!("win/machine.rs");
    let uses: Vec<&str> = machine.lines().filter(|l| l.starts_with("use windows::")).collect();
    assert_eq!(
        uses,
        [
            "use windows::core::{w, PCWSTR};",
            "use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};",
            "use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};",
            "use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, OpenProcessToken};",
            "use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTECONTROL, SM_REMOTESESSION};",
        ]
    );

    // Those five lines are the only mentions: nothing else of Windows is named.
    assert_eq!(machine.matches("windows::").count(), 5);

    let start = machine.split("impl Machine for Windows {").nth(1).expect("the machine");
    let start = start.split("struct Claim").next().unwrap();
    let at = |word: &str| start.find(word).unwrap_or_else(|| panic!("{word} is not in the start"));
    let refusals = at("ruled_out(elevated(), remote_session())");
    let claim = at("Claim::take(CLAIM)");
    let watch = at(concat!("for_", "owner("));
    assert!(refusals < claim && claim < watch, "{refusals}, {claim}, {watch}");

    assert_eq!(machine.matches("CreateMutexW(").count(), 1);
    assert_eq!(machine.matches("mem::forget(claim)").count(), 1);
}

#[test]
fn no_route_starts_reads_or_shows_a_session() {
    let routes = include_str!("mod.rs");
    assert_eq!(routes.matches("host::").count(), 1, "the end of the program only");
    assert!(!routes.contains("SignView"));
    assert!(!include_str!("host.rs").lines().any(|l| l.trim_start().starts_with("pub fn ")));

    // The sign's text, with the card ids in it, is not made to be sent.
    let types = include_str!("types.rs").lines().collect::<Vec<_>>();
    let at = types.iter().position(|l| *l == "pub struct SignView {").unwrap();
    assert_eq!(types[at - 1], "#[derive(Debug, Clone, PartialEq, Eq)]");
    assert!(named("for SignView").is_empty());
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}
