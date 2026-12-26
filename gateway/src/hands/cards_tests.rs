use super::cards::{Asked, ASKED_BY_MODEL, ASKED_BY_OWNER};
use super::desk::Decided;
use super::fake::World;
use super::gate::{yes_covers, Gate};
use super::rig::*;
use super::rules::Ask;
use super::run::{Head, Seen};
use super::samples::*;
use super::state::*;
use super::types::*;
use super::watch::stand_in::FakeWatch;
use sha2::{Digest, Sha256};
use uuid::Uuid;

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
fn a_yes_lasts_no_longer_than_a_hand_back() {
    let fits = |after: u64| {
        let mut r = on();
        let id = r.card(vec![r.press("Save")]).unwrap();
        let card = r.s.answer_yes(id, FakeWatch::real().unwrap()).unwrap();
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
fn a_no_stops_a_running_list_and_is_harmless_with_nothing_running() {
    // Between the first and the second step, with the card's id and with another,
    // by a real hand and from the page.
    for (old, real) in [(true, true), (false, true), (true, false), (false, false)] {
        let mut r = on();
        let id = r.yes(vec![r.open("File"), r.press("Save")]);
        assert_eq!(r.run(), Some(Ok(Done::Did)));
        let no = SignAnswer::No(if old { id } else { Uuid::new_v4() });
        assert_eq!(if real { r.sign(no) } else { r.sign_without_hand(no) }, Ok(()));
        assert_eq!(r.held(), Why::OwnerPause);
        assert_eq!(r.s.notice(), Some(&Refusal::StoppedByNo));
        assert_eq!(r.run(), None);
        assert_eq!(r.did().len(), 1);
    }

    let mut r = on();
    let no = SignAnswer::No(Uuid::new_v4());
    assert_eq!(r.sign_without_hand(no), Err(Refusal::Waiting));
    let no = SignAnswer::No(Uuid::new_v4());
    assert_eq!(r.sign(no), Err(Refusal::Waiting));
    assert_eq!(*r.s.state(), State::On);
}

#[test]
fn an_act_that_fails_drops_the_rest_of_a_list() {
    for result in [Err(DeskError::Changed), Ok(Done::Front { came: false })] {
        let mut r = on();
        r.yes(vec![r.open("File"), r.press("Save")]);
        r.desk.change(|w| w.results.push_back(result));
        // The list's own next step, handed to the gate without `run_next`.
        let open = r.open("File");
        assert_eq!(r.clear(&open), Ok(()));
        assert_eq!(r.run(), None, "{result:?}");
    }
}

#[test]
fn a_step_that_is_not_next_in_a_list_drops_the_rest_of_it() {
    let mut r = on();
    r.yes(vec![r.open("File"), r.press("Save")]);
    let scroll = r.scroll();
    assert_eq!(r.clear(&scroll), Ok(()));
    assert_eq!(r.run(), None);
    assert_eq!(r.did(), [scroll]);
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
fn a_waiting_step_that_now_needs_a_yes_does_not_run() {
    let mut r = on();
    r.waiting_next(r.open("File"));
    r.desk.change(|w| w.elements[1].expands_only = false);
    assert_eq!(r.run(), Some(Err(Refusal::NeedsYes)));
    assert!(r.did().is_empty());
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
fn asking_for_a_card_ends_a_running_list() {
    let mut r = on();
    r.yes(vec![r.open("File"), r.press("Save")]);
    let id = r.card(vec![r.typing("a")]).unwrap();
    // Nothing runs any more, so this no answers the card alone.
    r.sign(SignAnswer::No(id)).unwrap();
    assert!(matches!(r.s.state(), State::HandBack { next: None, .. }));
    r.go();
    assert_eq!(r.run(), None);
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

#[test]
fn a_key_goes_only_where_its_card_said() {
    let enter = Step::Key { window: 1, key: Key::Enter };
    let start = || {
        let mut r = on();
        r.desk.change(|w| w.front = Some(1));
        r.desk.change(|w| w.focus = Some(w.elements[0].clone()));
        r.yes(vec![Step::Key { window: 1, key: Key::Enter }]);
        r
    };
    let mut r = start();
    assert_eq!(r.run(), Some(Ok(Done::Did)));
    assert_eq!(r.did(), [enter.clone()]);

    let mut r = start();
    r.desk.change(|w| w.focus = Some(w.elements[5].clone()));
    assert_eq!(r.run(), Some(Err(Refusal::Changed)));
    assert!(r.did().is_empty());
}

#[test]
fn a_key_goes_only_to_the_program_it_was_asked_for() {
    let other = app(300, r"C:\Windows\mspaint.exe");
    let mut r = rig();
    r.s.arm(vec![notepad(), other.clone()], Limits::default()).unwrap();
    r.sign(SignAnswer::Start).unwrap();
    r.go();
    r.desk.change(|w| w.front = Some(1));
    r.yes(vec![Step::Key { window: 1, key: Key::Tab }]);
    r.desk.change(|w| w.windows[0].app = other);
    assert_eq!(r.run(), Some(Err(Refusal::NotInFront("Mspaint".into()))));
    assert!(r.did().is_empty());
}

#[test]
fn a_step_that_now_needs_its_own_card_does_not_run_from_a_list() {
    let mut r = on();
    r.yes(vec![r.open("File"), r.press("Save")]);
    r.desk.change(|w| w.elements[1].expands_only = false);
    assert_eq!(r.run(), Some(Err(Refusal::NeedsYes)));
    assert!(r.did().is_empty());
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
fn owner_input_while_on_voids_the_list() {
    let mut r = on();
    r.yes(vec![r.press("Save"), r.typing("abc")]);
    assert_eq!(r.run(), Some(Ok(Done::Did)));
    r.watch.owner_touches();
    assert_eq!(r.run(), Some(Err(Refusal::UsingComputer)));
    assert_eq!(r.held(), Why::OwnerInput);
    assert_eq!(r.run(), None);
    assert_eq!(r.did().len(), 1);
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

#[test]
fn a_list_opens_its_own_menu_and_finds_later_steps_by_description() {
    let mut r = on();
    r.desk.change(|w| {
        w.appears = vec![
            ("File".into(), element(20, Kind::MenuEntry, "Save as")),
            ("Save as".into(), element(21, Kind::TextField, "Target")),
        ];
    });
    r.yes(vec![
        r.open("File"),
        Step::Press { target: named(Kind::MenuEntry, "Save as") },
        Step::Type { target: named(Kind::TextField, "Target"), text: "a.txt".into() },
    ]);
    for _ in 0..3 {
        assert_eq!(r.run(), Some(Ok(Done::Did)));
    }
    assert_eq!(r.run(), None);
    assert_eq!(r.did().len(), 3);
}

#[test]
fn a_list_ends_at_the_first_step_that_does_not_fit() {
    for twice in [false, true] {
        let mut r = on();
        r.yes(vec![r.press("Save"), Step::Press { target: named(Kind::Button, "Next") }, r.typing("x")]);
        if twice {
            r.desk.change(|w| {
                w.elements.push(element(30, Kind::Button, "Next"));
                w.elements.push(element(31, Kind::Button, "Next"));
            });
        }
        assert_eq!(r.run(), Some(Ok(Done::Did)));
        assert_eq!(r.run(), Some(Err(Refusal::Changed)));
        assert_eq!(r.run(), None);
        assert_eq!(r.did().len(), 1);
    }
}
