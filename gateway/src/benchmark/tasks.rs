//! The built-in task set (#42): written for this project, no outside data,
//! each with a deterministic grader. The set is locked by [`suite_hash`];
//! changing a prompt, an expected answer or a grader needs a new
//! [`SUITE_VERSION`] (a test pins the hash).
//!
//! Expected answers live only here and in the grader. They are never put in
//! a prompt, an error, a log or an API response.

use sha2::{Digest, Sha256};

pub const SUITE_NAME: &str = "builtin-mixed";
pub const SUITE_VERSION: u32 = 1;
/// Bump when `grade.rs` judges a reply differently.
pub const GRADER_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grader {
    /// The whole reply is one JSON value equal to this one (fields and types).
    Json(&'static str),
    /// Exactly one `FINAL:` line, the last line, with exactly this value.
    Final(&'static str),
    /// The whole reply, trimmed, is exactly this text.
    Exact(&'static str),
    /// JSON `{answer, evidence}`: the answer, and a real quote from `source`.
    /// The quote must hold every phrase in `must_quote` (never shown to the
    /// model) and must not be text copied from the question.
    Evidence { answer: &'static str, source: &'static str, question: &'static str, must_quote: &'static [&'static str] },
    /// JSON `{tool, arguments}` naming the right tool with the right arguments.
    Tool { tool: &'static str, args: &'static str },
    /// One Python code block, run in the OS sandbox against `tests`.
    Code { tests: &'static str },
}

#[derive(Debug, Clone)]
pub struct Task {
    pub id: &'static str,
    pub version: u32,
    pub category: &'static str,
    pub prompt: String,
    pub grader: Grader,
}

fn task(id: &'static str, category: &'static str, prompt: String, grader: Grader) -> Task {
    Task { id, version: 1, category, prompt, grader }
}

const JSON_TAIL: &str = "Reply with only that JSON object and no other text.";
const FINAL_TAIL: &str = "End your reply with one line that starts with `FINAL:` followed by just the answer, and write nothing after that line.";
const TOOL_HEAD: &str = "You can ask for one of these tools: read(path), search(query, root), bash(command). Nothing will be run; only say which call you would make, with just the arguments the request needs.";
const TOOL_TAIL: &str = "Reply with only a JSON object with the keys \"tool\" (the tool name) and \"arguments\" (an object), and no other text.";
const CODE_TAIL: &str = "Reply with one fenced Python code block that defines the function and nothing else.";

fn extraction(id: &'static str, keys: &str, text: &str, expected: &'static str) -> Task {
    task(
        id,
        "extraction",
        format!("From the text below, return a JSON object with exactly these keys: {keys}.\n\nText: {text}\n\n{JSON_TAIL}"),
        Grader::Json(expected),
    )
}

fn reasoning(id: &'static str, question: &str, expected: &'static str) -> Task {
    task(id, "reasoning", format!("{question}\n\n{FINAL_TAIL}"), Grader::Final(expected))
}

fn format_task(id: &'static str, instruction: &str, expected: &'static str) -> Task {
    task(id, "format", instruction.to_string(), Grader::Exact(expected))
}

fn evidence(
    id: &'static str,
    source: &'static str,
    question: &'static str,
    answer: &'static str,
    must_quote: &'static [&'static str],
) -> Task {
    task(
        id,
        "evidence",
        format!(
            "Source text:\n{source}\n\nQuestion: {question}\n\nReply with only a JSON object with the keys \"answer\" (a string) and \"evidence\" (an exact quote from the source text, at least a few words long, that supports the answer), and no other text."
        ),
        Grader::Evidence { answer, source, question, must_quote },
    )
}

fn tool(id: &'static str, request: &str, tool: &'static str, args: &'static str) -> Task {
    task(id, "tool_call", format!("{TOOL_HEAD}\n\nRequest: {request}\n\n{TOOL_TAIL}"), Grader::Tool { tool, args })
}

fn code(id: &'static str, request: &str, tests: &'static str) -> Task {
    task(id, "code", format!("{request}\n\n{CODE_TAIL}"), Grader::Code { tests })
}

pub fn tasks() -> Vec<Task> {
    vec![
        extraction(
            "ex-01",
            "invoice_id (string), total (number), currency (string)",
            "Invoice INV-7731 was issued on 2026-03-04 to Northwind Bakery. Subtotal 180.00, tax 14.40, total due 194.40 EUR.",
            r#"{"invoice_id":"INV-7731","total":194.4,"currency":"EUR"}"#,
        ),
        extraction(
            "ex-02",
            "name (string), extension (number)",
            "Reach Priya Raman, our facilities lead, on extension 4418. Do not use 4481, which is the old line.",
            r#"{"name":"Priya Raman","extension":4418}"#,
        ),
        extraction(
            "ex-03",
            "room (string), day (string), attendees (number of people)",
            "The review moved from Tuesday to Thursday. Six engineers and one designer will meet in room B214.",
            r#"{"room":"B214","day":"Thursday","attendees":7}"#,
        ),
        extraction(
            "ex-04",
            "items (array of strings, in the order mentioned), urgent (true or false)",
            "Order: two things, a gasket and a valve. Nothing in this order is urgent.",
            r#"{"items":["gasket","valve"],"urgent":false}"#,
        ),
        extraction(
            "ex-05",
            "service (string), level (string), retries (number)",
            "2026-05-11T08:02:19Z ERROR payment-worker retry=3 code=E42",
            r#"{"service":"payment-worker","level":"ERROR","retries":3}"#,
        ),
        reasoning("rs-01", "A shop sells pens in packs of 12. A school needs 150 pens. How many packs must it buy?", "13"),
        reasoning("rs-02", "A train leaves at 14:50 and arrives at 17:05 the same day. How many minutes is the trip?", "135"),
        reasoning(
            "rs-03",
            "A 240 litre tank is three eighths full. How many litres must be added so that it is three quarters full? Give a bare number.",
            "90",
        ),
        reasoning("rs-04", "All blets are drons. No drons are fims. Can a blet be a fim? Answer yes or no, in lower case.", "no"),
        reasoning("rs-05", "Ana is older than Ben. Cole is younger than Ben. Dee is older than Ana. Who is the youngest? Answer with the name.", "Cole"),
        reasoning("rs-06", "A price of 80 is reduced by 25% and the new price is then raised by 25%. What is the final price? Give a bare number.", "75"),
        format_task(
            "fm-01",
            "Put these three words in alphabetical order and reply with only them, separated by single commas with no spaces: pear, apple, mango.",
            "apple,mango,pear",
        ),
        format_task("fm-02", "Write the whole numbers from 1 to 5 in descending order, one per line, with nothing else in your reply.", "5\n4\n3\n2\n1"),
        format_task("fm-03", "Rewrite the following in upper case and reply with only the result: quiet river stone", "QUIET RIVER STONE"),
        format_task(
            "fm-04",
            "Reply with a two-item Markdown bullet list, each item starting with a hyphen and one space. The first item is the word north, the second is the word south. No other text.",
            "- north\n- south",
        ),
        evidence(
            "ev-01",
            "The library's summer hours start on 1 June. From that date the building closes at 6 pm on weekdays. The reading room stays locked on Sundays all year.",
            "At what time does the building close on weekdays in summer? Answer in the form '6 pm' or '11 am'.",
            "6 pm",
            &["closes at 6 pm"],
        ),
        evidence(
            "ev-02",
            "Model K3 runs on two AA cells. Replace both cells together, because mixing old and new cells shortens runtime. The status light blinks amber when power is low.",
            "What colour does the status light blink when power is low? Answer with one lower-case word.",
            "amber",
            &["blinks amber"],
        ),
        evidence(
            "ev-03",
            "The 2025 audit sampled 340 accounts. It found errors in 17 of them, mostly missing signatures. No fraud was detected.",
            "How many sampled accounts had errors? Answer with digits only.",
            "17",
            &["errors in 17"],
        ),
        evidence(
            "ev-04",
            "Team Harbor ships on the first Wednesday of each month. Hotfixes may go out on any day but need two approvals. Releases are frozen during the last week of December.",
            "How many approvals does a hotfix need? Answer with digits only.",
            "2",
            &["need two approvals"],
        ),
        tool("tc-01", "Show me the contents of docs/setup.md.", "read", r#"{"path":"docs/setup.md"}"#),
        tool("tc-02", "Find every place under the src folder that mentions TODO_AUTH.", "search", r#"{"query":"TODO_AUTH","root":"src"}"#),
        tool("tc-03", "Run the project's tests with the command cargo test.", "bash", r#"{"command":"cargo test"}"#),
        code(
            "cd-01",
            "Write a Python function dedupe(nums) that returns a new list with duplicate values removed, keeping the first occurrence of each in its original order.",
            "assert dedupe([]) == []\nassert dedupe([3, 1, 3, 2, 1]) == [3, 1, 2]\nassert dedupe([5, 5, 5]) == [5]\n_a = [2, 2]\nassert dedupe(_a) == [2] and _a == [2, 2]",
        ),
        code(
            "cd-02",
            "Write a Python function count_vowels(s) that returns how many of the letters a, e, i, o, u (either case) are in the string s.",
            "assert count_vowels('') == 0\nassert count_vowels('rhythm') == 0\nassert count_vowels('AeIoU') == 5\nassert count_vowels('Harness') == 2",
        ),
        code(
            "cd-03",
            "Write a Python function runs(s) that groups equal neighbouring characters of s and returns a list of (character, count) tuples in order.",
            "assert runs('') == []\nassert runs('aaab') == [('a', 3), ('b', 1)]\nassert runs('abab') == [('a', 1), ('b', 1), ('a', 1), ('b', 1)]",
        ),
    ]
}

/// SHA-256 over the suite version, grader version and every task's id,
/// version, category, prompt and expected answer. Length-prefixed, so no two
/// field lists share a byte string.
pub fn suite_hash() -> String {
    hash_tasks(SUITE_VERSION, GRADER_VERSION, &tasks())
}

pub(crate) fn hash_tasks(suite_version: u32, grader_version: u32, tasks: &[Task]) -> String {
    let mut h = Sha256::new();
    let mut put = |s: &str| {
        h.update((s.len() as u64).to_be_bytes());
        h.update(s.as_bytes());
    };
    put(&suite_version.to_string());
    put(&grader_version.to_string());
    for t in tasks {
        put(t.id);
        put(&t.version.to_string());
        put(t.category);
        put(&t.prompt);
        match t.grader {
            Grader::Json(v) => ["json", v].iter().for_each(|s| put(s)),
            Grader::Final(v) => ["final", v].iter().for_each(|s| put(s)),
            Grader::Exact(v) => ["exact", v].iter().for_each(|s| put(s)),
            Grader::Evidence { answer, source, question, must_quote } => ["evidence", answer, source, question]
                .iter()
                .chain(must_quote)
                .for_each(|s| put(s)),
            Grader::Tool { tool, args } => ["tool", tool, args].iter().for_each(|s| put(s)),
            Grader::Code { tests } => ["code", tests].iter().for_each(|s| put(s)),
        }
    }
    h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
}
