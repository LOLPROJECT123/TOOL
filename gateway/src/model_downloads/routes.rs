//! Owner-only routes. Agent, helper and phone tokens are refused by their
//! route allowlists and, again, by `OwnerOnly`.

use super::fetch::{self, blocked, held_words, Active, Engine, Serving, Slot, Stop};
use super::hub::{self, Listed};
use super::names::{self, part_of, plain_len, IN_USE};
use super::store::{self, Row};
use super::transfer::{self, CHANGED_AFTER, NOT_PREPARED, NOT_RECORDED, NO_SPACE, PREPARING};
use super::{MAX_FILE, SEARCH_NOTE};
use crate::api::AppState;
use crate::model_picker::choose::Badge;
use crate::model_picker::gather::{self, Engines, Hardware};
use crate::principal::OwnerOnly;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const MAX_SEARCH: usize = 100;
const BAD_REPO: &str = "Give the model as owner/name.";
const BUSY: &str = "Another download is running. TOOL does one at a time.";
const RUNNING: &str = "This download is running. Cancel it first.";
const THERE: &str = "That file is already there.";
/// Stored when the file under the name is not the one of the row.
pub const OTHER_FILE: &str = "Another file has this name.";
const FINISHED: &str = "This download is finished.";
const EMPTY: &str = "An empty file with this name is in the models folder, probably left when TOOL was stopped. \
                     Delete that file, then try again.";
const KEEP: &str = "A file with this name and size is there. Resume, so that TOOL can check it and record where it came from.";

pub fn routes() -> Router<AppState> {
    routes_with(Engine::default())
}

pub fn routes_with(engine: Engine) -> Router<AppState> {
    Router::new()
        .route("/model-downloads", get(list).post(start))
        .route("/model-downloads/search", post(search))
        .route("/model-downloads/files", post(files))
        .route("/model-downloads/{id}", delete(remove))
        .route("/model-downloads/{id}/file", delete(delete_file))
        .route("/model-downloads/{id}/cancel", post(cancel))
        .route("/model-downloads/{id}/resume", post(resume))
        .layer(Extension(engine))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Repo {
    repo: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    repo: String,
    revision: String,
    file: String,
    license_seen: String,
    accepted: bool,
}

fn fail(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn stopped(stop: Stop) -> Response {
    match stop {
        Stop::Blocked(cause) => fail(StatusCode::FORBIDDEN, &held_words(cause)),
        Stop::Cancelled => fail(StatusCode::CONFLICT, "Cancelled."),
        Stop::Pause(why) if why == NO_SPACE => fail(StatusCode::INSUFFICIENT_STORAGE, why),
        Stop::Pause(why) | Stop::Fail(why) | Stop::Discard(why) => fail(StatusCode::BAD_GATEWAY, why),
    }
}

fn unreadable(e: anyhow::Error) -> Response {
    tracing::warn!(error = %e, "model downloads: could not read or write the records");
    fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not read the download records.")
}

fn answer(row: anyhow::Result<Option<Row>>) -> Response {
    match row {
        Ok(Some(row)) => Json(row).into_response(),
        Ok(None) => fail(StatusCode::NOT_FOUND, "No such download."),
        Err(e) => unreadable(e),
    }
}

async fn search(
    _: OwnerOnly,
    State(state): State<AppState>,
    Extension(engine): Extension<Engine>,
    Json(body): Json<Search>,
) -> Response {
    let text = body.text.trim();
    if text.is_empty() || text.chars().count() > MAX_SEARCH || text.chars().any(char::is_control) {
        return fail(StatusCode::BAD_REQUEST, "Type a few words to search for, at most 100 characters.");
    }
    match engine.search(&state, text).await {
        Ok(results) => Json(json!({ "note": SEARCH_NOTE, "results": results })).into_response(),
        Err(stop) => stopped(stop),
    }
}

/// Why this listed file is not downloaded, or `None`.
fn listed_refusal(f: &Listed, closed: bool) -> Option<&'static str> {
    if closed {
        Some("This model is gated or private. TOOL cannot download it yet.")
    } else if let Some(why) = names::file_refusal(&f.file) {
        Some(why)
    } else if f.sha256.is_none() {
        Some("Hugging Face lists no SHA-256 for this file, so TOOL cannot check it.")
    } else if !f.size.is_some_and(|n| n > 0 && n <= MAX_FILE) {
        Some("The file has no usable size, or is larger than 200 GB.")
    } else {
        None
    }
}

// ---- will it fit -------------------------------------------------------------

const NOT_SCANNED: &str = "There is no hardware scan now, so TOOL cannot say. Press Rescan, then Show files again.";
const NO_MEMORY_READING: &str = "How much memory is free could not be read.";
const PARTS_UNKNOWN: &str = "TOOL could not tell the size of all the parts of this model from the list.";
const VISION_FILE: &str = "This is a vision file, an addition to a model. It has no estimate of its own.";

/// `name-00002-of-00003.gguf`: the name, then the part and the number of parts,
/// or no numbers where one is too long to read.
fn split_part(file: &str) -> Option<(String, Option<(usize, usize)>)> {
    let lower = file.to_ascii_lowercase();
    let (left, total) = lower.strip_suffix(".gguf")?.rsplit_once("-of-")?;
    let (name, part) = left.rsplit_once('-')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (digits(part) && digits(total)).then(|| (name.to_string(), part.parse().ok().zip(total.parse().ok())))
}

fn known_size(f: &Listed) -> Option<u64> {
    f.size.filter(|n| *n > 0)
}

/// The bytes of each split model in the list, by name and number of parts.
/// None: a part is missing, listed twice or without a size.
type SplitSizes = BTreeMap<(String, usize), Option<u64>>;

fn split_sizes(listed: &[&Listed]) -> SplitSizes {
    let mut models: BTreeMap<(String, usize), BTreeMap<usize, Option<u64>>> = BTreeMap::new();
    let mut twice = BTreeSet::new();
    for f in listed {
        let Some((name, Some((part, total)))) = split_part(&f.file) else { continue };
        let key = (name, total);
        if models.entry(key.clone()).or_default().insert(part, known_size(f)).is_some() {
            twice.insert(key);
        }
    }
    models
        .into_iter()
        .map(|(key, parts)| {
            let total = key.1;
            let all = !twice.contains(&key) && parts.len() == total && parts.keys().all(|p| (1..=total).contains(p));
            let bytes = parts.values().try_fold(0u64, |sum, size| sum.checked_add((*size)?));
            (key, bytes.filter(|_| all))
        })
        .collect()
}

/// The bytes of the whole model `file` belongs to, and in how many files it is
/// (0: not readable from its name).
fn whole(split: &SplitSizes, file: &Listed) -> (Option<u64>, usize) {
    match split_part(&file.file) {
        None => (known_size(file), 1),
        Some((name, Some((_, total)))) => (split.get(&(name, total)).copied().flatten(), total),
        Some((_, None)) => (None, 0),
    }
}

/// The free memory now, beside the cards of the last scan, as the model picker
/// reads them.
fn scanned_hardware(state: &AppState) -> Result<Hardware, &'static str> {
    let report = state.discovery.read().unwrap_or_else(|e| e.into_inner()).clone().ok_or(NOT_SCANNED)?;
    Ok(gather::hardware(&report, (Engines::default().free_ram_gb)()))
}

/// The model picker's estimate for a model that is not downloaded. The listing
/// says nothing about its context memory, so none is counted. It refuses
/// nothing.
fn fit_of(file: &str, hw: Result<&Hardware, &str>, (bytes, parts): (Option<u64>, usize)) -> Value {
    let unknown = |why: &str| json!({ "badge": Badge::Unknown, "reason": why, "memory": null, "short_gb": null, "parts": parts });
    // The picker knows a vision file by this in its name.
    if file.to_ascii_lowercase().contains("mmproj") {
        return json!({ "badge": "addition", "reason": VISION_FILE, "memory": null, "short_gb": null, "parts": parts });
    }
    let hw = match hw {
        Ok(hw) if hw.free_ram_gb > 0.0 => hw,
        Ok(_) => return unknown(NO_MEMORY_READING),
        Err(why) => return unknown(why),
    };
    if bytes.is_none() && parts != 1 {
        return unknown(PARTS_UNKNOWN);
    }
    let weights = bytes.map(|n| (n as f64 / GIB * 100.0).round() / 100.0);
    let fit = gather::fit(hw, weights, Some(0.0), 0.0, 0, false);
    let memory = if hw.unified {
        "shared"
    } else if !hw.gpu_reading_reliable {
        "unsure"
    } else if hw.cards == 0 {
        "main"
    } else {
        "card"
    };
    // It fits the memory free now, but not beside what the system keeps free.
    let short = fit.sum.and_then(|s| s.left_gb).filter(|left| *left < 0.0 && matches!(fit.badge, Badge::Fits | Badge::PartlyOnGpu));
    json!({ "badge": fit.badge, "reason": fit.reason, "memory": memory, "short_gb": short.map(|left| -left), "parts": parts })
}

async fn files(
    _: OwnerOnly,
    State(state): State<AppState>,
    Extension(engine): Extension<Engine>,
    Json(body): Json<Repo>,
) -> Response {
    let Some((owner, repo)) = names::repo(&body.repo) else {
        return fail(StatusCode::BAD_REQUEST, BAD_REPO);
    };
    let info = match engine.info(&state, owner, repo, None).await {
        Ok(i) => i,
        Err(stop) => return stopped(stop),
    };
    let (listed, more) = match engine.tree(&state, owner, repo, &info.sha).await {
        Ok(t) => t,
        Err(stop) => return stopped(stop),
    };
    let gguf: Vec<&Listed> = listed.iter().filter(|f| f.file.to_ascii_lowercase().ends_with(".gguf")).collect();
    let hw = scanned_hardware(&state);
    let split = split_sizes(&gguf);
    let files: Vec<_> = gguf
        .iter()
        .map(|f| {
            json!({
                "file": names::plain(&f.file, 200),
                "size": f.size,
                "sha256": f.sha256,
                "refused": listed_refusal(f, info.closed),
                "fit": fit_of(&f.file, hw.as_ref().map_err(|why| *why), whole(&split, f)),
            })
        })
        .collect();
    Json(json!({
        "repo": body.repo,
        "revision": info.sha,
        "url": hub::page(&body.repo, &info.sha),
        "license": info.license,
        "gated_or_private": info.closed,
        "files": files,
        "list_cut_off": more,
    }))
    .into_response()
}

/// Clears the slot when the transfer, or the attempt to start it, is over.
struct Claim {
    slot: Slot,
    cancel: Arc<AtomicBool>,
    done: tokio::sync::watch::Sender<bool>,
    /// The hold on the download against a second TOOL.
    lock: Option<names::Hold>,
}

impl Claim {
    /// `None`: something else is running.
    fn take(engine: &Engine, id: &str) -> Option<Claim> {
        let mut slot = engine.slot.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (done, seen) = tokio::sync::watch::channel(false);
        *slot = Some(Active { id: id.to_string(), cancel: cancel.clone(), done: seen });
        Some(Claim { slot: engine.slot.clone(), cancel, done, lock: None })
    }

    fn spawn(self, engine: Engine, state: AppState, row: Row) {
        tokio::spawn(async move {
            let named = transfer::run(engine.clone(), state.clone(), row, self.cancel.clone()).await;
            // The slot is free while the SHA-256 is recorded.
            drop(self);
            if let Some(named) = named {
                named.record(engine, state);
            }
        });
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // Also when TOOL quits: a long hash stops instead of holding it up.
        self.cancel.store(true, Ordering::SeqCst);
        self.lock = None;
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = self.done.send(true);
    }
}

/// Rows left "running" by an earlier run of TOOL become paused.
fn settle(state: &AppState, engine: &Engine) -> anyhow::Result<()> {
    // Held over the write, so that no transfer begins in between.
    let slot = engine.slot.lock().unwrap_or_else(|e| e.into_inner());
    let active = slot.as_ref().map(|a| a.id.as_str());
    store::pause_orphans(&state.db, |row| {
        active == Some(row.id.as_str()) || names::locked_elsewhere(std::path::Path::new(&row.final_path))
    })?;
    let recording = engine.recording.lock().unwrap_or_else(|e| e.into_inner());
    store::end_preparing(&state.db, &recording, PREPARING, NOT_PREPARED)
}

/// What the list shows: a row still running that is not ours is another TOOL's.
fn shown(state: &AppState, engine: &Engine) -> anyhow::Result<Vec<Row>> {
    // The slot first, and held over the reading: no transfer begins or ends
    // its hold in between.
    let slot = engine.slot.lock().unwrap_or_else(|e| e.into_inner());
    let mut rows = store::list(&state.db)?;
    let active = slot.as_ref().map(|a| a.id.as_str());
    for row in rows.iter_mut().filter(|r| r.running() && active != Some(r.id.as_str())) {
        row.reason = IN_USE.into();
    }
    Ok(rows)
}

async fn list(_: OwnerOnly, State(state): State<AppState>, Extension(engine): Extension<Engine>) -> Response {
    match settle(&state, &engine).and_then(|()| shown(&state, &engine)) {
        // `held`: the words to show while nothing may be downloaded.
        Ok(rows) => Json(json!({ "downloads": rows, "held": blocked(&state).map(held_words) })).into_response(),
        Err(e) => unreadable(e),
    }
}

async fn start(
    _: OwnerOnly,
    State(state): State<AppState>,
    Extension(engine): Extension<Engine>,
    Json(body): Json<Start>,
) -> Response {
    let Some((owner, repo)) = names::repo(&body.repo) else {
        return fail(StatusCode::BAD_REQUEST, BAD_REPO);
    };
    let Some(revision) = hub::revision(&body.revision) else {
        return fail(StatusCode::BAD_REQUEST, "Give the exact revision: 40 or 64 characters.");
    };
    if let Some(why) = names::file_refusal(&body.file) {
        return fail(StatusCode::BAD_REQUEST, why);
    }
    if !body.accepted {
        return fail(StatusCode::BAD_REQUEST, "Accept the stated license first.");
    }
    if let Some(cause) = blocked(&state) {
        return fail(StatusCode::FORBIDDEN, &held_words(cause));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let Some(mut claim) = Claim::take(&engine, &id) else {
        return fail(StatusCode::CONFLICT, BUSY);
    };
    if let Err(e) = settle(&state, &engine) {
        return unreadable(e);
    }
    let dest = names::model_dir(&state.config.data_dir, owner, repo).join(&body.file);
    if names::locked_elsewhere(&dest) {
        return fail(StatusCode::CONFLICT, IN_USE);
    }
    if names::exists(&dest) {
        let why = if plain_len(&dest) == Ok(Some(0)) { EMPTY } else { THERE };
        return fail(StatusCode::CONFLICT, why);
    }
    let final_path = dest.to_string_lossy().to_string();
    // A failed download that left nothing behind does not stand in the way.
    let earlier = match store::unfinished_at(&state.db, &final_path) {
        Ok(Some(row)) if names::exists(&part_of(std::path::Path::new(&row.final_path))) => {
            return fail(StatusCode::CONFLICT, "There is an unfinished download of this file. Resume or remove it.");
        }
        Ok(row) => row,
        Err(e) => return unreadable(e),
    };
    if names::exists(&part_of(&dest)) {
        return fail(StatusCode::CONFLICT, "A partial file TOOL has no record of is in the way.");
    }

    // Size, SHA-256 and license come from the Hub now, never from the page.
    let info = match engine.info(&state, owner, repo, Some(&revision)).await {
        Ok(i) => i,
        Err(stop) => return stopped(stop),
    };
    if info.closed {
        return fail(StatusCode::CONFLICT, "This model is gated or private. TOOL cannot download it yet.");
    }
    if info.license != body.license_seen {
        let said = "The stated license is not the one you accepted. Read it and accept it again.";
        let url = hub::page(&body.repo, &revision);
        return (StatusCode::CONFLICT, Json(json!({ "error": said, "license": info.license, "url": url }))).into_response();
    }
    let (listed, _) = match engine.tree(&state, owner, repo, &revision).await {
        Ok(t) => t,
        Err(stop) => return stopped(stop),
    };
    let Some(found) = listed.into_iter().find(|f| f.file == body.file) else {
        return fail(StatusCode::NOT_FOUND, "That file is not in this revision.");
    };
    if let Some(why) = listed_refusal(&found, info.closed) {
        return fail(StatusCode::CONFLICT, why);
    }
    let (size, sha256) = (found.size.unwrap_or(0), found.sha256.unwrap_or_default());

    let dir = match names::make_model_dir(&state.config.data_dir, owner, repo) {
        Ok(d) => d,
        Err(why) => return fail(StatusCode::CONFLICT, why),
    };
    if let Err(stop) = transfer::room(&engine, &dir, size).await {
        return stopped(stop);
    }
    claim.lock = match names::lock(&dir.join(&body.file)) {
        Ok(file) => Some(file),
        Err(why) => return fail(StatusCode::CONFLICT, why),
    };
    let at = store::now();
    let row = Row {
        id: id.clone(),
        repo: body.repo.clone(),
        revision,
        file: body.file.clone(),
        size: size as i64,
        sha256,
        license: info.license,
        license_accepted_at: at.clone(),
        state: store::DOWNLOADING.into(),
        bytes_done: 0,
        final_path,
        reason: String::new(),
        created_at: at.clone(),
        updated_at: at,
    };
    let written = earlier
        .map_or(Ok(()), |old| store::remove(&state.db, &old.id))
        .and_then(|()| store::insert(&state.db, &row));
    if let Err(e) = written {
        return unreadable(e);
    }
    claim.spawn(engine, state, row.clone());
    Json(row).into_response()
}

async fn resume(
    _: OwnerOnly,
    State(state): State<AppState>,
    Extension(engine): Extension<Engine>,
    Path(id): Path<String>,
) -> Response {
    let Some(mut claim) = Claim::take(&engine, &id) else {
        return fail(StatusCode::CONFLICT, BUSY);
    };
    let row = match settle(&state, &engine).and_then(|()| store::get(&state.db, &id)) {
        Ok(Some(row)) => row,
        other => return answer(other),
    };
    // A finished row whose SHA-256 was never recorded can be resumed, to check
    // the file and record it.
    let done = row.state == store::DONE;
    if done && row.reason != NOT_PREPARED && row.reason != NOT_RECORDED {
        return fail(StatusCode::CONFLICT, FINISHED);
    }
    let Some((owner, repo)) = names::repo(&row.repo).filter(|_| names::file_refusal(&row.file).is_none()) else {
        return fail(StatusCode::CONFLICT, "The stored file path is not usable.");
    };
    let dest = match names::make_model_dir(&state.config.data_dir, owner, repo) {
        Ok(dir) => dir.join(&row.file),
        Err(why) => return fail(StatusCode::CONFLICT, why),
    };
    if dest != std::path::Path::new(&row.final_path) {
        return fail(StatusCode::CONFLICT, "The stored file path is not usable.");
    }
    claim.lock = match names::lock(&dest) {
        Ok(file) => Some(file),
        Err(why) => return fail(StatusCode::CONFLICT, why),
    };
    if done || names::exists(&dest) {
        // TOOL may have been stopped after it named the file. It is taken
        // for this download only if it passes the same check. Nothing here
        // removes it, and a finished download is never fetched again.
        let size = row.size as u64;
        let found = match plain_len(&dest) {
            Ok(Some(n)) if n == size => transfer::check(&dest, size, &row.sha256, &claim.cancel).await,
            Ok(Some(0)) if !done => return fail(StatusCode::CONFLICT, EMPTY),
            Ok(None) if done => {
                names::drop_lock(&dest);
                return fail(StatusCode::CONFLICT, "This download is finished, but its file is not there any more.");
            }
            _ if done => Err(Stop::Discard(CHANGED_AFTER)),
            _ => return fail(StatusCode::CONFLICT, THERE),
        };
        match found {
            Ok(()) => {}
            Err(Stop::Discard(_)) => {
                // Kept, so that the row says it and can be removed if unfinished.
                let (end, reason, said) = if done {
                    (store::DONE, CHANGED_AFTER, CHANGED_AFTER)
                } else {
                    (store::FAILED, OTHER_FILE, THERE)
                };
                names::drop_lock(&dest);
                if let Err(e) = store::set_state(&state.db, &id, end, reason) {
                    return unreadable(e);
                }
                return fail(StatusCode::CONFLICT, said);
            }
            Err(stop) => {
                return match stop {
                    Stop::Pause(why) => fail(StatusCode::CONFLICT, why),
                    other => stopped(other),
                }
            }
        }
        let named = transfer::named(&engine, &state, &row);
        let now = store::get(&state.db, &id);
        drop(claim);
        named.record(engine, state);
        return answer(now);
    }
    if let Some(cause) = blocked(&state) {
        return fail(StatusCode::FORBIDDEN, &held_words(cause));
    }
    if let Err(e) = store::set_state(&state.db, &id, store::DOWNLOADING, "") {
        return unreadable(e);
    }
    let now = store::get(&state.db, &id);
    claim.spawn(engine, state, row);
    answer(now)
}
async fn cancel(
    _: OwnerOnly,
    State(state): State<AppState>,
    Extension(engine): Extension<Engine>,
    Path(id): Path<String>,
) -> Response {
    let running = {
        let slot = engine.slot.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().filter(|a| a.id == id).map(|a| {
            a.cancel.store(true, Ordering::SeqCst);
            a.done.clone()
        })
    };
    let Some(mut done) = running else {
        return match store::get(&state.db, &id) {
            Ok(Some(_)) => fail(StatusCode::CONFLICT, "This download is not running."),
            other => answer(other),
        };
    };
    // Answered once nothing of it runs any more.
    if tokio::time::timeout(Duration::from_secs(5), done.wait_for(|d| *d)).await.is_err() {
        return (StatusCode::ACCEPTED, Json(json!({ "status": "Cancelling." }))).into_response();
    }
    answer(store::get(&state.db, &id))
}

/// Forget an unfinished download and remove its `.part` file. A finished
/// model is never removed here.
async fn remove(
    _: OwnerOnly,
    State(state): State<AppState>,
    Extension(engine): Extension<Engine>,
    Path(id): Path<String>,
) -> Response {
    // Holding the slot keeps a resume from starting meanwhile.
    let Some(_claim) = Claim::take(&engine, &id) else {
        let running = engine.slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|a| a.id == id);
        return fail(StatusCode::CONFLICT, if running { RUNNING } else { BUSY });
    };
    let row = match settle(&state, &engine).and_then(|()| store::get(&state.db, &id)) {
        Ok(Some(row)) => row,
        other => return answer(other),
    };
    if row.state == store::DONE {
        return fail(StatusCode::CONFLICT, "This download is finished. TOOL does not remove models here.");
    }
    // Worked out again from the names, so a link on the way is noticed.
    let Some((owner, repo)) = names::repo(&row.repo).filter(|_| names::file_refusal(&row.file).is_none()) else {
        return fail(StatusCode::CONFLICT, "The stored file path is not usable.");
    };
    let dest = names::model_dir(&state.config.data_dir, owner, repo).join(&row.file);
    // The row is what says where that file came from and under which license.
    // Not so once a check has said that the file there is another one.
    if row.reason != OTHER_FILE && plain_len(&dest) == Ok(Some(row.size as u64)) {
        return fail(StatusCode::CONFLICT, KEEP);
    }
    if names::locked_elsewhere(&dest) {
        return fail(StatusCode::CONFLICT, IN_USE);
    }
    let part = part_of(&dest);
    if names::exists(&part) {
        let removed = names::make_model_dir(&state.config.data_dir, owner, repo).and_then(|_| {
            let _held = names::lock(&dest)?;
            std::fs::remove_file(&part).map_err(|_| "TOOL could not remove the partial file.")
        });
        if let Err(why) = removed {
            return fail(StatusCode::CONFLICT, why);
        }
        names::drop_lock(&dest);
    }
    match store::remove(&state.db, &id) {
        Ok(()) => Json(json!({ "removed": id })).into_response(),
        Err(e) => unreadable(e),
    }
}

// ---- deleting a finished model ----------------------------------------------

const NOT_FINISHED: &str = "This download is not finished, so there is no model to delete.";
const CHECKING_STILL: &str = "TOOL is still checking this file. Try again when that is over.";
const ONE_PART: &str = "This is one part of a model split over several files. TOOL cannot delete all parts together, so it deletes none.";
const NOT_AT_RECORD: &str = "The file is not where TOOL's record says, so TOOL deleted nothing.";
const SERVING: &str = "TOOL's llama.cpp server is running this model, or TOOL cannot tell which model it runs. Stop the server, then delete the file.";
const KEPT: &str = "The system did not let TOOL delete the file. Another program may be using it. Nothing was changed.";
const BUSY_DELETE: &str = "Another download is running. Delete the file when it is over.";
const NOT_LISTED: &str = "The file was deleted, but TOOL could not update its list of downloads.";
const GONE_LISTED: &str = "The file is already gone, but TOOL could not update its list of downloads.";

/// Every finished record of one place, when its file is not there any more.
fn forget(state: &AppState, final_path: &str) -> anyhow::Result<()> {
    store::list(&state.db)?
        .iter()
        .filter(|r| r.state == store::DONE && r.final_path == final_path)
        .try_for_each(|r| store::remove(&state.db, &r.id))
}

fn audit_delete(state: &AppState, what: serde_json::Value) {
    if let Err(e) = state.db.record_audit("model_downloads", "owner", "model_downloads", &what.to_string(), "n/a", None, Some("owner"), "ok", "") {
        tracing::warn!(error = %e, "could not write the audit row for a deleted model");
    }
}

/// Whether the server holds `file`. What cannot be told counts as holding it.
fn server_holds(state: &AppState, engine: &Engine, file: &std::path::Path) -> bool {
    let id = match fetch::serving(engine) {
        Serving::Nothing => return false,
        Serving::Model(None) => return true,
        Serving::Model(Some(id)) => id,
    };
    let Ok(records) = state.db.list_model_files() else { return true };
    let Some(record) = records.into_iter().find(|r| crate::engine_host::model_id_of(&r.path) == id) else { return true };
    match (std::fs::canonicalize(&record.path), std::fs::canonicalize(file)) {
        (Ok(held), Ok(asked)) => held == asked,
        _ => true,
    }
}

/// Delete the file of a finished download. The place comes from the record,
/// never from the request. No folder is removed, and nobody is asked anything
/// over the network.
async fn delete_file(
    _: OwnerOnly,
    State(state): State<AppState>,
    Extension(engine): Extension<Engine>,
    Path(id): Path<String>,
) -> Response {
    // Holding the slot keeps a start or a resume from coming in between.
    let Some(_claim) = Claim::take(&engine, &id) else {
        return fail(StatusCode::CONFLICT, BUSY_DELETE);
    };
    let row = match settle(&state, &engine).and_then(|()| store::get(&state.db, &id)) {
        Ok(Some(row)) => row,
        other => return answer(other),
    };
    if row.state != store::DONE {
        return fail(StatusCode::CONFLICT, NOT_FINISHED);
    }
    // A newer record of the same place may be the one still being checked.
    let same_place = match store::list(&state.db) {
        Ok(rows) => rows.into_iter().filter(|r| r.final_path == row.final_path).map(|r| r.id).collect::<Vec<_>>(),
        Err(e) => return unreadable(e),
    };
    let checking = {
        let recording = engine.recording.lock().unwrap_or_else(|e| e.into_inner());
        same_place.iter().any(|id| recording.contains(id))
    };
    if checking {
        return fail(StatusCode::CONFLICT, CHECKING_STILL);
    }
    if !names::one_file(&row.file) {
        return fail(StatusCode::CONFLICT, ONE_PART);
    }
    let path = std::path::PathBuf::from(&row.final_path);
    // Worked out again from the names: the only place this download goes.
    let at_record = names::repo(&row.repo)
        .filter(|_| names::file_refusal(&row.file).is_none())
        .is_some_and(|(owner, repo)| names::model_dir(&state.config.data_dir, owner, repo).join(&row.file) == path);
    // Nothing to delete: only the records go, so that the row does not stay.
    if at_record && names::gone(&state.config.data_dir, &path) {
        if names::locked_elsewhere(&path) {
            return fail(StatusCode::CONFLICT, IN_USE);
        }
        if let Err(e) = forget(&state, &row.final_path) {
            tracing::warn!(error = %e, "model downloads: could not forget a file that is gone");
            return fail(StatusCode::INTERNAL_SERVER_ERROR, GONE_LISTED);
        }
        audit_delete(&state, json!({ "action": "forget", "file": format!("{}/{}", row.repo, row.file), "why": "already gone" }));
        return Json(json!({ "deleted": id, "file": row.file, "freed": 0, "gone": true })).into_response();
    }
    // Asked right before the file is looked at.
    if server_holds(&state, &engine, &path) {
        return fail(StatusCode::CONFLICT, SERVING);
    }
    let size = u64::try_from(row.size).unwrap_or(0);
    if let Err(why) = names::deletable(&state.config.data_dir, &path, size) {
        return fail(StatusCode::CONFLICT, why);
    }
    if !at_record {
        return fail(StatusCode::CONFLICT, NOT_AT_RECORD);
    }
    if names::locked_elsewhere(&path) {
        return fail(StatusCode::CONFLICT, IN_USE);
    }
    if std::fs::remove_file(&path).is_err() {
        return fail(StatusCode::CONFLICT, KEPT);
    }
    audit_delete(&state, json!({ "action": "delete", "file": format!("{}/{}", row.repo, row.file), "bytes": size }));
    // Every finished record of this place is of the file that is gone now.
    if let Err(e) = forget(&state, &row.final_path) {
        tracing::warn!(error = %e, "model downloads: could not forget a deleted file");
        return fail(StatusCode::INTERNAL_SERVER_ERROR, NOT_LISTED);
    }
    Json(json!({ "deleted": id, "file": row.file, "freed": size })).into_response()
}

#[cfg(test)]
#[path = "fit_tests.rs"]
mod fit_tests;

#[cfg(test)]
mod claim_tests {
    use super::*;

    /// What a quit, or a request that is dropped, leaves behind.
    #[test]
    fn letting_go_of_the_slot_cancels_what_ran_in_it() {
        let engine = Engine::default();
        let claim = Claim::take(&engine, "one").unwrap();
        let cancel = claim.cancel.clone();
        assert!(Claim::take(&engine, "two").is_none() && !cancel.load(Ordering::SeqCst));
        drop(claim);
        assert!(cancel.load(Ordering::SeqCst) && Claim::take(&engine, "two").is_some());
    }
}
