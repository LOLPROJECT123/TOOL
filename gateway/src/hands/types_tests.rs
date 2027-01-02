use super::types::*;
use std::path::Path;

#[test]
fn the_sentences_are_exact() {
    let app = || "Notepad".to_string();
    let never = Refusal::Never;
    for (refusal, sentence) in [
        (Refusal::Off, "Computer control is off."),
        (Refusal::NeedsYes, "This step needs your yes."),
        (never(Never::Terminal), "TOOL does not control terminals: a terminal can run any program."),
        (never(Never::Editor), "TOOL does not control editors that can run commands."),
        (never(Never::StartsPrograms), "TOOL does not control windows that can start programs."),
        (never(Never::PasswordManager), "TOOL does not control password managers."),
        (never(Never::SignIn), "TOOL does not control sign-in or security windows."),
        (never(Never::Browser), "TOOL does not control web browsers."),
        (never(Never::OtherComputer), "TOOL does not control a window into another computer or phone."),
        (never(Never::ScreenCapture), "TOOL does not control screen capture programs."),
        (never(Never::HostedApp), "TOOL cannot tell yet which app is inside this window."),
        (never(Never::Itself), "TOOL does not control itself."),
        (never(Never::Administrator), "TOOL does not control windows that run as administrator."),
        (never(Never::Unknown), "TOOL cannot tell what program this window belongs to, so it does not control it."),
        (Refusal::NotNamed, "This app was not named for this session."),
        (Refusal::StaleLook, "This element came from an older look. TOOL has to look again."),
        (Refusal::Changed, "The window changed. TOOL has to look again."),
        (Refusal::Covered, "Another window is over it."),
        (Refusal::Password, "This is a password field. TOOL does not read or fill those."),
        (Refusal::SaidNo, "You said no to this step in this session."),
        (Refusal::TimeUp, "The time for this session is up."),
        (Refusal::StepLimit, "The limit of steps for this session is reached."),
        (Refusal::NotSeen, "TOOL could not see its own input, so it could not have seen yours. Stopped."),
        (Refusal::Waiting, "TOOL is waiting for you."),
        (Refusal::UsingComputer, "Paused: you are using the computer."),
        (Refusal::NeedsRealHand, "Starting computer control and saying yes need a real keyboard or mouse."),
        (Refusal::HiddenCharacters, "This text contains characters that do not show. TOOL does not type it."),
        (
            Refusal::MarkSigns,
            "This text contains a sign TOOL uses to show a line break or a tab. TOOL does not type it.",
        ),
        (Refusal::TextTooLong, "This text is too long for one step."),
        (Refusal::CopyPaste, "TOOL does not copy, cut or paste."),
        (Refusal::OwnCard, "This step needs a card of its own."),
        (Refusal::CardSize, "A card holds 1 to 8 steps."),
        (Refusal::CardExpired, "This card waited 2 minutes and is no longer good."),
        (Refusal::UnreadText, "Read the whole text on the card first."),
        (Refusal::AlreadyOn, "Computer control is already on."),
        (Refusal::NoAnswer, "The app does not answer."),
        (Refusal::FocusUnknown, "TOOL cannot tell where the cursor is, so it does not press the key."),
        (Refusal::NotRecorded, "TOOL could not write its record, so it did not act."),
        (Refusal::RecordIncomplete, "TOOL could not write how the step ended. Stopped."),
        (Refusal::StoppedByNo, "Stopped. The step that was under way may have been done."),
        (
            Refusal::NoStopKey,
            "TOOL could not set up a stop key, so computer control is off. Another program may be using Ctrl+Alt+Esc and Ctrl+Alt+F12.",
        ),
        (Refusal::NoSign, "TOOL could not show its sign, so computer control is off."),
        (Refusal::NoTouchReports, "TOOL could not watch for touch and pen, so computer control is off."),
        (
            Refusal::AnswerKeys,
            "Another program uses Ctrl+Alt+Enter or Ctrl+Alt+Backspace, so TOOL could not be answered. Computer control stopped.",
        ),
        (Refusal::EndedByStopKey, "Ended by your stop key."),
        (Refusal::EndedLocked, "Ended: the screen was locked."),
        (Refusal::EndedSlept, "Ended: the computer went to sleep."),
        (Refusal::EndedSwitched, "Ended: Windows showed its own permission or sign-in screen, or another user took over."),
        (Refusal::FellBehind, "TOOL fell behind and could not keep watch, so computer control ended."),
        (Refusal::RemoteSession, "Computer control is off in a remote desktop session."),
        (
            Refusal::InUse,
            "Computer control is already in use by another TOOL on this computer, or another program is blocking it. Close the other TOOL and try again.",
        ),
        (Refusal::WatchStuck, "TOOL's watch stopped answering. Close TOOL and start it again."),
        (
            Refusal::NotBuiltHere("Mac"),
            "Computer control is only built for Windows so far. On this Mac nothing is read and nothing is controlled.",
        ),
        (
            Refusal::Administrator,
            "TOOL was started as administrator. Computer control stays off then, because Windows would let it reach administrator windows. Start TOOL normally.",
        ),
        (Refusal::FocusElsewhere(app()), "The cursor is not in Notepad's window."),
        (Refusal::NotInFront(app()), "Notepad is not in front."),
        (
            Refusal::ClickToFront(app()),
            "Click on Notepad's window to bring it to the front. TOOL goes on 1.5 seconds after you let go.",
        ),
        (Refusal::OtherDesktop(app()), "Notepad is on another desktop."),
        (Refusal::NotAnswering(app()), "Notepad is not answering."),
    ] {
        assert_eq!(refusal.to_string(), sentence);
    }
    assert_eq!(GOES_ON, "TOOL goes on when you let go. Touching the mouse or keyboard holds it.");
    assert_eq!(NOT_UNDOABLE, "This may not be undoable.");
    assert_eq!(
        unconfirmed_sentence("Save as", "Notepad"),
        "TOOL pressed 'Save as'. Notepad took it and has not answered for 3 seconds. A dialog may be open."
    );
}

#[test]
fn program_names_are_read_with_either_separator() {
    for (exe, name) in [
        (r"C:\Windows\NOTEPAD.EXE", "notepad"),
        ("/opt/x/notepad.exe", "notepad"),
        ("notepad.exe. ", "notepad"),
        ("cmd.exe.", "cmd"),
        ("C:/x/Code.exe", "code"),
    ] {
        assert_eq!(program_name(Path::new(exe)), name, "{exe}");
    }
    assert_eq!(app_name(Path::new(r"C:\a\notepad.exe")), "Notepad");
    assert_eq!(app_name(Path::new("C:/a/x\u{202E}y\nz.exe")), "X\u{FFFD}y\u{FFFD}z");
    assert_eq!(app_name(Path::new(&format!("{}.exe", "a".repeat(300)))).len(), 200);
}

/// Every source file of this module, by its name under the module's folder.
pub fn sources() -> Vec<(String, String)> {
    fn read(dir: &Path, under: &str, files: &mut Vec<(String, String)>) {
        for f in std::fs::read_dir(dir).unwrap() {
            let f = f.unwrap();
            let name = format!("{under}{}", f.file_name().to_string_lossy());
            if f.file_type().unwrap().is_dir() {
                read(&f.path(), &format!("{name}/"), files);
            } else {
                files.push((name, std::fs::read_to_string(f.path()).unwrap()));
            }
        }
    }
    let mut files = Vec::new();
    read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("hands"), "", &mut files);
    assert!(files.iter().any(|(name, _)| name == "mod.rs"));
    files
}

#[test]
fn the_module_names_nothing_it_must_not_use() {
    // Put together here so this file does not name them itself.
    let words = [
        concat!("clip", "board"),
        concat!("shell", "execute"),
        concat!("create", "process"),
        concat!("bit", "blt"),
        concat!("req", "west"),
        concat!("process::", "command"),
    ];
    for (file, text) in sources() {
        let lower = text.to_lowercase();
        for word in words {
            assert!(!lower.contains(word), "{file} names {word}");
        }
        for old in ["resume", "decide", "probe", "real_input_within"] {
            assert!(!text.contains(&format!("fn {old}(")), "{file} has fn {old}");
        }
    }
}
