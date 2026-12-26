use super::*;

#[test]
fn the_systems_messages_that_end_a_session() {
    for (message, wparam, halt) in [
        (0x2B1, 7, Some(Halt::Locked)),
        (0x2B1, 2, Some(Halt::Switched)),
        (0x2B1, 3, Some(Halt::Switched)),
        (0x2B1, 6, Some(Halt::Switched)),
        (0x2B1, 9, Some(Halt::Switched)),
        (0x2B1, 8, None),
        (0x218, 4, Some(Halt::Slept)),
        (0x218, 6, Some(Halt::Slept)),
        (0x218, 7, Some(Halt::Slept)),
        (0x218, 18, Some(Halt::Slept)),
        (0x218, 10, None),
        (0x16, 1, Some(Halt::Switched)),
        (0x16, 0, None),
        (0x200, 7, None),
    ] {
        assert_eq!(system_halt(message, wparam), halt, "{message:#x} {wparam}");
    }
    assert!(!slept(2_999));
    assert!(slept(3_000));
}

#[test]
fn a_lock_or_sleep_after_a_switched_screen_is_the_reason() {
    for (first, then, holds_then) in [
        (Halt::Switched, Halt::Locked, Halt::Locked),
        (Halt::Switched, Halt::Slept, Halt::Slept),
        (Halt::Switched, Halt::StopKey, Halt::Switched),
        (Halt::Locked, Halt::Switched, Halt::Locked),
        (Halt::Locked, Halt::Slept, Halt::Locked),
        (Halt::StopKey, Halt::Locked, Halt::StopKey),
        (Halt::Slept, Halt::Locked, Halt::Slept),
    ] {
        assert_eq!(holds(None, first), first);
        assert_eq!(holds(Some(first), then), holds_then, "{first:?} then {then:?}");
    }
}

#[test]
fn the_sign_follows_the_scaling_and_its_text() {
    assert_eq!((scaled(WIDTH, 96), scaled(WIDTH, 144), scaled(FONT_HEIGHT, 192), scaled(12, 0)), (720, 1080, 36, 12));
    assert_eq!(height(100, 1_000, 96), 172);
    assert_eq!(height(100, 1_000, 192), 244);
    assert_eq!(height(900, 1_000, 96), 400, "at most two fifths of the screen");
    assert_eq!(room(height(100, 1_000, 192), 192), 100);
}

#[test]
fn nothing_starts_without_reports_of_touch() {
    assert_eq!(touch_watched(true), Ok(()));
    assert_eq!(touch_watched(false), Err(Refusal::NoTouchReports));
}

fn view(yes: Option<SignAnswer>, no: Option<SignAnswer>) -> SignView {
    SignView { status: "Waiting".into(), lines: vec![], yes, no }
}

#[test]
fn a_card_not_wholly_on_the_screen_has_no_yes() {
    let id = Uuid::new_v4();
    let card = view(Some(SignAnswer::Yes(id)), Some(SignAnswer::No(id)));
    let answers =
        |v: &SignView, whole| buttons(v, 300, whole, 96).iter().map(|b| b.answer).collect::<Vec<_>>();
    assert_eq!(answers(&card, true), [SignAnswer::Yes(id), SignAnswer::No(id), SignAnswer::End]);
    assert_eq!(answers(&card, false), [SignAnswer::No(id), SignAnswer::End]);
    let paused = view(Some(SignAnswer::Continue), None);
    assert_eq!(answers(&paused, false), [SignAnswer::Continue, SignAnswer::End]);
    assert_eq!(answers(&view(None, None), true), [SignAnswer::End]);
}

#[test]
fn a_place_is_on_one_button_or_on_none() {
    let id = Uuid::new_v4();
    let card = view(Some(SignAnswer::Yes(id)), Some(SignAnswer::No(id)));
    let shown = buttons(&card, 300, true, 96);
    // Each keeps its place whatever else is offered.
    assert_eq!(shown.iter().map(|b| b.area.x).collect::<Vec<_>>(), [12, 244, 476]);
    assert_eq!(buttons(&view(None, None), 300, true, 96)[0].area.x, 476);
    let doubled = buttons(&card, 600, true, 192);
    assert_eq!((doubled[1].area.x, doubled[1].area.y, doubled[1].area.width), (488, 504, 440));

    let at = |x, y| button_at(&shown, x, y).map(|b| b.answer);
    assert_eq!(at(12, 252), Some(SignAnswer::Yes(id)));
    assert_eq!(at(231, 287), Some(SignAnswer::Yes(id)));
    assert_eq!(at(244, 260), Some(SignAnswer::No(id)));
    for (x, y) in [(11, 260), (232, 260), (100, 251), (100, 288)] {
        assert_eq!(at(x, y), None, "{x} {y}");
    }
}
