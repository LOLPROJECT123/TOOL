# Evaluation: DeskDive (`lymvista/DeskDive`) as Local Agent Reference

- **Issue:** #15
- **Date:** 2026-12-18
- **Verdict:** **ADAPT / INTEGRATE VIA STDIO MCP (optional sidecar)** — do not replace `harnessd`'s Agents tab, but adopt DeskDive's `<6 ms` (vendor-reported) native screen capture + stdio MCP desktop-control pattern (and optionally allow users to attach DeskDive as an external MCP tool server under `harnessd` approval gates).

## 1. Verified Metadata & Maturity

| Field | Value (verified via GitHub API, 2026-12-18) |
|---|---|
| Repository | `https://github.com/lymvista/DeskDive` |
| Language | Rust |
| License (SPDX) | `Apache-2.0` (fully compatible with `harnessd`'s `Apache-2.0`) |
| GitHub Stars | 2,454 |
| Last Pushed | `2026-12-18T01:08:25Z` (actively maintained) |
| Binary Footprint | ~17 MB single native binary (vendor-reported; no Electron / Chromium runtime) |
| Platform Support | Linux (X11 primary), Windows, macOS |

## 2. Architecture Comparison vs. Harness Agents Tab

| Capability | Harness (`gateway/` + `web/`) | DeskDive (`lymvista/DeskDive`) | Gap / Opportunity |
|---|---|---|---|
| **Desktop capture & input** | Stubbed/policy-gated `handle_screen_takeover` in `gateway/src/agents/mod.rs` | Native OS screen capture (`<6 ms`, vendor-reported) + mouse/keyboard control in Rust | **Major gap in Harness** — DeskDive demonstrates pure-Rust native capture cross-platform in ~17 MB (vendor-reported; not independently benchmarked here) |
| **Model routing & BYOK** | Multi-provider router, Local Only lock, OS keychain BYOK, warm pool, budget caps | Direct BYOM (DeepSeek, Gemini Live, Ollama, OpenAI-compatible) | Harness is significantly stronger on privacy, Local Only enforcement, cost budgets, and multi-provider routing |
| **Safety & Approvals** | Two-axis sandbox (`SandboxMode` x `ApprovalPolicy`), command-bound single-use approval codes, immutable audit log, egress canary | Local execution without Harness's multi-tenant approval inbox or egress red-team controls | Keep Harness's approval + audit layer in front of any desktop action |
| **Agent Interop** | Internal playbook + Superbot + Codex workspace | Built-in **stdio MCP server** exposing desktop view/control to external agents | **High-value pattern** — attaching DeskDive (or an adapted Rust module) behind Harness's approval gate gives immediate real computer-use |

## 3. License & Security Review

- **License:** `Apache-2.0` matches `harnessd` (`gateway/Cargo.toml` is `Apache-2.0`). Both direct code adaptation (with attribution/NOTICE) and optional external binary integration are legally clean.
- **Security / Local Only constraint:** DeskDive supports cloud models (DeepSeek / Gemini Live) as well as local Ollama. If invoked from Harness, DeskDive **must** run in MCP-server-only mode (no direct model calls from DeskDive) so all LLM calls remain routed through `harnessd`'s Local Only lock, egress canary checks, and OS keychain vault.

## 4. Integration Cost & Recommendation

- **Option A — Optional stdio MCP sidecar (Recommended first step, Low cost: ~1–2 days):**
  - Register DeskDive as an opt-in local MCP tool provider in the Agents tab.
  - Gate every destructive desktop action (`click`, `type`, `hotkey`) behind `harnessd`'s existing single-use approval codes and audit log.
  - Zero new binary bloat in `harnessd` for users who do not need desktop takeover.
- **Option B — Adapt Rust capture primitives into `gateway/src/agents/` (Medium cost: ~1–2 weeks):**
  - Port DeskDive's native screen capture crate/pattern (`<6 ms` vendor-reported; benchmark locally before claiming latency) directly into `harnessd` for built-in zero-dependency screen takeover on Windows/macOS/Linux (X11 + Wayland follow-up).
- **Option C — Replace Agents tab with DeskDive (Rejected):**
  - Loses Harness's Local Only lock, approval separation, multi-agent playbooks, cost/metrics transparency, and PWA/mobile web UI.
