//! Turns a request into a [`Plan`], or says in plain words why not. Arm A is
//! the baseline; arm B differs from it in exactly one setting. The model is
//! the same: only a registered LoRA adapter may change the served id.

use crate::db::Database;
use crate::lora_adapters::manifest::{served_key, Engine};
use crate::providers::{destination, is_local_engine, is_third_party_api, validate_endpoint, Destination, SecretVault};
use crate::skill_packs::{prompt::PROMPT_MAX_BYTES, source, store as skills};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const MAX_TOKEN_CAP: i64 = 250_000;
pub const DEFAULT_TRIALS: u32 = 3;
pub const MAX_TRIALS: u32 = 5;
/// Every provider path asks for at least this many output tokens, so a
/// smaller setting would change nothing.
pub const MIN_MAX_TOKENS: u32 = 512;
pub const MAX_MAX_TOKENS: u32 = 4096;
pub const DEFAULT_MAX_TOKENS: u32 = 1024;
pub const DEFAULT_TEMPERATURE: f32 = 0.2;
pub const BUILTIN_REFUSAL: &str =
    "This is a built-in test reply, not a model. Connect a local model or pick a provider first.";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArmRequest {
    pub strategy: Option<String>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub skill: Option<String>,
    pub adapter: Option<String>,
    /// TOOL's own system prompt: "on" (the default) or "off".
    pub tool_prompt: Option<String>,
}

/// The caller is never read from here: it comes from the sign-in.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    pub provider: Option<String>,
    pub model_id: Option<String>,
    pub endpoint: Option<String>,
    pub privacy_class: Option<String>,
    pub a: Option<ArmRequest>,
    pub b: Option<ArmRequest>,
    pub trials: Option<u32>,
    pub token_cap: Option<i64>,
    /// Money for the whole run; needed when it calls a paid model.
    pub budget_usd: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    Solo,
    Vote,
    Debate,
    Cascade,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Switch {
    On,
    Off,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Settings {
    pub strategy: Strategy,
    pub temperature: f32,
    pub max_tokens: u32,
    pub skill: Option<String>,
    pub adapter: Option<String>,
    pub tool_prompt: Switch,
}

/// An approved skill version, fixed for the whole run.
#[derive(Debug, Clone, Serialize)]
pub struct PinnedSkill {
    pub name: String,
    pub version_id: String,
    pub content_sha256: String,
    /// The system message sent; not stored.
    #[serde(skip)]
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PinnedAdapter {
    pub name: String,
    pub manifest_sha256: String,
    pub served_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Arm {
    pub label: &'static str,
    pub settings: Settings,
    pub model_id: String,
    pub skill: Option<PinnedSkill>,
    pub adapter: Option<PinnedAdapter>,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub provider: String,
    pub model_id: String,
    pub endpoint: Option<String>,
    /// What the caller asked for; the effective class is re-read before
    /// every call.
    pub privacy_class: String,
    pub trials: u32,
    pub token_cap: i64,
    /// As asked for. Checked when the run starts (`budget::check`), so that
    /// an estimate needs none.
    pub budget_usd: Option<f64>,
    pub arms: [Arm; 2],
    /// The one setting arm B changes.
    pub changed: &'static str,
}

impl Plan {
    pub fn destination(&self) -> Destination {
        destination(&self.provider, self.endpoint.as_deref())
    }

    pub fn endpoint_kind(&self) -> &'static str {
        match self.destination() {
            Destination::ThisComputer | Destination::InProcess => "local",
            Destination::LocalNetwork => "self_hosted",
            Destination::Internet => "third_party",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Refused(pub StatusCode, pub String);

fn bad(msg: impl Into<String>) -> Refused {
    Refused(StatusCode::BAD_REQUEST, msg.into())
}

fn conflict(msg: impl Into<String>) -> Refused {
    Refused(StatusCode::CONFLICT, msg.into())
}

/// Why this provider may not be sent anything under `class` (the effective
/// class right now), or `None`.
pub fn privacy_refusal(db: &Database, provider: &str, endpoint: Option<&str>, class: &str) -> Option<String> {
    crate::providers::privacy_refusal_for(class, provider, endpoint).map(|r| crate::privacy::named(db, r).to_string())
}

/// The approved, active version of a skill and its text.
pub fn load_skill(db: &Database, name: &str) -> Result<PinnedSkill, String> {
    let msg = |r: crate::skill_packs::Refusal| r.message().to_string();
    let list = skills::list(db).map_err(msg)?;
    let entry = list.iter().find(|s| s["name"] == name).ok_or("No skill has this name.")?;
    let version_id = entry["active_version_id"]
        .as_str()
        .ok_or("That skill is off: approve a version and switch to it first.")?
        .to_string();
    // Re-checks approval, block findings and the stored hashes.
    let content_sha256 = skills::verify_for_activation(db, name, &version_id).map_err(msg)?;
    let files = db.with_conn(|c| Ok(skills::files(c, &version_id)?)).map_err(|e| e.to_string())?;
    if !skills::files_match(&files, &content_sha256) {
        return Err("The stored files of that skill no longer match their hash.".into());
    }
    let body = files
        .iter()
        .find(|f| f.path == "SKILL.md")
        .and_then(|f| source::front_matter(&f.body).ok())
        .map(|(_, body)| body.trim_end().to_string())
        .ok_or("That skill has no readable SKILL.md.")?;
    if body.len() > PROMPT_MAX_BYTES {
        return Err("That skill's text is too long to send.".into());
    }
    let text = format!("Use the guidance below for the task.\n\n## Skill: {name}\n{body}");
    Ok(PinnedSkill { name: name.into(), version_id, content_sha256, text })
}

fn load_adapter(db: &Database, name: &str, provider: &str, base_model: &str) -> Result<PinnedAdapter, Refused> {
    let rows = crate::lora_adapters::store::live(db).map_err(|_| conflict("The adapter records could not be read."))?;
    let row = rows.iter().find(|r| r.name == name).ok_or_else(|| bad("No LoRA adapter has this name."))?;
    let v = row.verify().ok_or_else(|| conflict("That adapter's stored record is damaged. Remove it in LoRA adapters."))?;
    let m = &v.manifest;
    if m.serving.engine != Engine::LlamaCpp || provider != "llamacpp" {
        return Err(bad("An adapter comparison needs the llama.cpp provider and an adapter registered for llama.cpp."));
    }
    let file = m.base.path.as_deref().map(Path::new);
    let base_ids = [
        Some(served_key(&m.base.name)),
        file.and_then(|p| p.file_name()).map(|f| served_key(&f.to_string_lossy())),
        file.and_then(|p| p.file_stem()).map(|f| served_key(&f.to_string_lossy())),
    ];
    let asked = served_key(base_model);
    if !base_ids.iter().flatten().any(|b| *b == asked) {
        return Err(bad(format!(
            "The model you chose is not the base this adapter was registered for ({}). Use that base model's id.",
            m.base.name
        )));
    }
    let served_id = m.served_as.first().cloned().ok_or_else(|| bad("That adapter has no served id."))?;
    if m.served_as.iter().any(|s| served_key(s) == asked) {
        return Err(bad("The base model id must differ from the id the adapter is served as."));
    }
    crate::model_integrity::gate_chat_request(db, "benchmark", &[served_id.as_str()]).map_err(conflict)?;
    Ok(PinnedAdapter { name: name.into(), manifest_sha256: row.manifest_sha256.clone(), served_id })
}

fn settings(req: &ArmRequest) -> Result<Settings, Refused> {
    let strategy = match req.strategy.as_deref().unwrap_or("solo") {
        "solo" => Strategy::Solo,
        "vote" => Strategy::Vote,
        "debate" => Strategy::Debate,
        "cascade" => Strategy::Cascade,
        _ => return Err(bad("Strategy must be solo, vote, debate or cascade.")),
    };
    let temperature = req.temperature.unwrap_or(DEFAULT_TEMPERATURE);
    if !(temperature.is_finite() && (0.0..=2.0).contains(&temperature)) {
        return Err(bad("Temperature must be from 0 to 2."));
    }
    let max_tokens = req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
    if !(MIN_MAX_TOKENS..=MAX_MAX_TOKENS).contains(&max_tokens) {
        return Err(bad(format!(
            "Max output tokens must be from {MIN_MAX_TOKENS} to {MAX_MAX_TOKENS}. Smaller values would change nothing: this app always asks for at least {MIN_MAX_TOKENS}."
        )));
    }
    let named = |v: &Option<String>| -> Result<Option<String>, Refused> {
        match v {
            Some(s) if s.len() > 64 => Err(bad("Skill and adapter names are at most 64 characters.")),
            other => Ok(other.clone().filter(|s| !s.is_empty())),
        }
    };
    let tool_prompt = match req.tool_prompt.as_deref().unwrap_or("on") {
        "on" => Switch::On,
        "off" => Switch::Off,
        _ => return Err(bad("TOOL's own instructions must be on or off.")),
    };
    let skill = named(&req.skill)?;
    let adapter = named(&req.adapter)?;
    Ok(Settings { strategy, temperature, max_tokens, skill, adapter, tool_prompt })
}

/// The one setting in which `b` differs from `a`.
fn one_change(a: &Settings, b: &Settings) -> Result<&'static str, Refused> {
    let changed: Vec<&'static str> = [
        (a.strategy != b.strategy, "strategy"),
        (a.temperature != b.temperature, "temperature"),
        (a.max_tokens != b.max_tokens, "max_tokens"),
        (a.skill != b.skill, "skill"),
        (a.adapter != b.adapter, "adapter"),
        (a.tool_prompt != b.tool_prompt, "tool_prompt"),
    ]
    .iter()
    .filter_map(|(differs, name)| differs.then_some(*name))
    .collect();
    match changed.as_slice() {
        [one] => {
            let (x, y) = match *one {
                "skill" => (&a.skill, &b.skill),
                "adapter" => (&a.adapter, &b.adapter),
                _ => return Ok(one),
            };
            if x.is_some() && y.is_some() {
                return Err(bad("Compare one skill or adapter switched on against it switched off."));
            }
            Ok(one)
        }
        [] => Err(bad("Arm B is the same as arm A. Change one setting.")),
        more => Err(bad(format!("Arm B may change only one setting; it changes {}.", more.join(" and ")))),
    }
}

pub fn build(db: &Database, vault: &SecretVault, req: &RunRequest) -> Result<Plan, Refused> {
    let model_id = req.model_id.as_deref().unwrap_or("").trim().to_string();
    // Model integrity first, so a tampered file is refused and audited.
    crate::model_integrity::gate_chat_request(db, "benchmark", &[model_id.as_str()]).map_err(conflict)?;
    let provider = req.provider.as_deref().unwrap_or("").trim().to_string();
    if !(is_local_engine(&provider) || is_third_party_api(&provider)) {
        return Err(bad(BUILTIN_REFUSAL));
    }
    if model_id.is_empty() || model_id.len() > 200 || model_id.chars().any(char::is_control) {
        return Err(bad("Give the model id (up to 200 characters)."));
    }
    let endpoint = req.endpoint.as_deref().map(str::trim).filter(|e| !e.is_empty()).map(str::to_string);
    if endpoint.is_some() && !(is_local_engine(&provider) || provider == "openai_compat") {
        return Err(bad("A server address can only be set for a local engine or a custom OpenAI-compatible server."));
    }
    if provider == "openai_compat" && endpoint.is_none() {
        return Err(bad("A custom OpenAI-compatible provider needs a server address."));
    }
    let requested = crate::privacy::normalize(req.privacy_class.as_deref().unwrap_or("local_only")).to_string();
    let effective = crate::privacy::effective(db, &[&requested]);
    if let Some(ep) = endpoint.as_deref() {
        if ep.len() > 300 {
            return Err(bad("The server address is too long."));
        }
        validate_endpoint(&provider, ep, false).map_err(|e| bad(e.to_string()))?;
    }
    // Where the level asked for refuses by itself, it is the one named.
    let own = crate::providers::privacy_refusal_for(&requested, &provider, endpoint.as_deref()).map(|r| r.of(crate::privacy::Of::Run));
    let refused = crate::providers::privacy_refusal_for(&effective, &provider, endpoint.as_deref());
    if let Some(why) = refused.map(|r| crate::privacy::explain(db, r, own).to_string()) {
        return Err(Refused(StatusCode::FORBIDDEN, why));
    }
    if is_third_party_api(&provider) && vault.get_key(&provider).is_none() {
        return Err(bad(format!("No API key is set for {provider}. Add one in Settings first.")));
    }
    let trials = req.trials.unwrap_or(DEFAULT_TRIALS);
    if !(1..=MAX_TRIALS).contains(&trials) {
        return Err(bad(format!("Trials must be from 1 to {MAX_TRIALS}.")));
    }
    // A caller can lower the cap, never raise it.
    let token_cap = req.token_cap.unwrap_or(MAX_TOKEN_CAP).min(MAX_TOKEN_CAP);
    if token_cap < 1 {
        return Err(bad("The token limit must be at least 1."));
    }
    let a = settings(req.a.as_ref().unwrap_or(&ArmRequest::default()))?;
    let b = settings(req.b.as_ref().ok_or_else(|| bad("Choose the one setting arm B changes."))?)?;
    let changed = one_change(&a, &b)?;
    // These two request bodies carry no temperature in this app, so the two
    // arms would be identical.
    if changed == "temperature" && matches!(provider.as_str(), "claude" | "gemini") {
        return Err(bad(format!("This app does not send a temperature to {provider}, so it cannot be compared there.")));
    }
    let arm = |label: &'static str, settings: Settings| -> Result<Arm, Refused> {
        let skill = settings.skill.as_deref().map(|n| load_skill(db, n)).transpose().map_err(conflict)?;
        let adapter = settings.adapter.as_deref().map(|n| load_adapter(db, n, &provider, &model_id)).transpose()?;
        let model_id = adapter.as_ref().map_or_else(|| model_id.clone(), |a| a.served_id.clone());
        Ok(Arm { label, settings, model_id, skill, adapter })
    };
    let arms = [arm("A", a)?, arm("B", b)?];
    let budget_usd = req.budget_usd;
    Ok(Plan { provider, model_id, endpoint, privacy_class: requested, trials, token_cap, budget_usd, arms, changed })
}
