# AGENTS.md — instructions for all AI agents working in this repo

Read CONTRIBUTING.md first. Summary:
- One branch per agent per task: `<provider>/<task>` (claude/…, gemini/…, codex/…, local/…).
- Declare file ownership in your PR description; do not edit files another open PR owns.
- Small PRs into `main`; `cargo test` (gateway/) and `npm run build` (web/) must pass.
- Decision log in PR description: what, why, alternatives rejected.
- No secrets in code/commits/PRs. Never bypass Local Only mode or egress checks.
- Free + local-first: no required hosted service, no telemetry by default, no monetization.
- Plain-language UI copy (Gemini-style clarity). Metrics visible everywhere.
- All platforms (Windows/macOS/Linux/Android/iOS/web) and all GPU vendors must keep working.
- If blocked or over budget cap: stop, comment state (done/blocked/next), release ownership.
