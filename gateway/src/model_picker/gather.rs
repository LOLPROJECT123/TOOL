//! Collects the facts for the list from what the gateway already knows and
//! from the local engines, with short deadlines. Nothing here guesses: a
//! value we cannot get is "unknown".

use super::choose::{Badge, Entry, Field, FileCheck, Fit, Group, Key, Price, Source, Suggestion, Sum, LOCATION_UNKNOWN, NOT_SAID, NOT_SENT};
use super::experts::{Facts, Make};
use crate::api::AppState;
use crate::db::model_files::ModelFileRecord;
use crate::detect::SystemDiscoveryReport;
use crate::engine_host::{split_name, Running};
use crate::model_integrity::scanner::{read_gguf_string, read_u32_le, read_u64_le};
use crate::providers::engine_timings::WHOLE_REPLY;
use crate::providers::model_origin::{is_forwarded_name, names_a_remote};
use crate::providers::{destination, Destination};
use std::collections::{hash_map, BTreeMap, HashMap};
use tokio::sync::watch;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const PROBE_TIMEOUT: Duration = Duration::from_millis(800);
/// All the per-model detail calls together.
const DETAIL_DEADLINE: Duration = Duration::from_millis(1500);
const MAX_DETAIL_MODELS: usize = 40;
/// Largest answer read from an engine.
const MAX_REPLY_BYTES: usize = 4 << 20;
/// All the file reading for one list together. Files are read side by side,
/// so a slow one holds up only itself.
const FILE_DEADLINE: Duration = Duration::from_secs(2);
/// Files read at the same time, over all requests.
const READS_AT_ONCE: usize = 8;
/// As many header keys as the server TOOL starts reads.
const MAX_HEADER_KEYS: u64 = 4096;
/// Most bytes of one file header that are read.
const HEADER_BUDGET: u64 = 16 << 20;
const MAX_LICENCE_BYTES: u64 = 256;
const RECORDS_UNREADABLE: &str = "The file check records could not be read.";
/// The engine's own working memory, an estimate.
const ENGINE_OVERHEAD_GB: f64 = 0.65;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
/// The context sizes that are suggested, largest first.
const SUGGESTED_SIZES: [u64; 4] = [65536, 32768, 16384, 8192];
/// Header keys that name the model. The description is free text and not read.
const NAME_KEYS: [&str; 3] = ["general.name", "general.basename", "general.finetune"];
const TAGS_KEY: &str = "general.tags";
const MAX_NAME_BYTES: u64 = 512;
const MAX_TAGS: u64 = 64;

/// Does this name say the model was changed to refuse less? Whole words only.
pub fn says_refusals_removed(text: &str) -> bool {
    // Joined words are split where a capital follows a small letter or a
    // digit: "QwenAbliterated", "Llama3Uncensored", "abliteratedQ4". The text
    // is also read unsplit, for a word written "DeCensored".
    let mut split = String::with_capacity(text.len() + 8);
    let mut before = ' ';
    for c in text.chars() {
        if c.is_ascii_uppercase() && (before.is_ascii_lowercase() || before.is_ascii_digit()) {
            split.push(' ');
        }
        split.push(c);
        before = c;
    }
    said_in(&split.to_ascii_lowercase()) || said_in(&text.to_ascii_lowercase())
}

fn said_in(lower: &str) -> bool {
    // A version number may be written against the word: "abliterated-v2", "uncensored2".
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(|w| {
            let stem = w.trim_end_matches(|c: char| c.is_ascii_digit());
            if stem.len() < w.len() { stem.strip_suffix('v').unwrap_or(stem) } else { w }
        })
        .filter(|w| !w.is_empty())
        .collect();
    let one = |w: &str| {
        matches!(
            w,
            "abliterated" | "abliterate" | "abliteration" | "uncensored" | "uncensor" | "decensored"
                | "refusalremoved" | "refusalsremoved" | "norefusal" | "norefusals" | "refusalfree"
        )
    };
    words.iter().any(|w| one(w))
        || words.windows(2).any(|p| {
            matches!(
                p,
                ["refusal" | "refusals", "removed" | "free"]
                    | ["no" | "removed", "refusal" | "refusals"]
                    | ["un", "censored"]
            )
        })
}

/// The paid models the chat offers. Prices come from the spend price table.
pub(super) const API_MODELS: &[(&str, &str, &str)] = &[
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
    /// Time allowed for looking at model files.
    pub file_deadline: Duration,
    /// Time allowed for one request to an engine.
    pub probe_timeout: Duration,
    /// Time allowed for all the per-model detail requests together.
    pub detail_deadline: Duration,
    /// Builds the client for the requests to Ollama.
    pub build_client: fn(Duration) -> Option<reqwest::Client>,
    /// Reads the free RAM, in GB.
    pub free_ram_gb: fn() -> f64,
}

impl Default for Engines {
    fn default() -> Self {
        Engines {
            ollama: "http://127.0.0.1:11434".into(),
            llamacpp: "http://127.0.0.1:8080".into(),
            host: None,
            file_deadline: FILE_DEADLINE,
            probe_timeout: PROBE_TIMEOUT,
            detail_deadline: DETAIL_DEADLINE,
            build_client: probe_client,
            free_ram_gb,
        }
    }
}

/// The RAM free now.
pub(super) fn free_ram_gb() -> f64 {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    round2(sys.available_memory() as f64 / GIB)
}

/// A client for plain `http://` to this computer. It loads no certificates,
/// which can take longer than a probe is allowed to.
pub(super) fn probe_client(timeout: Duration) -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .tls_built_in_root_certs(false)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .ok()
}

/// Whether an address is plain `http://` to this computer.
pub(super) fn is_local_http(root: &str) -> bool {
    reqwest::Url::parse(root).is_ok_and(|url| {
        url.scheme() == "http"
            && url.username().is_empty()
            && url.password().is_none()
            && url.host_str().is_some_and(|h| crate::auth::is_loopback_host(h.trim_start_matches('[').trim_end_matches(']')))
    })
}

/// What the model says about its own shape.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Arch {
    pub layers: Option<u64>,
    pub kv_heads: Option<u64>,
    pub heads: Option<u64>,
    pub embedding: Option<u64>,
    pub key_length: Option<u64>,
    /// A key-value head count is written but is not a usable number.
    pub kv_unusable: bool,
    pub ctx: Option<u64>,
    pub licence: Option<String>,
    /// Split over several files. None: the header was not read far enough.
    pub split: Option<bool>,
    /// The header names it as changed to refuse less.
    pub refusals_removed: bool,
    /// What it says about being dense or a mixture of experts.
    pub(super) make: Facts,
}

impl Arch {
    fn set(&mut self, key: &str, n: Option<u64>, s: Option<&str>) {
        if key == "general.license" {
            self.licence = s.map(|s| s.chars().take(80).collect());
            return;
        }
        if NAME_KEYS.contains(&key) || key == TAGS_KEY {
            self.refusals_removed |= s.is_some_and(says_refusals_removed);
            return;
        }
        let Some((_, rest)) = key.split_once('.') else { return };
        // Here a count of zero is an answer too.
        self.make.set(key, n);
        // A count of zero says nothing.
        let n = n.filter(|n| *n > 0);
        match rest {
            "block_count" => self.layers = n,
            "attention.head_count" => self.heads = n,
            "attention.head_count_kv" => {
                self.kv_heads = n;
                self.kv_unusable = n.is_none();
            }
            "embedding_length" => self.embedding = n,
            "attention.key_length" => self.key_length = n,
            "context_length" => self.ctx = n,
            _ => {}
        }
    }

    /// GB of context memory for `tokens`, or None if the shape is unknown.
    pub fn context_gb(&self, tokens: u64, kv_type: &str) -> Option<f64> {
        if self.kv_unusable {
            return None;
        }
        let layers = self.layers?;
        let kv_heads = self.kv_heads.or(self.heads)?;
        let head_dim = self.key_length.or_else(|| self.embedding?.checked_div(self.heads?)).filter(|d| *d > 0)?;
        let bytes = 2.0 * layers as f64 * kv_heads as f64 * head_dim as f64 * crate::detect::fit::kv_bytes_per_elem(kv_type);
        Some(round2(bytes * tokens as f64 / GIB))
    }
}

fn skip_bytes<R: Read>(r: &mut R, n: u64) -> Option<()> {
    (std::io::copy(&mut r.by_ref().take(n), &mut std::io::sink()).ok()? == n).then_some(())
}

/// Step over the elements of a list.
fn skip_elements<R: Read>(r: &mut R, element: u32, count: u64, depth: u32) -> Option<()> {
    match fixed_size(element) {
        Some(n) => skip_bytes(r, count.checked_mul(n)?),
        // Each turn reads bytes or fails, so the budget bounds this.
        None => (0..count).try_for_each(|_| skip_value(r, element, depth + 1)),
    }
}

fn fixed_size(kind: u32) -> Option<u64> {
    match kind {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4 | 5 | 6 => Some(4),
        10 | 11 | 12 => Some(8),
        _ => None,
    }
}

/// Step over one metadata value.
fn skip_value<R: Read>(r: &mut R, kind: u32, depth: u32) -> Option<()> {
    if let Some(n) = fixed_size(kind) {
        return skip_bytes(r, n);
    }
    match kind {
        8 => {
            let len = read_u64_le(r).ok()?;
            skip_bytes(r, len)
        }
        9 if depth < 2 => {
            let element = read_u32_le(r).ok()?;
            let count = read_u64_le(r).ok()?;
            skip_elements(r, element, count, depth)
        }
        _ => None,
    }
}

/// One header value into `arch`. None ends the reading.
fn read_value<R: Read>(r: &mut R, key: &str, kind: u32, arch: &mut Arch) -> Option<()> {
    match kind {
        4 | 5 => {
            let v = read_u32_le(r).ok()?;
            arch.set(key, (kind == 4 || v <= i32::MAX as u32).then_some(v as u64), None);
        }
        10 | 11 => {
            let v = read_u64_le(r).ok()?;
            arch.set(key, (kind == 10 || v <= i64::MAX as u64).then_some(v), None);
        }
        8 if key == "general.license" => {
            let len = read_u64_le(r).ok()?;
            if len > MAX_LICENCE_BYTES {
                return skip_bytes(r, len);
            }
            read_text(r, key, len, len, arch)?;
        }
        8 if NAME_KEYS.contains(&key) => {
            let len = read_u64_le(r).ok()?;
            read_text(r, key, len, MAX_NAME_BYTES, arch)?;
        }
        9 if key == TAGS_KEY => {
            let element = read_u32_le(r).ok()?;
            let count = read_u64_le(r).ok()?;
            if element != 8 {
                return skip_elements(r, element, count, 0);
            }
            for i in 0..count {
                let len = read_u64_le(r).ok()?;
                if i < MAX_TAGS {
                    read_text(r, key, len, MAX_NAME_BYTES, arch)?;
                } else {
                    skip_bytes(r, len)?;
                }
            }
        }
        other => {
            arch.set(key, None, None);
            skip_value(r, other, 0)?;
        }
    }
    Some(())
}

/// The first `limit` bytes of a header string of `len` bytes into `arch`; the
/// rest is stepped over.
fn read_text<R: Read>(r: &mut R, key: &str, len: u64, limit: u64, arch: &mut Arch) -> Option<()> {
    let mut text = vec![0u8; len.min(limit) as usize];
    r.read_exact(&mut text).ok()?;
    arch.set(key, None, Some(&String::from_utf8_lossy(&text)));
    skip_bytes(r, len.saturating_sub(limit))
}

/// `split.count`, in any integer width. None if it is not an integer.
fn read_count<R: Read>(r: &mut R, kind: u32) -> Option<u64> {
    let width = match kind {
        0 | 1 => 1,
        2 | 3 => 2,
        4 | 5 => 4,
        10 | 11 => 8,
        _ => return None,
    };
    let mut value = [0u8; 8];
    r.read_exact(&mut value[..width]).ok()?;
    Some(u64::from_le_bytes(value))
}

/// Read the shape, context length, licence and split count from a GGUF
/// header. At most 4096 keys and 16 MiB are read.
pub fn read_arch(path: &Path) -> Option<Arch> {
    let mut f = std::io::BufReader::new(std::fs::File::open(path).ok()?).take(HEADER_BUDGET);
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).ok()?;
    if &magic != b"GGUF" {
        return None;
    }
    let _version = read_u32_le(&mut f).ok()?;
    let tensors = read_u64_le(&mut f).ok()?;
    let count = read_u64_le(&mut f).ok()?;
    let mut arch = Arch::default();
    let mut parts = None;
    let mut seen = 0;
    while seen < count.min(MAX_HEADER_KEYS) {
        let Ok(Some(key)) = read_gguf_string(&mut f, 4096) else { break };
        let Ok(kind) = read_u32_le(&mut f) else { break };
        if key == "split.count" {
            let Some(n) = read_count(&mut f, kind) else { break };
            parts = Some(n);
        } else if read_value(&mut f, &key, kind, &mut arch).is_none() {
            break;
        }
        seen += 1;
    }
    // Without the key, "not split" is only known once every key was read.
    arch.split = parts.map(|n| n > 1).or((seen == count).then_some(false));
    // The list of weights starts where the last field ends.
    if seen == count {
        arch.make.read_tensors(&mut f, tensors);
    }
    Some(arch)
}

/// What one look at a file found.
#[derive(Debug, Clone, Default)]
pub(super) struct FileFacts {
    is_file: bool,
    size: u64,
    mtime_unix: i64,
    arch: Arch,
    projector_gb: f64,
}

/// Headers already read, by path, size and modification time.
pub(super) fn cached_arch(path: &Path, size: u64, modified: Option<std::time::SystemTime>) -> Arch {
    type Cache = Mutex<HashMap<PathBuf, (u64, Option<std::time::SystemTime>, Arch)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some((s, m, arch)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(path) {
        if (*s, *m) == (size, modified) {
            return arch.clone();
        }
    }
    let read = read_arch(path);
    let really_read = read.is_some();
    let mut arch = read.unwrap_or_default();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // The same name rule as the server TOOL starts.
    if split_name(&name) {
        arch.split = Some(true);
    } else if !name.to_ascii_lowercase().ends_with(".gguf") {
        arch.split = Some(false);
    }
    // A read that failed is tried again next time.
    if really_read {
        let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= 1000 {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), (size, modified, arch.clone()));
    }
    arch
}

fn look(path: &str, header: bool) -> FileFacts {
    let path = Path::new(path);
    let Some(md) = std::fs::metadata(path).ok().filter(|m| m.is_file()) else { return FileFacts::default() };
    let modified = md.modified().ok();
    let mtime_unix = modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
    let mut facts = FileFacts { is_file: true, size: md.len(), mtime_unix, ..Default::default() };
    if header {
        facts.arch = cached_arch(path, md.len(), modified);
        facts.projector_gb = projector_gb(path);
    }
    facts
}

/// The limit on file reads and the reads in progress.
pub(super) struct Reads<T = FileFacts> {
    permits: Arc<tokio::sync::Semaphore>,
    busy: Busy<T>,
}

/// One entry per read in progress, giving its result to whoever else asks.
type Busy<T> = Arc<Mutex<HashMap<(String, bool), watch::Receiver<Option<T>>>>>;

impl<T> Reads<T> {
    pub(super) fn new(at_once: usize) -> Reads<T> {
        Reads { permits: Arc::new(tokio::sync::Semaphore::new(at_once)), busy: Arc::default() }
    }
}

impl Reads {
    fn shared() -> &'static Reads {
        static SHARED: OnceLock<Reads> = OnceLock::new();
        SHARED.get_or_init(|| Reads::new(READS_AT_ONCE))
    }
}

/// Marks a path as being read until the read really ends.
struct Reading<T> {
    busy: Busy<T>,
    key: (String, bool),
}

impl<T> Drop for Reading<T> {
    fn drop(&mut self) {
        self.busy.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
    }
}

/// Look at files off the async workers, a few at a time, within one deadline.
/// A path an earlier call is still reading is not read again: its result is
/// waited for. A file that was not reached in time is not in the result.
pub(super) async fn look_at<T: Clone + Send + Sync + 'static>(
    reads: &Reads<T>,
    paths: BTreeMap<String, bool>,
    deadline: Duration,
    read: impl Fn(&str, bool) -> T + Send + Sync + 'static,
) -> HashMap<String, T> {
    let until = Instant::now() + deadline;
    let read = Arc::new(read);
    let mut tasks = tokio::task::JoinSet::new();
    for key in paths {
        let (read, permits, busy) = (read.clone(), reads.permits.clone(), reads.busy.clone());
        tasks.spawn(async move {
            while Instant::now() < until {
                let in_progress = busy.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
                let mut result = match in_progress {
                    // No permit is held while waiting.
                    Some(other) => other,
                    None => {
                        let permit = tokio::time::timeout_at(until.into(), permits.clone().acquire_owned()).await.ok()?.ok()?;
                        // The lock is let go before the read is started.
                        let (done, result) = match busy.lock().unwrap_or_else(|e| e.into_inner()).entry(key.clone()) {
                            hash_map::Entry::Occupied(other) => (None, other.get().clone()),
                            hash_map::Entry::Vacant(slot) => {
                                let (done, result) = watch::channel(None);
                                slot.insert(result.clone());
                                (Some(done), result)
                            }
                        };
                        if let Some(done) = done {
                            let (read, reading) = (read.clone(), Reading { busy: busy.clone(), key: key.clone() });
                            tokio::task::spawn_blocking(move || {
                                // Held by the thread that reads, however long it takes.
                                let _permit = permit;
                                if Instant::now() < until {
                                    done.send_replace(Some(read(&reading.key.0, reading.key.1)));
                                }
                                drop(reading);
                            });
                        }
                        result
                    }
                };
                // The answer is copied out: the channel's guard cannot be held over an await.
                let answer = tokio::time::timeout_at(until.into(), result.wait_for(Option::is_some)).await.ok()?.map(|found| found.clone());
                if let Ok(found) = answer {
                    return found.map(|facts| (key.0.clone(), facts));
                }
                // The caller that was reading ran out of time first.
                tokio::task::yield_now().await;
            }
            None
        });
    }
    let mut found = HashMap::new();
    while let Ok(Some(done)) = tokio::time::timeout_at(until.into(), tasks.join_next()).await {
        if let Ok(Some((path, facts))) = done {
            found.insert(path, facts);
        }
    }
    // What is still running finishes on its own and is ignored.
    tasks.detach_all();
    found
}

/// Memory readings used by the fit badge.
#[derive(Debug, Clone, Default)]
pub struct Hardware {
    pub free_ram_gb: f64,
    /// Free memory of one separate graphics card, if it could be read.
    pub free_gpu_gb: Option<f64>,
    /// False where the graphics reading is missing or known to be unreliable.
    pub gpu_reading_reliable: bool,
    /// Separate graphics cards. Their memory is not added up.
    pub cards: usize,
    /// One memory for the system and the graphics processor.
    pub unified: bool,
    /// What the scan keeps free for the system.
    pub kept_free_gb: Option<f64>,
}

pub(crate) fn hardware(report: &SystemDiscoveryReport, free_ram_gb: f64) -> Hardware {
    let memory = &report.memory.value;
    let gpus = &report.gpus.value;
    // What the scan says about the memory, never the vendor or the model name.
    let unified = memory.unified_memory || (!gpus.is_empty() && gpus.iter().all(|g| g.unified));
    // One shared pool is RAM: it is not counted again as graphics memory.
    let cards: Vec<_> = gpus.iter().filter(|g| !unified && !g.unified).collect();
    // A card with no total or no free memory could not be read; that is not the
    // same as 0 GB.
    let read = |g: &&crate::detect::GpuDevice| g.vram_total_gb > 0.0 && g.vram_free_known;
    let free_gpu_gb = cards.iter().copied().filter(read).map(|g| g.vram_free_gb).max_by(f64::total_cmp);
    Hardware {
        free_ram_gb,
        free_gpu_gb,
        gpu_reading_reliable: unified
            || (!report.gpus.source.contains("windows-cim") && cards.iter().all(read)),
        cards: cards.len(),
        unified,
        kept_free_gb: (memory.total_gb > 0.0).then(|| round2((memory.available_gb - memory.usable_for_models_gb).max(0.0))),
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// The badge and the sum behind it.
pub fn fit(hw: &Hardware, weights_gb: Option<f64>, context_gb: Option<f64>, projector_gb: f64, context_tokens: u64, loaded: bool) -> Fit {
    let extra_gb = round2(projector_gb + ENGINE_OVERHEAD_GB);
    let total_gb = weights_gb.zip(context_gb).map(|(w, c)| round2(w + c + extra_gb));
    let free_gb = round2(hw.free_ram_gb + hw.free_gpu_gb.unwrap_or(0.0));
    // A loaded model is already missing from the free memory, and a doubtful
    // graphics reading says nothing about what is left.
    let left_gb = total_gb
        .zip(hw.kept_free_gb)
        // Also where the graphics memory is not known and the model fits in
        // system memory, so that what the system keeps free counts.
        .filter(|(total, _)| !loaded && (hw.gpu_reading_reliable || (hw.free_gpu_gb.is_none() && *total <= hw.free_ram_gb)))
        .map(|(total, kept)| round2(free_gb - total - kept));
    let sum = Some(Sum {
        weights_gb,
        context_gb,
        extra_gb,
        context_tokens,
        total_gb,
        free_gpu_gb: hw.free_gpu_gb,
        free_ram_gb: hw.free_ram_gb,
        weights_source: if weights_gb.is_some() { Source::Measured } else { Source::Unknown },
        shared_pool: hw.unified,
        free_gb,
        kept_free_gb: hw.kept_free_gb,
        left_gb,
        gpu_reading_reliable: hw.gpu_reading_reliable,
    });
    let done = |badge, mut reason: String| {
        if hw.cards > 1 && !loaded {
            reason.push_str(&format!(" Only one of the {} graphics cards is counted.", hw.cards));
        }
        Fit { badge, reason, sum: sum.clone() }
    };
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
    let gpu_free = |gpu: f64| format!("{} GB free on the graphics card at the last scan", gpu);
    match hw.free_gpu_gb {
        Some(gpu) if total <= gpu => done(Badge::Fits, format!("About {} GB needed, {} (estimate).", total, gpu_free(gpu))),
        None if total <= hw.free_ram_gb => {
            let mut reason = format!("About {} GB needed, {} GB of memory free (estimate).", total, hw.free_ram_gb);
            if !hw.gpu_reading_reliable {
                reason.push_str(" How much graphics memory is free is not known.");
            }
            done(Badge::Fits, reason)
        }
        // More than a doubtful reading says: nothing can be concluded.
        Some(gpu) if !hw.gpu_reading_reliable => done(
            Badge::Unknown,
            format!("About {} GB needed. This computer reports {} GB of graphics memory, which may be wrong.", total, gpu),
        ),
        None if !hw.gpu_reading_reliable => done(
            Badge::Unknown,
            format!(
                "About {} GB needed, more than the {} GB of memory free. How much graphics memory is free is not known.",
                total, hw.free_ram_gb
            ),
        ),
        Some(gpu) if total <= all_free => done(
            Badge::PartlyOnGpu,
            format!("About {} GB needed, {}; the rest uses RAM and is slower (estimate).", total, gpu_free(gpu)),
        ),
        _ => done(Badge::TooLarge, format!("About {} GB needed, about {} GB free (estimate).", total, round2(all_free))),
    }
}

/// What a fit sum for any context size is worked out from.
#[derive(Debug, Clone)]
pub struct Basis {
    hw: Hardware,
    arch: Arch,
    weights_gb: Option<f64>,
    projector_gb: f64,
}

/// The estimate for starting this entry with `tokens` of context.
pub fn fit_at(e: &Entry, tokens: u64) -> Option<Fit> {
    let b = e.basis.as_ref()?;
    Some(fit(&b.hw, b.weights_gb, b.arch.context_gb(tokens, "f16"), b.projector_gb, tokens, false))
}

/// The largest of 8K, 16K, 32K and 64K that is within the model's limit and
/// fits by the estimate. A missing number gives no size.
pub fn suggest_context(
    hw: &Hardware,
    weights_gb: Option<f64>,
    arch: &Arch,
    projector_gb: f64,
    limit: Option<u64>,
    loaded: bool,
) -> Suggestion {
    let none = |why: &str| Suggestion { tokens: None, reason: format!("Not known: {why}") };
    if loaded {
        return none("it is loaded now, so free memory does not show what a new start would have.");
    }
    let Some(limit) = limit else { return none("the model's own limit is not known.") };
    if weights_gb.is_none() || arch.context_gb(1, "f16").is_none() {
        return none("its size or its context memory is not known.");
    }
    // Not one that would also be shown as short of memory.
    let fits = |tokens: &u64| {
        let f = fit(hw, weights_gb, arch.context_gb(*tokens, "f16"), projector_gb, *tokens, false);
        f.badge == Badge::Fits && f.sum.and_then(|s| s.left_gb).is_none_or(|left| left >= 0.0)
    };
    match SUGGESTED_SIZES.into_iter().filter(|s| *s <= limit).find(fits) {
        Some(tokens) => Suggestion {
            tokens: Some(tokens),
            reason: format!("{}K is the largest of 8K, 16K, 32K and 64K within the model's limit that fits by the estimate.", tokens / 1024),
        },
        None if limit < 8192 => none("the model's limit is below 8K."),
        None => none("no size from 8K up is estimated to fit."),
    }
}

fn unreadable(detail: &str) -> FileCheck {
    FileCheck { status: "unreadable", detail: detail.into(), blocked: false }
}

/// The worst file check among the records this model id names.
fn file_check(records: &[ModelFileRecord], facts: &HashMap<String, FileFacts>, model_id: &str, is_file: bool) -> Option<FileCheck> {
    use crate::model_integrity as mi;
    let mut worst: Option<(u8, FileCheck)> = None;
    for rec in records.iter().filter(|r| mi::request_names_file(model_id, r)) {
        // The same cheap check the chat gate makes before a request.
        let seen = facts.get(&rec.path);
        let touched = seen.is_some_and(|f| f.is_file && (f.size as i64 != rec.size || f.mtime_unix != rec.mtime_unix));
        let status = if mi::is_blocking(&rec.status) { rec.status.as_str() } else if touched { mi::STATUS_CHANGED } else { rec.status.as_str() };
        let (rank, plain, detail) = match status {
            mi::STATUS_QUARANTINED | mi::STATUS_MISMATCH | mi::STATUS_NOT_GGUF => (4, "suspicious", rec.detail.clone()),
            mi::STATUS_CHANGED => (3, "changed", "The file changed since it was recorded.".to_string()),
            _ if seen.is_none() => (2, "unreadable", "The file could not be looked at in time.".to_string()),
            mi::STATUS_VERIFIED => (0, "checked", rec.detail.clone()),
            _ => (1, "not_checked", rec.detail.clone()),
        };
        let check = FileCheck { status: plain, detail, blocked: rank >= 3 };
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

/// Where Ollama says a model runs.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Runs {
    Here,
    Elsewhere,
    NotSaid,
}

struct OllamaModel {
    name: String,
    size_gb: Option<f64>,
    quant: Option<String>,
    arch: Arch,
    capabilities: Option<Vec<String>>,
    runs: Runs,
}

/// A JSON answer, read only up to the byte limit.
pub(super) async fn bounded_json(mut reply: reqwest::Response) -> Option<serde_json::Value> {
    let mut body = Vec::new();
    while let Some(chunk) = reply.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_REPLY_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}

/// Ollama's installed models, or None if it does not answer. The model
/// asked about gets its detail call first, however many there are.
async fn ollama_models(engines: &Engines, client: Option<reqwest::Client>, asked: Option<&str>) -> Option<Vec<OllamaModel>> {
    let (root, client) = (&engines.ollama, client?);
    let tags = bounded_json(client.get(format!("{}/api/tags", root)).send().await.ok()?.error_for_status().ok()?).await?;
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
                runs: match m["name"].as_str() {
                    Some(name) if is_forwarded_name(name) || names_a_remote(m) => Runs::Elsewhere,
                    _ => Runs::NotSaid,
                },
            })
        })
        .collect();

    let mut calls = tokio::task::JoinSet::new();
    let mut order: Vec<usize> = (0..models.len()).collect();
    // Nothing is asked about a model already known to run elsewhere: Ollama
    // would pass the question on.
    order.retain(|i| models[*i].runs != Runs::Elsewhere);
    order.sort_by_key(|i| asked != Some(models[*i].name.as_str()));
    for (i, m) in order.into_iter().take(MAX_DETAIL_MODELS).map(|i| (i, &models[i])) {
        let req = client.post(format!("{}/api/show", root)).json(&serde_json::json!({ "model": m.name }));
        calls.spawn(async move {
            let reply = req.send().await.ok()?.error_for_status().ok()?;
            Some((i, bounded_json(reply).await?))
        });
    }
    let deadline = tokio::time::Instant::now() + engines.detail_deadline;
    while let Ok(Some(done)) = tokio::time::timeout_at(deadline, calls.join_next()).await {
        let Ok(Some((i, show))) = done else { continue };
        if !show.is_object() {
            continue;
        }
        if names_a_remote(&show) {
            models[i].runs = Runs::Elsewhere;
        } else if models[i].runs == Runs::NotSaid {
            models[i].runs = Runs::Here;
        }
        set_model_info(&mut models[i].arch, &show);
        models[i].capabilities = show["capabilities"]
            .as_array()
            .map(|a| a.iter().filter_map(|c| c.as_str()).take(16).map(|c| c.chars().take(40).collect()).collect());
    }
    Some(models)
}

/// The model a new chat starts with: the first one on this computer, in the
/// scan's order, that was not changed to refuse less.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Starting {
    /// The scan found models on this computer.
    pub local_models: bool,
    pub model: Option<StartingModel>,
    /// No model was given because of the ones changed to refuse less.
    pub changed_only: bool,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct StartingModel {
    pub source_runtime: String,
    pub model_id: String,
}

/// Reads only; nothing is loaded. A model whose header should be read and
/// could not be is an error, never a pick.
pub async fn starting_model(report: &SystemDiscoveryReport, engines: &Engines) -> Result<Starting, &'static str> {
    const UNREAD: &str = "TOOL could not check the models on this computer in time.";
    let client = is_local_http(&engines.ollama).then(|| (engines.build_client)(engines.probe_timeout)).flatten();
    let mut changed = false;
    let local_models = !report.local_models.is_empty();
    let found = |model: StartingModel| Ok(Starting { local_models, model: Some(model), changed_only: false });
    for m in &report.local_models {
        let model_id = if m.path_or_ref.is_empty() { &m.name } else { &m.path_or_ref };
        let is_path = Path::new(model_id).is_absolute();
        let file_name = Path::new(model_id).file_name().filter(|_| is_path).map(|n| n.to_string_lossy().into_owned());
        if says_refusals_removed(file_name.as_deref().unwrap_or(model_id)) || says_refusals_removed(&m.name) {
            changed = true;
            continue;
        }
        if m.source_runtime == "ollama" {
            // It runs on another computer: not asked about, and not given.
            if is_forwarded_name(model_id) {
                continue;
            }
            let ask = async {
                let url = format!("{}/api/show", engines.ollama);
                let request = client.as_ref()?.post(url).json(&serde_json::json!({ "model": model_id }));
                bounded_json(request.send().await.ok()?.error_for_status().ok()?).await
            };
            let show = tokio::time::timeout(engines.detail_deadline, ask).await.ok().flatten().ok_or(UNREAD)?;
            if names_a_remote(&show) {
                continue;
            }
            if !show["model_info"].is_object() {
                return Err(UNREAD);
            }
            let mut arch = Arch::default();
            set_model_info(&mut arch, &show);
            if arch.refusals_removed {
                changed = true;
                continue;
            }
        } else if m.endpoint.is_none() {
            let wanted = BTreeMap::from([(model_id.clone(), true)]);
            let facts = look_at(Reads::shared(), wanted, engines.file_deadline, look).await;
            let seen = facts.get(model_id).ok_or(UNREAD)?;
            if !seen.is_file {
                continue; // removed since the scan
            }
            if seen.arch.refusals_removed {
                changed = true;
                continue;
            }
            // A header that was not read through says nothing about the model.
            if seen.arch.split.is_none() {
                return Err(UNREAD);
            }
        }
        return found(StartingModel { source_runtime: m.source_runtime.clone(), model_id: model_id.clone() });
    }
    Ok(Starting { local_models, model: None, changed_only: changed })
}

/// The `model_info` of an `/api/show` answer.
pub(super) fn set_model_info(arch: &mut Arch, show: &serde_json::Value) {
    arch.make.from_engine = true;
    for (k, v) in show["model_info"].as_object().into_iter().flatten() {
        arch.set(k, v.as_u64(), v.as_str());
        for tag in v.as_array().filter(|_| k == TAGS_KEY).into_iter().flatten().take(MAX_TAGS as usize) {
            arch.set(k, None, tag.as_str());
        }
    }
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
        hosted: false,
        split_unknown: false,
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
        refusals_removed: None,
        suggested_ctx: None,
        basis: None,
    }
}

fn apply_arch(e: &mut Entry, arch: &Arch, source: Source) {
    e.declared_ctx = Field::of(source, arch.ctx);
    e.licence = Field::of(source, arch.licence.clone());
    if arch.refusals_removed {
        e.refusals_removed = Some("header");
    }
}

/// A name outranks the header: it is what the owner can see. Of a path only
/// the file name counts, not the folders it is in.
fn mark_refusals_removed(e: &mut Entry) {
    let id = if Path::new(&e.model_id).is_absolute() { Path::new(&e.model_id).file_name() } else { None };
    let id = id.map_or_else(|| e.model_id.clone(), |n| n.to_string_lossy().into_owned());
    if says_refusals_removed(&id) || says_refusals_removed(&e.name) {
        e.refusals_removed = Some("name");
    }
}

/// Dense or a mixture of experts, for a model this computer runs. None:
/// nothing is shown (another computer runs it, or it is not a model).
pub(super) fn make_of(e: &Entry) -> Option<Make> {
    let arch = &e.basis.as_ref().filter(|_| e.group == Group::Device)?.arch;
    Some(arch.make.make(arch.split))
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
    let loaded = e.loaded.value == Some(true);
    e.fit = fit(hw, weights, context_gb, projector, tokens, loaded);
    if let Some(sum) = e.fit.sum.as_mut().filter(|s| s.weights_gb.is_some()) {
        sum.weights_source = e.disk_gb.source;
    }
    e.memory_gb = Field::of(Source::Estimated, e.fit.sum.as_ref().and_then(|s| s.total_gb));
    e.suggested_ctx = Some(suggest_context(hw, weights, arch, projector, e.declared_ctx.value, loaded));
    e.basis = Some(Box::new(Basis { hw: hw.clone(), arch: arch.clone(), weights_gb: weights, projector_gb: projector }));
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

/// Median of the speeds recorded for this model in recent replies. It is
/// "reported" only when every reply in it had a reported token count.
fn speeds(state: &AppState) -> HashMap<(String, String), (f64, Source)> {
    let mut all: HashMap<(String, String), (Vec<f64>, Source)> = HashMap::new();
    for u in state.db.list_usage_with_speed().unwrap_or_default() {
        if u.tok_per_sec.is_finite() && u.tok_per_sec > 0.0 {
            let (v, source) = all.entry((u.provider, u.model_id)).or_insert_with(|| (Vec::new(), Source::Reported));
            v.push(u.tok_per_sec);
            if u.cache.tok_per_sec_source.as_deref() != Some(WHOLE_REPLY) {
                *source = Source::Estimated;
            }
        }
    }
    all.into_iter()
        .map(|(k, (mut v, source))| {
            v.sort_by(f64::total_cmp);
            (k, (v[v.len() / 2], source))
        })
        .collect()
}

pub struct Gathered {
    pub entries: Vec<Entry>,
    pub notes: Vec<String>,
    /// The hardware scan has finished.
    pub scanned: bool,
    /// Engines that did not answer.
    pub silent: Vec<&'static str>,
}

/// No linked device reports models to the gateway yet, so the Fleet group is
/// empty. The sample nodes in the fleet screen are never read here.
pub const NO_FLEET: &str = "No linked device has reported models.";

pub async fn gather(state: &AppState, engines: &Engines, context_needed: u64) -> Gathered {
    gather_for(state, engines, context_needed, None).await
}

/// `gather` with one model the caller is asking about.
pub async fn gather_for(state: &AppState, engines: &Engines, context_needed: u64, asked: Option<&Key>) -> Gathered {
    let report = state.discovery.read().unwrap().clone();
    let mut notes = Vec::new();
    let (records, records_read) = match state.db.list_model_files() {
        Ok(r) => (r, true),
        Err(_) => {
            notes.push(RECORDS_UNREADABLE.to_string());
            (Vec::new(), false)
        }
    };
    let residency = crate::runtime::residency::global_warm_residency_manager();
    // Building a client blocks the task, so it is done before any request
    // starts its time limit.
    let client = is_local_http(&engines.ollama).then(|| (engines.build_client)(engines.probe_timeout)).flatten();
    let (ollama_ps, ollama, llama) = tokio::join!(
        residency.probe_engine_residency("ollama", &engines.ollama, None),
        ollama_models(engines, client, asked.filter(|k| k.provider == "ollama").map(|k| k.model_id.as_str())),
        residency.probe_engine_residency("llamacpp", &engines.llamacpp, None),
    );
    let ollama_ps = ollama_ps.ok().filter(|s| s.status == "running");
    let llama = llama.ok().filter(|s| s.status == "running");
    let mut silent = Vec::new();
    if ollama.is_none() {
        silent.push("ollama");
    }
    if llama.is_none() {
        silent.push("llamacpp");
    }

    let Some(report) = report else {
        notes.push("The hardware scan has not finished. Open Hardware & Models, then refresh.".into());
        return Gathered { entries: Vec::new(), notes, scanned: false, silent };
    };
    let run_of = |id: &str| report.runtimes.iter().any(|r| r.id == id && r.status == "running");
    if !run_of("lmstudio") {
        silent.push("lmstudio");
    }
    let run = crate::engine_host::running(engines.host.as_ref());
    // Every file needed below, read once: true where the header is wanted.
    let mut paths: BTreeMap<String, bool> = records.iter().map(|r| (r.path.clone(), false)).collect();
    for m in report.local_models.iter().filter(|m| m.source_runtime != "ollama" && m.endpoint.is_none()) {
        paths.insert(if m.path_or_ref.is_empty() { m.name.clone() } else { m.path_or_ref.clone() }, true);
    }
    let hosted_file = run.as_ref().and_then(|run| {
        records.iter().map(|r| r.path.as_str()).find(|p| crate::engine_host::model_id_of(p) == run.model_file)
    });
    if let Some(p) = hosted_file {
        paths.insert(p.to_string(), true);
    }
    let wanted: Vec<String> = paths.keys().cloned().collect();
    let facts = look_at(Reads::shared(), paths, engines.file_deadline, look).await;
    let missed = |path: &str| wanted.iter().any(|w| w == path) && !facts.contains_key(path);
    let hw = hardware(&report, (engines.free_ram_gb)());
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
        if m.runs != Runs::Here {
            not_on_this_computer(&mut e, m.runs);
            entries.push(e);
            continue;
        }
        if let Some(ps) = &ollama_ps {
            let resident = ps.resident_models.iter().find(|r| r.model_id == m.name);
            e.loaded = Field::of(Source::Reported, Some(resident.is_some()));
            e.loaded_ctx = Field::of(Source::Reported, resident.and_then(|r| r.loaded_ctx).map(|c| c as u64));
        }
        apply_fit(&mut e, &hw, &m.arch, m.size_gb, 0.0, context_needed);
        entries.push(e);
    }

    // Model files and LM Studio, from the last scan.
    let mut llama_matched = false;
    for m in report.local_models.iter().filter(|m| m.source_runtime != "ollama") {
        let is_file = m.endpoint.is_none();
        let model_id = if m.path_or_ref.is_empty() { &m.name } else { &m.path_or_ref };
        let seen = facts.get(model_id).filter(|_| is_file);
        if seen.is_some_and(|f| !f.is_file) {
            continue; // removed since the scan
        }
        // Named as the chat names it.
        let provider = match m.source_runtime.as_str() {
            "lmstudio" => "lmstudio",
            "basalt" => "basalt",
            _ => "llamacpp",
        };
        let mut e = blank(provider, model_id, m.endpoint.clone(), &m.name);
        let resident = llama
            .as_ref()
            .filter(|_| provider != "basalt")
            .and_then(|s| s.resident_models.iter().find(|r| same_file(&r.model_id, model_id)));
        e.quant = Field::of(Source::Estimated, quant_in_name(&m.name));
        let (arch, weights, projector) = seen.map_or_else(Default::default, |f| file_facts(&mut e, f));
        if is_file {
            e.running = resident.is_some();
            if llama.is_some() {
                e.loaded = Field::of(Source::Reported, Some(resident.is_some()));
            }
        } else {
            e.running = run_of(&m.source_runtime);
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

    if let Some((run, file)) = run.as_ref().zip(hosted_file) {
        let seen = facts.get(file).cloned().unwrap_or_default();
        // What the server says it loaded, not what TOOL asked for.
        // The status asks the server: it gets the same limit as the other probes.
        let host = crate::engine_host::handle(engines.host.as_ref());
        let status = tokio::time::timeout(engines.probe_timeout, host.status()).await;
        let context = status.ok().and_then(|s| s.metrics.context_per_slot);
        add_hosted(&mut entries, &seen, file, &hw, run, context, context_needed);
    }

    for e in entries.iter_mut() {
        let is_file = e.provider != "ollama" && facts.get(&e.model_id).is_some_and(|f| f.is_file);
        e.file_check = if e.group != Group::Device {
            None
        } else if !records_read {
            Some(unreadable(RECORDS_UNREADABLE))
        } else {
            file_check(&records, &facts, &e.model_id, is_file).or_else(|| {
                (e.provider == "ollama").then(|| FileCheck {
                    status: "not_checked",
                    detail: "TOOL has not checked Ollama's copy of this model.".into(),
                    blocked: false,
                })
            })
        };
        // The server's entry is named for the model, not for its file.
        let own_file = match hosted_file {
            Some(file) if e.aka.iter().any(|k| k.model_id == file) => file,
            _ => e.model_id.as_str(),
        };
        if e.group == Group::Device && e.provider != "ollama" && !e.blocked() && missed(own_file) {
            e.file_check = Some(unreadable("The file could not be looked at in time."));
        }
        // A part of several files cannot be chosen.
        let split = facts.get(own_file).filter(|f| f.is_file && e.provider != "ollama").map(|f| f.arch.split);
        // The server TOOL started refuses split files itself.
        e.split_unknown = !e.hosted && split == Some(None);
        mark_embedding(e);
        mark_refusals_removed(e);
        if split == Some(Some(true)) {
            e.not_for_chat = Some("Models split over several files are not supported yet.");
        }
    }

    let mut stub = blank("local_builtin", "qwen3-4b-local", None, "Built-in diagnostic (not a real model)");
    stub.running = true;
    stub.not_for_chat = Some("It only echoes text for testing.");
    stub.fit = Fit { badge: Badge::Unknown, reason: "It is not a real model.".into(), sum: None };
    entries.push(stub);

    let mut configured: Vec<String> = state.vault.listed_providers();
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
        let known = speeds.get(&(e.provider.clone(), e.model_id.clone()));
        e.tok_per_sec = known.map_or_else(Field::unknown, |&(speed, source)| Field::of(source, Some(speed)));
    }
    // The same model can be found twice (two scan folders).
    let mut seen = BTreeMap::new();
    entries.retain(|e| seen.insert((e.provider.clone(), e.model_id.clone(), e.hosted), ()).is_none());
    Gathered { entries, notes, scanned: true, silent }
}

/// An Ollama model that is not known to run on this computer. It is treated
/// as a paid service on the internet with no known price.
fn not_on_this_computer(e: &mut Entry, runs: Runs) {
    e.destination = Destination::Internet;
    e.group = Group::Api;
    e.paid = true;
    e.disk_gb = Field::unknown();
    let (device, badge, reason) = match runs {
        Runs::Elsewhere => ("Third-party API", Badge::NotHere, "Ollama runs it on another computer."),
        _ => (LOCATION_UNKNOWN, Badge::Unknown, NOT_SAID),
    };
    e.device = device.into();
    if runs == Runs::Elsewhere {
        e.not_for_chat = Some(NOT_SENT);
    }
    e.fit = Fit { badge, reason: reason.into(), sum: None };
}

/// The server TOOL started and the file it serves are one entry, named as the
/// chat names the server.
fn add_hosted(entries: &mut Vec<Entry>, seen: &FileFacts, file: &str, hw: &Hardware, run: &Running, context: Option<u64>, needed: u64) {
    let serves = |file: &str| crate::engine_host::model_id_of(file) == run.model_file;
    let mut aka = vec![Key { provider: "llamacpp".into(), model_id: file.into(), hosted: false }];
    entries.retain(|e| {
        let same = e.provider != "ollama" && serves(&e.model_id);
        if same && e.provider != "llamacpp" {
            aka.push(Key::of(e));
        }
        !same
    });
    let mut e = blank("llamacpp", &run.model_id, Some(run.base_url.clone()), &run.model_id);
    let (arch, weights, projector) = file_facts(&mut e, seen);
    e.quant = Field::of(Source::Estimated, quant_in_name(&run.model_id));
    e.aka = aka;
    e.hosted = true;
    e.running = run.ready;
    e.loaded = Field::of(Source::Reported, Some(run.ready));
    e.loaded_ctx = Field::of(Source::Reported, context);
    apply_fit(&mut e, hw, &arch, weights, projector, needed);
    entries.push(e);
}

/// Size, shape and projector of a model file.
fn file_facts(e: &mut Entry, facts: &FileFacts) -> (Arch, Option<f64>, f64) {
    let size = facts.is_file.then(|| round2(facts.size as f64 / GIB));
    e.disk_gb = Field::of(Source::Measured, size);
    apply_arch(e, &facts.arch, Source::Reported);
    // One part's size is not the model's size.
    let weights = size.filter(|_| facts.arch.split != Some(true));
    (facts.arch.clone(), weights, facts.projector_gb)
}
