//! OpenSpec-format change folders with owner approval before "applied" (issue #40).
//!
//! A change is a folder `<workspace>/openspec/changes/<id>/` holding
//! `proposal.md` and `tasks.md`, plus a `status.json` written for people and
//! git diffs. The gateway never reads `status.json`: the state of every
//! change lives only in the `openspec_changes` table. Editing or forging the
//! file changes nothing.
//!
//! Approval: creating a change opens a normal pending approval in the
//! owner's approvals list, bound (SHA-256) to this workspace, chat session,
//! change id and the exact bytes of `proposal.md` + `tasks.md`. The code is
//! never returned to whoever created the change. The owner approves through
//! `POST /api/openspec/changes/{id}/decide` with the content hash of the
//! text they were shown; it must equal the files now and the text the
//! request is bound to. Approving by code (generic approvals route, inbox
//! cards) is refused for these approvals in `Database::decide_approval`;
//! denying by code still works. "Mark as applied"
//! re-hashes the files and uses the approval up once
//! (`consume_granted_approval`); an edit after the approval was requested,
//! an approval for another change, or a sandbox approval does not match.
//!
//! "Mark as applied" only records the state. It does not run the tasks.
//!
//! Every route is owner-only (agents are refused by the middleware
//! allowlist and again by the `OwnerOnly` extractor).
//!
//! File safety: the `openspec`, `changes`, `archive` and change folders, and
//! the files read, must not be symlinks or junctions; the change folder is
//! made with `create_dir` (fails if anything is already there); files are
//! written to a fresh temp file (`create_new`) then renamed over the target,
//! so a hard link planted at a target name is replaced, not written through.
//! Limit: the link checks and the later file operations are separate steps,
//! so a program running at the same time with write access to the workspace
//! (such as a sandboxed tool) could swap a folder for a link in between.

use crate::db::{Database, GrantOutcome};
use crate::principal::{json_error, OwnerOnly};
use axum::{
    body::HttpBody,
    extract::{FromRequest, Path as AxPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const MAX_CHANGE_ID: usize = 64;
pub const MAX_TITLE: usize = 200;
pub const MAX_PROPOSAL_BYTES: usize = 256 * 1024;
pub const MAX_TASKS: usize = 200;
pub const MAX_TASK_CHARS: usize = 500;
/// Largest `proposal.md` / `tasks.md` read back from disk.
pub const MAX_FILE_BYTES: u64 = 512 * 1024;
/// How long the owner has to decide before the request must be renewed.
pub const APPROVAL_TTL_HOURS: i64 = 24;

const APPLY_DOMAIN: &str = "openspec-apply";
/// `risk_level` of OpenSpec approvals. `Database::decide_approval` refuses
/// to approve these by code (generic approvals route and inbox cards);
/// they are approved only through `decide_change`, which checks the text
/// the owner was shown.
pub const OPENSPEC_RISK: &str = "openspec";

/// Called from `Database::migrate`.
pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        -- OpenSpec change state. The only source of truth; status.json on
        -- disk is a write-only mirror.
        CREATE TABLE IF NOT EXISTS openspec_changes (
            change_id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            title TEXT NOT NULL,
            state TEXT NOT NULL CHECK (state IN ('proposed', 'applied', 'archived')),
            content_sha256 TEXT NOT NULL,
            approval_id TEXT,
            approved_by TEXT,
            created_by TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        "#,
    )
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SpecError {
    pub status: StatusCode,
    pub msg: String,
}

fn err(status: StatusCode, msg: impl Into<String>) -> SpecError {
    SpecError { status, msg: msg.into() }
}
fn bad(msg: impl Into<String>) -> SpecError {
    err(StatusCode::BAD_REQUEST, msg)
}
fn internal(e: impl std::fmt::Display) -> SpecError {
    err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

type SResult<T> = std::result::Result<T, SpecError>;

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

const WINDOWS_RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1",
    "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9", "com0", "lpt0",
];

/// Lowercase letters, digits and '-', starting with a letter or digit.
/// Uppercase is refused rather than folded so two ids can never name the
/// same folder on a case-insensitive file system.
pub fn validate_change_id(id: &str) -> SResult<()> {
    if id.is_empty() || id.len() > MAX_CHANGE_ID {
        return Err(bad(format!("The change name must be 1-{} characters.", MAX_CHANGE_ID)));
    }
    if !id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return Err(bad("The change name may use only lowercase letters (a-z), digits and '-'."));
    }
    if id.starts_with('-') {
        return Err(bad("The change name must start with a letter or digit."));
    }
    if WINDOWS_RESERVED.contains(&id) {
        return Err(bad(format!("'{}' is a reserved device name on Windows. Pick another name.", id)));
    }
    Ok(())
}

fn one_line(field: &str, s: &str, max_chars: usize) -> SResult<()> {
    if s.trim().is_empty() {
        return Err(bad(format!("The {} must not be empty.", field)));
    }
    if s.chars().count() > max_chars {
        return Err(bad(format!("The {} must be at most {} characters.", field, max_chars)));
    }
    if s.chars().any(|c| c.is_control()) {
        return Err(bad(format!("The {} must be one line (no line breaks or control characters).", field)));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Hashing
// ---------------------------------------------------------------------------

fn lp(h: &mut Sha256, bytes: &[u8]) {
    h.update((bytes.len() as u64).to_be_bytes());
    h.update(bytes);
}

fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{:02x}", b)).collect()
}

/// SHA-256 over the length-prefixed bytes of `proposal.md` then `tasks.md`.
pub fn content_sha256(proposal: &[u8], tasks: &[u8]) -> String {
    let mut h = Sha256::new();
    lp(&mut h, proposal);
    lp(&mut h, tasks);
    hex(&h.finalize())
}

/// What an approval to mark a change as applied is bound to.
pub fn apply_action_hash(workspace_canon: &str, session_id: &str, change_id: &str, content_sha: &str) -> String {
    let mut h = Sha256::new();
    lp(&mut h, APPLY_DOMAIN.as_bytes());
    lp(&mut h, workspace_canon.as_bytes());
    lp(&mut h, session_id.as_bytes());
    lp(&mut h, change_id.as_bytes());
    lp(&mut h, content_sha.as_bytes());
    hex(&h.finalize())
}

fn workspace_canon(ws: &Path) -> SResult<String> {
    std::fs::create_dir_all(ws).map_err(internal)?;
    let c = std::fs::canonicalize(ws).map_err(internal)?;
    Ok(c.to_string_lossy().into_owned())
}

// ---------------------------------------------------------------------------
// File safety
// ---------------------------------------------------------------------------

/// Symlink, junction or any other reparse point.
fn is_link(m: &std::fs::Metadata) -> bool {
    if m.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// `p` must be a real directory (not a link). With `create`, a missing one
/// is made with `create_dir` (no parents).
fn real_dir(p: &Path, create: bool) -> SResult<()> {
    match std::fs::symlink_metadata(p) {
        Ok(m) => {
            if is_link(&m) {
                return Err(err(
                    StatusCode::FORBIDDEN,
                    format!("'{}' is a link (symlink or junction). OpenSpec folders must be real folders. Nothing was changed.", name_of(p)),
                ));
            }
            if !m.is_dir() {
                return Err(err(StatusCode::CONFLICT, format!("'{}' is not a folder. Nothing was changed.", name_of(p))));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && create => {
            match std::fs::create_dir(p) {
                Ok(()) => Ok(()),
                // Raced with another create: check what is there now.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => real_dir(p, false),
                Err(e) => Err(internal(e)),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(err(StatusCode::NOT_FOUND, format!("'{}' does not exist.", name_of(p))))
        }
        Err(e) => Err(internal(e)),
    }
}

fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn confine(ws: &Path, rel: &str) -> SResult<()> {
    crate::sandbox::resolve_confined_path(ws, rel)
        .map(|_| ())
        .map_err(|e| err(StatusCode::FORBIDDEN, format!("{} Nothing was changed.", e)))
}

/// Refuse an OpenSpec folder that lies in a repository's git settings.
fn confine_write(ws: &Path, rel: &str) -> SResult<()> {
    crate::sandbox::git_guard::resolve_for_write(ws, rel)
        .map(|_| ())
        .map_err(|e| err(StatusCode::FORBIDDEN, format!("{} Nothing was changed.", e)))
}

/// `<ws>/openspec/<sub>`, every level checked (and created if asked).
fn spec_dir(ws: &Path, sub: &str, create: bool) -> SResult<PathBuf> {
    std::fs::create_dir_all(ws).map_err(internal)?;
    // Confinement is checked before each folder is made, so nothing is
    // created through a link that leads out of the workspace.
    let open = ws.join("openspec");
    confine(ws, "openspec")?;
    real_dir(&open, create)?;
    let d = open.join(sub);
    confine(ws, &format!("openspec/{}", sub))?;
    real_dir(&d, create)?;
    Ok(d)
}

/// Existing change folder, checked.
fn change_dir(ws: &Path, id: &str) -> SResult<PathBuf> {
    validate_change_id(id)?;
    let changes = spec_dir(ws, "changes", false)?;
    let d = changes.join(id);
    real_dir(&d, false)?;
    confine(ws, &format!("openspec/changes/{}", id))?;
    Ok(d)
}

/// Read a regular, non-link file of at most `MAX_FILE_BYTES`.
fn read_limited(p: &Path) -> SResult<Vec<u8>> {
    let m = std::fs::symlink_metadata(p).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            err(StatusCode::CONFLICT, format!("'{}' is missing from the change folder.", name_of(p)))
        } else {
            internal(e)
        }
    })?;
    if is_link(&m) || !m.is_file() {
        return Err(err(StatusCode::FORBIDDEN, format!("'{}' must be a regular file, not a link or folder.", name_of(p))));
    }
    if m.len() > MAX_FILE_BYTES {
        return Err(err(StatusCode::CONFLICT, format!("'{}' is larger than {} KB.", name_of(p), MAX_FILE_BYTES / 1024)));
    }
    let f = std::fs::File::open(p).map_err(internal)?;
    let mut buf = Vec::new();
    f.take(MAX_FILE_BYTES + 1).read_to_end(&mut buf).map_err(internal)?;
    if buf.len() as u64 > MAX_FILE_BYTES {
        return Err(err(StatusCode::CONFLICT, format!("'{}' is larger than {} KB.", name_of(p), MAX_FILE_BYTES / 1024)));
    }
    Ok(buf)
}

/// Write `bytes` to `dir/name` through a new temp file and a rename. The
/// rename replaces whatever directory entry was at `name` (file, hard link
/// or link) instead of writing through it.
fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> SResult<()> {
    let dir = std::fs::canonicalize(dir).map_err(internal)?;
    crate::sandbox::git_guard::check_write(name, &dir.join(name)).map_err(|e| err(StatusCode::FORBIDDEN, e))?;
    let tmp = dir.join(format!(".{}.{}.tmp", name, uuid::Uuid::new_v4().simple()));
    let res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, dir.join(name))
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(internal(e));
    }
    Ok(())
}

fn read_change_files(dir: &Path) -> SResult<(Vec<u8>, Vec<u8>)> {
    Ok((read_limited(&dir.join("proposal.md"))?, read_limited(&dir.join("tasks.md"))?))
}

// ---------------------------------------------------------------------------
// Database
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct ChangeRow {
    pub change_id: String,
    pub session_id: String,
    pub title: String,
    pub state: String,
    pub content_sha256: String,
    pub approval_id: Option<String>,
    pub approved_by: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

const ROW_COLS: &str =
    "change_id, session_id, title, state, content_sha256, approval_id, approved_by, created_by, created_at, updated_at";

fn row_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChangeRow> {
    Ok(ChangeRow {
        change_id: r.get(0)?,
        session_id: r.get(1)?,
        title: r.get(2)?,
        state: r.get(3)?,
        content_sha256: r.get(4)?,
        approval_id: r.get(5)?,
        approved_by: r.get(6)?,
        created_by: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

pub fn get_row(db: &Database, id: &str) -> SResult<Option<ChangeRow>> {
    db.with_conn(|c| {
        Ok(c.query_row(&format!("SELECT {} FROM openspec_changes WHERE change_id = ?1", ROW_COLS), params![id], row_from)
            .optional()?)
    })
    .map_err(internal)
}

pub(crate) fn require_row(db: &Database, id: &str) -> SResult<ChangeRow> {
    get_row(db, id)?.ok_or_else(|| err(StatusCode::NOT_FOUND, format!("No change named '{}'.", id)))
}

pub fn list_rows(db: &Database) -> SResult<Vec<ChangeRow>> {
    db.with_conn(|c| {
        let mut stmt =
            c.prepare(&format!("SELECT {} FROM openspec_changes ORDER BY created_at DESC LIMIT 500", ROW_COLS))?;
        let rows = stmt.query_map([], row_from)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .map_err(internal)
}

/// Plain status of a change's approval request, for the UI.
/// One of: none, waiting, approved, denied, expired, used.
pub fn approval_status(db: &Database, approval_id: Option<&str>) -> String {
    let Some(id) = approval_id else { return "none".into() };
    let row: Option<(String, String, Option<String>)> = db
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT status, expires_at, consumed_at FROM approvals WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
        })
        .ok()
        .flatten();
    let Some((status, expires_at, consumed_at)) = row else { return "none".into() };
    if consumed_at.is_some() {
        return "used".into();
    }
    let expired = chrono::DateTime::parse_from_rfc3339(&expires_at)
        .map(|e| Utc::now() > e.with_timezone(&Utc))
        .unwrap_or(true);
    match status.as_str() {
        "denied" => "denied".into(),
        "pending" | "approved" if expired => "expired".into(),
        "pending" => "waiting".into(),
        "approved" => "approved".into(),
        _ => "expired".into(),
    }
}

fn audit(db: &Database, row_session: &str, actor: &str, tool: &str, id: &str, approval_id: Option<&str>, approver: Option<&str>, outcome: &str, reason: &str) {
    let _ = db.record_audit(row_session, actor, tool, id, "none", approval_id, approver, outcome, reason);
}

/// Mirror the database state to `status.json`, for people and git diffs.
fn write_status_mirror(dir: &Path, row: &ChangeRow) -> SResult<()> {
    let v = json!({
        "note": "Written for reading only. Harness never reads this file; the database holds the real state.",
        "change_id": row.change_id,
        "title": row.title,
        "state": row.state,
        "session_id": row.session_id,
        "content_sha256": row.content_sha256,
        "approval_id": row.approval_id,
        "approved_by": row.approved_by,
        "updated_at": row.updated_at,
    });
    write_atomic(dir, "status.json", serde_json::to_string_pretty(&v).unwrap_or_default().as_bytes())
}

fn open_approval(db: &Database, ws_canon: &str, row_session: &str, id: &str, title: &str, sha: &str, requested_by: &str) -> SResult<String> {
    let hash = apply_action_hash(ws_canon, row_session, id, sha);
    let expires = (Utc::now() + chrono::Duration::hours(APPROVAL_TTL_HOURS)).to_rfc3339();
    let summary = format!(
        "OpenSpec: mark change '{}' as applied ({}). Content SHA-256 {}. This records the state only; it runs no tasks.",
        id,
        title,
        &sha[..12]
    );
    // The code is dropped here on purpose: the owner reads it from the
    // approvals list (`GET /api/approvals`); the creator never gets it.
    let (public, _code) = db
        .create_pending_requested_approval(row_session, &summary, Some(&hash), OPENSPEC_RISK, &expires, requested_by)
        .map_err(internal)?;
    public["id"].as_str().map(str::to_string).ok_or_else(|| internal("approval has no id"))
}

// ---------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateReq {
    pub session_id: String,
    pub change_id: String,
    pub title: String,
    pub proposal_md: String,
    #[serde(default)]
    pub tasks: Vec<String>,
}

pub fn create_change(db: &Database, ws: &Path, actor: &str, requested_by: &str, req: &CreateReq) -> SResult<ChangeRow> {
    let id = req.change_id.as_str();
    validate_change_id(id)?;
    one_line("title", &req.title, MAX_TITLE)?;
    if req.proposal_md.trim().is_empty() {
        return Err(bad("The proposal must not be empty."));
    }
    if req.proposal_md.len() > MAX_PROPOSAL_BYTES {
        return Err(bad(format!("The proposal must be at most {} KB.", MAX_PROPOSAL_BYTES / 1024)));
    }
    if req.proposal_md.contains('\0') {
        return Err(bad("The proposal must not contain NUL characters."));
    }
    if req.tasks.len() > MAX_TASKS {
        return Err(bad(format!("At most {} tasks.", MAX_TASKS)));
    }
    // Each task becomes one "- [ ] ..." line of tasks.md, so a line break
    // inside one task would let it add lines of its own.
    for t in &req.tasks {
        one_line("task", t, MAX_TASK_CHARS)?;
    }
    if req.session_id.is_empty() || req.session_id.len() > 128 {
        return Err(bad("session_id is required."));
    }
    if db.get_session(&req.session_id).map_err(internal)?.is_none() {
        return Err(err(StatusCode::NOT_FOUND, "That chat session does not exist."));
    }
    if get_row(db, id)?.is_some() {
        return Err(err(StatusCode::CONFLICT, format!("A change named '{}' already exists (it may be archived).", id)));
    }

    let ws_canon = workspace_canon(ws)?;
    // The whole path first, so a refusal leaves no folder behind.
    confine_write(ws, &format!("openspec/changes/{}/proposal.md", id))?;
    let changes = spec_dir(ws, "changes", true)?;
    let dir = changes.join(id);
    confine(ws, &format!("openspec/changes/{}", id))?;
    match std::fs::create_dir(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(err(StatusCode::CONFLICT, format!("A folder named '{}' is already in openspec/changes. Nothing was changed.", id)))
        }
        Err(e) => return Err(internal(e)),
    }
    real_dir(&dir, false)?;

    let proposal = format!("# {}\n\n{}\n", req.title.trim(), req.proposal_md.trim_end());
    let mut tasks = String::from("# Tasks\n\n");
    for t in &req.tasks {
        tasks.push_str(&format!("- [ ] {}\n", t.trim()));
    }
    write_atomic(&dir, "proposal.md", proposal.as_bytes())?;
    write_atomic(&dir, "tasks.md", tasks.as_bytes())?;
    let sha = content_sha256(proposal.as_bytes(), tasks.as_bytes());

    let approval_id = open_approval(db, &ws_canon, &req.session_id, id, req.title.trim(), &sha, requested_by)?;
    let now = Utc::now().to_rfc3339();
    let row = ChangeRow {
        change_id: id.to_string(),
        session_id: req.session_id.clone(),
        title: req.title.trim().to_string(),
        state: "proposed".into(),
        content_sha256: sha,
        approval_id: Some(approval_id),
        approved_by: None,
        created_by: actor.to_string(),
        created_at: now.clone(),
        updated_at: now,
    };
    db.with_conn(|c| {
        c.execute(
            &format!("INSERT INTO openspec_changes ({}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)", ROW_COLS),
            params![
                row.change_id,
                row.session_id,
                row.title,
                row.state,
                row.content_sha256,
                row.approval_id,
                row.approved_by,
                row.created_by,
                row.created_at,
                row.updated_at
            ],
        )?;
        Ok(())
    })
    .map_err(|_| err(StatusCode::CONFLICT, format!("A change named '{}' already exists.", id)))?;
    write_status_mirror(&dir, &row)?;
    audit(db, &row.session_id, actor, "openspec.create", id, row.approval_id.as_deref(), None, "created", "waiting for owner approval");
    Ok(row)
}

/// Full text of a change plus whether it still matches what was approved.
pub fn read_change(db: &Database, ws: &Path, id: &str) -> SResult<Value> {
    validate_change_id(id)?;
    let row = require_row(db, id)?;
    let (proposal, tasks, current_sha) = if row.state == "archived" {
        let archive = spec_dir(ws, "archive", false)?;
        let d = archive.join(id);
        real_dir(&d, false)?;
        let (p, t) = read_change_files(&d)?;
        let s = content_sha256(&p, &t);
        (p, t, s)
    } else {
        let d = change_dir(ws, id)?;
        let (p, t) = read_change_files(&d)?;
        let s = content_sha256(&p, &t);
        (p, t, s)
    };
    Ok(json!({
        "change": row,
        "approval_status": approval_status(db, row.approval_id.as_deref()),
        "proposal_md": String::from_utf8_lossy(&proposal),
        "tasks_md": String::from_utf8_lossy(&tasks),
        "current_content_sha256": current_sha,
        "unchanged_since_request": current_sha == row.content_sha256,
    }))
}

/// Ask for a new approval, bound to the files as they are now. Allowed
/// after the last request was denied or expired, or when the files no
/// longer match the text the current request (waiting or approved) is
/// bound to; that request is retired so it can never be used.
pub fn renew_approval(db: &Database, ws: &Path, actor: &str, requested_by: &str, id: &str) -> SResult<ChangeRow> {
    validate_change_id(id)?;
    let row = require_row(db, id)?;
    if row.state != "proposed" {
        return Err(err(StatusCode::CONFLICT, format!("This change is already {}.", row.state)));
    }
    let ws_canon = workspace_canon(ws)?;
    let dir = change_dir(ws, id)?;
    let (p, t) = read_change_files(&dir)?;
    let sha = content_sha256(&p, &t);
    let st = approval_status(db, row.approval_id.as_deref());
    let changed = sha != row.content_sha256;
    match st.as_str() {
        "denied" | "expired" | "none" => {}
        "waiting" | "approved" if changed => {
            // Retire the old request: it is bound to text nobody can see any more.
            if let Some(old) = row.approval_id.as_deref() {
                db.with_conn(|c| {
                    Ok(c.execute(
                        "UPDATE approvals SET status = 'expired' WHERE id = ?1 AND consumed_at IS NULL AND status IN ('pending', 'approved')",
                        params![old],
                    )?)
                })
                .map_err(internal)?;
            }
        }
        _ => {
            return Err(err(
                StatusCode::CONFLICT,
                format!("The current approval request is {} and the files have not changed, so there is nothing new to approve.", st),
            ))
        }
    }
    let approval_id = open_approval(db, &ws_canon, &row.session_id, id, &row.title, &sha, requested_by)?;
    let now = Utc::now().to_rfc3339();
    let n = db
        .with_conn(|c| {
            Ok(c.execute(
                "UPDATE openspec_changes SET approval_id = ?1, content_sha256 = ?2, updated_at = ?3 WHERE change_id = ?4 AND state = 'proposed'",
                params![approval_id, sha, now, id],
            )?)
        })
        .map_err(internal)?;
    if n != 1 {
        return Err(err(StatusCode::CONFLICT, "The change was updated at the same time. Try again."));
    }
    let row = require_row(db, id)?;
    write_status_mirror(&dir, &row)?;
    audit(db, &row.session_id, actor, "openspec.renew", id, row.approval_id.as_deref(), None, "renewed", "new approval requested");
    Ok(row)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecideReq {
    /// "approved" or "denied".
    pub decision: String,
    /// The content hash of the text the owner was shown (from GET one
    /// change). Required to approve.
    #[serde(default)]
    pub content_sha256: Option<String>,
}

/// The owner approves or denies the waiting request. Approving needs the
/// hash of the text the owner was shown, and it must equal both the files
/// as they are now and the text the request is bound to; otherwise the
/// owner would approve text they never saw.
pub fn decide_change(db: &Database, ws: &Path, actor: &str, id: &str, req: &DecideReq) -> SResult<ChangeRow> {
    validate_change_id(id)?;
    if !matches!(req.decision.as_str(), "approved" | "denied") {
        return Err(bad("decision must be 'approved' or 'denied'."));
    }
    let row = require_row(db, id)?;
    if row.state != "proposed" {
        return Err(err(StatusCode::CONFLICT, format!("This change is already {}.", row.state)));
    }
    let Some(approval_id) = row.approval_id.clone() else {
        return Err(err(StatusCode::CONFLICT, "This change has no approval request. Ask for one first."));
    };
    if approval_status(db, Some(&approval_id)) != "waiting" {
        return Err(err(StatusCode::CONFLICT, "This approval request is not waiting any more. Refresh to see its state."));
    }
    if req.decision == "approved" {
        let dir = change_dir(ws, id)?;
        let (p, t) = read_change_files(&dir)?;
        let current = content_sha256(&p, &t);
        let shown = req.content_sha256.as_deref().unwrap_or("");
        if shown != current || current != row.content_sha256 {
            audit(db, &row.session_id, actor, "openspec.decide", id, Some(&approval_id), None, "blocked", "shown text differs from current or requested text");
            return Err(err(
                StatusCode::CONFLICT,
                "The text you are looking at is not the text this approval was requested for (the files changed). Nothing was approved. Reload the change, then ask for approval of the current text.",
            ));
        }
    }
    let n = db
        .with_conn(|c| {
            Ok(c.execute(
                "UPDATE approvals SET status = ?1, decided_by = ?2 WHERE id = ?3 AND status = 'pending' AND risk_level = ?4 AND consumed_at IS NULL",
                params![req.decision, actor, approval_id, OPENSPEC_RISK],
            )?)
        })
        .map_err(internal)?;
    if n != 1 {
        return Err(err(StatusCode::CONFLICT, "This approval request is not waiting any more. Refresh to see its state."));
    }
    audit(db, &row.session_id, actor, "openspec.decide", id, Some(&approval_id), Some(actor), &req.decision, "owner decision");
    crate::scheduled::events::happened(db, crate::scheduled::events::Event::ApprovalDecided);
    require_row(db, id)
}

/// Read the change's `proposal.md` and `tasks.md` bytes from the confined workspace.
pub fn read_change_bytes(ws: &Path, id: &str) -> SResult<(Vec<u8>, Vec<u8>)> {
    let dir = change_dir(ws, id)?;
    read_change_files(&dir)
}

/// Read the change's `proposal.md` and `tasks.md` and compute their canonical SHA-256.
pub fn current_change_sha256(ws: &Path, id: &str) -> SResult<String> {
    let (p, t) = read_change_bytes(ws, id)?;
    Ok(content_sha256(&p, &t))
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyReq {
    #[serde(default)]
    pub council_review_id: Option<String>,
    /// The id of the newest review of this text, to apply although it did not
    /// approve. The route is the owner's only.
    #[serde(default)]
    pub apply_despite_review: Option<String>,
}

/// What a review that did not approve says when the change is applied.
fn review_refusal(status: &str) -> &'static str {
    match status {
        "running" => "A council review of this text is still running. Wait for it, or stop it.",
        "not_approved" => "The council review of this text did not approve it.",
        "stopped" => "The council review of this text was stopped before it finished.",
        _ => "The council review of this text did not finish, so its result is unknown.",
    }
}

fn consume_granted_approval_in_tx(
    conn: &Connection,
    approval_id: &str,
    session_id: &str,
    action_hash: &str,
) -> rusqlite::Result<GrantOutcome> {
    let now = Utc::now();
    let row: Option<(String, String, Option<String>, String, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT status, session_id, action_hash, expires_at, consumed_at, decided_by FROM approvals WHERE id = ?1",
            params![approval_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let Some((status, sid, hash, expires_at, consumed_at, decided_by)) = row else {
        return Ok(GrantOutcome::NotFound);
    };
    if consumed_at.is_some() {
        return Ok(GrantOutcome::AlreadyUsed);
    }
    if sid != session_id || hash.as_deref() != Some(action_hash) {
        return Ok(GrantOutcome::Mismatch);
    }
    let expired = match chrono::DateTime::parse_from_rfc3339(&expires_at) {
        Ok(exp) => now > exp.with_timezone(&Utc),
        Err(_) => true,
    };
    if expired {
        return Ok(GrantOutcome::Expired);
    }
    match status.as_str() {
        "approved" => {}
        "pending" => return Ok(GrantOutcome::Pending),
        "denied" => return Ok(GrantOutcome::Denied),
        _ => return Ok(GrantOutcome::Expired),
    }
    let changed = conn.execute(
        "UPDATE approvals SET consumed_at = ?1
         WHERE id = ?2 AND status = 'approved' AND consumed_at IS NULL AND session_id = ?3 AND action_hash = ?4 AND expires_at = ?5",
        params![now.to_rfc3339(), approval_id, session_id, action_hash, expires_at],
    )?;
    if changed != 1 {
        return Ok(GrantOutcome::AlreadyUsed);
    }
    Ok(GrantOutcome::Consumed {
        decided_by: decided_by.unwrap_or_else(|| "owner".into()),
    })
}

/// Record a change as applied, optionally consuming a matching approved
/// blind council review decision atomically inside the same SQLite transaction.
/// Needs the owner's approval for exactly this workspace, session, change
/// and file content; uses it up. Runs no tasks.
pub fn apply_change(
    db: &Database,
    ws: &Path,
    actor: &str,
    id: &str,
    council_review_id: Option<&str>,
    despite_review: Option<&str>,
) -> SResult<ChangeRow> {
    validate_change_id(id)?;
    let named = |field: &str, raw: Option<&str>| match raw.map(str::trim) {
        Some("") => Err(bad(format!("{field} must not be blank."))),
        other => Ok(other.map(str::to_string)),
    };
    let council_rid = named("council_review_id", council_review_id)?;
    let despite = named("apply_despite_review", despite_review)?;
    if council_rid.is_some() && despite.is_some() {
        return Err(bad("Give council_review_id or apply_despite_review, not both."));
    }
    let row = require_row(db, id)?;
    if row.state != "proposed" {
        return Err(err(StatusCode::CONFLICT, format!("This change is already {}.", row.state)));
    }
    let ws_canon = workspace_canon(ws)?;
    let dir = change_dir(ws, id)?;
    let (p, t) = read_change_files(&dir)?;
    let sha = content_sha256(&p, &t);
    let hash = apply_action_hash(&ws_canon, &row.session_id, id, &sha);
    let Some(approval_id) = row.approval_id.clone() else {
        return Err(err(StatusCode::FORBIDDEN, "This change has no approval request. Ask for one first."));
    };

    /// A review's id and status.
    type Review = (String, String);
    enum TxOutcome {
        /// Who approved, the review that counted, and whether another review
        /// of the same text had said no.
        Applied(String, Option<Review>, bool),
        GrantFailed(GrantOutcome),
        ReviewRefuses(Review),
        ReviewNotNewest(Option<Review>),
        CouncilFailed(crate::ensemble::council_gate::ConsumeError),
        StateConflict,
    }

    let now = Utc::now().to_rfc3339();
    let tx_outcome = db
        .with_conn(|conn| {
            let tx = crate::db::begin_step(conn)?;
            let decided_by = match consume_granted_approval_in_tx(&tx, &approval_id, &row.session_id, &hash)? {
                GrantOutcome::Consumed { decided_by } => decided_by,
                other => return Ok(TxOutcome::GrantFailed(other)),
            };
            let newest = crate::ensemble::council_gate::newest_review_in_tx(&tx, id, &sha)?;
            match (&despite, &newest) {
                (Some(asked), Some((rid, _))) if asked == rid => {}
                (Some(_), _) => return Ok(TxOutcome::ReviewNotNewest(newest)),
                (None, Some((_, status))) if status != "approved" => {
                    return Ok(TxOutcome::ReviewRefuses(newest.unwrap_or_default()));
                }
                (None, _) => {}
            }
            if let Some(rid) = council_rid.as_deref() {
                if let Err(e) = crate::ensemble::council_gate::consume_approved_decision_in_tx(
                    &tx,
                    rid,
                    &sha,
                    Some(id),
                    actor,
                ) {
                    return Ok(TxOutcome::CouncilFailed(e));
                }
            }
            let changed = tx.execute(
                "UPDATE openspec_changes SET state = 'applied', approved_by = ?1, content_sha256 = ?2, updated_at = ?3 WHERE change_id = ?4 AND state = 'proposed'",
                params![decided_by, sha, now, id],
            )?;
            if changed != 1 {
                return Ok(TxOutcome::StateConflict);
            }
            let refused_before = match &newest {
                Some((rid, status)) if status == "approved" => {
                    crate::ensemble::council_gate::refused_besides_in_tx(&tx, id, &sha, rid)?
                }
                _ => false,
            };
            tx.commit()?;
            Ok(TxOutcome::Applied(decided_by, newest, refused_before))
        })
        .map_err(internal)?;

    let refuse = |why: &str| {
        audit(db, &row.session_id, actor, "openspec.apply", id, Some(&approval_id), None, "blocked", why);
        Err(err(StatusCode::FORBIDDEN, format!("{} Nothing was changed.", why)))
    };

    let review_refused = |review: Option<Review>, why: &str| {
        let id_of = review.map(|r| r.0).unwrap_or_default();
        audit(db, &row.session_id, actor, "openspec.apply", id, Some(&approval_id), None, "blocked", &format!("council review {id_of}: {why}"));
        Err(err(StatusCode::CONFLICT, format!("{why} Nothing was changed.")))
    };

    let (decided_by, review, refused_before) = match tx_outcome {
        TxOutcome::Applied(by, review, refused_before) => (by, review, refused_before),
        TxOutcome::ReviewRefuses(review) => {
            let why = review_refusal(&review.1);
            return review_refused(Some(review), why);
        }
        TxOutcome::ReviewNotNewest(review) => {
            return review_refused(review, "The council review to go past is not the newest one for this text. Reload the change.");
        }
        TxOutcome::GrantFailed(GrantOutcome::Pending) => {
            return refuse("The owner has not approved this change yet.");
        }
        TxOutcome::GrantFailed(GrantOutcome::Denied) => {
            return refuse("The owner denied this change. Ask for a new approval if it should go ahead.");
        }
        TxOutcome::GrantFailed(GrantOutcome::Expired) => {
            return refuse("The approval request expired. Ask for a new one.");
        }
        TxOutcome::GrantFailed(GrantOutcome::Mismatch) => {
            return refuse("proposal.md or tasks.md changed after the approval was requested (or the approval is for something else). Ask for a new approval so the owner sees the current text.");
        }
        TxOutcome::GrantFailed(GrantOutcome::AlreadyUsed) => {
            return Err(err(StatusCode::CONFLICT, "This approval was already used."));
        }
        TxOutcome::GrantFailed(GrantOutcome::NotFound) => {
            return refuse("The approval request no longer exists. Ask for a new one.");
        }
        // A used-up approval is `Applied`; here it was not committed.
        TxOutcome::GrantFailed(GrantOutcome::Consumed { .. }) => {
            return Err(internal("The approval could not be used. Nothing was changed."));
        }
        TxOutcome::CouncilFailed(e) => {
            audit(
                db,
                &row.session_id,
                actor,
                "openspec.apply",
                id,
                Some(&approval_id),
                None,
                "blocked",
                &format!("council review rejected: {}", e.code()),
            );
            return Err(err(e.status(), format!("{} Nothing was changed.", e.message())));
        }
        TxOutcome::StateConflict => {
            return Err(err(StatusCode::CONFLICT, "The change was updated at the same time. Nothing was changed."));
        }
    };

    let row = require_row(db, id)?;
    write_status_mirror(&dir, &row)?;
    let said = match &review {
        None => "no council review".to_string(),
        Some((rid, status)) if status == "approved" && refused_before => {
            format!("council review {rid} approved it, after one of the same text that did not")
        }
        Some((rid, status)) if status == "approved" => format!("council review {rid} approved it"),
        Some((rid, status)) => format!("applied despite council review {rid} ({status})"),
    };
    let why = format!("marked as applied (no tasks were run); {said}");
    audit(db, &row.session_id, actor, "openspec.apply", id, Some(&approval_id), Some(&decided_by), "applied", &why);
    if let Some(rid) = &council_rid {
        crate::ensemble::council_gate::audit(db, &row.session_id, actor, "council.consume", rid, "consumed", "used to apply a change");
    }
    Ok(row)
}

/// Move an applied change to `openspec/archive/<id>/`.
pub fn archive_change(db: &Database, ws: &Path, actor: &str, id: &str) -> SResult<ChangeRow> {
    validate_change_id(id)?;
    let row = require_row(db, id)?;
    if row.state != "applied" {
        return Err(err(StatusCode::CONFLICT, "Only a change marked as applied can be archived."));
    }
    let src = change_dir(ws, id)?;
    // Both ends of the move, before any folder is made.
    for folder in ["changes", "archive"] {
        confine_write(ws, &format!("openspec/{}/{}/proposal.md", folder, id))?;
    }
    let archive = spec_dir(ws, "archive", true)?;
    let dest = archive.join(id);
    match std::fs::symlink_metadata(&dest) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => {
            return Err(err(StatusCode::CONFLICT, format!("openspec/archive/{} already exists. Nothing was moved.", id)))
        }
        Err(e) => return Err(internal(e)),
    }
    confine(ws, &format!("openspec/archive/{}", id))?;
    std::fs::rename(&src, &dest).map_err(internal)?;
    let now = Utc::now().to_rfc3339();
    db.with_conn(|c| {
        Ok(c.execute(
            "UPDATE openspec_changes SET state = 'archived', updated_at = ?1 WHERE change_id = ?2 AND state = 'applied'",
            params![now, id],
        )?)
    })
    .map_err(internal)?;
    let row = require_row(db, id)?;
    write_status_mirror(&dest, &row)?;
    audit(db, &row.session_id, actor, "openspec.archive", id, row.approval_id.as_deref(), row.approved_by.as_deref(), "archived", "moved to openspec/archive");
    Ok(row)
}

// ---------------------------------------------------------------------------
// Routes (nested under /api, owner only)
// ---------------------------------------------------------------------------

pub fn routes() -> Router<crate::api::AppState> {
    Router::new()
        .route("/openspec/changes", get(list_handler).post(create_handler))
        .route("/openspec/changes/{id}", get(get_handler))
        .route("/openspec/changes/{id}/renew", post(renew_handler))
        .route("/openspec/changes/{id}/decide", post(decide_handler))
        .route("/openspec/changes/{id}/apply", post(apply_handler))
        .route("/openspec/changes/{id}/archive", post(archive_handler))
}

fn workspace(state: &crate::api::AppState) -> PathBuf {
    state.config.data_dir.join("workspace")
}

fn respond<T: Serialize>(r: SResult<T>, ok: StatusCode) -> Response {
    match r {
        Ok(v) => (ok, Json(v)).into_response(),
        Err(e) => json_error(e.status, &e.msg),
    }
}

fn with_status(db: &Database, row: ChangeRow) -> Value {
    let st = approval_status(db, row.approval_id.as_deref());
    json!({ "change": row, "approval_status": st })
}

async fn list_handler(_o: OwnerOnly, State(state): State<crate::api::AppState>) -> Response {
    let r = list_rows(&state.db).map(|rows| {
        let changes: Vec<Value> = rows.into_iter().map(|r| with_status(&state.db, r)).collect();
        json!({ "changes": changes })
    });
    respond(r, StatusCode::OK)
}

async fn create_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<crate::api::AppState>,
    Json(req): Json<CreateReq>,
) -> Response {
    let r = create_change(&state.db, &workspace(&state), &p.label(), &p.binding_actor(), &req).map(|row| {
        let mut v = with_status(&state.db, row);
        v["note"] = json!("Waiting for the owner's approval in the approvals list. 'Mark as applied' only records the state; it runs no tasks.");
        v
    });
    respond(r, StatusCode::CREATED)
}

async fn get_handler(_o: OwnerOnly, State(state): State<crate::api::AppState>, AxPath(id): AxPath<String>) -> Response {
    respond(read_change(&state.db, &workspace(&state), &id), StatusCode::OK)
}

async fn renew_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<crate::api::AppState>,
    AxPath(id): AxPath<String>,
) -> Response {
    let r = renew_approval(&state.db, &workspace(&state), &p.label(), &p.binding_actor(), &id).map(|row| with_status(&state.db, row));
    respond(r, StatusCode::OK)
}

async fn decide_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<crate::api::AppState>,
    AxPath(id): AxPath<String>,
    Json(req): Json<DecideReq>,
) -> Response {
    let r = decide_change(&state.db, &workspace(&state), &p.label(), &id, &req).map(|row| with_status(&state.db, row));
    respond(r, StatusCode::OK)
}

const BAD_APPLY_BODY: &str = "Invalid apply request body (malformed JSON, or an unknown or repeated field).";

/// Takes a JSON object only; a derived struct alone would also take a list and
/// read it by position.
struct ObjectOnly<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for ObjectOnly<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OnlyMap<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for OnlyMap<T> {
            type Value = T;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }
        deserializer.deserialize_map(OnlyMap(std::marker::PhantomData)).map(ObjectOnly)
    }
}

async fn apply_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<crate::api::AppState>,
    AxPath(id): AxPath<String>,
    request: axum::extract::Request,
) -> Response {
    // No body at all is a plain apply. Any body is read by axum's `Json`, which
    // needs `Content-Type: application/json`.
    let req = if request.body().size_hint().exact() == Some(0) {
        Ok(ApplyReq::default())
    } else {
        Json::<ObjectOnly<ApplyReq>>::from_request(request, &state).await.map(|Json(ObjectOnly(req))| req)
    };
    let Ok(ApplyReq { council_review_id, apply_despite_review }) = req else {
        return json_error(StatusCode::BAD_REQUEST, BAD_APPLY_BODY);
    };
    let r = apply_change(
        &state.db,
        &workspace(&state),
        &p.label(),
        &id,
        council_review_id.as_deref(),
        apply_despite_review.as_deref(),
    )
    .map(|row| with_status(&state.db, row));
    respond(r, StatusCode::OK)
}

async fn archive_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<crate::api::AppState>,
    AxPath(id): AxPath<String>,
) -> Response {
    let r = archive_change(&state.db, &workspace(&state), &p.label(), &id).map(|row| with_status(&state.db, row));
    respond(r, StatusCode::OK)
}

#[cfg(test)]
mod tests;
