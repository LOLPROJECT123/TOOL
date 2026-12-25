//! `harnessd usage-forward`: what Claude Code's status line runs. It starts
//! nothing else of the gateway, opens no connection, database or log, reads
//! nothing from the current folder, prints nothing and always exits with 0.
//!
//! Of the JSON it gets, only the percent used and the reset time of the plan's
//! windows are kept. The rest is dropped here.

use super::{checked, enabled, load, Reading, Report, Span, BESIDE, MAX_PERCENT, REPORT, VERSION};
use serde_json::Value as Json;
use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) const COMMAND: &str = "usage-forward";
pub(super) const DATA_DIR_FLAG: &str = "--data-dir";
/// Claude Code waits for its status line; this never makes it wait longer.
pub(super) const TIME_LIMIT: Duration = Duration::from_millis(200);
pub(super) const MAX_INPUT: u64 = 1024 * 1024;
/// The same numbers again within this time are not written again.
const UNCHANGED_SECS: i64 = 30;
/// Reset times this close are one window's: they can differ a little from
/// report to report.
const SAME_WINDOW_SECS: i64 = 60;
/// A file left beside the report by a forwarder that was stopped.
const LEFT_OVER: Duration = Duration::from_secs(10);

/// Run as the forwarder and end the process, if that is what was asked.
pub fn forward_if_requested() {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_none_or(|a| a != COMMAND) {
        return;
    }
    let given = match (args.next(), args.next()) {
        (Some(flag), value) if flag == DATA_DIR_FLAG => value,
        _ => None,
    };
    quietly(TIME_LIMIT, move || {
        let set = std::env::var_os("HARNESS_DATA_DIR");
        if let Some(data) = data_dir(given.as_deref(), set, dirs::data_local_dir()) {
            run(std::io::stdin().lock(), &data, chrono::Utc::now().timestamp());
        }
    })
}

/// Do `work` and exit with 0: after `limit` at the latest, and also on a panic.
pub(super) fn quietly(limit: Duration, work: impl FnOnce()) -> ! {
    std::panic::set_hook(Box::new(|_| std::process::exit(0)));
    let watchdog = std::thread::Builder::new().spawn(move || {
        std::thread::sleep(limit);
        std::process::exit(0);
    });
    if watchdog.is_ok() {
        work();
    }
    std::process::exit(0)
}

/// TOOL's data folder, only if it is named in full. There is no fallback to
/// the current folder: the forwarder is started inside projects.
pub(super) fn data_dir(given: Option<&OsStr>, set: Option<OsString>, local: Option<PathBuf>) -> Option<PathBuf> {
    let dir = match (given, set) {
        (Some(dir), _) => PathBuf::from(dir),
        (None, Some(dir)) => PathBuf::from(dir),
        (None, None) => local?.join("harness"),
    };
    dir.is_absolute().then_some(dir)
}

/// What one window of the JSON says.
enum Said {
    /// Not there, or `null`: an earlier reading stays.
    Nothing,
    Numbers(f64, i64),
    /// There, but not in a form to keep: that window is unknown now.
    Unusable,
}

fn said(window: Option<&Json>) -> Said {
    let Some(window) = window.filter(|w| !w.is_null()) else { return Said::Nothing };
    let used = window.get("used_percentage").and_then(Json::as_f64).filter(|p| (0.0..=MAX_PERCENT).contains(p));
    let resets_at = window.get("resets_at").and_then(Json::as_i64).filter(|t| *t > 0);
    match (used, resets_at) {
        (Some(used), Some(resets_at)) => Said::Numbers(used, resets_at),
        _ => Said::Unusable,
    }
}

/// Keep what `input` says about the plan in the report file of `data`.
pub(super) fn run(mut input: impl Read, data: &Path, now: i64) {
    if !enabled(data) {
        // Read it all the same, so the writer meets no closed pipe.
        let _ = std::io::copy(&mut input, &mut std::io::sink());
        return;
    }
    let mut bytes = Vec::new();
    if (&mut input).take(MAX_INPUT + 1).read_to_end(&mut bytes).is_err() {
        return;
    }
    if bytes.len() as u64 > MAX_INPUT {
        let _ = std::io::copy(&mut input, &mut std::io::sink());
        return;
    }
    let Ok(json) = serde_json::from_slice::<Json>(&bytes) else { return };
    let Some(limits) = json.get("rate_limits").and_then(Json::as_object) else { return };

    let old = load(data).unwrap_or_default();
    let mut report = old.clone();
    report.version = VERSION;
    let (mut heard, mut changed) = (false, false);
    for span in Span::ALL {
        let before = old.get(span);
        match said(limits.get(span.key())) {
            Said::Nothing => {}
            // An idle session hands over its old figures again. While the held
            // window runs, neither an earlier reset nor less use replaces it.
            Said::Numbers(used, resets_at)
                if before.is_some_and(|b| {
                    let later = resets_at - b.resets_at;
                    checked(span, b, now) && (later < -SAME_WINDOW_SECS || later <= SAME_WINDOW_SECS && used < b.used)
                }) => {}
            Said::Numbers(used, resets_at) => {
                heard = true;
                changed |= !before.is_some_and(|b| {
                    b.used == used && b.resets_at == resets_at && (0..UNCHANGED_SECS).contains(&(now - b.at))
                });
                *report.window(span) = Some(Reading { used, resets_at, at: now });
            }
            Said::Unusable => {
                heard = true;
                changed |= before.is_some();
                *report.window(span) = None;
            }
        }
    }
    if heard && changed {
        write(data, &report);
    }
}

/// Written whole or not at all: beside the report first, then renamed over it.
/// Something else at either place is left as it is.
fn write(data: &Path, report: &Report) {
    let (path, beside) = (data.join(REPORT), data.join(BESIDE));
    match std::fs::symlink_metadata(&path) {
        Ok(m) if !m.file_type().is_file() => return,
        Err(e) if e.kind() != ErrorKind::NotFound => return,
        _ => {}
    }
    let Ok(bytes) = serde_json::to_vec(report) else { return };
    let mut open = OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let file = open.open(&beside).or_else(|e| {
        let left = std::fs::symlink_metadata(&beside)
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > LEFT_OVER));
        if e.kind() != ErrorKind::AlreadyExists || !left {
            return Err(e);
        }
        std::fs::remove_file(&beside)?;
        open.open(&beside)
    });
    let Ok(mut file) = file else { return };
    let written = file.write_all(&bytes).is_ok();
    drop(file);
    // Switched off meanwhile: nothing is left.
    if !written || !enabled(data) || std::fs::rename(&beside, &path).is_err() {
        let _ = std::fs::remove_file(&beside);
    }
}
