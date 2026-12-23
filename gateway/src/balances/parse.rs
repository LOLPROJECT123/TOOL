//! Strict reading of the three answers. Amounts stay decimal text and are
//! subtracted as whole numbers of 10^-24, never as floating point. What cannot
//! be read is "unknown" with a reason, never 0.

use super::Amount;
use serde_json::Value;

/// Decimal places kept, and the most digits before the point.
const SCALE: i64 = 24;
const WHOLE_DIGITS: i64 = 13;
/// Longest amount text looked at.
const MAX_TEXT: usize = 40;
/// Most currencies in one answer.
const MAX_CURRENCIES: usize = 8;

/// Marks a JSON number that was turned into text so no digit is lost.
const NUMBER: char = '\u{1}';

pub const BAD_FORMAT: &str = "The answer was not in the expected format.";

/// `text` as JSON with every number kept as its exact text.
pub fn read_json(text: &str) -> Option<Value> {
    serde_json::from_str::<serde::de::IgnoredAny>(text).ok()?;
    let mut out = String::with_capacity(text.len() + 64);
    let (mut in_string, mut escaped) = (false, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '-' || c.is_ascii_digit() {
            out.push_str("\"\\u0001");
            out.push(c);
            while let Some(n) = chars.next_if(|n| n.is_ascii_digit() || matches!(n, '.' | 'e' | 'E' | '+' | '-')) {
                out.push(n);
            }
            out.push('"');
        } else {
            in_string = c == '"';
            out.push(c);
        }
    }
    serde_json::from_str(&out).ok()
}

/// The text of a JSON number.
fn number(v: &Value) -> Option<&str> {
    v.as_str()?.strip_prefix(NUMBER)
}

/// The text of a JSON string.
fn string(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.starts_with(NUMBER))
}

/// Decimal text as a whole number of 10^-24. `None` if it is not a number or
/// is too large or too fine to hold exactly.
pub fn scaled(text: &str) -> Option<i128> {
    if text.len() > MAX_TEXT {
        return None;
    }
    let (negative, rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (mantissa, exponent) = match rest.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i64>().ok().filter(|e| e.abs() <= 40)?),
        None => (rest, 0),
    };
    let (whole, fraction) = match mantissa.split_once('.') {
        Some((w, f)) if !f.is_empty() => (w, f),
        Some(_) => return None,
        None => (mantissa, ""),
    };
    if whole.is_empty() || !whole.chars().chain(fraction.chars()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut digits = format!("{whole}{fraction}").trim_start_matches('0').to_string();
    if digits.is_empty() {
        return Some(0);
    }
    let shift = SCALE + exponent - fraction.len() as i64;
    if shift >= 0 {
        if digits.len() as i64 + shift > WHOLE_DIGITS + SCALE {
            return None;
        }
        digits.push_str(&"0".repeat(shift as usize));
    } else {
        // Only zeros may fall off.
        let keep = digits.len().checked_sub(shift.unsigned_abs() as usize)?;
        if digits[keep..].chars().any(|c| c != '0') {
            return None;
        }
        digits.truncate(keep);
        if digits.len() as i64 > WHOLE_DIGITS + SCALE {
            return None;
        }
    }
    let n: i128 = digits.parse().ok()?;
    Some(if negative { -n } else { n })
}

/// The plain decimal text of a scaled number.
pub fn plain(n: i128) -> String {
    let unit = 10u128.pow(SCALE as u32);
    let (whole, fraction) = (n.unsigned_abs() / unit, n.unsigned_abs() % unit);
    let sign = if n < 0 { "-" } else { "" };
    let fraction = format!("{fraction:024}");
    match fraction.trim_end_matches('0') {
        "" => format!("{sign}{whole}"),
        f => format!("{sign}{whole}.{f}"),
    }
}

fn known(label: &str, value: String, unit: &str) -> Amount {
    Amount { label: label.into(), kind: "exact".into(), value: Some(value), unit: unit.into(), source: None, measured_at: None, reason: None }
}

pub fn unknown(label: &str, unit: &str, reason: &str) -> Amount {
    Amount { label: label.into(), kind: "unknown".into(), value: None, unit: unit.into(), source: None, measured_at: None, reason: Some(reason.into()) }
}

/// An amount that may not be negative, shown with the provider's own digits.
fn amount(label: &str, unit: &str, text: Option<&str>) -> Amount {
    let Some(text) = text else { return unknown(label, unit, "The provider did not give this number.") };
    match scaled(text) {
        None => unknown(label, unit, "The provider's number could not be read exactly."),
        Some(n) if n < 0 => unknown(label, unit, "The provider gave a negative number."),
        Some(n) => {
            // Zero has no sign.
            let text = if n == 0 { text.trim_start_matches('-') } else { text };
            let shown = if text.contains(['e', 'E']) { plain(n) } else { text.to_string() };
            known(label, shown, unit)
        }
    }
}

/// `given - used`, which may be below zero.
fn left(label: &str, given: Option<&str>, used: Option<&str>) -> Amount {
    let part = |t: Option<&str>| t.and_then(scaled).filter(|n| *n >= 0);
    match (part(given), part(used)) {
        (Some(g), Some(u)) => known(label, plain(g - u), "USD"),
        _ => unknown(label, "USD", "The provider's totals were missing or could not be read."),
    }
}

pub struct Parsed {
    pub amounts: Vec<Amount>,
    pub note: Option<String>,
}

/// `GET /user/balance`: one decimal string per currency.
pub fn deepseek(v: &Value) -> Option<Parsed> {
    let list = v.get("balance_infos")?.as_array()?;
    if list.is_empty() || list.len() > MAX_CURRENCIES {
        return None;
    }
    let mut amounts: Vec<Amount> = Vec::new();
    for item in list {
        let currency = item.get("currency").and_then(string)?;
        let is_code = currency.len() == 3 && currency.chars().all(|c| c.is_ascii_uppercase());
        if !is_code || amounts.iter().any(|a| a.unit == currency) {
            return None;
        }
        amounts.push(amount("balance", currency, item.get("total_balance").and_then(string)));
    }
    let note = (v.get("is_available").and_then(Value::as_bool) == Some(false))
        .then(|| "DeepSeek says the balance is not enough for requests.".to_string());
    Some(Parsed { amounts, note })
}

/// `GET /api/v1/credits`: bought and used, in US dollars.
pub fn openrouter_credits(v: &Value) -> Option<Vec<Amount>> {
    let data = v.get("data")?.as_object()?;
    let n = |k: &str| data.get(k).and_then(number);
    let mut out = vec![left("account credits left", n("total_credits"), n("total_usage"))];
    if data.contains_key("grant_credits") || data.contains_key("grant_usage") {
        out.push(left("granted credits left (may be limited to some models)", n("grant_credits"), n("grant_usage")));
    }
    Some(out)
}

/// `GET /api/v1/key`: what is left of this key's own limit, if it has one.
pub fn openrouter_key(v: &Value) -> Option<Option<Amount>> {
    let data = v.get("data")?.as_object()?;
    match data.get("limit") {
        Some(Value::Null) => Some(None),
        Some(_) => Some(Some(amount("left on this key's limit", "USD", data.get("limit_remaining").and_then(number)))),
        None => None,
    }
}

/// `GET /api/balance`: included and bought credits. Older plans give the share
/// left of a session and a week.
pub fn ollama(v: &Value) -> Option<Parsed> {
    let included = v.get("included")?.as_object()?;
    let purchased = v.get("purchased")?.as_object()?;
    let mut amounts = Vec::new();
    if included.contains_key("session") || included.contains_key("weekly") {
        for (key, label) in [("session", "left in this session"), ("weekly", "left this week")] {
            let text = included.get(key).and_then(|w| w.get("remaining_percent")).and_then(number);
            let mut a = amount(label, "percent", text);
            if text.and_then(scaled).is_some_and(|n| n > scaled("100").unwrap_or(0)) {
                a = unknown(label, "percent", "The provider gave more than 100 percent.");
            }
            amounts.push(a);
        }
    } else {
        amounts.push(amount("included credits left", "USD", included.get("balance_usd").and_then(number)));
    }
    amounts.push(amount("purchased credits left", "USD", purchased.get("balance_usd").and_then(number)));
    Some(Parsed { amounts, note: None })
}
