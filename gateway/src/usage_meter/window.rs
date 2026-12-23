//! The context window, only where it is really known: what a local engine
//! says it has loaded, or a limit the catalogue states. Read only; asks
//! engines on this computer and no one else.

use super::{Source, Value, TOKENS};
use crate::model_picker::gather::Engines;
use crate::pricing::PricingRegistry;
use crate::providers::is_local_engine;

/// What is known about the window besides what the request named.
#[derive(Debug, Default, Clone)]
pub struct Windows {
    pub engine: Option<Value>,
    pub catalogue: Option<Value>,
}

/// The window the engine says it has for `model`, or the one TOOL started it
/// with. `None` when the engine does not answer or does not say.
pub async fn engine_window(engines: &Engines, provider: &str, model: &str) -> Option<u64> {
    let file = |s: &str| s.rsplit(['/', '\\']).next().unwrap_or(s).to_string();
    let (engine, root) = match provider {
        "ollama" => ("ollama", &engines.ollama),
        "llamacpp" => {
            let hosted = crate::engine_host::running(engines.host.as_ref()).filter(|r| r.model_id == file(model));
            if hosted.is_some() {
                let host = crate::engine_host::handle(engines.host.as_ref());
                let status = tokio::time::timeout(engines.probe_timeout, host.status()).await.ok()?;
                let started_with = status.run.and_then(|r| r.settings.context).map(u64::from);
                return status.metrics.context_per_slot.or(started_with);
            }
            ("llamacpp", &engines.llamacpp)
        }
        _ => return None,
    };
    let residency = crate::runtime::residency::global_warm_residency_manager();
    let probe = residency.probe_engine_residency(engine, root, None);
    let found = tokio::time::timeout(engines.probe_timeout, probe).await.ok()?.ok()?;
    found
        .resident_models
        .iter()
        .find(|r| match engine {
            "ollama" => r.model_id == model || r.model_id == format!("{model}:latest"),
            _ => file(&r.model_id) == file(model),
        })
        .and_then(|r| r.loaded_ctx)
        .map(|n| n as u64)
        .filter(|n| *n > 0)
}

/// A limit the catalogue states for this very model of a paid provider.
pub fn catalogue_window(pricing: &PricingRegistry, provider: &str, model: &str, at: &str) -> Option<Value> {
    if is_local_engine(provider) || provider == "local_builtin" {
        return None;
    }
    let prefix = provider.replace('_', "-");
    let entry = pricing.lookup(&prefix, model)?;
    let vendor = match provider {
        "gemini" => "google",
        "claude" => "anthropic",
        _ => prefix.as_str(),
    };
    // The lookup also matches by name alone, across providers: not taken.
    let same = entry.model_id == model || entry.model_id == format!("{vendor}/{model}");
    // The live catalogue fills in 128,000 when a model states no window.
    let filled_in = entry.source == "openrouter_live_catalog" && entry.context_length == 128_000;
    (same && !filled_in && entry.context_length > 0 && entry.source != "local_zero_cost")
        .then(|| Value::estimated(entry.context_length as f64, Source::PriceTable, at, TOKENS))
}
