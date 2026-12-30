//! Bounded Sheprd-style plan-enumeration guard (TOOL #56 Addendum 8 / #27 Comment #3).
//!
//! This module provides the enforceable state machine and validator for finite, acyclic
//! execution plans with mandatory positive resource caps, canonical SHA-256 plan
//! fingerprinting, non-self approval verification, bounded path enumeration (hard-capped
//! at [`MAX_PLAN_PATHS`]), and permanent fail-closed halting on any off-plan transition,
//! mutated step, expired approval, invalid usage, or cap breach.
//!
//! Note: `plan_guard` is the standalone validator and state machine. Wiring it into a
//! live plan executor is separate future work.

#![cfg_attr(not(test), allow(dead_code))]

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

/// Hard upper bound on the number of distinct start-to-terminal paths a plan may have.
pub const MAX_PLAN_PATHS: usize = 256;

/// Hard upper bound on declared nodes (also bounds DFS recursion depth).
pub const MAX_PLAN_NODES: usize = 256;

/// Hard upper bound on declared directed edges.
pub const MAX_PLAN_EDGES: usize = 1024;

/// Hard upper bound on UTF-8 byte length of any plan identifier or step field.
pub const MAX_TOKEN_BYTES: usize = 256;

/// Hard upper bound on `max_spend_usd` and per-step `spend_usd` (in USD).
pub const MAX_PLAN_SPEND_USD: f64 = 1_000_000.0;

const MAX_IDENTITY_BYTES: usize = 128;
const NANO_USD_PER_USD: f64 = 1_000_000_000.0;
const NANO_USD_PER_USD_U128: u128 = 1_000_000_000;

/// Mandatory positive, finite resource caps for a plan execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanCaps {
    pub max_agents: u32,
    pub max_tokens: u64,
    pub max_wall_clock_secs: u64,
    pub max_spend_usd: f64,
}

/// A single declared step in a plan DAG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanNode {
    pub id: String,
    pub step_kind: String,
    pub target: String,
}

/// A directed edge between two declared plan nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanEdge {
    pub from: String,
    pub to: String,
}

/// Complete specification of a bounded, acyclic execution plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanSpec {
    pub plan_id: String,
    pub start: String,
    pub terminals: Vec<String>,
    pub nodes: Vec<PlanNode>,
    pub edges: Vec<PlanEdge>,
    pub caps: PlanCaps,
}

/// Approval record binding a human/peer approver to an exact canonical plan fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanApproval {
    pub plan_sha256: String,
    pub requester_agent_id: String,
    pub approver_id: String,
    pub approved_at_unix: i64,
    pub expires_at_unix: i64,
}

/// Resource usage charged when advancing a single plan step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepUsage {
    pub agents: u32,
    pub tokens: u64,
    pub wall_clock_secs: u64,
    pub spend_usd: f64,
}

/// Validation or start-time error returned before execution begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanGuardError {
    EmptyPlan,
    InvalidNode,
    DuplicateNode,
    InvalidStart,
    MissingTerminal,
    DuplicateTerminal,
    TerminalHasOutgoingEdge,
    DanglingEdge,
    DuplicateEdge,
    CycleDetected,
    UnreachableNode,
    TooManyNodes { limit: usize },
    TooManyEdges { limit: usize },
    TooManyPaths { limit: usize },
    InvalidCaps(String),
    InvalidApproval(String),
    SelfApproval,
    FingerprintMismatch,
    ApprovalExpired,
}

impl fmt::Display for PlanGuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPlan => write!(f, "plan must have a non-empty plan_id, nodes, and terminals"),
            Self::InvalidNode => write!(f, "plan node or plan_id contains an empty, padded, oversized, control, or invisible format character"),
            Self::DuplicateNode => write!(f, "plan declares duplicate node id"),
            Self::InvalidStart => write!(f, "plan start node is invalid or not declared in nodes"),
            Self::MissingTerminal => write!(f, "plan is missing a valid terminal node or contains a dangling non-terminal leaf"),
            Self::DuplicateTerminal => write!(f, "plan declares duplicate terminal node"),
            Self::TerminalHasOutgoingEdge => write!(f, "declared terminal node must not have outgoing edges"),
            Self::DanglingEdge => write!(f, "plan edge references an undeclared node"),
            Self::DuplicateEdge => write!(f, "plan declares a duplicate directed edge"),
            Self::CycleDetected => write!(f, "plan graph contains a cycle or self-loop"),
            Self::UnreachableNode => write!(f, "plan contains a declared node unreachable from start"),
            Self::TooManyNodes { limit } => write!(f, "plan node count exceeds maximum allowed limit of {limit}"),
            Self::TooManyEdges { limit } => write!(f, "plan edge count exceeds maximum allowed limit of {limit}"),
            Self::TooManyPaths { limit } => write!(f, "plan path count exceeds maximum allowed limit of {limit}"),
            Self::InvalidCaps(msg) => write!(f, "invalid plan caps: {msg}"),
            Self::InvalidApproval(msg) => write!(f, "invalid plan approval: {msg}"),
            Self::SelfApproval => write!(f, "requester agent cannot approve its own plan"),
            Self::FingerprintMismatch => write!(f, "approval plan_sha256 does not match canonical plan fingerprint"),
            Self::ApprovalExpired => write!(f, "plan approval has expired"),
        }
    }
}

impl std::error::Error for PlanGuardError {}

/// Runtime halt reason. Once returned, the [`PlanGuard`] is permanently latched halted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanHalt {
    AlreadyHalted(String),
    ApprovalExpired,
    ClockRollback {
        last_unix: i64,
        now_unix: i64,
    },
    OffPlanTransition {
        from: String,
        to: String,
    },
    OffPlanStep {
        node: String,
        expected_kind: String,
        expected_target: String,
        got_kind: String,
        got_target: String,
    },
    InvalidUsage(String),
    CapExceeded {
        cap: &'static str,
        used: String,
        limit: String,
    },
    ReachedTerminal,
}

impl fmt::Display for PlanHalt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyHalted(reason) => write!(f, "plan guard already halted: {reason}"),
            Self::ApprovalExpired => write!(f, "plan approval expired during execution"),
            Self::ClockRollback {
                last_unix,
                now_unix,
            } => write!(
                f,
                "monotonic clock rollback detected: {now_unix} < {last_unix}"
            ),
            Self::OffPlanTransition { from, to } => write!(f, "off-plan transition from '{from}' to '{to}'"),
            Self::OffPlanStep {
                node,
                expected_kind,
                expected_target,
                got_kind,
                got_target,
            } => write!(
                f,
                "off-plan step at node '{node}': expected ({expected_kind}, {expected_target}), got ({got_kind}, {got_target})"
            ),
            Self::InvalidUsage(msg) => write!(f, "invalid step usage: {msg}"),
            Self::CapExceeded { cap, used, limit } => {
                write!(f, "plan cap '{cap}' exceeded: {used} > {limit}")
            }
            Self::ReachedTerminal => write!(f, "plan already reached a terminal node"),
        }
    }
}

impl std::error::Error for PlanHalt {}

fn is_invisible_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
    )
}

fn is_valid_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_TOKEN_BYTES
        && s == s.trim()
        && !s.chars().any(|c| c.is_control() || is_invisible_format_char(c))
}

fn is_valid_identity(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_IDENTITY_BYTES
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

fn canonical_identity(mut s: &str) -> &str {
    while s.len() >= 6 && s[..6].eq_ignore_ascii_case("agent:") {
        s = &s[6..];
    }
    s
}

fn spend_cap_to_nano(usd: f64) -> u128 {
    let normalized = if usd == 0.0 { 0.0 } else { usd };
    (normalized * NANO_USD_PER_USD).floor().max(0.0) as u128
}

fn spend_charge_to_nano(usd: f64) -> u128 {
    if usd == 0.0 {
        0
    } else {
        (usd * NANO_USD_PER_USD).ceil().max(1.0) as u128
    }
}

fn format_nano_usd(nano: u128) -> String {
    let whole = nano / NANO_USD_PER_USD_U128;
    let frac = nano % NANO_USD_PER_USD_U128;
    format!("{whole}.{frac:09}")
}

fn validate_caps(caps: &PlanCaps) -> Result<(), PlanGuardError> {
    if caps.max_agents == 0 {
        return Err(PlanGuardError::InvalidCaps(
            "max_agents must be strictly positive".into(),
        ));
    }
    if caps.max_tokens == 0 {
        return Err(PlanGuardError::InvalidCaps(
            "max_tokens must be strictly positive".into(),
        ));
    }
    if caps.max_wall_clock_secs == 0 {
        return Err(PlanGuardError::InvalidCaps(
            "max_wall_clock_secs must be strictly positive".into(),
        ));
    }
    let spend = if caps.max_spend_usd == 0.0 {
        0.0
    } else {
        caps.max_spend_usd
    };
    if !spend.is_finite() || spend <= 0.0 || spend > MAX_PLAN_SPEND_USD {
        return Err(PlanGuardError::InvalidCaps(format!(
            "max_spend_usd must be finite, strictly positive, and <= {MAX_PLAN_SPEND_USD}"
        )));
    }
    Ok(())
}

/// Validates a [`PlanSpec`] and enumerates all distinct start-to-terminal paths in
/// deterministic sorted-edge order.
///
/// Enforces structural limits ([`MAX_PLAN_NODES`], [`MAX_PLAN_EDGES`], [`MAX_TOKEN_BYTES`])
/// before allocating maps or recursing, and aborts immediately returning
/// [`PlanGuardError::TooManyPaths`] as soon as the path count would exceed [`MAX_PLAN_PATHS`].
pub fn enumerate_plan_paths(spec: &PlanSpec) -> Result<Vec<Vec<String>>, PlanGuardError> {
    validate_caps(&spec.caps)?;

    if spec.plan_id.trim().is_empty() || spec.nodes.is_empty() {
        return Err(PlanGuardError::EmptyPlan);
    }
    if spec.nodes.len() > MAX_PLAN_NODES {
        return Err(PlanGuardError::TooManyNodes {
            limit: MAX_PLAN_NODES,
        });
    }
    if spec.edges.len() > MAX_PLAN_EDGES {
        return Err(PlanGuardError::TooManyEdges {
            limit: MAX_PLAN_EDGES,
        });
    }
    if !is_valid_token(&spec.plan_id) {
        return Err(PlanGuardError::InvalidNode);
    }
    if spec.terminals.is_empty() {
        return Err(PlanGuardError::MissingTerminal);
    }

    let mut node_map: BTreeMap<&str, &PlanNode> = BTreeMap::new();
    for node in &spec.nodes {
        if !is_valid_token(&node.id)
            || !is_valid_token(&node.step_kind)
            || !is_valid_token(&node.target)
        {
            return Err(PlanGuardError::InvalidNode);
        }
        if node_map.insert(node.id.as_str(), node).is_some() {
            return Err(PlanGuardError::DuplicateNode);
        }
    }

    if !is_valid_token(&spec.start) || !node_map.contains_key(spec.start.as_str()) {
        return Err(PlanGuardError::InvalidStart);
    }

    let mut terminal_set: BTreeSet<&str> = BTreeSet::new();
    for term in &spec.terminals {
        if !is_valid_token(term) || !node_map.contains_key(term.as_str()) {
            return Err(PlanGuardError::MissingTerminal);
        }
        if !terminal_set.insert(term.as_str()) {
            return Err(PlanGuardError::DuplicateTerminal);
        }
    }

    let mut edge_set: BTreeSet<(&str, &str)> = BTreeSet::new();
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for edge in &spec.edges {
        if !is_valid_token(&edge.from) || !is_valid_token(&edge.to) {
            return Err(PlanGuardError::InvalidNode);
        }
        if !node_map.contains_key(edge.from.as_str()) || !node_map.contains_key(edge.to.as_str()) {
            return Err(PlanGuardError::DanglingEdge);
        }
        if terminal_set.contains(edge.from.as_str()) {
            return Err(PlanGuardError::TerminalHasOutgoingEdge);
        }
        if edge.from == edge.to {
            return Err(PlanGuardError::CycleDetected);
        }
        if !edge_set.insert((edge.from.as_str(), edge.to.as_str())) {
            return Err(PlanGuardError::DuplicateEdge);
        }
        adj.entry(edge.from.as_str())
            .or_default()
            .push(edge.to.as_str());
    }

    for neighbors in adj.values_mut() {
        neighbors.sort_unstable();
    }

    // 3-color DFS from `start` to verify acyclicity on the reachable subgraph and
    // confirm every declared node is reachable (no hidden dead nodes).
    let mut color: HashMap<&str, u8> = HashMap::with_capacity(node_map.len());
    check_acyclic_dfs(spec.start.as_str(), &adj, &mut color)?;

    if color.len() != node_map.len() {
        return Err(PlanGuardError::UnreachableNode);
    }

    // Every leaf (node with no outgoing edges) must be declared as a terminal.
    for &node_id in node_map.keys() {
        let has_outgoing = adj.get(node_id).is_some_and(|n| !n.is_empty());
        if !has_outgoing && !terminal_set.contains(node_id) {
            return Err(PlanGuardError::MissingTerminal);
        }
    }

    // Enumerate paths with immediate hard cutoff at MAX_PLAN_PATHS.
    let mut paths: Vec<Vec<String>> = Vec::new();
    let mut current_path: Vec<String> = vec![spec.start.clone()];
    enum_paths_dfs(
        spec.start.as_str(),
        &adj,
        &terminal_set,
        &mut current_path,
        &mut paths,
    )?;

    if paths.is_empty() {
        return Err(PlanGuardError::MissingTerminal);
    }

    Ok(paths)
}

fn check_acyclic_dfs<'a>(
    node: &'a str,
    adj: &BTreeMap<&'a str, Vec<&'a str>>,
    color: &mut HashMap<&'a str, u8>,
) -> Result<(), PlanGuardError> {
    color.insert(node, 1); // visiting
    if let Some(neighbors) = adj.get(node) {
        for &next in neighbors {
            match color.get(next).copied().unwrap_or(0) {
                1 => return Err(PlanGuardError::CycleDetected),
                0 => check_acyclic_dfs(next, adj, color)?,
                _ => {}
            }
        }
    }
    color.insert(node, 2); // done
    Ok(())
}

fn enum_paths_dfs<'a>(
    node: &'a str,
    adj: &BTreeMap<&'a str, Vec<&'a str>>,
    terminals: &BTreeSet<&'a str>,
    current_path: &mut Vec<String>,
    paths: &mut Vec<Vec<String>>,
) -> Result<(), PlanGuardError> {
    if terminals.contains(node) {
        if paths.len() >= MAX_PLAN_PATHS {
            return Err(PlanGuardError::TooManyPaths {
                limit: MAX_PLAN_PATHS,
            });
        }
        paths.push(current_path.clone());
    }

    if let Some(neighbors) = adj.get(node) {
        for &next in neighbors {
            current_path.push(next.to_string());
            enum_paths_dfs(next, adj, terminals, current_path, paths)?;
            current_path.pop();
        }
    }

    Ok(())
}

fn write_framed_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
    hasher.update([0u8]);
}

fn write_framed_str(hasher: &mut Sha256, s: &str) {
    write_framed_bytes(hasher, s.as_bytes());
}

fn canonical_f64_bits(v: f64) -> u64 {
    if v == 0.0 {
        0.0f64.to_bits()
    } else if v.is_nan() {
        f64::NAN.to_bits()
    } else {
        v.to_bits()
    }
}

/// Computes the canonical lowercase 64-hex SHA-256 fingerprint over the entire [`PlanSpec`].
///
/// Uses injective length-prefixed, NUL-delimited framing (`u64_be_len || bytes || \0`)
/// and sorts `terminals`, `nodes`, and `edges` canonically so reordering declarations
/// preserves the digest while mutating or shifting text across any two fields changes it.
pub fn plan_fingerprint(spec: &PlanSpec) -> String {
    let mut hasher = Sha256::new();
    write_framed_str(&mut hasher, "sheprd-plan-spec-v1");
    write_framed_str(&mut hasher, &spec.plan_id);
    write_framed_str(&mut hasher, &spec.start);

    let mut terminals: Vec<&str> = spec.terminals.iter().map(String::as_str).collect();
    terminals.sort_unstable();
    terminals.dedup();
    hasher.update((terminals.len() as u64).to_be_bytes());
    for term in terminals {
        write_framed_str(&mut hasher, term);
    }

    let mut nodes: Vec<&PlanNode> = spec.nodes.iter().collect();
    nodes.sort_unstable_by(|a, b| {
        (a.id.as_str(), a.step_kind.as_str(), a.target.as_str())
            .cmp(&(b.id.as_str(), b.step_kind.as_str(), b.target.as_str()))
    });
    hasher.update((nodes.len() as u64).to_be_bytes());
    for node in nodes {
        write_framed_str(&mut hasher, &node.id);
        write_framed_str(&mut hasher, &node.step_kind);
        write_framed_str(&mut hasher, &node.target);
    }

    let mut edges: Vec<&PlanEdge> = spec.edges.iter().collect();
    edges.sort_unstable_by(|a, b| {
        (a.from.as_str(), a.to.as_str()).cmp(&(b.from.as_str(), b.to.as_str()))
    });
    hasher.update((edges.len() as u64).to_be_bytes());
    for edge in edges {
        write_framed_str(&mut hasher, &edge.from);
        write_framed_str(&mut hasher, &edge.to);
    }

    hasher.update(spec.caps.max_agents.to_be_bytes());
    hasher.update(spec.caps.max_tokens.to_be_bytes());
    hasher.update(spec.caps.max_wall_clock_secs.to_be_bytes());
    hasher.update(canonical_f64_bits(spec.caps.max_spend_usd).to_be_bytes());

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn is_lowercase_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Fail-closed runtime state machine enforcing an approved [`PlanSpec`].
///
/// Execution starts before `spec.start` (`current_node == None`) so the start node's
/// `step_kind`, `target`, and resource usage are always checked on the very first
/// [`PlanGuard::advance`] call.
#[derive(Debug, Clone)]
pub struct PlanGuard {
    spec: PlanSpec,
    approval: PlanApproval,
    fingerprint: String,
    nodes_by_id: HashMap<String, PlanNode>,
    edge_set: HashSet<(String, String)>,
    terminal_set: HashSet<String>,
    current_node: Option<String>,
    used_agents: u32,
    used_tokens: u64,
    used_wall_clock_secs: u64,
    used_spend_nano: u128,
    max_spend_nano: u128,
    last_unix: i64,
    halted: Option<String>,
    completed: bool,
}

impl PlanGuard {
    /// Validates `spec` and `approval` at `now_unix` and initializes a guard ready for
    /// the first step (`spec.start`).
    pub fn start(
        spec: PlanSpec,
        approval: PlanApproval,
        now_unix: i64,
    ) -> Result<Self, PlanGuardError> {
        let _paths = enumerate_plan_paths(&spec)?;

        if !is_valid_identity(&approval.requester_agent_id)
            || canonical_identity(&approval.requester_agent_id).is_empty()
        {
            return Err(PlanGuardError::InvalidApproval(
                "requester_agent_id must be ASCII [A-Za-z0-9_.:-], 1..=128 bytes".into(),
            ));
        }
        if !is_valid_identity(&approval.approver_id)
            || canonical_identity(&approval.approver_id).is_empty()
        {
            return Err(PlanGuardError::InvalidApproval(
                "approver_id must be ASCII [A-Za-z0-9_.:-], 1..=128 bytes".into(),
            ));
        }
        if canonical_identity(&approval.approver_id)
            .eq_ignore_ascii_case(canonical_identity(&approval.requester_agent_id))
        {
            return Err(PlanGuardError::SelfApproval);
        }

        if !is_lowercase_hex64(&approval.plan_sha256) {
            return Err(PlanGuardError::FingerprintMismatch);
        }
        let fingerprint = plan_fingerprint(&spec);
        if !constant_time_eq(approval.plan_sha256.as_bytes(), fingerprint.as_bytes()) {
            return Err(PlanGuardError::FingerprintMismatch);
        }

        if approval.approved_at_unix <= 0 {
            return Err(PlanGuardError::InvalidApproval(
                "approved_at_unix must be strictly positive".into(),
            ));
        }
        if approval.approved_at_unix > now_unix {
            return Err(PlanGuardError::InvalidApproval(
                "approved_at_unix cannot be in the future".into(),
            ));
        }
        if approval.expires_at_unix <= approval.approved_at_unix {
            return Err(PlanGuardError::InvalidApproval(
                "expires_at_unix must be strictly after approved_at_unix".into(),
            ));
        }
        if now_unix >= approval.expires_at_unix {
            return Err(PlanGuardError::ApprovalExpired);
        }

        let max_spend_nano = spend_cap_to_nano(spec.caps.max_spend_usd);
        let nodes_by_id = spec
            .nodes
            .iter()
            .map(|n| (n.id.clone(), n.clone()))
            .collect();
        let edge_set = spec
            .edges
            .iter()
            .map(|e| (e.from.clone(), e.to.clone()))
            .collect();
        let terminal_set = spec.terminals.iter().cloned().collect();

        Ok(Self {
            spec,
            approval,
            fingerprint,
            nodes_by_id,
            edge_set,
            terminal_set,
            current_node: None,
            used_agents: 0,
            used_tokens: 0,
            used_wall_clock_secs: 0,
            used_spend_nano: 0,
            max_spend_nano,
            last_unix: now_unix,
            halted: None,
            completed: false,
        })
    }

    fn halt(&mut self, err: PlanHalt) -> Result<(), PlanHalt> {
        self.halted = Some(err.to_string());
        Err(err)
    }

    /// Validates and commits a single plan step transition and its usage.
    ///
    /// Any refusal permanently latches the guard into a halted state; subsequent calls
    /// return [`PlanHalt::AlreadyHalted`].
    pub fn advance(
        &mut self,
        next_node: &str,
        step_kind: &str,
        target: &str,
        usage: StepUsage,
        now_unix: i64,
    ) -> Result<(), PlanHalt> {
        if let Some(reason) = &self.halted {
            return Err(PlanHalt::AlreadyHalted(reason.clone()));
        }

        if now_unix < self.last_unix {
            return self.halt(PlanHalt::ClockRollback {
                last_unix: self.last_unix,
                now_unix,
            });
        }

        if now_unix < self.approval.approved_at_unix || now_unix >= self.approval.expires_at_unix {
            return self.halt(PlanHalt::ApprovalExpired);
        }

        if self.completed {
            return self.halt(PlanHalt::ReachedTerminal);
        }

        let transition_ok = match &self.current_node {
            None => next_node == self.spec.start,
            Some(current) => self
                .edge_set
                .contains(&(current.clone(), next_node.to_string())),
        };
        if !transition_ok {
            let from = self
                .current_node
                .clone()
                .unwrap_or_else(|| "<start>".to_string());
            return self.halt(PlanHalt::OffPlanTransition {
                from,
                to: next_node.to_string(),
            });
        }

        let Some(node) = self.nodes_by_id.get(next_node) else {
            let from = self
                .current_node
                .clone()
                .unwrap_or_else(|| "<start>".to_string());
            return self.halt(PlanHalt::OffPlanTransition {
                from,
                to: next_node.to_string(),
            });
        };

        if step_kind != node.step_kind || target != node.target {
            let err = PlanHalt::OffPlanStep {
                node: node.id.clone(),
                expected_kind: node.step_kind.clone(),
                expected_target: node.target.clone(),
                got_kind: step_kind.to_string(),
                got_target: target.to_string(),
            };
            return self.halt(err);
        }

        if !usage.spend_usd.is_finite()
            || usage.spend_usd < 0.0
            || usage.spend_usd > MAX_PLAN_SPEND_USD
        {
            return self.halt(PlanHalt::InvalidUsage(format!(
                "spend_usd must be finite, non-negative, and <= {MAX_PLAN_SPEND_USD}"
            )));
        }

        let Some(new_agents) = self.used_agents.checked_add(usage.agents) else {
            return self.halt(PlanHalt::CapExceeded {
                cap: "max_agents",
                used: "overflow".into(),
                limit: self.spec.caps.max_agents.to_string(),
            });
        };
        let Some(new_tokens) = self.used_tokens.checked_add(usage.tokens) else {
            return self.halt(PlanHalt::CapExceeded {
                cap: "max_tokens",
                used: "overflow".into(),
                limit: self.spec.caps.max_tokens.to_string(),
            });
        };
        let Some(new_wall) = self
            .used_wall_clock_secs
            .checked_add(usage.wall_clock_secs)
        else {
            return self.halt(PlanHalt::CapExceeded {
                cap: "max_wall_clock_secs",
                used: "overflow".into(),
                limit: self.spec.caps.max_wall_clock_secs.to_string(),
            });
        };
        let delta_nano = spend_charge_to_nano(usage.spend_usd);
        let Some(new_spend_nano) = self.used_spend_nano.checked_add(delta_nano) else {
            return self.halt(PlanHalt::CapExceeded {
                cap: "max_spend_usd",
                used: "overflow".into(),
                limit: format_nano_usd(self.max_spend_nano),
            });
        };

        if new_agents > self.spec.caps.max_agents {
            return self.halt(PlanHalt::CapExceeded {
                cap: "max_agents",
                used: new_agents.to_string(),
                limit: self.spec.caps.max_agents.to_string(),
            });
        }
        if new_tokens > self.spec.caps.max_tokens {
            return self.halt(PlanHalt::CapExceeded {
                cap: "max_tokens",
                used: new_tokens.to_string(),
                limit: self.spec.caps.max_tokens.to_string(),
            });
        }
        if new_wall > self.spec.caps.max_wall_clock_secs {
            return self.halt(PlanHalt::CapExceeded {
                cap: "max_wall_clock_secs",
                used: new_wall.to_string(),
                limit: self.spec.caps.max_wall_clock_secs.to_string(),
            });
        }
        if new_spend_nano > self.max_spend_nano {
            return self.halt(PlanHalt::CapExceeded {
                cap: "max_spend_usd",
                used: format_nano_usd(new_spend_nano),
                limit: format_nano_usd(self.max_spend_nano),
            });
        }

        self.used_agents = new_agents;
        self.used_tokens = new_tokens;
        self.used_wall_clock_secs = new_wall;
        self.used_spend_nano = new_spend_nano;
        self.last_unix = now_unix;
        self.current_node = Some(next_node.to_string());
        if self.terminal_set.contains(next_node) {
            self.completed = true;
        }
        Ok(())
    }

    pub fn is_halted(&self) -> bool {
        self.halted.is_some()
    }

    pub fn halted_reason(&self) -> Option<&str> {
        self.halted.as_deref()
    }

    pub fn is_completed(&self) -> bool {
        self.completed
    }

    pub fn current_node(&self) -> Option<&str> {
        self.current_node.as_deref()
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn used_agents(&self) -> u32 {
        self.used_agents
    }

    pub fn used_tokens(&self) -> u64 {
        self.used_tokens
    }

    pub fn used_wall_clock_secs(&self) -> u64 {
        self.used_wall_clock_secs
    }

    pub fn used_spend_nano(&self) -> u128 {
        self.used_spend_nano
    }

    pub fn used_spend_usd(&self) -> f64 {
        self.used_spend_nano as f64 / NANO_USD_PER_USD
    }
}
