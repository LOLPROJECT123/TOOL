//! Plan usage reported by a local program (#145): Claude Code's status line.
//!
//! The owner adds one line to Claude Code's own settings. Claude Code then
//! hands the JSON of its status line to `harnessd usage-forward`, which keeps
//! the percent used and the reset time of the plan's windows in one small file
//! in TOOL's data folder. The gateway reads that file. Off until the owner
//! turns it on. No vendor is contacted and no file of Claude Code is opened.
//!
//! See `docs/plan-usage.md`.

mod forward;
pub mod routes;

#[cfg(test)]
mod tests;

pub use forward::forward_if_requested;
pub use routes::routes;

use crate::usage_meter::{Source, Value, PERCENT, TIME};
use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Body};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read};
use std::path::Path;

/// Present while the owner has this switched on.
const MARKER: &str = "plan-usage-claude.on";
/// The one file the forwarder writes.
const REPORT: &str = "plan-usage-claude.json";
/// The file beside it that is renamed over it.
const BESIDE: &str = "plan-usage-claude.tmp";
const MAX_REPORT: u64 = 4 * 1024;
const VERSION: u32 = 1;
/// Use can pass 100%; more than this is no percent of anything.
const MAX_PERCENT: f64 = 1000.0;
/// A reading older than this is stale.
const STALE_SECS: i64 = 600;
/// How far the reporting clock may be ahead of this one.
const AHEAD_SECS: i64 = 120;
/// Leeway on top of a window's own length for its reset time.
const RESET_SLACK_SECS: i64 = 300;
const WHO: &str = "Claude Code";

/// A window of the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Span {
    FiveHour,
    SevenDay,
    SpendLimit,
}

impl Span {
    const ALL: [Span; 3] = [Span::FiveHour, Span::SevenDay, Span::SpendLimit];

    /// The name in Claude Code's JSON, in the file and in the answers.
    fn key(self) -> &'static str {
        match self {
            Span::FiveHour => "five_hour",
            Span::SevenDay => "seven_day",
            Span::SpendLimit => "spend_limit",
        }
    }

    fn words(self) -> &'static str {
        match self {
            Span::FiveHour => "5-hour window",
            Span::SevenDay => "7-day window",
            Span::SpendLimit => "spend limit",
        }
    }

    /// The longest it can be until its reset. A spend limit states no length;
    /// a month is the longest taken.
    fn seconds(self) -> i64 {
        match self {
            Span::FiveHour => 5 * 3600,
            Span::SevenDay => 7 * 86_400,
            Span::SpendLimit => 31 * 86_400,
        }
    }
}

/// One window as the file holds it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reading {
    used: f64,
    resets_at: i64,
    /// When it was reported.
    at: i64,
}

/// Maximum length in characters for a complimentary tier program label.
const MAX_PROGRAM_LABEL: usize = 80;

/// Control characters and invisible or reordering Unicode marks.
fn is_hidden_or_control(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00ad}'
                | '\u{061c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{feff}'
        )
}

/// Optional complimentary or promotional tier metadata on a plan report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ComplimentaryTier {
    program_label: String,
    personal_non_transferable: bool,
    /// Unix seconds; must be positive.
    expires_at: i64,
}

impl ComplimentaryTier {
    fn is_valid(&self) -> bool {
        let trimmed = self.program_label.trim();
        !trimmed.is_empty()
            && trimmed.chars().count() <= MAX_PROGRAM_LABEL
            && !self.program_label.chars().any(is_hidden_or_control)
            && self.expires_at > 0
            && DateTime::<Utc>::from_timestamp(self.expires_at, 0).is_some()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    five_hour: Option<Reading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seven_day: Option<Reading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spend_limit: Option<Reading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    complimentary: Option<ComplimentaryTier>,
}

impl Report {
    fn window(&mut self, span: Span) -> &mut Option<Reading> {
        match span {
            Span::FiveHour => &mut self.five_hour,
            Span::SevenDay => &mut self.seven_day,
            Span::SpendLimit => &mut self.spend_limit,
        }
    }

    fn get(&self, span: Span) -> Option<Reading> {
        match span {
            Span::FiveHour => self.five_hour,
            Span::SevenDay => self.seven_day,
            Span::SpendLimit => self.spend_limit,
        }
    }
}

/// Whether the owner has this switched on. A link or a folder is not a yes.
pub(crate) fn enabled(data: &Path) -> bool {
    data.is_absolute() && std::fs::symlink_metadata(data.join(MARKER)).is_ok_and(|m| m.file_type().is_file())
}

/// The report file, if it is a small plain file of the known form. Anything
/// else is as good as no report.
fn load(data: &Path) -> Option<Report> {
    let path = data.join(REPORT);
    let plain = |m: std::fs::Metadata| m.file_type().is_file() && m.len() <= MAX_REPORT;
    if !std::fs::symlink_metadata(&path).is_ok_and(plain) {
        return None;
    }
    let mut open = OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = open.open(&path).ok()?;
    if !file.metadata().is_ok_and(plain) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_REPORT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_REPORT {
        return None;
    }
    let report: Report = serde_json::from_slice(&bytes).ok()?;
    let valid_complimentary = report.complimentary.as_ref().is_none_or(ComplimentaryTier::is_valid);
    (report.version == VERSION && valid_complimentary).then_some(report)
}

fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Switch on or off. An earlier report is forgotten either way.
fn set_enabled(data: &Path, on: bool) -> std::io::Result<()> {
    let marker = data.join(MARKER);
    if !on {
        // The marker first: from then on the forwarder writes nothing.
        remove(&marker)?;
    }
    if !enabled(data) {
        remove(&data.join(REPORT))?;
        remove(&data.join(BESIDE))?;
    }
    if on && !enabled(data) {
        let mut open = OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600);
        }
        open.open(&marker)?;
    }
    Ok(())
}

/// One window as it is shown: known only if every part of it can be right.
struct Window {
    span: Span,
    used: Value,
    resets_at: Value,
    /// Percent, reset time and report time, when known.
    reading: Option<Reading>,
    stale: bool,
}

fn rfc3339(secs: i64) -> String {
    DateTime::<Utc>::from_timestamp(secs, 0).unwrap_or_default().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn checked(span: Span, reading: Reading, now: i64) -> bool {
    let Reading { used, resets_at, at } = reading;
    (0.0..=MAX_PERCENT).contains(&used)
        && resets_at > now
        && resets_at <= now + span.seconds() + RESET_SLACK_SECS
        && at > 0
        && at <= now + AHEAD_SECS
}

fn windows(report: &Report, now: i64) -> Vec<Window> {
    Span::ALL
        .into_iter()
        .map(|span| {
            let reading = report.get(span).filter(|r| checked(span, *r, now));
            let (used, resets_at) = match reading {
                // Another program's word, so never exact.
                Some(r) => {
                    let at = rfc3339(r.at);
                    (
                        Value::estimated(r.used, Source::LocalProgram, &at, PERCENT),
                        Value::estimated(r.resets_at as f64, Source::LocalProgram, &at, TIME),
                    )
                }
                None => (Value::unknown(PERCENT), Value::unknown(TIME)),
            };
            let stale = reading.is_some_and(|r| now - r.at > STALE_SECS);
            Window { span, used, resets_at, reading, stale }
        })
        .collect()
}

/// A moment in `zone`: the time, with the day when it is not today.
fn clock<Z: TimeZone>(zone: &Z, secs: i64, now: i64) -> String
where
    Z::Offset: std::fmt::Display,
{
    let in_zone = |s: i64| DateTime::<Utc>::from_timestamp(s, 0).unwrap_or_default().with_timezone(zone);
    let (then, today) = (in_zone(secs), in_zone(now));
    let form = if then.date_naive() == today.date_naive() { "%H:%M" } else { "%b %-d %H:%M" };
    then.format(form).to_string()
}

fn sentence<Z: TimeZone>(w: &Window, zone: &Z, now: i64) -> String
where
    Z::Offset: std::fmt::Display,
{
    let name = w.span.words();
    match w.reading {
        Some(r) => {
            let used = if r.used > 100.0 { "over the limit".to_string() } else { format!("{:.0}% used", r.used) };
            let (resets, at) = (clock(zone, r.resets_at, now), clock(zone, r.at, now));
            format!("{WHO} plan: {name} {used}, resets {resets}. Reported by {WHO} at {at}.")
        }
        None => format!("{WHO} plan: {name} unknown."),
    }
}

/// The owner's answer: what is on, what was reported and how old it is.
/// The file is only opened while the switch is on.
pub(crate) fn status<Z: TimeZone>(data: &Path, zone: &Z, now: i64) -> Body
where
    Z::Offset: std::fmt::Display,
{
    let on = enabled(data);
    let report = on.then(|| load(data)).flatten().unwrap_or_default();
    let windows = windows(&report, now);
    // The newest report on file, also one whose windows have since reset.
    let newest = Span::ALL.into_iter().filter_map(|s| report.get(s)).map(|r| r.at).filter(|at| *at > 0 && *at <= now + AHEAD_SECS).max();
    let stale = newest.is_some_and(|at| now - at > STALE_SECS);
    let note = match newest {
        _ if !on => "Off.".to_string(),
        None => "No report yet.".to_string(),
        Some(at) if stale => format!("No report since {}.", clock(zone, at, now)),
        Some(at) => format!("Reported by {WHO} at {}.", clock(zone, at, now)),
    };
    let mut body = json!({
        "enabled": on,
        "available": data.is_absolute(),
        "source": Source::LocalProgram,
        "label": format!("Reported by {WHO}"),
        "reported_at": newest.map(rfc3339),
        "age_seconds": newest.map(|at| (now - at).max(0)),
        "stale": stale,
        "note": note,
        "windows": windows.iter().map(|w| json!({
            "window": w.span.key(),
            "name": w.span.words(),
            "used": w.used,
            "resets_at": w.resets_at,
            "stale": w.stale,
            "text": sentence(w, zone, now),
        })).collect::<Vec<_>>(),
    });
    if let Some(c) = report.complimentary.as_ref().filter(|c| c.is_valid()) {
        body["complimentary"] = json!({
            "program_label": c.program_label.trim(),
            "personal_non_transferable": c.personal_non_transferable,
            "expires_at": c.expires_at,
            "expires_at_iso": rfc3339(c.expires_at),
            "expired": c.expires_at <= now,
        });
    }
    body
}

/// The usage meter's answer with the Claude plan slot filled from a report
/// that is not stale. Switched off, the answer is returned as it was.
pub(crate) fn filled(mut answer: Body, data: &Path, now: DateTime<Utc>) -> Body {
    if !enabled(data) {
        return answer;
    }
    let Some(report) = load(data) else { return answer };
    let fresh: Vec<Window> = windows(&report, now.timestamp()).into_iter().filter(|w| w.reading.is_some() && !w.stale).collect();
    let slot = answer["plans"].as_array_mut().and_then(|p| p.iter_mut().find(|s| s["provider"] == "claude"));
    let (Some(slot), false) = (slot, fresh.is_empty()) else { return answer };
    if let Some(w) = fresh.iter().find(|w| w.span == Span::FiveHour) {
        slot["used"] = json!(w.used);
        slot["resets_at"] = json!(w.resets_at);
    }
    slot["windows"] = fresh
        .iter()
        .map(|w| json!({ "window": w.span.key(), "name": w.span.words(), "used": w.used, "resets_at": w.resets_at }))
        .collect();
    answer
}
