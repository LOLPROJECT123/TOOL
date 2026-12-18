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
| Created / Maturity | Created `2026-12-15` (brand-new; **single maintainer**, bus factor = 1) |
| Last Pushed | `2026-12-18T01:08:25Z` (actively pushed, but very early-stage) |
| Binary Footprint | ~17 MB single native binary (vendor-reported; no Electron / Chromium runtime) |
| Platform Support | **Linux X11-tested only** (Windows/macOS targets exist in code but are not verified end-to-end; Wayland untested) |

## 2. Architecture Comparison vs. Harness Agents Tab

| Capability | Harness (`gateway/` + `web/`) | DeskDive (`lymvista/DeskDive`) | Gap / Opportunity |
|---|---|---|---|
| **Desktop capture & input** | Stubbed/policy-gated `handle_screen_takeover` in `gateway/src/agents/mod.rs` | Native OS screen capture (`<6 ms`, vendor-reported) + mouse/keyboard control in Rust | **Major gap in Harness** — DeskDive demonstrates pure-Rust native capture cross-platform in ~17 MB (vendor-reported; not independently benchmarked here) |
| **Model routing & BYOK** | Multi-provider router, Local Only lock, OS keychain BYOK, warm pool, budget caps | Direct BYOM (DeepSeek, Gemini Live, Ollama, OpenAI-compatible) | Harness is significantly stronger on privacy, Local Only enforcement, cost budgets, and multi-provider routing |
| **Safety & Approvals** | Two-axis sandbox (`SandboxMode` x `ApprovalPolicy`), command-bound single-use approval codes, immutable audit log, egress canary | Local execution without Harness's multi-tenant approval inbox or egress red-team controls | Keep Harness's approval + audit layer in front of any desktop action |
| **Agent Interop** | Internal playbook + Superbot + Codex workspace | Built-in **stdio MCP server** exposing desktop view/control to external agents | **High-value pattern** — attaching DeskDive (or an adapted Rust module) behind Harness's approval gate gives immediate real computer-use |

## 3. License, Maturity & Security Risks

- **License:** `Apache-2.0` matches `harnessd` (`gateway/Cargo.toml` is `Apache-2.0`). Both direct code adaptation (with attribution/NOTICE) and optional external binary integration are legally clean.
- **Extreme early-stage & bus-factor risk:** Repo was created `2026-12-15` with a **single maintainer**; APIs, MCP schemas, and capture behavior are likely to churn rapidly. Pin exact commits/versions if piloted.
- **Platform verification gap:** Effectively **Linux-X11-tested only**; Windows, macOS, and Linux Wayland support should be treated as untested until benchmarked and verified on each target OS.
- **Host-only Confirm UX (breaks remote/phone approval):** DeskDive's built-in confirmation prompt runs on the host desktop only — a user supervising an agent from their phone/PWA cannot approve or deny actions remotely. Harness's own approvals inbox (`GET /api/approvals` + single-use codes) must replace or wrap DeskDive's confirmation gate before any remote workflow.
- **Security / Local Only constraint:** DeskDive supports cloud models (DeepSeek / Gemini Live) as well as local Ollama. If invoked from Harness, DeskDive **must** run in MCP-server-only mode (no direct model calls from DeskDive) so all LLM calls remain routed through `harnessd`'s Local Only lock, egress canary checks, and OS keychain vault.

## 4. Integration Cost & Recommendation

- **Option A — Optional stdio MCP sidecar (Recommended first step, Realistic cost: ~1–2 weeks):**
  - Register DeskDive as a pinned, supervised, opt-in local MCP tool provider in the Agents tab (MCP-only mode, no direct LLM egress).
  - Bridge all destructive desktop actions (`click`, `type`, `hotkey`) through `harnessd`'s single-use approval inbox so phone/PWA remote approval works (cannot rely on DeskDive's host-only Confirm).
  - Verify and test capture/input on Windows, macOS, and Linux (X11 + Wayland) plus crash/timeout recovery.
  - Zero new binary bloat in `harnessd` for users who do not need desktop takeover.
- **Option B — Adapt Rust capture primitives into `gateway/src/agents/` (Medium–High cost: ~2–3 weeks):**
  - Port DeskDive's native screen capture crate/pattern (`<6 ms` vendor-reported; benchmark locally before claiming latency) directly into `harnessd` for built-in zero-dependency screen takeover on Windows/macOS/Linux (X11 + Wayland follow-up).
- **Option C — Replace Agents tab with DeskDive (Rejected):**
  - Loses Harness's Local Only lock, remote-capable approval separation, multi-agent playbooks, cost/metrics transparency, and PWA/mobile web UI.
