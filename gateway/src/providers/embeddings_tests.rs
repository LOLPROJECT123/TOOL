//! The gates and the answer checks of an embeddings call. Every server here is
//! a stand-in on a port of this computer.
use super::*;
use crate::db::Database;
use crate::privacy::{AIRPLANE_SETTING_KEY, LOCK_SETTING_KEY};
use crate::spend::Permit;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<String>>>;

fn http(status: &str, body: &str) -> String {
    format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

fn ok(body: Value) -> String {
    http("200 OK", &body.to_string())
}

/// An answer with these vectors, in this order, each under its index.
fn answer(vectors: &[(u64, Value)]) -> String {
    let data: Vec<Value> = vectors.iter().map(|(index, v)| json!({ "index": index, "embedding": v })).collect();
    ok(json!({ "model": "stand-in", "data": data, "usage": { "prompt_tokens": 7, "total_tokens": 7 } }))
}

/// A stand-in engine. `/api/show` gets `show`, everything else `reply`; an
/// empty `reply` is never answered. It keeps every request whole.
async fn engine(show: Value, reply: String) -> (u16, Seen) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Seen = Default::default();
    let (log, show) = (seen.clone(), ok(show));
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let (log, show, reply) = (log.clone(), show.clone(), reply.clone());
            tokio::spawn(async move {
                let (mut got, mut part) = (Vec::new(), [0u8; 4096]);
                loop {
                    let n = sock.read(&mut part).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    got.extend_from_slice(&part[..n]);
                    let text = String::from_utf8_lossy(&got).to_string();
                    let Some(head) = text.find("\r\n\r\n") else { continue };
                    let length = text[..head]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    if got.len() >= head + 4 + length {
                        log.lock().unwrap().push(text.clone());
                        let answer = if text.starts_with("POST /api/show ") { &show } else { &reply };
                        if answer.is_empty() {
                            std::future::pending::<()>().await;
                        }
                        let _ = sock.write_all(answer.as_bytes()).await;
                        let _ = sock.shutdown().await;
                        return;
                    }
                }
            });
        }
    });
    (port, seen)
}

fn database() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("p.db")).unwrap();
    (dir, db)
}

/// A request for `model` to the stand-in on `port`.
fn asking(model: &str, port: u16, texts: &[&str]) -> EmbeddingRequest {
    asking_at(model, &format!("http://127.0.0.1:{port}/v1"), texts)
}

/// The same with `address` standing for the engine's own (test builds only).
fn asking_at(model: &str, address: &str, texts: &[&str]) -> EmbeddingRequest {
    set_test_base_url(model, Some(address.to_string()));
    request("ollama", model, crate::privacy::API_OK.into(), texts.iter().map(|t| t.to_string()).collect())
}

/// The one reservation in the ledger.
fn ledger(db: &Database) -> (String, String) {
    db.with_conn(|c| {
        Ok(c.query_row("SELECT status, COALESCE(price_source, '') FROM spend_ledger", [], |r| Ok((r.get(0)?, r.get(1)?)))?)
    })
    .unwrap()
}

fn reserve(db: &Database, req: &GenerationRequest) -> Permit {
    let run = crate::spend::Run::start("owner", crate::spend::RunLimits::from_env().unwrap());
    crate::spend::reserve(db, &run, req).unwrap_or_else(|e| panic!("{e}"))
}

fn why(sent: Result<Reply>) -> String {
    sent.err().map(|e| e.to_string()).expect("it was not refused")
}

/// The requests for embeddings among what came.
fn embeddings_asked(seen: &Seen) -> Vec<String> {
    seen.lock().unwrap().iter().filter(|r| r.contains("/embeddings ")).cloned().collect()
}

fn body_of(request: &str) -> Value {
    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[tokio::test]
async fn vectors_come_back_in_the_order_of_the_texts() {
    let (_dir, db) = database();
    let reply = answer(&[(2, json!([3.0, 3.5])), (0, json!([1.0, 1.5])), (1, json!([2.0, 2.5]))]);
    let (port, seen) = engine(json!({}), reply).await;
    let req = asking("embed-order", port, &["one", "two", "three"]);
    let permit = reserve(&db, req.for_spend());
    let got = send(&req, &permit).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(got.vectors, [[1.0, 1.5], [2.0, 2.5], [3.0, 3.5]]);
    assert!(got.redacted.is_empty() && permit.was_sent());
    let m = &got.response.metrics;
    assert_eq!((m.input_tokens, m.output_tokens, m.usage_reported), (7, 0, true));
    assert_eq!((m.residency.as_str(), m.cost_source.as_str()), ("Local", "free_destination"));
    assert_eq!(m.model_answered.as_deref(), Some("stand-in"));
    let asked = embeddings_asked(&seen);
    assert_eq!(asked.len(), 1);
    assert!(asked[0].starts_with("POST /v1/embeddings "), "{}", asked[0]);
    assert_eq!(body_of(&asked[0]), json!({ "model": "embed-order", "input": ["one", "two", "three"] }));
    permit.settle(&mut got.response.metrics.clone());
    assert_eq!(ledger(&db).0, "settled");
}

#[tokio::test]
async fn a_request_to_another_address_or_with_no_text_sends_nothing() {
    let (_dir, db) = database();
    let (port, seen) = engine(json!({}), answer(&[(0, json!([1.0]))])).await;
    let (other, elsewhere) = engine(json!({}), answer(&[(0, json!([1.0]))])).await;
    // No caller can do this: the field is private to this module.
    let mut moved = asking("embed-address", port, &["private words"]);
    moved.0.endpoint = Some(format!("http://127.0.0.1:{other}/v1"));
    for req in [moved, asking("embed-nothing", port, &[])] {
        let permit = Permit::unmetered_for_test(req.for_spend());
        let told = why(send(&req, &permit).await);
        assert!(told.contains("own address") || told.contains("no text"), "{told}");
        assert!(!permit.was_sent());
    }
    assert!(seen.lock().unwrap().is_empty() && elsewhere.lock().unwrap().is_empty());
    drop(db);
}

#[tokio::test]
async fn neither_a_hidden_value_nor_a_text_is_kept() {
    let (dir, db) = database();
    let token = format!("ghp_{}", "A1b2".repeat(9));
    let plain = "embedplain7Qz";
    let (port, _) = engine(json!({}), answer(&[(0, json!([1.0])), (1, json!([2.0]))])).await;
    let req = asking("embed-traced", port, &[plain, &format!("key {token}")]);
    let permit = reserve(&db, req.for_spend());
    let call = async { send(&req, &permit).await.is_ok() };
    let went: fn(&bool) -> bool = |sent| *sent;
    let asked = Some(("ollama", "embed-traced"));
    assert!(crate::trace_log::traced(crate::trace_log::Origin::V1, &db, "", asked, "api_ok", went, call).await);
    drop(permit);
    crate::trace_log::store::Recorder::global().flush();
    let calls: i64 = db
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM trace_spans WHERE kind = 'model_call'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(calls, 1);
    for file in std::fs::read_dir(dir.path()).unwrap() {
        let path = file.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        for kept in [plain, token.as_str()] {
            assert!(!bytes.windows(kept.len()).any(|w| w == kept.as_bytes()), "{}", path.display());
        }
    }
}

#[tokio::test]
async fn an_answer_over_the_size_limit_is_not_read() {
    let (_dir, db) = database();
    let (port, _) = engine(json!({}), answer(&[(0, json!(vec![1.0; 100]))])).await;
    let req = asking("embed-long", port, &["one"]);
    let permit = reserve(&db, req.for_spend());
    net::TEST_ANSWER_BYTES.set(64);
    let told = why(send(&req, &permit).await);
    net::TEST_ANSWER_BYTES.set(net::MAX_ANSWER_BYTES);
    assert!(told.contains("longer than"), "{told}");
}

#[tokio::test]
async fn an_answer_that_does_not_fit_the_texts_is_not_used() {
    let two = |a: (u64, Value), b: (u64, Value)| answer(&[a, b]);
    let good = json!([1.0, 2.0]);
    let wrong = [
        ("one short", answer(&[(0, good.clone())])),
        ("an index twice", two((0, good.clone()), (0, good.clone()))),
        ("an index past the end", two((0, good.clone()), (2, good.clone()))),
        ("no index", ok(json!({ "data": [{ "embedding": [1.0] }, { "embedding": [1.0] }] }))),
        ("an empty vector", two((0, json!([])), (1, json!([])))),
        ("not a number", two((0, good.clone()), (1, json!([1.0, "2"])))),
        ("two lengths", two((0, good.clone()), (1, json!([1.0])))),
        ("too large for 32 bits", two((0, good.clone()), (1, json!([1.0, 1e39])))),
        ("no data", ok(json!({ "embedding": [1.0] }))),
    ];
    let (_dir, db) = database();
    for (i, (what, reply)) in wrong.into_iter().enumerate() {
        let (port, _) = engine(json!({}), reply).await;
        let req = asking(&format!("embed-wrong-{i}"), port, &["one", "two"]);
        let permit = reserve(&db, req.for_spend());
        assert_eq!(why(send(&req, &permit).await), UNUSABLE, "{what}");
    }
}

#[tokio::test]
async fn a_hidden_value_is_not_sent_and_its_position_is_told() {
    let (_dir, db) = database();
    // Made here, so that no file holds something shaped like a token.
    let token = format!("ghp_{}", "A1b2".repeat(9));
    // No usage in the answer: the tokens are TOOL's own count.
    let reply = ok(json!({ "data": [{ "index": 0, "embedding": [1.0] }, { "index": 1, "embedding": [2.0] }] }));
    let (port, seen) = engine(json!({}), reply).await;
    let req = asking("embed-hidden", port, &["plain", &format!("key {token}")]);
    let permit = reserve(&db, req.for_spend());
    let got = send(&req, &permit).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(got.redacted, [1]);
    assert!(got.response.metrics.input_tokens > 0 && !got.response.metrics.usage_reported);
    assert!(seen.lock().unwrap().iter().all(|r| !r.contains(&token)), "the token was sent");
}

#[tokio::test]
async fn the_workspace_canary_stops_the_whole_request() {
    let (_dir, db) = database();
    let (port, seen) = engine(json!({}), answer(&[])).await;
    let req = asking("embed-canary", port, &["plain", crate::egress::WORKSPACE_CANARY_TOKEN]);
    let permit = reserve(&db, req.for_spend());
    assert!(why(send(&req, &permit).await).contains("canary"));
    assert!(!permit.was_sent() && seen.lock().unwrap().is_empty());
    drop(permit);
    assert_eq!(ledger(&db), ("settled".to_string(), "not sent".to_string()));
}

#[tokio::test]
async fn a_switch_turned_on_keeps_the_texts_from_another_computer() {
    for (i, (key, name)) in [(AIRPLANE_SETTING_KEY, "Airplane Mode"), (LOCK_SETTING_KEY, "Local Only")].into_iter().enumerate() {
        for late in [false, true] {
            let (_dir, db) = database();
            let (port, seen) = engine(json!({}), answer(&[(0, json!([1.0]))])).await;
            // A name that counts as another computer.
            let host = format!("embed-switch-{i}-{late}.local");
            net::test_names::set(&host, &[&["127.0.0.1"]]);
            let req = asking_at("embed-switch", &format!("http://{host}:{port}/v1"), &["private words"]);
            let permit = reserve(&db, req.for_spend());
            let on = db.clone();
            let switch = move || on.set_setting(key, &json!({ "enabled": true }), true).unwrap();
            if late {
                set_test_before_send(Some(Box::new(switch)));
            } else {
                switch();
            }
            let refusal = why(send(&req, &permit).await);
            set_test_before_send(None);
            assert!(refusal.contains(name), "{refusal}");
            assert!(!permit.was_sent());
            assert!(embeddings_asked(&seen).is_empty(), "the texts were sent");
            assert_eq!(seen.lock().unwrap().is_empty(), !late, "what was asked before the lock");
        }
    }
}

#[tokio::test]
async fn a_model_ollama_runs_elsewhere_is_not_sent_the_texts() {
    let (_dir, db) = database();
    let remote = json!({ "remote_model": "m", "remote_host": "https://cloud.invalid" });
    for (model, show, asked) in [("embed-a:cloud", json!({}), 0), ("embed-alias", remote, 1)] {
        let (port, seen) = engine(show, answer(&[(0, json!([1.0]))])).await;
        let req = asking(model, port, &["private words"]);
        let permit = reserve(&db, req.for_spend());
        assert_eq!(why(send(&req, &permit).await), model_origin::FORWARDED);
        assert_eq!(seen.lock().unwrap().len(), asked, "{model}");
        assert!(embeddings_asked(&seen).is_empty() && !permit.was_sent());
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let (_dir, db) = database();
    let (other, elsewhere) = engine(json!({}), answer(&[(0, json!([1.0]))])).await;
    let moved = format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{other}/v1/embeddings\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let (port, _) = engine(json!({}), moved).await;
    let req = asking("embed-moved", port, &["private words"]);
    let permit = reserve(&db, req.for_spend());
    assert!(why(send(&req, &permit).await).contains("redirect"));
    assert!(elsewhere.lock().unwrap().is_empty());
}

#[tokio::test]
async fn no_other_provider_is_asked() {
    for provider in ["openai", "openrouter", "openai_compat", "claude", "gemini", "basalt", "magnitude", "local_builtin"] {
        let (port, seen) = engine(json!({}), answer(&[(0, json!([1.0]))])).await;
        let mut req = asking("embed-elsewhere", port, &["private words"]);
        req.0.provider = provider.into();
        let permit = Permit::unmetered_for_test(req.for_spend());
        assert_eq!(why(send(&req, &permit).await), ONLY_LOCAL, "{provider}");
        assert!(!permit.was_sent() && seen.lock().unwrap().is_empty(), "{provider}");
    }
}

#[tokio::test]
async fn an_engines_error_is_told_without_its_words() {
    let (_dir, db) = database();
    let (port, _) = engine(json!({}), http("501 Not Implemented", r#"{"error":{"message":"ZQX-echo"}}"#)).await;
    let req = asking("embed-501", port, &["one"]);
    let permit = reserve(&db, req.for_spend());
    let told = why(send(&req, &permit).await);
    assert!(told.contains("501") && told.contains("may not make embeddings") && !told.contains("ZQX"), "{told}");
    drop(permit);
    assert_eq!(ledger(&db).0, "unconfirmed");
}

#[tokio::test]
async fn an_engine_that_never_answers_is_given_up_on() {
    net::TEST_WAITS.set(Some(net::SHORT_WAITS));
    let (_dir, db) = database();
    let (port, _) = engine(json!({}), String::new()).await;
    let req = asking("embed-slow", port, &["one"]);
    let permit = reserve(&db, req.for_spend());
    let told = why(send(&req, &permit).await);
    net::TEST_WAITS.set(None);
    assert!(told.contains("did not answer"), "{told}");
}

#[test]
fn without_a_stand_in_a_test_never_reaches_an_engines_own_address() {
    let req = request("ollama", "embed-no-stand-in", crate::privacy::API_OK.into(), vec!["one".into()]);
    assert_eq!(req.for_spend().endpoint, Some(format!("{NO_STAND_IN}/v1")));
}

/// Child half of `proxy_settings_are_not_used`: in a process of its own, so
/// that setting the proxy variables races nothing.
#[tokio::test]
#[ignore]
async fn proxy_child() {
    if std::env::var("HARNESS_PROXY_ENV_CHILD").as_deref() != Ok("1") {
        return;
    }
    let (proxy, through_proxy) = engine(json!({}), answer(&[(0, json!([1.0]))])).await;
    let (port, seen) = engine(json!({}), answer(&[(0, json!([1.0]))])).await;
    for name in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        std::env::set_var(name, format!("http://127.0.0.1:{proxy}"));
    }
    for name in ["NO_PROXY", "no_proxy"] {
        std::env::remove_var(name);
    }
    let (_dir, db) = database();
    let req = asking("embed-proxy", port, &["one"]);
    let permit = reserve(&db, req.for_spend());
    send(&req, &permit).await.unwrap_or_else(|e| panic!("{e}"));
    assert!(through_proxy.lock().unwrap().is_empty(), "a request went through the proxy");
    assert_eq!(embeddings_asked(&seen).len(), 1);
    println!("PROXY_ENV_CHILD_OK");
}

#[test]
fn proxy_settings_are_not_used() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "providers::embeddings::tests::proxy_child", "--ignored", "--nocapture", "--test-threads=1"])
        .env("HARNESS_PROXY_ENV_CHILD", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && stdout.contains("PROXY_ENV_CHILD_OK"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
}
