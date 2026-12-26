#!/usr/bin/env node
/**
 * Harness CLI / TUI Client (Phase 3)
 * Shares sessions, approvals, sandboxed terminal execution, and egress/airplane tests
 * with the Chat UI via the loopback-only `harnessd` gateway (127.0.0.1:7700).
 *
 * Environment:
 *   HARNESS_URL           Loopback gateway origin (default: http://127.0.0.1:7700)
 *   HARNESS_TOKEN         Bearer token for every command except `delegate`
 *   HARNESS_AGENT_TOKEN   The agent's own token; `delegate` uses only this one
 *
 * Usage:
 *   node harness-cli.mjs sessions
 *   node harness-cli.mjs exec <session_id> "<command>" [approval_code]
 *   node harness-cli.mjs approvals
 *   node harness-cli.mjs approve <code>
 *   node harness-cli.mjs deny <code>
 *   node harness-cli.mjs delegate --caps <cap1,cap2> [--mode read_only|workspace_write|container] [--ttl <minutes>] [--max-calls <n>]
 *   node harness-cli.mjs airplane-test
 */

import { realpathSync } from "node:fs";
import http from "node:http";
import https from "node:https";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DEFAULT_BASE = "http://127.0.0.1:7700";
const VALID_MODES = new Set(["read_only", "workspace_write", "container"]);
const VALID_CAPS = new Set([
  "tools.call",
  "sandbox.exec",
  "inbox.cards",
  "memory.propose",
  "devices",
  "egress.proxy",
  "agents.delegate",
]);
const MAX_TTL_MINUTES = 7 * 24 * 60; // 10080
const IPV4_LOOPBACK_RE = /^127(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}$/;
const TOKEN_RE = /^[\x21-\x7e]+$/;
const INVALID_BASE_URL_ERROR =
  "HARNESS_URL must be a loopback http(s) origin (localhost, 127.x.x.x, or [::1]) with no credentials, path, query, or fragment.";
const NO_AGENT_TOKEN_ERROR =
  "delegate needs the agent's own token in HARNESS_AGENT_TOKEN. Set it to the token issued to that agent. HARNESS_TOKEN is not used by delegate.";
// The limits Node's `fetch` has: this long without a byte, and the request ends.
const IDLE_LIMIT_MS = 300_000;
const MAX_ANSWER_BYTES = 16 * 1024 * 1024;

/**
 * One request straight to the address, over a connection of its own. Every
 * accepted address is on this computer, so no proxy belongs in between: the
 * agent made here has none, whatever Node's settings say about a proxy from
 * the environment. A redirect is an error. Errors name no address.
 */
export function directFetch(url, init, limits = {}) {
  const { idleMs = IDLE_LIMIT_MS, maxBytes = MAX_ANSWER_BYTES } = limits;
  const target = new URL(url);
  const transport = target.protocol === "https:" ? https : http;
  const agent = new transport.Agent();
  return new Promise((resolve, reject) => {
    const failed = (err) => reject(new Error(err.code ?? "the connection failed"));
    const req = transport.request(target, {
      method: init.method,
      headers: init.headers,
      agent,
      autoSelectFamily: true,
    });
    const stop = (reason) => {
      reject(new Error(reason));
      req.destroy();
    };
    req.setTimeout(idleMs, () => stop("no answer in time"));
    req.on("error", failed);
    req.on("response", (res) => {
      const status = res.statusCode;
      if ([301, 302, 303, 307, 308].includes(status)) {
        stop("the answer was a redirect, which is not followed");
        return;
      }
      const chunks = [];
      let size = 0;
      res.on("data", (chunk) => {
        size += chunk.length;
        if (size > maxBytes) stop("the answer was too large");
        else chunks.push(chunk);
      });
      res.on("error", failed);
      res.on("end", () => {
        const text = Buffer.concat(chunks).toString("utf8");
        resolve({ ok: status >= 200 && status < 300, status, text: async () => text });
      });
    });
    req.end(init.body);
  });
}

function redactToken(message, token) {
  const s = typeof message === "string" ? message : String(message ?? "");
  if (typeof token !== "string") return s;
  const trimmed = token.trim();
  if (!trimmed) return s;
  return s.split(trimmed).join("[REDACTED]");
}

function errorDetail(err, token) {
  const msg = err instanceof Error ? err.message : String(err);
  const causeMsg =
    err && typeof err === "object" && err.cause && typeof err.cause.message === "string"
      ? err.cause.message
      : "";
  const combined = causeMsg && causeMsg !== msg ? `${msg} (${causeMsg})` : msg;
  return redactToken(combined, token);
}

export function validateBaseUrl(raw) {
  if (typeof raw !== "string" || raw.trim().length === 0) {
    return { ok: false, error: INVALID_BASE_URL_ERROR };
  }
  let parsed;
  try {
    parsed = new URL(raw.trim());
  } catch {
    return { ok: false, error: INVALID_BASE_URL_ERROR };
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return { ok: false, error: INVALID_BASE_URL_ERROR };
  }
  if (parsed.username || parsed.password || parsed.search || parsed.hash || parsed.pathname !== "/") {
    return { ok: false, error: INVALID_BASE_URL_ERROR };
  }
  const host = parsed.hostname;
  const isLoopback = host === "localhost" || host === "[::1]" || IPV4_LOOPBACK_RE.test(host);
  if (!isLoopback) {
    return { ok: false, error: INVALID_BASE_URL_ERROR };
  }
  return { ok: true, origin: parsed.origin };
}

function parsePositiveInt(raw, flag, min, max) {
  if (typeof raw !== "string" || !/^-?\d+$/.test(raw.trim())) {
    return { ok: false, error: `${flag} must be a whole number.` };
  }
  const n = Number(raw.trim());
  if (!Number.isSafeInteger(n) || n < min || (max !== undefined && n > max)) {
    const range = max !== undefined ? `${min} to ${max}` : `at least ${min}`;
    return { ok: false, error: `${flag} must be ${range}.` };
  }
  return { ok: true, value: n };
}

/**
 * Parse arguments for `delegate` and build a strict `DelegateReq` payload
 * matching the gateway's `#[serde(deny_unknown_fields)]` schema.
 */
export function parseDelegateArgs(args) {
  const seen = new Set();
  let caps;
  let mode;
  let ttl;
  let maxCalls;

  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg === "--caps") {
      if (seen.has("--caps")) {
        return { ok: false, error: "Duplicate flag: --caps." };
      }
      seen.add("--caps");
      const value = args[++i];
      if (!value || value.startsWith("-")) {
        return { ok: false, error: "Missing value for --caps (comma-separated list)." };
      }
      const parts = value.split(",").map((c) => c.trim());
      if (parts.some((p) => p.length === 0)) {
        return { ok: false, error: "--caps contains an empty capability entry." };
      }
      const deduped = [];
      for (const cap of parts) {
        if (!VALID_CAPS.has(cap)) {
          return { ok: false, error: `--caps names an unknown capability. Known: ${[...VALID_CAPS].join(", ")}.` };
        }
        if (!deduped.includes(cap)) {
          deduped.push(cap);
        }
      }
      if (deduped.length === 0) {
        return { ok: false, error: "--caps must include at least one capability." };
      }
      caps = deduped;
    } else if (arg === "--mode") {
      if (seen.has("--mode")) {
        return { ok: false, error: "Duplicate flag: --mode." };
      }
      seen.add("--mode");
      const value = args[++i];
      if (!value || !VALID_MODES.has(value)) {
        return {
          ok: false,
          error: "Invalid --mode. Must be one of: read_only, workspace_write, container.",
        };
      }
      mode = value;
    } else if (arg === "--ttl") {
      if (seen.has("--ttl")) {
        return { ok: false, error: "Duplicate flag: --ttl." };
      }
      seen.add("--ttl");
      const value = args[++i];
      const parsed = parsePositiveInt(value, "--ttl", 1, MAX_TTL_MINUTES);
      if (!parsed.ok) return parsed;
      ttl = parsed.value;
    } else if (arg === "--max-calls") {
      if (seen.has("--max-calls")) {
        return { ok: false, error: "Duplicate flag: --max-calls." };
      }
      seen.add("--max-calls");
      const value = args[++i];
      const parsed = parsePositiveInt(value, "--max-calls", 1);
      if (!parsed.ok) return parsed;
      maxCalls = parsed.value;
    } else {
      return {
        ok: false,
        error: `Argument ${i + 1} after delegate is not a known flag. Run with 'help' to see the flags.`,
      };
    }
  }

  if (!caps || caps.length === 0) {
    return { ok: false, error: "Missing required flag --caps <cap1,cap2>." };
  }

  const body = { caps };
  if (mode !== undefined) body.max_sandbox_mode = mode;
  if (ttl !== undefined) body.ttl_minutes = ttl;
  if (maxCalls !== undefined) body.max_calls = maxCalls;

  return { ok: true, body };
}

export async function call(reqPath, method = "GET", body, token, opts = {}) {
  const rawBase =
    Object.hasOwn(opts, "baseUrl") && opts.baseUrl !== undefined
      ? opts.baseUrl
      : process.env.HARNESS_URL || DEFAULT_BASE;
  const validatedBase = validateBaseUrl(rawBase);
  if (!validatedBase.ok) {
    return { ok: false, status: 0, data: { error: validatedBase.error } };
  }

  const rawToken = Object.hasOwn(opts, "token")
    ? opts.token
    : token !== undefined
      ? token
      : process.env.HARNESS_TOKEN;

  const headers = {};
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
  }
  if (typeof rawToken === "string" && rawToken.length > 0) {
    if (!TOKEN_RE.test(rawToken)) {
      return { ok: false, status: 0, data: { error: "HARNESS_TOKEN contains invalid characters." } };
    }
    headers["Authorization"] = `Bearer ${rawToken}`;
  }

  const fetchImpl = opts.fetchImpl ?? directFetch;
  let res;
  try {
    res = await fetchImpl(`${validatedBase.origin}${reqPath}`, {
      method,
      headers,
      redirect: "error",
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
  } catch (err) {
    return {
      ok: false,
      status: 0,
      data: { error: `Could not reach gateway: ${errorDetail(err, rawToken)}` },
    };
  }

  const text = await res.text();
  let data;
  if (text.length === 0) {
    data = res.ok ? null : { error: `Request failed (HTTP ${res.status}).` };
  } else {
    try {
      data = JSON.parse(text);
    } catch {
      data = { error: text };
    }
  }
  return { ok: res.ok, status: res.status, data };
}

export async function runDelegate(args, opts = {}) {
  const token = Object.hasOwn(opts, "token") ? opts.token : process.env.HARNESS_AGENT_TOKEN;
  if (typeof token !== "string" || token.length === 0) {
    return { ok: false, status: 0, data: { error: NO_AGENT_TOKEN_ERROR } };
  }
  if (!TOKEN_RE.test(token)) {
    return { ok: false, status: 0, data: { error: "HARNESS_AGENT_TOKEN contains invalid characters." } };
  }

  const parsed = parseDelegateArgs(args);
  if (!parsed.ok) {
    return { ok: false, status: 0, data: { error: parsed.error } };
  }
  return call("/api/principals/agents/delegate", "POST", parsed.body, token, {
    baseUrl: opts.baseUrl,
    fetchImpl: opts.fetchImpl,
    token,
  });
}

async function main() {
  const [, , cmd, ...args] = process.argv;

  if (!cmd || cmd === "help" || cmd === "--help") {
    // Only an accepted origin is printed: a refused value may hold a user name and password.
    const base = validateBaseUrl(process.env.HARNESS_URL || DEFAULT_BASE);
    console.log(
      [
        "Harness CLI (loopback gateway: " + (base.ok ? base.origin : "HARNESS_URL is not a usable loopback origin") + ")",
        "Environment:",
        "  HARNESS_URL                       Loopback gateway origin (default: http://127.0.0.1:7700)",
        "  HARNESS_TOKEN                     Bearer token for every command except delegate",
        "  HARNESS_AGENT_TOKEN               The agent's own token; delegate uses only this one",
        "Commands:",
        "  sessions                          List shared chat/terminal sessions",
        "  exec <sid> <command> [code]       Run sandboxed command in session",
        "  approvals                         List pending/recent exec approvals",
        "  approve <code>                    Approve a single-use code (never bare 'yes')",
        "  deny <code>                       Deny a single-use approval code",
        "  delegate --caps <c1,c2> [--mode read_only|workspace_write|container] [--ttl <min>] [--max-calls <n>]",
        "                                    Issue a helper token using HARNESS_AGENT_TOKEN, with at most that agent's rights",
        "  airplane-test                     Run egress red-team + zero-outbound airplane test",
      ].join("\n")
    );
    return;
  }

  let result;
  if (cmd === "sessions") {
    result = await call("/api/sessions");
  } else if (cmd === "approvals") {
    result = await call("/api/approvals");
  } else if (cmd === "approve" || cmd === "deny") {
    const code = args[0];
    if (!code || code.toLowerCase() === "yes") {
      console.error("Error: must supply the exact 4-char single-use approval code (bare 'yes' is rejected).");
      process.exit(1);
    }
    result = await call(`/api/approvals/${encodeURIComponent(code)}/decide`, "POST", {
      decision: cmd === "approve" ? "approved" : "denied",
      decided_by: "cli-owner",
    });
  } else if (cmd === "exec") {
    const [session_id, command, approval_code] = args;
    if (!session_id || !command) {
      console.error("Usage: harness-cli.mjs exec <session_id> \"<command>\" [approval_code]");
      process.exit(1);
    }
    result = await call("/api/sandbox/exec", "POST", {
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
  } else if (cmd === "delegate") {
    result = await runDelegate(args);
  } else if (cmd === "airplane-test") {
    result = await call("/api/egress/red-team", "POST", { model_name: "qwen3-4b-local" });
  } else {
    console.error("Unknown command. Run with 'help'.");
    process.exit(1);
  }

  if (!result.ok) {
    console.error(JSON.stringify(result.data, null, 2));
    // Set, not forced: the process ends once the connection has closed.
    process.exitCode = 1;
    return;
  }
  console.log(JSON.stringify(result.data, null, 2));
}

function isDirectExecution() {
  if (!process.argv[1]) return false;
  const modulePath = fileURLToPath(import.meta.url);
  const resolvedArg = path.resolve(process.argv[1]);
  let entryPath = resolvedArg;
  try {
    entryPath = realpathSync(resolvedArg);
  } catch {
    /* fallback to resolvedArg */
  }
  if (process.platform === "win32") {
    return modulePath.toLowerCase() === entryPath.toLowerCase();
  }
  return modulePath === entryPath;
}

if (isDirectExecution()) {
  main().catch((err) => {
    console.error("CLI error:", redactToken(errorDetail(err, process.env.HARNESS_TOKEN), process.env.HARNESS_AGENT_TOKEN));
    process.exit(1);
  });
}
