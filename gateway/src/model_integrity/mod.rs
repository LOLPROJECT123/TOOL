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

/// Full check of one model file: hash it and compare with the stored
/// baseline. First sighting stores the baseline as `unverified`.
pub fn observe(db: &Database, path: &Path) -> Result<ModelFileRecord> {
    if !is_gguf_path(path) {
        return Err(anyhow!("Only .gguf files are tracked."));
    }
    let facts = inspect_file(path)?;
    let key = path.to_string_lossy().to_string();
    let now = Utc::now().to_rfc3339();
    let existing = db.get_model_file(&key)?;

    let mut rec = match existing {
        None => {
            let (status, detail) = baseline_status(&facts, None);
            let rec = ModelFileRecord {
                path: key.clone(),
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
            audit(db, "model_first_seen", &key, &format!("{} sha256={}", rec.detail, rec.sha256));
            rec
        }
        Some(mut rec) => {
            rec.last_checked = now;
            if facts.sha256 == rec.sha256 {
                // Same contents as the baseline (perhaps only touched):
                // refresh size/mtime and recompute the status.
                rec.size = facts.size;
                rec.mtime_unix = facts.mtime_unix;
                let (status, detail) = baseline_status(&facts, rec.expected_sha256.as_deref());
                rec.status = status;
                rec.detail = detail;
            } else if rec.expected_sha256.as_deref() == Some(facts.sha256.as_str()) && facts.gguf_version.is_some() {
                // Changed, but into exactly the file the owner said to expect.
                rec.size = facts.size;
                rec.mtime_unix = facts.mtime_unix;
                rec.sha256 = facts.sha256.clone();
                rec.gguf_version = facts.gguf_version.map(|v| v as i64);
                let (status, detail) = baseline_status(&facts, rec.expected_sha256.as_deref());
                rec.status = status;
                rec.detail = detail;
            } else {
                rec.status = STATUS_CHANGED.into();
                rec.detail = format!(
                    "Contents changed since the gateway recorded this file (SHA-256 was {}, now {}). Requests that name it are refused. If you replaced it on purpose, accept the new version.",
                    short(&rec.sha256),
                    short(&facts.sha256)
                );
                audit(db, "model_changed", &key, &rec.detail);
            }
            rec
        }
    };

    // Static pre-load GGUF scan (chat_template SSTI + trailing-bytes after tensors):
    // fail-closed — both findings AND scanner I/O/parse errors quarantine the model.
    if facts.gguf_version.is_some() && !is_blocking(&rec.status) {
        match scanner::scan_gguf_file(path) {
            Ok(scan) if !scan.clean => {
                let summary = scan
                    .findings
                    .iter()
                    .map(|f| f.detail.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                rec.status = STATUS_QUARANTINED.into();
                rec.detail = format!(
                    "Quarantined by GGUF pre-load scanner: {} Requests naming this model are refused.",
                    summary
                );
                audit(db, "model_quarantined", &key, &rec.detail);
            }
            Err(e) => {
                rec.status = STATUS_QUARANTINED.into();
                rec.detail = format!(
                    "Quarantined by GGUF pre-load scanner (fail-closed on scan error: {}). Requests naming this model are refused.",
                    e
                );
                audit(db, "model_quarantined", &key, &rec.detail);
            }
            Ok(_) => {}
        }
    }

    db.upsert_model_file(&rec)?;
    Ok(rec)
}

fn short(h: &str) -> &str {
    &h[..h.len().min(12)]
}

/// Owner action: make the file's current contents the new baseline.
pub fn accept_current(db: &Database, path: &Path) -> Result<ModelFileRecord> {
    let key = path.to_string_lossy().to_string();
    let mut rec = match db.get_model_file(&key)? {
        Some(r) => r,
        None => return observe(db, path),
    };
    let facts = inspect_file(path)?;
    rec.size = facts.size;
    rec.mtime_unix = facts.mtime_unix;
    rec.sha256 = facts.sha256.clone();
    rec.gguf_version = facts.gguf_version.map(|v| v as i64);
    rec.last_checked = Utc::now().to_rfc3339();
    let (status, detail) = baseline_status(&facts, rec.expected_sha256.as_deref());
    rec.status = status;
    rec.detail = detail;
    db.upsert_model_file(&rec)?;
    audit(db, "model_accepted", &key, &format!("Owner accepted current contents sha256={}", rec.sha256));
    Ok(rec)
}

/// Owner action: record the SHA-256 the file is supposed to have.
pub fn set_expected_hash(db: &Database, path: &Path, sha256: &str) -> Result<ModelFileRecord> {
    let expected = normalize_sha256(sha256).ok_or_else(|| anyhow!("Expected hash must be 64 hex characters (SHA-256)."))?;
    let key = path.to_string_lossy().to_string();
    if db.get_model_file(&key)?.is_none() {
        observe(db, path)?;
    }
    let mut rec = db.get_model_file(&key)?.ok_or_else(|| anyhow!("Model file not tracked."))?;
    rec.expected_sha256 = Some(expected);
    db.upsert_model_file(&rec)?;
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
                        rec.status = STATUS_CHANGED.into();
                        rec.last_checked = Utc::now().to_rfc3339();
                        rec.detail = "File size or modified time changed since the gateway hashed it. Requests that name it are refused until it is re-verified (verify) or accepted.".into();
                        let _ = db.upsert_model_file(&rec);
                        audit(db, "model_changed", &rec.path, &rec.detail);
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
