//! Mobile Images gallery, local deterministic canvas generator, and starter templates (#138).
//!
//! - SQLite table `mobile_images` (created on demand; does not modify `db/mod.rs`).
//! - 100% offline-friendly: local SVG canvas previews with zero external URLs.
//! - Local Only enforced strictly: BYOK requests are refused when Local Only is on.
//! - Never fakes remote generation for `fleet` or `byok`.
//! - Redacts prompts via `sandbox::redact_persisted` + delimiter-aware token scrubbing.
//! - Rejects path traversal and symlinks on image IDs, directory, and file paths.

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
use std::path::{Component, Path as FsPath, PathBuf};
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageRecord {
    pub id: String,
    pub prompt: String,
    pub aspect: String,
    pub width: u32,
    pub height: u32,
    pub backend: String,
    pub model_id: String,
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
    #[allow(dead_code)]
    pub model_id: Option<String>,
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
                model_id TEXT NOT NULL,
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

/// Compute a safe file path inside `images_dir` for `<id>.svg`, rejecting traversal.
pub fn safe_image_file_path(images_dir: &FsPath, id: &str) -> Result<PathBuf, &'static str> {
    if !is_safe_id(id) {
        return Err("Invalid image id.");
    }
    let file_name = format!("{id}.svg");
    let candidate = PathBuf::from(&file_name);
    let mut comps = candidate.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => return Err("Invalid image file path."),
    }
    Ok(images_dir.join(file_name))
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

/// Enforce Local Only and avoid faking remote generation for `fleet` or `byok`.
pub fn check_create_backend(
    backend: &str,
    local_only: bool,
) -> Result<(), (StatusCode, &'static str, &'static str)> {
    if backend == "byok" && local_only {
        return Err((
            StatusCode::CONFLICT,
            "local_only",
            "Local Only is on, so BYOK image generation is blocked.",
        ));
    }
    if backend == "byok" {
        return Err((
            StatusCode::CONFLICT,
            "backend_unavailable",
            "No remote BYOK image backend is configured on this gateway yet. Switch to Local to generate offline.",
        ));
    }
    if backend == "fleet" {
        return Err((
            StatusCode::CONFLICT,
            "backend_unavailable",
            "No fleet image server is configured yet. Switch to Local to generate offline.",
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
        return Err("Enter a prompt first.".into());
    }
    if trimmed.chars().count() > MAX_PROMPT_CHARS {
        return Err(format!("Prompt must be {MAX_PROMPT_CHARS} characters or fewer."));
    }
    let clean = redact_delimited_secrets(trimmed);
    let changed = usize::from(clean != trimmed);
    Ok((clean, changed))
}

/// Non-cryptographic deterministic FNV-1a 64-bit hash for local SVG artwork layout.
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

/// Deterministic, 100% offline SVG canvas generator. No external resources or scripts.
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
    let title = xml_escape(&format!("Local canvas ({norm_aspect}, {style}): {prompt}"));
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
<text x="{tx}" y="{meta_y}" font-family="ui-monospace, SFMono-Regular, Menlo, monospace" font-size="10" fill="{fg}" opacity="0.72">local canvas · {norm_aspect} · {style} · id {seed_short}</text>
</svg>"##,
        tx = pad + 8,
        seed_short = seed & 0xffff_ffff,
    );

    (w, h, svg)
}

pub fn starter_templates() -> Vec<PromptTemplate> {
    vec![
        PromptTemplate {
            id: "tpl-wireframe".into(),
            title: "App wireframe card".into(),
            category: "Design".into(),
            prompt: "Clean mobile dashboard wireframe with rounded cards and calm spacing".into(),
            aspect: "3:4".into(),
            style: "blueprint".into(),
            source: "local-starter".into(),
        },
        PromptTemplate {
            id: "tpl-arch".into(),
            title: "System diagram".into(),
            category: "Engineering".into(),
            prompt: "Local-first architecture block diagram connecting phone, gateway, and SQLite".into(),
            aspect: "16:9".into(),
            style: "diagram".into(),
            source: "local-starter".into(),
        },
        PromptTemplate {
            id: "tpl-poster".into(),
            title: "Minimalist poster".into(),
            category: "Visual".into(),
            prompt: "Geometric Bauhaus poster in warm terracotta and slate tones".into(),
            aspect: "3:4".into(),
            style: "poster".into(),
            source: "local-starter".into(),
        },
        PromptTemplate {
            id: "tpl-aurora".into(),
            title: "Calm wallpaper".into(),
            category: "Visual".into(),
            prompt: "Soft layered aurora gradient wallpaper for dark mode phone screen".into(),
            aspect: "3:4".into(),
            style: "aurora".into(),
            source: "local-starter".into(),
        },
        PromptTemplate {
            id: "tpl-icon".into(),
            title: "Square icon draft".into(),
            category: "Design".into(),
            prompt: "Simple rounded square app icon with balanced concentric circles".into(),
            aspect: "1:1".into(),
            style: "minimal".into(),
            source: "local-starter".into(),
        },
        PromptTemplate {
            id: "tpl-deck".into(),
            title: "Slide cover".into(),
            category: "Notes".into(),
            prompt: "Minimalist presentation cover slide with clean grid lines and soft contrast".into(),
            aspect: "16:9".into(),
            style: "blueprint".into(),
            source: "local-starter".into(),
        },
    ]
}

fn images_dir(state: &AppState) -> PathBuf {
    state.config.data_dir.join("images")
}

fn persist_svg_file(dir: &FsPath, id: &str, svg: &str) -> Result<u64, String> {
    let path = safe_image_file_path(dir, id).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create images folder: {e}"))?;
    let dir_meta =
        std::fs::symlink_metadata(dir).map_err(|e| format!("Could not inspect images folder: {e}"))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err("Images folder must be a real directory, not a symlink.".into());
    }
    if let Ok(file_meta) = std::fs::symlink_metadata(&path) {
        if file_meta.file_type().is_symlink() {
            return Err("Refusing to overwrite a symlink inside images folder.".into());
        }
    }
    std::fs::write(&path, svg.as_bytes()).map_err(|e| format!("Could not write image file: {e}"))?;
    Ok(svg.len() as u64)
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
                rec.model_id,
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
        model_id: r.get(6)?,
        style: r.get(7)?,
        cost_usd: r.get(8)?,
        cost_label: r.get(9)?,
        status: r.get(10)?,
        seed: r.get::<_, i64>(11)? as u64,
        version: r.get(12)?,
        parent_id: r.get(13)?,
        bytes: r.get::<_, i64>(14)? as u64,
        svg: r.get(15)?,
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
    })
}

pub fn list_images(db: &Database) -> anyhow::Result<Vec<ImageRecord>> {
    ensure_schema(db)?;
    db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT id, prompt, aspect, width, height, backend, model_id, style,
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
            "SELECT id, prompt, aspect, width, height, backend, model_id, style,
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
    dir: &FsPath,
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
    let id = Uuid::new_v4().to_string();
    let bytes = persist_svg_file(dir, &id, &svg).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let now = Utc::now().to_rfc3339();
    let rec = ImageRecord {
        id,
        prompt,
        aspect: aspect.to_string(),
        width,
        height,
        backend: "local".into(),
        model_id: "local-canvas-v1".into(),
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
    if let Err((status, kind, error)) = check_create_backend(backend, local_only) {
        return (status, Json(json!({ "error": error, "type": kind }))).into_response();
    }

    let dir = images_dir(&state);
    let variant_tag = Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64;
    match create_local_image(
        &state.db,
        &dir,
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
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "Image not found." }))).into_response(),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("Could not read image: {e}") })),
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
    let dir = images_dir(&state);
    let bytes = match persist_svg_file(&dir, &id, &svg) {
        Ok(b) => b,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))).into_response(),
    };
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
        c.execute(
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
        Ok(())
    });
    match res {
        Ok(()) => Json(json!({ "image": updated, "redacted_secrets": redacted })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Could not save image edit: {e}") })),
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
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "Image not found." }))).into_response(),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("Could not read image: {e}") })),
            )
                .into_response()
        }
    };
    let count = body
        .and_then(|Json(r)| r.count)
        .unwrap_or(2)
        .clamp(1, MAX_VARIATIONS);
    let dir = images_dir(&state);
    let base_tag = Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64;
    let mut created = Vec::with_capacity(count);
    for idx in 0..count {
        match create_local_image(
            &state.db,
            &dir,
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
        Ok(0) => (StatusCode::NOT_FOUND, Json(json!({ "error": "Image not found." }))).into_response(),
        Ok(_) => {
            if let Ok(path) = safe_image_file_path(&images_dir(&state), &id) {
                if std::fs::symlink_metadata(&path)
                    .map(|m| !m.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    let _ = std::fs::remove_file(path);
                }
            }
            Json(json!({ "deleted": true, "id": id })).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Could not delete image: {e}") })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_ids() {
        assert!(!is_safe_id(""));
        assert!(!is_safe_id("../secret"));
        assert!(!is_safe_id("a/b"));
        assert!(!is_safe_id("a\\b"));
        assert!(!is_safe_id("foo..bar"));
        assert!(!is_safe_id("foo.svg"));
        assert!(is_safe_id("abc-123_XYZ"));
        let dir = PathBuf::from("C:/tmp/images");
        assert!(safe_image_file_path(&dir, "../escape").is_err());
        assert!(safe_image_file_path(&dir, "valid-id_1").is_ok());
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
    fn local_svg_escapes_markup_strips_control_chars_and_normalizes_style() {
        let (w1, h1, s1) =
            render_local_svg("<script>alert(1)</script>\u{0000}\u{0007} & hills", "16:9", "evil\"onclick=", 42);
        let (w2, h2, s2) =
            render_local_svg("<script>alert(1)</script>\u{0000}\u{0007} & hills", "16:9", "minimal", 42);
        assert_eq!((w1, h1), (768, 432));
        assert_eq!((w2, h2), (768, 432));
        assert_eq!(s1, s2);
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

    #[test]
    fn sqlite_crud_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("img.db")).unwrap();
        let dir = tmp.path().join("images");
        let (created, _) =
            create_local_image(&db, &dir, "calm mountain", Some("4:3"), Some("minimal"), None, 7)
                .unwrap();
        assert_eq!(created.backend, "local");
        assert_eq!(created.cost_label, "$0.00 (local)");
        assert!(dir.join(format!("{}.svg", created.id)).is_file());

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
