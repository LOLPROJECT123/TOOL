//! Eval arena (#42): measured results on a locked built-in task set, and A/B
//! runs that change exactly one setting of the same model.
//!
//! Every number comes from a graded reply or from what a provider reported,
//! or, where marked, is an upper bound.
//! There is no constant score and no built-in answer. See `docs/eval-arena.md`.
//!
//! * `tasks.rs`: the task set, its expected answers and its hash.
//! * `grade.rs`: strict graders.
//! * `plan.rs`: what a request asks for, and every reason to refuse it.
//! * `runner.rs`: the background job, the token cap and the gates.
//! * `budget.rs`: the money budget of a whole run.
//! * `stats.rs`: summaries and the paired bootstrap.
//! * `store.rs`: runs and trials in SQLite.
//! * `routes.rs`: owner-only HTTP routes.

pub mod ab_efficiency;
pub mod budget;
pub mod grade;
pub mod plan;
pub mod routes;
pub mod runner;
pub mod stats;
pub mod store;
pub mod tasks;
#[cfg(test)]
mod tests;

use futures_util::future::BoxFuture;
use std::sync::Arc;

/// What running a coding reply told us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeVerdict {
    Passed,
    Failed,
    /// The code was not run, so nothing is known about it.
    NotVerified,
}

/// `(code, tests) -> verdict`. Production uses the OS sandbox verifier;
/// tests pass a fake so results do not depend on the computer.
pub type Verifier = Arc<dyn Fn(String, String) -> BoxFuture<'static, CodeVerdict> + Send + Sync>;

pub fn sandbox_verifier() -> Verifier {
    Arc::new(|code: String, tests: String| {
        Box::pin(async move {
            use crate::api::code_verify::{verify_python_code, Verdict};
            match verify_python_code(&code, &tests).await.verdict {
                Verdict::Passed => CodeVerdict::Passed,
                Verdict::Failed => CodeVerdict::Failed,
                Verdict::NotVerified => CodeVerdict::NotVerified,
            }
        })
    })
}
