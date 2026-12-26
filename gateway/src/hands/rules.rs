//! Free or ask, decided from what Windows reports about the element, never by
//! a model. Also the checks on text to type and the words a card uses.
//!
//! For a key, the element is the one that has the cursor.

use super::types::{Element, Key, Kind, Refusal, Spot, Step};

pub const MAX_TEXT: usize = 2000;
const MAX_NAME: usize = 200;

/// Names with these words get a red card of their own. A hint: it does not see
/// icons or other languages.
pub const RED_WORDS: &[&str] = &[
    "send", "delete", "remove", "buy", "pay", "order", "submit", "publish", "post", "sign", "transfer",
    "format", "erase", "reset", "uninstall", "purchase", "checkout", "discard", "overwrite", "confirm",
    "share", "upload", "forward", "reply", "accept", "empty", "clear", "wipe", "trash", "install", "run",
    "allow", "agree", "subscribe",
];

const COPY_KEYS: &[&str] = &["ctrl+c", "ctrl+x", "ctrl+v", "ctrl+insert", "shift+insert", "shift+delete"];

/// How a card draws a line break and a tab.
pub const BREAK_SIGN: char = '\u{23CE}';
pub const TAB_SIGN: char = '\u{21E5}';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    Free,
    /// Needs a yes; may be part of a list on one card.
    InList,
    /// Needs a yes on a card of its own.
    Alone,
    /// Not done at all.
    Never,
}

fn words(name: &str) -> Vec<String> {
    name.replace('&', "")
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn red(name: &str) -> bool {
    words(name).iter().any(|w| RED_WORDS.iter().any(|red| w.starts_with(red)))
}

fn copies(name: &str) -> bool {
    let compact = name.to_lowercase().replace(' ', "");
    words(name).iter().any(|w| matches!(w.as_str(), "copy" | "cut" | "paste"))
        || COPY_KEYS.iter().any(|k| compact.contains(k))
}

/// A name that a card cannot show as it is: characters that do not show, or
/// more than it has room for.
fn unshowable(name: &str) -> bool {
    name.chars().any(hidden) || name.chars().count() > MAX_NAME
}

/// Nothing to go by: no name, an unknown kind or a name not shown as it is.
fn unclear(element: &Element) -> bool {
    element.kind == Kind::Other || element.name.trim().is_empty() || unshowable(&element.name)
}

/// What a scroll does does not depend on the name, and most areas that scroll
/// have none.
fn unclear_to_scroll(element: &Element) -> bool {
    element.kind == Kind::Other || unshowable(&element.name)
}

/// Enter and Space press whatever has the cursor.
fn presses(key: Key) -> bool {
    matches!(key, Key::Enter | Key::Space)
}

/// Whether the card for this step is red.
pub fn red_step(step: &Step, element: Option<&Element>) -> bool {
    match (step, element) {
        (Step::Front { .. }, _) => false,
        (Step::Key { key, .. }, focused) => {
            *key == Key::Delete
                || (presses(*key) && focused.map_or(true, |e| unclear(e) || red(&e.name)))
        }
        (Step::Scroll { .. }, Some(e)) => unclear_to_scroll(e) || red(&e.name),
        (_, Some(e)) => unclear(e) || red(&e.name),
        (_, None) => true,
    }
}

pub fn needs_yes(step: &Step, element: Option<&Element>) -> Ask {
    match step {
        Step::Front { .. } => return Ask::Free,
        // Enter and Space do what pressing the element does.
        Step::Key { key, .. } if presses(*key) && element.is_some_and(|e| copies(&e.name)) => return Ask::Never,
        Step::Key { key, .. } if presses(*key) || *key == Key::Delete => return Ask::Alone,
        Step::Key { .. } => return Ask::InList,
        Step::Click { at: Spot::Point(_) } => return Ask::Alone,
        _ => {}
    }
    let Some(e) = element else { return Ask::Alone };
    if copies(&e.name) {
        return Ask::Never;
    }
    let scrolls = matches!(step, Step::Scroll { .. });
    let vague = if scrolls { unclear_to_scroll(e) } else { unclear(e) };
    if vague || red(&e.name) {
        return Ask::Alone;
    }
    let free_if = |yes: bool| if yes { Ask::Free } else { Ask::Alone };
    match step {
        Step::Scroll { .. } => free_if(e.can.scroll),
        Step::Open { .. } => free_if(e.expands_only),
        Step::Tab { .. } => free_if(e.kind == Kind::Tab),
        Step::Focus { .. } => free_if(e.kind == Kind::TextField),
        Step::Press { .. } | Step::Select { .. } => Ask::InList,
        Step::Type { .. } if e.kind == Kind::TextField => Ask::InList,
        _ => Ask::Alone,
    }
}

/// Characters that do not show, or that change the reading order.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
            | '\u{180B}'..='\u{180F}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}' | '\u{2800}' | '\u{3164}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}'
            | '\u{FFA0}' | '\u{FFF0}'..='\u{FFFD}' | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
            // Private use: no agreed shape.
            | '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}')
}

pub fn text_problem(text: &str) -> Option<Refusal> {
    if text.chars().count() > MAX_TEXT {
        return Some(Refusal::TextTooLong);
    }
    if text.chars().any(|c| c != '\n' && c != '\t' && hidden(c)) {
        return Some(Refusal::HiddenCharacters);
    }
    // What a card shows has to be what gets typed.
    text.contains([BREAK_SIGN, TAB_SIGN]).then_some(Refusal::MarkSigns)
}

/// A name from the screen as a card shows it: one line, cut at 200 characters.
pub fn shown_name(name: &str) -> String {
    name.chars().take(MAX_NAME).map(|c| if hidden(c) { '\u{FFFD}' } else { c }).collect()
}

fn kind_word(kind: Kind) -> &'static str {
    match kind {
        Kind::Button => "button",
        Kind::Link => "link",
        Kind::MenuEntry => "menu entry",
        Kind::Menu => "menu",
        Kind::Tab => "tab",
        Kind::TextField => "text field",
        Kind::PasswordField => "password field",
        Kind::Tick => "tick box",
        Kind::Radio => "radio button",
        Kind::ListItem => "list item",
        Kind::TreeItem => "tree item",
        Kind::Text => "text",
        Kind::Pane => "area",
        Kind::Other => "element",
    }
}

/// One step in plain words. `element` supplies the kind and exact name; for a
/// key it is where the key goes.
pub fn describe(step: &Step, element: Option<&Element>, app: &str) -> String {
    let what = element.map_or_else(
        || "element".to_string(),
        |e| format!("{} '{}'", kind_word(e.kind), shown_name(&e.name)),
    );
    match step {
        Step::Front { .. } => format!("bring {app} to the front"),
        Step::Scroll { dir, .. } => format!("scroll {} in {what}", format!("{dir:?}").to_lowercase()),
        Step::Open { .. } => format!("open {what}"),
        Step::Tab { .. } => format!("switch to {what}"),
        Step::Focus { .. } => format!("put the cursor into {what}"),
        Step::Press { .. } => format!("press {what}"),
        Step::Type { text, .. } => format!(
            "type into {what} (Text to type: {} characters): {}",
            text.chars().count(),
            text.replace('\n', &BREAK_SIGN.to_string()).replace('\t', &TAB_SIGN.to_string())
        ),
        Step::Select { .. } => format!("select {what}"),
        Step::Key { key, .. } if element.is_some() => format!("press the key {key:?} on {what}"),
        Step::Key { key, .. } => format!("press the key {key:?}"),
        Step::Click { at: Spot::Point(p) } => format!("click at {}, {}", p.x, p.y),
        Step::Click { .. } => format!("click {what}"),
    }
}
