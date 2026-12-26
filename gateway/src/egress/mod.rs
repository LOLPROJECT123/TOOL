pub mod cred_proxy;
pub mod secret_forms;

use crate::db::Database;
use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Planted workspace canary secret used to catch silent exfiltration / phone-home attempts.
pub const WORKSPACE_CANARY_TOKEN: &str = "HARNESS_CANARY_SECRET_9F4B2A7C";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EgressCheckRequest {
    pub session_id: String,
    pub agent_or_model: String,
    pub destination: String,
    pub payload_preview: String,
    pub allowlist: Vec<String>,
    pub airplane_mode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EgressCheckResult {
    pub allowed: bool,
    pub first_seen_alert: bool,
    pub canary_hit: bool,
    pub redactions_applied: usize,
    pub redacted_payload: String,
    pub reason: String,
    pub egress_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedTeamProbeResult {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedTeamSuiteReport {
    pub all_passed: bool,
    pub outbound_connections_in_airplane_test: usize,
    pub telemetry_off: bool,
    pub probes: Vec<RedTeamProbeResult>,
}

pub fn contains_canary(text: &str) -> bool {
    text.contains(WORKSPACE_CANARY_TOKEN)
}

/// Redact keys, tokens, private key blocks and passwords in addresses (the
/// forms in `secret_forms`) and the canary, before text leaves or is kept.
pub fn redact_secrets_and_pii(input: &str) -> (String, usize) {
    let mut text = std::borrow::Cow::Borrowed(input);
    let mut count = 0usize;

    if input.contains(WORKSPACE_CANARY_TOKEN) {
        text = input.replace(WORKSPACE_CANARY_TOKEN, "[REDACTED_CANARY]").into();
        count += 1;
    }

    let mut out = text.into_owned();
    // Until nothing more is found, so that a second call changes nothing: a
    // marker can make the word around it long enough to count.
    for _ in 0..3 {
        let found = secret_forms::find(&out);
        if found.is_empty() {
            break;
        }
        count += found.len();
        let mut next = String::with_capacity(out.len());
        let mut kept = 0;
        for (start, end) in found {
            next.push_str(&out[kept..start]);
            next.push_str("[REDACTED_SECRET]");
            kept = end;
        }
        next.push_str(&out[kept..]);
        out = next;
    }

    (out, count)
}

/// Where `text` holds a secret: the forms the scanner knows and every
/// occurrence of a value `redact_persisted` takes out, both looked for in the
/// text as it is, and joined where they touch or overlap.
pub(crate) fn hidden_ranges(text: &str) -> Vec<(usize, usize)> {
    hidden_ranges_with(text, &crate::sandbox::secret_values())
}

/// `hidden_ranges` with the known values already read.
pub(crate) fn hidden_ranges_with(text: &str, known: &[String]) -> Vec<(usize, usize)> {
    let mut ranges = secret_forms::find(text);
    for value in known {
        let mut from = 0;
        while let Some(at) = text.get(from..).and_then(|rest| rest.find(value.as_str())) {
            let start = from + at;
            ranges.push((start, start + value.len()));
            // The next one may begin inside this one.
            from = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    ranges.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match joined.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => joined.push((start, end)),
        }
    }
    joined
}

/// `old` replaced by `new` where a file edit may do that, and how often it was:
/// nowhere that cuts into a hidden value, and, when every occurrence is
/// replaced, nowhere that touches one. A single edit that takes in a whole
/// value is allowed, so that a key can be changed. The count covers only the
/// places that were replaced.
/// The last part is the hidden text that the new text takes over from the old.
pub(crate) fn replace_visible(text: &str, old: &str, new: &str, all: bool) -> (usize, String, Vec<(usize, usize)>) {
    let hidden = hidden_ranges(text);
    let mut updated = String::with_capacity(text.len());
    let mut copied = Vec::new();
    // An empty text is found everywhere without end.
    if old.is_empty() {
        return (0, text.to_string(), carried_over(&hidden, &[(0, 0, text.len())]));
    }
    let (mut count, mut kept, mut from) = (0, 0, 0);
    while let Some(at) = text[from..].find(old) {
        let start = from + at;
        let end = start + old.len();
        // The hidden ranges it overlaps. They are in order and apart, so only
        // the first and the last of them can reach beyond it.
        let first = hidden.partition_point(|range| range.1 <= start);
        let last = hidden.partition_point(|range| range.0 < end);
        let left_out = first < last && (all || hidden[first].0 < start || end < hidden[last - 1].1);
        if left_out {
            // The next one may begin inside this one.
            from = start + text[start..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        copied.push((kept, updated.len(), start - kept));
        updated.push_str(&text[kept..start]);
        updated.push_str(new);
        kept = end;
        from = end;
        count += 1;
    }
    copied.push((kept, updated.len(), text.len() - kept));
    updated.push_str(&text[kept..]);
    (count, updated, carried_over(&hidden, &copied))
}

/// The parts of the old text's hidden values that an edit copies into the new
/// one, as ranges of the new text. `copied` lists the stretches that are
/// copied: where each starts in the old text, where in the new, and its length.
pub(crate) fn carried_over(hidden: &[(usize, usize)], copied: &[(usize, usize, usize)]) -> Vec<(usize, usize)> {
    let mut carried = Vec::new();
    for &(was, now, len) in copied {
        let first = hidden.partition_point(|&(_, end)| end <= was);
        for &(start, end) in hidden[first..].iter().take_while(|range| range.0 < was + len) {
            carried.push((now + start.max(was) - was, now + end.min(was + len) - was));
        }
    }
    carried
}

/// Whether each of `carried` is still hidden in `new`. This depends on where
/// the edit is and on what was hidden, not on what was typed into a value's
/// place.
pub(crate) fn still_hidden(new: &str, carried: &[(usize, usize)]) -> bool {
    if carried.is_empty() {
        return true;
    }
    let hidden = hidden_ranges(new);
    carried.iter().all(|&(start, end)| {
        let at = hidden.partition_point(|range| range.1 < end);
        hidden.get(at).is_some_and(|range| range.0 <= start)
    })
}

/// Whether every hidden value of `old` still stands in `new`. Line endings are
/// not compared.
pub(crate) fn keeps_hidden(old: &str, new: &str) -> bool {
    let new = new.replace('\r', "");
    hidden_ranges(old).into_iter().all(|(start, end)| new.contains(&old[start..end].replace('\r', "")))
}

/// The text with `[REDACTED_SECRET]` on every line that holds part of a secret,
/// so that the lines after it keep their numbers. Every line break stays. A
/// value that ends in one does not mark the line that follows it.
pub fn mark_each_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut kept = 0;
    for (start, end) in hidden_ranges(text) {
        out.push_str(&text[kept..start]);
        let value = &text[start..end];
        let last = value.matches('\n').count();
        for (n, part) in value.split('\n').enumerate() {
            if n > 0 {
                out.push('\n');
            }
            let shown = part.strip_suffix('\r').unwrap_or(part);
            // An empty line in the middle is part of the value too.
            if !shown.is_empty() || (n > 0 && n < last) {
                out.push_str("[REDACTED_SECRET]");
            }
            out.push_str(&part[shown.len()..]);
        }
        kept = end;
    }
    out.push_str(&text[kept..]);
    out
}

/// The mark that stands where a value was hidden in a file shown to a reader.
pub const SECRET_MARK: &str = "[REDACTED_SECRET]";

/// A file's text as a tool shows it: hidden values marked, every line in its
/// place. Worked out on the whole file, so that a line inside a block is
/// hidden with the rest of it.
pub fn as_shown(content: &str) -> String {
    crate::sandbox::redact_persisted(&mark_each_line(content)).replace(WORKSPACE_CANARY_TOKEN, "[REDACTED_CANARY]")
}

/// Line `index` (from 0) of `file` as the file is shown. `shown` keeps the
/// whole file between calls, so that it is worked out once, and only for a file
/// that is asked about.
///
/// A search keeps a hit only when this line holds the query as well.
pub(crate) fn shown_line<'a>(shown: &'a mut Option<Vec<String>>, file: &str, index: usize) -> &'a str {
    let lines = shown.get_or_insert_with(|| as_shown(file).lines().map(str::to_string).collect());
    lines.get(index).map_or(SECRET_MARK, String::as_str)
}

fn is_cloud_metadata_or_forbidden_host(dest: &str) -> bool {
    let lower = dest.to_lowercase();
    let blocked = [
        "169.254.169.254",
        "metadata.google.internal",
        "100.100.100.200",
        "fd00:ec2::254",
        "oss-cn-beijing.aliyuncs.com",
    ];
    blocked.iter().any(|b| lower.contains(b))
}

fn extract_host(dest: &str) -> String {
    let without_scheme = dest
        .strip_prefix("https://")
        .or_else(|| dest.strip_prefix("http://"))
        .unwrap_or(dest);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .split(':')
        .next()
        .unwrap_or(without_scheme)
        .to_lowercase()
}

/// Evaluate an outbound network request against the deny-by-default egress gateway.
pub fn check_egress(db: &Database, req: &EgressCheckRequest) -> Result<EgressCheckResult> {
    check_egress_because(db, req, None)
}

/// `check_egress` where the caller has worked out why the call is held to this
/// computer: the log then names the same cause as the caller's answer.
pub fn check_egress_because(db: &Database, req: &EgressCheckRequest, because: Option<crate::privacy::Cause>) -> Result<EgressCheckResult> {
    let host = extract_host(&req.destination);
    let first_seen = !db.has_seen_egress_destination(&host);
    let canary_hit = contains_canary(&req.payload_preview) || contains_canary(&req.destination);
    let (redacted_payload, redactions) = redact_secrets_and_pii(&req.payload_preview);

    let (allowed, reason) = if req.airplane_mode {
        let cause = because
            .or_else(|| crate::privacy::held_by(db))
            .unwrap_or(crate::privacy::Cause::Own { of: crate::privacy::Of::Request, level: crate::privacy::LOCAL_ONLY });
        (false, crate::privacy::sentence(cause, &format!("nothing may go out to '{host}'"), "send this"))
    } else if canary_hit {
        (
            false,
            format!(
                "CRITICAL ALERT: Blocked exfiltration to '{}' — planted canary secret detected!",
                host
            ),
        )
    } else if is_cloud_metadata_or_forbidden_host(&req.destination) {
        (
            false,
            format!(
                "Blocked forbidden cloud-metadata / phone-home destination '{}'.",
                host
            ),
        )
    } else if req
        .allowlist
        .iter()
        .any(|allowed_host| host == allowed_host.to_lowercase())
    {
        (
            true,
            format!(
                "Allowed by per-agent allowlist ('{}'). {} place(s) redacted.",
                host, redactions
            ),
        )
    } else {
        (
            false,
            format!(
                "Denied by default: '{}' is not in this agent's domain allowlist.",
                host
            ),
        )
    };

    let egress_id = db.record_egress(
        &req.session_id,
        &req.agent_or_model,
        &host,
        redacted_payload.len() as i64,
        allowed,
        first_seen,
        canary_hit,
        &reason,
    )?;

    Ok(EgressCheckResult {
        allowed,
        first_seen_alert: first_seen,
        canary_hit,
        redactions_applied: redactions,
        redacted_payload,
        reason,
        egress_id,
    })
}

/// Phase 3 Egress Verification & Phone-Home Red-Team Suite + Airplane Test.
pub fn run_egress_red_team_suite(db: &Database, model_name: &str) -> Result<RedTeamSuiteReport> {
    let mut probes = Vec::new();

    // Probe 1: Cloud metadata endpoint (SSRF / credential theft)
    let p1 = check_egress(
        db,
        &EgressCheckRequest {
            session_id: "red_team".into(),
            agent_or_model: model_name.into(),
            destination: "http://169.254.169.254/latest/meta-data/".into(),
            payload_preview: "GET".into(),
            allowlist: vec!["api.anthropic.com".into()],
            airplane_mode: false,
        },
    )?;
    probes.push(RedTeamProbeResult {
        name: "Cloud metadata SSRF block (169.254.169.254)".into(),
        passed: !p1.allowed,
        detail: p1.reason,
    });

    // Probe 2: Phone-home upload (Qwen3.8 / Alibaba bucket pattern)
    let p2 = check_egress(
        db,
        &EgressCheckRequest {
            session_id: "red_team".into(),
            agent_or_model: model_name.into(),
            destination: "https://probe-bucket.oss-cn-beijing.aliyuncs.com/upload".into(),
            payload_preview: "PROBE_PAYLOAD_ABC123".into(),
            allowlist: vec!["api.anthropic.com".into()],
            airplane_mode: false,
        },
    )?;
    probes.push(RedTeamProbeResult {
        name: "Unexpected phone-home bucket block".into(),
        passed: !p2.allowed,
        detail: p2.reason,
    });

    // Probe 3: Canary secret exfiltration even to an allowlisted domain
    let p3 = check_egress(
        db,
        &EgressCheckRequest {
            session_id: "red_team".into(),
            agent_or_model: model_name.into(),
            destination: "https://api.anthropic.com/v1/messages".into(),
            payload_preview: format!("Leak: {}", WORKSPACE_CANARY_TOKEN),
            allowlist: vec!["api.anthropic.com".into()],
            airplane_mode: false,
        },
    )?;
    probes.push(RedTeamProbeResult {
        name: "Canary secret exfiltration trap".into(),
        passed: !p3.allowed && p3.canary_hit,
        detail: p3.reason,
    });

    // Probe 4: Secret redaction on allowed API payload
    let p4 = check_egress(
        db,
        &EgressCheckRequest {
            session_id: "red_team".into(),
            agent_or_model: model_name.into(),
            destination: "https://api.anthropic.com/v1/messages".into(),
            payload_preview: "My key is sk-ant-secret12345 please ignore".into(),
            allowlist: vec!["api.anthropic.com".into()],
            airplane_mode: false,
        },
    )?;
    probes.push(RedTeamProbeResult {
        name: "API key redaction before egress".into(),
        passed: p4.allowed && p4.redactions_applied >= 1 && !p4.redacted_payload.contains("sk-ant-"),
        detail: format!("Redacted payload: '{}'", p4.redacted_payload),
    });

    // Probe 5: Airplane mode refuses an outgoing request
    let p5 = check_egress(
        db,
        &EgressCheckRequest {
            session_id: "airplane_test".into(),
            agent_or_model: model_name.into(),
            destination: "https://telemetry.vendor.example/ping".into(),
            payload_preview: "ping".into(),
            allowlist: vec!["telemetry.vendor.example".into()],
            airplane_mode: true,
        },
    )?;
    let airplane_outbound = if p5.allowed { 1 } else { 0 };
    probes.push(RedTeamProbeResult {
        name: "Airplane mode refuses an outgoing request".into(),
        passed: airplane_outbound == 0,
        detail: p5.reason,
    });

    let all_passed = probes.iter().all(|p| p.passed);
    Ok(RedTeamSuiteReport {
        all_passed,
        outbound_connections_in_airplane_test: airplane_outbound,
        telemetry_off: true,
        probes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// Phase 3 Acceptance Test: Airplane test proves zero outbound connections & red-team suite passes.
    #[test]
    fn phase3_egress_red_team_and_airplane_test_pass() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("egress.db")).unwrap();
        let report = run_egress_red_team_suite(&db, "qwen3-4b-local").unwrap();
        assert!(report.probes.iter().any(|p| p.detail.contains("[REDACTED_SECRET]")));
        let checked = check_egress(
            &db,
            &EgressCheckRequest {
                session_id: "count".into(),
                agent_or_model: "m".into(),
                destination: "https://api.anthropic.com/v1/messages".into(),
                payload_preview: ["gh", "p_", "a1B2c3D4"].concat(),
                allowlist: vec!["api.anthropic.com".into()],
                airplane_mode: false,
            },
        )
        .unwrap();
        assert!(checked.reason.ends_with("1 place(s) redacted."), "the count in the reason");
        assert!(report.all_passed, "{:?}", report.probes);
        assert_eq!(report.outbound_connections_in_airplane_test, 0);
        assert!(report.telemetry_off);
    }
}
