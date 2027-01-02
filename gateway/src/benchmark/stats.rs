//! Summaries of stored trials. Nothing here invents a number: a value that
//! cannot be computed from the trials is `null`.

use super::store::Trial;
use super::tasks::Task;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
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

fn arm_summary(arm: &str, trials: &[&Trial], paid: bool) -> Value {
    let passed = count(trials, "passed");
    let graded = passed + count(trials, "failed");
    // Failed, errored and stopped trials cost tokens and money too.
    let sum = |of: fn(&Trial) -> i64| trials.iter().fold(0i64, |n, t| n.saturating_add(of(t)));
    let tokens = sum(|t| t.input_tokens.saturating_add(t.output_tokens));
    let cost: f64 = trials.iter().map(|t| t.cost_usd).sum();
    let cached = sum(|t| t.cached_tokens);
    let cache_base = sum(|t| t.cache_input_tokens);
    json!({
        "arm": arm,
        "trials": trials.len(),
        "solved": passed,
        "graded": graded,
        "not_graded": count(trials, "not_graded"),
        "errors": count(trials, "error"),
        "declined": count(trials, "declined"),
        "stopped": count(trials, "stopped"),
        "malformed": trials.iter().filter(|t| t.malformed).count(),
        "solve_rate": ratio(passed as f64, graded as f64),
        "total_tokens": tokens,
        "input_tokens": sum(|t| t.input_tokens),
        "output_tokens": sum(|t| t.output_tokens),
        "tokens_per_task": ratio(tokens as f64, trials.len() as f64),
        "usage_not_reported": trials.iter().filter(|t| !t.usage_reported).count(),
        "median_ms": median(trials.iter().map(|t| t.ms).collect()),
        "total_cost_usd": cost,
        // null when nothing was solved: there is no such cost.
        "cost_per_solved_usd": ratio(cost, passed as f64),
        "cache_hit_rate": ratio(cached as f64, cache_base as f64),
        // True when the token figures above hold an upper bound; the cost
        // figures too, where the calls cost money.
        "upper_bound": trials.iter().any(|t| !t.usage_reported),
        "cost_upper_bound": paid && trials.iter().any(|t| !t.usage_reported),
    })
}

/// The figures of each arm alone, as in the results of one run, without the
/// comparison and the per-task detail.
pub fn arm_summaries(trials: &[Trial], paid: bool) -> [Value; 2] {
    ARMS.map(|arm| arm_summary(arm, &trials.iter().filter(|t| t.arm == arm).collect::<Vec<_>>(), paid))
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

/// Share of graded trials passed, per task. With `errors_fail`, a trial that
/// ended in an error counts as not passed.
fn rate(trials: &[&Trial], errors_fail: bool) -> Option<f64> {
    let passed = count(trials, "passed");
    let errors = if errors_fail { count(trials, "error") + count(trials, "declined") } else { 0 };
    ratio(passed as f64, (passed + count(trials, "failed") + errors) as f64)
}

/// Two-sided exact sign test: the chance of a split at least this uneven if a
/// task were as likely to favour either arm. Ties are left out by the caller.
pub fn sign_test(one: usize, other: usize) -> f64 {
    let n = one + other;
    let (mut term, mut tail) = (0.5f64.powi(n as i32), 0.0);
    for k in 0..=one.min(other) {
        tail += term;
        term = term * (n - k) as f64 / (k + 1) as f64;
    }
    (2.0 * tail).min(1.0)
}

struct Paired {
    n: usize,
    mean: f64,
    low: f64,
    high: f64,
    p: f64,
    /// "a" or "b" when a side may be named, else "unclear" or "too_few".
    verdict: &'static str,
}

fn paired(by_task: &ByTask, errors_fail: bool) -> Paired {
    let diffs: Vec<f64> = by_task
        .values()
        .filter_map(|[a, b]| Some(rate(b, errors_fail)? - rate(a, errors_fail)?))
        .collect();
    let n = diffs.len();
    let mean = diffs.iter().sum::<f64>() / n.max(1) as f64;
    let (low, high) = bootstrap(&diffs, BOOTSTRAP_SEED);
    let up = diffs.iter().filter(|d| **d > 0.0).count();
    let down = diffs.iter().filter(|d| **d < 0.0).count();
    let p = sign_test(up, down);
    let verdict = if n < MIN_COMPARED_TASKS {
        "too_few"
    } else if p < 0.05 && low > 0.0 && up > down {
        "b"
    } else if p < 0.05 && high < 0.0 && down > up {
        "a"
    } else {
        "unclear"
    };
    Paired { n, mean, low, high, p, verdict }
}

type ByTask<'a> = BTreeMap<&'a str, [Vec<&'a Trial>; 2]>;

fn comparison(by_task: &ByTask, trials_per_arm: u32, a: &[&Trial], b: &[&Trial]) -> Value {
    let errors = [count(a, "error"), count(b, "error")];
    let not_graded = [count(a, "not_graded"), count(b, "not_graded")];
    let declined = [count(a, "declined"), count(b, "declined")];
    let main = paired(by_task, false);
    let n = main.n;
    // A task counts as passed in an arm when most graded trials passed.
    let rates: Vec<(f64, f64)> =
        by_task.values().filter_map(|[a, b]| Some((rate(a, false)?, rate(b, false)?))).collect();
    let pass_to_fail = rates.iter().filter(|(a, b)| *a > 0.5 && *b <= 0.5).count();
    let fail_to_pass = rates.iter().filter(|(a, b)| *a <= 0.5 && *b > 0.5).count();
    let total_errors = errors[0] + errors[1];
    let mut errored = if total_errors > 0 {
        format!(" {total_errors} trials ended in an error and are not part of this comparison.")
    } else {
        String::new()
    };
    let total_declined = declined[0] + declined[1];
    if total_declined > 0 {
        errored.push_str(&format!(
            " {total_declined} trials were declined by the provider and are not part of this comparison."
        ));
    }
    let mut out = json!({
        "tasks": n, "pass_to_fail": pass_to_fail, "fail_to_pass": fail_to_pass,
        "errors": errors, "not_graded": not_graded, "declined": declined,
    });
    if main.verdict == "too_few" {
        out["verdict"] = json!("too_few");
        out["sentence"] = json!(format!(
            "Too few tasks were graded in both to compare ({n}; at least {MIN_COMPARED_TASKS} are needed).{errored}"
        ));
        return out;
    }
    let pts = |x: f64| format!("{:+.0}", x * 100.0);
    let size = format!("{n} tasks, up to {trials_per_arm} trials each");
    let mut verdict = main.verdict;
    let mut sentence = match verdict {
        "unclear" => format!("No clear difference between A and B ({size})."),
        side => {
            let name = if side == "b" { "B solved more than A" } else { "A solved more than B" };
            format!(
                "{name}: B minus A is {} points (95% interval {} to {}; {size}).",
                pts(main.mean),
                pts(main.low),
                pts(main.high)
            )
        }
    };
    sentence.push_str(&errored);
    // Trials left out of one arm more than the other can make the difference.
    let uneven = errors[0] != errors[1] || not_graded[0] != not_graded[1] || declined[0] != declined[1];
    if uneven && verdict != "unclear" && paired(by_task, true).verdict != verdict {
        verdict = "unclear";
        sentence = format!(
            "No clear difference between A and B ({size}): the result changes when trials that ended in an error or were declined are counted as failures (A {}, B {}).",
            errors[0] + declined[0], errors[1] + declined[1]
        );
    }
    for (key, value) in [
        ("trials_per_arm", json!(trials_per_arm)),
        ("difference", json!(main.mean)),
        ("low", json!(main.low)),
        ("high", json!(main.high)),
        ("sign_test_p", json!(main.p)),
        ("verdict", json!(verdict)),
        ("sentence", json!(sentence)),
    ] {
        out[key] = value;
    }
    out
}

/// What a run's stored row says about it.
pub struct RunInfo<'a> {
    pub changed: &'a str,
    pub trials_per_arm: u32,
    /// False for a stopped, cancelled or interrupted run: it gets no verdict.
    pub complete: bool,
    /// The calls cost money.
    pub paid: bool,
    /// Stored trials that could not be read.
    pub unreadable: usize,
}

/// The results of a run that has ended.
pub fn results(tasks: &[Task], trials: &[Trial], info: &RunInfo) -> Value {
    let of = |arm: &str| trials.iter().filter(|t| t.arm == arm).collect::<Vec<_>>();
    let (a, b) = (of(ARMS[0]), of(ARMS[1]));
    let mut by_task: ByTask = BTreeMap::new();
    for t in trials {
        by_task.entry(t.task_id.as_str()).or_default()[usize::from(t.arm == ARMS[1])].push(t);
    }
    // Skill text overhead: what the provider counted with the skill on, minus
    // off. No provider reports other fixed overhead, so that stays unknown.
    let overhead = (info.changed == "skill").then(|| skill_overhead(&a, &b)).flatten();
    let no_verdict = |why: String| json!({ "tasks": 0, "verdict": "none", "sentence": why });
    let compare = if info.unreadable > 0 {
        no_verdict(format!("No verdict: {} trials could not be read.", info.unreadable))
    } else if !info.complete {
        no_verdict("Partial results: the run did not finish, so there is no verdict. These numbers cover only what ran.".into())
    } else {
        comparison(&by_task, info.trials_per_arm, &a, &b)
    };
    // Built from what was stored. The prompt is added only when today's task
    // with that id still asks the same thing.
    let per_task: Vec<Value> = by_task
        .iter()
        .map(|(id, [a, b])| {
            let first = a.iter().chain(b).next();
            let asked = first.map(|t| t.prompt_sha256.as_str()).unwrap_or_default();
            let prompt = tasks.iter().find(|task| task.id == *id).map(|task| task.prompt.as_str()).filter(|p| {
                Sha256::digest(p.as_bytes()).iter().map(|byte| format!("{:02x}", byte)).collect::<String>() == asked
            });
            json!({
                "task_id": id, "category": first.map(|t| t.category.as_str()), "prompt": prompt,
                "a": task_cell(a), "b": task_cell(b),
            })
        })
        .collect();
    let cost_note = a.iter().chain(&b).any(|t| !t.usage_reported).then(|| {
        let what = if info.paid { "token and cost" } else { "token" };
        format!(
            "Some {what} figures are upper bounds because usage was not reported. A difference between A and B in them may come only from those bounds."
        )
    });
    json!({
        "arms": [arm_summary(ARMS[0], &a, info.paid), arm_summary(ARMS[1], &b, info.paid)],
        "cost_note": cost_note,
        "unreadable": info.unreadable,
        "partial": !info.complete,
        "comparison": compare,
        "skill_overhead_tokens": overhead,
        "per_task": per_task,
    })
}
