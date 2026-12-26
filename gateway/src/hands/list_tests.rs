use super::rig::*;
use super::samples::*;
use super::state::*;
use super::types::*;
use uuid::Uuid;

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
fn a_waiting_step_that_now_needs_a_yes_does_not_run() {
    let mut r = on();
    r.waiting_next(r.open("File"));
    r.desk.change(|w| w.elements[1].expands_only = false);
    assert_eq!(r.run(), Some(Err(Refusal::NeedsYes)));
    assert!(r.did().is_empty());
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
