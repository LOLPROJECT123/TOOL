//! The engine's own timings for one reply (#145): how fast it read the prompt
//! and how fast it wrote. llama.cpp's server sends them as `timings`, in
//! milliseconds, in its chat answer and on the last part of a stream:
//! <https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md>
//! An engine that sends no such object has no figures here.
//!
//! They stand beside TOOL's own speed (tokens over the whole wait) and never
//! replace it. They are taken only from an engine on this computer or on the
//! local network, and whole or not at all.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{destination, is_local_engine, Destination};

/// `tok_per_sec_source`: output tokens over the whole wait for the reply.
pub const WHOLE_REPLY: &str = "whole_reply";
/// `tok_per_sec_source`: the token count itself is TOOL's estimate.
pub const ESTIMATED: &str = "estimated";
/// `engine_timings.source`: the engine's own figures.
pub const ENGINE_REPORTED: &str = "engine_reported";

/// More members than this is not a timings object.
const MAX_MEMBERS: usize = 32;
/// Largest token count believed for one reply.
const MAX_TOKENS: i64 = 10_000_000;
/// Longest time believed for reading or for writing: one day.
const MAX_MS: f64 = 86_400_000.0;
/// Speeds outside these, in tokens per second, are not believed. The lower
/// limit also keeps a speed from being shown as 0.0.
const MIN_PER_SECOND: f64 = 0.1;
const MAX_READ_PER_SECOND: f64 = 1_000_000.0;
const MAX_WRITE_PER_SECOND: f64 = 100_000.0;
/// How far a speed may be from its own tokens over its own time.
const SPEED_SLACK: f64 = 0.02;
/// How far a count in `timings` may be from the same count in `usage`: an
/// engine may or may not count the token that ends a turn.
const COUNT_SLACK: i64 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineTimings {
    /// Always `engine_reported`.
    pub source: String,
    /// Prompt tokens the engine really read, without those from its cache.
    pub prompt_tokens_read: i64,
    /// Prompt tokens it took from its cache, when it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_cached: Option<i64>,
    pub prompt_ms: f64,
    /// Reading speed, tokens per second.
    pub read_tok_per_sec: f64,
    pub written_tokens: i64,
    pub write_ms: f64,
    /// Writing speed, tokens per second.
    pub write_tok_per_sec: f64,
}

/// The timings of `reply` (a whole answer, or one part of a stream), if the
/// call went to an engine of the owner's and the figures hold together.
/// `None` is "not reported".
pub fn from_reply(provider: &str, endpoint: Option<&str>, reply: &Value) -> Option<EngineTimings> {
    // A cloud provider's name stays a cloud provider, whatever its address.
    let engine = is_local_engine(provider) || provider == "openai_compat";
    let near = matches!(destination(provider, endpoint), Destination::ThisComputer | Destination::LocalNetwork);
    if !(engine && near) {
        return None;
    }
    let timings = parse(reply.get("timings")?)?;
    // Ollama's `timings` has no `cache_n`, and its `prompt_n` is the whole
    // prompt with the cached part, so it is not read as this shape.
    if provider == "ollama" && timings.prompt_tokens_cached.is_none() {
        return None;
    }
    same_reply(&timings, &reply["usage"]).then_some(timings)
}

/// For a stream: keeps the figures of the last part that has `timings`. A
/// stream that ends without one, as a stopped or cut reply does, has none.
pub fn note(seen: &mut Option<EngineTimings>, provider: &str, endpoint: Option<&str>, part: &Value) {
    if part.get("timings").is_some() {
        *seen = from_reply(provider, endpoint, part);
    }
}

fn count(v: &Value, least: i64) -> Option<i64> {
    v.as_i64().filter(|n| (least..=MAX_TOKENS).contains(n))
}

/// Tokens, time and speed of one phase, or nothing.
fn phase(n: &Value, ms: &Value, per_second: &Value, most_per_second: f64) -> Option<(i64, f64, f64)> {
    let n = count(n, 1)?;
    let ms = ms.as_f64().filter(|ms| *ms > 0.0 && *ms <= MAX_MS)?;
    let speed = per_second.as_f64().filter(|s| (MIN_PER_SECOND..=most_per_second).contains(s))?;
    let own = n as f64 / ms * 1000.0;
    ((speed - own).abs() <= own * SPEED_SLACK).then_some((n, ms, (speed * 10.0).round() / 10.0))
}

fn parse(v: &Value) -> Option<EngineTimings> {
    let t = v.as_object().filter(|t| t.len() <= MAX_MEMBERS)?;
    let field = |name: &str| t.get(name).unwrap_or(&Value::Null);
    let (read, prompt_ms, read_speed) =
        phase(field("prompt_n"), field("prompt_ms"), field("prompt_per_second"), MAX_READ_PER_SECOND)?;
    let (written, write_ms, write_speed) =
        phase(field("predicted_n"), field("predicted_ms"), field("predicted_per_second"), MAX_WRITE_PER_SECOND)?;
    let cached = match t.get("cache_n") {
        None => None,
        Some(n) => Some(count(n, 0)?),
    };
    Some(EngineTimings {
        source: ENGINE_REPORTED.into(),
        prompt_tokens_read: read,
        prompt_tokens_cached: cached,
        prompt_ms,
        read_tok_per_sec: read_speed,
        written_tokens: written,
        write_ms,
        write_tok_per_sec: write_speed,
    })
}

/// Can these timings belong to the reply `usage` counts? Each count `usage`
/// gives is checked: written tokens must equal `completion_tokens`; tokens
/// read plus cached must equal `prompt_tokens`. When `timings` gives no cache
/// count, tokens read, with any that `usage` says were cached, must not be
/// more than it: a `prompt_n` that counts cached tokens would make the reading
/// speed too high. A count `usage` does not give cannot speak against them.
fn same_reply(t: &EngineTimings, usage: &Value) -> bool {
    let given = |v: &Value| v.as_i64().filter(|n| *n >= 0);
    let written_fits = given(&usage["completion_tokens"])
        .is_none_or(|n| (t.written_tokens - n).abs() <= COUNT_SLACK);
    let cached_in_usage = given(&usage["prompt_tokens_details"]["cached_tokens"]).unwrap_or(0);
    let prompt_fits = given(&usage["prompt_tokens"]).is_none_or(|n| match t.prompt_tokens_cached {
        Some(cached) => (t.prompt_tokens_read + cached - n).abs() <= COUNT_SLACK,
        None => t.prompt_tokens_read.saturating_add(cached_in_usage) <= n.saturating_add(COUNT_SLACK),
    });
    written_fits && prompt_fits
}

#[cfg(test)]
#[path = "engine_timings_tests.rs"]
mod tests;
