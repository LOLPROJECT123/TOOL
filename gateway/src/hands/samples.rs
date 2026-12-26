//! Made-up programs, windows and elements for the tests.

use super::types::*;
use std::path::PathBuf;

pub const EXE: &str = r"C:\Windows\notepad.exe";

pub fn app(pid: u32, exe: &str) -> AppRef {
    AppRef { pid, started: 1, exe: PathBuf::from(exe) }
}

pub fn notepad() -> AppRef {
    app(100, EXE)
}

pub fn window(id: u64, app: AppRef) -> WindowRef {
    WindowRef { id, app, class: "Own".into(), title: "Window".into(), level: Level::Ours, ours: Ours::No }
}

/// An element in window 1, at its own place on the stand-in screen.
pub fn element(n: i32, kind: Kind, name: &str) -> Element {
    Element {
        short: format!("e{n}"),
        runtime_id: vec![n],
        kind,
        name: name.into(),
        automation_id: String::new(),
        enabled: true,
        on_screen: true,
        password: kind == Kind::PasswordField,
        expands_only: kind == Kind::Menu,
        can: Can { scroll: kind == Kind::Pane, ..Can::default() },
        rect: Rect { x: n * 100, y: 0, width: 50, height: 20 },
        window: 1,
    }
}
