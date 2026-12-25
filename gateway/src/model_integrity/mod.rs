//! Integrity checks for local model files the gateway can see (issue #18).
//!
//! What this is, plainly: the gateway never loads model weights itself. It
//! lists GGUF files it finds on disk and sends HTTP requests to a separate
//! engine (llama.cpp, LM Studio, Ollama, ...) that loads them. So this module
//! cannot verify a file "before load". What it does:
//!
//! 1. When discovery sees a `.gguf` file, it hashes the whole file (SHA-256),
//!    checks the GGUF magic and version, and stores that as the baseline. A
//!    file seen for the first time is labelled **unverified**: the gateway is
//!    trusting it on first sight and nobody has said what it should be.
//! 2. The owner can record an expected SHA-256 (for example from the model
//!    card). A matching file becomes **verified**; a different one becomes
//!    **mismatch**.
//! 3. If a later check finds different contents (full re-hash), or a chat
//!    request names a file whose size or modified time no longer match the
//!    baseline, the file is **changed**.
//! 4. Chat requests that name a changed, mismatched, or non-GGUF file are
//!    refused and written to the audit log. Unverified files are allowed.
//!
//! Limits: the request-time check compares size and modified time only (a
//! full hash of a multi-GB file per request is too slow); a tamper that
//! keeps both identical is caught only by the next full re-hash (discovery
//! rescan or the verify endpoint). The engine may also load files the
//! gateway never saw. There is no signature checking.

pub mod scanner;

use crate::db::model_files::ModelFileRecord;
use crate::db::Database;
use anyhow::{anyhow, Result};
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

pub const STATUS_UNVERIFIED: &str = "unverified";
pub const STATUS_VERIFIED: &str = "verified";
pub const STATUS_CHANGED: &str = "changed";
pub const STATUS_MISMATCH: &str = "mismatch";
pub const STATUS_NOT_GGUF: &str = "not_gguf";
pub const STATUS_QUARANTINED: &str = "quarantined";

/// Statuses that block chat requests naming the file.
pub fn is_blocking(status: &str) -> bool {
    matches!(
        status,
        STATUS_CHANGED | STATUS_MISMATCH | STATUS_NOT_GGUF | STATUS_QUARANTINED
    )
}

/// Facts read from a file on disk right now.
#[derive(Debug, Clone, PartialEq)]
pub struct FileFacts {
    pub size: i64,
    pub mtime_unix: i64,
    pub sha256: String,
    /// `Some(version)` if the file starts with the GGUF magic.
    pub gguf_version: Option<u32>,
}

fn metadata_facts(path: &Path) -> std::io::Result<(i64, i64)> {
    let md = std::fs::metadata(path)?;
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Ok((md.len() as i64, mtime))
}

/// Hash the whole file and read its GGUF header. Reads the file once.
pub fn inspect_file(path: &Path) -> std::io::Result<FileFacts> {
    let (size, mtime_unix) = metadata_facts(path)?;
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut header: Vec<u8> = Vec::with_capacity(8);
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if header.len() < 8 {
            let take = (8 - header.len()).min(n);
            header.extend_from_slice(&buf[..take]);
        }
        hasher.update(&buf[..n]);
    }
    let gguf_version = if header.len() == 8 && &header[..4] == b"GGUF" {
        Some(u32::from_le_bytes([header[4], header[5], header[6], header[7]]))
    } else {
        None
    };
    Ok(FileFacts {
        size,
        mtime_unix,
        sha256: hex(&hasher.finalize()),
        gguf_version,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn normalize_sha256(s: &str) -> Option<String> {
    let t = s.trim().to_ascii_lowercase();
    (t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit())).then_some(t)
}

fn is_gguf_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("gguf")).unwrap_or(false)
}

fn file_name_of(path: &Path) -> String {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string()
}

/// Status for a file whose current contents are the trusted baseline.
fn baseline_status(facts: &FileFacts, expected: Option<&str>) -> (String, String) {
    match facts.gguf_version {
        None => (
            STATUS_NOT_GGUF.into(),
            "This .gguf file does not start with the GGUF header, so it is not a real GGUF model. Requests that name it are refused.".into(),
        ),
        Some(v) => match expected {
            Some(exp) if exp == facts.sha256 => (
                STATUS_VERIFIED.into(),
                format!("SHA-256 matches the expected hash you recorded (GGUF v{}).", v),
            ),
            Some(_) => (
                STATUS_MISMATCH.into(),
                "SHA-256 does not match the expected hash you recorded. Requests that name this file are refused until the hash matches or you change the expected hash.".into(),
            ),
            None => (
                STATUS_UNVERIFIED.into(),
                format!(
                    "Unverified: first seen and hashed by the gateway (GGUF v{}), but no expected hash has been recorded, so nothing confirms it is the file you meant to download.",
                    v
                ),
            ),
        },
    }
}

fn audit(db: &Database, outcome: &str, path: &str, reason: &str) {
    let _ = db.record_audit("model_integrity", "gateway", "model_integrity", path, "n/a", None, None, outcome, reason);
}

/// What a check writes to the audit log once the record is stored.
type Notes = Vec<(&'static str, String)>;

fn write_notes(db: &Database, path: &str, notes: Notes) {
    for (outcome, reason) in notes {
        audit(db, outcome, path, &reason);
    }
}

/// One reading of the file: its facts, and why the GGUF scan refuses it.
struct Reading {
    facts: FileFacts,
    refused: Option<String>,
}

fn read_and_scan(path: &Path) -> Result<Reading> {
    if !is_gguf_path(path) {
        return Err(anyhow!("Only .gguf files are tracked."));
    }
    let facts = inspect_file(path)?;
    // Static pre-load GGUF scan (chat_template SSTI + trailing-bytes after tensors):
    // fail-closed — both findings AND scanner I/O/parse errors quarantine the model.
    let refused = facts.gguf_version.and_then(|_| match scanner::scan_gguf_file(path) {
        Ok(scan) if !scan.clean => {
            let summary = scan
                .findings
                .iter()
                .map(|f| f.detail.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            Some(format!(
                "Quarantined by GGUF pre-load scanner: {} Requests naming this model are refused.",
                summary
            ))
        }
        Err(e) => Some(format!(
            "Quarantined by GGUF pre-load scanner (fail-closed on scan error: {}). Requests naming this model are refused.",
            e
        )),
        Ok(_) => None,
    });
    Ok(Reading { facts, refused })
}

fn take_contents(rec: &mut ModelFileRecord, facts: &FileFacts) {
    rec.size = facts.size;
    rec.mtime_unix = facts.mtime_unix;
    rec.sha256 = facts.sha256.clone();
    rec.gguf_version = facts.gguf_version.map(|v| v as i64);
}

fn changed_detail(recorded: &str, now: &str) -> String {
    format!(
        "Contents changed since the gateway recorded this file (SHA-256 was {}, now {}). Requests that name it are refused. If you replaced it on purpose, accept the new version.",
        short(recorded),
        short(now)
    )
}

/// The record after a reading, given the record as it is stored now.
fn checked(stored: Option<ModelFileRecord>, path: &Path, read: &Reading, notes: &mut Notes) -> ModelFileRecord {
    let facts = &read.facts;
    let now = Utc::now().to_rfc3339();
    let mut rec = match stored {
        None => {
            let (status, detail) = baseline_status(facts, None);
            let rec = ModelFileRecord {
                path: path.to_string_lossy().to_string(),
                file_name: file_name_of(path),
                size: facts.size,
                mtime_unix: facts.mtime_unix,
                sha256: facts.sha256.clone(),
                gguf_version: facts.gguf_version.map(|v| v as i64),
                status,
                expected_sha256: None,
                first_seen: now.clone(),
                last_checked: now,
                detail,
            };
            notes.push(("model_first_seen", format!("{} sha256={}", rec.detail, rec.sha256)));
            rec
        }
        Some(mut rec) => {
            rec.last_checked = now;
            // The same contents as the baseline (perhaps only touched), or
            // changed into exactly the file the owner said to expect.
            let expected_file = facts.gguf_version.is_some() && rec.expected_sha256.as_deref() == Some(facts.sha256.as_str());
            if facts.sha256 == rec.sha256 || expected_file {
                take_contents(&mut rec, facts);
                let (status, detail) = baseline_status(facts, rec.expected_sha256.as_deref());
                rec.status = status;
                rec.detail = detail;
            } else {
                rec.status = STATUS_CHANGED.into();
                rec.detail = changed_detail(&rec.sha256, &facts.sha256);
                notes.push(("model_changed", rec.detail.clone()));
            }
            rec
        }
    };
    if let Some(why) = read.refused.as_ref().filter(|_| !is_blocking(&rec.status)) {
        rec.status = STATUS_QUARANTINED.into();
        rec.detail = why.clone();
        notes.push(("model_quarantined", rec.detail.clone()));
    }
    rec
}

/// Full check of one model file: hash it and compare with the stored
/// baseline. First sighting stores the baseline as `unverified`.
///
/// The record is read after the file, which can take minutes, so that what
/// the owner set meanwhile counts.
pub fn observe(db: &Database, path: &Path) -> Result<ModelFileRecord> {
    let read = read_and_scan(path)?;
    #[cfg(test)]
    run_hook(&AFTER_CHECK_READ);
    let mut notes = Notes::new();
    let key = path.to_string_lossy().to_string();
    let rec = db.change_model_file(&key, |stored| checked(stored, path, &read, &mut notes))?;
    write_notes(db, &key, notes);
    Ok(rec)
}

fn short(h: &str) -> &str {
    &h[..h.len().min(12)]
}

#[cfg(test)]
type Hook = std::thread::LocalKey<std::cell::RefCell<Option<Box<dyn FnOnce()>>>>;

#[cfg(test)]
thread_local! {
    /// Lets a test act between `accept_current` reading the file and checking it.
    static BEFORE_ACCEPT_CHECK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = Default::default();
    /// Lets a test act after `observe` has read the file.
    static AFTER_CHECK_READ: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = Default::default();
    /// Lets a test act after the chat gate has seen a different size or time.
    static IN_GATE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = Default::default();
}

#[cfg(test)]
fn run_hook(hook: &'static Hook) {
    if let Some(act) = hook.with(|c| c.borrow_mut().take()) {
        act();
    }
}

/// Owner action: make the file's current contents the new baseline. The file
/// is read, then checked with a second reading (with the scan), and counts as
/// accepted only if that leaves it usable. Otherwise, and until then, it is
/// blocked and the stored baseline stays the old one.
pub fn accept_current(db: &Database, path: &Path) -> Result<ModelFileRecord> {
    let key = path.to_string_lossy().to_string();
    let Some(tracked) = db.get_model_file(&key)? else {
        return observe(db, path);
    };
    let first = inspect_file(path)?;
    let blocked = db.change_model_file(&key, |stored| {
        let mut rec = stored.unwrap_or(tracked);
        rec.last_checked = Utc::now().to_rfc3339();
        rec.status = STATUS_CHANGED.into();
        rec.detail = "Being checked before it is accepted. Requests that name it are refused until then.".into();
        rec
    })?;
    #[cfg(test)]
    run_hook(&BEFORE_ACCEPT_CHECK);
    let read = read_and_scan(path)?;
    let mut notes = Notes::new();
    let mut hash = String::new();
    let rec = db.change_model_file(&key, |stored| {
        let recorded = stored.unwrap_or(blocked);
        let mut proposed = recorded.clone();
        take_contents(&mut proposed, &first);
        let mut rec = checked(Some(proposed), path, &read, &mut notes);
        // What was being accepted, for the log.
        hash = rec.sha256.clone();
        if is_blocking(&rec.status) {
            if rec.status == STATUS_CHANGED {
                rec.detail = changed_detail(&recorded.sha256, &read.facts.sha256);
            }
            rec.size = recorded.size;
            rec.mtime_unix = recorded.mtime_unix;
            rec.sha256 = recorded.sha256;
            rec.gguf_version = recorded.gguf_version;
        }
        rec
    })?;
    let (outcome, what) = if is_blocking(&rec.status) {
        ("model_accept_refused", "Not accepted: the file did not pass its check")
    } else {
        ("model_accepted", "Owner accepted current contents")
    };
    notes.push((outcome, format!("{what} sha256={hash}")));
    write_notes(db, &key, notes);
    Ok(rec)
}

/// Owner action: record the SHA-256 the file is supposed to have.
pub fn set_expected_hash(db: &Database, path: &Path, sha256: &str) -> Result<ModelFileRecord> {
    let expected = normalize_sha256(sha256).ok_or_else(|| anyhow!("Expected hash must be 64 hex characters (SHA-256)."))?;
    let key = path.to_string_lossy().to_string();
    if db.get_model_file(&key)?.is_none() {
        observe(db, path)?;
    }
    let tracked = db.get_model_file(&key)?.ok_or_else(|| anyhow!("Model file not tracked."))?;
    db.change_model_file(&key, |stored| {
        let mut rec = stored.unwrap_or(tracked);
        rec.expected_sha256 = Some(expected);
        rec
    })?;
    // Re-check the current contents against the new expectation.
    let rec = observe(db, path)?;
    audit(db, "model_expected_hash_set", &key, &rec.detail);
    Ok(rec)
}

/// Does `model_id` (as sent in a chat request) name this file?
///
/// Matches the full path, the discovery id (`file:<name>`), the file name,
/// the file name without `.gguf`, or any id ending in `/<name>`.
pub fn request_names_file(model_id: &str, rec: &ModelFileRecord) -> bool {
    let id = model_id.trim();
    if id.is_empty() || rec.file_name.is_empty() {
        return false;
    }
    let name = rec.file_name.as_str();
    let stem = name.strip_suffix(".gguf").or_else(|| name.strip_suffix(".GGUF")).unwrap_or(name);
    let id_l = id.to_ascii_lowercase();
    let name_l = name.to_ascii_lowercase();
    id == rec.path
        || id_l == format!("file:{}", name_l)
        || id_l == name_l
        || id.eq_ignore_ascii_case(stem)
        || id_l.ends_with(&format!("/{}", name_l))
        || id_l.ends_with(&format!("\\{}", name_l))
}

/// Gate for chat paths: refuse if any requested model id names a tracked
/// file that is changed, mismatched, or not GGUF. Also catches a file whose
/// size or modified time differs from the baseline since the last full
/// check, and marks it changed. Refusals are written to the audit log.
///
/// Returns the plain-language refusal message on `Err`.
pub fn gate_chat_request(db: &Database, session_id: &str, model_ids: &[&str]) -> std::result::Result<(), String> {
    let ids: Vec<&str> = model_ids.iter().copied().filter(|s| !s.trim().is_empty()).collect();
    if ids.is_empty() {
        return Ok(());
    }
    // Registered LoRA adapters (#41) are matched by the ids they are served as.
    crate::lora_adapters::gate(db, session_id, &ids)?;
    let records = match db.list_model_files() {
        Ok(r) => r,
        // Fail closed: if the integrity table cannot be read, a request that
        // looks like it names a local model file is refused.
        Err(e) => {
            if ids.iter().any(|i| i.to_ascii_lowercase().contains(".gguf") || i.starts_with("file:")) {
                return Err(format!("Model integrity records could not be read ({}); refusing to use a local model file.", e));
            }
            return Ok(());
        }
    };
    for id in ids {
        for mut rec in records.iter().filter(|r| request_names_file(id, r)).cloned() {
            if !is_blocking(&rec.status) {
                if let Ok((size, mtime)) = metadata_facts(Path::new(&rec.path)) {
                    if size != rec.size || mtime != rec.mtime_unix {
                        #[cfg(test)]
                        run_hook(&IN_GATE);
                        // Decided on the record as it is stored now.
                        let (path, name, listed) = (rec.path.clone(), rec.file_name.clone(), rec);
                        let mut marked = false;
                        rec = db
                            .change_model_file(&path, |stored| {
                                let mut now = stored.unwrap_or(listed);
                                if !is_blocking(&now.status) && (size != now.size || mtime != now.mtime_unix) {
                                    now.status = STATUS_CHANGED.into();
                                    now.last_checked = Utc::now().to_rfc3339();
                                    now.detail = "File size or modified time changed since the gateway hashed it. Requests that name it are refused until it is re-verified (verify) or accepted.".into();
                                    marked = true;
                                }
                                now
                            })
                            .map_err(|e| format!("Refused: the integrity record of the local model file '{}' could not be updated ({}).", name, e))?;
                        if marked {
                            audit(db, "model_changed", &rec.path, &rec.detail);
                        }
                    }
                }
            }
            if is_blocking(&rec.status) {
                let reason = format!(
                    "Refused: the local model file '{}' failed its integrity check ({}). {}",
                    rec.file_name, rec.status, rec.detail
                );
                let _ = db.record_audit(
                    session_id,
                    "gateway",
                    "model_integrity",
                    &rec.path,
                    "n/a",
                    None,
                    None,
                    "blocked_model_integrity",
                    &reason,
                );
                return Err(reason);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn gguf_bytes(payload: &[u8]) -> Vec<u8> {
        // Build a valid GGUF v3 header with 0 tensors and 1 KV string carrying `payload`
        // so hash/tamper tests exercise real valid GGUF structure under fail-closed scanning.
        let text = String::from_utf8_lossy(payload);
        scanner::build_test_gguf(Some(&text), &[])
    }

    fn sha(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    #[test]
    fn first_sighting_is_unverified_and_hash_is_recorded() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("mi.db")).unwrap();
        let p = dir.path().join("tiny-q4.gguf");
        let bytes = gguf_bytes(b"weights-v1");
        std::fs::write(&p, &bytes).unwrap();

        let rec = observe(&db, &p).unwrap();
        assert_eq!(rec.status, STATUS_UNVERIFIED);
        assert_eq!(rec.sha256, sha(&bytes));
        assert_eq!(rec.gguf_version, Some(3));
        assert!(rec.detail.contains("Unverified"));
        assert!(gate_chat_request(&db, "s1", &["file:tiny-q4.gguf"]).is_ok(), "unverified is allowed");
        let audits = db.list_audit_log().unwrap();
        assert!(audits.iter().any(|a| a["outcome"] == "model_first_seen"));
    }

    #[test]
    fn tampered_file_is_detected_and_refused_on_full_check() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("mi.db")).unwrap();
        let p = dir.path().join("tiny-q4.gguf");
        std::fs::write(&p, gguf_bytes(b"weights-GOOD")).unwrap();
        observe(&db, &p).unwrap();

        // Same length, different bytes, original modified time put back: the
        // cheap request-time check cannot see this, the full re-hash can.
        let mtime = std::fs::metadata(&p).unwrap().modified().unwrap();
        std::fs::write(&p, gguf_bytes(b"weights-EVIL")).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        f.set_modified(mtime).unwrap();
        drop(f);

        let rec = observe(&db, &p).unwrap();
        assert_eq!(rec.status, STATUS_CHANGED);
        for id in ["file:tiny-q4.gguf", "tiny-q4", "tiny-q4.gguf", p.to_str().unwrap(), "org/repo/tiny-q4.gguf"] {
            let err = gate_chat_request(&db, "s1", &[id]).expect_err(id);
            assert!(err.contains("integrity"), "{}", err);
        }
        assert!(gate_chat_request(&db, "s1", &["some-other-model"]).is_ok());
        let audits = db.list_audit_log().unwrap();
        assert!(audits.iter().any(|a| a["outcome"] == "model_changed"));
        assert!(audits.iter().any(|a| a["outcome"] == "blocked_model_integrity" && a["session_id"] == "s1"));

        // Owner accepts the new contents on purpose: allowed again.
        let rec = accept_current(&db, &p).unwrap();
        assert_eq!(rec.status, STATUS_UNVERIFIED);
        assert!(gate_chat_request(&db, "s1", &["tiny-q4"]).is_ok());
    }

    #[test]
    fn a_replaced_file_is_scanned_before_it_counts_as_accepted() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("mi.db")).unwrap();
        let p = dir.path().join("m.gguf");
        std::fs::write(&p, gguf_bytes(b"good")).unwrap();
        observe(&db, &p).unwrap();

        std::fs::write(&p, scanner::build_test_gguf(Some("{{ ''.__class__.__mro__[1].__subclasses__() }}"), &[])).unwrap();
        let rec = accept_current(&db, &p).unwrap();
        assert_eq!(rec.status, STATUS_QUARANTINED);
        assert!(gate_chat_request(&db, "s", &["m"]).is_err());
        let audits = db.list_audit_log().unwrap();
        assert!(!audits.iter().any(|a| a["outcome"] == "model_accepted"));
        assert!(audits.iter().any(|a| a["outcome"] == "model_accept_refused"));
    }

    #[test]
    fn a_file_changed_while_it_is_being_accepted_is_not_accepted() {
        let dir = tempdir().unwrap();
        let db = std::sync::Arc::new(Database::open(&dir.path().join("mi.db")).unwrap());
        let p = dir.path().join("m.gguf");
        std::fs::write(&p, gguf_bytes(b"first")).unwrap();
        observe(&db, &p).unwrap();
        std::fs::write(&p, gguf_bytes(b"second")).unwrap();

        let (path, during) = (p.clone(), db.clone());
        BEFORE_ACCEPT_CHECK.with(|c| {
            *c.borrow_mut() = Some(Box::new(move || {
                // Blocked while the check is still to come.
                assert!(gate_chat_request(&during, "s", &["m"]).is_err());
                std::fs::write(&path, gguf_bytes(b"third!")).unwrap();
            }))
        });
        let rec = accept_current(&db, &p).unwrap();
        assert_eq!(rec.status, STATUS_CHANGED);
        assert!(gate_chat_request(&db, "s", &["m"]).is_err());

        // The contents that were read first were never accepted.
        std::fs::write(&p, gguf_bytes(b"second")).unwrap();
        assert_eq!(observe(&db, &p).unwrap().status, STATUS_CHANGED);
        assert!(gate_chat_request(&db, "s", &["m"]).is_err());
    }

    #[test]
    fn an_acceptance_that_breaks_off_leaves_the_file_blocked() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("mi.db")).unwrap();
        let p = dir.path().join("m.gguf");
        std::fs::write(&p, gguf_bytes(b"first")).unwrap();
        observe(&db, &p).unwrap();
        std::fs::write(&p, gguf_bytes(b"second")).unwrap();

        let path = p.clone();
        BEFORE_ACCEPT_CHECK.with(|c| *c.borrow_mut() = Some(Box::new(move || std::fs::remove_file(&path).unwrap())));
        assert!(accept_current(&db, &p).is_err());

        std::fs::write(&p, gguf_bytes(b"second")).unwrap();
        assert_eq!(observe(&db, &p).unwrap().status, STATUS_CHANGED);
        assert!(gate_chat_request(&db, "s", &["m"]).is_err());
        assert!(!db.list_audit_log().unwrap().iter().any(|a| a["outcome"] == "model_accepted"));
    }

    /// A database, and a tracked file holding `first`.
    fn tracked() -> (tempfile::TempDir, std::sync::Arc<Database>, std::path::PathBuf) {
        let dir = tempdir().unwrap();
        let db = std::sync::Arc::new(Database::open(&dir.path().join("mi.db")).unwrap());
        let p = dir.path().join("m.gguf");
        std::fs::write(&p, gguf_bytes(b"first")).unwrap();
        observe(&db, &p).unwrap();
        (dir, db, p)
    }

    fn during(hook: &'static Hook, act: impl FnOnce() + 'static) {
        hook.with(|c| *c.borrow_mut() = Some(Box::new(act)));
    }

    fn stored(db: &Database, p: &Path) -> ModelFileRecord {
        db.get_model_file(&p.to_string_lossy()).unwrap().unwrap()
    }

    fn outcomes(db: &Database, outcome: &str) -> Vec<String> {
        let rows = db.list_audit_log().unwrap();
        rows.iter().filter(|a| a["outcome"] == outcome).map(|a| a["reason"].to_string()).collect()
    }

    /// Replace the file with other contents of the same size and modified
    /// time, so the chat check alone sees no difference.
    fn replace_unnoticed(db: &Database, p: &Path) {
        let time = std::fs::metadata(p).unwrap().modified().unwrap();
        std::fs::write(p, gguf_bytes(b"other")).unwrap();
        std::fs::File::options().write(true).open(p).unwrap().set_modified(time).unwrap();
        assert!(!is_blocking(&stored(db, p).status));
        assert!(gate_chat_request(db, "s", &["m"]).is_ok());
    }

    #[test]
    fn a_usable_file_is_blocked_while_its_acceptance_is_checked() {
        let (_dir, db, p) = tracked();
        replace_unnoticed(&db, &p);
        let (d, path) = (db.clone(), p.clone());
        during(&BEFORE_ACCEPT_CHECK, move || {
            assert!(is_blocking(&stored(&d, &path).status), "{}", stored(&d, &path).status);
            assert!(gate_chat_request(&d, "s", &["m"]).is_err());
        });
        assert_eq!(accept_current(&db, &p).unwrap().status, STATUS_UNVERIFIED);
        assert!(gate_chat_request(&db, "s", &["m"]).is_ok());
    }

    #[test]
    fn a_usable_file_stays_blocked_when_its_acceptance_breaks_off() {
        let (_dir, db, p) = tracked();
        replace_unnoticed(&db, &p);
        let path = p.clone();
        during(&BEFORE_ACCEPT_CHECK, move || std::fs::remove_file(&path).unwrap());
        assert!(accept_current(&db, &p).is_err());
        assert!(is_blocking(&stored(&db, &p).status), "{}", stored(&db, &p).status);
        assert!(gate_chat_request(&db, "s", &["m"]).is_err());
    }

    #[test]
    fn an_expected_hash_set_during_a_check_stays_and_counts() {
        let (_dir, db, p) = tracked();
        let (d, path, other) = (db.clone(), p.clone(), "0".repeat(64));
        let set = other.clone();
        during(&AFTER_CHECK_READ, move || {
            set_expected_hash(&d, &path, &set).unwrap();
        });
        let rec = observe(&db, &p).unwrap();
        assert_eq!(rec.status, STATUS_MISMATCH);
        assert_eq!(stored(&db, &p).expected_sha256, Some(other));
        assert!(gate_chat_request(&db, "s", &["m"]).is_err());
    }

    #[test]
    fn an_expected_hash_set_during_an_acceptance_stays_and_counts() {
        let (_dir, db, p) = tracked();
        std::fs::write(&p, gguf_bytes(b"second")).unwrap();
        let (d, path, other) = (db.clone(), p.clone(), "0".repeat(64));
        let set = other.clone();
        during(&BEFORE_ACCEPT_CHECK, move || {
            set_expected_hash(&d, &path, &set).unwrap();
        });
        let rec = accept_current(&db, &p).unwrap();
        assert!(is_blocking(&rec.status), "{}", rec.status);
        assert_eq!(stored(&db, &p).expected_sha256, Some(other));
        assert!(outcomes(&db, "model_accepted").is_empty());
    }

    #[test]
    fn an_acceptance_during_a_check_holds() {
        let (_dir, db, p) = tracked();
        std::fs::write(&p, gguf_bytes(b"second")).unwrap();
        let (d, path) = (db.clone(), p.clone());
        during(&AFTER_CHECK_READ, move || {
            accept_current(&d, &path).unwrap();
        });
        let rec = observe(&db, &p).unwrap();
        assert_eq!(rec.status, STATUS_UNVERIFIED);
        assert_eq!(stored(&db, &p).sha256, sha(&gguf_bytes(b"second")));
        assert!(gate_chat_request(&db, "s", &["m"]).is_ok());
    }

    #[test]
    fn a_refused_acceptance_keeps_the_recorded_file() {
        let (_dir, db, p) = tracked();
        let bad = scanner::build_test_gguf(Some("{{ ''.__class__.__mro__[1].__subclasses__() }}"), &[]);
        std::fs::write(&p, &bad).unwrap();
        assert_eq!(accept_current(&db, &p).unwrap().status, STATUS_QUARANTINED);
        assert_eq!(stored(&db, &p).sha256, sha(&gguf_bytes(b"first")));
        assert!(outcomes(&db, "model_accept_refused")[0].contains(&sha(&bad)));

        std::fs::write(&p, gguf_bytes(b"first")).unwrap();
        assert_eq!(observe(&db, &p).unwrap().status, STATUS_UNVERIFIED);
    }

    #[test]
    fn a_change_during_acceptance_is_named_by_its_hashes() {
        let (_dir, db, p) = tracked();
        std::fs::write(&p, gguf_bytes(b"second")).unwrap();
        let path = p.clone();
        during(&BEFORE_ACCEPT_CHECK, move || std::fs::write(&path, gguf_bytes(b"third!")).unwrap());
        let rec = accept_current(&db, &p).unwrap();
        let [first, second, third] = [b"first".as_slice(), b"second", b"third!"].map(|c| sha(&gguf_bytes(c)));
        let row = outcomes(&db, "model_accept_refused").remove(0);
        assert!(row.contains(&second) && !row.contains(&first), "{row}");
        let named = format!("was {}, now {}", short(&first), short(&third));
        assert!(rec.detail.contains(&named), "{}", rec.detail);
    }

    #[test]
    fn expected_hash_set_while_the_gate_looks() {
        let (_dir, db, p) = tracked();
        std::fs::write(&p, gguf_bytes(b"second")).unwrap();
        let (d, path, other) = (db.clone(), p.clone(), "0".repeat(64));
        let set = other.clone();
        during(&IN_GATE, move || {
            set_expected_hash(&d, &path, &set).unwrap();
        });
        assert!(gate_chat_request(&db, "s", &["m"]).is_err());
        assert_eq!(stored(&db, &p).expected_sha256, Some(other));
        accept_current(&db, &p).unwrap();
        assert!(gate_chat_request(&db, "s", &["m"]).is_err());
    }

    #[test]
    fn acceptance_while_the_gate_looks() {
        let (_dir, db, p) = tracked();
        std::fs::write(&p, gguf_bytes(b"second")).unwrap();
        let (d, path) = (db.clone(), p.clone());
        during(&IN_GATE, move || {
            accept_current(&d, &path).unwrap();
        });
        assert!(gate_chat_request(&db, "s", &["m"]).is_ok());
        assert_eq!(stored(&db, &p).status, STATUS_UNVERIFIED);
        assert!(outcomes(&db, "model_changed").is_empty());
    }

    #[test]
    fn the_gate_refuses_when_the_record_cannot_be_updated() {
        let (dir, db, p) = tracked();
        rusqlite::Connection::open(dir.path().join("mi.db"))
            .unwrap()
            .execute_batch("CREATE TRIGGER no_write BEFORE INSERT ON model_files BEGIN SELECT RAISE(ABORT, 'no writes'); END;")
            .unwrap();
        std::fs::write(&p, gguf_bytes(b"second")).unwrap();
        let why = gate_chat_request(&db, "s", &["m"]).unwrap_err();
        assert!(why.contains("could not be updated"), "{why}");
        assert!(outcomes(&db, "model_changed").is_empty());
    }

    #[test]
    fn request_time_check_catches_size_change_without_rehash() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("mi.db")).unwrap();
        let p = dir.path().join("m.gguf");
        std::fs::write(&p, gguf_bytes(b"abc")).unwrap();
        observe(&db, &p).unwrap();
        std::fs::write(&p, gguf_bytes(b"abc-plus-appended-payload")).unwrap();
        assert!(gate_chat_request(&db, "s2", &["m"]).is_err());
        assert_eq!(db.get_model_file(p.to_str().unwrap()).unwrap().unwrap().status, STATUS_CHANGED);
    }

    #[test]
    fn expected_hash_verifies_or_flags_mismatch() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("mi.db")).unwrap();
        let p = dir.path().join("m.gguf");
        let bytes = gguf_bytes(b"good");
        std::fs::write(&p, &bytes).unwrap();

        let rec = set_expected_hash(&db, &p, &sha(&bytes).to_uppercase()).unwrap();
        assert_eq!(rec.status, STATUS_VERIFIED);
        assert!(gate_chat_request(&db, "s", &["m.gguf"]).is_ok());

        let rec = set_expected_hash(&db, &p, &"0".repeat(64)).unwrap();
        assert_eq!(rec.status, STATUS_MISMATCH);
        assert!(gate_chat_request(&db, "s", &["m.gguf"]).is_err());
        assert!(set_expected_hash(&db, &p, "not-a-hash").is_err());
    }

    #[test]
    fn non_gguf_content_is_refused() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("mi.db")).unwrap();
        let p = dir.path().join("fake.gguf");
        std::fs::write(&p, b"#!/bin/sh\necho not a model\n").unwrap();
        let rec = observe(&db, &p).unwrap();
        assert_eq!(rec.status, STATUS_NOT_GGUF);
        assert_eq!(rec.gguf_version, None);
        assert!(gate_chat_request(&db, "s", &["fake"]).is_err());
        assert!(observe(&db, &dir.path().join("notes.txt")).is_err(), "only .gguf is tracked");
    }

    #[test]
    fn poisoned_gguf_fixtures_are_quarantined_and_refused_by_gate() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("mi.db")).unwrap();

        // 1. Poisoned chat template (Jinja SSTI)
        let ssti_path = dir.path().join("poisoned_tpl.gguf");
        let ssti_bytes = scanner::build_test_gguf(
            Some("{{ ''.__class__.__mro__[1].__subclasses__() }}"),
            &[],
        );
        std::fs::write(&ssti_path, &ssti_bytes).unwrap();
        let rec = observe(&db, &ssti_path).unwrap();
        assert_eq!(rec.status, STATUS_QUARANTINED);
        assert!(is_blocking(&rec.status));
        assert!(gate_chat_request(&db, "s", &["poisoned_tpl.gguf"]).is_err());

        // 2. Poisoned trailing bytes (appended ZIP polyglot)
        let poly_path = dir.path().join("poisoned_tail.gguf");
        let poly_bytes = scanner::build_test_gguf(
            Some("{% for m in messages %}{{ m.content }}{% endfor %}"),
            b"PK\x03\x04\x14\x00hidden-payload",
        );
        std::fs::write(&poly_path, &poly_bytes).unwrap();
        let rec2 = observe(&db, &poly_path).unwrap();
        assert_eq!(rec2.status, STATUS_QUARANTINED);
        assert!(gate_chat_request(&db, "s", &["poisoned_tail"]).is_err());
    }
}
