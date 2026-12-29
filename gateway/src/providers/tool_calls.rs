//! Tool calls (#118): the types, the checks on a request, the providers that
//! take tools, and the egress walk over what is not message text. Nothing here
//! runs a tool or sends anything.
//!
//! Message text, tool results included, stays in `GenerationRequest::messages`,
//! where it is checked today. Only what cannot be a message travels beside the
//! request, in a [`ToolContext`]. Errors name a position, never a name or value.

use super::{is_local_engine, CompletionOutcome, GenerationRequest};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const MAX_TOOLS: usize = 128;
pub const MAX_DEFINITION_BYTES: usize = 64 * 1024;
pub const MAX_ALL_DEFINITIONS_BYTES: usize = 512 * 1024;
/// The most calls of one reply that are passed on.
pub const MAX_REPLY_CALLS: usize = 64;

#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // Built by `/v1`, which follows.
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// A JSON Schema object.
    pub parameters: Value,
}

#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // Built by `/v1`, which follows.
pub enum ToolChoice {
    Auto,
    None,
    Required,
    Named(String),
}

/// One call the model asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// The text as written.
    pub arguments: String,
    pub state: CallState,
}

/// Only a `Good` call may be acted on, and a caller still asks its own
/// approvals.
///
/// Some calls that are not `Good` cannot be sent back either: `check` refuses
/// a name that providers don't take, and for a local engine arguments that are
/// not a JSON object. A caller then leaves out the call and its result, and
/// tells the model in an ordinary message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallState {
    Good,
    NotJson,
    NotAnObject,
    /// An object with a key given twice: readers differ on which one counts.
    RepeatedKey,
    UnknownName,
    NotAskedFor,
}

/// What goes with one message of `GenerationRequest::messages`, by its index.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // Built by `/v1`, which follows.
pub enum Extra {
    /// On an `assistant` message: the calls it made.
    Calls(Vec<ToolCall>),
    /// On a `tool` message: which call its content answers.
    ResultFor { call_id: String },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolContext {
    pub tools: Vec<ToolDef>,
    /// `None`: not said, which is the provider's default.
    pub choice: Option<ToolChoice>,
    pub extras: BTreeMap<usize, Extra>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    Stop,
    ToolCalls,
    Length,
}

#[derive(Debug, Clone)]
#[allow(dead_code)] // Read by `/v1`, which follows.
pub struct ToolOutcome {
    pub outcome: CompletionOutcome,
    pub calls: Vec<ToolCall>,
    pub finish: Finish,
}

/// Every provider name the gateway sends to: its name in a sentence, and
/// whether tools are passed on to it.
pub const PROVIDERS: &[(&str, &str, bool)] = &[
    ("claude", "Claude", false),
    ("gemini", "Gemini", false),
    ("openai", "OpenAI", true),
    ("openrouter", "OpenRouter", true),
    ("opencode", "OpenCode", false),
    // DeepSeek thinks by default and then wants `reasoning_content` back in
    // every later request with tools, else it answers 400. TOOL does not carry
    // that field yet; it goes on the list when reasoning is carried along.
    ("deepseek", "DeepSeek", false),
    ("minimax", "MiniMax", false),
    ("qwen", "Qwen", false),
    ("bedrock", "Amazon Bedrock", false),
    ("azure_foundry", "Azure AI Foundry", false),
    ("databricks", "Databricks", false),
    ("openai_compat", "a custom server", false),
    ("ollama", "Ollama", true),
    ("llamacpp", "llama.cpp", true),
    ("lmstudio", "LM Studio", true),
    ("vllm", "vLLM", true),
    ("basalt", "Basalt", false),
    ("magnitude", "Magnitude", false),
    ("local_builtin", "the built-in reply", false),
];

/// Whether tools can be passed to `provider`, or the sentence that says why
/// not. A name that is not listed is not repeated.
pub fn support(provider: &str) -> Result<(), String> {
    let known = PROVIDERS.iter().find(|(name, ..)| *name == provider);
    if let Some((_, _, true)) = known {
        return Ok(());
    }
    let title = known.map_or("this provider", |(_, title, _)| title);
    Err(format!(
        "TOOL cannot pass tools to {title} yet. Use OpenAI, OpenRouter, Ollama, llama.cpp, LM Studio or vLLM, or send the request without tools."
    ))
}

/// Whether the choice will be followed. A local engine may ignore anything
/// but `auto`, which would look as if it had been honoured.
pub fn choice_support(provider: &str, choice: Option<&ToolChoice>) -> Result<(), String> {
    if is_local_engine(provider) && !matches!(choice, None | Some(ToolChoice::Auto)) {
        return Err(
            "This engine may not follow `tool_choice`. Leave it out, or use `auto`.".into(),
        );
    }
    Ok(())
}

/// 1 to 64 letters, digits, `_` or `-`, starting with a letter or `_`.
fn valid_name(name: &str) -> bool {
    let first = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    first
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

const NAME_RULE: &str = "is not 1 to 64 letters, digits, '_' or '-', starting with a letter or '_'";

impl ToolContext {
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty() && self.choice.is_none() && self.extras.is_empty()
    }

    /// Everything that is refused before a request with tools goes anywhere.
    pub fn check(&self, req: &GenerationRequest) -> Result<(), String> {
        if self.is_empty() {
            return match req.messages.iter().position(|m| m.role == "tool") {
                Some(i) => Err(format!(
                    "Message {} is a tool result that names no call.",
                    i + 1
                )),
                None => Ok(()),
            };
        }
        support(&req.provider)?;
        choice_support(&req.provider, self.choice.as_ref())?;
        self.check_definitions()?;
        self.check_messages(req)
    }

    fn check_definitions(&self) -> Result<(), String> {
        if self.tools.is_empty() {
            return Err("A tool choice, call or result was given without any tool.".into());
        }
        if self.tools.len() > MAX_TOOLS {
            return Err(format!("More than {MAX_TOOLS} tools were given."));
        }
        let mut names = HashSet::new();
        let mut total = 0;
        for (i, tool) in self.tools.iter().enumerate() {
            let at = i + 1;
            if !valid_name(&tool.name) {
                return Err(format!("The name of tool {at} {NAME_RULE}."));
            }
            if !names.insert(tool.name.as_str()) {
                return Err(format!("Tool {at} has the same name as an earlier tool."));
            }
            if !tool.parameters.is_object() {
                return Err(format!(
                    "The parameters of tool {at} are not a JSON object."
                ));
            }
            let size = json!([tool.name, tool.description, tool.parameters])
                .to_string()
                .len();
            if size > MAX_DEFINITION_BYTES {
                return Err(format!(
                    "Tool {at} is larger than {} KiB.",
                    MAX_DEFINITION_BYTES / 1024
                ));
            }
            total += size;
        }
        if total > MAX_ALL_DEFINITIONS_BYTES {
            return Err(format!(
                "The tools together are larger than {} KiB.",
                MAX_ALL_DEFINITIONS_BYTES / 1024
            ));
        }
        if let Some(ToolChoice::Named(name)) = &self.choice {
            if !names.contains(name.as_str()) {
                return Err("The tool choice names a tool that was not given.".into());
            }
        }
        Ok(())
    }

    fn check_messages(&self, req: &GenerationRequest) -> Result<(), String> {
        if self
            .extras
            .keys()
            .next_back()
            .is_some_and(|last| *last >= req.messages.len())
        {
            return Err("Tool data points past the last message.".into());
        }
        // Each call made so far, and whether it has been answered.
        let mut made: HashMap<&str, bool> = HashMap::new();
        // The calls of the last such message that still wait for a result.
        let mut waiting = 0usize;
        for (i, message) in req.messages.iter().enumerate() {
            let at = i + 1;
            if waiting > 0 && message.role != "tool" {
                return Err(format!(
                    "Message {at} comes before every call above it has a result. Put the results directly after the message that made the calls."
                ));
            }
            match (self.extras.get(&i), message.role.as_str()) {
                (Some(Extra::Calls(calls)), "assistant") => {
                    if calls.is_empty() {
                        return Err(format!("Message {at} has an empty list of calls."));
                    }
                    for (j, call) in calls.iter().enumerate() {
                        let n = j + 1;
                        if !valid_name(&call.name) {
                            return Err(format!(
                                "The name in call {n} of message {at} {NAME_RULE}."
                            ));
                        }
                        if call.id.is_empty() {
                            return Err(format!("Call {n} of message {at} has no id."));
                        }
                        if made.insert(&call.id, false).is_some() {
                            return Err(format!(
                                "Call {n} of message {at} has the id of an earlier call."
                            ));
                        }
                        let object = || {
                            serde_json::from_str::<Value>(&call.arguments)
                                .is_ok_and(|v| v.is_object())
                        };
                        if is_local_engine(&req.provider) && !object() {
                            return Err(format!(
                                "The arguments of call {n} of message {at} are not a JSON object, which this engine needs. Leave out the call and its result."
                            ));
                        }
                    }
                    waiting = calls.len();
                }
                (Some(Extra::Calls(_)), _) => {
                    return Err(format!(
                        "Message {at} carries calls but is not from the assistant."
                    ))
                }
                (Some(Extra::ResultFor { call_id }), "tool") => {
                    match made.get_mut(call_id.as_str()) {
                        None => {
                            return Err(format!(
                                "Message {at} answers a call that no earlier message made."
                            ))
                        }
                        Some(true) => {
                            return Err(format!(
                                "Message {at} answers a call that is already answered."
                            ))
                        }
                        // Unanswered ones are all of the last message that made calls.
                        Some(answered) => {
                            *answered = true;
                            waiting -= 1;
                        }
                    }
                }
                (Some(Extra::ResultFor { .. }), _) => {
                    return Err(format!(
                        "Message {at} carries a result but is not a tool message."
                    ))
                }
                (None, "tool") => {
                    return Err(format!("Message {at} is a tool result that names no call."))
                }
                (None, _) => {}
            }
        }
        if waiting > 0 {
            return Err("A call has no result. Put the results directly after the message that made the calls.".into());
        }
        Ok(())
    }

    /// The context as it may be sent: the egress gate over every string that
    /// is not message text.
    pub fn redacted(&self) -> Result<ToolContext, String> {
        self.redacted_with(&crate::sandbox::secret_values())
    }

    /// `redacted` with the known hidden values already read. A canary refuses.
    /// A description is cleaned like message text. A schema, name or id that
    /// holds a hidden value refuses, and arguments that hold one are replaced
    /// whole.
    pub fn redacted_with(&self, known: &[String]) -> Result<ToolContext, String> {
        let mut out = self.clone();
        for (i, tool) in out.tools.iter_mut().enumerate() {
            let at = format!("tool {}", i + 1);
            unchanged(&tool.name, known, &at)?;
            tool.description = clean(&tool.description, known, &at)?;
            // A schema is not rewritten: a changed one asks for something else.
            if holds_hidden(&tool.parameters.to_string(), known, &at)? {
                return Err(format!(
                    "Tool {} holds a hidden value in its parameters, so nothing was sent.",
                    i + 1
                ));
            }
        }
        if let Some(ToolChoice::Named(name)) = &out.choice {
            unchanged(name, known, "the tool choice")?;
        }
        for (i, extra) in &mut out.extras {
            match extra {
                Extra::Calls(calls) => {
                    for (j, call) in calls.iter_mut().enumerate() {
                        let at = format!("call {} of message {}", j + 1, i + 1);
                        unchanged(&call.id, known, &at)?;
                        unchanged(&call.name, known, &at)?;
                        call.arguments = clean_arguments(&call.arguments, known, &at)?;
                    }
                }
                Extra::ResultFor { call_id } => {
                    unchanged(call_id, known, &format!("message {}", i + 1))?
                }
            }
        }
        Ok(out)
    }
}

fn clean(text: &str, known: &[String], at: &str) -> Result<String, String> {
    if crate::egress::contains_canary(text) {
        return Err(format!(
            "Blocked by egress gateway: workspace canary secret detected in {at}."
        ));
    }
    Ok(crate::sandbox::redact_known(text, known))
}

fn unchanged(text: &str, known: &[String], at: &str) -> Result<(), String> {
    if clean(text, known, at)? != text {
        return Err(format!(
            "A name or id in {at} holds a hidden value, so nothing was sent."
        ));
    }
    Ok(())
}

/// A part of a JSON text, or of a text that only looks like one.
pub(super) enum Piece {
    Open,
    Close,
    /// A string followed by `:`, without its escapes.
    Key(String),
    /// Any other string, without its escapes.
    Text(String),
    /// A number as written.
    Number(String),
}

/// The parts in the order they stand. Nothing has to parse: a cut off string
/// counts as far as it goes, and there is no depth limit.
pub(super) fn pieces(json: &str) -> Vec<Piece> {
    let b = json.as_bytes();
    let in_number = |c: &u8| c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.' | b'e' | b'E');
    let (mut found, mut i) = (Vec::new(), 0);
    while i < b.len() {
        match b[i] {
            b'"' => {
                let mut end = i + 1;
                while end < b.len() && b[end] != b'"' {
                    end += if b[end] == b'\\' { 2 } else { 1 };
                }
                let end = end.min(b.len());
                let text = unescape(&json[i + 1..end]);
                let is_key = b
                    .get(end + 1..)
                    .unwrap_or_default()
                    .iter()
                    .find(|c| !c.is_ascii_whitespace())
                    == Some(&b':');
                found.push(if is_key {
                    Piece::Key(text)
                } else {
                    Piece::Text(text)
                });
                i = end + 1;
                continue;
            }
            b'{' => found.push(Piece::Open),
            b'}' => found.push(Piece::Close),
            b'-' | b'0'..=b'9' => {
                let length = b[i..].iter().take_while(|c| in_number(c)).count();
                found.push(Piece::Number(json[i..i + length].to_string()));
                i += length;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    found
}

/// The inside of a JSON string without its escapes. One that is wrong or cut
/// off stays as written.
fn unescape(inside: &str) -> String {
    let hex = |from: &str| from.get(..4).and_then(|h| u32::from_str_radix(h, 16).ok());
    let mut out = String::with_capacity(inside.len());
    let mut rest = inside;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let Some(mark) = rest.chars().next() else {
            out.push('\\');
            break;
        };
        rest = &rest[mark.len_utf8()..];
        match mark {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            '"' | '\\' | '/' => out.push(mark),
            'u' => {
                let Some(mut code) = hex(rest) else {
                    out.push_str("\\u");
                    continue;
                };
                rest = &rest[4..];
                let low = rest
                    .strip_prefix("\\u")
                    .and_then(hex)
                    .filter(|low| (0xdc00..0xe000).contains(low));
                if let (0xd800..=0xdbff, Some(low)) = (code, low) {
                    code = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                    rest = &rest[6..];
                }
                out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
            }
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out.push_str(rest);
    out
}

/// Whether a JSON text, whole or not, holds a hidden value; a canary refuses.
/// It is looked at as written, string by string and number by number without
/// escapes, and with those put together, for a value spread over several.
fn holds_hidden(json: &str, known: &[String], at: &str) -> Result<bool, String> {
    let (mut all, mut values) = (Vec::new(), Vec::new());
    for piece in pieces(json) {
        match piece {
            Piece::Key(text) => all.push(text),
            Piece::Text(text) | Piece::Number(text) => {
                all.push(text.clone());
                values.push(text);
            }
            Piece::Open | Piece::Close => {}
        }
    }
    let mut hidden = false;
    // Each string and number gets every form, as message text does. Every view
    // is looked at, so that a canary in a later one still refuses.
    for view in &all {
        hidden |= &clean(view, known, at)? != view;
    }
    let mut across = vec![
        values.concat(),
        values.join(" "),
        all.concat(),
        all.join(" "),
    ];
    if serde_json::from_str::<serde::de::IgnoredAny>(json).is_ok() {
        // All of it is in a string or a number, seen above. The marks between
        // them would make a secret of the words around them.
        across.push(json.to_string());
    } else {
        // A stray quote turns inside and outside round, so the whole text is
        // looked at too, as written and without its escapes.
        for view in [json.to_string(), unescape(json)] {
            hidden |= clean(&view, known, at)? != view;
        }
    }
    for view in &across {
        clean(view, known, at)?;
        hidden |= holds_across(view, known);
    }
    Ok(hidden || bearer_across(&values) || bearer_across(&all))
}

/// What counts in strings put together: a known value and a private key block.
/// Words that only stand next to each other would read as every other form, as
/// an address followed by an e-mail address reads as one with a password.
fn holds_across(view: &str, known: &[String]) -> bool {
    known.iter().any(|value| view.contains(value.as_str()))
        || crate::egress::hidden_ranges_with(view, &[])
            .iter()
            .any(|&(start, end)| view[start..end].contains("-----BEGIN "))
}

/// "Bearer" at the end of one string and a random value in the next. An
/// address there is not one.
fn bearer_across(strings: &[String]) -> bool {
    strings.windows(2).any(|pair| {
        let last = pair[0].split_whitespace().next_back();
        last.is_some_and(|word| word.trim_end_matches(':').eq_ignore_ascii_case("bearer"))
            && pair[1].split_whitespace().next().is_some_and(|word| {
                !word.contains("://") && crate::egress::secret_forms::holds_a_random_run(word)
            })
    })
}

/// What stands for arguments that may not be sent.
pub const HIDDEN_ARGUMENTS: &str =
    r#"{"hidden":"TOOL hid these arguments: they held a value that must not be sent."}"#;

/// Exactly as written, or nothing of them: a partly cleaned text could still
/// give a value away.
fn clean_arguments(arguments: &str, known: &[String], at: &str) -> Result<String, String> {
    let hidden = holds_hidden(arguments, known, at)?;
    Ok(if hidden { HIDDEN_ARGUMENTS } else { arguments }.to_string())
}

#[cfg(test)]
#[path = "tool_calls_tests.rs"]
mod tests;
