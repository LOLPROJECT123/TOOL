//! URL, address and response checks for the egress credential proxy.
//!
//! Everything here is pure or takes an injected resolver, so the checks can
//! be tested without touching the outside network.

use anyhow::{anyhow, Result};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

/// Most response bytes returned to the caller.
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const REDACTED: &str = "[REDACTED_EGRESS_SECRET]";

/// Looks up a host name. Called once per proxied request; the answer is
/// then pinned into the HTTP client, so a second (rebinding) answer is
/// never used.
pub trait Resolve: Send + Sync {
    fn lookup(&self, host: &str, port: u16) -> std::io::Result<Vec<IpAddr>>;
}

/// The operating system's resolver.
pub struct SystemResolver;

impl Resolve for SystemResolver {
    fn lookup(&self, host: &str, port: u16) -> std::io::Result<Vec<IpAddr>> {
        use std::net::ToSocketAddrs;
        Ok((host, port).to_socket_addrs()?.map(|a| a.ip()).collect())
    }
}

#[cfg(test)]
thread_local! {
    pub static TEST_RESOLVER: std::cell::RefCell<Option<Arc<dyn Resolve>>> = const { std::cell::RefCell::new(None) };
}

/// The resolver used by the route. Tests install one per thread.
pub fn resolver() -> Arc<dyn Resolve> {
    #[cfg(test)]
    if let Some(r) = TEST_RESOLVER.with(|t| t.borrow().clone()) {
        return r;
    }
    Arc::new(SystemResolver)
}

/// A request URL that passed every check.
#[derive(Debug, Clone)]
pub struct CheckedUrl {
    pub url: reqwest::Url,
    /// `host` or `host:port`, lowercase, as written in a manifest.
    pub host_port: String,
    /// Host without brackets or port.
    pub host: String,
    pub port: u16,
    pub path: String,
    pub query: Option<String>,
}

/// Parse a request URL. The raw text is checked before parsing because the
/// parser normalizes (it would turn `/v1/%2e%2e/x` or `/v1/../x` into
/// another path), and the parsed path must equal the raw path.
pub fn check_url(raw: &str) -> Result<CheckedUrl> {
    if raw.len() > 8192 {
        return Err(anyhow!("The URL is too long."));
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(anyhow!("The URL must not contain spaces or control characters."));
    }
    if raw.contains('\\') {
        return Err(anyhow!("The URL must not contain a backslash."));
    }
    if raw.contains('#') {
        return Err(anyhow!("The URL must not contain a fragment (#)."));
    }
    let (scheme, rest) = raw.split_once("://").ok_or_else(|| anyhow!("The URL must start with http:// or https://."))?;
    if !matches!(scheme, "http" | "https") {
        return Err(anyhow!("The URL must start with http:// or https://."));
    }
    let auth_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    if authority.contains('@') {
        return Err(anyhow!("The URL must not contain a user name or password."));
    }
    let after = &rest[auth_end..];
    let (raw_path, raw_query) = match after.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (after, None),
    };
    if !raw_path.starts_with('/') {
        return Err(anyhow!("The URL must have a path that starts with '/'."));
    }
    if raw_path.contains('%') {
        return Err(anyhow!("The URL path must not contain percent-encoding."));
    }
    if raw_path.split('/').any(|s| s == "." || s == "..") {
        return Err(anyhow!("The URL path must not contain '.' or '..' segments."));
    }
    let url = reqwest::Url::parse(raw).map_err(|e| anyhow!("The URL is not valid: {}", e))?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(anyhow!("The URL must not contain a user name, password or fragment."));
    }
    if url.path() != raw_path || url.query() != raw_query {
        return Err(anyhow!("The URL path or query changes when parsed; send it in plain form."));
    }
    let host_str = url.host_str().ok_or_else(|| anyhow!("The URL has no host."))?.to_ascii_lowercase();
    if host_str.is_empty() {
        return Err(anyhow!("The URL has no host."));
    }
    // The parser already normalized IPv4 forms such as `0x7f.1`; brackets
    // mark IPv6.
    let host = host_str.trim_start_matches('[').trim_end_matches(']').to_string();
    let host_port = match url.port() {
        Some(p) => format!("{}:{}", host_str, p),
        None => host_str,
    };
    let port = url.port_or_known_default().ok_or_else(|| anyhow!("The URL has no port."))?;
    Ok(CheckedUrl {
        path: raw_path.to_string(),
        query: raw_query.map(str::to_string),
        url,
        host_port,
        host,
        port,
    })
}

/// `prefix` allows `path` only as the whole path or at a '/' boundary:
/// `/v1` allows `/v1` and `/v1/x`, never `/v1evil`.
pub fn prefix_allows(prefix: &str, path: &str) -> bool {
    if path == prefix {
        return true;
    }
    match path.strip_prefix(prefix) {
        Some(rest) => prefix.ends_with('/') || rest.starts_with('/'),
        None => false,
    }
}

/// A literal loopback address (127.0.0.0/8 or ::1), not a name.
pub fn literal_loopback(host: &str) -> bool {
    host.parse::<IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

/// True only for globally routable unicast addresses. Private, loopback,
/// link-local, CGNAT (incl. 100.100.100.200), unspecified, multicast,
/// documentation, benchmark, reserved, ULA (incl. fd00:ec2::254),
/// IPv4-mapped/compatible, NAT64 and 6to4/Teredo are refused.
pub fn ip_is_public(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4_is_public(v4),
        IpAddr::V6(v6) => v6_is_public(v6),
    }
}

fn v4_is_public(ip: &Ipv4Addr) -> bool {
    let o = ip.octets();
    !(o[0] == 0
        || o[0] == 10
        || o[0] == 127
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 172 && (o[1] & 0xf0) == 16)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 192 && o[1] == 88 && o[2] == 99)
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || o[0] >= 224)
}

fn v6_is_public(ip: &Ipv6Addr) -> bool {
    let s = ip.segments();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || (s[0] & 0xff00) == 0xff00 // multicast
        || (s[0] & 0xffc0) == 0xfe80 // link-local
        || (s[0] & 0xffc0) == 0xfec0 // site-local (deprecated)
        || (s[0] & 0xfe00) == 0xfc00 // ULA
        || (s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && (s[5] == 0 || s[5] == 0xffff)) // v4-compatible / v4-mapped
        || (s[0] == 0x64 && s[1] == 0xff9b) // NAT64
        || (s[0] == 0x2001 && s[1] == 0) // Teredo
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || s[0] == 0x2002) // 6to4
}

/// Where the request may connect. Literal IPs are judged directly; a name
/// is looked up once and every answer must be public. Loopback is allowed
/// only when the manifest host itself is a literal loopback address, and
/// never on the gateway's own port.
pub fn allowed_addrs(c: &CheckedUrl, resolver: &dyn Resolve, gateway_port: u16) -> Result<Vec<SocketAddr>> {
    if let Ok(ip) = c.host.parse::<IpAddr>() {
        if ip.is_loopback() {
            if c.port == gateway_port {
                return Err(anyhow!("The proxy never calls the gateway itself."));
            }
            return Ok(vec![SocketAddr::new(ip, c.port)]);
        }
        if !ip_is_public(&ip) {
            return Err(anyhow!("The address {} is private, local or reserved; the proxy does not call it.", ip));
        }
        return Ok(vec![SocketAddr::new(ip, c.port)]);
    }
    let ips = resolver
        .lookup(&c.host, c.port)
        .map_err(|e| anyhow!("Could not look up '{}': {}", c.host, e))?;
    if ips.is_empty() {
        return Err(anyhow!("'{}' has no addresses.", c.host));
    }
    if let Some(bad) = ips.iter().find(|ip| !ip_is_public(ip)) {
        return Err(anyhow!(
            "'{}' points to {}, which is private, local or reserved; the proxy does not call it.",
            c.host,
            bad
        ));
    }
    Ok(ips.into_iter().map(|ip| SocketAddr::new(ip, c.port)).collect())
}

/// HTTP client for one request: no proxy (environment or system), no
/// redirects, and for names the looked-up addresses pinned.
pub fn pinned_client(host: &str, addrs: &[SocketAddr]) -> Result<reqwest::Client> {
    let mut b = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(10));
    if host.parse::<IpAddr>().is_err() {
        b = b.resolve_to_addrs(host, addrs);
    }
    b.build().map_err(|e| anyhow!("Could not set up the HTTP client: {}", e))
}

/// Read at most `MAX_RESPONSE_BYTES`. Returns (bytes, truncated).
pub async fn read_capped(mut resp: reqwest::Response) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                if out.len() + chunk.len() > MAX_RESPONSE_BYTES {
                    out.extend_from_slice(&chunk[..MAX_RESPONSE_BYTES - out.len()]);
                    return (out, true);
                }
                out.extend_from_slice(&chunk);
            }
            Ok(None) => return (out, false),
            Err(_) => return (out, true),
        }
    }
}

const B64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64(input: &[u8], table: &[u8; 64], pad: bool) -> String {
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(table[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

fn percent_encode(input: &str, upper: bool) -> String {
    let mut out = String::new();
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if upper {
            out.push_str(&format!("%{:02X}", b));
        } else {
            out.push_str(&format!("%{:02x}", b));
        }
    }
    out
}

/// Every form of the secret the scrubber removes: raw, the injected header
/// value, base64 (standard and URL-safe, with and without padding) of both,
/// and percent-encoded (upper and lower hex). Longest first.
pub fn secret_forms(secret: &str, header_value: &str) -> Vec<String> {
    let mut forms = vec![secret.to_string(), header_value.to_string()];
    for v in [secret, header_value] {
        for (t, pad) in [(B64_STD, true), (B64_STD, false), (B64_URL, true), (B64_URL, false)] {
            forms.push(base64(v.as_bytes(), t, pad));
        }
        forms.push(percent_encode(v, true));
        forms.push(percent_encode(v, false));
    }
    forms.retain(|f| f.len() >= 8);
    forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
    forms.dedup();
    forms
}

/// Replace every form of the secret. Returns (text, replacements).
pub fn scrub(text: &str, forms: &[String]) -> (String, usize) {
    let mut out = text.to_string();
    let mut n = 0;
    for f in forms {
        let c = out.matches(f.as_str()).count();
        if c > 0 {
            n += c;
            out = out.replace(f.as_str(), REDACTED);
        }
    }
    (out, n)
}

/// Scrub a (possibly capped) response body. Every whole copy of the key is
/// removed first, over all captured bytes; only then, if the body was cut
/// at the cap, the last `longest form` bytes are dropped, so a key cut in
/// half by the cap cannot remain. (Trimming first would cut a whole key
/// near the end into a part the scrubber no longer recognizes.)
pub fn scrub_response(bytes: &[u8], truncated: bool, forms: &[String]) -> (String, usize) {
    let text = String::from_utf8_lossy(bytes).to_string();
    let (mut body, removed) = scrub(&text, forms);
    if truncated {
        let longest = forms.iter().map(|f| f.len()).max().unwrap_or(0);
        let mut cut = body.len().saturating_sub(longest);
        while !body.is_char_boundary(cut) {
            cut -= 1;
        }
        body.truncate(cut);
    }
    (body, removed)
}

/// Most rounds of percent-decoding applied to a URL path or query before
/// the outbound checks. A value still encoded after this many rounds is
/// refused rather than sent unchecked.
pub const MAX_DECODE_ROUNDS: usize = 4;

/// Decode `%XX` (valid hex only) once; with `plus`, '+' becomes a space.
fn percent_decode_once(s: &str, plus: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(if plus && b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Every form of the URL path and query the outbound checks must look at:
/// the raw text and each percent-decoded layer (query also with '+' as a
/// space), each once as written and once with URL separators turned into
/// spaces so the word-based secret and e-mail patterns see each part on
/// its own. Errors when the text is still encoded after
/// `MAX_DECODE_ROUNDS` rounds (an attempt to hide something).
pub fn url_scan_text(path: &str, query: Option<&str>) -> Result<String> {
    let mut forms: Vec<String> = Vec::new();
    for (part, plus) in [(path, false), (query.unwrap_or(""), true)] {
        let mut cur = part.to_string();
        forms.push(cur.clone());
        let mut rounds = 0;
        loop {
            let next = percent_decode_once(&cur, plus);
            if next == cur {
                break;
            }
            rounds += 1;
            if rounds > MAX_DECODE_ROUNDS {
                return Err(anyhow!(
                    "The URL is percent-encoded more than {} times; nothing was sent.",
                    MAX_DECODE_ROUNDS
                ));
            }
            forms.push(next.clone());
            cur = next;
        }
    }
    let split: Vec<String> = forms.iter().map(|f| f.replace(['/', '&', '=', '?', ';', ',', '+', ':', '@', '|'], " ")).collect();
    forms.extend(split);
    Ok(forms.join("\n"))
}

/// A crude e-mail address check for outbound text (`name@host.tld`).
pub fn has_email(text: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ',' | ';' | '(' | ')' | '&' | '=' | '?' | ':'))
        .any(|w| {
            let w = w.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            match w.split_once('@') {
                Some((local, domain)) => {
                    !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
                }
                None => false,
            }
        })
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b"foobar", B64_STD, true), "Zm9vYmFy");
        assert_eq!(base64(b"fooba", B64_STD, true), "Zm9vYmE=");
        assert_eq!(base64(b"foob", B64_STD, false), "Zm9vYg");
        assert_eq!(base64(&[0xfb, 0xff], B64_URL, false), "-_8");
    }

    #[test]
    fn ip_classes() {
        for bad in [
            "10.0.0.1", "172.16.5.4", "192.168.1.1", "127.0.0.1", "169.254.169.254", "100.64.0.1",
            "100.100.100.200", "0.0.0.0", "224.0.0.1", "255.255.255.255", "::1", "::", "fe80::1",
            "fd00:ec2::254", "fc00::1", "::ffff:10.0.0.1", "::ffff:8.8.8.8", "64:ff9b::a00:1", "ff02::1",
        ] {
            assert!(!ip_is_public(&bad.parse().unwrap()), "{bad} must be refused");
        }
        for good in ["8.8.8.8", "1.1.1.1", "2606:4700::1111"] {
            assert!(ip_is_public(&good.parse().unwrap()), "{good} is public");
        }
    }

    #[test]
    fn email_detection() {
        assert!(has_email("contact alice@example.com now"));
        assert!(has_email("{\"to\":\"bob@corp.example\"}"));
        assert!(!has_email("no address here @ all"));
    }
}
