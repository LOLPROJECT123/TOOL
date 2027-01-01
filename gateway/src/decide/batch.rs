//! Owner-only batch decision lane and honest empirical calibration lookup (#28).
//!
//! - `POST /api/decide/batch` validates every item upfront before calling the
//!   local `decide` model sequentially. It shares the exact same `super::run`
//!   path as `POST /api/decide` (local-only enforcement, model integrity gate,
//!   spend reserve/settle, no fallback to another model).
//! - `empirical_calibration` turns a stated `p_null` into a Laplace-smoothed
//!   empirical probability from the matching calibration bin only when there
//!   are enough total labels (`Calibration::enough`) and enough samples in that
//!   bin (`MIN_BIN_SAMPLES`).

use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use serde_json::Value;

use super::{Calibration, Decision, LaneError, Schema, MODEL_FAILED_MSG};

/// Maximum number of items accepted in a single batch request.
pub const MAX_BATCH_ITEMS: usize = 25;
/// Maximum JSON request body size for `/api/decide/batch`.
pub const MAX_BATCH_BODY_BYTES: usize = 512 * 1024;
/// Minimum labelled samples required inside a single bin for Laplace smoothing.
pub const MIN_BIN_SAMPLES: usize = 5;

/// Validate the batch request body before any model call is made.
pub fn parse_batch_request(body: &Value) -> Result<Vec<(String, Schema)>, String> {
    let obj = body
        .as_object()
        .ok_or_else(|| "Send a JSON object with an 'items' list.".to_string())?;
    if let Some(k) = obj.keys().find(|k| k.as_str() != "items") {
        return Err(format!("Unknown field '{}'. Send only 'items'.", k));
    }
    let arr = obj
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "'items' must be a list.".to_string())?;
    if arr.is_empty() {
        return Err("'items' must contain at least 1 item.".to_string());
    }
    if arr.len() > MAX_BATCH_ITEMS {
        return Err(format!(
            "'items' has {} entries; at most {} are allowed.",
            arr.len(),
            MAX_BATCH_ITEMS
        ));
    }
    let mut parsed = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        match super::parse_request(item) {
            Ok(pair) => parsed.push(pair),
            Err(msg) => return Err(format!("Item {}: {}", idx, msg)),
        }
    }
    Ok(parsed)
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchItemResult {
    pub index: usize,
    pub ok: bool,
    pub abstained: bool,
    pub decision: Option<Decision>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchResponse {
    pub results: Vec<BatchItemResult>,
    pub total: usize,
    /// Items that got a reply, an abstention among them.
    pub completed: usize,
    /// Items sent to the model that got no usable reply.
    pub failed: usize,
    /// Items never asked, because the batch stopped early.
    pub not_run: usize,
    pub stopped_early: bool,
    pub stop_status: Option<u16>,
    pub stop_reason: Option<String>,
}

pub(crate) async fn batch_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let body = match body {
        Ok(b) => b,
        Err(rejection) => {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                return super::bad(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Batch request body is too large (at most 512 KB).",
                );
            }
            return super::bad(
                StatusCode::BAD_REQUEST,
                "Send a JSON object with an 'items' list (at most 512 KB).",
            );
        }
    };
    let items = match parse_batch_request(&body.0) {
        Ok(x) => x,
        Err(msg) => return super::bad(StatusCode::BAD_REQUEST, msg),
    };

    let total = items.len();
    let mut results = Vec::new();
    let mut stopped_early = false;
    let mut stop_status = None;
    let mut stop_reason = None;

    for (index, (input, schema)) in items.into_iter().enumerate() {
        match super::run(&state, &owner.label(), "api_batch", &input, &schema).await {
            Ok(d) => results.push(BatchItemResult {
                index,
                ok: true,
                abstained: d.abstained,
                decision: Some(d),
                error: None,
            }),
            Err(LaneError::ModelFailed) => results.push(BatchItemResult {
                index,
                ok: false,
                // A failed call is not an abstention: there was no answer to hold back.
                abstained: false,
                decision: None,
                error: Some(MODEL_FAILED_MSG.into()),
            }),
            Err(LaneError::Refused(status, err_body)) => {
                if results.is_empty() {
                    return (status, Json(err_body)).into_response();
                }
                stopped_early = true;
                stop_status = Some(status.as_u16());
                stop_reason = if err_body.get("type").and_then(Value::as_str) == Some("gate_refused")
                {
                    Some("A safety check stopped the call before anything was sent.".to_string())
                } else {
                    err_body
                        .get("error")
                        .and_then(Value::as_str)
                        .map(String::from)
                };
                break;
            }
        }
    }

    let completed = results.iter().filter(|r| r.ok).count();
    Json(BatchResponse {
        completed,
        failed: results.len() - completed,
        not_run: total - results.len(),
        results,
        total,
        stopped_early,
        stop_status,
        stop_reason,
    })
    .into_response()
}

// ---------------------------------------------------------------------------
// Honest empirical calibration lookup
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CalibratedEstimate {
    pub p_null_stated: Option<f64>,
    pub calibrated_p_right: Option<f64>,
    pub calibrated_p_null: Option<f64>,
    pub p_source: &'static str,
    pub bin_n: usize,
    pub brier: Option<f64>,
    pub note: Option<String>,
}

/// What the owner's marks say about answers as sure as this one.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Record {
    /// Smoothed share marked right; `None` while there are too few marks.
    pub p_right: Option<f64>,
    /// The marks counted, and how many are needed.
    pub n: usize,
    pub need: usize,
    /// Whether `n` counts only answers about this sure, or all of them.
    pub this_sure: bool,
}

/// `points` are the marks of the model that answered, and no other.
pub fn own_record(points: &[(f64, bool)], p_null: f64) -> Record {
    let cal = super::calibrate(points);
    let est = empirical_calibration(&cal, p_null);
    match est.calibrated_p_right {
        None if !cal.enough => Record { p_right: None, n: cal.n, need: cal.min_n, this_sure: false },
        p_right => Record { p_right, n: est.bin_n, need: MIN_BIN_SAMPLES, this_sure: true },
    }
}

/// Look up a Laplace-smoothed empirical probability for a model-stated `p_null`.
pub fn empirical_calibration(cal: &Calibration, p_null: f64) -> CalibratedEstimate {
    if !p_null.is_finite() || !(0.0..=1.0).contains(&p_null) {
        return CalibratedEstimate {
            p_null_stated: p_null.is_finite().then_some(p_null),
            calibrated_p_right: None,
            calibrated_p_null: None,
            p_source: "invalid",
            bin_n: 0,
            brier: cal.brier,
            note: Some("p_null must be a finite number between 0 and 1.".into()),
        };
    }

    let stated = 1.0 - p_null;
    let i = ((stated * 10.0 + 1e-9).floor().max(0.0) as usize).min(9);
    let bin_n = cal.bins.get(i).map_or(0, |b| b.n);

    if !cal.enough || cal.bins.len() <= i {
        return CalibratedEstimate {
            p_null_stated: Some(p_null),
            calibrated_p_right: None,
            calibrated_p_null: None,
            p_source: "model-stated",
            bin_n,
            brier: cal.brier,
            note: Some(format!(
                "Not enough labelled decisions yet (need at least {}).",
                cal.min_n
            )),
        };
    }

    let bin = &cal.bins[i];
    let observed = match bin.observed {
        Some(obs) if bin.n >= MIN_BIN_SAMPLES && obs.is_finite() => obs,
        _ => {
            return CalibratedEstimate {
                p_null_stated: Some(p_null),
                calibrated_p_right: None,
                calibrated_p_null: None,
                p_source: "model-stated",
                bin_n: bin.n,
                brier: cal.brier,
                note: Some(format!(
                    "Not enough labelled decisions in this confidence bin (have {}, need {}).",
                    bin.n, MIN_BIN_SAMPLES
                )),
            };
        }
    };

    let observed_right = (observed * bin.n as f64)
        .round()
        .clamp(0.0, bin.n as f64);
    let p_right = (observed_right + 1.0) / (bin.n as f64 + 2.0);
    let p_null_cal = 1.0 - p_right;

    CalibratedEstimate {
        p_null_stated: Some(p_null),
        calibrated_p_right: Some(p_right),
        calibrated_p_null: Some(p_null_cal),
        p_source: "empirical-bin-laplace",
        bin_n: bin.n,
        brier: cal.brier,
        note: None,
    }
}
