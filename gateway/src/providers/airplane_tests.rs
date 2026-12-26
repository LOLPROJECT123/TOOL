//! Airplane Mode or the Local Only lock turned on between the first look and
//! the send. Every server here is a stand-in on this computer.
use super::keychain::MemoryFallbackKeychain;
use super::known_value_tests::{history_of, msg, request, stand_in, turn};
use super::replay::ReplayHistory;
use super::*;
use crate::db::Database;
use crate::privacy::{AIRPLANE_SETTING_KEY, LOCK_SETTING_KEY};
use serde_json::json;
use std::sync::{Arc, Mutex};

/// Each switch and the name its refusals carry.
const SWITCHES: [(&str, &str); 2] = [(AIRPLANE_SETTING_KEY, "Airplane Mode"), (LOCK_SETTING_KEY, "Local Only")];

fn database() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("p.db")).unwrap();
    (dir, db)
}

fn switch_on(db: &Database, key: &str) {
    db.set_setting(key, &json!({ "enabled": true }), true).unwrap();
}

/// A real reservation, so that the request is bound to `db`.
fn permit(db: &Database, req: &GenerationRequest, history: &ReplayHistory) -> crate::spend::Permit {
    if req.provider == "claude" {
        let price = crate::spend::prices::PriceRow {
            provider: "claude".into(),
            model_pattern: req.model_id.clone(),
            match_kind: "exact".into(),
            input_per_m: 1.0,
            output_per_m: 2.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        };
        crate::spend::prices::upsert(db, price).unwrap();
    }
    let run = crate::spend::Run::start("owner", crate::spend::RunLimits::from_env().unwrap());
    crate::spend::reserve_with_history(db, &run, req, history).unwrap_or_else(|e| panic!("{e}"))
}

/// Turns `key` on at the `nth` second look.
fn turn_on_at(db: &Database, key: &'static str, nth: usize) {
    let (db, looks) = (db.clone(), std::cell::Cell::new(0));
    set_test_before_send(Some(Box::new(move || {
        looks.set(looks.get() + 1);
        if looks.get() == nth {
            switch_on(&db, key);
        }
    })));
}

async fn send(req: &GenerationRequest, permit: &crate::spend::Permit, history: &ReplayHistory) -> Result<CompletionOutcome> {
    let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
    vault.set_key(&req.provider, "sk-test-not-real-airplane".into());
    generate_completion_with_replay(req, permit, history, &vault, true, 0.0).await
}

/// Every reservation was released: nothing is owed for what was not sent.
fn all_released(db: &Database) {
    let rows: Vec<(String, String)> = db
        .with_conn(|c| {
            let mut q = c.prepare("SELECT status, COALESCE(price_source, '') FROM spend_ledger")?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap();
    assert!(!rows.is_empty(), "nothing was reserved");
    for row in rows {
        assert_eq!(row, ("settled".to_string(), "not sent".to_string()));
    }
}

fn refused_naming(sent: Result<CompletionOutcome>, name: &str, seen: &Mutex<Vec<String>>, requests: usize) {
    set_test_before_send(None);
    let why = sent.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(why.contains(name), "{why}");
    assert_eq!(seen.lock().unwrap().len(), requests, "requests that reached the provider");
}

#[tokio::test]
async fn turned_on_after_the_first_look_nothing_is_sent_and_nothing_is_owed() {
    for (i, (key, name)) in SWITCHES.into_iter().enumerate() {
        let (_dir, db) = database();
        let (base, seen) = stand_in(Vec::new()).await;
        let model = format!("claude-airplane-send-{i}");
        set_test_base_url(&model, Some(base));
        let req = request("claude", &model, None, vec![msg("user", "hi")]);
        let history = ReplayHistory::default();
        let permit = permit(&db, &req, &history);
        turn_on_at(&db, key, 1);
        let sent = send(&req, &permit, &history).await;
        drop(permit);
        refused_naming(sent, name, &seen, 0);
        all_released(&db);
    }
}

#[tokio::test]
async fn turned_on_before_the_claude_resend_there_is_no_second_request() {
    for (i, (key, name)) in SWITCHES.into_iter().enumerate() {
        let (_dir, db) = database();
        let refusal = json!({ "error": { "message": "thinking blocks are bound to a different conversation" } }).to_string();
        let answer = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{refusal}",
            refusal.len()
        );
        let (base, seen) = stand_in(vec![answer]).await;
        let model = format!("claude-airplane-resend-{i}");
        set_test_base_url(&model, Some(base));
        let messages = vec![msg("user", "q1"), msg("assistant", "one"), msg("user", "q2")];
        let req = request("claude", &model, None, messages);
        let history = history_of(&req, &[turn("clean", "one")]);
        let permit = permit(&db, &req, &history);
        // The first look before the first send, the second before the resend.
        turn_on_at(&db, key, 2);
        let sent = send(&req, &permit, &history).await;
        refused_naming(sent, name, &seen, 1);
    }
}

/// An Ollama request to a stand-in under `name`, which counts as another
/// computer. It keeps every request that comes, the engine's checks too.
async fn elsewhere(name: &str) -> (GenerationRequest, Arc<Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let mut part = [0u8; 4096];
            let n = s.read(&mut part).await.unwrap_or(0);
            log.lock().unwrap().push(String::from_utf8_lossy(&part[..n]).to_string());
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await;
            let _ = s.shutdown().await;
        }
    });
    net::test_names::set(name, &[&["127.0.0.1"]]);
    let endpoint = format!("http://{name}:{port}/v1");
    (request("ollama", "m", Some(endpoint), vec![msg("user", "hi")]), seen)
}

fn blocked(started: LocalStreamStart, name: &str) {
    set_test_before_send(None);
    match started {
        LocalStreamStart::Blocked(why) => assert!(why.contains(name), "{why}"),
        LocalStreamStart::Failed(e) => panic!("failed, not blocked: {e}"),
        LocalStreamStart::Sent { .. } => panic!("sent"),
    }
}

#[tokio::test]
async fn turned_on_after_the_first_look_no_stream_is_started_on_another_computer() {
    for (i, (key, name)) in SWITCHES.into_iter().enumerate() {
        let (_dir, db) = database();
        let (req, seen) = elsewhere(&format!("airplane-stream-{i}.local")).await;
        let permit = permit(&db, &req, &ReplayHistory::default());
        turn_on_at(&db, key, 1);
        blocked(start_local_stream(&req, &permit).await, name);
        let words = seen.lock().unwrap().iter().any(|r| r.contains("/chat"));
        assert!(!words, "the words were sent: {:?}", seen.lock().unwrap());
        drop(permit);
        all_released(&db);
    }
}

#[tokio::test]
async fn turned_on_while_the_name_is_looked_up_the_other_computer_is_not_asked_anything() {
    for streamed in [false, true] {
        let (_dir, db) = database();
        let name = format!("airplane-lookup-{streamed}.local");
        let (req, seen) = elsewhere(&name).await;
        let permit = permit(&db, &req, &ReplayHistory::default());
        let on = db.clone();
        net::test_names::on_look_up(&name, Box::new(move || switch_on(&on, AIRPLANE_SETTING_KEY)));
        if streamed {
            blocked(start_local_stream(&req, &permit).await, "Airplane Mode");
        } else {
            refused_naming(send(&req, &permit, &ReplayHistory::default()).await, "Airplane Mode", &seen, 0);
        }
        assert_eq!(net::test_names::look_ups(&name), 1);
        assert!(seen.lock().unwrap().is_empty(), "the other computer was asked");
    }
}

#[tokio::test]
async fn on_from_the_start_the_name_is_not_even_looked_up() {
    for streamed in [false, true] {
        let (_dir, db) = database();
        let name = format!("airplane-unasked-{streamed}.local");
        let (req, seen) = elsewhere(&name).await;
        let permit = permit(&db, &req, &ReplayHistory::default());
        switch_on(&db, AIRPLANE_SETTING_KEY);
        if streamed {
            blocked(start_local_stream(&req, &permit).await, "Airplane Mode");
        } else {
            refused_naming(send(&req, &permit, &ReplayHistory::default()).await, "Airplane Mode", &seen, 0);
        }
        assert_eq!(net::test_names::look_ups(&name), 0);
    }
}

#[tokio::test]
async fn a_level_that_refuses_by_itself_is_named_here_too() {
    let (_dir, db) = database();
    let mut req = request("claude", "claude-airplane-own", None, vec![msg("user", "hi")]);
    req.privacy_class = "self_hosted".into();
    let history = ReplayHistory::default();
    let permit = permit(&db, &req, &history);
    switch_on(&db, AIRPLANE_SETTING_KEY);
    let why = send(&req, &permit, &history).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(why.contains("My own computers") && !why.contains("Airplane Mode"), "{why}");
}
