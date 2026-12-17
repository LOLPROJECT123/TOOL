#!/usr/bin/env node
/**
 * Harness CLI / TUI Client (Phase 3)
 * Shares sessions, approvals, sandboxed terminal execution, and egress/airplane tests
 * with the Chat UI via the loopback-only `harnessd` gateway (127.0.0.1:7700).
 *
 * Usage:
 *   node harness-cli.mjs sessions
 *   node harness-cli.mjs exec <session_id> "<command>" [approval_code]
 *   node harness-cli.mjs approvals
 *   node harness-cli.mjs approve <code>
 *   node harness-cli.mjs airplane-test
 */

const BASE = process.env.HARNESS_URL || "http://127.0.0.1:7700";
const [, , cmd, ...args] = process.argv;

async function call(path, method = "GET", body) {
  const res = await fetch(`${BASE}${path}`, {
    method,
    headers: body ? { "Content-Type": "application/json" } : {},
    body: body ? JSON.stringify(body) : undefined,
  });
  const data = await res.json();
  return { status: res.status, data };
}

async function main() {
  if (!cmd || cmd === "help" || cmd === "--help") {
    console.log(
      [
        "Harness CLI (loopback gateway: " + BASE + ")",
        "  sessions                          List shared chat/terminal sessions",
        "  exec <sid> <command> [code]       Run sandboxed command in session",
        "  approvals                         List pending/recent exec approvals",
        "  approve <code>                    Approve a single-use code (never bare 'yes')",
        "  deny <code>                       Deny a single-use approval code",
        "  airplane-test                     Run egress red-team + zero-outbound airplane test",
      ].join("\n")
    );
    return;
  }

  if (cmd === "sessions") {
    const { data } = await call("/api/sessions");
    console.log(JSON.stringify(data, null, 2));
  } else if (cmd === "approvals") {
    const { data } = await call("/api/approvals");
    console.log(JSON.stringify(data, null, 2));
  } else if (cmd === "approve" || cmd === "deny") {
    const code = args[0];
    if (!code || code.toLowerCase() === "yes") {
      console.error("Error: must supply the exact 4-char single-use approval code (bare 'yes' is rejected).");
      process.exit(1);
    }
    const { data } = await call(`/api/approvals/${encodeURIComponent(code)}/decide`, "POST", {
      decision: cmd === "approve" ? "approved" : "denied",
      decided_by: "cli-owner",
    });
    console.log(JSON.stringify(data, null, 2));
  } else if (cmd === "exec") {
    const [session_id, command, approval_code] = args;
    if (!session_id || !command) {
      console.error("Usage: harness-cli.mjs exec <session_id> \"<command>\" [approval_code]");
      process.exit(1);
    }
    const { data } = await call("/api/sandbox/exec", "POST", {
      session_id,
      actor: "cli-owner",
      tool_name: "shell_exec",
      command,
      source_trust: "user",
      sandbox_mode: "workspace_write",
      approval_policy: "granular",
      approval_code: approval_code || null,
      approver: "cli-owner",
    });
    console.log(JSON.stringify(data, null, 2));
  } else if (cmd === "airplane-test") {
    const { data } = await call("/api/egress/red-team", "POST", { model_name: "qwen3-4b-local" });
    console.log(JSON.stringify(data, null, 2));
  } else {
    console.error(`Unknown command: ${cmd}. Run with 'help'.`);
    process.exit(1);
  }
}

main().catch((err) => {
  console.error("CLI error:", err.message);
  process.exit(1);
});
