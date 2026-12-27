//! Documents and their versions, kept in the gateway's database (#139).

// Nothing outside tests reads or saves yet; the routes come next.
#[cfg_attr(not(test), allow(dead_code))]
mod store;

pub use store::migrate;
