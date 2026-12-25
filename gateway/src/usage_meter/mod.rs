//! Usage meter (#145): one owner-only answer per chat about context, speed
//! and money, where every number says how it is known.
//!
//! Numbers, fixed labels and provider or model names; never any chat text.
//! No provider is called.

pub mod routes;
pub mod store;
pub mod sums;
pub mod window;

#[cfg(test)]
mod tests;

pub use routes::routes;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Exact,
    Estimated,
    Unknown,
}

/// Where a number came from. A fixed list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Source {
    #[serde(rename = "provider reported")]
    ProviderReported,
    #[serde(rename = "spend ledger")]
    SpendLedger,
    #[serde(rename = "price table")]
    PriceTable,
    #[serde(rename = "engine reported")]
    EngineReported,
    #[serde(rename = "owner entered")]
    OwnerEntered,
    #[serde(rename = "reported by a local program")]
    LocalProgram,
    #[serde(rename = "TOOL's estimate")]
    ToolEstimate,
}

pub const TOKENS: &str = "tokens";
pub const TOKENS_PER_SECOND: &str = "tokens_per_second";
pub const USD: &str = "USD";
pub const PERCENT: &str = "percent";
pub const TIME: &str = "unix_seconds";

/// One number with how it is known. An unknown value has no number.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Value {
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// When it was measured (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_at: Option<String>,
    pub unit: String,
    /// Some part is missing, so the real figure is this or more.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub at_least: bool,
    /// The real figure may be less than this (an upper-bound price, say), so
    /// it is never also "at least".
    #[serde(skip)]
    pub may_be_less: bool,
}

impl Value {
    pub fn unknown(unit: &str) -> Self {
        Value { kind: Kind::Unknown, value: None, source: None, measured_at: None, unit: unit.into(), at_least: false, may_be_less: false }
    }

    fn known(kind: Kind, v: f64, source: Source, at: &str, unit: &str) -> Self {
        if !v.is_finite() || v < 0.0 {
            return Value::unknown(unit);
        }
        Value { kind, value: Some(v), source: Some(source), measured_at: Some(at.into()), unit: unit.into(), at_least: false, may_be_less: false }
    }

    pub fn exact(v: f64, source: Source, at: &str, unit: &str) -> Self {
        Value::known(Kind::Exact, v, source, at, unit)
    }

    pub fn estimated(v: f64, source: Source, at: &str, unit: &str) -> Self {
        Value::known(Kind::Estimated, v, source, at, unit)
    }

    /// Marks a number that may be above the real figure.
    pub fn may_be_less(mut self) -> Self {
        if self.value.is_some() {
            self.may_be_less = true;
            self.at_least = false;
            self.kind = Kind::Estimated;
        }
        self
    }

    /// Some part is missing from a known number: it is an estimate, and a
    /// lower bound unless it may also be too high.
    pub fn or_more(mut self) -> Self {
        if self.value.is_some() {
            self.at_least = !self.may_be_less;
            self.kind = Kind::Estimated;
        }
        self
    }

    /// The sum of `parts`. One estimated part makes it estimated; an unknown
    /// or partial part makes it "at least"; nothing known makes it unknown.
    /// No parts at all is unknown: a caller that knows the total is zero says so.
    pub fn sum(parts: &[Value], unit: &str) -> Value {
        let known: Vec<&Value> = parts.iter().filter(|p| p.value.is_some()).collect();
        let Some(first) = known.first() else { return Value::unknown(unit) };
        let source = if known.iter().all(|p| p.source == first.source) {
            first.source
        } else {
            Some(Source::ToolEstimate)
        };
        let partial = known.len() < parts.len() || known.iter().any(|p| p.at_least);
        let estimated = partial || known.iter().any(|p| p.kind != Kind::Exact);
        let may_be_less = known.iter().any(|p| p.may_be_less);
        Value {
            kind: if estimated { Kind::Estimated } else { Kind::Exact },
            value: Some(known.iter().filter_map(|p| p.value).sum()),
            source,
            measured_at: known.iter().filter_map(|p| p.measured_at.clone()).max(),
            unit: unit.into(),
            at_least: partial && !may_be_less,
            may_be_less,
        }
    }
}
