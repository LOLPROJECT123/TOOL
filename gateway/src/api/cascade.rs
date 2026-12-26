//! Verifier-gated cascade (`POST /api/cascade/solve`, #71).
//!
//! Draft with the cheap model, run its code against the tests in the OS
//! sandbox, and escalate only when the sandbox verdict says so:
//!
//! - passed: done.
//! - failed: escalate to the strong model; if that model is paid, only when
//!   the user explicitly allowed paid escalation and the privacy level allows
//!   the internet.
//! - not verified (no sandbox or interpreter): return "not verified". A paid
//!   escalation happens only when the user explicitly allowed it and the
//!   privacy level allows the internet; never on its own.
//!
//! There is no default paid model: the draft model comes from the request
//! or the `draft` utility slot, and the strong model only from the request.
//! The whole cascade is one spend run (default $0.50 and 8 calls; the
//! request may only lower them). Escalation errors and spend refusals are
//! returned in `escalation_error` with a `stopped_reason`.

use super::code_verify::{self, Verdict};
use super::{model_integrity_refusal, spend_refusal, start_run, AppState};
use crate::db::UsageRecord;
use crate::providers::{generate_completion, ChatMessage, Declined, GenerationRequest, GenerationResponse};
use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use chrono::Utc;
use serde::Deserialize;
use uuid::Uuid;

#[derive(Debug, Deserialize)]
pub(super) struct CascadeSolveReq {
    prompt: String,
    test_code: String,
    fast_provider: Option<String>,
    fast_model: Option<String>,
    strong_provider: Option<String>,
    strong_model: Option<String>,
    /// Optional tightening; the gateway-wide Local Only lock always wins.
    privacy_class: Option<String>,
    /// The user explicitly allows escalating to a paid model.
    #[serde(default)]
    allow_paid_escalation: bool,
    /// May only lower the run's server limits.
    max_budget_usd: Option<f64>,
    max_steps: Option<u32>,
}

pub(super) fn extract_code_block(text: &str) -> String {
    if let Some(start) = text.find("```") {
        let after = &text[start + 3..];
        let body_start = after.find('\n').map(|i| i + 1).unwrap_or(0);
        let body = &after[body_start..];
        if let Some(end) = body.find("```") {
            return body[..end].to_string();
        }
    }
    text.to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    Stop(&'static str),
    Escalate,
}

/// The `stopped_reason` when this level keeps a paid model, which is on the
/// internet, out.
fn keeps_paid_out(privacy_class: &str) -> Option<&'static str> {
    if crate::privacy::may_send(privacy_class, crate::providers::Destination::Internet, false) {
        None
    } else if crate::privacy::normalize(privacy_class) == crate::privacy::LOCAL_ONLY {
        Some("local_only_blocks_paid_escalation")
    } else {
        Some("privacy_blocks_paid_escalation")
    }
}

/// What to do after the draft's sandbox verdict.
pub(crate) fn next_step(verdict: Verdict, has_strong: bool, strong_paid: bool, allow_paid: bool, kept_out: Option<&'static str>) -> Next {
    let paid_ok = allow_paid && kept_out.is_none();
    match verdict {
        Verdict::Passed => Next::Stop("verified"),
        Verdict::NotVerified if has_strong && strong_paid && paid_ok => Next::Escalate,
        Verdict::NotVerified => Next::Stop("not_verified"),
        Verdict::Failed if !has_strong => Next::Stop("failed_no_strong_model"),
        Verdict::Failed if !strong_paid => Next::Escalate,
        Verdict::Failed => match kept_out {
            Some(reason) => Next::Stop(reason),
            None if !allow_paid => Next::Stop("paid_escalation_not_chosen"),
            None => Next::Escalate,
        },
    }
}

fn usage_row(resp: &GenerationResponse) -> UsageRecord {
    UsageRecord {
        id: Uuid::new_v4().to_string(),
        session_id: "cascade-solve".to_string(),
        provider: resp.provider_used.clone(),
        model_id: resp.model_used.clone(),
        residency: resp.metrics.residency.clone(),
        input_tokens: resp.metrics.input_tokens,
        output_tokens: resp.metrics.output_tokens,
        cached_tokens: resp.metrics.cached_tokens,
        ttft_ms: resp.metrics.ttft_ms,
        cold_load_ms: resp.metrics.cold_load_ms,
        tok_per_sec: resp.metrics.tok_per_sec,
        cache_hit_rate: resp.metrics.cache_hit_rate,
        context_used: resp.metrics.context_used,
        context_limit: resp.metrics.context_limit,
        est_cost_usd: resp.metrics.est_cost_usd,
        cost_source: resp.metrics.cost_source.clone(),
        created_at: Utc::now().to_rfc3339(),
        cache: crate::db::UsageCacheFields::from_metrics(&resp.metrics),
    }
}

fn bad(status: StatusCode, msg: &str) -> axum::response::Response {
    (status, Json(serde_json::json!({ "error": msg, "sent": false }))).into_response()
}

/// Store a sandbox-judged attempt for the Pareto picker. "Not verified"
/// attempts are never stored.
fn record_verified(state: &AppState, provider: &str, model: &str, v: &code_verify::Verification, latency_ms: f64, cost: f64) {
    if v.verdict == Verdict::NotVerified {
        return;
    }
    let tier = format!("{:?}", v.sandbox_tier);
    let _ = crate::router::pareto::record(
        &state.db,
        &crate::router::pareto::VerifiedSample {
            provider,
            model_id: model,
            task_kind: "python_tests",
            passed: v.verdict == Verdict::Passed,
            latency_ms,
            cost_usd: cost,
            source: "cascade_sandbox",
            sandbox_tier: &tier,
        },
    );
}

pub(super) async fn cascade_solve(
    State(state): State<AppState>,
    principal: crate::principal::Principal,
    Json(req): Json<CascadeSolveReq>,
) -> impl IntoResponse {
    let t_start = std::time::Instant::now();

    // Draft model: request, else the `draft` utility slot. No default.
    let (fast_prov, fast_model, fast_endpoint) = match (req.fast_provider.clone(), req.fast_model.clone()) {
        (Some(p), Some(m)) => (p, m, None),
        (None, None) => match crate::spend::slots::get(&state.db, "draft") {
            Ok(Some(s)) => (s.provider, s.model_id, s.endpoint),
            Ok(None) => {
                return bad(
                    StatusCode::CONFLICT,
                    "No draft model is set. Pick one in Settings > Utility models, or send fast_provider and fast_model. No paid model is chosen for you.",
                )
            }
            Err(e) => return bad(StatusCode::SERVICE_UNAVAILABLE, &e.to_string()),
        },
        _ => return bad(StatusCode::BAD_REQUEST, "Send both fast_provider and fast_model, or neither."),
    };
    let strong = match (req.strong_provider.clone(), req.strong_model.clone()) {
        (Some(p), Some(m)) => Some((p, m)),
        (None, None) => None,
        _ => return bad(StatusCode::BAD_REQUEST, "Send both strong_provider and strong_model, or neither."),
    };
    let privacy_class = crate::privacy::effective(
        &state.db,
        &[req.privacy_class.as_deref().unwrap_or(crate::privacy::API_OK)],
    );
    // A reason of its own where only Airplane Mode keeps the paid model out.
    let chosen = crate::privacy::to_save(&state.db, &[req.privacy_class.as_deref().unwrap_or(crate::privacy::API_OK)]);
    let kept_out = keeps_paid_out(&privacy_class).map(|reason| match keeps_paid_out(&chosen) {
        Some(own) => own,
        None if crate::privacy::lock_source(&state.db) == Some(crate::privacy::AIRPLANE) => {
            "airplane_blocks_paid_escalation"
        }
        None => reason,
    });

    let privacy_why = kept_out.map(|_| {
        let own = keeps_paid_out(&chosen).is_some();
        let cause = crate::privacy::cause(&state.db, crate::privacy::Of::Run, &chosen, own);
        crate::privacy::sentence(cause, "the tests failed and the paid model was not used", "use it")
    });

    let mut models: Vec<&str> = vec![&fast_model];
    if let Some((_, m)) = &strong {
        models.push(m);
    }
    if let Some(refusal) = model_integrity_refusal(&state, "cascade_solve", &models) {
        return refusal;
    }

    // Trace (#48): one turn for the draft and any escalation.
    let (db, class) = (state.db.clone(), privacy_class.clone());
    let (provider, model) = (fast_prov.clone(), fast_model.clone());
    let call = async move {
    let run = match start_run(&principal.label(), req.max_budget_usd, req.max_steps) {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    // Step 1: draft.
    let draft_req = GenerationRequest {
        provider: fast_prov.clone(),
        model_id: fast_model.clone(),
        endpoint: fast_endpoint,
        privacy_class: privacy_class.clone(),
        explanation_level: "Technical".to_string(),
        messages: vec![ChatMessage { role: "user".to_string(), content: req.prompt.clone() }],
        temperature: 0.2,
        max_tokens: 4096,
        context_limit: 128_000,
    };
    let permit = match crate::spend::reserve(&state.db, &run, &draft_req) {
        Ok(p) => p,
        Err(e) => return spend_refusal(&e),
    };
    let (was_warm1, cold1) = state.warm_pool.ensure_warm(&fast_prov, &fast_model);
    let g0 = std::time::Instant::now();
    let mut draft_resp = match generate_completion(&draft_req, &permit, &state.vault, was_warm1, cold1).await {
        Ok(r) => r,
        Err(e) => {
            // A declined draft is not sent on to the strong model (#48).
            if let Some(d) = e.downcast_ref::<Declined>() {
                let _ = state.db.record_usage(&d.usage_record("cascade-solve"));
                let body = serde_json::json!({ "error": d.message(), "declined": d.to_json() });
                return (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response();
            }
            // Where the level asked for refuses by itself, it is the one named.
            let own = e.downcast_ref::<crate::privacy::Refused>().and_then(|r| {
                crate::providers::privacy_refusal_for(&chosen, &draft_req.provider, draft_req.endpoint.as_deref())
                    .map(|own| crate::privacy::explain(&state.db, r.clone(), Some(own.of(crate::privacy::Of::Run))))
            });
            let error = own.map_or_else(|| e.to_string(), |why| why.to_string());
            return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": error }))).into_response();
        }
    };
    let draft_ms = g0.elapsed().as_secs_f64() * 1000.0;
    let draft_cost = permit.settle(&mut draft_resp.metrics);
    let _ = state.db.record_usage(&usage_row(&draft_resp));

    let mut total_cost = draft_cost;
    let mut total_in = draft_resp.metrics.input_tokens;
    let mut total_out = draft_resp.metrics.output_tokens;
    let mut total_cached = draft_resp.metrics.cached_tokens;

    // Step 2: the sandbox verdict is the judge.
    let mut final_code = extract_code_block(&draft_resp.text);
    let mut verification = code_verify::verify_python_code(&final_code, &req.test_code).await;
    record_verified(&state, &fast_prov, &fast_model, &verification, draft_ms, draft_cost);
    let mut final_model = draft_resp.model_used.clone();
    let mut escalated = false;
    let mut escalation_error: Option<String> = None;
    let mut spend_refused: Option<&'static str> = None;

    let strong_paid = strong.as_ref().is_some_and(|(p, _)| crate::spend::is_paid(p, None));
    let stopped_reason = match next_step(verification.verdict, strong.is_some(), strong_paid, req.allow_paid_escalation, kept_out) {
        Next::Stop(reason) => reason,
        Next::Escalate => {
            let (strong_prov, strong_model) = strong.clone().expect("next_step escalates only with a strong model");
            let repair_prompt = if verification.verdict == Verdict::Failed {
                format!(
                    "Fix the Python solution below so it passes the specification and eliminates the test failure.\n\nSPEC:\n{}\n\nBROKEN SOLUTION:\n```python\n{}\n```\n\nTEST FAILURE / TRACEBACK:\n{}\n\nReturn ONLY a single ```python code block.",
                    req.prompt, final_code, verification.message
                )
            } else {
                format!(
                    "Solve the specification below in Python. A previous draft could not be checked.\n\nSPEC:\n{}\n\nPREVIOUS DRAFT:\n```python\n{}\n```\n\nReturn ONLY a single ```python code block.",
                    req.prompt, final_code
                )
            };
            let repair_req = GenerationRequest {
                provider: strong_prov.clone(),
                model_id: strong_model.clone(),
                endpoint: None,
                privacy_class: privacy_class.clone(),
                explanation_level: "Technical".to_string(),
                messages: vec![ChatMessage { role: "user".to_string(), content: repair_prompt }],
                temperature: 0.1,
                max_tokens: 4096,
                context_limit: 128_000,
            };
            match crate::spend::reserve(&state.db, &run, &repair_req) {
                Err(e) => {
                    crate::trace_log::spend_refused();
                    escalation_error = Some(e.to_string());
                    spend_refused = Some(e.code());
                    "spend_refused"
                }
                Ok(permit2) => {
                    let (was_warm2, cold2) = state.warm_pool.ensure_warm(&strong_prov, &strong_model);
                    let g1 = std::time::Instant::now();
                    match generate_completion(&repair_req, &permit2, &state.vault, was_warm2, cold2).await {
                        Err(e) => match e.downcast_ref::<Declined>() {
                            Some(d) => {
                                total_cost += d.metrics.est_cost_usd;
                                total_in += d.metrics.input_tokens;
                                total_out += d.metrics.output_tokens;
                                total_cached += d.metrics.cached_tokens;
                                let _ = state.db.record_usage(&d.usage_record("cascade-solve"));
                                escalation_error = Some(d.message());
                                "escalation_declined"
                            }
                            None => {
                                escalation_error = Some(e.to_string());
                                "escalation_failed"
                            }
                        },
                        Ok(mut rep_resp) => {
                            escalated = true;
                            let rep_ms = g1.elapsed().as_secs_f64() * 1000.0;
                            let rep_cost = permit2.settle(&mut rep_resp.metrics);
                            total_cost += rep_cost;
                            total_in += rep_resp.metrics.input_tokens;
                            total_out += rep_resp.metrics.output_tokens;
                            total_cached += rep_resp.metrics.cached_tokens;
                            final_model = rep_resp.model_used.clone();
                            let _ = state.db.record_usage(&usage_row(&rep_resp));
                            final_code = extract_code_block(&rep_resp.text);
                            verification = code_verify::verify_python_code(&final_code, &req.test_code).await;
                            record_verified(&state, &strong_prov, &strong_model, &verification, rep_ms, rep_cost);
                            match verification.verdict {
                                Verdict::Passed => "escalated_verified",
                                Verdict::Failed => "escalated_still_failing",
                                Verdict::NotVerified => "escalated_not_verified",
                            }
                        }
                    }
                }
            }
        }
    };

    let wall_ms = t_start.elapsed().as_secs_f64() * 1000.0;
    let eff_tps = if wall_ms > 0.0 { ((total_out as f64) / (wall_ms / 1000.0) * 10.0).round() / 10.0 } else { 0.0 };
    let limits = run.limits();

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "passed": verification.passed(),
            "verification": verification.verdict.as_str(),
            "sandbox_tier": verification.sandbox_tier,
            "stopped_reason": stopped_reason,
            // The words, where the privacy level or a switch is why.
            "stopped_why": privacy_why.filter(|_| kept_out == Some(stopped_reason)),
            "escalated": escalated,
            "escalation_error": escalation_error,
            "spend_refused": spend_refused,
            "draft_model": draft_resp.model_used,
            "final_model": final_model,
            "total_input_tokens": total_in,
            "total_output_tokens": total_out,
            "total_cached_tokens": total_cached,
            "total_cost_usd": (total_cost * 1_000_000.0).round() / 1_000_000.0,
            "run": { "id": run.id(), "max_usd": limits.max_usd, "max_steps": limits.max_steps },
            "wall_ms": wall_ms.round(),
            "effective_tok_per_sec": eff_tps,
            "verifier_output": verification.message,
            "code": final_code
        })),
    )
        .into_response()
    };
    let (cascade, asked) = (crate::trace_log::Origin::Cascade, Some((provider.as_str(), model.as_str())));
    crate::trace_log::traced(cascade, &db, "", asked, &class, crate::trace_log::answered, call).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paid_model_needs_a_level_that_allows_the_internet() {
        for class in ["local_only", "something else"] {
            assert_eq!(keeps_paid_out(class), Some("local_only_blocks_paid_escalation"), "{class}");
        }
        for class in ["fleet", "self_hosted"] {
            assert_eq!(keeps_paid_out(class), Some("privacy_blocks_paid_escalation"), "{class}");
        }
        assert_eq!(keeps_paid_out("api_ok"), None);
    }

    #[test]
    fn sandbox_verdict_decides_escalation() {
        use Verdict::*;
        let lo = Some("local_only_blocks_paid_escalation");
        let level = Some("privacy_blocks_paid_escalation");
        // (verdict, has_strong, strong_paid, allow_paid, kept_out) -> next
        let cases = [
            (Passed, true, true, true, None, Next::Stop("verified")),
            // Not verified: never escalates by itself.
            (NotVerified, true, true, false, None, Next::Stop("not_verified")),
            (NotVerified, true, false, true, None, Next::Stop("not_verified")),
            (NotVerified, true, true, true, lo, Next::Stop("not_verified")),
            (NotVerified, false, false, true, None, Next::Stop("not_verified")),
            // ... only on an explicit paid choice at a level that allows it.
            (NotVerified, true, true, true, None, Next::Escalate),
            // Failed: a local strong model is free to try.
            (Failed, true, false, false, lo, Next::Escalate),
            (Failed, true, true, false, None, Next::Stop("paid_escalation_not_chosen")),
            (Failed, true, true, true, lo, Next::Stop("local_only_blocks_paid_escalation")),
            (Failed, true, true, true, level, Next::Stop("privacy_blocks_paid_escalation")),
            (Failed, true, true, true, None, Next::Escalate),
            (Failed, false, false, true, None, Next::Stop("failed_no_strong_model")),
        ];
        for (v, s, sp, ap, out, want) in cases {
            assert_eq!(next_step(v, s, sp, ap, out), want, "{:?} strong={} paid={} allow={} kept_out={:?}", v, s, sp, ap, out);
        }
    }
}
