//! Utility model slots (#71): which model does small helper jobs.
//!
//! - `draft`: the first, cheap attempt in `/api/cascade/solve`.
//! - `improve`: rewrites a prompt in the composer. Must be a real local
//!   model on loopback or the private LAN (never a third-party API and
//!   never the built-in echo stub).
//!
//! An unset slot is an error for the feature that needs it. There is no
//! fallback to a paid model.

use crate::db::Database;
use crate::providers::{classify_host, HostClass};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

pub const SLOTS: &[&str] = &["draft", "improve"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UtilitySlot {
    pub slot: String,
    pub provider: String,
    pub model_id: String,
    pub endpoint: Option<String>,
    pub updated_at: String,
    /// Server-derived principal label of whoever set it.
    pub updated_by: String,
}

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS utility_slots (
            slot TEXT PRIMARY KEY CHECK (slot IN ('draft', 'improve')),
            provider TEXT NOT NULL,
            model_id TEXT NOT NULL,
            endpoint TEXT,
            updated_at TEXT NOT NULL,
            updated_by TEXT NOT NULL
        );
        "#,
    )
}

/// Local engines that speak the OpenAI chat API.
pub const LOCAL_ENGINES: &[&str] = &["ollama", "llamacpp", "lmstudio", "vllm", "basalt", "magnitude"];

/// The endpoint an `improve` call goes to, or why it may not be used:
/// a local engine (not `local_builtin`) whose host is loopback, the
/// private LAN or an mDNS name.
pub fn local_only_target(provider: &str, endpoint: Option<&str>) -> Result<String, String> {
    if provider == "local_builtin" {
        return Err("The built-in diagnostic engine only echoes text; pick a real local model (Ollama, llama.cpp, LM Studio, vLLM).".into());
    }
    if !LOCAL_ENGINES.contains(&provider) {
        return Err(format!(
            "'{}' is not a local engine. Improve prompt only uses a model on this computer or your local network.",
            provider
        ));
    }
    let ep = match endpoint.filter(|e| !e.trim().is_empty()) {
        Some(e) => e.to_string(),
        None => crate::providers::default_local_endpoint(provider)
            .ok_or_else(|| format!("No default address for '{}'.", provider))?,
    };
    // The same parser and classifier as `validate_endpoint`.
    let parsed = crate::providers::parse_endpoint(&ep).map_err(|e| e.to_string())?;
    let host = parsed.host_str().unwrap_or_default().to_string();
    match classify_host(&host) {
        HostClass::Loopback | HostClass::PrivateLan | HostClass::LocalName => Ok(ep),
        _ => Err(format!(
            "'{}' is not on this computer or the local network, so it cannot be used for Improve prompt.",
            host
        )),
    }
}

pub fn get(db: &Database, slot: &str) -> anyhow::Result<Option<UtilitySlot>> {
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT slot, provider, model_id, endpoint, updated_at, updated_by FROM utility_slots WHERE slot = ?1",
            params![slot],
            |r| {
                Ok(UtilitySlot {
                    slot: r.get(0)?,
                    provider: r.get(1)?,
                    model_id: r.get(2)?,
                    endpoint: r.get(3)?,
                    updated_at: r.get(4)?,
                    updated_by: r.get(5)?,
                })
            },
        )
        .optional()?)
    })
}

pub fn list(db: &Database) -> anyhow::Result<Vec<UtilitySlot>> {
    let mut out = Vec::new();
    for s in SLOTS {
        if let Some(v) = get(db, s)? {
            out.push(v);
        }
    }
    Ok(out)
}

/// Set a slot. `by` is the server-derived principal label.
pub fn set(
    db: &Database,
    slot: &str,
    provider: &str,
    model_id: &str,
    endpoint: Option<&str>,
    by: &str,
) -> Result<UtilitySlot, String> {
    if !SLOTS.contains(&slot) {
        return Err(format!("Unknown slot '{}'. Slots: draft, improve.", slot));
    }
    if provider.trim().is_empty() || model_id.trim().is_empty() {
        return Err("provider and model_id are required.".into());
    }
    let endpoint = endpoint.map(str::trim).filter(|e| !e.is_empty());
    if let Some(ep) = endpoint {
        crate::providers::validate_endpoint(provider, ep, false).map_err(|e| e.to_string())?;
    }
    if slot == "improve" {
        local_only_target(provider, endpoint)?;
    }
    let row = UtilitySlot {
        slot: slot.into(),
        provider: provider.trim().into(),
        model_id: model_id.trim().into(),
        endpoint: endpoint.map(String::from),
        updated_at: chrono::Utc::now().to_rfc3339(),
        updated_by: by.into(),
    };
    db.with_conn(|c| {
        Ok(c.execute(
            "INSERT OR REPLACE INTO utility_slots (slot, provider, model_id, endpoint, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![row.slot, row.provider, row.model_id, row.endpoint, row.updated_at, row.updated_by],
        )?)
    })
    .map_err(|e| e.to_string())?;
    Ok(row)
}
