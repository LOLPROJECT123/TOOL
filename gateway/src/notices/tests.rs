use crate::api::AppState;
use crate::db::Database;
use crate::principal::{AgentPrincipal, Principal};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::{Duration, Utc};
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";

struct Env {
    db: Database,
    state: AppState,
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
    Env {
        _dir: dir,
        db: state.db.clone(),
        app: crate::api::build_router(state.clone()),
        state,
    }
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

async fn read(e: &Env) -> Value {
    let (status, body) = call(&e.app, "GET", "/api/notices", ROOT, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn of_kind(report: &Value, kind: &str) -> Vec<Value> {
    report["notices"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["kind"] == kind)
        .cloned()
        .collect()
}

async fn limit(e: &Env, provider: &str, currency: &str, amount: &str) -> (StatusCode, Value) {
    let uri = format!("/api/notices/low-balance/{provider}");
    call(
        &e.app,
        "PUT",
        &uri,
        ROOT,
        Some(json!({ "currency": currency, "limit": amount })),
    )
    .await
}

async fn put_away(e: &Env, notice: &Value) -> (StatusCode, Value) {
    let uri = format!("/api/notices/{}/put-away", notice["key"].as_str().unwrap());
    call(
        &e.app,
        "POST",
        &uri,
        ROOT,
        Some(json!({ "event": notice["event"] })),
    )
    .await
}

/// An answer of a balance provider, recorded as the balance adapters do it.
fn answer(e: &Env, provider: &str, amounts: Value, age_secs: i64) {
    record(e, provider, amounts, age_secs, false);
}

/// `late`: the answer of a round the key or the switch has since overtaken.
fn record(e: &Env, provider: &str, amounts: Value, age_secs: i64, late: bool) {
    let provider = crate::balances::Provider::from_id(provider).unwrap();
    let amounts = serde_json::from_value(amounts).unwrap();
    let at = Utc::now().timestamp() - age_secs;
    crate::balances::record_for_test(&e.db, provider, amounts, at, late).unwrap();
}

fn sql(e: &Env, statement: &str) {
    e.db.with_conn(|c| Ok(c.execute_batch(statement)?)).unwrap();
}

fn labelled(label: &str, value: &str) -> Value {
    json!({ "label": label, "kind": "exact", "value": value, "unit": "USD" })
}

fn exact(unit: &str, value: &str) -> Value {
    json!({ "label": "balance", "kind": "exact", "value": value, "unit": unit })
}

/// A chat turn record that ended `ago` before now.
fn turn(e: &Env, status: &str, error_class: &str, ago: Duration) {
    let start = (Utc::now() - ago - Duration::seconds(2))
        .timestamp_nanos_opt()
        .unwrap();
    let id = uuid::Uuid::new_v4().simple().to_string();
    e.db.with_conn(|c| {
        c.execute(
            "INSERT INTO trace_spans (span_id, trace_id, session_id, run_id, kind, status, start_ns, duration_ns,
                 model_asked, error_class, harness_version)
             VALUES (?1, ?2, 'SESSION-ID-TEXT', 'r', 'turn', ?3, ?4, 2000000000, 'MODEL-NAME-TEXT', ?5, '0')",
            params![&id[..16], id, status, start, error_class],
        )?;
        Ok(())
    })
    .unwrap();
}

/// A paid ledger row. `actual` is `None` while the money is only held.
fn row(
    e: &Env,
    principal: &str,
    provider: &str,
    reserved: f64,
    actual: Option<f64>,
    status: &str,
    at: String,
) {
    e.db.with_conn(|c| {
        c.execute(
            "INSERT INTO spend_ledger (id, run_id, principal, provider, model_id, paid, reserved_usd, actual_usd, status, price_source, created_at)
             VALUES (?1, 'run', ?2, ?3, 'm', 1, ?4, ?5, ?6, 'price table', ?7)",
            params![uuid::Uuid::new_v4().to_string(), principal, provider, reserved, actual, status, at],
        )?;
        Ok(())
    })
    .unwrap();
}

fn paid(e: &Env, principal: &str, provider: &str, usd: f64, at: String) {
    row(e, principal, provider, usd, Some(usd), "settled", at);
}

fn stored(e: &Env, sql: &str) -> Vec<String> {
    e.db.with_conn(|c| {
        let mut stmt = c.prepare(sql)?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })
    .unwrap()
}

#[tokio::test]
async fn only_the_owner_reads_and_changes_notices() {
    let e = env();
    let sid =
        e.db.create_session(
            "c",
            "cloud_allowed",
            "m",
            "claude",
            "Auto",
            "Simple",
            "native",
        )
        .unwrap()
        .id;
    let (_, agent_token) = crate::principal::issue_agent(
        &e.db,
        &crate::principal::IssueAgent {
            agent_id: "helper".into(),
            session_id: sid.clone(),
            caps: vec![crate::principal::Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let (_, phone_token) = crate::principal::issue_device(
        &e.db,
        &crate::principal::IssueDevice {
            name: "phone".into(),
            scopes: vec![crate::principal::DeviceScope::ReadApprovals],
            ttl_days: None,
        },
    )
    .unwrap();
    let requests = [
        ("GET", "/notices", None),
        (
            "POST",
            "/notices/chat-failures/put-away",
            Some(json!({ "event": "1" })),
        ),
        (
            "PUT",
            "/notices/low-balance/deepseek",
            Some(json!({ "currency": "USD", "limit": "5" })),
        ),
    ];
    let agent = Principal::Agent(AgentPrincipal {
        id: "a".into(),
        agent_id: "helper".into(),
        session_id: sid,
        caps: vec![],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    });
    // The handlers check for themselves, without the middleware in front.
    let bare = super::routes()
        .layer(axum::Extension(agent))
        .with_state(e.state.clone());
    for (method, path, body) in requests {
        for token in [&agent_token, &phone_token] {
            let (status, answer) =
                call(&e.app, method, &format!("/api{path}"), token, body.clone()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {answer}");
        }
        let (status, answer) = call(&e.app, method, &format!("/api{path}"), "", body.clone()).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path}: {answer}"
        );
        let (status, answer) = call(&bare, method, path, ROOT, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {answer}");
    }
    assert!(stored(&e, "SELECT provider FROM notice_low_limits").is_empty());
}

#[tokio::test]
async fn a_low_balance_needs_a_limit_set_by_the_owner() {
    let e = env();
    answer(&e, "deepseek", json!([exact("USD", "0")]), 30);
    assert!(of_kind(&read(&e).await, "low_balance").is_empty());

    answer(&e, "deepseek", json!([exact("USD", "1.80")]), 7200);
    let (status, body) = limit(&e, "deepseek", "USD", "5.00").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let found = of_kind(&read(&e).await, "low_balance");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["name"], "DeepSeek");
    assert_eq!(
        found[0]["amounts"],
        json!([{ "label": "balance", "amount": "1.80" }])
    );
    assert_eq!(found[0]["currency"], "USD");
    assert_eq!(found[0]["limit"], "5.00");
    assert_eq!(found[0]["old"], true);
    assert!(found[0]["age_seconds"].as_i64().unwrap() >= 7200);

    let (status, _) = limit(&e, "deepseek", "USD", "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(of_kind(&read(&e).await, "low_balance").is_empty());
}

#[tokio::test]
async fn an_unknown_or_missing_amount_is_not_low() {
    let e = env();
    limit(&e, "deepseek", "USD", "5").await;
    // Never asked.
    assert!(of_kind(&read(&e).await, "low_balance").is_empty());
    let unknown = json!({ "label": "balance", "kind": "unknown", "unit": "USD", "reason": "PROVIDER-REASON-TEXT" });
    // An unknown amount with a number all the same, and an exact one without.
    let odd = json!({ "label": "balance", "kind": "unknown", "unit": "USD", "value": "0" });
    let empty = json!({ "label": "balance", "kind": "exact", "unit": "USD" });
    for amount in [unknown, odd, empty, exact("USD", "n/a"), exact("USD", "")] {
        answer(&e, "deepseek", json!([amount]), 5);
        assert!(
            of_kind(&read(&e).await, "low_balance").is_empty(),
            "{amount}"
        );
    }
}

#[tokio::test]
async fn another_currency_is_not_compared() {
    let e = env();
    limit(&e, "deepseek", "USD", "5").await;
    answer(
        &e,
        "deepseek",
        json!([exact("CNY", "1"), exact("USD", "100")]),
        5,
    );
    assert!(of_kind(&read(&e).await, "low_balance").is_empty());
    limit(&e, "deepseek", "CNY", "5").await;
    let found = of_kind(&read(&e).await, "low_balance");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["currency"], "CNY");
}

#[tokio::test]
async fn amounts_are_compared_exactly() {
    let e = env();
    for (amount, against, low) in [
        ("4.999999999999999999", "5", true),
        ("5", "5.00", false),
        ("5.000000000000000001", "5", false),
        ("9", "10", true),
        ("10", "9", false),
        ("-1.5", "1", true),
    ] {
        limit(&e, "deepseek", "USD", against).await;
        answer(&e, "deepseek", json!([exact("USD", amount)]), 5);
        let found = of_kind(&read(&e).await, "low_balance");
        assert_eq!(found.len(), usize::from(low), "{amount} < {against}");
    }
}

#[tokio::test]
async fn pools_are_low_only_together_and_a_key_limit_on_its_own() {
    let e = env();
    limit(&e, "ollama_cloud", "USD", "5").await;
    let pools = |included: &str, purchased: &str| {
        json!([
            labelled("included credits left", included),
            labelled("purchased credits left", purchased)
        ])
    };
    answer(&e, "ollama_cloud", pools("0", "3"), 5);
    let found = of_kind(&read(&e).await, "low_balance");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["amounts"].as_array().unwrap().len(), 2);
    answer(&e, "ollama_cloud", pools("0", "10"), 5);
    assert!(of_kind(&read(&e).await, "low_balance").is_empty());
    let unknown = json!([
        labelled("included credits left", "0"),
        { "label": "purchased credits left", "kind": "unknown", "unit": "USD" }
    ]);
    answer(&e, "ollama_cloud", unknown, 5);
    let report = read(&e).await;
    assert!(of_kind(&report, "low_balance").is_empty());
    assert_eq!(
        report["limits"][0]["problem"],
        "No exact USD amount in the last answer"
    );

    limit(&e, "openrouter", "USD", "5").await;
    let both = json!([
        labelled("account credits left", "100"),
        labelled("left on this key's limit", "1")
    ]);
    answer(&e, "openrouter", both, 5);
    let found = of_kind(&read(&e).await, "low_balance");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["key"], "low-balance.openrouter.USD.key");
    // One group that is not known is said, also when another gives a notice.
    let half = json!([
        { "label": "account credits left", "kind": "unknown", "unit": "USD" },
        labelled("left on this key's limit", "1")
    ]);
    answer(&e, "openrouter", half, 5);
    let report = read(&e).await;
    assert_eq!(of_kind(&report, "low_balance").len(), 1, "{report}");
    let limits = report["limits"].as_array().unwrap();
    let openrouter = limits
        .iter()
        .find(|l| l["provider"] == "openrouter")
        .unwrap();
    assert_eq!(
        openrouter["problem"],
        "No exact USD amount in the last answer"
    );
}

#[tokio::test]
async fn a_limit_that_cannot_work_says_why() {
    let e = env();
    limit(&e, "deepseek", "USD", "5").await;
    let problem = |report: &Value| report["limits"][0]["problem"].clone();
    assert_eq!(problem(&read(&e).await), "Balance checks are off");
    answer(&e, "deepseek", json!([exact("USD", "1")]), 5);
    let working = read(&e).await;
    assert_eq!(problem(&working), Value::Null);
    assert_eq!(of_kind(&working, "low_balance").len(), 1);
    // A refused key: TOOL no longer asks, and the old amount still warns.
    sql(
        &e,
        "UPDATE provider_balances SET stopped = 'PROVIDER-STOP-TEXT'",
    );
    let stopped = read(&e).await;
    assert_eq!(
        problem(&stopped),
        "TOOL has stopped asking for this balance"
    );
    assert_eq!(of_kind(&stopped, "low_balance").len(), 1);
    sql(&e, "UPDATE provider_balances SET answer_json = NULL");
    assert_eq!(
        problem(&read(&e).await),
        "TOOL has stopped asking for this balance"
    );
    sql(&e, "UPDATE provider_balances SET stopped = NULL");
    assert_eq!(problem(&read(&e).await), "No balance yet");
    answer(&e, "deepseek", json!([exact("CNY", "1")]), 5);
    assert_eq!(
        problem(&read(&e).await),
        "No exact USD amount in the last answer"
    );
    // Switched off: the stored amount gives no notice.
    answer(&e, "deepseek", json!([exact("USD", "1")]), 5);
    sql(&e, "UPDATE provider_balances SET enabled = 0");
    let off = read(&e).await;
    assert_eq!(problem(&off), "Balance checks are off");
    assert!(of_kind(&off, "low_balance").is_empty());
    sql(&e, "UPDATE provider_balances SET enabled = 'unreadable'");
    assert_eq!(
        problem(&read(&e).await),
        "The stored balance could not be read"
    );
}

#[tokio::test]
async fn a_limit_takes_only_its_own_fields() {
    let e = env();
    let uri = "/api/notices/low-balance/deepseek";
    for body in [
        json!({ "currency": "usd", "limit": "5" }),
        json!({ "currency": "USD", "limit": "-5" }),
        json!({ "currency": "USD", "limit": "0" }),
        json!({ "currency": "USD", "limit": "1e3" }),
        json!({ "currency": "USD", "limit": "1,5" }),
        json!({ "currency": "USD", "limit": 5 }),
        json!({ "currency": "USD" }),
        json!({ "currency": "USD", "limit": "5", "principal": "agent" }),
    ] {
        let (status, answer) = call(&e.app, "PUT", uri, ROOT, Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
    }
    let (status, _) = limit(&e, "somewhere", "USD", "5").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(stored(&e, "SELECT provider FROM notice_low_limits").is_empty());
}

#[tokio::test]
async fn reading_asks_no_provider() {
    let e = env();
    limit(&e, "deepseek", "USD", "5").await;
    // Switched on and old: the balance routes would ask again.
    answer(&e, "deepseek", json!([exact("USD", "1")]), 86_400);
    let dump = || {
        stored(
            &e,
            "SELECT provider || ':' || enabled || ':' || generation || ':' || COALESCE(last_attempt, '-') || ':' ||
                 COALESCE(answer_json, '-') FROM provider_balances",
        )
    };
    let audit = || stored(&e, "SELECT id FROM audit_log");
    let (before, audited) = (dump(), audit());
    assert_eq!(of_kind(&read(&e).await, "low_balance").len(), 1);
    assert_eq!(dump(), before);
    assert_eq!(audit(), audited);
}

/// The module has nothing that could send a request, and reads balances only
/// through `latest`.
#[test]
fn the_module_has_no_way_to_send_anything() {
    for (file, source) in [
        ("mod.rs", include_str!("mod.rs")),
        ("routes.rs", include_str!("routes.rs")),
    ] {
        let code: String = source
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect();
        for word in [
            "reqwest",
            "hyper::",
            "TcpStream",
            "balances::routes",
            "routes_with",
            "refresh",
            "Engine::",
        ] {
            assert!(!code.contains(word), "{file} has {word}");
        }
        for (at, _) in code.match_indices("balances::") {
            let used = &code[at + "balances::".len()..];
            assert!(
                used.starts_with("latest(")
                    || used.starts_with("check_state(")
                    || used.starts_with("scaled(")
                    || used.starts_with("Provider")
                    || used.starts_with("{self, Amount, Latest, Provider}")
                    || used.starts_with("{self, Provider}"),
                "{file} uses something else of balances"
            );
        }
    }
}

/// A failed turn of one kind of request, a few minutes old.
fn failed_turn_of(e: &Env, origin: &str) {
    turn(e, "failed", "call_failed", Duration::minutes(5));
    let newest = "UPDATE trace_spans SET origin = ?1 WHERE rowid = (SELECT MAX(rowid) FROM trace_spans)";
    e.db.with_conn(|c| Ok(c.execute(newest, params![origin])?))
        .unwrap();
}

#[tokio::test]
async fn only_failed_chat_replies_give_a_notice() {
    let e = env();
    failed_turn_of(&e, "bot");
    failed_turn_of(&e, "side_question");
    let report = read(&e).await;
    assert!(of_kind(&report, "chat_failures").is_empty(), "{report}");

    failed_turn_of(&e, "chat");
    // A row from before the origin was kept.
    turn(&e, "failed", "call_failed", Duration::minutes(5));
    let report = read(&e).await;
    assert_eq!(of_kind(&report, "chat_failures")[0]["count"], 2, "{report}");
}

#[tokio::test]
async fn failed_chat_replies_of_the_last_day_are_counted() {
    let e = env();
    turn(&e, "failed", "call_failed", Duration::minutes(5));
    turn(&e, "unreachable", "engine_unreachable", Duration::hours(23));
    turn(&e, "failed", "PROVIDER-ERROR-TEXT", Duration::hours(2));
    for status in [
        "ok",
        "declined",
        "refused",
        "cancelled",
        "interrupted",
        "running",
    ] {
        turn(&e, status, "call_failed", Duration::minutes(5));
    }
    turn(&e, "failed", "call_failed", Duration::hours(25));
    // Dated after now, by a clock that was wrong.
    turn(&e, "failed", "call_failed", Duration::hours(-2));
    let report = read(&e).await;
    let found = of_kind(&report, "chat_failures");
    assert_eq!(found[0]["count"], 3, "{report}");
    assert_eq!(found[0]["at_least"], false);
    // The same turns the failure list counts, plus the one older than a day.
    let (status, list) = call(&e.app, "GET", "/api/failures", ROOT, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let listed = list["failures"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["type_id"] == "chat_reply_failed")
        .unwrap();
    assert_eq!(listed["count"], 5, "{list}");
}

#[tokio::test]
async fn records_that_were_off_are_said_and_never_counted_as_none() {
    let e = env();
    // Other tests may have lost records, so only this sentence is looked at.
    let off_said = |report: &Value| {
        report["chat_gaps"]
            .as_array()
            .unwrap()
            .contains(&json!(crate::failure_mining::chat_turns::RECORDS_OFF))
    };
    let report = read(&e).await;
    assert!(!off_said(&report), "{report}");
    // Audited, but the change was never saved: the records stayed on.
    e.db.record_audit(
        "",
        "owner",
        "trace_log_switch",
        "enabled=false",
        "none",
        None,
        None,
        "ok",
        "",
    )
    .unwrap();
    assert!(!off_said(&read(&e).await));
    let (status, body) = call(
        &e.app,
        "PUT",
        "/api/trace/enabled",
        ROOT,
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let off = read(&e).await;
    assert!(of_kind(&off, "chat_failures").is_empty());
    assert!(off_said(&off), "{off}");
    // On again: the time it was off is still inside the day.
    call(
        &e.app,
        "PUT",
        "/api/trace/enabled",
        ROOT,
        Some(json!({ "enabled": true })),
    )
    .await;
    assert!(off_said(&read(&e).await));
    // Off and on again long before the day: nothing is missing from it.
    e.db.with_conn(|c| {
        c.execute(
            "UPDATE audit_log SET created_at = ?1 WHERE tool_name = 'trace_log_switch'",
            params![(Utc::now() - Duration::days(3)).to_rfc3339()],
        )?;
        c.execute(
            "UPDATE audit_log SET created_at = ?1 WHERE command_or_args = 'enabled=true'",
            params![(Utc::now() - Duration::days(2)).to_rfc3339()],
        )?;
        Ok(())
    })
    .unwrap();
    assert!(!off_said(&read(&e).await));
}

#[tokio::test]
async fn put_away_holds_until_a_newer_failure() {
    let e = env();
    turn(&e, "failed", "call_failed", Duration::hours(1));
    let notice = of_kind(&read(&e).await, "chat_failures").remove(0);
    let (status, body) = put_away(&e, &notice).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(of_kind(&read(&e).await, "chat_failures").is_empty());
    turn(&e, "failed", "call_failed", Duration::hours(3));
    assert!(of_kind(&read(&e).await, "chat_failures").is_empty());
    turn(&e, "failed", "call_failed", Duration::minutes(1));
    assert_eq!(of_kind(&read(&e).await, "chat_failures")[0]["count"], 3);
    // The one the owner saw is not the one there is now.
    let (status, body) = put_away(&e, &notice).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(of_kind(&read(&e).await, "chat_failures").len(), 1);
}

/// The notices after an answer with this many dollars.
async fn shown(e: &Env, amount: &str) -> Vec<Value> {
    answer(e, "deepseek", json!([exact("USD", amount)]), 1);
    of_kind(&read(e).await, "low_balance")
}

#[tokio::test]
async fn a_put_away_balance_comes_back_when_it_has_fallen_far() {
    let e = env();
    limit(&e, "deepseek", "USD", "5").await;
    let notice = shown(&e, "1.80").await.remove(0);
    assert_eq!(put_away(&e, &notice).await.0, StatusCode::OK);
    for hidden in ["1.80", "1.10", "0.91", "4"] {
        assert!(shown(&e, hidden).await.is_empty(), "{hidden}");
    }
    assert_eq!(shown(&e, "0.90").await.len(), 1);
    let notice = shown(&e, "1.80").await;
    assert!(notice.is_empty(), "{notice:?}");
    let empty = shown(&e, "0").await.remove(0);
    assert_eq!(put_away(&e, &empty).await.0, StatusCode::OK);
    assert!(shown(&e, "0").await.is_empty());
    // Put away at nothing: going further below says nothing new.
    for hidden in ["-0.01", "-5"] {
        assert!(shown(&e, hidden).await.is_empty(), "{hidden}");
    }
    // A limit that is set anew has put nothing away, also the one of before.
    limit(&e, "deepseek", "USD", "6").await;
    limit(&e, "deepseek", "USD", "5").await;
    assert_eq!(shown(&e, "0").await.len(), 1);
}

#[tokio::test]
async fn an_answer_at_the_limit_or_a_new_key_ends_the_putting_away() {
    let e = env();
    limit(&e, "deepseek", "USD", "5").await;
    answer(&e, "deepseek", json!([exact("USD", "0")]), 1);
    let notice = of_kind(&read(&e).await, "low_balance").remove(0);
    assert_eq!(put_away(&e, &notice).await.0, StatusCode::OK);
    answer(&e, "deepseek", json!([exact("USD", "0")]), 1);
    assert!(of_kind(&read(&e).await, "low_balance").is_empty());
    // Topped up, then empty again.
    answer(&e, "deepseek", json!([exact("USD", "5")]), 1);
    answer(&e, "deepseek", json!([exact("USD", "0")]), 1);
    let again = of_kind(&read(&e).await, "low_balance");
    assert_eq!(again.len(), 1, "{again:?}");

    assert_eq!(put_away(&e, &again[0]).await.0, StatusCode::OK);
    crate::balances::key_stored(&e.db, "deepseek");
    assert!(stored(&e, "SELECT notice_key FROM notice_put_away").is_empty());
}

#[tokio::test]
async fn an_answer_that_came_too_late_leaves_the_putting_away() {
    let e = env();
    limit(&e, "deepseek", "USD", "5").await;
    let notice = shown(&e, "0").await.remove(0);
    assert_eq!(put_away(&e, &notice).await.0, StatusCode::OK);
    record(&e, "deepseek", json!([exact("USD", "9")]), 1, true);
    assert_eq!(
        stored(&e, "SELECT notice_key FROM notice_put_away").len(),
        1
    );
    assert!(shown(&e, "0").await.is_empty());
}

#[tokio::test]
async fn a_putting_away_that_cannot_be_cleared_does_not_lose_the_answer() {
    let e = env();
    limit(&e, "deepseek", "USD", "5").await;
    let notice = shown(&e, "0").await.remove(0);
    assert_eq!(put_away(&e, &notice).await.0, StatusCode::OK);
    sql(
        &e,
        "CREATE TRIGGER no_clear BEFORE DELETE ON notice_put_away BEGIN SELECT RAISE(ABORT, 'no'); END",
    );
    // Recording succeeds (`answer` unwraps), and the new amount is stored.
    answer(&e, "deepseek", json!([exact("USD", "9")]), 1);
    let report = read(&e).await;
    assert_eq!(report["limits"][0]["problem"], Value::Null);
    let kept = stored(&e, "SELECT answer_json FROM provider_balances");
    assert!(kept[0].contains("\"9\""), "{kept:?}");
    // Forgetting succeeds too.
    crate::balances::forget_for_test(&e.db, crate::balances::Provider::DeepSeek).unwrap();
    let gone = stored(
        &e,
        "SELECT provider FROM provider_balances WHERE answer_json IS NULL",
    );
    assert_eq!(gone, ["deepseek"]);
}

#[tokio::test]
async fn what_could_not_be_read_is_said_and_not_called_gone() {
    let e = env();
    let bot = e
        .state
        .superbot
        .create_bot("Scout", "looks", None, None, None, None, None, None)
        .unwrap();
    e.state
        .collab
        .set_monthly_limit(&bot.id, &bot.name, 2.0)
        .unwrap();
    assert_eq!(read(&e).await["unread"], json!([]));
    sql(
        &e,
        "UPDATE workspace_members SET monthly_budget_usd = 'unreadable'",
    );
    sql(&e, "DROP TABLE trace_spans");
    assert_eq!(read(&e).await["unread"], json!(["chats", "caps"]));
    for key in ["chat-failures".to_string(), format!("bot-cap.{}", bot.id)] {
        let (status, body) = put_away(&e, &json!({ "key": key, "event": "1" })).await;
        assert_eq!(status, StatusCode::CONFLICT, "{key}: {body}");
    }
}

#[tokio::test]
async fn only_a_notice_that_is_there_can_be_put_away() {
    let e = env();
    let none = json!({ "key": "chat-failures", "event": "1" });
    assert_eq!(put_away(&e, &none).await.0, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &e.app,
        "POST",
        "/api/notices/chat-failures/put-away",
        ROOT,
        Some(json!({ "event": "1", "by": "x" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(stored(&e, "SELECT notice_key FROM notice_put_away").is_empty());
}

#[tokio::test]
async fn a_reached_provider_cap_is_shown() {
    let e = env();
    let cap = crate::spend::provider_cap("deepseek").unwrap();
    assert!(cap > 0.0, "the test needs a cap above 0");
    paid(&e, "owner", "deepseek", cap / 2.0, Utc::now().to_rfc3339());
    assert!(of_kind(&read(&e).await, "provider_cap").is_empty());
    paid(&e, "owner", "deepseek", cap / 2.0, Utc::now().to_rfc3339());
    let found = of_kind(&read(&e).await, "provider_cap");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["name"], "DeepSeek");
    assert_eq!(found[0]["cap_usd"].as_f64(), Some(cap));
    assert_eq!(found[0]["held_usd"], Value::Null);
    assert_eq!(put_away(&e, &found[0]).await.0, StatusCode::OK);
    paid(&e, "owner", "deepseek", 0.5, Utc::now().to_rfc3339());
    assert!(of_kind(&read(&e).await, "provider_cap").is_empty());
}

#[tokio::test]
async fn less_left_than_the_last_call_was_held_at_is_shown() {
    let e = env();
    let cap = crate::spend::provider_cap("deepseek").unwrap();
    let now = || Utc::now().to_rfc3339();
    let none = read(&e).await;
    assert!(of_kind(&none, "provider_cap").is_empty());
    assert_eq!(none["unread"], json!([]));
    // 1.00 left, and the last call was held at 0.12.
    paid(&e, "owner", "deepseek", cap - 1.12, now());
    row(&e, "owner", "deepseek", 0.12, None, "reserved", now());
    assert!(of_kind(&read(&e).await, "provider_cap").is_empty());
    // 0.05 left: what is only held, and what is not confirmed, count.
    row(&e, "owner", "deepseek", 0.83, None, "unconfirmed", now());
    row(&e, "owner", "deepseek", 0.12, None, "reserved", now());
    let found = of_kind(&read(&e).await, "provider_cap");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["held_usd"].as_f64(), Some(0.12));
    // Put away as "may be refused": "reached" is still said.
    assert_eq!(put_away(&e, &found[0]).await.0, StatusCode::OK);
    assert!(of_kind(&read(&e).await, "provider_cap").is_empty());
    paid(&e, "owner", "deepseek", 0.06, now());
    let reached = of_kind(&read(&e).await, "provider_cap");
    assert_eq!(reached.len(), 1, "{reached:?}");
    assert_eq!(reached[0]["held_usd"], Value::Null);
}

#[tokio::test]
async fn a_bot_near_its_limit_is_shown() {
    let e = env();
    let bot = e
        .state
        .superbot
        .create_bot("Scout", "looks", None, None, None, None, None, None)
        .unwrap();
    e.state
        .collab
        .set_monthly_limit(&bot.id, &bot.name, 2.0)
        .unwrap();
    let principal = crate::spend::month_cap::bot_principal(&bot.id);
    let now = || Utc::now().to_rfc3339();
    paid(&e, &principal, "claude", 0.88, now());
    paid(&e, &principal, "claude", 0.12, now());
    assert!(of_kind(&read(&e).await, "bot_cap").is_empty());
    paid(&e, &principal, "claude", 0.83, now());
    row(&e, &principal, "claude", 0.12, None, "reserved", now());
    let found = of_kind(&read(&e).await, "bot_cap");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["held_usd"].as_f64(), Some(0.12));
    assert_eq!(put_away(&e, &found[0]).await.0, StatusCode::OK);
    assert!(of_kind(&read(&e).await, "bot_cap").is_empty());
    paid(&e, &principal, "claude", 0.06, now());
    let reached = of_kind(&read(&e).await, "bot_cap");
    assert_eq!(reached.len(), 1, "{reached:?}");
    assert_eq!(reached[0]["held_usd"], Value::Null);
}

/// Only calls of this month are judged by, and only once something was used.
#[tokio::test]
async fn a_bot_is_judged_by_a_call_of_this_month_once_it_used_something() {
    let e = env();
    let bot = e
        .state
        .superbot
        .create_bot("Scout", "looks", None, None, None, None, None, None)
        .unwrap();
    e.state
        .collab
        .set_monthly_limit(&bot.id, &bot.name, 2.0)
        .unwrap();
    let principal = crate::spend::month_cap::bot_principal(&bot.id);
    // Last month's call was held at more than is left now.
    let before = (Utc::now() - Duration::days(40)).to_rfc3339();
    paid(&e, &principal, "claude", 1.9, before);
    // A call of this month that used nothing, held at more than the limit.
    let now = Utc::now().to_rfc3339();
    row(
        &e,
        &principal,
        "claude",
        3.0,
        Some(0.0),
        "settled",
        now.clone(),
    );
    assert!(of_kind(&read(&e).await, "bot_cap").is_empty());
    // Something used this month, with no call of this month to judge by.
    sql(&e, "DELETE FROM spend_ledger WHERE reserved_usd = 3.0");
    paid(&e, &principal, "claude", 0.5, now);
    sql(
        &e,
        "UPDATE spend_ledger SET run_id = 'carryover' WHERE reserved_usd = 0.5",
    );
    assert!(of_kind(&read(&e).await, "bot_cap").is_empty());
}

#[tokio::test]
async fn a_put_away_bot_limit_comes_back_in_a_new_month() {
    let e = env();
    let bot = e
        .state
        .superbot
        .create_bot("Scout", "looks", None, None, None, None, None, None)
        .unwrap();
    e.state
        .collab
        .set_monthly_limit(&bot.id, &bot.name, 2.0)
        .unwrap();
    let principal = crate::spend::month_cap::bot_principal(&bot.id);
    paid(&e, &principal, "claude", 2.0, Utc::now().to_rfc3339());
    let notice = of_kind(&read(&e).await, "bot_cap").remove(0);
    assert_eq!(put_away(&e, &notice).await.0, StatusCode::OK);
    assert!(of_kind(&read(&e).await, "bot_cap").is_empty());
    let later = Utc::now() + Duration::days(40);
    paid(&e, &principal, "claude", 2.0, later.to_rfc3339());
    let report = super::report(&e.state, later).unwrap();
    assert!(
        report.notices.iter().any(|n| n.key.starts_with("bot-cap.")),
        "{report:?}"
    );
    // A bot without a name is named by its id.
    sql(&e, "UPDATE superbot_bots SET name = ''");
    let found = serde_json::to_value(super::report(&e.state, later).unwrap()).unwrap();
    assert_eq!(
        of_kind(&found, "bot_cap")[0]["name"],
        bot.id.as_str(),
        "{found}"
    );
}

#[tokio::test]
async fn a_bot_that_used_its_monthly_limit_is_shown() {
    let e = env();
    let bot = e
        .state
        .superbot
        .create_bot("Scout", "looks", None, None, None, None, None, None)
        .unwrap();
    e.state
        .collab
        .set_monthly_limit(&bot.id, &bot.name, 2.0)
        .unwrap();
    let principal = crate::spend::month_cap::bot_principal(&bot.id);
    // Last month's spend does not count.
    paid(
        &e,
        &principal,
        "claude",
        2.0,
        (Utc::now() - Duration::days(40)).to_rfc3339(),
    );
    paid(&e, &principal, "claude", 1.0, Utc::now().to_rfc3339());
    assert!(of_kind(&read(&e).await, "bot_cap").is_empty());
    paid(&e, &principal, "claude", 1.0, Utc::now().to_rfc3339());
    let found = of_kind(&read(&e).await, "bot_cap");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["name"], "Scout");
    assert_eq!(found[0]["limit_usd"].as_f64(), Some(2.0));
    assert_eq!(found[0]["used_usd"].as_f64(), Some(2.0));
    // A limit of 0 is a choice, not a cap that was reached.
    e.state
        .collab
        .set_monthly_limit(&bot.id, &bot.name, 0.0)
        .unwrap();
    assert!(of_kind(&read(&e).await, "bot_cap").is_empty());
}

#[tokio::test]
async fn no_provider_text_is_answered_or_stored() {
    let e = env();
    e.db.create_session(
        "CHAT-TITLE-TEXT",
        "cloud_allowed",
        "m",
        "claude",
        "Auto",
        "Simple",
        "native",
    )
    .unwrap();
    limit(&e, "deepseek", "USD", "5").await;
    answer(&e, "deepseek", json!([exact("USD", "1")]), 5);
    turn(&e, "failed", "PROVIDER-ERROR-TEXT", Duration::minutes(5));
    let report = read(&e).await;
    assert_eq!(report["notices"].as_array().unwrap().len(), 2, "{report}");
    for notice in report["notices"].as_array().unwrap() {
        assert_eq!(put_away(&e, notice).await.0, StatusCode::OK);
    }
    let kept = stored(
        &e,
        "SELECT notice_key || ' ' || event FROM notice_put_away ORDER BY notice_key",
    );
    let all = format!("{report}{kept:?}");
    for text in [
        "PROVIDER-",
        "CHAT-TITLE-TEXT",
        "MODEL-NAME-TEXT",
        "SESSION-ID-TEXT",
    ] {
        assert!(!all.contains(text), "{text} in {all}");
    }
    assert_eq!(kept.len(), 2);
    assert_eq!(
        kept[1],
        r#"low-balance.deepseek.USD {"limit":"5","amounts":[["balance","1"]]}"#
    );
}

// Reminders of scheduled tasks (#140).

/// A task of the owner with the name `title`.
fn task(e: &Env, title: &str) -> String {
    let input = serde_json::from_value(json!({
        "title": title, "prompt": "PROMPT-TEXT", "schedule_kind": "recurring", "run_at": null,
        "interval": "daily", "cron_expr": null, "event_trigger": null, "notify_channel": "inbox"
    }))
    .unwrap();
    crate::scheduled::create_task(&e.db, input).unwrap().id
}

/// A history row as `fire_due` writes it.
fn reminded(e: &Env, task: &str, run: &str, due: &str, late: bool) {
    let late = if late { " It is shown late." } else { "" };
    let summary = format!("Reminder: this was due 2026-12-20 09:00 UTC.{late} Nothing was run.");
    history_row(e, task, run, "skipped", due, &summary);
}

fn history_row(e: &Env, task: &str, run: &str, status: &str, due: &str, summary: &str) {
    e.db.with_conn(|c| {
        c.execute(
            "INSERT INTO scheduled_task_runs (id, task_id, status, started_at, finished_at, summary)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
            params![run, task, status, due, summary],
        )?;
        Ok(())
    })
    .unwrap();
}

const DUE: [&str; 4] = [
    "2026-12-20T09:00:00+00:00",
    "2026-12-21T09:00:00+00:00",
    "2026-12-22T09:00:00+00:00",
    "2026-12-23T09:00:00+00:00",
];

#[tokio::test]
async fn a_reminder_names_its_task_and_when_it_was_due() {
    let e = env();
    // Nothing has used scheduled tasks yet: that is not a failed read.
    let before = read(&e).await;
    assert_eq!((of_kind(&before, "reminder").len(), &before["unread"]), (0, &json!([])));
    let id = task(&e, "<b>Water</b> the plants");
    // Other rows of the history are no reminders.
    history_row(&e, &id, "other", "succeeded", DUE[1], "Done");
    history_row(&e, &id, "old", "skipped", DUE[1], "Manually triggered (intent recorded).");
    assert!(of_kind(&read(&e).await, "reminder").is_empty());
    reminded(&e, &id, "r1", DUE[0], true);
    let report = read(&e).await;
    assert_eq!(
        of_kind(&report, "reminder"),
        [json!({
            "key": format!("reminder.{id}"), "event": "r1", "kind": "reminder",
            "title": "<b>Water</b> the plants", "due": DUE[0], "late": true, "earlier": 0,
            "at_least": false
        })]
    );
    assert!(!report.to_string().contains("PROMPT-TEXT"));
}

#[tokio::test]
async fn a_reminder_is_put_away_per_time_also_after_a_restart() {
    let e = env();
    let id = task(&e, "Water");
    let other = task(&e, "Feed");
    reminded(&e, &other, "o1", DUE[0], false);
    for (run, due) in [("r1", DUE[0]), ("r2", DUE[1]), ("r3", DUE[2])] {
        reminded(&e, &id, run, due, false);
    }
    // One notice per task: the newest, and how many came before it.
    let shown = of_kind(&read(&e).await, "reminder");
    assert_eq!(shown.len(), 2, "{shown:?}");
    let water = shown.iter().find(|n| n["title"] == "Water").unwrap().clone();
    assert_eq!((&water["event"], &water["earlier"], &water["late"]), (&json!("r3"), &json!(2), &json!(false)));
    assert_eq!(put_away(&e, &water).await.0, StatusCode::OK);

    let again = Database::open(&e.state.config.db_path).unwrap();
    let state = AppState { db: again, ..e.state.clone() };
    let app = crate::api::build_router(state);
    let (_, report) = call(&app, "GET", "/api/notices", ROOT, None).await;
    let left = of_kind(&report, "reminder");
    assert_eq!(left.len(), 1, "{report}");
    assert_eq!(left[0]["title"], "Feed");

    // A later time brings it back, counting only what was not put away.
    reminded(&e, &id, "r4", DUE[3], false);
    let back = of_kind(&read(&e).await, "reminder");
    let water = back.iter().find(|n| n["title"] == "Water").unwrap();
    assert_eq!((&water["event"], &water["earlier"]), (&json!("r4"), &json!(0)));
    // The one that was put away before cannot be put away again for it.
    let (status, _) = put_away(&e, &json!({ "key": water["key"], "event": "r3" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_deleted_task_has_no_reminder_and_a_failed_read_is_said() {
    let e = env();
    let id = task(&e, "Water");
    reminded(&e, &id, "r1", DUE[0], false);
    let shown = of_kind(&read(&e).await, "reminder").remove(0);
    sql(&e, "ALTER TABLE scheduled_task_runs RENAME COLUMN summary TO gone");
    let report = read(&e).await;
    assert_eq!(report["unread"], json!(["reminders"]));
    assert_eq!(put_away(&e, &shown).await.0, StatusCode::CONFLICT);
    sql(&e, "ALTER TABLE scheduled_task_runs RENAME COLUMN gone TO summary");
    crate::scheduled::delete_task(&e.db, &id).unwrap();
    let report = read(&e).await;
    assert!(of_kind(&report, "reminder").is_empty());
    assert_eq!(report["unread"], json!([]));
}

#[tokio::test]
async fn earlier_ones_are_at_least_so_many_once_older_rows_may_be_gone() {
    let e = env();
    let id = task(&e, "Water");
    let kept = crate::scheduled::MAX_HISTORY_LIMIT;
    let earlier = |report: &Value| {
        let n = of_kind(report, "reminder").remove(0);
        (n["earlier"].clone(), n["at_least"].clone())
    };
    for i in 0..kept - 1 {
        reminded(&e, &id, &format!("r{i}"), DUE[0], false);
    }
    assert_eq!(earlier(&read(&e).await), (json!(kept - 2), json!(false)));
    reminded(&e, &id, "last", DUE[1], false);
    assert_eq!(earlier(&read(&e).await), (json!(kept - 1), json!(true)));
}
