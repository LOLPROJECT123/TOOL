//! One call of a measurement, sent like any other model call, and what shows
//! that something else used the server meanwhile.

use super::report::{read_speed, Sample};
use crate::api::AppState;
use crate::db::Database;
use crate::providers::{ChatMessage, GenerationRequest};
use chrono::{DateTime, Utc};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub(super) const OUTPUT_TOKENS: u32 = 128;
/// Room left in a slot besides the prompt and the reply.
pub(super) const MARGIN_TOKENS: u64 = 128;
const LONG_CHARS: usize = 6000;
/// A shorter long prompt says nothing about reading.
const LEAST_LONG_CHARS: usize = 900;
/// English text has more than 3 characters to a token.
const CHARS_PER_TOKEN: u64 = 3;
const WATCH_EVERY: Duration = Duration::from_millis(100);
const ERROR_CAP: usize = 300;

pub(super) const SHORT_PROMPT: &str = "Name three colours.";
/// Several requests at once are measured with this one: a reply long enough to
/// give a writing speed.
pub(super) const TOGETHER_PROMPT: &str = "Write a story about a lighthouse keeper in about two hundred words.";
const PARAGRAPH: &str = "A small library opens at nine in the morning and closes at six in the evening. \
    Readers borrow books for three weeks and may renew them twice if nobody else is waiting. \
    The reading room has long tables, green lamps and a clock that runs two minutes fast. ";
const QUESTION: &str = "\nSummarise the text above in two sentences.";

pub(super) enum Halt {
    Cancelled,
    Failed(String),
}

/// Where the calls of one side go.
#[derive(Debug, Clone)]
pub(super) struct Target {
    pub base_url: String,
    pub model: String,
    pub per_slot: Option<u64>,
    /// Slots the running server says it has.
    pub slots: Option<u64>,
}

/// Characters of the long prompt for a slot of `per_slot` tokens, or `None`
/// when it is too small.
pub(super) fn long_chars(per_slot: Option<u64>) -> Option<usize> {
    let Some(per_slot) = per_slot else { return Some(LONG_CHARS) };
    let room = per_slot.saturating_sub(u64::from(OUTPUT_TOKENS) + MARGIN_TOKENS);
    let chars = usize::try_from(room.saturating_mul(CHARS_PER_TOKEN)).unwrap_or(usize::MAX).min(LONG_CHARS);
    (chars >= LEAST_LONG_CHARS).then_some(chars)
}

pub(super) const FULL_LONG_CHARS: usize = LONG_CHARS;

/// The long prompt, `chars` long.
pub(super) fn long_prompt(chars: usize) -> String {
    let body: String = PARAGRAPH.chars().cycle().take(chars.saturating_sub(QUESTION.len())).collect();
    format!("{body}{QUESTION}")
}

/// The client a measurement asks the server's figures with.
pub(super) fn metrics_client() -> Option<reqwest::Client> {
    crate::providers::endpoint_http_client(Duration::from_secs(3)).ok()
}

/// Requests the server says it is working on, and has waiting.
async fn load(client: Option<&reqwest::Client>, base_url: &str) -> Option<(f64, f64)> {
    let root = base_url.strip_suffix("/v1")?;
    let url = reqwest::Url::parse(&format!("{root}/metrics")).ok()?;
    // Our key only goes to our own running server.
    let key = crate::engine_host::key_for(&url)?;
    let text = client?.get(url).bearer_auth(key).send().await.ok()?.error_for_status().ok()?.text().await.ok()?;
    let number = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
    };
    Some((number("llamacpp:requests_processing")?, number("llamacpp:requests_deferred")?))
}

/// Calls to this server or this model in the spend ledger: those still being
/// answered that began since `gateway`, and all that began since `since`.
/// Calls of the runs in `own` are not counted. Only read.
pub(super) fn ledger(
    db: &Database,
    model: &str,
    gateway: DateTime<Utc>,
    since: DateTime<Utc>,
    own: &[String],
) -> Option<(usize, usize)> {
    let from = gateway.min(since).format("%Y-%m-%dT%H:%M:%S").to_string();
    let rows: Vec<(String, String, String, String, String)> = db
        .with_conn(|c| {
            let mut q = c.prepare(
                "SELECT provider, model_id, status, created_at, run_id FROM spend_ledger
                 WHERE status = 'reserved' OR created_at >= ?1",
            )?;
            let rows = q.query_map([from], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .ok()?;
    let (mut open, mut begun) = (0, 0);
    for (provider, id, status, at, run) in rows {
        let local = crate::providers::is_local_engine(&provider) || provider == "openai_compat";
        if !(provider == "llamacpp" || (local && id == model)) || own.contains(&run) {
            continue;
        }
        let Ok(at) = DateTime::parse_from_rfc3339(&at) else { continue };
        if status == "reserved" && at >= gateway {
            open += 1;
        }
        if at >= since {
            begun += 1;
        }
    }
    Some((open, begun))
}

/// A reply, and what the server said about other work around it.
pub(super) struct Reply {
    pub sample: Sample,
    pub busy: bool,
    pub could_tell: bool,
    /// The most requests the server said it was working on during this call.
    pub working: u64,
    pub started: Instant,
    pub ended: Instant,
    /// The ledger run of this call.
    pub run: String,
}

/// Resolves once the owner cancels.
pub(super) async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    let _ = cancel.wait_for(|c| *c).await;
}

fn short_error(e: &str) -> String {
    e.chars().take(ERROR_CAP).collect()
}

/// Send one prompt, with a reservation of its own, as any model call is sent.
/// `tag` goes first, in a system message, so that an earlier call with another
/// tag does not serve the prompt from the cache. `alongside` is how many calls
/// of this measurement are sent together, this one included: more requests at
/// the server than that are somebody else's.
pub(super) async fn call(
    state: &AppState,
    target: &Target,
    tag: &str,
    prompt: String,
    alongside: u32,
    client: Option<&reqwest::Client>,
    cancel: &mut watch::Receiver<bool>,
) -> Result<Reply, Halt> {
    let request = GenerationRequest {
        provider: "llamacpp".into(),
        model_id: target.model.clone(),
        endpoint: Some(target.base_url.clone()),
        privacy_class: "local_only".into(),
        explanation_level: "Standard".into(),
        messages: vec![
            ChatMessage { role: "system".into(), content: format!("Note {tag}.") },
            ChatMessage { role: "user".into(), content: prompt },
        ],
        temperature: 0.0,
        max_tokens: OUTPUT_TOKENS,
        context_limit: target.per_slot.and_then(|n| i64::try_from(n).ok()).unwrap_or(16384),
    };
    if *cancel.borrow() {
        return Err(Halt::Cancelled);
    }
    let before = load(client, &target.base_url).await;
    let others = f64::from(alongside.saturating_sub(1));
    let busy = AtomicBool::new(before.is_some_and(|(working, waiting)| working > others || waiting > 0.0));
    let told = AtomicBool::new(before.is_some());
    let most = AtomicU64::new(0);

    let limits = crate::spend::RunLimits::from_env().map_err(|e| Halt::Failed(short_error(&e.to_string())))?;
    let run = crate::spend::Run::start("owner", limits);
    let permit =
        crate::spend::reserve(&state.db, &run, &request).map_err(|e| Halt::Failed(short_error(&e.to_string())))?;

    let watching = async {
        loop {
            tokio::time::sleep(WATCH_EVERY).await;
            match load(client, &target.base_url).await {
                // This call and those sent with it are among them.
                Some((working, waiting)) => {
                    most.fetch_max(working as u64, SeqCst);
                    if working > f64::from(alongside) || waiting > 0.0 {
                        busy.store(true, SeqCst);
                    }
                }
                None => told.store(false, SeqCst),
            }
        }
    };
    let started = Instant::now();
    // Cancel stops it, so the server gets the longer time of such a call.
    let answer = crate::providers::net::with_stop(crate::providers::generate_completion(
        &request,
        &permit,
        &state.vault,
        true,
        0.0,
    ));
    let answered = tokio::select! {
        r = answer => r,
        _ = watching => unreachable!("the watch does not end"),
        _ = cancelled(cancel) => return Err(Halt::Cancelled),
    };
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    let mut reply =
        answered.map_err(|e| Halt::Failed(format!("The server did not answer: {}", short_error(&e.to_string()))))?;
    permit.settle(&mut reply.metrics);

    let timings = reply.metrics.engine_timings.as_ref();
    let (read, too_few) = match timings {
        Some(t) => read_speed(t.prompt_tokens_read, t.read_tok_per_sec),
        None => (None, false),
    };
    let sample = Sample {
        read,
        write: timings.map(|t| t.write_tok_per_sec),
        written: timings.map(|t| t.written_tokens),
        cached: timings.and_then(|t| t.prompt_tokens_cached),
        prompt_tokens: timings.and_then(|t| Some(t.prompt_tokens_read + t.prompt_tokens_cached?)),
        total_ms,
        too_few,
    };
    Ok(Reply {
        sample,
        busy: busy.load(SeqCst),
        could_tell: told.load(SeqCst),
        working: most.load(SeqCst),
        started,
        ended: Instant::now(),
        run: run.id().to_string(),
    })
}
