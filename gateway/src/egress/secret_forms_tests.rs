//! Every value here is made up and put together from parts while the test runs.

use super::{find, key_block, searched_again, AGAIN_TOTAL_MAX, AGAIN_VALUE_MAX};
use crate::egress::redact_secrets_and_pii;
use std::time::{Duration, Instant};

const MARK: &str = "[REDACTED_SECRET]";

fn body(chars: &str, len: usize) -> String {
    chars.chars().cycle().take(len).collect()
}

fn join(parts: &[&str]) -> String {
    parts.concat()
}

fn clean(text: &str) -> String {
    redact_secrets_and_pii(text).0
}

/// One made-up value of every form, each no longer than it has to be.
fn samples() -> Vec<String> {
    let mixed = "a1B2c3D4";
    let capitals = "Q7RZ";
    let mut out: Vec<String> = [
        (["gh", "s_"], mixed, 20),
        (["gh", "u_"], mixed, 20),
        (["gh", "r_"], mixed, 20),
        (["gl", "pat-"], mixed, 20),
        (["xo", "xa-"], mixed, 10),
        (["xo", "xr-"], mixed, 10),
        (["xa", "pp-"], mixed, 10),
        (["h", "f_"], mixed, 30),
        (["gs", "k_"], mixed, 20),
        (["xa", "i-"], mixed, 20),
        (["AI", "za"], mixed, 30),
        (["sk_", "live_"], mixed, 10),
        (["sk_", "test_"], mixed, 10),
        (["rk_", "live_"], mixed, 10),
        (["wh", "sec_"], mixed, 16),
        (["np", "m_"], mixed, 30),
        (["py", "pi-"], mixed, 50),
        (["AS", "IA"], capitals, 16),
        (["sk", "-ant-"], mixed, 8),
        (["sk", "-proj-"], mixed, 8),
        (["sk", "-or-"], mixed, 8),
        (["s", "k-"], mixed, 17),
        (["AIza", "Sy"], mixed, 8),
        (["gh", "p_"], mixed, 8),
        (["gh", "o_"], mixed, 8),
        (["github", "_pat_"], mixed, 8),
        (["xo", "xb-"], mixed, 8),
        (["xo", "xp-"], mixed, 8),
        (["AK", "IA"], capitals, 16),
    ]
    .iter()
    .map(|(start, chars, len)| join(&[start[0], start[1], &body(chars, *len)]))
    .collect();
    out.push(join(&["ey", "J", &body(mixed, 12), ".", &body(mixed, 8), ".", &body(mixed, 8)]));
    out
}

#[test]
fn every_form_is_found_wherever_it_stands() {
    let around: &[(&str, &str)] = &[
        ("", ""),
        ("use ", " now"),
        ("\"", "\""),
        ("'", "'"),
        ("`", "`"),
        ("(", ")"),
        ("[", "]"),
        ("{", "}"),
        ("<", ">"),
        ("KEY=", ""),
        ("key:", ""),
        ("line one\nthe key is ", "\nline three"),
        ("", ",next"),
        ("first,", ""),
        ("see ", "."),
        ("url?t=", "&page=2"),
        (r#"{"a":"first "#, r#"\nlast"}"#),
    ];
    for value in samples() {
        for (before, after) in around {
            let text = join(&[before, &value, after]);
            // An AWS id that opens a word takes what stands with it.
            let aws = value.starts_with("AKIA") || value.starts_with("ASIA");
            let kept = match *after {
                ",next" if aws => "",
                r#"\nlast"}"# if aws => r#""}"#,
                other => other,
            };
            assert_eq!(clean(&text), join(&[before, MARK, kept]), "{text}");
        }
    }
}

#[test]
fn a_value_that_is_too_short_or_inside_a_word_stays() {
    for value in samples().into_iter().take(18) {
        let short = &value[..value.len() - 1];
        assert_eq!(clean(short), short);
        let inside = join(&["ta", &value]);
        assert_eq!(clean(&inside), inside);
    }
}

#[test]
fn ordinary_words_and_file_names_stay() {
    let text = "risk-assessment task-runner sk-learn hf_hub_download gsk_notes.md xai-explainability-notes.txt \
                npm_config_registry pypi-mirror-setup.toml sk_test_fixture whsec_handling.rs ASIAPACIFICMARKETS \
                ASIA-PACIFIC-REGION AIzaNotes.md glpat-format.md eyJ.config.json the bearer of news \
                https://example.com:8080/a@b mailto:someone git@example.com:org/repo.git https://user@example.com \
                -----BEGIN CERTIFICATE----- and the line -----BEGIN PRIVATE KEY----- on its own";
    assert_eq!(redact_secrets_and_pii(text), (text.to_string(), 0));
}

#[test]
fn a_private_key_block_is_removed_whole() {
    let line = body("MIIabc123+/", 64);
    for label in ["PRIVATE KEY", "RSA PRIVATE KEY", "OPENSSH PRIVATE KEY", "PGP PRIVATE KEY BLOCK"] {
        let block = join(&["-----BEGIN ", label, "-----\n", &line, "\nQQ==\n-----END ", label, "-----"]);
        assert_eq!(clean(&join(&["before\n", &block, "\nafter"])), join(&["before\n", MARK, "\nafter"]));
        let written = block.replace('\n', r"\n");
        assert_eq!(clean(&join(&[r#"{"k":""#, &written, r#""}"#])), join(&[r#"{"k":""#, MARK, r#""}"#]));
    }
    // With the closing line cut off, the key text still goes.
    let cut = join(&["-----BEGIN ", "PRIVATE KEY", "-----\n", &line, "\n", &line, "\nand then words"]);
    assert_eq!(clean(&cut), join(&[MARK, "\nand then words"]));
}

#[test]
fn placeholders_and_near_service_defaults_stay() {
    for text in [
        "postgres://app:${DB_PASSWORD}@db.example.com/x",
        "postgres://app:$DB_PASSWORD@db.example.com/x",
        "postgres://app:{{db_password}}@db.example.com/x",
        "postgres://app:<password>@db.example.com/x",
        "postgres://app:%DB_PASSWORD%@db.example.com/x",
        "postgres://app:*****@db.example.com/x",
        "postgres://app:xxxxxxxx@db.example.com/x",
        "postgres://app:XXXX@db.example.com/x",
        "postgres://postgres:postgres@localhost:5432/app",
        "postgres://postgres:postgres@db/app",
        "amqp://guest:guest@127.0.0.1:5672",
        "redis://redis:redis@[::1]:6379",
        "(see mysql://root:root@localhost)",
    ] {
        assert_eq!(redact_secrets_and_pii(text), (text.to_string(), 0));
    }
    // Each of these is near one that stays.
    for (before, password, after) in [
        ("postgres://app:", "${DB_PASSWORD}x", "@db.example.com/x"),
        ("postgres://app:", "$9secret", "@db.example.com/x"),
        ("postgres://app:", "100%sure%", "@db.example.com/x"),
        ("postgres://app:", "{{a}}b", "@db.example.com/x"),
        ("postgres://app:", "**x9*", "@db.example.com/x"),
        ("postgres://postgres:", "postgres", "@db.example.com/x"),
        ("postgres://postgres:", "postgres", "@10.0.0.5/x"),
        ("postgres://postgres:", "postgres", "@127.example.com/x"),
        ("redis://redis:", "redis", "@[2001:db8::1]:6379"),
        ("postgres://postgres:", "Postgres1", "@localhost/x"),
        ("postgres://admin:", "postgres", "@localhost/x"),
    ] {
        let text = join(&[before, password, after]);
        assert_eq!(clean(&text), join(&[before, MARK, after]), "{text}");
    }
}

#[test]
fn a_hyphenated_name_that_begins_like_a_key_stays() {
    for text in [
        "class=\"sk-circle-fading-dot\"",
        ".sk-circle-fading-dot { }",
        "icon sk-circle-fading-dot",
        "sk-ant-colony-optimisation",
        "sk-proj-settings-page-layout",
        "sk-or-another-long-file-name",
    ] {
        assert_eq!(redact_secrets_and_pii(text), (text.to_string(), 0));
    }
    for start in [["s", "k-"], ["sk", "-ant-"], ["sk", "-proj-"], ["sk", "-or-"]] {
        for body in ["abcdefghij7klmnopqrs", "abcdefghijKklmnopqrs"] {
            assert_eq!(clean(&join(&[start[0], start[1], body])), MARK);
        }
    }
}

#[test]
fn a_value_found_once_is_removed_wherever_it_stands() {
    let long = body("z9Y8x7W6", 16);
    let short = body("q1R2s3T4", 15);
    let glued = join(&["pre", &long, "post ", &short, "post"]);
    let text = join(&["Bearer ", &long, " Bearer ", &short, "; ", &glued, " and ", &short]);
    // The short one stays inside a longer word.
    let kept = join(&["pre", MARK, "post ", &short, "post"]);
    assert_eq!(clean(&text), join(&["Bearer ", MARK, " Bearer ", MARK, "; ", &kept, " and ", MARK]));
    for start in [["gh", "p_"], ["github", "_pat_"], ["AK", "IA"], ["s", "k-"], ["gh", "s_"]] {
        let token = join(&[start[0], start[1], &body("A1B2C3D4", 20)]);
        let text = join(&["x", &token, " y", &token, "z ", &token]);
        assert_eq!(clean(&text), join(&["x", MARK, " y", MARK, "z ", MARK]));
    }
    // Values that begin alike or end alike are each found.
    let first = join(&["gh", "p_", "aaaabbbb1111"]);
    let second = join(&["gh", "p_", "aaaabbbb1111cccc"]);
    let text = join(&[&first, " ", &second, " q", &second, " q", &first, "bbbq"]);
    assert_eq!(clean(&text), join(&[MARK, " ", MARK, " q", MARK, " q", MARK, "bbbq"]));
    // One begins inside the other's beginning.
    let outer = join(&["gh", "p_", "aaaaghp_bbbb1111"]);
    let inner = join(&["gh", "p_", "cccc2222dddd3333"]);
    let cut = join(&["x", &outer[..12], &inner[4..]]);
    let text = join(&[&outer, " ", &inner, " ", &cut]);
    assert!(!clean(&text).contains(&inner[4..]), "{}", clean(&text));
}

/// Forms of several kinds, each long enough to be looked for anywhere.
fn long_forms() -> Vec<String> {
    let mut out: Vec<String> = [
        ["sk", "-ant-"], ["sk", "-proj-"], ["sk", "-or-"], ["s", "k-"], ["AIza", "Sy"], ["gh", "p_"], ["gh", "o_"],
        ["github", "_pat_"], ["xo", "xb-"], ["xo", "xp-"],
    ]
    .iter()
    .map(|start| join(&[start[0], start[1], &body("a1B2c3D4", 24)]))
    .collect();
    out.push(join(&["AK", "IA", &body("Q7RZ", 16)]));
    out.push(join(&["ey", "J", &body("a1B2", 12), ".", &body("a1B2", 8), ".", &body("a1B2", 8)]));
    out
}

#[test]
fn a_found_key_is_removed_however_it_is_written_elsewhere() {
    for key in long_forms() {
        for (before, after) in [("x\\n", ""), ("token", ""), ("_", "_"), ("-", ""), ("a", "z")] {
            let text = join(&[&key, " and ", before, &key, after]);
            let gone = clean(&text);
            assert!(!gone.contains(&key), "{text} -> {gone}");
        }
    }
}

#[test]
fn a_very_long_value_is_not_searched_for_again() {
    let long = "a".repeat(AGAIN_VALUE_MAX + 1);
    let many: Vec<String> = (0..400).map(|n| format!("{n:08}{}", "b".repeat(8000))).collect();
    let mut values: Vec<&str> = vec![&long, "kept-value-0001"];
    values.extend(many.iter().map(String::as_str));
    values.push("kept-value-0001");
    let chosen = searched_again(&values);
    assert!(chosen.iter().all(|v| v.len() <= AGAIN_VALUE_MAX));
    assert!(chosen.iter().map(|v| v.len()).sum::<usize>() <= AGAIN_TOTAL_MAX);
    assert_eq!(chosen.iter().filter(|v| **v == "kept-value-0001").count(), 1);
    // In a text, the long one still goes where it stands, and the key beside it
    // is still found again.
    let big = join(&["gh", "p_", &long]);
    let key = join(&["gh", "p_", &body("a1B2c3D4", 24)]);
    let text = join(&[&big, " ", &key, " x", &key]);
    assert_eq!(clean(&text), join(&[MARK, " ", MARK, " x", MARK]));
}

#[test]
fn a_bare_start_in_code_stays() {
    for start in [["gh", "p_"], ["sk", "-ant-"], ["github", "_pat_"], ["AIza", "Sy"], ["xo", "xb-"]] {
        let bare = join(&[start[0], start[1]]);
        let text = join(&["if t.starts_with(\"", &bare, "\") { my_", &bare, "total(); ", &bare, "a1B }"]);
        assert_eq!(redact_secrets_and_pii(&text), (text.clone(), 0));
        assert_eq!(clean(&join(&[&bare, "a1B2"])), MARK);
    }
}

#[test]
fn a_web_token_needs_two_dots() {
    let one = join(&["ey", "J", &body("a1B2", 20), ".", &body("a1B2", 20)]);
    assert_eq!(clean(&one), one);
    assert_eq!(clean(&join(&[&one, ".", "sig1"])), MARK);
}

#[test]
fn only_the_id_is_taken_after_an_aws_start() {
    let rest = body("aZ+/9q", 60);
    for start in ["AK", "AS"] {
        let id = join(&[start, "IA", &body("Q7RZ", 16)]);
        assert_eq!(clean(&join(&["data:image/png;base64,iVBOR/", &id, &rest])), join(&["data:image/png;base64,iVBOR/", MARK, &rest]));
        assert_eq!(clean(&join(&["KEY=", &id, ".tail"])), join(&["KEY=", MARK, ".tail"]));
    }
    // A word that begins with AKIA goes whole.
    let longer = join(&["AK", "IA", &body("Q7RZ", 17)]);
    assert_eq!(clean(&join(&["(", &longer, ")"])), join(&["(", MARK, ")"]));
    for stays in [join(&["x/", &longer]), join(&["AS", "IA", &body("Q7RZ", 17)])] {
        assert_eq!(clean(&stays), stays);
    }
}

#[test]
fn a_name_of_short_parts_stays_and_anything_else_goes() {
    let stays = ["sk-col-12-offset-md-6", "sk-col-md-6-offset-md-123", "sk-grid-col-span-2-row"];
    for text in stays {
        assert_eq!(redact_secrets_and_pii(text), (text.to_string(), 0));
    }
    for tail in [
        "col-12-offset-md-6789", "Col-12-offset-md-6", "col-12-offset-md-a1", "abcdefghijk-12-offset", "col-12-offset.md-6x1",
        "abcdefghij7-123456789012",
    ] {
        assert_eq!(clean(&join(&["s", "k-", tail])), MARK, "{tail}");
    }
}

#[test]
fn placeholders_in_addresses_and_after_bearer_stay() {
    for text in [
        "postgres://app:{password}@db.example.com/x",
        "postgres://app:{db.password}@db.example.com/x",
        "postgres://app:${process.env.DB_PASS}@db.example.com/x",
        "postgres://app:$(DB_PASS)@db.example.com/x",
        "postgres://app:$DB_PASS_2@db.example.com/x",
        "http://localhost:3000,admin@example.com",
        "see http://localhost:3000 admin@example.com",
        "[http://localhost:3000](admin@example.com)",
        "Authorization: `Bearer ${this.options.accessToken}`",
        "\"Authorization\": \"Bearer {{access_token}}\"",
        "Authorization: Bearer <your-access-token>",
        "Authorization: Bearer %ACCESS_TOKEN%",
        "Authorization: Bearer $(SERVICE_TOKEN)",
        "headers[auth] = `Bearer ${session.accessToken}`);",
        "f\"Bearer {self.access_token}\"",
        "Bearer [REDACTED_SECRET] and Bearer \"[REDACTED_SECRET]\".",
    ] {
        assert_eq!(redact_secrets_and_pii(text), (text.to_string(), 0));
    }
    for (before, value, after) in [
        ("postgres://app:", "$tr0ngPassw0rd", "@db.example.com/x"),
        ("postgres://app:", "${a}b}", "@db.example.com/x"),
        ("Bearer ", "$OPENROUTER_API_KEY", ""),
    ] {
        let gone = clean(&join(&[before, value, after]));
        assert!(!gone.contains(value.trim_start_matches('$')), "{gone}");
    }
    let value = body("z9Y8x7W6", 20);
    for near in [join(&["REDACTED_", &value]), join(&["[REDACTED_SECRET]", &value])] {
        assert_eq!(clean(&join(&["Bearer ", &near])), join(&["Bearer ", MARK]));
    }
    let object = join(&["{\"k\":\"", &value, "\",\"n\":\"", &value, "x\"}"]);
    assert_eq!(clean(&join(&["Bearer ", &object, " next"])), join(&["Bearer ", MARK, " next"]));
}

#[test]
fn a_word_made_long_by_a_marker_is_settled_in_one_call() {
    let text = join(&["Bearer ab,", "gh", "p_", "a1B2"]);
    let once = clean(&text);
    assert_eq!(clean(&once), once);
    assert!(!once.contains("ab,"), "{once}");
}

#[test]
fn a_character_that_does_not_show_does_not_end_a_key() {
    let key = join(&["gh", "p_", &body("a1B2c3D4", 24)]);
    let new = join(&["np", "m_", &body("a1B2c3D4", 30)]);
    let dashed = join(&["sk", "-ant-", &body("a1B2c3D4", 24)]);
    for hidden in ['\u{200b}', '\u{ad}', '\u{200d}', '\u{2060}', '\u{feff}', '\u{fe0f}'] {
        for whole in [&key, &new, &dashed] {
            for at in [1, 9] {
                let mut split = whole.clone();
                split.insert(at, hidden);
                assert_eq!(clean(&join(&["é ", &split, " é"])), join(&["é ", MARK, " é"]), "{:?} at {at}", hidden);
            }
        }
    }
    for hyphen in ["\u{2010}", "\u{2011}"] {
        assert_eq!(clean(&dashed.replace('-', hyphen)), MARK);
    }
    // Where such a character stands between words, the key after it goes too.
    assert_eq!(clean(&join(&["word\u{200b}", &key])), join(&["word\u{200b}", MARK]));
}

#[test]
fn text_that_names_a_key_block_stays() {
    let line = body("MIIabc123+/", 64);
    let begin = join(&["-----BEGIN ", "PRIVATE KEY", "-----"]);
    let end = join(&["-----END ", "PRIVATE KEY", "-----"]);
    let public = join(&["-----BEGIN ", "PUBLIC KEY", "-----\n", &line, "\n-----END ", "PUBLIC KEY", "-----"]);
    for text in [
        join(&["if s.contains(\"", &begin, "\") && s.contains(\"", &end, "\") { load(s) }"]),
        join(&["A file starts with ", &begin, " and ends with ", &end, "."]),
        join(&[&begin, "\nand then words\n", &end]),
        join(&["let a = \"", &begin, "\";\nlet b = \"", &end, "\";"]),
        join(&["It says ", &begin, " at the top.\n", &public]),
    ] {
        assert_eq!(redact_secrets_and_pii(&text), (text.clone(), 0));
    }
    // A closing line of another kind does not close it.
    let other = join(&[&begin, "\n", &line, "\n-----END ", "RSA PRIVATE KEY", "-----"]);
    assert_eq!(clean(&other), join(&[MARK, "\n-----END ", "RSA PRIVATE KEY", "-----"]));
}

#[test]
fn a_key_block_written_as_code_or_with_headers_is_removed_whole() {
    let line = body("MIIabc123+/", 64);
    let begin = join(&["-----BEGIN ", "RSA PRIVATE KEY", "-----"]);
    let end = join(&["-----END ", "RSA PRIVATE KEY", "-----"]);
    for inside in [
        join(&["\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,0011AABB\n\n", &line, "\nQQ==\n"]),
        join(&["\\n\" +\n  \"", &line, "\\n\" +\n  'QQ==\\n' + \""]),
        join(&["\\r\\n", &line, "\\r\\nab\\/cd\\r\\n"]),
        join(&[" ", &line, " ", &line, " QQ== "]),
    ] {
        let block = join(&[&begin, &inside, &end]);
        assert_eq!(clean(&join(&["a ", &block, " b"])), join(&["a ", MARK, " b"]), "{inside}");
    }
}

#[test]
fn a_key_block_without_a_closing_line_is_looked_through_once() {
    let header = join(&["-----BEGIN ", "PRIVATE KEY", "-----\n"]);
    let line = body("MIIabc123+/", 64);
    for one in [header.clone(), join(&[&header, &line, "\n"]), join(&[&header, &body("words and ", 150), "\n"])] {
        let text = one.repeat(400);
        let mut scanned = 0;
        for (at, _) in text.match_indices("-----BEGIN ") {
            key_block(&text, at, &mut scanned);
        }
        assert!(scanned > 0 && scanned <= text.len(), "{scanned} of {}", text.len());
    }
}

#[test]
fn only_the_password_of_an_address_is_removed() {
    for (before, password, after) in [
        ("postgres://admin:", "pw-4-test", "@db.local:5432/app"),
        ("see (https://me:", "p@ss!1;{x}", "@example.com)"),
        ("redis://:", "onlypassword", "@localhost"),
    ] {
        let text = join(&[before, password, after]);
        assert_eq!(clean(&text), join(&[before, MARK, after]), "{text}");
    }
}

#[test]
fn a_value_after_bearer_is_removed_wherever_it_stands() {
    let value = body("z9Y8x7W6", 24);
    let text = join(&["Authorization: Bearer ", &value, "\n\"bearer ", &value, "\"\nagain ", &value, ", done"]);
    assert_eq!(clean(&text), join(&["Authorization: Bearer ", MARK, "\n\"bearer ", MARK, "\"\nagain ", MARK, ", done"]));
}

#[test]
fn redacting_again_changes_nothing_and_equal_text_gives_equal_text() {
    let mut text = samples().join(" and ");
    let value = body("z9Y8x7W6", 24);
    text.push_str(&join(&[" Bearer ", &value, " bearer ", &samples()[0], " https://a:", "secret1", "@host "]));
    text.push_str(&join(&["x://u:", "pw1", "@h Bearer x://u:", "pw1", "@h ", crate::egress::WORKSPACE_CANARY_TOKEN]));
    let once = clean(&text);
    assert_eq!(clean(&once), once);
    assert_eq!(redact_secrets_and_pii(&once).1, 0, "{once}");
    assert_eq!(clean(&text), once);
}

#[test]
fn the_time_grows_with_the_length() {
    let header = join(&["-----BEGIN ", "PRIVATE KEY", "-----"]);
    let line = body("abcd1234", 32);
    let pieces = [
        // Starts that are not tokens, many to one unbroken stretch.
        "hf_.".to_string(),
        "eyJ=".to_string(),
        "npm_:".to_string(),
        "sk-.".to_string(),
        "sk-ab-".to_string(),
        "://a:$(".to_string(),
        "AKIAx.".to_string(),
        "://".to_string(),
        "://a:".to_string(),
        "bearer ".to_string(),
        header.clone(),
        join(&[&header, "\n", &line, "\n"]),
        join(&["Bearer ", &line, " "]),
        "words and, more: words = here. ".to_string(),
    ];
    let mut texts: Vec<String> = pieces.iter().map(|p| p.repeat(1_000_000 / p.len())).collect();
    // Many different values, each to be looked for again.
    texts.push((0..20_000).map(|n| format!("Bearer {line}{n:05} ")).collect());
    texts.push((0..30_000).map(|n| join(&["gh", "p_", &format!("{n:020} ")])).collect());
    let start = Instant::now();
    for text in texts {
        let found = find(&text);
        assert!(found.windows(2).all(|w| w[0].1 <= w[1].0));
    }
    // Far above what one pass needs, far below what a pass per start would.
    assert!(start.elapsed() < Duration::from_secs(60), "{:?}", start.elapsed());
}

#[test]
fn a_value_after_bearer_may_begin_with_any_character() {
    let value = body("abcdefgh", 16);
    for first in ["\u{201c}", "\u{2026}", "\u{2013}", "\u{ab}", "\u{1f600}", "\u{e9}\u{2026}", "\u{2018}"] {
        let text = join(&["Authorization: Bearer ", first, &value, "\u{201d}"]);
        let gone = clean(&text);
        assert!(!gone.contains(&value), "{gone}");
        assert_eq!(clean(&gone), gone);
    }
}

#[test]
fn any_mix_of_starts_and_characters_is_settled_in_one_call() {
    let mut pieces: Vec<String> = [
        "Bearer ", "://", "u:", "@", "host.example ", " ", "\n", "\\n", "\"", "'", "`", ".", ",", ";", ":", "=", "/", "+",
        "-", "_", "{", "}", "<", ">", "$", "%", "(", ")", "[", "]", "\u{201c}", "\u{201d}", "\u{2026}", "\u{2013}",
        "\u{ab}", "\u{e9}", "\u{8f93}", "\u{1f600}", "\u{a0}", "\u{200b}", "\u{ad}", "\u{2011}", "\u{feff}",
        "[REDACTED_SECRET]", "[REDACTED_CANARY]", "[REDACTED_", "REDACTED_", "SECRET]",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    pieces.extend(long_forms().iter().map(|key| key[..key.len().min(12)].to_string()));
    pieces.extend(samples());
    for kind in ["PRIVATE KEY", "PUBLIC KEY"] {
        pieces.push(join(&["-----BEGIN ", kind, "-----"]));
        pieces.push(join(&["-----END ", kind, "-----"]));
    }
    for len in [1, 3, 8, 16, 20, 40, 64] {
        pieces.push(body("a1B2c3D4e5", len));
        pieces.push(body("Q7RZ", len));
    }
    let mut seed: u64 = 0x2026_1223;
    let mut next = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    for round in 0..6000 {
        let mut text = String::new();
        for _ in 0..1 + next(14) {
            text.push_str(&pieces[next(pieces.len())]);
        }
        let once = clean(&text);
        assert_eq!(clean(&once), once, "round {round}: {text:?}");
    }
}

#[test]
fn what_stands_with_an_aws_id_goes_with_it() {
    let id = join(&["AK", "IA", &body("Q7RZ", 16)]);
    let secret = join(&["wJalrXUtnFEMI/K7MDENG/", &body("bPxRfiCY", 18)]);
    for between in [":", ",", "\",\"", "/", "|", ";"] {
        for (before, after) in [("", ""), ("\"", "\""), ("(", ")")] {
            let text = join(&["use ", before, &id, between, &secret, after, " now"]);
            let gone = clean(&text);
            assert!(!gone.contains(&secret) && !gone.contains(&id) && gone.ends_with(" now"), "{text} -> {gone}");
        }
    }
    // The id is also found again on its own.
    let text = join(&[&id, ":", &secret, " and x", &id]);
    assert_eq!(clean(&text), join(&[MARK, " and x", MARK]));
}

#[test]
fn a_random_value_between_brackets_after_bearer_goes() {
    let value = body("9f8e7d6c5b4a", 32);
    for (open, close) in [("<", ">"), ("{", "}"), ("${", "}"), ("%", "%"), ("{{", "}}"), ("$(", ")")] {
        let text = join(&["Bearer ", open, &value, close]);
        assert!(!clean(&text).contains(&value), "{}", clean(&text));
    }
    for stays in ["Bearer <your-access-token-here-2>", "Bearer ${OAUTH2_ACCESS_TOKEN_V2}", "Bearer {accessTokenForTheService}"] {
        assert_eq!(redact_secrets_and_pii(stays), (stays.to_string(), 0));
    }
}

#[test]
fn a_key_block_is_removed_in_any_layout() {
    let begin = join(&["-----BEGIN ", "RSA PRIVATE KEY", "-----"]);
    let end = join(&["-----END ", "RSA PRIVATE KEY", "-----"]);
    let lines: Vec<String> = ["MIIabc123+/", "Qx9/zK+7mLp", "aB3dE6gH9jK"].iter().map(|c| body(c, 64)).collect();
    let last = body("Zm9v", 8);
    let all = [begin.as_str(), &lines[0], &lines[1], &lines[2], &last, &end];
    let check = |name: &str, text: String| {
        let gone = clean(&join(&["before\n", &text, "\nafter"]));
        for line in lines.iter().chain([&last]) {
            assert!(!gone.contains(line.as_str()), "{name}: {gone}");
        }
        assert!(gone.starts_with("before\n") && gone.ends_with("\nafter"), "{name}: {gone}");
        assert!(!gone.contains("END RSA"), "{name}: {gone}");
    };
    for prefix in [
        "-", "+", "> ", "# ", "// ", "keys/dev.pem:12:", "keys/dev.pem-3-", "  7 ", "2026-01-01T00:00:00Z INFO app: ", "- ",
        "| ", "\u{a0}\u{a0}", "    ",
    ] {
        check(prefix, all.iter().map(|l| join(&[prefix, l])).collect::<Vec<_>>().join("\n"));
    }
    for between in ["<br>", "<br/>\n", "&#10;", "%0A", "^M\n", "\\n", "\\r\\n", " ", "\r\n"] {
        check(between, all.join(between));
    }
    let php = all.iter().map(|l| join(&["\"", l, "\\n\""])).collect::<Vec<_>>().join(" .\n");
    check("php", php);
    check("comment after BEGIN", all.join("\n").replacen('\n', " # the dev key\n", 1));
    let comment = [&all[..2], &["# rotate this every quarter"], &all[2..]].concat();
    check("comment in the middle", comment.join("\n"));
    // Without a closing line, also after header lines.
    for head in ["", "Proc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,0011AABB\n\n", "Comment: a dev key\n\n"] {
        let open = join(&[&begin, "\n", head, &lines[0], "\n", &lines[1], "\n", &last, "\n"]);
        assert_eq!(clean(&join(&["a\n", &open, "that was all"])), "a\n[REDACTED_SECRET]\nthat was all", "{head}");
    }
    // Code that only names the two lines stays, whatever comes later.
    let named = join(&["split(\"", &begin, "\", \"", &end, "\")\nlet digest = \"", &lines[0], "\";"]);
    assert_eq!(clean(&named), named);
}

/// Characters drawn from `from` by a fixed-seed generator.
fn random(seed: &mut u64, from: &str, len: usize) -> String {
    let from: Vec<char> = from.chars().collect();
    (0..len)
        .map(|_| {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            from[(*seed % from.len() as u64) as usize]
        })
        .collect()
}

const BASE64: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[test]
fn a_random_key_block_leaves_no_key_text_however_it_is_written() {
    let begin = join(&["-----BEGIN ", "PRIVATE KEY", "-----"]);
    let end = join(&["-----END ", "PRIVATE KEY", "-----"]);
    type Written = fn(&str) -> String;
    let layouts: [(&str, usize, &str, &str, Written); 7] = [
        ("plain", 64, "\n", "", |line| line.to_string()),
        ("json", 64, "\\n", "", |line| line.to_string()),
        ("json with slashes", 64, "\\n", "", |line| line.replace('/', "\\/")),
        ("unicode escapes", 64, "\\n", "", |line| line.replace('+', "\\u002b").replace('/', "\\u002f")),
        ("short lines", 32, "\n", "", |line| line.to_string()),
        ("percent", 64, "%0A", "", |line| line.replace('+', "%2B").replace('/', "%2F")),
        ("diff", 64, "\n", "-", |line| line.replace('/', "&#x2F;")),
    ];
    let mut seed: u64 = 0x2026_1223;
    for (name, width, between, prefix, written) in layouts {
        for round in 0..200 {
            let mut lines: Vec<String> = (0..6).map(|_| written(&random(&mut seed, BASE64, width))).collect();
            lines.push(written(&random(&mut seed, BASE64, 12)));
            for closed in [true, false] {
                let mut all = vec![begin.clone()];
                all.extend(lines.iter().cloned());
                if closed {
                    all.push(end.clone());
                }
                let text = all.iter().map(|line| join(&[prefix, line])).collect::<Vec<_>>().join(between);
                let gone = clean(&text);
                // Without the closing line, all but the last two lines are checked.
                let must_go = if closed { lines.len() } else { lines.len() - 2 };
                for line in &lines[..must_go] {
                    let left = line.as_bytes().windows(16).find(|w| gone.contains(std::str::from_utf8(w).unwrap()));
                    assert!(left.is_none(), "{name} {round} closed {closed}: {gone}");
                }
            }
        }
    }
}

#[test]
fn a_random_key_block_is_followed_through_escapes() {
    let begin = join(&["-----BEGIN ", "PRIVATE KEY", "-----"]);
    type Written = fn(&str) -> String;
    let layouts: [(&str, &str, Written); 4] = [
        ("slashes", "\\n", |line| line.replace('/', "\\/")),
        ("unicode escapes", "\\n", |line| line.replace('+', "\\u002b").replace('/', "\\u002f")),
        ("capital escapes", "\\n", |line| line.replace('+', "\\u002B").replace('/', "\\u002F")),
        ("slashes, real lines", "\n", |line| line.replace('/', "\\/")),
    ];
    let mut seed: u64 = 0x2026_1224;
    for (name, between, written) in layouts {
        for round in 0..300 {
            let mut lines: Vec<String> = (0..4).map(|_| written(&random(&mut seed, BASE64, 64))).collect();
            // A last full line that escapes cut into pieces, the last too
            // short to count, and then a short line with an escape in it.
            // `BASE64` without `+` and `/`, so that the first piece is whole.
            let cut = ["Qz7", &random(&mut seed, &BASE64[..62], 37), "/", &random(&mut seed, BASE64, 12), "+", "Ab3"].concat();
            lines.push(written(&cut));
            lines.push(written(&[&random(&mut seed, BASE64, 6), "/+", &random(&mut seed, BASE64, 6)].concat()));
            let open = join(&[&begin, between, &lines.join(between)]);
            assert_eq!(clean(&open), MARK, "{name} {round}: {open}");
            let then = join(&[&open, between, "and then words"]);
            assert_eq!(clean(&then), join(&[MARK, between, "and then words"]), "{name} {round}");
        }
    }
}

#[test]
fn an_aws_secret_after_its_id_and_marks_goes() {
    let id = join(&["AK", "IA", &body("Q7RZ", 16)]);
    let mut seed: u64 = 7;
    for round in 0..200 {
        let secret = random(&mut seed, BASE64, 40);
        for (before, between, after) in [("KEY=", ":", ""), ("KEY=\"", "\":\"", "\""), ("KEY='", "';'", "'"), ("KEY=", ",", " x")] {
            let text = join(&[before, &id, between, &secret, after]);
            assert_eq!(clean(&text), join(&[before, MARK, after]), "{round}: {text}");
        }
    }
    let secret = random(&mut seed, BASE64, 40);
    for kept in [
        join(&[&secret, "a"]),
        secret[..39].to_string(),
        join(&[":::", &secret]),
    ] {
        let between = if kept.starts_with(':') { ":" } else { "," };
        let text = join(&["KEY=", &id, between, &kept]);
        assert_eq!(clean(&text), join(&["KEY=", MARK, between, &kept]), "{text}");
    }
    // Only the id goes; the rest of the object stays readable.
    let line = join(&["{\"id\":\"", &id, "\",\"region\":\"eu-west-1\"}"]);
    assert_eq!(clean(&line), join(&["{\"id\":\"", MARK, "\",\"region\":\"eu-west-1\"}"]));
}

#[test]
fn a_uuid_between_brackets_after_bearer_goes() {
    let mut seed: u64 = 11;
    for _ in 0..200 {
        let parts: Vec<String> = [8, 4, 4, 4, 12].iter().map(|n| random(&mut seed, "0123456789abcdef", *n)).collect();
        let uuid = parts.join("-");
        if uuid.bytes().filter(u8::is_ascii_digit).count() < 8 || !uuid.bytes().any(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        let text = join(&["Bearer <", &uuid, ">"]);
        assert!(!clean(&text).contains(&uuid), "{}", clean(&text));
    }
    for stays in ["Bearer <your-access-token-here-2>", "Bearer <TOKEN_FROM_STEP_2026_12>"] {
        assert_eq!(redact_secrets_and_pii(stays), (stays.to_string(), 0));
    }
}

#[test]
fn code_docs_logs_and_pictures_without_key_text_stay() {
    let begin = join(&["-----BEGIN ", "PRIVATE KEY", "-----"]);
    let mut seed: u64 = 13;
    let hash = random(&mut seed, "0123456789abcdef", 40);
    let picture = random(&mut seed, BASE64, 600);
    for text in [
        join(&["if pem.startswith(\"", &begin, "\"):\n    return load_pem_private_key(pem.encode(), password=None)\n"]),
        join(&["A PEM file starts with `", &begin, "`.\nSee https://example.org/docs/Keys#Format2 for more.\n"]),
        join(&["commit ", &hash, "\n\n    Reject files without ", &begin, "\n\ncommit ", &hash, "\nMerge: 1a2b3c4 5d6e7f8\n"]),
        join(&["![chart](data:image/png;base64,", &picture, ")\n"]),
    ] {
        assert_eq!(redact_secrets_and_pii(&text), (text.clone(), 0));
    }
}
