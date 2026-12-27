//! Dense or mixture of experts, from what the model's header says (#117).
//!
//! Only header fields and the header's list of weights count, never a name.
//! What is missing or contradicts itself is "not known", never "dense".

use crate::model_integrity::scanner::{read_gguf_string, read_u32_le, read_u64_le};
use serde::Serialize;
use std::io::Read;

/// Most weights listed in a header that are read.
const MAX_TENSORS: u64 = 65_536;
/// Longest weight name read. llama.cpp's own limit is shorter.
const MAX_TENSOR_NAME: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Dense,
    Mixture,
    NotKnown,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Make {
    pub kind: Kind,
    pub total_params: Option<u64>,
    /// The weights that work on one word. Worked out, so an estimate.
    pub active_params: Option<u64>,
    pub experts: Option<u64>,
    /// How many of the experts work on one word.
    pub experts_used: Option<u64>,
}

impl Make {
    pub(super) fn not_known() -> Make {
        Make { kind: Kind::NotKnown, total_params: None, active_params: None, experts: None, experts_used: None }
    }
}

/// What the header's list of weights adds up to.
#[derive(Debug, Clone, Default, PartialEq)]
struct Tensors {
    total: u64,
    /// Numbers in the weights that belong to single experts.
    in_experts: u64,
    /// The last dimension of those weights: how many experts each one holds.
    width: Option<u64>,
    /// They do not all hold the same number.
    uneven: bool,
    /// The weights of numbered layers are listed.
    layers: bool,
    /// A router, or one weight to an expert as older files name them.
    routed: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Facts {
    /// The fields are an engine's answer, not a file's header.
    pub(super) from_engine: bool,
    /// `expert_count` as written. `Some(None)`: written, but not a number.
    experts: Option<Option<u64>>,
    used: Option<Option<u64>>,
    /// `general.parameter_count`. Ollama gives it; a file seldom does.
    stated: Option<u64>,
    tensors: Option<Tensors>,
}

impl Facts {
    /// One header field. `n` is None where the value is not a whole number.
    pub(super) fn set(&mut self, key: &str, n: Option<u64>) {
        if key == "general.parameter_count" {
            self.stated = n;
            return;
        }
        match key.split_once('.') {
            Some((_, "expert_count")) => self.experts = Some(n),
            Some((_, "expert_used_count")) => self.used = Some(n),
            _ => {}
        }
    }

    /// Read the list of weights that follows the last header field.
    pub(super) fn read_tensors<R: Read>(&mut self, r: &mut R, count: u64) {
        self.tensors = read_tensors(r, count);
    }

    /// `split`: whether the file is one part of several. None for an engine's
    /// answer and for a header that was not read through.
    pub(super) fn make(&self, split: Option<bool>) -> Make {
        // One part lists its own weights only.
        let listed = self.tensors.as_ref().filter(|_| split == Some(false));
        let total = match (listed.map(|t| t.total), self.stated) {
            (Some(a), Some(b)) if a != b => None,
            (a, b) => a.or(b),
        }
        .filter(|n| *n > 0 && split != Some(true));
        let tensors = self.tensors.as_ref();
        let own_weights = tensors.is_some_and(|t| t.width.is_some());
        match self.experts {
            Some(Some(experts)) if experts > 1 => {
                let used = self.used.flatten().filter(|u| *u > 0);
                // Weights that show another number of experts contradict it.
                let other = tensors.is_some_and(|t| t.uneven || t.width.is_some_and(|w| w != experts));
                if other || used.is_some_and(|u| u > experts) {
                    return Make::not_known();
                }
                let active = listed
                    .filter(|t| total == Some(t.total) && t.width.is_some())
                    .zip(used)
                    .map(|(t, used)| t.total - t.in_experts + t.in_experts / experts * used);
                Make { kind: Kind::Mixture, total_params: total, active_params: active, experts: Some(experts), experts_used: used }
            }
            // An engine must say it has none. A file may also say nothing: its
            // whole list of weights then shows numbered layers and no experts.
            said if !own_weights
                && !tensors.is_some_and(|t| t.routed)
                && match said {
                    Some(Some(0)) => self.from_engine || listed.is_some(),
                    None => listed.is_some_and(|t| t.layers),
                    _ => false,
                } =>
            {
                Make { kind: Kind::Dense, total_params: total, active_params: total, experts: None, experts_used: None }
            }
            _ => Make::not_known(),
        }
    }
}

/// None if the list is empty, too long, or cannot be read to its end.
fn read_tensors<R: Read>(r: &mut R, count: u64) -> Option<Tensors> {
    if count == 0 || count > MAX_TENSORS {
        return None;
    }
    let mut all = Tensors::default();
    for _ in 0..count {
        let name = read_gguf_string(r, MAX_TENSOR_NAME).ok()??;
        let dims = read_u32_le(r).ok()?;
        if !(1..=4).contains(&dims) {
            return None;
        }
        let (mut numbers, mut last) = (1u64, 0);
        for _ in 0..dims {
            last = read_u64_le(r).ok()?;
            numbers = numbers.checked_mul(last)?;
        }
        // The kind of number and where the data starts.
        read_u32_le(r).ok()?;
        read_u64_le(r).ok()?;
        all.total = all.total.checked_add(numbers)?;
        all.layers |= name.contains("blk.");
        all.routed |= name.contains("ffn_gate_inp")
            || ["ffn_up.", "ffn_down.", "ffn_gate."].iter().any(|old| {
                name.split_once(old).is_some_and(|(_, rest)| rest.starts_with(|c: char| c.is_ascii_digit()))
            });
        // llama.cpp's names for the weights of single experts: `…_exps.…`
        // and `…_chexps.…`.
        if name.contains("exps.") {
            all.in_experts += numbers; // never more than the total
            all.uneven |= all.width.is_some_and(|w| w != last);
            all.width = Some(last);
        }
    }
    Some(all)
}
