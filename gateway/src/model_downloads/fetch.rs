//! Requests to Hugging Face: what is checked before each one, redirects
//! followed by hand, and the watch that stops a request under way.

use super::names::{disk_space, Space};
use crate::api::AppState;
use crate::egress::cred_proxy::net::{allowed_addrs, CheckedUrl, Resolve};
use crate::egress::{check_egress, EgressCheckRequest};
use reqwest::Url;
use std::collections::HashSet;
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const HUB: &str = "huggingface.co";
const MAX_REDIRECTS: usize = 5;
/// How often a request under way is looked at.
pub const TICK: Duration = Duration::from_millis(200);
const LOOK_UP: Duration = Duration::from_secs(10);
/// Longest a silent server is waited for.
pub const IDLE: Duration = Duration::from_secs(60);

/// What is said where a switch holds the downloads.
pub fn held_words(cause: crate::privacy::Cause) -> String {
    crate::privacy::sentence(cause, "TOOL downloads nothing", "download")
}

#[cfg(test)]
pub fn airplane_words() -> String {
    held_words(crate::privacy::Cause::Airplane { unreadable: false })
}

#[cfg(test)]
pub fn local_only_words() -> String {
    held_words(crate::privacy::Cause::Setting { unreadable: false, airplane_too: false, own_too: None })
}

pub const NO_ANSWER: &str = "Hugging Face did not answer in time.";
pub const UNREACHABLE: &str = "Hugging Face could not be reached.";
pub const BAD_ADDRESS: &str = "Hugging Face sent TOOL to an address it does not use.";

/// Why something stopped. The words are fixed: nothing from outside is in them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stop {
    /// Local Only or Airplane Mode.
    Blocked(crate::privacy::Cause),
    Cancelled,
    /// May work when tried again. The partial file is kept.
    Pause(&'static str),
    /// Refused. The partial file is kept.
    Fail(&'static str),
    /// What arrived cannot be right. The partial file is removed.
    Discard(&'static str),
}

/// The one transfer that may run.
pub struct Active {
    pub id: String,
    pub cancel: Arc<AtomicBool>,
    /// Becomes true, or its sender goes, when nothing of it runs any more.
    pub done: tokio::sync::watch::Receiver<bool>,
}

pub type Slot = Arc<Mutex<Option<Active>>>;

/// What TOOL's own llama.cpp server holds now.
#[derive(Debug, Clone, PartialEq)]
pub enum Serving {
    /// No server is starting or running.
    Nothing,
    /// The model file, as `engine_host::model_id_of` names it. `None`: a
    /// server starts or runs, and which file it has is not known.
    Model(Option<String>),
}

pub fn serving(engine: &Engine) -> Serving {
    #[cfg(test)]
    if let Some(said) = &engine.serving {
        return said.clone();
    }
    #[cfg(not(test))]
    let _ = engine;
    match crate::engine_host::holding(None) {
        None => Serving::Nothing,
        Some(file) => Serving::Model(file),
    }
}

type Disk = Arc<dyn Fn(&Path) -> Option<Space> + Send + Sync>;

/// One per gateway.
#[derive(Clone)]
pub struct Engine {
    pub slot: Slot,
    /// Downloads that have their name and whose SHA-256 is being recorded.
    pub recording: Arc<Mutex<HashSet<String>>>,
    pub resolver: Arc<dyn Resolve>,
    pub disk: Disk,
    /// How often the free space is looked at while a file arrives.
    pub space_every: Duration,
    /// Tests send to a stand-in on this computer. A release build has no way to.
    #[cfg(test)]
    pub stand_in: Option<String>,
    /// Runs when the whole file has arrived, before it is checked.
    #[cfg(test)]
    pub before_check: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Runs before the SHA-256 of a named file is recorded.
    #[cfg(test)]
    pub before_record: Option<Arc<dyn Fn() + Send + Sync>>,
    /// What the server is said to hold, instead of asking it.
    #[cfg(test)]
    pub serving: Option<Serving>,
}

impl Default for Engine {
    fn default() -> Self {
        Engine {
            slot: Slot::default(),
            recording: Arc::default(),
            #[cfg(not(test))]
            resolver: crate::egress::cred_proxy::net::resolver(),
            // A test never looks up a real name.
            #[cfg(test)]
            resolver: Arc::new(NoNames),
            disk: Arc::new(disk_space),
            #[cfg(not(test))]
            space_every: Duration::from_secs(2),
            // With every piece, so a small file is enough.
            #[cfg(test)]
            space_every: Duration::ZERO,
            #[cfg(test)]
            stand_in: None,
            #[cfg(test)]
            before_check: None,
            #[cfg(test)]
            before_record: None,
            #[cfg(test)]
            serving: None,
        }
    }
}

#[cfg(test)]
struct NoNames;

#[cfg(test)]
impl Resolve for NoNames {
    fn lookup(&self, _: &str, _: u16) -> std::io::Result<Vec<std::net::IpAddr>> {
        Err(std::io::ErrorKind::NotFound.into())
    }
}

#[cfg(test)]
struct NoDns;

#[cfg(test)]
impl reqwest::dns::Resolve for NoDns {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(std::future::ready(Err("a test looks up no name".into())))
    }
}

/// Why nothing may be sent or received now.
pub fn blocked(state: &AppState) -> Option<crate::privacy::Cause> {
    crate::privacy::held_by(&state.db)
}

/// Asked again and again while something is under way.
pub fn interrupted(state: &AppState, cancel: &AtomicBool) -> Result<(), Stop> {
    if cancel.load(Ordering::SeqCst) {
        return Err(Stop::Cancelled);
    }
    if let Some(why) = blocked(state) {
        return Err(Stop::Blocked(why));
    }
    Ok(())
}

/// Wait for `work`, ending it on cancel, Local Only or after `limit`.
pub async fn watch<F: Future>(state: &AppState, cancel: &AtomicBool, limit: Duration, work: F) -> Result<F::Output, Stop> {
    tokio::pin!(work);
    let start = Instant::now();
    loop {
        tokio::select! {
            out = &mut work => return Ok(out),
            _ = tokio::time::sleep(TICK) => {}
        }
        interrupted(state, cancel)?;
        if start.elapsed() >= limit {
            return Err(Stop::Pause(NO_ANSWER));
        }
    }
}

/// https to `huggingface.co` or a host under it or under `hf.co`, with no
/// port and no login in the address. Gives the host.
pub fn allowed_host(url: &Url) -> Option<String> {
    if url.scheme() != "https" || url.port().is_some() || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    (host == HUB || host.ends_with(".huggingface.co") || host.ends_with(".hf.co")).then(|| host.to_string())
}

/// `https://huggingface.co/<segments>`
pub fn hub_url(segments: &[&str]) -> Url {
    let mut url = Url::parse("https://huggingface.co/").expect("a fixed address");
    url.path_segments_mut().expect("has a path").pop_if_empty().extend(segments);
    url
}

impl Engine {
    /// Everything checked before one request. Gives the addresses the
    /// connection may go to.
    async fn gate(&self, state: &AppState, cancel: &AtomicBool, url: &Url, preview: &str) -> Result<(String, Vec<SocketAddr>), Stop> {
        // First, so that not even the name is looked up.
        if let Some(why) = blocked(state) {
            return Err(Stop::Blocked(why));
        }
        let host = allowed_host(url).ok_or(Stop::Fail(BAD_ADDRESS))?;
        let checked = CheckedUrl {
            url: url.clone(),
            host_port: host.clone(),
            host: host.clone(),
            port: 443,
            path: url.path().to_string(),
            query: None,
        };
        let resolver = self.resolver.clone();
        let look_up = tokio::task::spawn_blocking(move || allowed_addrs(&checked, &*resolver, 0));
        let addresses = watch(state, cancel, LOOK_UP, look_up)
            .await?
            .ok()
            .and_then(Result::ok)
            .ok_or(Stop::Pause("The server's address could not be looked up, or it is not a public address."))?;
        // The query is left out: it holds search words or a signature.
        let egress = check_egress(
            &state.db,
            &EgressCheckRequest {
                session_id: "model_downloads".into(),
                agent_or_model: "model_downloads".into(),
                destination: format!("https://{host}{}", url.path()),
                payload_preview: preview.into(),
                allowlist: vec![host.clone()],
                airplane_mode: crate::privacy::airplane_on(&state.db),
            },
        );
        if !egress.is_ok_and(|e| e.allowed) {
            return Err(Stop::Fail("The outgoing-connection check refused the request."));
        }
        Ok((host, addresses))
    }

    /// One GET, following at most 5 redirects, each checked like the first.
    /// No cookies, no login, no proxy. `from` asks for the rest of a file.
    pub async fn get(
        &self,
        state: &AppState,
        cancel: &AtomicBool,
        mut url: Url,
        from: Option<u64>,
        preview: &str,
    ) -> Result<reqwest::Response, Stop> {
        for _ in 0..=MAX_REDIRECTS {
            let (host, addresses) = self.gate(state, cancel, &url, preview).await?;
            let builder = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .user_agent("TOOL");
            // The connection goes to the addresses that were checked.
            #[cfg(not(test))]
            let builder = builder.resolve_to_addrs(&host, &addresses).https_only(true);
            // A test's client can look up no name at all, whatever it is told to open.
            #[cfg(test)]
            let builder = {
                let _ = addresses;
                builder.dns_resolver(Arc::new(NoDns))
            };
            let client = builder.build().map_err(|_| Stop::Pause("TOOL could not set up the request."))?;
            #[cfg(not(test))]
            let target = url.clone();
            #[cfg(test)]
            let target = match &self.stand_in {
                Some(base) => {
                    let query = url.query().map(|q| format!("?{q}")).unwrap_or_default();
                    Url::parse(&format!("{base}/{host}{}{query}", url.path())).expect("stand-in address")
                }
                None => return Err(Stop::Fail("No stand-in in this test.")),
            };
            let mut request = client.get(target);
            if let Some(from) = from {
                request = request.header(reqwest::header::RANGE, format!("bytes={from}-"));
            }
            // Building the client takes time, so Local Only and cancel are
            // looked at here, with nothing between this and the send.
            interrupted(state, cancel)?;
            let response = watch(state, cancel, IDLE, request.send()).await?.map_err(|_| Stop::Pause(UNREACHABLE))?;
            if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                return Ok(response);
            }
            url = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|to| url.join(to).ok())
                .ok_or(Stop::Fail(BAD_ADDRESS))?;
        }
        Err(Stop::Fail("Hugging Face redirected TOOL too many times."))
    }
}
