use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Passed,
    Failed,
    NotChecked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityCheck {
    pub check: String,
    pub status: CheckStatus,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityAuditReport {
    /// True only when every row ran and passed.
    pub passed: bool,
    pub checks: Vec<SecurityCheck>,
}

const ALLOWED_LICENSES: &[&str] = &[
    "MIT",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "CC0-1.0",
    "CC-BY-4.0",
    "Public-Domain",
    "N/A",
];

pub fn is_license_allowed(spdx: &str) -> bool {
    ALLOWED_LICENSES
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(spdx.trim()))
}

fn row(check: &str, status: CheckStatus, detail: String) -> SecurityCheck {
    SecurityCheck { check: check.into(), status, detail }
}

fn ran(ok: bool) -> CheckStatus {
    if ok {
        CheckStatus::Passed
    } else {
        CheckStatus::Failed
    }
}

fn all_passed(checks: &[SecurityCheck]) -> bool {
    !checks.is_empty() && checks.iter().all(|c| c.status == CheckStatus::Passed)
}

/// Reads the gateway's own settings. A row with nothing behind it that reads
/// this computer says "not checked".
pub fn run_security_audit(bind_addr: &str, telemetry_enabled: bool) -> SecurityAuditReport {
    let loopback = bind_addr.starts_with("127.0.0.1:") || bind_addr.starts_with("[::1]:");
    let checks = vec![
        row(
            "Gateway address is set to this computer only",
            ran(loopback),
            bind_addr.into(),
        ),
        row(
            "Telemetry setting is off",
            ran(!telemetry_enabled),
            if telemetry_enabled {
                "The setting is on.".into()
            } else {
                "This version has no way to turn it on.".into()
            },
        ),
        row(
            "Outgoing connections are blocked unless allowed",
            CheckStatus::NotChecked,
            "This audit does not test it.".into(),
        ),
        row(
            "Full, messaging-only and offline modes work",
            CheckStatus::NotChecked,
            "This audit does not test them.".into(),
        ),
    ];
    SecurityAuditReport {
        passed: all_passed(&checks),
        checks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn license_allowlist() {
        assert!(is_license_allowed("Apache-2.0"));
        assert!(!is_license_allowed("CC-BY-NC-4.0"));
        assert!(!is_license_allowed("SUL-1.0"));
    }

    fn statuses(report: &SecurityAuditReport) -> Vec<CheckStatus> {
        report.checks.iter().map(|c| c.status).collect()
    }

    #[test]
    fn a_check_that_did_not_run_is_not_passed_and_neither_is_the_total() {
        use CheckStatus::{Failed, NotChecked, Passed};
        let good = run_security_audit("127.0.0.1:7700", false);
        assert_eq!(statuses(&good), vec![Passed, Passed, NotChecked, NotChecked]);
        assert!(!good.passed);

        let bad = run_security_audit("0.0.0.0:7700", true);
        assert_eq!(statuses(&bad), vec![Failed, Failed, NotChecked, NotChecked]);
        assert!(!bad.passed);
    }

    #[test]
    fn the_total_is_worked_out_from_every_row() {
        let one = |status| row("x", status, String::new());
        assert!(all_passed(&[one(CheckStatus::Passed), one(CheckStatus::Passed)]));
        assert!(!all_passed(&[one(CheckStatus::Passed), one(CheckStatus::NotChecked)]));
        assert!(!all_passed(&[one(CheckStatus::Failed), one(CheckStatus::Passed)]));
        assert!(!all_passed(&[]));
    }

    #[test]
    fn a_row_says_not_checked_in_the_answer() {
        let json = serde_json::to_value(run_security_audit("127.0.0.1:7700", false)).unwrap();
        assert_eq!(json["checks"][2]["status"], "not_checked");
        assert_eq!(json["passed"], false);
        assert!(json.get("platform_matrix").is_none(), "{json}");
    }
}
