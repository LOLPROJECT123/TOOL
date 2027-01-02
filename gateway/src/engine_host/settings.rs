//! Load settings saved for one model file, keyed by its SHA-256, and what each
//! value is when nothing is saved.
//!
//! Saved settings are not added to a start behind the caller's back: the page
//! fills its form from them and the model picker calls
//! `saved_settings_for(..)` and `Saved::apply_to`. Settings stored for one hash
//! are never returned for a file with another.

use super::program::{self, FlashAttention, KvType, StartRequest};
use super::{audit, model_id_of, refuse, vision, Refusal};
use crate::api::AppState;
use crate::db::model_files::ModelFileRecord;
use crate::db::Database;
use crate::model_integrity;
use crate::principal::{json_error, OwnerOnly};
use axum::{
    extract::{rejection::JsonRejection, Path as UrlPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

/// Prompt cache in RAM, in MiB, that TOOL asks for when nothing is chosen.
/// llama.cpp's own default is much larger (8192). Change it here only.
pub(crate) const DEFAULT_CACHE_RAM_MIB: u32 = 1024;
pub(crate) const CACHE_RAM_MAX_MIB: u32 = 32_768;

const BY_DEFAULT: &str = "TOOL's default";
const FROM_FILE: &str = "from the model file";
const BY_OWNER: &str = "you set it";
const BY_SERVER: &str = "as the server has it";

const UNREADABLE: &str = "TOOL could not read these settings. Use only the listed fields and values.";
const UNKNOWN_MODEL: &str = "TOOL does not know that model file.";
const NOT_STORED: &str = "Could not read or write the saved settings.";
const UNUSABLE: &str = "The saved settings for this model cannot be used. Remove them with \"Remove saved settings\".";
/// The page looks for "Open the model again" in it.
pub(super) const FILE_CHANGED: &str =
    "The model file is not the one you opened. Open the model again: pick it in the list once more.";

/// What a save sends: the settings, and the file they were chosen for.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Save {
    sha256: String,
    settings: Saved,
    /// SHA-256 of the vision file to start with; `null` is none. Left out: what
    /// is saved about it stays.
    #[serde(default, deserialize_with = "sent")]
    vision: Option<Option<String>>,
}

/// A field that was sent, also as `null`.
fn sent<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

/// What a removal sends: the file it was asked for.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Removal {
    #[serde(default)]
    sha256: Option<String>,
}

/// The choices that can be saved. Unknown fields are refused.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Saved {
    /// Total, shared by the slots.
    pub context: Option<u32>,
    pub parallel: Option<u32>,
    pub gpu_layers: Option<u32>,
    pub flash_attention: Option<FlashAttention>,
    pub kv_type_k: Option<KvType>,
    pub kv_type_v: Option<KvType>,
    pub cache_ram_mib: Option<u32>,
    pub top_k: Option<i64>,
    pub top_p: Option<f64>,
    pub min_p: Option<f64>,
    pub repeat_penalty: Option<f64>,
    /// The vision file a measurement ran with. Not one of the saved load
    /// settings, whose vision file has a column of its own: a save drops it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vision_sha256: Option<String>,
}

impl Saved {
    /// Fill what the request leaves open. What it already says stays.
    // For the model picker (#117), which makes the call.
    #[allow(dead_code)]
    pub(crate) fn apply_to(&self, r: &mut StartRequest) {
        r.context = r.context.or(self.context);
        r.parallel = r.parallel.or(self.parallel);
        r.gpu_layers = r.gpu_layers.or(self.gpu_layers);
        r.flash_attention = r.flash_attention.or(self.flash_attention);
        r.kv_type_k = r.kv_type_k.or(self.kv_type_k);
        r.kv_type_v = r.kv_type_v.or(self.kv_type_v);
        r.cache_ram_mib = r.cache_ram_mib.or(self.cache_ram_mib);
        r.top_k = r.top_k.or(self.top_k);
        r.top_p = r.top_p.or(self.top_p);
        r.min_p = r.min_p.or(self.min_p);
        r.repeat_penalty = r.repeat_penalty.or(self.repeat_penalty);
        r.vision_sha256 = r.vision_sha256.take().or_else(|| self.vision_sha256.clone());
    }

    /// The same ranges and rules as a start.
    pub(super) fn check(&self) -> Result<(), String> {
        program::check_ranges(&StartRequest {
            context: self.context,
            parallel: self.parallel,
            gpu_layers: self.gpu_layers,
            flash_attention: self.flash_attention,
            kv_type_k: self.kv_type_k,
            kv_type_v: self.kv_type_v,
            cache_ram_mib: self.cache_ram_mib,
            top_k: self.top_k,
            top_p: self.top_p,
            min_p: self.min_p,
            repeat_penalty: self.repeat_penalty,
            ..Default::default()
        })
    }
}

pub(crate) fn migrate(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS engine_model_settings (
            model_sha256 TEXT PRIMARY KEY,
            settings TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            vision_sha256 TEXT
        );",
    )?;
    // A table from before vision files.
    let has: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('engine_model_settings') WHERE name = 'vision_sha256'",
        [],
        |r| r.get(0),
    )?;
    if has == 0 {
        conn.execute_batch("ALTER TABLE engine_model_settings ADD COLUMN vision_sha256 TEXT;")?;
    }
    Ok(())
}

fn load(db: &Database, sha256: &str) -> anyhow::Result<Option<Saved>> {
    let text: Option<String> = db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT settings FROM engine_model_settings WHERE model_sha256 = ?1",
            params![sha256],
            |r| r.get(0),
        )
        .optional()?)
    })?;
    // A row changed outside TOOL is held to the same rules as a new one.
    text.map(|t| {
        serde_json::from_str::<Saved>(&t)
            .ok()
            .filter(|saved| saved.check().is_ok())
            .ok_or_else(|| anyhow::anyhow!(UNUSABLE))
    })
    .transpose()
}

/// `vision` `None`: what is saved about the vision file stays.
fn store(db: &Database, sha256: &str, saved: &Saved, vision: Option<Option<&str>>) -> anyhow::Result<()> {
    let text = serde_json::to_string(saved)?;
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO engine_model_settings (model_sha256, settings, updated_at, vision_sha256)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(model_sha256) DO UPDATE SET settings = excluded.settings, updated_at = excluded.updated_at,
             vision_sha256 = CASE WHEN ?5 THEN excluded.vision_sha256 ELSE vision_sha256 END",
            params![sha256, text, chrono::Utc::now().to_rfc3339(), vision.flatten(), vision.is_some()],
        )?;
        Ok(())
    })
}

/// The vision file saved for this model file, by its SHA-256.
fn saved_vision(db: &Database, sha256: &str) -> anyhow::Result<Option<String>> {
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT vision_sha256 FROM engine_model_settings WHERE model_sha256 = ?1",
            params![sha256],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
    })
}

fn remove(db: &Database, sha256: &str) -> anyhow::Result<()> {
    db.with_conn(|c| {
        c.execute("DELETE FROM engine_model_settings WHERE model_sha256 = ?1", params![sha256])?;
        Ok(())
    })
}

fn record_of(db: &Database, model_id: &str) -> anyhow::Result<Option<ModelFileRecord>> {
    Ok(db.list_model_files()?.into_iter().find(|r| model_id_of(&r.path) == model_id))
}

/// What the owner saved for this model file (`model_id` as `model_id_of` names
/// it), by the file's recorded hash. A start still checks the file itself.
// For the model picker (#117), which makes the call.
#[allow(dead_code)]
pub(crate) fn saved_settings_for(db: &Database, model_id: &str) -> anyhow::Result<Option<Saved>> {
    match record_of(db, model_id)? {
        Some(record) => load(db, &record.sha256),
        None => Ok(None),
    }
}

fn shown<T: Serialize>(set: Option<T>, otherwise: Value, source: &'static str) -> Value {
    match set {
        Some(v) => json!({ "value": v, "source": BY_OWNER }),
        None => json!({ "value": otherwise, "source": source }),
    }
}

/// Every value as a start with the saved settings would have it, and where it
/// comes from. `null`: left to the engine, or not known.
fn view(db: &Database, record: &ModelFileRecord) -> anyhow::Result<Value> {
    let saved = load(db, &record.sha256)?;
    let s = saved.clone().unwrap_or_default();
    let file_context = program::context_length(Path::new(&record.path));
    let total = s.context.map(u64::from).or(file_context);
    let slots = u64::from(s.parallel.unwrap_or(1).max(1));
    // Per slot: the owner's if they set the total or the number of slots.
    let per_slot_source = match total {
        None => "unknown",
        Some(_) if s.context.is_some() || s.parallel.is_some() => BY_OWNER,
        Some(_) => FROM_FILE,
    };
    Ok(json!({
        "sha256": record.sha256,
        "saved": saved,
        "saved_vision": saved_vision(db, &record.sha256)?,
        "file_context": file_context,
        "default_cache_ram_mib": DEFAULT_CACHE_RAM_MIB,
        "effective": {
            "context": shown(s.context, json!(file_context), FROM_FILE),
            "context_per_slot": { "value": total.map(|t| t / slots), "source": per_slot_source },
            "parallel": shown(s.parallel, json!(1), BY_DEFAULT),
            "gpu_layers": shown(s.gpu_layers, Value::Null, BY_DEFAULT),
            // Not set, and auto, are off on a build where the flag is a switch.
            "flash_attention": shown(s.flash_attention, Value::Null, BY_DEFAULT),
            "kv_type_k": shown(s.kv_type_k, Value::Null, BY_DEFAULT),
            "kv_type_v": shown(s.kv_type_v, Value::Null, BY_DEFAULT),
            "cache_ram_mib": shown(s.cache_ram_mib, json!(DEFAULT_CACHE_RAM_MIB), BY_DEFAULT),
            "top_k": shown(s.top_k, Value::Null, BY_SERVER),
            "top_p": shown(s.top_p, Value::Null, BY_SERVER),
            "min_p": shown(s.min_p, Value::Null, BY_SERVER),
            "repeat_penalty": shown(s.repeat_penalty, Value::Null, BY_SERVER),
        }
    }))
}

/// Find the record, then run `then` with it, off the async threads.
async fn with_record(
    db: Database,
    model_id: String,
    then: impl FnOnce(&Database, &ModelFileRecord) -> Result<Value, Refusal> + Send + 'static,
) -> Response {
    let done = tokio::task::spawn_blocking(move || -> Result<Value, Refusal> {
        let record = record_of(&db, &model_id)
            .map_err(|_| refuse(StatusCode::INTERNAL_SERVER_ERROR, "Could not read the model file records."))?
            .ok_or_else(|| refuse(StatusCode::NOT_FOUND, UNKNOWN_MODEL))?;
        then(&db, &record)
    })
    .await;
    match done {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err((code, why))) => json_error(code, &why),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, NOT_STORED),
    }
}

fn not_stored(e: anyhow::Error) -> Refusal {
    if e.to_string() == UNUSABLE {
        return refuse(StatusCode::CONFLICT, UNUSABLE);
    }
    refuse(StatusCode::INTERNAL_SERVER_ERROR, NOT_STORED)
}

pub(super) async fn get_handler(_: OwnerOnly, State(state): State<AppState>, UrlPath(model): UrlPath<String>) -> Response {
    with_record(state.db.clone(), model, |db, record| view(db, record).map_err(not_stored)).await
}

pub(super) async fn put_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    UrlPath(model): UrlPath<String>,
    body: Result<Json<Save>, JsonRejection>,
) -> Response {
    let Ok(Json(Save { sha256, settings: mut saved, vision: wanted })) = body else {
        return json_error(StatusCode::BAD_REQUEST, UNREADABLE);
    };
    // "Use B" sends what B ran with; the saved vision choice is not changed by it.
    saved.vision_sha256 = None;
    if let Err(why) = saved.check() {
        return json_error(StatusCode::BAD_REQUEST, &why);
    }
    let actor = p.label();
    with_record(state.db.clone(), model, move |db, record| {
        if model_integrity::is_blocking(&record.status) {
            return Err(super::blocked(&record.status, &record.detail));
        }
        if record.sha256 != sha256 {
            return Err(refuse(StatusCode::CONFLICT, FILE_CHANGED));
        }
        // A new choice is a file that can be used now. The one already saved
        // may be sent again, so the rest can still be saved when it is gone.
        if let Some(Some(file)) = &wanted {
            if saved_vision(db, &record.sha256).map_err(not_stored)?.as_ref() != Some(file) {
                let records = db.list_model_files().map_err(not_stored)?;
                vision::pick(&records, Path::new(&record.path), file)?;
            }
        }
        let wanted = wanted.as_ref().map(Option::as_deref);
        store(db, &record.sha256, &saved, wanted).map_err(not_stored)?;
        audit(db, &actor, "save_settings", None, "ok", "");
        view(db, record).map_err(not_stored)
    })
    .await
}

pub(super) async fn delete_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    UrlPath(model): UrlPath<String>,
    body: Result<Json<Removal>, JsonRejection>,
) -> Response {
    let sha256 = match body {
        Ok(Json(removal)) => removal.sha256,
        // No body at all.
        Err(JsonRejection::MissingJsonContentType(_)) => None,
        Err(_) => return json_error(StatusCode::BAD_REQUEST, UNREADABLE),
    };
    let actor = p.label();
    with_record(state.db.clone(), model, move |db, record| {
        // A row that cannot be used is removed without the hash: it was never
        // shown, so there is nothing the caller could have seen of it.
        let unusable = load(db, &record.sha256).is_err_and(|e| e.to_string() == UNUSABLE);
        if !unusable && sha256.as_deref() != Some(record.sha256.as_str()) {
            return Err(refuse(StatusCode::CONFLICT, FILE_CHANGED));
        }
        remove(db, &record.sha256).map_err(not_stored)?;
        audit(db, &actor, "remove_settings", None, "ok", "");
        view(db, record).map_err(not_stored)
    })
    .await
}
