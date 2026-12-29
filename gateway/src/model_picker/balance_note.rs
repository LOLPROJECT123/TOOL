//! The balance TOOL already has stored, beside a paid model (#117).
//!
//! It reads two records and nothing else: the last answer of a provider whose
//! balance check is on, and the amount the owner typed on the usage meter. It
//! takes no key and no client and is not async, so it cannot ask a provider.
//! It runs after the choice is made and changes only the note.

use crate::{balances, db::Database, principal::OwnerOnly, usage_meter::store};
use serde_json::{json, Value};

/// Adds `balance` to every paid entry; `null` means unknown. A balance is the
/// owner's information, so the caller shows that it is the owner.
pub(super) fn add(_owner: &OwnerOnly, db: &Database, entries: &mut [Value]) {
    let typed = db.with_conn(|c| store::balances(c)).unwrap_or_default();
    let now = chrono::Utc::now().timestamp();
    for entry in entries.iter_mut().filter(|e| e["paid"] == json!(true)) {
        let note = entry["provider"].as_str().map(|p| note(db, &typed, p, now)).unwrap_or_default();
        entry["balance"] = note;
    }
}

fn note(db: &Database, typed: &[store::Balance], provider: &str, now: i64) -> Value {
    let typed = typed.iter().find(|b| b.provider == provider);
    if let Ok((true, stopped)) = balances::check_state(db, provider) {
        if let Some(answer) = balances::latest(db, provider) {
            // Once TOOL stopped asking, an amount typed since then is the newer one.
            if !(stopped && typed.is_some_and(|b| typed_after(b, answer.measured_at))) {
                let at = chrono::DateTime::from_timestamp(answer.measured_at, 0).unwrap_or_default();
                return json!({
                    "amounts": answer.amounts,
                    "measured_at": at.to_rfc3339(),
                    "age_seconds": (now - answer.measured_at).max(0),
                    "old": answer.old,
                });
            }
        }
    }
    match typed {
        Some(b) => json!({ "entered": { "amount": b.amount, "currency": b.currency, "date": b.as_of } }),
        None => Value::Null,
    }
}

fn typed_after(b: &store::Balance, secs: i64) -> bool {
    chrono::DateTime::parse_from_rfc3339(&b.entered_at).is_ok_and(|at| at.timestamp() > secs)
}

#[cfg(test)]
mod tests {
    use super::super::gather::{self, Engines};
    use super::super::load::{LoadConfig, Loads};
    use crate::api::AppState;
    use crate::balances::{self, Amount, Provider};
    use crate::principal::{self, DeviceScope, IssueAgent, IssueDevice, OwnerOnly, Principal};
    use crate::providers::keychain::MemoryFallbackKeychain;
    use axum::{body::Body, http::Request, http::StatusCode, Extension};
    use serde_json::{json, Value};
    use std::sync::{Arc, RwLock};
    use std::time::Duration;
    use tower::ServiceExt;

    const ROOT: &str = "test-token-0123456789abcdef0123456789";

    fn discovery() -> crate::detect::SystemDiscoveryReport {
        let field = |value: Value| json!({"value": value, "source": "test", "confidence": "high", "timestamp": "t"});
        serde_json::from_value(json!({
            "detected_at": "t", "probe_duration_ms": 0,
            "os": field(json!({"family":"linux","name":"l","version":"1","kernel":"1","arch":"x86_64","is_wsl2":false,"topology_note":""})),
            "cpu": field(json!({"brand":"c","physical_cores":4,"logical_cores":8,"simd_features":[],"recommended_decode_threads":4,"recommended_prefill_threads":8})),
            "memory": field(json!({"total_gb":16.0,"available_gb":8.0,"swap_total_gb":0.0,"swap_used_gb":0.0,"unified_memory":false,"usable_for_models_gb":8.0})),
            "gpus": field(json!([])),
            "storage": field(json!({"model_dir":"m","free_gb":100.0,"total_gb":200.0,"disk_kind":"SSD","est_read_gbps":3.0,"warning":null})),
            "runtimes": [], "local_models": [], "api_providers": [],
            "recommendations": {"default_profile":"Balanced","selected_backend":"CPU","usable_compute_gb":8.0,"est_memory_bandwidth_gbps":50.0,"picks":[],"profiles":[],"summary_plain_language":""},
            "never_auto_changed": []
        }))
        .unwrap()
    }

    /// A gateway with a DeepSeek key, so one paid model is listed.
    fn state(dir: &std::path::Path) -> AppState {
        let mut cfg = crate::config::GatewayConfig::default();
        cfg.data_dir = dir.to_path_buf();
        cfg.db_path = dir.join("test.db");
        cfg.auth_token = ROOT.into();
        let vault = crate::providers::SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
        vault.set_key("deepseek", "sk-test-deepseek-000000000001".into());
        AppState {
            db: crate::db::Database::open(&cfg.db_path).unwrap(),
            durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
            superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
            collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
            inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
            config: cfg,
            vault,
            warm_pool: crate::runtime::WarmPool::new(1),
            discovery: Arc::new(RwLock::new(Some(discovery()))),
            pricing: crate::pricing::PricingRegistry::new_with_defaults(),
            fleet: Default::default(),
            agents: Default::default(),
            messaging: Default::default(),
            blackboard: Default::default(),
            offline: Default::default(),
            engine: Default::default(),
            ecosystem: Default::default(),
            bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
        }
    }

    /// Engines nothing answers for.
    fn closed() -> Engines {
        let patient = Duration::from_secs(60);
        Engines {
            ollama: "http://127.0.0.1:1".into(),
            llamacpp: "http://127.0.0.1:1".into(),
            host: None,
            file_deadline: patient,
            probe_timeout: patient,
            detail_deadline: patient,
            build_client: gather::probe_client,
            free_ram_gb: gather::free_ram_gb,
        }
    }

    async fn open_picker(s: &AppState, who: Principal) -> (StatusCode, Value) {
        let app = super::super::router(Loads::new(closed(), LoadConfig::default())).with_state(s.clone()).layer(Extension(who));
        let req = Request::builder()
            .method("POST")
            .uri("/model-picker")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "privacy_class": "api_ok" }).to_string()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn owner(s: &AppState) -> Principal {
        principal::resolve(&s.db, ROOT, ROOT).unwrap()
    }

    fn paid(list: &Value) -> Value {
        list["entries"].as_array().unwrap().iter().find(|e| e["provider"] == "deepseek").expect("deepseek is listed")["balance"].clone()
    }

    fn amount(value: &str) -> Amount {
        Amount { label: "balance".into(), kind: "exact".into(), value: Some(value.into()), unit: "USD".into(), source: None, measured_at: None, reason: None }
    }

    fn answered(s: &AppState, value: &str) {
        let at = chrono::Utc::now().timestamp() - 3 * 3600;
        balances::record_for_test(&s.db, Provider::DeepSeek, vec![amount(value)], at, false).unwrap();
    }

    fn typed(s: &AppState, value: f64) {
        typed_at(s, value, "2026-05-01T10:00:00+00:00");
    }

    fn typed_at(s: &AppState, value: f64, entered_at: &str) {
        s.db.with_conn(|c| {
            crate::usage_meter::store::set_balance(
                c,
                &crate::usage_meter::store::Balance {
                    provider: "deepseek".into(),
                    amount: value,
                    currency: "USD".into(),
                    as_of: "2026-05-01".into(),
                    entered_at: entered_at.into(),
                    ledger_rowid: None,
                },
            )
        })
        .unwrap();
    }

    #[tokio::test]
    async fn a_saved_key_not_read_since_the_start_has_its_paid_model_listed() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = state(dir.path());
        let store = crate::providers::saved_names_tests::Store::holding(&["deepseek"]);
        let started = |s: &AppState| crate::providers::SecretVault::with_backend(store.clone()).noting_in(s.db.clone());
        // An earlier run used the key, and so noted it.
        assert!(started(&s).stored_key("deepseek").is_some());
        s.vault = started(&s);
        let (_, list) = open_picker(&s, owner(&s)).await;
        paid(&list);
    }

    #[tokio::test]
    async fn a_paid_model_shows_what_is_stored_and_a_local_one_nothing() {
        let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
        let s = state(dir.path());
        let (_, list) = open_picker(&s, owner(&s)).await;
        assert_eq!(paid(&list), Value::Null, "never asked: unknown, not zero");
        let local = list["entries"].as_array().unwrap().iter().find(|e| e["provider"] == "local_builtin").unwrap();
        assert!(local.get("balance").is_none(), "{local}");

        typed(&s, 7.5);
        let (_, list) = open_picker(&s, owner(&s)).await;
        assert_eq!(paid(&list), json!({"entered": {"amount": 7.5, "currency": "USD", "date": "2026-05-01"}}));

        answered(&s, "4.20");
        let (_, list) = open_picker(&s, owner(&s)).await;
        let note = paid(&list);
        assert_eq!(note["amounts"][0]["value"], "4.20", "{note}");
        assert!(note["age_seconds"].as_i64().unwrap() >= 3 * 3600, "{note}");
        assert_eq!(note["old"], true);

        // Switched off, the provider's answer is not shown.
        s.db.with_conn(|c| Ok(c.execute("UPDATE provider_balances SET enabled = 0", [])?)).unwrap();
        let (_, list) = open_picker(&s, owner(&s)).await;
        assert!(paid(&list).get("entered").is_some(), "{list}");
    }

    #[tokio::test]
    async fn a_typed_amount_newer_than_a_stopped_answer_is_shown() {
        let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
        let s = state(dir.path());
        answered(&s, "4.20");
        s.db.with_conn(|c| Ok(c.execute("UPDATE provider_balances SET stopped = 'The key was refused.'", [])?)).unwrap();
        typed(&s, 7.5);
        let (_, list) = open_picker(&s, owner(&s)).await;
        assert_eq!(paid(&list)["amounts"][0]["value"], "4.20", "typed before the answer");
        typed_at(&s, 9.0, &chrono::Utc::now().to_rfc3339());
        let (_, list) = open_picker(&s, owner(&s)).await;
        assert_eq!(paid(&list)["entered"]["amount"], 9.0, "{list}");
    }

    #[test]
    fn a_paid_ollama_entry_is_unknown() {
        let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
        let s = state(dir.path());
        balances::record_for_test(&s.db, Provider::OllamaCloud, vec![amount("4.20")], chrono::Utc::now().timestamp(), false).unwrap();
        let mut entries = [json!({ "provider": "ollama", "paid": true })];
        super::add(&OwnerOnly(owner(&s)), &s.db, &mut entries);
        assert_eq!(entries[0].get("balance"), Some(&Value::Null));
    }

    #[tokio::test]
    async fn a_zero_balance_changes_neither_the_pick_nor_the_list() {
        let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
        let s = state(dir.path());
        s.db.set_setting(super::super::ALLOW_PAID_KEY, &json!(true), true).unwrap();
        // A paid model is picked only when its price is known.
        crate::spend::prices::upsert(
            &s.db,
            crate::spend::prices::PriceRow {
                provider: "deepseek".into(),
                model_pattern: "deepseek-chat".into(),
                match_kind: "exact".into(),
                input_per_m: 1.0,
                output_per_m: 1.0,
                cache_read_per_m: None,
                cache_write_per_m: None,
                source: "test".into(),
                effective_from: "2026-01-01".into(),
                expires_on: "2099-01-01".into(),
            },
        )
        .unwrap();
        let picked = |list: &Value| {
            (list["choice"]["status"].clone(), list["choice"]["pick"]["provider"].clone(), list["choice"]["pick"]["model_id"].clone())
        };
        let expected = (json!("chosen"), json!("deepseek"), json!("deepseek-chat"));
        let without = |mut list: Value| {
            for e in list["entries"].as_array_mut().unwrap() {
                e.as_object_mut().unwrap().remove("balance");
            }
            (list["choice"].clone(), list["entries"].clone())
        };
        answered(&s, "100");
        let (_, rich) = open_picker(&s, owner(&s)).await;
        answered(&s, "0");
        let (_, empty) = open_picker(&s, owner(&s)).await;
        assert_eq!(picked(&rich), expected, "{rich}");
        assert_eq!(picked(&empty), expected, "{empty}");
        assert_eq!(paid(&empty)["amounts"][0]["value"], "0");
        assert_eq!(without(rich), without(empty));
    }

    /// An ask writes its time before it sends anything, and every provider TOOL
    /// can ask has a key and its check on here: no time written means nothing
    /// was asked.
    #[tokio::test]
    async fn opening_the_picker_asks_no_provider() {
        let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
        let s = state(dir.path());
        for p in Provider::ALL {
            s.vault.set_key(p.id(), "sk-test-000000000000000000000001".into());
            balances::record_for_test(&s.db, p, vec![amount("4.20")], chrono::Utc::now().timestamp() - 3600, false).unwrap();
        }
        let on: i64 = s
            .db
            .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM provider_balances WHERE enabled", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(on, 3);
        open_picker(&s, owner(&s)).await;
        open_picker(&s, owner(&s)).await;
        let asked: i64 = s
            .db
            .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM provider_balances WHERE last_attempt IS NOT NULL", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(asked, 0);
    }

    #[tokio::test]
    async fn only_the_owner_gets_an_amount() {
        let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
        let s = state(dir.path());
        answered(&s, "4.20");
        let sid = s.db.create_session("t", "api_ok", "m", "ollama", "Auto", "Simple", "native").unwrap().id;
        let (_, agent) = principal::issue_agent(
            &s.db,
            &IssueAgent {
                agent_id: "a1".into(),
                session_id: sid,
                caps: vec![principal::Cap::ToolsCall],
                max_sandbox_mode: None,
                ttl_minutes: None,
                max_calls: None,
                max_depth: None,
            },
        )
        .unwrap();
        let (_, phone) =
            principal::issue_device(&s.db, &IssueDevice { name: "p".into(), scopes: vec![DeviceScope::ReadApprovals], ttl_days: None }).unwrap();
        for token in [agent, phone] {
            let who = principal::resolve(&s.db, ROOT, &token).unwrap();
            let (status, list) = open_picker(&s, who).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert!(!list.to_string().contains("4.20"), "{list}");
        }
    }
}
