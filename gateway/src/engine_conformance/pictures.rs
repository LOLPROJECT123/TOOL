//! The pictures check (#29): two small pictures made here, each in two halves
//! of one colour, and the question which colour the left half is. The answers
//! differ, so one word given to both does not pass.

use super::checks::{broken, refused, untested, works, Outcome, Verdict};
use crate::engine_host::ask::Reply;
use serde_json::{json, Value};
use std::sync::OnceLock;

/// Width and height in pixels.
const SIDE: u32 = 64;

type Colour = (&'static str, [u8; 3]);
const YELLOW: Colour = ("yellow", [255, 220, 0]);
const PURPLE: Colour = ("purple", [128, 0, 128]);
const GREEN: Colour = ("green", [0, 160, 0]);
const RED: Colour = ("red", [220, 0, 0]);

/// Left half, right half.
const PICTURES: [(Colour, Colour); 2] = [(YELLOW, PURPLE), (GREEN, RED)];

/// Words that name a colour: an answer may hold the right one only.
const COLOURS: [&str; 12] =
    ["red", "green", "blue", "yellow", "purple", "violet", "orange", "pink", "black", "white", "grey", "gray"];

const QUESTION: &str =
    "This picture has a left half and a right half. What colour is the left half? Answer with one word.";

/// An answer longer than this is not an answer to "one word".
const MOST_WORDS: usize = 12;

const NO_VISION: &str = "No vision part is loaded in this server, so it takes no pictures.";
const WRONG: &str =
    "The server answered, but not with just the colour of the left half. That does not mean the server is broken.";

/// With one of these, an answer that names the colour does not say it.
/// `isn` is what is left of "isn't" once it is split into words.
const NEGATIONS: [&str; 4] = ["not", "no", "neither", "isn"];

/// The requests, one for each picture.
pub(super) fn requests() -> &'static [String] {
    static REQUESTS: OnceLock<Vec<String>> = OnceLock::new();
    REQUESTS.get_or_init(|| {
        PICTURES
            .iter()
            .map(|(left, right)| {
                let url = format!("data:image/png;base64,{}", base64(&png(left.1, right.1)));
                json!({
                    "messages": [{ "role": "user", "content": [
                        { "type": "text", "text": QUESTION },
                        { "type": "image_url", "image_url": { "url": url } },
                    ] }],
                    "max_tokens": 512,
                    "stream": false,
                })
                .to_string()
            })
            .collect()
    })
}

/// The reply to the request for picture `at`.
pub(super) fn answer(content: &str, at: usize) -> Verdict {
    let said = content.rsplit("</think>").next().unwrap_or("").to_ascii_lowercase();
    let words: Vec<&str> = said.split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty()).collect();
    let Some((left, _)) = PICTURES.get(at) else { return untested("TOOL has no such picture.") };
    let mut colours = words.iter().filter(|w| COLOURS.contains(w)).peekable();
    let named = colours.peek().is_some() && colours.all(|w| *w == left.0);
    if named && words.len() <= MOST_WORDS && !words.iter().any(|w| NEGATIONS.contains(w)) {
        works("Both pictures were answered rightly.")
    } else {
        broken(WRONG)
    }
}

/// An answer to a picture that is not a 200.
pub(super) fn refusal(reply: &Reply) -> Verdict {
    let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    let said = body["error"]["message"].as_str().unwrap_or("").to_ascii_lowercase();
    // llama.cpp's words when it was started without the model's vision part.
    if said.contains("mmproj") || said.contains("image input is not supported") {
        return untested(NO_VISION);
    }
    let other = refused(reply);
    if other.outcome == Outcome::NotSupported {
        return broken(format!("The server refused the picture (status {}).", reply.status));
    }
    other
}

/// A PNG with the left half in one colour and the right half in another: one
/// bit a pixel, two colours, not compressed.
fn png(left: [u8; 3], right: [u8; 3]) -> Vec<u8> {
    let mut row = vec![0u8]; // no filter
    row.resize(1 + SIDE as usize / 16, 0x00);
    row.resize(1 + SIDE as usize / 8, 0xff);
    let rows = row.repeat(SIDE as usize);

    // A zlib stream holding one stored block.
    let mut data = vec![0x78, 0x01, 0x01];
    data.extend((rows.len() as u16).to_le_bytes());
    data.extend((!(rows.len() as u16)).to_le_bytes());
    data.extend(&rows);
    data.extend(adler32(&rows).to_be_bytes());

    let mut header = Vec::new();
    header.extend(SIDE.to_be_bytes());
    header.extend(SIDE.to_be_bytes());
    // 1 bit, palette colours, the only compression and filter, no interlace.
    header.extend([1, 3, 0, 0, 0]);

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"PLTE", &[left, right].concat());
    chunk(&mut out, b"IDAT", &data);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    let from = out.len();
    out.extend(kind);
    out.extend(data);
    let check = crc32(&out[from..]);
    out.extend(check.to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, b| {
        (0..8).fold(crc ^ u32::from(*b), |c, _| (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1)))
    })
}

fn adler32(bytes: &[u8]) -> u32 {
    let (a, b) = bytes.iter().fold((1u32, 0u32), |(a, b), x| {
        let a = (a + u32::from(*x)) % 65_521;
        (a, (b + a) % 65_521)
    });
    (b << 16) | a
}

fn base64(bytes: &[u8]) -> String {
    const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let n = group.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            // A group of one or two bytes is padded with `=`.
            out.push(if i <= group.len() { SET[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}
