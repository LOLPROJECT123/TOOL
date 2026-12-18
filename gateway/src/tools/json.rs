//! Strict JSON parsing for tool calls (#63 + amendment).
//!
//! * Duplicate object keys are an error at every nesting level (serde_json's
//!   `Value` silently keeps the last one, which would let two different
//!   readers of the same bytes disagree about what was approved).
//! * Malformed argument text may be repaired only by lossless, unambiguous
//!   rewrites that drop syntax but never data: a UTF-8 BOM, one surrounding
//!   markdown code fence, trailing commas before `}`/`]`, and one level of
//!   double encoding (a JSON string that holds the object). Every repair is
//!   reported by name. Anything else (single quotes, missing brackets,
//!   truncated text, comments, bare words) is a structured error: guessing
//!   could turn a cut-off `write` into a partial file.

use super::canonical::InvalidArgs;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;

const DUP_MARK: &str = "\u{1}dup:";
const DUP_END: char = '\u{2}';

/// A `serde_json::Value` that refuses duplicate keys.
pub struct StrictValue(pub Value);

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(StrictVisitor).map(StrictValue)
    }
}

struct StrictVisitor;

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::from(v))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::from(v))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(serde_json::Number::from_f64(v).map(Value::Number).unwrap_or(Value::Null))
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_string()))
    }
    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(StrictValue(v)) = seq.next_element()? {
            out.push(v);
        }
        Ok(Value::Array(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(k) = map.next_key::<String>()? {
            if out.contains_key(&k) {
                return Err(de::Error::custom(format!("{DUP_MARK}{k}{DUP_END}")));
            }
            let StrictValue(v) = map.next_value()?;
            out.insert(k, v);
        }
        Ok(Value::Object(out))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum StrictError {
    DuplicateKey(String),
    Syntax { line: usize, column: usize },
}

impl StrictError {
    /// Value-free structured error for this parse failure.
    pub fn to_invalid(&self, what: &str) -> InvalidArgs {
        match self {
            StrictError::DuplicateKey(k) => InvalidArgs::new(
                "duplicate_key",
                format!("The {} has the same key twice. Send each key once. Nothing was run.", what),
            )
            .field(k),
            StrictError::Syntax { line, column } => InvalidArgs::new(
                "malformed_json",
                format!(
                    "The {} is not valid JSON (line {}, column {}) and could not be repaired without guessing. Nothing was run.",
                    what, line, column
                ),
            )
            .expected("valid JSON"),
        }
    }
}

/// Parse with duplicate-key rejection. Error text never includes input.
pub fn parse_strict(raw: &str) -> Result<Value, StrictError> {
    let mut de = serde_json::Deserializer::from_str(raw);
    let res = StrictValue::deserialize(&mut de).and_then(|v| de.end().map(|_| v));
    match res {
        Ok(StrictValue(v)) => Ok(v),
        Err(e) => {
            let msg = e.to_string();
            if let Some(start) = msg.find(DUP_MARK) {
                let rest = &msg[start + DUP_MARK.len()..];
                let key = rest.split(DUP_END).next().unwrap_or("").to_string();
                return Err(StrictError::DuplicateKey(key));
            }
            Err(StrictError::Syntax { line: e.line(), column: e.column() })
        }
    }
}

/// Parsed tool arguments plus the names of any repairs that were needed.
#[derive(Debug, PartialEq)]
pub struct ParsedArgs {
    pub value: Value,
    pub repairs: Vec<&'static str>,
}

fn strip_code_fence(s: &str) -> Option<&str> {
    let t = s.trim();
    let body = t.strip_prefix("```")?.strip_suffix("```")?;
    // Optional language tag on the opening line.
    let body = match body.split_once('\n') {
        Some((tag, rest)) if tag.trim().is_empty() || tag.trim() == "json" => rest,
        _ => return None,
    };
    // More than one fence would make the boundaries ambiguous.
    if body.contains("```") {
        return None;
    }
    Some(body)
}

/// Remove commas whose next non-whitespace character closes an object or
/// array. Tracks strings so commas inside them are never touched.
fn strip_trailing_commas(s: &str) -> Option<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let (mut in_str, mut esc, mut changed) = (false, false, false);
    for (i, &c) in chars.iter().enumerate() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        if c == '"' {
            in_str = true;
        } else if c == ',' {
            let next = chars[i + 1..].iter().find(|c| !c.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                changed = true;
                continue;
            }
        }
        out.push(c);
    }
    changed.then_some(out)
}

/// Parse argument text. Strict first; then only the lossless repairs listed
/// in the module docs. Duplicate keys are never repaired.
pub fn parse_args_text(raw: &str) -> Result<ParsedArgs, InvalidArgs> {
    let mut repairs = Vec::new();
    let mut text: std::borrow::Cow<str> = raw.into();

    let first = parse_strict(&text);
    let mut value = match first {
        Ok(v) => v,
        Err(StrictError::DuplicateKey(k)) => return Err(StrictError::DuplicateKey(k).to_invalid("tool arguments")),
        Err(first_err) => {
            if let Some(t) = text.strip_prefix('\u{feff}') {
                text = t.to_string().into();
                repairs.push("removed_bom");
            }
            if let Some(inner) = strip_code_fence(&text) {
                text = inner.to_string().into();
                repairs.push("removed_code_fence");
            }
            if let Some(t) = strip_trailing_commas(&text) {
                text = t.into();
                repairs.push("removed_trailing_comma");
            }
            if repairs.is_empty() {
                return Err(first_err.to_invalid("tool arguments"));
            }
            parse_strict(&text).map_err(|e| e.to_invalid("tool arguments"))?
        }
    };
    if let Value::String(inner) = &value {
        match parse_strict(inner) {
            Ok(v @ Value::Object(_)) => {
                value = v;
                repairs.push("decoded_double_encoded_json");
            }
            Err(StrictError::DuplicateKey(k)) => return Err(StrictError::DuplicateKey(k).to_invalid("tool arguments")),
            _ => {}
        }
    }
    Ok(ParsedArgs { value, repairs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn duplicate_keys_rejected_at_any_depth() {
        assert_eq!(parse_strict(r#"{"a":1,"a":2}"#), Err(StrictError::DuplicateKey("a".into())));
        assert_eq!(parse_strict(r#"{"x":{"b":[{"c":1,"c":1}]}}"#), Err(StrictError::DuplicateKey("c".into())));
        // serde_json's own Value would silently keep the last one.
        let lax: Value = serde_json::from_str(r#"{"a":1,"a":2}"#).unwrap();
        assert_eq!(lax, json!({"a": 2}));
        assert_eq!(parse_strict(r#"{"a":1,"b":[1,2]}"#).unwrap(), json!({"a":1,"b":[1,2]}));
        let e = parse_args_text(r#"{"path":"a","path":"b"}"#).unwrap_err();
        assert_eq!((e.code, e.field.as_deref()), ("duplicate_key", Some("path")));
        let e = parse_args_text(r#""{\"path\":\"a\",\"path\":\"b\"}""#).unwrap_err();
        assert_eq!(e.code, "duplicate_key");
    }

    #[test]
    fn lossless_repairs_are_applied_and_reported() {
        let r = parse_args_text("{\"path\": \"a,]\", \"n\": [1,2,],}").unwrap();
        assert_eq!(r.value, json!({"path": "a,]", "n": [1, 2]}));
        assert_eq!(r.repairs, vec!["removed_trailing_comma"]);
        let r = parse_args_text("```json\n{\"path\":\"a\"}\n```").unwrap();
        assert_eq!(r.value, json!({"path": "a"}));
        assert_eq!(r.repairs, vec!["removed_code_fence"]);
        let r = parse_args_text("\u{feff}{\"path\":\"a\"}").unwrap();
        assert_eq!(r.repairs, vec!["removed_bom"]);
        let r = parse_args_text(r#""{\"path\":\"a\"}""#).unwrap();
        assert_eq!(r.value, json!({"path": "a"}));
        assert_eq!(r.repairs, vec!["decoded_double_encoded_json"]);
        let r = parse_args_text(r#"{"path":"a"}"#).unwrap();
        assert!(r.repairs.is_empty());
    }

    #[test]
    fn guesses_are_refused_without_echoing_input() {
        for bad in [
            "{'path': 'SECRETX'}",
            "{\"content\": \"SECRETX",
            "{\"content\": \"SECRETX\"",
            "{path: \"SECRETX\"}",
            "{\"a\": \"SECRETX\"} // c",
            "{\"a\": True}",
            "```\n{\"a\":1}\n```\n```\n{\"a\":2}\n```",
            "{\"a\": \"SECRETX\"} {\"b\": 1}",
            "",
        ] {
            let e = parse_args_text(bad).unwrap_err();
            assert_eq!(e.code, "malformed_json", "{bad}");
            assert!(!serde_json::to_string(&e).unwrap().contains("SECRETX"));
        }
    }
}
