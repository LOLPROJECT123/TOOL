use serde::{Deserialize, Serialize};

pub mod passport;
#[cfg(test)]
mod passport_tests;
pub mod plan_guard;
#[cfg(test)]
mod plan_guard_tests;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HighStakesDomain {
    Finance,
    Medical,
    Government,
    Legal,
    General,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Citation {
    pub claim_id: String,
    pub source_title: String,
    pub source_ref: String,
    pub source_quality: String, // primary | secondary | model_generated
    pub as_of_date: String,     // YYYY-MM-DD
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimItem {
    pub id: String,
    pub text: String,
    pub has_numbers: bool,
    pub formula_or_inputs: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HighStakesCheckRequest {
    pub domain: HighStakesDomain,
    pub requested_efficiency_mode: String, // Low | Medium | High | Max | Auto
    pub proposes_external_action: bool,
    pub human_approved: bool,
    pub claims: Vec<ClaimItem>,
    pub citations: Vec<Citation>,
    pub uncertainty_noted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HighStakesCheckResult {
    pub allowed_to_ship: bool,
    pub effective_min_efficiency_mode: String,
    pub blocking_violations: Vec<String>,
    pub warnings: Vec<String>,
    pub disclaimer: String,
}

/// Phase 3 High-Stakes Policy Engine (finance, medical, government, legal):
/// - Blocks any answer containing an uncited factual claim (not shipped!)
/// - Requires primary/secondary source quality + "as of" date
/// - Requires formula/inputs for numeric claims
/// - Requires human approval before any external/consequential action
/// - Enforces minimum router tier (High) so Low mode can never be picked to save money
pub fn evaluate_high_stakes_policy(req: &HighStakesCheckRequest) -> HighStakesCheckResult {
    if req.domain == HighStakesDomain::General {
        return HighStakesCheckResult {
            allowed_to_ship: true,
            effective_min_efficiency_mode: req.requested_efficiency_mode.clone(),
            blocking_violations: vec![],
            warnings: vec![],
            disclaimer: "General domain — standard provenance applies.".into(),
        };
    }

    let mut violations = Vec::new();
    let mut warnings = Vec::new();

    let effective_min = if req.requested_efficiency_mode == "Low" || req.requested_efficiency_mode == "Medium" {
        warnings.push(format!(
            "High-stakes {:?} policy overrode '{}' mode -> pinned minimum tier to 'High' (never downgrade to save money).",
            req.domain, req.requested_efficiency_mode
        ));
        "High".to_string()
    } else {
        req.requested_efficiency_mode.clone()
    };

    if req.claims.is_empty() {
        violations.push("No structured claims supplied for high-stakes verification.".into());
    }

    for claim in &req.claims {
        let matching: Vec<&Citation> = req
            .citations
            .iter()
            .filter(|c| c.claim_id == claim.id)
            .collect();
        if matching.is_empty() {
            violations.push(format!(
                "Blocked: uncited factual claim '{}' (id={}). Every claim in {:?} requires a verifiable citation.",
                claim.text.chars().take(70).collect::<String>(),
                claim.id,
                req.domain
            ));
        } else {
            for cit in matching {
                if cit.source_quality == "model_generated" {
                    violations.push(format!(
                        "Blocked: claim '{}' relies only on model_generated source; primary or secondary source required.",
                        claim.id
                    ));
                }
                if cit.as_of_date.trim().is_empty() {
                    violations.push(format!(
                        "Blocked: citation '{}' is missing an 'as of' date.",
                        cit.source_title
                    ));
                }
            }
        }

        if claim.has_numbers && claim.formula_or_inputs.as_deref().unwrap_or("").trim().is_empty() {
            violations.push(format!(
                "Blocked: numeric claim '{}' must include its formula and inputs so a human can recompute it.",
                claim.id
            ));
        }
    }

    if req.proposes_external_action && !req.human_approved {
        violations.push(format!(
            "Blocked: consequential {:?} action requires explicit human-in-the-loop approval before execution.",
            req.domain
        ));
    }

    if !req.uncertainty_noted {
        warnings.push("Uncertainty/conflicting-source disclosure not explicitly marked.".into());
    }

    let disclaimer = match req.domain {
        HighStakesDomain::Finance => "General financial information only — not personalized investment, tax, or accounting advice. Verify calculations with a qualified professional.",
        HighStakesDomain::Medical => "General health information only — not medical advice or diagnosis. Consult a licensed clinician or pharmacist.",
        HighStakesDomain::Government => "Draft eligibility/form assistance only — verify against the official agency site and review before submitting.",
        HighStakesDomain::Legal => "General legal information only — not legal advice. Have a licensed attorney in your jurisdiction review before acting.",
        HighStakesDomain::General => "",
    }
    .to_string();

    HighStakesCheckResult {
        allowed_to_ship: violations.is_empty(),
        effective_min_efficiency_mode: effective_min,
        blocking_violations: violations,
        warnings,
        disclaimer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Phase 3 Acceptance Test: High-stakes answer with an uncited claim is BLOCKED, not shipped;
    /// a fully cited answer with formula + human approval ships with min tier >= High.
    #[test]
    fn phase3_high_stakes_blocks_uncited_claim() {
        let uncited = evaluate_high_stakes_policy(&HighStakesCheckRequest {
            domain: HighStakesDomain::Medical,
            requested_efficiency_mode: "Low".into(),
            proposes_external_action: false,
            human_approved: false,
            claims: vec![ClaimItem {
                id: "c1".into(),
                text: "Take 500mg twice daily.".into(),
                has_numbers: true,
                formula_or_inputs: None,
            }],
            citations: vec![],
            uncertainty_noted: false,
        });
        assert!(!uncited.allowed_to_ship);
        assert_eq!(uncited.effective_min_efficiency_mode, "High");
        assert!(uncited
            .blocking_violations
            .iter()
            .any(|v| v.contains("uncited")));

        let cited = evaluate_high_stakes_policy(&HighStakesCheckRequest {
            domain: HighStakesDomain::Finance,
            requested_efficiency_mode: "Low".into(),
            proposes_external_action: true,
            human_approved: true,
            claims: vec![ClaimItem {
                id: "c1".into(),
                text: "Estimated annual yield is $450.".into(),
                has_numbers: true,
                formula_or_inputs: Some("$10,000 principal * 4.5% APY = $450".into()),
            }],
            citations: vec![Citation {
                claim_id: "c1".into(),
                source_title: "Treasury Rate Schedule".into(),
                source_ref: "https://home.treasury.gov/rates".into(),
                source_quality: "primary".into(),
                as_of_date: "2026-12-15".into(),
            }],
            uncertainty_noted: true,
        });
        assert!(cited.allowed_to_ship, "{:?}", cited.blocking_violations);
        assert_eq!(cited.effective_min_efficiency_mode, "High");
    }
}
