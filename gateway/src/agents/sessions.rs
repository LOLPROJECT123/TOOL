//! Session run hub (#55): one in-memory record per chat session for the
//! reply that is being generated (or was generated last).
//!
//! The gateway, not the browser, owns a run. Closing the browser tab only
//! drops a subscriber; the run keeps going under the same timeout and budget
//! limits it started with, and its output is buffered here so any client can
//! re-attach with a cursor (`<epoch>:<seq>`) and get every frame it missed,
//! exactly once. Only an explicit cancel (the Stop button) ends a run early.
//!
//! Status vocabulary (computed here, not by clients):
//! `working` | `needs_you` | `done` (finished, not yet seen) | `idle`
//! (finished and seen, or never run) | `failed` | `cancelled`.

use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

/// Frames kept per run for replay (roughly one frame per streamed token). A
/// long reply (up to 4096 tokens) can overflow it; a client whose cursor is
/// older than the buffer then gets a `reset` carrying the full partial text
/// instead of a gapped replay.
pub const MAX_BUFFERED_FRAMES: usize = 2048;
/// Live fan-out queue per subscriber; a subscriber that falls this far behind
/// is caught up from the replay buffer (or reset), never silently skipped.
const BROADCAST_CAPACITY: usize = 256;
/// Finished runs stay attachable for this long, then are forgotten (their
/// result is already persisted as a session event).
const FINISHED_RETENTION: Duration = Duration::from_secs(30 * 60);
const MAX_FINISHED_RUNS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Working,
    Done,
    Failed,
    Cancelled,
}

/// Event names that end a run's stream.
pub fn is_terminal_event(event: &str) -> bool {
    matches!(event, "done" | "error" | "cancelled")
}

#[derive(Debug, Clone)]
pub struct Frame {
    pub seq: u64,
    pub event: String,
    pub data: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunSnapshot {
    pub epoch: String,
    /// Last frame sequence number published so far (0 = none yet).
    pub seq: u64,
    pub cursor: String,
    pub state: RunState,
    pub seen: bool,
    pub started_at: String,
    pub error: Option<String>,
    /// Full reply text streamed so far in this run.
    pub partial_text: String,
    /// The run failed, and what it had written is saved in the chat.
    #[serde(skip)]
    pub kept_partial: bool,
}

struct Run {
    kept_partial: bool,
    epoch: String,
    state: RunState,
    /// Result is being persisted; cancel is too late from here on.
    finishing: bool,
    seen: bool,
    last_seq: u64,
    frames: VecDeque<Frame>,
    overflowed: bool,
    partial_text: String,
    /// Provider and model of the reply, from its `meta` frame.
    model: (String, String),
    tx: broadcast::Sender<Frame>,
    abort: Option<tokio::task::AbortHandle>,
    finished_at: Option<Instant>,
    started_at: String,
    error: Option<String>,
}

impl Run {
    fn snapshot(&self) -> RunSnapshot {
        RunSnapshot {
            kept_partial: self.kept_partial,
            epoch: self.epoch.clone(),
            seq: self.last_seq,
            cursor: format!("{}:{}", self.epoch, self.last_seq),
            state: self.state,
            seen: self.seen,
            started_at: self.started_at.clone(),
            error: self.error.clone(),
            partial_text: self.partial_text.clone(),
        }
    }

    fn push(&mut self, event: &str, data: String) -> Frame {
        self.last_seq += 1;
        let frame = Frame { seq: self.last_seq, event: event.to_string(), data };
        self.frames.push_back(frame.clone());
        if self.frames.len() > MAX_BUFFERED_FRAMES {
            self.frames.pop_front();
            self.overflowed = true;
        }
        // No receivers is fine: nobody is watching, the run goes on.
        let _ = self.tx.send(frame.clone());
        frame
    }

    /// Frames after `after_seq`, or None when they are no longer all buffered.
    fn frames_after(&self, after_seq: u64) -> Option<Vec<Frame>> {
        if after_seq > self.last_seq {
            return None;
        }
        let first_buffered = self.frames.front().map(|f| f.seq).unwrap_or(self.last_seq + 1);
        if self.overflowed && after_seq + 1 < first_buffered {
            return None;
        }
        Some(self.frames.iter().filter(|f| f.seq > after_seq).cloned().collect())
    }
}

/// Parsed `<epoch>:<seq>` cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub epoch: String,
    pub seq: u64,
}

impl Cursor {
    pub fn parse(raw: &str) -> Option<Cursor> {
        let (epoch, seq) = raw.trim().rsplit_once(':')?;
        if epoch.is_empty() {
            return None;
        }
        Some(Cursor { epoch: epoch.to_string(), seq: seq.parse().ok()? })
    }
}

/// What an attaching client gets, all taken under one lock so no frame is
/// lost or duplicated between replay and live delivery.
pub struct Attachment {
    pub snapshot: RunSnapshot,
    /// The cursor could not be honoured (unknown epoch or replay buffer
    /// overflow): the client must replace its partial text with
    /// `snapshot.partial_text` and reload persisted events. For a finished
    /// run, `replay` then holds only its terminal frame.
    pub reset: bool,
    pub replay: Vec<Frame>,
    /// Live frames; None when the run already finished.
    pub live: Option<broadcast::Receiver<Frame>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelOutcome {
    Cancelled,
    /// The reply is already being saved; it will finish as `done`.
    TooLate,
    NotRunning,
}

#[derive(Debug)]
pub struct Busy {
    pub epoch: String,
}

#[derive(Clone, Default)]
pub struct RunHub {
    runs: Arc<Mutex<HashMap<String, Run>>>,
}

impl RunHub {
    fn gc(runs: &mut HashMap<String, Run>) {
        let now = Instant::now();
        runs.retain(|_, r| match r.finished_at {
            Some(t) => now.duration_since(t) < FINISHED_RETENTION,
            None => true,
        });
        let finished = runs.values().filter(|r| r.finished_at.is_some()).count();
        if finished > MAX_FINISHED_RUNS {
            let mut by_age: Vec<(String, Instant)> = runs
                .iter()
                .filter_map(|(k, r)| r.finished_at.map(|t| (k.clone(), t)))
                .collect();
            by_age.sort_by_key(|(_, t)| *t);
            for (k, _) in by_age.into_iter().take(finished - MAX_FINISHED_RUNS) {
                runs.remove(&k);
            }
        }
    }

    /// Reserve the session for a new run. One run per session at a time.
    pub fn begin(&self, session_id: &str) -> Result<String, Busy> {
        let mut runs = self.runs.lock().unwrap();
        Self::gc(&mut runs);
        if let Some(r) = runs.get(session_id) {
            if r.state == RunState::Working {
                return Err(Busy { epoch: r.epoch.clone() });
            }
        }
        let epoch = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        runs.insert(
            session_id.to_string(),
            Run {
                epoch: epoch.clone(),
                state: RunState::Working,
                finishing: false,
                seen: false,
                last_seq: 0,
                frames: VecDeque::new(),
                overflowed: false,
                partial_text: String::new(),
                model: Default::default(),
                tx,
                abort: None,
                finished_at: None,
                started_at: chrono::Utc::now().to_rfc3339(),
                error: None,
                kept_partial: false,
            },
        );
        Ok(epoch)
    }

    /// Undo `begin` when the run never started (pre-flight error).
    pub fn abandon(&self, session_id: &str, epoch: &str) {
        let mut runs = self.runs.lock().unwrap();
        if runs.get(session_id).is_some_and(|r| r.epoch == epoch && r.last_seq == 0) {
            runs.remove(session_id);
        }
    }

    pub fn set_abort(&self, session_id: &str, epoch: &str, handle: tokio::task::AbortHandle) {
        let mut runs = self.runs.lock().unwrap();
        match runs.get_mut(session_id) {
            Some(r) if r.epoch == epoch && r.state == RunState::Working && !r.finishing => {
                r.abort = Some(handle)
            }
            // Cancelled before the handle arrived: stop it now.
            _ => handle.abort(),
        }
    }

    /// Publish a non-terminal frame. Returns false if the run is no longer
    /// live (cancelled or replaced), so the producer can stop.
    pub fn publish(&self, session_id: &str, epoch: &str, event: &str, data: serde_json::Value) -> bool {
        let mut runs = self.runs.lock().unwrap();
        let Some(r) = runs.get_mut(session_id) else { return false };
        if r.epoch != epoch || r.state != RunState::Working || r.finishing {
            return false;
        }
        if event == "meta" {
            let field = |k: &str| data.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
            r.model = (field("provider"), field("model"));
        }
        if event == "delta" {
            if let Some(d) = data.get("delta").and_then(|v| v.as_str()) {
                r.partial_text.push_str(d);
            }
        }
        r.push(event, data.to_string());
        true
    }

    /// Claim the right to finish this run. After this, cancel reports
    /// `TooLate`. Returns false if the run was already cancelled.
    pub fn begin_finish(&self, session_id: &str, epoch: &str) -> bool {
        let mut runs = self.runs.lock().unwrap();
        match runs.get_mut(session_id) {
            Some(r) if r.epoch == epoch && r.state == RunState::Working && !r.finishing => {
                r.finishing = true;
                r.abort = None;
                true
            }
            _ => false,
        }
    }

    /// Publish the terminal frame and settle the run's state.
    pub fn finish(&self, session_id: &str, epoch: &str, state: RunState, event: &str, data: serde_json::Value) {
        let mut runs = self.runs.lock().unwrap();
        let Some(r) = runs.get_mut(session_id) else { return };
        if r.epoch != epoch || r.state != RunState::Working {
            return;
        }
        if state == RunState::Failed {
            r.error = data.get("error").and_then(|v| v.as_str()).map(str::to_string);
            r.kept_partial = data.get("saved") == Some(&serde_json::Value::Bool(true));
        }
        r.push(event, data.to_string());
        r.state = state;
        r.finishing = false;
        r.abort = None;
        r.finished_at = Some(Instant::now());
    }

    /// Explicit Stop: abort the generation task (which drops the upstream
    /// request) and end the run as `cancelled`.
    #[cfg(test)]
    pub fn cancel(&self, session_id: &str) -> CancelOutcome {
        self.cancel_keeping(session_id, |_, _, _| true).0
    }

    /// `cancel` that first hands the text written so far, with its provider
    /// and model, to `keep`, and says whether `keep` saved it (#110). `keep`
    /// runs without the registry lock. Until it returns the run stays
    /// `Working` and `finishing`: the aborted task can't publish or save, and
    /// no new run can begin, so what is kept lands before the next message.
    pub fn cancel_keeping(
        &self,
        session_id: &str,
        keep: impl FnOnce(&str, &str, &str) -> bool,
    ) -> (CancelOutcome, bool) {
        let (epoch, partial, model) = {
            let mut runs = self.runs.lock().unwrap();
            let Some(r) = runs.get_mut(session_id) else { return (CancelOutcome::NotRunning, true) };
            if r.state != RunState::Working {
                return (CancelOutcome::NotRunning, true);
            }
            if r.finishing {
                return (CancelOutcome::TooLate, true);
            }
            if let Some(h) = r.abort.take() {
                h.abort();
            }
            r.finishing = true;
            (r.epoch.clone(), r.partial_text.clone(), r.model.clone())
        };
        // A panic in `keep` counts as not saved, so the run still ends.
        let saved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| keep(&partial, &model.0, &model.1)))
            .unwrap_or(false);
        let mut runs = self.runs.lock().unwrap();
        if let Some(r) = runs.get_mut(session_id).filter(|r| r.epoch == epoch) {
            let data = serde_json::json!({ "reason": "Stopped by you.", "saved": saved });
            r.push("cancelled", data.to_string());
            r.state = RunState::Cancelled;
            r.finishing = false;
            r.finished_at = Some(Instant::now());
        }
        (CancelOutcome::Cancelled, saved)
    }

    pub fn snapshot(&self, session_id: &str) -> Option<RunSnapshot> {
        self.runs.lock().unwrap().get(session_id).map(Run::snapshot)
    }

    pub fn is_working(&self, session_id: &str) -> bool {
        self.runs
            .lock()
            .unwrap()
            .get(session_id)
            .is_some_and(|r| r.state == RunState::Working)
    }

    pub fn mark_seen(&self, session_id: &str, epoch: &str) {
        if let Some(r) = self.runs.lock().unwrap().get_mut(session_id) {
            if r.epoch == epoch && r.state != RunState::Working {
                r.seen = true;
            }
        }
    }

    /// Snapshot + replay after `cursor` + live subscription, atomically.
    /// No cursor means "everything in this run".
    pub fn attach(&self, session_id: &str, cursor: Option<&Cursor>) -> Option<Attachment> {
        let mut runs = self.runs.lock().unwrap();
        let r = runs.get_mut(session_id)?;
        let after = match cursor {
            Some(c) if c.epoch == r.epoch => Some(c.seq),
            Some(_) => None, // stale or unknown epoch
            None => Some(0),
        };
        let replay = after.and_then(|s| r.frames_after(s));
        let reset = replay.is_none();
        // After a reset of a finished run, still hand over its terminal frame
        // so the client learns how the run ended.
        let replay = replay.or_else(|| {
            r.frames
                .back()
                .filter(|f| r.state != RunState::Working && is_terminal_event(&f.event))
                .map(|f| vec![f.clone()])
        });
        let live = if r.state == RunState::Working { Some(r.tx.subscribe()) } else { None };
        if r.state != RunState::Working {
            // Attaching to a finished run delivers its outcome: it is seen.
            r.seen = true;
        }
        Some(Attachment {
            snapshot: r.snapshot(),
            reset,
            replay: replay.unwrap_or_default(),
            live,
        })
    }
}

/// Registry status for one session: live run state first, then the
/// persisted session row (for runs from before a restart or non-streamed
/// sends), with an open Needs-you card taking priority.
pub fn session_status(run: Option<&RunSnapshot>, db_status: &str, needs_you: bool) -> &'static str {
    if needs_you {
        return "needs_you";
    }
    match run.map(|r| (r.state, r.seen)) {
        Some((RunState::Working, _)) => "working",
        Some((RunState::Done, false)) => "done",
        Some((RunState::Done, true)) => "idle",
        Some((RunState::Failed, _)) => "failed",
        Some((RunState::Cancelled, _)) => "cancelled",
        None => match db_status {
            "running" => "working",
            "error" | "failed" => "failed",
            "cancelled" => "cancelled",
            _ => "idle",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta(s: &str) -> serde_json::Value {
        serde_json::json!({ "delta": s })
    }

    #[test]
    fn cursor_parses_and_rejects_garbage() {
        assert_eq!(Cursor::parse("abc:7"), Some(Cursor { epoch: "abc".into(), seq: 7 }));
        assert_eq!(Cursor::parse("abc"), None);
        assert_eq!(Cursor::parse(":3"), None);
        assert_eq!(Cursor::parse("abc:x"), None);
    }

    #[test]
    fn one_run_per_session_and_replay_after_cursor() {
        let hub = RunHub::default();
        let e = hub.begin("s").unwrap();
        assert!(hub.begin("s").is_err(), "second concurrent run must be refused");
        assert!(hub.publish("s", &e, "meta", serde_json::json!({})));
        assert!(hub.publish("s", &e, "delta", delta("a")));
        assert!(hub.publish("s", &e, "delta", delta("b")));
        let a = hub.attach("s", Some(&Cursor { epoch: e.clone(), seq: 2 })).unwrap();
        assert!(!a.reset);
        assert_eq!(a.replay.iter().map(|f| f.seq).collect::<Vec<_>>(), vec![3]);
        assert!(a.live.is_some());
        assert_eq!(a.snapshot.partial_text, "ab");
        assert!(hub.begin_finish("s", &e));
        assert_eq!(hub.cancel("s"), CancelOutcome::TooLate);
        hub.finish("s", &e, RunState::Done, "done", serde_json::json!({}));
        assert!(hub.begin("s").is_ok(), "a finished run frees the session");
    }

    #[test]
    fn stale_epoch_and_overflow_reset() {
        let hub = RunHub::default();
        let e = hub.begin("s").unwrap();
        let a = hub.attach("s", Some(&Cursor { epoch: "old".into(), seq: 1 })).unwrap();
        assert!(a.reset);
        for _ in 0..(MAX_BUFFERED_FRAMES + 5) {
            hub.publish("s", &e, "delta", delta("x"));
        }
        let a = hub.attach("s", Some(&Cursor { epoch: e.clone(), seq: 1 })).unwrap();
        assert!(a.reset, "cursor before the buffered window must reset");
        assert_eq!(a.snapshot.partial_text.len(), MAX_BUFFERED_FRAMES + 5);
        let tail = hub.attach("s", Some(&Cursor { epoch: e.clone(), seq: a.snapshot.seq - 1 })).unwrap();
        assert!(!tail.reset);
        assert_eq!(tail.replay.len(), 1);
        let future = hub.attach("s", Some(&Cursor { epoch: e, seq: 99_999 })).unwrap();
        assert!(future.reset);
    }

    #[test]
    fn reset_of_finished_run_carries_terminal_frame() {
        let hub = RunHub::default();
        let e = hub.begin("s").unwrap();
        hub.publish("s", &e, "delta", delta("x"));
        assert_eq!(hub.cancel("s"), CancelOutcome::Cancelled);
        let a = hub.attach("s", Some(&Cursor { epoch: "stale".into(), seq: 1 })).unwrap();
        assert!(a.reset);
        assert!(a.live.is_none());
        assert_eq!(a.replay.iter().map(|f| f.event.as_str()).collect::<Vec<_>>(), vec!["cancelled"]);
        assert_eq!(a.snapshot.partial_text, "x");
    }

    #[test]
    fn cancel_ends_run_and_rejects_late_frames() {
        let hub = RunHub::default();
        let e = hub.begin("s").unwrap();
        assert_eq!(hub.cancel("s"), CancelOutcome::Cancelled);
        assert!(!hub.publish("s", &e, "delta", delta("late")));
        assert!(!hub.begin_finish("s", &e));
        let snap = hub.snapshot("s").unwrap();
        assert_eq!(snap.state, RunState::Cancelled);
        assert_eq!(hub.cancel("s"), CancelOutcome::NotRunning);
        assert_eq!(session_status(Some(&snap), "idle", false), "cancelled");
    }

    #[test]
    fn done_is_unseen_until_attached() {
        let hub = RunHub::default();
        let e = hub.begin("s").unwrap();
        assert!(hub.begin_finish("s", &e));
        hub.finish("s", &e, RunState::Done, "done", serde_json::json!({}));
        assert_eq!(session_status(hub.snapshot("s").as_ref(), "idle", false), "done");
        let a = hub.attach("s", None).unwrap();
        assert!(a.live.is_none());
        assert_eq!(a.replay.last().unwrap().event, "done");
        assert_eq!(session_status(hub.snapshot("s").as_ref(), "idle", false), "idle");
        assert_eq!(session_status(None, "running", false), "working");
        assert_eq!(session_status(None, "failed", false), "failed");
        assert_eq!(session_status(None, "idle", true), "needs_you");
    }
}
