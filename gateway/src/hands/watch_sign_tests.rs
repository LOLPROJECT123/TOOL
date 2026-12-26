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
    assert_eq!(height(100, 1_000, 96), 124);
    assert_eq!(height(100, 1_000, 192), 148);
    assert_eq!(height(900, 1_000, 96), 400, "at most two fifths of the screen");
}
