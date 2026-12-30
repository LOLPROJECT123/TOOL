use super::compaction_metrics::{summarize_session, CompactionMetrics};
use crate::api::AppState;
use crate::db::Database;
use crate::principal::{OwnerPrincipal, Principal};
use crate::runtime::{maybe_compact, offload, CompactOptions};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";
const MARKER_MSG: &str = "UNIQUE_PLAINTEXT_MESSAGE_MARKER_48";
const MARKER_EDIT: &str = "UNIQUE_OWNER_EDITED_SUMMARY_MARKER_48";

struct Env {
    db: Database,
    app: Router,
    _dir: tempfile::TempDir,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let state = AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault: crate::providers::SecretVault::default(),
        warm_pool: crate::runtime::WarmPool::new(1),
        discovery: Arc::new(RwLock::new(None)),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: crate::fleet::FleetState::default(),
        agents: crate::agents::AgentState::default(),
        messaging: crate::messaging::MessagingState::default(),
        blackboard: crate::blackboard::BlackboardState::default(),
        offline: crate::offline::OfflineState::default(),
        engine: crate::harness_engine::EngineRuntimeState::default(),
        ecosystem: crate::local_engines::EcosystemState::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    };
    Env { _dir: dir, db: state.db.clone(), app: crate::api::build_router(state) }
}

fn new_session(e: &Env) -> String {
    e.db.create_session("metrics-test", "local_only", "qwen3", "ollama", "Auto", "Standard", "native")
        .unwrap()
        .id
}

fn seed_turns(e: &Env, sid: &str, count: usize, repeat: usize) {
    for i in 0..count {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        let text = format!("{MARKER_MSG} turn-{i} {}", "payload-word ".repeat(repeat));
        e.db.append_event(sid, role, role, "message", json!({ "text": text }), false)
            .unwrap();
    }
}

async fn get_raw(app: &Router, uri: &str, token: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 4 * 1024 * 1024).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn empty_session_returns_zeroed_reconciled_metrics() {
    let e = env();
    let sid = new_session(&e);

    let m = summarize_session(&e.db, &sid).unwrap();
    assert_eq!(
        m,
        CompactionMetrics {
            session_id: sid.clone(),
            total_snapshots: 0,
            active_snapshots: 0,
            restored_snapshots: 0,
            total_events_compacted: 0,
            total_blobs_stored: 0,
            total_bytes_offloaded: 0,
            snapshots_with_token_counts: 0,
            tokens_before_total: 0,
            tokens_after_total: 0,
            tokens_saved_total: 0,
            compression_ratio: None,
            edited_summaries_count: 0,
            reconciled: true,
        }
    );

    let (status, body) = get_raw(&e.app, &format!("/api/sessions/{sid}/context/compaction-metrics"), ROOT).await;
    assert_eq!(status, StatusCode::OK);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["session_id"], sid);
    assert_eq!(v["compression_ratio"], Value::Null);
    assert_eq!(v["reconciled"], true);
}

#[tokio::test]
async fn compacted_session_reports_honest_metrics_without_content_leak() {
    let e = env();
    let sid = new_session(&e);
    seed_turns(&e, &sid, 12, 80);

    let compacted = maybe_compact(&e.db, &sid, &CompactOptions::new(4096, 0.5, true))
        .unwrap()
        .expect("compaction should run");

    let (status, body) = get_raw(&e.app, &format!("/api/sessions/{sid}/context/compaction-metrics"), ROOT).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains(MARKER_MSG), "plaintext message leaked into metrics response: {body}");
    assert!(!body.contains("payload-word"), "message payload leaked into metrics response: {body}");
    assert!(!body.contains("Extractive summary"), "summary text leaked into metrics response: {body}");

    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["total_snapshots"], 1);
    assert_eq!(v["active_snapshots"], 1);
    assert_eq!(v["restored_snapshots"], 0);
    assert_eq!(v["total_events_compacted"], compacted.events_compacted as u64);
    assert_eq!(v["total_blobs_stored"], compacted.blob_ids.len() as u64);
    assert_eq!(v["total_bytes_offloaded"], compacted.bytes_offloaded as u64);
    assert_eq!(v["snapshots_with_token_counts"], 1);
    assert_eq!(v["tokens_before_total"], compacted.tokens_before);
    assert_eq!(v["tokens_after_total"], compacted.tokens_after);
    assert_eq!(v["tokens_saved_total"], compacted.tokens_before - compacted.tokens_after);
    assert_eq!(v["edited_summaries_count"], 0);
    assert_eq!(v["reconciled"], true);

    let ratio = v["compression_ratio"].as_f64().expect("compression_ratio should be present");
    let expected = compacted.tokens_after as f64 / compacted.tokens_before as f64;
    assert!((ratio - expected).abs() < 1e-9);
}

#[tokio::test]
async fn owner_edited_summary_increments_edited_count_and_stays_reconciled() {
    let e = env();
    let sid = new_session(&e);
    seed_turns(&e, &sid, 10, 40);
    let compacted = maybe_compact(&e.db, &sid, &CompactOptions::new(4096, 0.5, true))
        .unwrap()
        .expect("compaction should run");

    let owner = Principal::Owner(OwnerPrincipal { session_id: Some(sid.clone()) });
    offload::edit_compaction_summary(&e.db, &compacted.snapshot_id, Some(&sid), MARKER_EDIT, &owner).unwrap();

    let (status, body) = get_raw(&e.app, &format!("/api/sessions/{sid}/context/compaction-metrics"), ROOT).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains(MARKER_EDIT), "edited summary text leaked into metrics response: {body}");
    assert!(!body.contains(MARKER_MSG), "plaintext message leaked into metrics response: {body}");

    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["edited_summaries_count"], 1);
    assert_eq!(v["active_snapshots"], 1);
    assert_eq!(v["reconciled"], true);
}

#[tokio::test]
async fn restored_snapshot_counts_as_restored_and_reconciles() {
    let e = env();
    let sid = new_session(&e);
    seed_turns(&e, &sid, 10, 40);
    let compacted = maybe_compact(&e.db, &sid, &CompactOptions::new(4096, 0.5, true))
        .unwrap()
        .expect("compaction should run");

    let owner = Principal::Owner(OwnerPrincipal { session_id: Some(sid.clone()) });
    offload::restore(&e.db, &compacted.snapshot_id, &owner).unwrap();

    let m = summarize_session(&e.db, &sid).unwrap();
    assert_eq!(m.total_snapshots, 1);
    assert_eq!(m.active_snapshots, 0);
    assert_eq!(m.restored_snapshots, 1);
    assert_eq!(m.total_events_compacted, 0);
    assert_eq!(m.edited_summaries_count, 0);
    assert_eq!(m.reconciled, true);
    // Blobs are append-only and stay recorded even after restore.
    assert_eq!(m.total_blobs_stored, compacted.blob_ids.len() as u64);
    assert_eq!(m.total_bytes_offloaded, compacted.bytes_offloaded as u64);
}

#[tokio::test]
async fn mismatched_events_compacted_sets_reconciled_false() {
    let e = env();
    let sid = new_session(&e);
    seed_turns(&e, &sid, 10, 40);
    let compacted = maybe_compact(&e.db, &sid, &CompactOptions::new(4096, 0.5, true))
        .unwrap()
        .expect("compaction should run");

    // Corrupt `events_compacted` in the active summary event payload.
    e.db.with_conn(|c| {
        let sev_id: String = c.query_row(
            "SELECT summary_event_id FROM compaction_snapshots WHERE id = ?1",
            params![compacted.snapshot_id],
            |r| r.get(0),
        )?;
        let raw: String = c.query_row(
            "SELECT payload_json FROM events WHERE id = ?1",
            params![sev_id],
            |r| r.get(0),
        )?;
        let mut p: Value = serde_json::from_str(&raw)?;
        p["events_compacted"] = json!(compacted.events_compacted + 99);
        c.execute(
            "UPDATE events SET payload_json = ?1 WHERE id = ?2",
            params![p.to_string(), sev_id],
        )?;
        Ok(())
    })
    .unwrap();

    let m = summarize_session(&e.db, &sid).unwrap();
    assert_eq!(m.active_snapshots, 1);
    assert_eq!(m.reconciled, false);
}

#[tokio::test]
async fn non_owner_agent_token_is_forbidden() {
    let e = env();
    let sid = new_session(&e);
    let req = Request::builder()
        .method("POST")
        .uri("/api/principals/agents")
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {ROOT}"))
        .header("content-type", "application/json")
        .body(Body::from(json!({ "agent_id": "coder", "session_id": sid, "caps": [] }).to_string()))
        .unwrap();
    let res = e.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    let agent = v["token"].as_str().unwrap().to_string();

    let (status, _) = get_raw(
        &e.app,
        &format!("/api/sessions/{sid}/context/compaction-metrics"),
        &agent,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn unknown_session_returns_not_found() {
    let e = env();
    let (status, _) = get_raw(
        &e.app,
        "/api/sessions/does-not-exist/context/compaction-metrics",
        ROOT,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn multi_round_compaction_does_not_double_count_retired_edited_summary() {
    let e = env();
    let sid = new_session(&e);
    seed_turns(&e, &sid, 10, 40);

    let first = maybe_compact(&e.db, &sid, &CompactOptions::new(4096, 0.5, true))
        .unwrap()
        .expect("first compaction should run");
    let owner = Principal::Owner(OwnerPrincipal { session_id: Some(sid.clone()) });
    offload::edit_compaction_summary(&e.db, &first.snapshot_id, Some(&sid), MARKER_EDIT, &owner).unwrap();
    assert_eq!(summarize_session(&e.db, &sid).unwrap().edited_summaries_count, 1);

    // Add more turns and run a second compaction that folds the first edited summary in.
    seed_turns(&e, &sid, 8, 40);
    let second = maybe_compact(&e.db, &sid, &CompactOptions::new(4096, 0.5, true))
        .unwrap()
        .expect("second compaction should run");

    let after_fold = summarize_session(&e.db, &sid).unwrap();
    assert_eq!(after_fold.active_snapshots, 2);
    assert_eq!(after_fold.edited_summaries_count, 0, "retired edited summary must not be counted");
    assert_eq!(after_fold.reconciled, true);

    // Edit the new active summary: only the active one should be counted.
    offload::edit_compaction_summary(&e.db, &second.snapshot_id, Some(&sid), MARKER_EDIT, &owner).unwrap();
    let after_second_edit = summarize_session(&e.db, &sid).unwrap();
    assert_eq!(after_second_edit.active_snapshots, 2);
    assert_eq!(after_second_edit.edited_summaries_count, 1);
    assert_eq!(after_second_edit.reconciled, true);
}

#[tokio::test]
async fn unknown_format_and_zero_member_v2_snapshot_report_unreconciled() {
    // Unknown non-null format.
    let e1 = env();
    let sid1 = new_session(&e1);
    e1.db
        .with_conn(|c| {
            c.execute(
                "INSERT INTO compaction_snapshots (id, session_id, through_seq, summary_json, undone, created_at, format)
                 VALUES ('snap-unknown-fmt', ?1, 0, '{}', 0, '2026-01-01T00:00:00Z', 'v99')",
                params![sid1],
            )?;
            Ok(())
        })
        .unwrap();
    let m1 = summarize_session(&e1.db, &sid1).unwrap();
    assert_eq!(m1.active_snapshots, 1);
    assert_eq!(m1.reconciled, false);

    // 0-member v2 snapshot whose summary claims 0 events and 0 blobs.
    let e2 = env();
    let sid2 = new_session(&e2);
    let sev = e2
        .db
        .append_event(
            &sid2,
            "system",
            "auto_compactor",
            "compaction_summary",
            json!({
                "snapshot_id": "snap-empty-v2",
                "events_compacted": 0,
                "blob_ids": [],
                "tokens_before": 100,
                "tokens_after": 10,
                "text": MARKER_MSG,
            }),
            false,
        )
        .unwrap();
    e2.db
        .with_conn(|c| {
            c.execute(
                "INSERT INTO compaction_snapshots (id, session_id, through_seq, summary_json, undone, created_at, format, summary_event_id)
                 VALUES ('snap-empty-v2', ?1, 0, '{}', 0, '2026-01-01T00:00:00Z', 'v2', ?2)",
                params![sid2, sev.id],
            )?;
            Ok(())
        })
        .unwrap();
    let m2 = summarize_session(&e2.db, &sid2).unwrap();
    assert_eq!(m2.active_snapshots, 1);
    assert_eq!(m2.reconciled, false);
}

#[tokio::test]
async fn db_error_returns_500_without_leaking_details() {
    let e = env();
    let sid = new_session(&e);
    e.db.with_conn(|c| {
        c.execute_batch("DROP TABLE compaction_snapshots;")?;
        Ok(())
    })
    .unwrap();

    let (status, body) = get_raw(
        &e.app,
        &format!("/api/sessions/{sid}/context/compaction-metrics"),
        ROOT,
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!body.contains("compaction_snapshots"), "SQL table name leaked: {body}");
    assert!(!body.contains("no such table"), "SQL error message leaked: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"], "Could not read the context records.");
}
