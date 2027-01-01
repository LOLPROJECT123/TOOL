//! The vision file ("mmproj") llama-server needs to take pictures (#118).
//!
//! Only a file TOOL has recorded in the model file's own folder is offered, and
//! it is used only when the owner picks it. It is named by its SHA-256, so a
//! choice never goes over to a file with other contents.

use super::{blocked_file, refuse, Refusal};
use crate::db::model_files::ModelFileRecord;
use crate::model_integrity;
use axum::http::StatusCode;
use serde::Serialize;
use std::path::Path;

/// What messages call it.
pub(super) const WHAT: &str = "The vision file";

const NOT_THERE: &str =
    "The picked vision file is not beside this model file any more, or has changed. Pick it again, or set it to Off.";

/// A vision file a model can be started with.
#[derive(Debug, Serialize)]
pub struct VisionOption {
    pub sha256: String,
    pub name: String,
    /// Bytes, as recorded.
    pub size: i64,
    pub status: String,
    pub usable: bool,
}

/// The vision file a start was given.
#[derive(Debug, Clone, Serialize)]
pub struct VisionRun {
    pub file: String,
    /// Bytes, as checked before the start.
    pub size: i64,
}

/// The model picker knows a vision file by this in its name, too.
fn named_like_one(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.contains("mmproj") && lower.ends_with(".gguf")
}

fn there(record: &ModelFileRecord) -> bool {
    std::fs::metadata(&record.path).is_ok_and(|m| m.is_file())
}

/// The recorded vision files in the model file's folder.
fn beside<'a>(records: &'a [ModelFileRecord], model: &'a Path) -> impl Iterator<Item = &'a ModelFileRecord> {
    let is_one = model.file_name().is_some_and(|n| named_like_one(&n.to_string_lossy()));
    records.iter().filter(move |r| {
        let path = Path::new(&r.path);
        !is_one && path != model && path.parent() == model.parent() && named_like_one(&r.file_name)
    })
}

/// What the page offers for this model file, once per contents.
pub(super) fn options(records: &[ModelFileRecord], model: &Path) -> Vec<VisionOption> {
    let mut found: Vec<VisionOption> = Vec::new();
    for r in beside(records, model).filter(|r| there(r)) {
        if found.iter().any(|f| f.sha256 == r.sha256) {
            continue;
        }
        found.push(VisionOption {
            sha256: r.sha256.clone(),
            name: r.file_name.clone(),
            size: r.size,
            status: r.status.clone(),
            usable: !model_integrity::is_blocking(&r.status),
        });
    }
    found
}

/// The file that was picked, if it is still beside the model, a regular file
/// and not blocked.
pub(super) fn pick<'a>(records: &'a [ModelFileRecord], model: &'a Path, sha256: &str) -> Result<&'a ModelFileRecord, Refusal> {
    let mut refusal = None;
    for r in beside(records, model).filter(|r| r.sha256 == sha256 && there(r)) {
        if !model_integrity::is_blocking(&r.status) {
            return Ok(r);
        }
        refusal = Some(blocked_file(WHAT, &r.status, &r.detail));
    }
    Err(refusal.unwrap_or_else(|| refuse(StatusCode::CONFLICT, NOT_THERE)))
}
