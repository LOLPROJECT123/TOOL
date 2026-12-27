use super::rig::*;
use super::samples::*;
use super::state::*;
use super::types::*;
use super::watch::{Halt, StopKey, Watch};
use std::time::Duration;
use uuid::Uuid;

#[test]
fn on_is_reached_only_through_the_hand_back() {
    for state in STATES {
        for mv in 0..19 {
            let mut r = in_state(state);
            let was_on = matches!(r.s.state(), State::On);
            let was_handed_back = matches!(r.s.state(), State::HandBack { .. });
            let id = match r.s.state() {
                State::Held { pending: Some(Pending::Card(card)), .. } => card.id(),
                _ => Uuid::new_v4(),
            };
            match mv {
                15 => drop(r.sign(SignAnswer::Yes(id))),
                16 => drop(r.sign(SignAnswer::No(id))),
                17 => drop(r.sign_without_hand(SignAnswer::Yes(id))),
                18 => drop(r.sign_without_hand(SignAnswer::No(id))),
                0 => drop(r.sign(SignAnswer::Start)),
                1 => drop(r.sign(SignAnswer::Continue)),
                2 => drop(r.sign(SignAnswer::End)),
                3 => drop(r.sign_without_hand(SignAnswer::Start)),
                4 => drop(r.sign_without_hand(SignAnswer::Continue)),
                5 => drop(r.sign_without_hand(SignAnswer::End)),
                6 => r.s.owner_input(),
                7 => r.s.pause(),
                8 => r.s.ask_owner(),
                9 => drop(r.ask(Step::Front { window: 1 })),
                10 => drop(r.s.arm(vec![notepad()], Limits::default())),
                11 => r.tick(),
                12 => r.go(),
                13 => r.s.end(None),
                _ => drop(r.run()),
            }
            if *r.s.state() == State::On {
                assert!(was_on || was_handed_back, "{state} -> move {mv}");
                assert!(!was_handed_back || mv == 12, "{state} {mv}");
            }
        }
    }
}

#[test]
fn owner_input_changes_nothing_while_armed_or_held() {
    for state in ["armed", "card", "free", "paused"] {
        let mut r = in_state(state);
        let before = format!("{:?}", r.s.state());
        r.watch.owner_touches();
        r.s.owner_input();
        r.tick();
        assert_eq!(format!("{:?}", r.s.state()), before, "{state}");
    }
}

#[test]
fn owner_input_while_on_holds_at_once_and_drops_the_waiting_step() {
    let mut r = on();
    r.waiting_next(r.open("File"));
    r.watch.owner_touches();
    assert_eq!(r.run(), Some(Err(Refusal::UsingComputer)));
    assert_eq!(r.held(), Why::OwnerInput);
    assert_eq!(r.run(), None);
    assert!(r.did().is_empty());
    assert_eq!(r.s.view().unwrap().status, "Paused: you are using the computer.");

    let mut r = on();
    r.watch.owner_touches();
    r.tick();
    assert_eq!(r.held(), Why::OwnerInput);
}

#[test]
fn the_hand_back_needs_quiet_hands_off_and_the_target_in_front() {
    let start = || {
        let mut r = on();
        r.ask(r.open("File")).unwrap();
        r.sign(SignAnswer::Continue).unwrap();
        r
    };
    let mut r = start();
    assert_eq!(r.desk.world.lock().unwrap().front, Some(1), "brought to the front at once");
    r.watch.set(|w| w.quiet = secs(9));
    r.clock.advance(Duration::from_millis(1400));
    r.tick();
    assert!(matches!(r.s.state(), State::HandBack { .. }));

    let blockers: [fn(&mut Rig); 4] = [
        |r| r.watch.owner_touches(),
        |r| r.watch.set(|w| w.hands_off = false),
        |r| r.desk.change(|w| w.front = Some(2)),
        |r| r.watch.set(|w| w.input_at_clear = true),
    ];
    for (i, block) in blockers.into_iter().enumerate() {
        let mut r = start();
        r.watch.set(|w| w.quiet = secs(2));
        r.clock.advance(secs(2));
        block(&mut r);
        r.tick();
        assert!(matches!(r.s.state(), State::HandBack { .. }), "blocker {i}");
        r.clock.advance(secs(18));
        r.tick();
        assert_eq!(r.held(), Why::HandBackTooLong, "blocker {i}");
        r.watch.set(|w| w.input_at_clear = false);
        r.sign(SignAnswer::Continue).unwrap();
        r.watch.set(|w| w.hands_off = true);
        r.go();
        assert_eq!(*r.s.state(), State::On);
        assert_eq!(r.run(), None, "the waiting step is gone, blocker {i}");
    }
}

#[test]
fn a_pause_in_the_hand_back_drops_the_waiting_step() {
    let mut r = on();
    r.ask(r.open("File")).unwrap();
    r.sign(SignAnswer::Continue).unwrap();
    r.s.pause();
    r.sign(SignAnswer::Continue).unwrap();
    r.go();
    assert_eq!(*r.s.state(), State::On);
    assert_eq!(r.run(), None);
}

#[test]
fn a_window_that_does_not_come_forward_keeps_the_hand_back_open() {
    let mut r = on();
    r.desk.change(|w| w.front_refused = true);
    r.ask(r.open("File")).unwrap();
    r.sign(SignAnswer::Continue).unwrap();
    assert!(matches!(r.s.state(), State::HandBack { .. }));
    assert_eq!(r.s.notice(), Some(&Refusal::ClickToFront("Notepad".into())));
    r.desk.change(|w| w.front = Some(1)); // the owner's click
    r.go();
    assert_eq!(r.run(), Some(Ok(Done::Did)));
}

#[test]
fn a_step_from_the_page_waits_for_the_sign_and_the_newest_one_counts() {
    let mut r = on();
    let first = r.open("File");
    let second = Step::Tab { target: r.seen("Home") };
    r.ask(first).unwrap();
    r.ask(second).unwrap();
    assert_eq!(r.held(), Why::StepWaiting);
    assert_eq!(r.s.view().unwrap().lines, ["Next: switch to tab 'Home'."]);
    r.go();
    assert_eq!(r.run(), None);
    assert_eq!(r.sign_without_hand(SignAnswer::Continue), Err(Refusal::NeedsRealHand));
    r.sign(SignAnswer::Continue).unwrap();
    assert_eq!(r.run(), None);
    r.go();
    assert_eq!(r.run(), Some(Ok(Done::Did)));
    assert!(matches!(r.did()[..], [Step::Tab { .. }]));
    assert_eq!(r.run(), None);
}

#[test]
fn a_waiting_step_needs_its_element_to_be_there_exactly_once() {
    let mut r = on();
    let named = Target::Named { exe: EXE.into(), kind: Kind::Menu, name: "File".into() };
    r.desk.change(|w| w.elements.push(element(20, Kind::Menu, "File")));
    r.look();
    assert_eq!(r.ask(Step::Open { target: named }), Err(Refusal::Changed));

    let mut r = on();
    r.waiting_next(r.open("File"));
    r.desk.change(|w| w.elements[1].automation_id = "other".into());
    assert_eq!(r.run(), Some(Err(Refusal::Changed)));
    assert!(r.did().is_empty());

    // Also an element seen in a look, not only one named.
    let mut r = on();
    r.waiting_next(r.open("File"));
    r.desk.change(|w| w.elements.push(w.elements[1].clone()));
    assert_eq!(r.run(), Some(Err(Refusal::Changed)));
    assert!(r.did().is_empty());
}

#[test]
fn a_step_for_a_window_that_was_not_named_does_not_wait() {
    let mut r = on();
    assert_eq!(r.ask(Step::Front { window: 2 }), Err(Refusal::NotNamed));
    assert_eq!(*r.s.state(), State::On);
}

#[test]
fn time_or_a_lost_watch_ends_the_session_at_the_sign_and_at_the_tick() {
    let mut r = on();
    r.s.pause();
    r.clock.advance(secs(15 * 60));
    assert_eq!(r.sign(SignAnswer::Continue), Err(Refusal::TimeUp));
    assert_eq!(*r.s.state(), State::Off);

    let mut r = on();
    r.s.pause();
    r.watch.set(|w| w.alive = false);
    assert_eq!(r.sign(SignAnswer::Continue), Err(Refusal::NotSeen));
    assert_eq!(*r.s.state(), State::Off);

    let mut r = on();
    r.clock.advance(secs(15 * 60));
    r.tick();
    assert_eq!(*r.s.state(), State::Off);
    assert_eq!(r.s.notice(), Some(&Refusal::TimeUp));

    // The window brought forward in a hand-back is an act like any other.
    let mut r = on();
    r.ask(r.open("File")).unwrap();
    r.desk.change(|w| w.results.push_back(Err(DeskError::NotSeen)));
    r.sign(SignAnswer::Continue).unwrap();
    assert_eq!(*r.s.state(), State::Off);
    assert_eq!(r.s.notice(), Some(&Refusal::NotSeen));
}

#[test]
fn a_lost_watch_a_stop_or_an_unseen_act_ends_the_session() {
    let mut r = on();
    r.waiting_next(r.open("File"));
    r.desk.change(|w| w.results.push_back(Err(DeskError::NotSeen)));
    assert_eq!(r.run(), Some(Err(Refusal::NotSeen)));
    assert_eq!(*r.s.state(), State::Off);

    let mut r = on();
    r.watch.set(|w| w.alive = false);
    assert_eq!(r.clear(&Step::Front { window: 1 }), Err(Refusal::NotSeen));
    assert_eq!(*r.s.state(), State::Off);

    let mut r = on();
    r.waiting_next(r.open("File"));
    r.watch.set(|w| w.halt = Some(Halt::StopKey));
    assert_eq!(r.run(), Some(Err(Refusal::Off)));
    assert_eq!(*r.s.state(), State::Off);

    let mut r = on();
    r.s.pause();
    r.watch.set(|w| w.halt = Some(Halt::StopKey));
    assert_eq!(r.sign(SignAnswer::Continue), Err(Refusal::Off));
    assert_eq!(*r.s.state(), State::Off);
    r.watch.clear_halt();
    assert_eq!(r.watch.halted(), Some(Halt::StopKey));

    for state in ["armed", "on", "card", "free", "hand-back"] {
        let mut r = in_state(state);
        r.watch.set(|w| w.alive = false);
        r.tick();
        assert_eq!(*r.s.state(), State::Off, "{state}");
        let mut r = in_state(state);
        r.watch.set(|w| w.halt = Some(Halt::StopKey));
        r.tick();
        assert_eq!(*r.s.state(), State::Off, "{state}");
    }
}

#[test]
fn the_armed_wait_is_a_minute() {
    let mut r = rig();
    r.s.arm(vec![notepad()], Limits::default()).unwrap();
    assert_eq!(r.sign_without_hand(SignAnswer::Start), Err(Refusal::NeedsRealHand));
    assert_eq!(r.s.arm(vec![], Limits::default()), Err(Refusal::AlreadyOn));
    r.clock.advance(secs(60));
    r.tick();
    assert_eq!(*r.s.state(), State::Off);

    // Also when no tick came in between.
    let mut r = rig();
    r.s.arm(vec![notepad()], Limits::default()).unwrap();
    r.kept_up(secs(60));
    assert_eq!(r.sign(SignAnswer::Start), Err(Refusal::Off));
    assert_eq!(*r.s.state(), State::Off);
}

#[test]
fn three_unconfirmed_acts_end_the_session() {
    let mut r = on();
    for n in 1..=3 {
        r.look();
        r.waiting_next(r.open("File"));
        r.desk.change(|w| w.results.push_back(Ok(Done::Unconfirmed)));
        assert_eq!(r.run(), Some(Ok(Done::Unconfirmed)), "{n}");
        assert_eq!(r.run(), None, "not sent again");
    }
    assert_eq!(*r.s.state(), State::Off);
    assert_eq!(r.s.notice(), Some(&Refusal::NoAnswer));
}

#[test]
fn the_sign_offers_what_can_be_answered() {
    let offered = |r: &Rig| r.s.view().map(|v| (v.yes, v.no)).unwrap();
    assert_eq!(offered(&in_state("armed")), (Some(SignAnswer::Start), None));
    assert_eq!(offered(&in_state("paused")), (Some(SignAnswer::Continue), None));
    for state in ["on", "hand-back"] {
        assert_eq!(offered(&in_state(state)), (None, None), "{state}");
    }
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    assert_eq!(offered(&r), (Some(SignAnswer::Yes(id)), Some(SignAnswer::No(id))));
}

#[test]
fn the_sign_follows_the_session() {
    let mut r = in_state("hand-back");
    let last_two = |r: &Rig| {
        let lines = r.sign.shown().unwrap().lines;
        lines[lines.len() - 2..].to_vec()
    };
    assert_eq!(r.sign.status().as_deref(), Some(GOES_ON));
    assert_eq!(last_two(&r), ["Stop: Ctrl+Alt+Esc.", "Touching the mouse or keyboard pauses."]);
    r.watch.set(|w| w.stop_key = Some(StopKey::CtrlAltF12));
    r.draw();
    assert_eq!(last_two(&r)[0], "Stop: Ctrl+Alt+F12.");
    r.s.end(None);
    r.draw();
    assert!(r.sign.shown().is_none());
}
