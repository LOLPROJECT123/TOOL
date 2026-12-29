//! Downloading one public GGUF file from Hugging Face (#118), at an exact
//! revision, checked against the SHA-256 the Hub lists, into
//! `<data_dir>/models`. Only on the owner's click, without a login and never
//! under Local Only. A download gives no extra trust: the engine start checks
//! the file in full as it does any other. `docs/model-downloads.md` says more.

mod fetch;
mod hub;
pub(crate) mod names;
mod routes;
mod store;
mod transfer;

#[cfg(test)]
mod delete_tests;
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod transfer_tests;

pub use routes::routes;
pub use store::migrate;

/// Said wherever search words are about to leave the computer.
pub const SEARCH_NOTE: &str = "Your search words are sent to huggingface.co.";
/// Largest file downloaded.
pub const MAX_FILE: u64 = 200_000_000_000;
