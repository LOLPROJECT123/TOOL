//! Reading the Hub's answers. Nothing here is believed beyond its shape:
//! names are checked, text is cut to one plain line, and a missing "gated" or
//! "private" counts as yes.

use super::fetch::{hub_url, watch, Engine, Stop, NO_ANSWER};
use super::names;
use crate::api::AppState;
use reqwest::Url;
use serde_json::Value;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const MAX_ANSWER: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_RESULTS: usize = 50;
const MAX_LICENSE: usize = 100;
pub const NOT_STATED: &str = "not stated";
const BAD_ANSWER: &str = "Hugging Face sent an answer TOOL could not read.";

/// A repository at one revision.
pub struct Info {
    pub sha: String,
    /// Gated or private: not downloadable without a login.
    pub closed: bool,
    pub license: String,
}

pub struct Listed {
    pub file: String,
    pub size: Option<u64>,
    pub sha256: Option<String>,
}

fn hex(s: &str, len: usize) -> Option<String> {
    (s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_ascii_lowercase())
}

/// The license the publisher states, or "not stated".
pub fn license(model: &Value) -> String {
    let card = &model["cardData"];
    let text = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => Some(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")),
        _ => None,
    };
    let stated = text(&card["license"]).or_else(|| {
        let tags = model["tags"].as_array()?;
        tags.iter().filter_map(Value::as_str).find_map(|t| t.strip_prefix("license:")).map(str::to_string)
    });
    let mut stated = stated.unwrap_or_default();
    if stated == "other" {
        if let Some(name) = text(&card["license_name"]) {
            stated = format!("other ({name})");
        }
    }
    let mut stated = names::plain(&stated, MAX_LICENSE + 1);
    if stated.chars().count() > MAX_LICENSE {
        // Said, so that a cut text is not taken for the whole.
        stated = stated.chars().take(MAX_LICENSE - 1).chain(['…']).collect();
    }
    if stated.is_empty() {
        NOT_STATED.into()
    } else {
        stated
    }
}

/// A commit id: SHA-1 or SHA-256.
pub fn revision(s: &str) -> Option<String> {
    hex(s, 40).or_else(|| hex(s, 64))
}

/// Where the owner can read the repository as it was at that revision.
pub fn page(repo: &str, revision: &str) -> String {
    format!("https://huggingface.co/{repo}/tree/{revision}")
}

impl Engine {
    /// One question to the Hub: the JSON and whether there is a next page.
    async fn ask(&self, state: &AppState, url: Url, preview: &str) -> Result<(Value, bool), Stop> {
        tokio::time::timeout(TIMEOUT, self.read(state, url, preview)).await.unwrap_or(Err(Stop::Pause(NO_ANSWER)))
    }

    async fn read(&self, state: &AppState, url: Url, preview: &str) -> Result<(Value, bool), Stop> {
        let never = AtomicBool::new(false);
        let mut response = self.get(state, &never, url, None, preview).await?;
        match response.status().as_u16() {
            200 => {}
            401 | 403 => return Err(Stop::Fail("This model is gated or private. TOOL cannot read it without a login.")),
            404 => return Err(Stop::Fail("Hugging Face has no such model or revision.")),
            429 => return Err(Stop::Pause("Hugging Face asked TOOL to wait before asking again.")),
            _ => return Err(Stop::Pause("Hugging Face answered with an error.")),
        }
        let more = response
            .headers()
            .get_all(reqwest::header::LINK)
            .iter()
            .any(|v| v.to_str().is_ok_and(|v| v.contains("rel=\"next\"")));
        let mut body = Vec::new();
        while let Some(chunk) = watch(state, &never, TIMEOUT, response.chunk()).await?.map_err(|_| Stop::Pause(NO_ANSWER))? {
            if body.len() + chunk.len() > MAX_ANSWER {
                return Err(Stop::Fail("The answer from Hugging Face was too large to read."));
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map(|v| (v, more)).map_err(|_| Stop::Fail(BAD_ANSWER))
    }

    /// Repositories with GGUF files that match `text`.
    pub async fn search(&self, state: &AppState, text: &str) -> Result<Vec<Value>, Stop> {
        let mut url = hub_url(&["api", "models"]);
        url.query_pairs_mut()
            .append_pair("search", text)
            .append_pair("filter", "gguf")
            .append_pair("limit", &MAX_RESULTS.to_string())
            .append_pair("full", "true");
        let (answer, _) = self.ask(state, url, text).await?;
        let list = answer.as_array().ok_or(Stop::Fail(BAD_ANSWER))?;
        Ok(list
            .iter()
            .filter_map(|m| {
                let id = m["id"].as_str().or_else(|| m["modelId"].as_str())?;
                // A name TOOL could not use is not offered.
                names::repo(id)?;
                Some(serde_json::json!({
                    "repo": id,
                    "license": license(m),
                    // Unknown stays unknown here; the file list says for sure.
                    "gated": m.get("gated").map(|g| g != &Value::Bool(false)),
                    "downloads": m["downloads"].as_u64(),
                }))
            })
            .take(MAX_RESULTS)
            .collect())
    }

    /// `revision: None` asks for the newest.
    pub async fn info(&self, state: &AppState, owner: &str, repo: &str, revision: Option<&str>) -> Result<Info, Stop> {
        let url = match revision {
            Some(r) => hub_url(&["api", "models", owner, repo, "revision", r]),
            None => hub_url(&["api", "models", owner, repo]),
        };
        let (m, _) = self.ask(state, url, "").await?;
        let sha = m["sha"].as_str().and_then(self::revision).ok_or(Stop::Fail(BAD_ANSWER))?;
        if revision.is_some_and(|r| r != sha) {
            return Err(Stop::Fail("Hugging Face answered for another revision."));
        }
        let open = |key: &str| m.get(key) == Some(&Value::Bool(false));
        Ok(Info { sha, closed: !(open("gated") && open("private")), license: license(&m) })
    }

    /// The files at the top of the repository at `revision`, and whether the
    /// list was cut off.
    pub async fn tree(&self, state: &AppState, owner: &str, repo: &str, revision: &str) -> Result<(Vec<Listed>, bool), Stop> {
        let url = hub_url(&["api", "models", owner, repo, "tree", revision]);
        let (answer, more) = self.ask(state, url, "").await?;
        let list = answer.as_array().ok_or(Stop::Fail(BAD_ANSWER))?;
        let files = list
            .iter()
            .filter(|e| e["type"] == "file")
            .filter_map(|e| {
                let file = e["path"].as_str()?.to_string();
                let lfs = &e["lfs"];
                let size = lfs["size"].as_u64().or_else(|| e["size"].as_u64());
                // Two sizes that differ are no size.
                let agree = lfs["size"].as_u64().zip(e["size"].as_u64()).map_or(true, |(a, b)| a == b);
                Some(Listed {
                    file,
                    size: size.filter(|_| agree),
                    sha256: lfs["oid"].as_str().and_then(|s| hex(s, 64)),
                })
            })
            .collect();
        Ok((files, more))
    }
}
