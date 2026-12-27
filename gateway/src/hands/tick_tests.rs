//! The ticks: what an old last tick ends, what still works then, and what each
//! tick tells the watch.

use super::rig::*;
use super::samples::*;
use super::state::*;
use super::types::*;
use super::types_tests::sources;
use super::watch::Halt;
use std::time::Duration;

fn millis(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The session went on, or it ended and says that it fell behind.
fn ended(r: &Rig, kept: bool) {
    assert_eq!(*r.s.state() == State::Off, !kept);
    assert_eq!(r.s.notice() == Some(&Refusal::FellBehind), !kept);
}

fn result(kept: bool) -> Result<(), Refusal> {
    if kept {
        Ok(())
    } else {
        Err(Refusal::FellBehind)
    }
}

#[test]
fn a_last_tick_older_than_half_a_second_ends_the_session_at_the_gate_a_look_and_an_ask() {
    for (age, kept) in [(500, true), (501, false)] {
        let mut r = on();
        r.clock.advance(millis(age));
        assert_eq!(r.clear(&Step::Front { window: 1 }), result(kept), "gate, {age} ms");
        ended(&r, kept);
        assert_eq!(r.desk.acts().is_empty(), !kept, "{age} ms");

        let mut r = on();
        r.clock.advance(millis(age));
        assert_eq!(r.s.look(&r.desk, Asker::Owner), result(kept), "look, {age} ms");
        ended(&r, kept);

        let mut r = on();
        let save = r.press("Save");
        r.clock.advance(millis(age));
        assert_eq!(r.card(vec![save]).map(drop), result(kept), "ask, {age} ms");
        ended(&r, kept);
    }
}

#[test]
fn the_time_of_arming_counts_until_the_first_tick() {
    for (age, kept) in [(500, true), (501, false)] {
        let mut r = rig();
        r.clock.advance(secs(10));
        r.s.arm(vec![notepad()], Limits::default()).unwrap();
        r.draw();
        // The answer is given one millisecond after the sign is drawn.
        r.clock.advance(millis(age - 1));
        assert_eq!(r.sign(SignAnswer::Start), result(kept), "{age} ms");
        ended(&r, kept);
    }
}

#[test]
fn a_stop_or_a_lock_is_told_before_falling_behind() {
    for halt in [Halt::StopKey, Halt::Locked] {
        let mut r = on();
        r.watch.set(|w| w.halt = Some(halt));
        r.clock.advance(secs(10));
        assert_eq!(r.clear(&Step::Front { window: 1 }), Err(Refusal::Off), "{halt:?}");
        assert_eq!(r.s.notice(), halt.ending().as_ref(), "at the gate");

        let mut r = on();
        r.s.pause();
        r.watch.set(|w| w.halt = Some(halt));
        r.clock.advance(secs(10));
        assert_eq!(r.sign(SignAnswer::Continue), Err(Refusal::Off), "{halt:?}");
        assert_eq!(r.s.notice(), halt.ending().as_ref(), "at an answer");
    }
}

#[test]
fn time_up_is_told_before_falling_behind() {
    let late = || {
        let r = on();
        let save = r.press("Save");
        r.clock.advance(secs(15 * 60));
        (r, save)
    };
    let (mut r, _) = late();
    assert_eq!(r.clear(&Step::Front { window: 1 }), Err(Refusal::TimeUp), "gate");
    let (mut r, _) = late();
    assert_eq!(r.s.look(&r.desk, Asker::Owner), Err(Refusal::TimeUp), "look");
    let (mut r, save) = late();
    assert_eq!(r.card(vec![save]), Err(Refusal::TimeUp), "ask");
    let (mut r, _) = late();
    r.s.pause();
    assert_eq!(r.sign(SignAnswer::Continue), Err(Refusal::TimeUp), "answer");
}

#[test]
fn only_a_tick_of_the_session_tells_a_watch() {
    // Put together here so this file does not name it itself.
    let word = concat!("watch.", "ticked()");
    let found: Vec<(String, usize)> = sources()
        .into_iter()
        .filter(|(file, _)| !file.ends_with("_tests.rs"))
        .map(|(file, text)| (file, text.matches(word).count()))
        .filter(|(_, count)| *count > 0)
        .collect();
    assert_eq!(found, [("session.rs".to_string(), 1)]);
}

#[test]
fn start_yes_and_continue_need_a_recent_tick() {
    for (age, kept) in [(500, true), (501, false)] {
        let mut start = rig();
        start.s.arm(vec![notepad()], Limits::default()).unwrap();
        let mut again = on();
        again.s.pause();
        let mut yes = on();
        let id = yes.card(vec![yes.press("Save")]).unwrap();
        yes.s.card_read(id);
        let cases = [(start, SignAnswer::Start), (again, SignAnswer::Continue), (yes, SignAnswer::Yes(id))];
        for (mut r, answer) in cases {
            r.tick();
            // The answer is given one millisecond after the sign is drawn.
            r.clock.advance(millis(age - 1));
            assert_eq!(r.sign(answer), result(kept), "{answer:?}, {age} ms");
            ended(&r, kept);
        }
    }
}

#[test]
fn end_no_and_pause_work_however_old_the_last_tick_is() {
    let mut r = on();
    r.clock.advance(secs(10));
    r.s.pause();
    assert_eq!(r.held(), Why::OwnerPause);
    assert_eq!(r.sign(SignAnswer::End), Ok(()));
    assert_eq!((r.s.state(), r.s.notice()), (&State::Off, None));

    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    r.clock.advance(secs(10));
    assert_eq!(r.sign(SignAnswer::No(id)), Ok(()));
    ended(&r, true);

    // What proves nothing changes nothing.
    let mut r = rig();
    r.s.arm(vec![notepad()], Limits::default()).unwrap();
    r.clock.advance(secs(10));
    assert_eq!(r.sign_without_hand(SignAnswer::Start), Err(Refusal::NeedsRealHand));
    ended(&r, true);
}

#[test]
fn a_tick_makes_the_last_tick_recent_again() {
    let mut r = on();
    r.clock.advance(secs(10));
    r.tick();
    assert_eq!(r.clear(&Step::Front { window: 1 }), Ok(()));
}

#[test]
fn each_tick_of_a_session_that_is_on_tells_the_watch() {
    let told = |r: &Rig| r.watch.0.lock().unwrap().ticks;
    let mut r = rig();
    r.tick();
    assert_eq!(told(&r), 0, "off");
    r.s.arm(vec![notepad()], Limits::default()).unwrap();
    r.tick();
    r.tick();
    assert_eq!(told(&r), 2);
    r.sign(SignAnswer::Start).unwrap();
    r.draw();
    assert_eq!(told(&r), 2, "only a tick does");
    r.s.end(None);
    r.tick();
    assert_eq!(told(&r), 2, "off again");
}
