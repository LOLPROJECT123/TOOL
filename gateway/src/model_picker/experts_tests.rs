//! Dense or mixture of experts, read from headers made for the purpose.

use super::experts::{Kind, Make};
use super::gather;
use serde_json::json;

fn text(b: &mut Vec<u8>, s: &str) {
    b.extend((s.len() as u64).to_le_bytes());
    b.extend(s.as_bytes());
}

/// A GGUF header of 32-bit numbers, then its list of weights.
fn header(numbers: &[(&str, u32)], tensors: &[(&str, &[u64])]) -> Vec<u8> {
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend((tensors.len() as u64).to_le_bytes());
    b.extend((numbers.len() as u64).to_le_bytes());
    for (key, value) in numbers {
        text(&mut b, key);
        b.extend(4u32.to_le_bytes());
        b.extend(value.to_le_bytes());
    }
    for (name, dims) in tensors {
        text(&mut b, name);
        b.extend((dims.len() as u32).to_le_bytes());
        dims.iter().for_each(|d| b.extend(d.to_le_bytes()));
        b.extend(0u32.to_le_bytes());
        b.extend(0u64.to_le_bytes());
    }
    b
}

fn read(name: &str, bytes: &[u8]) -> Make {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    // As the list reads it: the file name can say that it is one part.
    let size = bytes.len() as u64;
    let arch = gather::cached_arch(&path, size, None);
    arch.make.make(arch.split)
}

fn of(bytes: &[u8]) -> Make {
    read("m.gguf", bytes)
}

fn mixture(total: Option<u64>, active: Option<u64>, experts: u64, used: Option<u64>) -> Make {
    Make { kind: Kind::Mixture, total_params: total, active_params: active, experts: Some(experts), experts_used: used }
}

fn dense(total: u64) -> Make {
    Make { kind: Kind::Dense, total_params: Some(total), active_params: Some(total), experts: None, experts_used: None }
}

const PLAIN: &[(&str, &[u64])] = &[("token_embd.weight", &[10, 100]), ("blk.0.ffn_up.weight", &[10, 40])];
/// 1000 shared numbers, 80 of them the router's, and 3200 in eight experts.
const MIXED: &[(&str, &[u64])] = &[
    ("token_embd.weight", &[10, 92]),
    ("blk.0.ffn_gate_inp.weight", &[10, 8]),
    ("blk.0.ffn_up_exps.weight", &[10, 40, 8]),
];
/// Older files name one weight to an expert.
const OLD_NAMES: &[(&str, &[u64])] = &[("blk.0.ffn_up.0.weight", &[10, 40])];
const EIGHT: (&str, u32) = ("x.expert_count", 8);
const UNEVEN: &[(&str, &[u64])] = &[("blk.0.ffn_down_chexps.weight", &[10, 4]), ("blk.0.ffn_up_exps.weight", &[10, 8])];
const TWO: (&str, u32) = ("x.expert_used_count", 2);

#[test]
fn a_mixture_is_counted_from_its_list_of_weights() {
    assert_eq!(of(&header(&[EIGHT, TWO], MIXED)), mixture(Some(4200), Some(1800), 8, Some(2)));
    // Without the number in use, how much works on a word is not known.
    assert_eq!(of(&header(&[EIGHT], MIXED)), mixture(Some(4200), None, 8, None));
    assert_eq!(of(&header(&[EIGHT, ("x.expert_used_count", 0)], MIXED)), mixture(Some(4200), None, 8, None));
    // Nor where no weights of single experts are recognised.
    assert_eq!(of(&header(&[EIGHT, TWO], PLAIN)), mixture(Some(1400), None, 8, Some(2)));
    // Old names, one weight to an expert, agree with a count.
    assert_eq!(of(&header(&[EIGHT], OLD_NAMES)), mixture(Some(400), None, 8, None));
}

#[test]
fn a_dense_model_is_one_whose_whole_list_shows_no_experts() {
    assert_eq!(of(&header(&[("x.block_count", 1)], PLAIN)), dense(1400));
    assert_eq!(of(&header(&[("x.expert_count", 0)], PLAIN)), dense(1400));
}

#[test]
fn what_is_missing_or_contradictory_is_not_known() {
    let cut = |bytes: Vec<u8>, by: usize| bytes[..bytes.len() - by].to_vec();
    for (what, bytes) in [
        ("no list of weights", header(&[("x.block_count", 1)], &[])),
        ("a list cut short", cut(header(&[], PLAIN), 4)),
        ("no numbered layers", header(&[], &[("conv.weight", &[10, 10])])),
        ("expert weights and no count", header(&[TWO], MIXED)),
        ("no experts, but expert weights", header(&[("x.expert_count", 0)], MIXED)),
        ("one expert", header(&[("x.expert_count", 1)], PLAIN)),
        ("more in use than there are", header(&[EIGHT, ("x.expert_used_count", 9)], MIXED)),
        ("a count the weights do not show", header(&[("x.expert_count", 4), TWO], MIXED)),
        ("expert weights of two widths", header(&[EIGHT, TWO], UNEVEN)),
        ("a router and no count", header(&[], &[("blk.0.ffn_gate_inp.weight", &[10, 8])])),
        ("one weight to an expert and no count", header(&[], OLD_NAMES)),
        ("no experts, but a router", header(&[("x.expert_count", 0)], &[("blk.0.ffn_gate_inp.weight", &[10, 8])])),
        ("no experts, and no list", header(&[("x.expert_count", 0)], &[])),
        ("no experts, and a list cut short", cut(header(&[("x.expert_count", 0)], PLAIN), 4)),
        ("not a model file", b"not a header".to_vec()),
    ] {
        assert_eq!(of(&bytes), Make::not_known(), "{what}");
    }
    // A count that is not a whole number: kind 6 is a decimal number.
    let mut b = header(&[("x.expert_count", 8)], PLAIN);
    let at = 24 + 8 + "x.expert_count".len();
    b[at] = 6;
    assert_eq!(of(&b), Make::not_known());
}

#[test]
fn one_part_of_several_has_no_size_of_its_own() {
    let part = "m-00001-of-00002.gguf";
    assert_eq!(read(part, &header(&[EIGHT, TWO], MIXED)), mixture(None, None, 8, Some(2)));
    assert_eq!(read(part, &header(&[("x.block_count", 1)], PLAIN)), Make::not_known());
    assert_eq!(read(part, &header(&[("x.expert_count", 0)], PLAIN)), Make::not_known());
    assert_eq!(of(&header(&[("split.count", 2), EIGHT], MIXED)), mixture(None, None, 8, None));
}

#[test]
fn a_huge_or_broken_list_is_given_up() {
    let mut many = header(&[], PLAIN);
    many[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(of(&many), Make::not_known());
    let huge = header(&[], &[("blk.0.a", &[u64::MAX, 2])]);
    assert_eq!(of(&huge), Make::not_known());
    let five = header(&[], &[("blk.0.a", &[1, 1, 1, 1, 1])]);
    assert_eq!(of(&five), Make::not_known());
    let long = format!("blk.{}", "n".repeat(300));
    assert_eq!(of(&header(&[], &[(long.as_str(), &[4])])), Make::not_known());
}

#[test]
fn ollamas_answer_counts_what_it_says_and_no_more() {
    let said = |info: serde_json::Value| {
        let mut arch = gather::Arch::default();
        gather::set_model_info(&mut arch, &json!({ "model_info": info }));
        arch.make.make(arch.split)
    };
    let mixed = json!({"general.parameter_count": 46_700_000_000u64, "x.expert_count": 8, "x.expert_used_count": 2});
    assert_eq!(said(mixed), mixture(Some(46_700_000_000), None, 8, Some(2)));
    assert_eq!(said(json!({"general.parameter_count": 500, "x.expert_count": 0})), dense(500));
    // Saying nothing about experts is not saying there are none.
    assert_eq!(said(json!({"general.parameter_count": 500, "x.block_count": 4})), Make::not_known());
    assert_eq!(said(json!({"x.expert_count": [8, 8]})), Make::not_known());
    assert_eq!(said(json!({"general.name": "Mixtral 8x7B"})), Make::not_known());
}
