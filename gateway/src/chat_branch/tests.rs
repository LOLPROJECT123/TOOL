//! `/branch` through the real router. No model is called.

use super::*;
use crate::btw::tests::{call, env, Env, ROOT};
use crate::principal::{DeviceScope, IssueAgent, IssueDevice, OwnerPrincipal, Principal};
use std::time::Duration;

fn chat(e: &Env) -> String {
    e.db.create_session("Trip plan", "local_only", "qwen3", "ollama", "Auto", "Simple", "native").unwrap().id
}

fn say(e: &Env, sid: &str, who: &str, text: &str) -> String {
    e.db.append_event(sid, who, "x", "message", json!({ "text": text }), false).unwrap().id
}

fn talk(e: &Env, n: usize) -> String {
    let sid = chat(e);
    for i in 0..n {
        say(e, &sid, if i % 2 == 0 { "user" } else { "assistant" }, &format!("turn {i}"));
    }
    sid
}

async fn branch(e: &Env, sid: &str, body: Value) -> (StatusCode, Value) {
    call(&e.app, "POST", &format!("/api/sessions/{sid}/branch"), ROOT, Some(body)).await
}

async fn copy_of(e: &Env, sid: &str) -> (String, Value) {
    let (st, v) = branch(e, sid, json!({})).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    (v["branch_id"].as_str().unwrap().to_string(), v)
}

fn texts(e: &Env, sid: &str) -> Vec<String> {
    e.db.list_events_since(sid, 0)
        .unwrap()
        .into_iter()
        .filter(|v| v.event_type == "message")
        .map(|v| v.payload["text"].as_str().unwrap_or("").to_string())
        .collect()
}

/// What a model would be sent for the chat.
fn prompt(e: &Env, sid: &str) -> Vec<String> {
    crate::runtime::compile_context_for_replay(&e.db, sid, 16384, 0.75, false)
        .unwrap()
        .0
        .into_iter()
        .map(|m| m.content)
        .collect()
}

fn run(e: &Env, sql: &str) {
    e.db.with_conn(|c| Ok(c.execute_batch(sql)?)).unwrap();
}

fn count(e: &Env, sql: &str) -> i64 {
    e.db.with_conn(|c| Ok(c.query_row(sql, [], |r| r.get(0))?)).unwrap()
}

fn text_of(e: &Env, sql: &str) -> String {
    e.db.with_conn(|c| Ok(c.query_row(sql, [], |r| r.get(0))?)).unwrap()
}

fn chats(e: &Env) -> i64 {
    count(e, "SELECT COUNT(*) FROM sessions")
}

fn chain_holds(e: &Env, sid: &str) {
    let events = e.db.with_conn(|c| Ok(read_events(c, sid).map_err(|r| r.1))).unwrap();
    assert!(events.is_ok(), "{:?}", events.err());
}

async fn tuck(e: &Env, sid: &str) -> String {
    let (st, v) = call(&e.app, "POST", &format!("/api/sessions/{sid}/compact"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v["compaction"]["snapshot_id"].as_str().unwrap().to_string()
}

async fn put_back(e: &Env, snapshot: &str) -> (StatusCode, Value) {
    call(&e.app, "POST", &format!("/api/compaction/{snapshot}/undo"), ROOT, None).await
}

/// The put-back ids of the chat's summaries, oldest first.
fn summaries(e: &Env, sid: &str) -> Vec<String> {
    e.db.list_events_since(sid, 0)
        .unwrap()
        .iter()
        .filter(|v| v.event_type == "compaction_summary")
        .filter_map(|v| v.payload["snapshot_id"].as_str().map(String::from))
        .collect()
}

#[test]
fn branch_is_a_command_with_fork_as_its_other_name() {
    for word in ["branch", "fork"] {
        assert_eq!(crate::commands::lookup(word).map(|c| (c.name, c.takes_args)), Some(("branch", true)));
    }
}

#[tokio::test]
async fn the_copy_holds_the_records_in_order_under_a_chain_of_its_own() {
    let e = env();
    let sid = chat(&e);
    say(&e, &sid, "user", "one");
    e.db.append_event(&sid, "assistant", "m", "message", json!({
        "text": "two", "provider": "ollama", "model": "m", "has_reasoning": true,
        "metrics": { "est_cost_usd": 1.5, "cut_off": true }
    }), false).unwrap();
    e.db.append_event(&sid, "user", "owner", "message", json!({ "text": "keep me", "queue_item": "q1" }), true).unwrap();
    e.db.append_event(&sid, "tool", "bash", "tool_output", json!({ "tool": "bash", "text": "ok", "run_id": "r1" }), false).unwrap();
    let before = e.db.list_events_since(&sid, 0).unwrap();

    let (bid, v) = copy_of(&e, &sid).await;
    let copy = e.db.list_events_since(&bid, 0).unwrap();
    let kept = |l: &[crate::db::EventRecord]| {
        l.iter().map(|v| (v.seq, v.ts.clone(), v.event_type.clone(), v.pinned, v.payload["text"].clone())).collect::<Vec<_>>()
    };
    assert_eq!(kept(&copy), kept(&before));
    assert_eq!(copy[1].payload, json!({ "text": "two", "provider": "ollama", "model": "m", "cut_off": true }));
    assert_eq!(copy[2].payload, json!({ "text": "keep me" }));
    assert_eq!(copy[3].payload, json!({ "text": "ok", "tool": "bash" }));
    assert!(copy.iter().zip(&before).all(|(c, p)| c.id != p.id && c.hash != p.hash));
    chain_holds(&e, &bid);
    assert_eq!(e.db.list_events_since(&sid, 0).unwrap().len(), 4);
    assert_eq!(v["fork_at_event_index"], 4);
    assert_eq!(v["session"]["title"], "Branch of Trip plan");
    assert_eq!(v["session"]["privacy_class"], "local_only");
    assert_eq!((v["session"]["provider"].as_str(), v["session"]["model_id"].as_str()), (Some("ollama"), Some("qwen3")));
    assert_eq!(v["notes"], json!([]));
}

#[tokio::test]
async fn what_was_set_for_the_chat_comes_along() {
    let e = env();
    let sid = talk(&e, 2);
    run(&e, &format!("UPDATE sessions SET workspace_id = 'w2' WHERE id = '{sid}'"));
    e.db.with_conn(|c| Ok(crate::autocompact::store::effective(c, &sid)?)).unwrap();
    run(&e, &format!("INSERT INTO autocompact_settings (session_id, enabled, limit_tokens, paused) VALUES ('{sid}', 1, 4000, 1)"));
    run(&e, &format!("INSERT INTO memory_chat_privacy (session_id, class, updated_at) VALUES ('{sid}', 'local_only', 7)"));
    e.db.set_setting(&format!("model_picker.pin.{sid}"), &json!({ "provider": "ollama", "model_id": "picked" }), true).unwrap();
    for (name, state) in [("tidy", "approved"), ("draft", "candidate")] {
        run(&e, &format!(
            "INSERT INTO skill_pack_versions (id, name, version_no, description, source_repo, source_path, commit_sha,
                 license, license_basis, content_sha256, scan_version, findings_json, findings_sha256, blocked, state,
                 imported_by, created_at)
             VALUES ('v-{name}', '{name}', 1, 'd', 'r', 'p', 'c', 'MIT', 'file', 'h', 1, '[]', 'h', 0, '{state}', 'owner', 'now');
             INSERT INTO skill_packs (name, active_version_id) VALUES ('{name}', 'v-{name}');
             INSERT INTO skill_pack_sessions (session_id, name, last_result, last_at) VALUES ('{sid}', '{name}', 'ran', 'then');"
        ));
    }
    let (bid, _) = copy_of(&e, &sid).await;
    assert_eq!(text_of(&e, &format!("SELECT workspace_id FROM sessions WHERE id = '{bid}'")), "w2");
    assert_eq!(
        text_of(&e, &format!("SELECT enabled || ' ' || limit_tokens || ' ' || paused FROM autocompact_settings WHERE session_id = '{bid}'")),
        "1 4000 1"
    );
    assert_eq!(text_of(&e, &format!("SELECT class FROM memory_chat_privacy WHERE session_id = '{bid}'")), "local_only");
    assert!(text_of(&e, &format!("SELECT value_json FROM settings WHERE key = 'model_picker.pin.{bid}'")).contains("picked"));
    assert_eq!(
        text_of(&e, &format!("SELECT CAST(COUNT(*) AS TEXT) FROM skill_pack_sessions WHERE session_id = '{bid}'")),
        "0"
    );
}

#[tokio::test]
async fn a_tucked_away_chat_keeps_its_summary_and_puts_back_in_the_copy_only() {
    let e = env();
    let sid = talk(&e, 10);
    let first = tuck(&e, &sid).await;
    for i in 10..20 {
        say(&e, &sid, if i % 2 == 0 { "user" } else { "assistant" }, &format!("turn {i}"));
    }
    // The second summary folds the first one in.
    let second = tuck(&e, &sid).await;
    let (bid, _) = copy_of(&e, &sid).await;
    chain_holds(&e, &bid);
    assert_eq!(prompt(&e, &bid), prompt(&e, &sid));
    let copied = summaries(&e, &bid);
    assert_eq!(copied.len(), 2);
    assert!(!copied.contains(&first) && !copied.contains(&second));
    let flags = |s: &str| e.db.list_events_since(s, 0).unwrap().iter().map(|v| v.compacted).collect::<Vec<_>>();
    assert_eq!(flags(&bid), flags(&sid));
    // The first chat going away takes nothing from the copy.
    let parent_flags = flags(&sid);
    for snapshot in [&copied[1], &copied[0]] {
        let (st, v) = put_back(&e, snapshot).await;
        assert_eq!(st, StatusCode::OK, "{v}");
    }
    assert_eq!(flags(&sid), parent_flags, "the first chat was changed");
    let sent = prompt(&e, &bid);
    assert!((0..20).all(|i| sent.iter().any(|m| m.ends_with(&format!("turn {i}")))), "{sent:?}");
    chain_holds(&e, &bid);
}

#[tokio::test]
async fn a_copy_made_after_putting_back_is_sent_and_marked_like_the_chat() {
    let e = env();
    let sid = talk(&e, 10);
    tuck(&e, &sid).await;
    for i in 10..20 {
        say(&e, &sid, if i % 2 == 0 { "user" } else { "assistant" }, &format!("turn {i}"));
    }
    tuck(&e, &sid).await;
    let flags = |s: &str| e.db.list_events_since(s, 0).unwrap().iter().map(|v| v.compacted).collect::<Vec<_>>();
    let ids = summaries(&e, &sid);
    // The newest put back, then the older one too.
    for snapshot in [&ids[1], &ids[0]] {
        let (st, v) = put_back(&e, snapshot).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let (bid, _) = copy_of(&e, &sid).await;
        assert_eq!(prompt(&e, &bid), prompt(&e, &sid));
        assert_eq!(flags(&bid), flags(&sid));
        chain_holds(&e, &bid);
    }
}

#[tokio::test]
async fn stored_originals_in_the_copy_outlive_the_first_chat() {
    let e = env();
    let sid = talk(&e, 10);
    tuck(&e, &sid).await;
    let (bid, _) = copy_of(&e, &sid).await;
    run(&e, &format!("DELETE FROM sessions WHERE id = '{sid}'"));
    let (st, v) = put_back(&e, &summaries(&e, &bid)[0]).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["restored"]["events_restored"], 6);
}

#[tokio::test]
async fn branching_before_the_summary_leaves_the_messages_as_they_were() {
    let e = env();
    let sid = talk(&e, 10);
    tuck(&e, &sid).await;
    let (st, v) = branch(&e, &sid, json!({ "fork_at_event_index": 4 })).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let bid = v["branch_id"].as_str().unwrap();
    assert!(e.db.list_events_since(bid, 0).unwrap().iter().all(|v| !v.compacted));
    assert_eq!(prompt(&e, bid), ["turn 0", "turn 1", "turn 2", "turn 3"]);
    assert_eq!(count(&e, &format!("SELECT COUNT(*) FROM compaction_snapshots WHERE session_id = '{bid}'")), 0);
}

#[tokio::test]
async fn a_failure_part_way_leaves_no_new_chat() {
    let e = env();
    let sid = talk(&e, 10);
    tuck(&e, &sid).await;
    let before = chats(&e);
    run(&e, &format!(
        "CREATE TRIGGER stop_the_copy BEFORE INSERT ON events WHEN NEW.seq = 7 AND NEW.session_id <> '{sid}'
         BEGIN SELECT RAISE(ABORT, 'made to fail'); END;"
    ));
    let (st, v) = branch(&e, &sid, json!({})).await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
    assert_eq!(v["error"], "The chat could not be copied. Nothing was changed.");
    assert_eq!(chats(&e), before);
    for table in ["events", "context_blobs", "compaction_snapshots"] {
        assert_eq!(count(&e, &format!("SELECT COUNT(*) FROM {table} WHERE session_id <> '{sid}'")), 0, "{table}");
    }
}

#[tokio::test]
async fn a_log_that_does_not_check_out_is_not_copied() {
    let e = env();
    let sid = talk(&e, 4);
    run(&e, &format!("UPDATE events SET payload_json = '{{\"text\":\"changed\"}}' WHERE session_id = '{sid}' AND seq = 2"));
    let before = chats(&e);
    let (st, v) = branch(&e, &sid, json!({})).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("record #2"), "{v}");
    assert_eq!(chats(&e), before);
}

#[tokio::test]
async fn a_chat_made_stricter_while_the_copy_waits_gives_a_strict_copy() {
    let e = env();
    let sid = e.db.create_session("c", "api_ok", "m", "openai", "Auto", "Simple", "native").unwrap().id;
    say(&e, &sid, "user", "q");
    let gate = crate::chat_queue::lock(&e.state, &sid).await;
    let (app, path) = (e.app.clone(), format!("/api/sessions/{sid}/branch"));
    let asked = tokio::spawn(async move { call(&app, "POST", &path, ROOT, Some(json!({}))).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!asked.is_finished(), "a copy must wait for a send that is being prepared");
    run(&e, &format!("UPDATE sessions SET privacy_class = 'local_only' WHERE id = '{sid}'"));
    drop(gate);
    let (st, v) = asked.await.unwrap();
    assert_eq!(st, StatusCode::CREATED, "{v}");
    assert_eq!(v["session"]["privacy_class"], "local_only");
}

#[tokio::test]
async fn a_turn_that_is_being_answered_is_not_copied() {
    // A streamed reply is known to the run list, one that is not streamed by
    // the chat's status.
    for streamed in [true, false] {
        let e = env();
        let sid = talk(&e, 2);
        say(&e, &sid, "user", "still waiting");
        e.db.append_event(&sid, "tool", "bash", "tool_output", json!({ "tool": "bash", "text": "half" }), false).unwrap();
        if streamed {
            e.state.agents.runs.begin(&sid).unwrap();
        } else {
            e.db.update_session_status(&sid, "running").unwrap();
        }
        let (bid, v) = copy_of(&e, &sid).await;
        assert_eq!(texts(&e, &bid), ["turn 0", "turn 1"], "streamed: {streamed}");
        assert_eq!(e.db.list_events_since(&bid, 0).unwrap().len(), 2);
        assert_eq!(v["notes"], json!([BEING_ANSWERED]));
        assert_eq!(v["session"]["status"], "idle");

        // Once the reply is saved the turn is finished, run or no run.
        say(&e, &sid, "assistant", "done");
        let (bid, v) = copy_of(&e, &sid).await;
        assert_eq!(texts(&e, &bid), ["turn 0", "turn 1", "still waiting", "done"]);
        assert_eq!(v["notes"], json!([]));
    }
}

#[tokio::test]
async fn without_a_running_reply_the_last_message_is_copied() {
    let e = env();
    for status in ["error", "cancelled", "failed"] {
        let sid = talk(&e, 3);
        e.db.update_session_status(&sid, status).unwrap();
        let (bid, v) = copy_of(&e, &sid).await;
        assert_eq!(texts(&e, &bid), ["turn 0", "turn 1", "turn 2"], "{status}");
        assert_eq!(v["notes"], json!([]));
    }
}

#[tokio::test]
async fn other_records_stay_and_unknown_kinds_are_counted() {
    let e = env();
    let sid = talk(&e, 2);
    e.db.append_event(&sid, "user", "owner", "inbox_answer", json!({ "card_id": "c1", "answer": "yes" }), false).unwrap();
    e.db.append_event(&sid, "system", "x", "something_new", json!({ "approval_id": "a1" }), false).unwrap();
    say(&e, &sid, "user", "after");
    let (bid, v) = copy_of(&e, &sid).await;
    let kinds: Vec<_> = e.db.list_events_since(&bid, 0).unwrap().into_iter().map(|v| (v.seq, v.event_type)).collect();
    assert_eq!(kinds, [(1, "message".to_string()), (2, "message".into()), (5, "message".into())]);
    assert_eq!(v["left_out"], 1);
    assert_eq!(v["notes"], json!(["1 record of an unknown kind stayed in the first chat."]));
    chain_holds(&e, &bid);
    // A later message follows on.
    assert_eq!(e.db.append_event(&bid, "user", "owner", "message", json!({ "text": "n" }), false).unwrap().seq, 6);
}

#[tokio::test]
async fn notes_kept_for_the_first_chat_are_mentioned_once_and_not_copied() {
    let e = env();
    let sid = talk(&e, 2);
    let store = e.state.durable.memory_store();
    for text in ["likes trains", "likes boats"] {
        store.remember(crate::memory::NewMemory::note(crate::memory::MemoryScope::Session(sid.clone()), text)).unwrap();
    }
    let (bid, v) = copy_of(&e, &sid).await;
    assert_eq!(v["notes"], json!([NOTES_STAY]));
    assert_eq!(count(&e, &format!("SELECT COUNT(*) FROM memory_items WHERE scope_id = '{bid}'")), 0);
}

#[tokio::test]
async fn a_copy_has_no_costs_and_changes_none() {
    let e = env();
    let sid = talk(&e, 4);
    run(&e, &format!(
        "INSERT INTO usage_ledger (id, session_id, provider, model_id, residency, input_tokens, output_tokens, est_cost_usd, created_at)
         VALUES ('u1', '{sid}', 'openai', 'm', 'Third-party API', 10, 10, 0.5, '2026-01-01T00:00:00Z')"
    ));
    let tables = ["usage_ledger", "spend_ledger", "context_requests", "trace_spans", "audit_log", "egress_log"];
    let rows = || tables.map(|t| count(&e, &format!("SELECT COUNT(*) FROM {t}")));
    let before = rows();
    let (bid, _) = copy_of(&e, &sid).await;
    assert_eq!(rows(), before);
    assert_eq!(count(&e, &format!("SELECT COUNT(*) FROM usage_ledger WHERE session_id = '{bid}'")), 0);
}

#[tokio::test]
async fn only_the_owner_can_copy_a_chat() {
    let e = env();
    let sid = talk(&e, 2);
    let (agent, agent_token) = crate::principal::issue_agent(&e.db, &IssueAgent {
        agent_id: "helper".into(),
        session_id: sid.clone(),
        caps: vec![crate::principal::Cap::ToolsCall],
        max_sandbox_mode: None,
        ttl_minutes: None,
        max_calls: None,
        max_depth: None,
    })
    .unwrap();
    let (phone, phone_token) = crate::principal::issue_device(&e.db, &IssueDevice {
        name: "Phone".into(),
        scopes: vec![DeviceScope::ReadApprovals, DeviceScope::DecideApprovals],
        ttl_days: None,
    })
    .unwrap();
    let before = chats(&e);
    let path = format!("/api/sessions/{sid}/branch");
    for token in [&agent_token, &phone_token] {
        let (st, _) = call(&e.app, "POST", &path, token, Some(json!({}))).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }
    // The handler's own check, without the middleware in front of it.
    for who in [Principal::Agent(agent), Principal::Device(phone)] {
        let bare = routes().layer(axum::Extension(who)).with_state(e.state.clone());
        let (st, _) = call(&bare, "POST", &format!("/sessions/{sid}/branch"), "", Some(json!({}))).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }
    assert_eq!(chats(&e), before);
    let owner = Principal::Owner(OwnerPrincipal { session_id: None });
    let bare = routes().layer(axum::Extension(owner)).with_state(e.state.clone());
    let (st, _) = call(&bare, "POST", &format!("/sessions/{sid}/branch"), "", Some(json!({}))).await;
    assert_eq!(st, StatusCode::CREATED);
}

#[tokio::test]
async fn the_name_is_the_typed_one_or_made_from_the_title() {
    let e = env();
    let sid = talk(&e, 2);
    let title = |v: &Value| v["session"]["title"].as_str().unwrap().to_string();
    let (_, v) = branch(&e, &sid, json!({ "label": "  Other way 👩‍👧 " })).await;
    assert_eq!(title(&v), "Other way 👩‍👧");
    let (_, v) = branch(&e, &sid, json!({ "label": "é".repeat(200) })).await;
    assert_eq!(title(&v).chars().count(), 200);
    let before = chats(&e);
    for bad in ["é".repeat(201), "a\u{202E}b".into(), "a\u{200B}b".into(), "a\nb".into()] {
        let (st, v) = branch(&e, &sid, json!({ "label": bad })).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    }
    assert_eq!(chats(&e), before);
    let long = format!("a\u{202E}\n{}", "b".repeat(300));
    run(&e, &format!("UPDATE sessions SET title = '{long}' WHERE id = '{sid}'"));
    let (_, v) = branch(&e, &sid, json!({ "label": "   " })).await;
    assert_eq!(title(&v), format!("Branch of a{}", "b".repeat(189)));
}

#[tokio::test]
async fn a_place_that_cannot_be_branched_at_is_refused() {
    let e = env();
    let sid = talk(&e, 2);
    e.db.append_event(&sid, "tool", "bash", "tool_output", json!({ "tool": "bash", "text": "ok" }), false).unwrap();
    let before = chats(&e);
    for (at, word) in [(4, "past the end"), (2, "tool results")] {
        let (st, v) = branch(&e, &sid, json!({ "fork_at_event_index": at })).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"].as_str().unwrap().contains(word), "{v}");
    }
    assert_eq!(chats(&e), before);
    let (st, _) = branch(&e, "no-such-chat", json!({})).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

/// Prints the time, for the report.
#[tokio::test]
async fn five_thousand_records_are_copied() {
    let e = env();
    let sid = chat(&e);
    e.db.with_conn(|c| {
        c.execute_batch("BEGIN")?;
        for i in 0..5000 {
            let who = if i % 2 == 0 { "user" } else { "assistant" };
            let text = format!("turn {i} {}", "words ".repeat(100));
            crate::db::append_event_on(c, &sid, who, "x", "message", json!({ "text": text }), false)?;
        }
        Ok(c.execute_batch("COMMIT")?)
    })
    .unwrap();
    let began = std::time::Instant::now();
    let (bid, _) = copy_of(&e, &sid).await;
    let took = began.elapsed();
    eprintln!("copying 5,000 records took {} ms", took.as_millis());
    assert_eq!(count(&e, &format!("SELECT COUNT(*) FROM events WHERE session_id = '{bid}'")), 5000);
    // Far above what it takes, so that a loaded computer does not fail this;
    // it catches a copy whose time grows out of proportion.
    assert!(took < Duration::from_secs(60), "{took:?}");
}

#[tokio::test]
async fn the_owner_is_told_that_skills_are_off_in_the_copy() {
    let e = env();
    let sid = talk(&e, 1);
    let (_, v) = copy_of(&e, &sid).await;
    assert_eq!(v["notes"], json!([]), "no skill was on");

    run(&e, &format!("INSERT INTO skill_pack_sessions (session_id, name) VALUES ('{sid}', 'tidy')"));
    let (bid, v) = copy_of(&e, &sid).await;
    assert_eq!(v["notes"], json!([SKILLS_OFF]));
    assert_eq!(count(&e, &format!("SELECT COUNT(*) FROM skill_pack_sessions WHERE session_id = '{bid}'")), 0);
}

#[tokio::test]
async fn branching_after_editing_a_compaction_summary_preserves_edited_and_retires_old() {
    let e = env();
    let sid = talk(&e, 10);
    let snap = tuck(&e, &sid).await;
    let (st, v) = call(
        &e.app,
        "PUT",
        &format!("/api/compaction/{snap}/summary"),
        ROOT,
        Some(json!({ "summary": "Edited summary after compaction" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");

    let (bid, _) = copy_of(&e, &sid).await;
    chain_holds(&e, &bid);
    let evs = e.db.list_events_since(&bid, 0).unwrap();
    let branch_summaries: Vec<_> = evs.iter().filter(|ev| ev.event_type == "compaction_summary").collect();
    assert_eq!(branch_summaries.len(), 2);
    assert!(branch_summaries[0].compacted, "superseded summary must stay compacted");
    assert!(!branch_summaries[1].compacted, "edited summary must be active");
    assert_eq!(branch_summaries[1].payload["text"], "Edited summary after compaction");
    let copied_snap = branch_summaries[1].payload["snapshot_id"].as_str().unwrap().to_string();
    assert_ne!(copied_snap, snap);
    assert_eq!(
        count(&e, &format!("SELECT COUNT(*) FROM compaction_snapshots WHERE session_id = '{bid}'")),
        1
    );
    let (st, v) = put_back(&e, &copied_snap).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let restored = prompt(&e, &bid);
    assert_eq!(restored.len(), 10);
}

#[tokio::test]
async fn mid_history_fork_between_original_summary_and_edit_keeps_original_active() {
    let e = env();
    let sid = talk(&e, 10);
    let snap = tuck(&e, &sid).await;
    let orig_idx = e.db.list_events_since(&sid, 0).unwrap().len();
    let (st, v) = call(
        &e.app,
        "PUT",
        &format!("/api/compaction/{snap}/summary"),
        ROOT,
        Some(json!({ "summary": "Later edit not in fork" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");

    let (st, v) = branch(&e, &sid, json!({ "fork_at_event_index": orig_idx })).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let bid = v["branch_id"].as_str().unwrap();
    chain_holds(&e, bid);
    let evs = e.db.list_events_since(bid, 0).unwrap();
    let branch_summaries: Vec<_> = evs.iter().filter(|ev| ev.event_type == "compaction_summary").collect();
    assert_eq!(branch_summaries.len(), 1);
    assert!(!branch_summaries[0].compacted, "original summary must stay active in mid-history fork");
    let sent = prompt(&e, bid);
    assert!(
        sent.iter().any(|m| m.contains("Earlier messages")),
        "expected original summary in prompt, got {sent:?}"
    );
    let copied_snap = branch_summaries[0].payload["snapshot_id"].as_str().unwrap().to_string();
    let (st, v) = put_back(&e, &copied_snap).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(prompt(&e, bid).len(), 10);
}
