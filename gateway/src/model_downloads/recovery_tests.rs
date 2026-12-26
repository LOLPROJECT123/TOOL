//! Tests of what happens around the end of a transfer and around stops: what
//! is found on disk later, a second TOOL, and the last look before a send.

use super::fetch::{airplane_words, local_only_words, Engine};
use super::names::IN_USE;
use super::routes::OTHER_FILE;
use super::test_support::*;
use super::transfer::{record_hash, CHANGED_AFTER, NOT_PREPARED, PREPARING};
use super::{names, store};
use crate::egress::cred_proxy::net::Resolve;
use axum::http::StatusCode;
use axum::Router;
use serde_json::{json, Value};
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};

fn id(row: &Value) -> &str {
    row["id"].as_str().unwrap()
}

fn flip_last_byte(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(path, bytes).unwrap();
}

/// A paused download with 40 000 bytes on disk.
async fn paused(e: &Env) -> Value {
    e.stand_in.answer(BLOB, reply(200, Sends::Unsized(e.content[..40_000].to_vec())));
    let row = e.download().await;
    assert_eq!(row["state"], "paused", "{row}");
    row
}

fn rest(e: &Env, from: usize) -> Reply {
    let n = e.content.len();
    let mut r = reply(206, Sends::All(e.content[from..].to_vec()));
    r.headers.push(("content-range", format!("bytes {from}-{}/{n}", n - 1)));
    r
}

async fn resume(app: &Router, row: &Value) -> (StatusCode, Value) {
    call(app, "POST", &format!("/model-downloads/{}/resume", id(row)), ROOT, None).await
}

async fn remove(app: &Router, row: &Value) -> (StatusCode, Value) {
    call(app, "DELETE", &format!("/model-downloads/{}", id(row)), ROOT, None).await
}

fn says(v: &Value, part: &str) -> bool {
    v["error"].as_str().is_some_and(|s| s.contains(part))
}

/// The row a TOOL stopped just after naming the file would leave.
fn left_checking(e: &Env) -> Value {
    let at = store::now();
    std::fs::create_dir_all(e.dest().parent().unwrap()).unwrap();
    let row = store::Row {
        id: "left".into(),
        repo: REPO.into(),
        revision: REV.into(),
        file: FILE.into(),
        size: e.content.len() as i64,
        sha256: sha(&e.content),
        license: "mit".into(),
        license_accepted_at: at.clone(),
        state: store::CHECKING.into(),
        bytes_done: 0,
        final_path: e.dest().to_string_lossy().to_string(),
        reason: String::new(),
        created_at: at.clone(),
        updated_at: at,
    };
    store::insert(&e.state.db, &row).unwrap();
    json!({ "id": "left" })
}

// ---- the checks at the end -----------------------------------------------------

#[tokio::test]
async fn a_byte_changed_on_disk_before_the_check_is_found() {
    let e = env().await;
    let mut engine = e.engine.clone();
    let part = e.part();
    engine.before_check = Some(Arc::new(move || flip_last_byte(&part)));
    let app = app_for(&e.state, engine, owner());
    let (st, v) = call(&app, "POST", "/model-downloads", ROOT, Some(Env::start_body())).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let row = e.finished(id(&v)).await;
    assert!(row["reason"].as_str().unwrap().contains("SHA-256"), "{row}");
    assert!(!e.dest().exists() && !e.part().exists());
}

#[tokio::test]
async fn a_wrong_byte_in_the_part_fails_the_resumed_download() {
    let e = env().await;
    let row = paused(&e).await;
    flip_last_byte(&e.part());
    e.stand_in.answer(BLOB, rest(&e, 40_000));
    resume(&e.app, &row).await;
    let row = e.finished(id(&row)).await;
    assert_eq!(row["state"], "failed", "{row}");
    assert!(row["reason"].as_str().unwrap().contains("SHA-256"), "{row}");
    assert!(!e.dest().exists() && !e.part().exists());
}

#[tokio::test]
async fn a_server_error_pauses() {
    let e = env().await;
    e.stand_in.answer(BLOB, reply(503, Sends::All(Vec::new())));
    assert_eq!(e.download().await["state"], "paused");
}

#[tokio::test]
async fn a_whole_part_is_resumed_without_asking_anything() {
    let e = env().await;
    let mut engine = e.engine.clone();
    let slot = engine.slot.clone();
    engine.before_check = Some(Arc::new(move || {
        slot.lock().unwrap().as_ref().unwrap().cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    }));
    let app = app_for(&e.state, engine, owner());
    let (_, v) = call(&app, "POST", "/model-downloads", ROOT, Some(Env::start_body())).await;
    assert_eq!(e.finished(id(&v)).await["state"], "cancelled");
    let asked = e.stand_in.total();
    let (st, r) = resume(&e.app, &v).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    assert_eq!(e.finished(id(&v)).await["state"], "done");
    assert_eq!(e.stand_in.total(), asked);
}

// ---- recording the SHA-256 ------------------------------------------------------

#[tokio::test]
async fn a_file_changed_after_its_check_is_not_called_good() {
    let e = env().await;
    let at = e.dir.path().join("a.gguf");
    std::fs::write(&at, gguf(10)).unwrap();
    assert_eq!(record_hash(&e.state.db, &at, &sha(&gguf(10))), "");
    let changed = e.dir.path().join("b.gguf");
    std::fs::write(&changed, gguf(11)).unwrap();
    assert_eq!(record_hash(&e.state.db, &changed, &sha(&gguf(10))), CHANGED_AFTER);
    std::fs::write(&at, b"no model").unwrap();
    assert_eq!(record_hash(&e.state.db, &at, &sha(&gguf(10))), CHANGED_AFTER);
}

#[tokio::test]
async fn the_file_is_done_and_the_slot_free_while_its_hash_is_recorded() {
    let e = env().await;
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let mut engine = e.engine.clone();
    engine.before_record = Some(Arc::new(move || {
        let _ = wait.lock().unwrap().recv();
    }));
    let app = app_for(&e.state, engine, owner());
    let (_, v) = call(&app, "POST", "/model-downloads", ROOT, Some(Env::start_body())).await;
    e.until(|| e.engine.slot.lock().unwrap().is_none()).await;
    let row = e.row(id(&v)).await;
    assert_eq!((row["state"].as_str(), row["reason"].as_str()), (Some("done"), Some(PREPARING)), "{row}");
    assert!(e.dest().exists());
    go.send(()).unwrap();
    e.until(|| e.engine.recording.lock().unwrap().is_empty()).await;
    assert_eq!(e.row(id(&v)).await["reason"], "");

    // Stopped before it was recorded: a later run says so.
    store::set_state(&e.state.db, id(&v), store::DONE, PREPARING).unwrap();
    assert_eq!(e.row(id(&v)).await["reason"], NOT_PREPARED);
    // And resume repairs it, without asking anything.
    let asked = e.stand_in.total();
    let (st, r) = resume(&e.app, &v).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    let row = e.finished(id(&v)).await;
    assert_eq!((row["state"].as_str(), row["reason"].as_str()), (Some("done"), Some("")), "{row}");
    let record = e.state.db.get_model_file(&e.dest().to_string_lossy()).unwrap().unwrap();
    assert_eq!(record.status, crate::model_integrity::STATUS_VERIFIED);
    assert_eq!(e.stand_in.total(), asked);
    // With nothing to repair it stays finished.
    assert!(says(&resume(&e.app, &v).await.1, "finished"));

    // A file that changed meanwhile is said, not recorded as good.
    store::set_state(&e.state.db, id(&v), store::DONE, NOT_PREPARED).unwrap();
    flip_last_byte(&e.dest());
    let (st, r) = resume(&e.app, &v).await;
    assert!(st == StatusCode::CONFLICT && r["error"] == CHANGED_AFTER, "{r}");
    let row = e.row(id(&v)).await;
    assert_eq!((row["state"].as_str(), row["reason"].as_str()), (Some("done"), Some(CHANGED_AFTER)), "{row}");
    assert!(e.dest().exists());
}

// ---- found on disk later -------------------------------------------------------

#[tokio::test]
async fn a_file_named_before_a_stop_is_checked_and_recorded_on_resume() {
    let e = env().await;
    let row = left_checking(&e);
    std::fs::write(e.dest(), &e.content).unwrap();
    assert_eq!(e.row("left").await["state"], "paused");
    // It is there: the record of where it came from stays.
    let (st, v) = remove(&e.app, &row).await;
    assert!(st == StatusCode::CONFLICT && says(&v, "Resume"), "{v}");
    // No request is needed, so Local Only does not stand in the way.
    e.lock(true);
    let (st, v) = resume(&e.app, &row).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let row = e.finished("left").await;
    assert_eq!((row["state"].as_str(), row["reason"].as_str()), (Some("done"), Some("")), "{row}");
    let record = e.state.db.get_model_file(&e.dest().to_string_lossy()).unwrap().unwrap();
    assert_eq!(record.status, crate::model_integrity::STATUS_VERIFIED);
    assert_eq!(e.stand_in.total(), 0);
}

#[tokio::test]
async fn another_file_under_the_name_is_never_called_done() {
    let e = env().await;
    let row = left_checking(&e);
    std::fs::write(e.dest(), &e.content).unwrap();
    flip_last_byte(&e.dest());
    let other = std::fs::read(e.dest()).unwrap();
    let (st, v) = resume(&e.app, &row).await;
    assert!(st == StatusCode::CONFLICT && says(&v, "already there"), "{v}");
    assert_eq!(std::fs::read(e.dest()).unwrap(), other);
    let seen = e.row("left").await;
    assert_eq!((seen["state"].as_str(), seen["reason"].as_str()), (Some("failed"), Some(OTHER_FILE)), "{seen}");

    // The empty file a stop can leave: the owner is told what to do.
    std::fs::write(e.dest(), b"").unwrap();
    for (st, v) in [resume(&e.app, &row).await, e.start().await] {
        assert!(st == StatusCode::CONFLICT && says(&v, "Delete that file"), "{v}");
    }
    assert_ne!(e.row("left").await["state"], "done");
    assert_eq!(e.stand_in.total(), 0);

    // No dead end: the row goes, the file of the same size stays.
    std::fs::write(e.dest(), &other).unwrap();
    let (st, v) = remove(&e.app, &row).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(e.rows().await.is_empty());
    assert_eq!(std::fs::read(e.dest()).unwrap(), other);
}

/// Counts the names looked up.
struct Counts(Arc<std::sync::atomic::AtomicUsize>);

impl Resolve for Counts {
    fn lookup(&self, _: &str, _: u16) -> std::io::Result<Vec<IpAddr>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(vec!["93.184.216.34".parse().unwrap()])
    }
}

#[tokio::test]
async fn under_local_only_not_even_a_name_is_looked_up() {
    let e = env().await;
    let looked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut engine = e.engine.clone();
    engine.resolver = Arc::new(Counts(looked.clone()));
    let app = app_for(&e.state, engine, owner());
    e.lock(true);
    let (st, _) = call(&app, "POST", "/model-downloads/files", ROOT, Some(json!({ "repo": REPO }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(looked.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_link_where_the_part_should_be_is_not_written_through() {
    let e = env().await;
    let row = paused(&e).await;
    std::fs::remove_file(e.part()).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("target");
    #[cfg(unix)]
    {
        std::fs::write(&target, b"mine").unwrap();
        std::os::unix::fs::symlink(&target, e.part()).unwrap();
    }
    // A junction, which needs no rights on Windows.
    #[cfg(windows)]
    {
        std::fs::create_dir(&target).unwrap();
        if !link_dir(&target, &e.part()) {
            eprintln!("this system makes no links here; not tested");
            return;
        }
    }
    let asked = e.stand_in.total();
    resume(&e.app, &row).await;
    let row = e.finished(id(&row)).await;
    assert!(row["state"] == "failed" && row["reason"].as_str().unwrap().contains("link"), "{row}");
    assert_eq!(e.stand_in.total(), asked);
    #[cfg(unix)]
    assert_eq!(std::fs::read(&target).unwrap(), b"mine");
    #[cfg(windows)]
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
}

// ---- stops -----------------------------------------------------------------------

#[tokio::test]
async fn airplane_mode_turned_on_during_the_transfer_stops_it() {
    let e = env().await;
    e.stand_in.answer(BLOB, reply(200, Sends::Stall(e.content[..30_000].to_vec())));
    let (_, v) = e.start().await;
    e.until(|| std::fs::metadata(e.part()).is_ok_and(|m| m.len() == 30_000)).await;
    e.state.db.set_setting(crate::privacy::AIRPLANE_SETTING_KEY, &serde_json::json!({ "enabled": true }), true).unwrap();
    let row = e.finished(id(&v)).await;
    assert_eq!((row["state"].as_str(), row["reason"].as_str()), (Some("paused"), Some(airplane_words().as_str())), "{row}");
}

/// Turns Local Only on while the name is looked up.
struct LocksDuringLookUp(crate::db::Database);

impl Resolve for LocksDuringLookUp {
    fn lookup(&self, _: &str, _: u16) -> std::io::Result<Vec<IpAddr>> {
        self.0.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
        Ok(vec!["93.184.216.34".parse().unwrap()])
    }
}

#[tokio::test]
async fn local_only_turned_on_after_the_first_look_still_sends_nothing() {
    let e = env().await;
    let mut engine: Engine = e.engine.clone();
    engine.resolver = Arc::new(LocksDuringLookUp(e.state.db.clone()));
    let app = app_for(&e.state, engine, owner());
    let (st, v) = call(&app, "POST", "/model-downloads/files", ROOT, Some(json!({ "repo": REPO }))).await;
    assert_eq!((st, v["error"].as_str()), (StatusCode::FORBIDDEN, Some(local_only_words().as_str())));
    assert_eq!(e.stand_in.total(), 0);
}

// ---- a second TOOL on the same data folder ---------------------------------------

#[tokio::test]
async fn a_second_tool_leaves_a_running_download_alone() {
    let e = env().await;
    e.stand_in.answer(BLOB, reply(200, Sends::Stall(e.content[..30_000].to_vec())));
    let (_, v) = e.start().await;
    e.until(|| std::fs::metadata(e.part()).is_ok_and(|m| m.len() == 30_000)).await;
    // Its own slot and records, the same folder.
    let mut second = e.engine.clone();
    second.slot = Default::default();
    second.recording = Default::default();
    assert!(names::locked_elsewhere(&e.dest()));
    let other = app_for(&e.state, second, owner());
    let (_, list) = call(&other, "GET", "/model-downloads", ROOT, None).await;
    let seen = &list["downloads"][0];
    assert_eq!((seen["state"].as_str(), seen["reason"].as_str()), (Some("downloading"), Some(IN_USE)), "{list}");
    for (st, r) in [
        resume(&other, &v).await,
        remove(&other, &v).await,
        call(&other, "POST", "/model-downloads", ROOT, Some(Env::start_body())).await,
    ] {
        assert!(st == StatusCode::CONFLICT && says(&r, "another TOOL"), "{r}");
    }
    assert_eq!(e.row(id(&v)).await["reason"], "");
    e.post(&format!("/model-downloads/{}/cancel", id(&v)), None).await;
    assert!(!names::locked_elsewhere(&e.dest()));
}
