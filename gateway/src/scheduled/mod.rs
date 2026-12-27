//! Scheduled tasks (#140): SQLite-persisted one-time, recurring, and
//! event-triggered tasks with notify-channel preferences and run history.
//!
//! Tasks record prompt/workflow intent only; this module never executes
//! arbitrary shell commands directly. Prompt, title, and run summaries are
//! redacted with `crate::sandbox::redact_persisted` before persistence.
//!
//! No artificial plan limits or paywall gates: only sensible per-field
//! sanity bounds are enforced. Every route is owner only.

mod due;
pub(crate) mod events;
pub(crate) use due::{REMINDER, REMINDER_EVENT, REMINDER_LATE};
pub(crate) mod tick;
#[cfg(test)]
mod tests;

use crate::api::AppState;
use crate::db::Database;
use crate::principal::{json_error, OwnerOnly};
use crate::sandbox::redact_persisted;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use chrono::{DateTime, Datelike, Duration, NaiveDateTime, TimeZone, Timelike, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

// Sanity bounds against abusive payloads (never plan/tier limits).
pub const MAX_TITLE_LEN: usize = 200;
pub const MAX_PROMPT_LEN: usize = 16_000;
pub const MAX_SUMMARY_LEN: usize = 4_000;
pub const MAX_CRON_LEN: usize = 128;
pub const MAX_HISTORY_LIMIT: i64 = 200;
pub const MAX_TASKS: i64 = 1_000;

pub const EVENT_TRIGGERS: &[&str] = &[
    "on_session_complete",
    "on_approval_resolved",
    "on_workspace_change",
];

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleKind {
    OneTime,
    Recurring,
    Event,
}

impl ScheduleKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ScheduleKind::OneTime => "one_time",
            ScheduleKind::Recurring => "recurring",
            ScheduleKind::Event => "event",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, Refusal> {
        match s {
            "one_time" => Ok(ScheduleKind::OneTime),
            "recurring" => Ok(ScheduleKind::Recurring),
            "event" => Ok(ScheduleKind::Event),
            other => Err(Refusal::Internal(format!("Unknown schedule kind: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecurringInterval {
    Hourly,
    Daily,
    Weekly,
}

impl RecurringInterval {
    pub fn as_str(&self) -> &'static str {
        match self {
            RecurringInterval::Hourly => "hourly",
            RecurringInterval::Daily => "daily",
            RecurringInterval::Weekly => "weekly",
        }
    }

    pub fn default_cron(&self) -> &'static str {
        match self {
            RecurringInterval::Hourly => "0 * * * *",
            RecurringInterval::Daily => "0 9 * * *",
            RecurringInterval::Weekly => "0 9 * * 1",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "hourly" => Some(RecurringInterval::Hourly),
            "daily" => Some(RecurringInterval::Daily),
            "weekly" => Some(RecurringInterval::Weekly),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Active,
    Paused,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskStatus::Active => "active",
            TaskStatus::Paused => "paused",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, Refusal> {
        match s {
            "active" => Ok(TaskStatus::Active),
            "paused" => Ok(TaskStatus::Paused),
            other => Err(Refusal::Internal(format!("Unknown task status: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyChannel {
    Inbox,
    LocalToast,
    PhonePush,
    None,
}

impl Default for NotifyChannel {
    fn default() -> Self {
        NotifyChannel::Inbox
    }
}

impl NotifyChannel {
    pub fn as_str(&self) -> &'static str {
        match self {
            NotifyChannel::Inbox => "inbox",
            NotifyChannel::LocalToast => "local_toast",
            NotifyChannel::PhonePush => "phone_push",
            NotifyChannel::None => "none",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, Refusal> {
        match s {
            "inbox" => Ok(NotifyChannel::Inbox),
            "local_toast" => Ok(NotifyChannel::LocalToast),
            "phone_push" => Ok(NotifyChannel::PhonePush),
            "none" => Ok(NotifyChannel::None),
            other => Err(Refusal::Internal(format!("Unknown notify channel: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Succeeded,
    Failed,
    Skipped,
    Running,
}

impl RunStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            RunStatus::Succeeded => "succeeded",
            RunStatus::Failed => "failed",
            RunStatus::Skipped => "skipped",
            RunStatus::Running => "running",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, Refusal> {
        match s {
            "succeeded" => Ok(RunStatus::Succeeded),
            "failed" => Ok(RunStatus::Failed),
            "skipped" => Ok(RunStatus::Skipped),
            "running" => Ok(RunStatus::Running),
            other => Err(Refusal::Internal(format!("Unknown run status: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScheduledRunRecord {
    pub id: String,
    pub task_id: String,
    pub status: RunStatus,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScheduledTask {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub schedule_kind: ScheduleKind,
    pub run_at: Option<String>,
    pub interval: Option<String>,
    pub cron_expr: Option<String>,
    pub event_trigger: Option<String>,
    pub notify_channel: NotifyChannel,
    pub status: TaskStatus,
    pub last_run_at: Option<String>,
    pub next_run_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TaskInput {
    pub title: String,
    pub prompt: String,
    pub schedule_kind: ScheduleKind,
    #[serde(default)]
    pub run_at: Option<String>,
    #[serde(default)]
    pub interval: Option<String>,
    #[serde(default)]
    pub cron_expr: Option<String>,
    #[serde(default)]
    pub event_trigger: Option<String>,
    #[serde(default)]
    pub notify_channel: NotifyChannel,
}

#[derive(Debug)]
pub enum Refusal {
    Bad(String),
    NotFound(String),
    Internal(String),
}

impl Refusal {
    pub fn message(&self) -> &str {
        match self {
            Refusal::Bad(m) | Refusal::NotFound(m) | Refusal::Internal(m) => m,
        }
    }

    fn status(&self) -> StatusCode {
        match self {
            Refusal::Bad(_) => StatusCode::BAD_REQUEST,
            Refusal::NotFound(_) => StatusCode::NOT_FOUND,
            Refusal::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl From<anyhow::Error> for Refusal {
    fn from(e: anyhow::Error) -> Self {
        Refusal::Internal(e.to_string())
    }
}

impl From<rusqlite::Error> for Refusal {
    fn from(e: rusqlite::Error) -> Self {
        Refusal::Internal(e.to_string())
    }
}

// ---------------------------------------------------------------------------
// Safe 5-field cron parser & next_run_at computation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CronExpr {
    minutes: Vec<bool>, // len 60 (0..=59)
    hours: Vec<bool>,   // len 24 (0..=23)
    doms: Vec<bool>,    // len 32 (1..=31)
    months: Vec<bool>,  // len 13 (1..=12)
    dows: Vec<bool>,    // len 7  (0=Sun..=6=Sat)
    dom_any: bool,
    dow_any: bool,
}

fn parse_cron_field(
    field: &str,
    min: u32,
    max: u32,
    allow_seven_as_zero: bool,
) -> Result<(Vec<bool>, bool), String> {
    let field = field.trim();
    if field.is_empty() {
        return Err("Cron field cannot be empty.".into());
    }
    let size = (max as usize) + 1;
    let mut allowed = vec![false; size];
    let is_any = field == "*";

    for part in field.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!("Invalid empty item in cron field '{field}'."));
        }
        let (range_part, step) = match part.split_once('/') {
            Some((r, s)) => {
                let step_val: u32 = s
                    .parse()
                    .map_err(|_| format!("Invalid cron step '{s}' in '{part}'."))?;
                if step_val == 0 || step_val > (max - min + 1) {
                    return Err(format!("Cron step '{step_val}' is out of range."));
                }
                (r, step_val)
            }
            None => (part, 1),
        };

        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let start: u32 = a
                .parse()
                .map_err(|_| format!("Invalid cron range start '{a}'."))?;
            let end: u32 = b
                .parse()
                .map_err(|_| format!("Invalid cron range end '{b}'."))?;
            let range_max = if allow_seven_as_zero { 7 } else { max };
            if start < min || end > range_max || start > end {
                return Err(format!("Cron range '{range_part}' must be within {min}-{range_max}."));
            }
            (start, end)
        } else {
            let mut val: u32 = range_part
                .parse()
                .map_err(|_| format!("Invalid cron value '{range_part}'."))?;
            if allow_seven_as_zero && val == 7 {
                val = 0;
            }
            if val < min || val > max {
                return Err(format!("Cron value '{val}' must be within {min}-{max}."));
            }
            // POSIX-style `start/step` runs from `start` through `max`.
            if part.contains('/') {
                (val, max)
            } else {
                (val, val)
            }
        };

        let mut v = start;
        while v <= end {
            let idx = if allow_seven_as_zero && v == 7 { 0 } else { v as usize };
            allowed[idx] = true;
            match v.checked_add(step) {
                Some(next) => v = next,
                None => break,
            }
        }
    }

    if !allowed.iter().any(|b| *b) {
        return Err(format!("Cron field '{field}' matches no values."));
    }
    Ok((allowed, is_any))
}

impl CronExpr {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("Cron expression cannot be empty.".into());
        }
        if trimmed.len() > MAX_CRON_LEN {
            return Err(format!("Cron expression exceeds {MAX_CRON_LEN} characters."));
        }
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        if fields.len() != 5 {
            return Err("Cron expression must have exactly 5 fields: min hour day month weekday.".into());
        }
        let (minutes, _) = parse_cron_field(fields[0], 0, 59, false)?;
        let (hours, _) = parse_cron_field(fields[1], 0, 23, false)?;
        let (doms, dom_any) = parse_cron_field(fields[2], 1, 31, false)?;
        let (months, _) = parse_cron_field(fields[3], 1, 12, false)?;
        let (dows, dow_any) = parse_cron_field(fields[4], 0, 6, true)?;

        Ok(CronExpr {
            minutes,
            hours,
            doms,
            months,
            dows,
            dom_any,
            dow_any,
        })
    }

    fn day_matches(&self, dt: &NaiveDateTime) -> bool {
        let dom_ok = self.doms[dt.day() as usize];
        let dow = dt.weekday().num_days_from_sunday() as usize;
        let dow_ok = self.dows[dow];
        if self.dom_any && self.dow_any {
            true
        } else if self.dom_any {
            dow_ok
        } else if self.dow_any {
            dom_ok
        } else {
            dom_ok || dow_ok
        }
    }

    /// Compute the next UTC occurrence strictly after `after`, searching up to
    /// 4 years ahead so invalid calendar combos (e.g. Feb 31) terminate fast.
    pub fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let start = (after + Duration::minutes(1))
            .with_second(0)?
            .with_nanosecond(0)?;
        let mut cur = start.naive_utc();
        let limit_year = cur.year() + 4;

        let mut steps = 0usize;
        while cur.year() <= limit_year && steps < 500_000 {
            steps += 1;
            if !self.months[cur.month() as usize] {
                let next_month = if cur.month() == 12 {
                    (cur.year() + 1, 1)
                } else {
                    (cur.year(), cur.month() + 1)
                };
                cur = chrono::NaiveDate::from_ymd_opt(next_month.0, next_month.1, 1)?
                    .and_hms_opt(0, 0, 0)?;
                continue;
            }
            if !self.day_matches(&cur) {
                cur = (cur.date() + Duration::days(1)).and_hms_opt(0, 0, 0)?;
                continue;
            }
            if !self.hours[cur.hour() as usize] {
                let next_hour = cur + Duration::hours(1);
                cur = next_hour.date().and_hms_opt(next_hour.hour(), 0, 0)?;
                continue;
            }
            if !self.minutes[cur.minute() as usize] {
                cur += Duration::minutes(1);
                continue;
            }
            return Some(Utc.from_utc_datetime(&cur));
        }
        None
    }
}

pub fn compute_next_run(
    schedule_kind: ScheduleKind,
    status: TaskStatus,
    run_at: Option<&str>,
    cron_expr: Option<&str>,
    interval: Option<&str>,
    last_run_at: Option<&str>,
    now: DateTime<Utc>,
) -> Option<String> {
    if status == TaskStatus::Paused {
        return None;
    }
    match schedule_kind {
        ScheduleKind::OneTime => {
            if last_run_at.is_some() {
                return None;
            }
            let ts = run_at?;
            DateTime::parse_from_rfc3339(ts)
                .ok()
                .map(|dt| dt.with_timezone(&Utc).to_rfc3339())
        }
        ScheduleKind::Recurring => {
            let expr_str = cron_expr
                .filter(|s| !s.trim().is_empty())
                .or_else(|| interval.and_then(RecurringInterval::parse).map(|i| i.default_cron()))?;
            let expr = CronExpr::parse(expr_str).ok()?;
            expr.next_after(now).map(|dt| dt.to_rfc3339())
        }
        ScheduleKind::Event => None,
    }
}

// ---------------------------------------------------------------------------
// Input validation & normalization
// ---------------------------------------------------------------------------

struct NormalizedInput {
    title: String,
    prompt: String,
    schedule_kind: ScheduleKind,
    run_at: Option<String>,
    interval: Option<String>,
    cron_expr: Option<String>,
    event_trigger: Option<String>,
    notify_channel: NotifyChannel,
}

fn normalize_input(
    input: TaskInput,
    now: DateTime<Utc>,
    existing_run_at: Option<&str>,
    existing_channel: Option<&str>,
) -> Result<NormalizedInput, Refusal> {
    // A choice saved earlier stays; it cannot be newly made.
    let channel = input.notify_channel;
    if matches!(channel, NotifyChannel::LocalToast | NotifyChannel::PhonePush) && existing_channel != Some(channel.as_str()) {
        return Err(Refusal::Bad("Phone and desktop alerts are not available. Choose inbox or none.".into()));
    }

    let title = input.title.trim();
    if title.is_empty() {
        return Err(Refusal::Bad("Title is required.".into()));
    }
    if title.chars().count() > MAX_TITLE_LEN {
        return Err(Refusal::Bad(format!("Title must be at most {MAX_TITLE_LEN} characters.")));
    }

    let prompt = input.prompt.trim();
    if prompt.is_empty() {
        return Err(Refusal::Bad("Prompt or instructions are required.".into()));
    }
    if prompt.chars().count() > MAX_PROMPT_LEN {
        return Err(Refusal::Bad(format!("Prompt must be at most {MAX_PROMPT_LEN} characters.")));
    }

    let (run_at, interval, cron_expr, event_trigger) = match input.schedule_kind {
        ScheduleKind::OneTime => {
            let raw = input
                .run_at
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Refusal::Bad("One-time tasks require an ISO timestamp in run_at.".into()))?;
            let parsed = DateTime::parse_from_rfc3339(raw)
                .map_err(|_| Refusal::Bad("run_at must be a valid ISO-8601 / RFC 3339 timestamp.".into()))?
                .with_timezone(&Utc);
            let unchanged = existing_run_at
                .and_then(|prev| DateTime::parse_from_rfc3339(prev).ok())
                .map(|prev| prev.with_timezone(&Utc) == parsed)
                .unwrap_or(false);
            if !unchanged && parsed <= now {
                return Err(Refusal::Bad("One-time date must be in the future.".into()));
            }
            (Some(parsed.to_rfc3339()), None, None, None)
        }
        ScheduleKind::Recurring => {
            let iv = input
                .interval
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let raw_cron = input
                .cron_expr
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let (norm_iv, norm_cron) = match (iv, raw_cron) {
                (Some(iv_str), Some(c)) => {
                    if RecurringInterval::parse(iv_str).is_none() {
                        return Err(Refusal::Bad(format!(
                            "Unknown interval '{iv_str}'. Use hourly, daily, or weekly."
                        )));
                    }
                    let expr = CronExpr::parse(c).map_err(Refusal::Bad)?;
                    if expr.next_after(now).is_none() {
                        return Err(Refusal::Bad("That cron schedule never matches a future date.".into()));
                    }
                    (Some(iv_str.to_string()), Some(c.to_string()))
                }
                (Some(iv_str), None) => {
                    let parsed = RecurringInterval::parse(iv_str).ok_or_else(|| {
                        Refusal::Bad(format!(
                            "Unknown interval '{iv_str}'. Use hourly, daily, or weekly."
                        ))
                    })?;
                    (Some(parsed.as_str().to_string()), Some(parsed.default_cron().to_string()))
                }
                (None, Some(c)) => {
                    let expr = CronExpr::parse(c).map_err(Refusal::Bad)?;
                    if expr.next_after(now).is_none() {
                        return Err(Refusal::Bad("That cron schedule never matches a future date.".into()));
                    }
                    (None, Some(c.to_string()))
                }
                (None, None) => {
                    return Err(Refusal::Bad(
                        "Recurring tasks require an interval (hourly, daily, weekly) or a cron_expr.".into(),
                    ));
                }
            };
            (None, norm_iv, norm_cron, None)
        }
        ScheduleKind::Event => {
            let trigger = input
                .event_trigger
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Refusal::Bad("Event tasks require an event_trigger.".into()))?;
            if !EVENT_TRIGGERS.contains(&trigger) {
                return Err(Refusal::Bad(format!(
                    "Unknown event_trigger '{trigger}'. Supported: {}.",
                    EVENT_TRIGGERS.join(", ")
                )));
            }
            (None, None, None, Some(trigger.to_string()))
        }
    };

    Ok(NormalizedInput {
        title: redact_persisted(title),
        prompt: redact_persisted(prompt),
        schedule_kind: input.schedule_kind,
        run_at,
        interval,
        cron_expr,
        event_trigger,
        notify_channel: input.notify_channel,
    })
}

// ---------------------------------------------------------------------------
// SQLite store
// ---------------------------------------------------------------------------

/// What the "Run now" button of an earlier version saved as a run that
/// succeeded, although nothing had run.
const OLD_MANUAL_RUN: &str = "Manually triggered (intent recorded; scheduled tasks do not run shell commands directly).";

/// Take back what that button claimed. Safe to repeat.
fn repair_manual_runs(conn: &Connection) -> rusqlite::Result<()> {
    let claimed = "SELECT EXISTS (SELECT 1 FROM scheduled_task_runs WHERE status = 'succeeded' AND summary = ?1)";
    // Asked first: most databases need no write.
    if !conn.query_row(claimed, params![OLD_MANUAL_RUN], |r| r.get::<_, bool>(0))? {
        return Ok(());
    }
    let step = crate::db::begin_step(conn)?;
    // A last run that something else set since stays.
    step.execute(
        "UPDATE scheduled_tasks SET last_run_at = NULL WHERE EXISTS (
             SELECT 1 FROM scheduled_task_runs r
             WHERE r.task_id = scheduled_tasks.id AND r.started_at = scheduled_tasks.last_run_at
               AND r.status = 'succeeded' AND r.summary = ?1)",
        params![OLD_MANUAL_RUN],
    )?;
    step.execute(
        "UPDATE scheduled_task_runs SET status = 'skipped', finished_at = NULL
         WHERE status = 'succeeded' AND summary = ?1",
        params![OLD_MANUAL_RUN],
    )?;
    step.commit()
}

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS scheduled_tasks (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            prompt TEXT NOT NULL,
            schedule_kind TEXT NOT NULL CHECK (schedule_kind IN ('one_time', 'recurring', 'event')),
            run_at TEXT,
            interval TEXT,
            cron_expr TEXT,
            event_trigger TEXT,
            notify_channel TEXT NOT NULL CHECK (notify_channel IN ('inbox', 'local_toast', 'phone_push', 'none')),
            status TEXT NOT NULL CHECK (status IN ('active', 'paused')),
            last_run_at TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS scheduled_task_runs (
            id TEXT PRIMARY KEY,
            task_id TEXT NOT NULL REFERENCES scheduled_tasks(id) ON DELETE CASCADE,
            status TEXT NOT NULL CHECK (status IN ('succeeded', 'failed', 'skipped', 'running')),
            started_at TEXT NOT NULL,
            finished_at TEXT,
            summary TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_scheduled_runs_task_id
            ON scheduled_task_runs(task_id, started_at DESC);

        CREATE INDEX IF NOT EXISTS idx_scheduled_runs_succeeded
            ON scheduled_task_runs(summary) WHERE status = 'succeeded';",
    )?;
    // Before the upgrade, which reads what the repair puts right.
    repair_manual_runs(conn)?;
    due::upgrade(conn)
}

fn map_task_row(row: &rusqlite::Row<'_>, now: DateTime<Utc>) -> rusqlite::Result<ScheduledTask> {
    let kind_str: String = row.get(3)?;
    let run_at: Option<String> = row.get(4)?;
    let interval: Option<String> = row.get(5)?;
    let cron_expr: Option<String> = row.get(6)?;
    let event_trigger: Option<String> = row.get(7)?;
    let notify_str: String = row.get(8)?;
    let status_str: String = row.get(9)?;
    let last_run_at: Option<String> = row.get(10)?;

    let schedule_kind = ScheduleKind::from_db(&kind_str)
        .map_err(|e| rusqlite::Error::InvalidColumnType(3, e.message().into(), rusqlite::types::Type::Text))?;
    let notify_channel = NotifyChannel::from_db(&notify_str)
        .map_err(|e| rusqlite::Error::InvalidColumnType(8, e.message().into(), rusqlite::types::Type::Text))?;
    let status = TaskStatus::from_db(&status_str)
        .map_err(|e| rusqlite::Error::InvalidColumnType(9, e.message().into(), rusqlite::types::Type::Text))?;

    // A one-time task shows the reminder still to come.
    let next_run_at = if schedule_kind == ScheduleKind::OneTime {
        let stored: Option<String> = row.get(13)?;
        stored.filter(|due| !due.is_empty() && status == TaskStatus::Active)
    } else {
        compute_next_run(
            schedule_kind,
            status,
            run_at.as_deref(),
            cron_expr.as_deref(),
            interval.as_deref(),
            last_run_at.as_deref(),
            now,
        )
    };

    Ok(ScheduledTask {
        id: row.get(0)?,
        title: row.get(1)?,
        prompt: row.get(2)?,
        schedule_kind,
        run_at,
        interval,
        cron_expr,
        event_trigger,
        notify_channel,
        status,
        last_run_at,
        next_run_at,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

const TASK_COLS: &str = "id, title, prompt, schedule_kind, run_at, interval, cron_expr, event_trigger, notify_channel, status, last_run_at, created_at, updated_at, next_due_at";

pub fn list_tasks(db: &Database) -> Result<Vec<ScheduledTask>, Refusal> {
    let now = Utc::now();
    let tasks = db.with_conn(|conn| {
        migrate(conn)?;
        let sql = format!("SELECT {TASK_COLS} FROM scheduled_tasks ORDER BY created_at DESC");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map([], |r| map_task_row(r, now))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    Ok(tasks)
}

pub fn get_task(db: &Database, id: &str) -> Result<ScheduledTask, Refusal> {
    let now = Utc::now();
    let found = db.with_conn(|conn| {
        migrate(conn)?;
        let sql = format!("SELECT {TASK_COLS} FROM scheduled_tasks WHERE id = ?1");
        let row = conn
            .query_row(&sql, params![id], |r| map_task_row(r, now))
            .optional()?;
        Ok(row)
    })?;
    found.ok_or_else(|| Refusal::NotFound("Scheduled task not found.".into()))
}

pub fn create_task(db: &Database, input: TaskInput) -> Result<ScheduledTask, Refusal> {
    let now = Utc::now();
    let norm = normalize_input(input, now, None, None)?;
    let id = Uuid::new_v4().to_string();
    let now_str = now.to_rfc3339();
    let status = TaskStatus::Active;
    let next_run_at = compute_next_run(
        norm.schedule_kind,
        status,
        norm.run_at.as_deref(),
        norm.cron_expr.as_deref(),
        norm.interval.as_deref(),
        None,
        now,
    );

    let too_many = db.with_conn(|conn| {
        migrate(conn)?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM scheduled_tasks", [], |r| r.get(0))?;
        if count >= MAX_TASKS {
            return Ok(true);
        }
        conn.execute(
            "INSERT INTO scheduled_tasks (
                id, title, prompt, schedule_kind, run_at, interval, cron_expr,
                event_trigger, notify_channel, status, last_run_at, created_at, updated_at, next_due_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11, ?11, ?12)",
            params![
                id,
                norm.title,
                norm.prompt,
                norm.schedule_kind.as_str(),
                norm.run_at,
                norm.interval,
                norm.cron_expr,
                norm.event_trigger,
                norm.notify_channel.as_str(),
                status.as_str(),
                now_str,
                next_run_at.as_deref().unwrap_or_default(),
            ],
        )?;
        Ok(false)
    })?;
    if too_many {
        return Err(Refusal::Bad(format!("Too many saved tasks (limit is {MAX_TASKS}).")));
    }

    Ok(ScheduledTask {
        id,
        title: norm.title,
        prompt: norm.prompt,
        schedule_kind: norm.schedule_kind,
        run_at: norm.run_at,
        interval: norm.interval,
        cron_expr: norm.cron_expr,
        event_trigger: norm.event_trigger,
        notify_channel: norm.notify_channel,
        status,
        last_run_at: None,
        next_run_at,
        created_at: now_str.clone(),
        updated_at: now_str,
    })
}

pub fn update_task(db: &Database, id: &str, input: TaskInput) -> Result<ScheduledTask, Refusal> {
    let now = Utc::now();
    let existing = db.with_conn(|conn| {
        migrate(conn)?;
        let row: Option<(Option<String>, String)> = conn
            .query_row("SELECT run_at, notify_channel FROM scheduled_tasks WHERE id = ?1", params![id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        Ok(row)
    })?;
    let Some((existing_run_at, existing_channel)) = existing else {
        return Err(Refusal::NotFound("Scheduled task not found.".into()));
    };
    let norm = normalize_input(input, now, existing_run_at.as_deref(), Some(&existing_channel))?;
    let now_str = now.to_rfc3339();
    let changed = db.with_conn(|conn| {
        migrate(conn)?;
        let step = crate::db::begin_step(conn)?;
        // The time is worked out again, except that a reminder which is due,
        // or a one-time task already reminded of, stays as it is while the
        // schedule does.
        let n = step.execute(
            "UPDATE scheduled_tasks SET
                title = ?2,
                prompt = ?3,
                schedule_kind = ?4,
                run_at = ?5,
                interval = ?6,
                cron_expr = ?7,
                event_trigger = ?8,
                notify_channel = ?9,
                last_run_at = CASE
                    WHEN ?4 = 'one_time' AND (schedule_kind != 'one_time' OR run_at IS NOT ?5) THEN NULL
                    ELSE last_run_at
                END,
                updated_at = ?10,
                next_due_at = CASE
                    WHEN schedule_kind = ?4 AND run_at IS ?5 AND cron_expr IS ?7
                         AND (next_due_at = '' OR next_due_at <= ?10) THEN next_due_at
                    ELSE NULL
                END
             WHERE id = ?1",
            params![
                id,
                norm.title,
                norm.prompt,
                norm.schedule_kind.as_str(),
                norm.run_at,
                norm.interval,
                norm.cron_expr,
                norm.event_trigger,
                norm.notify_channel.as_str(),
                now_str,
            ],
        )?;
        due::work_out(&step, now)?;
        step.commit()?;
        Ok(n)
    })?;
    if changed == 0 {
        return Err(Refusal::NotFound("Scheduled task not found.".into()));
    }
    get_task(db, id)
}

pub fn set_status(db: &Database, id: &str, status: TaskStatus) -> Result<ScheduledTask, Refusal> {
    let now = Utc::now();
    let changed = db.with_conn(|conn| {
        migrate(conn)?;
        let step = crate::db::begin_step(conn)?;
        // A resumed recurring task starts from now: nothing is owed for the
        // pause. A one-time date that passed meanwhile is still reminded of.
        let n = step.execute(
            "UPDATE scheduled_tasks SET
                next_due_at = CASE
                    WHEN status = 'paused' AND ?2 = 'active' AND schedule_kind = 'recurring' THEN NULL
                    ELSE next_due_at
                END,
                status = ?2,
                updated_at = ?3
             WHERE id = ?1",
            params![id, status.as_str(), now.to_rfc3339()],
        )?;
        due::work_out(&step, now)?;
        step.commit()?;
        Ok(n)
    })?;
    if changed == 0 {
        return Err(Refusal::NotFound("Scheduled task not found.".into()));
    }
    get_task(db, id)
}

pub fn delete_task(db: &Database, id: &str) -> Result<(), Refusal> {
    let changed = db.with_conn(|conn| {
        migrate(conn)?;
        conn.execute("PRAGMA foreign_keys = ON;", [])?;
        conn.execute("DELETE FROM scheduled_task_runs WHERE task_id = ?1", params![id])?;
        let n = conn.execute("DELETE FROM scheduled_tasks WHERE id = ?1", params![id])?;
        Ok(n)
    })?;
    if changed == 0 {
        return Err(Refusal::NotFound("Scheduled task not found.".into()));
    }
    Ok(())
}

pub fn record_run(
    db: &Database,
    task_id: &str,
    status: RunStatus,
    started_at: &str,
    finished_at: Option<&str>,
    summary: &str,
) -> Result<ScheduledRunRecord, Refusal> {
    let trimmed = summary.trim();
    if trimmed.chars().count() > MAX_SUMMARY_LEN {
        return Err(Refusal::Bad(format!("Run summary must be at most {MAX_SUMMARY_LEN} characters.")));
    }
    let redacted = redact_persisted(trimmed);
    let run_id = Uuid::new_v4().to_string();
    let now_str = Utc::now().to_rfc3339();
    let finished = finished_at.map(|s| s.to_string());

    let found = db.with_conn(|conn| {
        migrate(conn)?;
        let exists: Option<String> = conn
            .query_row("SELECT id FROM scheduled_tasks WHERE id = ?1", params![task_id], |r| r.get(0))
            .optional()?;
        if exists.is_none() {
            return Ok(false);
        }
        conn.execute(
            "INSERT INTO scheduled_task_runs (id, task_id, status, started_at, finished_at, summary)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![run_id, task_id, status.as_str(), started_at, finished, redacted],
        )?;
        conn.execute(
            "UPDATE scheduled_tasks SET last_run_at = ?2, updated_at = ?3,
                next_due_at = CASE WHEN schedule_kind = 'one_time' THEN '' ELSE next_due_at END
             WHERE id = ?1",
            params![task_id, started_at, now_str],
        )?;
        Ok(true)
    })?;

    if !found {
        return Err(Refusal::NotFound("Scheduled task not found.".into()));
    }

    Ok(ScheduledRunRecord {
        id: run_id,
        task_id: task_id.to_string(),
        status,
        started_at: started_at.to_string(),
        finished_at: finished,
        summary: redacted,
    })
}

pub fn list_history(db: &Database, task_id: &str) -> Result<Vec<ScheduledRunRecord>, Refusal> {
    let exists = db.with_conn(|conn| {
        migrate(conn)?;
        let id: Option<String> = conn
            .query_row("SELECT id FROM scheduled_tasks WHERE id = ?1", params![task_id], |r| r.get(0))
            .optional()?;
        Ok(id.is_some())
    })?;
    if !exists {
        return Err(Refusal::NotFound("Scheduled task not found.".into()));
    }
    let runs = db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, task_id, status, started_at, finished_at, summary
             FROM scheduled_task_runs
             WHERE task_id = ?1
             ORDER BY started_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![task_id, MAX_HISTORY_LIMIT], |r| {
                let status_str: String = r.get(2)?;
                let status = RunStatus::from_db(&status_str).map_err(|e| {
                    rusqlite::Error::InvalidColumnType(2, e.message().into(), rusqlite::types::Type::Text)
                })?;
                Ok(ScheduledRunRecord {
                    id: r.get(0)?,
                    task_id: r.get(1)?,
                    status,
                    started_at: r.get(3)?,
                    finished_at: r.get(4)?,
                    summary: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    Ok(runs)
}

// ---------------------------------------------------------------------------
// HTTP routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/scheduled", get(list_handler).post(create_handler))
        .route("/scheduled/{id}", put(update_handler).delete(delete_handler))
        .route("/scheduled/{id}/pause", post(pause_handler))
        .route("/scheduled/{id}/resume", post(resume_handler))
        .route("/scheduled/{id}/history", get(history_handler))
}

fn err_response(e: Refusal) -> Response {
    json_error(e.status(), e.message())
}

async fn list_handler(OwnerOnly(_): OwnerOnly, State(state): State<AppState>) -> Response {
    match list_tasks(&state.db) {
        Ok(tasks) => Json(json!({ "tasks": tasks })).into_response(),
        Err(e) => err_response(e),
    }
}

async fn create_handler(
    OwnerOnly(_): OwnerOnly,
    State(state): State<AppState>,
    Json(input): Json<TaskInput>,
) -> Response {
    match create_task(&state.db, input) {
        Ok(task) => (StatusCode::CREATED, Json(json!({ "task": task }))).into_response(),
        Err(e) => err_response(e),
    }
}

async fn update_handler(
    OwnerOnly(_): OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<TaskInput>,
) -> Response {
    match update_task(&state.db, &id, input) {
        Ok(task) => Json(json!({ "task": task })).into_response(),
        Err(e) => err_response(e),
    }
}

async fn pause_handler(
    OwnerOnly(_): OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match set_status(&state.db, &id, TaskStatus::Paused) {
        Ok(task) => Json(json!({ "task": task })).into_response(),
        Err(e) => err_response(e),
    }
}

async fn resume_handler(
    OwnerOnly(_): OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match set_status(&state.db, &id, TaskStatus::Active) {
        Ok(task) => Json(json!({ "task": task })).into_response(),
        Err(e) => err_response(e),
    }
}

async fn delete_handler(
    OwnerOnly(_): OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match delete_task(&state.db, &id) {
        Ok(()) => Json(json!({ "deleted": true, "id": id })).into_response(),
        Err(e) => err_response(e),
    }
}

async fn history_handler(
    OwnerOnly(_): OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match list_history(&state.db, &id) {
        Ok(history) => Json(json!({ "task_id": id, "history": history })).into_response(),
        Err(e) => err_response(e),
    }
}
