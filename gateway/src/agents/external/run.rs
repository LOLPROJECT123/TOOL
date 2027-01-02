//! The owner's switch for outside agent runs (#31), and the check of a run
//! before it is started: what would run, on what, and why not.
//!
//! Every route here is for the owner only. A check records nothing, starts no
//! outside program, asks no engine and looks up no name; it reads the program
//! the owner named and the project folder's last commit.
//!
//! [`checks`] is the one place that decides whether a run may start, so that
//! a start asks the same questions as the check the owner read.

use crate::agents::channel::Limits;
use crate::api::AppState;
use crate::db::Database;
use crate::principal::{json_error, sha256_hex, OwnerOnly};
use crate::privacy::{API_OK, LOCAL_ONLY};
use crate::sandbox::{active_sandbox_tier, SandboxTierInfo};
use crate::spend::{RunLimits, SpendError};
use crate::worktrees::HeadState;
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// The setting that holds the switch. Off unless it says `true`.
const SWITCH_KEY: &str = "agents.outside_runs";
const SWITCH_AUDIT: &str = "agent_run_switch";
const SWITCH_SESSION: &str = "outside-agent-runs";

const MOST_ARGS: usize = 32;
const MOST_ARG_BYTES: usize = 4 * 1024;
const MOST_NAME_BYTES: usize = 200;
/// The largest program whose content is read for a check.
const MOST_PROGRAM_BYTES: u64 = 512 * 1024 * 1024;
/// The most links followed to reach the program.
const MOST_LINKS: usize = 32;

const OFF: &str = "Outside agent runs are turned off. Turn them on first.";
const UNREADABLE_SWITCH: &str =
    "TOOL could not read the switch for outside agent runs, so they count as off. Turn them on again to save it.";
const NO_SANDBOX: &str = "Not run: this computer has no OS sandbox that confines files and blocks the network, and an outside agent is never run without one.";
const NO_FOLDER: &str = "Not run: there is no project folder yet.";
const NOT_A_REPOSITORY: &str = "Not run: the project folder is not a git repository of its own, so no copy of it can be made. Run `git init` in it and commit.";
const NO_COMMIT: &str =
    "Not run: the project folder has no commit yet, so no copy of it can be made. Commit first.";
const NO_PROGRAM: &str = "Not run: the program was not found.";
const NOT_ABSOLUTE: &str = "Not run: name the program by its full path.";
const ON_A_SHARE: &str =
    "Not run: the program is on a network share or a device path. Copy it to this computer's own disk.";
const TOO_MANY_LINKS: &str = "Not run: the program's path has too many links.";
const TOO_LARGE: &str = "Not run: the program is larger than 512 MiB, so TOOL cannot check its content.";
const NOT_TICKED: &str = "This model costs money and it was not ticked for this run.";
const PAID_OFF: &str = "Paid models are turned off in the model picker, so nothing was run.";
const CHANGED: &str = "Something changed since you checked this run, so nothing was started. Check it again.";
const ONLY_THE_COMMIT: &str = "The program works on a copy of the project's last commit. Uncommitted and ignored files are not in the copy.";

/// What the owner names for a run. A field that is not listed is refused.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ask {
    /// By its full path.
    program: String,
    #[serde(default)]
    args: Vec<String>,
    provider: String,
    model_id: String,
    /// Hold the run to models on this computer.
    local_only: bool,
    /// The owner's tick for a model that costs money, for this run.
    #[serde(default)]
    paid: bool,
    minutes: Option<u64>,
    calls: Option<u32>,
    max_usd: Option<f64>,
}

#[derive(Debug)]
pub(super) struct Refused {
    status: StatusCode,
    code: &'static str,
    message: String,
}

fn refused(status: StatusCode, code: &'static str, message: impl Into<String>) -> Refused {
    Refused { status, code, message: message.into() }
}

fn invalid(message: impl Into<String>) -> Refused {
    refused(StatusCode::BAD_REQUEST, "body", message)
}

fn not_now(code: &'static str, message: impl Into<String>) -> Refused {
    refused(StatusCode::CONFLICT, code, message)
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message, "refused": self.code, "executed": false });
        if self.code == "price" {
            body["price"] = "price unknown".into();
        }
        (self.status, Json(body)).into_response()
    }
}

/// A run that passed every check, as it would be started.
#[derive(Debug)]
pub(super) struct Checked {
    /// Where the named path really leads. This is what is started.
    program: PathBuf,
    folder: PathBuf,
    /// The privacy level in force.
    level: String,
    /// The gateway-wide switch that makes it stricter than asked.
    held_by: Option<&'static str>,
    limits: Limits,
    max_usd: f64,
    /// `None`: the model is not billed.
    price: Option<crate::spend::prices::PriceRow>,
    tier: SandboxTierInfo,
    /// Covers all of the above and the program's content.
    seen: String,
}

/// Whether the switch is on, and whether it could not be read (off then).
fn read_switch(db: &Database) -> (bool, bool) {
    let stored = db.with_conn(|c| {
        let sql = "SELECT value_json FROM settings WHERE key = ?1";
        Ok(c.query_row(sql, [SWITCH_KEY], |r| r.get::<_, String>(0)).optional()?)
    });
    match stored.as_ref().map(|value| value.as_deref()) {
        Ok(None | Some("false")) => (false, false),
        Ok(Some("true")) => (true, false),
        Ok(Some(_)) | Err(_) => (false, true),
    }
}

/// Whether the text names a network share or a device, as Windows reads it.
/// Looks at nothing.
fn names_a_share(path: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let text = path.to_string_lossy().replace('/', r"\");
    let rest = match text.strip_prefix(r"\\") {
        Some(rest) => rest.strip_prefix(r"?\").or_else(|| rest.strip_prefix(r".\")),
        None => match text.strip_prefix(r"\??\") {
            Some(rest) => Some(rest),
            None => return false,
        },
    };
    let drive = |rest: &str| {
        let b = rest.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    };
    !rest.is_some_and(drive)
}

/// The path without the `\\?\` that Windows puts before a drive letter.
fn plain(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(rest) if cfg!(windows) && rest.as_bytes().get(1) == Some(&b':') => rest.into(),
        _ => path,
    }
}

/// Where `named` really leads. Each link's target is read as text and refused
/// if it names a share, before it is followed.
fn resolve(named: &Path) -> Result<PathBuf, Refused> {
    let missing = || not_now("program", NO_PROGRAM);
    let share = || not_now("program", ON_A_SHARE);
    if names_a_share(named) {
        return Err(share());
    }
    if !named.is_absolute() {
        return Err(not_now("program", NOT_ABSOLUTE));
    }
    let mut todo = named.to_path_buf();
    for _ in 0..=MOST_LINKS {
        let parts: Vec<Component> = todo.components().collect();
        let mut done = PathBuf::new();
        let mut led = None;
        for (i, part) in parts.iter().enumerate() {
            match part {
                Component::ParentDir => {
                    done.pop();
                }
                Component::Normal(name) => {
                    done.push(name);
                    let meta = std::fs::symlink_metadata(&done).map_err(|_| missing())?;
                    if meta.file_type().is_symlink() {
                        let target = std::fs::read_link(&done).map_err(|_| missing())?;
                        if names_a_share(&target) {
                            return Err(share());
                        }
                        done.pop();
                        let mut next = done.join(target);
                        next.extend(&parts[i + 1..]);
                        led = Some(next);
                        break;
                    }
                }
                other => done.push(other.as_os_str()),
            }
        }
        match led {
            Some(next) => todo = next,
            None => {
                let real = plain(std::fs::canonicalize(&done).map_err(|_| missing())?);
                // A mapped drive shows as a share only here.
                if names_a_share(&real) {
                    return Err(share());
                }
                return if real.is_file() { Ok(real) } else { Err(missing()) };
            }
        }
    }
    Err(not_now("program", TOO_MANY_LINKS))
}

/// The SHA-256 of the file, its size and when it was changed.
fn content(program: &Path, most: u64) -> Result<(String, u64, Option<u128>), Refused> {
    let missing = || not_now("program", NO_PROGRAM);
    let too_large = || not_now("program", TOO_LARGE);
    let mut file = std::fs::File::open(program).map_err(|_| missing())?;
    let meta = file.metadata().map_err(|_| missing())?;
    if !meta.is_file() {
        return Err(missing());
    }
    if meta.len() > most {
        return Err(too_large());
    }
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let read = file.read(&mut buffer).map_err(|_| missing())?;
        if read == 0 {
            break;
        }
        size += read as u64;
        // It may grow while it is read.
        if size > most {
            return Err(too_large());
        }
        hasher.update(&buffer[..read]);
    }
    let changed = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    let hash = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((hash, size, changed.map(|t| t.as_nanos())))
}

fn check_body(ask: &Ask) -> Result<(), Refused> {
    let text = |value: &str, most: usize| value.len() <= most && !value.contains('\0');
    if !text(&ask.program, MOST_ARG_BYTES) || ask.program.is_empty() {
        return Err(invalid("'program' must be a path of at most 4 KiB with no NUL character."));
    }
    if ask.args.len() > MOST_ARGS || !ask.args.iter().all(|a| text(a, MOST_ARG_BYTES)) {
        return Err(invalid("'args' may hold at most 32 values, each at most 4 KiB with no NUL character."));
    }
    let name = |value: &str| {
        !value.trim().is_empty() && value.len() <= MOST_NAME_BYTES && !value.chars().any(char::is_control)
    };
    if !crate::providers::tool_calls::PROVIDERS.iter().any(|(known, ..)| *known == ask.provider) {
        return Err(invalid("'provider' is not a provider TOOL knows."));
    }
    if ask.provider == "openai_compat" {
        return Err(invalid(
            "A custom server cannot be chosen for a run in this version: a run names no address.",
        ));
    }
    if !name(&ask.model_id) {
        return Err(invalid("'model_id' must name a model."));
    }
    if ask.minutes == Some(0) || ask.calls == Some(0) {
        return Err(invalid("'minutes' and 'calls' must be at least 1, or left out."));
    }
    if ask.max_usd.is_some_and(|usd| !usd.is_finite() || usd < 0.0) {
        return Err(invalid("'max_usd' must be 0 or more, or left out."));
    }
    Ok(())
}

/// The price of a model that costs money, once it may be used for this run.
fn paid_price(state: &AppState, ask: &Ask) -> Result<Option<crate::spend::prices::PriceRow>, Refused> {
    if !crate::spend::is_paid(&ask.provider, None) {
        return Ok(None);
    }
    if !ask.paid {
        return Err(not_now("paid", NOT_TICKED));
    }
    if !crate::model_picker::allow_paid(state) {
        return Err(not_now("paid", PAID_OFF));
    }
    let cap = crate::spend::provider_cap(&ask.provider).map_err(|e| not_now("limit", e.to_string()))?;
    if cap <= 0.0 {
        let var = crate::spend::cap_env_var(&ask.provider);
        let off = SpendError::PaidDisabled { provider: ask.provider.clone(), var };
        return Err(not_now("limit", off.to_string()));
    }
    let found = state
        .db
        .with_conn(|c| crate::spend::prices::lookup(c, &ask.provider, &ask.model_id, chrono::Utc::now()));
    match found {
        Ok(Ok(price)) => Ok(Some(price)),
        Ok(Err(why)) => Err(not_now("price", why.to_string())),
        Err(e) => Err(not_now("price", SpendError::PricesUnreadable(e.to_string()).to_string())),
    }
}

/// Everything that is asked before a run may start, from the switch on.
/// `busy`: why no run can start now. `seen`: what the owner was shown; a
/// run that no longer is that is refused.
pub(super) fn checks(
    state: &AppState,
    ask: &Ask,
    busy: Option<&str>,
    tier: SandboxTierInfo,
    seen: Option<&str>,
) -> Result<Checked, Refused> {
    match read_switch(&state.db) {
        (true, _) => {}
        (false, unreadable) => return Err(not_now("off", if unreadable { UNREADABLE_SWITCH } else { OFF })),
    }
    check_body(ask)?;
    if let Some(why) = busy {
        return Err(not_now("busy", why));
    }
    if !(tier.filesystem_confined && tier.network_isolated) {
        return Err(not_now("sandbox", NO_SANDBOX));
    }

    let workspace = state.config.data_dir.join("workspace");
    if !workspace.is_dir() {
        return Err(not_now("folder", NO_FOLDER));
    }
    // Refuses a network share on Windows.
    let folder = crate::sandbox::pin_dir(&workspace).map_err(|why| not_now("folder", why))?;
    let head = match crate::worktrees::workspace_head(&folder) {
        Ok(HeadState::Commit(head)) => head,
        Ok(HeadState::NotARepo) => return Err(not_now("folder", NOT_A_REPOSITORY)),
        Ok(HeadState::Unborn(_)) => return Err(not_now("folder", NO_COMMIT)),
        Err(why) => return Err(not_now("folder", format!("Not run: {why}."))),
    };

    let program = resolve(Path::new(&ask.program))?;
    let (hash, size, changed) = content(&program, MOST_PROGRAM_BYTES)?;

    // The same questions, in the same words, as for a chat.
    let class = if ask.local_only { LOCAL_ONLY } else { API_OK };
    let (level, _) = crate::privacy::levels(&state.db, &[class]);
    if let Some(no) = crate::providers::privacy_refusal_at(&level, &ask.provider, None) {
        let own = crate::providers::privacy_refusal_at(class, &ask.provider, None);
        let why = crate::privacy::explain(&state.db, no, own).to_string();
        return Err(refused(StatusCode::FORBIDDEN, "privacy", why));
    }
    let held_by = if level == class { None } else { crate::privacy::lock_source(&state.db) };

    let price = paid_price(state, ask)?;

    let owners = RunLimits::from_env().map_err(|e| not_now("limit", e.to_string()))?;
    let calls = Limits::chosen(None, ask.calls, None, None).calls().min(owners.max_steps);
    if calls == 0 {
        return Err(not_now("limit", "HARNESS_RUN_MAX_STEPS is 0, so no model call is allowed."));
    }
    let limits = Limits::chosen(ask.minutes, Some(calls), None, None);
    let max_usd = owners.lowered(ask.max_usd, None).max_usd;

    let now = json!([
        program.to_string_lossy(),
        hash,
        size,
        changed.map(|t| t.to_string()),
        ask.args,
        folder.to_string_lossy(),
        head,
        ask.provider,
        ask.model_id,
        class,
        level,
        ask.paid,
        limits.time().as_secs(),
        limits.calls(),
        limits.tokens(),
        max_usd,
        price,
    ]);
    let now = sha256_hex(&now.to_string());
    if seen.is_some_and(|seen| seen != now) {
        return Err(not_now("changed", CHANGED));
    }
    Ok(Checked { program, folder, level, held_by, limits, max_usd, price, tier, seen: now })
}

fn answer(ask: &Ask, run: &Checked) -> Value {
    let price = run.price.as_ref().map(|p| {
        json!({
            "input_usd_per_million": p.input_per_m,
            "output_usd_per_million": p.output_per_m,
            "source": p.source,
            "expires_on": p.expires_on,
        })
    });
    json!({
        "program": run.program.to_string_lossy(),
        "args": ask.args,
        "folder": run.folder.to_string_lossy(),
        "provider": ask.provider,
        "model_id": ask.model_id,
        "level": run.level,
        "held_by": run.held_by,
        "costs_money": price.is_some(),
        "price": price,
        "limits": {
            "minutes": run.limits.time().as_secs() / 60,
            "calls": run.limits.calls(),
            "tokens": run.limits.tokens(),
            "max_usd": run.max_usd,
        },
        "sandbox": { "platform": run.tier.platform, "tier": run.tier.tier },
        "notes": [ONLY_THE_COMMIT],
        "seen": run.seen,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Switch {
    on: bool,
}

fn switch_body(db: &Database) -> Value {
    let (on, unreadable) = read_switch(db);
    match unreadable {
        true => json!({ "on": on, "unreadable": true, "note": UNREADABLE_SWITCH }),
        false => json!({ "on": on }),
    }
}

/// Turning on needs its audit entry first. Turning off is saved whatever the
/// audit log does.
fn set_switch(db: &Database, actor: &str, on: bool) -> Result<Value, &'static str> {
    const NOT_SAVED: &str = "TOOL could not save the switch.";
    let record = || {
        let (what, said) = if on { ("on", "turned on") } else { ("off", "turned off") };
        db.record_audit(
            SWITCH_SESSION,
            actor,
            SWITCH_AUDIT,
            what,
            "ReadOnly",
            None,
            None,
            what,
            &format!("Outside agent runs were {said}."),
        )
    };
    if on && record().is_err() {
        return Err("TOOL could not write the audit log, so the switch stays off.");
    }
    db.set_setting(SWITCH_KEY, &json!(on), true).map_err(|_| NOT_SAVED)?;
    if !on {
        if let Err(e) = record() {
            tracing::warn!(cause = %e, "The audit log could not record that outside agent runs were turned off.");
            let mut body = switch_body(db);
            body["audit_recorded"] = false.into();
            return Ok(body);
        }
    }
    Ok(switch_body(db))
}

async fn switch_handler(_owner: OwnerOnly, State(state): State<AppState>) -> Response {
    Json(switch_body(&state.db)).into_response()
}

async fn set_switch_handler(
    owner: OwnerOnly,
    State(state): State<AppState>,
    body: Result<Json<Switch>, JsonRejection>,
) -> Response {
    let Json(wanted) = match body {
        Ok(body) => body,
        Err(e) => return invalid(e.body_text()).into_response(),
    };
    match set_switch(&state.db, &owner.0.label(), wanted.on) {
        Ok(body) => Json(body).into_response(),
        Err(why) => json_error(StatusCode::INTERNAL_SERVER_ERROR, why),
    }
}

async fn check_handler(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    body: Result<Json<Ask>, JsonRejection>,
) -> Response {
    let Json(ask) = match body {
        Ok(body) => body,
        Err(e) => return invalid(e.body_text()).into_response(),
    };
    let tier = active_sandbox_tier();
    // It reads the program and runs git on this computer.
    let done = tokio::task::spawn_blocking(move || {
        checks(&state, &ask, None, tier, None).map(|run| answer(&ask, &run))
    });
    match done.await {
        Ok(Ok(body)) => Json(body).into_response(),
        Ok(Err(no)) => no.into_response(),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "TOOL could not check the run."),
    }
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/agents/external/runs/switch", get(switch_handler).put(set_switch_handler))
        .route("/agents/external/runs/check", post(check_handler))
}

#[cfg(test)]
mod tests;
