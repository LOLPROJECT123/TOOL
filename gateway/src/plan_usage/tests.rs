//! Made-up input only: no vendor program runs.

use super::forward::{data_dir, quietly, run, MAX_INPUT, TIME_LIMIT};
use super::*;
use crate::api::AppState;
use crate::db::Database;
use axum::{body::Body as HttpBody, http::Request, http::StatusCode, Router};
use chrono::FixedOffset;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tower::util::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";
/// Planted in every field that must be dropped.
const MARK: &str = "PLANTEDWORD";
/// 2026-12-24 13:22:00 UTC.
const NOW: i64 = 1_798_118_520;

/// A data folder with the switch on.
fn on() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    set_enabled(dir.path(), true).unwrap();
    dir
}

fn limits(windows: &[(&str, Body)]) -> Vec<u8> {
    let map: serde_json::Map<String, Body> = windows.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
    json!({ "rate_limits": map }).to_string().into_bytes()
}

fn window(used: impl Serialize, resets_at: impl Serialize) -> Body {
    json!({ "used_percentage": used, "resets_at": resets_at })
}

fn feed(data: &Path, input: &[u8], now: i64) {
    run(input, data, now);
}

fn on_file(data: &Path) -> Option<String> {
    std::fs::read_to_string(data.join(REPORT)).ok()
}

/// The percent shown for `span`, or `None` when it is unknown.
fn shown(data: &Path, span: &str, now: i64) -> Option<f64> {
    let body = status(data, &Utc, now);
    let w = body["windows"].as_array().unwrap().iter().find(|w| w["window"] == span).unwrap().clone();
    assert_eq!(w["used"]["kind"] == "unknown", w["used"].get("value").is_none(), "{w}");
    assert_eq!(w["used"]["kind"] == "unknown", w["resets_at"]["kind"] == "unknown", "{w}");
    w["used"]["value"].as_f64()
}

fn slots() -> Body {
    let slot = |p: &str| json!({ "provider": p, "used": Value::unknown(PERCENT), "resets_at": Value::unknown(TIME) });
    json!({ "money": { "spent": 1.5 }, "plans": [slot("claude"), slot("openai"), slot("gemini")] })
}

fn at(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(secs, 0).unwrap()
}

#[test]
fn only_percent_and_reset_time_are_kept() {
    let dir = on();
    let input = json!({
        "cwd": MARK, "session_id": MARK, "transcript_path": MARK, "version": MARK,
        "workspace": { "current_dir": MARK, "project_dir": MARK, "repo": { "name": MARK } },
        "model": { "display_name": MARK }, "agent": { "name": MARK }, "worktree": { "name": MARK },
        "cost": { "total_cost_usd": 12.5, "note": MARK }, "context_window": { "text": MARK },
        MARK: MARK,
        "rate_limits": {
            MARK: MARK,
            "five_hour": { "used_percentage": 42, "resets_at": NOW + 2580, "label": MARK, MARK: 1 },
            "seven_day": { "used_percentage": 7.5, "resets_at": NOW + 86_400, "account": MARK },
        },
    });
    feed(dir.path(), input.to_string().as_bytes(), NOW);
    let file = on_file(dir.path()).unwrap();
    assert_eq!(
        serde_json::from_str::<Body>(&file).unwrap(),
        json!({
            "version": 1,
            "five_hour": { "used": 42.0, "resets_at": NOW + 2580, "at": NOW },
            "seven_day": { "used": 7.5, "resets_at": NOW + 86_400, "at": NOW },
        })
    );
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let entry = entry.unwrap();
        assert!(!entry.file_name().to_string_lossy().contains(MARK));
        assert!(!std::fs::read_to_string(entry.path()).unwrap().contains(MARK));
    }
    let answers = [status(dir.path(), &Utc, NOW), filled(slots(), dir.path(), at(NOW))];
    assert!(answers.iter().all(|a| !a.to_string().contains(MARK)));
}

#[test]
fn input_that_is_not_a_report_writes_nothing() {
    let dir = on();
    let mut large = limits(&[("five_hour", window(5, NOW + 60))]);
    large.resize(MAX_INPUT as usize * 2, b' ');
    let inputs: [&[u8]; 6] = [b"", b"not json", &large, b"{}", br#"{"rate_limits":null}"#, br#"{"rate_limits":{}}"#];
    for input in inputs {
        feed(dir.path(), input, NOW);
        assert_eq!(on_file(dir.path()), None, "{} bytes", input.len());
    }
    // Just inside the limit it is read.
    large.truncate(MAX_INPUT as usize);
    feed(dir.path(), &large, NOW);
    assert_eq!(shown(dir.path(), "five_hour", NOW), Some(5.0));
}

#[test]
fn a_value_that_cannot_be_right_makes_its_window_unknown() {
    let good = window(10, NOW + 600);
    let bad = [
        window(-1, NOW + 600),
        window(1001, NOW + 600),
        window("10", NOW + 600),
        window(Body::Null, NOW + 600),
        window(10, "soon"),
        window(10, 1.5),
        window(10, -5),
        json!({ "used_percentage": 10 }),
        json!("10%"),
    ];
    for value in bad {
        let dir = on();
        feed(dir.path(), &limits(&[("five_hour", good.clone()), ("seven_day", good.clone())]), NOW);
        assert_eq!(shown(dir.path(), "five_hour", NOW), Some(10.0));
        feed(dir.path(), &limits(&[("five_hour", value.clone())]), NOW + 40);
        assert_eq!(shown(dir.path(), "five_hour", NOW + 40), None, "{value}");
        assert_eq!(shown(dir.path(), "seven_day", NOW + 40), Some(10.0), "{value}");
    }
}

#[test]
fn the_file_is_checked_again_when_read() {
    let dir = on();
    let file = |used: f64, resets_at: i64, reported: i64| {
        let reading = json!({ "used": used, "resets_at": resets_at, "at": reported });
        let body = json!({ "version": 1, "five_hour": reading, "seven_day": reading, "spend_limit": reading });
        std::fs::write(dir.path().join(REPORT), body.to_string()).unwrap();
        ["five_hour", "seven_day", "spend_limit"].map(|s| shown(dir.path(), s, NOW).is_some())
    };
    assert_eq!(file(100.0, NOW + 60, NOW), [true; 3]);
    assert_eq!(file(0.0, NOW + 60, NOW), [true; 3]);
    assert_eq!(file(-0.5, NOW + 60, NOW), [false; 3]);
    assert_eq!(file(1000.0, NOW + 60, NOW), [true; 3]);
    assert_eq!(file(1000.5, NOW + 60, NOW), [false; 3]);
    assert_eq!(file(5.0, NOW, NOW), [false; 3], "the reset time has passed");
    assert_eq!(file(5.0, NOW + 5 * 3600 + 300, NOW), [true; 3]);
    assert_eq!(file(5.0, NOW + 5 * 3600 + 301, NOW), [false, true, true]);
    assert_eq!(file(5.0, NOW + 7 * 86_400 + 301, NOW), [false, false, true]);
    assert_eq!(file(5.0, NOW + 31 * 86_400 + 301, NOW), [false; 3]);
    assert_eq!(file(5.0, NOW + 60, NOW + 120), [true; 3]);
    assert_eq!(file(5.0, NOW + 60, NOW + 121), [false; 3], "reported in the future");
}

#[test]
fn a_window_left_out_keeps_its_value_until_it_resets() {
    let dir = on();
    feed(dir.path(), &limits(&[("five_hour", window(42, NOW + 600))]), NOW);
    let next = limits(&[("seven_day", window(7, NOW + 9000)), ("five_hour", Body::Null)]);
    feed(dir.path(), &next, NOW + 60);
    feed(dir.path(), br#"{"session_id":"new"}"#, NOW + 90);
    assert_eq!(shown(dir.path(), "five_hour", NOW + 90), Some(42.0));
    assert_eq!(shown(dir.path(), "seven_day", NOW + 90), Some(7.0));
    assert_eq!(shown(dir.path(), "spend_limit", NOW + 90), None);
    // After its reset time: unknown, never 0.
    assert_eq!(shown(dir.path(), "five_hour", NOW + 600), None);
    assert_eq!(shown(dir.path(), "seven_day", NOW + 600), Some(7.0));
}

/// Two sessions of Claude Code: the idle one still holds what it was told last.
#[test]
fn an_idle_session_does_not_bring_back_old_figures() {
    let dir = on();
    let resets = NOW + 3600;
    let report = |used: f64, resets: i64, at: i64| {
        feed(dir.path(), &limits(&[("five_hour", window(used, resets))]), at);
        shown(dir.path(), "five_hour", at)
    };
    assert_eq!(report(80.0, resets, NOW), Some(80.0));
    assert_eq!(report(20.0, resets, NOW + 60), Some(80.0), "less use of the same window");
    assert_eq!(report(90.0, resets - 600, NOW + 90), Some(80.0), "an earlier window");
    assert_eq!(status(dir.path(), &Utc, NOW + 90)["age_seconds"], 90, "it keeps its own time");
    assert_eq!(report(85.0, resets, NOW + 120), Some(85.0));
    assert_eq!(report(1.0, resets + 14_400, NOW + 150), Some(1.0), "a later window");
    // Once the held window has reset, whatever comes is taken.
    let dir = on();
    feed(dir.path(), &limits(&[("five_hour", window(80, resets))]), NOW);
    feed(dir.path(), &limits(&[("five_hour", window(20, resets))]), resets + 1);
    assert!(on_file(dir.path()).unwrap().contains("\"used\":20.0"));
}

/// The reset time of one window can differ a little from report to report.
#[test]
fn reset_times_within_a_minute_are_one_window() {
    let resets = NOW + 3600;
    // (percent, reset time) handed over after 80% was held; what is then held.
    let cases = [
        ((85.0, resets - 60), 85.0),
        ((85.0, resets - 61), 80.0),
        ((20.0, resets + 60), 80.0),
        ((20.0, resets + 61), 20.0),
        ((20.0, resets - 30), 80.0),
    ];
    for ((used, at), held) in cases {
        let dir = on();
        feed(dir.path(), &limits(&[("five_hour", window(80, resets))]), NOW);
        feed(dir.path(), &limits(&[("five_hour", window(used, at))]), NOW + 60);
        assert_eq!(shown(dir.path(), "five_hour", NOW + 60), Some(held), "{used} {}", at - resets);
    }
}

#[test]
fn use_above_the_limit_is_said() {
    let dir = on();
    feed(dir.path(), &limits(&[("five_hour", window(104, NOW + 2580))]), NOW);
    assert_eq!(shown(dir.path(), "five_hour", NOW), Some(104.0));
    let body = status(dir.path(), &FixedOffset::east_opt(0).unwrap(), NOW);
    assert_eq!(
        body["windows"][0]["text"],
        "Claude Code plan: 5-hour window over the limit, resets 14:05. Reported by Claude Code at 13:22."
    );
}

#[test]
fn the_line_names_what_stays_and_says_what_to_know() {
    use super::routes::{mounted, notes};
    assert!(mounted(Path::new("/tmp/.mount_Tool12/usr/bin/harnessd")));
    assert!(!mounted(Path::new("/opt/tool/harnessd")));
    assert!(notes("'C:/my tool/harnessd.exe' usage-forward", true, false)[0].contains("`& `"));
    assert!(notes("C:/tool/harnessd.exe usage-forward", true, false).is_empty());
    assert!(notes("'/my tool/harnessd' usage-forward", false, false).is_empty());
    assert!(notes("x", false, true)[0].contains("AppImage"));
}

#[test]
fn switched_off_nothing_is_written_and_the_answers_are_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let report = limits(&[("five_hour", window(42, NOW + 600))]);
    feed(dir.path(), &report, NOW);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    // A report that is there all the same is not shown.
    set_enabled(dir.path(), true).unwrap();
    feed(dir.path(), &report, NOW);
    std::fs::remove_file(dir.path().join(MARKER)).unwrap();
    assert_eq!(filled(slots(), dir.path(), at(NOW)).to_string(), slots().to_string());
    assert_eq!(shown(dir.path(), "five_hour", NOW), None);
    let body = status(dir.path(), &Utc, NOW);
    assert_eq!((body["enabled"].clone(), body["reported_at"].clone(), body["note"].clone()), (json!(false), Body::Null, json!("Off.")));

    // Turning on begins with nothing; turning off leaves nothing.
    set_enabled(dir.path(), true).unwrap();
    assert_eq!(on_file(dir.path()), None);
    feed(dir.path(), &report, NOW);
    set_enabled(dir.path(), true).unwrap();
    assert!(on_file(dir.path()).is_some(), "turning on again forgets nothing");
    std::fs::write(dir.path().join(BESIDE), "left").unwrap();
    set_enabled(dir.path(), false).unwrap();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn the_current_folder_is_never_the_data_folder() {
    let local = std::env::temp_dir();
    let full = local.join("data");
    let set = |s: &str| Some(OsString::from(s));
    assert_eq!(data_dir(None, None, Some(local.clone())), Some(local.join("harness")));
    assert_eq!(data_dir(None, Some(full.clone().into()), Some(local.clone())), Some(full.clone()));
    assert_eq!(data_dir(Some(full.as_os_str()), set("elsewhere"), None), Some(full.clone()));
    assert_eq!(data_dir(None, None, None), None);
    for relative in ["", ".", "harness", "./harness"] {
        assert_eq!(data_dir(None, set(relative), Some(local.clone())), None, "{relative}");
        assert_eq!(data_dir(Some(OsStr::new(relative)), None, Some(local.clone())), None, "{relative}");
    }
    assert!(!enabled(Path::new(".")) && !enabled(Path::new("")));
    // A folder that is not there is not made.
    let root = tempfile::tempdir().unwrap();
    let gone = root.path().join("gone");
    feed(&gone, &limits(&[("five_hour", window(1, NOW + 60))]), NOW);
    assert!(!gone.exists());
}

#[test]
fn a_file_of_another_kind_is_refused() {
    let dir = on();
    let path = dir.path().join(REPORT);
    let good = json!({ "version": 1, "five_hour": { "used": 5.0, "resets_at": NOW + 60, "at": NOW } });
    let refused = |what: &str| {
        assert_eq!(shown(dir.path(), "five_hour", NOW), None, "{what}");
        assert_eq!(filled(slots(), dir.path(), at(NOW)), slots(), "{what}");
    };
    std::fs::write(&path, good.to_string()).unwrap();
    assert_eq!(shown(dir.path(), "five_hour", NOW), Some(5.0));
    let mut other = good.clone();
    other["version"] = json!(2);
    std::fs::write(&path, other.to_string()).unwrap();
    refused("another version");
    let mut extra = good.clone();
    extra["cwd"] = json!("x");
    std::fs::write(&path, extra.to_string()).unwrap();
    refused("an unknown key");
    let mut inner = good.clone();
    inner["five_hour"]["cwd"] = json!("x");
    std::fs::write(&path, inner.to_string()).unwrap();
    refused("an unknown key in a window");
    std::fs::write(&path, b"{").unwrap();
    refused("broken");
    let mut large = good.to_string().into_bytes();
    large.resize(1024 * 1024, b' ');
    std::fs::write(&path, &large).unwrap();
    refused("too large");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    refused("a folder");
    feed(dir.path(), &limits(&[("five_hour", window(5, NOW + 60))]), NOW);
    assert!(path.is_dir() && !dir.path().join(BESIDE).exists());
}

#[cfg(unix)]
#[test]
fn a_link_at_the_files_place_is_neither_read_nor_replaced() {
    let dir = on();
    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("target");
    let good = json!({ "version": 1, "five_hour": { "used": 5.0, "resets_at": NOW + 60, "at": NOW } }).to_string();
    std::fs::write(&target, &good).unwrap();
    std::os::unix::fs::symlink(&target, dir.path().join(REPORT)).unwrap();
    assert_eq!(shown(dir.path(), "five_hour", NOW), None);
    feed(dir.path(), &limits(&[("five_hour", window(9, NOW + 60))]), NOW);
    assert!(std::fs::symlink_metadata(dir.path().join(REPORT)).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), good);

    // Nor is a link as the switch a yes.
    std::fs::remove_file(dir.path().join(MARKER)).unwrap();
    std::os::unix::fs::symlink(&target, dir.path().join(MARKER)).unwrap();
    assert!(!enabled(dir.path()));
}

#[cfg(unix)]
#[test]
fn the_files_are_the_owners_alone() {
    use std::os::unix::fs::PermissionsExt;
    let dir = on();
    feed(dir.path(), &limits(&[("five_hour", window(5, NOW + 60))]), NOW);
    for name in [MARKER, REPORT] {
        let mode = std::fs::metadata(dir.path().join(name)).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{name}: {mode:o}");
    }
}

#[test]
fn the_same_numbers_are_not_written_again_at_once() {
    let dir = on();
    let same = limits(&[("five_hour", window(42, NOW + 600))]);
    feed(dir.path(), &same, NOW);
    let first = on_file(dir.path()).unwrap();
    feed(dir.path(), &same, NOW + 29);
    assert_eq!(on_file(dir.path()).unwrap(), first);
    feed(dir.path(), &same, NOW + 30);
    assert!(on_file(dir.path()).unwrap().contains(&format!("\"at\":{}", NOW + 30)));
    feed(dir.path(), &limits(&[("five_hour", window(43, NOW + 600))]), NOW + 31);
    assert_eq!(shown(dir.path(), "five_hour", NOW + 31), Some(43.0));
}

#[test]
fn a_file_left_beside_is_passed_over_once_it_is_old() {
    let dir = on();
    let beside = dir.path().join(BESIDE);
    let report = limits(&[("five_hour", window(5, NOW + 60))]);
    std::fs::write(&beside, "another is writing").unwrap();
    feed(dir.path(), &report, NOW);
    assert_eq!(on_file(dir.path()), None);
    assert_eq!(std::fs::read_to_string(&beside).unwrap(), "another is writing");
    let file = std::fs::OpenOptions::new().write(true).open(&beside).unwrap();
    file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60)).unwrap();
    drop(file);
    feed(dir.path(), &report, NOW);
    assert!(on_file(dir.path()).is_some() && !beside.exists());
}

#[test]
fn the_text_names_who_reported_and_when() {
    let dir = on();
    let resets = NOW + 2580; // 14:05 UTC
    feed(dir.path(), &limits(&[("five_hour", window(42.4, resets)), ("seven_day", window(7, NOW + 86_400))]), NOW);
    let zone = FixedOffset::east_opt(0).unwrap();
    let body = status(dir.path(), &zone, NOW + 60);
    assert_eq!(
        body["windows"][0]["text"],
        "Claude Code plan: 5-hour window 42% used, resets 14:05. Reported by Claude Code at 13:22."
    );
    assert_eq!(
        body["windows"][1]["text"],
        "Claude Code plan: 7-day window 7% used, resets Dec 25 13:22. Reported by Claude Code at 13:22."
    );
    assert_eq!(body["windows"][2]["text"], "Claude Code plan: spend limit unknown.");
    assert_eq!(body["note"], "Reported by Claude Code at 13:22.");
    assert_eq!(body["source"], "reported by a local program");
}

#[test]
fn a_reading_older_than_ten_minutes_is_stale() {
    let dir = on();
    feed(dir.path(), &limits(&[("five_hour", window(42, NOW + 3600))]), NOW);
    let fresh = status(dir.path(), &Utc, NOW + 600);
    assert_eq!((fresh["stale"].clone(), fresh["windows"][0]["stale"].clone()), (json!(false), json!(false)));
    assert_eq!(filled(slots(), dir.path(), at(NOW + 600))["plans"][0]["used"]["value"], 42.0);

    let old = status(dir.path(), &Utc, NOW + 601);
    assert_eq!((old["stale"].clone(), old["windows"][0]["stale"].clone()), (json!(true), json!(true)));
    assert_eq!((old["age_seconds"].clone(), old["note"].clone()), (json!(601), json!("No report since 13:22.")));
    // The meter has no way to grey it, so it gets none.
    assert_eq!(filled(slots(), dir.path(), at(NOW + 601)), slots());
}

#[test]
fn the_meter_gets_an_estimate_in_the_claude_slot_alone() {
    let dir = on();
    feed(dir.path(), &limits(&[("five_hour", window(42, NOW + 600)), ("seven_day", window(7, NOW + 9000))]), NOW);
    let answer = filled(slots(), dir.path(), at(NOW));
    let claude = &answer["plans"][0];
    for value in [&claude["used"], &claude["resets_at"], &claude["windows"][1]["used"]] {
        assert_eq!((value["kind"].clone(), value["source"].clone()), (json!("estimated"), json!("reported by a local program")));
    }
    assert_eq!(claude["windows"].as_array().unwrap().len(), 2);
    assert_eq!(answer["plans"].as_array().unwrap()[1..], slots()["plans"].as_array().unwrap()[1..]);
    assert_eq!(answer["money"], slots()["money"]);

    // Without a 5-hour window the slot's own figures stay unknown.
    let dir = on();
    feed(dir.path(), &limits(&[("seven_day", window(7, NOW + 9000))]), NOW);
    let answer = filled(slots(), dir.path(), at(NOW));
    assert_eq!(answer["plans"][0]["used"], slots()["plans"][0]["used"]);
    assert_eq!(answer["plans"][0]["windows"][0]["window"], "seven_day");
}

#[test]
fn the_command_shown_uses_forward_slashes_and_quotes() {
    use super::routes::command;
    let usual = PathBuf::from("/home/o/.local/share");
    let data = usual.join("harness");
    assert_eq!(command(Path::new("/opt/tool/harnessd"), &data, Some(usual.clone())), "/opt/tool/harnessd usage-forward");
    assert_eq!(
        command(Path::new("/opt/my tool/it's/harnessd"), Path::new("/srv/$d"), Some(usual)),
        r"'/opt/my tool/it'\''s/harnessd' usage-forward --data-dir '/srv/$d'"
    );
    if cfg!(windows) {
        let line = command(Path::new(r"\\?\C:\Tool\harnessd.exe"), Path::new(r"D:\data"), None);
        assert_eq!(line, "C:/Tool/harnessd.exe usage-forward --data-dir D:/data");
    }
}

/// The forwarder's own process, for the test below. Does nothing without the
/// variable that test sets.
#[test]
fn a_child_that_forwards() {
    let Ok(what) = std::env::var("PLAN_USAGE_CHILD") else { return };
    quietly(TIME_LIMIT, move || {
        if what == "panic" {
            panic!("{MARK}");
        }
        run(std::io::stdin().lock(), Path::new(&what), NOW);
    });
}

#[test]
fn the_forwarder_ends_soon_quietly_and_with_0() {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let report = limits(&[("five_hour", window(5, NOW + 60))]);
    let forward = |case: &str, what: &std::ffi::OsStr, close: bool| {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["plan_usage::tests::a_child_that_forwards", "--exact", "--nocapture", "--test-threads=1"])
            .env("PLAN_USAGE_CHILD", what)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let _ = input.write_all(&report);
        let open = (!close).then_some(input);
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if started.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                panic!("{case}: it did not end");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        drop(open);
        let mut error = String::new();
        child.stderr.take().unwrap().read_to_string(&mut error).unwrap();
        assert!(status.success(), "{case}: {status}");
        assert_eq!(error, "", "{case}");
    };
    forward("a writer that never ends", on().path().as_os_str(), false);
    forward("a panic", "panic".as_ref(), true);
    // On a busy computer one report may miss the time limit and is then not
    // kept, but not every one. Each try has its own folder: what a stopped one
    // left behind holds up the next.
    let kept = (0..20).any(|_| {
        let dir = on();
        forward("a report", dir.path().as_os_str(), true);
        shown(dir.path(), "five_hour", NOW) == Some(5.0)
    });
    assert!(kept, "no report was kept within the time limit");
}

// ---- the routes -----------------------------------------------------------

struct Env {
    db: Database,
    state: AppState,
    app: Router,
    dir: tempfile::TempDir,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let state = AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault: crate::providers::SecretVault::default(),
        warm_pool: crate::runtime::WarmPool::new(1),
        discovery: Arc::new(RwLock::new(None)),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: crate::fleet::FleetState::default(),
        agents: crate::agents::AgentState::default(),
        messaging: crate::messaging::MessagingState::default(),
        blackboard: crate::blackboard::BlackboardState::default(),
        offline: crate::offline::OfflineState::default(),
        engine: crate::harness_engine::EngineRuntimeState::default(),
        ecosystem: crate::local_engines::EcosystemState::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    };
    Env { dir, db: state.db.clone(), app: crate::api::build_router(state.clone()), state }
}

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Body>) -> (StatusCode, Body) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(HttpBody::from(v.to_string())).unwrap(),
        None => b.body(HttpBody::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Body::Null))
}

#[tokio::test]
async fn the_owner_turns_it_on_and_off() {
    let e = env();
    let sid = e.db.create_session("c", "local_only", "m", "ollama", "Auto", "Standard", "native").unwrap().id;
    let meter = format!("/api/usage-meter?session={sid}");
    let (st, off) = call(&e.app, "GET", "/api/plan-usage", ROOT, None).await;
    assert_eq!((st, off["enabled"].clone()), (StatusCode::OK, json!(false)));
    let (_, before) = call(&e.app, "GET", &meter, ROOT, None).await;

    let (st, _) = call(&e.app, "PUT", "/api/plan-usage", ROOT, Some(json!({ "enabled": true, "path": "x" }))).await;
    assert_ne!(st, StatusCode::OK);
    assert!(!e.dir.path().join(MARKER).exists());
    let (st, body) = call(&e.app, "PUT", "/api/plan-usage", ROOT, Some(json!({ "enabled": true }))).await;
    assert_eq!((st, body["enabled"].clone()), (StatusCode::OK, json!(true)));
    assert!(body["setup"]["block"].as_str().unwrap().contains("usage-forward --data-dir"), "{body}");
    assert!(body["setup"]["own_script_line"].as_str().unwrap().contains("usage-forward"), "{body}");

    let now = Utc::now().timestamp();
    feed(e.dir.path(), &limits(&[("five_hour", window(42, now + 600))]), now);
    let (_, body) = call(&e.app, "GET", "/api/plan-usage", ROOT, None).await;
    assert_eq!(body["windows"][0]["used"]["value"], 42.0);
    let (_, after) = call(&e.app, "GET", &meter, ROOT, None).await;
    assert_eq!(after["plans"][0]["used"]["value"], 42.0);
    assert_eq!(after["money"]["today"]["spent"]["value"], before["money"]["today"]["spent"]["value"]);

    let (st, body) = call(&e.app, "PUT", "/api/plan-usage", ROOT, Some(json!({ "enabled": false }))).await;
    assert_eq!((st, body["enabled"].clone()), (StatusCode::OK, json!(false)));
    assert!(!e.dir.path().join(MARKER).exists() && !e.dir.path().join(REPORT).exists());
    let (_, last) = call(&e.app, "GET", &meter, ROOT, None).await;
    assert_eq!(last["plans"], before["plans"]);
    let rows: i64 = e
        .db
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM audit_log WHERE tool_name = 'plan_usage'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(rows, 2);
}

#[tokio::test]
async fn only_the_owner_can_ask_or_switch() {
    let e = env();
    let sid = e.db.create_session("c", "api_ok", "m", "claude", "Auto", "Standard", "native").unwrap().id;
    let (_, agent) = crate::principal::issue_agent(
        &e.db,
        &crate::principal::IssueAgent {
            agent_id: "helper".into(),
            session_id: sid,
            caps: vec![crate::principal::Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let (_, phone) = crate::principal::issue_device(
        &e.db,
        &crate::principal::IssueDevice {
            name: "phone".into(),
            scopes: vec![crate::principal::DeviceScope::ReadApprovals],
            ttl_days: None,
        },
    )
    .unwrap();
    for token in [&agent, &phone] {
        for (method, body) in [("GET", None), ("PUT", Some(json!({ "enabled": true })))] {
            let (st, _) = call(&e.app, method, "/api/plan-usage", token, body).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{method}");
        }
    }
    assert!(!e.dir.path().join(MARKER).exists());
    // Refused by the routes themselves too, without the allowlist in front.
    let bare = super::routes().with_state(e.state.clone());
    let (st, _) = call(&bare, "GET", "/plan-usage", ROOT, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[test]
fn report_without_complimentary_keeps_existing_shape() {
    let dir = on();
    feed(dir.path(), &limits(&[("five_hour", window(25, NOW + 600))]), NOW);
    let body = status(dir.path(), &Utc, NOW);
    assert!(body.get("complimentary").is_none(), "{body}");
    assert_eq!(body["windows"][0]["used"]["value"], 25.0);
}

#[test]
fn valid_complimentary_surfaces_metadata_and_expiry() {
    let dir = on();
    let write_report = |label: &str, personal: bool, expires_at: i64| {
        let report = json!({
            "version": 1,
            "five_hour": { "used": 10.0, "resets_at": NOW + 600, "at": NOW },
            "complimentary": {
                "program_label": label,
                "personal_non_transferable": personal,
                "expires_at": expires_at,
            },
        });
        std::fs::write(dir.path().join(REPORT), report.to_string()).unwrap();
    };

    let future = NOW + 5 * 86_400;
    write_report("  Partner Promo  ", true, future);
    let body = status(dir.path(), &Utc, NOW);
    assert_eq!(
        body["complimentary"],
        json!({
            "program_label": "Partner Promo",
            "personal_non_transferable": true,
            "expires_at": future,
            "expires_at_iso": rfc3339(future),
            "expired": false,
        })
    );

    write_report("Early Access", false, NOW);
    let at_boundary = status(dir.path(), &Utc, NOW);
    assert_eq!(at_boundary["complimentary"]["expired"], json!(true));
    assert_eq!(at_boundary["complimentary"]["personal_non_transferable"], json!(false));

    write_report("Early Access", true, NOW - 1);
    let past = status(dir.path(), &Utc, NOW);
    assert_eq!(past["complimentary"]["expired"], json!(true));
    assert_eq!(past["complimentary"]["expires_at_iso"], json!(rfc3339(NOW - 1)));
}

#[test]
fn invalid_complimentary_metadata_fails_closed() {
    let dir = on();
    let path = dir.path().join(REPORT);
    let over_limit = "a".repeat(81);
    let invalid_cases = [
        json!({ "program_label": "", "personal_non_transferable": true, "expires_at": NOW + 60 }),
        json!({ "program_label": "   ", "personal_non_transferable": true, "expires_at": NOW + 60 }),
        json!({ "program_label": "promo\nline", "personal_non_transferable": true, "expires_at": NOW + 60 }),
        json!({ "program_label": "promo\u{0000}x", "personal_non_transferable": true, "expires_at": NOW + 60 }),
        json!({ "program_label": "promo\u{200b}x", "personal_non_transferable": true, "expires_at": NOW + 60 }),
        json!({ "program_label": "promo\u{202e}x", "personal_non_transferable": true, "expires_at": NOW + 60 }),
        json!({ "program_label": over_limit, "personal_non_transferable": true, "expires_at": NOW + 60 }),
        json!({ "program_label": "Valid", "personal_non_transferable": true, "expires_at": 0 }),
        json!({ "program_label": "Valid", "personal_non_transferable": true, "expires_at": -100 }),
        json!({ "program_label": "Valid", "personal_non_transferable": true, "expires_at": NOW + 60, "extra": 1 }),
    ];
    for case in invalid_cases {
        let report = json!({
            "version": 1,
            "five_hour": { "used": 10.0, "resets_at": NOW + 600, "at": NOW },
            "complimentary": case,
        });
        std::fs::write(&path, report.to_string()).unwrap();
        assert_eq!(load(dir.path()).is_none(), true, "{case}");
        let body = status(dir.path(), &Utc, NOW);
        assert!(body.get("complimentary").is_none(), "{case}");
        assert_eq!(shown(dir.path(), "five_hour", NOW), None, "{case}");
    }
}

#[tokio::test]
async fn route_surfaces_complimentary_only_when_present() {
    let e = env();
    set_enabled(e.dir.path(), true).unwrap();
    let now = Utc::now().timestamp();
    let plain = json!({
        "version": 1,
        "five_hour": { "used": 15.0, "resets_at": now + 600, "at": now },
    });
    std::fs::write(e.dir.path().join(REPORT), plain.to_string()).unwrap();
    let (st, without) = call(&e.app, "GET", "/api/plan-usage", ROOT, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(without.get("complimentary").is_none());

    let expires = now + 86_400;
    let with_promo = json!({
        "version": 1,
        "five_hour": { "used": 15.0, "resets_at": now + 600, "at": now },
        "complimentary": {
            "program_label": "Community Grant",
            "personal_non_transferable": true,
            "expires_at": expires,
        },
    });
    std::fs::write(e.dir.path().join(REPORT), with_promo.to_string()).unwrap();
    let (st, with) = call(&e.app, "GET", "/api/plan-usage", ROOT, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        with["complimentary"],
        json!({
            "program_label": "Community Grant",
            "personal_non_transferable": true,
            "expires_at": expires,
            "expires_at_iso": rfc3339(expires),
            "expired": false,
        })
    );
}
