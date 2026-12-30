//! The small router a phone talks to: the page's files, `GET /api/health`,
//! pairing and the phone's approval routes, and nothing else. It listens
//! nowhere yet.

use super::checks::private_address;
use crate::api::AppState;
use crate::principal::phone_pairing::{self, Redeemed};
use crate::principal::{Principal, SignIn};
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{routing::get, Json, Router};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;

/// Requests to `/api` at once, and separately requests for the page's files.
const MAX_AT_ONCE: usize = 16;
const PAGE_WAIT: Duration = Duration::from_secs(2);
const MAX_BODY: usize = 64 * 1024;
const BODY_WAIT: Duration = Duration::from_secs(10);
const HANDLER_WAIT: Duration = Duration::from_secs(30);
const MAX_FAILED: usize = 20;
const FAILED_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Addresses whose refused sign-ins are remembered.
const MAX_ADDRESSES: usize = 256;
/// Pairing has turns of its own, so that it never takes those of paired phones.
const PAIR_PATH: &str = "/api/phone/pair";
const PAIRS_AT_ONCE: usize = 2;
const PAIR_BODY: usize = 1024;
const PAIR_WAIT: Duration = Duration::from_secs(3);

/// Where the router will be reached: the computer's own address on the private
/// network, its port, and how many leading bits the network's addresses share.
#[derive(Debug, Clone, Copy)]
pub struct Network {
    pub address: SocketAddr,
    pub prefix: u8,
}

/// Whether `peer` is a private address in the same range as `own`.
pub fn inside(own: IpAddr, prefix: u8, peer: IpAddr) -> bool {
    if private_address(peer).is_err() || prefix == 0 {
        return false;
    }
    let shared = |a: u128, b: u128, bits: u32| {
        u32::from(prefix) <= bits && (a ^ b) >> (bits - u32::from(prefix)) == 0
    };
    match (own, peer) {
        (IpAddr::V4(a), IpAddr::V4(b)) => shared(u32::from(a).into(), u32::from(b).into(), 32),
        (IpAddr::V6(a), IpAddr::V6(b)) => shared(a.into(), b.into(), 128),
        _ => false,
    }
}

/// The refused sign-ins of the last ten minutes, by the other end's address.
#[derive(Default)]
pub struct Failures(HashMap<IpAddr, Vec<Instant>>);

fn recent(times: &mut Vec<Instant>, now: Instant) -> bool {
    times.retain(|at| now.duration_since(*at) < FAILED_WINDOW);
    !times.is_empty()
}

impl Failures {
    /// Also true for an address there is no room to remember.
    pub fn blocked(&mut self, peer: IpAddr, now: Instant) -> bool {
        if let Some(times) = self.0.get_mut(&peer) {
            if recent(times, now) {
                return times.len() >= MAX_FAILED;
            }
            self.0.remove(&peer);
        }
        // Old entries of other addresses are dropped only to make room.
        if self.0.len() >= MAX_ADDRESSES {
            self.0.retain(|_, times| recent(times, now));
        }
        self.0.len() >= MAX_ADDRESSES
    }

    pub fn note(&mut self, peer: IpAddr, now: Instant) {
        if self.0.len() < MAX_ADDRESSES || self.0.contains_key(&peer) {
            self.0.entry(peer).or_default().push(now);
        }
    }
}

struct Guard {
    state: AppState,
    network: Network,
    at_once: Arc<Semaphore>,
    pages: Arc<Semaphore>,
    pairing: Arc<Semaphore>,
    /// Addresses that hold a pairing turn.
    pairing_from: Arc<Mutex<HashSet<IpAddr>>>,
    failures: Mutex<Failures>,
}

/// One address's hold on a pairing turn, given up when dropped.
struct PairHold {
    all: Arc<Mutex<HashSet<IpAddr>>>,
    peer: IpAddr,
}

impl PairHold {
    /// `None` while this address already holds one.
    fn take(guard: &Guard, peer: IpAddr) -> Option<Self> {
        let all = guard.pairing_from.clone();
        let free = all.lock().unwrap().insert(peer);
        // Built only when taken: dropping it gives the hold up.
        free.then(|| PairHold { all, peer })
    }
}

impl Drop for PairHold {
    fn drop(&mut self) {
        self.all.lock().unwrap().remove(&self.peer);
    }
}

/// What exists under `/api` on this router.
pub fn phone_api() -> Router<AppState> {
    Router::new()
        .route("/health", get(|| async { Json(json!({ "status": "ok" })) }))
        .merge(crate::api::phone_device_routes())
}

/// `api` under `/api`, the page's files from `page`, and the checks around both.
pub fn router(state: AppState, network: Network, api: Router<AppState>, page: &Path) -> Router {
    let routes = Router::new().nest("/api", api).with_state(state.clone());
    let guard = Arc::new(Guard {
        state,
        network,
        at_once: Arc::new(Semaphore::new(MAX_AT_ONCE)),
        pages: Arc::new(Semaphore::new(MAX_AT_ONCE)),
        pairing: Arc::new(Semaphore::new(PAIRS_AT_ONCE)),
        pairing_from: Arc::default(),
        failures: Mutex::default(),
    });
    // The layer comes last, so it covers the page's files too.
    crate::page_rules::with_page_files(routes, page)
        .layer(axum::middleware::from_fn_with_state(guard, check))
}

fn refuse(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({ "error": why }))).into_response()
}

fn not_found() -> Response {
    refuse(StatusCode::NOT_FOUND, "Not here.")
}

fn under(path: &str, root: &str) -> bool {
    path.strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Answers under `/api`, refusals too, carry fixed headers. The page's files
/// keep the page's own rules.
async fn check(State(guard): State<Arc<Guard>>, request: Request, next: Next) -> Response {
    let api = under(request.uri().path(), "/api");
    let mut response = admit(&guard, api, request, next).await;
    if api {
        let headers = response.headers_mut();
        for (name, value) in [
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; frame-ancestors 'none'",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CACHE_CONTROL, "no-store"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
    }
    response
}

/// The other end first, then a turn that lasts until the answer is sent.
async fn admit(guard: &Guard, api: bool, request: Request, next: Next) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip());
    let Network { address, prefix } = guard.network;
    // The computer's own address is not a phone.
    let Some(peer) = peer.filter(|p| *p != address.ip() && inside(address.ip(), prefix, *p)) else {
        return refuse(
            StatusCode::FORBIDDEN,
            "This address is not a phone on the private network.",
        );
    };
    let pairing = request.method() == Method::POST && request.uri().path() == PAIR_PATH;
    let turn = if pairing {
        // One turn for an address, so that one cannot hold both.
        PairHold::take(guard, peer).and_then(|mine| {
            let turn = guard.pairing.clone().try_acquire_owned().ok()?;
            Some((turn, Some(mine)))
        })
    } else if api {
        let turn = guard.at_once.clone().try_acquire_owned().ok();
        turn.map(|turn| (turn, None))
    } else {
        let waited = timeout(PAGE_WAIT, guard.pages.clone().acquire_owned()).await;
        waited.ok().and_then(Result::ok).map(|turn| (turn, None))
    };
    let Some(turn) = turn else {
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "Busy. Try again in a moment.",
        );
    };
    held(answer(guard, peer, request, next).await, turn)
}

/// The turn is given back when the answer's body has ended or is dropped.
fn held(response: Response, turn: (OwnedSemaphorePermit, Option<PairHold>)) -> Response {
    let (parts, body) = response.into_parts();
    let body = body.into_data_stream().map(move |chunk| {
        let _turn = &turn;
        chunk
    });
    Response::from_parts(parts, Body::from_stream(body))
}

async fn run(next: Next, request: Request) -> Response {
    match timeout(HANDLER_WAIT, next.run(request)).await {
        Ok(response) => response,
        Err(_) => refuse(StatusCode::GATEWAY_TIMEOUT, "TOOL took too long to answer."),
    }
}

async fn read_body(body: Body, most: usize) -> Result<Vec<u8>, (StatusCode, &'static str)> {
    let mut data = body.into_data_stream();
    let mut all = Vec::new();
    while let Some(chunk) = data.next().await {
        let chunk =
            chunk.map_err(|_| (StatusCode::BAD_REQUEST, "The request couldn't be read."))?;
        if all.len() + chunk.len() > most {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "The request is too large."));
        }
        all.extend_from_slice(&chunk);
    }
    Ok(all)
}

/// The whole body, within its size and time limits.
async fn arriving(body: Body, most: usize, wait: Duration) -> Result<Vec<u8>, Response> {
    match timeout(wait, read_body(body, most)).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err((status, why))) => Err(refuse(status, why)),
        Err(_) => Err(refuse(
            StatusCode::REQUEST_TIMEOUT,
            "The request took too long to arrive.",
        )),
    }
}

fn too_many() -> Response {
    let why = "Too many sign-ins were refused. Try again in 10 minutes.";
    let mut response = refuse(StatusCode::TOO_MANY_REQUESTS, why);
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("600"));
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairBody {
    code: String,
}

/// `POST /api/phone/pair {code}`.
async fn pair(guard: &Guard, peer: IpAddr, request: Request) -> Response {
    if guard.failures.lock().unwrap().blocked(peer, Instant::now()) {
        return too_many();
    }
    let body = match arriving(request.into_body(), PAIR_BODY, PAIR_WAIT).await {
        Ok(bytes) => bytes,
        // Counted like a refused sign-in: it held a turn and gave nothing.
        Err(response) => {
            guard.failures.lock().unwrap().note(peer, Instant::now());
            return response;
        }
    };
    // Anything but a readable code is a wrong code.
    let code = serde_json::from_slice::<PairBody>(&body)
        .map(|body| body.code)
        .unwrap_or_default();
    match phone_pairing::redeem(&guard.state.db, &code, peer) {
        Redeemed::Paired { token, device } => Json(json!({
            "token": token,
            "token_type": "Bearer",
            "expires_at": device.expires_at,
            "scopes": device.scopes,
        }))
        .into_response(),
        Redeemed::Wrong => {
            guard.failures.lock().unwrap().note(peer, Instant::now());
            refuse(
                StatusCode::UNAUTHORIZED,
                "That code doesn't work. Make a new one on the computer running TOOL.",
            )
        }
        Redeemed::Limited => too_many(),
        Redeemed::Airplane(cause) => refuse(
            StatusCode::FORBIDDEN,
            &crate::privacy::sentence(cause, "this phone can't be paired", "pair this phone; that setting is on the computer running TOOL"),
        ),
        Redeemed::Unchecked => refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "TOOL couldn't check the code because its database couldn't be read. Try again in a moment.",
        ),
    }
}

/// The host, the origin, the path, then the sign-in.
async fn answer(guard: &Guard, peer: IpAddr, request: Request, next: Next) -> Response {
    let host = guard.network.address.to_string();
    let mut hosts = request.headers().get_all(header::HOST).iter();
    let one_host = hosts
        .next()
        .is_some_and(|h| h.as_bytes() == host.as_bytes())
        && hosts.next().is_none();
    if !one_host
        || request
            .uri()
            .authority()
            .is_some_and(|a| a.as_str() != host)
    {
        return refuse(
            StatusCode::FORBIDDEN,
            "This request was sent to another host name.",
        );
    }

    let method = request.method().clone();
    if !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS) {
        let origin = format!("http://{host}");
        let page = format!("{origin}/");
        let headers = request.headers();
        let own_origin = headers
            .get_all(header::ORIGIN)
            .iter()
            .all(|v| v.as_bytes() == origin.as_bytes());
        let own_referer = headers
            .get_all(header::REFERER)
            .iter()
            .all(|v| v.as_bytes().starts_with(page.as_bytes()));
        if !own_origin || !own_referer {
            return refuse(
                StatusCode::FORBIDDEN,
                "This request came from another page.",
            );
        }
    }

    // There is no WebSocket here.
    if request.headers().contains_key(header::UPGRADE) {
        return not_found();
    }
    let path = request.uri().path();
    if under(path, "/v1") {
        return not_found();
    }
    if !under(path, "/api") {
        // The page's own files need no sign-in.
        return match method {
            Method::GET | Method::HEAD => run(next, request).await,
            _ => not_found(),
        };
    }
    // Pairing needs no sign-in: the code is what the phone has.
    if method == Method::POST && path == PAIR_PATH {
        // Only from the page served here: a browser names where a post comes from.
        if !request.headers().contains_key(header::ORIGIN) {
            return refuse(
                StatusCode::FORBIDDEN,
                "This request came from another page.",
            );
        }
        return pair(guard, peer, request).await;
    }
    // Besides that, only what a phone's token can reach exists here.
    let Some(route) = crate::principal::device_route(&method, path) else {
        return not_found();
    };

    let failed = || guard.failures.lock().unwrap().note(peer, Instant::now());
    if guard.failures.lock().unwrap().blocked(peer, Instant::now()) {
        return too_many();
    }
    let sign_in = "Sign in with this phone's own token.";
    let Some(presented) = request.headers().get(header::AUTHORIZATION) else {
        return refuse(StatusCode::UNAUTHORIZED, sign_in);
    };
    let token = presented
        .to_str()
        .ok()
        .and_then(|v| v.strip_prefix("Bearer "));
    let db = &guard.state.db;
    let root = &guard.state.config.auth_token;
    let (principal, bound) = match token.map(|t| crate::principal::look_up(db, root, t.trim())) {
        Some(SignIn::Known { principal, bound }) => (Some(principal), bound),
        // Not a refused sign-in: nothing is known about the token.
        Some(SignIn::Unchecked) => {
            return refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                crate::principal::UNCHECKED_SIGN_IN,
            )
        }
        Some(SignIn::Unknown) | None => (None, None),
    };
    // Only a token bound to the asking address.
    let from_here = bound.and_then(|a| a.parse::<IpAddr>().ok()) == Some(peer);
    let device = match &principal {
        Some(Principal::Device(device)) if from_here => device,
        other => {
            failed();
            return match other {
                Some(Principal::Owner(_)) => refuse(
                    StatusCode::FORBIDDEN,
                    "The owner's sign-in works only on the computer running TOOL.",
                ),
                Some(Principal::Agent(_)) => refuse(StatusCode::FORBIDDEN, sign_in),
                _ => refuse(StatusCode::UNAUTHORIZED, sign_in),
            };
        }
    };
    if route
        .scope
        .is_some_and(|scope| !device.scopes.contains(&scope))
    {
        return refuse(
            StatusCode::FORBIDDEN,
            "This phone was not given that permission.",
        );
    }

    let (mut parts, body) = request.into_parts();
    let body = match arriving(body, MAX_BODY, BODY_WAIT).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    if let Some(principal) = principal {
        parts.extensions.insert(principal);
    }
    run(next, Request::from_parts(parts, Body::from(body))).await
}
