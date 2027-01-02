//! The MCP address (#33), through the real router (sign-in, agent tokens).

use super::*;
use crate::db::Database;
use axum::http::Request;
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootSENTINELagentmcp0123456789abcdef0123";
const MCP: &str = "/api/agents/mcp";
const TEAM: &str = "/api/agents/team";
const MESSAGES: &str = "/api/agents/team/messages";
const CARDS: &str = "/api/inbox/cards";
const MINE: &str = "/api/inbox/my-questions";
const BOTH: &[&str] = &["agents.team", "inbox.cards"];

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

/// One request. An empty token sends no sign-in.
async fn send_raw(e: &Env, method: &str, uri: &str, token: &str, headers: &[(&str, &str)], body: String) -> (StatusCode, HeaderMap, Value) {
    let mut b = Request::builder().method(method).uri(uri).header("host", "127.0.0.1:7700").header("content-type", "application/json");
    if !token.is_empty() {
        b = b.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in headers {
        b = b.header(*name, *value);
    }
    let res = e.app.clone().oneshot(b.body(Body::from(body)).unwrap()).await.unwrap();
    let (status, answered) = (res.status(), res.headers().clone());
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, answered, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// A plain route.
async fn plain(e: &Env, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let body = body.map(|v| v.to_string()).unwrap_or_default();
    let (status, _, v) = send_raw(e, method, uri, token, &[], body).await;
    (status, v)
}

async fn post(e: &Env, token: &str, headers: &[(&str, &str)], message: Value) -> (StatusCode, Value) {
    let (status, _, v) = send_raw(e, "POST", MCP, token, headers, message.to_string()).await;
    (status, v)
}

/// A 2025 request after `initialize`.
async fn old(e: &Env, who: &Agent, method: &str, params: Value) -> (StatusCode, Value) {
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    post(e, &who.token, &[("mcp-protocol-version", "2025-11-25")], message).await
}

fn meta() -> Value {
    json!({ VERSION_META: MODERN, CAPABILITIES_META: {} })
}

/// A 2026 request with the headers its body asks for.
async fn new_call(e: &Env, who: &Agent, method: &str, mut params: Value) -> (StatusCode, Value) {
    params["_meta"] = meta();
    let name = params["name"].as_str().unwrap_or("").to_string();
    let mut headers = vec![("mcp-protocol-version", MODERN), ("mcp-method", method)];
    if method == "tools/call" {
        headers.push(("mcp-name", name.as_str()));
    }
    post(e, &who.token, &headers, json!({ "jsonrpc": "2.0", "id": "a", "method": method, "params": params })).await
}

/// The result of a tool call that was answered: `(isError, text, structured)`.
async fn tool(e: &Env, who: &Agent, name: &str, arguments: Value) -> (bool, String, Value) {
    let (st, v) = old(e, who, "tools/call", json!({ "name": name, "arguments": arguments })).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let result = &v["result"];
    let text = result["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
    (result["isError"].as_bool().unwrap(), text, result["structuredContent"].clone())
}

/// A tool call that works; its text and structured content are the same JSON.
async fn done(e: &Env, who: &Agent, name: &str, arguments: Value) -> Value {
    let (is_error, text, structured) = tool(e, who, name, arguments).await;
    assert!(!is_error, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), structured);
    structured
}

fn chat(e: &Env, title: &str) -> String {
    e.state.db.create_session(title, "api_ok", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id
}

struct Agent {
    id: String,
    token: String,
}

async fn agent(e: &Env, session: &str, name: &str, caps: &[&str]) -> Agent {
    let body = json!({ "agent_id": name, "session_id": session, "caps": caps });
    let (st, v) = plain(e, "POST", "/api/principals/agents", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    Agent { id: v["principal"]["id"].as_str().unwrap().into(), token: v["token"].as_str().unwrap().into() }
}

fn count(e: &Env, table: &str) -> i64 {
    e.state.db.with_conn(|c| Ok(c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?)).unwrap()
}

fn names(listed: &Value) -> Vec<&str> {
    listed["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect()
}

const ALL: [&str; 8] =
    ["list_team", "send_message", "read_messages", "claim_file", "release_file", "list_claims", "ask_user", "read_answers"];

#[tokio::test]
async fn a_2025_client_initializes_and_calls_a_tool() {
    let e = env();
    let s = chat(&e, "one");
    let a = agent(&e, &s, "coder", BOTH).await;
    for version in LEGACY {
        let init = json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": { "protocolVersion": version, "capabilities": {}, "clientInfo": { "name": "x", "version": "1" } } });
        let (st, v) = post(&e, &a.token, &[], init).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            v,
            json!({ "jsonrpc": "2.0", "id": 0, "result": {
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "TOOL", "version": env!("CARGO_PKG_VERSION") } } })
        );
        let header = [("mcp-protocol-version", version)];
        let (st, v) = post(&e, &a.token, &header, json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
        assert_eq!((st, v), (StatusCode::ACCEPTED, Value::String(String::new())));
        let (st, v) = post(&e, &a.token, &header, json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" })).await;
        assert_eq!((st, v), (StatusCode::OK, json!({ "jsonrpc": "2.0", "id": 2, "result": {} })));
        let (_, v) = post(&e, &a.token, &header, json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" })).await;
        assert_eq!(names(&v), ALL);
        assert!(v["result"].get("resultType").is_none(), "{v}");
    }
    // A version TOOL lacks gets the newest of the two; no header is accepted.
    let (_, v) = post(&e, &a.token, &[], json!({ "jsonrpc": "2.0", "id": 4, "method": "initialize", "params": { "protocolVersion": "2024-11-05" } })).await;
    assert_eq!(v["result"]["protocolVersion"], "2025-11-25");
    let (st, _) = post(&e, &a.token, &[], json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/list" })).await;
    assert_eq!(st, StatusCode::OK);
    let team = done(&e, &a, "list_team", json!({})).await;
    assert_eq!(team["team"][0]["name"], "coder");
    let (st, v) = old(&e, &a, "resources/list", json!({})).await;
    assert_eq!((st, &v["error"]["code"]), (StatusCode::OK, &json!(METHOD_NOT_FOUND)));
}

#[tokio::test]
async fn a_2026_client_discovers_lists_and_calls() {
    let e = env();
    let s = chat(&e, "one");
    let a = agent(&e, &s, "coder", BOTH).await;
    let info = json!({ SERVER_INFO_META: { "name": "TOOL", "version": env!("CARGO_PKG_VERSION") } });
    let (st, v) = new_call(&e, &a, "server/discover", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        v,
        json!({ "jsonrpc": "2.0", "id": "a", "result": {
            "resultType": "complete",
            "supportedVersions": ["2026-07-28", "2025-11-25", "2025-06-18"],
            "capabilities": { "tools": { "listChanged": false } },
            "ttlMs": 0, "cacheScope": "private", "_meta": info } })
    );
    let (st, v) = new_call(&e, &a, "tools/list", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(names(&v), ALL);
    let r = &v["result"];
    assert_eq!((&r["resultType"], &r["ttlMs"], &r["cacheScope"]), (&json!("complete"), &json!(0), &json!("private")));
    assert_eq!(r["tools"][0]["inputSchema"], json!({ "type": "object", "additionalProperties": false }));
    assert_eq!(r["tools"][1]["inputSchema"]["required"], json!(["to", "text"]));
    assert_eq!(r["tools"][1]["inputSchema"]["additionalProperties"], json!(false));
    let (st, v) = new_call(&e, &a, "tools/call", json!({ "name": "list_team" })).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!((&v["result"]["resultType"], &v["result"]["isError"]), (&json!("complete"), &json!(false)));
    // The name may come encoded.
    let headers = [("mcp-protocol-version", MODERN), ("mcp-method", "tools/call"), ("mcp-name", "=?base64?bGlzdF90ZWFt?=")];
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "list_team", "_meta": meta() } });
    let (st, v) = post(&e, &a.token, &headers, message).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    for gone in ["ping", "initialize", "resources/list"] {
        let (st, v) = new_call(&e, &a, gone, json!({})).await;
        assert_eq!((st, &v["error"]["code"]), (StatusCode::NOT_FOUND, &json!(METHOD_NOT_FOUND)), "{gone}");
    }
}

#[tokio::test]
async fn the_headers_of_a_2026_request_say_what_the_body_says() {
    let e = env();
    let s = chat(&e, "one");
    let a = agent(&e, &s, "coder", BOTH).await;
    let call = |meta: Value| json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "list_team", "_meta": meta } });
    let version = ("mcp-protocol-version", MODERN);
    let method = ("mcp-method", "tools/call");
    let name = ("mcp-name", "list_team");
    let (st, v) = post(&e, &a.token, &[version, method, name], call(meta())).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let wrong: [&[(&str, &str)]; 6] = [
        &[method, name],
        &[version, name],
        &[version, ("mcp-method", "tools/list"), name],
        &[version, method],
        &[version, method, ("mcp-name", "send_message")],
        &[("mcp-protocol-version", "2025-11-25"), method, name],
    ];
    for headers in wrong {
        let (st, v) = post(&e, &a.token, headers, call(meta())).await;
        assert_eq!((st, &v["error"]["code"]), (StatusCode::BAD_REQUEST, &json!(HEADER_MISMATCH)), "{headers:?} {v}");
    }
    let later = json!({ VERSION_META: "2099-01-01", CAPABILITIES_META: {} });
    let (st, v) = post(&e, &a.token, &[("mcp-protocol-version", "2099-01-01"), method, name], call(later)).await;
    assert_eq!((st, &v["error"]["code"]), (StatusCode::BAD_REQUEST, &json!(UNSUPPORTED_VERSION)), "{v}");
    assert_eq!(v["error"]["data"], json!({ "supported": ["2026-07-28", "2025-11-25", "2025-06-18"], "requested": "2099-01-01" }));
    for lacking in [json!({ VERSION_META: MODERN }), json!({})] {
        let (st, v) = post(&e, &a.token, &[version, method, name], call(lacking)).await;
        assert_eq!((st, &v["error"]["code"]), (StatusCode::BAD_REQUEST, &json!(INVALID_PARAMS)), "{v}");
    }
    // A 2025 request with a version TOOL lacks.
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
    for message in [list, json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })] {
        let (st, v) = post(&e, &a.token, &[("mcp-protocol-version", "2024-11-05")], message).await;
        assert_eq!((st, &v["error"]["code"]), (StatusCode::BAD_REQUEST, &json!(UNSUPPORTED_VERSION)), "{v}");
    }
}

#[tokio::test]
async fn only_one_json_message_by_post_is_taken() {
    let e = env();
    let s = chat(&e, "one");
    let a = agent(&e, &s, "coder", BOTH).await;
    let none = agent(&e, &s, "none", &[]).await;
    for method in ["GET", "DELETE"] {
        for who in [&a.token, &none.token, &ROOT.to_string()] {
            let (st, headers, v) = send_raw(&e, method, MCP, who, &[], String::new()).await;
            assert_eq!((st, v), (StatusCode::METHOD_NOT_ALLOWED, Value::String(String::new())), "{method}");
            assert_eq!(headers["allow"], "POST");
        }
        let (st, _, _) = send_raw(&e, method, MCP, "", &[], String::new()).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{method}");
    }
    for method in ["PUT", "PATCH"] {
        let (st, _, _) = send_raw(&e, method, MCP, &a.token, &[], String::new()).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{method}");
    }
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
    let (st, _) = post(&e, ROOT, &[], list.clone()).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = post(&e, "", &[], list.clone()).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = post(&e, &a.token, &[("origin", "https://evil.example")], list.clone()).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = post(&e, &a.token, &[("origin", "http://localhost:7700")], list.clone()).await;
    assert_eq!(st, StatusCode::OK);

    let (st, v) = post(&e, &a.token, &[], json!([list])).await;
    assert_eq!((st, &v["error"]["code"]), (StatusCode::BAD_REQUEST, &json!(INVALID_REQUEST)), "{v}");
    for body in ["not json", r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"tools/list"}"#] {
        let (st, _, v) = send_raw(&e, "POST", MCP, &a.token, &[], body.to_string()).await;
        assert_eq!((st, &v["error"]["code"]), (StatusCode::BAD_REQUEST, &json!(PARSE_ERROR)), "{body}");
    }
    let big = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "pad": "a".repeat(MAX_BODY) } });
    let (st, _) = post(&e, &a.token, &[], big).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

    // Without an id it is a notification: accepted, and nothing is done.
    let quiet = json!({ "jsonrpc": "2.0", "method": "tools/call", "params": { "name": "ask_user", "arguments": { "title": "t", "question": "q" } } });
    let (st, _) = post(&e, &a.token, &[], quiet).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(count(&e, "inbox_cards"), 0);
}

#[tokio::test]
async fn a_token_sees_and_calls_only_the_tools_of_its_permissions() {
    let e = env();
    let s = chat(&e, "one");
    let talker = agent(&e, &s, "talker", &["agents.team"]).await;
    let asker = agent(&e, &s, "asker", &["inbox.cards"]).await;
    let none = agent(&e, &s, "none", &[]).await;
    for (who, expected) in [(&talker, &ALL[..6]), (&asker, &ALL[6..]), (&none, &ALL[..0])] {
        let (_, v) = old(&e, who, "tools/list", json!({})).await;
        assert_eq!(names(&v), expected);
    }
    let calls = [
        ("list_team", json!({}), team::NOT_PERMITTED, &asker),
        ("send_message", json!({ "to": asker.id, "text": "hi" }), team::NOT_PERMITTED, &asker),
        ("read_messages", json!({}), team::NOT_PERMITTED, &asker),
        ("ask_user", json!({ "title": "t", "question": "q" }), crate::api::NOT_PERMITTED_QUESTIONS, &talker),
        ("read_answers", json!({}), crate::api::NOT_PERMITTED_QUESTIONS, &talker),
    ];
    for (name, arguments, sentence, who) in calls {
        let (is_error, text, _) = tool(&e, who, name, arguments).await;
        assert_eq!((is_error, text.as_str()), (true, sentence), "{name}");
    }
    assert_eq!((count(&e, "inbox_cards"), count(&e, "agent_team_messages")), (0, 0));
    let (_, v) = old(&e, &talker, "tools/call", json!({ "name": "run_command", "arguments": {} })).await;
    assert_eq!(v["error"], json!({ "code": INVALID_PARAMS, "message": "Unknown tool." }));
}

#[tokio::test]
async fn messages_are_the_same_through_either_way() {
    let e = env();
    let s = chat(&e, "one");
    let a = agent(&e, &s, "a", &["agents.team"]).await;
    let b = agent(&e, &s, "b", &["agents.team"]).await;
    let elsewhere = agent(&e, &chat(&e, "two"), "c", &["agents.team"]).await;

    let (_, listed) = plain(&e, "GET", TEAM, &a.token, None).await;
    assert_eq!(done(&e, &a, "list_team", json!({})).await, listed);

    let sent = done(&e, &a, "send_message", json!({ "to": b.id, "text": "from mcp" })).await;
    assert_eq!(sent["replaced"], false);
    let (_, got) = plain(&e, "GET", MESSAGES, &b.token, None).await;
    assert_eq!((&got["messages"][0]["text"], &got["messages"][0]["from"]), (&json!("from mcp"), &json!(a.id)));

    let (st, _) = plain(&e, "POST", MESSAGES, &b.token, Some(json!({ "to": a.id, "text": "from plain" }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let got = done(&e, &a, "read_messages", json!({})).await;
    assert_eq!(got["messages"][0]["text"], "from plain");
    assert_eq!(got["messages"][0]["untrusted_notice"], team::NOTICE);

    // A refused receiver gets the plain route's sentence.
    let (_, refused) = plain(&e, "POST", MESSAGES, &a.token, Some(json!({ "to": elsewhere.id, "text": "x" }))).await;
    let (is_error, text, _) = tool(&e, &a, "send_message", json!({ "to": elsewhere.id, "text": "x" })).await;
    assert_eq!((is_error, json!(text)), (true, refused["error"].clone()));

    // One limit for both ways.
    for i in 0..team::MAX_UNREAD_FROM_ONE {
        if i % 2 == 0 {
            done(&e, &a, "send_message", json!({ "to": b.id, "text": "n" })).await;
        } else {
            let (st, _) = plain(&e, "POST", MESSAGES, &a.token, Some(json!({ "to": b.id, "text": "n" }))).await;
            assert_eq!(st, StatusCode::CREATED);
        }
    }
    let (is_error, text, _) = tool(&e, &a, "send_message", json!({ "to": b.id, "text": "n" })).await;
    let (st, refused) = plain(&e, "POST", MESSAGES, &a.token, Some(json!({ "to": b.id, "text": "n" }))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!((is_error, json!(text)), (true, refused["error"].clone()));
}

#[tokio::test]
async fn ask_user_only_asks_a_question_and_the_answer_can_be_read() {
    let e = env();
    let s = chat(&e, "one");
    let a = agent(&e, &s, "coder", &["inbox.cards"]).await;

    for extra in [json!({ "kind": "secret_request" }), json!({ "session_id": "other" }), json!({ "provider": "openai" })] {
        let mut arguments = json!({ "title": "t", "question": "q" });
        for (k, v) in extra.as_object().unwrap() {
            arguments[k.as_str()] = v.clone();
        }
        let (_, v) = old(&e, &a, "tools/call", json!({ "name": "ask_user", "arguments": arguments })).await;
        assert_eq!(v["error"]["code"], INVALID_PARAMS, "{v}");
    }
    assert_eq!(count(&e, "inbox_cards"), 0);

    let asked = done(&e, &a, "ask_user", json!({ "title": "Which port?", "question": "Which port should it use?" })).await;
    let mut keys: Vec<&str> = asked.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["expires_at", "id", "next"]);
    let id = asked["id"].as_str().unwrap().to_string();
    let (kind, chat_id, by, hash): (String, String, String, String) = e
        .state
        .db
        .with_conn(|c| {
            Ok(c.query_row("SELECT kind, session_id, asked_by, payload_hash FROM inbox_cards WHERE id = ?1", [&id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?)
        })
        .unwrap();
    assert_eq!((kind.as_str(), chat_id, by), ("question", s.clone(), a.id.clone()));

    let (st, v) = plain(&e, "POST", &format!("{CARDS}/{id}/answer"), ROOT, Some(json!({ "payload_hash": hash, "answer": "7700" }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (_, mine) = plain(&e, "GET", MINE, &a.token, None).await;
    let read = done(&e, &a, "read_answers", json!({})).await;
    assert_eq!(read, mine);
    assert_eq!(read["questions"][0]["answer"], "7700");
}

#[tokio::test]
async fn the_limit_of_waiting_cards_holds_for_both_ways() {
    let e = env();
    let s = chat(&e, "one");
    let a = agent(&e, &s, "coder", &["inbox.cards"]).await;
    let card = json!({ "session_id": s, "kind": "question", "title": "t", "summary": "q" });
    for i in 0..crate::principal::MAX_OPEN_AGENT_CARDS {
        if i % 2 == 0 {
            done(&e, &a, "ask_user", json!({ "title": "t", "question": "q" })).await;
        } else {
            let (st, _) = plain(&e, "POST", CARDS, &a.token, Some(card.clone())).await;
            assert_eq!(st, StatusCode::CREATED);
        }
    }
    let (is_error, text, _) = tool(&e, &a, "ask_user", json!({ "title": "t", "question": "q" })).await;
    let (st, refused) = plain(&e, "POST", CARDS, &a.token, Some(card)).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!((is_error, json!(text)), (true, refused["error"].clone()));
}

#[tokio::test]
async fn errors_and_the_audit_log_never_repeat_what_was_sent() {
    let e = env();
    let s = chat(&e, "one");
    let a = agent(&e, &s, "a", &["agents.team"]).await;
    let b = agent(&e, &s, "b", &["agents.team"]).await;
    let secret = "SENTINELwords";
    let mut answers = Vec::new();
    for params in [
        json!({ "name": secret }),
        json!({ "name": "send_message", "arguments": { "to": secret, "text": "x" } }),
        json!({ "name": "send_message", "arguments": { "to": b.id, "text": format!("{secret}\u{1}") } }),
        json!({ "name": "send_message", "arguments": { "to": b.id, "text": 5, secret: 1 } }),
        json!({ "name": "send_message", "arguments": secret }),
    ] {
        answers.push(old(&e, &a, "tools/call", params).await.1);
    }
    answers.push(old(&e, &a, secret, json!({})).await.1);
    answers.push(post(&e, &a.token, &[("mcp-protocol-version", secret)], json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).await.1);
    for v in &answers {
        assert!(!v.to_string().contains(secret), "{v}");
    }
    done(&e, &a, "send_message", json!({ "to": b.id, "text": secret })).await;
    let audit = serde_json::to_string(&e.state.db.list_audit_log().unwrap()).unwrap();
    assert_eq!(audit.matches("send id=msg_").count(), 1, "{audit}");
    assert!(!audit.contains(secret), "{audit}");
}
