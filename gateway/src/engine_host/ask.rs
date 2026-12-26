//! TOOL's own requests to the server it started (#118).
//!
//! The key stays in `engine_host`: a caller names one of two paths and a fixed
//! text, and gets back a status and bytes. The request goes to 127.0.0.1 on
//! the port of the server that runs now, only if that is still the server the
//! caller began with, without a proxy and without following redirects.

use super::*;

/// The only paths a request can go to.
#[derive(Debug, Clone, Copy)]
pub(crate) enum To {
    Chat,
    Embeddings,
}

impl To {
    fn path(self) -> &'static str {
        match self {
            To::Chat => "/v1/chat/completions",
            To::Embeddings => "/v1/embeddings",
        }
    }
}

/// The running server as a caller first saw it. No key and no port.
#[derive(Debug, Clone)]
pub(crate) struct Server {
    generation: u64,
    pub model_name: String,
    /// SHA-256 of the model file, as seen before the server was started.
    pub sha256: String,
    pub program: String,
    pub version: Option<String>,
    pub settings: StartRequest,
    /// Prompt cache in RAM the server was told to use, MiB.
    pub cache_ram_mib: Option<u32>,
}

/// Why there is no whole answer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Lost {
    /// That server was stopped, ended or replaced. `sent`: the request had
    /// gone to it before.
    Gone { sent: bool },
    TimeLimit,
    Connection,
    TooLarge,
}

pub(crate) struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

/// The ready server, while its process runs.
pub(crate) fn server(host: &Host) -> Option<Server> {
    let mut inner = host.shared.inner.lock().unwrap();
    if inner.phase != Phase::Ready || !inner.live.as_mut()?.process.is_running() {
        return None;
    }
    let info = inner.info.as_ref()?;
    Some(Server {
        generation: inner.generation,
        model_name: info.model_name.clone(),
        sha256: info.file_sha256.clone(),
        program: info.program.clone(),
        version: info.version.clone(),
        settings: info.settings.clone(),
        cache_ram_mib: info.cache_ram_mib,
    })
}

/// Port and key, only while `server` is the one that runs.
fn address(host: &Host, server: &Server) -> Option<(u16, String)> {
    let mut inner = host.shared.inner.lock().unwrap();
    if inner.phase != Phase::Ready || !current(&inner, server.generation) {
        return None;
    }
    let live = inner.live.as_mut()?;
    if !live.process.is_running() {
        return None;
    }
    Some((*live.port.get()?, live.key.clone()))
}

/// How many requests through `ask` had begun and how many were over.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Asked {
    begun: u64,
    over: u64,
}

pub(crate) fn asked(host: &Host) -> Asked {
    let [begun, over] = &host.shared.asked;
    Asked { begun: begun.load(Ordering::SeqCst), over: over.load(Ordering::SeqCst) }
}

/// Was one of them with the server at any time since `earlier` was taken?
/// A measurement asks this, as these requests are not in the spend ledger.
pub(crate) fn asked_since(host: &Host, earlier: Asked) -> bool {
    asked(host).begun > earlier.over
}

/// Counts one request, also one that is given up half way.
struct Counted<'a>(&'a Host);

impl<'a> Counted<'a> {
    fn new(host: &'a Host) -> Self {
        host.shared.asked[0].fetch_add(1, Ordering::SeqCst);
        Self(host)
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.shared.asked[1].fetch_add(1, Ordering::SeqCst);
    }
}

/// Send `body`, one of the caller's fixed texts, and read the whole answer, at
/// most `cap` bytes of it, within `time`. After a failed request the server is
/// looked at again only when `settle` has passed: one that fails a request on
/// its way down takes a moment to be seen to have ended.
pub(crate) async fn ask(
    host: &Host,
    server: &Server,
    to: To,
    body: &'static str,
    time: Duration,
    cap: usize,
    settle: Duration,
) -> Result<Reply, Lost> {
    let (port, key) = address(host, server).ok_or(Lost::Gone { sent: false })?;
    let answer = {
        let _counted = Counted::new(host);
        send(port, &key, to, body, time, cap).await
    };
    if !matches!(&answer, Ok(reply) if reply.status < 500) {
        tokio::time::sleep(settle).await;
    }
    if address(host, server).is_none() {
        return Err(Lost::Gone { sent: true });
    }
    answer
}

async fn send(port: u16, key: &str, to: To, body: &'static str, time: Duration, cap: usize) -> Result<Reply, Lost> {
    let lost = |e: reqwest::Error| if e.is_timeout() { Lost::TimeLimit } else { Lost::Connection };
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(time)
        .build()
        .map_err(|_| Lost::Connection)?;
    let mut response = client
        .post(format!("http://{HOST}:{port}{}", to.path()))
        .bearer_auth(key)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(lost)?;
    let status = response.status().as_u16();
    let mut read = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(lost)? {
        if read.len() + chunk.len() > cap {
            return Err(Lost::TooLarge);
        }
        read.extend_from_slice(&chunk);
    }
    Ok(Reply { status, body: read })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine_conformance::tests::Rig;

    #[tokio::test]
    async fn a_request_goes_only_to_the_server_the_caller_began_with() {
        let rig = Rig::started().await;
        let asked = |server: Server| {
            let host = rig.host.clone();
            async move {
                let (time, settle) = (Duration::from_secs(30), Duration::from_millis(500));
                ask(&host, &server, To::Embeddings, "{}", time, 1024, settle).await
            }
        };
        let first = server(&rig.host).unwrap();
        assert_eq!(asked(first.clone()).await.ok().map(|r| r.status), Some(200));

        rig.restart_as_new().await;
        assert_eq!(asked(first).await.err(), Some(Lost::Gone { sent: false }));
        assert_eq!(rig.seen().len(), 1, "the new server was asked");
        let second = server(&rig.host).unwrap();
        assert_eq!(asked(second.clone()).await.ok().map(|r| r.status), Some(200));

        rig.stop().await;
        assert!(server(&rig.host).is_none());
        assert_eq!(asked(second).await.err(), Some(Lost::Gone { sent: false }));
    }

    const PROXY_CHILD: &str = "TOOL_TEST_PROXY_CHILD";

    /// The test runs itself again with a proxy set for that process only, so no
    /// other test sees it.
    #[tokio::test]
    async fn a_request_does_not_go_through_a_proxy() {
        if std::env::var_os(PROXY_CHILD).is_some() {
            let rig = Rig::started().await;
            let server = server(&rig.host).unwrap();
            let (time, settle) = (Duration::from_secs(20), Duration::from_millis(500));
            let reply = ask(&rig.host, &server, To::Embeddings, "{}", time, 1024, settle).await;
            assert_eq!(reply.ok().map(|r| r.status), Some(200));
            rig.stop().await;
            return;
        }
        let trap = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        trap.set_nonblocking(true).unwrap();
        let proxy = format!("http://{}", trap.local_addr().unwrap());
        let name = concat!(module_path!(), "::a_request_does_not_go_through_a_proxy");
        let name = name.split_once("::").unwrap().1;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", name, "--test-threads=1"]).env(PROXY_CHILD, "1");
        for variable in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
            child.env(variable, &proxy);
        }
        child.env_remove("NO_PROXY").env_remove("no_proxy");
        let out = tokio::task::spawn_blocking(move || child.output().unwrap()).await.unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
        assert!(trap.accept().is_err(), "a request went to the proxy");
    }
}
