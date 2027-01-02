//! Agents of one chat see each other and exchange messages (#33), through the
//! real router (sign-in, agent tokens, helpers).

use super::*;
use axum::body::Body;
use axum::http::Request;
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootSENTINELagentteam0123456789abcdef012";
const TEAM: &str = "/api/agents/team";
const MESSAGES: &str = "/api/agents/team/messages";

struct Env {
    state: AppState,
    app: Router,
    _dir: tempfile::TempDir,
}

fn env() -> Env {
    if !crate::sandbox::active_sandbox_tier().filesystem_confined {
        let mut t = crate::sandbox::fallback_tier_for_test();
        t.filesystem_confined = true;
        t.notes = "test override: labelled sandboxed so agent tokens reach the middleware allowlist".into();
        crate::sandbox::set_tier_override_for_test(Some(t));
    }
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    std::fs::write(data_dir.join("auth-token"), format!("{}\n", ROOT)).unwrap();
    std::fs::create_dir_all(data_dir.join("workspace")).unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = data_dir.clone();
    cfg.db_path = data_dir.join("harness.db");
    cfg.auth_token = ROOT.into();
    cfg.port = 7700;
    let state = AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault: crate::providers::SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default())),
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
    let app = crate::api::build_router(state.clone());
    Env { _dir: dir, state, app }
}

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder().method(method).uri(uri).header("host", "127.0.0.1:7700").header("authorization", format!("Bearer {}", token));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

fn chat(e: &Env, title: &str) -> String {
    e.state.db.create_session(title, "api_ok", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id
}

struct Agent {
    id: String,
    token: String,
}

async fn agent(e: &Env, session: &str, name: &str, caps: &[&str]) -> Agent {
    let body = json!({ "agent_id": name, "session_id": session, "caps": caps, "max_depth": 2 });
    let (st, v) = call(&e.app, "POST", "/api/principals/agents", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    Agent { id: v["principal"]["id"].as_str().unwrap().into(), token: v["token"].as_str().unwrap().into() }
}

async fn member_of(e: &Env, session: &str, name: &str) -> Agent {
    agent(e, session, name, &["agents.team"]).await
}

async fn helper(e: &Env, parent: &Agent, caps: &[&str]) -> Agent {
    let (st, v) = call(&e.app, "POST", "/api/principals/agents/delegate", &parent.token, Some(json!({ "caps": caps }))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    Agent { id: v["principal"]["id"].as_str().unwrap().into(), token: v["token"].as_str().unwrap().into() }
}

async fn send_to(e: &Env, from: &Agent, to: &str, text: &str) -> (StatusCode, Value) {
    call(&e.app, "POST", MESSAGES, &from.token, Some(json!({ "to": to, "text": text }))).await
}

async fn sent(e: &Env, from: &Agent, to: &Agent, text: &str) -> Value {
    let (st, v) = send_to(e, from, &to.id, text).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    v
}

async fn inbox_of(e: &Env, who: &Agent) -> Value {
    let (st, v) = call(&e.app, "GET", MESSAGES, &who.token, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

fn texts(v: &Value) -> Vec<String> {
    v["messages"].as_array().unwrap().iter().map(|m| m["text"].as_str().unwrap().to_string()).collect()
}

async fn names(e: &Env, who: &Agent) -> Vec<String> {
    let (st, v) = call(&e.app, "GET", TEAM, &who.token, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v["team"].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap().to_string()).collect()
}

fn run(e: &Env, sql: &str, value: &str) {
    e.state.db.with_conn(|c| Ok(c.execute(sql, [value])?)).unwrap();
}

fn stored(e: &Env) -> i64 {
    e.state.db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM agent_team_messages", [], |r| r.get(0))?)).unwrap()
}

/// Guards: the same chat only, only with the permission; ids, names, who the
/// caller is and the parent, nothing else.
#[tokio::test]
async fn the_team_is_the_chats_agents_with_the_permission() {
    let e = env();
    let (one, two) = (chat(&e, "one"), chat(&e, "two"));
    let lead = agent(&e, &one, "lead", &["agents.team", "agents.delegate"]).await;
    let peer = member_of(&e, &one, "peer").await;
    let without = agent(&e, &one, "without", &["tools.call"]).await;
    member_of(&e, &two, "elsewhere").await;
    let sub = helper(&e, &lead, &["agents.team"]).await;

    let (st, v) = call(&e.app, "GET", TEAM, &peer.token, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let list = v["team"].as_array().unwrap();
    assert_eq!(list.len(), 3, "{v}");
    assert_eq!(list[0], json!({ "id": lead.id, "name": "lead", "you": false, "helper_of": null }));
    assert_eq!(list[1], json!({ "id": peer.id, "name": "peer", "you": true, "helper_of": null }));
    assert_eq!(list[2]["id"], sub.id.as_str());
    assert_eq!(list[2]["helper_of"], lead.id.as_str());

    let (st, v) = call(&e.app, "GET", TEAM, &without.token, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    let (st, v) = call(&e.app, "GET", TEAM, ROOT, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
}

/// Guard: a helper gets the permission only from a parent that has it.
#[tokio::test]
async fn a_helper_cannot_get_the_permission_from_a_parent_without_it() {
    let e = env();
    let one = chat(&e, "one");
    let lead = agent(&e, &one, "lead", &["tools.call", "agents.delegate"]).await;
    let (st, v) = call(&e.app, "POST", "/api/principals/agents/delegate", &lead.token, Some(json!({ "caps": ["agents.team"] }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
}

/// Guard: revoked and expired tokens are left out, and so is a helper whose
/// parent no longer works.
#[tokio::test]
async fn ended_tokens_are_left_out() {
    let e = env();
    let one = chat(&e, "one");
    let me = member_of(&e, &one, "me").await;
    let revoked = member_of(&e, &one, "revoked").await;
    let expired = member_of(&e, &one, "expired").await;
    let lead = agent(&e, &one, "lead", &["agents.team", "agents.delegate"]).await;
    helper(&e, &lead, &["agents.team"]).await;
    assert_eq!(names(&e, &me).await.len(), 5);

    let (st, _) = call(&e.app, "DELETE", &format!("/api/principals/{}", revoked.id), ROOT, None).await;
    assert_eq!(st, StatusCode::OK);
    run(&e, "UPDATE principals SET expires_at = 1 WHERE id = ?1", &expired.id);
    // The helper's own row still works; its parent's does not.
    run(&e, "UPDATE principals SET expires_at = 1 WHERE id = ?1", &lead.id);
    assert_eq!(names(&e, &me).await, ["me"]);
}

#[tokio::test]
async fn a_message_arrives_once_and_only_at_its_receiver() {
    let e = env();
    let one = chat(&e, "one");
    let (a, b, c) = (member_of(&e, &one, "a").await, member_of(&e, &one, "b").await, member_of(&e, &one, "c").await);
    let said = sent(&e, &a, &b, "  Tests pass on my side.\n\tGoing on.  ").await;
    assert_eq!(said["replaced"], false);

    assert_eq!(inbox_of(&e, &a).await, json!({ "messages": [], "more": false }));
    assert_eq!(inbox_of(&e, &c).await["messages"], json!([]));
    let got = inbox_of(&e, &b).await;
    assert_eq!(
        got,
        json!({ "more": false, "messages": [{
            "id": said["id"], "from": a.id, "from_name": "a", "text": "Tests pass on my side.\n\tGoing on.",
            "sent_at": said["sent_at"], "untrusted_notice": NOTICE,
        }]})
    );
    assert_eq!(inbox_of(&e, &b).await["messages"], json!([]), "read once");
}

/// Guard: who a message is from is the sign-in's, and nothing else is taken.
#[tokio::test]
async fn the_body_has_only_a_receiver_and_a_text() {
    let e = env();
    let one = chat(&e, "one");
    let (a, b) = (member_of(&e, &one, "a").await, member_of(&e, &one, "b").await);
    for body in [json!({ "to": b.id, "text": "hi", "from": b.id }), json!({ "to": b.id }), json!({ "text": "hi" })] {
        let (st, v) = call(&e.app, "POST", MESSAGES, &a.token, Some(body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(v["error"], BAD_BODY);
    }
    assert_eq!(stored(&e), 0);
}

/// Guard: every receiver that may not be written to answers the same.
#[tokio::test]
async fn every_refused_receiver_answers_the_same() {
    let e = env();
    let (one, two) = (chat(&e, "one"), chat(&e, "two"));
    let me = member_of(&e, &one, "me").await;
    let elsewhere = member_of(&e, &two, "elsewhere").await;
    let without = agent(&e, &one, "without", &["tools.call"]).await;
    let gone = member_of(&e, &one, "gone").await;
    let (st, _) = call(&e.app, "DELETE", &format!("/api/principals/{}", gone.id), ROOT, None).await;
    assert_eq!(st, StatusCode::OK);
    for to in ["no-such-id", elsewhere.id.as_str(), without.id.as_str(), gone.id.as_str(), me.id.as_str(), "elsewhere"] {
        let (st, v) = send_to(&e, &me, to, "hi").await;
        assert_eq!((st, v["error"].as_str()), (StatusCode::NOT_FOUND, Some(NO_SUCH_AGENT)), "{to}: {v}");
    }
    assert_eq!(stored(&e), 0);
    // Sending and reading need the permission too.
    let (st, v) = send_to(&e, &without, &me.id, "hi").await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    let (st, v) = call(&e.app, "GET", MESSAGES, &without.token, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
}

/// Guard: the handlers ask for the permission themselves (no middleware).
#[tokio::test]
async fn the_handlers_refuse_other_callers_without_the_middleware() {
    use crate::principal::OwnerPrincipal;
    let e = env();
    let bare: Router = Router::new().nest("/api", routes()).with_state(e.state.clone());
    let without = Principal::Agent(AgentPrincipal {
        id: "p".into(),
        agent_id: "coder".into(),
        session_id: "s".into(),
        caps: vec![Cap::InboxCards],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    });
    for p in [without, Principal::Owner(OwnerPrincipal { session_id: None })] {
        for (method, uri) in [("GET", TEAM), ("GET", MESSAGES), ("POST", MESSAGES)] {
            let mut req = Request::builder().method(method).uri(uri).header("content-type", "application/json").body(Body::from("{}")).unwrap();
            req.extensions_mut().insert(p.clone());
            assert_eq!(bare.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN, "{p:?} {method} {uri}");
        }
    }
}

#[tokio::test]
async fn a_text_must_be_plain_and_of_a_size_to_send() {
    let e = env();
    let one = chat(&e, "one");
    let (a, b) = (member_of(&e, &one, "a").await, member_of(&e, &one, "b").await);
    let long = "x".repeat(MAX_TEXT_CHARS + 1);
    for text in ["", "  \n ", long.as_str(), "bell\u{7}", "a\r\nb", "nul\0l"] {
        let (st, v) = send_to(&e, &a, &b.id, text).await;
        assert_eq!((st, v["error"].as_str()), (StatusCode::BAD_REQUEST, Some(BAD_TEXT)), "{text:?}: {v}");
    }
    assert_eq!(stored(&e), 0);
    sent(&e, &a, &b, &"é".repeat(MAX_TEXT_CHARS)).await;
}

/// Guard: a secret is not stored, and the sender is told something was
/// replaced.
#[tokio::test]
async fn a_secret_is_replaced_before_it_is_stored() {
    let e = env();
    let one = chat(&e, "one");
    let (a, b) = (member_of(&e, &one, "a").await, member_of(&e, &one, "b").await);
    let secret = format!("{}{}", "ghp_", "FAKEtestTOKEN0123456789abcdefghijklmn");
    let said = sent(&e, &a, &b, &format!("use {secret} to push")).await;
    assert_eq!(said["replaced"], true);
    let got = texts(&inbox_of(&e, &b).await);
    assert!(!got[0].contains(&secret) && got[0].contains("[REDACTED_SECRET]"), "{got:?}");
}

#[tokio::test]
async fn unread_messages_are_limited_per_sender_and_per_receiver() {
    let e = env();
    let one = chat(&e, "one");
    let to = member_of(&e, &one, "to").await;
    let mut senders = Vec::new();
    for n in 0..6 {
        senders.push(member_of(&e, &one, &format!("s{n}")).await);
    }
    for n in 0..MAX_UNREAD_FROM_ONE {
        sent(&e, &senders[0], &to, &format!("m{n}")).await;
    }
    let (st, v) = send_to(&e, &senders[0], &to.id, "one more").await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert_eq!(v["error"], "20 messages from you to this agent are still unread. Wait until it has read them.");
    // Another receiver is not affected.
    sent(&e, &senders[0], &senders[1], "to somebody else").await;
    for sender in &senders[1..5] {
        for n in 0..MAX_UNREAD_FROM_ONE {
            sent(&e, sender, &to, &format!("m{n}")).await;
        }
    }
    let (st, v) = send_to(&e, &senders[5], &to.id, "the 101st").await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert_eq!(v["error"], "This agent has 100 unread messages. Wait until it has read some.");
    assert_eq!(stored(&e), MAX_UNREAD + 1);
    inbox_of(&e, &to).await;
    sent(&e, &senders[5], &to, "after a read").await;
}

#[tokio::test]
async fn reading_gives_the_oldest_twenty_and_says_there_are_more() {
    let e = env();
    let one = chat(&e, "one");
    let (a, b, to) = (member_of(&e, &one, "a").await, member_of(&e, &one, "b").await, member_of(&e, &one, "to").await);
    for n in 0..11 {
        sent(&e, &a, &to, &format!("a{n}")).await;
        sent(&e, &b, &to, &format!("b{n}")).await;
    }
    let all: Vec<String> = (0..11).flat_map(|n| [format!("a{n}"), format!("b{n}")]).collect();
    let first = inbox_of(&e, &to).await;
    assert_eq!((texts(&first), first["more"].as_bool()), (all[..20].to_vec(), Some(true)));
    let rest = inbox_of(&e, &to).await;
    assert_eq!((texts(&rest), rest["more"].as_bool()), (all[20..].to_vec(), Some(false)));
}

/// Guard: reads at the same time never give one message twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reads_at_the_same_time_share_the_messages_out() {
    let e = env();
    let one = chat(&e, "one");
    let (a, b, to) = (member_of(&e, &one, "a").await, member_of(&e, &one, "b").await, member_of(&e, &one, "to").await);
    for n in 0..MAX_UNREAD_FROM_ONE {
        sent(&e, &a, &to, &format!("a{n}")).await;
        sent(&e, &b, &to, &format!("b{n}")).await;
    }
    let reads: Vec<_> = (0..4)
        .map(|_| {
            let (app, token) = (e.app.clone(), to.token.clone());
            tokio::spawn(async move { call(&app, "GET", MESSAGES, &token, None).await })
        })
        .collect();
    let mut got = Vec::new();
    for read in reads {
        let (st, v) = read.await.unwrap();
        assert_eq!(st, StatusCode::OK, "{v}");
        got.extend(texts(&v));
    }
    let count = got.len();
    got.sort();
    got.dedup();
    assert_eq!((count, got.len()), (40, 40));
}

/// Guard: a chat keeps at most 1000; the oldest read ones go first, and one
/// that is unread goes only once its receiver has ended.
#[tokio::test]
async fn a_chat_keeps_at_most_a_thousand_messages() {
    let e = env();
    let one = chat(&e, "one");
    let (a, b, c) = (member_of(&e, &one, "a").await, member_of(&e, &one, "b").await, member_of(&e, &one, "c").await);
    let to = c.id.clone();
    e.state
        .db
        .with_conn(|c| {
            for n in 0..MAX_KEPT_PER_CHAT {
                c.execute(
                    "INSERT INTO agent_team_messages (id, session_id, from_id, from_name, to_id, to_name, body, sent_at)
                     VALUES (?1, ?2, 'x', 'x', ?3, 'c', 'old', '2027-01-01T00:00:00+00:00')",
                    params![format!("old{n}"), one, to],
                )?;
            }
            Ok(())
        })
        .unwrap();
    let (st, v) = send_to(&e, &a, &b.id, "no room").await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert!(v["error"].as_str().unwrap().starts_with("This chat holds 1000 unread messages"), "{v}");
    assert_eq!(stored(&e), MAX_KEPT_PER_CHAT);

    for id in ["old1", "old2"] {
        run(&e, "UPDATE agent_team_messages SET read_at = sent_at WHERE id = ?1", id);
    }
    sent(&e, &a, &b, "room again").await;
    assert_eq!(stored(&e), MAX_KEPT_PER_CHAT);
    let left = || -> Vec<String> {
        e.state
            .db
            .with_conn(|c| {
                let mut stmt = c.prepare("SELECT id FROM agent_team_messages WHERE id IN ('old0', 'old1', 'old2', 'old3') ORDER BY id")?;
                let ids = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
                Ok(ids)
            })
            .unwrap()
    };
    assert_eq!(left(), ["old0", "old2", "old3"]);

    // What is unread for an agent that has ended makes room too.
    let (st, _) = call(&e.app, "DELETE", &format!("/api/principals/{}", c.id), ROOT, None).await;
    assert_eq!(st, StatusCode::OK);
    sent(&e, &a, &b, "room again").await;
    assert_eq!((stored(&e), left()), (MAX_KEPT_PER_CHAT, vec!["old2".to_string(), "old3".to_string()]));
    sent(&e, &a, &b, "and again").await;
    sent(&e, &a, &b, "and again").await;
    assert_eq!((stored(&e), left()), (MAX_KEPT_PER_CHAT, Vec::new()));
}

#[tokio::test]
async fn deleting_the_chat_deletes_its_messages() {
    let e = env();
    let (one, two) = (chat(&e, "one"), chat(&e, "two"));
    let (a, b) = (member_of(&e, &one, "a").await, member_of(&e, &one, "b").await);
    let (c, d) = (member_of(&e, &two, "c").await, member_of(&e, &two, "d").await);
    sent(&e, &a, &b, "in one").await;
    sent(&e, &c, &d, "in two").await;
    run(&e, "DELETE FROM sessions WHERE id = ?1", &one);
    assert_eq!(stored(&e), 1);
}

/// Guards: the log is the owner's, shows one chat, newest first, and no audit
/// row holds a text.
#[tokio::test]
async fn the_owner_sees_a_chats_messages_and_the_audit_log_has_no_text() {
    let e = env();
    let (one, two) = (chat(&e, "one"), chat(&e, "two"));
    let (a, b) = (member_of(&e, &one, "a").await, member_of(&e, &one, "b").await);
    let (c, d) = (member_of(&e, &two, "c").await, member_of(&e, &two, "d").await);
    sent(&e, &a, &b, "SENTINEL first words").await;
    inbox_of(&e, &b).await;
    sent(&e, &b, &a, "SENTINEL second words").await;
    sent(&e, &c, &d, "SENTINEL other chat").await;

    let uri = format!("/api/agents/team/log?session_id={one}");
    let (st, v) = call(&e.app, "GET", &uri, &a.token, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    let bare: Router = Router::new().nest("/api", routes()).with_state(e.state.clone());
    let mut req = Request::builder().uri(&uri).body(Body::empty()).unwrap();
    req.extensions_mut().insert(Principal::Agent(AgentPrincipal {
        id: a.id.clone(),
        agent_id: "a".into(),
        session_id: one.clone(),
        caps: vec![Cap::Team],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    }));
    assert_eq!(bare.oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);

    let (st, v) = call(&e.app, "GET", &uri, ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(texts(&v), ["SENTINEL second words", "SENTINEL first words"]);
    assert_eq!(v["more"], false);
    let first = &v["messages"][1];
    assert_eq!((first["from_name"].as_str(), first["to_name"].as_str()), (Some("a"), Some("b")));
    assert!(first["read_at"].is_string() && v["messages"][0]["read_at"].is_null(), "{v}");

    let audit = serde_json::to_string(&e.state.db.list_audit_log().unwrap()).unwrap();
    assert_eq!(audit.matches("send id=msg_").count(), 3, "{audit}");
    assert!(audit.contains(&format!("from={} to={} chars=20", a.id, b.id)), "{audit}");
    assert!(!audit.contains("SENTINEL"), "{audit}");
}
