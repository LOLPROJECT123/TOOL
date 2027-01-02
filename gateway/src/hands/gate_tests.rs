use super::desk::{Decided, Outcome};
use super::fake::World;
use super::rig::*;
use super::samples::*;
use super::state::*;
use super::types::*;
use super::types_tests::sources;
use super::watch::Halt;

#[test]
fn nothing_acts_unless_the_session_is_on_and_in_time() {
    let mut r = rig();
    let front = Step::Front { window: 1 };
    assert_eq!(r.clear(&front), Err(Refusal::Off));
    r.s.arm(vec![notepad()], Limits::default()).unwrap();
    assert_eq!(r.clear(&front), Err(Refusal::Waiting));

    let mut r = on();
    let scroll = r.scroll();
    assert_eq!(r.clear(&scroll), Ok(()));
    r.s.pause();
    assert_eq!(r.clear(&scroll), Err(Refusal::Waiting));
    assert_eq!(r.clear(&front), Err(Refusal::Waiting));
    // In the hand-back only bringing a window to the front is let through.
    r.sign(SignAnswer::Continue).unwrap();
    assert_eq!(r.clear(&scroll), Err(Refusal::Waiting));
    assert_eq!(r.clear(&front), Ok(()));

    let mut r = on();
    let scroll = r.scroll();
    r.clock.advance(secs(15 * 60));
    assert_eq!(r.clear(&scroll), Err(Refusal::TimeUp));
    assert_eq!(*r.s.state(), State::Off);
    assert_eq!(r.s.notice(), Some(&Refusal::TimeUp));
    assert!(r.desk.acts().is_empty());
}

#[test]
fn the_session_ends_at_its_limit_of_acts_and_limits_are_capped() {
    let mut r = rig();
    r.s.arm(vec![notepad()], Limits { time: secs(60), acts: 2 }).unwrap();
    r.sign(SignAnswer::Start).unwrap(); // no window to bring to the front
    r.go();
    r.look();
    let scroll = r.scroll();
    assert_eq!(r.clear(&scroll), Ok(()));
    assert_eq!(r.clear(&scroll), Ok(()));
    assert_eq!(r.clear(&scroll), Err(Refusal::StepLimit));
    assert_eq!(*r.s.state(), State::Off);

    let mut r = rig();
    r.s.arm(vec![notepad()], Limits { time: secs(99 * 3600), acts: 9999 }).unwrap();
    assert!(r.s.view().unwrap().status.contains("60 minutes"));
}

#[test]
fn listed_higher_unnamed_own_and_second_copies_are_refused() {
    let mut r = rig();
    let cmd = app(5, r"C:\Windows\System32\cmd.exe");
    assert_eq!(r.s.arm(vec![cmd], Limits::default()), Err(Refusal::Never(Never::Terminal)));
    let own = app(std::process::id(), EXE);
    assert_eq!(r.s.arm(vec![own], Limits::default()), Err(Refusal::Never(Never::Itself)));
    for (level, never) in [(Level::Higher, Never::Administrator), (Level::Unknown, Never::Unknown)] {
        let mut r = on();
        r.desk.change(|w| w.windows[0].level = level);
        assert_eq!(r.clear(&Step::Front { window: 1 }), Err(Refusal::Never(never)));
    }
    // The desktop says which windows are TOOL's own.
    let mut r = on();
    r.desk.change(|w| w.windows[0].ours = Ours::Yes);
    assert_eq!(r.clear(&Step::Front { window: 1 }), Err(Refusal::Never(Never::Itself)));
    r.desk.change(|w| w.windows[0].ours = Ours::Unknown);
    assert_eq!(r.clear(&Step::Front { window: 1 }), Err(Refusal::Never(Never::Unknown)));

    let mut r = on();
    assert_eq!(r.clear(&Step::Front { window: 2 }), Err(Refusal::NotNamed));
    r.desk.change(|w| w.windows.push(window(3, app(101, EXE))));
    assert_eq!(r.clear(&Step::Front { window: 3 }), Err(Refusal::NotNamed));
    assert!(r.did().is_empty());
}

#[test]
fn a_look_holds_only_named_programs_that_may_be_controlled() {
    let mut r = on();
    r.desk.change(|w| {
        w.look_all = true;
        let mut higher = window(3, notepad());
        higher.level = Level::Higher;
        w.windows.push(higher);
        for (n, id) in [(20, 2), (30, 3)] {
            let mut e = element(n, Kind::Button, "Other");
            e.window = id;
            w.elements.push(e);
        }
    });
    r.look();
    let look = r.s.newest_look().unwrap();
    assert_eq!(look.windows.iter().map(|w| w.id).collect::<Vec<_>>(), [1]);
    assert!(look.elements.iter().all(|e| e.window == 1));
    assert!(!look.cut);
}

#[test]
fn free_steps_are_let_through_and_asking_steps_need_a_yes() {
    let mut r = on();
    r.desk.change(|w| w.front = Some(1));
    let free = [
        Step::Front { window: 1 },
        r.scroll(),
        r.open("File"),
        Step::Tab { target: r.seen("Home") },
        Step::Focus { target: r.seen("File name") },
    ];
    for step in free {
        assert_eq!(r.clear(&step), Ok(()), "{step:?}");
    }
    let asking = [
        r.press("Save"),
        r.press("Delete"),
        Step::Select { target: r.seen("Save") },
        Step::Type { target: r.seen("File name"), text: "a".into() },
        Step::Key { window: 1, key: Key::Tab },
        Step::Key { window: 1, key: Key::Enter },
        Step::Click { at: Spot::Point(Point { x: 125, y: 10 }) },
    ];
    for step in asking {
        assert_eq!(r.clear(&step), Err(Refusal::NeedsYes), "{step:?}");
    }
    let copy = r.press("Copy");
    assert_eq!(r.clear(&copy), Err(Refusal::CopyPaste));
    assert_eq!(r.ask(copy), Err(Refusal::CopyPaste));
    assert_eq!(*r.s.state(), State::On);
}

#[test]
fn password_fields_and_characters_that_do_not_show_are_refused() {
    let mut r = on();
    let secret = r.seen("Secret");
    let focus = Step::Focus { target: secret };
    assert_eq!(r.clear(&focus), Err(Refusal::Password));
    assert_eq!(r.ask(focus), Err(Refusal::Password));
    let typing = Step::Type { target: r.seen("File name"), text: "a\u{200B}b".into() };
    assert_eq!(r.clear(&typing), Err(Refusal::HiddenCharacters));
}

#[test]
fn an_old_look_a_changed_element_a_cover_and_a_silent_app_are_refused() {
    let mut r = on();
    let old = r.open("File");
    r.look();
    assert_eq!(r.clear(&old), Err(Refusal::StaleLook));
    let open = r.open("File");
    r.desk.change(|w| w.elements[1].name = "Edit".into());
    assert_eq!(r.clear(&open), Err(Refusal::Changed));
    r.desk.change(|w| w.elements[1].name = "File".into());
    r.desk.change(|w| w.cover = Some(2));
    assert_eq!(r.clear(&open), Err(Refusal::Covered));
    r.desk.change(|w| {
        w.cover = None;
        w.silent = true;
    });
    assert_eq!(r.clear(&open), Err(Refusal::NotAnswering("Notepad".into())));
    // The window is now another process's.
    r.desk.change(|w| {
        w.silent = false;
        w.windows[0].app = app(101, EXE);
    });
    assert_eq!(r.clear(&open), Err(Refusal::Changed));
}

#[test]
fn a_disabled_or_off_screen_element_is_refused() {
    let changes: [fn(&mut World); 2] = [|w| w.elements[1].enabled = false, |w| w.elements[1].on_screen = false];
    for change in changes {
        let mut r = on();
        r.desk.change(change);
        r.look();
        let open = r.open("File");
        assert_eq!(r.clear(&open), Err(Refusal::Changed));
    }
}

#[test]
fn a_change_between_check_and_act_is_refused_by_the_desktop() {
    let changes: [(fn(&mut World), Refusal); 5] = [
        (|w| drop(w.windows.remove(0)), Refusal::Changed),
        (|w| w.windows[0].app.pid = 101, Refusal::Changed),
        (|w| w.elements[1].name = "Other".into(), Refusal::Changed),
        (|w| w.cover = Some(2), Refusal::Covered),
        (|w| w.touch_before_act = true, Refusal::Changed),
    ];
    for (i, (change, refusal)) in changes.into_iter().enumerate() {
        let mut r = on();
        r.waiting_next(r.open("File"));
        r.desk.change(|w| w.before_act = Some(Box::new(change)));
        assert_eq!(r.run(), Some(Err(refusal)), "change {i}");
        assert_eq!(r.run(), None);
        assert!(r.did().is_empty());
    }
}

#[test]
fn what_the_desktop_reports_is_told_and_holds_where_the_owner_has_to_act() {
    let app = || "Notepad".to_string();
    for (error, refusal, held) in [
        (DeskError::Gone, Refusal::Changed, false),
        (DeskError::NotInFront, Refusal::NotInFront(app()), true),
        (DeskError::Covered, Refusal::Covered, true),
        (DeskError::OtherDesktop, Refusal::OtherDesktop(app()), true),
        (DeskError::NotAnswering, Refusal::NotAnswering(app()), false),
    ] {
        let mut r = on();
        r.waiting_next(r.open("File"));
        r.desk.change(|w| w.results.push_back(Err(error)));
        assert_eq!(r.run(), Some(Err(refusal)));
        assert_eq!(matches!(r.s.state(), State::Held { why: Why::NotInFront, .. }), held, "{error:?}");
        assert_eq!(r.run(), None);
    }
}

#[test]
fn a_key_needs_a_known_cursor_in_its_window_in_front() {
    let mut r = on();
    let enter = Step::Key { window: 1, key: Key::Enter };
    r.desk.change(|w| w.front = Some(1));
    r.desk.change(|w| w.focus = None);
    assert_eq!(r.clear(&enter), Err(Refusal::FocusUnknown));
    r.desk.change(|w| w.focus = Some(w.elements[3].clone()));
    assert_eq!(r.clear(&enter), Err(Refusal::Password));
    // Either mark is enough.
    r.desk.change(|w| {
        let mut field = w.elements[2].clone();
        field.password = true;
        w.focus = Some(field);
    });
    assert_eq!(r.clear(&enter), Err(Refusal::Password));
    r.desk.change(|w| {
        let mut field = w.elements[2].clone();
        field.window = 2;
        w.focus = Some(field);
    });
    assert_eq!(r.clear(&enter), Err(Refusal::FocusElsewhere("Notepad".into())));
    r.desk.change(|w| {
        w.focus = Some(w.elements[2].clone());
        w.front = Some(2);
    });
    assert_eq!(r.clear(&enter), Err(Refusal::NotInFront("Notepad".into())));
}

#[test]
fn owner_input_stops_the_gate_and_the_stop_key_ends_the_session() {
    let mut r = on();
    let scroll = r.scroll();
    r.watch.owner_touches();
    assert_eq!(r.clear(&scroll), Err(Refusal::UsingComputer));
    for halt in [Halt::StopKey, Halt::Locked, Halt::Slept, Halt::Switched] {
        let mut r = on();
        let scroll = r.scroll();
        r.watch.set(|w| w.halt = Some(halt));
        assert_eq!(r.clear(&scroll), Err(Refusal::Off));
        assert_eq!(*r.s.state(), State::Off);

        // Also for the one act of a hand-back.
        let mut r = on();
        r.s.pause();
        r.sign(SignAnswer::Continue).unwrap();
        r.watch.set(|w| w.halt = Some(halt));
        assert_eq!(r.clear(&Step::Front { window: 1 }), Err(Refusal::Off));
        assert_eq!(*r.s.state(), State::Off);
    }
    // The owner's hand may still be moving while the window is brought forward.
    let mut r = on();
    r.s.pause();
    r.sign(SignAnswer::Continue).unwrap();
    r.watch.owner_touches();
    assert_eq!(r.clear(&Step::Front { window: 1 }), Ok(()));
}

#[test]
fn a_step_is_written_down_before_it_is_done_and_completed_after() {
    let mut r = on();
    let long = "n".repeat(100);
    r.desk.change(|w| w.elements[1].name = long.clone());
    r.look();
    r.waiting_next(r.open(&long));
    r.desk.change(|w| w.results.push_back(Err(DeskError::Changed)));
    assert_eq!(r.run(), Some(Err(Refusal::Changed)));
    let rows = r.record.0.lock().unwrap();
    // The first row is the window brought to the front at the hand-back.
    let [front, open] = &rows.written[..] else { panic!("{:?}", rows.written) };
    assert_eq!((front.step, front.decided, &front.element), ("front", Decided::FreeStep, &None));
    assert_eq!((open.step, open.program.as_str(), &open.text), ("open", "notepad.exe", &None));
    assert_eq!(open.element, Some((Kind::Menu, "n".repeat(80))));
    assert_eq!(open.session, r.s.id());
    assert_eq!(rows.ended, [(front.id, Outcome::Done), (open.id, Outcome::NotDone)]);
    assert!(!format!("{:?}", rows.written).contains("Window"), "no window title");
}

#[test]
fn a_record_that_cannot_be_written_stops_the_work() {
    let mut r = on();
    r.record.0.lock().unwrap().broken = true;
    let open = r.open("File");
    assert_eq!(r.clear(&open), Err(Refusal::NotRecorded));
    assert!(r.desk.acts().is_empty());

    // A row that cannot be completed ends the session.
    let mut r = on();
    r.waiting_next(r.open("File"));
    r.record.0.lock().unwrap().broken_after = true;
    assert_eq!(r.run(), Some(Ok(Done::Did)));
    assert_eq!(*r.s.state(), State::Off);
    assert_eq!(r.s.notice(), Some(&Refusal::RecordIncomplete));
}

#[test]
fn a_look_has_an_asker_and_a_time_limit() {
    let mut r = on();
    r.s.pause();
    assert_eq!(r.s.look(&r.desk, Asker::Model), Err(Refusal::Waiting));
    assert_eq!(r.s.look(&r.desk, Asker::Owner), Ok(()));

    let mut r = on();
    r.clock.advance(secs(15 * 60));
    assert_eq!(r.s.look(&r.desk, Asker::Owner), Err(Refusal::TimeUp));
    assert_eq!(*r.s.state(), State::Off);

    let mut r = on();
    let open = r.open("File");
    r.clock.advance(secs(15 * 60));
    assert_eq!(r.ask(open), Err(Refusal::TimeUp));
    assert_eq!(*r.s.state(), State::Off);
}

#[test]
fn a_cut_look_does_not_take_a_target_by_name() {
    let mut r = on();
    r.desk.change(|w| w.cut = true);
    r.look();
    let named = Target::Named { exe: EXE.into(), kind: Kind::Menu, name: "File".into() };
    assert_eq!(r.clear(&Step::Open { target: named }), Err(Refusal::Changed));
    // One seen element is still itself.
    let open = r.open("File");
    assert_eq!(r.clear(&open), Ok(()));
}

#[test]
fn the_first_reason_a_session_ended_with_stays() {
    let mut r = on();
    r.s.end(Some(Refusal::RecordIncomplete));
    r.s.end(Some(Refusal::NotSeen));
    r.s.end(None);
    assert_eq!(r.s.notice(), Some(&Refusal::RecordIncomplete));

    // Also when the window brought forward does not come.
    let mut r = on();
    r.desk.change(|w| w.front_refused = true);
    r.ask(r.open("File")).unwrap();
    r.record.0.lock().unwrap().broken_after = true;
    r.sign(SignAnswer::Continue).unwrap();
    assert_eq!(*r.s.state(), State::Off);
    assert_eq!(r.s.notice(), Some(&Refusal::RecordIncomplete));
}

#[test]
fn a_waiting_step_is_refused_after_a_newer_look() {
    let mut r = on();
    r.ask(r.open("File")).unwrap();
    r.look();
    r.sign(SignAnswer::Continue).unwrap();
    r.go();
    assert_eq!(r.run(), Some(Err(Refusal::StaleLook)));
    assert!(r.did().is_empty());
}

#[test]
fn stale_look_ref_is_refused_even_when_identical_element_exists() {
    // Missing look fails closed with StaleLook for any element-targeted step.
    let mut r_no_look = rig();
    r_no_look.s.arm(vec![notepad()], Limits::default()).unwrap();
    r_no_look.sign(SignAnswer::Start).unwrap();
    r_no_look.go();
    assert!(r_no_look.s.newest_look().is_none());
    let missing_look_step = Step::Open { target: Target::Seen { look: 1, el: "e1".into() } };
    assert_eq!(r_no_look.clear(&missing_look_step), Err(Refusal::StaleLook));

    // (a) Element ref from generation N works while current_look.number == N.
    let mut r = on();
    let gen_n = r.s.newest_look().unwrap().number;
    assert!(gen_n >= 1);
    let el_n = r.seen("File");
    let Target::Seen { look: ref_gen, el: ref_short } = el_n.clone() else {
        panic!("expected Target::Seen");
    };
    assert_eq!(ref_gen, gen_n);
    let open_n = Step::Open { target: el_n.clone() };
    assert_eq!(r.clear(&open_n), Ok(()));
    let snapshot_before = r.s.newest_look().unwrap().elements.clone();

    // (b) Taking a new look advances generation strictly to N + 1.
    r.look();
    let gen_n_plus_1 = r.s.newest_look().unwrap().number;
    assert_eq!(gen_n_plus_1, gen_n + 1);
    let snapshot_after = r.s.newest_look().unwrap().elements.clone();
    assert_eq!(snapshot_before, snapshot_after, "elements are identical across looks");

    // (c) Reusing the old element ref from generation N is strictly refused
    //     with Refusal::StaleLook even though an identical element exists.
    assert_eq!(r.clear(&open_n), Err(Refusal::StaleLook));

    // Also generation 0 and a future generation fail closed with StaleLook.
    let zero_ref = Step::Open { target: Target::Seen { look: 0, el: ref_short.clone() } };
    let future_ref =
        Step::Open { target: Target::Seen { look: gen_n_plus_1 + 5, el: ref_short.clone() } };
    assert_eq!(r.clear(&zero_ref), Err(Refusal::StaleLook));
    assert_eq!(r.clear(&future_ref), Err(Refusal::StaleLook));

    // Re-targeting with the current generation N + 1 succeeds.
    let open_n_plus_1 = Step::Open { target: Target::Seen { look: gen_n_plus_1, el: ref_short } };
    assert_eq!(r.clear(&open_n_plus_1), Ok(()));
}

/// `Cleared`, the proof of a real hand, the state On, a yes and the act each
/// have one place. The compiler holds the first two through
/// private fields; a binary crate runs no doc tests, so this reads the source.
#[test]
fn cleared_the_real_hand_on_the_run_and_the_act_each_have_one_place() {
    let making = concat!("Cleared", " {");
    let proofs = [concat!("RealInput", "("), concat!("RealInput", "::new("), concat!("RealInput", " {")];
    // A yes is given in one method and turned into running steps in one call:
    // each of those two names has its definition and one caller.
    let counted = [
        concat!("self.state = State::", "On;"),
        concat!("desk.", "act("),
        concat!("self.", "hand_back("),
        concat!("Waiting", " {"),
        concat!(".run", " = "),
        concat!(".run", " = None"),
        concat!("mark_", "yes("),
        concat!("still_", "fits("),
        concat!("Run::", "approved("),
        concat!("answer_", "yes("),
        concat!("take_", "card("),
        concat!("Pending::", "Card("),
        concat!("take_next_", "card("),
    ];
    let mut places = [0; 13];
    let mut owner = 0;
    for (file, text) in sources() {
        if file != "gate.rs" {
            assert!(!text.contains(making), "{file} builds a Cleared");
        }
        if file != "watch.rs" {
            for proof in proofs {
                assert!(!text.contains(proof), "{file} makes the proof of a real hand");
            }
        }
        // Counted in the product code and the stand-ins; tests may call these.
        if !file.ends_with("_tests.rs") {
            for (place, word) in places.iter_mut().zip(counted) {
                *place += text.matches(word).count();
            }
            if file != "rig.rs" {
                owner += text.matches(concat!("Asker::", "Owner")).count();
            }
        }
    }
    // Each of the four reads who asked; none says that the owner asks.
    assert_eq!(owner, 4);
    // One call of the hand-back; the waiting step is declared and made once.
    let [on, act, back, waiting, run, dropped, mark, fits, approved, yes, taken, cards, next] = places;
    // A card is taken out for its yes, or for a no that takes the yes back,
    // and each place that names a card is one of these twelve. The twelfth only
    // reads the id of the waiting card, for the sign's buttons.
    assert_eq!((yes, taken, cards, next), (2, 2, 12, 2));
    assert_eq!((on, act, back, waiting), (1, 1, 1, 2));
    assert_eq!((mark, fits, approved), (2, 2, 1));
    assert_eq!(run - dropped, 2, "a list starts running only at the end of a hand-back");
    let gate = include_str!("gate.rs");
    assert!(gate.lines().any(|l| l.trim_end() == "    _private: (),"));
    // Clearing and acting are reached only through `Gate::step`.
    assert!(gate.lines().any(|l| l.trim_end() == "    fn clear("));
    assert!(gate.lines().any(|l| l.starts_with("fn perform(")));
    let session = include_str!("session.rs");
    assert!(session.lines().any(|l| l.starts_with("    fn hand_back(")));
    let watch = include_str!("watch.rs");
    let maker = "    fn new(answer: SignAnswer, at: Instant) -> Self {";
    assert!(watch.lines().any(|l| l.trim_end() == maker), "the maker is private");
}
