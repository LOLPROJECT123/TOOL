//! Failure types from recorded runs, and regression cases made from them (#67).
//!
//! Everything here is read from what was already recorded, by exact rules on
//! status and structure. No model judges anything and no wording is guessed
//! at. See `docs/failure-types.md`.
//!
//! * `taxonomy.rs`: the types and their rules.
//! * `finder.rs`: the bounded, read-only scan.
//! * `chat_turns.rs`: chat turns without a reply, from the timing records.
//! * `cases.rs`: what a saved regression case holds, and saving one.
//! * `routes.rs`: owner-only HTTP routes.

pub mod cases;
pub mod chat_turns;
#[cfg(test)]
mod chat_turns_tests;
pub mod finder;
pub mod regressions;
pub mod routes;
pub mod taxonomy;
#[cfg(test)]
mod tests;

pub use cases::migrate;
