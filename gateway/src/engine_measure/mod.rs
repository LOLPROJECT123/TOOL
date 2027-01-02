//! "Measure this model" (#118): real figures for the llama.cpp server TOOL runs
//! right now, and a comparison of exactly one changed setting with it.
//!
//! * `calls.rs`: one call, sent like any model call, and signs of other work.
//! * `report.rs`: median and range of the rounds, and what A and B say.
//! * `run.rs`: the rounds, the two restarts of a comparison, going back.
//! * `store.rs`: the stored measurements.
//!
//! Figures come only from the timings in the engine's replies. Nothing is
//! applied by itself and the saved settings are never written. Every route is
//! owner only.

mod calls;
mod report;
mod run;
mod store;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod vision_tests {
    use super::*;

    /// Figures are bound to the vision file too, and B is started with A's.
    #[test]
    fn the_vision_file_is_one_of_the_choices_figures_are_bound_to() {
        let with = StartRequest { vision_sha256: Some("a".into()), ..Default::default() };
        let other = StartRequest { vision_sha256: Some("b".into()), ..Default::default() };
        let without = StartRequest::default();
        // As a measurement from before vision files was stored.
        let old: Saved = serde_json::from_str("{}").unwrap();
        assert!(effective(&old) == effective(&choices(&without)));
        assert!(effective(&old) != effective(&choices(&with)));
        assert!(effective(&choices(&with)) != effective(&choices(&other)));
        let mut b = StartRequest { parallel: Some(2), ..Default::default() };
        choices(&with).apply_to(&mut b);
        assert_eq!(b.vision_sha256.as_deref(), Some("a"));
    }
}

pub(crate) use store::migrate;

use crate::api::AppState;
use crate::engine_host::settings::{Saved, DEFAULT_CACHE_RAM_MIB};
use crate::engine_host::{self, Host, RunInfo, StartRequest};
use crate::model_integrity;
use crate::principal::{json_error, OwnerOnly};
use axum::{
    extract::{rejection::JsonRejection, Path as UrlPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use chrono::{DateTime, Utc};
use report::Figures;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

const UNREADABLE: &str = "TOOL could not read this request. Use only the listed fields and values.";
const NOT_RUNNING: &str = "Start the server first and wait until it is ready.";
const OTHER_MODEL: &str = "The server is running another model file than the page showed. Look again and press again.";
const FILE_REPLACED: &str =
    "The model file on disk is no longer the one the server loaded. Stop the server and start it again.";
const ONE_SETTING: &str = "Change exactly one setting.";
const SAME_SETTING: &str = "That is the setting the server already runs with.";
const CONFIRM: &str = "Comparing restarts the server twice and ends replies that are being written. Confirm that first.";
const BUSY: &str = "A measurement is already running.";
const STILL_RUNNING: &str = "That measurement is still running. Cancel it first.";
const NOT_STORED: &str = "Could not read or write the stored measurements.";

struct Job {
    id: String,
    step: String,
    cancel: watch::Sender<bool>,
}

/// One measurement at a time, for one host.
#[derive(Clone)]
pub(crate) struct Measurer {
    host: Host,
    /// Names this gateway run: a `running` row of another one has ended.
    instance: Arc<str>,
    since: DateTime<Utc>,
    job: Arc<Mutex<Option<Job>>>,
}

/// Frees the job however its task ends.
struct Freed(Measurer, String);

impl Drop for Freed {
    fn drop(&mut self) {
        self.0.done(&self.1);
    }
}

impl Measurer {
    pub(crate) fn new(host: Host) -> Measurer {
        Measurer {
            host,
            instance: uuid::Uuid::new_v4().simple().to_string().into(),
            since: Utc::now(),
            job: Arc::default(),
        }
    }

    fn step(&self, id: &str, text: String) {
        if let Some(job) = self.job.lock().unwrap().as_mut().filter(|j| j.id == id) {
            job.step = text;
        }
    }

    fn done(&self, id: &str) {
        let mut job = self.job.lock().unwrap();
        if job.as_ref().is_some_and(|j| j.id == id) {
            *job = None;
        }
    }

    fn running(&self) -> Option<(String, String, bool)> {
        let job = self.job.lock().unwrap();
        job.as_ref().map(|j| (j.id.clone(), j.step.clone(), *j.cancel.borrow()))
    }
}

/// The settings of a start, as they are saved and compared.
fn choices(req: &StartRequest) -> Saved {
    Saved {
        context: req.context,
        parallel: req.parallel,
        gpu_layers: req.gpu_layers,
        flash_attention: req.flash_attention,
        kv_type_k: req.kv_type_k,
        kv_type_v: req.kv_type_v,
        cache_ram_mib: req.cache_ram_mib,
        top_k: req.top_k,
        top_p: req.top_p,
        min_p: req.min_p,
        repeat_penalty: req.repeat_penalty,
        vision_sha256: req.vision_sha256.clone(),
    }
}

/// With what "not set" means spelled out where it is one known value.
fn effective(saved: &Saved) -> Saved {
    let mut s = saved.clone();
    s.parallel = Some(s.parallel.unwrap_or(1));
    s.cache_ram_mib = Some(s.cache_ram_mib.unwrap_or(DEFAULT_CACHE_RAM_MIB));
    s
}

/// The settings that are set in `saved`, by their field names.
fn set_fields(saved: &Saved) -> Vec<(String, Value)> {
    match serde_json::to_value(saved) {
        Ok(Value::Object(map)) => map.into_iter().filter(|(_, v)| !v.is_null()).collect(),
        _ => Vec::new(),
    }
}

fn setting_name(field: &str) -> &str {
    match field {
        "context" => "Context in all",
        "parallel" => "Parallel slots",
        "gpu_layers" => "GPU layers",
        "flash_attention" => "Flash attention",
        "kv_type_k" => "KV cache type K",
        "kv_type_v" => "KV cache type V",
        "cache_ram_mib" => "Prompt cache in RAM (MiB)",
        "top_k" => "Top-k",
        "top_p" => "Top-p",
        "min_p" => "Min-p",
        "repeat_penalty" => "Repeat penalty",
        "vision_sha256" => "Vision file",
        other => other,
    }
}

/// What B has that A has not, in words.
fn changed(a: &Saved, b: &Saved) -> Vec<String> {
    let shown = |v: &Value| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
    let before = set_fields(&effective(a));
    set_fields(&effective(b))
        .into_iter()
        .filter(|field| !before.contains(field))
        .map(|(name, value)| {
            let old = before.iter().find(|(n, _)| *n == name).map(|(_, v)| shown(v));
            format!("{}: {} → {}", setting_name(&name), old.unwrap_or_else(|| "not set".into()), shown(&value))
        })
        .collect()
}

/// What is running now, as far as figures are bound to it.
struct Present {
    sha256: String,
    run: RunInfo,
}

impl Present {
    async fn of(host: &Host) -> Option<(Present, engine_host::Status)> {
        let status = host.status().await;
        let run = status.run.clone().filter(|_| status.state == engine_host::Phase::Ready)?;
        let sha256 = engine_host::file_sha256(Some(host))?;
        Some((Present { sha256, run }, status))
    }

    /// Why figures of `entry` with `settings` are not about what runs now.
    fn other(&self, entry: &store::Entry, settings: &Saved) -> Option<&'static str> {
        if entry.model_sha256 != self.sha256 {
            Some("Measured with another model file.")
        } else if entry.program != self.run.program || entry.version != self.run.version {
            Some("Measured with another program.")
        } else if effective(settings) != effective(&choices(&self.run.settings)) {
            Some("Measured with other settings.")
        } else {
            None
        }
    }
}

fn side(present: Option<&Present>, entry: &store::Entry, name: &str, settings: &Saved, figures: Option<&Figures>) -> Value {
    let other = present.and_then(|p| p.other(entry, settings));
    json!({
        "side": name,
        "settings": settings,
        "figures": figures,
        // `null`: nothing runs, so it cannot be said.
        "current": present.map(|_| other.is_none()),
        "other": other,
    })
}

fn result(measurer: &Measurer, present: Option<&Present>, running: Option<&str>, entry: &store::Entry) -> Value {
    let mine = *measurer.instance == *entry.instance;
    let state = if entry.state == "running" && !(mine && running == Some(entry.id.as_str())) {
        "ended_early"
    } else {
        entry.state.as_str()
    };
    // Only finished sides are stored. One that ended early has no result.
    let ended = !matches!(state, "running" | "ended_early");
    let figures_a = entry.figures_a.as_ref().filter(|_| ended);
    let figures_b = entry.figures_b.as_ref().filter(|_| ended);
    let mut sides = vec![side(present, entry, "A", &entry.settings_a, figures_a)];
    let mut changes = Vec::new();
    if let Some(b) = &entry.settings_b {
        sides.push(side(present, entry, "B", b, figures_b));
        changes = changed(&entry.settings_a, b);
    }
    let verdicts = match (figures_a, figures_b) {
        (Some(a), Some(b)) => report::verdicts(a, b),
        _ => Vec::new(),
    };
    json!({
        "id": entry.id,
        "created_at": entry.created_at,
        "state": state,
        "note": entry.note,
        "model_id": entry.model_id,
        "model_name": entry.model_name,
        "model_sha256": entry.model_sha256,
        "program": entry.program,
        "version": entry.version,
        "changed": changes,
        "sides": sides,
        "verdicts": verdicts,
    })
}

async fn view(measurer: &Measurer, state: &AppState) -> Response {
    match seen(measurer, state).await {
        Some(seen) => Json(seen).into_response(),
        None => json_error(StatusCode::INTERNAL_SERVER_ERROR, NOT_STORED),
    }
}

/// What `GET` answers; `None` if the stored measurements cannot be read.
async fn seen(measurer: &Measurer, state: &AppState) -> Option<Value> {
    let present = Present::of(&measurer.host).await;
    let running = measurer.running();
    let db = state.db.clone();
    let entries = tokio::task::spawn_blocking(move || store::list(&db)).await.ok()?.ok()?;
    let server = present.as_ref().map(|(p, status)| {
        json!({
            "model_name": p.run.model_name,
            "sha256": p.sha256,
            "settings": effective(&choices(&p.run.settings)),
            "context_per_slot": status.metrics.context_per_slot,
        })
    });
    let running_id = running.as_ref().map(|r| r.0.as_str());
    let results: Vec<Value> =
        entries.iter().map(|e| result(measurer, present.as_ref().map(|p| &p.0), running_id, e)).collect();
    let running = running.map(|(id, step, cancelling)| json!({ "id": id, "step": step, "cancelling": cancelling }));
    Some(json!({ "running": running, "server": server, "results": results }))
}

/// Takes a JSON object only; a derived struct alone would also take a list and
/// read it by position.
struct ObjectOnly<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for ObjectOnly<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OnlyMap<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for OnlyMap<T> {
            type Value = T;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }
        deserializer.deserialize_map(OnlyMap(std::marker::PhantomData)).map(ObjectOnly)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartMeasure {
    /// SHA-256 of the model file as the page saw it.
    sha256: String,
    #[serde(default)]
    change: Option<ObjectOnly<Saved>>,
    #[serde(default)]
    confirm_restart: bool,
    /// Also measure several requests at once.
    #[serde(default)]
    together: bool,
}

type Refusal = (StatusCode, String);

/// Everything checked before a measurement is started.
async fn plan(measurer: &Measurer, state: &AppState, actor: String, body: StartMeasure) -> Result<(run::Plan, store::Entry), Refusal> {
    let conflict = StatusCode::CONFLICT;
    // Read before the status: a start or stop after this shows.
    let count = engine_host::start_count(Some(&measurer.host));
    let (present, status) = Present::of(&measurer.host).await.ok_or((conflict, NOT_RUNNING.to_string()))?;
    if present.sha256 != body.sha256 {
        return Err((conflict, OTHER_MODEL.into()));
    }
    let records = state.db.list_model_files().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, NOT_STORED.to_string()))?;
    let record = records
        .into_iter()
        .find(|r| engine_host::model_id_of(&r.path) == present.run.settings.model_id)
        .filter(|r| r.sha256 == present.sha256 && !model_integrity::is_blocking(&r.status))
        .ok_or((conflict, FILE_REPLACED.to_string()))?;

    let mut old = present.run.settings.clone();
    old.sha256 = Some(present.sha256.clone());
    let settings_a = choices(&old);
    let mut new = None;
    let mut new_per_slot = None;
    if let Some(ObjectOnly(change)) = body.change {
        if set_fields(&change).len() != 1 {
            return Err((StatusCode::BAD_REQUEST, ONE_SETTING.into()));
        }
        let mut next = StartRequest {
            program: old.program.clone(),
            model_id: old.model_id.clone(),
            sha256: old.sha256.clone(),
            ..Default::default()
        };
        // The change first: each call only fills what is still open.
        change.apply_to(&mut next);
        settings_a.apply_to(&mut next);
        // Refused here, before anything is measured or stopped.
        engine_host::check_choices(&next).map_err(|why| (StatusCode::BAD_REQUEST, why))?;
        if effective(&choices(&next)) == effective(&settings_a) {
            return Err((StatusCode::BAD_REQUEST, SAME_SETTING.into()));
        }
        if !body.confirm_restart {
            return Err((conflict, CONFIRM.into()));
        }
        if change.context.is_some() || change.parallel.is_some() {
            let slots = u64::from(old.parallel.unwrap_or(1).max(1));
            let total = next
                .context
                .map(u64::from)
                .or_else(|| status.metrics.context_per_slot.map(|p| p.saturating_mul(slots)));
            new_per_slot = total.map(|t| t / u64::from(next.parallel.unwrap_or(1).max(1)));
        }
        new = Some(next);
    }

    let id = uuid::Uuid::new_v4().simple().to_string();
    let entry = store::Entry {
        id: id.clone(),
        instance: measurer.instance.to_string(),
        created_at: Utc::now().to_rfc3339(),
        state: "running".into(),
        note: None,
        model_id: old.model_id.clone(),
        model_sha256: present.sha256,
        model_name: record.file_name,
        program: present.run.program,
        version: present.run.version,
        settings_a,
        settings_b: new.as_ref().map(choices),
        figures_a: None,
        figures_b: None,
    };
    Ok((run::Plan { id, actor, old, new, count, new_per_slot, together: body.together }, entry))
}

async fn start_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    Extension(measurer): Extension<Measurer>,
    body: Result<Json<ObjectOnly<StartMeasure>>, JsonRejection>,
) -> Response {
    let Ok(Json(ObjectOnly(body))) = body else { return json_error(StatusCode::BAD_REQUEST, UNREADABLE) };
    if measurer.running().is_some() {
        return json_error(StatusCode::CONFLICT, BUSY);
    }
    let (plan, entry) = match plan(&measurer, &state, p.label(), body).await {
        Ok(planned) => planned,
        Err((code, why)) => return json_error(code, &why),
    };
    let (cancel, cancel_rx) = watch::channel(false);
    {
        let mut job = measurer.job.lock().unwrap();
        // Another press may have got here first.
        if job.is_some() {
            return json_error(StatusCode::CONFLICT, BUSY);
        }
        *job = Some(Job { id: plan.id.clone(), step: "Starting".into(), cancel });
    }
    let freed = Freed(measurer.clone(), plan.id.clone());
    if store::insert(&state.db, &entry).is_err() {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, NOT_STORED);
    }
    // A task of its own: it goes on when the page that asked is closed.
    let (running, of) = (measurer.clone(), state.clone());
    let id = plan.id.clone();
    tokio::spawn(async move {
        let _freed = freed;
        run::run(running, of, plan, cancel_rx).await;
    });
    // Started, also where the list cannot be read.
    let seen = seen(&measurer, &state).await.unwrap_or_else(|| json!({ "running": { "id": id } }));
    (StatusCode::ACCEPTED, Json(seen)).into_response()
}

async fn get_handler(_: OwnerOnly, State(state): State<AppState>, Extension(measurer): Extension<Measurer>) -> Response {
    view(&measurer, &state).await
}

async fn cancel_handler(_: OwnerOnly, State(state): State<AppState>, Extension(measurer): Extension<Measurer>) -> Response {
    if let Some(job) = measurer.job.lock().unwrap().as_ref() {
        job.cancel.send_replace(true);
    }
    view(&measurer, &state).await
}

async fn delete_handler(
    _: OwnerOnly,
    State(state): State<AppState>,
    Extension(measurer): Extension<Measurer>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    if measurer.running().is_some_and(|r| r.0 == id) {
        return json_error(StatusCode::CONFLICT, STILL_RUNNING);
    }
    match store::delete(&state.db, &id) {
        Ok(true) => view(&measurer, &state).await,
        Ok(false) => json_error(StatusCode::NOT_FOUND, "There is no such measurement."),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, NOT_STORED),
    }
}

fn routes_with(measurer: Measurer) -> Router<AppState> {
    Router::new()
        .route("/engine-measure", get(get_handler).post(start_handler))
        .route("/engine-measure/cancel", post(cancel_handler))
        .route("/engine-measure/{id}", delete(delete_handler))
        .layer(Extension(measurer))
}

pub(crate) fn routes() -> Router<AppState> {
    routes_with(Measurer::new(engine_host::handle(None)))
}
