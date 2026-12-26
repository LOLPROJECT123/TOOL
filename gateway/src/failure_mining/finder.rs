//! The scan. It only reads: each source is read under its own query-only
//! hold of the database, limited to its newest rows, and sorted after the
//! hold ends.

use super::chat_turns;
use super::taxonomy::{audit_type, run_type, Kind, UNKNOWN};
use crate::benchmark::grade::answer_key;
use crate::benchmark::store::{Trial, TRIAL_FORMAT};
use crate::benchmark::tasks::{self, Grader, Task};
use crate::db::Database;
use crate::sandbox::redact_persisted;
use anyhow::Result;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

/// Newest rows read from each source.
pub const MAX_ROWS: usize = 5000;
pub const MAX_RUNS: usize = 200;
/// Newest event rows searched for blank replies.
pub const EVENT_WINDOW: usize = 10_000;
/// Longest stored payload that is read.
const MAX_PAYLOAD: usize = 64 * 1024;
/// Most findings listed per type. The counts cover all of them.
pub const MAX_LISTED: usize = 200;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub rows: usize,
    pub runs: usize,
    pub events: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { rows: MAX_ROWS, runs: MAX_RUNS, events: EVENT_WINDOW }
    }
}

/// One thing found, and the row it came from.
#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub type_id: &'static str,
    /// eval_trials | eval_runs | audit_log | events | trace_spans
    pub table: &'static str,
    /// `run|arm|task|trial` for a trial, else the row id.
    pub row_id: String,
    /// When the row was written. A trial has no time of its own, so this is
    /// when its run started.
    pub at: String,
    /// The app version, where the row's run recorded one.
    pub app_version: Option<String>,
    /// Recorded values only.
    pub detail: String,
    /// The chat the row belongs to, where it belongs to one.
    pub session_id: Option<String>,
    pub chat_title: Option<String>,
    /// What a regression case keeps. Not redacted yet, never serialized.
    #[serde(skip)]
    pub source: Value,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Count {
    pub type_id: &'static str,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub failures: Vec<Count>,
    pub refusals: Vec<Count>,
    /// Refused or not completed: in neither of the totals above.
    pub unclear: Vec<Count>,
    /// Newest first, at most `MAX_LISTED` of each type.
    pub findings: Vec<Finding>,
    pub refusal_findings: Vec<Finding>,
    pub unclear_findings: Vec<Finding>,
    pub incomplete: bool,
    pub incomplete_reasons: Vec<String>,
    /// Things that are never recorded as rows, so no count includes them.
    pub not_recorded: Vec<&'static str>,
}

pub const NOT_RECORDED: &[&str] = &[
    "Side questions that fail are not counted: of the timing records, only those of chat replies are read.",
    "Failed chat replies are known only from timing records.",
    "Refused tool calls with bad arguments are only counted on the tools side, not kept as rows.",
    "A command that ends with an error code is stored as executed, so it is not counted as a failure.",
    "A command stopped at its time limit can be stored as a sandbox error, not as a timeout.",
    "A model refused because it runs elsewhere is named as that only for eval trials. In a chat it is listed as a request that was not sent; other calls are not listed.",
];

struct Scan {
    out: Vec<Finding>,
    incomplete: Vec<String>,
}

/// Turns the connection query-only and puts it back, whatever happens.
struct ReadOnly<'a>(&'a Connection);

/// Run `f` while holding the database, with writing turned off.
pub(super) fn read_only<T>(db: &Database, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    db.with_conn(|c| {
        let _guard = ReadOnly::new(c)?;
        f(c)
    })
}

impl<'a> ReadOnly<'a> {
    fn new(c: &'a Connection) -> rusqlite::Result<Self> {
        c.pragma_update(None, "query_only", true)?;
        Ok(ReadOnly(c))
    }
}

impl Drop for ReadOnly<'_> {
    fn drop(&mut self) {
        if let Err(e) = self.0.pragma_update(None, "query_only", false) {
            tracing::error!(error = %e, "could not end the read-only scan");
        }
    }
}

/// Every finding, newest first within each source, and why the counts may be
/// short.
pub fn scan_all(db: &Database, limits: Limits) -> Result<(Vec<Finding>, Vec<String>)> {
    collect(db, limits, 0)
}

fn collect(db: &Database, limits: Limits, dropped: u64) -> Result<(Vec<Finding>, Vec<String>)> {
    let mut s = Scan { out: Vec::new(), incomplete: Vec::new() };
    runs(db, limits, &mut s)?;
    trials(db, limits, &mut s)?;
    audit(db, limits, &mut s)?;
    events(db, limits, &mut s)?;
    let (turns, gaps) = chat_turns::read(db, limits, dropped);
    s.out.extend(turns);
    s.incomplete.extend(gaps);
    Ok((s.out, s.incomplete))
}

#[cfg(test)]
pub fn scan(db: &Database, limits: Limits) -> Result<Report> {
    scan_with_drops(db, limits, 0)
}

/// The report. `dropped`: timing records the recorder has lost.
pub fn scan_with_drops(db: &Database, limits: Limits, dropped: u64) -> Result<Report> {
    let (all, incomplete_reasons) = collect(db, limits, dropped)?;
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    for f in &all {
        *counts.entry(f.type_id).or_default() += 1;
    }
    let of_kind = |kind: Kind| -> Vec<Count> {
        chat_turns::all_types()
            .filter(|t| t.kind == kind)
            .filter_map(|t| counts.get(t.id).map(|n| Count { type_id: t.id, count: *n }))
            .collect()
    };
    let (failures, refusals, unclear) = (of_kind(Kind::Failure), of_kind(Kind::Refusal), of_kind(Kind::Unclear));
    let mut all = all;
    // Newest first; an entry with no time goes after the dated ones.
    let dated = |f: &Finding| f.at.starts_with(|c: char| c.is_ascii_digit());
    all.sort_by(|a, b| dated(b).cmp(&dated(a)).then_with(|| b.at.cmp(&a.at)));
    let mut listed: HashMap<&'static str, usize> = HashMap::new();
    let (mut findings, mut refusal_findings, mut unclear_findings) = (Vec::new(), Vec::new(), Vec::new());
    for f in all {
        let n = listed.entry(f.type_id).or_default();
        *n += 1;
        if *n > MAX_LISTED {
            continue;
        }
        match chat_turns::get(f.type_id).map(|t| t.kind) {
            Some(Kind::Refusal) => refusal_findings.push(f),
            Some(Kind::Unclear) => unclear_findings.push(f),
            _ => findings.push(f),
        }
    }
    Ok(Report {
        failures,
        refusals,
        unclear,
        findings,
        refusal_findings,
        unclear_findings,
        incomplete: !incomplete_reasons.is_empty(),
        incomplete_reasons,
        not_recorded: NOT_RECORDED.to_vec(),
    })
}

/// Keep the newest `max` rows, and say so if older ones were left out.
fn limit<T>(rows: &mut Vec<T>, max: usize, what: &str, s: &mut Scan) {
    if rows.len() > max {
        rows.truncate(max);
        s.incomplete.push(format!("Only the newest {max} {what} were read."));
    }
}

fn app_version(provenance: &str) -> Option<String> {
    let v: Value = serde_json::from_str(provenance).ok()?;
    v["app_version"].as_str().map(|s| s.chars().take(40).collect())
}

fn runs(db: &Database, limits: Limits, s: &mut Scan) -> Result<()> {
    type Row = (String, String, String, i64, String, i64);
    let mut rows: Vec<Row> = read_only(db, |c| {
        Ok(c.prepare(
            "SELECT r.id, r.status, r.created_at, r.total_trials, r.provenance_json,
                    (SELECT COUNT(*) FROM eval_trials t WHERE t.run_id = r.id)
             FROM eval_runs r ORDER BY r.created_at DESC LIMIT ?1",
        )?
        .query_map([limits.runs as i64 + 1], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
    })?;
    limit(&mut rows, limits.runs, "eval runs", s);
    let mut short = 0;
    for (id, status, at, total, provenance, done) in rows {
        if done < total {
            short += 1;
        }
        let Some(type_id) = run_type(&status) else { continue };
        s.out.push(Finding {
            type_id,
            table: "eval_runs",
            row_id: id,
            at,
            app_version: app_version(&provenance),
            detail: format!("status={}", clip(&status, 40)),
            session_id: None,
            chat_title: None,
            source: serde_json::json!({ "status": status, "trials_done": done, "trials_planned": total }),
        });
    }
    if short > 0 {
        s.incomplete.push(format!("{short} eval run(s) do not have all their trials recorded."));
    }
    Ok(())
}

pub(super) fn clip(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn sha(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{:02x}", b)).collect()
}

/// The type of a failed trial. Reads the task's shape and the stored reply,
/// never the reason text.
pub fn failed_trial_type(t: &Trial, task: Option<&Task>) -> &'static str {
    if t.category == "tool_call" && t.malformed {
        return "malformed_tool_call";
    }
    // Past the malformed mark, only a reply that is stored whole and
    // unchanged can be looked at.
    if sha(&t.excerpt) != t.reply_sha256 {
        return UNKNOWN;
    }
    if t.excerpt.trim().is_empty() {
        return "empty_reply";
    }
    if t.category == "tool_call" {
        return "wrong_tool_call";
    }
    // The task must still read the same.
    let Some(task) = task.filter(|task| sha(&task.prompt) == t.prompt_sha256) else { return UNKNOWN };
    if answer_key(&task.grader, &t.excerpt).is_none() || task.category == "format" {
        return "wrong_format";
    }
    if let Grader::Evidence { answer, source, .. } = task.grader {
        let given = reply_fields(&t.excerpt);
        let (a, q) = match &given {
            Some(x) => (x.0.as_str(), x.1.as_str()),
            None => return UNKNOWN,
        };
        if !source.contains(q.trim()) || a.trim() == answer {
            return "unsupported_quote";
        }
    }
    "wrong_answer"
}

/// `(answer, evidence)` of an evidence reply that already has that shape.
fn reply_fields(reply: &str) -> Option<(String, String)> {
    let start = reply.find('{')?;
    let end = reply.rfind('}')?;
    let v: Value = serde_json::from_str(reply.get(start..=end)?).ok()?;
    Some((v["answer"].as_str()?.to_string(), v["evidence"].as_str()?.to_string()))
}

/// The model location check's own messages, matched whole.
fn refused_by_model_check(reason: &str) -> bool {
    use crate::providers::model_origin::{FORWARDED, NOT_FOUND, UNCHECKED};
    [FORWARDED, UNCHECKED, NOT_FOUND].contains(&reason)
}

fn trial_type(t: &Trial, task: Option<&Task>) -> Option<&'static str> {
    match t.outcome.as_str() {
        "passed" => None,
        // The run row says why it stopped.
        "stopped" => None,
        "failed" => Some(failed_trial_type(t, task)),
        "not_graded" if t.category == "code" => Some("sandbox_error"),
        // Refused on purpose, whatever the trial had sent before.
        "error" if refused_by_model_check(&t.reason) => Some("gate_model_origin"),
        // With no call sent, nothing shows the provider was at fault.
        "error" if t.calls > 0 => Some("provider_error"),
        _ => Some(UNKNOWN),
    }
}

fn trial_source(t: &Trial) -> Value {
    serde_json::json!({
        "task_id": t.task_id, "category": t.category, "arm": t.arm, "trial": t.trial,
        "outcome": t.outcome, "malformed": t.malformed, "reply": t.excerpt,
    })
}

fn trials(db: &Database, limits: Limits, s: &mut Scan) -> Result<()> {
    type Row = (String, String, String, i64, Option<String>, String, String);
    let mut rows: Vec<Row> = read_only(db, |c| {
        Ok(c.prepare(&format!(
            "SELECT t.run_id, t.arm, t.task_id, t.trial,
                    CASE WHEN length(t.record_json) <= {MAX_PAYLOAD} THEN t.record_json END,
                    r.created_at, r.provenance_json
             FROM eval_trials t JOIN eval_runs r ON r.id = t.run_id
             ORDER BY r.created_at DESC, t.run_id, t.arm, t.task_id, t.trial LIMIT ?1"
        ))?
        .query_map([limits.rows as i64 + 1], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
    })?;
    limit(&mut rows, limits.rows, "eval trials", s);
    let tasks: HashMap<&str, Task> = tasks::tasks().into_iter().map(|t| (t.id, t)).collect();
    // (run, arm, task) -> (a trial passed, the first failed trial).
    let mut seen: BTreeMap<(String, String, String), (bool, Option<Finding>)> = BTreeMap::new();
    let mut unreadable = 0;
    for (run, arm, task_id, number, record, at, provenance) in rows {
        let version = app_version(&provenance);
        let row_id = format!("{run}|{arm}|{task_id}|{number}");
        let parsed = record
            .as_deref()
            .and_then(|r| serde_json::from_str::<Trial>(r).ok())
            .filter(|t| t.format <= TRIAL_FORMAT && !t.task_id.is_empty() && !t.outcome.is_empty());
        let finding = |type_id, detail: String, source| Finding {
            type_id,
            table: "eval_trials",
            row_id: row_id.clone(),
            at: at.clone(),
            app_version: version.clone(),
            detail,
            session_id: None,
            chat_title: None,
            source,
        };
        let Some(t) = parsed else {
            unreadable += 1;
            s.out.push(finding(UNKNOWN, "stored trial could not be read".into(), Value::Null));
            continue;
        };
        let detail = format!("task={} arm={} outcome={}", clip(&t.task_id, 40), clip(&t.arm, 8), clip(&t.outcome, 20));
        let entry = seen.entry((run, arm, task_id)).or_default();
        entry.0 |= t.outcome == "passed";
        if t.outcome == "failed" && entry.1.is_none() {
            entry.1 = Some(finding("changed_between_trials", detail.clone(), trial_source(&t)));
        }
        if let Some(type_id) = trial_type(&t, tasks.get(t.task_id.as_str())) {
            s.out.push(finding(type_id, detail, trial_source(&t)));
        }
    }
    s.out.extend(seen.into_values().filter_map(|(passed, failed)| failed.filter(|_| passed)));
    if unreadable > 0 {
        s.incomplete.push(format!("{unreadable} stored eval trial(s) could not be read."));
    }
    Ok(())
}

fn audit(db: &Database, limits: Limits, s: &mut Scan) -> Result<()> {
    // The last two are the chat's id and title, both NULL for a row written
    // under an internal id.
    type Row = (String, String, String, String, String, String, Option<String>, Option<String>);
    let mut rows: Vec<Row> = read_only(db, |c| {
        Ok(c.prepare(
            "SELECT a.id, a.tool_name, a.outcome, a.sandbox_mode, substr(a.command_or_args, 1, 4096), a.created_at,
                    ss.id, ss.title
             FROM audit_log a LEFT JOIN sessions ss ON ss.id = a.session_id
             ORDER BY a.rowid DESC LIMIT ?1",
        )?
        .query_map([limits.rows as i64 + 1], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
    })?;
    limit(&mut rows, limits.rows, "audit rows", s);
    let mut lost = 0;
    for (id, tool, outcome, mode, command, at, session, title) in rows {
        if outcome == "gatelog_unrecorded" {
            lost += 1;
        }
        let Some(type_id) = audit_type(&tool, &outcome) else { continue };
        s.out.push(Finding {
            type_id,
            table: "audit_log",
            row_id: id,
            at,
            app_version: None,
            detail: format!("tool={} outcome={}", clip(&tool, 40), clip(&outcome, 40)),
            session_id: session,
            chat_title: title.map(|t| clip(&redact_persisted(&t), 120)),
            source: serde_json::json!({ "tool": tool, "outcome": outcome, "sandbox_mode": mode, "command": command }),
        });
    }
    if lost > 0 {
        s.incomplete.push(format!("GateLog could not record {lost} outcome(s)."));
    }
    Ok(())
}

/// Looks only at the newest event rows, and lets SQLite say which replies are
/// blank, so no reply is loaded.
fn events(db: &Database, limits: Limits, s: &mut Scan) -> Result<()> {
    type Row = (String, String, Option<String>, String, String);
    let (cut, mut rows): (bool, Vec<Row>) = read_only(db, |c| {
        let newest: i64 = c.query_row("SELECT COALESCE(MAX(rowid), 0) FROM events", [], |r| r.get(0))?;
        let floor = newest.saturating_sub(limits.events as i64);
        let cut: bool =
            c.query_row("SELECT EXISTS (SELECT 1 FROM events WHERE rowid <= ?1)", [floor], |r| r.get(0))?;
        // blank, unreadable or too long to look at; other replies are left out.
        let rows = c
            .prepare(&format!(
                "SELECT x.id, x.session_id, ss.title, x.ts, x.what FROM (
                     SELECT rowid AS n, id, session_id, ts,
                            CASE
                                WHEN length(payload_json) > {MAX_PAYLOAD} THEN 'long'
                                WHEN NOT json_valid(payload_json) THEN 'unreadable'
                                WHEN json_type(payload_json, '$.text') IS NOT 'text' THEN 'unreadable'
                                WHEN trim(json_extract(payload_json, '$.text'), char(9, 10, 11, 12, 13, 32)) = ''
                                    THEN 'blank'
                            END AS what
                     FROM events
                     WHERE rowid > ?1 AND event_type = 'message' AND actor_kind = 'assistant'
                 ) x LEFT JOIN sessions ss ON ss.id = x.session_id
                 WHERE x.what IS NOT NULL ORDER BY x.n DESC LIMIT ?2"
            ))?
            .query_map([floor, limits.rows as i64 + 1], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok((cut, rows))
    })?;
    if cut {
        s.incomplete.push(format!("Only the newest {} chat records were searched.", limits.events));
    }
    limit(&mut rows, limits.rows, "chat replies", s);
    let mut too_long = 0;
    for (id, session, title, at, what) in rows {
        let (type_id, text) = match what.as_str() {
            "long" => {
                too_long += 1;
                continue;
            }
            "blank" => ("empty_reply", Some("")),
            _ => (UNKNOWN, None),
        };
        s.out.push(Finding {
            type_id,
            table: "events",
            row_id: id,
            at,
            app_version: None,
            detail: "event=message actor=assistant".into(),
            session_id: Some(session),
            chat_title: title.map(|t| clip(&redact_persisted(&t), 120)),
            source: serde_json::json!({ "event_type": "message", "actor_kind": "assistant", "text": text }),
        });
    }
    if too_long > 0 {
        s.incomplete.push(format!("{too_long} long chat replies were not read."));
    }
    Ok(())
}
