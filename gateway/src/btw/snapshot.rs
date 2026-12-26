//! What a side question may see: a copy of the chat taken when it is asked.
//!
//! Everything is read through `Reader`, a second database connection opened
//! read-only, so nothing here can write. Each piece has an id the answer can
//! cite. Text is redacted (secrets and approval codes) and bounded.

use crate::agents::sessions::{RunSnapshot, RunState};
use crate::sandbox::lifecycle::BgView;
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;

const MAX_MESSAGES: i64 = 20;
const MAX_MESSAGE_CHARS: usize = 1200;
const MAX_MESSAGES_TOTAL: usize = 8000;
const MAX_FILES: usize = 30;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Piece {
    pub id: String,
    pub source: String,
    /// When the thing happened, or when it was looked at.
    pub at: String,
    /// False for "not available": such a piece backs no claim.
    pub available: bool,
    pub text: String,
}

/// Values that must never appear in a snapshot, a prompt or a reply.
#[derive(Default)]
pub struct Scrubber {
    /// Upper-cased codes, and the lengths they come in: one pass over a text
    /// covers any number of codes.
    codes: HashSet<Vec<u8>>,
    lengths: BTreeSet<usize>,
    secrets: Vec<String>,
}

impl Scrubber {
    pub fn new(codes: Vec<String>, secrets: Vec<String>) -> Self {
        let codes: HashSet<Vec<u8>> =
            codes.iter().filter(|c| c.len() >= 6 && c.is_ascii()).map(|c| c.to_ascii_uppercase().into_bytes()).collect();
        let lengths = codes.iter().map(Vec::len).collect();
        Scrubber { codes, lengths, secrets }
    }

    pub fn clean(&self, text: &str) -> String {
        let mut out = crate::sandbox::redact_persisted(text);
        for s in self.secrets.iter().filter(|s| s.len() >= 8) {
            out = out.replace(s.as_str(), "[REDACTED_SECRET]");
        }
        self.remove_codes(&out)
    }

    /// Replace every code, whatever its case.
    fn remove_codes(&self, text: &str) -> String {
        // ASCII upper-casing keeps byte positions, and a match is all ASCII,
        // so it starts and ends on character boundaries.
        let hay = text.to_ascii_uppercase().into_bytes();
        let mut found: Vec<(usize, usize)> = Vec::new();
        for start in 0..hay.len() {
            for &len in &self.lengths {
                let Some(window) = hay.get(start..start + len) else { break };
                if self.codes.contains(window) {
                    match found.last_mut() {
                        Some(last) if start < last.1 => last.1 = last.1.max(start + len),
                        _ => found.push((start, start + len)),
                    }
                }
            }
        }
        let mut out = String::with_capacity(text.len());
        let mut from = 0;
        for (start, end) in found {
            out.push_str(&text[from..start]);
            out.push_str("[REDACTED_CODE]");
            from = end;
        }
        out.push_str(&text[from..]);
        out
    }
}

/// A read-only connection to the gateway database.
pub struct Reader(Connection);

impl Reader {
    pub fn open(db_path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Reader(conn))
    }

    #[cfg(test)]
    pub(crate) fn connection(&self) -> &Connection {
        &self.0
    }

    /// Codes are read only so they can be removed from everything else.
    pub fn approval_codes(&self) -> Result<Vec<String>> {
        let mut st = self.0.prepare("SELECT code FROM approvals")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
}

/// Live state the database does not hold, read by the caller.
pub struct Live {
    pub run: Option<RunSnapshot>,
    pub background: Vec<BgView>,
}

struct Builder<'a> {
    scrub: &'a Scrubber,
    now: String,
    pieces: Vec<Piece>,
}

impl Builder<'_> {
    fn push(&mut self, source: &str, at: Option<String>, available: bool, text: String) {
        self.pieces.push(Piece {
            id: format!("S{}", self.pieces.len() + 1),
            source: source.into(),
            at: at.unwrap_or_else(|| self.now.clone()),
            available,
            text: self.scrub.clean(&text),
        });
    }

    fn missing(&mut self, source: &str, why: impl std::fmt::Display) {
        self.push(source, None, false, format!("Not available: {}", why));
    }
}

/// Redacts before cutting, so a cut can never leave half a secret behind.
fn clip(scrub: &Scrubber, s: &str, max: usize) -> String {
    let s = scrub.clean(s);
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}...", &s[..i]),
        None => s,
    }
}

fn tail(scrub: &Scrubber, s: &str, max: usize) -> String {
    let s = scrub.clean(s);
    let n = s.chars().count();
    if n <= max {
        return s;
    }
    format!("...{}", s.chars().skip(n - max).collect::<String>())
}

pub fn take(reader: &Reader, session_id: &str, live: &Live, workspace: &Path, scrub: &Scrubber) -> Vec<Piece> {
    let mut b = Builder { scrub, now: Utc::now().to_rfc3339(), pieces: Vec::new() };
    if let Err(e) = chat(reader, session_id, &mut b) {
        b.missing("chat settings", e);
    }
    if let Err(e) = messages(reader, session_id, &mut b) {
        b.missing("chat messages", e);
    }
    running(session_id, live, &mut b);
    b.missing("agents", "the gateway keeps no record of which agents are working on a chat");
    if let Err(e) = finished(reader, session_id, &mut b) {
        b.missing("finished tool work", e);
    }
    changed_files(workspace, &mut b);
    if let Err(e) = approvals(reader, session_id, &mut b) {
        b.missing("pending approvals", e);
    }
    if let Err(e) = usage(reader, session_id, &mut b) {
        b.missing("cost and usage", e);
    }
    b.pieces
}

fn chat(r: &Reader, sid: &str, b: &mut Builder) -> Result<()> {
    let scrub = b.scrub;
    let text = r.0.query_row(
        "SELECT title, provider, model_id, privacy_class, status FROM sessions WHERE id = ?1",
        params![sid],
        |row| {
            Ok(format!(
                "Chat \"{}\", model {}/{}, privacy {}, status {}.",
                clip(scrub, &row.get::<_, String>(0)?, 120),
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?
            ))
        },
    )?;
    b.push("chat settings", None, true, text);
    Ok(())
}

fn messages(r: &Reader, sid: &str, b: &mut Builder) -> Result<()> {
    let mut st = r.0.prepare(
        "SELECT ts, actor_kind, payload_json FROM events
         WHERE session_id = ?1 AND event_type = 'message' AND compacted = 0 ORDER BY seq DESC LIMIT ?2",
    )?;
    let rows = st
        .query_map(params![sid, MAX_MESSAGES], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut total = 0;
    let mut kept = Vec::new();
    for (ts, who, payload) in rows {
        let v: serde_json::Value = serde_json::from_str(&payload).unwrap_or_default();
        let Some(text) = v["text"].as_str() else { continue };
        let text = clip(b.scrub, text, MAX_MESSAGE_CHARS);
        total += text.chars().count();
        if total > MAX_MESSAGES_TOTAL {
            break;
        }
        kept.push((ts, format!("{}: {}", who, text)));
    }
    if kept.is_empty() {
        b.missing("chat messages", "this chat has no messages");
    }
    for (ts, text) in kept.into_iter().rev() {
        b.push("chat message", Some(ts), true, text);
    }
    Ok(())
}

fn running(sid: &str, live: &Live, b: &mut Builder) {
    match &live.run {
        Some(run) if run.state == RunState::Working => {
            let text = if run.partial_text.is_empty() {
                "A reply is being written; no text yet.".to_string()
            } else {
                format!("A reply is being written. So far (end): {}", tail(b.scrub, &run.partial_text, 1500))
            };
            b.push("reply in progress", Some(run.started_at.clone()), true, text);
        }
        _ => b.push("reply in progress", None, true, "No reply is being written right now.".into()),
    }
    let mine: Vec<&BgView> = live.background.iter().filter(|v| v.session_id == sid).collect();
    if mine.is_empty() {
        b.push("background commands", None, true, "No background commands are recorded for this chat.".into());
    }
    for v in mine.into_iter().take(10) {
        let state = serde_json::to_value(v.state).ok().and_then(|s| s.as_str().map(str::to_string));
        let exit = v.exit_code.map(|c| format!(", exit code {}", c)).unwrap_or_default();
        let text = format!(
            "`{}` is {}{}.",
            clip(b.scrub, &v.argv.join(" "), 200),
            state.unwrap_or_else(|| "in an unknown state".into()),
            exit
        );
        b.push("background command", Some(v.finished_at.clone().unwrap_or_else(|| v.started_at.clone())), true, text);
    }
}

fn finished(r: &Reader, sid: &str, b: &mut Builder) -> Result<()> {
    let mut st = r.0.prepare(
        "SELECT created_at, tool_name, outcome FROM audit_log
         WHERE session_id = ?1 AND tool_name != 'btw' ORDER BY rowid DESC LIMIT 10",
    )?;
    let rows = st
        .query_map(params![sid], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let Some(newest) = rows.first().map(|r| r.0.clone()) else {
        b.push("finished tool work", None, true, "No tool work is recorded for this chat.".into());
        return Ok(());
    };
    let lines: Vec<String> = rows.iter().map(|(ts, tool, out)| format!("{} {}: {}", ts, tool, out)).collect();
    b.push("finished tool work", Some(newest), true, format!("Newest first:\n{}", lines.join("\n")));
    Ok(())
}

/// Names and counts only, through the hardened git wrapper.
fn changed_files(workspace: &Path, b: &mut Builder) {
    const SOURCE: &str = "changed files";
    if !workspace.join(".git").exists() {
        return b.missing(SOURCE, "the workspace is not a git repository");
    }
    let run = || -> Result<Vec<String>> {
        let at = crate::worktrees::host_git_at(workspace, workspace).map_err(anyhow::Error::msg)?;
        let out = crate::worktrees::hardened_git(&at)?
            // `status` must not rewrite the index.
            .args(["--no-optional-locks", "status", "--porcelain", "--ignore-submodules=all"])
            .output()?;
        anyhow::ensure!(out.status.success(), "git status failed");
        Ok(String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()).map(|l| l.trim().to_string()).collect())
    };
    match run() {
        Ok(files) if files.is_empty() => b.push(SOURCE, None, true, "No changed files in the workspace.".into()),
        Ok(files) => {
            let shown: Vec<String> = files.iter().take(MAX_FILES).map(|f| clip(b.scrub, f, 200)).collect();
            let text = format!("{} changed file(s) in the workspace:\n{}", files.len(), shown.join("\n"));
            b.push(SOURCE, None, true, text);
        }
        Err(e) => b.missing(SOURCE, e),
    }
}

/// What and since when. The code column is never selected here.
fn approvals(r: &Reader, sid: &str, b: &mut Builder) -> Result<()> {
    let mut st = r.0.prepare(
        "SELECT action_summary, risk_level, created_at, expires_at FROM approvals
         WHERE session_id = ?1 AND status = 'pending' ORDER BY created_at DESC",
    )?;
    let now = Utc::now();
    let rows = st
        .query_map(params![sid], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let open: Vec<_> = rows
        .into_iter()
        .filter(|a| chrono::DateTime::parse_from_rfc3339(&a.3).is_ok_and(|e| now <= e.with_timezone(&Utc)))
        .take(10)
        .collect();
    if open.is_empty() {
        b.push("pending approvals", None, true, "Nothing is waiting for approval in this chat.".into());
    }
    for (what, risk, since, _) in open {
        let text = format!("Waiting for the owner since {}: {} (risk: {}).", since, clip(b.scrub, &what, 300), risk);
        b.push("pending approval", Some(since), true, text);
    }
    Ok(())
}

fn usage(r: &Reader, sid: &str, b: &mut Builder) -> Result<()> {
    let (n, input, output, cost): (i64, i64, i64, f64) = r.0.query_row(
        "SELECT COUNT(*), COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0), COALESCE(SUM(est_cost_usd), 0.0)
         FROM usage_ledger WHERE session_id = ?1",
        params![sid],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    if n == 0 {
        b.missing("cost and usage", "no model calls are recorded for this chat");
    } else {
        let text = format!(
            "{} model call(s): {} input and {} output tokens, ${:.4} total cost (recorded, partly estimated).",
            n, input, output, cost
        );
        b.push("cost and usage", None, true, text);
    }
    Ok(())
}
