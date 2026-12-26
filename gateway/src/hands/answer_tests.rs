use super::cards::Asked;
use super::gate::Gate;
use super::rig::*;
use super::samples::*;
use super::state::*;
use super::types::*;
use super::watch::stand_in::FakeWatch;
use uuid::Uuid;

#[test]
fn a_yes_lasts_no_longer_than_a_hand_back() {
    let fits = |after: u64| {
        let mut r = on();
        let id = r.card(vec![r.press("Save")]).unwrap();
        let proof = FakeWatch::real(SignAnswer::Yes(id), r.s.now());
        let card = r.s.answer_yes(id, proof).unwrap();
        r.look();
        Gate.still_fits(card, r.s.newest_look().unwrap(), r.s.now() + secs(after)).is_some()
    };
    assert!(fits(19));
    assert!(!fits(20));
}

#[test]
fn a_cut_look_after_the_hand_back_voids_a_yes_by_name() {
    let mut r = on();
    let id = r.card(vec![Step::Press { target: named(Kind::Button, "Save") }]).unwrap();
    r.sign(SignAnswer::Yes(id)).unwrap();
    r.desk.change(|w| w.cut = true);
    r.go();
    assert_eq!(r.s.notice(), Some(&Refusal::Changed));
    assert_eq!(r.run(), None);
}

#[test]
fn a_no_turns_the_session_on_only_if_the_card_was_asked_while_it_was_on() {
    let mut r = on();
    r.s.pause();
    let press = r.press("Save");
    let Ok(Asked::Card(id)) = r.request(Asker::Owner, vec![press]) else { panic!("no card") };
    r.sign(SignAnswer::No(id)).unwrap();
    assert_eq!(r.held(), Why::OwnerPause);
    r.go();
    assert!(!r.s.is_on());
}

#[test]
fn a_pause_drops_an_open_card_and_a_waiting_step() {
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    r.s.pause();
    assert_eq!(r.held(), Why::OwnerPause);
    assert_eq!(r.sign(SignAnswer::Yes(id)), Err(Refusal::Waiting));
    assert_eq!(r.sign(SignAnswer::No(id)), Err(Refusal::Waiting));

    let mut r = on();
    r.ask(r.open("File")).unwrap();
    r.s.pause();
    assert!(matches!(r.s.state(), State::Held { why: Why::OwnerPause, pending: None }));
    r.sign(SignAnswer::Continue).unwrap();
    r.go();
    assert_eq!(r.run(), None);
}

#[test]
fn a_no_in_the_hand_back_takes_the_yes_back() {
    for real in [true, false] {
        let mut r = on();
        let id = r.card(vec![r.press("Save")]).unwrap();
        r.sign(SignAnswer::Yes(id)).unwrap();
        let no = SignAnswer::No(id);
        assert_eq!(if real { r.sign(no) } else { r.sign_without_hand(no) }, Ok(()));
        assert_eq!(r.held(), Why::OwnerPause);
        r.go();
        assert_eq!(r.run(), None);
        r.look();
        let save = r.press("Save");
        assert_eq!(r.request(Asker::Owner, vec![save]), Err(Refusal::SaidNo));
        assert!(r.did().is_empty());
    }
}

#[test]
fn a_yes_brings_the_first_window_of_its_card_forward() {
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    assert!(r.desk.acts().is_empty());
    r.sign(SignAnswer::Yes(id)).unwrap();
    assert_eq!(r.desk.acts(), [Step::Front { window: 1 }]);
}

#[test]
fn a_first_window_that_is_gone_after_the_hand_back_voids_the_yes() {
    let mut r = on();
    let id = r.card(vec![Step::Key { window: 1, key: Key::Tab }]).unwrap();
    r.sign(SignAnswer::Yes(id)).unwrap();
    r.desk.change(|w| w.windows.retain(|window| window.id != 1));
    r.go();
    assert_eq!(r.s.notice(), Some(&Refusal::Changed));
    assert_eq!(r.run(), None);
}

#[test]
fn a_yes_starts_the_count_of_noes_again() {
    let mut r = on();
    for text in ["a", "b"] {
        let id = r.card(vec![r.typing(text)]).unwrap();
        r.sign(SignAnswer::No(id)).unwrap();
        r.go();
        r.look();
    }
    r.yes(vec![r.press("Save")]);
    let id = r.card(vec![r.typing("c")]).unwrap();
    r.sign(SignAnswer::No(id)).unwrap();
    assert!(matches!(r.s.state(), State::HandBack { next: None, .. }));
}

#[test]
fn a_card_waits_two_minutes_and_a_yes_needs_a_real_hand() {
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    assert_eq!(r.sign_without_hand(SignAnswer::Yes(id)), Err(Refusal::NeedsRealHand));
    assert_eq!(r.sign(SignAnswer::Yes(Uuid::new_v4())), Err(Refusal::Waiting));
    assert_eq!(r.sign(SignAnswer::Continue), Err(Refusal::Waiting));
    assert_eq!(r.held(), Why::Card);
    r.clock.advance(secs(120));
    assert_eq!(r.sign(SignAnswer::Yes(id)), Err(Refusal::CardExpired));
    assert!(matches!(r.s.state(), State::Held { pending: None, .. }));

    let mut r = on();
    r.card(vec![r.press("Save")]).unwrap();
    r.clock.advance(secs(120));
    r.tick();
    assert!(matches!(r.s.state(), State::Held { pending: None, .. }));
    assert_eq!(r.s.notice(), Some(&Refusal::CardExpired));
    assert!(r.did().is_empty());
}

#[test]
fn no_works_without_a_hand_is_remembered_and_three_pause() {
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    assert_eq!(r.sign_without_hand(SignAnswer::No(id)), Ok(()));
    assert_eq!(r.held(), Why::OwnerPause);
    let save = r.press("Save");
    assert_eq!(r.request(Asker::Owner, vec![save]), Err(Refusal::SaidNo));
    r.sign(SignAnswer::Continue).unwrap();
    r.go();
    r.look();
    let save = r.press("Save");
    assert_eq!(r.clear(&save), Err(Refusal::SaidNo));

    let id = r.card(vec![r.typing("one")]).unwrap();
    r.sign(SignAnswer::No(id)).unwrap();
    assert!(matches!(r.s.state(), State::HandBack { next: None, .. }));
    r.go();
    r.look();
    let id = r.card(vec![r.typing("two")]).unwrap();
    r.sign(SignAnswer::No(id)).unwrap();
    assert_eq!(r.held(), Why::ThreeNos);
}

#[test]
fn a_pause_in_the_hand_back_voids_the_yes() {
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    r.sign(SignAnswer::Yes(id)).unwrap();
    r.s.pause();
    r.sign(SignAnswer::Continue).unwrap();
    r.go();
    assert_eq!(*r.s.state(), State::On);
    assert_eq!(r.run(), None);
    r.look();
    let save = r.press("Save");
    assert_eq!(r.clear(&save), Err(Refusal::NeedsYes));
}

#[test]
fn a_new_look_that_differs_from_the_card_voids_the_yes() {
    let mut r = on();
    let id = r.card(vec![r.press("Save")]).unwrap();
    r.sign(SignAnswer::Yes(id)).unwrap();
    r.desk.change(|w| w.elements[0].name = "Save all".into());
    r.go();
    assert_eq!(*r.s.state(), State::On);
    assert_eq!(r.s.notice(), Some(&Refusal::Changed));
    assert_eq!(r.run(), None);
    assert!(r.did().is_empty());
}

#[test]
fn a_first_step_found_twice_after_the_hand_back_voids_the_yes() {
    let mut r = on();
    let id = r.card(vec![Step::Press { target: named(Kind::Button, "Save") }]).unwrap();
    r.sign(SignAnswer::Yes(id)).unwrap();
    r.desk.change(|w| w.elements.push(element(30, Kind::Button, "Save")));
    r.go();
    assert_eq!(r.s.notice(), Some(&Refusal::Changed));
    assert_eq!(r.run(), None);
}
