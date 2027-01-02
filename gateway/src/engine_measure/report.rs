//! The figures of one measurement, and what two of them say about each other.
//! A figure the engine did not report is `None`, shown as "unknown".

use serde::{Deserialize, Serialize};

/// Counted rounds. The warm-up is not one of them.
pub(super) const ROUNDS: usize = 3;

/// What one call gave.
#[derive(Debug, Clone, Default)]
pub(super) struct Sample {
    pub read: Option<f64>,
    pub write: Option<f64>,
    /// Tokens written, as the engine counted them.
    pub written: Option<i64>,
    pub cached: Option<i64>,
    /// Prompt tokens as the engine counted them, read and cached.
    pub prompt_tokens: Option<i64>,
    /// Measured by TOOL, from handing the call over to the whole reply.
    pub total_ms: f64,
    /// Fewer than `LEAST_READ` tokens were read, so `read` is `None`.
    pub too_few: bool,
}

/// One round: the short prompt, the long one, and the long one again. The long
/// ones are `None` when the context is too small for them.
#[derive(Debug, Clone, Default)]
pub(super) struct Round {
    pub short: Sample,
    pub long: Option<Sample>,
    pub again: Option<Sample>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Row {
    pub key: String,
    pub label: String,
    /// `tok_per_sec`, `ms` or `tokens`.
    pub unit: String,
    pub median: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// Rounds the engine gave this figure in.
    pub runs: usize,
    /// What a reader has to know about it.
    #[serde(default)]
    pub note: Option<String>,
}

/// A reading speed is given only where at least this many tokens were read.
const LEAST_READ: i64 = 64;
const TOO_FEW: &str = "too few tokens were read to give a speed";

/// The speed and whether too few tokens were read to give one.
pub(super) fn read_speed(tokens: i64, speed: f64) -> (Option<f64>, bool) {
    let enough = tokens >= LEAST_READ;
    (enough.then_some(speed), !enough)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Figures {
    pub rows: Vec<Row>,
    /// Length of the long prompt in characters; 0 when it was not sent.
    pub long_chars: usize,
    pub long_tokens: Option<i64>,
    /// The count is TOOL's estimate, not the engine's.
    pub long_tokens_estimated: bool,
    pub shortened: bool,
    /// Why the long prompt was not measured.
    pub long_skipped: Option<String>,
    pub disturbed: bool,
    /// The server said at every call how busy it was.
    pub could_tell: bool,
    /// Several requests at once; `None`: not measured.
    #[serde(default)]
    pub together: Option<Together>,
}

/// Several requests answered at the same time.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Together {
    /// Slots the server said it has.
    pub slots: Option<u64>,
    /// Why no level was run.
    pub not_run: Option<String>,
    pub levels: Vec<Level>,
}

/// What each request got when `level` of them were sent together. The figures
/// are over all calls of the rounds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Level {
    pub level: u32,
    /// Writing speed per request, as the engine reported it.
    pub speed_median: Option<f64>,
    /// The slowest request.
    pub speed_min: Option<f64>,
    pub speed_max: Option<f64>,
    pub speeds: usize,
    /// Total time per request, measured by TOOL.
    pub time_median: Option<f64>,
    pub time_min: Option<f64>,
    /// The longest.
    pub time_max: Option<f64>,
    pub times: usize,
    /// A reply was too short to give a speed.
    pub too_few: bool,
    /// All `level` requests were answered at the same time in every round.
    pub overlapped: bool,
    pub disturbed: bool,
    pub could_tell: bool,
    /// Why a call of this level failed; then it has no figures.
    pub failed: Option<String>,
}

/// A writing speed is given only where at least this many tokens were written.
const LEAST_WRITTEN: i64 = 32;
const TOO_FEW_WRITTEN: &str = "too few tokens were written to give a speed";

/// The figures of `samples`; the other fields are left to the caller.
pub(super) fn level(level: u32, samples: &[Sample]) -> Level {
    let short = |s: &Sample| s.written.is_some_and(|n| n < LEAST_WRITTEN);
    let speeds: Vec<f64> = samples.iter().filter(|s| !short(s)).filter_map(|s| s.write).collect();
    let times: Vec<f64> = samples.iter().map(|s| s.total_ms.round()).collect();
    let (count, timed) = (speeds.len(), times.len());
    let (speed, time) = (spread(speeds), spread(times));
    Level {
        level,
        // The middle of an even number of values is a mean: round it like them.
        speed_median: speed.map(|s| (s.0 * 10.0).round() / 10.0),
        speed_min: speed.map(|s| s.1),
        speed_max: speed.map(|s| s.2),
        speeds: count,
        time_median: time.map(|s| s.0.round()),
        time_min: time.map(|s| s.1),
        time_max: time.map(|s| s.2),
        times: timed,
        too_few: samples.iter().any(short),
        ..Default::default()
    }
}

/// Key, label and unit of every row.
const ROWS: [(&str, &str, &str); 8] = [
    ("short_write", "Short prompt: writing speed", "tok_per_sec"),
    ("short_total", "Short prompt: total time, measured by TOOL", "ms"),
    ("long_read", "Long prompt: reading speed", "tok_per_sec"),
    ("long_write", "Long prompt: writing speed", "tok_per_sec"),
    ("long_total", "Long prompt: total time, measured by TOOL", "ms"),
    ("again_cached", "Same long prompt again: tokens from the prompt cache", "tokens"),
    ("again_write", "Same long prompt again: writing speed", "tok_per_sec"),
    ("again_total", "Same long prompt again: total time, measured by TOOL", "ms"),
];

fn value(round: &Round, key: &str) -> Option<f64> {
    let (part, what) = key.split_once('_')?;
    let sample = match part {
        "short" => Some(&round.short),
        "long" => round.long.as_ref(),
        _ => round.again.as_ref(),
    }?;
    match what {
        "read" => sample.read,
        "write" => sample.write,
        "cached" => sample.cached.map(|n| n as f64),
        _ => Some(sample.total_ms.round()),
    }
}

/// Median, lowest and highest.
fn spread(mut values: Vec<f64>) -> Option<(f64, f64, f64)> {
    values.sort_by(|a, b| a.total_cmp(b));
    let n = values.len();
    let median = match n {
        0 => return None,
        _ if n % 2 == 1 => values[n / 2],
        _ => (values[n / 2 - 1] + values[n / 2]) / 2.0,
    };
    Some((median, values[0], values[n - 1]))
}

/// The rows of `rounds`; the other fields are left to the caller.
pub(super) fn rows(rounds: &[Round]) -> Vec<Row> {
    ROWS.iter()
        .map(|(key, label, unit)| {
            let values: Vec<f64> = rounds.iter().filter_map(|r| value(r, key)).collect();
            let runs = values.len();
            let spread = spread(values);
            Row {
                key: key.to_string(),
                label: label.to_string(),
                unit: unit.to_string(),
                median: spread.map(|s| s.0),
                min: spread.map(|s| s.1),
                max: spread.map(|s| s.2),
                runs,
                note: (*key == "long_read" && rounds.iter().any(|r| r.long.as_ref().is_some_and(|s| s.too_few)))
                    .then(|| TOO_FEW.to_string()),
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct Verdict {
    pub key: String,
    pub text: String,
}

fn number(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

/// What row `a` and row `b` say. Both have all their values; `each` says how
/// many that is.
fn compare(a: &Row, b: &Row, each: &str) -> Option<String> {
    let (a_mid, a_min, a_max) = (a.median?, a.min?, a.max?);
    let (b_mid, b_min, b_max) = (b.median?, b.min?, b.max?);
    if a_max >= b_min && b_max >= a_min {
        return Some("No clear difference.".into());
    }
    if a.unit == "tokens" {
        let more = if b_mid > a_mid { "more" } else { "fewer" };
        return Some(format!(
            "{more} tokens came from the cache with B: {} against {} with A ({each}).",
            number(b_mid),
            number(a_mid)
        ));
    }
    let percent = ((b_mid - a_mid) / a_mid * 100.0).abs().round();
    let percent = if percent < 1.0 { "less than 1".to_string() } else { format!("{percent:.0}") };
    let higher = b_mid > a_mid;
    let how = match (a.unit.as_str(), higher) {
        ("ms", true) => "longer",
        ("ms", false) => "shorter",
        (_, true) => "faster",
        (_, false) => "slower",
    };
    Some(format!("{percent} % {how} with B ({each})."))
}

/// What B's several requests at once say beside A's, level by level.
fn level_verdicts(a: &Together, b: &Together) -> Vec<Verdict> {
    if a.slots != b.slots {
        return vec![Verdict {
            key: "together".into(),
            text: "Several at once: Not compared: A and B ran with different numbers of slots.".into(),
        }];
    }
    let mut all = Vec::new();
    for one in &a.levels {
        let Some(two) = b.levels.iter().find(|l| l.level == one.level) else { continue };
        let wanted = ROUNDS * one.level as usize;
        let either = |is: fn(&Level) -> bool| is(one) || is(two);
        let reason = if either(|l| l.failed.is_some()) {
            Some("a request failed")
        } else if either(|l| l.disturbed) {
            Some("something else used the model while measuring")
        } else if either(|l| !l.overlapped) {
            Some("not all requests were seen being answered at the same time")
        } else {
            None
        };
        let name = format!("{} at once", one.level);
        let row = |l: &Level, write: bool| Row {
            key: String::new(),
            label: String::new(),
            unit: if write { "tok_per_sec" } else { "ms" }.into(),
            median: if write { l.speed_median } else { l.time_median },
            min: if write { l.speed_min } else { l.time_min },
            max: if write { l.speed_max } else { l.time_max },
            runs: if write { l.speeds } else { l.times },
            note: None,
        };
        for (write, key, what) in [(true, "write", "writing speed per request"), (false, "total", "total time")] {
            let (x, y) = (row(one, write), row(two, write));
            let text = match reason {
                Some(why) => format!("Not compared: {why}."),
                None if write && either(|l| l.too_few) => format!("Not compared: {TOO_FEW_WRITTEN}."),
                None if x.runs < wanted || y.runs < wanted => "Not compared: unknown.".into(),
                None => match compare(&x, &y, &format!("{wanted} values each")) {
                    Some(text) => text,
                    None => continue,
                },
            };
            all.push(Verdict { key: format!("together_{}_{key}", one.level), text: format!("{name}: {what}: {text}") });
        }
    }
    all
}

/// What B's figures say beside A's. Nothing is claimed where a side was
/// disturbed, a figure is missing in a round, or the long prompts differed.
pub(super) fn verdicts(a: &Figures, b: &Figures) -> Vec<Verdict> {
    if a.disturbed || b.disturbed {
        return vec![Verdict {
            key: "disturbed".into(),
            text: "No comparison: something else used the model while measuring.".into(),
        }];
    }
    let levels = match (&a.together, &b.together) {
        (Some(a), Some(b)) => level_verdicts(a, b),
        _ => Vec::new(),
    };
    a.rows
        .iter()
        .filter_map(|row| {
            let other = b.rows.iter().find(|r| r.key == row.key)?;
            let text = if !row.key.starts_with("short") && a.long_chars != b.long_chars {
                "Not compared: A and B used different long prompts.".to_string()
            } else if row.note.as_deref() == Some(TOO_FEW) || other.note.as_deref() == Some(TOO_FEW) {
                format!("Not compared: {TOO_FEW}.")
            } else if row.runs < ROUNDS || other.runs < ROUNDS {
                "Not compared: unknown.".to_string()
            } else {
                compare(row, other, &format!("{ROUNDS} runs each"))?
            };
            Some(Verdict { key: row.key.clone(), text: format!("{}: {text}", row.label) })
        })
        .chain(levels)
        .collect()
}
