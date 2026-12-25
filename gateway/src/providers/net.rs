//! How requests to model providers are sent: which addresses a local name
//! may stand for, what a redirect becomes, and how much of an answer is read.

use super::model_origin::Unreachable;
use super::{build_endpoint_client, classify_host, endpoint_client_builder, classify_ip, endpoint_for_display, parse_endpoint, HostClass};
use anyhow::{anyhow, Result};
use futures_util::StreamExt;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::Semaphore;

/// The most of one unstreamed answer that is read. The longest real answers
/// (a few hundred thousand tokens of thinking and text, with signatures) are
/// a few megabytes.
pub const MAX_ANSWER_BYTES: usize = 32 << 20;
/// Only a short message is shown from an error answer.
pub const MAX_ERROR_BYTES: usize = 64 << 10;
/// A streamed answer repeats a few hundred bytes of framing for every token,
/// so it is many times longer than the text it carries.
pub const MAX_STREAM_BYTES: usize = 128 << 20;
/// One line of a stream is one event, far shorter than this.
pub const MAX_STREAM_LINE_BYTES: usize = 4 << 20;
/// More tokens than any request can have.
pub const MAX_TOKENS: i64 = 1_000_000_000;
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
/// Clients kept for reuse, because loading certificates is slow on some Macs.
const MAX_CLIENTS: usize = 32;
/// A bill for one request above this (in USD) is not a bill.
pub const MAX_BILLED_USD: f64 = 1_000_000.0;
/// Name look-ups running at once, for `localhost` names and for the others each.
/// One that hangs keeps a blocking thread until the system gives up, so there
/// can only be this many.
const MAX_LOOK_UPS: usize = 4;

#[cfg(test)]
thread_local! {
    /// A smaller limit for one test's answers and stream lines, so it reaches them with little data.
    pub(crate) static TEST_ANSWER_BYTES: std::cell::Cell<usize> = std::cell::Cell::new(MAX_ANSWER_BYTES);
}

/// `MAX_ANSWER_BYTES`, unless a test set a smaller one.
fn answer_limit() -> usize {
    #[cfg(test)]
    return TEST_ANSWER_BYTES.get();
    #[cfg(not(test))]
    MAX_ANSWER_BYTES
}

/// An answer that was longer than TOOL reads.
fn too_long(provider: &str) -> anyhow::Error {
    anyhow!(
        "The answer from {provider} is longer than {} MB, the most TOOL reads, so it was stopped.",
        MAX_ANSWER_BYTES >> 20
    )
}

/// A redirect is not an answer and is never followed. The message names the
/// provider and the host it pointed to, never a path or query.
pub fn refuse_redirect(provider: &str, response: &reqwest::Response, api_key: &str) -> Result<()> {
    if !response.status().is_redirection() {
        return Ok(());
    }
    let key = api_key.trim().to_ascii_lowercase();
    let host = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|to| response.url().join(to).ok())
        .map(|to| endpoint_for_display(to.as_str()))
        // A host name can be made to carry the key back.
        .filter(|shown| shown.len() <= 200 && (key.is_empty() || !shown.to_ascii_lowercase().contains(&key)))
        .unwrap_or_else(|| "another address".into());
    // Claude and Gemini have a fixed address: there is nothing to enter.
    let next = if matches!(provider, "claude" | "gemini") {
        "so the request was stopped"
    } else {
        "so enter the final address in Settings"
    };
    Err(anyhow!("{provider} answered with a redirect to {host}. TOOL does not follow redirects, {next}."))
}

/// The answer as JSON, read up to its limit. An error answer that is too long
/// or is not JSON reads as `null`, so the status is still reported.
pub async fn read_json(provider: &str, mut response: reqwest::Response) -> Result<serde_json::Value> {
    let ok = response.status().is_success();
    let limit = if ok { answer_limit() } else { MAX_ERROR_BYTES };
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(reqwest::Error::without_url)? {
        if chunk.len() > limit - body.len() {
            return if ok { Err(too_long(provider)) } else { Ok(serde_json::Value::Null) };
        }
        body.extend_from_slice(&chunk);
    }
    match serde_json::from_slice(&body) {
        Ok(json) => Ok(json),
        Err(_) if !ok => Ok(serde_json::Value::Null),
        Err(_) => Err(anyhow!("The answer from {provider} could not be read.")),
    }
}

/// The same answer with a stream that ends at its limits. What arrived before
/// is kept and the reply is marked as cut off, like one that reached its
/// length limit.
pub fn limit_stream(response: reqwest::Response, line_max: usize, total_max: usize) -> reqwest::Response {
    const CUT_OFF: &[u8] =
        b"\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n";
    #[cfg(test)]
    let line_max = line_max.min(TEST_ANSWER_BYTES.get());
    let status = response.status();
    let start = (Some(Box::pin(response.bytes_stream())), 0usize, 0usize);
    let limited = futures_util::stream::unfold(start, move |(stream, mut total, mut line)| async move {
        let mut stream = stream?;
        let chunk = match stream.next().await? {
            Ok(chunk) => chunk,
            Err(e) => return Some((Err(e), (None, total, line))),
        };
        total = total.saturating_add(chunk.len());
        let mut over = total > total_max;
        for (i, part) in chunk.split(|b| *b == b'\n').enumerate() {
            line = if i == 0 { line.saturating_add(part.len()) } else { part.len() };
            over |= line > line_max;
        }
        Some(if over {
            (Ok(CUT_OFF.to_vec()), (None, total, line))
        } else {
            (Ok(chunk.to_vec()), (Some(stream), total, line))
        })
    });
    let mut out = axum::http::Response::new(reqwest::Body::wrap_stream(limited));
    *out.status_mut() = status;
    out.into()
}

/// Where one request goes. For a `localhost` or `.local` name the addresses
/// were looked up and checked, and the connection goes to exactly those.
#[derive(Debug, Clone)]
pub struct Route {
    https: bool,
    pin: Option<(String, Vec<SocketAddr>)>,
}

/// Which addresses a local name may stand for.
fn allowed(name: &str, ip: IpAddr) -> bool {
    let class = classify_ip(ip);
    if is_localhost(name) {
        return class == HostClass::Loopback;
    }
    matches!(class, HostClass::Loopback | HostClass::PrivateLan | HostClass::Mesh)
}

fn resolve(host: &str) -> std::io::Result<Vec<IpAddr>> {
    #[cfg(test)]
    if let Some(answer) = test_names::answer(host) {
        return Ok(answer);
    }
    Ok(std::net::ToSocketAddrs::to_socket_addrs(&(host, 0))?.map(|a| a.ip()).collect())
}

/// Run a blocking look-up on a blocking thread, within `limit` and holding one
/// of `slots` until it really returns.
pub(crate) async fn bounded_look_up<T: Send + 'static>(
    slots: Arc<Semaphore>,
    limit: Duration,
    look_up: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T> {
    let done = tokio::time::timeout(limit, async move {
        let slot = slots.acquire_owned().await.map_err(|_| Unreachable)?;
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            look_up()
        })
        .await
        .map_err(|_| Unreachable)?
        .map_err(|_| Unreachable)
    })
    .await
    .map_err(|_| Unreachable)?;
    Ok(done?)
}

/// `localhost` and `*.localhost`, which stand for this computer only.
fn is_localhost(host: &str) -> bool {
    let name = host.trim_end_matches('.');
    name == "localhost" || name.ends_with(".localhost")
}

/// The places look-ups wait for. `localhost` names have their own, so that
/// other names that hang cannot hold up an engine on this computer.
pub(crate) struct Places {
    localhost: Arc<Semaphore>,
    others: Arc<Semaphore>,
}

impl Places {
    pub(crate) fn new(each: usize) -> Self {
        Places { localhost: Arc::new(Semaphore::new(each)), others: Arc::new(Semaphore::new(each)) }
    }

    pub(crate) fn for_host(&self, host: &str) -> Arc<Semaphore> {
        if is_localhost(host) { self.localhost.clone() } else { self.others.clone() }
    }
}

async fn look_up(host: &str) -> Result<Vec<IpAddr>> {
    static PLACES: OnceLock<Places> = OnceLock::new();
    let slots = PLACES.get_or_init(|| Places::new(MAX_LOOK_UPS)).for_host(host);
    let host = host.to_string();
    bounded_look_up(slots, RESOLVE_TIMEOUT, move || resolve(&host)).await
}

/// The route to `endpoint`, looked up right before sending.
pub async fn route(endpoint: &str) -> Result<Route> {
    let url = parse_endpoint(endpoint)?;
    let https = url.scheme() == "https";
    let host = url.host_str().unwrap_or_default();
    let local_name = classify_host(host) == HostClass::LocalName;
    // Lets a test reach a stand-in under a name that counts as the internet.
    #[cfg(test)]
    let stand_in = !local_name && test_names::known(host);
    #[cfg(not(test))]
    let stand_in = false;
    // An address, or a name that counts as the internet, is sent to as written.
    if !local_name && !stand_in {
        return Ok(Route { https, pin: None });
    }
    let found = look_up(host).await?;
    if found.is_empty() {
        return Err(Unreachable.into());
    }
    let name = host.trim_end_matches('.');
    let port = url.port_or_known_default().unwrap_or(0);
    // Other addresses are dropped: computers often list public IPv6 addresses
    // beside the private one.
    let addresses: Vec<SocketAddr> =
        found.into_iter().filter(|ip| stand_in || allowed(name, *ip)).map(|ip| SocketAddr::new(ip, port)).collect();
    if addresses.is_empty() {
        return Err(anyhow!(
            "{} has no address on this computer or your local network, so nothing was sent.",
            endpoint_for_display(endpoint)
        ));
    }
    Ok(Route { https, pin: Some((host.to_string(), addresses)) })
}

/// The host and the exact addresses it was pinned to (`None`: not pinned), so
/// that a client made for older addresses is never used after a new look-up
/// gave others.
pub(crate) type ClientKey = (Duration, Option<(String, Vec<SocketAddr>)>);

impl Route {
    /// The addresses a local name was pinned to.
    #[cfg(test)]
    pub(crate) fn pinned(&self) -> Vec<IpAddr> {
        self.pin.iter().flat_map(|(_, a)| a.iter().map(SocketAddr::ip)).collect()
    }

    pub(crate) fn key(&self, timeout: Duration) -> ClientKey {
        (timeout, self.pin.clone())
    }

    /// A client for this route: no proxy and no redirects.
    pub fn client(&self, timeout: Duration) -> Result<reqwest::Client> {
        let build = || {
            let mut builder = endpoint_client_builder(timeout)
                // Plain http needs no certificates, and loading them is slow.
                .tls_built_in_root_certs(self.https);
            if let Some((host, addresses)) = &self.pin {
                builder = builder.resolve_to_addrs(host, addresses);
            }
            build_endpoint_client(builder)
        };
        if !self.https {
            return build();
        }
        static CLIENTS: OnceLock<Mutex<HashMap<ClientKey, reqwest::Client>>> = OnceLock::new();
        let mut clients = CLIENTS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        let key = self.key(timeout);
        if let Some(client) = clients.get(&key) {
            return Ok(client.clone());
        }
        let client = build()?;
        if clients.len() >= MAX_CLIENTS {
            clients.clear();
        }
        clients.insert(key, client.clone());
        Ok(client)
    }
}

/// Test seam: what a name resolves to, one answer per look-up (the last one
/// repeats). Test builds only; use a name no other test uses.
#[cfg(test)]
pub(crate) mod test_names {
    use super::*;

    type Names = HashMap<String, (Vec<Vec<IpAddr>>, usize)>;

    fn names() -> std::sync::MutexGuard<'static, Names> {
        static NAMES: OnceLock<Mutex<Names>> = OnceLock::new();
        NAMES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn known(host: &str) -> bool {
        names().contains_key(host)
    }

    pub fn set(host: &str, answers: &[&[&str]]) {
        let answers = answers.iter().map(|a| a.iter().map(|ip| ip.parse().unwrap()).collect()).collect();
        names().insert(host.to_string(), (answers, 0));
    }

    /// How often `host` was looked up.
    pub fn look_ups(host: &str) -> usize {
        names().get(host).map_or(0, |(_, n)| *n)
    }

    pub(super) fn answer(host: &str) -> Option<Vec<IpAddr>> {
        let mut names = names();
        let (answers, asked) = names.get_mut(host)?;
        let answer = answers.get(*asked).or_else(|| answers.last()).cloned().unwrap_or_default();
        *asked += 1;
        Some(answer)
    }
}
