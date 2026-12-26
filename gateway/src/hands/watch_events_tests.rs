use super::*;

const TAG: usize = 0x1234_5679;

#[test]
fn a_key_message_says_only_down_or_up() {
    for (message, what) in [(0x100, What::KeyDown), (0x104, What::KeyDown), (0x101, What::KeyUp), (0x105, What::KeyUp)] {
        assert_eq!(keyboard(message, false, 0, TAG).unwrap().what, what, "{message:#x}");
    }
    assert!(keyboard(0x102, false, 0, TAG).is_none());
}

#[test]
fn a_mouse_message_reads_as_what_it_was() {
    for (message, what) in [
        (0x200, Some(What::Move { x: 3, y: 4 })),
        (0x201, Some(What::ButtonDown { x: 3, y: 4 })),
        (0x202, Some(What::ButtonUp { x: 3, y: 4 })),
        (0x204, Some(What::Touch)),
        (0x207, Some(What::Touch)),
        (0x20B, Some(What::Touch)),
        (0x20A, Some(What::Wheel)),
        (0x20E, Some(What::Wheel)),
        (0x205, None),
    ] {
        assert_eq!(mouse(message, 3, 4, false, 0, TAG).map(|e| e.what), what, "{message:#x}");
    }
    // Made from a finger or a pen, whatever the message says.
    for extra in [0xFF51_5700, 0xFF51_5780, 0xFF51_57FF] {
        assert_eq!(mouse(0x201, 3, 4, true, extra, TAG).unwrap().what, What::Touch, "{extra:#x}");
    }
}

#[test]
fn only_sent_input_with_the_sessions_number_is_tools_own() {
    for (injected, extra, ours) in [(true, TAG, true), (true, TAG + 2, false), (false, TAG, false), (true, 0, false)] {
        assert_eq!(keyboard(0x100, injected, extra, TAG).unwrap().ours, ours, "{injected} {extra:#x}");
        assert_eq!(mouse(0x200, 0, 0, injected, extra, TAG).unwrap().ours, ours, "{injected} {extra:#x}");
    }
    assert_eq!(session_tag(0), 1);
    assert_eq!(session_tag(42), 43);
    let tag = session_tag(0xFF51_5700);
    let own = mouse(0x200, 0, 0, true, tag, tag).unwrap();
    assert_eq!((own.ours, own.what), (true, What::Move { x: 0, y: 0 }), "it does not read as a touch");
}

#[test]
fn input_the_hooks_missed_is_told_after_two_beats() {
    let mut runs = 0;
    assert!(!went_unseen(&mut runs, 1_150, 1_000), "close enough");
    assert_eq!(runs, 0);
    assert!(!went_unseen(&mut runs, 1_151, 1_000), "once");
    assert!(went_unseen(&mut runs, 1_151, 1_000), "twice running");
    assert!(!went_unseen(&mut runs, 900, 1_000), "the hooks saw it after all");
    assert!(!went_unseen(&mut runs, 1_151, 1_000), "from the start again");
    // Across the point where the count starts again from zero.
    let mut runs = 1;
    assert!(went_unseen(&mut runs, 100, u32::MAX - 100));
    assert!(!went_unseen(&mut runs, u32::MAX - 100, 100));
}
