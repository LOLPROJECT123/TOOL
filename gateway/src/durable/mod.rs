use crate::harness_engine::{evaluate_permission, hashline_apply, HashlineEdit, PermissionMode};
use crate::worktrees::fast_search_no_links;
use anyhow::{anyhow, Result};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use uuid::Uuid;

// ============================================================================
// 1. Nanocode 1.0 — GateLog Append-Only Durable Execution Log (SQLite-backed)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateLogStep {
    pub id: String,
    pub run_id: String,
    pub step_index: i64,
    pub tool_name: String,
    pub input_hash: String,
    pub status: String, // "completed" | "failed" | "skipped"
    pub output_json: String,
    pub elapsed_ms: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateLogResumeSummary {
    pub run_id: String,
    pub total_steps: usize,
    pub completed_steps: usize,
    pub next_step_index: i64,
    pub steps: Vec<GateLogStep>,
}

// ============================================================================
// 2. Nanocode 1.0 — Code Mode (Batched Programmatic Tool Execution)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum CodeModeOp {
    Search {
        query: String,
        root: Option<String>,
        max_matches: Option<usize>,
    },
    ReadLines {
        path: String,
        start_line: Option<usize>,
        end_line: Option<usize>,
    },
    EditHashline {
        path: String,
        edits: Vec<HashlineEdit>,
    },
    Diagnostics {
        workspace: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeModeStepResult {
    pub index: usize,
    pub op: String,
    pub ok: bool,
    pub summary: String,
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeModeBatchResult {
    pub ok: bool,
    pub steps_executed: usize,
    pub llm_roundtrips_saved: usize,
    pub elapsed_ms: u64,
    pub reduced_summary: String,
    pub results: Vec<CodeModeStepResult>,
}

fn mode_rank(m: PermissionMode) -> u8 {
    match m {
        PermissionMode::Supervised => 0,
        PermissionMode::AutoAcceptEdits => 1,
        PermissionMode::Auto => 2,
        PermissionMode::FullAccess => 3,
    }
}

/// The mode Code Mode runs under: the caller's requested mode may only
/// narrow the server-side baseline (the owner-set thread mode, or the
/// default `Supervised`), never widen it.
pub fn effective_code_mode_permission(baseline: PermissionMode, requested: Option<PermissionMode>) -> PermissionMode {
    match requested {
        Some(r) if mode_rank(r) < mode_rank(baseline) => r,
        _ => baseline,
    }
}

fn blocked_step(idx: usize, op: &str, reason: String) -> CodeModeStepResult {
    CodeModeStepResult {
        index: idx,
        op: op.into(),
        ok: false,
        summary: format!("{} blocked: {}", op, reason),
        data: serde_json::json!({ "error": reason, "executed": false }),
    }
}

/// Execute a sequence of tool operations in one gateway call (Nanocode 1.0 Code Mode)
/// so only the reduced summary enters the LLM context window.
///
/// Every path is confined to `workspace` with `resolve_confined_path`
/// (search never follows links), and `diagnostics` is refused: it runs
/// project build tooling (build.rs etc.) outside the OS sandbox without an
/// approval step, so it fails closed here.
pub fn execute_code_mode(
    workspace: &Path,
    ops: &[CodeModeOp],
    permission_mode: PermissionMode,
) -> CodeModeBatchResult {
    use crate::sandbox::resolve_confined_path;
    let started = std::time::Instant::now();
    let mut results = Vec::with_capacity(ops.len());
    let mut all_ok = true;

    for (idx, op) in ops.iter().enumerate() {
        match op {
            CodeModeOp::Search {
                query,
                root,
                max_matches,
            } => {
                let root_path = match resolve_confined_path(workspace, root.as_deref().unwrap_or(".")) {
                    Ok(p) => p,
                    Err(reason) => {
                        all_ok = false;
                        results.push(blocked_step(idx, "search", reason));
                        continue;
                    }
                };
                match fast_search_no_links(&root_path, query, false, max_matches.unwrap_or(20)) {
                    Ok(mut res) => {
                        crate::sandbox::redact_search_result(&mut res);
                        let summary = format!(
                            "search '{}' -> {} matches across {} files ({}ms)",
                            res.query,
                            res.matches.len(),
                            res.files_scanned,
                            res.elapsed_ms
                        );
                        results.push(CodeModeStepResult {
                            index: idx,
                            op: "search".into(),
                            ok: true,
                            summary,
                            data: serde_json::to_value(res).unwrap_or_default(),
                        });
                    }
                    Err(e) => {
                        all_ok = false;
                        results.push(CodeModeStepResult {
                            index: idx,
                            op: "search".into(),
                            ok: false,
                            summary: format!("search failed: {}", e),
                            data: serde_json::json!({ "error": e.to_string() }),
                        });
                    }
                }
            }
            CodeModeOp::ReadLines {
                path,
                start_line,
                end_line,
            } => match resolve_confined_path(workspace, path)
                .map_err(|r| (true, r))
                .and_then(|p| std::fs::read_to_string(p).map_err(|e| (false, e.to_string())))
            {
                Err((true, reason)) => {
                    all_ok = false;
                    results.push(blocked_step(idx, "read_lines", reason));
                }
                Ok(content) => {
                    let content = crate::sandbox::redact_persisted(&content)
                        .replace(crate::egress::WORKSPACE_CANARY_TOKEN, "[REDACTED_CANARY]");
                    let lines: Vec<&str> = content.lines().collect();
                    let s = start_line.unwrap_or(1).max(1);
                    let e = end_line.unwrap_or(lines.len()).min(lines.len());
                    let slice: Vec<String> = if s <= e && !lines.is_empty() {
                        lines[s - 1..e]
                            .iter()
                            .enumerate()
                            .map(|(i, l)| {
                                format!(
                                    "{}:{}| {}",
                                    s + i,
                                    crate::harness_engine::line_hash(l),
                                    l
                                )
                            })
                            .collect()
                    } else {
                        vec![]
                    };
                    let summary = format!("read {} lines {}-{} ({} lines)", path, s, e, slice.len());
                    results.push(CodeModeStepResult {
                        index: idx,
                        op: "read_lines".into(),
                        ok: true,
                        summary,
                        data: serde_json::json!({ "path": path, "annotated": slice.join("\n") }),
                    });
                }
                Err((_, e)) => {
                    all_ok = false;
                    results.push(CodeModeStepResult {
                        index: idx,
                        op: "read_lines".into(),
                        ok: false,
                        summary: format!("read {} failed: {}", path, e),
                        data: serde_json::json!({ "error": e }),
                    });
                }
            },
            CodeModeOp::EditHashline { path, edits } => {
                let target = match resolve_confined_path(workspace, path) {
                    Ok(t) => t,
                    Err(reason) => {
                        all_ok = false;
                        results.push(blocked_step(idx, "edit_hashline", reason));
                        continue;
                    }
                };
                let perm = evaluate_permission(permission_mode, "edit_hashline", path);
                if !perm.allowed {
                    all_ok = false;
                    results.push(CodeModeStepResult {
                        index: idx,
                        op: "edit_hashline".into(),
                        ok: false,
                        summary: format!("blocked by permission mode: {}", perm.reason),
                        data: serde_json::to_value(perm).unwrap_or_default(),
                    });
                    continue;
                }
                match std::fs::read_to_string(&target)
                    .map_err(|e| anyhow!(e))
                    .and_then(|src| hashline_apply(&src, edits))
                    .and_then(|applied| {
                        std::fs::write(&target, format!("{}\n", applied.updated_content))
                            .map_err(|e| anyhow!(e))?;
                        Ok(applied)
                    }) {
                    Ok(applied) => {
                        let summary = format!(
                            "edited {} ({} edits applied, lines {}->{})",
                            path, applied.edits_applied, applied.lines_before, applied.lines_after
                        );
                        results.push(CodeModeStepResult {
                            index: idx,
                            op: "edit_hashline".into(),
                            ok: true,
                            summary,
                            data: serde_json::to_value(applied).unwrap_or_default(),
                        });
                    }
                    Err(e) => {
                        all_ok = false;
                        results.push(CodeModeStepResult {
                            index: idx,
                            op: "edit_hashline".into(),
                            ok: false,
                            summary: format!("edit {} failed: {}", path, e),
                            data: serde_json::json!({ "error": e.to_string() }),
                        });
                    }
                }
            }
            CodeModeOp::Diagnostics { .. } => {
                // Fail closed: diagnostics runs build scripts with the
                // user's rights and Code Mode has no approval step.
                all_ok = false;
                results.push(blocked_step(
                    idx,
                    "diagnostics",
                    "diagnostics runs project build tooling (for example build.rs) outside the sandbox and cannot run from Code Mode. Nothing was run.".into(),
                ));
            }
        }
    }

    let reduced_summary = results
        .iter()
        .map(|r| format!("[{}] {}", if r.ok { "OK" } else { "ERR" }, r.summary))
        .collect::<Vec<_>>()
        .join("\n");

    CodeModeBatchResult {
        ok: all_ok,
        steps_executed: results.len(),
        llm_roundtrips_saved: results.len().saturating_sub(1),
        elapsed_ms: started.elapsed().as_millis() as u64,
        reduced_summary,
        results,
    }
}

// ============================================================================
// 3. Herdr — Event-Driven Agent Lifecycle State Machine
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentLifecycleState {
    Working,
    Idle,
    Done,
    Blocked,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentLifecycleRecord {
    pub agent_id: String,
    pub label: String,
    pub state: AgentLifecycleState,
    pub detail: String,
    pub worktree: Option<String>,
    pub unseen_done: bool,
    pub updated_at: String,
}

// ============================================================================
// 4. Octomind — Declarative Agent Manifests + Octobrain/Optimus Project Memory
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentManifest {
    pub name: String,
    pub description: String,
    pub model: String,
    pub provider: String,
    pub permission_mode: PermissionMode,
    pub max_budget_usd: f64,
    pub max_tokens_per_run: u64,
    pub system_prompt: String,
    pub allowed_tools: Vec<String>,
    pub headless_ci_ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMemory {
    pub id: String,
    pub category: String, // "architecture" | "bugfix" | "convention" | "decision"
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub created_at: String,
}

fn project_memory(item: crate::memory::MemoryItem) -> ProjectMemory {
    ProjectMemory {
        id: item.id,
        category: item.category,
        title: item.title,
        content: item.content,
        tags: item.tags,
        created_at: item.created_at,
    }
}

// ============================================================================
// 5. Pi Kit — Synchronized Code + Conversation Rewind Checkpoints
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindCheckpoint {
    pub id: String,
    pub session_id: String,
    pub label: String,
    pub event_count: usize,
    pub git_head: Option<String>,
    pub git_tree_ref: Option<String>,
    pub workspace_path: String,
    pub created_at: String,
}

// ============================================================================
// DurableStore (SQLite + in-memory Herdr lifecycle & manifests)
// ============================================================================

#[derive(Clone)]
pub struct DurableStore {
    conn: Arc<Mutex<Connection>>,
    /// Scoped, redacted memory (#52). `project_memories` is legacy: it is
    /// copied (redacted) into the new store on open, never modified, and no
    /// longer written.
    memory: crate::memory::MemoryStore,
    pub lifecycles: Arc<RwLock<HashMap<String, AgentLifecycleRecord>>>,
    pub manifests: Arc<RwLock<HashMap<String, AgentManifest>>>,
}

impl DurableStore {
    pub fn open(db_path: &Path) -> Result<Self> {
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS gatelog_steps (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL,
                step_index INTEGER NOT NULL,
                tool_name TEXT NOT NULL,
                input_hash TEXT NOT NULL,
                status TEXT NOT NULL,
                output_json TEXT NOT NULL,
                elapsed_ms INTEGER NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_gatelog_run ON gatelog_steps(run_id, step_index);

            CREATE TABLE IF NOT EXISTS project_memories (
                id TEXT PRIMARY KEY,
                category TEXT NOT NULL,
                title TEXT NOT NULL,
                content TEXT NOT NULL,
                tags_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS rewind_checkpoints (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                label TEXT NOT NULL,
                event_count INTEGER NOT NULL,
                git_head TEXT,
                git_tree_ref TEXT,
                workspace_path TEXT NOT NULL,
                created_at TEXT NOT NULL
            );",
        )?;

        let mut default_manifests = HashMap::new();
        default_manifests.insert(
            "developer".to_string(),
            AgentManifest {
                name: "developer".into(),
                description: "Balanced coding specialist using Hashline edits, fast search, and verifier-gated cascade.".into(),
                model: "gemini-3.5-flash-lite".into(),
                provider: "gemini".into(),
                permission_mode: PermissionMode::AutoAcceptEdits,
                max_budget_usd: 1.00,
                max_tokens_per_run: 120_000,
                system_prompt: "You are a concise, accurate software engineer. Use Hashline anchors for edits and run diagnostics before finishing.".into(),
                allowed_tools: vec!["read".into(), "edit_hashline".into(), "write".into(), "bash".into(), "fast_search".into(), "diagnostics".into()],
                headless_ci_ready: true,
            },
        );
        default_manifests.insert(
            "reviewer".to_string(),
            AgentManifest {
                name: "reviewer".into(),
                description: "Read-only security and architecture reviewer (zero-mutation CI guardrail).".into(),
                model: "anthropic/claude-sonnet-5".into(),
                provider: "openrouter".into(),
                permission_mode: PermissionMode::Supervised,
                max_budget_usd: 0.75,
                max_tokens_per_run: 80_000,
                system_prompt: "Audit diffs for correctness, edge cases, and security bugs. Never mutate files.".into(),
                allowed_tools: vec!["read".into(), "fast_search".into(), "diagnostics".into()],
                headless_ci_ready: true,
            },
        );
        default_manifests.insert(
            "leaf_worker".to_string(),
            AgentManifest {
                name: "leaf_worker".into(),
                description: "Lean 4-tool worker running inside an isolated git worktree (T3 Code / Pi profile).".into(),
                model: "gemini-3.5-flash-lite".into(),
                provider: "gemini".into(),
                permission_mode: PermissionMode::Auto,
                max_budget_usd: 0.25,
                max_tokens_per_run: 40_000,
                system_prompt: "Complete the assigned subtask cleanly inside your worktree using the 4 core tools.".into(),
                allowed_tools: vec!["read".into(), "edit_hashline".into(), "write".into(), "bash".into()],
                headless_ci_ready: true,
            },
        );

        let mut initial_lifecycles = HashMap::new();
        initial_lifecycles.insert(
            "muse-coordinator".to_string(),
            AgentLifecycleRecord {
                agent_id: "muse-coordinator".into(),
                label: "Muse Coordinator".into(),
                state: AgentLifecycleState::Idle,
                detail: "Ready for multi-agent delegation".into(),
                worktree: None,
                unseen_done: false,
                updated_at: Utc::now().to_rfc3339(),
            },
        );
        initial_lifecycles.insert(
            "grok-verifier".to_string(),
            AgentLifecycleRecord {
                agent_id: "grok-verifier".into(),
                label: "Grok Fast Verifier".into(),
                state: AgentLifecycleState::Idle,
                detail: "Standing by for verifier-gated cascade".into(),
                worktree: None,
                unseen_done: false,
                updated_at: Utc::now().to_rfc3339(),
            },
        );

        let memory = crate::memory::MemoryStore::open(db_path)?;
        memory.backfill_project_memories()?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            memory,
            lifecycles: Arc::new(RwLock::new(initial_lifecycles)),
            manifests: Arc::new(RwLock::new(default_manifests)),
        })
    }

    pub fn append_gatelog_step(
        &self,
        run_id: &str,
        step_index: i64,
        tool_name: &str,
        input_payload: &str,
        status: &str,
        output_json: &str,
        elapsed_ms: i64,
    ) -> Result<GateLogStep> {
        let mut hasher = Sha256::new();
        hasher.update(input_payload.as_bytes());
        let input_hash: String = hasher.finalize()[..8]
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect();

        let step = GateLogStep {
            id: Uuid::new_v4().to_string(),
            run_id: run_id.to_string(),
            step_index,
            tool_name: tool_name.to_string(),
            input_hash,
            status: status.to_string(),
            output_json: output_json.to_string(),
            elapsed_ms,
            created_at: Utc::now().to_rfc3339(),
        };

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO gatelog_steps (id, run_id, step_index, tool_name, input_hash, status, output_json, elapsed_ms, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                step.id,
                step.run_id,
                step.step_index,
                step.tool_name,
                step.input_hash,
                step.status,
                step.output_json,
                step.elapsed_ms,
                step.created_at
            ],
        )?;
        Ok(step)
    }

    pub fn resume_gatelog(&self, run_id: &str) -> Result<GateLogResumeSummary> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, step_index, tool_name, input_hash, status, output_json, elapsed_ms, created_at
             FROM gatelog_steps WHERE run_id = ?1 ORDER BY step_index ASC",
        )?;
        let rows = stmt.query_map(params![run_id], |r| {
            Ok(GateLogStep {
                id: r.get(0)?,
                run_id: r.get(1)?,
                step_index: r.get(2)?,
                tool_name: r.get(3)?,
                input_hash: r.get(4)?,
                status: r.get(5)?,
                output_json: r.get(6)?,
                elapsed_ms: r.get(7)?,
                created_at: r.get(8)?,
            })
        })?;
        let mut steps = Vec::new();
        for row in rows {
            steps.push(row?);
        }
        let completed_steps = steps.iter().filter(|s| s.status == "completed").count();
        let next_step_index = steps.iter().map(|s| s.step_index + 1).max().unwrap_or(0);
        Ok(GateLogResumeSummary {
            run_id: run_id.to_string(),
            total_steps: steps.len(),
            completed_steps,
            next_step_index,
            steps,
        })
    }

    /// The scoped memory store (#52), for curated notes (#35).
    pub fn memory_store(&self) -> &crate::memory::MemoryStore {
        &self.memory
    }

    pub fn store_memory(
        &self,
        category: &str,
        title: &str,
        content: &str,
        tags: Vec<String>,
    ) -> Result<ProjectMemory> {
        let item = self.memory.remember(crate::memory::NewMemory {
            scope: crate::memory::MemoryScope::Global,
            category: category.to_string(),
            title: title.to_string(),
            content: content.to_string(),
            tags,
            thread_id: None,
            seq: None,
        })?;
        Ok(project_memory(item))
    }

    /// Project-scope (Global) recall: BM25 over project notes only. An empty
    /// query lists the newest notes, as before.
    pub fn recall_memories(&self, query: &str, limit: usize) -> Result<Vec<ProjectMemory>> {
        let allow = crate::memory::ReadAllowList::only(crate::memory::MemoryScope::Global)?;
        let limit = limit.clamp(1, 50);
        let items = if query.trim().is_empty() {
            self.memory.list(&allow, limit)?
        } else {
            self.memory
                .recall(&allow, query, limit, false)?
                .into_iter()
                .map(|h| h.item)
                .collect()
        };
        Ok(items.into_iter().map(project_memory).collect())
    }

    pub fn create_checkpoint(
        &self,
        session_id: &str,
        label: &str,
        event_count: usize,
        workspace_path: &Path,
    ) -> Result<RewindCheckpoint> {
        let git_head = crate::sandbox::scrubbed_host_command("git")
            .arg("-C")
            .arg(workspace_path)
            .args(["rev-parse", "--short", "HEAD"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

        // `git stash create` captures dirty working tree state non-destructively without touching HEAD/stash list!
        let git_tree_ref = crate::sandbox::scrubbed_host_command("git")
            .arg("-C")
            .arg(workspace_path)
            .args(["stash", "create", label])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| git_head.clone());

        let cp = RewindCheckpoint {
            id: Uuid::new_v4().to_string(),
            session_id: session_id.to_string(),
            label: label.to_string(),
            event_count,
            git_head,
            git_tree_ref,
            workspace_path: workspace_path.to_string_lossy().to_string(),
            created_at: Utc::now().to_rfc3339(),
        };

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO rewind_checkpoints (id, session_id, label, event_count, git_head, git_tree_ref, workspace_path, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                cp.id,
                cp.session_id,
                cp.label,
                cp.event_count as i64,
                cp.git_head,
                cp.git_tree_ref,
                cp.workspace_path,
                cp.created_at
            ],
        )?;
        Ok(cp)
    }

    pub fn list_checkpoints(&self, session_id: Option<&str>) -> Result<Vec<RewindCheckpoint>> {
        let conn = self.conn.lock().unwrap();
        let mut results = Vec::new();
        if let Some(sid) = session_id {
            let mut stmt = conn.prepare(
                "SELECT id, session_id, label, event_count, git_head, git_tree_ref, workspace_path, created_at
                 FROM rewind_checkpoints WHERE session_id = ?1 ORDER BY created_at DESC LIMIT 50",
            )?;
            let rows = stmt.query_map(params![sid], |r| {
                Ok(RewindCheckpoint {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    label: r.get(2)?,
                    event_count: r.get::<_, i64>(3)? as usize,
                    git_head: r.get(4)?,
                    git_tree_ref: r.get(5)?,
                    workspace_path: r.get(6)?,
                    created_at: r.get(7)?,
                })
            })?;
            for row in rows {
                results.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, session_id, label, event_count, git_head, git_tree_ref, workspace_path, created_at
                 FROM rewind_checkpoints ORDER BY created_at DESC LIMIT 50",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(RewindCheckpoint {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    label: r.get(2)?,
                    event_count: r.get::<_, i64>(3)? as usize,
                    git_head: r.get(4)?,
                    git_tree_ref: r.get(5)?,
                    workspace_path: r.get(6)?,
                    created_at: r.get(7)?,
                })
            })?;
            for row in rows {
                results.push(row?);
            }
        }
        Ok(results)
    }

    pub fn update_lifecycle(
        &self,
        agent_id: &str,
        label: Option<&str>,
        state: AgentLifecycleState,
        detail: &str,
        worktree: Option<String>,
    ) -> AgentLifecycleRecord {
        let mut map = self.lifecycles.write().unwrap();
        let existing_label = map
            .get(agent_id)
            .map(|r| r.label.clone())
            .unwrap_or_else(|| agent_id.to_string());
        let rec = AgentLifecycleRecord {
            agent_id: agent_id.to_string(),
            label: label.map(|s| s.to_string()).unwrap_or(existing_label),
            state,
            detail: detail.to_string(),
            worktree,
            unseen_done: state == AgentLifecycleState::Done,
            updated_at: Utc::now().to_rfc3339(),
        };
        map.insert(agent_id.to_string(), rec.clone());
        rec
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nanocode_gatelog_persists_and_resumes_steps() {
        let db_file = std::env::temp_dir().join(format!("harness_gatelog_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_file);
        let store = DurableStore::open(&db_file).unwrap();

        store
            .append_gatelog_step("run-42", 0, "fast_search", "q=main", "completed", "{\"hits\":3}", 4)
            .unwrap();
        store
            .append_gatelog_step("run-42", 1, "edit_hashline", "line=2", "completed", "{\"ok\":true}", 2)
            .unwrap();

        // Re-open DB to simulate crash recovery
        let reopened = DurableStore::open(&db_file).unwrap();
        let resume = reopened.resume_gatelog("run-42").unwrap();
        assert_eq!(resume.completed_steps, 2);
        assert_eq!(resume.next_step_index, 2);
        let _ = std::fs::remove_file(&db_file);
    }

    #[test]
    fn nanocode_code_mode_batches_multiple_ops_and_saves_roundtrips() {
        let dir = std::env::temp_dir().join(format!("harness_cm_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("demo.txt");
        std::fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();

        let batch = execute_code_mode(
            &dir,
            &[
                CodeModeOp::Search {
                    query: "beta".into(),
                    root: Some(dir.to_string_lossy().into()),
                    max_matches: Some(10),
                },
                CodeModeOp::ReadLines {
                    path: file.to_string_lossy().into(),
                    start_line: Some(1),
                    end_line: Some(3),
                },
            ],
            PermissionMode::Auto,
        );
        assert!(batch.ok);
        assert_eq!(batch.steps_executed, 2);
        assert_eq!(batch.llm_roundtrips_saved, 1);
        assert!(batch.reduced_summary.contains("search 'beta'"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn octobrain_memory_store_and_recall() {
        let db_file = std::env::temp_dir().join(format!("harness_mem_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_file);
        let store = DurableStore::open(&db_file).unwrap();

        store
            .store_memory(
                "architecture",
                "Use HTTP/2 pooled client",
                "Shared OnceLock reqwest client eliminates TLS handshake latency.",
                vec!["performance".into(), "http2".into()],
            )
            .unwrap();

        let hits = store.recall_memories("http2 latency", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Use HTTP/2 pooled client");
        let _ = std::fs::remove_file(&db_file);
    }

    #[test]
    fn herdr_lifecycle_tracks_blocked_and_unseen_done() {
        let db_file = std::env::temp_dir().join(format!("harness_herdr_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_file);
        let store = DurableStore::open(&db_file).unwrap();

        let blocked = store.update_lifecycle(
            "worker-1",
            Some("Refactor Worker"),
            AgentLifecycleState::Blocked,
            "Waiting for shell approval on cargo publish",
            Some("harness/refactor-1".into()),
        );
        assert_eq!(blocked.state, AgentLifecycleState::Blocked);
        assert!(!blocked.unseen_done);

        let done = store.update_lifecycle(
            "worker-1",
            None,
            AgentLifecycleState::Done,
            "All 24 tests passed",
            Some("harness/refactor-1".into()),
        );
        assert_eq!(done.state, AgentLifecycleState::Done);
        assert!(done.unseen_done);
        let _ = std::fs::remove_file(&db_file);
    }
}
