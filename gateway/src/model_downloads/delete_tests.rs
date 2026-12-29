//! Deleting a model that TOOL downloaded. Everything is in the test's own
//! temporary folder.

use super::fetch::Serving;
use super::names;
use super::store;
use super::test_support::*;
use crate::engine_host::model_id_of;
use axum::http::StatusCode;
use serde_json::Value;
use std::path::Path;

/// A finished download: its id.
async fn downloaded(e: &Env) -> String {
    let row = e.download().await;
    assert_eq!((row["state"].as_str(), row["reason"].as_str()), (Some("done"), Some("")), "{row}");
    row["id"].as_str().unwrap().to_string()
}

async fn delete(e: &Env, id: &str) -> (StatusCode, Value) {
    call(&e.app, "DELETE", &format!("/model-downloads/{id}/file"), ROOT, None).await
}

/// Refused with a sentence that holds `said`, and nothing changed.
async fn refused(e: &Env, id: &str, said: &str) {
    let before = e.rows().await;
    let (st, v) = delete(e, id).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    let error = v["error"].as_str().unwrap();
    assert!(error.contains(said), "{error}");
    assert!(!error.contains(e.dir.path().to_str().unwrap()), "{error}");
    assert_eq!(e.rows().await, before);
}

fn move_record(e: &Env, id: &str, to: &Path) {
    let to = to.to_string_lossy().to_string();
    e.state
        .db
        .with_conn(|c| Ok(c.execute("UPDATE model_downloads SET final_path = ?2 WHERE id = ?1", [id, to.as_str()])?))
        .unwrap();
}

#[tokio::test]
async fn a_finished_download_is_deleted_and_said_in_the_log() {
    let e = env().await;
    let id = downloaded(&e).await;
    let asked = e.stand_in.total();
    let (st, v) = delete(&e, &id).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!((v["deleted"].as_str(), v["file"].as_str()), (Some(id.as_str()), Some(FILE)));
    assert_eq!(v["freed"].as_u64(), Some(e.content.len() as u64));
    assert!(!e.dest().exists());
    // The folders stay.
    assert!(e.dest().parent().unwrap().is_dir());
    assert!(e.rows().await.is_empty());
    assert_eq!(e.stand_in.total(), asked);
    let line = e.state.db.list_audit_log().unwrap().into_iter().find(|l| l["tool_name"] == "model_downloads").unwrap();
    let said = line.to_string();
    assert!(said.contains("delete") && said.contains("acme/tiny/tiny-q4.gguf"), "{said}");
    assert!(!said.contains(e.dir.path().file_name().unwrap().to_str().unwrap()), "{said}");
    assert_eq!(delete(&e, &id).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn it_works_under_local_only() {
    let e = env().await;
    let id = downloaded(&e).await;
    e.lock(true);
    let (st, v) = delete(&e, &id).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(!e.dest().exists());
}

#[tokio::test]
async fn only_a_download_with_a_finished_record_is_deleted() {
    let e = env().await;
    // No record: a model the owner put there.
    std::fs::create_dir_all(e.dest().parent().unwrap()).unwrap();
    std::fs::write(e.dest(), &e.content).unwrap();
    assert_eq!(delete(&e, "nobody").await.0, StatusCode::NOT_FOUND);
    std::fs::remove_file(e.dest()).unwrap();
    let id = downloaded(&e).await;
    store::set_state(&e.state.db, &id, store::PAUSED, "").unwrap();
    refused(&e, &id, "not finished").await;
    assert!(e.dest().exists());
}

#[tokio::test]
async fn a_file_of_another_size_is_not_deleted() {
    let e = env().await;
    let id = downloaded(&e).await;
    std::fs::write(e.dest(), b"something else").unwrap();
    refused(&e, &id, "not the size").await;
    assert_eq!(std::fs::read(e.dest()).unwrap(), b"something else");
}

/// A second finished record of the place the first one has.
fn second_record(e: &Env, id: &str) {
    let mut row = store::get(&e.state.db, id).unwrap().unwrap();
    row.id = "second".into();
    store::insert(&e.state.db, &row).unwrap();
}

fn audit_lines(e: &Env) -> Vec<String> {
    let lines = e.state.db.list_audit_log().unwrap().into_iter();
    lines.filter(|l| l["tool_name"] == "model_downloads").map(|l| l.to_string()).collect()
}

#[tokio::test]
async fn a_file_that_is_already_gone_only_leaves_the_list() {
    let e = env().await;
    let id = downloaded(&e).await;
    second_record(&e, &id);
    std::fs::remove_file(e.dest()).unwrap();
    let (st, v) = delete(&e, &id).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!((v["gone"].as_bool(), v["freed"].as_u64()), (Some(true), Some(0)), "{v}");
    assert!(e.rows().await.is_empty());
    let lines = audit_lines(&e);
    assert!(lines.len() == 1 && lines[0].contains("forget"), "{lines:?}");
}

#[tokio::test]
async fn a_record_stays_when_it_cannot_be_told_that_the_file_is_gone() {
    let e = env().await;
    let id = downloaded(&e).await;
    // A folder has the file's name.
    std::fs::remove_file(e.dest()).unwrap();
    std::fs::create_dir(e.dest()).unwrap();
    refused(&e, &id, "not a file").await;
    // The models folder is not there.
    std::fs::rename(e.models(), e.dir.path().join("away")).unwrap();
    refused(&e, &id, "not where").await;
}

#[tokio::test]
async fn a_newer_record_of_the_place_that_is_being_checked_keeps_the_file() {
    let e = env().await;
    let id = downloaded(&e).await;
    second_record(&e, &id);
    e.engine.recording.lock().unwrap().insert("second".into());
    refused(&e, &id, "still checking").await;
    assert!(e.dest().exists());
}

#[tokio::test]
async fn further_records_of_the_same_place_go_with_the_file() {
    let e = env().await;
    let id = downloaded(&e).await;
    second_record(&e, &id);
    assert_eq!(delete(&e, &id).await.0, StatusCode::OK);
    assert!(e.rows().await.is_empty());
}

#[tokio::test]
async fn a_record_of_one_part_of_a_split_model_deletes_nothing() {
    let e = env().await;
    let id = downloaded(&e).await;
    let part = "tiny-00001-of-00002.gguf";
    let dest = e.dest().with_file_name(part);
    std::fs::rename(e.dest(), &dest).unwrap();
    let to = dest.to_string_lossy().to_string();
    e.state
        .db
        .with_conn(|c| Ok(c.execute("UPDATE model_downloads SET file = ?2, final_path = ?3 WHERE id = ?1", [id.as_str(), part, to.as_str()])?))
        .unwrap();
    refused(&e, &id, "split").await;
    assert!(dest.exists());
}

#[tokio::test]
async fn nothing_is_deleted_while_a_download_is_running() {
    let e = env().await;
    let id = downloaded(&e).await;
    let (_done, done) = tokio::sync::watch::channel(false);
    let another = super::fetch::Active { id: "another".into(), cancel: Default::default(), done };
    *e.engine.slot.lock().unwrap() = Some(another);
    refused(&e, &id, "Another download is running").await;
    assert!(e.dest().exists());
    *e.engine.slot.lock().unwrap() = None;
    assert_eq!(delete(&e, &id).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_record_that_names_another_place_deletes_nothing() {
    let e = env().await;
    let id = downloaded(&e).await;
    // Outside the models folder, by name and by `..`.
    let outside = e.dir.path().join("keep.gguf");
    std::fs::write(&outside, &e.content).unwrap();
    for to in [outside.clone(), e.models().join("..").join("keep.gguf")] {
        move_record(&e, &id, &to);
        refused(&e, &id, "not inside the models folder").await;
    }
    // Inside it, but not where this download goes.
    let other = e.models().join("keep.gguf");
    std::fs::write(&other, &e.content).unwrap();
    move_record(&e, &id, &other);
    refused(&e, &id, "not where").await;
    assert!(outside.exists() && other.exists() && e.dest().exists());
}

#[tokio::test]
async fn a_linked_file_is_not_deleted() {
    let e = env().await;
    let id = downloaded(&e).await;
    let outside = e.dir.path().join("keep.gguf");
    std::fs::rename(e.dest(), &outside).unwrap();
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&outside, e.dest()).is_ok();
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(&outside, e.dest()).is_ok();
    // Windows may not let this account make links.
    if !made {
        return;
    }
    refused(&e, &id, "link").await;
    assert!(outside.exists() && names::exists(&e.dest()));
}

#[tokio::test]
async fn a_file_behind_a_linked_folder_is_not_deleted() {
    let e = env().await;
    let id = downloaded(&e).await;
    let folder = e.models().join("acme");
    let elsewhere = e.dir.path().join("elsewhere");
    std::fs::rename(&folder, &elsewhere).unwrap();
    assert!(link_dir(&elsewhere, &folder), "no link or junction could be made");
    refused(&e, &id, "link").await;
    assert!(elsewhere.join("tiny").join(FILE).exists());
}

#[tokio::test]
async fn a_model_the_server_runs_or_may_run_is_not_deleted() {
    let e = env().await;
    let id = downloaded(&e).await;
    let dest = e.dest().to_string_lossy().to_string();
    for serving in [Some(model_id_of(&dest)), None, Some("a file TOOL has no record of".into())] {
        let mut engine = e.engine.clone();
        engine.serving = Some(Serving::Model(serving));
        let app = app_for(&e.state, engine, owner());
        let (st, v) = call(&app, "DELETE", &format!("/model-downloads/{id}/file"), ROOT, None).await;
        assert_eq!(st, StatusCode::CONFLICT, "{v}");
        assert!(v["error"].as_str().unwrap().contains("Stop the server"), "{v}");
        assert!(e.dest().exists());
    }
    // It runs another model.
    let other = e.models().join("other.gguf");
    std::fs::write(&other, &e.content).unwrap();
    let record = crate::model_integrity::observe(&e.state.db, &other).unwrap();
    let mut engine = e.engine.clone();
    engine.serving = Some(Serving::Model(Some(model_id_of(&record.path))));
    let app = app_for(&e.state, engine, owner());
    let (st, v) = call(&app, "DELETE", &format!("/model-downloads/{id}/file"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(!e.dest().exists() && other.exists());
}

#[tokio::test]
async fn a_file_still_being_checked_or_held_by_another_tool_stays() {
    let e = env().await;
    let id = downloaded(&e).await;
    e.engine.recording.lock().unwrap().insert(id.clone());
    refused(&e, &id, "still checking").await;
    e.engine.recording.lock().unwrap().remove(&id);
    let held = names::lock(&e.dest()).unwrap();
    refused(&e, &id, "another TOOL").await;
    drop(held);
    assert!(e.dest().exists());
}

/// Windows keeps a file that is open without leave to delete it.
#[cfg(windows)]
#[tokio::test]
async fn a_file_the_system_keeps_leaves_the_record_as_it_was() {
    use std::os::windows::fs::OpenOptionsExt;
    let e = env().await;
    let id = downloaded(&e).await;
    let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(e.dest()).unwrap();
    refused(&e, &id, "did not let TOOL delete").await;
    drop(held);
    assert_eq!(delete(&e, &id).await.0, StatusCode::OK);
}
