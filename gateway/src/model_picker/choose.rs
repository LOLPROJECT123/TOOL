//! The list's data types and the automatic choice.
//!
//! `choose` is a pure function: the same input gives the same answer. It
//! drops what the privacy level does not allow before it ranks anything.

use crate::providers::Destination;
use crate::router::TaskType;
use serde::Serialize;
use std::collections::BTreeMap;

/// Fewest sandbox-judged attempts before a pass rate counts.
pub const MIN_SAMPLES: u32 = 3;

/// Where a value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Measured,
    Reported,
    Estimated,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Field<T> {
    pub value: Option<T>,
    pub source: Source,
}

impl<T> Field<T> {
    pub fn unknown() -> Self {
        Field { value: None, source: Source::Unknown }
    }
    pub fn of(source: Source, value: Option<T>) -> Self {
        match value {
            Some(v) => Field { value: Some(v), source },
            None => Self::unknown(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Badge {
    Fits,
    PartlyOnGpu,
    TooLarge,
    Unknown,
    /// Runs on someone else's computer.
    NotHere,
}

/// The sum behind a badge. Every number is an estimate or a reading in GB.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Sum {
    pub weights_gb: Option<f64>,
    pub context_gb: Option<f64>,
    pub extra_gb: f64,
    pub context_tokens: u64,
    pub total_gb: Option<f64>,
    pub free_gpu_gb: Option<f64>,
    pub free_ram_gb: f64,
    /// Where the size of the model file came from.
    pub weights_source: Source,
    /// The graphics processor and the system use one memory, counted once.
    pub shared_pool: bool,
    /// The memory free for the split below: the one pool, or RAM and one card.
    pub free_gb: f64,
    /// What the hardware scan keeps free for the system (estimate).
    pub kept_free_gb: Option<f64>,
    /// Free memory after the model and what the system keeps. Negative: short.
    pub left_gb: Option<f64>,
    /// False: the graphics figure may be wrong.
    pub gpu_reading_reliable: bool,
}

/// The context size TOOL suggests, and why. No size means "not known".
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    pub tokens: Option<u64>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Fit {
    pub badge: Badge,
    pub reason: String,
    pub sum: Option<Sum>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FileCheck {
    /// checked | suspicious | changed | not_checked | unreadable
    pub status: &'static str,
    pub detail: String,
    pub blocked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Price {
    pub input_per_m: f64,
    pub output_per_m: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Device,
    Fleet,
    Api,
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub provider: String,
    pub model_id: String,
    /// The server TOOL started. It is chosen by its own kind of key.
    pub hosted: bool,
    /// The file header was not read far enough to tell whether it is split.
    pub split_unknown: bool,
    /// Other names this same entry has (a file that a server is serving).
    pub aka: Vec<Key>,
    pub endpoint: Option<String>,
    pub name: String,
    pub group: Group,
    pub device: String,
    #[serde(skip)]
    pub destination: Destination,
    pub disk_gb: Field<f64>,
    pub quant: Field<String>,
    pub declared_ctx: Field<u64>,
    pub loaded_ctx: Field<u64>,
    pub loaded: Field<bool>,
    pub licence: Field<String>,
    pub tok_per_sec: Field<f64>,
    pub capabilities: Field<Vec<String>>,
    pub fit: Fit,
    pub memory_gb: Field<f64>,
    pub file_check: Option<FileCheck>,
    /// The engine that serves it is answering with this model available.
    pub running: bool,
    /// Leaves this computer and is billed by a provider.
    pub paid: bool,
    pub price: Option<Price>,
    /// Why this entry is never picked automatically (embedding model, stub).
    pub not_for_chat: Option<&'static str>,
    /// How it was recognised as changed to refuse less: "name" or "header".
    /// Such a model is used only when the owner chooses it.
    pub refusals_removed: Option<&'static str>,
    pub suggested_ctx: Option<Suggestion>,
    /// What a fit sum for another context size is worked out from.
    #[serde(skip)]
    pub basis: Option<Box<super::gather::Basis>>,
}

impl Entry {
    pub fn blocked(&self) -> bool {
        self.file_check.as_ref().is_some_and(|c| c.blocked)
    }
}

/// The device label of a model whose engine did not say where it runs.
pub const LOCATION_UNKNOWN: &str = "Location unknown";
pub const NOT_SAID: &str = "Ollama did not say where it runs.";
pub const SPLIT_UNKNOWN: &str = "TOOL could not tell whether this model is split over several files.";
pub const NOT_SENT: &str = "TOOL does not send to models that run on another computer.";
pub const NOT_ON_ITS_OWN: &str = "It was changed so it refuses less, so TOOL does not choose it on its own.";

/// Said when an engine loaded a smaller context than the chat needs. The
/// engine's settings are not changed by TOOL.
pub fn context_short(e: &Entry, needed: u64) -> Option<String> {
    let loaded = e.loaded_ctx.value.filter(|loaded| *loaded < needed)?;
    let (engine, what) = match e.provider.as_str() {
        "ollama" => ("Ollama", "set a larger context length in Ollama and load the model again. TOOL does not change Ollama's settings"),
        "lmstudio" => ("LM Studio", "load the model again in LM Studio with a larger context"),
        _ if e.hosted => ("llama.cpp", "stop the server and start it again with a larger context size"),
        _ => ("llama.cpp", "restart that server with a larger context size"),
    };
    Some(format!(
        "{engine} loaded it with a context of {loaded} tokens (reported), and this chat needs about {needed} (estimate). Shorten the chat, or {what}."
    ))
}

/// May anything be sent to this entry at this privacy class?
/// Unknown classes count as Local Only.
pub fn privacy_allows(privacy_class: &str, e: &Entry) -> bool {
    match crate::privacy::normalize(privacy_class) {
        "api_ok" => true,
        "self_hosted" => e.destination != Destination::Internet,
        "fleet" => e.destination != Destination::Internet && e.destination != Destination::LocalNetwork,
        _ => matches!(e.destination, Destination::InProcess | Destination::ThisComputer) && e.group != Group::Fleet,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct Key {
    pub provider: String,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not", deserialize_with = "flag")]
    pub hosted: bool,
}

/// `null` and absent both mean no.
fn flag<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(<Option<bool> as serde::Deserialize>::deserialize(d)?.unwrap_or(false))
}

impl Key {
    pub fn is(&self, e: &Entry) -> bool {
        (e.provider == self.provider && e.model_id == self.model_id && e.hosted == self.hosted) || e.aka.contains(self)
    }
    pub fn of(e: &Entry) -> Key {
        Key { provider: e.provider.clone(), model_id: e.model_id.clone(), hosted: e.hosted }
    }
}

pub struct Input<'a> {
    pub entries: &'a [Entry],
    pub task: TaskType,
    /// What the request really needs: prompt, room for the reply, history.
    pub context_needed: u64,
    pub privacy_class: &'a str,
    pub allow_paid: bool,
    /// (provider, model_id) -> (passes, attempts) from sandbox-judged runs.
    pub results: &'a BTreeMap<(String, String), (u32, u32)>,
    pub pin: Option<&'a Key>,
    /// Why a pinned model that is not listed cannot be checked right now.
    pub pin_unchecked: Option<String>,
    /// The model the chat would use anyway.
    pub default: Option<&'a Key>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunnerUp {
    pub model: Key,
    pub why_not: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Choice {
    /// pinned | pinned_unavailable | chosen | default | none
    pub status: &'static str,
    pub pick: Option<Key>,
    pub reasons: Vec<String>,
    pub runners_up: Vec<RunnerUp>,
}

/// Why the automatic choice must skip an entry the privacy level allows.
fn excluded(input: &Input, e: &Entry) -> Option<String> {
    if e.blocked() {
        return Some("Its file failed the file check.".into());
    }
    if let Some(check) = e.file_check.as_ref().filter(|c| c.status == "unreadable") {
        return Some(check.detail.clone());
    }
    if let Some(why) = e.not_for_chat {
        return Some(why.into());
    }
    if e.split_unknown {
        return Some(SPLIT_UNKNOWN.into());
    }
    if crate::providers::is_local_engine(&e.provider) && crate::providers::model_origin::is_forwarded_name(&e.model_id) {
        return Some("Its name asks Ollama to run it on another computer.".into());
    }
    if e.refusals_removed.is_some() {
        return Some(NOT_ON_ITS_OWN.into());
    }
    if e.group == Group::Fleet {
        return Some("Using another device needs that device's consent, which is not available yet.".into());
    }
    if !e.running {
        return Some("It is not running. Start it in your engine first.".into());
    }
    if e.fit.badge == Badge::TooLarge {
        return Some("It is too large for this computer.".into());
    }
    if let Some(ctx) = e.loaded_ctx.value.or(e.declared_ctx.value) {
        if ctx < input.context_needed {
            return Some(format!("Its context window is {} tokens; this needs {}.", ctx, input.context_needed));
        }
    }
    if e.paid {
        if !input.allow_paid {
            return Some("It costs money and you have not allowed paid models here.".into());
        }
        if e.price.is_none() {
            return Some("Its price is unknown.".into());
        }
    }
    None
}

fn fit_rank(b: Badge) -> u8 {
    match b {
        Badge::Fits | Badge::NotHere => 0,
        Badge::PartlyOnGpu => 1,
        Badge::Unknown => 2,
        Badge::TooLarge => 3,
    }
}

/// A pass rate in thousandths, only with enough attempts and only for coding
/// (the stored runs are code tests).
fn pass_rate(input: &Input, e: &Entry) -> Option<u32> {
    if input.task != TaskType::Coding {
        return None;
    }
    let (passes, n) = *input.results.get(&(e.provider.clone(), e.model_id.clone()))?;
    (n >= MIN_SAMPLES).then(|| passes * 1000 / n)
}

fn price_of(e: &Entry) -> f64 {
    e.price.as_ref().map_or(0.0, |p| p.input_per_m + p.output_per_m)
}

/// Best first: local before paid, then fit, pass rate, already loaded,
/// price, measured speed, and the name so ties are stable.
fn compare(input: &Input, a: &Entry, b: &Entry) -> (std::cmp::Ordering, &'static str) {
    use std::cmp::Ordering::Equal;
    let steps: [(std::cmp::Ordering, &'static str); 6] = [
        (a.paid.cmp(&b.paid), "It costs money; a model on your own hardware comes first."),
        (fit_rank(a.fit.badge).cmp(&fit_rank(b.fit.badge)), "It fits this computer less well."),
        (
            pass_rate(input, b).cmp(&pass_rate(input, a)),
            "It passed fewer code tests here, or has too few runs to tell.",
        ),
        ((b.loaded.value == Some(true)).cmp(&(a.loaded.value == Some(true))), "It is not loaded, so it starts slower."),
        (price_of(a).total_cmp(&price_of(b)), "It costs more."),
        (
            b.tok_per_sec.value.unwrap_or(0.0).total_cmp(&a.tok_per_sec.value.unwrap_or(0.0)),
            "It was slower here, or its speed is not measured.",
        ),
    ];
    for (ord, why) in steps {
        if ord != Equal {
            return (ord, why);
        }
    }
    ((&a.provider, &a.model_id).cmp(&(&b.provider, &b.model_id)), "Equal in every way we know; chosen by name.")
}

/// Is anything known about this entry that could justify picking it?
fn has_evidence(input: &Input, e: &Entry) -> bool {
    matches!(e.fit.badge, Badge::Fits | Badge::PartlyOnGpu)
        || e.loaded.value == Some(true)
        || e.tok_per_sec.value.is_some()
        || pass_rate(input, e).is_some()
        || e.paid
}

fn describe(input: &Input, e: &Entry) -> Vec<String> {
    let mut r = Vec::new();
    r.push(if e.paid {
        match &e.price {
            Some(p) => format!("Paid: ${} per million input tokens, ${} per million output tokens.", p.input_per_m, p.output_per_m),
            None => "Paid: price unknown.".into(),
        }
    } else {
        format!("Runs on {}, with no provider charge.", e.device.to_lowercase())
    });
    if matches!(e.fit.badge, Badge::Fits | Badge::PartlyOnGpu | Badge::Unknown) {
        r.push(e.fit.reason.clone());
    }
    if e.loaded.value == Some(true) {
        r.push("It is already loaded.".into());
    }
    if let Some((p, n)) = input.results.get(&(e.provider.clone(), e.model_id.clone())) {
        if pass_rate(input, e).is_some() {
            r.push(format!("Passed {} of {} code tests here.", p, n));
        }
    }
    if let Some(s) = e.tok_per_sec.value {
        r.push(format!("About {} tokens per second here (estimate).", s));
    }
    r
}

pub fn choose(input: &Input) -> Choice {
    // The privacy level comes first: nothing it forbids is ever ranked.
    let allowed: Vec<&Entry> = input.entries.iter().filter(|e| privacy_allows(input.privacy_class, e)).collect();

    if let Some(pin) = input.pin {
        let unavailable = |why: String| Choice {
            status: "pinned_unavailable",
            pick: None,
            reasons: vec![why, "Your pinned model was not replaced. Choose another one or remove the pin.".into()],
            runners_up: vec![],
        };
        let Some(e) = input.entries.iter().find(|e| pin.is(e)) else {
            let gone = format!("The pinned model {} is not available any more.", pin.model_id);
            return unavailable(input.pin_unchecked.clone().unwrap_or(gone));
        };
        if e.blocked() {
            return unavailable(format!("The pinned model {} failed the file check.", e.name));
        }
        if let Some(why) = e.not_for_chat {
            return unavailable(format!("{} The pinned model {} cannot be used.", why, e.name));
        }
        if !allowed.iter().any(|a| pin.is(a)) {
            if e.device == LOCATION_UNKNOWN {
                return unavailable(format!("{} That is why the pinned model {} cannot be used here.", NOT_SAID, e.name));
            }
            return unavailable(format!("The privacy level does not allow the pinned model {}.", e.name));
        }
        let mut reasons = vec!["You pinned this model to this chat.".to_string()];
        if !e.running {
            reasons.push("Start it in your engine first.".into());
        }
        reasons.extend(describe(input, e));
        return Choice { status: "pinned", pick: Some(Key::of(e)), reasons, runners_up: vec![] };
    }

    let (mut eligible, mut skipped): (Vec<&Entry>, Vec<(&Entry, String)>) = (Vec::new(), Vec::new());
    for e in &allowed {
        match excluded(input, e) {
            Some(why) => skipped.push((e, why)),
            None => eligible.push(e),
        }
    }
    eligible.sort_by(|a, b| compare(input, a, b).0);

    // `kept`: the winner is the current model, not the best of a ranking.
    let others = |winner: Option<&Entry>, kept: bool| -> Vec<RunnerUp> {
        let ranked = eligible
            .iter()
            .filter(|e| winner.map_or(true, |w| Key::of(w) != Key::of(e)))
            .map(|e| RunnerUp {
                model: Key::of(e),
                why_not: match winner {
                    Some(_) if kept => "Your current model was kept.".into(),
                    Some(w) => compare(input, w, e).1.into(),
                    None => "Not enough is known about it.".into(),
                },
            });
        ranked
            .chain(skipped.iter().map(|(e, why)| RunnerUp { model: Key::of(e), why_not: why.clone() }))
            .take(2)
            .collect()
    };

    match eligible.first() {
        Some(best) if has_evidence(input, best) => Choice {
            status: "chosen",
            pick: Some(Key::of(best)),
            reasons: describe(input, best),
            runners_up: others(Some(best), false),
        },
        _ => {
            let fallback = input.default.and_then(|d| eligible.iter().find(|e| d.is(e)));
            let reasons = match fallback {
                Some(e) => {
                    let mut r = vec!["Your current model was kept.".to_string()];
                    r.extend(describe(input, e));
                    r
                }
                None if eligible.is_empty() => vec!["Nothing usable is running.".to_string()],
                None => vec!["Not enough data to choose, and there is no default that can be used. Choose a model yourself.".to_string()],
            };
            Choice {
                status: if fallback.is_some() { "default" } else { "none" },
                pick: fallback.map(|e| Key::of(e)),
                reasons,
                runners_up: others(fallback.copied(), true),
            }
        }
    }
}
