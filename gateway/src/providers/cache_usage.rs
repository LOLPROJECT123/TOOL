//! Cache token accounting and cache-aware prices (#68).
//!
//! Every provider reports prompt-cache usage differently. This turns each
//! shape into one `CacheUsage` where `input_total` always counts every
//! prompt token (cached or not), so cost, context and hit rate agree.
//! A provider that says nothing about its cache is `reported: false` — the
//! UI shows "not reported", never a made-up 0 %.

use chrono::{DateTime, Datelike, Timelike, Utc, Weekday};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheUsage {
    /// All prompt tokens: uncached + cache reads + cache writes.
    pub input_total: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub reported: bool,
}

impl CacheUsage {
    pub fn uncached(&self) -> i64 {
        (self.input_total - self.cache_read - self.cache_write).max(0)
    }

    /// Share of prompt tokens read from cache, rounded to 0.001.
    pub fn hit_rate(&self) -> f64 {
        if !self.reported || self.input_total <= 0 {
            return 0.0;
        }
        ((self.cache_read as f64 / self.input_total as f64) * 1000.0).round() / 1000.0
    }
}

/// Claude Messages `usage`: `input_tokens` excludes cache reads and writes,
/// so the total is the sum of all three (Anthropic prompt-caching docs).
pub fn claude_usage(usage: &Value) -> CacheUsage {
    let input = usage["input_tokens"].as_i64().unwrap_or(0).max(0);
    let read = usage["cache_read_input_tokens"].as_i64();
    let write = usage["cache_creation_input_tokens"].as_i64();
    let (r, w) = (read.unwrap_or(0).max(0), write.unwrap_or(0).max(0));
    CacheUsage {
        input_total: input + r + w,
        cache_read: r,
        cache_write: w,
        reported: read.is_some() || write.is_some(),
    }
}

/// OpenAI-compatible `usage` (OpenAI, OpenRouter, DeepSeek, llama.cpp…):
/// `prompt_tokens` already includes cached tokens.
/// - OpenAI / OpenRouter: `prompt_tokens_details.cached_tokens`, and
///   OpenRouter `prompt_tokens_details.cache_write_tokens` when the model
///   bills cache writes.
/// - DeepSeek: `prompt_cache_hit_tokens` / `prompt_cache_miss_tokens`.
pub fn openai_compat_usage(usage: &Value, fallback_input: i64) -> CacheUsage {
    let details = &usage["prompt_tokens_details"];
    let hit = details["cached_tokens"]
        .as_i64()
        .or_else(|| usage["prompt_cache_hit_tokens"].as_i64());
    let write = details["cache_write_tokens"].as_i64();
    let miss = usage["prompt_cache_miss_tokens"].as_i64();
    let (r, w) = (hit.unwrap_or(0).max(0), write.unwrap_or(0).max(0));
    let input_total = usage["prompt_tokens"]
        .as_i64()
        .or_else(|| miss.map(|m| m.max(0) + r))
        .unwrap_or(fallback_input)
        .max(r + w);
    CacheUsage { input_total, cache_read: r, cache_write: w, reported: hit.is_some() || write.is_some() }
}

/// Gemini `usageMetadata`: `promptTokenCount` includes cached content; the
/// JSON omits `cachedContentTokenCount` when it is zero, so a present
/// `promptTokenCount` means the cache was reported.
pub fn gemini_usage(meta: &Value) -> CacheUsage {
    let prompt = meta["promptTokenCount"].as_i64();
    let read = meta["cachedContentTokenCount"].as_i64().unwrap_or(0).max(0);
    CacheUsage {
        input_total: prompt.unwrap_or(0).max(read),
        cache_read: read,
        cache_write: 0,
        reported: prompt.is_some(),
    }
}

/// USD per 1M tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rates {
    pub input: f64,
    /// 5-minute cache writes (automatic caching default TTL).
    pub cache_write: f64,
    pub cache_read: f64,
    pub output: f64,
}

const fn r(input: f64, cache_write: f64, cache_read: f64, output: f64) -> Rates {
    Rates { input, cache_write, cache_read, output }
}

/// Claude prices from the Anthropic prompt-caching pricing table (checked
/// 2026-12-19). Returns (rates, true) for a listed model, or a family
/// default with `false` for an unlisted id.
pub fn claude_rates(model_id: &str, input_total: i64) -> (Rates, bool) {
    let m = model_id.to_ascii_lowercase().replace('.', "-");
    let has = |s: &str| m.contains(s);
    let listed = if has("fable-5-2") || has("mythos-5-2") {
        Some(r(8.0, 10.0, 0.20, 40.0))
    } else if has("fable-5-1") || has("mythos-5-1") {
        Some(r(10.0, 12.5, 0.25, 50.0))
    } else if has("fable-5") || has("mythos-5") || has("mythos-preview") {
        Some(r(10.0, 12.5, 1.0, 50.0))
    } else if has("opus-5-5") {
        Some(r(4.0, 5.0, 0.20, 20.0))
    } else if has("opus-5") || has("opus-4-8") || has("opus-4-7") || has("opus-4-6") || has("opus-4-5") {
        Some(r(5.0, 6.25, 0.50, 25.0))
    } else if has("opus-4") {
        Some(r(15.0, 18.75, 1.50, 75.0))
    } else if has("sonnet-5-5") {
        Some(r(2.0, 2.5, 0.10, 10.0))
    } else if has("sonnet-5") {
        Some(r(2.0, 2.5, 0.20, 10.0))
    } else if has("sonnet-4") {
        Some(r(3.0, 3.75, 0.30, 15.0))
    } else if has("haiku-5-5") {
        // Two tiers, split at 100,000 prompt tokens.
        Some(if input_total > 100_000 { r(0.50, 0.625, 0.05, 2.50) } else { r(0.10, 0.125, 0.01, 0.50) })
    } else if has("haiku-4-5") {
        Some(r(1.0, 1.25, 0.10, 5.0))
    } else {
        None
    };
    match listed {
        Some(rates) => (rates, true),
        // Unlisted id: newest family member's price, labelled estimated.
        None if has("haiku") => (r(0.10, 0.125, 0.01, 0.50), false),
        None if has("opus") => (r(4.0, 5.0, 0.20, 20.0), false),
        None => (r(2.0, 2.5, 0.10, 10.0), false),
    }
}

/// Cost with cache reads and writes at their own prices.
pub fn cost(rates: &Rates, usage: &CacheUsage, output_tokens: i64) -> f64 {
    let c = usage.uncached() as f64 * rates.input
        + usage.cache_read as f64 * rates.cache_read
        + usage.cache_write as f64 * rates.cache_write
        + output_tokens.max(0) as f64 * rates.output;
    // `c` is in micro-dollars (rates are per 1M tokens): round to $0.000001.
    c.round() / 1_000_000.0
}

pub fn claude_cost(model_id: &str, usage: &CacheUsage, output_tokens: i64) -> (f64, &'static str) {
    let (rates, listed) = claude_rates(model_id, usage.input_total);
    let source = if listed { "reported_tokens_official_rate" } else { "estimated_family_rate" };
    (cost(&rates, usage, output_tokens), source)
}

/// DeepSeek's time-of-day prices (api-docs.deepseek.com pricing, checked
/// 2026-12-19). Peak: Mon–Fri 01:00–04:00 and 06:00–10:00 UTC. Chinese
/// public holidays are off-peak there but not known here, so a holiday is
/// priced at the peak rate (an upper bound). DeepSeek has no cache-write
/// charge. None for models not on that page.
pub fn deepseek_rates(model_id: &str, now: DateTime<Utc>) -> Option<Rates> {
    let m = model_id.to_ascii_lowercase();
    let peak = !matches!(now.weekday(), Weekday::Sat | Weekday::Sun)
        && matches!(now.hour(), 1..=3 | 6..=9);
    let (hit, miss, out) = if m.contains("flash") {
        (0.003, 0.15, 0.6)
    } else if m.contains("v4-pro") {
        (0.022, 0.66, 1.98)
    } else {
        return None;
    };
    // Every peak price on that page is exactly twice the off-peak price.
    let k = if peak { 2.0 } else { 1.0 };
    Some(r(miss * k, 0.0, hit * k, out * k))
}
