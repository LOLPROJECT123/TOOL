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
    let mut m = GenerationMetrics { input_tokens: 1000, output_tokens: 500, est_cost_usd: 99.0, cost_source: "reported_tokens_official_rate".into(), usage_reported: true, ..Default::default() };
    let c = p.settle(&mut m);
    assert!((c - 0.002).abs() < 1e-12, "{}", c);
    assert_eq!((m.est_cost_usd, m.cost_source.as_str()), (c, "price_row"));
    assert!((provider_spent(&db, "openai").unwrap() - 0.002).abs() < 1e-12);

    // A non-OpenRouter provider claiming a billed cost is not trusted: the
    // price row decides.
    let p = reserve_ask(&db, &run, &ask("openai", "m-settle", 1000), cap(5.0)).unwrap();
    p.mark_sent();
    let mut fake = GenerationMetrics { input_tokens: 1000, output_tokens: 500, est_cost_usd: 0.0, cost_source: "openrouter_billed".into(), usage_reported: true, ..Default::default() };
    assert!((p.settle(&mut fake) - 0.002).abs() < 1e-12, "usage.cost from openai must be ignored");
    assert_eq!(fake.cost_source, "price_row");

    // OpenRouter's billed figure is used.
    prices::upsert(&db, price("openrouter", "m-or", 1.0, 2.0)).unwrap();
    let p = reserve_ask(&db, &run, &ask("openrouter", "m-or", 1000), cap(5.0)).unwrap();
    p.mark_sent();
    let mut billed = GenerationMetrics { input_tokens: 1000, output_tokens: 500, est_cost_usd: 0.0123, cost_source: "openrouter_billed".into(), usage_reported: true, ..Default::default() };
    assert_eq!(p.settle(&mut billed), 0.0123);
}

#[test]
fn missing_usage_keeps_the_whole_reservation() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-nousage", 0.0, 100.0)).unwrap(); // 1000 out = $0.10
    let run = Run::start("owner", limits(0.5, 8));
    let p = reserve_ask(&db, &run, &ask("openai", "m-nousage", 1000), cap(5.0)).unwrap();
    p.mark_sent();
    // The provider sent text but no token counts: approximate counts are
    // not used to shrink the charge.
    let mut m = GenerationMetrics { input_tokens: 1, output_tokens: 1, usage_reported: false, ..Default::default() };
    assert!((p.settle(&mut m) - 0.1).abs() < 1e-12);
    assert!((provider_spent(&db, "openai").unwrap() - 0.1).abs() < 1e-12, "full reservation stays counted");
    assert_eq!(m.cost_source, "reserved_upper_bound_usage_not_reported");
}

#[test]
fn reservation_prices_prompt_at_the_cache_write_rate_when_higher() {
    let mut row = price("claude", "x", 3.0, 15.0);
    row.cache_write_per_m = Some(3.75);
    // 1M prompt tokens at $3.75 (not $3), no output.
    assert!((estimate_usd(&row, 1_000_000, 0) - 3.75).abs() < 1e-9);
    row.cache_write_per_m = None;
    assert!((estimate_usd(&row, 1_000_000, 0) - 3.0).abs() < 1e-9);
}

fn gen_req(provider: &str, model: &str, text: &str) -> GenerationRequest {
    GenerationRequest {
        provider: provider.into(),
        model_id: model.into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
        explanation_level: "Standard".into(),
        messages: vec![crate::providers::ChatMessage { role: "user".into(), content: text.into() }],
        temperature: 0.0,
        max_tokens: 512,
        context_limit: 200_000,
    }
}

#[test]
fn prompt_bound_is_at_least_half_the_body_bytes_cjk_included() {
    let history = crate::providers::replay::ReplayHistory::default();
    for text in ["hello world ".repeat(500), "漢字かな交じり文".repeat(500), "🙂".repeat(500)] {
        let r = gen_req("openai", "m", &text);
        let bound = crate::providers::input_token_bound(&r, &history);
        assert!(bound * 2 >= text.len() as i64, "bound {} for {} bytes", bound, text.len());
        // CJK and emoji: at least one token per character.
        if !text.is_ascii() {
            assert!(bound >= text.chars().count() as i64, "{} chars, bound {}", text.chars().count(), bound);
        }
    }
}

#[test]
fn permit_refuses_a_body_larger_than_reserved() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-bound", 1.0, 1.0)).unwrap();
    let run = Run::start("owner", limits(0.5, 8));
    let small = Ask { est_input_tokens: 100, ..ask("openai", "m-bound", 10) };
    let p = reserve_ask(&db, &run, &small, cap(5.0)).unwrap();
    assert!(p.check_input_bound(100).is_ok());
    assert!(p.check_input_bound(101).is_err(), "replayed thinking or a grown prompt must not ride on a smaller reservation");
}

#[tokio::test]
async fn dispatch_refuses_a_prompt_bigger_than_its_reservation() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            h.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 65536];
            let _ = s.read(&mut buf).await;
            let body = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;
            let _ = s
                .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).as_bytes())
                .await;
        }
    });
    let model = "spendtest-bound-dispatch";
    crate::providers::set_test_base_url(model, Some(format!("http://{}/v1", addr)));
    let (_d, db) = db();
    prices::upsert(&db, price("openai", model, 1.0, 1.0)).unwrap();
    let run = Run::start("owner", limits(0.5, 8));
    let short = gen_req("openai", model, "hi");
    let p = reserve(&db, &run, &short).unwrap();
    // Same provider, model and output limit, but a far longer prompt.
    let long = gen_req("openai", model, &"x".repeat(20_000));
    let vault = crate::providers::SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
    vault.set_key("openai", "sk-test-not-real".into());
    let err = crate::providers::generate_completion(&long, &p, &vault, true, 0.0).await.unwrap_err();
    assert!(err.to_string().contains("larger than what was reserved"), "{err}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    // The matching request goes through.
    let p = reserve(&db, &run, &short).unwrap();
    assert!(crate::providers::generate_completion(&short, &p, &vault, true, 0.0).await.is_ok());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

// ---------- endpoint parsing (#101 review) ----------

#[test]
fn endpoint_host_matches_reqwest_and_refuses_ambiguous_forms() {
    use crate::auth::url_host;
    let endpoint_host = |u: &str| crate::providers::parse_endpoint(u).map(|p| p.host_str().unwrap_or_default().to_string());
    // The host reqwest would connect to, not what a split on '/' sees.
    assert_eq!(url_host("https://paid.example\\v1\\chat/completions#.local").as_deref(), Some("paid.example"));
    assert_eq!(url_host("http://evil.example?.local").as_deref(), Some("evil.example"));
    assert_eq!(url_host("http://evil.example#@127.0.0.1/").as_deref(), Some("evil.example"));
    assert_eq!(url_host("http://[::1]:8080/v1").as_deref(), Some("::1"));
    assert_eq!(url_host("http://127.1:8080/v1").as_deref(), Some("127.0.0.1"));
    for bad in [
        "https://paid.example\\v1\\chat/completions#.local",
        "http://evil.example?.local",
        "http://evil.example/v1#x.local",
        "http://user:pw@127.0.0.1/v1",
        "http://evil.example@127.0.0.1/v1",
        "ftp://127.0.0.1/",
        "http:// 127.0.0.1/",
        "not a url",
    ] {
        assert!(endpoint_host(bad).is_err(), "{} must be refused", bad);
    }
    assert_eq!(endpoint_host("http://127.0.0.1:11434/v1").unwrap(), "127.0.0.1");
    assert_eq!(endpoint_host("http://my-mac.local:1234/v1").unwrap(), "my-mac.local");
}

#[test]
fn ambiguous_endpoints_are_paid_and_not_local() {
    let tricky = "https://paid.example\\v1\\chat/completions#.local";
    assert!(is_paid("openai_compat", Some(tricky)), "counted as paid, so the cap applies");
    assert!(is_paid("openai_compat", Some("http://evil.example?.local")));
    assert!(crate::providers::validate_endpoint("openai_compat", tricky, false).is_err());
    assert!(crate::providers::validate_endpoint("ollama", "http://evil.example?.local", true).is_err());
    assert!(slots::local_only_target("ollama", Some("http://evil.example?.local")).is_err());
    assert!(slots::local_only_target("ollama", Some(tricky)).is_err());
    assert!(slots::local_only_target("ollama", Some("http://x@127.0.0.1:11434/v1")).is_err());
    // Plain local forms still work.
    assert!(!is_paid("openai_compat", Some("http://127.0.0.1:8000/v1")));
    assert!(slots::local_only_target("ollama", Some("http://127.0.0.1:11434/v1")).is_ok());
}

#[tokio::test]
async fn local_engine_redirects_are_not_followed() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // Target the redirect would send the prompt to.
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target.local_addr().unwrap();
    let target_hits = Arc::new(AtomicUsize::new(0));
    let th = target_hits.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = target.accept().await {
            th.fetch_add(1, Ordering::SeqCst);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await;
        }
    });
    // Local engine that answers with a redirect.
    let engine = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine_addr = engine.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = crate::providers::model_origin::tests::accept_chat(&engine).await {
            let mut buf = [0u8; 8192];
            let _ = s.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{}/v1/chat/completions\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                target_addr
            );
            let _ = s.write_all(resp.as_bytes()).await;
        }
    });
    let mut r = gen_req("ollama", "qwen3", "secret plan");
    r.endpoint = Some(format!("http://{}/v1", engine_addr));
    r.privacy_class = "local_only".into();
    let vault = crate::providers::SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
    let res = crate::providers::generate_completion(&r, &Permit::unmetered_for_test(&r), &vault, true, 0.0).await;
    assert!(res.is_err(), "a redirect is an error, not followed");
    assert_eq!(target_hits.load(Ordering::SeqCst), 0, "the prompt was forwarded by a redirect");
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

// ---------- permit: single use, bound to its endpoint (#101 review 2) ----------

/// Loopback engine: counts connections and answers every request with
/// `body` (an OpenAI chat-completions reply, or SSE when `sse`).
async fn counting_engine(sse: bool) -> (std::net::SocketAddr, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = crate::providers::model_origin::tests::accept_chat(&l).await {
            h.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 65536];
                let _ = s.read(&mut buf).await;
                let (ctype, body) = if sse {
                    ("text/event-stream", "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n".to_string())
                } else {
                    (
                        "application/json",
                        r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":1000,"completion_tokens":1000,"cost":9.99}}"#.to_string(),
                    )
                };
                let _ = s
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            ctype,
                            body.len(),
                            body
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    (addr, hits)
}

fn compat_vault() -> crate::providers::SecretVault {
    let v = crate::providers::SecretVault::with_backend(std::sync::Arc::new(
        crate::providers::keychain::MemoryFallbackKeychain::default(),
    ));
    v.set_key("openai_compat", "sk-test-not-real".into());
    v
}

#[tokio::test]
async fn a_permit_is_used_once_reuse_sends_nothing() {
    use std::sync::atomic::Ordering;
    let (addr, hits) = counting_engine(false).await;
    let (_d, db) = db();
    let run = Run::start("owner", limits(0.5, 8));
    let mut r = gen_req("openai_compat", "m-once", "hi");
    r.endpoint = Some(format!("http://{}/v1", addr));
    let vault = compat_vault();
    let p = reserve(&db, &run, &r).unwrap();
    assert!(crate::providers::generate_completion(&r, &p, &vault, true, 0.0).await.is_ok());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // Same permit again, sequentially and then twice at once: nothing is sent.
    let err = crate::providers::generate_completion(&r, &p, &vault, true, 0.0).await.unwrap_err();
    assert!(err.to_string().contains("already used"), "{err}");
    let (a, b) = tokio::join!(
        crate::providers::generate_completion(&r, &p, &vault, true, 0.0),
        crate::providers::generate_completion(&r, &p, &vault, true, 0.0)
    );
    assert!(a.is_err() && b.is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 1, "a reused permit reached the engine");

    // Two calls racing on one fresh permit: exactly one is sent.
    let p2 = reserve(&db, &run, &r).unwrap();
    let (a, b) = tokio::join!(
        crate::providers::generate_completion(&r, &p2, &vault, true, 0.0),
        crate::providers::generate_completion(&r, &p2, &vault, true, 0.0)
    );
    assert_eq!(a.is_ok() as u8 + b.is_ok() as u8, 1);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_permit_is_bound_to_its_endpoint() {
    use std::sync::atomic::Ordering;
    let (reserved, reserved_hits) = counting_engine(false).await;
    let (other, other_hits) = counting_engine(false).await;
    let (_d, db) = db();
    let run = Run::start("owner", limits(0.5, 8));
    let mut r = gen_req("openai_compat", "m-ep", "hi");
    r.endpoint = Some(format!("http://{}/v1", reserved));
    let p = reserve(&db, &run, &r).unwrap();
    let mut moved = r.clone();
    moved.endpoint = Some(format!("http://{}/v1", other));
    let err = crate::providers::generate_completion(&moved, &p, &compat_vault(), true, 0.0).await.unwrap_err();
    assert!(err.to_string().contains("different endpoint"), "{err}");
    assert_eq!(other_hits.load(Ordering::SeqCst), 0);
    assert_eq!(reserved_hits.load(Ordering::SeqCst), 0);
    // A different model or a bigger output limit is refused the same way.
    for bad in [
        GenerationRequest { model_id: "m-other".into(), ..r.clone() },
        GenerationRequest { max_tokens: 100_000, ..r.clone() },
    ] {
        let p = reserve(&db, &run, &r).unwrap();
        assert!(crate::providers::generate_completion(&bad, &p, &compat_vault(), true, 0.0).await.is_err());
    }
    assert_eq!(reserved_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_local_stream_path_claims_the_permit_too() {
    use std::sync::atomic::Ordering;
    let (addr, hits) = counting_engine(true).await;
    let (_d, db) = db();
    let run = Run::start("owner", limits(0.5, 8));
    let mut r = gen_req("ollama", "q-stream", "hi");
    r.endpoint = Some(format!("http://{}/v1", addr));
    r.privacy_class = "local_only".into();
    let p = reserve(&db, &run, &r).unwrap();
    assert!(matches!(
        crate::providers::start_local_stream(&r, &p).await,
        crate::providers::LocalStreamStart::Sent { .. }
    ));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // Reused by the stream path or by dispatch: refused, nothing sent.
    match crate::providers::start_local_stream(&r, &p).await {
        crate::providers::LocalStreamStart::Blocked(m) => assert!(m.contains("already used"), "{m}"),
        _ => panic!("a reused permit was not refused"),
    }
    assert!(crate::providers::generate_completion(&r, &p, &compat_vault(), true, 0.0).await.is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // Bound to the endpoint on this path as well.
    let (other, other_hits) = counting_engine(true).await;
    let p = reserve(&db, &run, &r).unwrap();
    let mut moved = r.clone();
    moved.endpoint = Some(format!("http://{}/v1", other));
    assert!(matches!(
        crate::providers::start_local_stream(&moved, &p).await,
        crate::providers::LocalStreamStart::Blocked(_)
    ));
    assert_eq!(other_hits.load(Ordering::SeqCst), 0);
}

/// `Permit` must not be `Clone` or `Copy` (a copy would be a second claim).
/// Inherent consts win over the trait default only when the bound holds.
#[test]
fn permit_is_not_clone_or_copy() {
    trait No {
        const CLONE: bool = false;
        const COPY: bool = false;
    }
    struct Probe<T>(std::marker::PhantomData<T>);
    impl<T> No for Probe<T> {}
    #[allow(dead_code)]
    impl<T: Clone> Probe<T> {
        const CLONE: bool = true;
    }
    struct CopyProbe<T>(std::marker::PhantomData<T>);
    impl<T> No for CopyProbe<T> {}
    #[allow(dead_code)]
    impl<T: Copy> CopyProbe<T> {
        const COPY: bool = true;
    }
    // The probe itself works:
    assert!(<Probe<String>>::CLONE);
    assert!(<CopyProbe<u8>>::COPY);
    assert!(!<Probe<Permit>>::CLONE, "Permit is Clone");
    assert!(!<CopyProbe<Permit>>::COPY, "Permit is Copy");
}

// ---------- free / paid by destination host (#101 review 2) ----------

#[test]
fn paid_is_decided_by_the_destination_host_not_the_label() {
    use crate::providers::{destination, Destination};
    // A "local" label pointing at the internet is paid.
    for ep in [
        "https://ollama.example.com/v1",
        "http://8.8.8.8:11434/v1",
        "http://[64:ff9b::808:808]:11434/v1",
        "http://evil.example?.local",
        "http://@127.0.0.1:11434/v1",
        "http://gpu-box:11434/v1",
    ] {
        assert!(is_paid("ollama", Some(ep)), "ollama at {} must be paid", ep);
        assert_eq!(destination("ollama", Some(ep)).residency(), "Third-party API", "{}", ep);
    }
    // openai_compat on this computer or the LAN is free.
    assert!(!is_paid("openai_compat", Some("http://127.0.0.1:8000/v1")));
    assert!(!is_paid("openai_compat", Some("http://localhost.:8000/v1")));
    assert!(!is_paid("openai_compat", Some("http://box.localhost:8000/v1")));
    assert!(!is_paid("openai_compat", Some("http://[::ffff:127.0.0.1]:8000/v1")));
    assert!(!is_paid("openai_compat", Some("http://192.168.1.10:8000/v1")));
    assert_eq!(destination("openai_compat", Some("http://127.0.0.1:8000/v1")), Destination::ThisComputer);
    assert_eq!(destination("openai_compat", Some("http://192.168.1.10:8000/v1")).residency(), "Self-hosted");
    assert_eq!(destination("ollama", None), Destination::ThisComputer);
    assert_eq!(destination("local_builtin", Some("https://example.com")), Destination::InProcess);
    // Metadata, unusable and translated addresses are never "free".
    for ep in [
        "http://[::ffff:169.254.169.254]/v1",
        "http://metadata.google.internal./v1",
        "http://[fd00:ec2::254]/v1",
        "http://[FD00:0EC2:0:0:0:0:0:254]/v1",
        "http://[fd20:ce::254]/v1",
        "http://0.0.0.0:8000/v1",
        "http://[64:ff9b::a9fe:a9fe]/v1",
    ] {
        assert!(is_paid("openai_compat", Some(ep)), "{}", ep);
        assert!(is_paid("ollama", Some(ep)), "{}", ep);
    }
    // Paid with no price row: refused before anything is sent.
    let (_d, db) = db();
    let run = Run::start("owner", limits(0.5, 8));
    let mut r = gen_req("ollama", "q", "hi");
    r.endpoint = Some("https://ollama.example.com/v1".into());
    assert!(reserve(&db, &run, &r).is_err(), "a local label on a public host was not refused");
}

/// The reply, its ledger row and the UI all show a free destination as $0
/// and its real residency, even when the server reports a cost.
#[tokio::test]
async fn free_destination_is_labelled_zero_and_local() {
    let (addr, _) = counting_engine(false).await;
    let (_d, db) = db();
    let run = Run::start("owner", limits(0.5, 8));
    let mut r = gen_req("openai_compat", "m-free", "hi");
    r.endpoint = Some(format!("http://{}/v1", addr));
    let p = reserve(&db, &run, &r).unwrap();
    assert!(!p.is_paid());
    let mut resp = crate::providers::generate_completion(&r, &p, &compat_vault(), true, 0.0).await.unwrap();
    assert_eq!(resp.metrics.residency, "Local");
    assert_eq!(resp.metrics.est_cost_usd, 0.0);
    assert_eq!(resp.metrics.cost_source, "free_destination");
    assert_eq!(p.settle(&mut resp.metrics), 0.0);
    let (paid, actual): (i64, f64) = db
        .with_conn(|c| Ok(c.query_row("SELECT paid, actual_usd FROM spend_ledger WHERE run_id = ?1", params![run.id()], |r| Ok((r.get(0)?, r.get(1)?)))?))
        .unwrap();
    assert_eq!((paid, actual), (0, 0.0));
}

/// Plain hostnames (`ollama`, `host.docker.internal`, MagicDNS names) are
/// not recognised as local, so a local-engine label pointing at one is paid.
/// The refusal says so in plain words and shows the host only.
#[test]
fn local_label_on_an_unrecognised_host_is_explained() {
    let (_d, db) = db();
    let run = Run::start("owner", limits(0.5, 8));
    for (ep, host) in [
        ("http://ollama:11434/v1", Some("ollama")),
        ("http://host.docker.internal:11434/v1", Some("host.docker.internal")),
        ("http://gpu-box.tail1234.ts.net:11434/private-path-xyz/v1", Some("gpu-box.tail1234.ts.net")),
        ("http://user:s3cretpw@gpu-box:11434/v1", None),
    ] {
        let mut r = gen_req("ollama", "q-plain", "hi");
        r.endpoint = Some(ep.into());
        let e = reserve(&db, &run, &r).unwrap_err();
        assert_eq!(e.code(), "no_price", "{}", ep);
        let msg = e.to_string();
        assert!(msg.contains("not recognised as this computer or your local network"), "{msg}");
        assert!(msg.contains("counts as a paid service"), "{msg}");
        match host {
            Some(h) => assert!(msg.contains(&format!("'{}'", h)), "{msg}"),
            None => assert!(msg.contains("(not shown)"), "{msg}"),
        }
        for secret in ["s3cretpw", "user:", "private-path-xyz", "/v1", "11434"] {
            assert!(!msg.contains(secret), "{} leaked into: {}", secret, msg);
        }
    }
    // A paid provider without a price keeps the ordinary message.
    let e = reserve(&db, &run, &gen_req("openai", "no-such-model", "hi")).unwrap_err();
    assert_eq!(e.code(), "no_price");
    assert!(!e.to_string().contains("not recognised"), "{}", e);
}

/// A paid call through `reserve`, settled on `metrics`.
fn settled(db: &Database, provider: &str, model: &str, endpoint: Option<&str>, mut metrics: GenerationMetrics) {
    let run = Run::start("owner", limits(5.0, 8));
    let ask = Ask { endpoint, ..ask(provider, model, 1000) };
    let permit = reserve_ask(db, &run, &ask, cap(5.0)).unwrap();
    permit.mark_sent();
    permit.settle(&mut metrics);
}

fn listed(db: &Database) -> Vec<String> {
    let rows = budget_rows(db);
    rows["budgets"].as_array().unwrap().iter().map(|r| r["provider"].as_str().unwrap().to_string()).collect()
}

fn pattern_of(db: &Database, provider: &str, model: &str) -> Option<String> {
    let day = Utc.with_ymd_and_hms(2026, 12, 23, 0, 0, 0).unwrap();
    db.with_conn(|c| prices::lookup(c, provider, model, day)).unwrap().ok().map(|r| r.model_pattern)
}

#[test]
fn a_local_engine_name_that_was_billed_is_on_the_budgets_page() {
    let (_d, db) = db();
    assert_eq!(listed(&db), PAID_PROVIDERS);
    let far = Some("http://engine.example.com/v1");
    prices::upsert(&db, price("vllm", "m-far", 1.0, 1.0)).unwrap();
    prices::upsert(&db, price("ollama", "m-far", 1.0, 1.0)).unwrap();
    for provider in ["vllm", "ollama"] {
        settled(&db, provider, "m-far", far, GenerationMetrics { input_tokens: 10, output_tokens: 10, usage_reported: true, ..Default::default() });
    }
    // The fixed twelve first, in their order.
    let now = listed(&db);
    assert_eq!(now[..PAID_PROVIDERS.len()], *PAID_PROVIDERS);
    assert_eq!(now[PAID_PROVIDERS.len()..], ["ollama", "vllm"]);
    let row = budget_rows(&db)["budgets"][PAID_PROVIDERS.len()].clone();
    assert_eq!((row["spent_usd"].as_f64(), row["cap_usd"].as_f64()), (Some(0.00002), Some(5.0)), "{row}");
}

#[test]
fn a_local_engine_name_whose_cap_the_owner_set_is_on_the_budgets_page() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-listed", 1.0, 1.0)).unwrap();
    settled(&db, "openai", "m-listed", None, GenerationMetrics { input_tokens: 1, usage_reported: true, ..Default::default() });
    let set = ["HARNESS_BUDGET_CAP_VLLM", "HARNESS_BUDGET_CAP_OPENAI", "HARNESS_BUDGET_CAP_TYPO", "harness_budget_cap_ollama", "PATH"];
    let now = listed_providers(&db, set.into_iter().map(Into::into));
    // Once each: the fixed twelve, then the engine.
    assert_eq!(now[..PAID_PROVIDERS.len()], *PAID_PROVIDERS);
    // Windows reads the lower-case name too.
    let engines: &[&str] = if cfg!(windows) { &["ollama", "vllm"] } else { &["vllm"] };
    assert_eq!(now[PAID_PROVIDERS.len()..], *engines);
}

#[test]
fn an_engine_on_this_computer_is_not_on_the_budgets_page() {
    let (_d, db) = db();
    let run = Run::start("owner", limits(5.0, 8));
    let _free = reserve_ask(&db, &run, &ask("ollama", "m", 10), cap(5.0)).unwrap();
    assert_eq!(listed(&db), PAID_PROVIDERS);
}

#[test]
fn a_dated_name_is_not_priced_by_a_longer_row() {
    let (_d, db) = db();
    for (model, row) in [
        ("claude-fable-5-20260101", "claude-fable-5"),
        ("claude-fable-5-2026-01-01", "claude-fable-5"),
        ("claude-mythos-5-20260101", "claude-mythos-5"),
        ("claude-fable-5-2-20260101", "claude-fable-5-2"),
        ("claude-fable-5-2@20260101", "claude-fable-5-2"),
        ("claude-fable-5-1:0", "claude-fable-5-1"),
    ] {
        assert_eq!(pattern_of(&db, "claude", model).as_deref(), Some(row), "{model}");
    }
    // Reserved and settled on the same row.
    let run = Run::start("owner", limits(5.0, 8));
    let p = reserve_ask(&db, &run, &ask("claude", "claude-fable-5-20260101", 1_000), cap(5.0)).unwrap();
    assert!((p.reserved_usd() - 0.05).abs() < 1e-12, "{}", p.reserved_usd());
    p.mark_sent();
    let mut m = GenerationMetrics { output_tokens: 1_000, usage_reported: true, model_answered: Some("claude-fable-5-20260101".into()), ..Default::default() };
    assert!((p.settle(&mut m) - 0.05).abs() < 1e-12);
}

#[test]
fn a_prefix_row_covers_its_name_and_what_follows_a_separator() {
    let (_d, db) = db();
    for pattern in ["acme-4", "openai/", "team-"] {
        let row = prices::PriceRow { match_kind: "prefix".into(), ..price("openai_compat", pattern, 1.0, 1.0) };
        prices::upsert(&db, row).unwrap();
    }
    for model in ["acme-4", "acme-4-mini", "acme-4@1", "acme-4:free", "openai/acme", "team-large"] {
        assert!(pattern_of(&db, "openai_compat", model).is_some(), "{model}");
    }
    for model in ["acme-40", "acme-4o", "acme-4/x", "acme-4.1", "acme-4.20260101", "openai", "teams"] {
        let run = Run::start("owner", limits(5.0, 8));
        let refused = reserve_ask(&db, &run, &ask("openai_compat", model, 10), cap(5.0)).unwrap_err();
        assert_eq!(refused.code(), "no_price", "{model}");
    }
}

#[test]
fn every_built_in_row_and_offered_model_finds_the_row_it_did() {
    let (_d, db) = db();
    for row in prices::seed_rows() {
        let name = &row.model_pattern;
        assert_eq!(pattern_of(&db, &row.provider, name).as_ref(), Some(name), "{name}");
        if row.match_kind == "prefix" {
            for dated in [format!("{name}-20260101"), format!("{name}-2026-01-01"), format!("{name}-latest")] {
                assert_eq!(pattern_of(&db, &row.provider, &dated).as_ref(), Some(name), "{dated}");
            }
        }
    }
    // The model names the screens and the gateway offer.
    for (provider, model, row) in [
        ("claude", "claude-sonnet-5-5", Some("claude-sonnet-5-5")),
        ("claude", "claude-sonnet-4-20250514", Some("claude-sonnet-4")),
        ("claude", "claude-3-5-haiku-latest", None),
        ("gemini", "gemini-3.5-flash-lite", Some("gemini-3-5-flash-lite")),
        ("gemini", "gemini-3.6-flash", Some("gemini-3-6-flash")),
        ("gemini", "gemini-2.5-pro", None),
        ("openai", "gpt-4.1", Some("gpt-4-1")),
        ("openai", "gpt-4.1-mini", Some("gpt-4-1-mini")),
        ("openrouter", "openai/gpt-4.1", Some("openai/gpt-4-1")),
        ("openrouter", "openai/gpt-4.1-mini", Some("openai/gpt-4-1-mini")),
        ("openrouter", "anthropic/claude-sonnet-5", Some("anthropic/claude-sonnet-5")),
        ("openrouter", "deepseek/deepseek-v4.1-flash-1214", Some("deepseek/deepseek-v4-1-flash-1214")),
        ("openrouter", "qwen/qwen3.8-max-prime", Some("qwen/qwen3-8-max-prime")),
        ("openrouter", "minimax/minimax-m3", Some("minimax/minimax-m3")),
        ("openrouter", "xiaomi/mimo-7b-rl", Some("xiaomi/mimo-7b-rl")),
        ("bedrock", "anthropic.claude-sonnet-5-v1:0", Some("anthropic-claude-sonnet-5-v1:0")),
        ("minimax", "minimax-m3", Some("minimax-m3")),
        ("databricks", "databricks-llama-3-3-70b-instruct", Some("databricks-llama-3-3-70b-instruct")),
        ("opencode", "deepseek-v4.1-flash-free", Some("deepseek-v4-1-flash-free")),
    ] {
        assert_eq!(pattern_of(&db, provider, model).as_deref(), row, "{provider} {model}");
    }
}

fn billed_column(db: &Database) -> Vec<Option<i64>> {
    db.with_conn(|c| {
        let mut s = c.prepare("SELECT billed_by_provider FROM spend_ledger ORDER BY rowid")?;
        let rows = s.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })
    .unwrap()
}

#[test]
fn the_ledger_says_whether_the_amount_is_the_providers_own_bill() {
    let (_d, db) = db();
    prices::upsert(&db, price("openrouter", "m-bill", 1.0, 1.0)).unwrap();
    let base = || GenerationMetrics { input_tokens: 10, output_tokens: 10, usage_reported: true, ..Default::default() };
    let bill = || GenerationMetrics { est_cost_usd: 0.01, cost_source: "openrouter_billed".into(), ..base() };
    settled(&db, "openrouter", "m-bill", None, bill());
    settled(&db, "openrouter", "m-bill", None, base());
    // No usage: the reservation stays and nothing is known about a bill.
    settled(&db, "openrouter", "m-bill", None, GenerationMetrics { usage_reported: false, ..bill() });
    // A call that costs nothing has no bill and no price row.
    settled(&db, "ollama", "q", None, base());
    assert_eq!(billed_column(&db), [Some(1), Some(0), None, None]);
}

#[test]
fn rows_from_before_the_column_stay_unknown() {
    let (_d, db) = db();
    db.with_conn(|c| {
        c.execute_batch(
            "ALTER TABLE spend_ledger DROP COLUMN billed_by_provider;
             INSERT INTO spend_ledger (id, run_id, principal, provider, model_id, paid, reserved_usd, actual_usd, status, created_at)
             VALUES ('old', 'r', 'owner', 'openai', 'm', 1, 0.5, 0.5, 'settled', '2026-12-01T00:00:00Z')",
        )?;
        migrate(c)?;
        migrate(c)?;
        Ok(())
    })
    .unwrap();
    assert_eq!(billed_column(&db), [None]);
    assert_eq!(provider_spent(&db, "openai").unwrap(), 0.5);
}

#[test]
fn a_name_is_a_rows_model_only_with_a_date_or_version_after_it() {
    let pattern = "acme-4";
    for name in ["acme-4", "acme-4-latest", "acme-4-20260101", "acme-4-2026-01-01", "acme-4@20260101", "acme-4-001", "acme-4-v1:0", "acme-4-v2"] {
        assert!(names_model(name, pattern), "{name}");
    }
    for name in ["acme-40", "acme-4-5", "acme-4-mini", "acme-4:latest", "acme-4/x", "acme", "acme-4-"] {
        assert!(!names_model(name, pattern), "{name}");
    }
    // Another version written with a dot.
    for name in ["acme-4.20260101", "acme-4.001"] {
        assert!(!names_model(name, pattern), "{name}");
    }
}

#[test]
fn a_call_settles_on_the_price_it_was_reserved_at() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-held", 0.0, 100.0)).unwrap();
    let run = Run::start("owner", limits(5.0, 8));
    let p = reserve_ask(&db, &run, &ask("openai", "m-held", 1_000), cap(5.0)).unwrap();
    p.mark_sent();
    prices::upsert(&db, price("openai", "m-held", 0.0, 1.0)).unwrap();
    let mut m = GenerationMetrics { output_tokens: 1_000, usage_reported: true, model_answered: Some("m-held".into()), ..Default::default() };
    assert!((p.settle(&mut m) - 0.1).abs() < 1e-12);
}

fn prefix_rows(db: &Database, rows: &[(&str, f64)]) {
    for (pattern, output) in rows {
        let row = prices::PriceRow { match_kind: "prefix".into(), ..price("openai_compat", pattern, 0.0, *output) };
        prices::upsert(db, row).unwrap();
    }
}

#[test]
fn another_versions_name_is_not_priced_by_a_shorter_row() {
    let (_d, db) = db();
    prefix_rows(&db, &[("acme", 1.0), ("acme-2", 100.0), ("llama", 1.0), ("llama-3", 2.0), ("llama-3.2", 3.0)]);
    for (model, row) in [
        ("acme", Some("acme")),
        ("acme-mini", Some("acme")),
        ("acme-20260101", Some("acme")),
        ("acme-2", Some("acme-2")),
        ("acme-2-mini", Some("acme-2")),
        ("acme-2.1", None),
        ("acme-20", None),
        ("llama-guard", Some("llama")),
        ("llama-3", Some("llama-3")),
        ("llama-3:8b", Some("llama-3")),
        ("llama-3.2", Some("llama-3-2")),
        ("llama-3.2:1b", Some("llama-3-2")),
        ("llama-3.1", None),
        ("llama-3.25", None),
        ("llama-31", None),
    ] {
        assert_eq!(pattern_of(&db, "openai_compat", model).as_deref(), row, "{model}");
    }
    let run = Run::start("owner", limits(5.0, 8));
    let refused = reserve_ask(&db, &run, &ask("openai_compat", "acme-2.1", 10), cap(5.0)).unwrap_err();
    let text = refused.to_string();
    assert_eq!(refused.code(), "no_price");
    for part in ["acme-2.1", "PUT /api/spend/prices", "ends in \"-\"", "needs its own row"] {
        assert!(text.contains(part), "{text}");
    }
    let far = Some("http://engine.example.com/v1");
    let ask = Ask { endpoint: far, ..ask("ollama", "acme-2.1", 10) };
    let text = reserve_ask(&db, &run, &ask, cap(5.0)).unwrap_err().to_string();
    assert!(text.contains("local engine") && text.contains("PUT /api/spend/prices"), "{text}");
}

#[test]
fn an_answer_from_another_version_stays_unconfirmed() {
    let (_d, db) = db();
    prefix_rows(&db, &[("acme-4", 10_000.0), ("acme-5", 10_000.0), ("acme-5.1", 1.0)]);
    let settle = |asked: &str, answered: &str| {
        let run = Run::start("owner", limits(50.0, 8));
        let p = reserve_ask(&db, &run, &ask("openai_compat", asked, 1_000), cap(50.0)).unwrap();
        p.mark_sent();
        let mut m = GenerationMetrics { output_tokens: 1, usage_reported: true, model_answered: Some(answered.into()), ..Default::default() };
        p.settle(&mut m);
        let row: (String, f64) = db
            .with_conn(|c| Ok(c.query_row("SELECT status, reserved_usd FROM spend_ledger ORDER BY rowid DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))?))
            .unwrap();
        (row.0, row.1, m.cost_source)
    };
    for answered in ["acme-4.1", "acme-40"] {
        assert_eq!(settle("acme-4", answered), ("unconfirmed".into(), 10.0, "price_row_other_model_unconfirmed".into()), "{answered}");
    }
    // A date, or a version with a row of its own, is known.
    assert_eq!(settle("acme-4", "acme-4-20260101").0, "settled");
    assert_eq!(settle("acme-5", "acme-5.1"), ("settled".into(), 10.0, "price_row_answering_model".into()));
    // A name no row fits keeps the reserved amount, unconfirmed.
    assert_eq!(settle("acme-4", "other-model"), ("unconfirmed".into(), 10.0, "price_row_other_model_unconfirmed".into()));
}

#[test]
fn an_answering_models_price_is_not_the_providers_bill() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-asked", 1.0, 1.0)).unwrap();
    prices::upsert(&db, price("openai", "m-answered", 2.0, 2.0)).unwrap();
    let m = GenerationMetrics { input_tokens: 10, output_tokens: 10, usage_reported: true, model_answered: Some("m-answered".into()), ..Default::default() };
    settled(&db, "openai", "m-asked", None, m);
    assert_eq!(billed_column(&db), [Some(0)]);
}

#[test]
fn several_starts_at_once_add_the_ledger_column() {
    for round in 0..10 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spend.db");
        let db = Database::open(&path).unwrap();
        db.with_conn(|c| Ok(c.execute_batch("ALTER TABLE spend_ledger DROP COLUMN billed_by_provider")?)).unwrap();
        drop(db);
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            let opens: Vec<_> = (0..4)
                .map(|_| {
                    s.spawn(|| {
                        let c = Connection::open(&path).unwrap();
                        start.wait();
                        migrate(&c).map_err(|e| e.to_string())
                    })
                })
                .collect();
            for open in opens {
                assert_eq!(open.join().unwrap(), Ok(()), "round {round}");
            }
        });
    }
}

#[test]
fn only_a_real_date_keeps_a_shorter_row_under_a_longer_one() {
    let (_d, db) = db();
    prefix_rows(&db, &[
        ("cheap", 1.0), ("x", 1.0), ("x-v2", 100.0), ("x-5", 1.0), ("x-5-2", 100.0),
        ("mistral-large", 1.0), ("mistral-large-2", 100.0), ("x-2", 1.0), ("x-2-1", 100.0),
    ]);
    for (model, row) in [
        ("x-5-20260101", "x-5"),
        ("x-5-2026-01-01", "x-5"),
        ("x-5@20260101", "x-5"),
        ("x-5-latest", "x-5"),
    ] {
        assert_eq!(pattern_of(&db, "openai_compat", model).as_deref(), Some(row), "{model}");
    }
    for (model, longer) in [
        ("x-5-200", "x-5-2"),
        ("x-5-2000", "x-5-2"),
        ("x-5-2411", "x-5-2"),
        ("x-5-200.100", "x-5-2"),
        ("x-5-20261301", "x-5-2"),
        ("x-5-20260230", "x-5-2"),
        ("x-5.20260101", "x-5-2"),
        ("x-v20", "x-v2"),
        ("mistral-large-2411", "mistral-large-2"),
        ("x-2-1106", "x-2-1"),
    ] {
        let run = Run::start("owner", limits(50.0, 8));
        let refused = reserve_ask(&db, &run, &ask("openai_compat", model, 10), cap(50.0)).unwrap_err();
        assert_eq!(refused.code(), "no_price", "{model}");
        // Answered by it: unconfirmed, at the longer row, the dearer one.
        assert_eq!(settle_answered(&db, "cheap", model), ("unconfirmed".into(), 0.1), "{model} {longer}");
    }
}

/// One call reserved for `asked`, answered by `answered` with 1000 output
/// tokens: the ledger row's status and cost.
fn settle_answered(db: &Database, asked: &str, answered: &str) -> (String, f64) {
    let run = Run::start("owner", limits(50.0, 8));
    let p = reserve_ask(db, &run, &ask("openai_compat", asked, 1_000), cap(50.0)).unwrap();
    p.mark_sent();
    let mut m = GenerationMetrics { output_tokens: 1_000, usage_reported: true, model_answered: Some(answered.into()), ..Default::default() };
    p.settle(&mut m);
    db.with_conn(|c| Ok(c.query_row("SELECT status, actual_usd FROM spend_ledger ORDER BY rowid DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))?))
        .unwrap()
}

#[test]
fn an_answer_with_no_price_of_its_own_is_counted_at_the_dearer_row() {
    let (_d, db) = db();
    prefix_rows(&db, &[("acme", 1.0), ("acme-2", 100.0), ("acme-3", 1.0), ("big", 1000.0), ("acme-4", 5.0)]);
    for asked in ["acme", "acme-mini", "acme-3"] {
        for answered in ["acme-2.1", "acme-20"] {
            assert_eq!(settle_answered(&db, asked, answered), ("unconfirmed".into(), 0.1), "{asked} {answered}");
        }
    }
    assert_eq!(settle_answered(&db, "big", "acme-2.1"), ("unconfirmed".into(), 1.0));
    // A name no row begins keeps the reserved amount, unconfirmed.
    assert_eq!(settle_answered(&db, "acme", "other"), ("unconfirmed".into(), 0.001));
    // The asked model with its date written after a dot.
    assert_eq!(settle_answered(&db, "acme-4", "acme-4.20260101"), ("settled".into(), 0.005));
    // Another version of an exact row.
    prices::upsert(&db, price("openai_compat", "solo-4", 0.0, 5.0)).unwrap();
    assert_eq!(settle_answered(&db, "solo-4", "solo-4.1"), ("unconfirmed".into(), 0.005));
}

#[test]
fn a_longer_exact_row_also_stops_the_shorter_row() {
    let (_d, db) = db();
    prefix_rows(&db, &[("x", 1.0)]);
    prices::upsert(&db, price("openai_compat", "x-2", 0.0, 100.0)).unwrap();
    for (model, row) in [("x-2", Some("x-2")), ("x-3", Some("x")), ("x-2.1", None), ("x-2-mini", None), ("x-2-20260101", None)] {
        assert_eq!(pattern_of(&db, "openai_compat", model).as_deref(), row, "{model}");
    }
}

#[test]
fn an_exact_row_that_begins_an_answering_name_counts() {
    let (_d, db) = db();
    prefix_rows(&db, &[("cheap", 1.0)]);
    for (model, per_m) in [("big-4", 100.0), ("m-4", 1.0), ("acme", 1.0), ("acme-2", 100.0)] {
        prices::upsert(&db, price("openai_compat", model, 0.0, per_m)).unwrap();
    }
    for answered in ["big-4.1", "big-4-20260101"] {
        assert_eq!(settle_answered(&db, "cheap", answered), ("unconfirmed".into(), 0.1), "{answered}");
    }
    // A date or a number after the reserved row's own name is that model.
    for answered in ["m-4-001", "m-4-20260101", "m-4-latest"] {
        assert_eq!(settle_answered(&db, "m-4", answered), ("settled".into(), 0.001), "{answered}");
    }
    for answered in ["m-4-mini", "m-4.001"] {
        assert_eq!(settle_answered(&db, "m-4", answered), ("unconfirmed".into(), 0.001), "{answered}");
    }
    // Not when a longer row begins it.
    assert_eq!(settle_answered(&db, "acme", "acme-200"), ("unconfirmed".into(), 0.1));
}

#[test]
fn a_refusal_names_the_row_that_is_in_the_way() {
    let (_d, db) = db();
    prefix_rows(&db, &[("openai/", 1.0)]);
    prices::upsert(&db, price("openai_compat", "openai/gpt-4o", 0.0, 2.0)).unwrap();
    let refusal = |model: &str, endpoint: Option<&str>, provider: &str| {
        let run = Run::start("owner", limits(5.0, 8));
        let ask = Ask { endpoint, ..ask(provider, model, 10) };
        reserve_ask(&db, &run, &ask, cap(5.0)).unwrap_err().to_string()
    };
    let text = refusal("openai/gpt-4o:free", None, "openai_compat");
    assert!(text.contains("begins with the price row 'openai/gpt-4o'") && text.contains("the shorter row 'openai/'"), "{text}");
    let row = prices::PriceRow { match_kind: "prefix".into(), ..price("ollama", "openai/", 1.0, 1.0) };
    prices::upsert(&db, row).unwrap();
    prices::upsert(&db, price("ollama", "openai/gpt-4o", 1.0, 1.0)).unwrap();
    let text = refusal("openai/gpt-4o:free", Some("http://engine.example.com/v1"), "ollama");
    assert!(text.contains("local engine") && text.contains("the price row 'openai/gpt-4o'"), "{text}");
    let text = refusal("unknown", None, "openai_compat");
    assert!(!text.contains("begins with"), "{text}");
}

/// The last ledger row: status, what is held, the cost on record, paid.
fn last_row(db: &Database) -> (String, f64, Option<f64>, bool) {
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT status, reserved_usd, actual_usd, paid FROM spend_ledger ORDER BY rowid DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?)
    })
    .unwrap()
}

/// Metrics of a reply with `output` tokens from a model that calls itself
/// `answered`.
fn answered(answered: &str, output: i64) -> GenerationMetrics {
    GenerationMetrics { output_tokens: output, usage_reported: true, model_answered: Some(answered.into()), ..Default::default() }
}

fn sent(db: &Database, provider: &str, model: &str, endpoint: Option<&str>) -> Permit {
    let run = Run::start("owner", limits(5.0, 8));
    let ask = Ask { endpoint, ..ask(provider, model, 1_000) };
    let permit = reserve_ask(db, &run, &ask, cap(5.0)).unwrap();
    permit.mark_sent();
    permit
}

fn openai_budget(db: &Database) -> serde_json::Value {
    budget_rows(db)["budgets"].as_array().unwrap().iter().find(|r| r["provider"] == "openai").unwrap().clone()
}

#[test]
fn an_answer_no_row_fits_is_never_a_confirmed_cost() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-free", 0.0, 0.0)).unwrap();
    prices::upsert(&db, price("openai", "m-paid", 0.0, 100.0)).unwrap();
    const UNCONFIRMED: &str = "price_row_other_model_unconfirmed";

    // A free row reserved: nothing is held, and the price is not known.
    let mut m = answered("another", 10);
    assert_eq!(sent(&db, "openai", "m-free", None).settle(&mut m), 0.0);
    assert_eq!(m.cost_source, UNCONFIRMED);
    assert_eq!(last_row(&db), ("unconfirmed".into(), 0.0, Some(0.0), true));
    let row = openai_budget(&db);
    assert_eq!(row["price_uncertain_calls"], 1, "{row}");
    assert!(row["note"].as_str().unwrap().contains("No certain price for 1 call answered by another model"), "{row}");

    // Fewer tokens than reserved for: the whole amount stays held.
    let mut m = answered("another", 10);
    assert!((sent(&db, "openai", "m-paid", None).settle(&mut m) - 0.1).abs() < 1e-12);
    assert!((m.est_cost_usd - 0.1).abs() < 1e-12, "{}", m.est_cost_usd);
    assert_eq!(m.cost_source, UNCONFIRMED);
    let row = last_row(&db);
    assert_eq!(row.0, "unconfirmed");
    assert!((row.1 - 0.1).abs() < 1e-12 && (row.2.unwrap() - 0.1).abs() < 1e-12, "{row:?}");
    assert!((provider_spent(&db, "openai").unwrap() - 0.1).abs() < 1e-12);
    assert_eq!(openai_budget(&db)["price_uncertain_calls"], 2);

    // A declined call says the same.
    let mut m = answered("another", 10);
    sent(&db, "openai", "m-free", None).settle_declined(&mut m);
    assert_eq!(m.cost_source, UNCONFIRMED);
    assert_eq!(last_row(&db).0, "unconfirmed");

    // No name reported: the reserved row's model.
    let mut m = answered("", 10);
    sent(&db, "openai", "m-paid", None).settle(&mut m);
    assert_eq!((m.cost_source.as_str(), last_row(&db).0.as_str()), ("price_row", "settled"));

    // A free destination stays free.
    let mut m = answered("another", 10);
    assert_eq!(sent(&db, "ollama", "q", None).settle(&mut m), 0.0);
    assert_eq!(last_row(&db), ("settled".into(), 0.0, Some(0.0), false));
}

fn ledger_count(db: &Database) -> i64 {
    db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM spend_ledger", [], |r| r.get(0))?)).unwrap()
}

#[test]
fn unreadable_prices_are_not_a_missing_row() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-held", 0.0, 100.0)).unwrap();
    let held = sent(&db, "openai", "m-held", None);
    db.with_conn(|c| Ok(c.execute_batch("DROP TABLE model_prices")?)).unwrap();

    let run = Run::start("owner", limits(5.0, 8));
    let refused = reserve_ask(&db, &run, &ask("openai", "m-held", 10), cap(5.0)).unwrap_err();
    assert_eq!((refused.code(), refused.status()), ("prices_unreadable", StatusCode::SERVICE_UNAVAILABLE));
    assert!(refused.to_string().contains("prices couldn't be read"), "{refused}");
    assert_eq!(ledger_count(&db), 1, "nothing is recorded for a refused call");

    // Settled while the rows cannot be read: held and unconfirmed, also for a
    // dated name that the reserved row would price.
    let mut m = answered("m-held-20260101", 10);
    assert!((held.settle(&mut m) - 0.1).abs() < 1e-12);
    assert_eq!(m.cost_source, "price_row_other_model_unconfirmed");
    let row = last_row(&db);
    assert_eq!(row.0, "unconfirmed");
    assert!((row.1 - 0.1).abs() < 1e-12, "{row:?}");
}

#[test]
fn a_refusal_says_what_helps() {
    let (_d, db) = db();
    let refused = |db: &Database, model: &str| {
        let run = Run::start("owner", limits(5.0, 8));
        reserve_ask(db, &run, &ask("openai", model, 10), cap(5.0)).map(|_| ()).map_err(|e| e.to_string())
    };

    // No row: one for this exact name, and that does it.
    let text = refused(&db, "new-model").unwrap_err();
    for part in ["openai / new-model", "PUT /api/spend/prices", "match_kind \"exact\""] {
        assert!(text.contains(part), "{text}");
    }
    prices::upsert(&db, price("openai", "new-model", 1.0, 1.0)).unwrap();
    assert_eq!(refused(&db, "new-model"), Ok(()));

    // A long name from the request is cut where it shows.
    let long = "\u{e9}".repeat(150);
    let text = refused(&db, &long).unwrap_err();
    assert!(text.contains(&format!("openai / {}\u{2026},", "\u{e9}".repeat(100))), "{text}");
    assert!(!text.contains(&"\u{e9}".repeat(101)), "{text}");

    // Expired: the row to send again is named, and sending it does it.
    let old = prices::PriceRow { match_kind: "prefix".into(), expires_on: "2026-02-01".into(), ..price("openai", "old-4", 1.0, 1.0) };
    prices::upsert(&db, old.clone()).unwrap();
    let text = refused(&db, "old-4-20260101").unwrap_err();
    for part in ["expired on 2026-02-01", "PUT /api/spend/prices", "model_pattern 'old-4'", "match_kind \"prefix\"", "new expires_on"] {
        assert!(text.contains(part), "{text}");
    }
    assert!(!text.contains("update the row in Settings"), "{text}");
    prices::upsert(&db, prices::PriceRow { expires_on: "2099-01-01".into(), ..old }).unwrap();
    assert_eq!(refused(&db, "old-4-20260101"), Ok(()));

    // The names of rows are cut the same way.
    let pattern = "p".repeat(150);
    let old = prices::PriceRow { expires_on: "2026-02-01".into(), ..price("openai", &pattern, 1.0, 1.0) };
    prices::upsert(&db, old).unwrap();
    let text = refused(&db, &pattern).unwrap_err();
    assert!(text.contains(&format!("model_pattern '{}\u{2026}'", "p".repeat(100))), "{text}");
    let rows = Some(("l".repeat(101), "s".repeat(100)));
    let text = row_in_the_way(&rows);
    assert!(text.contains(&format!("'{}\u{2026}'", "l".repeat(100))) && text.contains(&format!("'{}'", "s".repeat(100))), "{text}");
}
#[test]
fn a_permit_dropped_after_the_database_lock_is_poisoned_stays_reserved() {
    let (dir, db) = db();
    prices::upsert(&db, price("openai", "m-held", 0.0, 100.0)).unwrap();
    let was_sent = sent(&db, "openai", "m-held", None);
    let run = Run::start("owner", limits(5.0, 8));
    let not_sent = reserve_ask(&db, &run, &ask("openai", "m-held", 1_000), cap(5.0)).unwrap();
    let unwinding = sent(&db, "openai", "m-held", None);

    let other = db.clone();
    assert!(std::thread::spawn(move || other.with_conn::<()>(|_| panic!("while the database is held"))).join().is_err());

    drop(was_sent);
    drop(not_sent);
    // Also while another panic is already unwinding.
    let ended = std::thread::spawn(move || {
        let _permit = unwinding;
        panic!("a task that holds a permit");
    })
    .join();
    assert!(ended.is_err());

    let conn = Connection::open(dir.path().join("spend.db")).unwrap();
    let held: (i64, f64) = conn
        .query_row("SELECT COUNT(*), TOTAL(reserved_usd) FROM spend_ledger WHERE status = 'reserved'", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(held.0, 3);
    assert!((held.1 - 0.3).abs() < 1e-12, "{held:?}");
}
#[test]
fn a_name_that_keeps_answering_without_a_row_is_named_with_the_way_out() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-asked", 0.0, 100.0)).unwrap();
    let call = |m: &mut GenerationMetrics| sent(&db, "openai", "m-asked", None).settle(m);
    let note = || openai_budget(&db)["note"].as_str().unwrap().to_string();
    let refused = |cap_usd: f64, run_usd: f64| {
        let run = Run::start("owner", limits(run_usd, 8));
        reserve_ask(&db, &run, &ask("openai", "m-asked", 1_000), cap(cap_usd)).unwrap_err().to_string()
    };
    const PARTS: [&str; 3] = ["'deploy-x', which has no price row", "PUT /api/spend/prices", "match_kind \"exact\""];

    // Each such call counts its whole reservation, also a declined one.
    call(&mut answered("deploy-x", 10));
    sent(&db, "openai", "m-asked", None).settle_declined(&mut answered("deploy-x", 10));
    assert!((provider_spent(&db, "openai").unwrap() - 0.2).abs() < 1e-12);
    for text in [note(), refused(0.25, 5.0)] {
        for part in PARTS {
            assert!(text.contains(part), "{text}");
        }
    }

    // One row for that name: later calls are priced from it and confirmed,
    // and what was counted stays counted.
    prices::upsert(&db, price("openai", "deploy-x", 0.0, 100.0)).unwrap();
    let mut m = answered("deploy-x", 10);
    assert!((call(&mut m) - 0.001).abs() < 1e-12);
    assert_eq!((m.cost_source.as_str(), last_row(&db).0.as_str()), ("price_row_answering_model", "settled"));
    assert!((provider_spent(&db, "openai").unwrap() - 0.201).abs() < 1e-12);
    assert!(!note().contains("deploy-x") && !refused(0.25, 5.0).contains("deploy-x"));
}

#[test]
fn the_asked_name_without_its_path_or_host_is_the_asked_model() {
    let (_d, db) = db();
    for (asked, short) in [
        ("accounts/fireworks/models/llama-v4-70b", "llama-v4-70b"),
        ("@cf/meta/llama-4-8b-instruct", "llama-4-8b-instruct"),
        ("api.example.com/some-model", "some-model"),
    ] {
        prices::upsert(&db, price("openai", asked, 0.0, 100.0)).unwrap();
        // A cheaper row of the short name alone does not price the asked one.
        prices::upsert(&db, price("openai", short, 0.0, 1.0)).unwrap();
        for sent_back in [asked.to_string(), format!("{asked}-20260101")] {
            let name = crate::providers::reported_model(&serde_json::Value::String(sent_back)).unwrap();
            assert!(name.starts_with(short) && name != asked, "{name}");
            let mut m = answered(&name, 10);
            assert!((sent(&db, "openai", asked, None).settle(&mut m) - 0.001).abs() < 1e-12, "{name}");
            assert_eq!((m.cost_source.as_str(), last_row(&db).0.as_str()), ("price_row", "settled"), "{name}");
        }
        let mut m = answered("another-model", 10);
        sent(&db, "openai", asked, None).settle(&mut m);
        assert_eq!(last_row(&db).0, "unconfirmed", "{asked}");
    }
}

#[test]
fn a_short_name_with_a_dearer_row_of_its_own_counts_at_that_row() {
    let (_d, db) = db();
    let asked = "accounts/fireworks/models/llama-v4-70b";
    prices::upsert(&db, price("openai", asked, 0.0, 100.0)).unwrap();
    let settle = |name: &str| {
        let mut m = answered(name, 10);
        let cost = sent(&db, "openai", asked, None).settle(&mut m);
        (cost, m.cost_source, last_row(&db).0)
    };
    let expect = |name: &str, want: f64, source: &str| {
        let got = settle(name);
        assert!((got.0 - want).abs() < 1e-12, "{name}: {got:?}");
        assert_eq!((got.1.as_str(), got.2.as_str()), (source, "settled"), "{name}");
    };

    // Without a row for the short name: the asked name's row.
    expect("llama-v4-70b", 0.001, "price_row");

    // With a dearer one, also for a dated answer.
    prices::upsert(&db, price("openai", "llama-v4-70b", 0.0, 1_000.0)).unwrap();
    for name in ["llama-v4-70b", "llama-v4-70b-20260101"] {
        expect(name, 0.01, "price_row_answering_model");
    }

    // Dearer than what was held: the whole cost counts.
    prices::upsert(&db, price("openai", "llama-v4-70b", 0.0, 100_000.0)).unwrap();
    let before = provider_spent(&db, "openai").unwrap();
    expect("llama-v4-70b", 1.0, "price_row_answering_model");
    assert!((provider_spent(&db, "openai").unwrap() - before - 1.0).abs() < 1e-12);

    // With a cheaper one: the asked name's row.
    prices::upsert(&db, price("openai", "llama-v4-70b", 0.0, 1.0)).unwrap();
    expect("llama-v4-70b", 0.001, "price_row");
}

#[test]
fn a_run_cap_names_only_an_answer_of_that_run() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-asked", 0.0, 100.0)).unwrap();
    sent(&db, "openai", "m-asked", None).settle(&mut answered("deploy-x", 10));
    let run = Run::start("owner", limits(0.15, 8));
    let ask = ask("openai", "m-asked", 1_000);
    let first = reserve_ask(&db, &run, &ask, cap(5.0)).unwrap();
    let text = reserve_ask(&db, &run, &ask, cap(5.0)).unwrap_err().to_string();
    assert!(text.contains("This run's spending cap") && !text.contains("deploy-x"), "{text}");
    first.mark_sent();
    first.settle(&mut answered("deploy-y", 10));
    let text = reserve_ask(&db, &run, &ask, cap(5.0)).unwrap_err().to_string();
    assert!(text.contains("'deploy-y'") && !text.contains("deploy-x"), "{text}");
}

#[test]
fn an_unreadable_ledger_gives_no_count_of_uncertain_prices() {
    let (_d, db) = db();
    assert_eq!(openai_budget(&db)["price_uncertain_calls"], 0);
    db.with_conn(|c| Ok(c.execute_batch("DROP TABLE spend_ledger")?)).unwrap();
    let row = openai_budget(&db);
    assert_eq!(row.get("price_uncertain_calls"), Some(&serde_json::Value::Null), "{row}");
    assert_eq!(row["state"], "refusing");
}

/// Every column of every ledger row, as one text.
fn ledger_text(db: &Database) -> String {
    db.with_conn(|c| {
        let mut all = c.prepare("SELECT * FROM spend_ledger")?;
        let columns = all.column_count();
        let mut rows = all.query([])?;
        let mut text = String::new();
        while let Some(row) = rows.next()? {
            for i in 0..columns {
                text.push_str(&format!("{:?}|", row.get::<_, rusqlite::types::Value>(i)?));
            }
        }
        Ok(text)
    })
    .unwrap()
}

#[test]
fn a_permit_without_names_leaves_none_in_the_ledger() {
    let (_d, db) = db();
    prefix_rows(&db, &[("acme", 1.0), ("acme-2", 100.0)]);
    prices::upsert(&db, price("openai_compat", "asked", 0.0, 100.0)).unwrap();
    let quiet = |model: &str| {
        let run = Run::start("owner", limits(50.0, 8));
        let permit = reserve_ask(&db, &run, &ask("openai_compat", model, 1_000), cap(50.0)).unwrap().without_answer_names();
        permit.mark_sent();
        permit
    };
    // No row at all, a dearer row that is not its own, declined, no usage.
    quiet("asked").settle(&mut answered("seen-a", 10));
    quiet("acme").settle(&mut answered("acme-2.1-seen", 10));
    quiet("asked").settle_declined(&mut answered("seen-c", 10));
    quiet("asked").settle(&mut GenerationMetrics { usage_reported: false, ..answered("seen-d", 10) });
    let text = ledger_text(&db);
    assert!(!text.contains("seen"), "{text}");

    // The messages still say what helps, without a name.
    let run = Run::start("owner", limits(50.0, 8));
    let text = reserve_ask(&db, &run, &ask("openai_compat", "asked", 1_000), cap(0.01)).unwrap_err().to_string();
    assert!(text.contains("add a price row for the model name your provider reports") && !text.contains("seen"), "{text}");
}

#[test]
fn a_stored_name_is_cleaned_first() {
    let (_d, db) = db();
    prices::upsert(&db, price("openai", "m-asked", 0.0, 100.0)).unwrap();
    let long = "l".repeat(10_000);
    for name in ["hostile\nname", "hostile <b>name</b>", "hostile; may not be billed", long.as_str()] {
        sent(&db, "openai", "m-asked", None).settle(&mut answered(name, 10));
    }
    let text = ledger_text(&db);
    assert!(!text.contains("hostile") && !text.contains("llllllllll"), "{text}");
    let note = openai_budget(&db)["note"].as_str().unwrap().to_string();
    assert!(note.contains("the model name your provider reports") && !note.contains("hostile"), "{note}");
}

fn tool_request(provider: &str) -> GenerationRequest {
    let message = |role: &str, content: &str| crate::providers::ChatMessage { role: role.into(), content: content.into() };
    GenerationRequest {
        provider: provider.into(),
        model_id: "m-tools".into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
        explanation_level: "Simple".into(),
        messages: vec![message("user", "q"), message("assistant", ""), message("tool", "r")],
        temperature: 0.2,
        max_tokens: 1024,
        context_limit: 8192,
    }
}

/// A tool, one call and its result, the description and arguments `long`
/// bytes of short words, which no secret shape takes for a value.
fn tool_context(long: usize) -> ToolContext {
    use crate::providers::tool_calls::{CallState, Extra, ToolCall, ToolDef};
    let call = ToolCall {
        id: "c1".into(),
        name: "read".into(),
        arguments: serde_json::json!({ "path": "a ".repeat(long / 2) }).to_string(),
        state: CallState::Good,
    };
    ToolContext {
        tools: vec![ToolDef {
            name: "read".into(),
            description: "d ".repeat(long / 2),
            parameters: serde_json::json!({ "type": "object" }),
        }],
        choice: None,
        extras: std::collections::BTreeMap::from([
            (1, Extra::Calls(vec![call])),
            (2, Extra::ResultFor { call_id: "c1".into() }),
        ]),
    }
}

#[test]
fn the_estimate_counts_the_tool_part_of_the_body_that_will_be_sent() {
    for provider in ["openai", "ollama"] {
        let req = tool_request(provider);
        let plain = Ask::for_request(&req).est_input_tokens;
        assert_eq!(Ask::for_request_with_tools(&req, &ToolContext::default()).est_input_tokens, plain);
        let context = tool_context(3000);
        let with = Ask::for_request_with_tools(&req, &context).est_input_tokens;
        assert!(with - plain >= 3000, "{provider}: the description and the arguments: {plain} then {with}");
        // Not below the bound of the body the wire functions write.
        let messages = if provider == "ollama" {
            local_openai_tool_messages(&req, &context).unwrap()
        } else {
            openai_tool_messages(&req, &context).unwrap()
        };
        let mut body = serde_json::json!({ "model": req.model_id, "messages": messages });
        add_tool_fields(&mut body, &context);
        let bound = (serde_json::to_vec(&body).unwrap().len() as i64 + 1) / 2 + 8 * 5;
        assert!(with == bound || with == bound + 1, "{provider}: {with} and {bound}");
    }
}

#[test]
fn a_paid_call_that_fits_without_tools_is_refused_with_them() {
    let (_d, db) = db();
    // $0.001 a prompt token, so that the prompt decides.
    prices::upsert(&db, price("openai", "m-tools", 1000.0, 0.0)).unwrap();
    let req = tool_request("openai");
    let context = tool_context(1000);
    let plain = Ask::for_request(&req);
    let with = Ask::for_request_with_tools(&req, &context);
    let room = (plain.est_input_tokens + 10) as f64 / 1000.0;
    let run = Run::start("owner", limits(room, 8));
    let permit = reserve_ask(&db, &run, &plain, cap(100.0)).unwrap();
    assert!(permit.check_input_bound(plain.est_input_tokens).is_ok());
    // Reserved without the tools, then sending them: stopped before sending.
    assert!(permit.check_input_bound(with.est_input_tokens).is_err());
    drop(permit);
    assert_eq!(reserve_ask(&db, &run, &with, cap(100.0)).unwrap_err().code(), "run_cap");
    assert_eq!(reserve_with_tools(&db, &run, &req, &context).unwrap_err().code(), "run_cap");
}
