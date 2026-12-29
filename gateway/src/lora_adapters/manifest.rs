//! What the owner states about one adapter, and the bounds on it.

use crate::skill_packs::scan::is_hidden_char;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::Path;

pub const MANIFEST_VERSION: u32 = 1;
pub const MAX_LICENSE_TEXT_BYTES: usize = 64 * 1024;
const HASH_DOMAIN: &[u8] = b"harness-lora-manifest-v1\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    LlamaCpp,
    Ollama,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Base,
    Intermediate,
    Adapter,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Base {
    pub name: String,
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Serving {
    pub engine: Engine,
    pub scale: f64,
    pub context: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub role: Role,
    pub name: String,
    pub spdx: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub manifest_version: u32,
    pub name: String,
    pub adapter_path: String,
    pub expected_sha256: Option<String>,
    pub base: Base,
    pub rank: u32,
    pub serving: Serving,
    pub served_as: Vec<String>,
    pub license_chain: Vec<Link>,
    pub author_claims: Option<String>,
}

/// The form a served-as id and a requested model id are compared in.
pub fn served_key(id: &str) -> String {
    let id = id.trim().to_ascii_lowercase();
    id.strip_suffix(":latest").map(str::to_string).unwrap_or(id)
}

/// Names that look like a hosted provider's models (the families
/// `api/v1_provider.rs` knows, compared more loosely).
pub fn is_known_cloud_id(id: &str) -> bool {
    let id = id.trim().to_ascii_lowercase();
    ["gemini", "claude", "gpt-", "o1", "o3"].iter().any(|p| id.starts_with(p))
}

pub fn is_name(s: &str) -> bool {
    let ok = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    !s.is_empty() && s.len() <= 64 && ok(s.as_bytes()[0]) && s.bytes().all(|b| ok(b) || b == b'-')
}

fn one_line(what: &str, value: &str, max_chars: usize) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{what} is empty."));
    }
    if value.chars().count() > max_chars {
        return Err(format!("{what} is longer than {max_chars} characters."));
    }
    if value.chars().any(|c| c.is_control() || is_hidden_char(c)) {
        return Err(format!("{what} has a line break, control character or a character you cannot see."));
    }
    Ok(())
}

fn gguf_path(what: &str, value: &str) -> Result<(), String> {
    one_line(what, value, 1024)?;
    if value.contains(['"', '\'']) {
        return Err(format!("{what} has a quote in it."));
    }
    // `\\host\share` would make opening the file a network request.
    if value.starts_with("\\\\") || value.starts_with("//") {
        return Err(format!("{what} must be a file on this machine, not a network or device path."));
    }
    let path = Path::new(value);
    if !path.is_absolute() {
        return Err(format!("{what} must be a full path."));
    }
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf")) {
        return Err(format!("{what} must be a .gguf file."));
    }
    Ok(())
}

fn is_rejected_spdx(spdx: &str) -> bool {
    let s = spdx.trim().to_ascii_lowercase();
    s.contains("licenseref-")
        || s.contains("mitnc")
        || s.contains("fsl-")
        || s.contains("polyform-")
        || s.contains("busl-")
        || s.contains("commons-clause")
        || s.contains("sspl")
        || s.contains("cc-by-nc")
        || s.contains("cc-by-nd")
        || s.contains("excluded")
        || s.contains("no-anthropic")
        || s.contains("revenue")
        || s.contains("noncommercial")
        || s.contains("non-commercial")
}

impl Manifest {
    /// Bounds only; the files and licenses are checked separately.
    pub fn validate(&self) -> Result<(), String> {
        if self.manifest_version != MANIFEST_VERSION {
            return Err(format!("manifest_version must be {MANIFEST_VERSION}."));
        }
        if !is_name(&self.name) {
            return Err("The name must be 1 to 64 lower-case letters, digits or hyphens, not starting with a hyphen.".into());
        }
        gguf_path("The adapter path", &self.adapter_path)?;
        if let Some(h) = &self.expected_sha256 {
            if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("The expected hash must be 64 hex characters (SHA-256).".into());
            }
        }
        one_line("The base model name", &self.base.name, 200)?;
        if let Some(p) = &self.base.path {
            gguf_path("The base model path", p)?;
        }
        if !(1..=1024).contains(&self.rank) {
            return Err("The rank must be from 1 to 1024.".into());
        }
        let scale = self.serving.scale;
        if !(scale.is_finite() && scale > 0.0 && scale <= 2.0) {
            return Err("The scale must be above 0 and at most 2.".into());
        }
        if self.serving.context.is_some_and(|c| !(256..=1_048_576).contains(&c)) {
            return Err("The context size must be from 256 to 1048576.".into());
        }
        if !(1..=4).contains(&self.served_as.len()) {
            return Err("Give 1 to 4 served-as model ids.".into());
        }
        let mut seen = HashSet::new();
        for id in &self.served_as {
            one_line("A served-as id", id, 200)?;
            // llama.cpp's --alias splits on commas.
            if id.trim() != id || id.contains([',', '"', '\'']) || served_key(id).is_empty() {
                return Err("A served-as id cannot have outer spaces, commas or quotes.".into());
            }
            if is_known_cloud_id(id) {
                return Err(format!("{id:?} is the name of a hosted model. Choose an id your local engine alone uses."));
            }
            if !seen.insert(served_key(id)) {
                return Err("The same served-as id is listed twice.".into());
            }
        }
        let chain = &self.license_chain;
        let count = |r: Role| chain.iter().filter(|l| l.role == r).count();
        if !(2..=6).contains(&chain.len())
            || count(Role::Base) != 1
            || count(Role::Adapter) != 1
            || chain.first().map(|l| l.role) != Some(Role::Base)
            || chain.last().map(|l| l.role) != Some(Role::Adapter)
        {
            return Err("The license chain needs 2 to 6 links: the base model first, the adapter last, and only one of each.".into());
        }
        for link in chain {
            one_line("A license link name", &link.name, 200)?;
            one_line("A license id", &link.spdx, 64)?;
            if is_rejected_spdx(&link.spdx) {
                return Err(format!(
                    "The license id {:?} for {:?} is not allowed (entity-exclusion, non-OSI, LicenseRef, or revenue-capped licenses are rejected).",
                    link.spdx, link.name
                ));
            }
            if link.text.len() > MAX_LICENSE_TEXT_BYTES {
                return Err(format!("The license text of {:?} is longer than 64 KiB.", link.name));
            }
            // What is read on screen must be what is there.
            let body = link.text.strip_prefix('\u{feff}').unwrap_or(&link.text);
            if body.chars().any(|c| !matches!(c, '\n' | '\r' | '\t') && (c.is_control() || is_hidden_char(c))) {
                return Err(format!("The license text of {:?} has hidden or control characters. Paste it as plain text.", link.name));
            }
        }
        if let Some(c) = &self.author_claims {
            one_line("The author's claim", c, 500)?;
        }
        Ok(())
    }

    /// SHA-256 over every field, length-prefixed, license texts included.
    pub fn sha256(&self) -> String {
        let mut parts: Vec<Option<String>> = vec![
            Some(self.manifest_version.to_string()),
            Some(self.name.clone()),
            Some(self.adapter_path.clone()),
            self.expected_sha256.clone(),
            Some(self.base.name.clone()),
            self.base.path.clone(),
            Some(self.rank.to_string()),
            Some(format!("{:?}", self.serving.engine)),
            Some(self.serving.scale.to_bits().to_string()),
            self.serving.context.map(|c| c.to_string()),
            Some(self.served_as.len().to_string()),
        ];
        parts.extend(self.served_as.iter().cloned().map(Some));
        parts.push(Some(self.license_chain.len().to_string()));
        for l in &self.license_chain {
            parts.extend([format!("{:?}", l.role), l.name.clone(), l.spdx.clone(), l.text.clone()].map(Some));
        }
        parts.push(self.author_claims.clone());
        let mut h = Sha256::new();
        h.update(HASH_DOMAIN);
        hash_parts(&mut h, &parts);
        hex(&h.finalize())
    }
}

/// A presence byte, then the length and bytes of what is present.
pub fn hash_parts(h: &mut Sha256, parts: &[Option<String>]) {
    for part in parts {
        match part {
            None => h.update([0u8]),
            Some(p) => {
                h.update([1u8]);
                h.update((p.len() as u64).to_be_bytes());
                h.update(p.as_bytes());
            }
        }
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}
