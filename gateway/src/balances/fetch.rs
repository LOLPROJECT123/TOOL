//! Asking a provider: when it is allowed, the checks before each request, and
//! the request itself.

use super::parse::{self, Parsed, BAD_FORMAT};
use super::store::{self, Answer, Outcome, Row};
use super::{Amount, Provider, EVERY_SECS, REFRESH_SECS};
use crate::api::AppState;
use crate::db::Database;
use crate::egress::{check_egress, EgressCheckRequest};
use std::sync::Arc;
use std::time::Duration;

/// Longest a request may take.
const TIMEOUT: Duration = Duration::from_secs(10);
/// Largest answer read.
const MAX_BODY: usize = 64 * 1024;
/// Longest a provider's Retry-After is obeyed.
const MAX_RETRY_AFTER: i64 = 24 * 3600;

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// One per gateway.
#[derive(Clone)]
pub struct Engine {
    pub clock: Clock,
    pub timeout: Duration,
    /// One round of asking per provider at a time.
    locks: Arc<[tokio::sync::Mutex<()>; 3]>,
    /// Tests send to a stand-in on this computer. A release build has no way to.
    #[cfg(test)]
    pub stand_in: Option<String>,
    /// Runs just before the checks in front of a request.
    #[cfg(test)]
    pub before_send: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for Engine {
    fn default() -> Self {
        Engine {
            clock: Arc::new(|| chrono::Utc::now().timestamp()),
            timeout: TIMEOUT,
            locks: Arc::default(),
            #[cfg(test)]
            stand_in: None,
            #[cfg(test)]
            before_send: None,
        }
    }
}

/// Why a request was not made, or what it gave.
pub enum Round {
    /// Turned off, asked too recently, stopped, or no key.
    NotAsked,
    LocalOnly,
    Asked,
}

/// Why one request gave nothing to read.
enum Failed {
    /// Nothing was sent.
    LocalOnly,
    Held(String),
    /// 401: the key is not accepted.
    Unauthorized,
    /// 403: the key may not read this.
    Forbidden,
    Limited(Option<i64>),
    Other(String),
}

/// Why nothing may be sent, if so: the gateway lock, or a privacy level of the
/// caller's chat that does not allow the internet. A chat that cannot be found
/// or read counts as Local Only.
pub fn refused(db: &Database, session: Option<&str>) -> Option<crate::privacy::Cause> {
    let class = match session {
        None => return crate::privacy::held_by(db),
        Some(id) => match db.get_session(id) {
            Ok(Some(s)) => s.privacy_class,
            _ => return Some(crate::privacy::held_by(db).unwrap_or(crate::privacy::Cause::UnreadableChat)),
        },
    };
    let own = crate::privacy::stricter(crate::privacy::API_OK, &class);
    let class = crate::privacy::effective(db, &[&class]);
    if crate::privacy::may_send(&class, crate::providers::Destination::Internet, false) {
        return None;
    }
    // Airplane Mode is named only where the chat alone would allow this.
    Some(crate::privacy::cause(db, crate::privacy::Of::Chat, own, own != crate::privacy::API_OK))
}

/// What is said where `refused` gives `cause`.
pub fn words(cause: crate::privacy::Cause) -> String {
    crate::privacy::sentence(cause, "nothing is sent", "ask for balances")
}

/// The fixed address of one question.
pub fn url(p: Provider, path: &str) -> String {
    format!("https://{}{}", p.host(), path)
}

/// Asked too recently, or told to wait.
fn too_soon(row: &Row, now: i64, manual: bool) -> bool {
    let min = if manual { REFRESH_SECS } else { EVERY_SECS };
    // A wait further off than any TOOL accepts means the clock moved.
    row.retry_until.is_some_and(|t| now < t && t - now <= MAX_RETRY_AFTER)
        || row.last_attempt.is_some_and(|t| (now - t).abs() < min)
}

impl Engine {
    /// The checks every request passes, in front of the send.
    fn check(&self, state: &AppState, p: Provider, generation: i64, session: Option<&str>, url: &str) -> Result<(), Failed> {
        let held = |m: &str| Failed::Held(m.to_string());
        crate::providers::validate_endpoint(p.id(), url, false).map_err(|_| held("The address was refused."))?;
        let egress = check_egress(
            &state.db,
            &EgressCheckRequest {
                session_id: "provider_balances".into(),
                agent_or_model: "provider_balances".into(),
                destination: url.into(),
                payload_preview: String::new(),
                allowlist: vec![p.host().into()],
                airplane_mode: crate::privacy::airplane_on(&state.db),
            },
        );
        if !egress.is_ok_and(|e| e.allowed) {
            return Err(held("The outgoing-connection check refused the request."));
        }
        #[cfg(test)]
        if let Some(hook) = &self.before_send {
            hook();
        }
        let row = store::load(&state.db, p).map_err(|_| held("TOOL could not read the setting."))?;
        if !row.enabled || row.generation != generation {
            return Err(held("The setting or the key changed."));
        }
        // Last, so nothing comes between it and the send.
        if refused(&state.db, session).is_some() {
            return Err(Failed::LocalOnly);
        }
        Ok(())
    }

    async fn get(&self, state: &AppState, p: Provider, generation: i64, session: Option<&str>, path: &str) -> Result<String, Failed> {
        let real = url(p, path);
        #[cfg(not(test))]
        let target = real.clone();
        #[cfg(test)]
        let target = match &self.stand_in {
            Some(base) => format!("{}/{}{}", base, p.id(), path),
            // A test never reaches a real provider.
            None => return Err(Failed::Held("No stand-in in this test.".into())),
        };
        // No proxy and no redirects: the key goes to the fixed host or nowhere.
        let client = crate::providers::net::route(&target)
            .await
            .and_then(|route| route.client(self.timeout))
            .map_err(|_| Failed::Other("TOOL could not set up the request.".into()))?;
        let Some(key) = state.vault.stored_key(p.id()) else {
            return Err(Failed::Held("No key stored.".into()));
        };
        let request = client.get(&target).bearer_auth(key.trim());
        self.check(state, p, generation, session, &real)?;
        // Errors are replaced by fixed words: nothing from the request is kept.
        let unreachable = |e: reqwest::Error| {
            let what = if e.is_timeout() { "did not answer in time" } else { "could not be reached" };
            Failed::Other(format!("{} {what}.", p.name()))
        };
        let mut response = request.send().await.map_err(unreachable)?;
        // Its own words are about an address the owner entered; these hosts are fixed.
        crate::providers::net::refuse_redirect(p.name(), &response, "")
            .map_err(|_| Failed::Other(format!("{} sent TOOL elsewhere. TOOL does not follow.", p.name())))?;
        let status = response.status().as_u16();
        match status {
            200 => {}
            401 => return Err(Failed::Unauthorized),
            403 => return Err(Failed::Forbidden),
            s if s == 429 || (s == 503 && response.headers().contains_key("retry-after")) => {
                let wait = response.headers().get("retry-after").and_then(|v| v.to_str().ok());
                return Err(Failed::Limited(wait.and_then(|v| retry_after(v, (self.clock)()))));
            }
            _ => return Err(Failed::Other(format!("{} answered with error {status}.", p.name()))),
        }
        let too_big = || Failed::Other("The answer was too large to read.".into());
        if response.content_length().is_some_and(|n| n > MAX_BODY as u64) {
            return Err(too_big());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(too_big());
            }
            body.extend_from_slice(&chunk);
        }
        String::from_utf8(body).map_err(|_| Failed::Other(BAD_FORMAT.into()))
    }

    async fn json(&self, state: &AppState, p: Provider, generation: i64, session: Option<&str>, path: &str) -> Result<serde_json::Value, Failed> {
        let text = self.get(state, p, generation, session, path).await?;
        parse::read_json(&text).ok_or_else(|| Failed::Other(BAD_FORMAT.into()))
    }

    /// Ask `p` if its setting, its limits and Local Only allow it now.
    pub async fn refresh(&self, state: &AppState, p: Provider, manual: bool, session: Option<&str>, actor: &str) -> anyhow::Result<Round> {
        let _one = self.locks[p as usize].lock().await;
        let row = store::load(&state.db, p)?;
        let now = (self.clock)();
        if !row.enabled || row.stopped.is_some() || too_soon(&row, now, manual) || state.vault.stored_key(p.id()).is_none() {
            return Ok(Round::NotAsked);
        }
        if refused(&state.db, session).is_some() {
            return Ok(Round::LocalOnly);
        }
        // Written first, so a request cut short still counts.
        store::set_attempt(&state.db, p, Some(now))?;
        let result = match p {
            Provider::OpenRouter => self.openrouter(state, &row, session).await,
            _ => self.single(state, p, row.generation, session).await,
        };
        let outcome = match result {
            Ok(o) => o,
            Err(Failed::LocalOnly) => return Ok(Round::LocalOnly),
            Err(failed) => failure(p, failed, now),
        };
        store::record(&state.db, p, row.generation, &outcome)?;
        if let Some(why) = &outcome.stopped {
            super::routes::audit(state, actor, p, "ask", "denied", why);
        }
        Ok(Round::Asked)
    }

    async fn single(&self, state: &AppState, p: Provider, generation: i64, session: Option<&str>) -> Result<Outcome, Failed> {
        let parsed: Option<Parsed> = match p {
            Provider::DeepSeek => parse::deepseek(&self.json(state, p, generation, session, "/user/balance").await?),
            _ => parse::ollama(&self.json(state, p, generation, session, "/api/balance").await?),
        };
        let parsed = parsed.ok_or_else(|| Failed::Other(BAD_FORMAT.into()))?;
        Ok(answered(parsed.amounts, parsed.note, (self.clock)()))
    }

    /// The account's credits, then this key's own limit. A key that may not
    /// read the account is not asked for it again.
    async fn openrouter(&self, state: &AppState, row: &Row, session: Option<&str>) -> Result<Outcome, Failed> {
        let p = Provider::OpenRouter;
        let bad = || Failed::Other(BAD_FORMAT.into());
        let mut amounts: Vec<Amount> = Vec::new();
        let mut denied = row.account_denied;
        let mut account_problem = None;
        if !denied {
            match self.json(state, p, row.generation, session, "/api/v1/credits").await {
                Ok(v) => amounts = parse::openrouter_credits(&v).ok_or_else(bad)?,
                Err(Failed::Forbidden) => {
                    denied = true;
                    // Kept at once, whatever the next question gives.
                    store::deny_account(&state.db, p, row.generation)
                        .map_err(|_| Failed::Other("TOOL could not keep its records.".into()))?;
                }
                Err(Failed::Other(why)) => account_problem = Some(why),
                Err(e) => return Err(e),
            }
        }
        let limit = match self.json(state, p, row.generation, session, "/api/v1/key").await {
            Ok(v) => parse::openrouter_key(&v).ok_or_else(bad),
            Err(e) => Err(e),
        };
        match limit {
            Ok(Some(a)) => amounts.push(a),
            Ok(None) => {}
            Err(Failed::Other(why)) if !amounts.is_empty() => {
                amounts.push(parse::unknown("left on this key's limit", "USD", &why))
            }
            Err(e) => return Err(e),
        }
        // Say what is missing rather than leave the figure out.
        if let Some(why) = account_problem.as_deref().filter(|_| !amounts.is_empty()) {
            amounts.insert(0, parse::unknown("account credits left", "USD", why));
        }
        if amounts.is_empty() {
            if denied {
                return Ok(Outcome {
                    stopped: Some("OpenRouter does not let this key read the balance. TOOL stopped asking.".into()),
                    account_denied: true,
                    ..Outcome::default()
                });
            }
            return Err(Failed::Other(account_problem.unwrap_or_else(|| BAD_FORMAT.into())));
        }
        let note = denied.then(|| "This key may not read the account's credits, so only its own limit is shown.".into());
        let mut outcome = answered(amounts, note, (self.clock)());
        outcome.account_denied = denied;
        Ok(outcome)
    }
}

/// An answer with nothing readable in it does not replace the last one.
fn answered(mut amounts: Vec<Amount>, note: Option<String>, at: i64) -> Outcome {
    if amounts.iter().all(|a| a.kind == "unknown") {
        let why = amounts.first().and_then(|a| a.reason.clone()).unwrap_or_else(|| BAD_FORMAT.into());
        return Outcome { problem: Some(why), ..Outcome::default() };
    }
    let measured_at = super::routes::rfc3339(at);
    for a in amounts.iter_mut().filter(|a| a.kind != "unknown") {
        a.source = Some("provider reported".into());
        a.measured_at = Some(measured_at.clone());
    }
    Outcome { answer: Some(Answer { amounts, measured_at: at, note }), ..Outcome::default() }
}

fn failure(p: Provider, failed: Failed, now: i64) -> Outcome {
    let stop = |m: String| Outcome { stopped: Some(m), ..Outcome::default() };
    let problem = |m: String| Outcome { problem: Some(m), ..Outcome::default() };
    match failed {
        Failed::Unauthorized => stop(format!("{} did not accept the key. TOOL stopped asking.", p.name())),
        Failed::Forbidden => stop(format!(
            "{} does not let this key read the balance (or the account is suspended). TOOL stopped asking.",
            p.name()
        )),
        Failed::Limited(wait) => Outcome {
            problem: Some(format!("{} asked TOOL to wait before asking again.", p.name())),
            retry_until: wait.map(|w| now + w),
            ..Outcome::default()
        },
        Failed::Held(m) | Failed::Other(m) => problem(m),
        Failed::LocalOnly => Outcome::default(),
    }
}

/// Retry-After: a number of seconds, or a date.
fn retry_after(value: &str, now: i64) -> Option<i64> {
    let value = value.trim();
    let secs = match value.parse::<i64>() {
        Ok(n) => n,
        // A number too large to hold.
        Err(_) if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => MAX_RETRY_AFTER,
        Err(_) => chrono::DateTime::parse_from_rfc2822(value).ok()?.timestamp() - now,
    };
    Some(secs.clamp(0, MAX_RETRY_AFTER))
}
