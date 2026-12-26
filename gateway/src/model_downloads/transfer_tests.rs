//! Tests of the transfer itself: the end checks, resume, stopping and disk.

use super::fetch::local_only_words;
use super::test_support::*;
use super::transfer::NO_SPACE;
use axum::http::StatusCode;
use serde_json::Value;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn id(row: &Value) -> &str {
    row["id"].as_str().unwrap()
}

fn part_len(e: &Env) -> u64 {
    std::fs::metadata(e.part()).map(|m| m.len()).unwrap_or(0)
}

/// Start with the file stalling after `sent` bytes, and wait until they are there.
async fn stalled(e: &Env, sent: usize) -> Value {
    e.stand_in.answer(BLOB, reply(200, Sends::Stall(e.content[..sent].to_vec())));
    let (st, v) = e.start().await;
    assert_eq!(st, StatusCode::OK, "{v}");
    e.until(|| part_len(e) == sent as u64).await;
    v
}

fn ranged(e: &Env, from: usize) -> Reply {
    let n = e.content.len();
    let mut r = reply(206, Sends::All(e.content[from..].to_vec()));
    r.headers.push(("content-range", format!("bytes {from}-{}/{n}", n - 1)));
    r
}

#[tokio::test]
async fn a_good_file_ends_checked_under_its_name_and_recorded() {
    let e = env().await;
    let row = e.download().await;
    assert_eq!((row["state"].as_str(), row["reason"].as_str()), (Some("done"), Some("")), "{row}");
    assert_eq!(std::fs::read(e.dest()).unwrap(), e.content);
    assert!(!e.part().exists());
    assert_eq!(row["bytes_done"], e.content.len());
    assert_eq!((row["revision"].as_str(), row["license"].as_str()), (Some(REV), Some("apache-2.0")));
    let record = e.state.db.get_model_file(&e.dest().to_string_lossy()).unwrap().expect("recorded");
    assert_eq!(record.status, crate::model_integrity::STATUS_VERIFIED);
    assert_eq!(record.expected_sha256.as_deref(), Some(sha(&e.content).as_str()));
    let asked = &e.stand_in.requests(BLOB)[0];
    let low = asked.to_ascii_lowercase();
    assert!(!low.contains("authorization:") && !low.contains("cookie:") && !low.contains("range:"), "{asked}");
    // Every host is in the egress log.
    let hosts: Vec<String> = e
        .state
        .db
        .with_conn(|c| {
            let mut q = c.prepare("SELECT DISTINCT destination FROM egress_log ORDER BY 1")?;
            let all = q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(all)
        })
        .unwrap();
    assert_eq!(hosts, ["cdn-lfs.hf.co", "huggingface.co"]);
    // Neither removed nor fetched again from here.
    let (st, _) = call(&e.app, "DELETE", &format!("/model-downloads/{}", id(&row)), ROOT, None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, v) = e.start().await;
    assert!(st == StatusCode::CONFLICT && v["error"].as_str().unwrap().contains("already there"), "{v}");
    assert!(e.dest().exists());
}

#[tokio::test]
async fn a_file_that_appears_during_the_transfer_is_not_overwritten() {
    let e = env().await;
    let dest = e.dest();
    *e.stand_in.on_hit.lock().unwrap() = Some(Box::new(move |path| {
        if path == BLOB {
            std::fs::write(&dest, b"mine").unwrap();
        }
    }));
    let row = e.download().await;
    assert_eq!(row["state"], "failed", "{row}");
    assert_eq!(std::fs::read(e.dest()).unwrap(), b"mine");
}

#[tokio::test]
async fn a_wrong_hash_removes_the_partial_file_and_says_so() {
    let e = env().await;
    let mut other = e.content.clone();
    *other.last_mut().unwrap() ^= 1;
    e.stand_in.answer(BLOB, reply(200, Sends::All(other)));
    let row = e.download().await;
    assert_eq!(row["state"], "failed", "{row}");
    assert!(row["reason"].as_str().unwrap().contains("SHA-256"), "{row}");
    assert!(!e.dest().exists() && !e.part().exists());
    assert_eq!(row["bytes_done"], 0);
    assert!(e.state.db.list_model_files().unwrap().is_empty());
    // What was left of it does not stand in the way of another try.
    e.stand_in.answer(BLOB, reply(200, Sends::All(e.content.clone())));
    assert_eq!(e.download().await["state"], "done");
    assert_eq!(e.rows().await.len(), 1);
}

#[tokio::test]
async fn a_file_the_scan_refuses_gets_no_name() {
    let e = env().await;
    let bad = b"not a model at all, but with a matching hash".to_vec();
    e.stand_in.answer(TREE, ok_json(listing(&bad)));
    e.stand_in.answer(BLOB, reply(200, Sends::All(bad)));
    let row = e.download().await;
    assert_eq!(row["state"], "failed", "{row}");
    assert!(row["reason"].as_str().unwrap().contains("check refused"), "{row}");
    assert!(!e.dest().exists() && !e.part().exists());
}

#[tokio::test]
async fn more_bytes_than_announced_stop_it() {
    let mut longer = gguf(100_000);
    longer.extend_from_slice(&[0; 100]);
    for sends in [Sends::All(longer.clone()), Sends::Unsized(longer.clone())] {
        let e = env().await;
        e.stand_in.answer(BLOB, reply(200, sends));
        let row = e.download().await;
        assert_eq!(row["state"], "failed", "{row}");
        assert!(row["reason"].as_str().unwrap().contains("More arrived"), "{row}");
        assert!(!e.dest().exists() && !e.part().exists());
    }
}

#[tokio::test]
async fn a_short_file_pauses_and_resumes_from_where_it_was() {
    let e = env().await;
    e.stand_in.answer(BLOB, reply(200, Sends::Unsized(e.content[..40_000].to_vec())));
    let row = e.download().await;
    assert_eq!(row["state"], "paused", "{row}");
    assert_eq!((part_len(&e), row["bytes_done"].as_u64()), (40_000, Some(40_000)));
    assert!(!e.dest().exists() && e.state.db.list_model_files().unwrap().is_empty());
    // A second start does not replace it.
    let (st, _) = e.start().await;
    assert_eq!(st, StatusCode::CONFLICT);
    e.stand_in.answer(BLOB, ranged(&e, 40_000));
    let (st, v) = e.post(&format!("/model-downloads/{}/resume", id(&row)), None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(e.finished(id(&row)).await["state"], "done");
    assert_eq!(std::fs::read(e.dest()).unwrap(), e.content);
    assert!(e.stand_in.requests(BLOB)[1].contains("range: bytes=40000-"));
    // The range is asked for after the redirect too, and before it.
    assert!(e.stand_in.requests(RESOLVE)[1].contains("range: bytes=40000-"));
}

#[tokio::test]
async fn a_200_instead_of_206_starts_from_zero() {
    let e = env().await;
    e.stand_in.answer(BLOB, reply(200, Sends::Unsized(e.content[..40_000].to_vec())));
    let row = e.download().await;
    e.stand_in.answer(BLOB, reply(200, Sends::All(e.content.clone())));
    e.post(&format!("/model-downloads/{}/resume", id(&row)), None).await;
    assert_eq!(e.finished(id(&row)).await["state"], "done");
    assert_eq!(std::fs::read(e.dest()).unwrap(), e.content);
}

#[tokio::test]
async fn a_wrong_content_range_or_status_fails_and_keeps_the_part() {
    let e = env().await;
    e.stand_in.answer(BLOB, reply(200, Sends::Unsized(e.content[..40_000].to_vec())));
    let row = e.download().await;
    let n = e.content.len();
    let mut answers = Vec::new();
    for range in [
        format!("bytes 0-{}/{n}", n - 1),
        format!("bytes 40000-{}/{}", n - 1, n + 1),
        "bytes 40000-*/*".to_string(),
    ] {
        let mut r = ranged(&e, 40_000);
        r.headers = vec![("content-range", range)];
        answers.push(r);
    }
    answers.push(reply(206, Sends::All(e.content[40_000..].to_vec())));
    answers.push(reply(416, Sends::All(Vec::new())));
    for r in answers {
        e.stand_in.answer(BLOB, r);
        e.post(&format!("/model-downloads/{}/resume", id(&row)), None).await;
        let row = e.finished(id(&row)).await;
        assert_eq!(row["state"], "failed", "{row}");
        assert_eq!(part_len(&e), 40_000);
    }
}

#[tokio::test]
async fn local_only_turned_on_during_the_transfer_stops_it_and_keeps_the_part() {
    let e = env().await;
    let row = stalled(&e, 30_000).await;
    let begun = Instant::now();
    e.lock(true);
    let row = e.finished(id(&row)).await;
    assert!(begun.elapsed() < Duration::from_secs(5));
    assert_eq!((row["state"].as_str(), row["reason"].as_str()), (Some("paused"), Some(local_only_words().as_str())), "{row}");
    assert_eq!(part_len(&e), 30_000);
    let (st, _) = e.post(&format!("/model-downloads/{}/resume", id(&row)), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(e.stand_in.hits(BLOB), 1);
}

#[tokio::test]
async fn cancel_ends_within_a_second_at_every_step() {
    for step in ["redirect", "body", "checking"] {
        let e = env().await;
        let mut engine = e.engine.clone();
        if step == "checking" {
            let slot = engine.slot.clone();
            engine.before_check = Some(Arc::new(move || {
                slot.lock().unwrap().as_ref().unwrap().cancel.store(true, Ordering::SeqCst);
            }));
        }
        let app = app_for(&e.state, engine, owner());
        match step {
            "redirect" => e.stand_in.answer(RESOLVE, reply(200, Sends::Hang)),
            "body" => e.stand_in.answer(BLOB, reply(200, Sends::Stall(e.content[..30_000].to_vec()))),
            _ => {}
        }
        let (st, v) = call(&app, "POST", "/model-downloads", ROOT, Some(Env::start_body())).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        match step {
            "redirect" => e.until(|| e.stand_in.hits(RESOLVE) == 1).await,
            "body" => e.until(|| part_len(&e) == 30_000).await,
            _ => {}
        }
        if step != "checking" {
            let begun = Instant::now();
            let (st, row) = call(&app, "POST", &format!("/model-downloads/{}/cancel", id(&v)), ROOT, None).await;
            assert_eq!(st, StatusCode::OK, "{step} {row}");
            assert!(begun.elapsed() < Duration::from_secs(1), "{step}");
        }
        let row = e.finished(id(&v)).await;
        assert_eq!(row["state"], "cancelled", "{step} {row}");
        assert!(!e.dest().exists(), "{step}");
        assert!(e.engine.slot.lock().unwrap().is_none());
    }
}

#[tokio::test]
async fn a_cancelled_download_can_be_removed_and_only_its_part_goes() {
    let e = env().await;
    let row = stalled(&e, 30_000).await;
    let uri = format!("/model-downloads/{}", id(&row));
    let (st, v) = call(&e.app, "DELETE", &uri, ROOT, None).await;
    assert!(st == StatusCode::CONFLICT && v["error"].as_str().unwrap().contains("Cancel"), "{v}");
    e.post(&format!("{uri}/cancel"), None).await;
    assert_eq!(part_len(&e), 30_000);
    let beside = e.part().with_file_name("other.gguf");
    std::fs::write(&beside, b"x").unwrap();
    let (st, v) = call(&e.app, "DELETE", &uri, ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(!e.part().exists() && beside.exists() && e.rows().await.is_empty());
}

#[tokio::test]
async fn one_transfer_at_a_time() {
    let e = env().await;
    e.stand_in.answer(BLOB, reply(200, Sends::Stall(Vec::new())));
    let (a, b) = tokio::join!(e.start(), e.start());
    let mut codes = [a.0.as_u16(), b.0.as_u16()];
    codes.sort();
    assert_eq!(codes, [200, 409], "{a:?} {b:?}");
    assert_eq!(e.rows().await.len(), 1);
    let running = if a.0 == StatusCode::OK { a.1 } else { b.1 };
    // Listing it does not take it for one left over.
    assert_eq!(e.row(id(&running)).await["state"], "downloading");
    e.post(&format!("/model-downloads/{}/cancel", id(&running)), None).await;
}

#[tokio::test]
async fn too_little_space_is_refused_before_and_stops_it_during() {
    let e = env().await;
    e.free.store(10_000_000_000, Ordering::SeqCst);
    let (st, v) = e.start().await;
    assert_eq!((st, v["error"].as_str()), (StatusCode::INSUFFICIENT_STORAGE, Some(NO_SPACE)));
    assert!(e.rows().await.is_empty());
    assert_eq!(e.stand_in.hits(RESOLVE), 0);

    // The disk fills while the file arrives.
    e.free.store(500_000_000_000, Ordering::SeqCst);
    let row = stalled(&e, 30_000).await;
    let (st, _) = e.post(&format!("/model-downloads/{}/cancel", id(&row)), None).await;
    assert_eq!(st, StatusCode::OK);
    let free = e.free.clone();
    *e.stand_in.on_hit.lock().unwrap() = Some(Box::new(move |path| {
        if path == BLOB {
            free.store(0, Ordering::SeqCst);
        }
    }));
    let mut r = ranged(&e, 30_000);
    r.sends = Sends::Stall(e.content[30_000..40_000].to_vec());
    e.stand_in.answer(BLOB, r);
    let (st, v) = e.post(&format!("/model-downloads/{}/resume", id(&row)), None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let row = e.finished(id(&row)).await;
    assert_eq!((row["state"].as_str(), row["reason"].as_str()), (Some("paused"), Some(NO_SPACE)), "{row}");
    assert!(!e.dest().exists());
    assert!(part_len(&e) >= 30_000);
}
