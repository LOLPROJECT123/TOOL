use super::never::{why_never, why_never_program};
use super::samples::*;
use super::types::*;
use std::path::Path;

#[test]
fn listed_programs_are_told_from_the_file_name() {
    for (exe, never) in [
        (r"C:\Windows\System32\CMD.EXE", Never::Terminal),
        (r"C:\x\ConEmu64.exe", Never::Terminal),
        (r"C:\x\Code.exe", Never::Editor),
        (r"C:\x\pycharm.exe", Never::Editor),
        (r"C:\x\idea32.exe", Never::Editor),
        (r"C:\x\notepad++.exe", Never::Editor),
        (r"C:\Windows\explorer.exe", Never::StartsPrograms),
        (r"C:\x\TOTALCMD64.EXE", Never::StartsPrograms),
        (r"C:\x\PowerToys.PowerLauncher.exe", Never::StartsPrograms),
        (r"C:\Windows\System32\ApplicationFrameHost.exe", Never::HostedApp),
        (r"C:\x\KeePass.exe", Never::PasswordManager),
        (r"C:\x\consent.exe", Never::SignIn),
        (r"C:\x\chrome.exe", Never::Browser),
        (r"C:\x\mstsc.exe", Never::OtherComputer),
        (r"C:\x\scrcpy.exe", Never::OtherComputer),
        (r"C:\x\obs64.exe", Never::ScreenCapture),
        (r"C:\x\SnippingTool.exe", Never::ScreenCapture),
        (r"C:\x\harnessd.exe", Never::Itself),
        ("", Never::Unknown),
    ] {
        assert_eq!(why_never_program(Path::new(exe)), Some(never), "{exe}");
        assert_eq!(why_never(&window(9, app(5, exe))), Some(never), "{exe}");
    }
    assert_eq!(why_never(&window(9, notepad())), None);
}

#[test]
fn window_classes_of_terminals_the_shell_and_sign_in_are_listed() {
    for (class, never) in [
        ("ConsoleWindowClass", Never::Terminal),
        ("CASCADIA_HOSTING_WINDOW_CLASS", Never::Terminal),
        ("Shell_TrayWnd", Never::StartsPrograms),
        ("Shell_SecondaryTrayWnd", Never::StartsPrograms),
        ("Progman", Never::StartsPrograms),
        ("WorkerW", Never::StartsPrograms),
        ("Credential Dialog Xaml Host", Never::SignIn),
    ] {
        let mut listed = window(9, notepad());
        listed.class = class.into();
        assert_eq!(why_never(&listed), Some(never), "{class}");
    }
}

#[test]
fn own_windows_higher_levels_and_what_cannot_be_told_are_listed() {
    assert_eq!(why_never(&window(9, app(std::process::id(), EXE))), Some(Never::Itself));
    for (level, ours, never) in [
        (Level::Ours, Ours::Yes, Never::Itself),
        (Level::Ours, Ours::Unknown, Never::Unknown),
        (Level::Higher, Ours::No, Never::Administrator),
        (Level::Unknown, Ours::No, Never::Unknown),
    ] {
        let mut listed = window(9, notepad());
        (listed.level, listed.ours) = (level, ours);
        assert_eq!(why_never(&listed), Some(never), "{level:?} {ours:?}");
    }
}
