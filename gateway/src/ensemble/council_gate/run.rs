//! One review: the checks before each send, the three calls, the result.

use super::*;
use crate::model_picker::ALLOW_PAID_KEY;
use crate::providers::{classify_host, destination, GenerationMetrics, HostClass};

const REASON_CHARS: usize = 300;
const RESERVED_LABEL: &str = "reserved, not confirmed";
/// What a local engine may hold when it does not say: the smallest common default.
const UNSAID_CONTEXT: i64 = 4_096;
/// Characters per token at the very most. English and code are three to four.
const CHARS_PER_TOKEN_AT_MOST: usize = 8;

/// What is being reviewed, as far as the privacy level depends on it.
pub(super) enum Work {
    /// Text sent with the request.
    Typed,
    /// An OpenSpec change; its chat has a privacy class.
    Change { chat_id: String },
}

pub(super) struct Job {
    pub submission: String,
    pub submission_sha256: String,
    pub change_id: Option<String>,
    pub work: Work,
    /// The class the request asked for, if it named one.
    pub requested: Option<String>,
    pub allow_paid: bool,
    pub reviewers: Vec<ReviewerSpec>,
    pub budget: CouncilBudget,
}

/// The level that applies now: the stricter of the chat's class and the
/// request's, and Local Only while the lock is on.
pub(super) fn level(db: &Database, work: &Work, requested: Option<&str>) -> String {
    joined(crate::privacy::effective, db, work, requested)
}

fn joined(
    join: fn(&Database, &[&str]) -> String,
    db: &Database,
    work: &Work,
    requested: Option<&str>,
) -> String {
    let local = crate::privacy::LOCAL_ONLY;
    match work {
        Work::Typed => join(db, &[requested.unwrap_or(local)]),
        Work::Change { chat_id } => match db.get_session(chat_id).ok().flatten() {
            Some(chat) => {
                let own = chat.privacy_class.as_str();
                join(db, &[own, requested.unwrap_or(own)])
            }
            None => join(db, &[local]),
        },
    }
}

pub(super) enum Refusal {
    /// `airplane`: Airplane Mode is why the level is Local Only.
    Level { class: String, provider: String, airplane: bool },
    Paid { provider: String },
}

impl Refusal {
    /// Said when nothing has been sent.
    pub(super) fn response(&self) -> Response {
        match self {
            Refusal::Level { provider, airplane: true, .. } => json_error(
                StatusCode::FORBIDDEN,
                &format!("Airplane Mode is on, so the {provider} reviewer can't be used. Nothing was sent."),
            ),
            Refusal::Level { class, provider, .. } => {
                let set_to = match class.as_str() {
                    "local_only" => "Local Only",
                    "fleet" => "your own machines only",
                    _ => "self-hosted only",
                };
                json_error(
                    StatusCode::FORBIDDEN,
                    &format!("This work is set to {set_to}, so the {provider} reviewer can't be used. Nothing was sent."),
                )
            }
            Refusal::Paid { provider } => json_error(
                StatusCode::CONFLICT,
                &format!(
                    "The {provider} reviewer is paid or third-party. It needs allow_paid in this request and paid models allowed in the model settings. Nothing was sent."
                ),
            ),
        }
    }

    /// Said when an earlier reviewer had already been sent the text.
    fn stopped(&self) -> String {
        match self {
            Refusal::Level { airplane: true, .. } => "stopped: Airplane Mode was turned on".into(),
            Refusal::Level { class, .. } if class == crate::privacy::LOCAL_ONLY => {
                "stopped: Local Only was turned on".into()
            }
            Refusal::Level { class, provider, .. } => {
                format!("stopped: the privacy level became {class}, which does not allow the {provider} reviewer")
            }
            Refusal::Paid { .. } => "stopped: paid models were turned off".into(),
        }
    }
}

/// May this reviewer be sent the text right now? Returns the class to send
/// with. Asked again before every send.
// Later: becomes `providers::privacy_refusal_at` with the waiting privacy part.
pub(super) fn may_send(
    db: &Database,
    work: &Work,
    requested: Option<&str>,
    allow_paid: bool,
    spec: &ReviewerSpec,
) -> Result<String, Refusal> {
    let class = level(db, work, requested);
    let third_party = is_third_party_api(&spec.provider);
    let leaves = destination(&spec.provider, spec.endpoint.as_deref()).is_paid();
    let bars = |class: &str| {
        (class == crate::privacy::LOCAL_ONLY && (third_party || leaves)) || (class != crate::privacy::API_OK && leaves)
    };
    if bars(&class) {
        // The work's own level says why where it would refuse by itself.
        let own = joined(crate::privacy::to_save, db, work, requested);
        let airplane = !bars(&own) && crate::privacy::lock_source(db) == Some(crate::privacy::AIRPLANE);
        let class = if bars(&own) { own } else { class };
        return Err(Refusal::Level { class, provider: spec.provider.clone(), airplane });
    }
    let owner_allows = || matches!(db.get_setting(ALLOW_PAID_KEY), Ok(Some((v, _))) if v == json!(true));
    if (third_party || leaves) && !(allow_paid && owner_allows()) {
        return Err(Refusal::Paid { provider: spec.provider.clone() });
    }
    Ok(class)
}

fn request(job: &Job, lens: CouncilLens, spec: &ReviewerSpec, class: &str, context: Option<usize>) -> GenerationRequest {
    GenerationRequest {
        provider: spec.provider.clone(),
        model_id: spec.model_id.clone(),
        endpoint: spec.endpoint.clone(),
        privacy_class: class.to_string(),
        // A level with no "answer first" preamble: the reply is JSON only.
        explanation_level: "Review".into(),
        messages: vec![
            ChatMessage { role: "system".into(), content: lens.rubric().into() },
            ChatMessage { role: "user".into(), content: text::quoted(&job.submission, lens.as_str()) },
        ],
        temperature: 0.0,
        max_tokens: job.budget.max_tokens_per_reviewer as u32,
        context_limit: context.map_or(16_384, |c| c as i64),
    }
}

/// The context a local engine says it has loaded. Only llama-server style
/// engines on this computer say. `None`: not known.
async fn loaded_context(spec: &ReviewerSpec) -> Option<usize> {
    if !matches!(spec.provider.as_str(), "llamacpp" | "basalt" | "magnitude") {
        return None;
    }
    let base = spec.endpoint.clone().or_else(|| crate::providers::default_local_endpoint(&spec.provider))?;
    crate::local_engines::adapter::probe_live_http_engine(&spec.provider, &base).await.ok()?.loaded_ctx
}

/// Refuse, before anything is sent, a submission a reviewer has no room for.
fn check_room(job: &Job, contexts: &[Option<usize>]) -> Result<(), String> {
    let history = crate::providers::replay::ReplayHistory::default();
    for ((lens, spec), context) in LOCKED_LENSES.iter().zip(&job.reviewers).zip(contexts) {
        let mut limit = job.budget.max_input_tokens_per_reviewer;
        let mut why = format!("the input limit of {limit} tokens");
        if let Some(ctx) = *context {
            let room = ctx.saturating_sub(job.budget.max_tokens_per_reviewer);
            if room < limit {
                limit = room;
                why = format!("the engine's context of {ctx} tokens, less the reply");
            }
        }
        let mut req = request(job, *lens, spec, crate::privacy::LOCAL_ONLY, *context);
        let bound = crate::providers::input_token_bound(&req, &history);
        if bound <= limit as i64 {
            continue;
        }
        req.messages[1].content = text::quoted("", lens.as_str());
        let around = crate::providers::input_token_bound(&req, &history);
        // The bound counts one token for every two bytes.
        let fits = (limit as i64 - around).max(0) * 2;
        return Err(format!(
            "This is too long for the {} reviewer: about {fits} bytes of text fit ({why}), and this is {} bytes.",
            lens.as_str(),
            job.submission.len()
        ));
    }
    Ok(())
}

fn plain_reason(text: &str) -> String {
    let known = crate::sandbox::secret_values();
    sanitize_persisted_text(&crate::sandbox::redact_known(text, &known), REASON_CHARS)
}

fn round(usd: f64) -> f64 {
    (usd * 1_000_000.0).round() / 1_000_000.0
}

/// A vote with nothing sent: it cost nothing and used nothing.
fn unsent(lens: CouncilLens, spec: &ReviewerSpec, reason: String) -> CouncilVoteResult {
    CouncilVoteResult {
        lens,
        provider: spec.provider.clone(),
        model_id: spec.model_id.clone(),
        model_answered: None,
        score: None,
        tokens_used: Some(0),
        cost_usd: Some(0.0),
        cost_label: "not sent".into(),
        critical_blockers: Vec::new(),
        rationale: String::new(),
        reason: Some(reason),
    }
}

/// Every call has input, so a count of 0 is no count.
fn tokens(m: &GenerationMetrics) -> Option<usize> {
    (m.usage_reported && m.input_tokens > 0).then(|| (m.input_tokens + m.output_tokens.max(0)) as usize)
}

fn cost_label(paid: bool, m: &GenerationMetrics) -> &'static str {
    if !paid {
        "free"
    } else if m.cost_source == "declined_may_not_be_billed" {
        "estimated, may not be billed"
    } else if m.cost_source == "declined_usage_not_reported_may_not_be_billed" {
        "reserved, may not be billed"
    } else if !m.usage_reported {
        RESERVED_LABEL
    } else if m.cost_source == "openrouter_billed" {
        "reported by the provider"
    } else if m.cost_source.ends_with("unconfirmed") {
        "estimated, not confirmed"
    } else {
        "estimated from the price list"
    }
}

/// The fewest tokens `text` can be. A long run of one character is counted as
/// four, since a tokenizer may pack it into one token.
pub(super) fn fewest_tokens(text: &str) -> usize {
    let (mut chars, mut last, mut run) = (0, None, 0);
    for c in text.chars() {
        run = if Some(c) == last { run + 1 } else { 1 };
        last = Some(c);
        if run <= 4 {
            chars += 1;
        }
    }
    chars / CHARS_PER_TOKEN_AT_MOST
}

/// Who answered a completed vote, for the independence check.
struct Seen {
    model: Option<String>,
    server: Option<(String, u16)>,
    /// The engine answers with the model asked for, so one server can hold
    /// several. Others may ignore the name.
    keeps_names: bool,
}

/// One name however it is written: no vendor or folder prefix, no `:latest`.
fn model_name(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    let last = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    last.strip_suffix(":latest").unwrap_or(last).to_string()
}

/// Host and port of a server that is the owner's own. Every spelling of this
/// computer is one host.
pub(super) fn server(spec: &ReviewerSpec) -> Option<(String, u16)> {
    if destination(&spec.provider, spec.endpoint.as_deref()).is_paid() {
        return None;
    }
    let base = spec.endpoint.clone().or_else(|| crate::providers::default_local_endpoint(&spec.provider))?;
    let url = crate::providers::parse_endpoint(&base).ok()?;
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let here = classify_host(&host) == HostClass::Loopback || host == "localhost" || host.ends_with(".localhost");
    let host = if here { "this computer".to_string() } else { host };
    Some((host, url.port_or_known_default()?))
}

fn pairs(seen: &[Seen]) -> impl Iterator<Item = (&Seen, &Seen)> {
    seen.iter().enumerate().flat_map(move |(i, a)| seen[i + 1..].iter().map(move |b| (a, b)))
}

fn share_a_server(a: &Seen, b: &Seen) -> bool {
    a.server.is_some() && a.server == b.server
}

/// What the engines' own reports show.
fn independence(seen: &[Seen]) -> &'static str {
    let one_model = |(a, b): (&Seen, &Seen)| {
        (a.model.is_some() && a.model == b.model) || (share_a_server(a, b) && !(a.keeps_names && b.keeps_names))
    };
    if pairs(seen).any(one_model) {
        "not_shown"
    } else if seen.len() < LOCKED_LENSES.len() || seen.iter().any(|s| s.model.is_none()) {
        "unknown"
    } else if pairs(seen).any(|(a, b)| share_a_server(a, b)) {
        "different_models_same_server"
    } else {
        "shown"
    }
}

const STOPPED_BY_OWNER: &str = "stopped: you stopped this review";

/// Send the submission to the three reviewers. An error response means
/// nothing was sent. `stop` turning true ends the review, also during a call.
pub(super) async fn run(
    state: &AppState,
    principal: &str,
    job: Job,
    review_id: &str,
    created_at: i64,
    mut stop: tokio::sync::watch::Receiver<bool>,
) -> Result<CouncilDecision, Response> {
    let budget = &job.budget;
    let mut contexts = Vec::with_capacity(job.reviewers.len());
    for spec in &job.reviewers {
        contexts.push(loaded_context(spec).await);
    }
    check_room(&job, &contexts).map_err(|why| json_error(StatusCode::BAD_REQUEST, &why))?;

    let limits = match crate::spend::RunLimits::from_env() {
        Ok(l) => l.lowered(Some(budget.max_total_cost_usd), Some(LOCKED_LENSES.len() as u32)),
        Err(e) => return Err((e.status(), Json(e.to_json())).into_response()),
    };
    let spend_run = crate::spend::Run::start(principal, limits);
    // What the egress gate sends in place of the text.
    let sent_text = crate::sandbox::redact_known(&job.submission, &crate::sandbox::secret_values());
    let fewest = fewest_tokens(&sent_text);
    let mut may_be_cut = Vec::new();

    let mut votes: Vec<CouncilVoteResult> = Vec::with_capacity(LOCKED_LENSES.len());
    let mut blocking = Vec::new();
    let mut seen = Vec::new();
    let mut total_cost = 0.0;
    let mut any_sent = false;
    let mut stopped: Option<String> = None;

    for ((lens, spec), context) in LOCKED_LENSES.iter().zip(&job.reviewers).zip(&contexts) {
        let lens = *lens;
        if stopped.is_none() && *stop.borrow() {
            blocking.push(STOPPED_BY_OWNER.to_string());
            stopped = Some(STOPPED_BY_OWNER.to_string());
        }
        if let Some(why) = &stopped {
            votes.push(unsent(lens, spec, why.clone()));
            continue;
        }
        if total_cost >= budget.max_total_cost_usd {
            let why = "The cost limit for this review was reached.".to_string();
            blocking.push(format!("{}: {why}", lens.as_str()));
            votes.push(unsent(lens, spec, why));
            continue;
        }
        // Asked before the reservation and the send. The address lookup and the
        // engine's model question still come after it, so a change made in
        // that moment is not seen; closing that belongs in dispatch, later.
        let class = match may_send(&state.db, &job.work, job.requested.as_deref(), job.allow_paid, spec) {
            Ok(class) => class,
            Err(refusal) if !any_sent => return Err(refusal.response()),
            Err(refusal) => {
                let why = refusal.stopped();
                tracing::warn!(lens = lens.as_str(), reason = %why, "council review stopped");
                blocking.push(why.clone());
                votes.push(unsent(lens, spec, why.clone()));
                stopped = Some(why);
                continue;
            }
        };
        let gen_req = request(&job, lens, spec, &class, *context);
        let permit = match crate::spend::reserve(&state.db, &spend_run, &gen_req) {
            Ok(p) => p,
            Err(e) => {
                let why = plain_reason(e.to_json()["error"].as_str().unwrap_or("The spend limit refused this call."));
                tracing::warn!(lens = lens.as_str(), reason = %why, "council reviewer refused by the spend limit");
                blocking.push(format!("{}: {why}", lens.as_str()));
                votes.push(unsent(lens, spec, why));
                continue;
            }
        };

        let paid = destination(&spec.provider, spec.endpoint.as_deref()).is_paid();
        let (was_warm, cold) = state.warm_pool.ensure_warm(&spec.provider, &spec.model_id);
        // A stop drops the call, as a closed connection would.
        let reply = tokio::select! {
            biased;
            // `with_stop`: the owner can stop it, so a local answer may take longer.
            reply = crate::providers::net::with_stop(generate_completion(&gen_req, &permit, &state.vault, was_warm, cold)) => Some(reply),
            // Any stop not yet marked seen, also one sent since the check above;
            // `borrow` does not mark it.
            _ = async { if stop.changed().await.is_err() { std::future::pending::<()>().await } } => None,
        };
        any_sent |= permit.was_sent();
        if permit.was_sent()
            && context.is_none()
            && is_local_engine(&spec.provider)
            && !paid
            && crate::providers::input_token_bound(&gen_req, &Default::default()) + i64::from(gen_req.max_tokens)
                > UNSAID_CONTEXT
        {
            may_be_cut.push(lens.as_str());
        }
        let Some(reply) = reply else {
            let mut vote = unsent(lens, spec, STOPPED_BY_OWNER.to_string());
            if permit.was_sent() {
                let reserved = if paid { permit.reserved_usd() } else { 0.0 };
                total_cost += reserved;
                vote.tokens_used = None;
                vote.cost_usd = Some(round(reserved));
                vote.cost_label = if paid { RESERVED_LABEL } else { "free" }.into();
            }
            blocking.push(STOPPED_BY_OWNER.to_string());
            stopped = Some(STOPPED_BY_OWNER.to_string());
            votes.push(vote);
            continue;
        };
        match reply {
            Ok(mut resp) => {
                let cost = permit.settle(&mut resp.metrics);
                let _ = state.db.record_usage(&usage_row(&resp));
                total_cost += cost;
                let mut vote = unsent(lens, spec, String::new());
                vote.model_answered = resp.metrics.model_answered.clone();
                vote.tokens_used = tokens(&resp.metrics);
                vote.cost_usd = Some(round(cost));
                vote.cost_label = cost_label(paid, &resp.metrics).into();
                vote.reason = None;
                if resp.metrics.usage_reported {
                    let (input, output) = (resp.metrics.input_tokens.max(0), resp.metrics.output_tokens.max(0));
                    if input == 0 {
                        // No count: said, not refused.
                        if fewest > 0 && may_be_cut.last() != Some(&lens.as_str()) {
                            may_be_cut.push(lens.as_str());
                        }
                    } else if (input as usize) < fewest {
                        blocking.push(format!(
                            "{}: the engine counted {input} input tokens and this text has at least {fewest}, so it may have read only part of it",
                            lens.as_str()
                        ));
                    }
                    if input as usize > budget.max_input_tokens_per_reviewer {
                        blocking.push(format!("{}: the input was {input} tokens, over the limit", lens.as_str()));
                    }
                    if output as usize > budget.max_tokens_per_reviewer {
                        blocking.push(format!("{}: the reply was {output} tokens, over the limit", lens.as_str()));
                    }
                }
                match parse_lens_verdict(&resp.text) {
                    Ok(payload) => {
                        seen.push(Seen {
                            model: resp.metrics.model_answered.as_deref().map(model_name),
                            server: server(spec),
                            keeps_names: spec.provider == "ollama",
                        });
                        if payload.score < MIN_PASS_SCORE {
                            blocking.push(format!(
                                "{}: score {} is below minimum {}",
                                lens.as_str(),
                                payload.score,
                                MIN_PASS_SCORE
                            ));
                        }
                        if !payload.critical_blockers.is_empty() {
                            blocking.push(format!(
                                "{}: {} critical blocker(s)",
                                lens.as_str(),
                                payload.critical_blockers.len()
                            ));
                        }
                        vote.score = Some(payload.score);
                        vote.critical_blockers = payload
                            .critical_blockers
                            .into_iter()
                            .take(MAX_CRITICAL_BLOCKERS)
                            .map(|b| sanitize_persisted_text(&b, MAX_BLOCKER_CHARS))
                            .collect();
                        vote.rationale = sanitize_persisted_text(&payload.rationale, MAX_RATIONALE_CHARS);
                    }
                    Err(why) => {
                        tracing::warn!(lens = lens.as_str(), reason = why, "council reply not usable");
                        blocking.push(format!("{}: {why}", lens.as_str()));
                        vote.reason = Some(why.into());
                    }
                }
                votes.push(vote);
            }
            Err(e) => {
                let mut vote = unsent(lens, spec, String::new());
                let why = match e.downcast::<Declined>() {
                    Ok(mut declined) => {
                        let cost = permit.settle_declined(&mut declined.metrics);
                        let _ = state.db.record_usage(&declined.usage_record("council-gate"));
                        total_cost += cost;
                        vote.model_answered = declined.metrics.model_answered.clone();
                        vote.tokens_used = tokens(&declined.metrics);
                        vote.cost_usd = Some(round(cost));
                        vote.cost_label = cost_label(paid, &declined.metrics).into();
                        plain_reason(&declined.message())
                    }
                    Err(e) => {
                        if permit.was_sent() {
                            let reserved = if paid { permit.reserved_usd() } else { 0.0 };
                            total_cost += reserved;
                            vote.tokens_used = None;
                            vote.cost_usd = Some(round(reserved));
                            vote.cost_label = if paid { RESERVED_LABEL } else { "free" }.into();
                        }
                        plain_reason(&format!("The reviewer did not answer: {e:#}"))
                    }
                };
                tracing::warn!(lens = lens.as_str(), reason = %why, "council reviewer failed");
                blocking.push(format!("{}: {why}", lens.as_str()));
                vote.reason = Some(why);
                votes.push(vote);
            }
        }
    }

    if total_cost > budget.max_total_cost_usd {
        blocking.push(format!(
            "total_cost_usd {:.6} exceeds budget cap {:.6}",
            total_cost, budget.max_total_cost_usd
        ));
    }

    let independence = independence(&seen);
    let approved = seen.len() == LOCKED_LENSES.len() && blocking.is_empty();
    let mut notes = vec![advice_note(job.change_id.is_some()).to_string()];
    if independence == "different_models_same_server" {
        let all_on_one = pairs(&seen).all(|(a, b)| share_a_server(a, b));
        let how_many = if all_on_one { "all" } else { "two of them" };
        notes.push(format!("Three different models answered, {how_many} on one server"));
    } else if approved && independence != "shown" {
        notes.push("Approved, but it is not shown that three different models answered.".into());
    }
    if any_sent && sent_text != job.submission {
        notes.push("Parts that look like secrets were hidden from the reviewers".into());
    }
    for lens in may_be_cut {
        notes.push(format!(
            "The {lens} reviewer's engine did not say how much of the text it could read. It may have read only part of this one."
        ));
    }
    // A sum with a part missing is not a total.
    let total_tokens = votes.iter().try_fold(0usize, |sum, v| v.tokens_used.map(|t| sum.saturating_add(t)));
    let held = |label: &str| label.ends_with("not confirmed") || label.starts_with("reserved");
    let cost_label = if votes.iter().any(|v| held(&v.cost_label)) {
        "includes money not confirmed"
    } else if votes.iter().any(|v| v.cost_usd.is_some_and(|c| c > 0.0)) {
        "estimated or reported"
    } else {
        "free"
    };
    let status = if stopped.is_some() {
        "stopped"
    } else if approved {
        "approved"
    } else {
        "not_approved"
    };
    Ok(CouncilDecision {
        review_id: review_id.to_string(),
        status: status.into(),
        submission_sha256: job.submission_sha256,
        openspec_change_id: job.change_id,
        approved,
        stopped,
        independent_models: independence == "shown",
        independence: independence.into(),
        fresh_context_per_lens: true,
        total_tokens,
        total_cost_usd: Some(round(total_cost)),
        cost_label: cost_label.into(),
        created_at,
        // Usable for this long after it finished.
        expires_at: Utc::now().timestamp() + budget.ttl_secs,
        consumed_at: None,
        consumed_by: None,
        blocking_reasons: blocking,
        notes,
        votes,
    })
}
