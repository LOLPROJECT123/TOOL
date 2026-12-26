//! One transfer: into `<file>.part`, then size, SHA-256 and the GGUF scan of
//! what is on disk, then the real name without overwriting.

use super::fetch::{hub_url, interrupted, watch, Engine, Stop, IDLE, TICK};
use super::names::{self, part_of, plain_len};
use super::store::{self, Row};
use crate::api::AppState;
use crate::db::Database;
use sha2::{Digest, Sha256};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

/// How often the progress is written down.
const PROGRESS_EVERY: Duration = Duration::from_millis(500);

pub const NO_SPACE: &str = "There is not enough free space. TOOL keeps a reserve on the disk.";
pub const NO_SPACE_FIGURE: &str = "TOOL could not read the free space on this disk.";
const CANNOT_WRITE: &str = "TOOL could not write the file.";
const TOO_MUCH: &str = "More arrived than Hugging Face announced, so TOOL removed the partial file.";
const SHORT: &str = "The connection ended before the whole file arrived.";
const SERVER_ERROR: &str = "Hugging Face answered with an error.";
pub const PREPARING: &str = "Downloaded. The check for the engine is still being prepared.";
pub const NOT_PREPARED: &str = "Downloaded. TOOL was stopped before it recorded the SHA-256. The engine start checks the file.";
pub const CHANGED_AFTER: &str = "The file changed after it was checked. TOOL will not start it.";
pub const NOT_RECORDED: &str = "Downloaded, but TOOL could not record its SHA-256 for later checks.";
const WRONG_HASH: &str = "The file does not match the SHA-256 Hugging Face listed, so TOOL removed the partial file.";
const SCAN_REFUSED: &str = "TOOL's model file check refused this file, so TOOL removed it.";
const THERE: &str = "A file with this name is already there. TOOL does not overwrite it.";

/// A file that has its name and still wants its SHA-256 recorded.
pub struct Named {
    id: String,
    dest: PathBuf,
    sha256: String,
}

/// Write "done" for the file of `row`, which has its name.
pub fn named(engine: &Engine, state: &AppState, row: &Row) -> Named {
    let dest = PathBuf::from(&row.final_path);
    // Before "done" is written, so nobody takes it for left over.
    engine.recording.lock().unwrap_or_else(|e| e.into_inner()).insert(row.id.clone());
    let written = store::set_bytes(&state.db, &row.id, row.size as u64)
        .and_then(|()| store::set_state(&state.db, &row.id, store::DONE, PREPARING));
    if let Err(e) = written {
        tracing::warn!(error = %e, "model downloads: could not write down that a file arrived");
    }
    let _ = std::fs::remove_file(part_of(&dest));
    names::drop_lock(&dest);
    Named { id: row.id.clone(), dest, sha256: row.sha256.clone() }
}

impl Named {
    /// On its own thread: the whole file is read once more, and quitting does
    /// not wait for that.
    pub fn record(self, engine: Engine, state: AppState) {
        std::thread::spawn(move || {
            #[cfg(test)]
            if let Some(hook) = &engine.before_record {
                hook();
            }
            let reason = record_hash(&state.db, &self.dest, &self.sha256);
            if let Err(e) = store::set_state(&state.db, &self.id, store::DONE, reason) {
                tracing::warn!(error = %e, "model downloads: could not write down the record of a file");
            }
            engine.recording.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
        });
    }
}

/// Record the SHA-256 the file was checked against. Gives the reason to show.
pub fn record_hash(db: &Database, dest: &Path, sha256: &str) -> &'static str {
    match crate::model_integrity::set_expected_hash(db, dest, sha256) {
        Ok(record) if record.status == crate::model_integrity::STATUS_VERIFIED => "",
        // Ok also for a mismatch, a change, a file that is no GGUF and a quarantine.
        Ok(_) => CHANGED_AFTER,
        Err(_) => NOT_RECORDED,
    }
}

/// Run the transfer of `row` and write down how it ended.
pub async fn run(engine: Engine, state: AppState, row: Row, cancel: Arc<AtomicBool>) -> Option<Named> {
    let result = transfer(&engine, &state, &row, &cancel).await;
    let dest = Path::new(&row.final_path);
    let part = part_of(dest);
    let (end, reason): (_, std::borrow::Cow<'static, str>) = match result {
        Ok(()) => return Some(named(&engine, &state, &row)),
        Err(Stop::Cancelled) => (store::CANCELLED, "".into()),
        Err(Stop::Blocked(cause)) => (store::PAUSED, super::fetch::held_words(cause).into()),
        Err(Stop::Pause(why)) => (store::PAUSED, why.into()),
        Err(Stop::Fail(why)) => (store::FAILED, why.into()),
        Err(Stop::Discard(why)) => {
            let _ = std::fs::remove_file(&part);
            (store::FAILED, why.into())
        }
    };
    let bytes = plain_len(&part).ok().flatten().unwrap_or(0);
    names::drop_lock(dest);
    let written = store::set_bytes(&state.db, &row.id, bytes).and_then(|()| store::set_state(&state.db, &row.id, end, &reason));
    if let Err(e) = written {
        tracing::warn!(error = %e, "model downloads: could not write down how a transfer ended");
    }
    None
}

/// Returns once the file has its name.
async fn transfer(engine: &Engine, state: &AppState, row: &Row, cancel: &Arc<AtomicBool>) -> Result<(), Stop> {
    let (owner, repo) = names::repo(&row.repo).ok_or(Stop::Fail("The stored name is not usable."))?;
    let dir = names::make_model_dir(&state.config.data_dir, owner, repo).map_err(Stop::Fail)?;
    let dest = dir.join(&row.file);
    // The stored path and the one worked out now must be the same place.
    if names::file_refusal(&row.file).is_some() || dest != PathBuf::from(&row.final_path) {
        return Err(Stop::Fail("The stored file path is not usable."));
    }
    if names::exists(&dest) {
        return Err(Stop::Fail(THERE));
    }
    let part = part_of(&dest);
    let size = row.size as u64;
    receive(engine, state, row, cancel, &part, size).await?;

    store::set_state(&state.db, &row.id, store::CHECKING, "").map_err(|_| Stop::Fail(CANNOT_WRITE))?;
    #[cfg(test)]
    if let Some(hook) = &engine.before_check {
        hook();
    }
    check(&part, size, &row.sha256, cancel).await?;
    sync(&part).await?;
    interrupted_by_cancel(cancel)?;
    names::rename_new(&part, &dest).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => Stop::Fail(THERE),
        _ => Stop::Fail(CANNOT_WRITE),
    })
}

/// On disk before it gets its name.
async fn sync(part: &Path) -> Result<(), Stop> {
    let path = part.to_path_buf();
    // Windows flushes only a handle that may write.
    let done = tokio::task::spawn_blocking(move || std::fs::OpenOptions::new().write(true).open(path)?.sync_all()).await;
    match done {
        Ok(Ok(())) => Ok(()),
        _ => Err(Stop::Pause(CANNOT_WRITE)),
    }
}
/// Cancel only: nothing more is sent, so Local Only has nothing to stop here.
fn interrupted_by_cancel(cancel: &AtomicBool) -> Result<(), Stop> {
    if cancel.load(Ordering::SeqCst) {
        Err(Stop::Cancelled)
    } else {
        Ok(())
    }
}

/// Room for `more` bytes, by the figure the system gives now.
pub async fn room(engine: &Engine, at: &Path, more: u64) -> Result<(), Stop> {
    let (disk, at) = (engine.disk.clone(), at.to_path_buf());
    match tokio::task::spawn_blocking(move || disk(&at)).await {
        Ok(Some(space)) if space.holds(more) => Ok(()),
        Ok(Some(_)) => Err(Stop::Pause(NO_SPACE)),
        _ => Err(Stop::Pause(NO_SPACE_FIGURE)),
    }
}

/// `bytes <from>-<size-1>/<size>`
fn right_range(response: &reqwest::Response, from: u64, size: u64) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == format!("bytes {from}-{}/{size}", size.saturating_sub(1)))
}

/// Fill `part` up to `size` bytes, going on from what it holds.
async fn receive(engine: &Engine, state: &AppState, row: &Row, cancel: &AtomicBool, part: &Path, size: u64) -> Result<(), Stop> {
    let mut have = match plain_len(part).map_err(Stop::Fail)? {
        Some(n) if n > size => {
            std::fs::remove_file(part).map_err(|_| Stop::Fail(CANNOT_WRITE))?;
            0
        }
        n => n.unwrap_or(0),
    };
    if have == size {
        return Ok(());
    }
    room(engine, part, size - have).await?;
    let (owner, repo) = names::repo(&row.repo).ok_or(Stop::Fail("The stored name is not usable."))?;
    let url = hub_url(&[owner, repo, "resolve", &row.revision, &row.file]);
    let from = (have > 0).then_some(have);
    let mut response = engine.get(state, cancel, url, from, "").await?;
    let append = match response.status().as_u16() {
        // The whole file, whatever was asked for: start from zero.
        200 => {
            have = 0;
            false
        }
        206 if from.is_some() && right_range(&response, have, size) => true,
        401 | 403 => return Err(Stop::Fail("Hugging Face does not give this file without a login.")),
        404 => return Err(Stop::Fail("Hugging Face no longer has this file.")),
        429 => return Err(Stop::Pause("Hugging Face asked TOOL to wait before asking again.")),
        500..=599 => return Err(Stop::Pause(SERVER_ERROR)),
        _ => return Err(Stop::Fail("Hugging Face did not send the file as asked.")),
    };
    if response.content_length().is_some_and(|n| n > size - have) {
        return Err(Stop::Discard(TOO_MUCH));
    }
    let mut options = tokio::fs::OpenOptions::new();
    if append {
        options.append(true);
    } else if plain_len(part).map_err(Stop::Fail)?.is_some() {
        options.write(true).truncate(true);
    } else {
        options.write(true).create_new(true);
    }
    let mut file = options.open(part).await.map_err(|_| Stop::Fail(CANNOT_WRITE))?;
    let outcome = copy(engine, state, row, cancel, part, &mut response, &mut file, have, size).await;
    // What arrived stays on disk for a later resume.
    let flushed = file.flush().await;
    drop(file);
    let have = outcome?;
    flushed.map_err(|_| Stop::Pause(CANNOT_WRITE))?;
    if have < size {
        return Err(Stop::Pause(SHORT));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn copy(
    engine: &Engine,
    state: &AppState,
    row: &Row,
    cancel: &AtomicBool,
    part: &Path,
    response: &mut reqwest::Response,
    file: &mut tokio::fs::File,
    mut have: u64,
    size: u64,
) -> Result<u64, Stop> {
    let (mut looked, mut spaced, mut reported) = (Instant::now(), Instant::now(), Instant::now());
    loop {
        // A fast server never lets `watch` tick, so look here too.
        if looked.elapsed() >= TICK {
            interrupted(state, cancel)?;
            looked = Instant::now();
        }
        let next = watch(state, cancel, IDLE, response.chunk()).await?;
        let Some(chunk) = next.map_err(|_| Stop::Pause(SHORT))? else { return Ok(have) };
        if chunk.len() as u64 > size - have {
            return Err(Stop::Discard(TOO_MUCH));
        }
        file.write_all(&chunk).await.map_err(|_| Stop::Pause(CANNOT_WRITE))?;
        have += chunk.len() as u64;
        if spaced.elapsed() >= engine.space_every {
            room(engine, part, size - have).await?;
            spaced = Instant::now();
        }
        if reported.elapsed() >= PROGRESS_EVERY {
            let _ = store::set_bytes(&state.db, &row.id, have);
            reported = Instant::now();
        }
    }
}

/// Size and SHA-256 of the file on disk, then the GGUF scan.
pub async fn check(part: &Path, size: u64, sha256: &str, cancel: &Arc<AtomicBool>) -> Result<(), Stop> {
    let (path, expected, cancel) = (part.to_path_buf(), sha256.to_string(), cancel.clone());
    tokio::task::spawn_blocking(move || -> Result<(), Stop> {
        // A disk that fails now says nothing about the file.
        const UNREADABLE: Stop = Stop::Pause("TOOL could not read the downloaded file.");
        let mut file = std::fs::File::open(&path).map_err(|_| UNREADABLE)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut read = 0u64;
        loop {
            interrupted_by_cancel(&cancel)?;
            let n = file.read(&mut buf).map_err(|_| UNREADABLE)?;
            if n == 0 {
                break;
            }
            read += n as u64;
            hasher.update(&buf[..n]);
        }
        let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if read != size || got != expected {
            return Err(Stop::Discard(WRONG_HASH));
        }
        match crate::model_integrity::scanner::scan_gguf_file(&path) {
            Ok(scan) if scan.clean => Ok(()),
            Ok(_) => Err(Stop::Discard(SCAN_REFUSED)),
            // The scan found the content broken.
            Err(e) if matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::UnexpectedEof) => {
                Err(Stop::Discard(SCAN_REFUSED))
            }
            Err(_) => Err(UNREADABLE),
        }
    })
    .await
    .map_err(|_| Stop::Pause("TOOL could not check the downloaded file."))?
}
