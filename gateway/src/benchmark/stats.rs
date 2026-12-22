//! Summaries of stored trials. Nothing here invents a number: a value that
//! cannot be computed from the trials is `null`.

use super::store::Trial;
use super::tasks::Task;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const BOOTSTRAP_SEED: u64 = 42;
pub const BOOTSTRAP_ROUNDS: usize = 10_000;
/// Fewest tasks graded in both arms before the two are compared.
pub const MIN_COMPARED_TASKS: usize = 10;
pub const ARMS: [&str; 2] = ["A", "B"];

/// SplitMix64: a small fixed generator, so an interval can be reproduced.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// Paired bootstrap 95 % interval of the mean of `diffs` (one per task),
/// resampling tasks with replacement.
pub fn bootstrap(diffs: &[f64], seed: u64) -> (f64, f64) {
    if diffs.is_empty() {
        return (0.0, 0.0);
    }
    let mut rng = Rng(seed);
    let n = diffs.len() as u64;
    let mut means: Vec<f64> = (0..BOOTSTRAP_ROUNDS)
        .map(|_| (0..diffs.len()).map(|_| diffs[(rng.next() % n) as usize]).sum::<f64>() / diffs.len() as f64)
        .collect();
    means.sort_by(f64::total_cmp);
    let at = |q: f64| means[((means.len() - 1) as f64 * q).round() as usize];
    (at(0.025), at(0.975))
}

fn ratio(top: f64, bottom: f64) -> Option<f64> {
    (bottom > 0.0).then(|| top / bottom)
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let mid = v.len() / 2;
    Some(if v.len() % 2 == 1 { v[mid] } else { (v[mid - 1] + v[mid]) / 2.0 })
}

fn count(trials: &[&Trial], outcome: &str) -> usize {
    trials.iter().filter(|t| t.outcome == outcome).count()
}

fn arm_summary(arm: &str, trials: &[&Trial]) -> Value {
    let passed = count(trials, "passed");
    let graded = passed + count(trials, "failed");
    // Failed, errored and stopped trials cost tokens and money too.
    let tokens: i64 = trials.iter().map(|t| t.input_tokens + t.output_tokens).sum();
    let cost: f64 = trials.iter().map(|t| t.cost_usd).sum();
    let cached: i64 = trials.iter().map(|t| t.cached_tokens).sum();
    let cache_base: i64 = trials.iter().map(|t| t.cache_input_tokens).sum();
    json!({
        "arm": arm,
        "trials": trials.len(),
        "solved": passed,
        "graded": graded,
        "not_graded": count(trials, "not_graded"),
        "errors": count(trials, "error"),
        "stopped": count(trials, "stopped"),
        "malformed": trials.iter().filter(|t| t.malformed).count(),
        "solve_rate": ratio(passed as f64, graded as f64),
        "total_tokens": tokens,
        "input_tokens": trials.iter().map(|t| t.input_tokens).sum::<i64>(),
        "output_tokens": trials.iter().map(|t| t.output_tokens).sum::<i64>(),
        "tokens_per_task": ratio(tokens as f64, trials.len() as f64),
        "usage_not_reported": trials.iter().filter(|t| !t.usage_reported).count(),
        "median_ms": median(trials.iter().map(|t| t.ms).collect()),
        "total_cost_usd": cost,
        // null when nothing was solved: there is no such cost.
        "cost_per_solved_usd": ratio(cost, passed as f64),
        "cache_hit_rate": ratio(cached as f64, cache_base as f64),
        // True when any token or cost figure above holds an upper bound.
        "upper_bound": trials.iter().any(|t| !t.usage_reported),
    })
}

/// Difference in reported prompt tokens of the first call between the two
/// arms, over the (task, trial) pairs where both were reported. Only the
/// skill text differs between those two prompts.
fn skill_overhead(a: &[&Trial], b: &[&Trial]) -> Option<f64> {
    let diffs: Vec<i64> = a
        .iter()
        .filter_map(|x| {
            let y = b.iter().find(|y| y.task_id == x.task_id && y.trial == x.trial)?;
            Some(y.first_input_tokens? - x.first_input_tokens?)
        })
        .collect();
    ratio(diffs.iter().sum::<i64>().abs() as f64, diffs.len() as f64)
}

fn task_cell(trials: &[&Trial]) -> Value {
    let mut sorted: Vec<&Trial> = trials.to_vec();
    sorted.sort_by_key(|t| t.trial);
    let passed = count(&sorted, "passed");
    let differs = sorted.first().and_then(|first| {
        sorted.iter().find(|t| t.outcome != first.outcome).map(|other| {
            json!({ "first_trial": first.trial, "first_excerpt": first.excerpt,
                    "other_trial": other.trial, "other_excerpt": other.excerpt })
        })
    });
    json!({
        "solved": passed,
        "graded": passed + count(&sorted, "failed"),
        "changed_between_trials": differs.is_some(),
        "first_difference": differs,
        "trials": sorted.iter().map(|t| json!({
            "trial": t.trial, "outcome": t.outcome, "reason": t.reason, "excerpt": t.excerpt,
            "reply_sha256": t.reply_sha256, "calls": t.calls, "input_tokens": t.input_tokens,
            "output_tokens": t.output_tokens, "cached_tokens": t.cached_tokens,
            "cache_write_tokens": t.cache_write_tokens, "usage_reported": t.usage_reported,
            "cache_reported": t.cache_reported, "cost_usd": t.cost_usd, "cost_source": t.cost_source, "ms": t.ms,
        })).collect::<Vec<_>>(),
    })
}

/// Share of graded trials passed, per task.
fn rate(trials: &[&Trial]) -> Option<f64> {
    let passed = count(trials, "passed");
    ratio(passed as f64, (passed + count(trials, "failed")) as f64)
}

fn comparison(by_task: &BTreeMap<&str, [Vec<&Trial>; 2]>, trials_per_arm: u32, errors: usize) -> Value {
    let pairs: Vec<(f64, f64)> = by_task.values().filter_map(|[a, b]| Some((rate(a)?, rate(b)?))).collect();
    let n = pairs.len();
    // A task counts as passed in an arm when most graded trials passed.
    let pass_to_fail = pairs.iter().filter(|(a, b)| *a > 0.5 && *b <= 0.5).count();
    let fail_to_pass = pairs.iter().filter(|(a, b)| *a <= 0.5 && *b > 0.5).count();
    let errored = if errors > 0 {
        format!(" {errors} trials ended in an error and are not part of this comparison.")
    } else {
        String::new()
    };
    if n < MIN_COMPARED_TASKS {
        return json!({
            "tasks": n, "verdict": "too_few", "pass_to_fail": pass_to_fail, "fail_to_pass": fail_to_pass,
            "sentence": format!("Too few tasks were graded in both to compare ({n}; at least {MIN_COMPARED_TASKS} are needed).{errored}"),
        });
    }
    let diffs: Vec<f64> = pairs.iter().map(|(a, b)| b - a).collect();
    let mean = diffs.iter().sum::<f64>() / n as f64;
    let (low, high) = bootstrap(&diffs, BOOTSTRAP_SEED);
    let pts = |x: f64| format!("{:+.0}", x * 100.0);
    let size = format!("{n} tasks, up to {trials_per_arm} trials each");
    let (verdict, mut sentence) = if low <= 0.0 && high >= 0.0 {
        ("unclear", format!("No clear difference between A and B ({size})."))
    } else {
        let (verdict, name) = if low > 0.0 { ("b", "B solved more than A") } else { ("a", "A solved more than B") };
        (
            verdict,
            format!(
                "{name}: B minus A is {} points (95% interval {} to {}; {size}).",
                pts(mean),
                pts(low),
                pts(high)
            ),
        )
    };
    sentence.push_str(&errored);
    json!({
        "tasks": n, "trials_per_arm": trials_per_arm, "difference": mean, "low": low, "high": high,
        "pass_to_fail": pass_to_fail, "fail_to_pass": fail_to_pass, "verdict": verdict, "sentence": sentence,
    })
}

/// The results of a run that has ended. `complete` is false for a stopped,
/// cancelled or interrupted run, which gets no verdict.
pub fn results(tasks: &[Task], trials: &[Trial], changed: &str, trials_per_arm: u32, complete: bool) -> Value {
    let of = |arm: &str| trials.iter().filter(|t| t.arm == arm).collect::<Vec<_>>();
    let (a, b) = (of(ARMS[0]), of(ARMS[1]));
    let mut by_task: BTreeMap<&str, [Vec<&Trial>; 2]> = BTreeMap::new();
    for t in trials {
        by_task.entry(t.task_id.as_str()).or_default()[usize::from(t.arm == ARMS[1])].push(t);
    }
    // Skill text overhead: what the provider counted with the skill on, minus
    // off. No provider reports other fixed overhead, so that stays unknown.
    let overhead = (changed == "skill").then(|| skill_overhead(&a, &b)).flatten();
    let compare = if complete {
        comparison(&by_task, trials_per_arm, count(&a, "error") + count(&b, "error"))
    } else {
        json!({ "tasks": 0, "verdict": "none", "sentence": "No verdict: the run did not finish. These numbers cover only what ran." })
    };
    let per_task: Vec<Value> = tasks
        .iter()
        .filter_map(|task| {
            let [a, b] = by_task.get(task.id)?;
            Some(json!({
                "task_id": task.id, "category": task.category, "prompt": task.prompt,
                "a": task_cell(a), "b": task_cell(b),
            }))
        })
        .collect();
    let cost_note = a.iter().chain(&b).any(|t| !t.usage_reported).then_some(
        "Some token and cost figures are upper bounds because usage was not reported. A difference between A and B in tokens or cost may come only from those reservations.",
    );
    json!({
        "arms": [arm_summary(ARMS[0], &a), arm_summary(ARMS[1], &b)],
        "cost_note": cost_note,
        "comparison": compare,
        "skill_overhead_tokens": overhead,
        "per_task": per_task,
    })
}
