//! The background job. Every model call is gated again (integrity, privacy,
//! pinned skill and adapter, token cap, spend) and every trial is stored as
//! it finishes. One run at a time per database.

use super::budget::{self, TrialUse};
use super::grade::{answer_key, format_ok, grade, Outcome, MAX_REPLY_BYTES};
use super::plan::{load_skill, privacy_refusal, Arm, Plan, Refused, Strategy, Switch};
use super::store::{self, Trial, MAX_EXCERPT_BYTES, TRIAL_FORMAT};
use super::tasks::{self, Task};
use super::Verifier;
use crate::db::Database;
use crate::providers::replay::ReplayHistory;
use crate::providers::{
    effective_max_tokens, generate_completion, input_token_bound, ChatMessage, Declined, GenerationRequest,
    SecretVault,
};
use crate::spend::{prices, RunLimits};
use axum::http::StatusCode;
use chrono::Utc;
use futures_util::FutureExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::panic::AssertUnwindSafe;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Most bytes of an earlier reply fed into a later call of the same trial.
const FEEDBACK_BYTES: usize = 4096;
/// This many errored trials in a row in one arm end the run.
const MAX_ERRORS_IN_ROW: u32 = 5;
/// A reported token count above this is not believed.
const MAX_REPORTED_TOKENS: i64 = 10_000_000;
/// Not a level name the providers know, so they use their plain default.
const EXPLANATION_LEVEL: &str = "Eval";

struct Active {
    run_id: String,
    cancel: watch::Sender<bool>,
}

fn registry() -> MutexGuard<'static, HashMap<String, Active>> {
    static M: OnceLock<Mutex<HashMap<String, Active>>> = OnceLock::new();
    M.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn db_key(db: &Database) -> String {
    db.with_conn(|c| Ok(c.path().unwrap_or_default().to_string())).unwrap_or_default()
}

/// Run `f` with the id of the run going right now, if any. The registry is
/// held, so a run cannot finish between this check and `f`'s reads.
pub fn with_active<T>(db: &Database, f: impl FnOnce(Option<&str>) -> T) -> T {
    let key = db_key(db);
    let reg = registry();
    f(reg.get(&key).map(|a| a.run_id.as_str()))
}

/// Ask the run to stop. False when it is not the one running.
pub fn cancel(db: &Database, run_id: &str) -> bool {
    let key = db_key(db);
    match registry().get(&key) {
        Some(a) if a.run_id == run_id => a.cancel.send(true).is_ok(),
        _ => false,
    }
}

/// Frees the one-run slot on every exit, a panic included.
struct Slot(String, String);

impl Drop for Slot {
    fn drop(&mut self) {
        let mut reg = registry();
        if reg.get(&self.0).is_some_and(|a| a.run_id == self.1) {
            reg.remove(&self.0);
        }
    }
}

fn audit(db: &Database, actor: &str, action: &str, what: &Value, outcome: &str) {
    if let Err(e) = db.record_audit("benchmark", actor, action, &what.to_string(), "none", None, Some(actor), outcome, "") {
        tracing::warn!(error = %e, "could not write the eval audit row");
    }
}

fn user(content: String) -> ChatMessage {
    ChatMessage { role: "user".into(), content }
}

fn request(plan: &Plan, arm: &Arm, content: &str, privacy_class: &str) -> GenerationRequest {
    let mut messages = Vec::new();
    if let Some(skill) = &arm.skill {
        messages.push(ChatMessage { role: "system".into(), content: skill.text.clone() });
    }
    messages.push(user(content.to_string()));
    let level = match arm.settings.tool_prompt {
        Switch::On => EXPLANATION_LEVEL,
        Switch::Off => crate::providers::no_tool_prompt_level(),
    };
    GenerationRequest {
        provider: plan.provider.clone(),
        model_id: arm.model_id.clone(),
        endpoint: plan.endpoint.clone(),
        privacy_class: privacy_class.to_string(),
        explanation_level: level.into(),
        messages,
        temperature: arm.settings.temperature,
        max_tokens: arm.settings.max_tokens,
        context_limit: 8192,
    }
}

/// An earlier reply, bounded and without control characters, so a later
/// call's size has a known upper bound.
fn feedback(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')) {
        if out.len() + c.len_utf8() > FEEDBACK_BYTES {
            break;
        }
        out.push(c);
    }
    out
}

fn critic_prompt(task: &str, answer: &str) -> String {
    format!("Another attempt at the task below produced the answer shown. Briefly list its mistakes and format problems.\n\nTask:\n{task}\n\nAnswer:\n{answer}")
}

fn reviser_prompt(task: &str, answer: &str, critique: &str) -> String {
    format!("Do the task below. A first answer and a critique of it follow; use them, and reply in exactly the format the task asks for.\n\nTask:\n{task}\n\nFirst answer:\n{answer}\n\nCritique:\n{critique}")
}

fn retry_prompt(task: &str) -> String {
    format!("{task}\n\nA previous reply did not follow the required format. Reply again in exactly the format asked for.")
}

/// What a run could use at most, for the owner to confirm before it starts.
pub fn estimate(db: &Database, plan: &Plan) -> Value {
    // Every byte of a fed-back reply can at worst double when serialised.
    let filler = "\"".repeat(FEEDBACK_BYTES);
    let tasks = tasks::tasks();
    let paid = plan.destination().is_paid();
    let (mut calls, mut tokens, mut usd) = (0i64, 0i64, Some(0.0f64));
    for arm in &plan.arms {
        let price = paid
            .then(|| db.with_conn(|c| prices::lookup(c, &plan.provider, &arm.model_id, Utc::now())).ok().and_then(Result::ok))
            .flatten();
        for t in &tasks {
            let p = t.prompt.as_str();
            let prompts = match arm.settings.strategy {
                Strategy::Solo => vec![p.to_string()],
                Strategy::Vote => vec![p.to_string(); 3],
                Strategy::Debate => vec![p.to_string(), critic_prompt(p, &filler), reviser_prompt(p, &filler, &filler)],
                Strategy::Cascade => vec![p.to_string(), retry_prompt(p)],
            };
            for content in prompts {
                let req = request(plan, arm, &content, &plan.privacy_class);
                let input = input_token_bound(&req, &ReplayHistory::default());
                let output = effective_max_tokens(&req);
                calls += i64::from(plan.trials);
                tokens += (input + i64::from(output)) * i64::from(plan.trials);
                if paid {
                    usd = match (&price, usd) {
                        (Some(row), Some(sum)) => {
                            Some(sum + crate::spend::estimate_usd(row, input, output) * f64::from(plan.trials))
                        }
                        _ => None,
                    };
                }
            }
        }
    }
    json!({
        "tasks": tasks.len(),
        "trials": plan.trials,
        "max_calls": calls,
        "max_tokens": tokens,
        "token_cap": plan.token_cap,
        "may_stop_early": tokens > plan.token_cap,
        "paid": paid,
        // Dollar upper bound; null means no price is on file.
        "max_usd": usd,
        "changed": plan.changed,
        "endpoint_kind": plan.endpoint_kind(),
    })
}

#[derive(Debug)]
struct Stop {
    status: &'static str,
    message: String,
}

impl Stop {
    fn new(status: &'static str, message: impl Into<String>) -> Stop {
        Stop { status, message: message.into() }
    }
}

enum CallFail {
    Stop(Stop),
    /// The call failed; the run goes on.
    Error(String),
    /// The provider declined (#48): counted apart from errors and grades.
    Declined(String),
}

struct Job {
    db: Database,
    vault: SecretVault,
    plan: Plan,
    verifier: Verifier,
    run_id: String,
    actor: String,
    /// The caps of one trial.
    limits: RunLimits,
    /// The spend gate's run for all calls; its cap is the budget.
    money: crate::spend::Run,
    cancel: watch::Receiver<bool>,
    tokens_used: i64,
    served: BTreeSet<String>,
}

/// What one trial has used so far.
struct Acc {
    t: Trial,
    /// Reservations made, sent or not.
    reserved: u32,
    /// What the ledger held for the run when the trial started.
    held_before: Option<f64>,
}

fn clip(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn redacted(s: &str) -> String {
    crate::egress::redact_secrets_and_pii(s).0
}

impl Job {
    /// The gates that can change while a run is going. Returns the privacy
    /// class for the next call.
    fn gates(&self, arm: &Arm) -> Result<String, Stop> {
        let ids = [self.plan.model_id.as_str(), arm.model_id.as_str()];
        crate::model_integrity::gate_chat_request(&self.db, "benchmark", &ids)
            .map_err(|why| Stop::new("stopped_integrity", why))?;
        let class = crate::privacy::effective(&self.db, &[&self.plan.privacy_class]);
        if let Some(why) = privacy_refusal(&self.db, &self.plan.provider, self.plan.endpoint.as_deref(), &class) {
            return Err(Stop::new("stopped_privacy", why));
        }
        if let Some(pin) = &arm.skill {
            let same = load_skill(&self.db, &pin.name)
                .is_ok_and(|now| now.version_id == pin.version_id && now.content_sha256 == pin.content_sha256);
            if !same {
                return Err(Stop::new("stopped_changed", "The skill was changed or turned off during the run."));
            }
        }
        if let Some(pin) = &arm.adapter {
            let same = crate::lora_adapters::store::live(&self.db)
                .is_ok_and(|rows| rows.iter().any(|r| r.name == pin.name && r.manifest_sha256 == pin.manifest_sha256));
            if !same {
                return Err(Stop::new("stopped_changed", "The adapter was changed or removed during the run."));
            }
        }
        Ok(class)
    }

    async fn call(&mut self, arm: &Arm, acc: &mut Acc, content: &str) -> Result<String, CallFail> {
        let cancelled = || CallFail::Stop(Stop::new("cancelled", "Cancelled."));
        if *self.cancel.borrow() {
            return Err(cancelled());
        }
        let class = self.gates(arm).map_err(CallFail::Stop)?;
        let req = request(&self.plan, arm, content, &class);
        let in_bound = input_token_bound(&req, &ReplayHistory::default());
        let out_bound = i64::from(effective_max_tokens(&req));
        if self.tokens_used.saturating_add(in_bound + out_bound) > self.plan.token_cap {
            return Err(CallFail::Stop(Stop::new(
                "stopped_token_limit",
                format!(
                    "Stopped at the token limit: {} of {} tokens used, and the next call could use up to {}.",
                    self.tokens_used,
                    self.plan.token_cap,
                    in_bound + out_bound
                ),
            )));
        }
        // The trial's cap counts what the ledger counts, which can be more
        // than the cost shown: an unconfirmed cost keeps the whole
        // reservation.
        let held = acc.held_before.zip(store::spent_usd(&self.db, self.money.id()).ok());
        let Some((before, now)) = held else {
            return Err(CallFail::Stop(Stop::new(
                "stopped_spend",
                "The spending ledger could not be read, so the call was not sent.",
            )));
        };
        let used = TrialUse { calls: acc.reserved, usd: now - before };
        let permit = budget::reserve(&self.db, &self.money, used, self.limits, &req)
            .map_err(|r| CallFail::Stop(Stop::new(r.status, r.message)))?;
        acc.reserved += 1;
        let mut cancel = self.cancel.clone();
        let result = tokio::select! {
            r = crate::providers::net::with_stop(generate_completion(&req, &permit, &self.vault, true, 0.0)) => Some(r),
            _ = async { let _ = cancel.wait_for(|c| *c).await; } => None,
        };
        let mut resp = match result {
            Some(Ok(resp)) => resp,
            Some(Err(e)) if e.is::<Declined>() => {
                // Already settled, on the reported tokens when there are any.
                let paid = permit.is_paid();
                let Some(d) = e.downcast_ref::<Declined>() else { return Err(CallFail::Error(e.to_string())) };
                let m = &d.metrics;
                let (input, output) =
                    if m.usage_reported { (m.input_tokens, m.output_tokens) } else { (in_bound, out_bound) };
                self.add(acc, input, output, if paid { m.est_cost_usd } else { 0.0 }, &m.cost_source);
                acc.t.usage_reported &= m.usage_reported;
                acc.t.cache_reported = false;
                return Err(CallFail::Declined(match &d.category {
                    Some(c) => format!("The provider declined ({c})."),
                    None => "The provider declined.".into(),
                }));
            }
            failed => {
                // A request that went out may have been billed and generated.
                if permit.was_sent() {
                    let cost = if permit.is_paid() { permit.reserved_usd() } else { 0.0 };
                    self.add(acc, in_bound, out_bound, cost, "upper_bound");
                    acc.t.usage_reported = false;
                    acc.t.cache_reported = false;
                }
                return Err(match failed {
                    Some(Err(e)) => CallFail::Error(clip(&redacted(&e.to_string()), 300)),
                    _ => cancelled(),
                });
            }
        };
        // A count no call could have is not a report: the bounds stand in, and
        // the spend gate keeps its reservation.
        // Every prompt has tokens, so 0 input is how a negative count arrives.
        let sane = |n: i64| (0..=MAX_REPORTED_TOKENS).contains(&n);
        if !(sane(resp.metrics.input_tokens) && resp.metrics.input_tokens > 0 && sane(resp.metrics.output_tokens)) {
            resp.metrics.usage_reported = false;
        }
        let reported = resp.metrics.usage_reported;
        let cost = permit.settle(&mut resp.metrics);
        let m = &resp.metrics;
        let (input, output) = if reported { (m.input_tokens, m.output_tokens) } else { (in_bound, out_bound) };
        if acc.t.calls == 0 && reported {
            acc.t.first_input_tokens = Some(input);
        }
        self.add(acc, input, output, cost, &m.cost_source);
        acc.t.usage_reported &= reported;
        if m.cache_reported && reported {
            acc.t.cached_tokens = acc.t.cached_tokens.saturating_add(m.cached_tokens.clamp(0, input));
            acc.t.cache_write_tokens = acc.t.cache_write_tokens.saturating_add(m.cache_write_tokens.clamp(0, input));
            acc.t.cache_input_tokens = acc.t.cache_input_tokens.saturating_add(input);
        } else {
            acc.t.cache_reported = false;
        }
        // Only a name the provider gave, and only when it is another one.
        if let Some(answered) = &resp.metrics.model_answered {
            if Some(answered) != crate::trace_log::clean_model(&req.model_id).as_ref() {
                self.served.insert(clip(answered, 200));
            }
        }
        Ok(resp.text)
    }

    fn add(&mut self, acc: &mut Acc, input: i64, output: i64, cost: f64, source: &str) {
        acc.t.calls += 1;
        acc.t.input_tokens = acc.t.input_tokens.saturating_add(input);
        acc.t.output_tokens = acc.t.output_tokens.saturating_add(output);
        acc.t.cost_usd += cost;
        acc.t.cost_source = source.to_string();
        self.tokens_used = self.tokens_used.saturating_add(input.saturating_add(output));
    }

    /// The final reply of one trial under the arm's strategy.
    async fn reply(&mut self, arm: &Arm, acc: &mut Acc, task: &Task) -> Result<String, CallFail> {
        let prompt = task.prompt.as_str();
        match arm.settings.strategy {
            Strategy::Solo => self.call(arm, acc, prompt).await,
            Strategy::Vote => {
                let mut samples = Vec::new();
                for _ in 0..3 {
                    samples.push(self.call(arm, acc, prompt).await?);
                }
                Ok(vote(task, samples))
            }
            Strategy::Debate => {
                let first = feedback(&self.call(arm, acc, prompt).await?);
                let critique = feedback(&self.call(arm, acc, &critic_prompt(prompt, &first)).await?);
                self.call(arm, acc, &reviser_prompt(prompt, &first, &critique)).await
            }
            Strategy::Cascade => {
                let first = self.call(arm, acc, prompt).await?;
                // Only what can be seen without the expected answer.
                if format_ok(&task.grader, &first) {
                    Ok(first)
                } else {
                    self.call(arm, acc, &retry_prompt(prompt)).await
                }
            }
        }
    }

    /// One trial. The record is `None` when nothing was sent for it.
    async fn trial(&mut self, arm: &Arm, task: &Task, number: u32) -> (Option<Trial>, Option<Stop>) {
        let t = Trial {
            format: TRIAL_FORMAT,
            category: task.category.into(),
            prompt_sha256: Sha256::digest(task.prompt.as_bytes()).iter().map(|b| format!("{:02x}", b)).collect(),
            arm: arm.label.into(),
            task_id: task.id.into(),
            trial: number,
            usage_reported: true,
            cache_reported: true,
            ..Trial::default()
        };
        let held_before = store::spent_usd(&self.db, self.money.id()).ok();
        let mut acc = Acc { t, reserved: 0, held_before };
        let started = Instant::now();
        let reply = self.reply(arm, &mut acc, task).await;
        let mut t = acc.t;
        let stop = match reply {
            Ok(text) => {
                let g = grade(&task.grader, &text, &self.verifier).await;
                t.outcome = match g.outcome {
                    Outcome::Passed => "passed",
                    Outcome::Failed => "failed",
                    Outcome::NotGraded => "not_graded",
                }
                .into();
                t.reason = g.reason;
                t.malformed = g.malformed;
                t.reply_sha256 = Sha256::digest(text.as_bytes()).iter().map(|b| format!("{:02x}", b)).collect();
                t.excerpt = clip(&redacted(&clip(&text, MAX_REPLY_BYTES)), MAX_EXCERPT_BYTES);
                None
            }
            Err(CallFail::Declined(why)) => {
                t.outcome = "declined".into();
                t.reason = why;
                None
            }
            Err(CallFail::Error(why)) => {
                t.outcome = "error".into();
                t.reason = why;
                None
            }
            Err(CallFail::Stop(stop)) => {
                t.outcome = "stopped".into();
                t.reason = "The run stopped during this trial.".into();
                Some(stop)
            }
        };
        t.ms = (started.elapsed().as_secs_f64() * 1000.0).round();
        ((t.calls > 0 || stop.is_none()).then_some(t), stop)
    }

    async fn run(&mut self) -> Result<Option<Stop>, anyhow::Error> {
        let tasks = tasks::tasks();
        let arms = self.plan.arms.clone();
        let mut failed_in_row = [0u32; 2];
        for number in 1..=self.plan.trials {
            for (i, task) in tasks.iter().enumerate() {
                // A and B alternate, and take turns going first.
                let order = if (number as usize + i) % 2 == 0 { [0, 1] } else { [1, 0] };
                for j in order {
                    let arm = &arms[j];
                    let (trial, stop) = self.trial(arm, task, number).await;
                    if let Some(t) = trial {
                        store::insert_trial(&self.db, &self.run_id, &t, self.tokens_used)?;
                        match t.outcome.as_str() {
                            "error" => failed_in_row[j] += 1,
                            "passed" | "failed" | "not_graded" => failed_in_row[j] = 0,
                            _ => {}
                        }
                        if failed_in_row[j] >= MAX_ERRORS_IN_ROW {
                            return Ok(Some(Stop::new(
                                "stopped_errors",
                                format!(
                                    "{MAX_ERRORS_IN_ROW} trials in a row failed in arm {}. Last reason: {}",
                                    arm.label, t.reason
                                ),
                            )));
                        }
                    }
                    if stop.is_some() {
                        return Ok(stop);
                    }
                }
            }
        }
        Ok(None)
    }
}

/// Majority of the parsed answers (not of the raw text); ties go to the
/// earliest. Replies with no readable answer do not vote.
pub(crate) fn vote(task: &Task, samples: Vec<String>) -> String {
    let keys: Vec<Option<String>> = samples.iter().map(|s| answer_key(&task.grader, s)).collect();
    let mut best = (0usize, 0usize);
    for (i, key) in keys.iter().enumerate() {
        let count = key.as_ref().map_or(0, |k| keys.iter().flatten().filter(|x| *x == k).count());
        if count > best.1 {
            best = (i, count);
        }
    }
    samples.into_iter().nth(best.0).unwrap_or_default()
}

/// Start the job. Returns at once with the run id and the job's handle.
pub fn launch(
    db: &Database,
    vault: &SecretVault,
    plan: Plan,
    actor: &str,
    verifier: Verifier,
) -> Result<(String, JoinHandle<()>), Refused> {
    let internal = |e: anyhow::Error| Refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    // Before anything is stored or sent.
    let budget = budget::check(plan.budget_usd, plan.destination().is_paid())?;
    let limits = RunLimits::from_env().map_err(|e| Refused(e.status(), e.to_string()))?;
    let money = budget::whole_run(actor, budget);
    let key = db_key(db);
    let run_id = format!("eval_{}", uuid::Uuid::new_v4().simple());
    let (tx, rx) = watch::channel(false);
    let total = tasks::tasks().len() as i64 * 2 * i64::from(plan.trials);
    let provenance = json!({
        "provider": plan.provider,
        "model_id": plan.model_id,
        "endpoint_kind": plan.endpoint_kind(),
        "privacy_class": plan.privacy_class,
        "changed": plan.changed,
        "arms": plan.arms,
        "trials": plan.trials,
        "token_cap": plan.token_cap,
        "budget_usd": budget,
        // The spending ledger's rows of this run carry this id.
        "spend_run_id": money.id(),
        "app_version": env!("CARGO_PKG_VERSION"),
        "suite": tasks::SUITE_NAME,
        "suite_version": tasks::SUITE_VERSION,
        "suite_hash": tasks::suite_hash(),
        "grader_version": tasks::GRADER_VERSION,
        "os": std::env::consts::OS,
        "started_at": Utc::now().to_rfc3339(),
    });
    {
        let mut reg = registry();
        if reg.contains_key(&key) {
            return Err(Refused(StatusCode::CONFLICT, "A run is already going. Wait for it to finish or cancel it.".into()));
        }
        store::insert_run(db, &run_id, total, &provenance).map_err(internal)?;
        reg.insert(key.clone(), Active { run_id: run_id.clone(), cancel: tx });
    }
    let what = json!({ "run_id": run_id, "provider": plan.provider, "model_id": plan.model_id, "changed": plan.changed });
    audit(db, actor, "eval_start", &what, "ok");
    let slot = Slot(key, run_id.clone());
    let mut job = Job {
        db: db.clone(),
        vault: vault.clone(),
        plan,
        verifier,
        run_id: run_id.clone(),
        actor: actor.to_string(),
        limits,
        money,
        cancel: rx,
        tokens_used: 0,
        served: BTreeSet::new(),
    };
    let handle = tokio::spawn(async move {
        let _slot = slot;
        let (status, message) = match AssertUnwindSafe(job.run()).catch_unwind().await {
            Ok(Ok(None)) => ("done", None),
            Ok(Ok(Some(stop))) => (stop.status, Some(stop.message)),
            Ok(Err(e)) => ("failed", Some(format!("The run could not be saved: {e}"))),
            Err(_) => ("failed", Some("The run stopped because of an internal error".to_string())),
        };
        let served: Vec<String> = job.served.iter().cloned().collect();
        if let Err(e) =
            store::finish_run(&job.db, &job.run_id, status, message.as_deref(), job.tokens_used, &served)
        {
            tracing::warn!(error = %e, "could not record the end of an eval run");
        }
        audit(&job.db, &job.actor, "eval_finish", &json!({ "run_id": job.run_id }), status);
    });
    Ok((run_id, handle))
}

pub(crate) fn audit_cancel(db: &Database, actor: &str, run_id: &str) {
    audit(db, actor, "eval_cancel", &json!({ "run_id": run_id }), "ok");
}
