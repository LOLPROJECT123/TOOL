//! Collects the facts for the list from what the gateway already knows and
//! from the local engines, with short deadlines. Nothing here guesses: a
//! value we cannot get is "unknown".

use super::choose::{Badge, Entry, Field, FileCheck, Fit, Group, Key, Price, Source, Sum};
use crate::api::AppState;
use crate::db::model_files::ModelFileRecord;
use crate::detect::SystemDiscoveryReport;
use crate::engine_host::Running;
use crate::model_integrity::scanner::{read_gguf_string, read_u32_le, read_u64_le, skip_gguf_value, GgufReader};
use crate::providers::{destination, Destination};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::Path;
use std::time::Duration;

const PROBE_TIMEOUT: Duration = Duration::from_millis(800);
/// All the per-model detail calls together.
const DETAIL_DEADLINE: Duration = Duration::from_millis(1500);
const MAX_DETAIL_MODELS: usize = 40;
/// The engine's own working memory, the figure `detect::fit` uses.
const ENGINE_OVERHEAD_GB: f64 = 0.65;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// The paid models the chat offers. Prices come from the spend price table.
const API_MODELS: &[(&str, &str, &str)] = &[
    ("claude", "claude-sonnet-4-20250514", "Claude Sonnet"),
    ("gemini", "gemini-3.5-flash-lite", "Gemini 3.5 Flash Lite"),
    ("gemini", "gemini-3.6-flash", "Gemini 3.6 Flash"),
    ("openai", "gpt-4.1", "GPT-4.1"),
    ("openrouter", "openai/gpt-4.1", "GPT-4.1 (OpenRouter)"),
    ("openrouter", "openai/gpt-4.1-mini", "GPT-4.1 Mini (OpenRouter)"),
    ("openrouter", "anthropic/claude-sonnet-5", "Claude Sonnet 5 (OpenRouter)"),
    ("openrouter", "deepseek/deepseek-v4.1-flash-1214", "DeepSeek V4.1 Flash (OpenRouter)"),
    ("openrouter", "qwen/qwen3.8-max-prime", "Qwen 3.8 Max Prime (OpenRouter)"),
    ("openrouter", "minimax/minimax-m3", "MiniMax M3 (OpenRouter)"),
    ("openrouter", "xiaomi/mimo-7b-rl", "Xiaomi MiMo-7B-RL (OpenRouter)"),
    ("deepseek", "deepseek-chat", "DeepSeek"),
    ("minimax", "MiniMax-M3", "MiniMax M3"),
    ("qwen", "qwen-max", "Qwen Max"),
    ("bedrock", "anthropic.claude-sonnet-5-v1:0", "Claude Sonnet 5 (Bedrock)"),
    ("azure_foundry", "gpt-4.1", "GPT-4.1 (Azure)"),
    ("databricks", "databricks-llama-3-3-70b-instruct", "Llama 3.3 70B (Databricks)"),
    ("opencode", "deepseek-v4.1-flash-free", "DeepSeek V4.1 Flash (OpenCode)"),
];

/// Root URLs of the local engines asked for live facts.
#[derive(Clone)]
pub struct Engines {
    pub ollama: String,
    pub llamacpp: String,
    /// The server host to ask; `None` is the gateway's own.
    pub host: Option<crate::engine_host::Host>,
}

impl Default for Engines {
    fn default() -> Self {
        Engines { ollama: "http://127.0.0.1:11434".into(), llamacpp: "http://127.0.0.1:8080".into(), host: None }
    }
}

/// What the model says about its own shape.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Arch {
    pub layers: Option<u64>,
    pub kv_heads: Option<u64>,
    pub heads: Option<u64>,
    pub embedding: Option<u64>,
    pub key_length: Option<u64>,
    pub ctx: Option<u64>,
    pub licence: Option<String>,
}

impl Arch {
    fn set(&mut self, key: &str, n: Option<u64>, s: Option<&str>) {
        if key == "general.license" {
            self.licence = s.map(|s| s.chars().take(80).collect());
            return;
        }
        let Some((_, rest)) = key.split_once('.') else { return };
        match rest {
            "block_count" => self.layers = n,
            "attention.head_count" => self.heads = n,
            "attention.head_count_kv" => self.kv_heads = n,
            "embedding_length" => self.embedding = n,
            "attention.key_length" => self.key_length = n,
            "context_length" => self.ctx = n,
            _ => {}
        }
    }

    /// GB of context memory for `tokens`, or None if the shape is unknown.
    pub fn context_gb(&self, tokens: u64, kv_type: &str) -> Option<f64> {
        let layers = self.layers?;
        let kv_heads = self.kv_heads.or(self.heads)?;
        let head_dim = self.key_length.or_else(|| self.embedding?.checked_div(self.heads?))?;
        let bytes = 2.0 * layers as f64 * kv_heads as f64 * head_dim as f64 * crate::detect::fit::kv_bytes_per_elem(kv_type);
        Some(round2(bytes * tokens as f64 / GIB))
    }
}

/// Read the shape, context length and licence from a GGUF header. Bounded:
/// lengths are checked against the file and at most 512 keys are read.
pub fn read_arch(path: &Path) -> Option<Arch> {
    let mut f = GgufReader::open(path).ok()?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).ok()?;
    if &magic != b"GGUF" {
        return None;
    }
    let _version = read_u32_le(&mut f).ok()?;
    let _tensors = read_u64_le(&mut f).ok()?;
    let count = read_u64_le(&mut f).ok()?.min(512);
    let mut arch = Arch::default();
    for _ in 0..count {
        let Ok(Some(key)) = read_gguf_string(&mut f, 4096) else { break };
        if key.starts_with("tokenizer.") {
            break; // the shape comes first, and these lists are long
        }
        let Ok(kind) = read_u32_le(&mut f) else { break };
        let ok = match kind {
            4 => read_u32_le(&mut f).map(|v| arch.set(&key, Some(v as u64), None)).is_ok(),
            10 => read_u64_le(&mut f).map(|v| arch.set(&key, Some(v), None)).is_ok(),
            8 if key == "general.license" => {
                read_gguf_string(&mut f, 256).map(|v| arch.set(&key, None, v.as_deref())).is_ok()
            }
            other => skip_gguf_value(&mut f, other).is_ok(),
        };
        if !ok {
            break;
        }
    }
    Some(arch)
}

/// Memory readings used by the fit badge.
#[derive(Debug, Clone, Default)]
pub struct Hardware {
    pub free_ram_gb: f64,
    /// Free memory of a separate graphics card, if there is one.
    pub free_gpu_gb: Option<f64>,
    /// False where the reading is known to be unreliable.
    pub gpu_reading_reliable: bool,
}

fn hardware(report: &SystemDiscoveryReport) -> Hardware {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let gpu = report.gpus.value.iter().find(|g| !g.unified);
    Hardware {
        free_ram_gb: round2(sys.available_memory() as f64 / GIB),
        free_gpu_gb: gpu.map(|g| g.vram_free_gb),
        gpu_reading_reliable: !report.gpus.source.contains("windows-cim"),
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// The badge and the sum behind it.
pub fn fit(hw: &Hardware, weights_gb: Option<f64>, context_gb: Option<f64>, projector_gb: f64, context_tokens: u64, loaded: bool) -> Fit {
    let extra_gb = round2(projector_gb + ENGINE_OVERHEAD_GB);
    let total_gb = weights_gb.zip(context_gb).map(|(w, c)| round2(w + c + extra_gb));
    let sum = Some(Sum {
        weights_gb,
        context_gb,
        extra_gb,
        context_tokens,
        total_gb,
        free_gpu_gb: hw.free_gpu_gb,
        free_ram_gb: hw.free_ram_gb,
    });
    let done = |badge, reason: String| Fit { badge, reason, sum: sum.clone() };
    if loaded {
        return done(Badge::Fits, "It is loaded right now.".into());
    }
    let all_free = hw.free_ram_gb + hw.free_gpu_gb.unwrap_or(0.0);
    let Some(total) = total_gb else {
        return match weights_gb {
            Some(w) if w > all_free && hw.gpu_reading_reliable => done(
                Badge::TooLarge,
                format!("The model file alone is {} GB and about {} GB is free.", w, round2(all_free)),
            ),
            Some(_) => done(Badge::Unknown, "Its context memory is unknown, so the total cannot be worked out.".into()),
            None => done(Badge::Unknown, "Its size is unknown.".into()),
        };
    };
    match hw.free_gpu_gb {
        Some(gpu) if total <= gpu => done(Badge::Fits, format!("About {} GB needed, {} GB free on the graphics card (estimate).", total, gpu)),
        _ if total > all_free => done(Badge::TooLarge, format!("About {} GB needed, about {} GB free (estimate).", total, round2(all_free))),
        Some(gpu) if !hw.gpu_reading_reliable => done(
            Badge::Unknown,
            format!("About {} GB needed. This computer reports {} GB of graphics memory, which may be wrong.", total, gpu),
        ),
        Some(gpu) => done(
            Badge::PartlyOnGpu,
            format!("About {} GB needed, {} GB free on the graphics card; the rest uses RAM and is slower (estimate).", total, gpu),
        ),
        None => done(Badge::Fits, format!("About {} GB needed, {} GB of memory free (estimate).", total, hw.free_ram_gb)),
    }
}

/// The worst file check among the records this model id names.
fn file_check(records: &[ModelFileRecord], model_id: &str, is_file: bool) -> Option<FileCheck> {
    use crate::model_integrity as mi;
    let mut worst: Option<(u8, FileCheck)> = None;
    for rec in records.iter().filter(|r| mi::request_names_file(model_id, r)) {
        // The same cheap check the chat gate makes before a request.
        let touched = std::fs::metadata(&rec.path).is_ok_and(|m| {
            let mtime = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
            m.len() as i64 != rec.size || mtime != rec.mtime_unix
        });
        let status = if mi::is_blocking(&rec.status) { rec.status.as_str() } else if touched { mi::STATUS_CHANGED } else { rec.status.as_str() };
        let (rank, plain, detail) = match status {
            mi::STATUS_QUARANTINED | mi::STATUS_MISMATCH | mi::STATUS_NOT_GGUF => (3, "suspicious", rec.detail.clone()),
            mi::STATUS_CHANGED => (2, "changed", "The file changed since it was recorded.".to_string()),
            mi::STATUS_VERIFIED => (0, "checked", rec.detail.clone()),
            _ => (1, "not_checked", rec.detail.clone()),
        };
        let check = FileCheck { status: plain, detail, blocked: rank >= 2 };
        if worst.as_ref().map_or(true, |(r, _)| rank > *r) {
            worst = Some((rank, check));
        }
    }
    worst.map(|(_, c)| c).or_else(|| {
        is_file.then(|| FileCheck { status: "not_checked", detail: "No check has been recorded for this file yet.".into(), blocked: false })
    })
}

/// A quantisation tag that is really written in the name.
fn quant_in_name(name: &str) -> Option<String> {
    let q = crate::detect::infer_quant(name);
    name.to_uppercase().contains(&q).then_some(q)
}

struct OllamaModel {
    name: String,
    size_gb: Option<f64>,
    quant: Option<String>,
    arch: Arch,
    capabilities: Option<Vec<String>>,
}

/// Ollama's installed models, or None if it does not answer.
async fn ollama_models(root: &str) -> Option<Vec<OllamaModel>> {
    let client = crate::providers::endpoint_http_client(PROBE_TIMEOUT).ok()?;
    let tags: serde_json::Value = client.get(format!("{}/api/tags", root)).send().await.ok()?.error_for_status().ok()?.json().await.ok()?;
    let mut models: Vec<OllamaModel> = tags["models"]
        .as_array()?
        .iter()
        .take(500)
        .filter_map(|m| {
            Some(OllamaModel {
                name: m["name"].as_str()?.to_string(),
                size_gb: m["size"].as_f64().filter(|s| *s > 0.0).map(|s| round2(s / GIB)),
                quant: m["details"]["quantization_level"].as_str().filter(|q| !q.is_empty()).map(str::to_string),
                arch: Arch::default(),
                capabilities: None,
            })
        })
        .collect();

    let mut calls = tokio::task::JoinSet::new();
    for (i, m) in models.iter().enumerate().take(MAX_DETAIL_MODELS) {
        let req = client.post(format!("{}/api/show", root)).json(&serde_json::json!({ "model": m.name }));
        calls.spawn(async move {
            let reply = req.send().await.ok()?.error_for_status().ok()?;
            Some((i, reply.json::<serde_json::Value>().await.ok()?))
        });
    }
    let deadline = tokio::time::Instant::now() + DETAIL_DEADLINE;
    while let Ok(Some(done)) = tokio::time::timeout_at(deadline, calls.join_next()).await {
        let Ok(Some((i, show))) = done else { continue };
        if let Some(info) = show["model_info"].as_object() {
            for (k, v) in info {
                models[i].arch.set(k, v.as_u64(), v.as_str());
            }
        }
        models[i].capabilities = show["capabilities"]
            .as_array()
            .map(|a| a.iter().filter_map(|c| c.as_str()).take(16).map(|c| c.chars().take(40).collect()).collect());
    }
    Some(models)
}

/// The largest vision projector beside a model file, in GB.
fn projector_gb(path: &Path) -> f64 {
    let Some(entries) = path.parent().and_then(|d| std::fs::read_dir(d).ok()) else { return 0.0 };
    entries
        .flatten()
        .take(500)
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            n.contains("mmproj") && n.ends_with(".gguf") && e.path() != path
        })
        .filter_map(|e| e.metadata().ok())
        .map(|m| round2(m.len() as f64 / GIB))
        .fold(0.0, f64::max)
}

/// `model-00001-of-00003`: one part of several, so one file's size is not the
/// model's size.
fn is_split_part(name: &str) -> bool {
    name.to_ascii_lowercase().contains("-of-000")
}

fn blank(provider: &str, model_id: &str, endpoint: Option<String>, name: &str) -> Entry {
    let dest = destination(provider, endpoint.as_deref());
    let (group, device) = match dest {
        Destination::InProcess | Destination::ThisComputer => (Group::Device, "This computer"),
        Destination::LocalNetwork => (Group::Api, "Your network"),
        Destination::Internet => (Group::Api, "Third-party API"),
    };
    Entry {
        provider: provider.into(),
        model_id: model_id.into(),
        aka: Vec::new(),
        endpoint,
        name: name.chars().take(200).collect(),
        group,
        device: device.into(),
        destination: dest,
        disk_gb: Field::unknown(),
        quant: Field::unknown(),
        declared_ctx: Field::unknown(),
        loaded_ctx: Field::unknown(),
        loaded: Field::unknown(),
        licence: Field::unknown(),
        tok_per_sec: Field::unknown(),
        capabilities: Field::unknown(),
        fit: Fit { badge: Badge::Unknown, reason: "Nothing is known about its size.".into(), sum: None },
        memory_gb: Field::unknown(),
        file_check: None,
        running: false,
        paid: dest.is_paid(),
        price: None,
        not_for_chat: None,
    }
}

fn apply_arch(e: &mut Entry, arch: &Arch, source: Source) {
    e.declared_ctx = Field::of(source, arch.ctx);
    e.licence = Field::of(source, arch.licence.clone());
}

/// The context size the sum is worked out for: what is loaded, else what is
/// needed, never more than the model says it can take.
fn sum_tokens(e: &Entry, needed: u64) -> u64 {
    e.loaded_ctx.value.unwrap_or_else(|| e.declared_ctx.value.map_or(needed, |d| needed.min(d)))
}

fn apply_fit(e: &mut Entry, hw: &Hardware, arch: &Arch, weights: Option<f64>, projector: f64, needed: u64) {
    let tokens = sum_tokens(e, needed);
    // Engines use 16-bit context memory unless told otherwise.
    let context_gb = arch.context_gb(tokens, "f16");
    e.fit = fit(hw, weights, context_gb, projector, tokens, e.loaded.value == Some(true));
    e.memory_gb = Field::of(Source::Estimated, e.fit.sum.as_ref().and_then(|s| s.total_gb));
}

fn mark_embedding(e: &mut Entry) {
    let lower = e.name.to_ascii_lowercase();
    let embedding = match &e.capabilities.value {
        Some(c) => !c.iter().any(|c| c == "completion"),
        None => lower.contains("embed"),
    };
    if embedding {
        e.not_for_chat = Some("It is an embedding model, not a chat model.");
    } else if lower.contains("mmproj") {
        e.not_for_chat = Some("It is a vision add-on file, not a chat model.");
    }
}

fn same_file(served: &str, file: &str) -> bool {
    let norm = |s: &str| s.replace('\\', "/").to_ascii_lowercase();
    let (served, file) = (norm(served), norm(file));
    // A bare name (an alias) can only be compared with the file name.
    if served.contains('/') {
        served == file
    } else {
        !served.is_empty() && file.rsplit('/').next() == Some(served.as_str())
    }
}

/// Median of the speeds recorded for this model in recent replies.
fn speeds(state: &AppState) -> HashMap<(String, String), f64> {
    let mut all: HashMap<(String, String), Vec<f64>> = HashMap::new();
    for u in state.db.list_usage(None).unwrap_or_default() {
        if u.tok_per_sec.is_finite() && u.tok_per_sec > 0.0 {
            all.entry((u.provider, u.model_id)).or_default().push(u.tok_per_sec);
        }
    }
    all.into_iter()
        .map(|(k, mut v)| {
            v.sort_by(f64::total_cmp);
            (k, v[v.len() / 2])
        })
        .collect()
}

pub struct Gathered {
    pub entries: Vec<Entry>,
    pub notes: Vec<String>,
}

/// No linked device reports models to the gateway yet, so the Fleet group is
/// empty. The sample nodes in the fleet screen are never read here.
pub const NO_FLEET: &str = "No linked device has reported models.";

pub async fn gather(state: &AppState, engines: &Engines, context_needed: u64) -> Gathered {
    let report = state.discovery.read().unwrap().clone();
    let mut notes = Vec::new();
    let records = match state.db.list_model_files() {
        Ok(r) => r,
        Err(_) => {
            notes.push("File check records could not be read.".to_string());
            Vec::new()
        }
    };
    let residency = crate::runtime::residency::global_warm_residency_manager();
    let (ollama, ollama_ps, llama) = tokio::join!(
        ollama_models(&engines.ollama),
        residency.probe_engine_residency("ollama", &engines.ollama, None),
        residency.probe_engine_residency("llamacpp", &engines.llamacpp, None),
    );
    let ollama_ps = ollama_ps.ok().filter(|s| s.status == "running");
    let llama = llama.ok().filter(|s| s.status == "running");

    let Some(report) = report else {
        notes.push("The hardware scan has not finished. Open Hardware & Models, then refresh.".into());
        return Gathered { entries: Vec::new(), notes };
    };
    let hw = hardware(&report);
    let mut entries: Vec<Entry> = Vec::new();
    let llama_endpoint = format!("{}/v1", engines.llamacpp);

    // Ollama: what it has installed now.
    for m in ollama.iter().flatten() {
        let mut e = blank("ollama", &m.name, Some(format!("{}/v1", engines.ollama)), &m.name);
        e.running = true;
        e.disk_gb = Field::of(Source::Reported, m.size_gb);
        e.quant = Field::of(Source::Reported, m.quant.clone());
        e.capabilities = Field::of(Source::Reported, m.capabilities.clone());
        apply_arch(&mut e, &m.arch, Source::Reported);
        if let Some(ps) = &ollama_ps {
            let resident = ps.resident_models.iter().find(|r| r.model_id == m.name);
            e.loaded = Field::of(Source::Reported, Some(resident.is_some()));
            e.loaded_ctx = Field::of(Source::Reported, resident.and_then(|r| r.loaded_ctx).map(|c| c as u64));
        }
        apply_fit(&mut e, &hw, &m.arch, m.size_gb, 0.0, context_needed);
        entries.push(e);
    }

    // Model files and LM Studio, from the last scan.
    let lmstudio_up = report.runtimes.iter().any(|r| r.id == "lmstudio" && r.status == "running");
    let mut llama_matched = false;
    for m in report.local_models.iter().filter(|m| m.source_runtime != "ollama") {
        let is_file = m.endpoint.is_none();
        if is_file && !Path::new(&m.path_or_ref).is_file() {
            continue; // removed since the scan
        }
        // Named as the chat names it: the LM Studio folder is `lmstudio`.
        let provider = if m.source_runtime == "lmstudio" { "lmstudio" } else { "llamacpp" };
        let model_id = if m.path_or_ref.is_empty() { &m.name } else { &m.path_or_ref };
        let mut e = blank(provider, model_id, m.endpoint.clone(), &m.name);
        let resident = llama.as_ref().and_then(|s| s.resident_models.iter().find(|r| same_file(&r.model_id, model_id)));
        e.quant = Field::of(Source::Estimated, quant_in_name(&m.name));
        let (arch, weights, projector) = if is_file { file_facts(&mut e, &m.path_or_ref, &m.name) } else { Default::default() };
        if is_file {
            e.running = resident.is_some();
            if llama.is_some() {
                e.loaded = Field::of(Source::Reported, Some(resident.is_some()));
            }
        } else {
            e.running = lmstudio_up;
        }
        if let Some(r) = resident {
            llama_matched = true;
            // The running server is what a request reaches.
            e.endpoint = Some(llama_endpoint.clone());
            e.loaded_ctx = Field::of(Source::Reported, r.loaded_ctx.map(|c| c as u64));
            if let Some(q) = &r.quant {
                e.quant = Field::of(Source::Reported, Some(q.clone()));
            }
        }
        apply_fit(&mut e, &hw, &arch, weights, projector, context_needed);
        entries.push(e);
    }

    // A llama-server serving a model the scan did not find.
    if let Some(s) = llama.as_ref().filter(|_| !llama_matched) {
        for r in &s.resident_models {
            let mut e = blank("llamacpp", &r.model_id, Some(llama_endpoint.clone()), &r.model_id);
            e.running = true;
            e.loaded = Field::of(Source::Reported, Some(true));
            e.loaded_ctx = Field::of(Source::Reported, r.loaded_ctx.map(|c| c as u64));
            e.declared_ctx = Field::of(Source::Reported, r.declared_ctx.map(|c| c as u64));
            e.quant = Field::of(Source::Reported, r.quant.clone());
            apply_fit(&mut e, &hw, &Arch::default(), None, 0.0, context_needed);
            entries.push(e);
        }
    }

    if let Some(run) = crate::engine_host::running(engines.host.as_ref()) {
        add_hosted(&mut entries, &records, &hw, &run, context_needed);
    }

    for e in entries.iter_mut() {
        let path = Path::new(&e.model_id);
        let is_file = e.provider != "ollama" && path.is_absolute() && path.is_file();
        e.file_check = file_check(&records, &e.model_id, is_file);
        mark_embedding(e);
    }

    let mut stub = blank("local_builtin", "qwen3-4b-local", None, "Built-in diagnostic (not a real model)");
    stub.running = true;
    stub.not_for_chat = Some("It only echoes text for testing.");
    stub.fit = Fit { badge: Badge::Unknown, reason: "It is not a real model.".into(), sum: None };
    entries.push(stub);

    let mut configured: Vec<String> = state.vault.configured_providers();
    configured.extend(report.api_providers.iter().filter(|p| p.configured).map(|p| p.provider.clone()));
    for (provider, model_id, name) in API_MODELS.iter().filter(|(p, _, _)| configured.iter().any(|c| c == p)) {
        let mut e = blank(provider, model_id, None, name);
        e.running = true;
        e.fit = Fit { badge: Badge::NotHere, reason: "Runs on the provider's computers.".into(), sum: None };
        e.price = state
            .db
            .with_conn(|c| crate::spend::prices::lookup(c, provider, model_id, chrono::Utc::now()))
            .ok()
            .and_then(Result::ok)
            .map(|row| Price { input_per_m: row.input_per_m, output_per_m: row.output_per_m });
        entries.push(e);
    }

    let speeds = speeds(state);
    for e in entries.iter_mut() {
        e.tok_per_sec = Field::of(Source::Measured, speeds.get(&(e.provider.clone(), e.model_id.clone())).copied());
    }
    // The same model can be found twice (two scan folders).
    let mut seen = BTreeMap::new();
    entries.retain(|e| seen.insert((e.provider.clone(), e.model_id.clone()), ()).is_none());
    Gathered { entries, notes }
}

/// The server TOOL started and the file it serves are one entry, named as the
/// chat names the server.
fn add_hosted(entries: &mut Vec<Entry>, records: &[ModelFileRecord], hw: &Hardware, run: &Running, needed: u64) {
    let serves = |file: &str| crate::engine_host::model_id_of(file) == run.model_file;
    let Some(file) = records.iter().map(|r| r.path.as_str()).find(|p| serves(p)) else { return };
    let mut aka = vec![Key { provider: "llamacpp".into(), model_id: file.into() }];
    entries.retain(|e| {
        let same = e.provider != "ollama" && serves(&e.model_id);
        if same && e.provider != "llamacpp" {
            aka.push(Key::of(e));
        }
        !same
    });
    let mut e = blank("llamacpp", &run.model_id, Some(run.base_url.clone()), &run.model_id);
    let (arch, weights, projector) = file_facts(&mut e, file, &run.model_id);
    e.quant = Field::of(Source::Estimated, quant_in_name(&run.model_id));
    e.aka = aka;
    e.running = run.ready;
    e.loaded = Field::of(Source::Reported, Some(run.ready));
    e.loaded_ctx = Field::of(Source::Reported, run.context);
    apply_fit(&mut e, hw, &arch, weights, projector, needed);
    // The server's own entry wins over one of the same name.
    entries.retain(|other| !(other.provider == e.provider && other.model_id == e.model_id));
    entries.push(e);
}

/// Size, shape and projector of a model file.
fn file_facts(e: &mut Entry, file: &str, name: &str) -> (Arch, Option<f64>, f64) {
    let path = Path::new(file);
    let size = std::fs::metadata(path).ok().map(|md| round2(md.len() as f64 / GIB));
    e.disk_gb = Field::of(Source::Measured, size);
    let arch = read_arch(path).unwrap_or_default();
    apply_arch(e, &arch, Source::Reported);
    let weights = size.filter(|_| !is_split_part(name));
    (arch, weights, projector_gb(path))
}
