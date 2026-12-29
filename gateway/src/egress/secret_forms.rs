//! The one list of key and token forms. Redaction and the check on messages to
//! bots both use it. The time grows with the length of the text.

use std::collections::{HashSet, VecDeque};

/// Starts that are a key once a few characters follow, so that code naming only
/// the start stays. Those that begin `sk-` also have to pass the test for names
/// below.
const ALWAYS: &[&str] =
    &["sk-ant-", "sk-proj-", "sk-or-", "AIzaSy", "ghp_", "gho_", "github_pat_", "xoxb-", "xoxp-"];
const ALWAYS_MIN: usize = 4;

/// An AWS key id: its start and then this many capitals and digits.
const AWS: [&str; 2] = ["AKIA", "ASIA"];
const AWS_BODY: usize = 16;
/// The length of the secret that goes with one.
const AWS_SECRET: usize = 40;
/// Start, the characters its body is made of, and the fewest of them.
const SIZED: &[(&str, fn(u8) -> bool, usize)] = &[
    ("ghs_", alnum, 20),
    ("ghu_", alnum, 20),
    ("ghr_", alnum, 20),
    ("glpat-", word, 20),
    ("xoxa-", word, 10),
    ("xoxr-", word, 10),
    ("xapp-", word, 10),
    ("hf_", alnum, 30),
    ("gsk_", alnum, 20),
    ("xai-", alnum, 20),
    ("AIza", word, 30),
    ("sk_live_", alnum, 10),
    ("sk_test_", alnum, 10),
    ("rk_live_", alnum, 10),
    ("whsec_", alnum, 16),
    ("npm_", alnum, 30),
    ("pypi-", word, 50),
];

/// The fewest characters of a password inside an address.
const PASSWORD_MIN: usize = 3;

/// A value this long, once found, is found again inside longer words too.
const ANYWHERE_MIN: usize = 16;

/// Looking for a value again takes many times its size in memory, so a longer
/// one is only removed where it was found, and the values looked for stay under
/// a total.
const AGAIN_VALUE_MAX: usize = 8 * 1024;
const AGAIN_TOTAL_MAX: usize = 1024 * 1024;

fn alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn capital_or_digit(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}

/// Where a token stops: space, quotes, brackets, list marks, and anything
/// outside ASCII.
fn ends_token(b: u8) -> bool {
    !b.is_ascii_graphic()
        || matches!(b, b'"' | b'\'' | b'`' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'<' | b'>' | b',' | b';' | b'|' | b'&' | b'\\')
}

/// A token can start here: the text before is not more of the same word.
fn starts_word(b: &[u8], i: usize) -> bool {
    i == 0 || !word(b[i - 1])
}

/// The unbroken stretch around a token, worked out once however many starts
/// it holds.
#[derive(Default)]
struct Run {
    /// Where the stretch stops.
    stop: usize,
    /// After its last letter, digit, `-` or `_`.
    end: usize,
    /// The second dot counted from the end.
    second_last_dot: Option<usize>,
    /// The last digit or capital letter.
    last_mark: Option<usize>,
    /// From here on, every part between hyphens is a short word or number.
    plain_from: usize,
    /// The second hyphen counted from the end.
    second_last_hyphen: Option<usize>,
}

impl Run {
    fn at(b: &[u8], i: usize) -> Run {
        let stop = b[i..].iter().position(|c| ends_token(*c)).map_or(b.len(), |n| i + n);
        // A block glued to what stands before it is not part of that word.
        let stop = if b[i..stop].ends_with(b"-----BEGIN") { stop - 10 } else { stop };
        let end = b[i..stop].iter().rposition(|c| word(*c)).map_or(i, |n| i + n + 1);
        let second_last_dot = b[i..end].iter().enumerate().rev().filter(|(_, c)| **c == b'.').nth(1).map(|(n, _)| i + n);
        let last_mark = b[i..end].iter().rposition(|c| capital_or_digit(*c)).map(|n| i + n);
        let mut plain_from = i;
        let mut at = i;
        for part in b[i..end].split(|c| *c == b'-') {
            let next = at + part.len() + 1;
            if !is_short_part(part) {
                plain_from = next;
            }
            at = next;
        }
        let second_last_hyphen = b[i..end].iter().enumerate().rev().filter(|(_, c)| **c == b'-').nth(1).map(|(n, _)| i + n);
        Run { stop, end, second_last_dot, last_mark, plain_from, second_last_hyphen }
    }

    /// Whether what follows `from` reads as a name: at least three parts, each
    /// a short word or number, as in "col-12-offset".
    fn is_hyphenated_name(&self, from: usize) -> bool {
        from >= self.plain_from && self.second_last_hyphen.is_some_and(|hyphen| hyphen >= from)
    }
}

/// Small letters, ten at most, or digits, three at most.
fn is_short_part(part: &[u8]) -> bool {
    (1..=10).contains(&part.len()) && part.iter().all(u8::is_ascii_lowercase)
        || (1..=3).contains(&part.len()) && part.iter().all(u8::is_ascii_digit)
}

/// Whether `i` is where a word between spaces begins, leaving out marks before
/// it.
fn opens_spaced_word(b: &[u8], i: usize) -> bool {
    b[..i].iter().rev().take_while(|c| !c.is_ascii_whitespace()).all(|c| !word(*c))
}

/// Whether `rest` begins with an AWS key id and no more capitals or digits.
fn is_aws_id(rest: &[u8]) -> bool {
    let exact = 4 + AWS_BODY;
    AWS.iter().any(|p| rest.starts_with(p.as_bytes()))
        && rest.get(4..exact).is_some_and(|body| body.iter().all(|c| capital_or_digit(*c)))
        && !rest.get(exact).is_some_and(|c| capital_or_digit(*c))
}

/// `end`, which is where an AWS id ends, or the end of its secret when that
/// follows after one to three marks, as in `ID:SECRET` and `"ID":"SECRET"`.
fn with_aws_secret(b: &[u8], end: usize) -> usize {
    let mark = |c: &&u8| matches!(c, b':' | b',' | b'|' | b';' | b'"' | b'\'');
    let marks = b[end..].iter().take(3).take_while(mark).count();
    let secret = b[end + marks..]
        .iter()
        .take(AWS_SECRET + 1)
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'/' | b'+'))
        .count();
    if marks > 0 && secret == AWS_SECRET {
        end + marks + secret
    } else {
        end
    }
}

/// Where the key or token that starts at `i`, in the stretch `run`, ends.
fn token_end(text: &str, i: usize, run: &Run) -> Option<usize> {
    let b = text.as_bytes();
    let rest = &b[i..];
    let length = run.end.saturating_sub(i);
    let starts = |p: &str| rest.starts_with(p.as_bytes());
    // `sk-` and its longer forms are also the start of hyphenated names. A
    // random key all but always has a digit or a capital, and is not made of
    // short words.
    if starts("sk-") && (!run.last_mark.is_some_and(|mark| mark >= i + 3) || run.is_hyphenated_name(i + 3)) {
        return None;
    }
    if AWS.iter().any(|p| starts(p)) {
        let id = is_aws_id(rest);
        // An id that opens a word takes the rest of it, where its secret often
        // stands. Elsewhere only the id goes, so that what follows it, as in a
        // long encoded file, stays.
        if (id || starts("AKIA")) && opens_spaced_word(b, i) {
            let spaced = &text[i..];
            let spaced = &spaced[..spaced.find(char::is_whitespace).unwrap_or(spaced.len())];
            let spaced = spaced.trim_end_matches(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_')));
            if id || spaced.len() >= 16 {
                return Some(i + spaced.len());
            }
        }
        return id.then(|| with_aws_secret(b, i + 4 + AWS_BODY));
    }
    let found = ALWAYS.iter().any(|p| starts(p) && length >= p.len() + ALWAYS_MIN)
        || (starts("sk-") && length >= 20)
        || (starts("eyJ") && length >= 30 && run.second_last_dot.is_some_and(|dot| dot >= i))
        || SIZED.iter().any(|(p, body, min)| {
            starts(p) && rest.get(p.len()..p.len() + min).is_some_and(|first| first.iter().all(|c| body(*c)))
        });
    found.then_some(run.end)
}

/// What redaction leaves behind.
const MARKERS: [&str; 2] = ["[REDACTED_SECRET]", "[REDACTED_CANARY]"];

/// The value after "Bearer", when `i` is at that word.
fn bearer_value(text: &str, i: usize) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    if !b.get(i..i + 6)?.eq_ignore_ascii_case(b"bearer") || (i > 0 && b[i - 1].is_ascii_alphanumeric()) {
        return None;
    }
    let after = &text[i + 6..];
    let value = after.trim_start();
    if value.len() == after.len() {
        return None;
    }
    let value_word = &value[..value.find(char::is_whitespace).unwrap_or(value.len())];
    if value_word.len() < 16 {
        return None;
    }
    let marks = ['"', '\'', '`', ',', ';', ':', '.'];
    let mut bare = value_word.trim_matches(marks);
    if !bare.starts_with("$(") {
        // The end of a call the header was written in.
        bare = bare.trim_end_matches(')').trim_end_matches(marks);
    }
    // `$NAME` alone is removed here.
    if is_placeholder(bare, false) && !holds_a_random_run(bare) {
        return None;
    }
    // A password already removed from an address has made the word longer.
    if value_word.contains(":[REDACTED_SECRET]@") {
        return None;
    }
    let inside = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    // An object on one line holds several quoted pieces, so it goes whole.
    let object = value_word.starts_with('{');
    let mut lead = if object { 0 } else { value_word.find(inside)? };
    let quoted = if object { None } else { value_word[lead..].find(['"', '\'', '`']) };
    let stop = quoted.map_or(value_word.len(), |n| lead + n);
    if lead > 0 && MARKERS.iter().any(|m| value_word.get(lead - 1..).is_some_and(|v| v.starts_with(m))) {
        lead -= 1;
        // A whole marker with nothing but marks after it is no value.
        let marker = MARKERS.iter().find(|m| value_word[lead..].starts_with(**m))?;
        if !value_word[lead + marker.len()..stop].contains(char::is_alphanumeric) {
            return None;
        }
    }
    let token = value_word[lead..stop].trim_end_matches(|c: char| !(inside(c) || (object && c == '}')));
    if token.is_empty() {
        return None;
    }
    let start = text.len() - value.len() + lead;
    Some((start, start + token.len()))
}

/// Twenty or more letters and digits in a row, with both among them, or that
/// many in all with eight digits or more, as in a UUID. No placeholder's name
/// has either.
pub(crate) fn holds_a_random_run(value: &str) -> bool {
    let all = value.bytes().filter(u8::is_ascii_alphanumeric).count();
    let digits = value.bytes().filter(u8::is_ascii_digit).count();
    if all >= 20 && digits >= 8 && all > digits {
        return true;
    }
    value.split(|c: char| !c.is_ascii_alphanumeric()).any(|part| {
        part.len() >= 20 && part.bytes().any(|c| c.is_ascii_digit()) && part.bytes().any(|c| c.is_ascii_alphabetic())
    })
}

/// Whether this stands for a password or a token: `${NAME}`, `$(NAME)`,
/// `{NAME}`, `{{…}}`, `<…>`, `%NAME%`, a row of `*` or `x`, or, with `dollar`,
/// `$NAME` in capitals.
fn is_placeholder(value: &str, dollar: bool) -> bool {
    let name = |s: &str| {
        !s.is_empty()
            && !s.starts_with(|c: char| c.is_ascii_digit())
            && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'?'))
    };
    let constant = |s: &str| {
        !s.is_empty()
            && !s.starts_with(|c: char| c.is_ascii_digit())
            && s.bytes().all(|c| capital_or_digit(c) || c == b'_')
    };
    let between = |open: &str, close: &str| value.strip_prefix(open).and_then(|p| p.strip_suffix(close));
    between("${", "}").is_some_and(name)
        || between("$(", ")").is_some_and(name)
        || between("{", "}").is_some_and(name)
        || (dollar && value.strip_prefix('$').is_some_and(constant))
        || between("%", "%").is_some_and(name)
        || between("{{", "}}").is_some_and(|inside| !inside.contains(['{', '}']))
        || between("<", ">").is_some_and(|inside| !inside.contains(['<', '>']))
        || (!value.is_empty() && value.bytes().all(|c| c == b'*'))
        || (!value.is_empty() && value.bytes().all(|c| c.eq_ignore_ascii_case(&b'x')))
}

/// Whether `host` (with any port) is this computer or a name without a dot, as
/// services that run beside each other are called.
fn is_near_host(host: &str) -> bool {
    let host = host.trim_end_matches(|c: char| !(c.is_ascii_alphanumeric() || c == ']'));
    if host.starts_with('[') {
        return host == "[::1]" || host.starts_with("[::1]:");
    }
    let name = host.split(':').next().unwrap_or(host);
    let loopback_number = name.starts_with("127.") && name.bytes().all(|c| c.is_ascii_digit() || c == b'.');
    !name.is_empty() && (loopback_number || !name.contains('.'))
}

/// The password in `scheme://user:password@host`, when `i` is at the `://`.
fn address_password(text: &str, i: usize) -> Option<(usize, usize)> {
    let from = i + 3;
    let b = text.as_bytes();
    let ends_address = |c: &u8| {
        c.is_ascii_whitespace() || matches!(c, b'/' | b'?' | b'#' | b'"' | b'\'' | b'`' | b'<' | b'>' | b'\\' | b',')
    };
    // A bracket ends the user and password, but may hold a host.
    let stop = b[from..]
        .iter()
        .position(|c| ends_address(c) || matches!(c, b'(' | b')' | b'[' | b']'))
        .map_or(b.len(), |n| from + n);
    let at = from + b[from..stop].iter().rposition(|c| *c == b'@')?;
    let start = from + b[from..at].iter().position(|c| *c == b':')? + 1;
    let password = &text[start..at];
    let host = at + 1;
    let host_end = b[host..].iter().position(|c| ends_address(c) || *c == b')').map_or(b.len(), |n| host + n);
    // A service's own name as its password, on a near host, is a default.
    let default = password == &text[from..start - 1] && is_near_host(&text[host..host_end]);
    let secret = password.len() >= PASSWORD_MIN && !is_placeholder(password, true) && !default;
    secret.then_some((start, at))
}

/// Key text is at least this much base64, in pieces
const KEY_TEXT_MIN: usize = 40;
/// of at least this much each (a written-out `\/` cuts a line into several),
const KEY_PIECE_MIN: usize = 16;
/// and the next one, or the closing line, is at most this far after it.
const KEY_GAP_MAX: usize = 200;

fn is_base64(c: &u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=')
}

fn is_key_piece(run: &[u8]) -> bool {
    run.len() >= KEY_PIECE_MIN
        && run.iter().any(u8::is_ascii_uppercase)
        && run.iter().any(u8::is_ascii_lowercase)
        && run.iter().any(u8::is_ascii_digit)
}

/// The private key block that starts at `i`: from its first line to its last,
/// or, without that, to its last piece of key text. Whatever else stands on or
/// between the lines, as in a diff, a log or a program, goes with them. Lines
/// that only name the two ends stay. `scanned` grows by the bytes looked at.
fn key_block(text: &str, i: usize, scanned: &mut usize) -> Option<(usize, usize)> {
    let header = text[i..].strip_prefix("-----BEGIN ")?;
    let label_len = header.bytes().take(64).position(|c| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == b' '))?;
    let label = &header[..label_len];
    if !(label.ends_with("PRIVATE KEY") || label.ends_with("PRIVATE KEY BLOCK")) || !header[label_len..].starts_with("-----") {
        return None;
    }
    let body = i + "-----BEGIN ".len() + label_len + 5;
    let b = text.as_bytes();
    let (mut end, mut at, mut held) = (body, body, 0);
    while at < b.len() && at - end <= KEY_GAP_MAX {
        let rest = &b[at..];
        if rest.starts_with(b"-----BEGIN ") {
            break;
        }
        let closing = rest.strip_prefix(b"-----END ").and_then(|r| r.strip_prefix(label.as_bytes()));
        if closing.is_some_and(|r| r.starts_with(b"-----")) {
            // With no key text before it, the two lines are only named. Between
            // the two lines one piece is enough: escapes can cut a short key up.
            if held == 0 {
                return None;
            }
            // Five dashes and no more: the next block may follow at once.
            return Some((i, at + "-----END ".len() + label_len + 5));
        }
        let run = rest.iter().take_while(|c| is_base64(c)).count();
        if is_key_piece(&rest[..run]) {
            end = at + run;
            held += run;
        }
        at += run.max(1);
        *scanned += run.max(1);
    }
    (held >= KEY_TEXT_MIN).then(|| (i, with_short_line(b, end)))
}

/// Where the key text that starts at `at` ends, a written-out `/` or `+`
/// included.
fn key_text_end(b: &[u8], mut at: usize) -> usize {
    loop {
        let rest = &b[at..];
        if rest.first().is_some_and(is_base64) {
            at += 1;
        } else if rest.starts_with(b"\\/") {
            at += 2;
        } else if rest.get(..6).is_some_and(|e| e.eq_ignore_ascii_case(b"\\u002f") || e.eq_ignore_ascii_case(b"\\u002b")) {
            at += 6;
        } else {
            return at;
        }
    }
}

/// `end`, or the end of what is left of its line and of a shorter line of key
/// text that directly follows.
fn with_short_line(b: &[u8], end: usize) -> usize {
    let end = key_text_end(b, end);
    let mut at = end;
    loop {
        // Line breaks, real or written out.
        if b.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        } else if b.get(at) == Some(&b'\\') && matches!(b.get(at + 1), Some(b'n' | b'r')) {
            at += 2;
        } else {
            break;
        }
    }
    let last = key_text_end(b, at);
    // It has the line to itself, so it is not the start of a sentence.
    let alone = matches!(b.get(last), None | Some(b'\n' | b'\r' | b'"' | b'\'' | b'`' | b'\\'));
    if at > end && last > at && alone {
        last
    } else {
        end
    }
}

/// Finds where any of a set of values stands, in one pass over the text
/// however many there are (Aho-Corasick).
#[derive(Default)]
struct Again {
    /// Per node: the next node by byte, in byte order.
    next: Vec<Vec<(u8, usize)>>,
    /// Per node: the node for the longest ending that also starts a value.
    back: Vec<usize>,
    /// Per node: the length of the longest value that ends here.
    ends: Vec<usize>,
}

impl Again {
    fn new<'a>(values: impl Iterator<Item = &'a str>) -> Again {
        let mut it = Again { next: vec![Vec::new()], back: vec![0], ends: vec![0] };
        for value in values {
            let mut node = 0;
            for &c in value.as_bytes() {
                node = match it.next[node].binary_search_by_key(&c, |edge| edge.0) {
                    Ok(at) => it.next[node][at].1,
                    Err(at) => {
                        let new = it.next.len();
                        it.next[node].insert(at, (c, new));
                        it.next.push(Vec::new());
                        it.back.push(0);
                        it.ends.push(0);
                        new
                    }
                };
            }
            it.ends[node] = value.len();
        }
        // Shorter nodes first, so that the ones pointed back to are done.
        let mut queue: VecDeque<usize> = it.next[0].iter().map(|edge| edge.1).collect();
        while let Some(node) = queue.pop_front() {
            for at in 0..it.next[node].len() {
                let (c, child) = it.next[node][at];
                let back = it.step(it.back[node], c);
                it.back[child] = back;
                it.ends[child] = it.ends[child].max(it.ends[back]);
                queue.push_back(child);
            }
        }
        it
    }

    fn step(&self, mut node: usize, c: u8) -> usize {
        loop {
            if let Ok(at) = self.next[node].binary_search_by_key(&c, |edge| edge.0) {
                return self.next[node][at].1;
            }
            if node == 0 {
                return 0;
            }
            node = self.back[node];
        }
    }

    fn find(&self, text: &str, found: &mut Vec<(usize, usize)>) {
        let mut node = 0;
        for (at, &c) in text.as_bytes().iter().enumerate() {
            node = self.step(node, c);
            if self.ends[node] > 0 {
                found.push((at + 1 - self.ends[node], at + 1));
            }
        }
    }
}

/// Characters that show as nothing, and hyphens that only look like one: a key
/// copied with one inside is still that key.
fn is_hidden(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{34f}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}')
}

fn is_look_alike_hyphen(c: char) -> bool {
    matches!(c, '\u{2010}' | '\u{2011}')
}

/// The byte ranges of every key, token, private key block and address
/// password in `text`, in order and apart from each other.
pub fn find(text: &str) -> Vec<(usize, usize)> {
    let mut found = find_as_written(text);
    if text.chars().any(|c| is_hidden(c) || is_look_alike_hyphen(c)) {
        // The text once more as it reads, and where each of its bytes came from.
        let mut read = String::with_capacity(text.len());
        let mut from: Vec<(usize, usize)> = Vec::with_capacity(text.len());
        for (at, c) in text.char_indices().filter(|(_, c)| !is_hidden(*c)) {
            let shown = if is_look_alike_hyphen(c) { '-' } else { c };
            read.push(shown);
            from.resize(read.len(), (at, at + c.len_utf8()));
        }
        found.extend(find_as_written(&read).into_iter().map(|(start, end)| (from[start].0, from[end - 1].1)));
        found = apart(found);
    }
    found
}

/// The ranges in order, with those that overlap made one.
fn apart(mut found: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    found.sort_unstable();
    let mut apart: Vec<(usize, usize)> = Vec::with_capacity(found.len());
    for (start, end) in found {
        match apart.last_mut() {
            Some(last) if start < last.1 => last.1 = last.1.max(end),
            _ => apart.push((start, end)),
        }
    }
    apart
}

/// The values that are looked for again, each once, in the order they were
/// found, so that equal text gives equal output.
fn searched_again<'a>(values: &[&'a str]) -> Vec<&'a str> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut total = 0;
    let mut chosen = Vec::new();
    for &value in values {
        if value.len() <= AGAIN_VALUE_MAX && total + value.len() <= AGAIN_TOTAL_MAX && seen.insert(value) {
            total += value.len();
            chosen.push(value);
        }
    }
    chosen
}

fn find_as_written(text: &str) -> Vec<(usize, usize)> {
    let b = text.as_bytes();
    let mut found: Vec<(usize, usize)> = Vec::new();
    // Values to look for again: anywhere, or only as whole words.
    let mut anywhere: Vec<&str> = Vec::new();
    let mut whole: HashSet<&str> = HashSet::new();
    let mut run = Run::default();
    let mut scanned = 0;
    let mut i = 0;
    while i < b.len() {
        let mut value = None;
        match b[i] {
            b'-' => {
                if let Some((start, end)) = key_block(text, i, &mut scanned) {
                    found.push((start, end));
                    i = end;
                    continue;
                }
            }
            b':' if b[i..].starts_with(b"://") => found.extend(address_password(text, i)),
            b'b' | b'B' => value = bearer_value(text, i),
            _ => {}
        }
        if let Some((start, end)) = value {
            let value = &text[start..end];
            if value.len() >= ANYWHERE_MIN {
                anywhere.push(value);
            } else {
                whole.insert(value);
            }
            found.push((start, end));
        }
        let mut next = i + 1;
        if matches!(b[i], b's' | b'A' | b'g' | b'x' | b'e' | b'h' | b'r' | b'w' | b'n' | b'p') && starts_word(b, i) {
            if i >= run.stop {
                run = Run::at(b, i);
            }
            if let Some(end) = token_end(text, i, &run) {
                let value = &text[i..end];
                if value.len() >= ANYWHERE_MIN {
                    anywhere.push(value);
                } else {
                    whole.insert(value);
                }
                found.push((i, end));
                next = end;
                if AWS.iter().any(|p| b[i..].starts_with(p.as_bytes())) {
                    // What went with the id is still looked through, and the id
                    // is looked for again on its own.
                    next = i + 4;
                    if is_aws_id(&b[i..]) && end > i + 4 + AWS_BODY {
                        anywhere.push(&text[i..i + 4 + AWS_BODY]);
                    }
                }
            }
        }
        i = next;
    }
    // A value found once is the same secret wherever it stands.
    let again = searched_again(&anywhere);
    if !again.is_empty() {
        Again::new(again.into_iter()).find(text, &mut found);
    }
    if !whole.is_empty() {
        for piece in text.split(|c: char| c.is_ascii() && ends_token(c as u8) || c.is_whitespace()) {
            let value = piece.trim_matches(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.')));
            if !value.is_empty() && whole.contains(value) {
                let start = value.as_ptr() as usize - text.as_ptr() as usize;
                found.push((start, start + value.len()));
            }
        }
    }
    apart(found)
}

#[cfg(test)]
#[path = "secret_forms_tests.rs"]
mod tests;
