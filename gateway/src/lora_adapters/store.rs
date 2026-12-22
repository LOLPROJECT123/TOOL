//! SQLite storage of registered adapters. Rows never change except that they
//! can be marked removed.

use super::manifest::{hash_parts, hex, served_key, Manifest};
use super::Report;
use crate::db::Database;
use crate::skill_packs::Refusal;
use chrono::Utc;
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const MAX_NAMES: i64 = 200;
pub const MAX_VERSIONS_PER_NAME: i64 = 50;
const FINDINGS_DOMAIN: &[u8] = b"harness-lora-findings-v1\0";

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS lora_adapters (
            name TEXT NOT NULL,
            version_no INTEGER NOT NULL,
            manifest_json TEXT NOT NULL,
            manifest_sha256 TEXT NOT NULL,
            adapter_sha256 TEXT NOT NULL,
            base_sha256 TEXT,
            findings_json TEXT NOT NULL,
            findings_sha256 TEXT NOT NULL,
            created_at TEXT NOT NULL,
            created_by TEXT NOT NULL,
            removed_at TEXT,
            PRIMARY KEY (name, version_no)
        );
        CREATE TRIGGER IF NOT EXISTS lora_adapters_immutable
        BEFORE UPDATE OF name, version_no, manifest_json, manifest_sha256, adapter_sha256, base_sha256,
            findings_json, findings_sha256, created_at, created_by
        ON lora_adapters
        BEGIN SELECT RAISE(ABORT, 'a registered adapter cannot be changed'); END;
        CREATE TRIGGER IF NOT EXISTS lora_adapters_kept
        BEFORE DELETE ON lora_adapters
        BEGIN SELECT RAISE(ABORT, 'a registered adapter cannot be deleted'); END;",
    )
}

/// The newest version of a name that has not been removed, as stored.
#[derive(Debug, Clone)]
pub struct Row {
    pub name: String,
    pub version_no: i64,
    manifest_json: String,
    pub manifest_sha256: String,
    pub adapter_sha256: String,
    pub base_sha256: Option<String>,
    findings_json: String,
    findings_sha256: String,
    pub created_at: String,
    pub created_by: String,
}

/// A row whose hashes were checked.
#[derive(Debug, Clone, Serialize)]
pub struct Verified {
    pub manifest: Manifest,
    pub report: Report,
}

fn findings_hash(manifest_sha: &str, adapter_sha: &str, base_sha: Option<&str>, findings_json: &str) -> String {
    let mut h = Sha256::new();
    h.update(FINDINGS_DOMAIN);
    hash_parts(
        &mut h,
        &[
            Some(manifest_sha.to_string()),
            Some(adapter_sha.to_string()),
            base_sha.map(str::to_string),
            Some(findings_json.to_string()),
        ],
    );
    hex(&h.finalize())
}

impl Row {
    /// The manifest and findings, or `None` when the row does not match its
    /// own hashes.
    pub fn verify(&self) -> Option<Verified> {
        let manifest: Manifest = serde_json::from_str(&self.manifest_json).ok()?;
        let expected = findings_hash(
            &self.manifest_sha256,
            &self.adapter_sha256,
            self.base_sha256.as_deref(),
            &self.findings_json,
        );
        if manifest.name != self.name || manifest.sha256() != self.manifest_sha256 || expected != self.findings_sha256 {
            return None;
        }
        let report = serde_json::from_str(&self.findings_json).ok()?;
        Some(Verified { manifest, report })
    }
}

const LIVE: &str = "SELECT name, version_no, manifest_json, manifest_sha256, adapter_sha256, base_sha256,
        findings_json, findings_sha256, created_at, created_by
    FROM lora_adapters AS a
    WHERE removed_at IS NULL AND version_no =
        (SELECT MAX(version_no) FROM lora_adapters AS b WHERE b.name = a.name AND b.removed_at IS NULL)
    ORDER BY name";

fn live_rows(c: &Connection) -> rusqlite::Result<Vec<Row>> {
    let mut stmt = c.prepare(LIVE)?;
    let rows = stmt.query_map([], |r| {
        Ok(Row {
            name: r.get(0)?,
            version_no: r.get(1)?,
            manifest_json: r.get(2)?,
            manifest_sha256: r.get(3)?,
            adapter_sha256: r.get(4)?,
            base_sha256: r.get(5)?,
            findings_json: r.get(6)?,
            findings_sha256: r.get(7)?,
            created_at: r.get(8)?,
            created_by: r.get(9)?,
        })
    })?;
    rows.collect()
}

pub fn live(db: &Database) -> Result<Vec<Row>, Refusal> {
    db.with_conn(|c| Ok(live_rows(c)?)).map_err(Refusal::from)
}

pub struct NewRow<'a> {
    pub manifest: &'a Manifest,
    pub adapter_sha256: &'a str,
    pub base_sha256: Option<&'a str>,
    pub report: &'a Report,
}

/// Store a new version and return its number. The name caps and the served-as
/// clash are checked in the same transaction.
pub fn insert(db: &Database, new: NewRow, actor: &str) -> Result<i64, Refusal> {
    let m = new.manifest;
    let manifest_json = serde_json::to_string(m).map_err(|e| Refusal::Internal(e.to_string()))?;
    let findings_json = serde_json::to_string(new.report).map_err(|e| Refusal::Internal(e.to_string()))?;
    let manifest_sha = m.sha256();
    let findings_sha = findings_hash(&manifest_sha, new.adapter_sha256, new.base_sha256, &findings_json);
    let run = |c: &Connection| -> Result<i64, Refusal> {
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        let wanted: Vec<String> = m.served_as.iter().map(|s| served_key(s)).collect();
        for row in live_rows(&tx)?.iter().filter(|r| r.name != m.name) {
            let Some(other) = row.verify() else {
                return Err(Refusal::Conflict(format!(
                    "The stored record of adapter {:?} does not match its hashes. Remove it first.",
                    row.name
                )));
            };
            if let Some(id) = other.manifest.served_as.iter().find(|s| wanted.contains(&served_key(s))) {
                return Err(Refusal::Conflict(format!(
                    "The model id {:?} already belongs to adapter {:?}.",
                    id, row.name
                )));
            }
        }
        let (versions, newest): (i64, i64) = tx.query_row(
            "SELECT COUNT(*), COALESCE(MAX(version_no), 0) FROM lora_adapters WHERE name = ?1",
            params![m.name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if versions >= MAX_VERSIONS_PER_NAME {
            return Err(Refusal::Conflict(format!("This name already has {MAX_VERSIONS_PER_NAME} versions.")));
        }
        let names: i64 = tx.query_row("SELECT COUNT(DISTINCT name) FROM lora_adapters", [], |r| r.get(0))?;
        if versions == 0 && names >= MAX_NAMES {
            return Err(Refusal::Conflict(format!("There are already {MAX_NAMES} adapter names.")));
        }
        tx.execute(
            "INSERT INTO lora_adapters (name, version_no, manifest_json, manifest_sha256, adapter_sha256,
                base_sha256, findings_json, findings_sha256, created_at, created_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                m.name, newest + 1, manifest_json, manifest_sha, new.adapter_sha256, new.base_sha256,
                findings_json, findings_sha, Utc::now().to_rfc3339(), actor
            ],
        )?;
        tx.commit()?;
        Ok(newest + 1)
    };
    db.with_conn(|c| Ok(run(c)))?
}

/// Mark every version of a name removed. No file is touched.
pub fn remove(db: &Database, name: &str) -> Result<(), Refusal> {
    let changed = db.with_conn(|c| {
        Ok(c.execute(
            "UPDATE lora_adapters SET removed_at = ?1 WHERE name = ?2 AND removed_at IS NULL",
            params![Utc::now().to_rfc3339(), name],
        )?)
    })?;
    if changed == 0 {
        return Err(Refusal::NotFound("No adapter with this name.".into()));
    }
    Ok(())
}
