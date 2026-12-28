use super::memory::{Event, What, CLICK_COUNTS_MS, HOT_KEY_COUNTS_MS, TYPED_BY_A_PROGRAM_MS};
use super::stand_in::FakeWatch;
use super::{Answered, Halt, Tracker};
use crate::hands::fake::FakeClock;
use crate::hands::rig::*;
use crate::hands::samples::*;
use crate::hands::state::*;
use crate::hands::types::*;
use crate::hands::types_tests::sources;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

fn millis(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A tracker on a clock that stands still until the test moves it.
fn tracker() -> (Tracker, Arc<FakeClock>) {
    let clock = FakeClock::new();
    (Tracker::new(clock.clone()), clock)
}

fn owner(what: What) -> Event {
    Event { ours: false, injected: false, what }
}
fn program(what: What) -> Event {
    Event { ours: false, injected: true, what }
}
fn tool(what: What) -> Event {
    Event { ours: true, injected: true, what }
}

/// A tracker that took these events in, all at once.
fn after(events: &[Event]) -> (Tracker, Arc<FakeClock>) {
    let (mut t, clock) = tracker();
    for e in events {
        t.take_in(*e);
    }
    (t, clock)
}

#[test]
fn the_owners_keys_buttons_wheel_pointer_and_touch_count_and_tools_own_do_not() {
    let down = What::ButtonDown { x: 1, y: 1 };
    let all = [What::KeyDown, down, What::Wheel, What::Touch];
    for what in all {
        for event in [owner(what), program(what)] {
            let (t, clock) = after(&[event]);
            clock.advance(millis(700));
            assert!(t.memory.owner_input(), "{what:?}");
            assert_eq!(t.memory.quiet_ms(t.ms()), 700, "{what:?}");
        }
        let (t, _) = after(&[tool(what)]);
        assert!(!t.memory.owner_input(), "{what:?}");
        assert_eq!((t.memory.quiet_ms(t.ms()), t.memory.ours_seen()), (u64::MAX, 1), "{what:?}");
    }
    for up in [What::KeyUp, What::ButtonUp { x: 1, y: 1 }] {
        assert!(!after(&[owner(up)]).0.memory.owner_input(), "{up:?}");
    }

    // What is told further as the owner's: never TOOL's own.
    let mut t = tracker().0;
    assert!(t.take_in(owner(What::KeyDown)));
    assert!(!t.take_in(tool(What::KeyDown)));
    assert!(!t.take_in(owner(What::KeyUp)));

    // The pointer may rest unevenly: 3 pixels in all do not count, 4 do. The
    // first event only says where it is.
    let at = |x| owner(What::Move { x, y: 5 });
    let (mut t, _) = after(&[at(10), at(9), at(8), at(7)]);
    assert!(!t.memory.owner_input());
    assert!(t.take_in(at(6)));
    assert!(t.memory.owner_input());
    t.memory.clear();
    assert!(!t.memory.owner_input());
    t.take_in(at(5));
    assert!(!t.memory.owner_input(), "the distance starts again");

    // Where TOOL moved the pointer to is where the next move is measured from.
    let sent = tool(What::Move { x: 500, y: 5 });
    let (mut t, _) = after(&[at(10), sent, at(502)]);
    assert!(!t.memory.owner_input());
    t.take_in(at(504));
    assert!(t.memory.owner_input());
}

fn key_proves(t: &mut Tracker) -> bool {
    matches!(t.by_key(SignAnswer::Continue), Answered::Real(_))
}

#[test]
fn a_hot_key_proves_only_what_a_keyboard_just_pressed() {
    let real = owner(What::KeyDown);
    let typed = program(What::KeyDown);
    assert!(!key_proves(&mut tracker().0));
    assert!(!key_proves(&mut after(&[typed]).0));
    assert!(!key_proves(&mut after(&[real, typed]).0));
    assert!(!key_proves(&mut after(&[real, owner(What::Touch)]).0));

    // One key-down proves one answer; the next one proves the next.
    let mut t = after(&[real]).0;
    assert!(key_proves(&mut t));
    assert!(!key_proves(&mut t), "used up");
    t.take_in(owner(What::KeyUp));
    t.take_in(real);
    assert!(key_proves(&mut t));

    for (wait, ok) in [(HOT_KEY_COUNTS_MS - 1, true), (HOT_KEY_COUNTS_MS, false)] {
        let (mut t, clock) = after(&[real]);
        clock.advance(millis(wait));
        assert_eq!(key_proves(&mut t), ok, "an old key proves nothing, {wait} ms");
    }

    // A real key shortly after a program typed does not count either.
    for (wait, ok) in [(TYPED_BY_A_PROGRAM_MS - 1, false), (TYPED_BY_A_PROGRAM_MS, true)] {
        let (mut t, clock) = after(&[typed]);
        clock.advance(millis(wait));
        t.take_in(real);
        assert_eq!(key_proves(&mut t), ok, "{wait} ms");
    }
}

#[test]
fn a_key_tool_typed_itself_proves_nothing() {
    let (mut t, clock) = after(&[owner(What::KeyDown)]);
    t.take_in(tool(What::KeyDown));
    assert!(!key_proves(&mut t));
    clock.advance(millis(10));
    t.take_in(owner(What::KeyDown));
    assert!(!key_proves(&mut t), "it was typed by a program too short ago");
}

#[test]
fn a_click_proves_only_a_real_press_and_release_inside_the_area_and_never_a_start() {
    let area = Rect { x: 10, y: 20, width: 30, height: 10 };
    let id = Uuid::new_v4();
    let down = |x, y| owner(What::ButtonDown { x, y });
    let up = |x, y| owner(What::ButtonUp { x, y });
    let proves = |t: &mut Tracker, answer| matches!(t.by_click(answer, area), Answered::Real(_));
    for answer in [SignAnswer::Yes(id), SignAnswer::No(id), SignAnswer::Continue] {
        for (wait, ok) in [(0, true), (CLICK_COUNTS_MS - 1, true), (CLICK_COUNTS_MS, false)] {
            let (mut t, clock) = after(&[down(10, 20), up(39, 29)]);
            clock.advance(millis(wait));
            assert_eq!(proves(&mut t, answer), ok, "{answer:?} {wait} ms");
            assert!(!proves(&mut t, answer), "used up, {answer:?}");
        }

        for (x, y) in [(9, 20), (40, 20), (10, 19), (10, 30)] {
            let (inside_end, outside_end) = ([down(x, y), up(15, 25)], [down(15, 25), up(x, y)]);
            assert!(!proves(&mut after(&inside_end).0, answer), "a drag that ends inside, {x} {y}");
            assert!(!proves(&mut after(&outside_end).0, answer), "a drag that ends outside, {x} {y}");
        }
        let inside = What::ButtonDown { x: 15, y: 25 };
        let lifted = What::ButtonUp { x: 15, y: 25 };
        for events in [
            vec![],
            vec![down(15, 25)],
            vec![up(15, 25)],
            vec![program(inside), up(15, 25)],
            vec![down(15, 25), program(lifted)],
            vec![program(inside), program(lifted)],
            vec![down(15, 25), tool(lifted)],
            vec![down(15, 25), up(15, 25), tool(inside)],
            vec![down(15, 25), up(15, 25), owner(What::Touch)],
        ] {
            assert!(!proves(&mut after(&events).0, answer), "{events:?}");
        }
    }
    assert!(!proves(&mut after(&[down(15, 25), up(15, 25)]).0, SignAnswer::Start));
}

#[test]
fn a_proof_is_for_its_own_answer_and_counts_for_one_second() {
    for (late, ok) in [(999, true), (1000, false)] {
        let mut r = rig();
        r.s.arm(vec![notepad()], Limits::default()).unwrap();
        r.draw();
        r.clock.advance(millis(1));
        let proof = FakeWatch::real(SignAnswer::Start, r.s.now());
        r.kept_up(millis(late));
        let answered = r.answered(Answered::Real(proof));
        let expected = if ok { Ok(()) } else { Err(Refusal::NeedsRealHand) };
        assert_eq!(answered, expected, "{late} ms");
    }

    // An old proof of a no still refuses the card, and hands nothing back.
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    let proof = FakeWatch::real(SignAnswer::No(id), r.s.now());
    r.clock.advance(secs(2));
    assert_eq!(r.answered(Answered::Real(proof)), Ok(()));
    assert_eq!(r.held(), Why::OwnerPause);
}

#[test]
fn a_proof_given_before_the_last_hold_or_pause_counts_for_nothing() {
    // A pause in On, in the hand-back, with a card open and with nothing
    // waiting.
    for state in ["on", "hand-back", "card", "paused"] {
        let mut r = in_state(state);
        r.tick();
        let proof = FakeWatch::real(SignAnswer::Continue, r.s.now());
        r.clock.advance(millis(10));
        r.s.pause();
        assert_eq!(r.answered(Answered::Real(proof)), Err(Refusal::NeedsRealHand), "{state}");
        assert_eq!(r.held(), Why::OwnerPause, "{state}");
        r.sign(SignAnswer::Continue).unwrap();
    }

    // A yes given before the card it names was asked.
    let mut r = on();
    let early = r.s.now();
    r.clock.advance(millis(10));
    let id = r.card(vec![r.press("Save")]).unwrap();
    let proof = FakeWatch::real(SignAnswer::Yes(id), early);
    assert_eq!(r.answered(Answered::Real(proof)), Err(Refusal::NeedsRealHand));
}

#[test]
fn only_what_the_sign_has_shown_can_be_answered() {
    // A yes to a card that is made but not drawn yet.
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    let early = FakeWatch::real(SignAnswer::Yes(id), r.s.now());
    assert_eq!(r.answered(Answered::Real(early)), Err(Refusal::NeedsRealHand));
    r.clock.advance(millis(1));
    let proof = FakeWatch::real(SignAnswer::Yes(id), r.s.now());
    assert_eq!(r.answered(Answered::Real(proof)), Ok(()), "that answer drew the card");

    // Nothing has been shown at all: there is no sign to answer on.
    let mut r = rig();
    r.s.arm(vec![notepad()], Limits::default()).unwrap();
    let proof = FakeWatch::real(SignAnswer::Start, r.s.now());
    assert_eq!(r.answered(Answered::Real(proof)), Err(Refusal::NoSign));

    // A start proven before the session was armed.
    let mut r = rig();
    let early = FakeWatch::real(SignAnswer::Start, r.s.now());
    r.clock.advance(millis(10));
    r.s.arm(vec![notepad()], Limits::default()).unwrap();
    r.tick();
    assert_eq!(r.answered(Answered::Real(early)), Err(Refusal::NeedsRealHand));

    // A proof with a time ahead of the session's clock.
    let ahead = FakeWatch::real(SignAnswer::Start, r.s.now() + millis(1));
    assert_eq!(r.answered(Answered::Real(ahead)), Err(Refusal::NeedsRealHand));
    assert!(matches!(r.s.state(), State::Armed { .. }));
}

#[test]
fn a_card_not_painted_yet_takes_no_yes() {
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    r.sign.not_painted(true);
    let early = FakeWatch::real(SignAnswer::Yes(id), r.s.now());
    let again = FakeWatch::real(SignAnswer::Yes(id), r.s.now());
    assert_eq!(r.answered(Answered::Real(early)), Err(Refusal::NeedsRealHand));
    assert!(matches!(r.s.state(), State::Held { .. }));
    r.clock.advance(millis(10));
    r.sign.not_painted(false);
    r.tick();
    assert_eq!(r.answered(Answered::Real(again)), Err(Refusal::NeedsRealHand), "given before it was painted");
    r.clock.advance(millis(1));
    let proof = FakeWatch::real(SignAnswer::Yes(id), r.s.now());
    assert_eq!(r.answered(Answered::Real(proof)), Ok(()));
}

#[test]
fn drawing_the_same_thing_again_keeps_a_proof() {
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    r.tick();
    r.clock.advance(millis(1));
    let proof = FakeWatch::real(SignAnswer::Yes(id), r.s.now());
    r.clock.advance(millis(100));
    r.tick();
    assert_eq!(r.answered(Answered::Real(proof)), Ok(()));
}

/// A click on the card's Yes, made at this moment.
fn click(t: &mut Tracker) {
    t.take_in(owner(What::ButtonDown { x: 1, y: 1 }));
    t.take_in(owner(What::ButtonUp { x: 1, y: 1 }));
}

const ON_YES: Rect = Rect { x: 0, y: 0, width: 10, height: 10 };

#[test]
fn a_key_or_click_older_than_the_question_answers_nothing() {
    for by_click in [false, true] {
        let mut r = on();
        let mut t = Tracker::new(r.clock.clone());
        let press = |t: &mut Tracker| {
            if by_click {
                click(t);
            } else {
                t.take_in(owner(What::KeyUp));
                t.take_in(owner(What::KeyDown));
            }
        };
        let answer = |t: &mut Tracker, id| {
            if by_click {
                t.by_click(SignAnswer::Yes(id), ON_YES)
            } else {
                t.by_key(SignAnswer::Yes(id))
            }
        };

        // Pressed, then asked: the proof is as old as the press.
        r.clock.advance(millis(5));
        press(&mut t);
        r.clock.advance(millis(100));
        let id = r.card(vec![r.press("Save")]).unwrap();
        r.draw();
        r.clock.advance(millis(100));
        let proven = answer(&mut t, id);
        assert!(matches!(proven, Answered::Real(_)), "{by_click}");
        assert_eq!(r.answered(proven), Err(Refusal::NeedsRealHand), "{by_click}");

        // Pressed at the moment the question is shown: not after it.
        r.s.pause();
        r.draw();
        r.sign(SignAnswer::Continue).unwrap();
        r.go();
        r.look();
        let id = r.card(vec![r.press("Save")]).unwrap();
        r.draw();
        press(&mut t);
        let proven = answer(&mut t, id);
        assert_eq!(r.answered(proven), Err(Refusal::NeedsRealHand), "the same moment, {by_click}");

        r.clock.advance(millis(1));
        press(&mut t);
        let proven = answer(&mut t, id);
        assert_eq!(r.answered(proven), Ok(()), "after it, {by_click}");
    }
}

#[test]
fn a_button_down_before_the_question_and_up_after_it_answers_nothing() {
    let mut r = on();
    let mut t = Tracker::new(r.clock.clone());
    r.clock.advance(millis(5));
    t.take_in(owner(What::ButtonDown { x: 1, y: 1 }));
    r.clock.advance(millis(100));
    let id = r.card(vec![r.press("Save")]).unwrap();
    r.draw();
    r.clock.advance(millis(100));
    t.take_in(owner(What::ButtonUp { x: 1, y: 1 }));
    let proven = t.by_click(SignAnswer::Yes(id), ON_YES);
    assert!(matches!(proven, Answered::Real(_)));
    assert_eq!(r.answered(proven), Err(Refusal::NeedsRealHand));
}

#[test]
fn a_key_held_from_one_question_to_the_next_answers_nothing() {
    let down = owner(What::KeyDown);
    // Answered, or a new text shown, while the key is down.
    for shown_anew in [false, true] {
        let (mut t, clock) = after(&[down, down, down]);
        if shown_anew {
            t.new_text();
        } else {
            assert!(key_proves(&mut t));
        }
        clock.advance(millis(40));
        t.take_in(down);
        assert!(!key_proves(&mut t), "it repeats, {shown_anew}");
        // A program letting go counts for nothing.
        t.take_in(program(What::KeyUp));
        t.take_in(down);
        assert!(!key_proves(&mut t), "{shown_anew}");
        t.take_in(owner(What::KeyUp));
        t.take_in(down);
        assert!(key_proves(&mut t), "a new press, {shown_anew}");
    }
    // With nothing held, the next press counts at once.
    let (mut t, _) = after(&[down, owner(What::KeyUp)]);
    t.new_text();
    assert!(!key_proves(&mut t), "pressed before the text");
    t.take_in(down);
    assert!(key_proves(&mut t));
}

#[test]
fn a_key_or_click_that_answered_nothing_is_used_up() {
    // A click beside the button.
    let beside = Rect { x: 50, y: 50, width: 10, height: 10 };
    let id = Uuid::new_v4();
    let mut t = tracker().0;
    click(&mut t);
    assert!(matches!(t.by_click(SignAnswer::Yes(id), beside), Answered::Unproven(_)));
    assert!(matches!(t.by_click(SignAnswer::Yes(id), ON_YES), Answered::Unproven(_)));
    // A click before a new text.
    click(&mut t);
    t.new_text();
    assert!(matches!(t.by_click(SignAnswer::Yes(id), ON_YES), Answered::Unproven(_)));

    // A key that came too soon after a program typed: still unproven later.
    let (mut t, clock) = after(&[program(What::KeyDown)]);
    clock.advance(millis(TYPED_BY_A_PROGRAM_MS - 100));
    t.take_in(owner(What::KeyDown));
    assert!(!key_proves(&mut t));
    clock.advance(millis(200));
    assert!(!key_proves(&mut t), "used up");
}

#[test]
fn a_new_session_has_shown_nothing() {
    let mut r = on();
    r.s.end(None);
    r.s.arm(vec![notepad()], Limits::default()).unwrap();
    assert!(r.sign.shown().is_some(), "the old sign is still up");
    let proof = FakeWatch::real(SignAnswer::Start, r.s.now());
    assert_eq!(r.answered(Answered::Real(proof)), Err(Refusal::NeedsRealHand));
}

#[test]
fn a_stop_or_a_lock_is_the_reason_whatever_else_is_wrong() {
    let both = |state: &str| {
        let r = in_state(state);
        r.watch.set(|w| w.halt = Some(Halt::Locked));
        r.watch.owner_touches();
        r.watch.set(|w| w.alive = false);
        r.watch.set(|w| w.stop_key = None);
        r.clock.advance(secs(15 * 60));
        r
    };
    let locked = |r: &Rig| (*r.s.state() == State::Off, r.s.notice().cloned());
    let expected = (true, Some(Refusal::EndedLocked));

    let mut r = both("on");
    r.tick();
    assert_eq!(locked(&r), expected, "at the tick");

    let mut r = both("on");
    assert_eq!(r.clear(&Step::Front { window: 1 }), Err(Refusal::Off));
    assert_eq!(locked(&r), expected, "at the gate");

    let mut r = both("paused");
    assert_eq!(r.sign(SignAnswer::Continue), Err(Refusal::Off));
    assert_eq!(locked(&r), expected, "at an answer");
}

#[test]
fn without_a_stop_key_nothing_starts_and_a_session_ends() {
    let mut r = rig();
    r.s.arm(vec![notepad()], Limits::default()).unwrap();
    r.watch.set(|w| w.stop_key = None);
    assert_eq!(r.sign(SignAnswer::Start), Err(Refusal::NoStopKey));
    assert_eq!(*r.s.state(), State::Off);

    for state in ["armed", "on", "card", "free", "hand-back", "paused"] {
        let mut r = in_state(state);
        r.watch.set(|w| w.stop_key = None);
        r.tick();
        assert_eq!(*r.s.state(), State::Off, "{state}");
        assert_eq!(r.s.notice(), Some(&Refusal::NoStopKey), "{state}");
    }
}

#[test]
fn without_its_sign_a_session_ends() {
    for state in ["armed", "on", "card", "free", "hand-back", "paused"] {
        let mut r = in_state(state);
        r.sign.lose();
        r.tick();
        assert_eq!(*r.s.state(), State::Off, "{state}");
        assert_eq!(r.s.notice(), Some(&Refusal::NoSign), "{state}");
    }

    let mut r = rig();
    r.s.arm(vec![notepad()], Limits::default()).unwrap();
    r.sign.lose();
    assert_eq!(r.sign(SignAnswer::Start), Err(Refusal::NoSign));

    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    r.sign.lose();
    assert_eq!(r.sign(SignAnswer::Yes(id)), Err(Refusal::NoSign));

    let mut r = in_state("paused");
    r.sign.lose();
    assert_eq!(r.sign(SignAnswer::Continue), Err(Refusal::NoSign));
    assert_eq!(*r.s.state(), State::Off);

    // A no is taken without the sign.
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    r.sign.lose();
    assert_eq!(r.sign_without_hand(SignAnswer::No(id)), Ok(()));
}

#[test]
fn the_session_draws_its_sign_after_each_tick_and_answer() {
    let mut r = on();
    assert_eq!(r.sign.status().as_deref(), Some("TOOL is controlling Notepad"));
    r.s.pause();
    r.tick();
    assert_eq!(r.sign.status().as_deref(), Some("Paused"));
    r.sign(SignAnswer::Continue).unwrap();
    assert_eq!(r.sign.status().as_deref(), Some(GOES_ON));
    r.sign(SignAnswer::End).unwrap();
    assert_eq!(r.sign.status(), None);
}

#[test]
fn an_end_says_why() {
    let reasons = [
        (Halt::StopKey, Refusal::EndedByStopKey),
        (Halt::Locked, Refusal::EndedLocked),
        (Halt::Slept, Refusal::EndedSlept),
        (Halt::Switched, Refusal::EndedSwitched),
        (Halt::KeysTaken, Refusal::AnswerKeys),
        (Halt::NotTicked, Refusal::FellBehind),
    ];
    for (halt, reason) in reasons {
        for state in ["armed", "on", "card", "hand-back", "paused"] {
            let mut r = in_state(state);
            r.watch.set(|w| w.halt = Some(halt));
            r.tick();
            assert_eq!(*r.s.state(), State::Off, "{state} {halt:?}");
            assert_eq!(r.s.notice(), Some(&reason), "{state} {halt:?}");
        }
        let mut r = in_state("paused");
        r.watch.set(|w| w.halt = Some(halt));
        assert_eq!(r.sign(SignAnswer::Continue), Err(Refusal::Off), "{halt:?}");
        assert_eq!(r.s.notice(), Some(&reason), "{halt:?}");
    }
}

#[test]
fn a_session_with_no_program_says_it_controls_nothing() {
    let mut r = rig();
    r.s.arm(vec![], Limits::default()).unwrap();
    assert!(r.s.view().unwrap().status.starts_with("TOOL will control nothing. 15 minutes."));
    r.sign(SignAnswer::Start).unwrap();
    r.go();
    assert_eq!(r.s.view().unwrap().status, "On: nothing to control");
}

#[test]
fn a_look_that_ended_the_session_keeps_its_reason() {
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    r.sign(SignAnswer::Yes(id)).unwrap();
    // The time runs out between the tick's own check and the look after it.
    let clock = r.clock.clone();
    r.desk.change(|w| w.at_front = Some(Box::new(move || clock.advance(secs(15 * 60)))));
    r.go();
    assert_eq!(*r.s.state(), State::Off);
    assert_eq!(r.s.notice(), Some(&Refusal::TimeUp));
}

/// What makes a proof, and where the product code may name it: how often in
/// each file.
#[test]
fn a_proof_is_made_only_inside_the_watch() {
    // Put together here so this file does not name them itself.
    let places: [(&str, &[(&str, usize)]); 8] = [
        // The definition in the session and the one call, where the sign is
        // drawn.
        (concat!("sign_", "shows("), &[("session.rs", 1), ("sign.rs", 1)]),
        // In the hooks: the way in from the sign's window, and its call of the
        // watch's own.
        (concat!("by_", "key("), &[("watch.rs", 1), ("win/hooks.rs", 2), ("win/sign_answers.rs", 1)]),
        (concat!("by_", "click("), &[("watch.rs", 1), ("win/hooks.rs", 2), ("win/sign_answers.rs", 1)]),
        // What the sign's window calls at the first paint of a new text.
        (concat!("new_", "text("), &[("watch.rs", 1), ("win/hooks.rs", 2), ("win/sign.rs", 1)]),
        (concat!("take_", "in("), &[("watch.rs", 2), ("watch_state.rs", 1), ("win/hooks.rs", 1)]),
        (concat!("Tracker::", "new("), &[("win/hooks.rs", 1)]),
        (concat!("Memory::", "default("), &[("watch.rs", 1)]),
        (concat!("RealInput::", "new("), &[("watch.rs", 3)]),
    ];
    let files = sources();
    for (word, expected) in places {
        let mut found: Vec<(&str, usize)> = files
            .iter()
            .filter(|(file, _)| !file.ends_with("_tests.rs"))
            .map(|(file, text)| (file.as_str(), text.matches(word).count()))
            .filter(|(_, count)| *count > 0)
            .collect();
        found.sort_unstable();
        assert_eq!(found, expected, "{word}");
    }
    let watch = include_str!("watch.rs");
    let private = ["mod memory;", "struct Tracker {", "    fn new(clock: SharedClock) -> Self {"];
    let makers = ["    fn by_key(&mut self, answer: SignAnswer) -> Answered {", "    fn by_click("];
    for start in private.into_iter().chain(makers) {
        assert!(watch.lines().any(|l| l.starts_with(start)), "not private: {start}");
    }
}

#[test]
fn the_windows_watch_reads_no_key_and_no_text() {
    // Put together here so this file does not name them itself.
    let words = [
        concat!("vk", "Code"),
        concat!("scan", "Code"),
        concat!("mouse", "Data"),
        concat!("GetWindow", "Text"),
        concat!("{:", "?}"),
        concat!("De", "bug"),
        concat!(".ti", "me"),
        concat!("RID_", "INPUT"),
    ];
    let files = sources();
    let product = files.iter().filter(|(file, _)| file.starts_with("win/") && !file.ends_with("_tests.rs"));
    let mut read = 0;
    for (file, text) in product {
        read += 1;
        for word in words {
            assert!(!text.contains(word), "{file} names {word}");
        }
    }
    assert_eq!(read, 6, "the files of the Windows watch");

    // The hooks keep to the memory's list too: no log and no text.
    let hooks = &files.iter().find(|(file, _)| file == "win/hooks.rs").unwrap().1;
    for word in not_in_the_memory() {
        assert!(!hooks.contains(word), "win/hooks.rs names {word}");
    }
}

/// The Windows watch has one way to start, its calls are made in one place and
/// only the screen tests send input.
#[test]
fn the_windows_watch_is_started_and_set_up_in_one_place() {
    let files = sources();
    let text_of = |name: &str| &files.iter().find(|(file, _)| file == name).unwrap().1;
    let product = || files.iter().filter(|(file, _)| !file.ends_with("_tests.rs"));

    for (word, expected) in [
        (concat!("Self::", "start("), &[("win/mod.rs", 2)][..]),
        (concat!("thread::", "run("), &[("win/mod.rs", 1)]),
        (concat!("SetWindowsHook", "ExW("), &[("win/thread.rs", 2)]),
        (concat!("RegisterHot", "Key("), &[("win/sign_answers.rs", 1), ("win/thread.rs", 1)]),
        (concat!("RegisterRawInput", "Devices("), &[("win/sign_answers.rs", 1)]),
        (concat!("shown::touch_", "watched(sign.digitizers)?;"), &[("win/sign.rs", 1)]),
        (concat!("CreateWindow", "ExW("), &[("win/sign.rs", 1)]),
        (concat!("Sign::", "make("), &[("win/thread.rs", 1)]),
        (concat!("SetWinEvent", "Hook("), &[("win/sign.rs", 1)]),
    ] {
        let mut found = product()
            .map(|(name, text)| (name.as_str(), text.matches(word).count()))
            .filter(|(_, count)| *count > 0)
            .collect::<Vec<_>>();
        found.sort_unstable();
        assert_eq!(found, expected, "{word}");
    }

    // What stands in for a real key is in a test build alone.
    for (file, start) in [("win/sign.rs", concat!("WM_", "APP =>")), ("win/hooks.rs", concat!("fn a_key_from_", "a_keyboard("))]
    {
        let lines = text_of(file).lines().collect::<Vec<_>>();
        let at = lines.iter().position(|l| l.contains(start)).unwrap();
        assert_eq!(lines[at - 1].trim(), "#[cfg(test)]", "{start}");
    }

    // The two starts: the screen tests' maker, which a test build alone has,
    // and the one that asks for an `Arming`.
    let lines = text_of("win/mod.rs").lines().collect::<Vec<_>>();
    let at: Vec<usize> = (0..lines.len()).filter(|i| lines[*i].contains(concat!("Self::", "start("))).collect();
    assert!(lines[at[0] - 1].starts_with("    fn for_ci(_: &ci_tests::CiRunner,"), "{}", lines[at[0] - 1]);
    assert_eq!(lines[at[0] - 2], "    #[cfg(test)]");
    assert!(lines[at[1] - 1].starts_with(concat!("    fn for_", "owner(_: Arming,")), "{}", lines[at[1] - 1]);

    for (file, text) in &files {
        assert!(!text.contains(concat!("SendInput", "(")) || file == "win/ci_tests.rs", "{file} sends input");
        assert!(!text.contains(concat!("PostThread", "Message")), "{file} posts to a thread by its number");
    }
}

/// Each screen test is left alone by an ordinary run, asks first where it is,
/// and CI runs it and looks for its line.
#[test]
fn every_screen_test_is_ignored_and_asks_for_the_runner_first() {
    let ci = include_str!("../../../.github/workflows/ci.yml");
    let mut tests = 0;
    for (module, text) in [("", include_str!("win/ci_tests.rs")), ("sign_tests::", include_str!("win/ci_sign_tests.rs"))]
    {
        let lines = text.lines().collect::<Vec<_>>();
        for (at, line) in lines.iter().enumerate() {
            if *line != "#[test]" {
                continue;
            }
            tests += 1;
            assert!(lines[at + 1].starts_with("#[ignore"), "{}", lines[at + 2]);
            let name = lines[at + 2].strip_prefix("fn ").and_then(|l| l.split('(').next()).unwrap();
            assert_eq!(lines[at + 3], "    let runner = ci_runner();", "{name}");
            assert!(ci.contains(&format!("\"$t::{module}{name}\"")), "CI does not run {name}");
        }
    }
    assert_eq!((tests, ci.matches("grep -qF 'HANDS_").count()), (14, 14));
}

/// The screen tests run in one place only: CI's own step on Windows.
#[test]
fn the_screen_tests_are_asked_for_in_one_place_only() {
    let watch = include_str!("watch.rs").lines().collect::<Vec<_>>();
    let gate = "#[cfg(all(windows, any(not(test), feature = \"hands-ci-screen-tests\")))]";
    let at = watch.iter().position(|l| *l == "mod win;").unwrap();
    assert_eq!((watch[at - 2], watch[at - 1]), (gate, "#[path = \"win/mod.rs\"]"));

    let feature = concat!("hands-ci-", "screen-tests");
    let manifest = include_str!("../../Cargo.toml");
    let named = manifest.lines().filter(|l| l.contains(feature)).collect::<Vec<_>>();
    assert!(named.len() == 1 && named[0].starts_with(feature), "in no other list: {named:?}");
    let ci = include_str!("../../../.github/workflows/ci.yml");
    assert_eq!(ci.matches(feature).count(), 1);
    assert!(ci.contains("if: ${{ matrix.os == 'windows-latest' && !cancelled()"));
}

/// The product code of the watch's memory.
const MEMORY: &str = include_str!("watch_state.rs");

/// What the memory and the hooks do not name: keys, logging and text.
fn not_in_the_memory() -> [&'static str; 11] {
    // Put together here so this file does not name them itself.
    [
        concat!("vk", "Code"),
        concat!("scan", "Code"),
        concat!("tra", "cing"),
        concat!("print", "ln"),
        concat!("dbg", "!"),
        concat!("format", "!"),
        concat!("record_", "audit"),
        concat!("Fi", "le"),
        concat!("Str", "ing"),
        concat!("Ve", "c<"),
        concat!("&st", "r"),
    ]
}

#[test]
fn the_memory_has_no_place_for_a_key_or_any_text() {
    for word in not_in_the_memory() {
        assert!(!MEMORY.contains(word), "{word}");
    }
    let fields = MEMORY
        .split_once("pub struct Memory {")
        .and_then(|(_, rest)| rest.split_once('}'))
        .map(|(body, _)| body.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("//")))
        .unwrap();
    let expected = [
        "owner_input: bool,",
        "touched: bool,",
        "touched_ms: u64,",
        "typed_by_program: bool,",
        "typed_by_program_ms: u64,",
        "last_key_real: bool,",
        "last_key_ms: u64,",
        "down: bool,",
        "held: bool,",
        "ours_seen: u64,",
        "pressed: bool,",
        "press_x: i32,",
        "press_y: i32,",
        "press_ms: u64,",
        "released: bool,",
        "release_x: i32,",
        "release_y: i32,",
        "release_ms: u64,",
        "moved: u32,",
        "pointed: bool,",
        "last_x: i32,",
        "last_y: i32,",
    ];
    assert_eq!(fields.collect::<Vec<_>>(), expected);
}
