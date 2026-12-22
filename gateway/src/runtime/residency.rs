//! Engine-awareness + warm residency manager (issue #70).
//!
//! Probes live local loopback engines (llama.cpp `/props` + Ollama `/api/ps`) to report:
//! - Loaded vs declared context window (`ctx_mismatch_warning` when silently truncated),
//! - Quantization & KV cache dtype when reported by the engine,
//! - Resident warm models + real VRAM usage (`measured` only when engine reports bytes;
//!   `unprobed` otherwise — never fabricated),
//! - Prefix-cache hit/miss tracking (`None` ratio until real requests are observed).

use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResidentModelInfo {
    pub engine_id: String,
    pub model_id: String,
    pub loaded_ctx: Option<usize>,
    pub declared_ctx: Option<usize>,
    pub ctx_mismatch_warning: Option<String>,
    pub quant: Option<String>,
    pub kv_cache_dtype: Option<String>,
    pub vram_used_gb: Option<f64>,
    /// `"measured"` only when reported by the live engine; `"unprobed"` otherwise.
    pub vram_metric_source: String,
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrefixCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub hit_ratio: Option<f64>,
    pub metric_source: String, // "measured" when hits+misses > 0, else "unprobed"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineResidencySnapshot {
    pub engine_id: String,
    pub endpoint: String,
    pub status: String, // running | unreachable
    pub probed_at: String,
    pub resident_models: Vec<ResidentModelInfo>,
    pub prefix_cache: PrefixCacheStats,
}

#[derive(Clone, Default)]
pub struct WarmResidencyManager {
    /// Per `(engine_id, model_id)` last-seen system/prefix hash + hit/miss counts.
    prefix_state: Arc<Mutex<HashMap<String, (u64, u64, u64)>>>,
}

static GLOBAL_RESIDENCY_MANAGER: OnceLock<WarmResidencyManager> = OnceLock::new();

pub fn global_warm_residency_manager() -> &'static WarmResidencyManager {
    GLOBAL_RESIDENCY_MANAGER.get_or_init(WarmResidencyManager::default)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn fnv1a_64(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn is_loopback_http(endpoint: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(endpoint.trim()) else {
        return false;
    };
    if parsed.scheme() != "http"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return false;
    }
    matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

impl WarmResidencyManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record whether a request's prompt prefix matched the last warm prefix on `engine_id:model_id`.
    pub fn record_prefix_observation(&self, key: &str, prefix: &str) -> bool {
        let mut map = self.prefix_state.lock().unwrap();
        let h = fnv1a_64(prefix);
        let entry = map.entry(key.to_string()).or_insert((0, 0, 0));
        if entry.0 == h && (entry.1 + entry.2 > 0 || entry.0 != 0) {
            entry.1 += 1;
            true
        } else {
            entry.0 = h;
            entry.2 += 1;
            false
        }
    }

    pub fn prefix_stats(&self, engine_prefix: &str) -> PrefixCacheStats {
        let map = self.prefix_state.lock().unwrap();
        let (mut hits, mut misses) = (0u64, 0u64);
        for (k, &(_, h, m)) in map.iter() {
            if engine_prefix.is_empty() || k.starts_with(engine_prefix) {
                hits += h;
                misses += m;
            }
        }
        let total = hits + misses;
        if total == 0 {
            PrefixCacheStats {
                hits: 0,
                misses: 0,
                hit_ratio: None,
                metric_source: "unprobed".into(),
            }
        } else {
            PrefixCacheStats {
                hits,
                misses,
                hit_ratio: Some(round2((hits as f64) / (total as f64))),
                metric_source: "measured".into(),
            }
        }
    }

    /// Probe a live loopback llama.cpp (`/props`) or Ollama (`/api/ps`) engine honestly.
    /// Rejects non-loopback endpoints (Local Only / SSRF protection).
    pub async fn probe_engine_residency(
        &self,
        engine_id: &str,
        endpoint: &str,
        declared_ctx_hint: Option<usize>,
    ) -> Result<EngineResidencySnapshot, String> {
        if !is_loopback_http(endpoint) {
            return Err(
                "Engine residency probe only allows local loopback http:// endpoints.".into(),
            );
        }
        let base = endpoint.trim_end_matches('/');
        let client = reqwest::Client::builder()
            .tls_built_in_root_certs(false)
            .timeout(Duration::from_millis(800))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| format!("HTTP client error: {}", e))?;

        let mut resident_models = Vec::new();
        let mut reachable = false;

        if engine_id.eq_ignore_ascii_case("ollama") {
            let url = format!("{}/api/ps", base);
            if let Ok(resp) = client.get(&url).send().await {
                if resp.status().is_success() {
                    reachable = true;
                    if let Ok(json) = resp.json::<serde_json::Value>().await {
                        if let Some(arr) = json["models"].as_array() {
                            for m in arr {
                                let name = m["name"].as_str().unwrap_or("unknown").to_string();
                                let loaded_ctx =
                                    m["context_length"].as_u64().map(|v| v as usize);
                                let vram_bytes = m["size_vram"].as_u64();
                                let (vram_used_gb, vram_source) = match vram_bytes {
                                    Some(b) if b > 0 => (
                                        Some(round2(b as f64 / (1024.0 * 1024.0 * 1024.0))),
                                        "measured".to_string(),
                                    ),
                                    _ => (None, "unprobed".to_string()),
                                };
                                let quant = m["details"]["quantization_level"]
                                    .as_str()
                                    .map(|s| s.to_string());
                                let warning = match (loaded_ctx, declared_ctx_hint) {
                                    (Some(l), Some(d)) if l < d => Some(format!(
                                        "Engine loaded {} ctx, smaller than declared {} ctx.",
                                        l, d
                                    )),
                                    _ => None,
                                };
                                resident_models.push(ResidentModelInfo {
                                    engine_id: engine_id.into(),
                                    model_id: name,
                                    loaded_ctx,
                                    declared_ctx: declared_ctx_hint,
                                    ctx_mismatch_warning: warning,
                                    quant,
                                    kv_cache_dtype: None,
                                    vram_used_gb,
                                    vram_metric_source: vram_source,
                                    expires_at: m["expires_at"].as_str().map(|s| s.to_string()),
                                });
                            }
                        }
                    }
                }
            }
        } else {
            // llama.cpp / OpenAI-compat local engine `/props`
            let props_url = format!("{}/props", base);
            if let Ok(resp) = client.get(&props_url).send().await {
                if resp.status().is_success() {
                    reachable = true;
                    if let Ok(json) = resp.json::<serde_json::Value>().await {
                        let loaded_ctx = json
                            .pointer("/default_generation_settings/n_ctx")
                            .and_then(|v| v.as_u64())
                            .map(|v| v as usize);
                        let declared_ctx = json
                            .pointer("/model_meta/n_ctx_train")
                            .and_then(|v| v.as_u64())
                            .map(|v| v as usize)
                            .or(declared_ctx_hint);
                        let model_id = json["model_path"]
                            .as_str()
                            .or_else(|| json["model_alias"].as_str())
                            .unwrap_or("loaded_model")
                            .to_string();
                        let kv_dtype = json
                            .pointer("/default_generation_settings/cache_type_k")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        let quant = json
                            .pointer("/model_meta/file_type")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        let vram_used_gb = json
                            .pointer("/vram_used_bytes")
                            .and_then(|v| v.as_u64())
                            .map(|b| round2(b as f64 / (1024.0 * 1024.0 * 1024.0)));
                        let vram_source = if vram_used_gb.is_some() {
                            "measured"
                        } else {
                            "unprobed"
                        };
                        let warning = match (loaded_ctx, declared_ctx) {
                            (Some(l), Some(d)) if l < d => Some(format!(
                                "Engine loaded {} ctx, smaller than declared {} ctx.",
                                l, d
                            )),
                            _ => None,
                        };
                        resident_models.push(ResidentModelInfo {
                            engine_id: engine_id.into(),
                            model_id,
                            loaded_ctx,
                            declared_ctx,
                            ctx_mismatch_warning: warning,
                            quant,
                            kv_cache_dtype: kv_dtype,
                            vram_used_gb,
                            vram_metric_source: vram_source.into(),
                            expires_at: None,
                        });
                    }
                }
            }
        }

        Ok(EngineResidencySnapshot {
            engine_id: engine_id.into(),
            endpoint: base.to_string(),
            status: if reachable { "running" } else { "unreachable" }.into(),
            probed_at: Utc::now().to_rfc3339(),
            resident_models,
            prefix_cache: self.prefix_stats(engine_id),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_cache_tracks_hits_and_misses_honestly() {
        let mgr = WarmResidencyManager::new();
        let initial = mgr.prefix_stats("llamacpp");
        assert_eq!(initial.metric_source, "unprobed");
        assert!(initial.hit_ratio.is_none());

        assert!(!mgr.record_prefix_observation("llamacpp:qwen", "sys_prompt_v1"));
        assert!(mgr.record_prefix_observation("llamacpp:qwen", "sys_prompt_v1"));
        assert!(mgr.record_prefix_observation("llamacpp:qwen", "sys_prompt_v1"));
        let stats = mgr.prefix_stats("llamacpp");
        assert_eq!(stats.hits, 2);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.metric_source, "measured");
        assert!((stats.hit_ratio.unwrap() - 0.67).abs() < 0.02);
    }

    #[tokio::test]
    async fn residency_probe_reads_live_props_and_flags_loaded_vs_declared_ctx() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"model_alias":"qwen3-8b","default_generation_settings":{"n_ctx":8192,"cache_type_k":"q8_0"},"model_meta":{"n_ctx_train":32768,"file_type":"Q4_K_M"},"vram_used_bytes":5368709120}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let mgr = WarmResidencyManager::new();
        // Reject non-loopback and userinfo SSRF bypasses
        assert!(mgr
            .probe_engine_residency("llamacpp", "https://remote.example.com", None)
            .await
            .is_err());
        assert!(mgr
            .probe_engine_residency("llamacpp", "http://127.0.0.1@evil.com:8080", None)
            .await
            .is_err());

        let snap = mgr
            .probe_engine_residency("llamacpp", &format!("http://{}", addr), None)
            .await
            .unwrap();
        server.await.unwrap();

        assert_eq!(snap.status, "running");
        assert_eq!(snap.resident_models.len(), 1);
        let m = &snap.resident_models[0];
        assert_eq!(m.loaded_ctx, Some(8192));
        assert_eq!(m.declared_ctx, Some(32768));
        assert!(m.ctx_mismatch_warning.as_deref().unwrap().contains("8192"));
        assert_eq!(m.kv_cache_dtype.as_deref(), Some("q8_0"));
        assert_eq!(m.quant.as_deref(), Some("Q4_K_M"));
        assert_eq!(m.vram_used_gb, Some(5.0));
        assert_eq!(m.vram_metric_source, "measured");
    }
}
