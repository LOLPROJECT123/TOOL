// A stand-in for llama-server, compiled by the engine_conformance tests. It only
// uses std. It answers every request rightly unless a file next to it says
// otherwise: `<check>.reply` for every request of that check, `<check>.once`
// for the next one only. The first line of such a file is one of
//   <status>        that status, the rest of the file as the body
//   cut <status>    the same, but the connection closes before the body is whole
//   stall <status>  the same, but the rest of the body never comes
//   dying <status>  that answer, and the server ends at once
//   redirect <url>  a 307 to there
//   held <status>   that answer, once a file `go` is next to it
//   silent          no answer
//   die             the server ends
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

const HELP: &str = "
--host HOST
--port PORT
-m, --model FNAME
-c, --ctx-size N
-ngl, --gpu-layers, --n-gpu-layers N
-np, --parallel N
-ctk, --cache-type-k TYPE
-ctv, --cache-type-v TYPE
-a, --alias STRING
-fa, --flash-attn [on|off|auto]  set Flash Attention use
-cram, --cache-ram N
--ui, --webui, --no-ui, --no-webui
-ag, --agent, -no-ag, --no-agent
--no-ui-mcp-proxy
--slots, --no-slots
--metrics
--offline
--api-key KEY (env: LLAMA_API_KEY)
";

fn main() {
    let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") => return eprintln!("version: 4242 (fake)"),
        Some("--help") => return println!("{HELP}"),
        _ => {}
    }
    // A test that fails half way must not leave this running for ever.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(180));
        std::process::exit(9);
    });
    let value = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].clone()).unwrap();
    let listener = TcpListener::bind(format!("{}:{}", value("--host"), value("--port"))).unwrap();
    let key = std::env::var("LLAMA_API_KEY").unwrap_or_default();
    for conn in listener.incoming().flatten() {
        let (dir, key) = (dir.clone(), key.clone());
        std::thread::spawn(move || answer(conn, &dir, &key));
    }
}

fn which(path: &str, body: &str) -> &'static str {
    if path == "/v1/embeddings" {
        "embeddings"
    } else if body.contains("\"image_url\"") {
        // Named after the colour of the left half, which is in the picture.
        match left_colour(body) {
            [255, 220, 0] => "picture_yellow",
            [0, 160, 0] => "picture_green",
            _ => "picture_unknown",
        }
    } else if body.contains("\"stream\":true") {
        "stream"
    } else if body.contains("\"response_format\"") {
        "json"
    } else if body.contains("\"parallel_tool_calls\"") {
        "several_tools"
    } else if body.contains("\"tools\"") {
        "one_tool"
    } else if body.contains("\"max_tokens\":8,") {
        "limit"
    } else {
        "plain"
    }
}

/// The first colour of the palette of the PNG in the request.
fn left_colour(body: &str) -> [u8; 3] {
    let text = body.split("base64,").nth(1).unwrap_or("");
    let (mut bits, mut have, mut png) = (0u32, 0, Vec::new());
    for c in text.bytes().take_while(|c| *c != b'"' && *c != b'=') {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            _ => 63,
        };
        bits = bits << 6 | u32::from(value);
        have += 6;
        if have >= 8 {
            have -= 8;
            png.push((bits >> have) as u8);
        }
    }
    match png.windows(4).position(|w| w == b"PLTE") {
        Some(at) if png.len() >= at + 7 => [png[at + 4], png[at + 5], png[at + 6]],
        _ => [0; 3],
    }
}

/// The model's words in every right answer, so a test can look for them.
const WORDS: &str = "ZEBRAWORDS";

fn call(name: &str) -> String {
    format!(r#"{{"type":"function","function":{{"name":"{name}","arguments":"{{\"city\":\"{WORDS}\"}}"}}}}"#)
}

fn message(message: &str, finish: &str, used: u32) -> String {
    format!(r#"{{"choices":[{{"message":{message},"finish_reason":"{finish}"}}],"usage":{{"completion_tokens":{used}}}}}"#)
}

fn right(check: &str) -> String {
    let part = format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{WORDS}\"}}}}]}}\n\n");
    match check {
        "plain" => message(&format!(r#"{{"content":"{WORDS}"}}"#), "stop", 3),
        "stream" => format!("{part}{part}{part}data: [DONE]\n\n"),
        "json" => message(&format!(r#"{{"content":"{{\"fruit\":\"{WORDS}\",\"letters\":4}}"}}"#), "stop", 9),
        "one_tool" => message(&format!(r#"{{"content":null,"tool_calls":[{}]}}"#, call("get_weather")), "tool_calls", 9),
        "several_tools" => message(
            &format!(r#"{{"content":null,"tool_calls":[{},{}]}}"#, call("get_weather"), call("get_time")),
            "tool_calls",
            18,
        ),
        "limit" => message(r#"{"content":"one, two, three"}"#, "length", 8),
        "picture_yellow" => message(r#"{"content":"Yellow"}"#, "stop", 2),
        "picture_green" => message(r#"{"content":"Green."}"#, "stop", 2),
        _ => r#"{"data":[{"embedding":[0.5,-1,2e-3]}]}"#.to_string(),
    }
}

fn answer(mut conn: TcpStream, dir: &Path, key: &str) {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head, start, length) = loop {
        let n = conn.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            return;
        }
        data.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&data);
        if let Some(end) = text.find("\r\n\r\n") {
            let head = text[..end].to_string();
            let length = header(&head, "content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
            break (head, end + 4, length);
        }
    };
    while data.len() < start + length {
        let n = conn.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            return;
        }
        data.extend_from_slice(&chunk[..n]);
    }
    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
    let auth = header(&head, "authorization").unwrap_or_default();
    let keyed = auth == format!("Bearer {key}");
    let body = String::from_utf8_lossy(&data[start..]).to_string();
    match path.as_str() {
        "/health" => return send(&mut conn, "200", "", "{}", 0),
        "/props" if keyed => {
            return send(&mut conn, "200", "", r#"{"default_generation_settings":{"n_ctx":4096},"total_slots":1}"#, 0)
        }
        "/v1/chat/completions" | "/v1/embeddings" if keyed => {}
        _ => return send(&mut conn, "401", "", "{}", 0),
    }
    let check = which(&path, &body);
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("seen")).unwrap();
    let _ = log.write_all(format!("{check}\t{path}\t{auth}\t{body}\n").as_bytes());

    let once = dir.join(format!("{check}.once"));
    let said = match std::fs::read_to_string(&once) {
        Ok(said) => {
            let _ = std::fs::remove_file(&once);
            said
        }
        Err(_) => std::fs::read_to_string(dir.join(format!("{check}.reply")))
            .unwrap_or_else(|_| format!("200\n{}", right(check))),
    };
    let (first, rest) = said.split_once('\n').unwrap_or((&said, ""));
    match first.split_once(' ') {
        Some(("cut", status)) => send(&mut conn, status, "", rest, 1000),
        Some(("stall", status)) => {
            send(&mut conn, status, "", rest, 1000);
            std::thread::sleep(Duration::from_secs(120));
        }
        Some(("dying", status)) => {
            send(&mut conn, status, "", rest, 0);
            std::process::exit(3);
        }
        Some(("redirect", to)) => send(&mut conn, "307", &format!("Location: {to}\r\n"), "{}", 0),
        Some(("held", status)) => {
            while !dir.join("go").exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
            send(&mut conn, status, "", rest, 0);
        }
        _ if first == "silent" => std::thread::sleep(Duration::from_secs(120)),
        _ if first == "die" => std::process::exit(3),
        _ => send(&mut conn, first, "", rest, 0),
    }
}

/// `short`: how many bytes more than the body the answer says it has.
fn send(conn: &mut TcpStream, status: &str, extra: &str, body: &str, short: usize) {
    let _ = write!(
        conn,
        "HTTP/1.1 {status} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len() + short
    );
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
    })
}
