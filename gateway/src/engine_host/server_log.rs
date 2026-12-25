//! The server's own log, written to stdout as one JSON object per line
//! (`--log-jsonl`), and the one line in it that says which port the server has.
//!
//! The shapes come from llama.cpp's public source; line numbers are those of
//! build b10823, the first with the option:
//!
//! * the option: `common/arg.cpp` line 3905;
//! * a line: `common/log.cpp` lines 109-119, the keys `type` ("log"), `time`,
//!   `level` and `msg`; the message keeps the line break it was logged with;
//! * the message: `tools/server/server.cpp` line 515,
//!   `SRV_INF("listening on %s\n", address)`;
//! * its start: `tools/server/server-common.h`, `SRV_INF`, which puts
//!   `srv  %12.*s: ` (the function's name) in front.
//!
//! Some builds word it "server is listening on". The address is
//! `http://127.0.0.1:N`, or `localhost` for the same
//! (`tools/server/server-http.cpp`, `server_http_context::start`).

/// A line longer than this is shown cut off, and not read.
const LINE_CAP: usize = 16 * 1024;

/// The port, if this message is the server saying where it listens and nothing
/// else. Matched whole and strictly: other messages may contain an address too.
fn listening_port(msg: &str) -> Option<u16> {
    let msg = msg.strip_suffix('\n').unwrap_or(msg);
    let rest = msg.strip_prefix("srv")?;
    let named = rest.trim_start_matches(' ');
    if named.len() == rest.len() {
        return None;
    }
    let (name, said) = named.split_once(": ")?;
    // A function's name as the compiler gives it, for example `operator()`.
    if name.is_empty() || name.contains(|c: char| c.is_whitespace() || c == ':') {
        return None;
    }
    let said = said.strip_prefix("server is ").unwrap_or(said);
    let address = said.strip_prefix("listening on http://")?;
    let port = address.strip_prefix("127.0.0.1:").or_else(|| address.strip_prefix("localhost:"))?;
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok().filter(|p| *p != 0)
}

/// Layers on the graphics card and in the model, if the line is llama.cpp's
/// `load_tensors: offloaded 28/41 layers to GPU`.
pub(super) fn offloaded_layers(line: &str) -> Option<(u32, u32)> {
    let rest = line.trim_end().strip_suffix(" layers to GPU")?;
    let (_, counts) = rest.rsplit_once("load_tensors: offloaded ")?;
    let number = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<u32>().ok()).flatten();
    let (on, total) = counts.split_once('/')?;
    let (on, total) = (number(on)?, number(total)?);
    (total > 0 && total <= 100_000 && on <= total).then_some((on, total))
}

/// One complete line, without its line break: what to show for it, and the
/// port if it is the line that names one.
fn read_line(line: &[u8]) -> (Vec<u8>, Option<u16>) {
    let entry = serde_json::from_slice::<serde_json::Value>(line).ok();
    if let Some(entry) = entry.as_ref().filter(|e| e["type"] == "log") {
        if let Some(msg) = entry["msg"].as_str() {
            let port = (entry["level"] == "info").then(|| listening_port(msg)).flatten();
            return (msg.as_bytes().to_vec(), port);
        }
    }
    // Anything else is shown as it is.
    let mut shown = line.to_vec();
    shown.push(b'\n');
    (shown, None)
}

/// Puts lines together from what is read, however it is cut up.
#[derive(Default)]
pub(super) struct Lines {
    line: Vec<u8>,
    /// Skipping the rest of a line that was too long.
    cutting: bool,
}

impl Lines {
    /// `each` gets the text to show and, for the line that names it, the port.
    pub(super) fn push(&mut self, mut bytes: &[u8], each: &mut impl FnMut(&[u8], Option<u16>)) {
        while !bytes.is_empty() {
            let (part, ended, rest) = match bytes.iter().position(|b| *b == b'\n') {
                Some(at) => (&bytes[..at], true, &bytes[at + 1..]),
                None => (bytes, false, &[][..]),
            };
            if !self.cutting {
                let room = LINE_CAP - self.line.len();
                if part.len() > room {
                    self.line.extend_from_slice(&part[..room]);
                    self.line.push(b'\n');
                    each(&self.line, None);
                    self.line.clear();
                    self.cutting = true;
                } else {
                    self.line.extend_from_slice(part);
                    if ended {
                        let (shown, port) = read_line(&self.line);
                        each(&shown, port);
                        self.line.clear();
                    }
                }
            }
            if ended {
                self.cutting = false;
            }
            bytes = rest;
        }
    }

    /// The pipe closed in the middle of a line: shown, never read for a port.
    pub(super) fn end(&mut self, each: &mut impl FnMut(&[u8], Option<u16>)) {
        if !self.line.is_empty() {
            each(&self.line, None);
            self.line.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is shown, and every port named, for these reads.
    fn read(reads: &[&[u8]]) -> (String, Vec<u16>) {
        let (mut shown, mut ports) = (Vec::new(), Vec::new());
        let mut each = |text: &[u8], port: Option<u16>| {
            shown.extend_from_slice(text);
            ports.extend(port);
        };
        let mut lines = Lines::default();
        for bytes in reads {
            lines.push(bytes, &mut each);
        }
        lines.end(&mut each);
        (String::from_utf8_lossy(&shown).into_owned(), ports)
    }

    fn entry(level: &str, msg: &str) -> String {
        format!("{}\n", serde_json::json!({"type": "log", "time": 0, "level": level, "msg": msg}))
    }

    #[test]
    fn only_the_whole_message_names_a_port() {
        for (msg, port) in [
            ("srv  llama_server: listening on http://127.0.0.1:41234\n", 41234),
            ("srv  server_on_li: listening on http://localhost:1\n", 1),
            ("srv          main: server is listening on http://127.0.0.1:65535", 65535),
            ("srv    operator(): listening on http://127.0.0.1:81\n", 81),
        ] {
            assert_eq!(listening_port(msg), Some(port), "{msg:?}");
        }
        for msg in [
            "srv  llama_server: listening on http://127.0.0.1:0\n",
            "srv  llama_server: listening on http://127.0.0.1:65536\n",
            "srv  llama_server: listening on http://127.0.0.1:+80\n",
            "srv  llama_server: listening on http://127.0.0.1:\n",
            "srv  llama_server: listening on http://127.0.0.1:80\n\n",
            "srv  llama_server: listening on http://127.0.0.1:80\nmore",
            "srv  llama_server: listening on http://127.0.0.1:80 ",
            "srv  llama_server: listening on http://127.0.0.1:80/v1",
            "srv  llama_server: listening on http://0.0.0.0:80",
            "srv  llama_server: listening on https://127.0.0.1:80",
            "srv  llama_server: router server is listening on http://127.0.0.1:80",
            "srv  llama_server: note: listening on http://127.0.0.1:80",
            "\nsrv  llama_server: listening on http://127.0.0.1:80",
            " srv  llama_server: listening on http://127.0.0.1:80",
            "srvllama_server: listening on http://127.0.0.1:80",
            "srv  : listening on http://127.0.0.1:80",
            "srv  two words: listening on http://127.0.0.1:80",
            "srv  a::b: listening on http://127.0.0.1:80",
            "listening on http://127.0.0.1:80",
        ] {
            assert_eq!(listening_port(msg), None, "{msg:?}");
        }
    }

    #[test]
    fn a_port_is_read_only_from_a_complete_information_line() {
        let msg = "srv  llama_server: listening on http://127.0.0.1:80\n";
        let good = entry("info", msg);
        let bytes: Vec<&[u8]> = good.as_bytes().chunks(3).collect();
        assert_eq!(read(&bytes), (msg.to_string(), vec![80]));
        // As Windows ends a line.
        assert_eq!(read(&[good.replace('\n', "\r\n").as_bytes()]).1, vec![80]);
        // Without its end, and not as information, or not as the log.
        assert!(read(&[good.trim_end().as_bytes()]).1.is_empty());
        assert!(read(&[entry("warn", msg).as_bytes()]).1.is_empty());
        assert!(read(&[good.replace("\"log\"", "\"progress\"").as_bytes()]).1.is_empty());
        assert!(read(&[format!("{} and more\n", good.trim_end()).as_bytes()]).1.is_empty());
        assert_eq!(read(&[msg.as_bytes()]), (msg.to_string(), Vec::new()));
    }

    #[test]
    fn a_line_that_cannot_be_read_is_shown_and_the_next_one_is_read() {
        let msg = "srv  llama_server: listening on http://127.0.0.1:80\n";
        let good = entry("info", msg);
        let nested = format!("{}{}\n", "[".repeat(5000), "]".repeat(5000));
        let not_utf8: &[u8] = b"{\"type\":\"log\",\"level\":\"info\",\"msg\":\"\xff\xfe\"}\n";
        let nul: &[u8] = b"{\"type\":\"log\",\"level\":\"info\",\"msg\":\"a\0b\"}\n";
        for odd in [nested.as_bytes(), not_utf8, nul] {
            let (shown, ports) = read(&[odd, good.as_bytes()]);
            assert_eq!(shown, format!("{}{msg}", String::from_utf8_lossy(odd)));
            assert_eq!(ports, vec![80]);
        }
        // A NUL written as JSON writes it is part of the message.
        let escaped = entry("info", "srv  llama_server: listening on http://127.0.0.1:80\0\n");
        assert!(read(&[escaped.as_bytes()]).1.is_empty());
    }

    #[test]
    fn only_the_offload_line_names_layers() {
        for (line, layers) in [
            ("load_tensors: offloaded 28/41 layers to GPU\n", (28, 41)),
            ("llm_load_tensors: offloaded 0/33 layers to GPU\r\n", (0, 33)),
            ("0.01.234.567 I load_tensors: offloaded 41/41 layers to GPU", (41, 41)),
        ] {
            assert_eq!(offloaded_layers(line), Some(layers), "{line:?}");
        }
        for line in [
            "load_tensors: offloading 28 repeating layers to GPU",
            "load_tensors: offloaded 42/41 layers to GPU",
            "load_tensors: offloaded 0/0 layers to GPU",
            "load_tensors: offloaded +1/4 layers to GPU",
            "load_tensors: offloaded 1/4 layers to GPU and more",
            "offloaded 1/4 layers to GPU",
        ] {
            assert_eq!(offloaded_layers(line), None, "{line:?}");
        }
    }

    #[test]
    fn a_line_that_is_too_long_is_cut_off() {
        let long = vec![b'x'; 3 * LINE_CAP];
        let next = entry("info", "after\n");
        let mut reads: Vec<&[u8]> = long.chunks(4096).collect();
        reads.extend([&b"tail of it\n"[..], next.as_bytes()]);
        let (shown, ports) = read(&reads);
        assert_eq!(shown, format!("{}\nafter\n", "x".repeat(LINE_CAP)));
        assert!(ports.is_empty());
    }
}
