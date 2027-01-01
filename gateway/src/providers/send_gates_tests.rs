//! `cleared_to_send` on its own: Local Only turned on between its gates. The
//! server is a stand-in on this computer.
use super::known_value_tests::{msg, request};
use super::replay::ReplayHistory;
use super::*;
use crate::db::Database;
use crate::privacy::LOCK_SETTING_KEY;
use std::sync::{Arc, Mutex};

/// Turns Local Only on in the step named, or in none.
struct Switch<'a> {
    db: &'a Database,
    before_gate: bool,
    after_gate: bool,
}

impl Switch<'_> {
    fn on(&self, now: bool) {
        if now {
            self.db.set_setting(LOCK_SETTING_KEY, &serde_json::json!({ "enabled": true }), true).unwrap();
        }
    }
}

impl OwnSteps for Switch<'_> {
    fn before_gate(&mut self, _: &GenerationRequest) -> Result<()> {
        self.on(self.before_gate);
        Ok(())
    }

    fn after_gate(&mut self, _: &GenerationRequest) -> Result<()> {
        self.on(self.after_gate);
        Ok(())
    }

    fn added_tokens(&self, _: &GenerationRequest) -> u64 {
        0
    }
}

/// Keeps the text each step is given, and may refuse after the gate.
#[derive(Default)]
struct Looks {
    seen: Vec<String>,
    refuse: bool,
}

impl OwnSteps for Looks {
    fn before_gate(&mut self, req: &GenerationRequest) -> Result<()> {
        self.seen.push(req.messages[0].content.clone());
        Ok(())
    }

    fn after_gate(&mut self, req: &GenerationRequest) -> Result<()> {
        self.seen.push(req.messages[0].content.clone());
        if self.refuse {
            return Err(anyhow!("this step refuses"));
        }
        Ok(())
    }

    fn added_tokens(&self, _: &GenerationRequest) -> u64 {
        0
    }
}

#[tokio::test]
async fn after_the_gate_a_step_sees_the_redacted_text_and_its_refusal_sends_nothing() {
    // Made here, so that no file holds something shaped like a token.
    let token = format!("ghp_{}", "A1b2".repeat(9));
    for refuse in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("p.db")).unwrap();
        let (port, asked) = stand_in().await;
        let endpoint = format!("http://127.0.0.1:{port}/v1");
        let req = request("ollama", "m", Some(endpoint), vec![msg("user", &format!("key {token}"))]);
        let history = ReplayHistory::default();
        let run = crate::spend::Run::start("owner", crate::spend::RunLimits::from_env().unwrap());
        let permit = crate::spend::reserve_with_history(&db, &run, &req, &history).unwrap_or_else(|e| panic!("{e}"));
        let mut steps = Looks { refuse, ..Default::default() };
        let cleared = cleared_to_send(&req, &permit, &history, &mut steps).await;
        assert!(steps.seen[0].contains(&token), "before the gate");
        assert!(!steps.seen[1].contains(&token), "after the gate");
        if refuse {
            assert_eq!(cleared.err().map(|e| e.to_string()).unwrap_or_default(), "this step refuses");
            assert!(!permit.was_sent());
            assert!(asked.lock().unwrap().is_empty(), "the engine was asked");
            drop(permit);
            let row: (String, String) = db
                .with_conn(|c| {
                    Ok(c.query_row("SELECT status, price_source FROM spend_ledger", [], |r| Ok((r.get(0)?, r.get(1)?)))?)
                })
                .unwrap();
            assert_eq!(row, ("settled".to_string(), "not sent".to_string()));
        } else {
            let cleared = cleared.unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(cleared.request().messages[0].content, steps.seen[1]);
        }
    }
}

/// An engine on this computer may still be sent to, so the request goes on:
/// at the level now in force, which later steps read (saved reasoning is
/// marked Local Only by it).
#[tokio::test]
async fn local_only_turned_on_on_the_way_is_the_level_let_out() {
    for place in ["before-gate", "after-gate"] {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("p.db")).unwrap();
        let (port, _) = stand_in().await;
        let endpoint = format!("http://127.0.0.1:{port}/v1");
        let req = request("ollama", "m", Some(endpoint), vec![msg("user", "hi")]);
        assert_ne!(req.privacy_class, "local_only");
        let history = ReplayHistory::default();
        let run = crate::spend::Run::start("owner", crate::spend::RunLimits::from_env().unwrap());
        let permit = crate::spend::reserve_with_history(&db, &run, &req, &history).unwrap_or_else(|e| panic!("{e}"));
        let mut steps = Switch { db: &db, before_gate: place == "before-gate", after_gate: place == "after-gate" };
        let cleared = cleared_to_send(&req, &permit, &history, &mut steps).await.unwrap_or_else(|e| panic!("{place}: {e}"));
        assert_eq!(cleared.request().privacy_class, "local_only", "{place}");
        assert!(replay::target_for(cleared.request(), "").local_only, "{place}");
    }
}

/// A stand-in that keeps what it is asked and answers `{}`.
async fn stand_in() -> (u16, Arc<Mutex<Vec<String>>>) {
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
    (port, seen)
}

#[tokio::test]
async fn local_only_turned_on_between_the_gates_stops_the_request() {
    // Where the lock is turned on: nowhere, before the egress gate, after it,
    // or at the last look.
    for place in ["never", "before-gate", "after-gate", "last-look"] {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("p.db")).unwrap();
        let (port, seen) = stand_in().await;
        // A name that counts as another computer.
        let name = format!("send-gates-{place}.local");
        net::test_names::set(&name, &[&["127.0.0.1"]]);
        let endpoint = format!("http://{name}:{port}/v1");
        let req = request("ollama", "m", Some(endpoint), vec![msg("user", "hi")]);
        let history = ReplayHistory::default();
        let run = crate::spend::Run::start("owner", crate::spend::RunLimits::from_env().unwrap());
        let permit = crate::spend::reserve_with_history(&db, &run, &req, &history).unwrap_or_else(|e| panic!("{e}"));
        if place == "last-look" {
            let db = db.clone();
            set_test_before_send(Some(Box::new(move || {
                db.set_setting(LOCK_SETTING_KEY, &serde_json::json!({ "enabled": true }), true).unwrap();
            })));
        }
        let mut steps = Switch { db: &db, before_gate: place == "before-gate", after_gate: place == "after-gate" };
        let cleared = cleared_to_send(&req, &permit, &history, &mut steps).await;
        set_test_before_send(None);
        if place == "never" {
            let cleared = cleared.unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(cleared.request().privacy_class, req.privacy_class);
            assert!(cleared.route().is_some() && permit.was_sent());
        } else {
            let why = cleared.err().map(|e| e.to_string()).unwrap_or_default();
            assert!(why.contains("Local Only"), "{place}: {why}");
            assert!(!permit.was_sent(), "{place}");
            // Only the last look comes after the engine was asked about the model.
            let asked = seen.lock().unwrap();
            assert_eq!(asked.is_empty(), place != "last-look", "{place}: {asked:?}");
        }
    }
}
