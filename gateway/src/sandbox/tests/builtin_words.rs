//! What cmd.exe's own `echo` and `mkdir` receive in the AppContainer.

use super::win_appcontainer::{builtin_list_words, new_run_name};
use super::*;
use std::time::Duration;

/// Runs `parts` in the workspace `ws` of `dir`, as a list or as the words of
/// one line.
fn run(dir: &Path, as_list: bool, parts: &[&str]) -> Result<LaunchOutput, String> {
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = strip_verbatim_prefix(&std::fs::canonicalize(&ws).unwrap());
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut opts = RunOptions::new(Duration::from_secs(60));
    opts.home = Some(agent_home_dir(&data, "builtin-words").unwrap());
    opts.exact_args = as_list;
    launch_in_appcontainer_opts(&dir.join("journal"), &new_run_name(), &SandboxMode::WorkspaceWrite, &ws, parts, &opts)
}

fn folders(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.join("ws"))
        .unwrap()
        .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_list_makes_one_folder_for_each_argument() {
    for name in ["a b", "a,b", "a;b", "a=b", "a\u{a0}b", "a\u{3000}b", "plain"] {
        let dir = tempfile::tempdir().unwrap();
        let out = run(dir.path(), true, &["mkdir", name]).expect("launch");
        assert_eq!(out.exit_code, Some(0), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(folders(dir.path()), [name]);
    }
}

/// `/` is part of a path, not the start of a switch.
#[test]
fn a_path_with_forward_slashes_is_a_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("ws")).unwrap();
    let ws = strip_verbatim_prefix(&std::fs::canonicalize(dir.path().join("ws")).unwrap());
    let full = format!("{}/c/d", ws.to_string_lossy().replace('\\', "/"));
    let out = run(dir.path(), true, &["mkdir", "a/b", &full, r".\x"]).expect("launch");
    assert_eq!(out.exit_code, Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(folders(dir.path()), ["a", "c", "x"]);
    assert!(ws.join("a").join("b").is_dir() && ws.join("c").join("d").is_dir());
}

#[test]
fn a_character_cmd_reads_itself_makes_no_folder() {
    let dir = tempfile::tempdir().unwrap();
    for bad in ["a\"b", "%TEMP%", "a^b", "a&b", "a|b", "a<b", "a>b", "a!b", "a(b", "a\nb", "a\rb", "", "a ", "a."] {
        for as_list in [true, false] {
            // A line has no empty words, spaces in them or line ends, and
            // keeps what it did with a dot at the end.
            if !as_list && (bad.is_empty() || bad.contains(char::is_whitespace) || bad.ends_with('.')) {
                continue;
            }
            let said = run(dir.path(), as_list, &["mkdir", "kept-out", bad]).expect_err(bad);
            assert!(said.starts_with("Not run: "), "{said}");
            assert!(folders(dir.path()).is_empty(), "{bad:?}");
        }
    }
}

/// Names cmd.exe would take as something else: from a list they are refused,
/// and nothing is made.
#[test]
fn a_name_that_would_not_become_that_folder_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    for bad in [
        "/x", "/?", "c:zz", "C:", "ab:cd", r"C:\x\a:b", "nul", "NUL", "nul.txt", "con", "com1.log", r"sub\nul", r"sub\nul\",
        ".", "..", "...", r".\", r"name.\", "a\tb", r"name.\b", r"name \b", r"nul\b",
    ] {
        let said = run(dir.path(), true, &["mkdir", "kept-out", bad]).expect_err(bad);
        assert!(said.starts_with("Not run: "), "{said}");
        assert!(folders(dir.path()).is_empty(), "{bad:?}");
    }
    // A full path with a drive, and a longer name that begins the same way,
    // are passed on.
    let ws = strip_verbatim_prefix(&std::fs::canonicalize(dir.path().join("ws")).unwrap());
    let full = ws.join("by-path").to_string_lossy().into_owned();
    let out = run(dir.path(), true, &["mkdir", &full, "null.txt", r"one\two.d\..\three four"]).expect("launch");
    assert_eq!(out.exit_code, Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(folders(dir.path()), ["by-path", "null.txt", "one"]);
    assert!(ws.join("one").join("three four").is_dir());
}

#[test]
fn echo_prints_a_list_as_it_stands() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), true, &["echo", "a b", "c,d;e=f", "g  h"]).expect("launch");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), "a b c,d;e=f g  h");
    for text in ["on", "OFF", "", "/?", ",off", ";=on", ",", "see /?"] {
        run(dir.path(), true, &["echo", text]).expect_err(text);
    }
}

/// A one-line command reaches cmd as it did before lists were quoted.
#[test]
fn a_line_is_passed_on_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), false, &["mkdir", "a,b"]).expect("launch");
    assert_eq!(out.exit_code, Some(0));
    assert_eq!(folders(dir.path()), ["a", "b"]);
    let out = run(dir.path(), false, &["echo", "off"]).expect("launch");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), "");
}

#[test]
fn only_mkdir_words_are_quoted() {
    assert_eq!(builtin_list_words("mkdir", &["a b", "c"]).unwrap(), ["\"a b\"", "\"c\""]);
    assert_eq!(builtin_list_words("echo", &["a b", "c,d"]).unwrap(), ["a b", "c,d"]);
    assert!(builtin_list_words("echo", &[]).unwrap().is_empty());
}
