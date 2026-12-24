use super::routes::{history, meter, Clock};
use super::store::{self, day_start};
use super::sums::Cache;
use super::window::{catalogue_window, engine_window, Windows};
use super::{Kind, Source, Value, USD};
use crate::api::AppState;
use crate::context_view::compose::{finish, Part};
use crate::context_view::store::{self as context, NewRequest, Usage};
use crate::db::{Database, UsageRecord};
use crate::model_picker::gather::Engines;
use crate::principal::{AgentPrincipal, Principal};
use crate::providers::GenerationMetrics;
use crate::spend::{reserve_ask, Ask, Permit, Run, RunLimits, SpendError};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::{DateTime, FixedOffset, LocalResult, NaiveDate, NaiveDateTime, TimeZone, Utc};
use rusqlite::params;
use serde_json::{json, Value as Json};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";
/// Planted in chat text; it must never be in an answer.
const MARKER: &str = "PLANTEDMESSAGETEXT";

struct Env {
    _dir: tempfile::TempDir,
    db: Database,
    state: AppState,
    app: Router,
    cache: std::sync::Mutex<Cache>,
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
    let env = Env { _dir: dir, db: state.db.clone(), app: crate::api::build_router(state.clone()), state, cache: Default::default() };
    // The price rows behind the hand-written ledger rows.
    for provider in ["claude", "openai", "gemini", "openrouter"] {
        price(&env.db, provider, "m", "price table", Some(0.1));
    }
    env
}

fn price(db: &Database, provider: &str, model: &str, source: &str, cache_read: Option<f64>) {
    db.with_conn(|c| {
        c.execute(
            "INSERT OR REPLACE INTO model_prices (provider, model_pattern, match_kind, input_per_m, output_per_m, cache_read_per_m, cache_write_per_m, source, effective_from, expires_on)
             VALUES (?1, ?2, 'exact', 1.0, 1.0, ?3, NULL, ?4, '2000-01-01', '2999-01-01')",
            params![provider, model, cache_read, source],
        )?;
        Ok(())
    })
    .unwrap();
}

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Json>) -> (StatusCode, Json) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Json::String(text)))
}

fn chat(e: &Env) -> String {
    e.db.create_session("c", "api_ok", "claude-sonnet-5", "claude", "Auto", "Standard", "native").unwrap().id
}

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

/// A zone five hours behind UTC, four between `from` and `to` (UTC).
#[derive(Clone, Copy)]
struct Zone {
    from: NaiveDateTime,
    to: NaiveDateTime,
}

/// Clocks go forward at 02:00 on 8 March and back at 02:00 on 1 November.
fn eastern() -> Zone {
    Zone { from: utc("2026-03-08T07:00:00Z").naive_utc(), to: utc("2026-11-01T06:00:00Z").naive_utc() }
}

impl TimeZone for Zone {
    type Offset = FixedOffset;
    fn from_offset(_: &FixedOffset) -> Self {
        eastern()
    }
    fn offset_from_local_date(&self, d: &NaiveDate) -> LocalResult<FixedOffset> {
        self.offset_from_local_datetime(&d.and_time(chrono::NaiveTime::MIN))
    }
    fn offset_from_local_datetime(&self, t: &NaiveDateTime) -> LocalResult<FixedOffset> {
        let fits = |hours: i32| {
            let off = FixedOffset::west_opt(hours * 3600).unwrap();
            let as_utc = *t + chrono::Duration::hours(i64::from(hours));
            (self.offset_from_utc_datetime(&as_utc) == off).then_some(off)
        };
        match (fits(4), fits(5)) {
            (Some(a), Some(b)) => LocalResult::Ambiguous(a, b),
            (Some(a), None) | (None, Some(a)) => LocalResult::Single(a),
            (None, None) => LocalResult::None,
        }
    }
    fn offset_from_utc_date(&self, d: &NaiveDate) -> FixedOffset {
        self.offset_from_utc_datetime(&d.and_time(chrono::NaiveTime::MIN))
    }
    fn offset_from_utc_datetime(&self, t: &NaiveDateTime) -> FixedOffset {
        let summer = *t >= self.from && *t < self.to;
        FixedOffset::west_opt(if summer { 4 } else { 5 } * 3600).unwrap()
    }
}

/// One spend row written as the ledger writes it, at a chosen time.
#[allow(clippy::too_many_arguments)]
fn row(db: &Database, provider: &str, paid: bool, status: &str, reserved: f64, actual: Option<f64>, source: &str, at: &str) {
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO spend_ledger (id, run_id, principal, provider, model_id, paid, reserved_usd, actual_usd, status, price_source, created_at)
             VALUES (?1, ?2, 'owner', ?3, 'm', ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                uuid::Uuid::new_v4().to_string(),
                if source == "usage_ledger before #71" { "carryover" } else { "run_1" },
                provider,
                paid,
                reserved,
                actual,
                status,
                source,
                at
            ],
        )?;
        Ok(())
    })
    .unwrap();
}

fn settled(db: &Database, provider: &str, usd: f64, at: &str) {
    row(db, provider, true, "settled", usd, Some(usd), "price table", at);
}

/// A clock whose gateway started long before every row written here.
fn clock(now: &str) -> Clock<Zone> {
    Clock { zone: eastern(), now: utc(now), started: utc("2000-01-01T00:00:00Z") }
}

fn answer_by(e: &Env, sid: &str, clock: &Clock<Zone>) -> Json {
    let conn = store::open_read(&e.state.config.db_path).unwrap();
    let chat = store::chat(&conn, sid).unwrap().unwrap();
    meter(&conn, &e.cache, &chat, clock, || {}, |_| Windows::default()).unwrap()
}

fn answer(e: &Env, sid: &str, now: &str) -> Json {
    answer_by(e, sid, &clock(now))
}

fn days(e: &Env, now: &str, n: i64) -> Json {
    let conn = store::open_read(&e.state.config.db_path).unwrap();
    history(&conn, &e.cache, &clock(now), n).unwrap()
}

fn reply(e: &Env, sid: &str, provider: &str, residency: &str, cost: f64, source: &str, tokens: (i64, i64), speed: f64) {
    e.db.record_usage(&UsageRecord {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: sid.into(),
        provider: provider.into(),
        model_id: "m".into(),
        residency: residency.into(),
        input_tokens: tokens.0,
        output_tokens: tokens.1,
        cached_tokens: 0,
        ttft_ms: 1.0,
        cold_load_ms: 0.0,
        tok_per_sec: speed,
        cache_hit_rate: 0.0,
        context_used: tokens.0 + tokens.1,
        context_limit: 16384,
        est_cost_usd: cost,
        cost_source: source.into(),
        created_at: Utc::now().to_rfc3339(),
        cache: Default::default(),
    })
    .unwrap();
}

/// What the context view records for one request.
fn request(e: &Env, sid: &str, seq: i64, provider: &str, model: &str, stated: bool, input: Option<i64>, replied: bool) {
    context::insert(
        &e.db,
        &NewRequest {
            session_id: sid.into(),
            user_seq: seq,
            provider: provider.into(),
            model_asked: model.into(),
            context_limit: 1000,
            limit_stated: stated,
            composition: finish(&[(Part::CurrentMessage, 380)], 380, vec![]),
            usage: replied.then(|| Usage { input_tokens: input, ..Usage::default() }),
            model_served: None,
            prefix: None,
            declined: false,
            decline_category: None,
            cut_off: false,
        },
        context::MAX_ROWS_PER_SESSION,
    )
    .unwrap();
}

/// Every unknown value in an answer has no number; every other has all of
/// kind, source, time and unit.
fn check_values(v: &Json) {
    match v {
        Json::Object(o) => {
            if let Some(kind) = o.get("kind").and_then(Json::as_str) {
                assert!(o.contains_key("unit"), "{v}");
                let known = ["value", "source", "measured_at"].map(|k| o.contains_key(k));
                assert_eq!(known, [kind != "unknown"; 3], "{v}");
            }
            o.values().for_each(check_values);
        }
        Json::Array(a) => a.iter().for_each(check_values),
        _ => {}
    }
}

fn is(v: &Json, kind: &str, value: f64, source: &str) {
    assert_eq!((v["kind"].as_str(), v["source"].as_str()), (Some(kind), Some(source)), "{v}");
    assert!((v["value"].as_f64().unwrap() - value).abs() < 1e-9, "{v}");
}

fn unknown(v: &Json) {
    assert_eq!(v["kind"], "unknown", "{v}");
    assert!(v.get("value").is_none(), "{v}");
}

#[test]
fn a_sum_says_how_well_it_is_known() {
    let at = "2026-01-01T00:00:00Z";
    let exact = Value::exact(1.0, Source::SpendLedger, at, USD);
    let rough = Value::estimated(2.0, Source::SpendLedger, at, USD);
    let none = Value::unknown(USD);
    let both = Value::sum(&[exact.clone(), exact.clone()], USD);
    assert_eq!((both.kind, both.value, both.at_least), (Kind::Exact, Some(2.0), false));
    let mixed = Value::sum(&[exact.clone(), rough.clone()], USD);
    assert_eq!((mixed.kind, mixed.value, mixed.at_least), (Kind::Estimated, Some(3.0), false));
    let partial = Value::sum(&[exact.clone(), none.clone()], USD);
    assert_eq!((partial.kind, partial.value, partial.at_least), (Kind::Estimated, Some(1.0), true));
    let carried = Value::sum(&[exact.clone().or_more(), exact], USD);
    assert!(carried.at_least);
    for nothing in [Value::sum(&[none.clone(), none], USD), Value::sum(&[], USD)] {
        assert_eq!((nothing.kind, nothing.value, nothing.source), (Kind::Unknown, None, None));
    }
    assert_eq!(Value::exact(f64::NAN, Source::SpendLedger, at, USD).kind, Kind::Unknown);
}

#[test]
fn an_empty_chat_and_database_show_no_invented_numbers() {
    let e = env();
    let sid = chat(&e);
    let v = answer(&e, &sid, "2026-06-01T12:00:00Z");
    check_values(&v);
    unknown(&v["context"]["used"]);
    unknown(&v["context"]["total"]);
    unknown(&v["context"]["percent"]);
    unknown(&v["speed"]["last_reply"]);
    unknown(&v["money"]["chat"]["spent"]);
    unknown(&v["money"]["chat"]["reserved"]);
    unknown(&v["money"]["chat"]["unconfirmed"]);
    assert_eq!(v["context"]["model"], "claude-sonnet-5");
    assert_eq!(v["context"]["model_is_last_request"], false);
    // Nothing in the ledger: nothing was spent through it.
    is(&v["money"]["today"]["spent"], "exact", 0.0, "spend ledger");
    is(&v["money"]["all_time"]["spent"], "exact", 0.0, "spend ledger");
    assert!(v["money"]["all_time"]["since"].is_null());
    for b in v["balances"].as_array().unwrap() {
        unknown(&b["reported"]);
        unknown(&b["remaining"]);
        assert!(b["entered"].is_null());
    }
    assert_eq!(v["plans"].as_array().unwrap().len(), 3);
    for p in v["plans"].as_array().unwrap() {
        unknown(&p["used"]);
        unknown(&p["resets_at"]);
    }
    let h = days(&e, "2026-06-01T12:00:00Z", 400);
    assert_eq!(h["rows"], json!([]));
}

#[test]
fn context_is_the_last_finished_request_and_its_reply() {
    let e = env();
    let sid = chat(&e);
    request(&e, &sid, 1, "claude", "claude-opus-5", true, Some(230), true);
    reply(&e, &sid, "claude", "Third-party API", 0.1, "price_row", (230, 20), 5.0);
    let v = answer(&e, &sid, "2026-06-01T12:00:00Z");
    check_values(&v);
    assert_eq!(v["context"]["model"], "claude-opus-5");
    assert_eq!(v["context"]["model_is_last_request"], true);
    is(&v["context"]["used"], "exact", 250.0, "provider reported");
    is(&v["context"]["total"], "exact", 1000.0, "owner entered");
    is(&v["context"]["percent"], "exact", 25.0, "TOOL's estimate");

    // A request that failed afterwards is not the last reply.
    request(&e, &sid, 2, "claude", "claude-sonnet-5", true, None, false);
    let v = answer(&e, &sid, "2026-06-01T12:00:00Z");
    assert_eq!(v["context"]["model"], "claude-opus-5");
    is(&v["context"]["used"], "exact", 250.0, "provider reported");

    // No window was named: TOOL's own assumption is not a window, even for a
    // local engine, which is never sent it.
    for (seq, provider) in [(3, "claude"), (4, "ollama")] {
        request(&e, &sid, seq, provider, "x", false, Some(100), true);
        reply(&e, &sid, provider, "Local", 0.0, "free_destination", (100, 10), 5.0);
        let v = answer(&e, &sid, "2026-06-01T12:00:00Z");
        unknown(&v["context"]["total"]);
        unknown(&v["context"]["percent"]);
    }
    is(&answer(&e, &sid, "2026-06-01T12:00:00Z")["context"]["used"], "exact", 110.0, "engine reported");

    // No count reported: the estimate for the request, plus the reply.
    request(&e, &sid, 5, "claude", "claude-opus-5", true, None, true);
    reply(&e, &sid, "claude", "Third-party API", 0.1, "price_row", (100, 40), 5.0);
    let v = answer(&e, &sid, "2026-06-01T12:00:00Z");
    is(&v["context"]["used"], "estimated", 140.0, "TOOL's estimate");
    assert_eq!(v["context"]["percent"]["kind"], "estimated");
}

#[test]
fn the_catalogue_states_a_window_only_for_the_model_it_names() {
    let pricing = crate::pricing::PricingRegistry::new_with_defaults();
    let at = "2026-06-01T12:00:00Z";
    let of = |p: &str, m: &str| catalogue_window(&pricing, p, m, at).map(|v| (v.kind, v.value.unwrap()));
    assert_eq!(of("claude", "claude-sonnet-5"), Some((Kind::Estimated, 200_000.0)));
    assert_eq!(of("claude", "claude-unlisted-9"), None);
    // Listed under another provider only, and a local engine.
    assert_eq!(of("deepseek", "claude-sonnet-5"), None);
    assert_eq!(of("local_builtin", "qwen3-4b-local"), None);
    assert_eq!(of("ollama", "qwen3-4b-local"), None);
}

/// An engine that says what it has loaded, on this computer.
async fn loaded_engine() -> String {
    let app = Router::new()
        .route("/api/ps", axum::routing::get(|| async { axum::Json(json!({ "models": [{ "name": "qwen3:latest", "context_length": 4096 }] })) }))
        .route("/props", axum::routing::get(|| async {
            axum::Json(json!({ "model_path": "/models/tiny.gguf", "default_generation_settings": { "n_ctx": 2048 } }))
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_local_engine_states_its_own_window() {
    let e = env();
    let sid = chat(&e);
    let url = loaded_engine().await;
    let engines = Engines {
        ollama: url.clone(),
        llamacpp: url,
        host: Some(crate::engine_host::Host::new(Default::default())),
        ..Engines::default()
    };
    assert_eq!(engine_window(&engines, "ollama", "qwen3").await, Some(4096));
    assert_eq!(engine_window(&engines, "llamacpp", "tiny.gguf").await, Some(2048));
    assert_eq!(engine_window(&engines, "ollama", "other").await, None);
    assert_eq!(engine_window(&engines, "claude", "qwen3").await, None);

    let app = super::routes::routes_with(engines)
        .layer(axum::Extension(Principal::Owner(crate::principal::OwnerPrincipal { session_id: None })))
        .with_state(e.state.clone());
    // The engine's window wins over the one the request named.
    request(&e, &sid, 1, "ollama", "qwen3", true, Some(1000), true);
    reply(&e, &sid, "ollama", "Local", 0.0, "free_destination", (1000, 24), 5.0);
    let (st, v) = call(&app, "GET", &format!("/usage-meter?session={sid}"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    // The address the chat used is not recorded, so this is an estimate.
    is(&v["context"]["total"], "estimated", 4096.0, "engine reported");
    is(&v["context"]["percent"], "estimated", 25.0, "TOOL's estimate");
}

#[test]
fn speed_is_exact_only_with_reported_counts() {
    let e = env();
    let sid = chat(&e);
    request(&e, &sid, 1, "claude", "claude-opus-5", true, Some(10), true);
    reply(&e, &sid, "claude", "Third-party API", 0.1, "price_row", (10, 20), 42.0);
    is(&answer(&e, &sid, "2026-06-01T12:00:00Z")["speed"]["last_reply"], "exact", 42.0, "provider reported");

    // A later turn that failed, and a side question, change nothing.
    request(&e, &sid, 2, "claude", "claude-opus-5", true, None, false);
    reply(&e, &sid, "claude", "Third-party API", 0.1, "price_row", (99, 20), 7.0);
    is(&answer(&e, &sid, "2026-06-01T12:00:00Z")["speed"]["last_reply"], "exact", 42.0, "provider reported");

    request(&e, &sid, 3, "ollama", "qwen3", true, None, true);
    reply(&e, &sid, "ollama", "Local", 0.0, "free_destination", (5, 8), 12.5);
    is(&answer(&e, &sid, "2026-06-01T12:00:00Z")["speed"]["last_reply"], "estimated", 12.5, "TOOL's estimate");

    request(&e, &sid, 4, "ollama", "qwen3", true, Some(5), true);
    reply(&e, &sid, "ollama", "Local", 0.0, "free_destination", (5, 8), 30.0);
    is(&answer(&e, &sid, "2026-06-01T12:00:00Z")["speed"]["last_reply"], "exact", 30.0, "engine reported");

    request(&e, &sid, 5, "ollama", "qwen3", true, Some(5), true);
    reply(&e, &sid, "ollama", "Local", 0.0, "free_destination", (5, 0), 0.0);
    unknown(&answer(&e, &sid, "2026-06-01T12:00:00Z")["speed"]["last_reply"]);
}

#[test]
fn this_chat_is_a_lower_bound_from_its_saved_replies() {
    let e = env();
    let sid = chat(&e);
    let other = chat(&e);
    reply(&e, &sid, "claude", "Third-party API", 0.5, "price_row", (10, 20), 1.0);
    reply(&e, &sid, "claude", "Third-party API", 0.25, "price_row", (10, 20), 1.0);
    reply(&e, &sid, "openrouter", "Third-party API", 1.0, "openrouter_billed", (10, 20), 1.0);
    reply(&e, &sid, "gemini", "Third-party API", 9.0, "reserved_upper_bound_usage_not_reported", (10, 20), 1.0);
    reply(&e, &sid, "ollama", "Local", 0.0, "free_destination", (10, 20), 1.0);
    reply(&e, &other, "claude", "Third-party API", 100.0, "price_row", (10, 20), 1.0);
    let v = answer(&e, &sid, "2026-06-01T12:00:00Z");
    check_values(&v);
    let chat = &v["money"]["chat"];
    let by = |p: &str| chat["providers"].as_array().unwrap().iter().find(|l| l["provider"] == p).unwrap().clone();
    is(&by("claude")["spent"], "estimated", 0.75, "price table");
    assert_eq!(by("claude")["spent"]["at_least"], true);
    is(&by("openrouter")["spent"], "estimated", 1.0, "provider reported");
    // A reply with no reported usage is not money spent.
    unknown(&by("gemini")["spent"]);
    assert_eq!(by("ollama"), json!({ "provider": "ollama", "no_cost": true, "unconfirmed_calls": 0 }));
    is(&chat["spent"], "estimated", 1.75, "TOOL's estimate");
    assert_eq!(chat["spent"]["at_least"], true);
    unknown(&chat["reserved"]);
    unknown(&chat["unconfirmed"]);
    // Saved replies don't say which calls are unconfirmed: null, not 0.
    assert_eq!(by("claude").get("unconfirmed_calls"), Some(&Json::Null));
    assert_eq!(chat.get("unconfirmed_calls"), Some(&Json::Null));
}

#[test]
fn a_local_only_chat_has_no_cost() {
    let e = env();
    let sid = chat(&e);
    reply(&e, &sid, "ollama", "Local", 0.0, "free_destination", (10, 20), 1.0);
    row(&e.db, "ollama", false, "settled", 0.0, Some(0.0), "", "2026-06-01T12:00:00+00:00");
    let v = answer(&e, &sid, "2026-06-01T13:00:00Z");
    for period in ["chat", "today", "all_time"] {
        assert_eq!(v["money"][period]["no_cost"], true, "{period} {v}");
        let local = json!([{ "provider": "ollama", "no_cost": true, "unconfirmed_calls": 0 }]);
        assert_eq!(v["money"][period]["providers"], local);
    }
}

fn ask<'a>(provider: &'a str, model: &'a str) -> Ask<'a> {
    Ask { provider, model, endpoint: None, est_input_tokens: 1000, max_output_tokens: 1000 }
}

fn hold(db: &Database, model: &str) -> Result<Permit, SpendError> {
    let run = Run::start("owner", RunLimits { max_usd: 100.0, max_steps: 100 });
    reserve_ask(db, &run, &ask("claude", model), |_| Ok(100.0))
}

fn metrics(reported: bool) -> GenerationMetrics {
    serde_json::from_value(json!({
        "input_tokens": 1000, "output_tokens": 1000, "cached_tokens": 0, "ttft_ms": 1.0, "cold_load_ms": 0.0,
        "tok_per_sec": 1.0, "cache_hit_rate": 0.0, "context_used": 0, "context_limit": 0, "est_cost_usd": 0.0,
        "cost_source": "estimated", "residency": "Third-party API", "warm_start": false, "usage_reported": reported,
    }))
    .unwrap()
}

/// The real spend gate, with no provider behind it.
#[test]
fn only_settled_calls_are_spent() {
    let e = env();
    let sid = chat(&e);
    let now = Utc::now().to_rfc3339();
    let today = || answer(&e, &sid, &now)["money"]["today"].clone();

    // Refused by the gate, or with no price on file: no row at all.
    let run = Run::start("owner", RunLimits { max_usd: 100.0, max_steps: 100 });
    assert!(reserve_ask(&e.db, &run, &ask("claude", "claude-sonnet-5"), |_| Ok(0.0)).is_err());
    assert!(matches!(hold(&e.db, "no-such-model"), Err(SpendError::NoPrice { .. })));
    is(&today()["spent"], "exact", 0.0, "spend ledger");
    // Refused before it was sent.
    drop(hold(&e.db, "claude-sonnet-5").unwrap());
    is(&today()["spent"], "exact", 0.0, "spend ledger");

    let cost = hold(&e.db, "claude-sonnet-5").unwrap().settle(&mut metrics(true));
    assert!(cost > 0.0);
    is(&today()["spent"], "exact", cost, "spend ledger");

    // Still running: held, not spent.
    let running = hold(&e.db, "claude-sonnet-5").unwrap();
    let held = running.reserved_usd();
    let v = today();
    is(&v["spent"], "exact", cost, "spend ledger");
    is(&v["reserved"], "estimated", held, "spend ledger");
    assert!(v["spent"].get("at_least").is_none());

    // Stopped after sending, an interrupted call and a call whose provider
    // reported no usage: each unconfirmed, and spent becomes "at least".
    running.mark_sent();
    drop(running);
    let retry = hold(&e.db, "claude-sonnet-5").unwrap();
    retry.mark_sent();
    drop(retry);
    let silent = hold(&e.db, "claude-sonnet-5").unwrap();
    silent.mark_sent();
    silent.settle(&mut metrics(false));
    let v = today();
    check_values(&v);
    is(&v["spent"], "estimated", cost, "spend ledger");
    assert_eq!(v["spent"]["at_least"], true);
    is(&v["unconfirmed"], "estimated", 3.0 * held, "spend ledger");
    is(&v["reserved"], "exact", 0.0, "spend ledger");
}

#[test]
fn upper_bound_and_carried_over_figures_are_estimates() {
    let e = env();
    let sid = chat(&e);
    row(&e.db, "deepseek", true, "settled", 1.0, Some(1.0), "page; peak-hour price, an upper bound off-peak", "2026-06-01T12:00:00+00:00");
    row(&e.db, "openai", true, "settled", 5.0, Some(5.0), "usage_ledger before #71", "2026-06-01T12:00:00+00:00");
    let v = answer(&e, &sid, "2026-06-01T13:00:00Z");
    is(&v["money"]["today"]["spent"], "estimated", 1.0, "spend ledger");
    assert_eq!(v["money"]["today"]["providers"].as_array().unwrap().len(), 1, "carried spend has no date");
    is(&v["money"]["all_time"]["spent"], "estimated", 6.0, "spend ledger");
    assert_eq!(v["money"]["all_time"]["since"], "2026-06-01T12:00:00+00:00");
    let h = days(&e, "2026-06-01T13:00:00Z", 5);
    assert_eq!(h["rows"].as_array().unwrap().len(), 1);
    is(&h["rows"][0]["spent"], "estimated", 1.0, "spend ledger");
}

#[test]
fn a_day_is_the_local_day_across_daylight_saving() {
    for (date, start, next) in [
        ("2026-03-08", "2026-03-08T05:00:00Z", "2026-03-09T04:00:00Z"), // 23 hours
        ("2026-11-01", "2026-11-01T04:00:00Z", "2026-11-02T05:00:00Z"), // 25 hours
    ] {
        let day: NaiveDate = date.parse().unwrap();
        assert_eq!(day_start(&eastern(), day), utc(start), "{date}");
        assert_eq!(day_start(&eastern(), day.succ_opt().unwrap()), utc(next), "{date}");

        let e = env();
        let sid = chat(&e);
        let at = |t: DateTime<Utc>, shift: i64| (t + chrono::Duration::seconds(shift)).to_rfc3339();
        settled(&e.db, "claude", 1.0, &at(utc(start), -1));
        settled(&e.db, "claude", 2.0, &at(utc(start), 0));
        settled(&e.db, "claude", 4.0, &at(utc(next), -1));
        settled(&e.db, "claude", 8.0, &at(utc(next), 0));
        let noon = at(utc(start), 12 * 3600);
        let v = answer(&e, &sid, &noon);
        assert_eq!(v["money"]["today"]["date"], date);
        is(&v["money"]["today"]["spent"], "exact", 6.0, "spend ledger");

        let h = days(&e, &at(utc(next), 3600), 3);
        let days: Vec<f64> = h["rows"].as_array().unwrap().iter().map(|r| r["spent"]["value"].as_f64().unwrap()).collect();
        assert_eq!(days, [1.0, 6.0, 8.0], "{h}");
        assert_eq!(h["rows"][1]["date"], date);
    }
}

#[test]
fn a_skipped_midnight_starts_at_the_first_time_that_exists() {
    let zone = Zone { from: utc("2026-03-08T05:00:00Z").naive_utc(), to: utc("2026-11-01T06:00:00Z").naive_utc() };
    assert_eq!(day_start(&zone, "2026-03-08".parse().unwrap()), utc("2026-03-08T05:00:00Z"));
}

#[test]
fn history_covers_at_most_400_days() {
    let e = env();
    settled(&e.db, "claude", 1.0, "2024-01-01T12:00:00+00:00");
    let h = days(&e, "2026-06-01T12:00:00Z", 100_000);
    assert_eq!(h["from"], "2025-04-28");
    assert_eq!(h["rows"], json!([]));
}

#[test]
fn reading_writes_nothing_and_the_dated_reads_use_the_indexes() {
    let e = env();
    let sid = chat(&e);
    request(&e, &sid, 1, "claude", "m", true, Some(1), true);
    reply(&e, &sid, "claude", "Third-party API", 0.1, "price_row", (1, 2), 3.0);
    e.db.with_conn(|c| Ok(c.pragma_update(None, "query_only", true)?)).unwrap();
    answer(&e, &sid, "2026-06-01T12:00:00Z");
    days(&e, "2026-06-01T12:00:00Z", 30);

    let plan = |sql: &str| -> String {
        e.db.with_conn(|c| {
            let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let n = stmt.parameter_count();
            let lines = stmt
                .query_map(rusqlite::params_from_iter(vec!["x"; n]), |r| r.get::<_, String>(3))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(lines.join("; "))
        })
        .unwrap()
    };
    for sql in [store::ROWS_AFTER_SQL, store::ROW_SQL, store::STAMPS_SQL] {
        assert!(plan(sql).contains("INTEGER PRIMARY KEY"), "{}", plan(sql));
    }
    for sql in [store::ROWS_BETWEEN_SQL, store::BEGAN_SQL] {
        assert!(plan(sql).contains("idx_spend_created"), "{}", plan(sql));
    }
    assert!(plan(store::CHAT_SQL).contains("idx_usage_session"), "{}", plan(store::CHAT_SQL));
}

#[tokio::test]
async fn balances_are_owner_entered_estimates_and_keep_their_currency() {
    let e = env();
    let sid = chat(&e);
    let put = |p: &str, body: Json| {
        let (app, uri) = (e.app.clone(), format!("/api/usage-meter/balance/{p}"));
        async move { call(&app, "PUT", &uri, ROOT, Some(body)).await.0 }
    };
    // Spending before the date is not taken off.
    settled(&e.db, "claude", 100.0, "2026-04-30T12:00:00+00:00");
    settled(&e.db, "claude", 3.0, "2026-05-01T12:00:00+00:00");
    settled(&e.db, "openai", 4.0, "2026-05-02T12:00:00+00:00");
    settled(&e.db, "gemini", 5.0, "2026-05-02T12:00:00+00:00");
    row(&e.db, "claude", true, "unconfirmed", 2.0, None, "", "2026-05-03T12:00:00+00:00");
    let date = "2026-05-01";
    for (p, amount, currency) in [("claude", 10.0, "USD"), ("openai", 1.0, "USD"), ("gemini", 20.0, "EUR")] {
        assert_eq!(put(p, json!({ "amount": amount, "currency": currency, "date": date })).await, StatusCode::NO_CONTENT);
    }
    let good = json!({ "amount": 1.0, "currency": "USD", "date": date });
    assert_eq!(put("nobody", good.clone()).await, StatusCode::BAD_REQUEST);
    for bad in [
        json!({ "amount": -1.0, "currency": "USD", "date": date }),
        json!({ "amount": 1.0, "currency": "usd", "date": date }),
        json!({ "amount": 1.0, "currency": "USD", "date": "soon" }),
        json!({ "amount": 1.0, "currency": "USD", "date": "2999-01-01" }),
        json!({ "amount": 1.0, "currency": "USD", "date": "1999-12-31" }),
    ] {
        assert_eq!(put("claude", bad.clone()).await, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(put("claude", json!({ "amount": 1.0, "currency": "USD", "date": date, "owner": "x" })).await, StatusCode::UNPROCESSABLE_ENTITY);

    let v = answer(&e, &sid, "2026-06-01T12:00:00Z");
    check_values(&v);
    let of = |p: &str| v["balances"].as_array().unwrap().iter().find(|b| b["provider"] == p).unwrap().clone();
    is(&of("claude")["entered"]["amount"], "exact", 10.0, "owner entered");
    is(&of("claude")["remaining"], "estimated", 7.0, "TOOL's estimate");
    assert!(of("claude")["note"].as_str().unwrap().contains("less may be left"));
    unknown(&of("openai")["remaining"]);
    assert_eq!(of("openai")["used_more_than_entered"], true);
    assert_eq!(of("gemini")["entered"]["amount"]["unit"], "EUR");
    assert_eq!(of("gemini")["entered"]["amount"]["value"], 20.0);
    unknown(&of("gemini")["remaining"]);

    let (st, _) = call(&e.app, "DELETE", "/api/usage-meter/balance/claude", ROOT, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let v = answer(&e, &sid, "2026-06-01T12:00:00Z");
    assert!(v["balances"].as_array().unwrap().iter().find(|b| b["provider"] == "claude").unwrap()["entered"].is_null());
}

#[tokio::test]
async fn a_real_chat_turn_is_measured_and_no_text_is_returned() {
    let e = env();
    let sid = e.db.create_session("c", "local_only", "qwen3-4b-local", "local_builtin", "Auto", "Standard", "native").unwrap().id;
    let text = format!("{MARKER} please");
    let (st, v) = call(&e.app, "POST", &format!("/api/sessions/{sid}/messages"), ROOT, Some(json!({ "text": text }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (st, v) = call(&e.app, "GET", &format!("/api/usage-meter?session={sid}"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    check_values(&v);
    assert_eq!(v["context"]["used"]["kind"], "estimated", "{v}");
    assert_eq!(v["context"]["total"]["kind"], "unknown", "{v}");
    assert_eq!(v["speed"]["last_reply"]["kind"], "estimated", "{v}");
    assert_eq!(v["money"]["chat"]["no_cost"], true, "{v}");
    assert!(!v.to_string().contains(MARKER), "{v}");
    let (st, h) = call(&e.app, "GET", "/api/usage-meter/history?days=7", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{h}");
    assert!(!h.to_string().contains(MARKER), "{h}");
    let (st, _) = call(&e.app, "GET", "/api/usage-meter?session=missing", ROOT, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn only_the_owner_reaches_the_meter() {
    let e = env();
    let sid = chat(&e);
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
    let body = json!({ "amount": 1.0, "currency": "USD", "date": "2026-01-01" });
    let routes = [
        ("GET", format!("/usage-meter?session={sid}"), None),
        ("GET", "/usage-meter/history".to_string(), None),
        ("PUT", "/usage-meter/balance/claude".to_string(), Some(body)),
        ("DELETE", "/usage-meter/balance/claude".to_string(), None),
    ];
    // The handlers check for themselves, without the middleware in front.
    let agent = Principal::Agent(AgentPrincipal {
        id: "a".into(),
        agent_id: "helper".into(),
        session_id: sid.clone(),
        caps: vec![],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    });
    let bare = super::routes().layer(axum::Extension(agent)).with_state(e.state.clone());
    for (method, path, body) in &routes {
        for token in [&agent_token, &phone_token] {
            let (st, v) = call(&e.app, method, &format!("/api{path}"), token, body.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{method} {path} {v}");
        }
        let (st, v) = call(&bare, method, path, ROOT, body.clone()).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{method} {path} {v}");
    }
    assert!(e.db.with_conn(store::balances).unwrap().is_empty());
}

/// One settled claude row priced by `source`: an estimate in every period.
fn assert_rough(cache_read: Option<Option<f64>>, source: &str) {
    let e = env();
    let sid = chat(&e);
    if let Some(cache_read) = cache_read {
        price(&e.db, "claude", "other", source, cache_read);
    }
    row(&e.db, "claude", true, "settled", 1.0, Some(1.0), source, "2026-06-01T12:00:00+00:00");
    let v = answer(&e, &sid, "2026-06-01T13:00:00Z");
    is(&v["money"]["today"]["spent"], "estimated", 1.0, "spend ledger");
    is(&v["money"]["all_time"]["spent"], "estimated", 1.0, "spend ledger");
    is(&days(&e, "2026-06-01T13:00:00Z", 3)["rows"][0]["spent"], "estimated", 1.0, "spend ledger");
}

#[test]
fn a_price_with_no_cache_price_is_not_exact() {
    assert_rough(Some(None), "some price page");
}

#[test]
fn a_typed_in_price_is_not_exact() {
    assert_rough(Some(Some(0.1)), "my page (entered by owner)");
}

#[test]
fn a_call_that_may_not_be_billed_is_not_exact() {
    assert_rough(Some(Some(0.1)), "declined; may not be billed");
}

#[test]
fn a_price_row_that_is_gone_is_not_exact() {
    assert_rough(None, "an old catalogue");
}

#[test]
fn a_figure_that_may_be_too_high_is_never_called_at_least() {
    let e = env();
    let sid = chat(&e);
    let upper = "page; an upper bound off-peak";
    price(&e.db, "deepseek", "m", upper, Some(0.1));
    row(&e.db, "deepseek", true, "settled", 1.0, Some(1.0), upper, "2026-06-01T12:00:00+00:00");
    row(&e.db, "deepseek", true, "unconfirmed", 2.0, None, upper, "2026-06-01T12:00:00+00:00");
    reply(&e, &sid, "deepseek", "Third-party API", 1.0, "price_row", (1, 1), 1.0);
    let v = answer(&e, &sid, "2026-06-01T13:00:00Z");
    for period in ["today", "all_time", "chat"] {
        let spent = &v["money"][period]["spent"];
        assert_eq!(spent["kind"], "estimated", "{period} {v}");
        assert!(spent.get("at_least").is_none(), "{period} {v}");
    }
    let h = days(&e, "2026-06-01T13:00:00Z", 3);
    assert!(h["rows"][0]["spent"].get("at_least").is_none(), "{h}");
}

#[test]
fn replies_by_an_answering_model_and_declined_ones_are_counted_apart() {
    let e = env();
    let sid = chat(&e);
    reply(&e, &sid, "claude", "Third-party API", 0.5, "price_row_answering_model", (10, 20), 1.0);
    let v = answer(&e, &sid, "2026-06-01T12:00:00Z");
    is(&v["money"]["chat"]["spent"], "estimated", 0.5, "price table");
    reply(&e, &sid, "claude", "Third-party API", 9.0, "declined_usage_not_reported_may_not_be_billed", (10, 20), 1.0);
    let v = answer(&e, &sid, "2026-06-01T12:00:00Z");
    is(&v["money"]["chat"]["spent"], "estimated", 0.5, "price table");
    reply(&e, &sid, "claude", "Third-party API", 9.0, "price_row_other_model_unconfirmed", (10, 20), 1.0);
    let v = answer(&e, &sid, "2026-06-01T12:00:00Z");
    is(&v["money"]["chat"]["spent"], "estimated", 0.5, "price table");
}

#[test]
fn an_unconfirmed_call_with_no_known_price_makes_the_figure_unknown() {
    let e = env();
    let sid = chat(&e);
    let at = "2026-06-01T11:00:00+00:00";
    let now = "2026-06-01T13:00:00Z";
    // A free price that failed: nothing is held and nothing was owed.
    row(&e.db, "claude", true, "unconfirmed", 0.0, None, "price table", at);
    row(&e.db, "claude", true, "unconfirmed", 0.02, None, "price table", at);
    for period in ["today", "all_time"] {
        let v = answer(&e, &sid, now);
        is(&v["money"][period]["unconfirmed"], "estimated", 0.02, "spend ledger");
        assert_eq!(v["money"][period]["unconfirmed_calls"], 2);
    }
    // One whose price is not known: $0.02 is then no limit either way. The
    // other provider's figure stays, the total does not.
    row(&e.db, "claude", true, "unconfirmed", 0.0, Some(0.0), "price table", at);
    row(&e.db, "openai", true, "unconfirmed", 0.5, None, "price table", at);
    settled(&e.db, "openai", 1.0, at);
    let v = answer(&e, &sid, now);
    for period in ["today", "all_time"] {
        unknown(&v["money"][period]["unconfirmed"]);
        unknown(&v["money"][period]["providers"][0]["unconfirmed"]);
        is(&v["money"][period]["providers"][1]["unconfirmed"], "estimated", 0.5, "spend ledger");
        assert_eq!(v["money"][period]["unconfirmed_calls"], 4);
        assert_eq!(v["money"][period]["providers"][0]["unconfirmed_calls"], 3);
        assert_eq!(v["money"][period]["providers"][1]["unconfirmed_calls"], 1);
        is(&v["money"][period]["spent"], "estimated", 1.0, "spend ledger");
        // A call still held with a free price is not an unconfirmed one.
        is(&v["money"][period]["reserved"], "exact", 0.0, "spend ledger");
    }
    // A chat's saved replies say nothing about unconfirmed calls: no count.
    assert!(v["money"]["chat"]["unconfirmed_calls"].is_null(), "{v}");
    let conn = store::open_read(&e.state.config.db_path).unwrap();
    let h = history(&conn, &e.cache, &clock(now), 3).unwrap();
    unknown(&h["rows"][0]["unconfirmed"]);
    assert_eq!(h["rows"][0]["unconfirmed_calls"], 3);
}

#[test]
fn a_period_with_no_unconfirmed_call_counts_none() {
    let e = env();
    let sid = chat(&e);
    let now = "2026-06-01T13:00:00Z";
    assert_eq!(answer(&e, &sid, now)["money"]["today"]["unconfirmed_calls"], 0);
    settled(&e.db, "claude", 1.0, "2026-06-01T11:00:00+00:00");
    let v = answer(&e, &sid, now);
    assert_eq!(v["money"]["today"]["unconfirmed_calls"], 0);
    assert_eq!(v["money"]["today"]["providers"][0]["unconfirmed_calls"], 0);
}

#[test]
fn a_call_held_since_before_this_start_is_unconfirmed() {
    let e = env();
    let sid = chat(&e);
    row(&e.db, "claude", true, "reserved", 2.0, None, "price table", "2026-06-01T11:00:00+00:00");
    row(&e.db, "claude", true, "reserved", 4.0, None, "price table", "2026-06-01T12:30:00+00:00");
    let mut c = clock("2026-06-01T13:00:00Z");
    c.started = utc("2026-06-01T12:00:00Z");
    let v = answer_by(&e, &sid, &c);
    for period in ["today", "all_time"] {
        is(&v["money"][period]["reserved"], "estimated", 4.0, "spend ledger");
        is(&v["money"][period]["unconfirmed"], "estimated", 2.0, "spend ledger");
    }
    let conn = store::open_read(&e.state.config.db_path).unwrap();
    let h = history(&conn, &e.cache, &c, 3).unwrap();
    is(&h["rows"][0]["unconfirmed"], "estimated", 2.0, "spend ledger");
}

#[test]
fn a_balance_typed_today_counts_spend_from_that_moment() {
    let e = env();
    let sid = chat(&e);
    // 12:00 and 16:00 local; the balance is typed at 15:00.
    settled(&e.db, "claude", 3.0, "2026-05-01T16:00:00+00:00");
    let remaining = |as_of: &str| {
        let b = store::Balance {
            provider: "claude".into(),
            amount: 10.0,
            currency: "USD".into(),
            as_of: as_of.into(),
            entered_at: "2026-05-01T19:00:00+00:00".into(),
            ledger_rowid: None,
        };
        e.db.with_conn(|c| store::set_balance(c, &b)).unwrap();
        let v = answer(&e, &sid, "2026-05-01T22:00:00Z");
        let all = v["balances"].as_array().unwrap().iter().find(|b| b["provider"] == "claude").unwrap().clone();
        all["remaining"]["value"].as_f64().unwrap()
    };
    assert_eq!(remaining("2026-05-01"), 10.0);
    // An earlier date counts from the start of that day.
    assert_eq!(remaining("2026-04-30"), 7.0);
    settled(&e.db, "claude", 1.0, "2026-05-01T20:00:00+00:00");
    assert_eq!(remaining("2026-05-01"), 9.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_meter_does_not_wait_for_the_database_lock_and_cannot_write() {
    let e = env();
    let sid = chat(&e);
    let (locked, is_locked) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let db = e.db.clone();
    // A writer that holds the gateway's lock and the database's write lock.
    let writer = std::thread::spawn(move || {
        db.with_conn(|c| {
            c.execute_batch("BEGIN IMMEDIATE; UPDATE sessions SET title = 'held';")?;
            locked.send(()).unwrap();
            released.recv().unwrap();
            c.execute_batch("COMMIT")?;
            Ok(())
        })
        .unwrap();
    });
    is_locked.recv().unwrap();
    let wait = std::time::Duration::from_secs(60);
    for uri in [format!("/api/usage-meter?session={sid}"), "/api/usage-meter/history".to_string()] {
        let (app, asked) = (e.app.clone(), uri.clone());
        let task = tokio::spawn(async move { call(&app, "GET", &asked, ROOT, None).await.0 });
        let status = tokio::time::timeout(wait, task).await;
        assert_eq!(status.expect("the meter waited for the lock").unwrap(), StatusCode::OK, "{uri}");
    }
    release.send(()).unwrap();
    writer.join().unwrap();

    // While the meter's connection is in the middle of reading, a save goes through.
    let conn = store::open_read(&e.state.config.db_path).unwrap();
    conn.execute_batch("BEGIN; SELECT COUNT(*) FROM spend_ledger;").unwrap();
    settled(&e.db, "claude", 1.0, "2026-05-01T12:00:00+00:00");
    assert!(conn.execute("UPDATE sessions SET title = 'x'", []).is_err());
}

fn read_so_far(e: &Env) -> u64 {
    super::sums::lock(&e.cache).rows_read
}

#[test]
fn a_request_reads_only_what_is_new_or_still_open() {
    let e = env();
    let sid = chat(&e);
    for i in 0..40 {
        settled(&e.db, "claude", 0.5, &format!("2026-05-{:02}T12:00:00+00:00", 1 + i % 28));
    }
    row(&e.db, "claude", true, "reserved", 2.0, None, "price table", "2026-06-01T11:00:00+00:00");
    let now = "2026-06-01T12:00:00Z";
    answer(&e, &sid, now);
    assert_eq!(read_so_far(&e), 41);
    // The open row again, and nothing else.
    answer(&e, &sid, now);
    days(&e, now, 400);
    assert_eq!(read_so_far(&e), 43);
    settled(&e.db, "claude", 1.0, "2026-06-01T11:30:00+00:00");
    let v = answer(&e, &sid, now);
    assert_eq!(read_so_far(&e), 45);
    is(&v["money"]["all_time"]["spent"], "exact", 21.0, "spend ledger");
    // Settled: read once more, then never again.
    e.db.with_conn(|c| Ok(c.execute("UPDATE spend_ledger SET status = 'settled', actual_usd = 2.0 WHERE status = 'reserved'", [])?)).unwrap();
    let v = answer(&e, &sid, now);
    is(&v["money"]["all_time"]["spent"], "exact", 23.0, "spend ledger");
    answer(&e, &sid, now);
    assert_eq!(read_so_far(&e), 46);
}

fn assert_same(kept: &[store::Totals], plain: &[store::Totals], what: &str) {
    let key = |t: &store::Totals| {
        let micro = |v: f64| (v * 1e6).round() as i64;
        (
            (t.provider.clone(), t.paid_rows, t.rough, t.reserved, t.unconfirmed, t.unpriced, t.latest.clone()),
            (micro(t.settled_usd), micro(t.reserved_usd), micro(t.unconfirmed_usd)),
        )
    };
    assert_eq!(kept.iter().map(key).collect::<Vec<_>>(), plain.iter().map(key).collect::<Vec<_>>(), "{what}");
}

#[test]
fn kept_sums_match_plain_sums_through_many_changes() {
    let e = env();
    let mut seed: u64 = 145;
    let mut pick = move |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    let started = "2026-05-04T00:00:00+00:00";
    let cache = std::sync::Mutex::new(Cache::default());
    let conn = store::open_read(&e.state.config.db_path).unwrap();
    let time = |pick: &mut dyn FnMut(u64) -> u64| {
        let minute = [0, 7, 15, 29, 30, 44, 45, 59][pick(8) as usize];
        format!("2026-05-{:02}T{:02}:{minute:02}:{:02}+00:00", 1 + pick(8), pick(24), pick(2) * 30)
    };
    for step in 0..600 {
        let op = pick(11);
        let at = time(&mut pick);
        let provider = ["claude", "openai"][pick(2) as usize];
        let status = ["reserved", "settled", "unconfirmed"][pick(3) as usize];
        let run = if pick(10) == 0 { "carryover" } else { "run" };
        let source = ["price table", "not sent", "page (entered by owner)", "other"][pick(4) as usize];
        let (paid, cost, priced) = (pick(8) != 0, pick(1000) as f64 / 64.0, pick(2) == 0);
        e.db.with_conn(|c| {
            let open = "rowid = (SELECT rowid FROM spend_ledger WHERE status = 'reserved' ORDER BY rowid LIMIT 1)";
            match op {
                0..=5 => {
                    c.execute(
                        "INSERT INTO spend_ledger (id, run_id, principal, provider, model_id, paid, reserved_usd, actual_usd, status, price_source, created_at)
                         VALUES (?1, ?2, 'owner', ?3, 'm', ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![uuid::Uuid::new_v4().to_string(), run, provider, paid, cost, (status == "settled").then_some(cost), status, source, at],
                    )?;
                }
                6 | 7 => { c.execute(&format!("UPDATE spend_ledger SET status = 'settled', actual_usd = ?1 WHERE {open}"), params![cost])?; }
                8 => { c.execute(&format!("UPDATE spend_ledger SET status = 'unconfirmed' WHERE {open}"), [])?; }
                // The newest rowid now holds another row, as after a reuse.
                9 => {
                    c.execute(
                        "UPDATE spend_ledger SET id = ?1, actual_usd = ?2, reserved_usd = ?2, created_at = ?3
                         WHERE rowid = (SELECT MAX(rowid) FROM spend_ledger)",
                        params![uuid::Uuid::new_v4().to_string(), cost, at],
                    )?;
                }
                _ => {
                    c.execute(
                        "INSERT OR REPLACE INTO model_prices (provider, model_pattern, match_kind, input_per_m, output_per_m, cache_read_per_m, source, effective_from, expires_on)
                         VALUES (?1, 'other', 'exact', 1.0, 1.0, ?2, 'other', '2000-01-01', '2999-01-01')",
                        params![provider, priced.then_some(0.1)],
                    )?;
                }
            }
            Ok(())
        })
        .unwrap();
        // Several changes can land between two requests.
        if pick(3) == 0 {
            continue;
        }
        let mut kept = super::sums::lock(&cache);
        let tx = conn.unchecked_transaction().unwrap();
        kept.refresh(&tx, started).unwrap();
        assert_same(&kept.all(), &store::all_time(&tx, started).unwrap(), &format!("step {step}: all"));
        let (a, b) = (time(&mut pick), time(&mut pick));
        let (from, to) = if a <= b { (a, b) } else { (b, a) };
        let kept_dated = kept.between(&tx, &from, &to).unwrap();
        assert_same(&kept_dated, &store::between(&tx, started, &from, &to).unwrap(), &format!("step {step}: {from} to {to}"));
    }
}

#[test]
fn a_full_read_replaces_kept_sums_that_differ() {
    let e = env();
    let sid = chat(&e);
    settled(&e.db, "claude", 1.0, "2026-06-01T11:00:00+00:00");
    let now = "2026-06-01T12:00:00Z";
    answer(&e, &sid, now);
    let db = e.state.config.db_path.clone();
    assert!(!super::sums::check(&e.cache, &db).unwrap());
    // A final row changed in place, which the gateway never does.
    e.db.with_conn(|c| Ok(c.execute("UPDATE spend_ledger SET actual_usd = 5.0", [])?)).unwrap();
    assert!(super::sums::check(&e.cache, &db).unwrap());
    is(&answer(&e, &sid, now)["money"]["all_time"]["spent"], "exact", 5.0, "spend ledger");
    assert!(!super::sums::check(&e.cache, &db).unwrap());
    let mut cache = super::sums::lock(&e.cache);
    assert!(!cache.check_due(std::time::Duration::from_secs(3600)));
    assert!(cache.check_due(std::time::Duration::ZERO));
}

#[test]
fn one_answer_is_read_from_one_moment() {
    let e = env();
    let sid = chat(&e);
    request(&e, &sid, 1, "claude", "claude-opus-5", true, Some(10), true);
    reply(&e, &sid, "claude", "Third-party API", 0.5, "price_row", (10, 2), 3.0);
    let conn = store::open_read(&e.state.config.db_path).unwrap();
    let chat = store::chat(&conn, &sid).unwrap().unwrap();
    let write = || reply(&e, &sid, "claude", "Third-party API", 9.0, "price_row", (10, 2), 3.0);
    let mut asked = false;
    let v = meter(&conn, &e.cache, &chat, &clock("2026-06-01T12:00:00Z"), write, |_| {
        // An engine is asked with no transaction held open.
        asked = conn.is_autocommit();
        Windows::default()
    })
    .unwrap();
    assert!(asked);
    is(&v["money"]["chat"]["spent"], "estimated", 0.5, "price table");
}

#[test]
fn context_is_unknown_past_what_the_context_view_records() {
    let e = env();
    let sid = chat(&e);
    request(&e, &sid, 1, "claude", "claude-opus-5", true, Some(10), true);
    reply(&e, &sid, "claude", "Third-party API", 0.5, "price_row", (10, 2), 3.0);
    let more = |from: i64, to: i64| {
        e.db.with_conn(|c| {
            Ok(c.execute(
                "WITH RECURSIVE n(i) AS (SELECT ?1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
                 INSERT INTO context_requests (session_id, user_seq, created_at, provider, model_asked, model_served,
                     context_limit, limit_stated, format, parts_json, total_bytes, adds_up, summary_seqs, replied,
                     input_tokens, cached_tokens, cache_write_tokens)
                 SELECT session_id, i, created_at, provider, model_asked, model_served, context_limit, limit_stated,
                     format, parts_json, total_bytes, adds_up, summary_seqs, replied, input_tokens, cached_tokens,
                     cache_write_tokens
                 FROM context_requests, n WHERE context_requests.user_seq = 1",
                params![from, to],
            )?)
        })
        .unwrap();
    };
    more(2, context::MAX_ROWS_PER_SESSION - 1);
    let now = "2026-06-01T12:00:00Z";
    is(&answer(&e, &sid, now)["context"]["used"], "exact", 12.0, "provider reported");
    more(context::MAX_ROWS_PER_SESSION, context::MAX_ROWS_PER_SESSION);
    let v = answer(&e, &sid, now);
    unknown(&v["context"]["used"]);
    unknown(&v["context"]["percent"]);
    unknown(&v["speed"]["last_reply"]);
}

#[test]
fn context_is_unknown_after_twenty_failed_requests_in_a_row() {
    let e = env();
    let sid = chat(&e);
    request(&e, &sid, 1, "claude", "claude-opus-5", true, Some(10), true);
    reply(&e, &sid, "claude", "Third-party API", 0.5, "price_row", (10, 2), 3.0);
    let now = "2026-06-01T12:00:00Z";
    for seq in 2..21 {
        request(&e, &sid, seq, "claude", "claude-opus-5", true, None, false);
    }
    is(&answer(&e, &sid, now)["context"]["used"], "exact", 12.0, "provider reported");
    request(&e, &sid, 21, "claude", "claude-opus-5", true, None, false);
    unknown(&answer(&e, &sid, now)["context"]["used"]);
}

#[tokio::test]
async fn a_clock_put_back_after_a_balance_was_typed_makes_the_rest_unknown() {
    let e = env();
    let sid = chat(&e);
    settled(&e.db, "claude", 1.0, "2026-05-01T12:00:00+00:00");
    let body = json!({ "amount": 10.0, "currency": "USD", "date": "2026-05-01" });
    let (st, _) = call(&e.app, "PUT", "/api/usage-meter/balance/claude", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let claude = || {
        let v = answer(&e, &sid, "2999-01-01T00:00:00Z");
        v["balances"].as_array().unwrap().iter().find(|b| b["provider"] == "claude").unwrap().clone()
    };
    is(&claude()["remaining"], "estimated", 9.0, "TOOL's estimate");
    // Written after the balance, stamped before it.
    settled(&e.db, "openai", 1.0, "2026-04-01T12:00:00+00:00");
    let b = claude();
    unknown(&b["remaining"]);
    assert!(b["note"].as_str().unwrap().contains("an earlier time"), "{b}");
    // A balance stored before the ledger position was kept is as before.
    e.db.with_conn(|c| Ok(c.execute("UPDATE usage_meter_balances SET ledger_rowid = NULL", [])?)).unwrap();
    is(&claude()["remaining"], "estimated", 9.0, "TOOL's estimate");
}

#[tokio::test]
async fn a_row_stamped_after_today_makes_the_rest_unknown() {
    let e = env();
    let sid = chat(&e);
    let body = json!({ "amount": 10.0, "currency": "USD", "date": "2026-05-01" });
    let (st, _) = call(&e.app, "PUT", "/api/usage-meter/balance/claude", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let claude = || {
        let v = answer(&e, &sid, "2999-01-01T00:00:00Z");
        v["balances"].as_array().unwrap().iter().find(|b| b["provider"] == "claude").unwrap().clone()
    };
    is(&claude()["remaining"], "estimated", 10.0, "TOOL's estimate");
    // Written with the clock far ahead, which was then set right.
    settled(&e.db, "claude", 1.0, "3000-01-01T12:00:00+00:00");
    let b = claude();
    unknown(&b["remaining"]);
    assert!(b["note"].as_str().unwrap().contains("a later time"), "{b}");
}

/// While one request holds the sums, others wait on blocking threads or for
/// their turn, never on the async worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn waiting_for_the_sums_does_not_stop_the_async_worker() {
    let e = env();
    let sid = chat(&e);
    let shared = Arc::new(std::sync::Mutex::new(Cache::default()));
    let turns = Arc::new(tokio::sync::Semaphore::new(2));
    let app = super::routes::routes_sharing(Engines::default(), shared.clone(), turns.clone())
        .layer(axum::Extension(Principal::Owner(crate::principal::OwnerPrincipal { session_id: None })))
        .with_state(e.state.clone());

    let (held, is_held) = std::sync::mpsc::channel();
    let (ran, has_run) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _sums = super::sums::lock(&shared);
        held.send(()).unwrap();
        // Only a stopped worker lets this run out.
        has_run.recv_timeout(std::time::Duration::from_secs(60)).is_ok()
    });
    is_held.recv().unwrap();
    let requests: Vec<_> = [format!("/usage-meter?session={sid}"), "/usage-meter/history".into()]
        .iter()
        .cycle()
        .take(6)
        .map(|uri| {
            let (app, uri) = (app.clone(), uri.clone());
            tokio::spawn(async move { call(&app, "GET", &uri, ROOT, None).await.0 })
        })
        .collect();
    // Runs on the one worker, after the turns are all taken.
    let probe = tokio::spawn(async move {
        while turns.available_permits() > 0 && !holder.is_finished() {
            tokio::task::yield_now().await;
        }
        let _ = ran.send(());
        holder
    });
    let holder = probe.await.unwrap();
    assert!(holder.join().unwrap(), "the async worker stopped, or the reads took no turns");
    for request in requests {
        assert_eq!(request.await.unwrap(), StatusCode::OK);
    }
}

#[tokio::test]
async fn a_chat_with_a_high_estimate_and_a_missing_call_says_both_ways() {
    let e = env();
    let sid = chat(&e);
    let note = || answer(&e, &sid, "2999-01-01T00:00:00Z")["money"]["chat"]["note"].clone();
    // An amount that may be above the real one.
    reply(&e, &sid, "claude", "Third-party API", 1.0, "upper_bound", (10, 2), 3.0);
    assert!(note().is_null(), "{}", note());
    // A call with no cost to add, from another provider.
    reply(&e, &sid, "openai", "Third-party API", 9.0, "reserved_upper_bound_usage_not_reported", (10, 2), 3.0);
    let said = note();
    assert!(said.as_str().unwrap().contains("lower or higher"), "{said}");
    let v = answer(&e, &sid, "2999-01-01T00:00:00Z");
    is(&v["money"]["chat"]["spent"], "estimated", 1.0, "TOOL's estimate");
}
