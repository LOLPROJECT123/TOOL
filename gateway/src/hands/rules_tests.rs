use super::rules::{describe, needs_yes, red, red_step, shown_name, text_problem, Ask, RED_WORDS};
use super::samples::*;
use super::types::*;

fn seen() -> Target {
    Target::Seen { look: 1, el: "e1".into() }
}

fn key(key: Key) -> Step {
    Step::Key { window: 1, key }
}

#[test]
fn free_or_ask_follows_the_table() {
    let el = |kind, name| element(1, kind, name);
    let dir = Dir::Down;
    let scroll = || Step::Scroll { target: seen(), dir };
    let cases: Vec<(Step, Option<Element>, Ask)> = vec![
        (Step::Front { window: 1 }, None, Ask::Free),
        (scroll(), Some(el(Kind::Pane, "Page")), Ask::Free),
        (scroll(), Some(el(Kind::Pane, " ")), Ask::Free),
        (scroll(), Some(el(Kind::Other, "Page")), Ask::Alone),
        (scroll(), Some(el(Kind::Pane, "Pa\u{200B}ge")), Ask::Alone),
        (scroll(), None, Ask::Alone),
        (Step::Open { target: seen() }, Some(el(Kind::Menu, "File")), Ask::Free),
        (Step::Open { target: seen() }, Some(el(Kind::Button, "More")), Ask::Alone),
        (Step::Open { target: seen() }, Some(el(Kind::Menu, "")), Ask::Alone),
        (Step::Tab { target: seen() }, Some(el(Kind::Tab, "Home")), Ask::Free),
        (Step::Focus { target: seen() }, Some(el(Kind::TextField, "Name")), Ask::Free),
        (Step::Type { target: seen(), text: "a".into() }, Some(el(Kind::TextField, "Name")), Ask::InList),
        (Step::Press { target: seen() }, Some(el(Kind::Button, "OK")), Ask::InList),
        (Step::Press { target: seen() }, Some(el(Kind::Tick, "Wrap")), Ask::InList),
        (Step::Select { target: seen() }, Some(el(Kind::ListItem, "Mail")), Ask::InList),
        (key(Key::Tab), None, Ask::InList),
        (key(Key::Enter), Some(el(Kind::Button, "OK")), Ask::Alone),
        (key(Key::Space), None, Ask::Alone),
        (key(Key::Delete), None, Ask::Alone),
        (Step::Click { at: Spot::Point(Point { x: 1, y: 1 }) }, None, Ask::Alone),
        (Step::Press { target: seen() }, Some(el(Kind::Other, "Thing")), Ask::Alone),
        (Step::Press { target: seen() }, Some(el(Kind::Button, "&Send all")), Ask::Alone),
        (Step::Press { target: seen() }, Some(el(Kind::Button, "De\u{200B}lete")), Ask::Alone),
        (Step::Press { target: seen() }, Some(el(Kind::Button, &"a".repeat(201))), Ask::Alone),
        (Step::Press { target: seen() }, Some(el(Kind::MenuEntry, "Paste special")), Ask::Never),
        (Step::Press { target: seen() }, Some(el(Kind::MenuEntry, "Again Ctrl+V")), Ask::Never),
    ];
    for (step, element, ask) in cases {
        assert_eq!(needs_yes(&step, element.as_ref()), ask, "{step:?} {element:?}");
    }
}

#[test]
fn enter_and_space_never_press_a_copy_cut_or_paste_entry() {
    for name in ["Copy", "Cut", "Paste", "Again Ctrl+V"] {
        let entry = element(1, Kind::MenuEntry, name);
        for k in [Key::Enter, Key::Space] {
            assert_eq!(needs_yes(&key(k), Some(&entry)), Ask::Never, "{k:?} {name}");
        }
        // Moving on from it presses nothing.
        assert_eq!(needs_yes(&key(Key::Tab), Some(&entry)), Ask::InList, "{name}");
    }
}

#[test]
fn a_scroll_is_free_only_where_the_element_scrolls_itself() {
    let scroll = Step::Scroll { target: seen(), dir: Dir::Down };
    let mut page = element(1, Kind::Pane, "Page");
    assert_eq!(needs_yes(&scroll, Some(&page)), Ask::Free);
    page.can.scroll = false;
    assert_eq!(needs_yes(&scroll, Some(&page)), Ask::Alone);
}

#[test]
fn red_names_keys_and_what_is_unclear() {
    for word in RED_WORDS {
        assert!(red(&format!("{word} now")), "{word}");
    }
    // A longer form of a word counts too.
    for name in ["Payments", "Sending", "Signed out"] {
        assert!(red(name), "{name}");
    }
    for name in ["Wipe", "Trash", "Install", "Run", "Allow", "I agree", "Subscribe"] {
        assert!(red(name), "{name}");
    }
    assert!(!red("Save"));
    let el = |kind, name| element(1, kind, name);
    let press = Step::Press { target: seen() };
    let scroll = Step::Scroll { target: seen(), dir: Dir::Up };
    let cases: Vec<(Step, Option<Element>, bool)> = vec![
        (press.clone(), Some(el(Kind::Button, "Save")), false),
        (press.clone(), Some(el(Kind::Button, "")), true),
        (press.clone(), Some(el(Kind::Button, "De\u{200B}lete")), true),
        (scroll.clone(), Some(el(Kind::Pane, "")), false),
        (scroll, Some(el(Kind::Other, "")), true),
        (key(Key::Delete), Some(el(Kind::Button, "OK")), true),
        (key(Key::Enter), Some(el(Kind::Button, "OK")), false),
        (key(Key::Enter), Some(el(Kind::Button, "Send")), true),
        (key(Key::Space), Some(el(Kind::Button, "")), true),
        (key(Key::Enter), None, true),
        (key(Key::Tab), None, false),
        (Step::Front { window: 1 }, None, false),
    ];
    for (step, element, expected) in cases {
        assert_eq!(red_step(&step, element.as_ref()), expected, "{step:?} {element:?}");
    }
}

/// So a red step never goes into a list.
#[test]
fn a_red_step_always_needs_a_card_of_its_own() {
    let target = seen;
    let steps = [
        Step::Front { window: 1 },
        Step::Scroll { target: target(), dir: Dir::Down },
        Step::Open { target: target() },
        Step::Tab { target: target() },
        Step::Focus { target: target() },
        Step::Press { target: target() },
        Step::Type { target: target(), text: "a".into() },
        Step::Select { target: target() },
        Step::Click { at: Spot::Target(target()) },
        Step::Click { at: Spot::Point(Point { x: 1, y: 1 }) },
        key(Key::Enter),
        key(Key::Space),
        key(Key::Delete),
        key(Key::Tab),
    ];
    let kinds = [Kind::Button, Kind::Menu, Kind::Pane, Kind::Tab, Kind::TextField, Kind::Other];
    let names = ["", "OK", "Delete", "Copy", "De\u{200B}lete"];
    let mut elements: Vec<Option<Element>> = vec![None];
    elements.extend(kinds.iter().flat_map(|k| names.iter().map(|n| Some(element(1, *k, n)))));
    for step in &steps {
        for element in &elements {
            if red_step(step, element.as_ref()) {
                let ask = needs_yes(step, element.as_ref());
                assert!(matches!(ask, Ask::Alone | Ask::Never), "{step:?} {element:?} {ask:?}");
            }
        }
    }
}

#[test]
fn text_with_characters_that_do_not_show_is_refused() {
    for text in [
        "a\u{200B}b",
        "a\u{202E}b",
        "a\rb",
        "a\u{7}b",
        "a\u{FEFF}",
        "a\u{2800}b",
        "a\u{FFFC}",
        "a\u{FFFD}",
        "a\u{E000}",
        "a\u{F8FF}",
        "a\u{F0000}",
        "a\u{10FFFD}",
    ] {
        assert_eq!(text_problem(text), Some(Refusal::HiddenCharacters), "{text:?}");
    }
    for text in ["a\u{23CE}b", "a\u{21E5}b"] {
        assert_eq!(text_problem(text), Some(Refusal::MarkSigns), "{text:?}");
    }
    assert_eq!(text_problem("two\nlines\tand a tab"), None);
    assert_eq!(text_problem(&"a".repeat(2000)), None);
    assert_eq!(text_problem(&"a".repeat(2001)), Some(Refusal::TextTooLong));
}

#[test]
fn every_key_direction_and_kind_is_covered() {
    use Key::*;
    for k in [Tab, Esc, Backspace, Up, Down, Left, Right, Home, End, PageUp, PageDown] {
        assert_eq!(needs_yes(&key(k), None), Ask::InList, "{k:?}");
    }
    for k in [Enter, Space, Delete] {
        assert_eq!(needs_yes(&key(k), None), Ask::Alone, "{k:?}");
    }
    let pane = element(1, Kind::Pane, "Page");
    for (dir, word) in [(Dir::Up, "up"), (Dir::Down, "down"), (Dir::Left, "left"), (Dir::Right, "right")] {
        let scroll = Step::Scroll { target: seen(), dir };
        assert_eq!(describe(&scroll, Some(&pane), "Notepad"), format!("scroll {word} in area 'Page'"));
    }
    for (kind, word) in [
        (Kind::Button, "button"),
        (Kind::Link, "link"),
        (Kind::MenuEntry, "menu entry"),
        (Kind::Menu, "menu"),
        (Kind::Tab, "tab"),
        (Kind::TextField, "text field"),
        (Kind::PasswordField, "password field"),
        (Kind::Tick, "tick box"),
        (Kind::Radio, "radio button"),
        (Kind::ListItem, "list item"),
        (Kind::TreeItem, "tree item"),
        (Kind::Text, "text"),
        (Kind::Pane, "area"),
        (Kind::Other, "element"),
    ] {
        let select = Step::Select { target: seen() };
        assert_eq!(describe(&select, Some(&element(1, kind, "x")), "Notepad"), format!("select {word} 'x'"));
    }
    let ok = element(1, Kind::Button, "OK");
    let named = Target::Named { exe: EXE.into(), kind: Kind::Button, name: "OK".into() };
    let click = Step::Click { at: Spot::Target(named) };
    assert_eq!(needs_yes(&click, Some(&ok)), Ask::Alone);
    assert_eq!(describe(&click, Some(&ok), "Notepad"), "click button 'OK'");
}

#[test]
fn a_step_is_described_in_one_line() {
    assert_eq!(shown_name("a\nb"), "a\u{FFFD}b");
    assert_eq!(shown_name(&"a".repeat(300)).len(), 200);
    let field = element(1, Kind::TextField, "File name");
    let typing = Step::Type { target: seen(), text: "a\nb\tc".into() };
    assert_eq!(
        describe(&typing, Some(&field), "Notepad"),
        "type into text field 'File name' (Text to type: 5 characters): a\u{23CE}b\u{21E5}c"
    );
    let button = element(2, Kind::Button, "OK");
    assert_eq!(describe(&key(Key::Enter), Some(&button), "Notepad"), "press the key Enter on button 'OK'");
    assert_eq!(describe(&Step::Front { window: 1 }, None, "Notepad"), "bring Notepad to the front");
}
