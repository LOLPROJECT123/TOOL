//! Plain data used by the rules: windows, what is read from them, the steps
//! that can be asked for, and the fixed sentences the owner is told.

use super::rules::shown_name;
use super::state::SignAnswer;
use std::fmt;
use std::path::{Path, PathBuf};

/// One running program: its process id, when that process started and the
/// program file. All three must match for two values to mean the same program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRef {
    pub pid: u32,
    pub started: u64,
    pub exe: PathBuf,
}

/// The privilege level of a window's program, compared with TOOL's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ours,
    Higher,
    /// Could not be read. Treated as higher.
    Unknown,
}

/// Whether a window belongs to TOOL itself: its process, that process's
/// parents or its children, told by process id and start time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ours {
    No,
    Yes,
    /// Could not be told. The window is not controlled.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowRef {
    pub id: u64,
    pub app: AppRef,
    pub class: String,
    pub title: String,
    pub level: Level,
    pub ours: Ours,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Button,
    Link,
    MenuEntry,
    Menu,
    Tab,
    TextField,
    PasswordField,
    Tick,
    Radio,
    ListItem,
    TreeItem,
    Text,
    Pane,
    Other,
}

/// What an element offers to do by itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Can {
    pub invoke: bool,
    pub toggle: bool,
    pub select: bool,
    pub set_value: bool,
    pub scroll: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn centre(&self) -> Point {
        Point { x: self.x + self.width / 2, y: self.y + self.height / 2 }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    /// The id the newest look gave it, such as "e17".
    pub short: String,
    pub runtime_id: Vec<i32>,
    pub kind: Kind,
    pub name: String,
    pub automation_id: String,
    pub enabled: bool,
    pub on_screen: bool,
    pub password: bool,
    /// It only opens and closes (a menu, a drop-down, a tree branch).
    pub expands_only: bool,
    pub can: Can,
    pub rect: Rect,
    /// `WindowRef::id` of the window it is in.
    pub window: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

/// Plain keys only. There are no key combinations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Enter,
    Tab,
    Esc,
    Space,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
}

/// What a step is aimed at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// An element of one particular look.
    Seen { look: u64, el: String },
    /// Exactly one element of this program with this kind and name, found when
    /// the step's turn comes.
    Named { exe: PathBuf, kind: Kind, name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spot {
    Target(Target),
    Point(Point),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Front { window: u64 },
    Scroll { target: Target, dir: Dir },
    Open { target: Target },
    Tab { target: Target },
    Focus { target: Target },
    Press { target: Target },
    Type { target: Target, text: String },
    Select { target: Target },
    /// A key goes to whatever has the cursor in this window.
    Key { window: u64, key: Key },
    Click { at: Spot },
}

impl Step {
    pub fn target(&self) -> Option<&Target> {
        match self {
            Step::Scroll { target, .. }
            | Step::Open { target }
            | Step::Tab { target }
            | Step::Focus { target }
            | Step::Press { target }
            | Step::Type { target, .. }
            | Step::Select { target }
            | Step::Click { at: Spot::Target(target) } => Some(target),
            Step::Front { .. } | Step::Key { .. } | Step::Click { at: Spot::Point(_) } => None,
        }
    }

    /// The same step aimed at `new`. Steps without a target stay as they are.
    pub fn aimed_at(&self, new: Target) -> Step {
        let mut step = self.clone();
        match &mut step {
            Step::Scroll { target, .. }
            | Step::Open { target }
            | Step::Tab { target }
            | Step::Focus { target }
            | Step::Press { target }
            | Step::Type { target, .. }
            | Step::Select { target }
            | Step::Click { at: Spot::Target(target) } => *target = new,
            Step::Front { .. } | Step::Key { .. } | Step::Click { at: Spot::Point(_) } => {}
        }
        step
    }
}

/// What was read from the named programs' windows at one time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    /// Given by the session (monotonic generation); a step must name the newest one.
    pub number: u64,
    pub windows: Vec<WindowRef>,
    pub elements: Vec<Element>,
    /// The look was cut off at its size limit.
    pub cut: bool,
}

/// How an act ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Done {
    Did,
    /// Handed to the app, which has not answered. Never sent again.
    Unconfirmed,
    /// The result of `Step::Front`.
    Front { came: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeskError {
    Gone,
    Changed,
    Covered,
    NotInFront,
    OtherDesktop,
    NotAnswering,
    /// TOOL's own input did not reach the watch.
    NotSeen,
}

/// What the sign shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignView {
    pub status: String,
    pub lines: Vec<String>,
    /// What "go on with what the sign shows" answers, if there is anything.
    pub yes: Option<SignAnswer>,
    /// What refuses it.
    pub no: Option<SignAnswer>,
}

/// Why something is never controlled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Never {
    Terminal,
    Editor,
    StartsPrograms,
    PasswordManager,
    SignIn,
    Browser,
    OtherComputer,
    ScreenCapture,
    /// A window that holds another program's window.
    HostedApp,
    Itself,
    Administrator,
    Unknown,
}

impl Never {
    pub fn sentence(self) -> &'static str {
        match self {
            Never::Terminal => "TOOL does not control terminals: a terminal can run any program.",
            Never::Editor => "TOOL does not control editors that can run commands.",
            Never::StartsPrograms => "TOOL does not control windows that can start programs.",
            Never::PasswordManager => "TOOL does not control password managers.",
            Never::SignIn => "TOOL does not control sign-in or security windows.",
            Never::Browser => "TOOL does not control web browsers.",
            Never::OtherComputer => "TOOL does not control a window into another computer or phone.",
            Never::ScreenCapture => "TOOL does not control screen capture programs.",
            Never::HostedApp => "TOOL cannot tell yet which app is inside this window.",
            Never::Itself => "TOOL does not control itself.",
            Never::Administrator => "TOOL does not control windows that run as administrator.",
            Never::Unknown => "TOOL cannot tell what program this window belongs to, so it does not control it.",
        }
    }
}

/// Why something was not done. Each has one fixed sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Off,
    NeedsYes,
    Never(Never),
    NotNamed,
    StaleLook,
    Changed,
    Covered,
    Password,
    SaidNo,
    TimeUp,
    StepLimit,
    NotSeen,
    Waiting,
    UsingComputer,
    NeedsRealHand,
    HiddenCharacters,
    MarkSigns,
    TextTooLong,
    CopyPaste,
    OwnCard,
    CardSize,
    CardExpired,
    UnreadText,
    AlreadyOn,
    NoAnswer,
    FocusUnknown,
    NotRecorded,
    RecordIncomplete,
    StoppedByNo,
    NoStopKey,
    NoSign,
    NoTouchReports,
    AnswerKeys,
    EndedByStopKey,
    EndedLocked,
    EndedSlept,
    EndedSwitched,
    FellBehind,
    Administrator,
    RemoteSession,
    InUse,
    WatchStuck,
    /// The computer is named: "Mac", "Linux computer".
    NotBuiltHere(&'static str),
    FocusElsewhere(String),
    NotInFront(String),
    ClickToFront(String),
    OtherDesktop(String),
    NotAnswering(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fixed = match self {
            Refusal::Off => "Computer control is off.",
            Refusal::NeedsYes => "This step needs your yes.",
            Refusal::Never(never) => never.sentence(),
            Refusal::NotNamed => "This app was not named for this session.",
            Refusal::StaleLook => "This element came from an older look. TOOL has to look again.",
            Refusal::Changed => "The window changed. TOOL has to look again.",
            Refusal::Covered => "Another window is over it.",
            Refusal::Password => "This is a password field. TOOL does not read or fill those.",
            Refusal::SaidNo => "You said no to this step in this session.",
            Refusal::TimeUp => "The time for this session is up.",
            Refusal::StepLimit => "The limit of steps for this session is reached.",
            Refusal::NotSeen => "TOOL could not see its own input, so it could not have seen yours. Stopped.",
            Refusal::Waiting => "TOOL is waiting for you.",
            Refusal::UsingComputer => "Paused: you are using the computer.",
            Refusal::NeedsRealHand => "Starting computer control and saying yes need a real keyboard or mouse.",
            Refusal::HiddenCharacters => "This text contains characters that do not show. TOOL does not type it.",
            Refusal::MarkSigns => {
                "This text contains a sign TOOL uses to show a line break or a tab. TOOL does not type it."
            }
            Refusal::TextTooLong => "This text is too long for one step.",
            Refusal::CopyPaste => "TOOL does not copy, cut or paste.",
            Refusal::OwnCard => "This step needs a card of its own.",
            Refusal::CardSize => "A card holds 1 to 8 steps.",
            Refusal::CardExpired => "This card waited 2 minutes and is no longer good.",
            Refusal::UnreadText => "Read the whole text on the card first.",
            Refusal::AlreadyOn => "Computer control is already on.",
            Refusal::NoAnswer => "The app does not answer.",
            Refusal::FocusUnknown => "TOOL cannot tell where the cursor is, so it does not press the key.",
            Refusal::NotRecorded => "TOOL could not write its record, so it did not act.",
            Refusal::RecordIncomplete => "TOOL could not write how the step ended. Stopped.",
            Refusal::StoppedByNo => "Stopped. The step that was under way may have been done.",
            Refusal::NoStopKey => {
                "TOOL could not set up a stop key, so computer control is off. Another program may be using \
                 Ctrl+Alt+Esc and Ctrl+Alt+F12."
            }
            Refusal::NoSign => "TOOL could not show its sign, so computer control is off.",
            Refusal::NoTouchReports => "TOOL could not watch for touch and pen, so computer control is off.",
            Refusal::AnswerKeys => {
                "Another program uses Ctrl+Alt+Enter or Ctrl+Alt+Backspace, so TOOL could not be answered. \
                 Computer control stopped."
            }
            Refusal::EndedByStopKey => "Ended by your stop key.",
            Refusal::EndedLocked => "Ended: the screen was locked.",
            Refusal::EndedSlept => "Ended: the computer went to sleep.",
            Refusal::EndedSwitched => {
                "Ended: Windows showed its own permission or sign-in screen, or another user took over."
            }
            Refusal::FellBehind => "TOOL fell behind and could not keep watch, so computer control ended.",
            Refusal::Administrator => {
                "TOOL was started as administrator. Computer control stays off then, because Windows would \
                 let it reach administrator windows. Start TOOL normally."
            }
            Refusal::RemoteSession => "Computer control is off in a remote desktop session.",
            Refusal::InUse => {
                "Computer control is already in use by another TOOL on this computer, or another program is \
                 blocking it. Close the other TOOL and try again."
            }
            Refusal::WatchStuck => "TOOL's watch stopped answering. Close TOOL and start it again.",
            Refusal::NotBuiltHere(computer) => {
                return write!(
                    f,
                    "Computer control is only built for Windows so far. On this {computer} nothing is read and \
                     nothing is controlled."
                )
            }
            Refusal::FocusElsewhere(app) => return write!(f, "The cursor is not in {app}'s window."),
            Refusal::NotInFront(app) => return write!(f, "{app} is not in front."),
            Refusal::ClickToFront(app) => {
                return write!(
                    f,
                    "Click on {app}'s window to bring it to the front. TOOL goes on 1.5 seconds after you let go."
                )
            }
            Refusal::OtherDesktop(app) => return write!(f, "{app} is on another desktop."),
            Refusal::NotAnswering(app) => return write!(f, "{app} is not answering."),
        };
        f.write_str(fixed)
    }
}

pub const GOES_ON: &str = "TOOL goes on when you let go. Touching the mouse or keyboard holds it.";
pub const NOT_UNDOABLE: &str = "This may not be undoable.";

/// The words for an act the app took and has not answered.
pub fn unconfirmed_sentence(name: &str, app: &str) -> String {
    format!("TOOL pressed '{name}'. {app} took it and has not answered for 3 seconds. A dialog may be open.")
}

/// The program's file name in lower case, without ".exe". Both kinds of
/// separator are read on every system.
pub fn program_name(exe: &Path) -> String {
    let full = exe.to_string_lossy().to_lowercase();
    let file = full.rsplit(['\\', '/']).next().unwrap_or("");
    let file = file.trim_end_matches([' ', '.']);
    file.strip_suffix(".exe").unwrap_or(file).to_string()
}

/// The name the owner reads for a program, from its file name, cleaned like a
/// name from the screen.
pub fn app_name(exe: &Path) -> String {
    let name = shown_name(&program_name(exe));
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "This app".to_string(),
    }
}
