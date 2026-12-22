//! Static pre-load GGUF scanner (issue #53):
//!
//! Parses GGUF v2/v3 headers, KV metadata (`tokenizer.chat_template*`), and tensor directory
//! to quarantine:
//! 1. Truncated/malformed GGUF headers or unreadable files (fail-closed).
//! 2. Suspicious Jinja2 SSTI / Python RCE payloads in `tokenizer.chat_template*`
//!    (**defense-in-depth only — static pattern lists are bypassable** and complement,
//!    never replace, a sandboxed Jinja renderer and SHA-256 pinning).
//! 3. Unexpected trailing bytes strictly AFTER the declared tensor data section
//!    (never scans inside tensor weight bytes, avoiding false positives).

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

const MAX_CHAT_TEMPLATE_BYTES: usize = 64 * 1024;
const MAX_KV_SCAN_COUNT: u64 = 4096;
const MAX_TENSOR_SCAN_COUNT: u64 = 65_536;
const TAIL_SCAN_WINDOW_BYTES: u64 = 64 * 1024;
const DEFAULT_GGUF_ALIGNMENT: u64 = 32;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScanFindingKind {
    PoisonedChatTemplate,
    OversizedChatTemplate,
    SuspiciousTrailingBytes,
    MalformedHeader,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScanFinding {
    pub kind: ScanFindingKind,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GgufScanReport {
    pub clean: bool,
    pub findings: Vec<ScanFinding>,
    pub chat_templates_scanned: usize,
    pub trailing_bytes_after_tensors: u64,
    /// Honest note: static chat-template pattern scanning is defense-in-depth (bypassable).
    pub defense_in_depth_note: String,
}

/// Arrays inside arrays are refused past this depth.
const MAX_ARRAY_DEPTH: u32 = 4;

fn invalid(msg: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg.into())
}

/// A buffered GGUF file that knows how far it has read, so no length taken
/// from the file can move it backwards or past the end.
pub(crate) struct GgufReader {
    inner: BufReader<File>,
    pos: u64,
    len: u64,
}

impl Read for GgufReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.pos = self.pos.saturating_add(n as u64);
        Ok(n)
    }
}

impl GgufReader {
    pub(crate) fn open(path: &Path) -> std::io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(GgufReader { inner: BufReader::with_capacity(64 * 1024, file), pos: 0, len })
    }

    pub(crate) fn file_len(&self) -> u64 {
        self.len
    }

    fn remaining(&self) -> u64 {
        self.len.saturating_sub(self.pos)
    }

    fn skip(&mut self, n: u64) -> std::io::Result<()> {
        if n > self.remaining() {
            return Err(invalid("a length in the file points past its end"));
        }
        let step = i64::try_from(n).map_err(|_| invalid("a length in the file is too large"))?;
        self.inner.seek_relative(step)?;
        self.pos += n;
        Ok(())
    }

    fn seek_to(&mut self, offset: u64) -> std::io::Result<()> {
        if offset > self.len {
            return Err(invalid("an offset points past the end of the file"));
        }
        self.inner.seek(SeekFrom::Start(offset))?;
        self.pos = offset;
        Ok(())
    }
}

pub(crate) fn read_u32_le<R: Read>(r: &mut R) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

pub(crate) fn read_u64_le<R: Read>(r: &mut R) -> std::io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

/// `None` when the string is longer than `max_len`.
pub(crate) fn read_gguf_string<R: Read>(r: &mut R, max_len: usize) -> std::io::Result<Option<String>> {
    let len = match usize::try_from(read_u64_le(r)?) {
        Ok(n) if n <= max_len => n,
        _ => return Ok(None),
    };
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(Some(String::from_utf8_lossy(&buf).to_string()))
}

/// Bytes of a value that always has the same size.
fn fixed_size(val_type: u32) -> Option<u64> {
    match val_type {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4 | 5 | 6 => Some(4),
        10 | 11 | 12 => Some(8),
        _ => None,
    }
}

/// Step over one metadata value.
pub(crate) fn skip_gguf_value(r: &mut GgufReader, val_type: u32) -> std::io::Result<()> {
    skip_value(r, val_type, 0)
}

fn skip_value(r: &mut GgufReader, val_type: u32, depth: u32) -> std::io::Result<()> {
    if let Some(size) = fixed_size(val_type) {
        return r.skip(size);
    }
    match val_type {
        8 => {
            let len = read_u64_le(r)?;
            r.skip(len)
        }
        9 => {
            if depth >= MAX_ARRAY_DEPTH {
                return Err(invalid("arrays are nested too deeply"));
            }
            let elem_type = read_u32_le(r)?;
            let count = read_u64_le(r)?;
            // The fewest bytes one element can take.
            let smallest = match elem_type {
                8 => 8,
                9 => 12,
                t => fixed_size(t).unwrap_or(1),
            };
            let total = count
                .checked_mul(smallest)
                .filter(|t| *t <= r.remaining())
                .ok_or_else(|| invalid("an array is longer than the file"))?;
            if fixed_size(elem_type).is_some() {
                return r.skip(total);
            }
            for _ in 0..count {
                skip_value(r, elem_type, depth + 1)?;
            }
            Ok(())
        }
        _ => Err(invalid(format!("unknown GGUF value type {}", val_type))),
    }
}

/// Return `(block_elements, block_bytes)` for standard GGML tensor types so we can compute
/// the exact byte end of the tensor data section without scanning inside weights.
fn ggml_type_block_size(ggml_type: u32) -> Option<(u64, u64)> {
    match ggml_type {
        0 => Some((1, 4)),      // F32
        1 => Some((1, 2)),      // F16
        2 => Some((32, 18)),    // Q4_0
        3 => Some((32, 20)),    // Q4_1
        6 => Some((32, 22)),    // Q5_0
        7 => Some((32, 24)),    // Q5_1
        8 => Some((32, 34)),    // Q8_0
        9 => Some((32, 36)),    // Q8_1
        10 => Some((256, 84)),  // Q2_K
        11 => Some((256, 110)), // Q3_K
        12 => Some((256, 144)), // Q4_K
        13 => Some((256, 176)), // Q5_K
        14 => Some((256, 210)), // Q6_K
        15 => Some((256, 292)), // Q8_K
        24 => Some((1, 1)),     // I8
        25 => Some((1, 2)),     // I16
        26 => Some((1, 4)),     // I32
        27 => Some((1, 8)),     // I64
        28 => Some((1, 8)),     // F64
        30 => Some((1, 2)),     // BF16
        _ => None,
    }
}

fn align_up(offset: u64, alignment: u64) -> u64 {
    let a = alignment.max(1);
    let rem = offset % a;
    if rem == 0 {
        offset
    } else {
        offset.saturating_add(a - rem)
    }
}

/// High-precision static scan of a Jinja2 chat template for SSTI / Python RCE payloads.
/// Note: static pattern matching is defense-in-depth (bypassable) — narrowed to avoid
/// false positives on legitimate templates that mention URLs or shell tool names.
pub fn scan_chat_template(key: &str, template: &str) -> Vec<ScanFinding> {
    let mut findings = Vec::new();
    if template.len() > MAX_CHAT_TEMPLATE_BYTES {
        findings.push(ScanFinding {
            kind: ScanFindingKind::OversizedChatTemplate,
            detail: format!(
                "GGUF metadata '{}' is {} bytes (exceeds {} byte safety limit).",
                key,
                template.len(),
                MAX_CHAT_TEMPLATE_BYTES
            ),
        });
    }
    let lower = template.to_ascii_lowercase();
    let dangerous_patterns = [
        ("__class__", "Jinja/Python object traversal (__class__)"),
        ("__mro__", "Jinja/Python MRO traversal (__mro__)"),
        ("__subclasses__", "Jinja/Python subclass enumeration (__subclasses__)"),
        ("__globals__", "Jinja/Python globals access (__globals__)"),
        ("__builtins__", "Jinja/Python builtins access (__builtins__)"),
        ("__import__", "Python dynamic import (__import__)"),
        ("cycler.__init__", "Jinja2 cycler SSTI gadget"),
        ("lipsum.__globals__", "Jinja2 lipsum SSTI gadget"),
        ("os.system(", "Python shell execution (os.system)"),
        ("subprocess.", "Python subprocess module access"),
        (".popen(", "process spawn (.popen)"),
    ];
    for (needle, label) in dangerous_patterns {
        if lower.contains(needle) {
            findings.push(ScanFinding {
                kind: ScanFindingKind::PoisonedChatTemplate,
                detail: format!(
                    "GGUF '{}' matched defense-in-depth SSTI rule ({}): '{}'.",
                    key, label, needle
                ),
            });
        }
    }
    findings
}

/// Scan ONLY bytes strictly after the declared tensor data section for appended polyglots/payloads.
fn scan_trailing_bytes_after_tensors(trailing: &[u8], trailing_len: u64) -> Vec<ScanFinding> {
    let mut findings = Vec::new();
    if trailing_len == 0 {
        return findings;
    }
    let byte_signatures: &[(&[u8], &str)] = &[
        (b"PK\x03\x04", "appended ZIP/JAR archive header (PK\\x03\\x04)"),
        (b"\x7fELF", "appended ELF executable header"),
        (b"#!/bin/", "appended Unix shell script shebang"),
        (b"#!/usr/bin/env", "appended script shebang"),
        (b"<script", "appended HTML/JS script tag"),
    ];
    for (sig, desc) in byte_signatures {
        if trailing.windows(sig.len()).any(|w| w == *sig) {
            findings.push(ScanFinding {
                kind: ScanFindingKind::SuspiciousTrailingBytes,
                detail: format!("Detected {} in bytes trailing after GGUF tensor data.", desc),
            });
        }
    }

    if trailing_len > 64 && trailing.iter().any(|&b| b != 0) && findings.is_empty() {
        findings.push(ScanFinding {
            kind: ScanFindingKind::SuspiciousTrailingBytes,
            detail: format!(
                "GGUF contains {} unexpected non-zero bytes after declared tensor data.",
                trailing_len
            ),
        });
    }
    findings
}

/// Perform fail-closed static pre-load scanning on a `.gguf` file (header + chat templates +
/// trailing bytes strictly after tensor data).
pub fn scan_gguf_file(path: &Path) -> std::io::Result<GgufScanReport> {
    let mut f = GgufReader::open(path)?;
    let file_len = f.file_len();
    let note = "Static chat-template pattern list is defense-in-depth (bypassable); pair with SHA-256 pinning and sandboxed template evaluation.".to_string();

    if file_len < 24 {
        return Ok(GgufScanReport {
            clean: false,
            findings: vec![ScanFinding {
                kind: ScanFindingKind::MalformedHeader,
                detail: format!(
                    "Truncated GGUF header ({} bytes < 24-byte minimum); failing closed.",
                    file_len
                ),
            }],
            chat_templates_scanned: 0,
            trailing_bytes_after_tensors: 0,
            defense_in_depth_note: note,
        });
    }

    let mut magic = [0u8; 4];
    f.read_exact(&mut magic)?;
    if &magic != b"GGUF" {
        return Ok(GgufScanReport {
            clean: false,
            findings: vec![ScanFinding {
                kind: ScanFindingKind::MalformedHeader,
                detail: "Missing GGUF magic bytes.".into(),
            }],
            chat_templates_scanned: 0,
            trailing_bytes_after_tensors: 0,
            defense_in_depth_note: note,
        });
    }

    let _version = read_u32_le(&mut f)?;
    let tensor_count = read_u64_le(&mut f)?;
    let kv_count = read_u64_le(&mut f)?;

    let mut findings = Vec::new();
    let mut chat_templates_scanned = 0usize;
    let mut alignment = DEFAULT_GGUF_ALIGNMENT;

    if kv_count > MAX_KV_SCAN_COUNT || tensor_count > MAX_TENSOR_SCAN_COUNT {
        findings.push(ScanFinding {
            kind: ScanFindingKind::MalformedHeader,
            detail: format!(
                "GGUF header counts exceed safe scan bounds (kv={}, tensors={}); failing closed.",
                kv_count, tensor_count
            ),
        });
        return Ok(GgufScanReport {
            clean: false,
            findings,
            chat_templates_scanned,
            trailing_bytes_after_tensors: 0,
            defense_in_depth_note: note,
        });
    }

    // 1. Parse all KV metadata entries (fail-closed on any parse/truncation error)
    for idx in 0..kv_count {
        let key = match read_gguf_string(&mut f, 4096) {
            Ok(Some(k)) => k,
            _ => {
                findings.push(ScanFinding {
                    kind: ScanFindingKind::MalformedHeader,
                    detail: format!("Malformed or oversized GGUF KV key at index {}; failing closed.", idx),
                });
                return Ok(GgufScanReport {
                    clean: false,
                    findings,
                    chat_templates_scanned,
                    trailing_bytes_after_tensors: 0,
                    defense_in_depth_note: note,
                });
            }
        };
        let val_type = match read_u32_le(&mut f) {
            Ok(t) => t,
            Err(e) => {
                findings.push(ScanFinding {
                    kind: ScanFindingKind::MalformedHeader,
                    detail: format!("Failed reading GGUF KV type for '{}': {}; failing closed.", key, e),
                });
                return Ok(GgufScanReport {
                    clean: false,
                    findings,
                    chat_templates_scanned,
                    trailing_bytes_after_tensors: 0,
                    defense_in_depth_note: note,
                });
            }
        };

        let is_chat_template =
            key == "tokenizer.chat_template" || key.starts_with("tokenizer.chat_template.");
        if key == "general.alignment" && val_type == 4 {
            match read_u32_le(&mut f) {
                Ok(a) if a > 0 && a <= 65536 => alignment = a as u64,
                _ => {
                    findings.push(ScanFinding {
                        kind: ScanFindingKind::MalformedHeader,
                        detail: "Invalid general.alignment value in GGUF header; failing closed.".into(),
                    });
                    return Ok(GgufScanReport {
                        clean: false,
                        findings,
                        chat_templates_scanned,
                        trailing_bytes_after_tensors: 0,
                        defense_in_depth_note: note,
                    });
                }
            }
        } else if is_chat_template && val_type == 8 {
            match read_gguf_string(&mut f, 512 * 1024) {
                Ok(Some(tpl)) => {
                    chat_templates_scanned += 1;
                    findings.extend(scan_chat_template(&key, &tpl));
                }
                Ok(None) => {
                    chat_templates_scanned += 1;
                    findings.push(ScanFinding {
                        kind: ScanFindingKind::OversizedChatTemplate,
                        detail: format!("GGUF '{}' exceeds 512 KB maximum scan buffer.", key),
                    });
                    return Ok(GgufScanReport {
                        clean: false,
                        findings,
                        chat_templates_scanned,
                        trailing_bytes_after_tensors: 0,
                        defense_in_depth_note: note,
                    });
                }
                Err(e) => {
                    findings.push(ScanFinding {
                        kind: ScanFindingKind::MalformedHeader,
                        detail: format!("Truncated GGUF '{}' string: {}; failing closed.", key, e),
                    });
                    return Ok(GgufScanReport {
                        clean: false,
                        findings,
                        chat_templates_scanned,
                        trailing_bytes_after_tensors: 0,
                        defense_in_depth_note: note,
                    });
                }
            }
        } else if let Err(e) = skip_gguf_value(&mut f, val_type) {
            findings.push(ScanFinding {
                kind: ScanFindingKind::MalformedHeader,
                detail: format!("Failed parsing GGUF KV '{}' (type {}): {}; failing closed.", key, val_type, e),
            });
            return Ok(GgufScanReport {
                clean: false,
                findings,
                chat_templates_scanned,
                trailing_bytes_after_tensors: 0,
                defense_in_depth_note: note,
            });
        }
    }

    // 2. Parse tensor info directory to find exact end of tensor data section
    let mut max_tensor_rel_end: u64 = 0;
    let mut tensor_sizes_known = true;
    for tidx in 0..tensor_count {
        if !matches!(read_gguf_string(&mut f, 4096), Ok(Some(_))) {
            findings.push(ScanFinding {
                kind: ScanFindingKind::MalformedHeader,
                detail: format!("Malformed GGUF tensor name at index {}; failing closed.", tidx),
            });
            return Ok(GgufScanReport {
                clean: false,
                findings,
                chat_templates_scanned,
                trailing_bytes_after_tensors: 0,
                defense_in_depth_note: note,
            });
        }
        let n_dims = match read_u32_le(&mut f) {
            Ok(n) if n <= 8 => n,
            _ => {
                findings.push(ScanFinding {
                    kind: ScanFindingKind::MalformedHeader,
                    detail: format!("Invalid GGUF tensor n_dims at index {}; failing closed.", tidx),
                });
                return Ok(GgufScanReport {
                    clean: false,
                    findings,
                    chat_templates_scanned,
                    trailing_bytes_after_tensors: 0,
                    defense_in_depth_note: note,
                });
            }
        };
        let mut n_elems: u64 = 1;
        for _ in 0..n_dims {
            match read_u64_le(&mut f) {
                Ok(d) => n_elems = n_elems.saturating_mul(d),
                Err(_) => {
                    findings.push(ScanFinding {
                        kind: ScanFindingKind::MalformedHeader,
                        detail: format!("Truncated GGUF tensor dims at index {}; failing closed.", tidx),
                    });
                    return Ok(GgufScanReport {
                        clean: false,
                        findings,
                        chat_templates_scanned,
                        trailing_bytes_after_tensors: 0,
                        defense_in_depth_note: note,
                    });
                }
            }
        }
        let ggml_type = match read_u32_le(&mut f) {
            Ok(t) => t,
            Err(_) => {
                findings.push(ScanFinding {
                    kind: ScanFindingKind::MalformedHeader,
                    detail: format!("Truncated GGUF tensor type at index {}; failing closed.", tidx),
                });
                return Ok(GgufScanReport {
                    clean: false,
                    findings,
                    chat_templates_scanned,
                    trailing_bytes_after_tensors: 0,
                    defense_in_depth_note: note,
                });
            }
        };
        let offset = match read_u64_le(&mut f) {
            Ok(o) => o,
            Err(_) => {
                findings.push(ScanFinding {
                    kind: ScanFindingKind::MalformedHeader,
                    detail: format!("Truncated GGUF tensor offset at index {}; failing closed.", tidx),
                });
                return Ok(GgufScanReport {
                    clean: false,
                    findings,
                    chat_templates_scanned,
                    trailing_bytes_after_tensors: 0,
                    defense_in_depth_note: note,
                });
            }
        };
        if let Some((blk_elems, blk_bytes)) = ggml_type_block_size(ggml_type) {
            let blocks = n_elems.div_ceil(blk_elems);
            let byte_len = blocks.saturating_mul(blk_bytes);
            max_tensor_rel_end = max_tensor_rel_end.max(offset.saturating_add(byte_len));
        } else {
            tensor_sizes_known = false;
        }
    }

    let header_end = f.pos;
    let expected_end = if tensor_count == 0 {
        header_end
    } else if tensor_sizes_known {
        align_up(header_end, alignment).saturating_add(max_tensor_rel_end)
    } else {
        // Unknown quantization type: cannot compute exact tensor end, so skip trailing scan
        // rather than false-positiving on legitimate tensor weight bytes.
        file_len
    };

    let trailing_len = file_len.saturating_sub(expected_end);
    if trailing_len > 0 {
        let scan_start = if trailing_len <= TAIL_SCAN_WINDOW_BYTES {
            expected_end
        } else {
            file_len.saturating_sub(TAIL_SCAN_WINDOW_BYTES)
        };
        let mut trailing_buf = Vec::new();
        f.seek_to(scan_start)?;
        f.read_to_end(&mut trailing_buf)?;
        findings.extend(scan_trailing_bytes_after_tensors(&trailing_buf, trailing_len));
    }

    Ok(GgufScanReport {
        clean: findings.is_empty(),
        findings,
        chat_templates_scanned,
        trailing_bytes_after_tensors: trailing_len,
        defense_in_depth_note: note,
    })
}

#[cfg(test)]
pub(crate) fn build_test_gguf(chat_template: Option<&str>, trailing_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"GGUF");
    out.extend_from_slice(&3u32.to_le_bytes()); // v3
    out.extend_from_slice(&0u64.to_le_bytes()); // tensor_count = 0
    let kv_count: u64 = if chat_template.is_some() { 1 } else { 0 };
    out.extend_from_slice(&kv_count.to_le_bytes());
    if let Some(tpl) = chat_template {
        let key = b"tokenizer.chat_template";
        out.extend_from_slice(&(key.len() as u64).to_le_bytes());
        out.extend_from_slice(key);
        out.extend_from_slice(&8u32.to_le_bytes()); // GGUF_TYPE_STRING
        out.extend_from_slice(&(tpl.len() as u64).to_le_bytes());
        out.extend_from_slice(tpl.as_bytes());
    }
    out.extend_from_slice(trailing_bytes);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn clean_gguf_fixture_and_legit_urls_pass_scanner() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("clean.gguf");
        // Legitimate template mentioning https:// and powershell/eval in plain prose must NOT false-positive
        let bytes = build_test_gguf(
            Some("You are a helpful assistant (docs: https://example.com). You can explain powershell or eval() safely. {% for m in messages %}{{ m['content'] }}{% endfor %}"),
            &[],
        );
        std::fs::write(&p, bytes).unwrap();
        let report = scan_gguf_file(&p).unwrap();
        assert!(report.clean, "expected clean report, got {:?}", report.findings);
        assert_eq!(report.chat_templates_scanned, 1);
    }

    #[test]
    fn truncated_and_malformed_gguf_fail_closed() {
        let dir = tempdir().unwrap();

        // 1. <24-byte truncated GGUF must fail closed
        let short_p = dir.path().join("short.gguf");
        std::fs::write(&short_p, b"GGUF\x03\x00\x00\x00tiny").unwrap();
        let r1 = scan_gguf_file(&short_p).unwrap();
        assert!(!r1.clean);
        assert_eq!(r1.findings[0].kind, ScanFindingKind::MalformedHeader);

        // 2. Malformed KV header (claims 1 KV entry but ends immediately) must fail closed
        let bad_kv_p = dir.path().join("bad_kv.gguf");
        let mut bad_kv = Vec::new();
        bad_kv.extend_from_slice(b"GGUF");
        bad_kv.extend_from_slice(&3u32.to_le_bytes());
        bad_kv.extend_from_slice(&0u64.to_le_bytes());
        bad_kv.extend_from_slice(&1u64.to_le_bytes()); // claims 1 KV, EOF follows!
        std::fs::write(&bad_kv_p, bad_kv).unwrap();
        let r2 = scan_gguf_file(&bad_kv_p).unwrap();
        assert!(!r2.clean);
        assert_eq!(r2.findings[0].kind, ScanFindingKind::MalformedHeader);
    }

    #[test]
    fn poisoned_chat_template_ssti_is_detected() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("ssti.gguf");
        let bytes = build_test_gguf(
            Some("{{ ''.__class__.__mro__[1].__subclasses__() }}"),
            &[],
        );
        std::fs::write(&p, bytes).unwrap();
        let report = scan_gguf_file(&p).unwrap();
        assert!(!report.clean);
        assert!(report
            .findings
            .iter()
            .any(|f| f.kind == ScanFindingKind::PoisonedChatTemplate));
    }

    #[test]
    fn poisoned_trailing_bytes_after_tensors_is_detected_without_scanning_weights() {
        let dir = tempdir().unwrap();

        // Build a GGUF with 1 F32 tensor of 4 elements (16 bytes) whose weight bytes happen to contain "PK\x03\x04"
        // (must NOT false-positive when no trailing bytes exist!).
        let mut with_tensor = Vec::new();
        with_tensor.extend_from_slice(b"GGUF");
        with_tensor.extend_from_slice(&3u32.to_le_bytes());
        with_tensor.extend_from_slice(&1u64.to_le_bytes()); // 1 tensor
        with_tensor.extend_from_slice(&0u64.to_le_bytes()); // 0 KVs
        let tname = b"w0";
        with_tensor.extend_from_slice(&(tname.len() as u64).to_le_bytes());
        with_tensor.extend_from_slice(tname);
        with_tensor.extend_from_slice(&1u32.to_le_bytes()); // 1 dim
        with_tensor.extend_from_slice(&4u64.to_le_bytes()); // 4 f32 elems = 16 bytes
        with_tensor.extend_from_slice(&0u32.to_le_bytes()); // GGML_TYPE_F32
        with_tensor.extend_from_slice(&0u64.to_le_bytes()); // offset 0
        while with_tensor.len() % 32 != 0 {
            with_tensor.push(0);
        }
        with_tensor.extend_from_slice(b"PK\x03\x040123456789ab"); // 16 bytes INSIDE tensor data

        let clean_tensor_p = dir.path().join("clean_tensor.gguf");
        std::fs::write(&clean_tensor_p, &with_tensor).unwrap();
        let clean_rep = scan_gguf_file(&clean_tensor_p).unwrap();
        assert!(
            clean_rep.clean,
            "bytes inside tensor weights must NOT trigger trailing-bytes false positive: {:?}",
            clean_rep.findings
        );

        // Now append a polyglot ZIP header AFTER the tensor data -> MUST be caught!
        let mut poisoned = with_tensor;
        poisoned.extend_from_slice(b"PK\x03\x04\x14\x00appended-polyglot");
        let poisoned_p = dir.path().join("poisoned_after_tensor.gguf");
        std::fs::write(&poisoned_p, &poisoned).unwrap();
        let bad_rep = scan_gguf_file(&poisoned_p).unwrap();
        assert!(!bad_rep.clean);
        assert!(bad_rep
            .findings
            .iter()
            .any(|f| f.kind == ScanFindingKind::SuspiciousTrailingBytes));
    }

    fn kv_file(kvs: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"GGUF".to_vec();
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&(kvs.len() as u64).to_le_bytes());
        for kv in kvs {
            out.extend_from_slice(kv);
        }
        out
    }

    fn kv(key: &str, val_type: u32, value: &[u8]) -> Vec<u8> {
        let mut out = (key.len() as u64).to_le_bytes().to_vec();
        out.extend_from_slice(key.as_bytes());
        out.extend_from_slice(&val_type.to_le_bytes());
        out.extend_from_slice(value);
        out
    }

    fn array(elem_type: u32, count: u64, body: &[u8]) -> Vec<u8> {
        let mut out = elem_type.to_le_bytes().to_vec();
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(body);
        out
    }

    /// `levels` arrays inside one another, the innermost empty.
    fn nested(levels: usize) -> Vec<u8> {
        let mut value = Vec::new();
        for _ in 1..levels {
            value.extend_from_slice(&9u32.to_le_bytes());
            value.extend_from_slice(&1u64.to_le_bytes());
        }
        value.extend_from_slice(&array(4, 0, &[]));
        value
    }

    fn scan_bytes(bytes: &[u8]) -> GgufScanReport {
        let dir = tempdir().unwrap();
        let p = dir.path().join("t.gguf");
        std::fs::write(&p, bytes).unwrap();
        scan_gguf_file(&p).unwrap()
    }

    #[test]
    fn a_large_vocabulary_is_read_to_the_end() {
        let mut body = Vec::new();
        for _ in 0..300_000u32 {
            body.extend_from_slice(&3u64.to_le_bytes());
            body.extend_from_slice(b"tok");
        }
        let bytes = kv_file(&[
            kv("tokenizer.ggml.tokens", 9, &array(8, 300_000, &body)),
            // Read only if every element above was stepped over.
            kv("tokenizer.chat_template", 8, &[&2u64.to_le_bytes()[..], b"ok"].concat()),
        ]);
        let report = scan_bytes(&bytes);
        assert!(report.clean, "{:?}", report.findings);
        assert_eq!(report.chat_templates_scanned, 1);
    }

    #[test]
    fn deeply_nested_arrays_are_refused_on_a_small_stack() {
        let report = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(|| scan_bytes(&kv_file(&[kv("x", 9, &nested(200_000))])))
            .unwrap()
            .join()
            .unwrap();
        assert!(!report.clean);
        assert_eq!(report.findings[0].kind, ScanFindingKind::MalformedHeader);
    }

    #[test]
    fn nesting_and_lengths_have_exact_limits() {
        assert!(scan_bytes(&kv_file(&[kv("x", 9, &nested(4))])).clean);
        assert!(!scan_bytes(&kv_file(&[kv("x", 9, &nested(5))])).clean);
        for bad in [
            kv("x", 4, &[0, 0]),
            kv("x", 8, &u64::MAX.to_le_bytes()),
            kv("x", 9, &array(4, u64::MAX, &[])),
            kv("x", 9, &array(8, 1 << 40, &[])),
            kv("x", 9, &array(10, 2, &[0; 8])),
        ] {
            let report = scan_bytes(&kv_file(&[bad]));
            assert_eq!(report.findings[0].kind, ScanFindingKind::MalformedHeader);
        }
    }
}
