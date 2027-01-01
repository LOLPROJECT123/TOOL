//! Mobile Images gallery, local deterministic pattern generator, and starter templates (#138).
//!
//! - SQLite table `mobile_images` is the single source of truth (no disk `.svg` drift).
//! - 100% offline-friendly: local SVG pattern previews with zero external URLs.
//! - Local Only enforced strictly: BYOK requests are refused when Local Only is on.
//! - Never fakes remote generation for `fleet` or `byok`.
//! - Redacts prompts via `sandbox::redact_persisted` + delimiter-aware token scrubbing.
//! - Rejects invalid/traversal image IDs.
//! - Owner-added picture folders for Discover are in `sources`.

mod sources;

use crate::api::AppState;
use crate::db::Database;
use crate::principal::OwnerOnly;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::Utc;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

pub const MAX_PROMPT_CHARS: usize = 1000;
const MAX_VARIATIONS: usize = 4;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/images", get(list_images_handler))
        .route("/images/templates", get(list_templates_handler))
        .route("/images/create", post(create_image_handler))
        .route("/images/{id}/edit", post(edit_image_handler))
        .route("/images/{id}/variations", post(variations_handler))
        .route("/images/{id}", delete(delete_image_handler))
        .route("/images/sources", get(sources::list).post(sources::add))
        .route("/images/sources/{id}", delete(sources::remove))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageRecord {
    pub id: String,
    pub prompt: String,
    pub aspect: String,
    pub width: u32,
    pub height: u32,
    pub backend: String,
    pub style: String,
    pub cost_usd: f64,
    pub cost_label: String,
    pub status: String,
    pub seed: u64,
    pub version: i64,
    pub parent_id: Option<String>,
    pub bytes: u64,
    pub svg: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromptTemplate {
    pub id: String,
    pub title: String,
    pub category: String,
    pub prompt: String,
    pub aspect: String,
    pub style: String,
    pub source: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateImageReq {
    pub prompt: String,
    pub aspect: Option<String>,
    pub backend: Option<String>,
    pub style: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EditImageReq {
    pub prompt: String,
    pub aspect: Option<String>,
    pub style: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct VariationsReq {
    pub count: Option<usize>,
}

/// Ensure the `mobile_images` table exists. Safe to call repeatedly.
pub fn ensure_schema(db: &Database) -> anyhow::Result<()> {
    db.with_conn(|c| {
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS mobile_images (
                id TEXT PRIMARY KEY,
                prompt TEXT NOT NULL,
                aspect TEXT NOT NULL,
                width INTEGER NOT NULL,
                height INTEGER NOT NULL,
                backend TEXT NOT NULL,
                model_id TEXT NOT NULL DEFAULT 'local-pattern-v1',
                style TEXT NOT NULL,
                cost_usd REAL NOT NULL,
                cost_label TEXT NOT NULL,
                status TEXT NOT NULL,
                seed INTEGER NOT NULL,
                version INTEGER NOT NULL DEFAULT 1,
                parent_id TEXT,
                bytes INTEGER NOT NULL DEFAULT 0,
                svg TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );",
        )?;
        Ok(())
    })
}

/// Reject any ID that could escape a directory or contain unexpected characters.
pub fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !id.contains("..")
}

pub fn aspect_dimensions(aspect: &str) -> (&'static str, u32, u32) {
    match aspect.trim() {
        "4:3" => ("4:3", 640, 480),
        "3:4" => ("3:4", 480, 640),
        "16:9" => ("16:9", 768, 432),
        _ => ("1:1", 512, 512),
    }
}

pub fn normalize_style(style: Option<&str>) -> &'static str {
    match style.unwrap_or("minimal").trim().to_ascii_lowercase().as_str() {
        "blueprint" => "blueprint",
        "poster" => "poster",
        "diagram" => "diagram",
        "aurora" => "aurora",
        _ => "minimal",
    }
}

pub fn normalize_backend(backend: Option<&str>) -> Result<&'static str, &'static str> {
    match backend.unwrap_or("local").trim().to_ascii_lowercase().as_str() {
        "" | "local" => Ok("local"),
        "fleet" => Ok("fleet"),
        "byok" => Ok("byok"),
        _ => Err("Backend must be local, fleet, or byok."),
    }
}

pub fn cost_label_for(backend: &str) -> &'static str {
    match backend {
        "fleet" => "fleet (self-hosted)",
        "byok" => "BYOK est",
        _ => "$0.00 (local)",
    }
}

fn byok_held(cause: crate::privacy::Cause) -> String {
    crate::privacy::sentence(cause, "BYOK image generation is blocked", "make this image")
}

/// Enforce Local Only and avoid faking remote generation for `fleet` or `byok`.
pub fn check_create_backend(
    backend: &str,
    local_only: bool,
) -> Result<(), (StatusCode, &'static str, String)> {
    if backend == "byok" && local_only {
        let cause = crate::privacy::Cause::Own { of: crate::privacy::Of::Request, level: crate::privacy::LOCAL_ONLY };
        return Err((StatusCode::CONFLICT, "local_only", byok_held(cause)));
    }
    if backend == "byok" {
        return Err((
            StatusCode::CONFLICT,
            "backend_unavailable",
            "No remote BYOK image backend is configured on this gateway yet.".into(),
        ));
    }
    if backend == "fleet" {
        return Err((
            StatusCode::CONFLICT,
            "backend_unavailable",
            "No fleet image server is configured yet.".into(),
        ));
    }
    Ok(())
}

fn looks_like_secret_token(tok: &str) -> bool {
    tok.starts_with("sk-ant-")
        || tok.starts_with("sk-proj-")
        || tok.starts_with("sk-or-")
        || (tok.starts_with("sk-") && tok.len() >= 20)
        || tok.starts_with("AIzaSy")
        || tok.starts_with("ghp_")
        || tok.starts_with("gho_")
        || tok.starts_with("github_pat_")
        || tok.starts_with("xoxb-")
        || tok.starts_with("xoxp-")
        || (tok.starts_with("AKIA") && tok.len() >= 16)
        || (tok.starts_with("eyJ") && tok.matches('.').count() >= 2 && tok.len() >= 30)
}

/// Redact known env/registered secrets and secret shapes, including tokens
/// delimited by `=`, `:`, `"`, `'`, `,`, or brackets (e.g. `API_KEY=sk-...`).
pub(crate) fn redact_delimited_secrets(input: &str) -> String {
    let mut out = crate::sandbox::redact_persisted(input);
    let mut found: Vec<String> = Vec::new();
    for piece in out.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '=' | ':' | '"' | '\'' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>'
            )
    }) {
        if looks_like_secret_token(piece) {
            found.push(piece.to_string());
        }
    }
    found.sort_by_key(|s| std::cmp::Reverse(s.len()));
    found.dedup();
    for token in found {
        out = out.replace(&token, "[REDACTED_SECRET]");
    }
    out
}

fn sanitize_prompt(raw: &str) -> Result<(String, usize), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter some words first.".into());
    }
    if trimmed.chars().count() > MAX_PROMPT_CHARS {
        return Err(format!("Text must be {MAX_PROMPT_CHARS} characters or fewer."));
    }
    let clean = redact_delimited_secrets(trimmed);
    let changed = usize::from(clean != trimmed);
    Ok((clean, changed))
}

/// Non-cryptographic deterministic FNV-1a 64-bit hash for local SVG pattern layout.
fn fnv1a_visual_seed(prompt: &str, aspect: &str, style: &str, variant_tag: u64) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let prime: u64 = 0x0100_0000_01b3;
    for part in [prompt.as_bytes(), aspect.as_bytes(), style.as_bytes()] {
        for &b in part {
            h ^= u64::from(b);
            h = h.wrapping_mul(prime);
        }
        h ^= 0xff;
        h = h.wrapping_mul(prime);
    }
    for b in variant_tag.to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(prime);
    }
    h
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_control() && !matches!(ch, '\t' | '\n' | '\r') {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Deterministic, 100% offline SVG pattern generator. No external resources or scripts.
pub fn render_local_svg(prompt: &str, aspect: &str, style: &str, seed: u64) -> (u32, u32, String) {
    let (norm_aspect, w, h) = aspect_dimensions(aspect);
    let style = normalize_style(Some(style));
    let hue_a = (seed % 360) as u32;
    let hue_b = ((seed >> 9) % 360) as u32;
    let hue_c = ((seed >> 18) % 360) as u32;

    let (bg_a, bg_b, fg, stroke) = match style {
        "blueprint" => (
            "hsl(214, 62%, 22%)".to_string(),
            "hsl(214, 68%, 14%)".to_string(),
            "#e8f1ff",
            "rgba(180,210,255,0.28)",
        ),
        "poster" => (
            format!("hsl({hue_a}, 58%, 42%)"),
            format!("hsl({hue_b}, 64%, 24%)"),
            "#ffffff",
            "rgba(255,255,255,0.28)",
        ),
        "diagram" => (
            "#f5f7fa".to_string(),
            "#e9eef5".to_string(),
            "#182230",
            "rgba(24,34,48,0.18)",
        ),
        "aurora" => (
            format!("hsl({hue_a}, 62%, 18%)"),
            format!("hsl({hue_c}, 70%, 10%)"),
            "#f2f7ff",
            "rgba(255,255,255,0.22)",
        ),
        _ => (
            format!("hsl({hue_a}, 24%, 92%)"),
            format!("hsl({hue_b}, 22%, 82%)"),
            "#171717",
            "rgba(23,23,23,0.14)",
        ),
    };

    let cx1 = (w as f64 * (0.18 + ((seed >> 4) % 45) as f64 / 100.0)).round() as u32;
    let cy1 = (h as f64 * (0.20 + ((seed >> 12) % 45) as f64 / 100.0)).round() as u32;
    let r1 = ((w.min(h) as f64) * (0.18 + ((seed >> 20) % 18) as f64 / 100.0)).round() as u32;

    let cx2 = (w as f64 * (0.35 + ((seed >> 24) % 50) as f64 / 100.0)).round() as u32;
    let cy2 = (h as f64 * (0.30 + ((seed >> 30) % 50) as f64 / 100.0)).round() as u32;
    let r2 = ((w.min(h) as f64) * (0.12 + ((seed >> 36) % 16) as f64 / 100.0)).round() as u32;

    let short_caption: String = prompt.chars().take(68).collect();
    let suffix = if prompt.chars().count() > 68 { "…" } else { "" };
    let caption = xml_escape(&format!("{short_caption}{suffix}"));
    let title = xml_escape(&format!("Pattern, made on this computer ({norm_aspect}, {style}): {prompt}"));
    let pad = 24;
    let cap_y = h.saturating_sub(28);
    let meta_y = h.saturating_sub(12);

    let shape_overlay = if style == "blueprint" || style == "diagram" {
        format!(
            r##"<g stroke="{stroke}" stroke-width="1" fill="none">
  <rect x="{pad}" y="{pad}" width="{iw}" height="{ih}" rx="12" />
  <line x1="{pad}" y1="{mid_y}" x2="{rx}" y2="{mid_y}" />
  <line x1="{mid_x}" y1="{pad}" x2="{mid_x}" y2="{by}" />
  <circle cx="{cx1}" cy="{cy1}" r="{r1}" />
  <rect x="{rx2}" y="{ry2}" width="{rw}" height="{rh}" rx="8" />
</g>"##,
            iw = w.saturating_sub(pad * 2),
            ih = h.saturating_sub(pad * 2),
            mid_x = w / 2,
            mid_y = h / 2,
            rx = w.saturating_sub(pad),
            by = h.saturating_sub(pad),
            rx2 = cx2.saturating_sub(r2 / 2),
            ry2 = cy2.saturating_sub(r2 / 2),
            rw = r2,
            rh = r2,
        )
    } else {
        format!(
            r##"<circle cx="{cx1}" cy="{cy1}" r="{r1}" fill="hsl({hue_b}, 68%, 62%)" fill-opacity="0.48" />
<circle cx="{cx2}" cy="{cy2}" r="{r2}" fill="hsl({hue_c}, 72%, 58%)" fill-opacity="0.42" />
<rect x="{pad}" y="{pad}" width="{iw}" height="{ih}" rx="20" fill="none" stroke="{stroke}" stroke-width="1.5" />"##,
            iw = w.saturating_sub(pad * 2),
            ih = h.saturating_sub(pad * 2),
        )
    };

    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}" role="img" aria-label="{title}">
<title>{title}</title>
<defs>
  <linearGradient id="g" x1="0%" y1="0%" x2="100%" y2="100%">
    <stop offset="0%" stop-color="{bg_a}" />
    <stop offset="100%" stop-color="{bg_b}" />
  </linearGradient>
</defs>
<rect width="{w}" height="{h}" fill="url(#g)" />
{shape_overlay}
<text x="{tx}" y="{cap_y}" font-family="-apple-system, BlinkMacSystemFont, Segoe UI, sans-serif" font-size="14" font-weight="600" fill="{fg}">{caption}</text>
<text x="{tx}" y="{meta_y}" font-family="ui-monospace, SFMono-Regular, Menlo, monospace" font-size="10" fill="{fg}" opacity="0.72">pattern · {norm_aspect} · {style} · id {seed_short}</text>
</svg>"##,
        tx = pad + 8,
        seed_short = seed & 0xffff_ffff,
    );

    (w, h, svg)
}

pub fn starter_templates() -> Vec<PromptTemplate> {
    vec![
        PromptTemplate {
            id: "tpl-grid".into(),
            title: "Grid pattern".into(),
            category: "Pattern".into(),
            prompt: "Quiet notes on blue grid lines".into(),
            aspect: "3:4".into(),
            style: "blueprint".into(),
            source: "local-starter".into(),
        },
        PromptTemplate {
            id: "tpl-lines".into(),
            title: "Light line pattern".into(),
            category: "Pattern".into(),
            prompt: "Project check-in card on soft gray grid".into(),
            aspect: "16:9".into(),
            style: "diagram".into(),
            source: "local-starter".into(),
        },
        PromptTemplate {
            id: "tpl-warm".into(),
            title: "Warm colour pattern".into(),
            category: "Pattern".into(),
            prompt: "Evening reading list".into(),
            aspect: "3:4".into(),
            style: "poster".into(),
            source: "local-starter".into(),
        },
        PromptTemplate {
            id: "tpl-aurora".into(),
            title: "Dark gradient pattern".into(),
            category: "Pattern".into(),
            prompt: "Focus session".into(),
            aspect: "3:4".into(),
            style: "aurora".into(),
            source: "local-starter".into(),
        },
        PromptTemplate {
            id: "tpl-circles".into(),
            title: "Square circle pattern".into(),
            category: "Pattern".into(),
            prompt: "Weekend plan".into(),
            aspect: "1:1".into(),
            style: "minimal".into(),
            source: "local-starter".into(),
        },
        PromptTemplate {
            id: "tpl-wide".into(),
            title: "Wide cover pattern".into(),
            category: "Pattern".into(),
            prompt: "Weekly summary".into(),
            aspect: "16:9".into(),
            style: "blueprint".into(),
            source: "local-starter".into(),
        },
    ]
}

fn insert_image(db: &Database, rec: &ImageRecord) -> anyhow::Result<()> {
    ensure_schema(db)?;
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO mobile_images (
                id, prompt, aspect, width, height, backend, model_id, style,
                cost_usd, cost_label, status, seed, version, parent_id, bytes, svg, created_at, updated_at
            ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
            params![
                rec.id,
                rec.prompt,
                rec.aspect,
                rec.width,
                rec.height,
                rec.backend,
                "local-pattern-v1",
                rec.style,
                rec.cost_usd,
                rec.cost_label,
                rec.status,
                rec.seed as i64,
                rec.version,
                rec.parent_id,
                rec.bytes as i64,
                rec.svg,
                rec.created_at,
                rec.updated_at,
            ],
        )?;
        Ok(())
    })
}

fn row_to_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<ImageRecord> {
    Ok(ImageRecord {
        id: r.get(0)?,
        prompt: r.get(1)?,
        aspect: r.get(2)?,
        width: r.get::<_, i64>(3)? as u32,
        height: r.get::<_, i64>(4)? as u32,
        backend: r.get(5)?,
        style: r.get(6)?,
        cost_usd: r.get(7)?,
        cost_label: r.get(8)?,
        status: r.get(9)?,
        seed: r.get::<_, i64>(10)? as u64,
        version: r.get(11)?,
        parent_id: r.get(12)?,
        bytes: r.get::<_, i64>(13)? as u64,
        svg: r.get(14)?,
        created_at: r.get(15)?,
        updated_at: r.get(16)?,
    })
}

pub fn list_images(db: &Database) -> anyhow::Result<Vec<ImageRecord>> {
    ensure_schema(db)?;
    db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT id, prompt, aspect, width, height, backend, style,
                    cost_usd, cost_label, status, seed, version, parent_id, bytes, svg, created_at, updated_at
             FROM mobile_images
             ORDER BY updated_at DESC, created_at DESC",
        )?;
        let rows = stmt
            .query_map([], row_to_record)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn get_image(db: &Database, id: &str) -> anyhow::Result<Option<ImageRecord>> {
    ensure_schema(db)?;
    db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT id, prompt, aspect, width, height, backend, style,
                    cost_usd, cost_label, status, seed, version, parent_id, bytes, svg, created_at, updated_at
             FROM mobile_images
             WHERE id = ?1",
        )?;
        let rec = stmt.query_row([id], row_to_record).optional()?;
        Ok(rec)
    })
}

pub fn create_local_image(
    db: &Database,
    prompt_raw: &str,
    aspect_opt: Option<&str>,
    style_opt: Option<&str>,
    parent_id: Option<String>,
    variant_tag: u64,
) -> Result<(ImageRecord, usize), (StatusCode, String)> {
    let (prompt, redacted_count) =
        sanitize_prompt(prompt_raw).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let (aspect, _, _) = aspect_dimensions(aspect_opt.unwrap_or("1:1"));
    let style = normalize_style(style_opt);
    let seed = fnv1a_visual_seed(&prompt, aspect, style, variant_tag);
    let (width, height, svg) = render_local_svg(&prompt, aspect, style, seed);
    let bytes = svg.len() as u64;
    let id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let rec = ImageRecord {
        id,
        prompt,
        aspect: aspect.to_string(),
        width,
        height,
        backend: "local".into(),
        style: style.to_string(),
        cost_usd: 0.0,
        cost_label: cost_label_for("local").into(),
        status: "ready".into(),
        seed,
        version: 1,
        parent_id,
        bytes,
        svg,
        created_at: now.clone(),
        updated_at: now,
    };
    insert_image(db, &rec).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok((rec, redacted_count))
}

async fn list_images_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    let lock_source = crate::privacy::lock_source(&state.db);
    match list_images(&state.db) {
        Ok(images) => Json(json!({
            "images": images,
            "local_only": lock_source.is_some(),
            "local_only_source": lock_source,
        }))
        .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Could not read images: {e}") })),
        )
            .into_response(),
    }
}

async fn list_templates_handler(_o: OwnerOnly) -> Response {
    Json(json!({
        "templates": starter_templates(),
        "offline": true,
        "external_feed": false,
    }))
    .into_response()
}

async fn create_image_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Json(req): Json<CreateImageReq>,
) -> Response {
    let backend = match normalize_backend(req.backend.as_deref()) {
        Ok(b) => b,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response(),
    };
    let local_only = crate::privacy::local_only_locked(&state.db);
    if let Err((status, kind, mut error)) = check_create_backend(backend, local_only) {
        if let Some(cause) = crate::privacy::held_by(&state.db).filter(|_| kind == "local_only") {
            error = byok_held(cause);
        }
        return (status, Json(json!({ "error": error, "type": kind }))).into_response();
    }

    let variant_tag = Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64;
    match create_local_image(
        &state.db,
        &req.prompt,
        req.aspect.as_deref(),
        req.style.as_deref(),
        None,
        variant_tag,
    ) {
        Ok((image, redacted)) => (
            StatusCode::CREATED,
            Json(json!({
                "image": image,
                "redacted_secrets": redacted,
            })),
        )
            .into_response(),
        Err((status, error)) => (status, Json(json!({ "error": error }))).into_response(),
    }
}

async fn edit_image_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<EditImageReq>,
) -> Response {
    if !is_safe_id(&id) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid image id." }))).into_response();
    }
    let existing = match get_image(&state.db, &id) {
        Ok(Some(img)) => img,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "Pattern not found." }))).into_response(),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("Could not read pattern: {e}") })),
            )
                .into_response()
        }
    };
    let (prompt, redacted) = match sanitize_prompt(&req.prompt) {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response(),
    };
    let (aspect, _, _) = aspect_dimensions(req.aspect.as_deref().unwrap_or(&existing.aspect));
    let style = normalize_style(req.style.as_deref().or(Some(existing.style.as_str())));
    let next_version = existing.version + 1;
    let seed = fnv1a_visual_seed(&prompt, aspect, style, next_version as u64);
    let (width, height, svg) = render_local_svg(&prompt, aspect, style, seed);
    let bytes = svg.len() as u64;
    let now = Utc::now().to_rfc3339();
    let updated = ImageRecord {
        prompt,
        aspect: aspect.to_string(),
        width,
        height,
        style: style.to_string(),
        seed,
        version: next_version,
        bytes,
        svg,
        updated_at: now,
        ..existing
    };
    let res = state.db.with_conn(|c| {
        let rows = c.execute(
            "UPDATE mobile_images
             SET prompt = ?1, aspect = ?2, width = ?3, height = ?4, style = ?5,
                 seed = ?6, version = ?7, bytes = ?8, svg = ?9, updated_at = ?10
             WHERE id = ?11",
            params![
                updated.prompt,
                updated.aspect,
                updated.width,
                updated.height,
                updated.style,
                updated.seed as i64,
                updated.version,
                updated.bytes as i64,
                updated.svg,
                updated.updated_at,
                updated.id,
            ],
        )?;
        Ok(rows)
    });
    match res {
        Ok(0) => (StatusCode::NOT_FOUND, Json(json!({ "error": "Pattern not found." }))).into_response(),
        Ok(_) => Json(json!({ "image": updated, "redacted_secrets": redacted })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Could not save pattern edit: {e}") })),
        )
            .into_response(),
    }
}

async fn variations_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<VariationsReq>>,
) -> Response {
    if !is_safe_id(&id) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid image id." }))).into_response();
    }
    let existing = match get_image(&state.db, &id) {
        Ok(Some(img)) => img,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "Pattern not found." }))).into_response(),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("Could not read pattern: {e}") })),
            )
                .into_response()
        }
    };
    let count = body
        .and_then(|Json(r)| r.count)
        .unwrap_or(2)
        .clamp(1, MAX_VARIATIONS);
    let base_tag = Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64;
    let mut created = Vec::with_capacity(count);
    for idx in 0..count {
        match create_local_image(
            &state.db,
            &existing.prompt,
            Some(&existing.aspect),
            Some(&existing.style),
            Some(existing.id.clone()),
            base_tag.wrapping_add((idx as u64 + 1) * 7919),
        ) {
            Ok((img, _)) => created.push(img),
            Err((status, error)) => return (status, Json(json!({ "error": error }))).into_response(),
        }
    }
    (StatusCode::CREATED, Json(json!({ "variations": created }))).into_response()
}

async fn delete_image_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    if !is_safe_id(&id) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid image id." }))).into_response();
    }
    if let Err(e) = ensure_schema(&state.db) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Could not initialize images table: {e}") })),
        )
            .into_response();
    }
    let deleted = state.db.with_conn(|c| {
        let n = c.execute("DELETE FROM mobile_images WHERE id = ?1", [&id])?;
        Ok(n)
    });
    match deleted {
        Ok(0) => (StatusCode::NOT_FOUND, Json(json!({ "error": "Pattern not found." }))).into_response(),
        Ok(_) => Json(json!({ "deleted": true, "id": id })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Could not delete pattern: {e}") })),
        )
            .into_response(),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::api::{build_router, AppState};
    use crate::config::GatewayConfig;
    use axum::body::Body;
    use axum::http::Request;
    use std::sync::{Arc, RwLock};
    use tower::ServiceExt;

    pub(super) const TEST_OWNER_TOKEN: &str = "owner-test-token-0123456789abcdef0123";

    pub(super) fn test_state(dir: &std::path::Path) -> AppState {
        let mut cfg = GatewayConfig::default();
        cfg.data_dir = dir.to_path_buf();
        cfg.db_path = dir.join("test.db");
        cfg.auth_token = TEST_OWNER_TOKEN.into();
        let db = Database::open(&cfg.db_path).unwrap();
        AppState {
            durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
            superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
            collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
            inbox: crate::inbox::InboxState::open(&cfg.db_path, TEST_OWNER_TOKEN).unwrap(),
            db,
            config: cfg,
            vault: crate::providers::SecretVault::default(),
            warm_pool: crate::runtime::WarmPool::new(1),
            discovery: Arc::new(RwLock::new(None)),
            pricing: crate::pricing::PricingRegistry::new_with_defaults(),
            fleet: crate::fleet::FleetState::default(),
            agents: crate::agents::AgentState::default(),
            messaging: crate::messaging::MessagingState::default(),
            blackboard: crate::blackboard::BlackboardState::default(),
            offline: crate::offline::OfflineState::default(),
            engine: crate::harness_engine::EngineRuntimeState::default(),
            ecosystem: crate::local_engines::EcosystemState::default(),
            bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
        }
    }

    pub(super) async fn call_json(
        app: &Router,
        method: &str,
        uri: &str,
        token: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(
                body.map(|v| Body::from(v.to_string()))
                    .unwrap_or_else(Body::empty),
            )
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        let val = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, val)
    }

    #[test]
    fn rejects_path_traversal_ids() {
        assert!(!is_safe_id(""));
        assert!(!is_safe_id("../secret"));
        assert!(!is_safe_id("a/b"));
        assert!(!is_safe_id("a\\b"));
        assert!(!is_safe_id("foo..bar"));
        assert!(!is_safe_id("foo.svg"));
        assert!(is_safe_id("abc-123_XYZ"));
    }

    #[test]
    fn redacts_delimited_secrets_in_prompts() {
        let (clean, count) =
            sanitize_prompt("poster API_KEY=sk-ant-api03-abcdefghijklmnop12345").unwrap();
        assert_eq!(count, 1);
        assert!(!clean.contains("sk-ant-api03-"));
        assert!(clean.contains("[REDACTED_SECRET]"));
    }

    #[test]
    fn local_svg_escapes_quotes_markup_control_chars_and_normalizes_style() {
        let (w1, h1, s1) = render_local_svg(
            "\"quoted\" 'single' <script>alert(1)</script>\u{0000}\u{0007} & hills",
            "16:9",
            "evil\"onclick=",
            42,
        );
        let (w2, h2, s2) = render_local_svg(
            "\"quoted\" 'single' <script>alert(1)</script>\u{0000}\u{0007} & hills",
            "16:9",
            "minimal",
            42,
        );
        assert_eq!((w1, h1), (768, 432));
        assert_eq!((w2, h2), (768, 432));
        assert_eq!(s1, s2);
        assert!(s1.contains("&quot;quoted&quot;"));
        assert!(s1.contains("&#39;single&#39;"));
        assert!(!s1.contains("<script>"));
        assert!(!s1.contains('\u{0000}'));
        assert!(!s1.contains('\u{0007}'));
        assert!(!s1.contains("onclick"));
        assert!(s1.contains("&lt;script&gt;"));
    }

    #[test]
    fn backend_gate_enforces_local_only_and_unavailable() {
        assert!(check_create_backend("local", true).is_ok());
        assert!(check_create_backend("local", false).is_ok());

        let (status, kind, _) = check_create_backend("byok", true).unwrap_err();
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(kind, "local_only");

        let (status, kind, _) = check_create_backend("byok", false).unwrap_err();
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(kind, "backend_unavailable");

        let (status, kind, _) = check_create_backend("fleet", false).unwrap_err();
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(kind, "backend_unavailable");
    }

    #[tokio::test]
    async fn handler_enforces_local_only_for_byok_and_404_on_missing_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(tmp.path());
        state
            .db
            .set_setting(
                crate::privacy::LOCK_SETTING_KEY,
                &json!({ "enabled": true }),
                true,
            )
            .unwrap();
        let app = build_router(state);

        let (status, body) = call_json(
            &app,
            "POST",
            "/api/images/create",
            TEST_OWNER_TOKEN,
            Some(json!({ "prompt": "calm wave", "backend": "byok" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["type"], "local_only");

        let (edit_status, _) = call_json(
            &app,
            "POST",
            "/api/images/does-not-exist/edit",
            TEST_OWNER_TOKEN,
            Some(json!({ "prompt": "updated" })),
        )
        .await;
        assert_eq!(edit_status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn rejects_agent_and_phone_tokens_with_403() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(tmp.path());
        let (_, agent_token) = crate::principal::issue_agent(
            &state.db,
            &crate::principal::IssueAgent {
                agent_id: "worker-1".into(),
                session_id: "sess-1".into(),
                caps: vec![],
                max_sandbox_mode: None,
                ttl_minutes: Some(10),
                max_calls: None,
                max_depth: None,
            },
        )
        .unwrap();
        let (_, phone_token) = crate::principal::issue_device(
            &state.db,
            &crate::principal::IssueDevice {
                name: "phone-1".into(),
                scopes: vec![crate::principal::DeviceScope::ReadApprovals],
                ttl_days: Some(1),
            },
        )
        .unwrap();
        let app = build_router(state);

        for tok in [&agent_token, &phone_token] {
            let (s1, _) = call_json(&app, "GET", "/api/images", tok, None).await;
            assert_eq!(s1, StatusCode::FORBIDDEN);
            let (s2, _) = call_json(
                &app,
                "POST",
                "/api/images/create",
                tok,
                Some(json!({ "prompt": "nope" })),
            )
            .await;
            assert_eq!(s2, StatusCode::FORBIDDEN);
            let (s3, _) = call_json(&app, "DELETE", "/api/images/abc", tok, None).await;
            assert_eq!(s3, StatusCode::FORBIDDEN);
        }
    }

    #[test]
    fn sqlite_crud_round_trip_without_disk_files() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("img.db")).unwrap();
        let (created, _) =
            create_local_image(&db, "calm mountain", Some("4:3"), Some("minimal"), None, 7)
                .unwrap();
        assert_eq!(created.backend, "local");
        assert_eq!(created.cost_label, "$0.00 (local)");
        assert!(!tmp.path().join("images").exists());

        let listed = list_images(&db).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);
    }

    #[test]
    fn ensure_schema_allows_delete_on_fresh_db() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("fresh.db")).unwrap();
        ensure_schema(&db).unwrap();
        let n = db
            .with_conn(|c| Ok(c.execute("DELETE FROM mobile_images WHERE id = ?1", ["missing"])?))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn templates_have_no_external_urls() {
        for tpl in starter_templates() {
            assert!(!tpl.prompt.contains("http://"));
            assert!(!tpl.prompt.contains("https://"));
            assert_eq!(tpl.source, "local-starter");
        }
    }
}
