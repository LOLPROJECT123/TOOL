//! Canonical coding-tool schema (#63).
//!
//! `canonicalize(name, args)` is pure: it maps a tool name and a JSON
//! argument object onto one canonical call, or returns a structured
//! `InvalidArgs` error. Aliases are explicit per tool and only cover keys or
//! names that mean exactly the same thing; there is no fuzzy matching and no
//! case folding. `did_you_mean` is a hint for the caller and is never applied.
//!
//! Errors never echo argument values: only tool/field names (and only when
//! they look like identifiers), the expected type, and fixed text.

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CanonicalTool {
    Read,
    Write,
    Edit,
    Bash,
    Search,
    Diagnostics,
}

impl CanonicalTool {
    pub fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Edit => "edit",
            Self::Bash => "bash",
            Self::Search => "search",
            Self::Diagnostics => "diagnostics",
        }
    }

    /// Tools that change files or run programs. These never execute from a
    /// repaired (malformed) JSON payload.
    pub fn side_effecting(self) -> bool {
        !matches!(self, Self::Read | Self::Search)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Non-empty string without newline, carriage return or NUL.
    Path,
    /// Any string without NUL.
    Text,
    /// Non-empty string without NUL.
    NonEmptyText,
    Bool,
    UInt,
}

impl Kind {
    fn expected(self) -> &'static str {
        match self {
            Kind::Path => "string (a path on one line)",
            Kind::Text => "string",
            Kind::NonEmptyText => "non-empty string",
            Kind::Bool => "boolean",
            Kind::UInt => "non-negative integer",
        }
    }
}

struct FieldSpec {
    name: &'static str,
    aliases: &'static [&'static str],
    kind: Kind,
    required: bool,
}

struct ToolSpec {
    tool: CanonicalTool,
    /// First entry is the canonical name; the rest are explicit aliases with
    /// identical meaning (legacy gateway names and well-known provider names).
    names: &'static [&'static str],
    fields: &'static [FieldSpec],
}

const fn f(name: &'static str, aliases: &'static [&'static str], kind: Kind, required: bool) -> FieldSpec {
    FieldSpec { name, aliases, kind, required }
}

static SPECS: &[ToolSpec] = &[
    ToolSpec {
        tool: CanonicalTool::Read,
        names: &["read", "file_read", "read_file", "Read"],
        fields: &[f("path", &["file_path", "absolute_path"], Kind::Path, true)],
    },
    ToolSpec {
        tool: CanonicalTool::Write,
        names: &["write", "file_write", "write_file", "Write"],
        fields: &[
            f("path", &["file_path"], Kind::Path, true),
            f("content", &[], Kind::Text, true),
        ],
    },
    ToolSpec {
        tool: CanonicalTool::Edit,
        names: &["edit", "file_edit", "Edit"],
        fields: &[
            f("path", &["file_path"], Kind::Path, true),
            f("old_string", &["old_str"], Kind::NonEmptyText, true),
            f("new_string", &["new_str"], Kind::Text, true),
            f("replace_all", &[], Kind::Bool, false),
        ],
    },
    ToolSpec {
        tool: CanonicalTool::Bash,
        names: &["bash", "shell_exec", "Bash", "run_shell_command"],
        fields: &[f("command", &["cmd"], Kind::NonEmptyText, true)],
    },
    ToolSpec {
        tool: CanonicalTool::Search,
        names: &["search", "fast_search"],
        fields: &[
            f("query", &[], Kind::NonEmptyText, true),
            f("root", &["path"], Kind::Path, false),
            f("case_sensitive", &[], Kind::Bool, false),
            f("max_matches", &[], Kind::UInt, false),
        ],
    },
    ToolSpec {
        tool: CanonicalTool::Diagnostics,
        names: &["diagnostics"],
        fields: &[f("workspace", &["path"], Kind::Path, false)],
    },
];

/// Every tool name the canonical layer accepts, canonical names first.
pub fn known_tool_names() -> Vec<&'static str> {
    SPECS.iter().flat_map(|s| s.names.iter().copied()).collect()
}

/// Canonical arguments, one variant per tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum CanonicalArgs {
    Read { path: String },
    Write { path: String, content: String },
    Edit { path: String, old_string: String, new_string: String, replace_all: bool },
    Bash { command: String },
    Search { query: String, root: Option<String>, case_sensitive: bool, max_matches: Option<u64> },
    Diagnostics { workspace: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalCall {
    pub tool: CanonicalTool,
    pub args: CanonicalArgs,
    /// Number of alias rewrites applied (tool name alias counts as one, each
    /// argument key alias counts as one). Key names only, never values.
    pub alias_rewrites: u32,
}

/// Structured, value-free error returned instead of running anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InvalidArgs {
    pub status: &'static str,
    pub code: &'static str,
    pub tool: Option<String>,
    pub field: Option<String>,
    pub expected: Option<String>,
    pub did_you_mean: Option<String>,
    pub message: String,
    pub executed: bool,
}

impl InvalidArgs {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: "invalid_args",
            code,
            tool: None,
            field: None,
            expected: None,
            did_you_mean: None,
            message: message.into(),
            executed: false,
        }
    }
    pub fn tool(mut self, t: &str) -> Self {
        self.tool = Some(safe_name(t));
        self
    }
    pub fn field(mut self, k: &str) -> Self {
        self.field = Some(safe_name(k));
        self
    }
    pub fn expected(mut self, e: impl Into<String>) -> Self {
        self.expected = Some(e.into());
        self
    }
    pub fn hint(mut self, h: Option<&str>) -> Self {
        self.did_you_mean = h.map(|s| s.to_string());
        self
    }
}

/// Names (tool names, keys) are caller-chosen text. Echo them only when they
/// look like short identifiers (`[A-Za-z_][A-Za-z0-9_]{0,31}`); anything
/// else could be a value pasted into a key (API keys are longer or contain
/// '-'), so it is replaced by a placeholder.
pub fn safe_name(s: &str) -> String {
    let ok = !s.is_empty()
        && s.len() <= 32
        && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ok {
        s.to_string()
    } else {
        "<not shown>".to_string()
    }
}

fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
}

/// Suggest a known name that differs only in case or punctuation. Never applied.
fn suggest<'a>(given: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let g = squash(given);
    if g.is_empty() {
        return None;
    }
    candidates.into_iter().find(|c| squash(c) == g)
}

fn spec_for(name: &str) -> Option<&'static ToolSpec> {
    SPECS.iter().find(|s| s.names.contains(&name))
}

/// Resolve a tool name (exact match on the canonical name or an explicit alias).
pub fn resolve_tool(name: &str) -> Result<(CanonicalTool, bool), InvalidArgs> {
    match spec_for(name) {
        Some(s) => Ok((s.tool, s.names[0] != name)),
        None => Err(unknown_tool(name)),
    }
}

pub fn unknown_tool(name: &str) -> InvalidArgs {
    let all = SPECS.iter().flat_map(|s| s.names.iter().copied());
    let hint = suggest(name, all).and_then(|n| spec_for(n)).map(|s| s.names[0]);
    InvalidArgs::new(
        "unknown_tool",
        "This tool name is not known, so nothing was run. Known tools: read, write, edit, bash, search, diagnostics.",
    )
    .tool(name)
    .hint(hint)
}

fn check_kind(kind: Kind, v: &Value) -> Result<Value, &'static str> {
    match kind {
        Kind::Bool => v.as_bool().map(Value::Bool).ok_or("wrong_type"),
        Kind::UInt => v.as_u64().map(Value::from).ok_or("wrong_type"),
        Kind::Text | Kind::NonEmptyText | Kind::Path => {
            let s = v.as_str().ok_or("wrong_type")?;
            if s.contains('\0') {
                return Err("invalid_value");
            }
            if kind != Kind::Text && s.is_empty() {
                return Err("invalid_value");
            }
            if kind == Kind::Path && (s.contains('\n') || s.contains('\r')) {
                return Err("invalid_path");
            }
            Ok(Value::String(s.to_string()))
        }
    }
}

/// Map `(name, args)` onto one canonical call. Pure: no I/O, no clock.
pub fn canonicalize(name: &str, args: &Value) -> Result<CanonicalCall, InvalidArgs> {
    let spec = spec_for(name).ok_or_else(|| unknown_tool(name))?;
    let tool = spec.tool;
    let tname = spec.names[0];
    let mut rewrites: u32 = if spec.names[0] != name { 1 } else { 0 };

    let obj = args.as_object().ok_or_else(|| {
        InvalidArgs::new("wrong_type", "Tool arguments must be a JSON object. Nothing was run.")
            .tool(tname)
            .expected("object")
    })?;

    let mut slots: Vec<Option<(Value, &str)>> = vec![None; spec.fields.len()];
    for (key, val) in obj {
        let idx = spec
            .fields
            .iter()
            .position(|fs| fs.name == key || fs.aliases.contains(&key.as_str()));
        let Some(idx) = idx else {
            let names = spec.fields.iter().flat_map(|fs| std::iter::once(fs.name).chain(fs.aliases.iter().copied()));
            let hint = suggest(key, names)
                .and_then(|n| spec.fields.iter().find(|fs| fs.name == n || fs.aliases.contains(&n)))
                .map(|fs| fs.name);
            let known: Vec<&str> = spec.fields.iter().map(|fs| fs.name).collect();
            return Err(InvalidArgs::new(
                "unknown_field",
                format!("'{}' does not take this argument, so nothing was run. It takes: {}.", tname, known.join(", ")),
            )
            .tool(tname)
            .field(key)
            .hint(hint));
        };
        let fs = &spec.fields[idx];
        if slots[idx].is_some() {
            return Err(InvalidArgs::new(
                "conflicting_fields",
                format!("Two arguments both set '{}' (a name and its alias). Send only one. Nothing was run.", fs.name),
            )
            .tool(tname)
            .field(fs.name));
        }
        let checked = check_kind(fs.kind, val).map_err(|code| {
            let msg = match code {
                "invalid_path" => format!("'{}' must be a single-line path. Nothing was run.", fs.name),
                "invalid_value" => format!("'{}' must be a {} without NUL characters. Nothing was run.", fs.name, fs.kind.expected()),
                _ => format!("'{}' must be a {}. Nothing was run.", fs.name, fs.kind.expected()),
            };
            InvalidArgs::new(code, msg).tool(tname).field(fs.name).expected(fs.kind.expected())
        })?;
        if key != fs.name {
            rewrites += 1;
        }
        slots[idx] = Some((checked, fs.name));
    }

    for (fs, slot) in spec.fields.iter().zip(slots.iter()) {
        if fs.required && slot.is_none() {
            return Err(InvalidArgs::new(
                "missing_field",
                format!("'{}' needs the argument '{}'. Nothing was run.", tname, fs.name),
            )
            .tool(tname)
            .field(fs.name)
            .expected(fs.kind.expected()));
        }
    }

    let get = |n: &str| -> Option<&Value> {
        spec.fields
            .iter()
            .zip(slots.iter())
            .find(|(fs, _)| fs.name == n)
            .and_then(|(_, s)| s.as_ref().map(|(v, _)| v))
    };
    let s = |n: &str| get(n).and_then(|v| v.as_str()).map(|x| x.to_string());
    let req = |n: &str| s(n).unwrap_or_default();
    let b = |n: &str| get(n).and_then(|v| v.as_bool()).unwrap_or(false);

    let args = match tool {
        CanonicalTool::Read => CanonicalArgs::Read { path: req("path") },
        CanonicalTool::Write => CanonicalArgs::Write { path: req("path"), content: req("content") },
        CanonicalTool::Edit => CanonicalArgs::Edit {
            path: req("path"),
            old_string: req("old_string"),
            new_string: req("new_string"),
            replace_all: b("replace_all"),
        },
        CanonicalTool::Bash => CanonicalArgs::Bash { command: req("command") },
        CanonicalTool::Search => CanonicalArgs::Search {
            query: req("query"),
            root: s("root"),
            case_sensitive: b("case_sensitive"),
            max_matches: get("max_matches").and_then(|v| v.as_u64()),
        },
        CanonicalTool::Diagnostics => CanonicalArgs::Diagnostics { workspace: s("workspace") },
    };
    Ok(CanonicalCall { tool, args, alias_rewrites: rewrites })
}

/// The sandbox executor's (tool_name, command) for a canonical call. The
/// packing is deterministic so every alias form yields identical bytes, and
/// therefore the same approval hash and GateLog key. `None` means the tool
/// has no executor (diagnostics: blocked, see the PR decision log).
pub fn to_exec(call: &CanonicalCall) -> Option<(&'static str, String)> {
    match &call.args {
        CanonicalArgs::Read { path } => Some(("file_read", path.clone())),
        // Path cannot contain '\n' (rejected above), so the executor's
        // split-at-first-newline recovers path and content exactly, including
        // paths with spaces. The legacy "<path> <content>" form is untouched.
        CanonicalArgs::Write { path, content } => Some(("file_write", format!("{}\n{}", path, content))),
        CanonicalArgs::Edit { .. } | CanonicalArgs::Search { .. } => {
            let tool = if call.tool == CanonicalTool::Edit { "file_edit" } else { "file_search" };
            Some((tool, serde_json::to_string(&call.args).ok()?))
        }
        CanonicalArgs::Bash { command } => Some(("shell_exec", command.clone())),
        CanonicalArgs::Diagnostics { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn aliases_map_to_identical_canonical_calls() {
        let a = canonicalize("write", &json!({"path": "a b.txt", "content": "x\ny"})).unwrap();
        let b = canonicalize("file_write", &json!({"file_path": "a b.txt", "content": "x\ny"})).unwrap();
        let c = canonicalize("Write", &json!({"content": "x\ny", "file_path": "a b.txt"})).unwrap();
        assert_eq!(a.args, b.args);
        assert_eq!(a.args, c.args);
        assert_eq!(a.alias_rewrites, 0);
        assert_eq!(b.alias_rewrites, 2);
        assert_eq!(to_exec(&a), to_exec(&b));
        assert_eq!(to_exec(&a).unwrap(), ("file_write", "a b.txt\nx\ny".to_string()));

        let e1 = canonicalize("edit", &json!({"path": "f", "old_string": "a", "new_string": "b"})).unwrap();
        let e2 = canonicalize("Edit", &json!({"file_path": "f", "old_str": "a", "new_str": "b", "replace_all": false})).unwrap();
        assert_eq!(to_exec(&e1), to_exec(&e2));
        let b1 = canonicalize("bash", &json!({"command": "ls"})).unwrap();
        let b2 = canonicalize("shell_exec", &json!({"cmd": "ls"})).unwrap();
        assert_eq!(to_exec(&b1).unwrap(), ("shell_exec", "ls".to_string()));
        assert_eq!(to_exec(&b1), to_exec(&b2));
    }

    #[test]
    fn no_case_folding_or_fuzzy_names() {
        for n in ["READ", "bAsh", "write_files", "shell", "", "exec"] {
            let e = canonicalize(n, &json!({})).unwrap_err();
            assert_eq!(e.code, "unknown_tool", "{n}");
            assert!(!e.executed);
        }
        let e = canonicalize("READ", &json!({})).unwrap_err();
        assert_eq!(e.did_you_mean.as_deref(), Some("read"));
        let e = canonicalize("read", &json!({"Path": "x"})).unwrap_err();
        assert_eq!((e.code, e.field.as_deref(), e.did_you_mean.as_deref()), ("unknown_field", Some("Path"), Some("path")));
    }

    #[test]
    fn rejections_cover_each_rule() {
        let cases: Vec<(&str, Value, &str)> = vec![
            ("read", json!({"path": "a", "file_path": "a"}), "conflicting_fields"),
            ("read", json!({"path": "a", "offset": 3}), "unknown_field"),
            ("read", json!({"path": 5}), "wrong_type"),
            ("read", json!({"path": "a\nb"}), "invalid_path"),
            ("read", json!({"path": "a\rb"}), "invalid_path"),
            ("read", json!({"path": "a\u{0}b"}), "invalid_value"),
            ("read", json!({"path": ""}), "invalid_value"),
            ("read", json!({}), "missing_field"),
            ("read", json!(["a"]), "wrong_type"),
            ("write", json!({"path": "a"}), "missing_field"),
            ("edit", json!({"path": "a", "old_string": "", "new_string": "b"}), "invalid_value"),
            ("edit", json!({"path": "a", "old_string": "x", "new_string": "b", "replace_all": "yes"}), "wrong_type"),
            ("search", json!({"query": "q", "max_matches": -1}), "wrong_type"),
            ("bash", json!({"command": "ls", "timeout": 5}), "unknown_field"),
        ];
        for (tool, args, code) in cases {
            let e = canonicalize(tool, &args).unwrap_err();
            assert_eq!(e.code, code, "{tool} {args}");
            assert_eq!(e.status, "invalid_args");
            assert!(!e.executed);
        }
    }

    #[test]
    fn errors_never_echo_values() {
        let secret = "sk-SECRETVALUE0123456789";
        let long = "ghp_SECRETVALUE0123456789abcdefghijklmn";
        for k in [long, "a.b", "-x", "1abc"] {
            assert_eq!(safe_name(k), "<not shown>", "{k}");
        }
        let bad: Vec<(&str, Value)> = vec![
            ("read", json!({"path": format!("{secret}\n")})),
            ("read", json!({"path": 7, "x": secret})),
            ("write", json!({"path": secret})),
            ("bash", json!({"command": secret, "cwd": secret})),
            ("nope", json!({"command": secret})),
            ("read", json!({ secret: "a" })),
            (secret, json!({})),
        ];
        for (t, a) in bad {
            let e = canonicalize(t, &a).unwrap_err();
            let s = serde_json::to_string(&e).unwrap();
            assert!(!s.contains("SECRETVALUE"), "{s}");
        }
    }

    /// The executor treats file_read / file_search as read-only by name (no
    /// approval), so no side-effecting name or alias may map onto them.
    #[test]
    fn only_read_only_tools_map_to_read_only_executor_names() {
        let minimal = |t: CanonicalTool| match t {
            CanonicalTool::Read => json!({"path": "a"}),
            CanonicalTool::Write => json!({"path": "a", "content": ""}),
            CanonicalTool::Edit => json!({"path": "a", "old_string": "x", "new_string": ""}),
            CanonicalTool::Bash => json!({"command": "ls"}),
            CanonicalTool::Search => json!({"query": "q"}),
            CanonicalTool::Diagnostics => json!({}),
        };
        for name in known_tool_names() {
            let (t, _) = resolve_tool(name).unwrap();
            let call = canonicalize(name, &minimal(t)).unwrap();
            let exec = to_exec(&call).map(|(n, _)| n);
            let ro = matches!(exec, Some("file_read") | Some("file_search"));
            assert_eq!(ro, !t.side_effecting(), "{name} -> {exec:?}");
            if let Some(n) = exec {
                assert!(crate::sandbox::EXEC_TOOLS.contains(&n), "{n}");
            }
        }
    }

    #[test]
    fn diagnostics_has_no_executor() {
        let d = canonicalize("diagnostics", &json!({})).unwrap();
        assert!(to_exec(&d).is_none());
        assert!(CanonicalTool::Diagnostics.side_effecting());
        assert!(!CanonicalTool::Read.side_effecting());
    }
}
