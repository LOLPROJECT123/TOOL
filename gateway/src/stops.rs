//! Stop for replies that are not streamed. The page names a run with an id of
//! its own (header `x-run-id`); the layer runs the handler beside that run's
//! stop signal. A stop drops the handler's future, as a closed connection
//! does, so the same Drop guards settle its reservation and its state.
//!
//! Only the owner's runs are known here, and ids are never logged. A route
//! takes part by adding `.layer(axum::middleware::from_fn(stoppable))`, inside
//! the authorization. See `docs/stop.md`.
//!
//! A handler that hands its work to its own task (as `own_task` in
//! `api/mod.rs` does) is not ended by this layer, so its "stopped" would be
//! untrue: such a route must not take it.

use crate::principal::{OwnerOnly, Principal};
use axum::extract::{Path, Request};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub const RUN_ID_HEADER: &str = "x-run-id";
/// 128 random bits, written as lowercase hex.
const ID_LEN: usize = 32;
/// How many early stops, and how many ended runs, are remembered.
const KEEP: usize = 256;
const KEEP_FOR: Duration = Duration::from_secs(60);
/// How long one stop call waits before it answers "stopping".
const STOP_WAIT: Duration = Duration::from_secs(5);

/// The caller, as the server knows them, and the caller's run id. Two callers
/// with one id have two runs.
type Key = (String, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    Stopped,
    Finished,
}

struct Run {
    stop: watch::Sender<bool>,
    ended: watch::Sender<Option<Ended>>,
}

#[derive(Default)]
struct Registry {
    running: HashMap<Key, Arc<Run>>,
    /// Stops that came before their run.
    early: VecDeque<(Key, Instant)>,
    ended: VecDeque<(Key, Instant, Ended)>,
}

enum Start {
    Run(Arc<Run>),
    AlreadyRunning,
    /// Stopped before it came, or before this id came again.
    StoppedBefore,
    /// A run with this id has already answered.
    Used,
}

enum Ask {
    Wait(Arc<Run>),
    Ended(Ended),
    NotStarted,
}

fn push<T>(list: &mut VecDeque<T>, item: T) {
    if list.len() >= KEEP {
        list.pop_front();
    }
    list.push_back(item);
}

impl Registry {
    fn prune(&mut self, now: Instant) {
        let old = |at: Instant| now.saturating_duration_since(at) >= KEEP_FOR;
        self.early.retain(|(_, at)| !old(*at));
        self.ended.retain(|(_, at, _)| !old(*at));
    }

    fn start(&mut self, key: &Key, now: Instant) -> Start {
        self.prune(now);
        if self.running.contains_key(key) {
            return Start::AlreadyRunning;
        }
        // The same request may arrive twice: an ended id does not start again.
        match self.ended.iter().find(|(k, ..)| k == key) {
            Some((.., Ended::Stopped)) => return Start::StoppedBefore,
            Some((.., Ended::Finished)) => return Start::Used,
            None => {}
        }
        if let Some(i) = self.early.iter().position(|(k, _)| k == key) {
            self.early.remove(i);
            push(&mut self.ended, (key.clone(), now, Ended::Stopped));
            return Start::StoppedBefore;
        }
        let run = Arc::new(Run { stop: watch::Sender::new(false), ended: watch::Sender::new(None) });
        self.running.insert(key.clone(), run.clone());
        Start::Run(run)
    }

    fn end(&mut self, key: &Key, how: Ended, now: Instant) {
        self.prune(now);
        self.running.remove(key);
        push(&mut self.ended, (key.clone(), now, how));
    }

    fn ask(&mut self, key: &Key, now: Instant) -> Ask {
        self.prune(now);
        if let Some(run) = self.running.get(key) {
            return Ask::Wait(run.clone());
        }
        if let Some((.., how)) = self.ended.iter().find(|(k, ..)| k == key) {
            return Ask::Ended(*how);
        }
        if !self.early.iter().any(|(k, _)| k == key) {
            push(&mut self.early, (key.clone(), now));
        }
        Ask::NotStarted
    }
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);

fn registry() -> MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|held| held.into_inner())
}

/// Says that a run has ended. It is declared before the handler's future, so it
/// is dropped after it: nothing says "stopped" while the handler still holds
/// anything.
struct Running {
    key: Key,
    run: Arc<Run>,
    how: Ended,
}

impl Drop for Running {
    fn drop(&mut self) {
        registry().end(&self.key, self.how, Instant::now());
        self.run.ended.send_replace(Some(self.how));
    }
}

fn valid(id: &str) -> bool {
    id.len() == ID_LEN && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn refusal(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

const BAD_ID: &str = "This run id is not in the expected form.";

fn stopped() -> Response {
    (StatusCode::CONFLICT, Json(json!({ "error": "Stopped by you.", "stopped": true }))).into_response()
}

/// Runs the handler so that the owner can stop it by the id the page gave it.
/// Without the header, or for anyone else, nothing changes.
pub async fn stoppable(req: Request, next: Next) -> Response {
    let Some(id) = req.headers().get(RUN_ID_HEADER) else { return next.run(req).await };
    let Some(actor) = req.extensions().get::<Principal>().filter(|p| p.is_owner()).map(Principal::binding_actor)
    else {
        return next.run(req).await;
    };
    let Some(id) = id.to_str().ok().filter(|id| valid(id)) else {
        return refusal(StatusCode::BAD_REQUEST, BAD_ID);
    };
    let key = (actor, id.to_string());
    let started = registry().start(&key, Instant::now());
    let run = match started {
        Start::Run(run) => run,
        Start::AlreadyRunning => {
            return refusal(StatusCode::CONFLICT, "A run with this id is already going. Nothing was started.")
        }
        Start::StoppedBefore => return stopped(),
        Start::Used => return refusal(StatusCode::CONFLICT, "This run id was already used. Nothing was started."),
    };
    let mut running = Running { key, run, how: Ended::Stopped };
    let mut stop = running.run.stop.subscribe();
    let answered = {
        let handler = next.run(req);
        tokio::pin!(handler);
        tokio::select! {
            // A reply that is ready wins over a stop that came with it.
            biased;
            reply = &mut handler => Some(reply),
            _ = async { let _ = stop.wait_for(|stop| *stop).await; } => None,
        }
        // The handler's future is dropped here.
    };
    match answered {
        Some(reply) => {
            running.how = Ended::Finished;
            reply
        }
        None => stopped(),
    }
}

/// A run that goes on in a task of its own after its request was answered. It
/// is known by the same key as a `stoppable` one, within the same bounds, and
/// `POST /api/stops/{id}` says "stopped" only once this is dropped.
pub(crate) struct Tracked(Running);

/// `None` when a run with this id is or was going.
pub(crate) fn track(owner: &Principal, id: &str) -> Option<Tracked> {
    let key = (owner.binding_actor(), id.to_string());
    let started = registry().start(&key, Instant::now());
    let Start::Run(run) = started else { return None };
    Some(Tracked(Running { key, run, how: Ended::Stopped }))
}

impl Tracked {
    /// Returns when the owner asks to stop.
    pub(crate) async fn stopped(&self) {
        let mut stop = self.0.run.stop.subscribe();
        let _ = stop.wait_for(|stop| *stop).await;
    }

    /// The work ended by itself.
    pub(crate) fn finished(mut self) {
        self.0.how = Ended::Finished;
    }
}

async fn stop_run(key: Key, wait: Duration) -> &'static str {
    let asked = registry().ask(&key, Instant::now());
    let ended = match asked {
        Ask::Ended(how) => Some(how),
        // Remembered: the run is refused when it arrives.
        Ask::NotStarted => None,
        Ask::Wait(run) => {
            let mut ended = run.ended.subscribe();
            run.stop.send_replace(true);
            let waited = tokio::time::timeout(wait, ended.wait_for(Option::is_some)).await;
            waited.ok().and_then(Result::ok).and_then(|how| *how)
        }
    };
    match ended {
        Some(Ended::Stopped) => "stopped",
        Some(Ended::Finished) => "finished",
        None => "stopping",
    }
}

/// `POST /api/stops/{run_id}`, the owner only.
pub async fn stop_handler(OwnerOnly(owner): OwnerOnly, Path(id): Path<String>) -> Response {
    if !valid(&id) {
        return refusal(StatusCode::BAD_REQUEST, BAD_ID);
    }
    Json(json!({ "state": stop_run((owner.binding_actor(), id), STOP_WAIT).await })).into_response()
}

#[cfg(test)]
#[path = "stops_tests.rs"]
mod tests;
