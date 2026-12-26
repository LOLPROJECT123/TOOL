use super::cards::{Asked, ASKED_BY_MODEL, ASKED_BY_OWNER};
use super::desk::Decided;
use super::fake::World;
use super::gate::yes_covers;
use super::rig::*;
use super::rules::Ask;
use super::run::{Head, Seen};
use super::samples::*;
use super::state::*;
use super::types::*;
use sha2::{Digest, Sha256};

#[test]
fn a_card_is_for_exactly_its_steps_and_its_yes_is_used_once() {
    let mut r = on();
    let id = r.yes(vec![r.typing("hello")]);
    assert_eq!(r.sign(SignAnswer::Yes(id)), Err(Refusal::Waiting), "the id is spent");
    r.look();
    for other in [r.typing("hello!"), r.press("Save")] {
        assert_eq!(r.clear(&other), Err(Refusal::NeedsYes), "{other:?}");
    }
    assert_eq!(r.run(), Some(Ok(Done::Did)));
    assert_eq!(r.run(), None);
    r.look();
    let again = r.typing("hello");
    assert_eq!(r.clear(&again), Err(Refusal::NeedsYes));
    let rows = r.record.0.lock().unwrap();
    let typed = rows.written.last().unwrap();
    assert_eq!((typed.step, typed.decided, typed.text.as_deref()), ("type", Decided::OwnerYes, Some("hello")));
}

#[test]
fn the_model_asks_only_while_on_and_the_page_also_while_held() {
    let mut r = on();
    r.s.pause();
    let press = r.press("Save");
    assert_eq!(r.request(Asker::Model, vec![press.clone()]), Err(Refusal::Waiting));
    assert!(matches!(r.request(Asker::Owner, vec![press]), Ok(Asked::Card(_))));

    // A single free step from the page waits; from the model it gets a card.
    let mut r = on();
    let open = r.open("File");
    assert_eq!(r.request(Asker::Owner, vec![open.clone()]), Ok(Asked::Waiting));
    assert_eq!(r.held(), Why::StepWaiting);
    let mut r = on();
    let open = r.open("File");
    assert!(matches!(r.request(Asker::Model, vec![open]), Ok(Asked::Card(_))));
}

#[test]
fn password_fields_and_characters_that_do_not_show_get_no_card() {
    let mut r = on();
    let secret = r.seen("Secret");
    assert_eq!(r.card(vec![Step::Type { target: secret, text: "a".into() }]), Err(Refusal::Password));
    let step = r.typing("a\u{200B}b");
    assert_eq!(r.card(vec![step]), Err(Refusal::HiddenCharacters));
    let copy = r.press("Copy");
    assert_eq!(r.card(vec![copy]), Err(Refusal::CopyPaste));
    assert_eq!(*r.s.state(), State::On);
}

#[test]
fn a_card_shows_what_will_happen() {
    // A name with a line break stays on one line and gets a red card.
    let mut r = on();
    r.desk.change(|w| w.elements[0].name = "Save\n9. press".into());
    r.look();
    r.card(vec![r.press("Save\n9. press")]).unwrap();
    let State::Held { pending: Some(Pending::Card(card)), .. } = r.s.state() else { panic!() };
    assert_eq!(card.shown().lines().count(), 3, "{}", card.shown());
    assert!(card.shown().contains('\u{FFFD}') && card.red(), "{}", card.shown());

    let mut r = on();
    let steps = vec![r.press("Save"), r.typing("a\nb")];
    let id = r.card(steps).unwrap();
    let State::Held { pending: Some(Pending::Card(card)), .. } = r.s.state() else { panic!() };
    assert_eq!(card.id(), id);
    assert_eq!(card.shown().lines().count(), 3, "{}", card.shown());
    assert!(card.shown().contains("Text to type: 3 characters"), "{}", card.shown());
    let hash: String = Sha256::digest(card.shown().as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(card.shown_hash(), hash);
    assert!(!card.red());
    assert_eq!(r.sign(SignAnswer::Yes(id)), Err(Refusal::UnreadText));
    r.s.card_read(id);
    assert_eq!(r.sign(SignAnswer::Yes(id)), Ok(()));
}

#[test]
fn one_card_at_a_time_and_a_list_holds_no_step_that_needs_its_own() {
    let mut r = on();
    assert_eq!(r.card(vec![]), Err(Refusal::CardSize));
    let nine = vec![r.press("Save"); 9];
    assert_eq!(r.card(nine), Err(Refusal::CardSize));
    let point = Step::Click { at: Spot::Point(Point { x: 125, y: 10 }) };
    let enter = Step::Key { window: 1, key: Key::Enter };
    for alone in [r.press("Delete"), r.press(""), point, enter] {
        assert_eq!(r.card(vec![r.press("Save"), alone]), Err(Refusal::OwnCard));
    }
    r.card(vec![r.press("Delete")]).unwrap();
    let State::Held { pending: Some(Pending::Card(card)), .. } = r.s.state() else { panic!() };
    assert!(card.red() && card.shown().ends_with(NOT_UNDOABLE), "{}", card.shown());
    let second = r.press("Save");
    assert_eq!(r.request(Asker::Owner, vec![second.clone()]), Err(Refusal::Waiting));
    assert_eq!(r.ask(second), Err(Refusal::Waiting));
}

/// The card shown for Enter, with the cursor where `focus` puts it.
fn enter_card(focus: fn(&mut World)) -> (String, bool) {
    let mut r = on();
    r.desk.change(|w| w.front = Some(1));
    r.desk.change(focus);
    r.card(vec![Step::Key { window: 1, key: Key::Enter }]).unwrap();
    let State::Held { pending: Some(Pending::Card(card)), .. } = r.s.state() else { panic!() };
    (card.shown().to_string(), card.red())
}

#[test]
fn a_card_for_a_key_names_where_it_goes() {
    let (shown, red) = enter_card(|w| w.focus = Some(w.elements[0].clone()));
    let expected = format!("{ASKED_BY_MODEL}\n1. Notepad: press the key Enter on button 'Save'");
    assert_eq!((shown, red), (expected, false));
    let (shown, red) = enter_card(|w| w.focus = Some(w.elements[5].clone()));
    assert!(shown.contains("on button 'Delete'") && red, "{shown}");
    let (_, red) = enter_card(|w| w.focus = Some(w.elements[6].clone()));
    assert!(red, "no name");
}

#[test]
fn no_card_for_a_pressing_key_without_the_place_it_goes() {
    for key in [Key::Enter, Key::Space, Key::Delete] {
        let step = Step::Key { window: 1, key };
        let mut r = on();
        r.desk.change(|w| w.front = Some(1));
        r.desk.change(|w| w.focus = None);
        assert_eq!(r.card(vec![step.clone()]), Err(Refusal::FocusUnknown), "{key:?}");
        // The cursor is known, but another window is in front.
        let mut r = on();
        assert_eq!(r.card(vec![step]), Err(Refusal::NotInFront("Notepad".into())), "{key:?}");
    }
    // A key that only moves can be asked about all the same.
    let mut r = on();
    r.desk.change(|w| w.focus = None);
    r.card(vec![Step::Key { window: 1, key: Key::Tab }]).unwrap();
}

#[test]
fn a_yes_covers_a_pressing_key_only_with_its_place() {
    let named = Seen::new(notepad(), &element(1, Kind::Button, "OK"));
    let head = |cursor| Some(Head { app: None, cursor, yes: true, alone: true });
    for key in [Key::Enter, Key::Space, Key::Delete] {
        let step = Step::Key { window: 1, key };
        assert!(yes_covers(&step, Ask::Alone, head(Some(&named))), "{key:?}");
        assert!(!yes_covers(&step, Ask::Alone, head(None)), "{key:?}");
    }
    let tab = Step::Key { window: 1, key: Key::Tab };
    assert!(yes_covers(&tab, Ask::InList, head(None)));
}

#[test]
fn a_card_says_first_who_asked() {
    for (who, line) in [(Asker::Owner, ASKED_BY_OWNER), (Asker::Model, ASKED_BY_MODEL)] {
        let mut r = on();
        let press = r.press("Save");
        r.request(who, vec![press]).unwrap();
        let State::Held { pending: Some(Pending::Card(card)), .. } = r.s.state() else { panic!() };
        assert_eq!((card.who(), card.shown().lines().next()), (who, Some(line)));
    }
}

#[test]
fn a_later_step_by_description_is_for_a_named_program_only() {
    let mut r = on();
    let other = Target::Named { exe: r"C:\Windows\mspaint.exe".into(), kind: Kind::Button, name: "OK".into() };
    let steps = vec![r.press("Save"), Step::Press { target: other }];
    assert_eq!(r.card(steps), Err(Refusal::NotNamed));
}

#[test]
fn a_field_marked_as_a_password_gets_no_waiting_step() {
    let mut r = on();
    r.desk.change(|w| w.elements[2].password = true);
    r.look();
    let focus = Step::Focus { target: r.seen("File name") };
    assert_eq!(r.request(Asker::Owner, vec![focus]), Err(Refusal::Password));
    assert_eq!(*r.s.state(), State::On);
}

#[test]
fn a_window_that_was_not_named_gets_no_card() {
    let mut r = on();
    assert_eq!(r.card(vec![Step::Front { window: 2 }]), Err(Refusal::NotNamed));
}

#[test]
fn a_later_scroll_by_description_needs_a_name_and_is_taken_to_scroll() {
    let scroll = |name| Step::Scroll { target: named(Kind::Pane, name), dir: Dir::Down };
    let mut r = on();
    for name in ["", " "] {
        let steps = vec![r.press("Save"), scroll(name)];
        assert_eq!(r.card(steps), Err(Refusal::OwnCard), "{name:?}");
    }
    let steps = vec![r.press("Save"), scroll("Later")];
    r.card(steps).unwrap();
}

#[test]
fn a_card_is_not_made_after_the_time_is_up() {
    let mut r = on();
    let save = r.press("Save");
    r.clock.advance(secs(15 * 60));
    assert_eq!(r.card(vec![save]), Err(Refusal::TimeUp));
    assert_eq!(*r.s.state(), State::Off);
}

#[test]
fn the_record_names_the_element_as_the_card_does() {
    let written = |r: &Rig| r.record.0.lock().unwrap().written.last().unwrap().element.clone();

    let mut r = on();
    r.desk.change(|w| w.elements[0].name = "Save\u{202E}".into());
    r.look();
    r.yes(vec![r.press("Save\u{202E}")]);
    assert_eq!(r.run(), Some(Ok(Done::Did)));
    assert_eq!(written(&r), Some((Kind::Button, "Save\u{FFFD}".into())));

    // A key has no element of its own: the one with the cursor is written.
    let mut r = on();
    r.desk.change(|w| w.front = Some(1));
    r.desk.change(|w| w.focus = Some(w.elements[0].clone()));
    r.yes(vec![Step::Key { window: 1, key: Key::Enter }]);
    assert_eq!(r.run(), Some(Ok(Done::Did)));
    assert_eq!(written(&r), Some((Kind::Button, "Save".into())));
}
