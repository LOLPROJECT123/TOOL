//! SQLite storage of imported skills.
//!
//! Stored files never change (triggers refuse updates), a decision is made
//! once, and only an approved version of a name can be active. Nothing here
//! deletes a version.

use super::scan::{self, Finding, Severity};
use super::source::{self, SkillFile, Snapshot};
use super::{Refusal, EVAL_STATUS};
use crate::db::Database;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const MAX_VERSIONS_PER_NAME: i64 = 50;
pub const MAX_NAMES: i64 = 200;
const HASH_DOMAIN: &[u8] = b"harness-skill-pack-v1\0";

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS skill_pack_versions (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            version_no INTEGER NOT NULL,
            description TEXT NOT NULL,
            source_repo TEXT NOT NULL,
            source_path TEXT NOT NULL,
            commit_sha TEXT NOT NULL,
            license TEXT NOT NULL,
            license_basis TEXT NOT NULL,
            content_sha256 TEXT NOT NULL,
            scan_version INTEGER NOT NULL,
            findings_json TEXT NOT NULL,
            findings_sha256 TEXT NOT NULL,
            blocked INTEGER NOT NULL,
            state TEXT NOT NULL CHECK (state IN ('candidate', 'approved', 'rejected')),
            imported_by TEXT NOT NULL,
            decided_by TEXT,
            created_at TEXT NOT NULL,
            decided_at TEXT,
            UNIQUE (name, version_no)
        );
        CREATE TABLE IF NOT EXISTS skill_pack_files (
            version_id TEXT NOT NULL REFERENCES skill_pack_versions(id),
            path TEXT NOT NULL,
            sha256 TEXT NOT NULL,
            size INTEGER NOT NULL,
            body TEXT NOT NULL,
            PRIMARY KEY (version_id, path)
        );
        CREATE TABLE IF NOT EXISTS skill_packs (
            name TEXT PRIMARY KEY,
            active_version_id TEXT
        );
        CREATE TABLE IF NOT EXISTS skill_pack_sessions (
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            name TEXT NOT NULL,
            last_result TEXT,
            last_at TEXT,
            PRIMARY KEY (session_id, name)
        );
        CREATE TRIGGER IF NOT EXISTS skill_pack_files_immutable
        BEFORE UPDATE ON skill_pack_files
        BEGIN SELECT RAISE(ABORT, 'skill files cannot be changed'); END;
        CREATE TRIGGER IF NOT EXISTS skill_pack_versions_immutable
        BEFORE UPDATE OF content_sha256, commit_sha, license, findings_json, findings_sha256
        ON skill_pack_versions
        BEGIN SELECT RAISE(ABORT, 'a skill version cannot be changed'); END;",
    )
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// SHA-256 over every (path, bytes) pair, length-prefixed and sorted by
/// path, the license file included.
pub fn content_sha256<'a>(files: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let mut files: Vec<(&str, &str)> = files.collect();
    files.sort();
    let mut h = Sha256::new();
    h.update(HASH_DOMAIN);
    for (path, body) in files {
        for part in [path, body] {
            h.update((part.len() as u64).to_be_bytes());
            h.update(part.as_bytes());
        }
    }
    hex(&h.finalize())
}

/// Run `f` in one write transaction; an error rolls everything back.
fn write<T>(db: &Database, f: impl FnOnce(&Connection) -> Result<T, Refusal>) -> Result<T, Refusal> {
    db.with_conn(|c| {
        Ok((|| {
            let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
            let out = f(&tx)?;
            tx.commit()?;
            Ok(out)
        })())
    })?
}

fn read<T>(db: &Database, f: impl FnOnce(&Connection) -> Result<T, Refusal>) -> Result<T, Refusal> {
    db.with_conn(|c| Ok(f(c)))?
}

#[derive(Debug, Clone, Serialize)]
pub struct VersionRow {
    pub id: String,
    pub name: String,
    pub version_no: i64,
    pub description: String,
    pub source_repo: String,
    pub source_path: String,
    pub commit: String,
    pub license: String,
    pub license_basis: String,
    pub content_sha256: String,
    pub scan_version: i64,
    pub findings: Vec<Finding>,
    pub findings_sha256: String,
    pub blocked: bool,
    pub state: String,
    pub imported_by: String,
    pub decided_by: Option<String>,
    pub created_at: String,
    pub decided_at: Option<String>,
}

const VERSION_COLS: &str = "id, name, version_no, description, source_repo, source_path, commit_sha, license, \
     license_basis, content_sha256, scan_version, findings_json, findings_sha256, blocked, state, imported_by, \
     decided_by, created_at, decided_at";

fn version_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<VersionRow> {
    let findings: String = r.get(11)?;
    Ok(VersionRow {
        id: r.get(0)?,
        name: r.get(1)?,
        version_no: r.get(2)?,
        description: r.get(3)?,
        source_repo: r.get(4)?,
        source_path: r.get(5)?,
        commit: r.get(6)?,
        license: r.get(7)?,
        license_basis: r.get(8)?,
        content_sha256: r.get(9)?,
        scan_version: r.get(10)?,
        findings: serde_json::from_str(&findings).unwrap_or_default(),
        findings_sha256: r.get(12)?,
        blocked: r.get::<_, i64>(13)? != 0,
        state: r.get(14)?,
        imported_by: r.get(15)?,
        decided_by: r.get(16)?,
        created_at: r.get(17)?,
        decided_at: r.get(18)?,
    })
}

fn version(c: &Connection, id: &str) -> Result<VersionRow, Refusal> {
    c.query_row(&format!("SELECT {VERSION_COLS} FROM skill_pack_versions WHERE id = ?1"), params![id], version_row)
        .optional()?
        .ok_or_else(|| Refusal::NotFound("No skill version has this id.".into()))
}

#[derive(Debug, Clone, Serialize)]
pub struct StoredFile {
    pub path: String,
    pub sha256: String,
    pub size: i64,
    pub body: String,
}

pub fn files(c: &Connection, version_id: &str) -> rusqlite::Result<Vec<StoredFile>> {
    c.prepare("SELECT path, sha256, size, body FROM skill_pack_files WHERE version_id = ?1 ORDER BY path")?
        .query_map(params![version_id], |r| {
            Ok(StoredFile { path: r.get(0)?, sha256: r.get(1)?, size: r.get(2)?, body: r.get(3)? })
        })?
        .collect()
}

/// True when the stored files still hash to the version's content hash.
pub fn files_match(files: &[StoredFile], content_sha256_expected: &str) -> bool {
    content_sha256(files.iter().map(|f| (f.path.as_str(), f.body.as_str()))) == content_sha256_expected
}

#[derive(Debug, Clone, Serialize)]
pub struct Imported {
    pub version_id: String,
    pub name: String,
    pub content_sha256: String,
    /// True when identical content from the same source was already there.
    pub existing: bool,
}

pub fn import(
    db: &Database,
    snap: &Snapshot,
    report: scan::Report,
    content_sha256: String,
    imported_by: &str,
) -> Result<Imported, Refusal> {
    let name = snap.front.name.as_str();
    write(db, |c| {
        let existing: Option<String> = c
            .query_row(
                "SELECT id FROM skill_pack_versions WHERE name = ?1 AND content_sha256 = ?2 AND source_repo = ?3
                 AND source_path = ?4 AND license_basis = ?5 AND scan_version = ?6",
                params![name, content_sha256, snap.source_repo, snap.source_path, report.license_basis, scan::SCAN_VERSION],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(version_id) = existing {
            return Ok(Imported { version_id, name: name.into(), content_sha256: content_sha256.clone(), existing: true });
        }
        let known: bool = c.prepare("SELECT 1 FROM skill_packs WHERE name = ?1")?.exists(params![name])?;
        if !known {
            let names: i64 = c.query_row("SELECT COUNT(*) FROM skill_packs", [], |r| r.get(0))?;
            if names >= MAX_NAMES {
                return Err(Refusal::Conflict(format!("There are already {} skills, which is the limit.", MAX_NAMES)));
            }
        }
        let (count, last): (i64, i64) = c.query_row(
            "SELECT COUNT(*), COALESCE(MAX(version_no), 0) FROM skill_pack_versions WHERE name = ?1",
            params![name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if count >= MAX_VERSIONS_PER_NAME {
            return Err(Refusal::Conflict(format!(
                "This skill already has {} versions, which is the limit.",
                MAX_VERSIONS_PER_NAME
            )));
        }
        let previous: Option<(String, String)> = c
            .query_row(
                "SELECT source_repo, source_path FROM skill_pack_versions WHERE name = ?1 ORDER BY version_no DESC LIMIT 1",
                params![name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let mut findings = report.findings.clone();
        if previous.is_some_and(|(r, p)| r != snap.source_repo || p != snap.source_path) {
            findings.push(Finding {
                code: "source_changed".into(),
                severity: Severity::Warn,
                path: "SKILL.md".into(),
                line: 0,
                message: "This comes from a different repository or folder than the previous version with this name.".into(),
            });
            scan::finish(&mut findings);
        }
        let findings_json = serde_json::to_string(&findings).map_err(|e| Refusal::Internal(e.to_string()))?;
        let blocked = findings.iter().any(|f| f.severity == Severity::Block);
        let id = uuid::Uuid::new_v4().to_string();
        c.execute("INSERT OR IGNORE INTO skill_packs (name) VALUES (?1)", params![name])?;
        c.execute(
            "INSERT INTO skill_pack_versions (id, name, version_no, description, source_repo, source_path, commit_sha,
                license, license_basis, content_sha256, scan_version, findings_json, findings_sha256, blocked, state,
                imported_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 'candidate', ?15, ?16)",
            params![
                id,
                name,
                last + 1,
                snap.front.description,
                snap.source_repo,
                snap.source_path,
                snap.commit,
                report.license,
                report.license_basis,
                content_sha256,
                scan::SCAN_VERSION,
                findings_json,
                sha256_hex(findings_json.as_bytes()),
                blocked as i64,
                imported_by,
                Utc::now().to_rfc3339(),
            ],
        )?;
        for f in &snap.files {
            c.execute(
                "INSERT INTO skill_pack_files (version_id, path, sha256, size, body) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, f.path, sha256_hex(f.body.as_bytes()), f.body.len() as i64, f.body],
            )?;
        }
        Ok(Imported { version_id: id, name: name.into(), content_sha256: content_sha256.clone(), existing: false })
    })
}

/// Approximate tokens of the part of SKILL.md that would be sent.
fn skill_tokens(files: &[StoredFile]) -> i64 {
    files
        .iter()
        .find(|f| f.path == "SKILL.md")
        .and_then(|f| source::front_matter(&f.body).ok())
        .map_or(0, |(_, body)| crate::providers::approx_tokens(body))
}

fn active_version_id(c: &Connection, name: &str) -> rusqlite::Result<Option<String>> {
    Ok(c.query_row("SELECT active_version_id FROM skill_packs WHERE name = ?1", params![name], |r| r.get(0))
        .optional()?
        .flatten())
}

pub fn list(db: &Database) -> Result<Vec<Value>, Refusal> {
    read(db, |c| {
        let names: Vec<(String, Option<String>)> = c
            .prepare("SELECT name, active_version_id FROM skill_packs ORDER BY name")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::new();
        for (name, active) in names {
            let versions: Vec<VersionRow> = c
                .prepare(&format!(
                    "SELECT {VERSION_COLS} FROM skill_pack_versions WHERE name = ?1 ORDER BY version_no DESC"
                ))?
                .query_map(params![name], version_row)?
                .collect::<rusqlite::Result<_>>()?;
            let shown = active.clone().or_else(|| versions.first().map(|v| v.id.clone()));
            let tokens = match &shown {
                Some(id) => skill_tokens(&files(c, id)?),
                None => 0,
            };
            let versions: Vec<Value> = versions
                .iter()
                .map(|v| {
                    let count = |s: Severity| v.findings.iter().filter(|f| f.severity == s).count();
                    json!({
                        "id": v.id, "version_no": v.version_no, "state": v.state, "blocked": v.blocked,
                        "block_count": count(Severity::Block), "warn_count": count(Severity::Warn),
                        "description": v.description, "commit": v.commit, "license": v.license,
                        "created_at": v.created_at,
                    })
                })
                .collect();
            out.push(json!({
                "name": name,
                "active_version_id": active,
                "versions": versions,
                "approx_tokens": tokens,
                "eval_status": EVAL_STATUS,
            }));
        }
        Ok(out)
    })
}

/// Everything the owner looks at before deciding.
pub fn detail(db: &Database, id: &str) -> Result<Value, Refusal> {
    read(db, |c| {
        let v = version(c, id)?;
        let mine = files(c, id)?;
        let active = active_version_id(c, &v.name)?;
        let theirs = match &active {
            Some(a) => files(c, a)?,
            None => Vec::new(),
        };
        let added: Vec<&str> =
            mine.iter().filter(|f| !theirs.iter().any(|o| o.path == f.path)).map(|f| f.path.as_str()).collect();
        let removed: Vec<&str> =
            theirs.iter().filter(|o| !mine.iter().any(|f| f.path == o.path)).map(|f| f.path.as_str()).collect();
        let changed: Vec<&str> = mine
            .iter()
            .filter(|f| theirs.iter().any(|o| o.path == f.path && o.sha256 != f.sha256))
            .map(|f| f.path.as_str())
            .collect();
        let origin = if v.license_basis == scan::OWN_WORK_BASIS { "own_work" } else { "third_party" };
        let mut out = serde_json::to_value(&v).map_err(|e| Refusal::Internal(e.to_string()))?;
        out["files"] = json!(mine);
        out["changes"] = json!({ "against_version_id": active, "added": added, "removed": removed, "changed": changed });
        out["active"] = json!(active.as_deref() == Some(id));
        out["origin"] = json!(origin);
        out["approx_tokens"] = json!(skill_tokens(&mine));
        out["eval_status"] = json!(EVAL_STATUS);
        Ok(out)
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct Decided {
    pub id: String,
    pub name: String,
    pub content_sha256: String,
    pub state: &'static str,
}

/// Approve or reject a candidate. The two hashes are of what the owner was
/// shown and must equal the stored ones.
pub fn decide(
    db: &Database,
    id: &str,
    approve: bool,
    shown_content_sha256: &str,
    shown_findings_sha256: &str,
    decided_by: &str,
) -> Result<Decided, Refusal> {
    write(db, |c| {
        let v = version(c, id)?;
        if v.content_sha256 != shown_content_sha256 || v.findings_sha256 != shown_findings_sha256 {
            return Err(Refusal::Conflict("This is not the text that was shown. Open the version again.".into()));
        }
        if approve && v.blocked {
            return Err(Refusal::Conflict("This version is blocked. It can only be rejected.".into()));
        }
        if approve && !files_match(&files(c, id)?, &v.content_sha256) {
            return Err(Refusal::Conflict("The stored files no longer match their hash.".into()));
        }
        let state = if approve { "approved" } else { "rejected" };
        let changed = c.execute(
            "UPDATE skill_pack_versions SET state = ?1, decided_by = ?2, decided_at = ?3
             WHERE id = ?4 AND state = 'candidate'",
            params![state, decided_by, Utc::now().to_rfc3339(), id],
        )?;
        if changed != 1 {
            return Err(Refusal::Conflict("This version was already decided.".into()));
        }
        Ok(Decided { id: id.into(), name: v.name, content_sha256: v.content_sha256, state })
    })
}

/// Make an approved version the one used. Also how a version is rolled back.
/// Returns its content hash.
pub fn activate(db: &Database, name: &str, version_id: &str) -> Result<String, Refusal> {
    write(db, |c| {
        let v = version(c, version_id)?;
        if v.name != name {
            return Err(Refusal::Conflict("That version belongs to a different skill.".into()));
        }
        if v.state != "approved" {
            return Err(Refusal::Conflict("Only an approved version can be used.".into()));
        }
        let stored = files(c, version_id)?;
        if !files_match(&stored, &v.content_sha256) {
            return Err(Refusal::Conflict("The stored files no longer match their hash. This version cannot be used.".into()));
        }
        let skill_md = stored
            .iter()
            .find(|f| f.path == "SKILL.md")
            .ok_or_else(|| Refusal::Conflict("This version has no SKILL.md.".into()))?;
        let (front, _) = source::front_matter(&skill_md.body).map_err(Refusal::Conflict)?;
        // The executable bit is not stored; it only affects a warning.
        let as_read: Vec<SkillFile> = stored
            .iter()
            .map(|f| SkillFile { path: f.path.clone(), body: f.body.clone(), executable: false })
            .collect();
        if scan::scan(&as_read, &front, v.license_basis == scan::OWN_WORK_BASIS).blocked() {
            return Err(Refusal::Conflict("This version does not pass the current checks. Import it again to see why.".into()));
        }
        c.execute("UPDATE skill_packs SET active_version_id = ?1 WHERE name = ?2", params![version_id, name])?;
        Ok(v.content_sha256)
    })
}

pub fn disable(db: &Database, name: &str) -> Result<(), Refusal> {
    write(db, |c| {
        if c.execute("UPDATE skill_packs SET active_version_id = NULL WHERE name = ?1", params![name])? != 1 {
            return Err(Refusal::NotFound("No skill has this name.".into()));
        }
        // "Used last time" would be stale from here on.
        c.execute("UPDATE skill_pack_sessions SET last_result = NULL, last_at = NULL WHERE name = ?1", params![name])?;
        Ok(())
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedFile {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedSkill {
    pub name: String,
    pub source_repo: String,
    pub source_path: String,
    pub commit: String,
    pub license: String,
    pub content_sha256: String,
    pub files: Vec<LockedFile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lockfile {
    pub lockfile_version: u32,
    pub skills: Vec<LockedSkill>,
}

pub fn lock(db: &Database) -> Result<Lockfile, Refusal> {
    read(db, |c| {
        let active: Vec<String> = c
            .prepare("SELECT active_version_id FROM skill_packs WHERE active_version_id IS NOT NULL ORDER BY name")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut skills = Vec::new();
        for id in active {
            let v = version(c, &id)?;
            let files = files(c, &id)?.into_iter().map(|f| LockedFile { path: f.path, sha256: f.sha256 }).collect();
            skills.push(LockedSkill {
                name: v.name,
                source_repo: v.source_repo,
                source_path: v.source_path,
                commit: v.commit,
                license: v.license,
                content_sha256: v.content_sha256,
                files,
            });
        }
        Ok(Lockfile { lockfile_version: 1, skills })
    })
}

/// Compare a lockfile with what is active. Changes nothing.
pub fn check_lock(db: &Database, wanted: &Lockfile) -> Result<Value, Refusal> {
    if wanted.lockfile_version != 1 {
        return Err(Refusal::Bad("Only lockfile_version 1 is understood.".into()));
    }
    let have = lock(db)?;
    let find = |list: &[LockedSkill], name: &str| list.iter().find(|s| s.name == name).cloned();
    let missing: Vec<&str> =
        wanted.skills.iter().filter(|w| find(&have.skills, &w.name).is_none()).map(|w| w.name.as_str()).collect();
    let extra: Vec<&str> =
        have.skills.iter().filter(|h| find(&wanted.skills, &h.name).is_none()).map(|h| h.name.as_str()).collect();
    let changed: Vec<&str> = wanted
        .skills
        .iter()
        .filter(|w| find(&have.skills, &w.name).is_some_and(|h| h != **w))
        .map(|w| w.name.as_str())
        .collect();
    let matches = missing.is_empty() && extra.is_empty() && changed.is_empty();
    Ok(json!({ "matches": matches, "missing": missing, "extra": extra, "changed": changed }))
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionSkill {
    pub name: String,
    pub on: bool,
    pub active_version_id: Option<String>,
    pub last_result: Option<String>,
    pub last_at: Option<String>,
}

fn require_session(db: &Database, session_id: &str) -> Result<(), Refusal> {
    match db.get_session(session_id)? {
        Some(_) => Ok(()),
        None => Err(Refusal::NotFound("No chat has this session_id.".into())),
    }
}

pub fn session_skills(db: &Database, session_id: &str) -> Result<Vec<SessionSkill>, Refusal> {
    require_session(db, session_id)?;
    read(db, |c| {
        Ok(c.prepare(
            "SELECT p.name, s.session_id IS NOT NULL, p.active_version_id, s.last_result, s.last_at
             FROM skill_packs p LEFT JOIN skill_pack_sessions s ON s.name = p.name AND s.session_id = ?1
             ORDER BY p.name",
        )?
        .query_map(params![session_id], |r| {
            Ok(SessionSkill {
                name: r.get(0)?,
                on: r.get(1)?,
                active_version_id: r.get(2)?,
                last_result: r.get(3)?,
                last_at: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
    })
}

pub fn set_session(db: &Database, session_id: &str, name: &str, on: bool) -> Result<(), Refusal> {
    require_session(db, session_id)?;
    write(db, |c| {
        if on {
            if active_version_id(c, name)?.is_none() {
                return Err(Refusal::Conflict("Choose an approved version of this skill first.".into()));
            }
            c.execute(
                "INSERT OR IGNORE INTO skill_pack_sessions (session_id, name) VALUES (?1, ?2)",
                params![session_id, name],
            )?;
        } else {
            c.execute("DELETE FROM skill_pack_sessions WHERE session_id = ?1 AND name = ?2", params![session_id, name])?;
        }
        Ok(())
    })
}
