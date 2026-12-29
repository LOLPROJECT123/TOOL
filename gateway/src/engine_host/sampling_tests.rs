//! Sampling defaults of the server TOOL starts. Nothing is run here.

use super::program::{self, Help, StartRequest};
use super::settings::Saved;

/// The flags any start needs, without a sampling flag.
const BASE: &str = "\
--host HOST
--port PORT
-m, --model FNAME
-np, --parallel N
--ui, --webui, --no-ui, --no-webui
--api-key KEY (env: LLAMA_API_KEY)
";
const SAMPLING: &str = "\
--top-k N
--top-p N
--min-p N
--repeat-penalty N
";

fn listed() -> Help {
    Help::of(&format!("{BASE}{SAMPLING}"))
}

fn chosen() -> StartRequest {
    StartRequest { top_k: Some(0), top_p: Some(0.9), min_p: Some(0.05), repeat_penalty: Some(1.1), ..Default::default() }
}

fn args(help: &Help, r: &StartRequest) -> Result<Vec<String>, String> {
    program::arguments(help, r, "/m.gguf", "m", 8000).map(|a| a.args)
}

#[test]
fn nothing_set_passes_no_sampling_flag() {
    let with = args(&listed(), &StartRequest::default()).unwrap();
    assert_eq!(with, args(&Help::of(BASE), &StartRequest::default()).unwrap());
}

#[test]
fn what_is_set_is_passed_as_set() {
    let joined = args(&listed(), &chosen()).unwrap().join(" ");
    assert!(joined.contains("--top-k 0 --top-p 0.9 --min-p 0.05 --repeat-penalty 1.1"), "{joined}");
    assert!(!joined.contains("--temp"), "{joined}");
}

#[test]
fn a_chosen_value_the_help_does_not_list_means_no_start() {
    for (flag, line) in [("--top-k", "--top-k N\n"), ("--top-p", "--top-p N\n"), ("--min-p", "--min-p N\n"), ("--repeat-penalty", "--repeat-penalty N\n")] {
        let help = Help::of(&format!("{BASE}{}", SAMPLING.replace(line, "")));
        let why = args(&help, &chosen()).unwrap_err();
        assert!(why.contains(flag), "{why}");
    }
}

#[test]
fn only_listed_options_are_reported() {
    assert_eq!(listed().sampling(), ["top_k", "top_p", "min_p", "repeat_penalty"]);
    // A flag that a description only mentions is not listed.
    let help = Help::of(&format!("{BASE}--min-p N\n                    used like --top-p\n"));
    assert_eq!(help.sampling(), ["min_p"]);
}

#[test]
fn a_value_out_of_range_is_refused_with_the_range() {
    let cases: [(StartRequest, &str); 8] = [
        (StartRequest { top_k: Some(-1), ..Default::default() }, "Top-k must be between 0 and 1000."),
        (StartRequest { top_k: Some(1001), ..Default::default() }, "Top-k must be between 0 and 1000."),
        (StartRequest { top_p: Some(-0.1), ..Default::default() }, "Top-p must be between 0 and 1."),
        (StartRequest { top_p: Some(1.1), ..Default::default() }, "Top-p must be between 0 and 1."),
        (StartRequest { min_p: Some(-0.1), ..Default::default() }, "Min-p must be between 0 and 1."),
        (StartRequest { min_p: Some(1.1), ..Default::default() }, "Min-p must be between 0 and 1."),
        (StartRequest { repeat_penalty: Some(0.4), ..Default::default() }, "Repeat penalty must be between 0.5 and 2."),
        (StartRequest { repeat_penalty: Some(2.1), ..Default::default() }, "Repeat penalty must be between 0.5 and 2."),
    ];
    for (request, why) in cases {
        assert_eq!(program::check_ranges(&request), Err(why.to_string()), "{request:?}");
        // A save is held to the same ranges.
        let saved = Saved {
            top_k: request.top_k,
            top_p: request.top_p,
            min_p: request.min_p,
            repeat_penalty: request.repeat_penalty,
            ..Default::default()
        };
        assert_eq!(saved.check(), Err(why.to_string()), "{request:?}");
    }
    for edge in [
        StartRequest { top_k: Some(1000), top_p: Some(1.0), min_p: Some(1.0), repeat_penalty: Some(2.0), ..Default::default() },
        StartRequest { top_k: Some(0), top_p: Some(0.0), min_p: Some(0.0), repeat_penalty: Some(0.5), ..Default::default() },
    ] {
        assert_eq!(program::check_ranges(&edge), Ok(()), "{edge:?}");
    }
}

#[test]
fn saved_values_fill_only_what_a_start_leaves_open() {
    let saved = Saved { top_k: Some(20), min_p: Some(0.1), ..Default::default() };
    let mut request = StartRequest { top_k: Some(5), ..Default::default() };
    saved.apply_to(&mut request);
    assert_eq!((request.top_k, request.min_p, request.top_p), (Some(5), Some(0.1), None));
}

#[test]
fn settings_without_them_read_and_are_written_as_before() {
    let old: Saved = serde_json::from_str(r#"{"context":4096}"#).unwrap();
    assert_eq!(old, Saved { context: Some(4096), ..Default::default() });
    let written = serde_json::to_value(StartRequest::default()).unwrap();
    for name in ["top_k", "top_p", "min_p", "repeat_penalty"] {
        assert!(written.get(name).is_none(), "{written}");
    }
    assert_eq!(serde_json::to_value(chosen()).unwrap()["top_p"], 0.9);
}

#[test]
fn a_temperature_cannot_be_saved() {
    assert!(serde_json::from_str::<Saved>(r#"{"temperature":0.2}"#).is_err());
}
