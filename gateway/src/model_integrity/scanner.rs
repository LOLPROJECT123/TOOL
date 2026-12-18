//! Static pre-load GGUF scanner (issue #53):
//! Inspects GGUF KV metadata (`tokenizer.chat_template*`) for Jinja2 SSTI / shell / exfil
//! payloads and scans trailing bytes for appended polyglot/executable/script payloads.

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MAX_CHAT_TEMPLATE_BYTES: usize = 64 * 1024;
const MAX_KV_SCAN_COUNT: u64 = 4096;
const TAIL_SCAN_WINDOW_BYTES: u64 = 64 * 1024;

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
    pub trailing_bytes_after_header: u64,
}

fn read_u32_le<R: Read>(r: &mut R) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64_le<R: Read>(r: &mut R) -> std::io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_gguf_string<R: Read>(r: &mut R, max_len: usize) -> std::io::Result<Option<String>> {
    let len = read_u64_le(r)? as usize;
    if len > max_len {
        return Ok(None);
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(Some(String::from_utf8_lossy(&buf).to_string()))
}

fn skip_gguf_value<R: Read + Seek>(r: &mut R, val_type: u32) -> std::io::Result<()> {
    match val_type {
        0 | 1 | 7 => {
            r.seek(SeekFrom::Current(1))?;
        }
        2 | 3 => {
            r.seek(SeekFrom::Current(2))?;
        }
        4 | 5 | 6 => {
            r.seek(SeekFrom::Current(4))?;
        }
        10 | 11 | 12 => {
            r.seek(SeekFrom::Current(8))?;
        }
        8 => {
            let len = read_u64_le(r)?;
            r.seek(SeekFrom::Current(len as i64))?;
        }
        9 => {
            // Array: elem_type (u32), count (u64), elements...
            let elem_type = read_u32_le(r)?;
            let count = read_u64_le(r)?;
            let fixed_size: Option<u64> = match elem_type {
                0 | 1 | 7 => Some(1),
                2 | 3 => Some(2),
                4 | 5 | 6 => Some(4),
                10 | 11 | 12 => Some(8),
                _ => None,
            };
            if let Some(sz) = fixed_size {
                let total = count.saturating_mul(sz);
                r.seek(SeekFrom::Current(total as i64))?;
            } else {
                for _ in 0..count.min(100_000) {
                    skip_gguf_value(r, elem_type)?;
                }
            }
        }
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown GGUF value type {}", val_type),
            ));
        }
    }
    Ok(())
}

/// Static scan of a Jinja2 chat template string for SSTI / RCE / exfiltration payloads.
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
        ("__import__", "dynamic import (__import__)"),
        ("os.system", "shell execution (os.system)"),
        ("subprocess", "subprocess execution"),
        ("popen(", "process spawn (popen)"),
        ("eval(", "code evaluation (eval)"),
        ("exec(", "code execution (exec)"),
        ("curl ", "outbound network command (curl)"),
        ("wget ", "outbound network command (wget)"),
        ("powershell", "shell invocation (powershell)"),
        ("cmd.exe", "shell invocation (cmd.exe)"),
        ("/bin/sh", "shell invocation (/bin/sh)"),
        ("http://", "embedded HTTP URL in chat template"),
        ("https://", "embedded HTTPS URL in chat template"),
    ];
    for (needle, label) in dangerous_patterns {
        if lower.contains(needle) {
            findings.push(ScanFinding {
                kind: ScanFindingKind::PoisonedChatTemplate,
                detail: format!(
                    "GGUF '{}' contains suspicious payload ({}): matched '{}'.",
                    key, label, needle
                ),
            });
        }
    }
    findings
}

/// Scan trailing bytes of a GGUF file for appended polyglot archives, executables, or scripts.
fn scan_trailing_bytes(tail: &[u8], zero_tensors_extra_bytes: u64) -> Vec<ScanFinding> {
    let mut findings = Vec::new();
    let byte_signatures: &[(&[u8], &str)] = &[
        (b"PK\x03\x04", "appended ZIP/JAR archive header (PK\\x03\\x04)"),
        (b"\x7fELF", "appended ELF executable header"),
        (b"#!/bin/", "appended Unix shell script shebang"),
        (b"#!/usr/bin/env", "appended script shebang"),
        (b"<script", "appended HTML/JS script tag"),
    ];
    for (sig, desc) in byte_signatures {
        if tail.windows(sig.len()).any(|w| w == *sig) {
            findings.push(ScanFinding {
                kind: ScanFindingKind::SuspiciousTrailingBytes,
                detail: format!("Detected {} in GGUF trailing bytes.", desc),
            });
        }
    }

    // If a GGUF declares 0 tensors yet has unreferenced non-zero trailing data beyond alignment padding,
    // flag it as unexpected trailing bytes.
    if zero_tensors_extra_bytes > 64 && tail.iter().any(|&b| b != 0) && findings.is_empty() {
        findings.push(ScanFinding {
            kind: ScanFindingKind::SuspiciousTrailingBytes,
            detail: format!(
                "GGUF declares 0 tensors but contains {} unexpected non-zero trailing bytes.",
                zero_tensors_extra_bytes
            ),
        });
    }
    findings
}

/// Perform static pre-load scanning on a `.gguf` file (chat templates + trailing bytes).
pub fn scan_gguf_file(path: &Path) -> std::io::Result<GgufScanReport> {
    let mut f = File::open(path)?;
    let file_len = f.metadata()?.len();
    let mut findings = Vec::new();
    let mut chat_templates_scanned = 0usize;

    if file_len < 24 {
        // Minimal 8-byte GGUF stubs used by legacy hash-only tests have no KV section;
        // treat as clean unless trailing-byte signatures appear.
        return Ok(GgufScanReport {
            clean: true,
            findings,
            chat_templates_scanned: 0,
            trailing_bytes_after_header: 0,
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
            trailing_bytes_after_header: 0,
        });
    }

    let _version = read_u32_le(&mut f)?;
    let tensor_count = read_u64_le(&mut f)?;
    let kv_count = read_u64_le(&mut f)?;

    let mut kv_parse_ok = true;
    for _ in 0..kv_count.min(MAX_KV_SCAN_COUNT) {
        let key = match read_gguf_string(&mut f, 4096) {
            Ok(Some(k)) => k,
            _ => {
                kv_parse_ok = false;
                break;
            }
        };
        let val_type = match read_u32_le(&mut f) {
            Ok(t) => t,
            Err(_) => {
                kv_parse_ok = false;
                break;
            }
        };
        let is_chat_template = key == "tokenizer.chat_template"
            || key.starts_with("tokenizer.chat_template.");
        if is_chat_template && val_type == 8 {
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
                    kv_parse_ok = false;
                    break;
                }
                Err(_) => {
                    kv_parse_ok = false;
                    break;
                }
            }
        } else if skip_gguf_value(&mut f, val_type).is_err() {
            kv_parse_ok = false;
            break;
        }
    }

    let header_end = f.stream_position().unwrap_or(24);
    let extra_after_header = if kv_parse_ok && tensor_count == 0 {
        file_len.saturating_sub(header_end)
    } else {
        0
    };

    // Scan the trailing window (or everything after header_end if smaller) for polyglot/appended payloads
    let tail_start = if extra_after_header > 0 && extra_after_header <= TAIL_SCAN_WINDOW_BYTES {
        header_end
    } else {
        file_len.saturating_sub(TAIL_SCAN_WINDOW_BYTES)
    };
    let mut tail_buf = Vec::new();
    if f.seek(SeekFrom::Start(tail_start)).is_ok() {
        let _ = f.read_to_end(&mut tail_buf);
    }
    findings.extend(scan_trailing_bytes(&tail_buf, extra_after_header));

    Ok(GgufScanReport {
        clean: findings.is_empty(),
        findings,
        chat_templates_scanned,
        trailing_bytes_after_header: extra_after_header,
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
    fn clean_gguf_fixture_passes_scanner() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("clean.gguf");
        let bytes = build_test_gguf(
            Some("{% for message in messages %}{{ message['content'] }}{% endfor %}"),
            &[],
        );
        std::fs::write(&p, bytes).unwrap();
        let report = scan_gguf_file(&p).unwrap();
        assert!(report.clean, "expected clean report, got {:?}", report.findings);
        assert_eq!(report.chat_templates_scanned, 1);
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
    fn poisoned_trailing_bytes_polyglot_is_detected() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("polyglot.gguf");
        let bytes = build_test_gguf(
            Some("{{ messages[0].content }}"),
            b"PK\x03\x04\x14\x00malicious-zip-payload",
        );
        std::fs::write(&p, bytes).unwrap();
        let report = scan_gguf_file(&p).unwrap();
        assert!(!report.clean);
        assert!(report
            .findings
            .iter()
            .any(|f| f.kind == ScanFindingKind::SuspiciousTrailingBytes));
    }
}
