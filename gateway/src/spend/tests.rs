//! Spend gate unit tests (#71). Each guard has a test that fails when the
//! guard is removed; the PR description lists the mutation runs.

use super::*;
use chrono::TimeZone;

fn db() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("spend.db")).unwrap();
    (dir, db)
}

fn price(provider: &str, model: &str, input: f64, output: f64) -> prices::PriceRow {
    prices::PriceRow {
        provider: provider.into(),
        model_pattern: model.into(),
        match_kind: "exact".into(),
        input_per_m: input,
        output_per_m: output,
        cache_read_per_m: None,
        cache_write_per_m: None,
        source: "test".into(),
        effective_from: "2026-01-01".into(),
        expires_on: "2099-01-01".into(),
    }
}

fn ask<'a>(provider: &'a str, model: &'a str, max_out: u32) -> Ask<'a> {
    Ask { provider, model, endpoint: None, est_input_tokens: 0, max_output_tokens: max_out }
}

fn limits(usd: f64, steps: u32) -> RunLimits {
    RunLimits { max_usd: usd, max_steps: steps }
}

fn cap(v: f64) -> impl Fn(&str) -> Result<f64, SpendError> {
    move |_| Ok(v)
}

#[test]
fn env_cap_table_fails_closed() {
    // (raw env value, expected) — None in the input means "not set".
    let ok: &[(Option<&str>, f64)] = &[(None, 5.0), (Some("0"), 0.0), (Some("2.5"), 2.5), (Some(" 3 "), 3.0), (Some("1e2"), 100.0)];
    for (raw, want) in ok {
        assert_eq!(parse_usd(*raw, DEFAULT_PROVIDER_CAP_USD), Ok(*want), "{:?}", raw);
    }
    for raw in ["-1", "-0.01", "NaN", "nan", "inf", "+inf", "infinity", "-inf", "", "  ", "abc", "5 dollars", "1e400"] {
        assert!(parse_usd(Some(raw), DEFAULT_PROVIDER_CAP_USD).is_err(), "'{}' must refuse, not mean uncapped", raw);
    }
    assert_eq!(cap_env_var("azure_foundry"), "HARNESS_BUDGET_CAP_AZURE_FOUNDRY");
    assert_eq!(cap_env_var("openai_compat"), "HARNESS_BUDGET_CAP_OPENAI_COMPAT");
}

#[test]
fn invalid_or_zero_cap_refuses_paid_calls() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-cap", 1.0, 1.0)).unwrap();
    let run = Run::start("owner", limits(0.5, 8));
    let invalid = |_: &str| Err(SpendError::InvalidCap { var: "HARNESS_BUDGET_CAP_OPENAI".into(), value: "NaN".into() });
    assert_eq!(reserve_ask(&db, &run, &ask("openai", "m-cap", 10), invalid).unwrap_err().code(), "invalid_cap_setting");
    assert_eq!(reserve_ask(&db, &run, &ask("openai", "m-cap", 10), cap(0.0)).unwrap_err().code(), "paid_disabled");
    // Free calls never read the cap.
    assert!(reserve_ask(&db, &run, &ask("ollama", "q", 10), invalid).is_ok());
}

#[test]
fn ledger_read_error_refuses() {
    // The pure check: a read error is a refusal, never "0 spent".
    assert!(matches!(check_budget(Err(anyhow::anyhow!("disk I/O error")), 5.0, 0.0), Err(BudgetMiss::Db(_))));
    assert_eq!(check_budget(Ok(1.0), 5.0, 0.5), Ok(()));
    // End to end: the ledger table is gone.
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-db", 1.0, 1.0)).unwrap();
    db.with_conn(|c| Ok(c.execute_batch("DROP TABLE spend_ledger")?)).unwrap();
    let run = Run::start("owner", limits(0.5, 8));
    let e = reserve_ask(&db, &run, &ask("openai", "m-db", 10), cap(5.0)).unwrap_err();
    assert_eq!(e.code(), "ledger_unavailable", "{}", e);
    assert_eq!(e.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[test]
fn twenty_parallel_reservations_never_exceed_the_cap() {
    let (_d, db) = db();
    // 1000 output tokens at $62.50/M = $0.0625 each: exactly 16 fit in $1.
    prices::upsert(&db, price("openai", "m-par", 0.0, 62.5)).unwrap();
    let handles: Vec<_> = (0..20)
        .map(|_| {
            let db = db.clone();
            std::thread::spawn(move || {
                let run = Run::start("owner", limits(1.0, 8));
                reserve_ask(&db, &run, &ask("openai", "m-par", 1000), cap(1.0))
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let ok = results.iter().filter(|r| r.is_ok()).count();
    assert_eq!(ok, 16, "exactly the reservations that fit: {:?}", results.iter().filter_map(|r| r.as_ref().err()).collect::<Vec<_>>());
    assert!(results.iter().filter_map(|r| r.as_ref().err()).all(|e| e.code() == "provider_cap"));
    let spent = provider_spent(&db, "openai").unwrap();
    assert!(spent <= 1.0 + 1e-12, "reserved {} > cap", spent);
    // Open reservations count: one more is refused while they are held.
    let run = Run::start("owner", limits(1.0, 8));
    assert_eq!(reserve_ask(&db, &run, &ask("openai", "m-par", 1000), cap(1.0)).unwrap_err().code(), "provider_cap");
    drop(results);
}

#[test]
fn exact_fit_is_allowed_one_cent_over_is_not() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-fit", 0.0, 250.0)).unwrap(); // 1000 out = $0.25
    let run = Run::start("owner", limits(0.5, 8));
    let a = reserve_ask(&db, &run, &ask("openai", "m-fit", 1000), cap(0.5)).unwrap();
    let b = reserve_ask(&db, &run, &ask("openai", "m-fit", 1000), cap(0.5)).expect("$0.25 + $0.25 = $0.50 fits a $0.50 cap");
    assert_eq!(reserve_ask(&db, &run, &ask("openai", "m-fit", 4), cap(0.5)).unwrap_err().code(), "provider_cap");
    drop((a, b));
}

#[test]
fn step_nine_is_refused() {
    let (_d, db) = db();
    let run = Run::start("owner", limits(0.5, 8));
    let mut held = Vec::new();
    for i in 0..8 {
        held.push(reserve_ask(&db, &run, &ask("local_builtin", "diag", 16), cap(5.0)).unwrap_or_else(|e| panic!("step {}: {}", i + 1, e)));
    }
    let e = reserve_ask(&db, &run, &ask("local_builtin", "diag", 16), cap(5.0)).unwrap_err();
    assert_eq!(e, SpendError::StepCap { steps: 8, max: 8 });
    // Settled and released steps still count.
    for p in held.drain(..) {
        drop(p);
    }
    assert!(reserve_ask(&db, &run, &ask("local_builtin", "diag", 16), cap(5.0)).is_err());
    // Another run starts from zero.
    assert!(reserve_ask(&db, &Run::start("owner", limits(0.5, 8)), &ask("local_builtin", "diag", 16), cap(5.0)).is_ok());
}

#[test]
fn run_dollar_cap_is_separate_from_provider_cap() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-run", 0.0, 250.0)).unwrap(); // $0.25 per 1000 out
    let run = Run::start("owner", limits(0.5, 8));
    let _a = reserve_ask(&db, &run, &ask("openai", "m-run", 1000), cap(100.0)).unwrap();
    let _b = reserve_ask(&db, &run, &ask("openai", "m-run", 1000), cap(100.0)).unwrap();
    assert_eq!(reserve_ask(&db, &run, &ask("openai", "m-run", 1000), cap(100.0)).unwrap_err().code(), "run_cap");
}

#[test]
fn request_limits_only_lower() {
    let server = limits(0.5, 8);
    assert_eq!(server.lowered(Some(100.0), Some(100)), server, "JSON cannot raise caps");
    assert_eq!(server.lowered(Some(0.1), Some(3)), limits(0.1, 3));
    assert_eq!(server.lowered(None, None), server);
    for bad in [f64::NAN, f64::INFINITY, -1.0] {
        assert_eq!(server.lowered(Some(bad), None), server, "{} ignored", bad);
    }
    assert_eq!(server.lowered(Some(0.0), Some(0)), limits(0.0, 0));
}

#[test]
fn missing_and_expired_prices_refuse_paid_calls() {
    let (_d, db) = db();
    let run = Run::start("owner", limits(0.5, 8));
    assert_eq!(reserve_ask(&db, &run, &ask("openai", "no-such-model", 10), cap(5.0)).unwrap_err().code(), "no_price");
    let mut old = price("openai", "m-old", 1.0, 1.0);
    old.effective_from = "2020-01-01".into();
    old.expires_on = "2021-01-01".into();
    prices::upsert(&db, old).unwrap();
    assert_eq!(reserve_ask(&db, &run, &ask("openai", "m-old", 10), cap(5.0)).unwrap_err().code(), "price_expired");
    // Non-finite prices cannot be stored.
    assert!(prices::upsert(&db, price("openai", "m-nan", f64::NAN, 1.0)).is_err());
    assert!(prices::upsert(&db, price("openai", "m-neg", -1.0, 1.0)).is_err());
}

#[test]
fn seeded_rows_cover_the_ui_defaults_with_sources() {
    let (_d, db) = db();
    let day = Utc.with_ymd_and_hms(2026, 12, 21, 12, 0, 0).unwrap();
    for (p, m) in [
        ("gemini", "gemini-3.5-flash-lite"),
        ("gemini", "gemini-3.6-flash"),
        ("openrouter", "openai/gpt-4.1"),
        ("openrouter", "anthropic/claude-sonnet-5"),
        ("claude", "claude-sonnet-4-20250514"),
        ("claude", "claude-opus-5-5"),
        ("openai", "gpt-4.1"),
        ("bedrock", "anthropic.claude-sonnet-5-v1:0"),
        ("opencode", "deepseek-v4.1-flash-free"),
    ] {
        let row = db.with_conn(|c| prices::lookup(c, p, m, day)).unwrap().unwrap_or_else(|e| panic!("{}/{}: {}", p, m, e));
        assert!(!row.source.is_empty() && row.source.contains("20"), "{}/{} has a dated source", p, m);
    }
    // Longest prefix wins: opus-5-5 is not priced as opus-5.
    let row = db.with_conn(|c| prices::lookup(c, "claude", "claude-opus-5-5-20261201", day)).unwrap().unwrap();
    assert_eq!(row.input_per_m, 4.0);
    // No 0.25x / 1.25x invented cache prices in the repo-table seeds.
    for r in prices::seed_rows().iter().filter(|r| r.source.contains("pricing/mod.rs")) {
        if let Some(cr) = r.cache_read_per_m {
            assert!((cr - r.input_per_m * 0.25).abs() > 1e-9 || r.input_per_m == 0.0, "{} cache read is the 0.25x fallback", r.model_pattern);
        }
        if let Some(cw) = r.cache_write_per_m {
            assert!((cw - r.input_per_m * 1.25).abs() > 1e-9 || r.input_per_m == 0.0, "{} cache write is the 1.25x fallback", r.model_pattern);
        }
    }
    // Rows expire, so after the expiry day a paid call is refused.
    let later = Utc.with_ymd_and_hms(2027, 6, 1, 0, 0, 0).unwrap();
    assert!(matches!(db.with_conn(|c| prices::lookup(c, "gemini", "gemini-3.5-flash-lite", later)).unwrap(), Err(SpendError::PriceExpired { .. })));
}

#[test]
fn unknown_cache_price_is_billed_at_input_price() {
    let row = price("openai", "x", 2.0, 8.0);
    let m = GenerationMetrics { input_tokens: 1_000_000, cached_tokens: 500_000, output_tokens: 0, ..Default::default() };
    assert!((prices::cost_of(&row, &m) - 2.0).abs() < 1e-9, "NULL cache price = input price, never a guess");
    let mut known = row.clone();
    known.cache_read_per_m = Some(0.5);
    assert!((prices::cost_of(&known, &m) - 1.25).abs() < 1e-9);
}

#[test]
fn failed_or_cancelled_sent_call_stays_unconfirmed_and_unsent_is_released() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-drop", 0.0, 100.0)).unwrap(); // $0.1 per 1000
    let run = Run::start("owner", limits(0.5, 8));
    let p = reserve_ask(&db, &run, &ask("openai", "m-drop", 1000), cap(5.0)).unwrap();
    p.mark_sent();
    drop(p); // error or cancel after sending
    assert!((provider_spent(&db, "openai").unwrap() - 0.1).abs() < 1e-12, "kept as unconfirmed spend");
    let status: String = db.with_conn(|c| Ok(c.query_row("SELECT status FROM spend_ledger WHERE run_id = ?1", params![run.id()], |r| r.get(0))?)).unwrap();
    assert_eq!(status, "unconfirmed");

    let run2 = Run::start("owner", limits(0.5, 8));
    let p = reserve_ask(&db, &run2, &ask("openai", "m-drop", 1000), cap(5.0)).unwrap();
    drop(p); // refused by a local gate before sending
    assert!((provider_spent(&db, "openai").unwrap() - 0.1).abs() < 1e-12, "nothing sent, nothing spent");
}

#[test]
fn settle_uses_the_reserved_price_row_or_billed_cost() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-settle", 1.0, 2.0)).unwrap();
    let run = Run::start("owner", limits(0.5, 8));
    let p = reserve_ask(&db, &run, &ask("openai", "m-settle", 1000), cap(5.0)).unwrap();
    p.mark_sent();
    let mut m = GenerationMetrics { input_tokens: 1000, output_tokens: 500, est_cost_usd: 99.0, cost_source: "reported_tokens_official_rate".into(), ..Default::default() };
    let c = p.settle(&mut m);
    assert!((c - 0.002).abs() < 1e-12, "{}", c);
    assert_eq!((m.est_cost_usd, m.cost_source.as_str()), (c, "price_row"));
    assert!((provider_spent(&db, "openai").unwrap() - 0.002).abs() < 1e-12);

    let p = reserve_ask(&db, &run, &ask("openai", "m-settle", 1000), cap(5.0)).unwrap();
    let mut billed = GenerationMetrics { est_cost_usd: 0.0123, cost_source: "openrouter_billed".into(), ..Default::default() };
    assert_eq!(p.settle(&mut billed), 0.0123);
}

#[test]
fn paid_means_third_party_including_remote_openai_compat() {
    assert!(is_paid("claude", None));
    assert!(is_paid("openai_compat", Some("https://api.example.com/v1")));
    assert!(is_paid("openai_compat", None));
    assert!(!is_paid("openai_compat", Some("http://127.0.0.1:8000/v1")));
    assert!(!is_paid("openai_compat", Some("http://192.168.1.10:8000/v1")));
    for local in ["ollama", "llamacpp", "local_builtin", "lmstudio"] {
        assert!(!is_paid(local, None), "{}", local);
    }
}

#[test]
fn permit_must_match_its_request() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-a", 1.0, 1.0)).unwrap();
    let run = Run::start("owner", limits(0.5, 8));
    let p = reserve_ask(&db, &run, &ask("openai", "m-a", 1000), cap(5.0)).unwrap();
    let req = |provider: &str, model: &str, max: u32| GenerationRequest {
        provider: provider.into(),
        model_id: model.into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
        explanation_level: "Standard".into(),
        messages: vec![],
        temperature: 0.0,
        max_tokens: max,
        context_limit: 1000,
    };
    assert!(p.check_request(&req("openai", "m-a", 1000)).is_ok());
    assert!(p.check_request(&req("openai", "other", 1000)).is_err(), "a permit for one model cannot pay for another");
    assert!(p.check_request(&req("claude", "m-a", 1000)).is_err());
    assert!(p.check_request(&req("openai", "m-a", 1001)).is_err(), "more output than reserved");
}

#[test]
fn carryover_runs_once() {
    let (_d, db) = db();
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO usage_ledger (id, session_id, provider, model_id, residency, input_tokens, output_tokens, est_cost_usd, created_at) VALUES ('u1', 's', 'gemini', 'g', 'Third-party API', 1, 1, 2.5, 'now')",
            [],
        )?;
        c.execute("DELETE FROM spend_meta", [])?;
        migrate(c)?;
        migrate(c)?;
        Ok(())
    })
    .unwrap();
    assert!((provider_spent(&db, "gemini").unwrap() - 2.5).abs() < 1e-12, "old spend carried over exactly once");
}
