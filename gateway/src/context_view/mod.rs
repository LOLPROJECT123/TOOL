//! Context view (#48): what each chat request was made of.
//!
//! Metadata only: part sizes, counts, names of the model and provider, and
//! the usage the provider reported. No prompt, reply, note, skill or file
//! text is stored. Recording happens beside the chat: it never changes the
//! request, and a failed write is only logged.

pub mod compose;
pub mod evidence;
pub mod routes;
pub mod store;

#[cfg(test)]
mod tests;

pub use routes::routes;

use crate::db::{Database, EventRecord};
use crate::providers::replay::ReplayHistory;
use crate::providers::{GenerationRequest, GenerationResponse};

/// What the chat path added to the compiled history before sending.
pub struct Injected<'a> {
    /// Reference notes used (0: no notes block).
    pub notes: usize,
    /// Skills used (0: no skills block).
    pub skills: usize,
    /// The small-window preamble, when that profile was applied.
    pub preamble: Option<&'a str>,
    /// The client named the context window.
    pub limit_stated: bool,
}

/// The measured make-up of one request, taken before it is sent.
pub struct Capture {
    session_id: String,
    user_seq: i64,
    provider: String,
    model_asked: String,
    context_limit: i64,
    limit_stated: bool,
    composition: Option<compose::Composition>,
}

impl Capture {
    pub fn new(
        db: &Database,
        session_id: &str,
        user_event: &EventRecord,
        req: &GenerationRequest,
        history: &ReplayHistory,
        injected: Injected<'_>,
    ) -> Self {
        let composition = match compose::compose(db, session_id, user_event, req, history, &injected) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(error = %e, "context view: this request could not be measured");
                None
            }
        };
        Self {
            session_id: session_id.to_string(),
            user_seq: user_event.seq,
            provider: req.provider.clone(),
            model_asked: req.model_id.clone(),
            context_limit: req.context_limit,
            limit_stated: injected.limit_stated,
            composition,
        }
    }

    /// Store the row once the reply is settled. `response` is `None` when no
    /// reply came back.
    pub fn record(self, db: &Database, response: Option<&GenerationResponse>) {
        let Some(composition) = self.composition else { return };
        let row = store::NewRequest {
            session_id: self.session_id,
            user_seq: self.user_seq,
            provider: self.provider,
            model_asked: self.model_asked,
            context_limit: self.context_limit,
            limit_stated: self.limit_stated,
            composition,
            usage: response.map(|r| store::Usage::from_metrics(&r.metrics, &r.provider_used)),
            model_served: response.map(|r| r.model_used.clone()),
            prefix: response.and_then(|r| r.metrics.prefix.clone()),
        };
        if let Err(e) = store::insert(db, &row, store::MAX_ROWS_PER_SESSION) {
            tracing::warn!(error = %e, "context view: this request was not recorded");
        }
    }
}
