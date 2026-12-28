//! Local tracing (#48): when each part of a turn (a chat reply, or another
//! request to a model) ran, for how long, and how it ended.
//!
//! Metadata only. A span holds the fields of [`Attrs`] and nothing else: no
//! prompt, reply, reasoning, title, note, argument, output, path, address,
//! account name, key or error text. Rows stay in the local database; nothing
//! here makes a network request. Recording happens beside the request: it is
//! queued with `try_send` and written on a separate database connection, and
//! what cannot be queued or written is counted, not waited for.

pub mod export;
pub mod routes;
pub mod store;

#[cfg(test)]
pub(crate) mod capture;
#[cfg(test)]
mod origin_tests;
#[cfg(test)]
mod tests;

pub use routes::routes;

use crate::db::Database;
use crate::providers::{Declined, Destination, GenerationMetrics, GenerationRequest, GenerationResponse};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Turn,
    ModelCall,
    Compaction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    Ok,
    Refused,
    /// The provider declined the request (#48). Counted apart from errors.
    Declined,
    Failed,
    Cancelled,
    Interrupted,
}

/// Why a span did not end well. A fixed list: error text is never kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    RefusedBeforeSending,
    SpendRefused,
    ProviderDeclined,
    EngineUnreachable,
    CallFailed,
    Cancelled,
    Interrupted,
    Internal,
}

/// Where a turn came from. A fixed list: no caller can put words of its own
/// into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Chat,
    Bot,
    SideQuestion,
    ImprovePrompt,
    Decision,
    Team,
    Cascade,
    V1,
    /// The owner's "compact now".
    Compaction,
}

impl Origin {
    pub const ALL: [Origin; 9] = [
        Origin::Chat,
        Origin::Bot,
        Origin::SideQuestion,
        Origin::ImprovePrompt,
        Origin::Decision,
        Origin::Team,
        Origin::Cascade,
        Origin::V1,
        Origin::Compaction,
    ];
}

macro_rules! labels {
    ($t:ty { $($v:ident => $s:literal),+ $(,)? }) => {
        impl $t {
            pub fn label(self) -> &'static str {
                match self { $(Self::$v => $s),+ }
            }
        }
    };
}
labels!(Kind { Turn => "turn", ModelCall => "model_call", Compaction => "compaction" });
labels!(Origin {
    Chat => "chat", Bot => "bot", SideQuestion => "side_question", ImprovePrompt => "improve_prompt",
    Decision => "decision", Team => "team", Cascade => "cascade", V1 => "v1", Compaction => "compaction",
});
labels!(Status {
    Running => "running", Ok => "ok", Refused => "refused", Declined => "declined", Failed => "failed",
    Cancelled => "cancelled", Interrupted => "interrupted",
});
labels!(ErrorClass {
    RefusedBeforeSending => "refused_before_sending", SpendRefused => "spend_refused",
    ProviderDeclined => "provider_declined", EngineUnreachable => "engine_unreachable", CallFailed => "call_failed", Cancelled => "cancelled", Interrupted => "interrupted",
    Internal => "internal",
});

/// Everything a span may say. There is no free-form field. `None` means "not
/// reported" and is never turned into 0.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Attrs {
    pub origin: Option<Origin>,
    pub provider: Option<&'static str>,
    pub model_asked: Option<String>,
    pub model_served: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cached_tokens: Option<i64>,
    pub ttft_ms: Option<f64>,
    pub ttft_source: Option<&'static str>,
    pub error_class: Option<ErrorClass>,
    pub retry_count: Option<i64>,
    pub privacy_class: Option<&'static str>,
    pub left_computer: Option<bool>,
    /// A provider's refusal category, never its explanation.
    pub decline_category: Option<String>,
}

/// One span as it is stored.
#[derive(Debug, Clone)]
pub struct Span {
    pub trace_id: String,
    pub span_id: String,
    pub parent_id: Option<String>,
    pub session_id: String,
    pub kind: Kind,
    pub status: Status,
    pub start_ns: i64,
    /// `None` until the span ends.
    pub duration_ns: Option<i64>,
    pub attrs: Attrs,
}

const NAME_CHARS: usize = 100;
const MODEL_FILES: [&str; 5] = [".gguf", ".safetensors", ".bin", ".onnx", ".pt"];

fn known_provider(p: &str) -> &'static str {
    const KNOWN: [&str; 19] = [
        "local_builtin", "ollama", "llamacpp", "lmstudio", "vllm", "basalt", "magnitude", "claude",
        "gemini", "openai", "openrouter", "opencode", "deepseek", "minimax", "qwen", "bedrock",
        "azure_foundry", "databricks", "openai_compat",
    ];
    KNOWN.iter().find(|k| **k == p).copied().unwrap_or("other")
}

fn known_privacy(p: &str) -> Option<&'static str> {
    ["local_only", "fleet", "self_hosted", "api_ok"].into_iter().find(|k| *k == p)
}

fn known_ttft_source(s: &str) -> Option<&'static str> {
    ["measured", "upper_bound_full_response", "estimated"].into_iter().find(|k| *k == s)
}

/// A model name as it may be stored, or nothing. A name that looks like a path
/// or an address keeps only its last part, a leading host is removed, and what
/// is left may only use the characters model names use. Email addresses, AWS
/// resource names and secrets are dropped. The name itself is as the user or
/// the server gave it.
pub fn clean_model(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    // A query or fragment only means something in an address.
    if s.contains('/') {
        // A login can hold "?" or "#"; the cut would keep its first part.
        if s.split_once(['?', '#']).is_some_and(|(_, rest)| rest.contains('@')) {
            return None;
        }
        s = s.split(['?', '#']).next().unwrap_or("");
    }
    let s = s.trim_end_matches(['/', '\\']);
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("arn:") || s.split_once('@').is_some_and(|(who, at)| !who.is_empty() && at.contains('.')) {
        return None;
    }
    let is_ip = |x: &str| x.parse::<std::net::IpAddr>().is_ok() || x.parse::<std::net::SocketAddr>().is_ok();
    let b = s.as_bytes();
    let path_like = s.contains('\\')
        || s.contains("://")
        || s.starts_with(['/', '~', '.'])
        || (b.len() > 1 && b[0].is_ascii_alphabetic() && b[1] == b':' && b.get(2).is_none_or(|c| *c == b'/'))
        || s.matches('/').count() >= 2
        || (s.contains('/') && MODEL_FILES.iter().any(|e| lower.ends_with(e)));
    let mut s = if path_like { s.rsplit(['/', '\\']).next().unwrap_or("") } else { s };
    if let Some((first, rest)) = s.split_once('/') {
        if first.contains(['.', ':']) || first.eq_ignore_ascii_case("localhost") {
            s = rest;
        }
    }
    // What stands before an "@" in an address can be a login.
    if (raw.contains("://") || raw.trim_start().starts_with("//")) && s.contains('@') {
        return None;
    }
    if is_ip(s) {
        return None;
    }
    let (s, _) = crate::egress::redact_secrets_and_pii(&crate::sandbox::redact_persisted(s));
    let plain = s.bytes().all(|c| c.is_ascii_alphanumeric() || b"._:/@+-".contains(&c));
    (!s.is_empty() && s.len() <= NAME_CHARS && plain).then_some(s)
}

fn new_trace_id() -> String {
    Uuid::new_v4().simple().to_string()
}

fn new_span_id() -> String {
    Uuid::new_v4().simple().to_string()[..16].to_string()
}

struct Open {
    span: Span,
    started: Instant,
    /// The request goes to another computer, if it is sent.
    remote: bool,
}

struct State {
    call: Option<Open>,
    /// How the turn ended, once known.
    outcome: Option<(Status, Option<ErrorClass>)>,
    /// The engine could not be reached: the turn failed, nothing refused it.
    unreachable: bool,
    /// The provider declined the request.
    declined: bool,
    /// How the latest model call ended, or what kept the next one from being
    /// made.
    last: Option<(Status, Option<ErrorClass>)>,
    /// Some request of this turn was sent.
    sent: bool,
}

/// One turn: a chat's, or one of another way of asking a model. Spans' start
/// times are one clock reading plus monotonic offsets, so children always fall
/// inside their parent.
struct Inner {
    recorder: &'static store::Recorder,
    file: Arc<Path>,
    turn: Span,
    started: Instant,
    state: Mutex<State>,
}

impl Inner {
    fn at(&self, t: Instant) -> i64 {
        self.turn.start_ns + t.duration_since(self.started).as_nanos() as i64
    }

    fn child(&self, kind: Kind, start: Instant) -> Span {
        Span {
            trace_id: self.turn.trace_id.clone(),
            span_id: new_span_id(),
            parent_id: Some(self.turn.span_id.clone()),
            session_id: self.turn.session_id.clone(),
            kind,
            status: Status::Running,
            start_ns: self.at(start),
            duration_ns: None,
            attrs: Attrs {
                origin: self.turn.attrs.origin,
                privacy_class: self.turn.attrs.privacy_class,
                ..Attrs::default()
            },
        }
    }

    fn send(&self, span: Span) {
        self.recorder.record(&self.file, span);
    }

    fn close(&self, mut open: Open, status: Status, error: Option<ErrorClass>) {
        open.span.status = status;
        open.span.attrs.error_class = error;
        open.span.duration_ns = Some(open.started.elapsed().as_nanos() as i64);
        self.send(open.span);
    }
}

impl Drop for Inner {
    /// The turn ends when its last handle goes: after the reply was saved, or
    /// when Stop aborted the task (then nothing said how it ended).
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        let (status, error) = state.outcome.unwrap_or(if std::thread::panicking() {
            (Status::Failed, Some(ErrorClass::Internal))
        } else {
            (Status::Cancelled, Some(ErrorClass::Cancelled))
        });
        if let Some(open) = state.call.take() {
            self.close(open, status, error);
        }
        let mut turn = self.turn.clone();
        turn.status = status;
        turn.attrs.error_class = error;
        turn.duration_ns = Some(self.started.elapsed().as_nanos() as i64);
        self.send(turn);
    }
}

tokio::task_local! {
    static CURRENT: Turn;
}

/// Handle to the turn being traced. Empty when tracing is off.
#[derive(Clone)]
pub struct Turn(Option<Arc<Inner>>);

impl Turn {
    /// Call once the user's message is stored. A message refused for privacy is
    /// not stored: its turn is started and closed at once as refused.
    pub fn start(db: &Database, session_id: &str, provider: &str, model: &str, privacy_class: &str) -> Self {
        Self::start_as(Origin::Chat, db, session_id, Some((provider, model)), privacy_class)
    }

    /// A turn of any origin. `session_id` is empty when the call belongs to no
    /// chat. `asked`: the provider and model, when one was chosen for the turn
    /// as a whole.
    pub fn start_as(
        origin: Origin,
        db: &Database,
        session_id: &str,
        asked: Option<(&str, &str)>,
        privacy_class: &str,
    ) -> Self {
        let Some(file) = store::file_if_enabled(db) else { return Turn(None) };
        let start_ns = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64);
        let turn = Span {
            trace_id: new_trace_id(),
            span_id: new_span_id(),
            parent_id: None,
            session_id: session_id.to_string(),
            kind: Kind::Turn,
            status: Status::Running,
            start_ns,
            duration_ns: None,
            attrs: Attrs {
                origin: Some(origin),
                provider: asked.map(|(p, _)| known_provider(p)),
                model_asked: asked.and_then(|(_, m)| clean_model(m)),
                privacy_class: known_privacy(privacy_class),
                ..Attrs::default()
            },
        };
        let inner = Inner {
            recorder: store::Recorder::global(),
            file,
            turn,
            started: Instant::now(),
            state: Mutex::new(State { call: None, outcome: None, unreachable: false, declined: false, last: None, sent: false }),
        };
        inner.send(inner.turn.clone());
        Turn(Some(Arc::new(inner)))
    }

    /// Run `f` as this turn, so provider calls inside it are traced.
    pub async fn scope<F: std::future::Future>(self, f: F) -> F::Output {
        CURRENT.scope(self, f).await
    }

    /// The context for this turn is ready. If older messages were tucked away
    /// on the way, the time from the start of the turn is a compaction span.
    pub fn prepared(&self, compacted: bool) {
        let Some(t) = self.0.as_ref().filter(|_| compacted) else { return };
        let open = Open { span: t.child(Kind::Compaction, t.started), started: t.started, remote: false };
        t.close(open, Status::Ok, None);
    }

    /// The turn stopped before a request was made.
    pub fn stopped_early(&self, status: Status, error: ErrorClass) {
        self.ended(status, Some(error));
    }

    /// How the turn ended.
    pub fn ended(&self, status: Status, error: Option<ErrorClass>) {
        let Some(t) = &self.0 else { return };
        t.state.lock().unwrap_or_else(|e| e.into_inner()).outcome = Some((status, error));
    }

    /// The call of a turn that is not a chat's has returned. `ok`: with what
    /// was asked for. The status follows the request and the reason follows the
    /// latest model call. A turn without an answer is refused only when nothing
    /// was sent.
    fn finish(&self, ok: bool) {
        let Some(t) = &self.0 else { return };
        let mut state = t.state.lock().unwrap_or_else(|e| e.into_inner());
        let end = match state.last {
            // A reply arrived, but nothing could be made of it.
            Some((Status::Ok, _)) if !ok => (Status::Failed, Some(ErrorClass::CallFailed)),
            Some((_, why)) if ok => (Status::Ok, why),
            Some((Status::Refused, why)) if state.sent => (Status::Failed, why),
            Some(last) => last,
            None if ok => (Status::Ok, None),
            None => (Status::Refused, Some(ErrorClass::RefusedBeforeSending)),
        };
        state.outcome.get_or_insert(end);
    }

    /// The reply arrived but could not be saved.
    pub fn not_saved(&self) {
        self.stopped_early(Status::Failed, ErrorClass::Internal);
    }

    /// Stop won the race against saving the reply.
    pub fn stop_won(&self) {
        self.stopped_early(Status::Cancelled, ErrorClass::Cancelled);
    }

    /// The model's part is over: with a reply, without one, or stopped.
    /// `sent` says whether anything left for the provider.
    pub fn replied(&self, sent: bool, reply: Option<&GenerationResponse>, stopped: bool) {
        let Some(t) = &self.0 else { return };
        let outcome = match (reply, stopped, sent) {
            (_, true, _) => (Status::Cancelled, Some(ErrorClass::Cancelled)),
            (Some(_), _, _) => (Status::Ok, None),
            (None, _, false) => (Status::Refused, Some(ErrorClass::RefusedBeforeSending)),
            (None, _, true) => (Status::Failed, Some(ErrorClass::CallFailed)),
        };
        let (open, outcome) = {
            let mut state = t.state.lock().unwrap_or_else(|e| e.into_inner());
            let outcome = match outcome.0 {
                Status::Refused | Status::Failed if state.unreachable => {
                    (Status::Failed, Some(ErrorClass::EngineUnreachable))
                }
                Status::Failed if state.declined => (Status::Declined, Some(ErrorClass::ProviderDeclined)),
                _ => outcome,
            };
            state.outcome = Some(outcome);
            (state.call.take(), outcome)
        };
        // A streamed local call is still open: its reply ends here.
        if let Some(mut open) = open {
            fill(&mut open, reply, sent);
            t.close(open, outcome.0, outcome.1);
        }
        #[cfg(test)]
        if let Some(hook) = after_reply().lock().unwrap().remove(&t.turn.session_id) {
            hook();
        }
    }
}

/// Run `call`, one way of asking a model other than a chat, as one turn. The
/// turn ends on every way out: when `call` returns (`ok` says whether it got
/// what was asked for), and when it is dropped, which counts as stopped. Inside
/// another traced turn no second one is made. Temporary chats never come here.
pub async fn traced<F: std::future::Future>(
    origin: Origin,
    db: &Database,
    session_id: &str,
    asked: Option<(&str, &str)>,
    privacy_class: &str,
    ok: fn(&F::Output) -> bool,
    call: F,
) -> F::Output {
    // Boxed, so that the wrapped call is held only once.
    let call = Box::pin(call);
    if CURRENT.try_with(|outer| outer.0.is_some()).unwrap_or(false) {
        return call.await;
    }
    let turn = Turn::start_as(origin, db, session_id, asked, privacy_class);
    let out = turn.clone().scope(call).await;
    turn.finish(ok(&out));
    out
}

/// [`traced`] for a handler's answer: a success status is what was asked for.
pub fn answered(response: &axum::response::Response) -> bool {
    response.status().is_success()
}

/// The spending limit refused the model call that was about to be made.
pub fn spend_refused() {
    stopped_before_call(Status::Refused, ErrorClass::SpendRefused);
}

/// The gateway itself failed before the model call could be made.
pub fn faulted() {
    stopped_before_call(Status::Failed, ErrorClass::Internal);
}

fn stopped_before_call(status: Status, error: ErrorClass) {
    let _ = CURRENT.try_with(|turn| {
        let Some(t) = &turn.0 else { return };
        t.state.lock().unwrap_or_else(|e| e.into_inner()).last = Some((status, Some(error)));
    });
}

/// Test seam: run something right after a chat's model part ends, before its
/// reply is saved.
#[cfg(test)]
fn after_reply() -> &'static Mutex<std::collections::HashMap<String, Box<dyn FnOnce() + Send>>> {
    static HOOKS: std::sync::OnceLock<Mutex<std::collections::HashMap<String, Box<dyn FnOnce() + Send>>>> =
        std::sync::OnceLock::new();
    HOOKS.get_or_init(Default::default)
}

/// The model the provider named and the token counts it reported.
fn fill_reported(a: &mut Attrs, m: &GenerationMetrics) {
    // Stored as reported, also when it is the name that was asked for. `None`
    // is "not reported".
    a.model_served = m.model_answered.as_deref().and_then(clean_model);
    a.input_tokens = m.usage_reported.then_some(m.input_tokens);
    a.output_tokens = m.usage_reported.then_some(m.output_tokens);
    a.cached_tokens = m.cache_reported.then_some(m.cached_tokens);
}

fn fill(open: &mut Open, reply: Option<&GenerationResponse>, sent: bool) {
    let a = &mut open.span.attrs;
    if !sent {
        a.left_computer = Some(false);
    } else if open.remote && reply.is_some() {
        // Without a reply, no connection may ever have been made.
        a.left_computer = Some(true);
    }
    let Some(r) = reply else { return };
    let m = &r.metrics;
    fill_reported(a, m);
    // No text, no first token. The built-in engine's delay is made up.
    let timed = !r.text.is_empty() && a.provider != Some("local_builtin");
    a.ttft_source = known_ttft_source(&m.ttft_source).filter(|_| timed);
    a.ttft_ms = a.ttft_source.map(|_| m.ttft_ms);
}

/// A provider call is starting. Does nothing outside a traced turn.
pub fn call_started(req: &GenerationRequest) {
    let _ = CURRENT.try_with(|turn| {
        let Some(t) = &turn.0 else { return };
        let started = Instant::now();
        let mut span = t.child(Kind::ModelCall, started);
        span.attrs.provider = Some(known_provider(&req.provider));
        span.attrs.model_asked = clean_model(&req.model_id);
        span.attrs.privacy_class = known_privacy(&req.privacy_class);
        let destination = crate::providers::destination(&req.provider, req.endpoint.as_deref());
        // Whether it leaves is only known once it has been sent.
        let remote = matches!(destination, Destination::LocalNetwork | Destination::Internet);
        span.attrs.left_computer = (!remote).then_some(false);
        // Only the Claude path ever sends a second time, and does not say so.
        span.attrs.retry_count = (req.provider != "claude").then_some(0);
        t.send(span.clone());
        let previous = t.state.lock().unwrap_or_else(|e| e.into_inner()).call.replace(Open { span, started, remote });
        if let Some(open) = previous {
            t.close(open, Status::Failed, Some(ErrorClass::CallFailed));
        }
    });
}

/// The call that [`call_started`] opened has ended. `unreachable`: the engine
/// did not answer at all. `declined`: the provider refused the request.
pub fn call_finished(reply: Option<&GenerationResponse>, sent: bool, unreachable: bool, declined: Option<&Declined>) {
    let _ = CURRENT.try_with(|turn| {
        let Some(t) = &turn.0 else { return };
        let mut open = {
            let mut state = t.state.lock().unwrap_or_else(|e| e.into_inner());
            state.unreachable = unreachable;
            state.declined = declined.is_some();
            state.sent |= sent;
            let Some(open) = state.call.take() else { return };
            open
        };
        fill(&mut open, reply, sent);
        if let Some(d) = declined {
            let a = &mut open.span.attrs;
            fill_reported(a, &d.metrics);
            a.decline_category = d.category.clone();
            a.left_computer = a.left_computer.or(open.remote.then_some(true));
        }
        let (status, error) = match (reply, sent) {
            (Some(_), _) => (Status::Ok, None),
            _ if declined.is_some() => (Status::Declined, Some(ErrorClass::ProviderDeclined)),
            _ if unreachable => (Status::Failed, Some(ErrorClass::EngineUnreachable)),
            (None, false) => (Status::Refused, Some(ErrorClass::RefusedBeforeSending)),
            (None, true) => (Status::Failed, Some(ErrorClass::CallFailed)),
        };
        t.state.lock().unwrap_or_else(|e| e.into_inner()).last = Some((status, error));
        t.close(open, status, error);
    });
}
