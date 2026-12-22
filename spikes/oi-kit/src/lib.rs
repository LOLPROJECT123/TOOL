//! Issue #49 spike: a throwaway host around the toolkit, used only by the
//! tests. Without the `oi` feature this crate is empty.
#![cfg(feature = "oi")]

pub mod fake;
pub mod host;
