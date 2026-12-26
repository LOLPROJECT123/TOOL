use anyhow::Result;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelPricing {
    pub model_id: String,
    pub name: String,
    pub provider_hint: String,
    /// USD per 1,000,000 tokens
    pub input_per_m: f64,
    pub output_per_m: f64,
    /// None when the source does not list a cache price (#71: never
    /// invented as a multiple of the input price).
    pub cache_read_per_m: Option<f64>,
    pub cache_write_per_m: Option<f64>,
    pub reasoning_per_m: f64,
    pub context_length: i64,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PricingCatalogSnapshot {
    pub total_models: usize,
    pub last_synced_at: Option<String>,
    pub source: String,
    pub models: Vec<ModelPricing>,
}

const CATALOG_URL: &str = "https://openrouter.ai/api/v1/models";
/// Why prices are not fetched, if Airplane Mode is on. Local Only alone does
/// not stop them.
pub fn held_words(db: &crate::db::Database) -> Option<String> {
    crate::privacy::airplane_cause(db).map(|cause| crate::privacy::sentence(cause, "prices were not fetched", "fetch them"))
}

#[derive(Clone)]
pub struct PricingRegistry {
    entries: Arc<RwLock<HashMap<String, ModelPricing>>>,
    last_synced: Arc<RwLock<Option<String>>>,
    source: Arc<RwLock<String>>,
}

impl PricingRegistry {
    pub fn new_with_defaults() -> Self {
        let mut map = HashMap::new();
        for p in builtin_official_rates() {
            map.insert(p.model_id.clone(), p);
        }
        Self {
            entries: Arc::new(RwLock::new(map)),
            last_synced: Arc::new(RwLock::new(None)),
            source: Arc::new(RwLock::new("builtin_official_offline".to_string())),
        }
    }

    /// Sync live per-token pricing for 400+ models from OpenRouter's public
    /// catalog (free, no API key required; preserves offline fallback if
    /// unreachable). Nothing is fetched while Airplane Mode is on.
    pub async fn sync_unless_airplane(&self, db: &crate::db::Database) -> Result<usize> {
        self.sync_from(CATALOG_URL, db).await
    }

    async fn sync_from(&self, url: &str, db: &crate::db::Database) -> Result<usize> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?;
        // Asked right before sending.
        if let Some(why) = held_words(db) {
            anyhow::bail!(why);
        }
        let resp = client
            .get(url)
            .header("Accept", "application/json")
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            anyhow::bail!("OpenRouter pricing catalog returned HTTP {}", status);
        }
        let json: serde_json::Value = resp.json().await?;
        let data = json["data"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Unexpected OpenRouter models payload"))?;

        let mut updated = 0usize;
        {
            let mut map = self.entries.write().unwrap();
            for item in data {
                let id = match item["id"].as_str() {
                    Some(s) if !s.is_empty() => s.to_string(),
                    _ => continue,
                };
                let name = item["name"].as_str().unwrap_or(&id).to_string();
                let ctx = item["context_length"].as_i64().unwrap_or(128_000);
                let pricing = &item["pricing"];
                let prompt_per_tok = parse_price(pricing["prompt"].as_str());
                let completion_per_tok = parse_price(pricing["completion"].as_str());
                // Only what the catalog lists; a missing cache price stays
                // unknown (billed at the input price by the spend gate).
                let cache_read_per_tok = parse_price(pricing["input_cache_read"].as_str()).filter(|v| *v >= 0.0);
                let cache_write_per_tok = parse_price(pricing["input_cache_write"].as_str()).filter(|v| *v >= 0.0);
                let reasoning_per_tok = parse_price(pricing["internal_reasoning"].as_str())
                    .or(completion_per_tok);

                let (Some(in_t), Some(out_t)) = (prompt_per_tok, completion_per_tok) else {
                    continue;
                };
                if in_t < 0.0 || out_t < 0.0 {
                    continue;
                }
                let provider_hint = id.split('/').next().unwrap_or("openrouter").to_string();
                let entry = ModelPricing {
                    model_id: id.clone(),
                    name,
                    provider_hint,
                    input_per_m: round4(in_t * 1_000_000.0),
                    output_per_m: round4(out_t * 1_000_000.0),
                    cache_read_per_m: cache_read_per_tok.map(|v| round4(v * 1_000_000.0)),
                    cache_write_per_m: cache_write_per_tok.map(|v| round4(v * 1_000_000.0)),
                    reasoning_per_m: round4(reasoning_per_tok.unwrap_or(out_t) * 1_000_000.0),
                    context_length: ctx,
                    source: "openrouter_live_catalog".to_string(),
                };
                map.insert(id, entry);
                updated += 1;
            }
            // Keep builtin official direct-API entries (e.g., gemini-3.5-flash-lite)
            for p in builtin_official_rates() {
                map.entry(p.model_id.clone()).or_insert(p);
            }
        }

        *self.last_synced.write().unwrap() = Some(Utc::now().to_rfc3339());
        *self.source.write().unwrap() = "openrouter_live_catalog".to_string();
        Ok(updated)
    }

    /// Look up pricing by exact model ID, provider-prefixed ID, or bare suffix match.
    pub fn lookup(&self, provider: &str, model_id: &str) -> Option<ModelPricing> {
        let map = self.entries.read().unwrap();
        if let Some(p) = map.get(model_id) {
            return Some(p.clone());
        }
        // Try provider/model_id (e.g. google/gemini-3.5-flash-lite, openai/gpt-4.1-mini, anthropic/...)
        let prefix = match provider {
            "gemini" => "google",
            "claude" => "anthropic",
            "openai" => "openai",
            other => other,
        };
        let prefixed = format!("{}/{}", prefix, model_id);
        if let Some(p) = map.get(&prefixed) {
            return Some(p.clone());
        }
        // Strip version suffix or match suffix
        let bare = model_id.split('/').last().unwrap_or(model_id);
        if let Some(p) = map.get(bare) {
            return Some(p.clone());
        }
        for (k, v) in map.iter() {
            if k.ends_with(&format!("/{}", bare)) {
                return Some(v.clone());
            }
        }
        None
    }

    /// Compute total USD cost accounting for uncached input, cached reads, cache writes,
    /// output tokens, and thinking/reasoning tokens. Unknown cache prices
    /// count at the input price. (Spend caps use `crate::spend::prices`.)
    #[allow(dead_code)]
    pub fn estimate_cost(
        &self,
        provider: &str,
        model_id: &str,
        input_tokens: i64,
        cached_read_tokens: i64,
        cache_write_tokens: i64,
        output_tokens: i64,
        reasoning_tokens: i64,
    ) -> Option<(f64, String)> {
        if matches!(
            provider,
            "local_builtin" | "ollama" | "llamacpp" | "lmstudio" | "vllm" | "mlx" | "basalt" | "magnitude"
        ) {
            return Some((0.0, "local_zero_cost".to_string()));
        }
        let p = self.lookup(provider, model_id)?;
        let uncached_in = (input_tokens - cached_read_tokens - cache_write_tokens).max(0) as f64;
        let cost = (uncached_in * p.input_per_m
            + (cached_read_tokens.max(0) as f64) * p.cache_read_per_m.unwrap_or(p.input_per_m)
            + (cache_write_tokens.max(0) as f64) * p.cache_write_per_m.unwrap_or(p.input_per_m)
            + (output_tokens.max(0) as f64) * p.output_per_m
            + (reasoning_tokens.max(0) as f64) * p.reasoning_per_m)
            / 1_000_000.0;
        Some(((cost * 1_000_000.0).round() / 1_000_000.0, p.source))
    }

    pub fn snapshot(&self, query: Option<&str>, limit: usize) -> PricingCatalogSnapshot {
        let map = self.entries.read().unwrap();
        let q = query.map(|s| s.to_lowercase());
        let mut models: Vec<ModelPricing> = map
            .values()
            .filter(|m| {
                if let Some(ref qq) = q {
                    m.model_id.to_lowercase().contains(qq)
                        || m.name.to_lowercase().contains(qq)
                        || m.provider_hint.to_lowercase().contains(qq)
                } else {
                    true
                }
            })
            .cloned()
            .collect();
        models.sort_by(|a, b| a.model_id.cmp(&b.model_id));
        let total_models = map.len();
        if models.len() > limit {
            models.truncate(limit);
        }
        PricingCatalogSnapshot {
            total_models,
            last_synced_at: self.last_synced.read().unwrap().clone(),
            source: self.source.read().unwrap().clone(),
            models,
        }
    }
}

fn parse_price(s: Option<&str>) -> Option<f64> {
    s.and_then(|v| v.trim().parse::<f64>().ok())
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn builtin_official_rates() -> Vec<ModelPricing> {
    vec![
        ModelPricing {
            model_id: "gemini-3.5-flash-lite".into(),
            name: "Google Gemini 3.5 Flash-Lite".into(),
            provider_hint: "google".into(),
            input_per_m: 0.30,
            output_per_m: 2.50,
            cache_read_per_m: Some(0.03),
            cache_write_per_m: Some(0.30),
            reasoning_per_m: 2.50,
            context_length: 1_048_576,
            source: "official_google_rate".into(),
        },
        ModelPricing {
            model_id: "gemini-3.6-flash".into(),
            name: "Google Gemini 3.6 Flash".into(),
            provider_hint: "google".into(),
            input_per_m: 0.75,
            output_per_m: 3.75,
            cache_read_per_m: Some(0.075),
            cache_write_per_m: Some(0.75),
            reasoning_per_m: 3.75,
            context_length: 1_048_576,
            source: "official_google_rate".into(),
        },
        ModelPricing {
            model_id: "openai/gpt-4.1-mini".into(),
            name: "OpenAI GPT-4.1 Mini".into(),
            provider_hint: "openai".into(),
            input_per_m: 0.40,
            output_per_m: 1.60,
            cache_read_per_m: Some(0.10),
            cache_write_per_m: Some(0.40),
            reasoning_per_m: 1.60,
            context_length: 1_048_576,
            source: "official_openai_rate".into(),
        },
        ModelPricing {
            model_id: "openai/gpt-4.1".into(),
            name: "OpenAI GPT-4.1".into(),
            provider_hint: "openai".into(),
            input_per_m: 2.00,
            output_per_m: 8.00,
            cache_read_per_m: Some(0.50),
            cache_write_per_m: Some(2.00),
            reasoning_per_m: 8.00,
            context_length: 1_048_576,
            source: "official_openai_rate".into(),
        },
        ModelPricing {
            model_id: "anthropic/claude-sonnet-5".into(),
            name: "Anthropic Claude Sonnet 5".into(),
            provider_hint: "anthropic".into(),
            input_per_m: 3.00,
            output_per_m: 15.00,
            cache_read_per_m: Some(0.30),
            cache_write_per_m: Some(3.75),
            reasoning_per_m: 15.00,
            context_length: 200_000,
            source: "official_anthropic_rate".into(),
        },
        ModelPricing {
            model_id: "deepseek/deepseek-v4.1-flash-1214".into(),
            name: "DeepSeek V4.1 Flash".into(),
            provider_hint: "deepseek".into(),
            input_per_m: 0.14,
            output_per_m: 0.28,
            cache_read_per_m: Some(0.014),
            cache_write_per_m: Some(0.14),
            reasoning_per_m: 0.28,
            context_length: 1_000_000,
            source: "official_deepseek_rate".into(),
        },
        ModelPricing {
            model_id: "xiaomi/mimo-7b-rl".into(),
            name: "Xiaomi MiMo-7B-RL Reasoning".into(),
            provider_hint: "mimo".into(),
            input_per_m: 0.10,
            output_per_m: 0.30,
            cache_read_per_m: Some(0.025),
            cache_write_per_m: Some(0.10),
            reasoning_per_m: 0.30,
            context_length: 131_072,
            source: "official_mimo_rate".into(),
        },
        ModelPricing {
            model_id: "minimax/minimax-m3".into(),
            name: "MiniMax M3 Interleaved Thinking".into(),
            provider_hint: "minimax".into(),
            input_per_m: 0.30,
            output_per_m: 1.20,
            cache_read_per_m: Some(0.03),
            cache_write_per_m: Some(0.375),
            reasoning_per_m: 1.20,
            context_length: 1_000_000,
            source: "official_minimax_rate".into(),
        },
        ModelPricing {
            model_id: "qwen/qwen3.8-max-prime".into(),
            name: "Alibaba Qwen 3.8 Max Prime".into(),
            provider_hint: "qwen".into(),
            input_per_m: 0.40,
            output_per_m: 1.60,
            cache_read_per_m: Some(0.08),
            cache_write_per_m: Some(0.40),
            reasoning_per_m: 1.60,
            context_length: 262_144,
            source: "official_qwen_rate".into(),
        },
        ModelPricing {
            model_id: "bedrock/anthropic.claude-sonnet-5-v1:0".into(),
            name: "AWS Bedrock — Claude Sonnet 5".into(),
            provider_hint: "amazon-bedrock".into(),
            input_per_m: 3.00,
            output_per_m: 15.00,
            cache_read_per_m: Some(0.30),
            cache_write_per_m: Some(3.75),
            reasoning_per_m: 15.00,
            context_length: 200_000,
            source: "official_aws_bedrock_rate".into(),
        },
        ModelPricing {
            model_id: "azure-foundry/gpt-4.1".into(),
            name: "Azure AI Foundry — GPT-4.1 Global".into(),
            provider_hint: "azure-foundry".into(),
            input_per_m: 2.00,
            output_per_m: 8.00,
            cache_read_per_m: Some(0.50),
            cache_write_per_m: Some(2.00),
            reasoning_per_m: 8.00,
            context_length: 1_048_576,
            source: "official_azure_foundry_rate".into(),
        },
        ModelPricing {
            model_id: "databricks/llama-3.3-70b-instruct".into(),
            name: "Databricks Mosaic AI — Llama 3.3 70B".into(),
            provider_hint: "databricks".into(),
            input_per_m: 0.50,
            output_per_m: 1.50,
            cache_read_per_m: Some(0.125),
            cache_write_per_m: Some(0.50),
            reasoning_per_m: 1.50,
            context_length: 131_072,
            source: "official_databricks_rate".into(),
        },
        ModelPricing {
            model_id: "opencode/deepseek-v4.1-flash-free".into(),
            name: "OpenCode Zen — DeepSeek V4.1 Flash".into(),
            provider_hint: "opencode".into(),
            input_per_m: 0.0,
            output_per_m: 0.0,
            cache_read_per_m: Some(0.0),
            cache_write_per_m: Some(0.0),
            reasoning_per_m: 0.0,
            context_length: 262_144,
            source: "official_opencode_rate".into(),
        },
        ModelPricing {
            model_id: "basalt/qwen4-35b-a3b-nvfp4".into(),
            name: "Basalt Local (Blackwell NVFP4 / STQ)".into(),
            provider_hint: "basalt".into(),
            input_per_m: 0.0,
            output_per_m: 0.0,
            cache_read_per_m: Some(0.0),
            cache_write_per_m: Some(0.0),
            reasoning_per_m: 0.0,
            context_length: 1_000_000,
            source: "local_zero_cost".into(),
        },
        ModelPricing {
            model_id: "magnitude/gguf-vram-ram-ssd".into(),
            name: "Magnitude Local (GPU + RAM + SSD GGUF)".into(),
            provider_hint: "magnitude".into(),
            input_per_m: 0.0,
            output_per_m: 0.0,
            cache_read_per_m: Some(0.0),
            cache_write_per_m: Some(0.0),
            reasoning_per_m: 0.0,
            context_length: 262_144,
            source: "local_zero_cost".into(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn airplane_mode_fetches_no_prices() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/models", listener.local_addr().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Database::open(&dir.path().join("p.db")).unwrap();
        db.set_setting(crate::privacy::AIRPLANE_SETTING_KEY, &serde_json::json!({ "enabled": true }), true).unwrap();
        let prices = PricingRegistry::new_with_defaults();
        let why = prices.sync_from(&url, &db).await.unwrap_err();
        assert_eq!(Some(why.to_string()), held_words(&db));
        assert!(why.to_string().contains("Turn it off in Settings → Airplane Mode"), "{why}");
        assert!(listener.accept().is_err(), "a connection was made");
    }

    #[test]
    fn pricing_registry_calculates_cached_and_reasoning_costs() {
        let reg = PricingRegistry::new_with_defaults();
        let (cost, src) = reg
            .estimate_cost("gemini", "gemini-3.5-flash-lite", 1000, 500, 0, 200, 100)
            .expect("gemini-3.5-flash-lite should exist");
        assert_eq!(src, "official_google_rate");
        // 500 uncached * 0.30 + 500 cached * 0.03 + 200 out * 2.50 + 100 reason * 2.50
        // = (150 + 15 + 500 + 250) / 1_000_000 = 0.000915
        assert!((cost - 0.000915).abs() < 1e-9);
    }
}
