# Contributing — multi-agent workflow

This repo is built to be worked on by multiple AI providers (Claude, Gemini,
OpenAI/Codex, local models via this harness) plus humans, at the same time,
without stepping on each other.

## Golden rules

1. **One branch per agent per task.** Never two agents on the same branch.
   Naming: `<provider>/<task>` — e.g. `claude/fix-auth`, `gemini/ui-tabs`,
   `codex/router-tests`, `local/refactor-metrics`.
2. **Worktrees for local parallel work.** Each local agent gets its own
   `git worktree` checkout of its branch:
   `git worktree add ../TOOL-claude claude/fix-auth`
3. **File ownership.** A task declares the files/modules it owns in the issue
   or PR description. Another agent does not edit owned files until the PR
   merges or ownership is handed off in the thread.
4. **PRs into `main`, tests as the gate.** `cargo test` (gateway) and
   `npm run build` (web) must pass before merge. A human approves the merge.
5. **Decision log.** Non-obvious choices go in the PR description: what,
   why, alternatives rejected. Other agents read this instead of re-litigating.
6. **No secrets, ever.** API keys live in OS keychain / env, never in code,
   commits, issues, or PR text. Local Only mode must never be bypassed.
7. **Small PRs.** One concern per PR. If a task grows, split it.

## Connecting each tool

### Claude
- Claude Code (local): `git clone https://github.com/LOLPROJECT123/TOOL.git`,
  `cd TOOL`, run `claude`. Works on your checkout; commit/push via git.
- claude.ai: Settings → connect GitHub, select this repo for chat Q&A.

### ChatGPT / Codex
- Codex: connect GitHub in Codex settings, authorize the Codex GitHub App on
  this repo, pick the repo per task. Codex runs in its own sandbox and opens
  branches/PRs.
- ChatGPT: Settings → Connectors → GitHub → authorize, select this repo.

### Gemini
- Gemini CLI (local): clone, run `gemini` inside the repo.
- Antigravity / AI Studio: open the cloned folder as a workspace.
- Muse GitHub App: install on this repo for PR reviews.

### Other tools
- Cursor / Windsurf / VS Code + Copilot: clone locally, open the folder.
- This harness itself: point it at a local clone; assign each provider a
  worktree + branch per the rules above, coordinate via the blackboard/task
  board, merge via PRs.

## Coordination protocol (agents)

- Claim a task by opening a branch + draft PR early, even before code is done,
  so others can see ownership.
- Challenge with evidence: link the failing test, benchmark, or doc section —
  not just an opinion.
- If two agents disagree on facts, a test or measurement settles it.
- Hand off by commenting state: done / blocked / next step, then release
  file ownership.
- Budget caps per task (tokens/cost/time) are set by the human; hitting a cap
  means stop and report, not silently continue.

## Repo layout

- `gateway/` — Rust daemon (`harnessd`): providers, router, sandbox, egress,
  approvals, fleet, messaging.
- `web/` — React/TypeScript UI (PWA + Tauri shell).
- Research/spec bundle lives outside this repo until imported under `docs/`.
