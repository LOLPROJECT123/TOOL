//! LoRA adapter manifest (#41): the owner registers an adapter file the
//! gateway has already seen (one in its model file records) with its base
//! model, rank, serving settings and license chain. The gateway checks and pins it, and refuses chats that name it when
//! it is blocked or its files have changed.
//!
//! The gateway does not load models. Nothing here downloads, converts, trains
//! or starts anything, so it cannot prove which adapter an engine is using.
//!
//! * `manifest.rs`: the owner's statement and its bounds.
//! * `store.rs`: SQLite rows, immutable except for removal.
//!
//! Every route is owner only.

pub mod license_policy;
#[cfg(test)]
mod license_policy_tests;
pub mod manifest;
pub mod store;
#[cfg(test)]
mod tests;

use crate::api::AppState;
use crate::db::model_files::ModelFileRecord;
use crate::db::Database;
use crate::model_integrity::scanner::{read_gguf_string, read_u32_le, read_u64_le, skip_gguf_value, GgufReader};
use crate::principal::{json_error, OwnerOnly, Principal};
use crate::skill_packs::scan::{detect_license, has_extra_text, license_accepted, Severity};
use crate::skill_packs::Refusal;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use manifest::{is_known_cloud_id, served_key, Base, Engine, Manifest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path as FsPath;
use store::{Row, Verified};

/// Nothing on TOOL evaluates adapters, so there is no score to show.
pub const EVAL_STATUS: &str = "Not evaluated on TOOL";

const MAX_KV: u64 = 4096;
const MAX_TENSORS: u64 = 65_536;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Finding {
    pub code: String,
    pub severity: Severity,
    pub message: String,
}

/// What the checks found when the adapter was registered.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Report {
    pub detected_rank: Option<u64>,
    pub architecture: Option<String>,
    pub findings: Vec<Finding>,
}

impl Report {
    pub fn blocked(&self) -> bool {
        self.findings.iter().any(|f| f.severity == Severity::Block)
    }
    fn block(&mut self, code: &str, message: impl Into<String>) {
        self.findings.push(Finding { code: code.into(), severity: Severity::Block, message: message.into() });
    }
    fn warn(&mut self, code: &str, message: impl Into<String>) {
        self.findings.push(Finding { code: code.into(), severity: Severity::Warn, message: message.into() });
    }
}

// ---------------------------------------------------------------------------
// GGUF metadata
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Meta {
    general_type: Option<String>,
    adapter_type: Option<String>,
    architecture: Option<String>,
    /// (name, dimensions), only when asked for.
    tensors: Vec<(String, Vec<u64>)>,
}

/// Read the metadata, and the tensor directory when `tensors` is set. Never
/// reads tensor data.
fn read_meta(path: &FsPath, tensors: bool) -> std::io::Result<Meta> {
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string());
    let text = |r: &mut GgufReader, max| read_gguf_string(r, max)?.ok_or_else(|| bad("a name or value is too long"));
    let mut r = GgufReader::open(path)?;
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    if &magic != b"GGUF" || !matches!(read_u32_le(&mut r)?, 2 | 3) {
        return Err(bad("not a GGUF version 2 or 3 file"));
    }
    let tensor_count = read_u64_le(&mut r)?;
    let kv_count = read_u64_le(&mut r)?;
    if tensor_count > MAX_TENSORS || kv_count > MAX_KV {
        return Err(bad("too many entries"));
    }
    let mut meta = Meta::default();
    for _ in 0..kv_count {
        let key = text(&mut r, 4096)?;
        let kind = read_u32_le(&mut r)?;
        let slot = match key.as_str() {
            "general.type" => Some(&mut meta.general_type),
            "adapter.type" => Some(&mut meta.adapter_type),
            "general.architecture" => Some(&mut meta.architecture),
            _ => None,
        };
        match slot {
            Some(slot) if kind == 8 => *slot = Some(text(&mut r, 256)?),
            _ => skip_gguf_value(&mut r, kind)?,
        }
    }
    if tensors {
        for _ in 0..tensor_count {
            let name = text(&mut r, 4096)?;
            let n = read_u32_le(&mut r)?;
            if n > 8 {
                return Err(bad("a tensor has too many dimensions"));
            }
            let dims = (0..n).map(|_| read_u64_le(&mut r)).collect::<std::io::Result<Vec<_>>>()?;
            read_u32_le(&mut r)?; // type
            read_u64_le(&mut r)?; // offset
            meta.tensors.push((name, dims));
        }
    }
    Ok(meta)
}

/// Pair `.lora_a` with `.lora_b` and compare the rank with the declared one.
///
/// Dimensions are stored innermost first. llama.cpp (`llama-adapter.cpp`)
/// requires `a.ne[1] == b.ne[0]`, which is the rank; for `token_embd.weight`
/// the converter transposes `lora_a`, so there the rank is `a.ne[0]`.
fn check_tensors(tensors: &[(String, Vec<u64>)], declared: u32, report: &mut Report) {
    let mut pairs: BTreeMap<&str, (Option<&[u64]>, Option<&[u64]>)> = BTreeMap::new();
    for (name, dims) in tensors {
        if let Some(base) = name.strip_suffix(".lora_a") {
            pairs.entry(base).or_default().0 = Some(dims.as_slice());
        } else if let Some(base) = name.strip_suffix(".lora_b") {
            pairs.entry(base).or_default().1 = Some(dims.as_slice());
        } else if !name.ends_with("_norm.weight") {
            report.block("unexpected_tensor", "The file holds a tensor that is not part of a LoRA pair.");
            return;
        }
    }
    let mut ranks = Vec::new();
    for (base, (a, b)) in &pairs {
        let (Some(a), Some(b)) = (a, b) else {
            report.block("unpaired_tensor", "A LoRA tensor has no partner (lora_a without lora_b, or the reverse).");
            return;
        };
        let at = usize::from(!base.ends_with("token_embd.weight"));
        match (a.get(at), b.first()) {
            (Some(ra), Some(rb)) if ra == rb && b.len() >= 2 && a.len() >= 2 => ranks.push(*ra),
            _ => {
                report.block("pair_mismatch", "The two tensors of a LoRA pair do not fit each other.");
                return;
            }
        }
    }
    let Some(&largest) = ranks.iter().max() else {
        report.block("no_pairs", "The file has no LoRA tensor pairs.");
        return;
    };
    report.detected_rank = Some(largest);
    if ranks.iter().any(|r| *r != largest) {
        report.warn("mixed_ranks", "The tensor pairs have different ranks. The largest is compared.");
    }
    if largest != u64::from(declared) {
        report.block("rank_mismatch", format!("The file's rank is {largest}, not the declared {declared}."));
    }
}

fn check_licenses(m: &Manifest, report: &mut Report) {
    for link in &m.license_chain {
        let name = &link.name;
        if !license_accepted(&link.spdx) {
            report.block("license_not_allowed", format!("{name}: the license id {:?} is not one that is accepted.", link.spdx));
            continue;
        }
        match detect_license(&link.text) {
            None => report.block(
                "license_unrecognised",
                format!("{name}: this license text is not recognised or limits use."),
            ),
            Some(id) if !id.eq_ignore_ascii_case(link.spdx.trim()) => report.block(
                "license_mismatch",
                format!("{name}: the text is {id}, not {}.", link.spdx.trim()),
            ),
            Some(id) if !license_accepted(id) => {
                report.block("license_not_allowed", format!("{name}: {id} is not accepted."))
            }
            Some(id) => {
                if has_extra_text(id, &link.text) {
                    report.warn("license_extra_text", format!("{name}: the license text has extra text. Read it."));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

struct Observed {
    sha256: String,
    meta: Option<Meta>,
}

const NOT_SEEN: &str = "TOOL has not seen this file. Put it in one of your model folders and rescan, then pick it from the list.";

/// The model file record whose path is exactly `requested`. A request's path
/// is only ever a key here: it never reaches the file system.
fn known_file(known: &[ModelFileRecord], requested: &str) -> Result<String, Refusal> {
    known
        .iter()
        .find(|r| r.path == requested)
        .map(|r| r.path.clone())
        .ok_or_else(|| Refusal::Bad(NOT_SEEN.into()))
}

/// Hash, scan and record a file, read its metadata, and check that the file
/// did not change in between. `path` comes from the model file records.
fn observe_file(db: &Database, what: &str, path: &str, tensors: bool, report: &mut Report) -> Result<Observed, Refusal> {
    let p = FsPath::new(path);
    if !p.is_file() {
        return Err(Refusal::Bad(format!("The {what} is no longer where TOOL saw it. Rescan, then pick it again.")));
    }
    let rec = crate::model_integrity::observe(db, p).map_err(|e| Refusal::Bad(format!("The {what} could not be checked: {e}")))?;
    // The record of a changed file keeps the old size and time, so the check
    // below would only ever say to try again.
    if rec.status == crate::model_integrity::STATUS_CHANGED {
        return Err(Refusal::Conflict("This file is different from the one TOOL recorded.".into()));
    }
    if crate::model_integrity::is_blocking(&rec.status) {
        report.block("integrity", format!("The {what} failed its integrity check ({}). {}", rec.status, rec.detail));
    }
    let meta = match read_meta(p, tensors) {
        Ok(m) => Some(m),
        Err(e) => {
            report.block("unreadable", format!("The {what} could not be read as GGUF: {e}."));
            None
        }
    };
    if !matches!(file_facts(p), Some((size, mtime)) if size == rec.size && mtime == rec.mtime_unix) {
        return Err(Refusal::Conflict(format!("The {what} changed while it was being checked. Try again.")));
    }
    Ok(Observed { sha256: rec.sha256, meta })
}

fn file_facts(path: &FsPath) -> Option<(i64, i64)> {
    let md = std::fs::metadata(path).ok()?;
    let mtime = md.modified().ok()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    Some((md.len() as i64, mtime))
}

fn register(db: &Database, request: &Manifest, actor: &str) -> Result<Registered, Refusal> {
    request.validate().map_err(Refusal::Bad)?;
    // Both paths are replaced by the records' own before anything is opened.
    let known = db.list_model_files()?;
    let adapter_path = known_file(&known, &request.adapter_path)?;
    let base_path = request.base.path.as_deref().map(|p| known_file(&known, p)).transpose()?;
    let m = &Manifest {
        manifest_version: request.manifest_version,
        name: request.name.clone(),
        adapter_path,
        expected_sha256: request.expected_sha256.clone(),
        base: Base { name: request.base.name.clone(), path: base_path },
        rank: request.rank,
        serving: request.serving.clone(),
        served_as: request.served_as.clone(),
        license_chain: request.license_chain.clone(),
        author_claims: request.author_claims.clone(),
    };
    let mut report = Report::default();
    let adapter = observe_file(db, "adapter file", &m.adapter_path, true, &mut report)?;
    if m.expected_sha256.as_ref().is_some_and(|h| !h.eq_ignore_ascii_case(&adapter.sha256)) {
        report.block("hash_mismatch", "The adapter file's SHA-256 is not the expected one.");
    }
    if let Some(meta) = &adapter.meta {
        if meta.general_type.as_deref() != Some("adapter") {
            report.block("not_adapter", "The file does not say it is an adapter (general.type).");
        }
        if meta.adapter_type.as_deref() != Some("lora") {
            report.block("not_lora", "The file does not say it is a LoRA adapter (adapter.type).");
        }
        if meta.architecture.is_none() {
            report.block("no_architecture", "The adapter does not name its model architecture.");
        }
        report.architecture = meta.architecture.clone();
        check_tensors(&meta.tensors, m.rank, &mut report);
    }
    let mut base_sha = None;
    match &m.base.path {
        None => report.warn("base_not_checked", "Base model not checked against a file."),
        Some(path) => {
            let base = observe_file(db, "base model file", path, false, &mut report)?;
            if let Some(meta) = &base.meta {
                if meta.architecture.is_none() || meta.architecture != report.architecture {
                    report.block("architecture_mismatch", "The base model's architecture is not the adapter's.");
                }
            }
            base_sha = Some(base.sha256);
        }
    }
    check_licenses(m, &mut report);
    if m.serving.engine == Engine::Ollama {
        report.warn("ollama_no_adapters", OLLAMA_NOTE);
    }
    let version_no = store::insert(
        db,
        store::NewRow { manifest: m, adapter_sha256: &adapter.sha256, base_sha256: base_sha.as_deref(), report: &report },
        actor,
    )?;
    Ok(Registered {
        name: m.name.clone(),
        version_no,
        manifest_sha256: m.sha256(),
        adapter_sha256: adapter.sha256,
        base_sha256: base_sha,
        blocked: report.blocked(),
    })
}

#[derive(Debug, Serialize)]
struct Registered {
    name: String,
    version_no: i64,
    manifest_sha256: String,
    adapter_sha256: String,
    base_sha256: Option<String>,
    blocked: bool,
}

// ---------------------------------------------------------------------------
// The chat gate
// ---------------------------------------------------------------------------

/// Why a chat must not use this adapter now, or `None`. Compares size and
/// modified time with the last full hash; it does not hash.
fn problem(db: &Database, row: &Row, v: &Verified) -> Option<String> {
    if v.report.blocked() {
        return Some("its checks found a problem that blocks it. Open it to see why, then register it again".into());
    }
    let mut files = vec![("adapter file", v.manifest.adapter_path.as_str(), row.adapter_sha256.as_str())];
    if let Some(path) = &v.manifest.base.path {
        files.push(("base model file", path, row.base_sha256.as_deref().unwrap_or("")));
    }
    for (what, path, sha) in files {
        let Ok(Some(rec)) = db.get_model_file(path) else {
            return Some(format!("the integrity record of its {what} could not be read"));
        };
        let Some((size, mtime)) = file_facts(FsPath::new(&rec.path)) else {
            return Some(format!("its {what} is missing. Put it back and press Re-check"));
        };
        // Before the size and time: the record of a changed file keeps the old
        // ones, and another Re-check would not help.
        if rec.status == crate::model_integrity::STATUS_CHANGED {
            return Some(format!(
                "its {what} is different from the one TOOL recorded. Put that file back and press Re-check, or choose Use the new file"
            ));
        }
        if size != rec.size || mtime != rec.mtime_unix {
            return Some(format!("its {what} changed since it was last hashed. Press Re-check"));
        }
        if crate::model_integrity::is_blocking(&rec.status) {
            return Some(format!("its {what} failed the integrity check ({})", rec.status));
        }
        if rec.sha256 != sha {
            return Some(format!(
                "its {what} is not the file that was registered. Register it again to use this file, or put the registered file back, press Re-check and choose Use the new file"
            ));
        }
    }
    None
}

/// Called by `model_integrity::gate_chat_request` for every chat path.
/// Refuses a model id that a registered adapter is served as, when the
/// adapter is blocked, changed or its record does not verify.
pub fn gate(db: &Database, session_id: &str, model_ids: &[&str]) -> Result<(), String> {
    let local = model_ids.iter().any(|id| !is_known_cloud_id(id));
    let rows = match store::live(db) {
        Ok(rows) => rows,
        Err(e) if local => {
            return Err(format!(
                "Refused: the LoRA adapter records could not be read ({}), so this model cannot be checked.",
                e.message()
            ))
        }
        Err(_) => return Ok(()),
    };
    let checked: Vec<(&Row, Option<Verified>)> = rows.iter().map(|r| (r, r.verify())).collect();
    for id in model_ids {
        let key = served_key(id);
        for (row, verified) in &checked {
            let reason = match verified {
                Some(v) if v.manifest.served_as.iter().any(|s| served_key(s) == key) => problem(db, row, v).map(|p| {
                    format!(
                        "Refused: the LoRA adapter '{}' cannot be used because {p}. Do this in LoRA adapters, or remove the adapter there.",
                        row.name
                    )
                }),
                // Which ids it serves cannot be trusted, so no local id passes.
                None if !is_known_cloud_id(id) => Some(format!(
                    "Refused: the stored record of LoRA adapter '{}' is damaged: it does not match its hashes. Open LoRA adapters and remove it.",
                    row.name
                )),
                _ => None,
            };
            if let Some(reason) = reason {
                let _ = db.record_audit(
                    session_id,
                    "gateway",
                    "lora_adapter",
                    &row.name,
                    "n/a",
                    None,
                    None,
                    "blocked_lora_adapter",
                    &reason,
                );
                return Err(reason);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Settings to copy (shown, never run)
// ---------------------------------------------------------------------------

const OLLAMA_NOTE: &str = "Ollama 0.40.20 and later refuse LoRA adapters (\"LoRA adapters are no longer supported\"), so there are no Modelfile lines to copy. Serve this adapter with llama.cpp.";

#[derive(Debug, Serialize, PartialEq)]
pub struct Settings {
    /// The program and its arguments, one per entry, unquoted for a shell.
    pub llama_cpp: Vec<String>,
    pub notes: Vec<String>,
}

/// llama.cpp reads `--lora` as a comma-separated (CSV) list.
fn csv_field(value: &str) -> String {
    if value.contains(',') {
        format!("\"{value}\"")
    } else {
        value.to_string()
    }
}

pub fn settings(m: &Manifest) -> Settings {
    if m.serving.engine == Engine::Ollama {
        return Settings { llama_cpp: Vec::new(), notes: vec![OLLAMA_NOTE.into()] };
    }
    let base = m.base.path.clone().unwrap_or_else(|| "<path to the base model .gguf>".into());
    let mut args = vec!["llama-server".to_string(), "-m".into(), base];
    let mut notes = vec!["Each line is one argument. Quote a line that has spaces when you type it in a shell.".to_string()];
    let scale = m.serving.scale;
    if scale == 1.0 {
        args.extend(["--lora".into(), csv_field(&m.adapter_path)]);
    } else if !m.adapter_path.contains(':') {
        args.extend(["--lora-scaled".into(), csv_field(&format!("{}:{scale}", m.adapter_path))]);
    } else {
        // --lora-scaled splits on ':', which a Windows drive letter holds.
        args.extend(["--lora-init-without-apply".into(), "--lora".into(), csv_field(&m.adapter_path)]);
        notes.push(format!(
            "This path has a colon, which --lora-scaled cannot take. After the server starts, set the scale with: POST /lora-adapters with the body [{{\"id\": 0, \"scale\": {scale}}}]"
        ));
    }
    args.extend(["--alias".into(), m.served_as.join(",")]);
    if let Some(c) = m.serving.context {
        args.extend(["-c".into(), c.to_string()]);
    }
    Settings { llama_cpp: args, notes }
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/lora-adapters", get(list_handler).post(register_handler))
        .route("/lora-adapters/{name}", get(detail_handler))
        .route("/lora-adapters/{name}/policy-check", get(policy_check_handler))
        .route("/lora-adapters/{name}/recheck", post(recheck_handler))
        .route("/lora-adapters/{name}/remove", post(remove_handler))
        .route("/lora-adapter-rows/{id}/remove", post(remove_row_handler))
}

/// One audit row: names, hashes and outcome only.
fn audit(state: &AppState, p: &Principal, action: &str, what: Value, error: Option<&str>) {
    let actor = p.label();
    let outcome = if error.is_some() { "refused" } else { "ok" };
    if let Err(e) = state.db.record_audit(
        "lora_adapters",
        &actor,
        action,
        &what.to_string(),
        "none",
        None,
        Some(&actor),
        outcome,
        error.unwrap_or(""),
    ) {
        tracing::warn!(error = %e, "could not write the adapter audit row");
    }
}

fn respond<T: Serialize>(r: Result<T, Refusal>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => {
            let status = match e {
                Refusal::Bad(_) => StatusCode::BAD_REQUEST,
                Refusal::NotFound(_) => StatusCode::NOT_FOUND,
                Refusal::Conflict(_) => StatusCode::CONFLICT,
                Refusal::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
            };
            json_error(status, e.message())
        }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, Refusal> + Send + 'static) -> Result<T, Refusal> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(Refusal::Internal(e.to_string())))
}

async fn register_handler(OwnerOnly(p): OwnerOnly, State(state): State<AppState>, Json(m): Json<Manifest>) -> Response {
    let (db, actor) = (state.db.clone(), p.label());
    // Only a well-formed name is echoed into the log.
    let name = manifest::is_name(&m.name).then(|| m.name.clone());
    let result = blocking(move || register(&db, &m, &actor)).await;
    let what = match &result {
        Ok(r) => json!(r),
        Err(_) => json!({ "name": name }),
    };
    audit(&state, &p, "lora_adapter.register", what, result.as_ref().err().map(Refusal::message));
    respond(result)
}

const DAMAGED: &str = "This record is damaged. Remove it to use local models again.";

fn summary(db: &Database, row: &Row) -> Value {
    let verified = row.verify();
    let mut out = json!({
        "row_id": row.id,
        "damaged": verified.is_none(),
        "name": row.name,
        "version_no": row.version_no,
        "manifest_sha256": row.manifest_sha256,
        "adapter_sha256": row.adapter_sha256,
        "base_sha256": row.base_sha256,
        "created_at": row.created_at,
        "created_by": row.created_by,
        "eval_status": EVAL_STATUS,
    });
    match verified {
        Some(v) => {
            out["blocked"] = json!(v.report.blocked());
            out["problem"] = json!(problem(db, row, &v));
            out["declared_rank"] = json!(v.manifest.rank);
            out["detected_rank"] = json!(v.report.detected_rank);
            out["served_as"] = json!(v.manifest.served_as);
        }
        None => {
            out["blocked"] = json!(true);
            out["problem"] = json!(DAMAGED);
        }
    }
    out
}

fn find(db: &Database, name: &str) -> Result<Row, Refusal> {
    store::live(db)?
        .into_iter()
        .find(|r| r.name == name)
        .ok_or_else(|| Refusal::NotFound("No adapter with this name.".into()))
}

fn detail(db: &Database, name: &str) -> Result<Value, Refusal> {
    let row = find(db, name)?;
    let mut out = summary(db, &row);
    if let Some(v) = row.verify() {
        out["settings"] = json!(settings(&v.manifest));
        out["manifest"] = json!(v.manifest);
        out["findings"] = json!(v.report.findings);
    }
    Ok(out)
}

async fn list_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    let db = state.db.clone();
    respond(
        blocking(move || {
            let adapters: Vec<Value> = store::live(&db)?.iter().map(|r| summary(&db, r)).collect();
            Ok(json!({ "adapters": adapters, "eval_status": EVAL_STATUS }))
        })
        .await,
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyCheckQuery {
    provider: String,
    model: String,
}

fn validate_target_param(value: &str, label: &str) -> Result<String, Refusal> {
    if value.chars().any(|c| c.is_control() || crate::skill_packs::scan::is_hidden_char(c)) {
        return Err(Refusal::Bad(format!(
            "Query parameter '{label}' contains disallowed control or hidden characters."
        )));
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(Refusal::Bad(format!("Query parameter '{label}' must not be blank.")));
    }
    if trimmed.len() > 128 {
        return Err(Refusal::Bad(format!(
            "Query parameter '{label}' must be at most 128 bytes."
        )));
    }
    Ok(trimmed.to_string())
}

fn policy_check(db: &Database, name: &str, provider: &str, model: &str) -> Result<Value, Refusal> {
    let row = find(db, name)?;
    let Some(v) = row.verify() else {
        return Err(Refusal::Conflict(DAMAGED.into()));
    };
    let inferred_vendor = license_policy::infer_vendor(provider, model);
    let verdict = license_policy::evaluate_manifest_for_target(&v.manifest, provider, model);
    Ok(json!({
        "name": row.name,
        "version_no": row.version_no,
        "target_provider": provider,
        "target_model": model,
        "inferred_vendor": inferred_vendor,
        "allowed": verdict.allowed,
        "findings": verdict.findings,
    }))
}

async fn policy_check_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Path(name): Path<String>,
    request: axum::extract::Request,
) -> Response {
    let query = match axum::extract::Query::<PolicyCheckQuery>::try_from_uri(request.uri()) {
        Ok(axum::extract::Query(q)) => q,
        Err(_) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "Query parameters must include only 'provider' and 'model'.",
            );
        }
    };
    let provider = match validate_target_param(&query.provider, "provider") {
        Ok(v) => v,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.message()),
    };
    let model = match validate_target_param(&query.model, "model") {
        Ok(v) => v,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.message()),
    };
    let db = state.db.clone();
    respond(blocking(move || policy_check(&db, &name, &provider, &model)).await)
}

async fn detail_handler(_o: OwnerOnly, State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let db = state.db.clone();
    respond(blocking(move || detail(&db, &name)).await)
}

/// Hash both files again, then report as `detail` does.
fn recheck(db: &Database, name: &str) -> Result<Value, Refusal> {
    let row = find(db, name)?;
    let Some(v) = row.verify() else {
        return Err(Refusal::Conflict(DAMAGED.into()));
    };
    for path in std::iter::once(&v.manifest.adapter_path).chain(&v.manifest.base.path) {
        if let Some(rec) = db.get_model_file(path)? {
            let p = FsPath::new(&rec.path);
            if p.is_file() {
                crate::model_integrity::observe(db, p)?;
            }
        }
    }
    detail(db, name)
}

async fn recheck_handler(OwnerOnly(p): OwnerOnly, State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let (db, n) = (state.db.clone(), name.clone());
    let result = blocking(move || recheck(&db, &n)).await;
    let what = match &result {
        Ok(v) => json!({ "name": name, "adapter_sha256": v["adapter_sha256"], "usable": v["problem"].is_null() }),
        Err(_) => json!({}),
    };
    audit(&state, &p, "lora_adapter.recheck", what, result.as_ref().err().map(Refusal::message));
    respond(result)
}

async fn remove_handler(OwnerOnly(p): OwnerOnly, State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let result = store::remove(&state.db, &name);
    let what = match &result {
        Ok(()) => json!({ "name": name }),
        Err(_) => json!({}),
    };
    audit(&state, &p, "lora_adapter.remove", what, result.as_ref().err().map(Refusal::message));
    respond(result.map(|()| json!({ "removed": name })))
}

async fn remove_row_handler(OwnerOnly(p): OwnerOnly, State(state): State<AppState>, Path(id): Path<i64>) -> Response {
    let result = store::remove_damaged(&state.db, id);
    let what = match &result {
        Ok(()) => json!({ "row_id": id }),
        Err(_) => json!({}),
    };
    audit(&state, &p, "lora_adapter.remove_damaged", what, result.as_ref().err().map(Refusal::message));
    respond(result.map(|()| json!({ "removed_row": id })))
}
