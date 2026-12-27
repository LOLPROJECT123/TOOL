//! The pictures check, against the stand-in server.

use super::*;
use crate::engine_conformance::checks::judge_at;

/// The bytes of one base64 text.
fn decoded(text: &str) -> Vec<u8> {
    let (mut bits, mut have, mut out) = (0u32, 0, Vec::new());
    for c in text.bytes().take_while(|c| *c != b'=') {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("not base64: {}", c as char),
        };
        bits = bits << 6 | u32::from(value);
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
        }
    }
    out
}

fn crc(bytes: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for b in bytes {
        c ^= u32::from(*b);
        for _ in 0..8 {
            c = if c & 1 == 1 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 };
        }
    }
    c ^ 0xffff_ffff
}

/// Every chunk of a PNG, with its check sum looked at.
fn chunks(png: &[u8]) -> Vec<(String, Vec<u8>)> {
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let (mut at, mut found) = (8, Vec::new());
    while at < png.len() {
        let n = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
        let body = &png[at + 4..at + 8 + n];
        assert_eq!(png[at + 8 + n..at + 12 + n], crc(body).to_be_bytes());
        found.push((String::from_utf8_lossy(&body[..4]).into_owned(), body[4..].to_vec()));
        at += 12 + n;
    }
    found
}

#[test]
fn each_request_holds_a_small_sound_picture_and_a_question_that_names_no_colour() {
    let mut lefts = Vec::new();
    let requests = Check::Pictures.requests();
    assert_eq!(requests.len(), 2);
    for (_, body) in requests {
        let body: Value = serde_json::from_str(body).unwrap();
        let parts = &body["messages"][0]["content"];
        let question = parts[0]["text"].as_str().unwrap().to_ascii_lowercase();
        for colour in ["yellow", "purple", "green", "red"] {
            assert!(!question.split_whitespace().any(|w| w == colour), "{question}");
        }
        let url = parts[1]["image_url"]["url"].as_str().unwrap();
        let png = decoded(url.strip_prefix("data:image/png;base64,").expect("nothing is fetched"));
        assert!(png.len() < 1000, "{}", png.len());
        let chunks = chunks(&png);
        let names: Vec<&str> = chunks.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(names, ["IHDR", "PLTE", "IDAT", "IEND"]);
        assert_eq!(chunks[0].1, [0, 0, 0, 64, 0, 0, 0, 64, 1, 3, 0, 0, 0]);
        lefts.push(chunks[1].1[..3].to_vec());
        assert_ne!(chunks[1].1[..3], chunks[1].1[3..]);
        // One stored block: its two lengths, the rows, and their Adler-32.
        let data = &chunks[2].1;
        let rows = &data[7..data.len() - 4];
        assert_eq!(data[..3], [0x78, 0x01, 0x01]);
        assert_eq!(u16::from_le_bytes([data[3], data[4]]) as usize, rows.len());
        assert_eq!(u16::from_le_bytes([data[5], data[6]]), !(rows.len() as u16));
        let (mut a, mut b) = (1u32, 0u32);
        for x in rows {
            a = (a + u32::from(*x)) % 65_521;
            b = (b + a) % 65_521;
        }
        assert_eq!(data[data.len() - 4..], (b << 16 | a).to_be_bytes());
        assert_eq!(rows.len(), 64 * 9);
        for row in rows.chunks(9) {
            assert_eq!(row, [0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]);
        }
    }
    assert_ne!(lefts[0], lefts[1], "one answer would do for both");
}

#[test]
fn only_the_colour_of_that_picture_is_right() {
    let judged = |at, content: &str| judge_at(Check::Pictures, at, &chat(json!({ "content": content })));
    for right in ["Yellow", "yellow.", "The left half is yellow.", "<think>purple or yellow?</think>Yellow"] {
        assert_eq!(judged(0, right).outcome, Outcome::Works, "{right}");
    }
    assert_eq!(judged(1, "Green").outcome, Outcome::Works);
    for wrong in [
        "",
        "Purple",
        "Green",
        "Yellow or purple",
        "It is not yellow",
        "It isn't yellow",
        "No yellow",
        "Neither half: yellow",
        "Left yellow, right purple",
        "I cannot see any picture",
        "Yellow is a colour that I could guess but there is nothing here for me to look at",
    ] {
        let verdict = judged(0, wrong);
        assert_eq!(verdict.outcome, Outcome::DoesNotWork, "{wrong}");
        assert!(verdict.note.contains("does not mean the server is broken"), "{}", verdict.note);
        // An answer can hold the colour and still not pass, and the note
        // stays true then.
        assert!(verdict.note.contains("not with just the colour of the left half"), "{}", verdict.note);
    }
    assert_eq!(judged(1, "yellow").outcome, Outcome::DoesNotWork);
}

#[test]
fn a_server_without_a_vision_part_is_not_tested_and_another_refusal_is_said() {
    let judged = |status, body: &str| judge_at(Check::Pictures, 0, &reply(status, body));
    let none = r#"{"error":{"message":"image input is not supported - hint: you may need to provide the mmproj"}}"#;
    for status in [400, 500, 501] {
        let verdict = judged(status, none);
        assert_eq!(verdict.outcome, Outcome::NotTested, "{status}");
        assert!(verdict.note.contains("No vision part"), "{}", verdict.note);
    }
    let verdict = judged(400, r#"{"error":{"message":"bad content"}}"#);
    assert_eq!((verdict.outcome, verdict.note.as_str()), (Outcome::DoesNotWork, "The server refused the picture (status 400)."));
    assert_eq!(judged(503, "{}").outcome, Outcome::NotTested);
}

fn said(status: &str, content: &str) -> String {
    format!("{status}\n{}", json!({ "choices": [{ "message": { "content": content }, "finish_reason": "stop" }] }))
}

fn pictures_asked(rig: &Rig) -> usize {
    rig.seen().iter().filter(|line| line.starts_with("picture_")).count()
}

#[tokio::test]
async fn one_word_for_both_pictures_does_not_pass() {
    let rig = Rig::started().await;
    for picture in ["picture_yellow", "picture_green"] {
        rig.says(picture, &said("200", "Yellow"));
    }
    let run = rig.checked().await;
    let pictures = one(&run, "pictures");
    assert_eq!((pictures["outcome"].as_str(), pictures["tries"].as_u64()), (Some("does_not_work"), Some(2)), "{run}");
    assert_eq!(pictures_asked(&rig), 4);
    rig.stop().await;
}

#[tokio::test]
async fn no_vision_part_is_asked_once() {
    let rig = Rig::started().await;
    rig.says("picture_yellow", "500\n{\"error\":{\"message\":\"you may need to provide the mmproj\"}}");
    let run = rig.checked().await;
    let pictures = one(&run, "pictures");
    assert_eq!((pictures["outcome"].as_str(), pictures["tries"].as_u64()), (Some("not_tested"), Some(1)), "{run}");
    assert_eq!(pictures_asked(&rig), 1);
    assert_eq!(run["state"], "done");
    rig.stop().await;
}

#[tokio::test]
async fn a_file_changed_between_the_two_pictures_says_the_first_was_sent() {
    let rig = Rig::started().await;
    // The first picture is answered only once the file has been changed.
    rig.says("picture_yellow", &said("held 200", "Yellow"));
    assert_eq!(rig.press().await.0, StatusCode::ACCEPTED);
    rig.until_asked(8).await;
    change(&rig.model);
    std::fs::write(rig.bin.join("go"), "").unwrap();
    let run = rig.finished().await["runs"][0].clone();
    assert_eq!(run["state"], "ended_early", "{run}");
    let pictures = one(&run, "pictures");
    assert_eq!((pictures["outcome"].as_str(), pictures["tries"].as_u64()), (Some("not_tested"), Some(1)), "{run}");
    assert_eq!(
        pictures["note"],
        "TOOL's check before sending refused this model after the first picture was sent, so the second was not."
    );
    assert_eq!(pictures_asked(&rig), 1);
    rig.stop().await;
}

#[tokio::test]
async fn cancel_between_the_two_pictures_ends_the_check() {
    let rig = Rig::started().await;
    rig.says("picture_green", "silent");
    assert_eq!(rig.press().await.0, StatusCode::ACCEPTED);
    rig.until_asked(9).await;
    let (code, _) = call(&rig.app, "POST", "/engine-check/cancel", ROOT, None).await;
    assert_eq!(code, StatusCode::OK);
    let run = rig.finished().await["runs"][0].clone();
    assert_eq!(run["state"], "cancelled", "{run}");
    let pictures = one(&run, "pictures");
    assert_eq!(pictures["outcome"], "not_tested");
    assert_eq!((pictures["note"].as_str(), pictures["tries"].as_u64()), (Some("Cancelled during this check."), Some(1)));
    rig.stop().await;
}
