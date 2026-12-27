//! Whether a listed file is estimated to fit this computer (#118).

use super::{fit_of, split_sizes, whole, NO_MEMORY_READING, NOT_SCANNED, PARTS_UNKNOWN, VISION_FILE};
use crate::model_downloads::hub::Listed;
use crate::model_downloads::test_support::*;
use crate::model_picker::gather::Hardware;
use axum::http::StatusCode;
use serde_json::{json, Value};

const GIB: u64 = 1024 * 1024 * 1024;

fn hw(ram: f64, gpu: Option<f64>) -> Hardware {
    Hardware { free_ram_gb: ram, free_gpu_gb: gpu, gpu_reading_reliable: true, cards: gpu.is_some() as usize, unified: false, kept_free_gb: None }
}

/// (badge, which memory) for a model of `gib` GiB.
fn said(hw: &Hardware, gib: u64) -> (String, Value) {
    let v = fit_of(FILE, Ok(hw), (Some(gib * GIB), 1));
    (v["badge"].as_str().unwrap().to_string(), v["memory"].clone())
}

#[test]
fn the_pickers_sum_is_used_without_context() {
    let v = fit_of(FILE, Ok(&hw(16.0, Some(8.0))), (Some(4 * GIB), 1));
    // The file and the engine's 0.65, no context.
    assert!(v["reason"].as_str().unwrap().contains("About 4.65 GB needed"), "{v}");
    assert_eq!((v["badge"].as_str(), v["memory"].as_str(), v["parts"].as_u64()), (Some("fits"), Some("card"), Some(1)));
    assert!(v["short_gb"].is_null());
}

#[test]
fn the_graphics_card_and_main_memory_are_told_apart() {
    assert_eq!(said(&hw(16.0, Some(8.0)), 10), ("partly_on_gpu".into(), json!("card")));
    assert_eq!(said(&hw(4.0, Some(8.0)), 20), ("too_large".into(), json!("card")));
    assert_eq!(said(&hw(16.0, None), 10), ("fits".into(), json!("main")));
    assert_eq!(said(&hw(8.0, None), 10), ("too_large".into(), json!("main")));
    let shared = Hardware { unified: true, ..hw(16.0, None) };
    assert_eq!(said(&shared, 10), ("fits".into(), json!("shared")));
    let shaky = Hardware { gpu_reading_reliable: false, ..hw(2.0, Some(4.0)) };
    assert_eq!(said(&shaky, 40), ("unknown".into(), json!("unsure")));
}

#[test]
fn what_the_system_keeps_free_is_said_when_it_would_be_used() {
    let kept = Hardware { kept_free_gb: Some(4.0), ..hw(8.0, None) };
    let v = fit_of(FILE, Ok(&kept), (Some(5 * GIB), 1));
    assert_eq!((v["badge"].as_str(), v["short_gb"].as_f64()), (Some("fits"), Some(1.65)));
}

#[test]
fn a_missing_figure_is_never_fits() {
    let size = fit_of(FILE, Ok(&hw(64.0, Some(24.0))), (None, 1));
    let memory = fit_of(FILE, Ok(&hw(0.0, None)), (Some(GIB), 1));
    let scan = fit_of(FILE, Err(NOT_SCANNED), (Some(GIB), 1));
    let parts = fit_of(FILE, Ok(&hw(64.0, Some(24.0))), (None, 3));
    for v in [&size, &memory, &scan, &parts] {
        assert_eq!(v["badge"], "unknown", "{v}");
    }
    assert!(size["reason"].as_str().unwrap().contains("size is unknown"), "{size}");
    assert_eq!(memory["reason"], NO_MEMORY_READING);
    assert_eq!(scan["reason"], NOT_SCANNED);
    assert_eq!(parts["reason"], PARTS_UNKNOWN);
}

fn listed(files: &[(&str, Option<u64>)]) -> Vec<Listed> {
    files.iter().map(|(f, size)| Listed { file: f.to_string(), size: *size, sha256: None }).collect()
}

fn sizes(files: &[(&str, Option<u64>)]) -> Vec<(Option<u64>, usize)> {
    let all = listed(files);
    let refs: Vec<&Listed> = all.iter().collect();
    let split = split_sizes(&refs);
    refs.iter().map(|f| whole(&split, f)).collect()
}

#[test]
fn a_part_listed_twice_or_with_an_unreadable_number_gives_no_size() {
    let twice = [("m-00001-of-00002.gguf", Some(5)), ("M-1-of-2.gguf", Some(5)), ("m-00002-of-00002.gguf", Some(5))];
    assert_eq!(sizes(&twice), [(None, 2), (None, 2), (None, 2)]);
    // Too long to read: still a part, never a whole model.
    let long = "9".repeat(40);
    let (part, total) = (format!("m-{long}-of-00002.gguf"), format!("m-00001-of-{long}.gguf"));
    assert_eq!(sizes(&[(part.as_str(), Some(5)), (total.as_str(), Some(5))]), [(None, 0), (None, 0)]);
    let v = fit_of("m-00001-of-00002.gguf", Ok(&hw(64.0, None)), (None, 0));
    assert_eq!((v["badge"].as_str(), v["reason"].as_str()), (Some("unknown"), Some(PARTS_UNKNOWN)));
}

#[test]
fn several_cards_are_not_added_up_and_that_is_said() {
    let two = Hardware { cards: 2, ..hw(16.0, Some(8.0)) };
    let v = fit_of(FILE, Ok(&two), (Some(4 * GIB), 1));
    assert!(v["reason"].as_str().unwrap().contains("Only one of the 2 graphics cards is counted."), "{v}");
    assert_eq!(v["memory"], "card");
}

#[test]
fn a_vision_file_is_an_addition_with_no_verdict_of_its_own() {
    for scan in [Ok(&hw(64.0, Some(24.0))), Err(NOT_SCANNED)] {
        let v = fit_of("MMProj-model-F16.gguf", scan, (Some(GIB), 1));
        assert_eq!((v["badge"].as_str(), v["reason"].as_str()), (Some("addition"), Some(VISION_FILE)));
        assert!(v["memory"].is_null() && v["short_gb"].is_null(), "{v}");
    }
}

#[test]
fn without_a_scan_it_says_what_to_do() {
    assert!(NOT_SCANNED.contains("no hardware scan now") && NOT_SCANNED.contains("Press Rescan, then Show files again."));
}

#[test]
fn the_parts_of_a_model_count_together() {
    let two = [("m-00001-of-00002.gguf", Some(5)), ("m-00002-of-00002.GGUF", Some(7)), ("m.gguf", Some(3))];
    assert_eq!(sizes(&two), [(Some(12), 2), (Some(12), 2), (Some(3), 1)]);
    // Another model's parts are not added.
    let others = [("a-00001-of-00002.gguf", Some(5)), ("b-00002-of-00002.gguf", Some(7))];
    assert_eq!(sizes(&others), [(None, 2), (None, 2)]);
}

#[test]
fn a_part_that_is_missing_or_has_no_size_gives_no_size() {
    assert_eq!(sizes(&[("m-00001-of-00003.gguf", Some(5)), ("m-00002-of-00003.gguf", Some(5))]), [(None, 3), (None, 3)]);
    assert_eq!(sizes(&[("m-00001-of-00002.gguf", Some(5)), ("m-00002-of-00002.gguf", None)]), [(None, 2), (None, 2)]);
    assert_eq!(sizes(&[("m-00001-of-00002.gguf", Some(5)), ("m-00003-of-00002.gguf", Some(5))]), [(None, 2), (None, 2)]);
    assert_eq!(sizes(&[("m.gguf", Some(0)), ("n.gguf", None)]), [(None, 1), (None, 1)]);
}

async fn files(e: &Env) -> Vec<Value> {
    let (st, v) = e.post("/model-downloads/files", Some(json!({ "repo": REPO }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v["files"].as_array().unwrap().clone()
}

#[tokio::test]
async fn before_the_hardware_scan_the_list_says_not_known() {
    let e = env().await;
    let listed = files(&e).await;
    assert_eq!(listed[0]["fit"]["badge"], "unknown");
    assert_eq!(listed[0]["fit"]["reason"], NOT_SCANNED);
    // The list itself is as before, and no further question was asked.
    assert_eq!(listed[0]["file"], FILE);
    assert_eq!(e.stand_in.total(), 2);
}

#[tokio::test]
async fn with_a_scan_each_file_is_estimated_and_none_is_left_out_or_blocked() {
    let e = env().await;
    let field = |value: Value| json!({"value": value, "source": "test", "confidence": "high", "timestamp": "t"});
    let report = json!({
        "detected_at": "t", "probe_duration_ms": 0,
        "os": field(json!({"family":"linux","name":"l","version":"1","kernel":"1","arch":"x86_64","is_wsl2":false,"topology_note":""})),
        "cpu": field(json!({"brand":"c","physical_cores":4,"logical_cores":8,"simd_features":[],"recommended_decode_threads":4,"recommended_prefill_threads":8})),
        "memory": field(json!({"total_gb":16.0,"available_gb":8.0,"swap_total_gb":0.0,"swap_used_gb":0.0,"unified_memory":false,"usable_for_models_gb":8.0})),
        "gpus": field(json!([])),
        "storage": field(json!({"model_dir":"m","free_gb":100.0,"total_gb":200.0,"disk_kind":"SSD","est_read_gbps":3.0,"warning":null})),
        "runtimes": [], "local_models": [], "api_providers": [],
        "recommendations": {"default_profile":"Balanced","selected_backend":"CPU","usable_compute_gb":8.0,"est_memory_bandwidth_gbps":50.0,"picks":[],"profiles":[],"summary_plain_language":""},
        "never_auto_changed": []
    });
    *e.state.discovery.write().unwrap() = Some(serde_json::from_value(report).unwrap());
    // Far more than any computer has.
    let huge = 900_000 * GIB;
    e.stand_in.answer(
        TREE,
        ok_json(json!([{ "type": "file", "path": FILE, "size": huge, "lfs": { "oid": "a".repeat(64), "size": huge } }])),
    );
    let listed = files(&e).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["fit"]["badge"], "too_large", "{listed:?}");
    // The estimate refuses nothing: only the size limit does.
    assert!(listed[0]["refused"].as_str().unwrap().contains("200 GB"), "{listed:?}");
}
