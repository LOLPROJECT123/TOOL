# Harness — Local-First, Model-Agnostic AI Workspace & Coding Harness

**License:** Apache-2.0 (Rust gateway + TypeScript/React web UI; Tauri desktop/Android packaging is planned — no `src-tauri/` project or installers are included in this archive)

Harness unifies a **Gemini-style plain-English Chat workspace**, a **Codex-style Coding & Sandboxed Terminal IDE**, and a **SuperBot / Grok Bot-style Teammate Agents Hub** on top of a single Rust gateway daemon (`harnessd` on `127.0.0.1:7700`).

---

## Key Capabilities (see audit notes for real-vs-stubbed status)

1. **Auto-Detection of OS, Hardware & Local Inference Engines (`GET /api/discovery`, `GET /api/inference/engines`)**
   - Detects OS/kernel/WSL2, processor features and cores, memory, graphics cards (NVIDIA; Apple Silicon; AMD on Linux and Windows; Intel on Windows only) and free disk space. The Hardware page shows only what was read; the rest is shown as unknown.
   - `HARNESS_MODEL_DIRS` adds folders to look in for model files, written as `PATH` is on your system.
   - **Local engines:** Looks for Ollama, llama.cpp, LM Studio, vLLM, MLX (Apple Silicon), Basalt and Magnitude on this computer. The [model picker](docs/model-picker.md) lists local models, and TOOL can [start and stop an installed `llama-server`](docs/engine-host.md).

2. **Cloud and enterprise providers with your own key (`POST /api/providers/key`, `/v1/chat/completions`)**
   - Google Gemini, OpenRouter, Anthropic Claude, OpenAI, DeepSeek, MiniMax, Alibaba Qwen, Amazon Bedrock, Azure AI Foundry, Databricks Mosaic AI, OpenCode Zen, and custom OpenAI-compatible endpoints (for example Xiaomi MiMo or LiteLLM).
   - Hard `Local Only` privacy enforcement blocks outbound third-party calls when enabled.
   - [Airplane Mode](docs/airplane-mode.md): while it is on, TOOL itself sends nothing off this computer. There is no switch for it on the pages yet; until then, use Local Only.
   - **Name the provider on `/v1`:** without `"provider"`, names starting with `gemini`, `claude`, `gpt-`, `o1` or `o3` (lowercase letters, digits, `.` and `-` only; not `gpt-oss` or `.gguf`) mean the hosted provider. Anything else needs `"provider"` unless `GET /v1/models` lists it; otherwise TOOL answers 400 and sends nothing. A listed `vendor/name` means OpenRouter, so if you run a model with such a name locally (LM Studio uses the same spelling), name the provider.
   - **Where a model runs:** before sending to a local engine or a custom endpoint on your computer or network, TOOL asks it whether the model runs there. A model that Ollama would run on another computer (including `:cloud` and `-cloud` names) is refused in every privacy class and nothing is sent. If Ollama cannot be asked, nothing is sent. A server that is not Ollama is used as it is: TOOL cannot tell where such a server computes. The first-token and reply times of a request do not include this check; whole-run timings (cascade, decide, benchmark) do.

3. **Pricing Catalog & Telemetry (`GET /api/pricing/catalog`, `GET /api/usage/budgets`)**
   - Builtin offline rate catalog by default — **no phone-home on startup**. Live OpenRouter catalog sync is opt-in (`HARNESS_PRICING_SYNC=1` or authenticated `POST /api/pricing/sync`, egress-logged). Tracks Input, Output, Cache Read, Cache Write, and Reasoning tokens (`tok/s`, TTFT labeled measured vs upper-bound, cold-load ms, cache hit %, estimated USD cost from catalog rates; not invoice-verified).
   - Configurable hard per-provider budget caps (`HARNESS_BUDGET_CAP_GEMINI`, `HARNESS_BUDGET_CAP_OPENROUTER`) + **OMP 10% quota-reserve fallback**.

4. **Harness Engine features**
   - **Verifier-Gated Cascade (`POST /api/cascade/solve`):** Fast tier-1 draft + zero-cost local sandbox test + escalation only on test failure (local test-gated escalation; benchmark on your hardware).
   - **OMP & Pi:** 2-char Hashline content-hash edits (`/api/tools/hashline/*`), in-process Rust code search (`/api/tools/search`), post-edit compiler diagnostics (`/api/tools/diagnostics`), minimal 4-tool leaf worker profile, `pi-context-kit` zero-LLM context pruning (`/api/context/prune`), and non-destructive session branching.
   - **DeepSeek & MiniMax/MiMo:** Byte-stable KV prefix fingerprint guard + shared HTTP/2 connection pool. Earlier reasoning is sent back to Claude only.
   - **T3 Code & Orca:** Isolated git worktrees (`/api/worktrees`), 4-tier per-thread permission modes (`supervised`, `auto_accept_edits`, `auto`, `full_access`), and external CLI discovery (`claude`, `codex`, `opencode`, `pi`, `omp`, `gemini`, `aider`, `goose`, `cursor-agent`).
   - **Nanocode 1.0, Octomind & Herdr:** Batched **Code Mode** (`/api/tools/code-mode`), SQLite **GateLog** crash-recovery replay (`/api/gatelog/*`), event-driven agent states (`working`, `idle`, `done`, `blocked`), portable agent manifests, and persistent project memory.
   - **SuperBot, OpenBot, Oh My Hermes, Optimus, Mika, Coder & OpenUU:** Named teammate Bots with 12×11 Squish robot avatars, per-Bot memory & cron routines, Bot-to-Bot delegation, Optimus secret/2FA Owner Tasks, OMH model fallback chains & evidence-aware completion gate, Mika `same_state`/`state_cycle` loop guard & task-to-skill promotion, Coder circuit breakers, OpenUU plain-language Link Check, and secret-scrubbed team export.
   - **Buzz, OpenAgents & Paperclip Team Sharing:** Shared usage pool with monthly USD limits for Bots (`/api/workspace/members`): a Bot's paid call that could take it past its limit for the calendar month (UTC) is refused before anything is sent (the starting Bots have limits of $5, $5, $3 and $2, and this month's earlier paid calls count), `@mention` Bot routing inside shared channels (`/api/channels/{id}/messages`), and Goal/Ticket board (`/api/tickets`).

---

## Quick Start (Run on Your Laptop — Windows, macOS, or Linux)

### Option A: Run from Source (All Platforms)
Prerequisites: **Rust 1.80+** (`cargo`) and **Node.js 20+** (`npm`).

```bash
# 1. Build the React frontend (already prebuilt in web/dist!)
cd web && npm install && npm run build && cd ..

# 2. Start the Rust gateway daemon (serves UI + API + /v1 proxy on http://127.0.0.1:7700)
cd gateway
# Optional: set your API keys in environment (or paste them inside the app under Hardware & Models -> BYOK API Providers)
# export GEMINI_API_KEY="your-key"
# export OPENROUTER_API_KEY="sk-or-v1-..."
cargo run --release
```
On first start the gateway prints a sign-in link (`http://127.0.0.1:7700/#pair=...`); open it in your browser on this computer. After that it does not print one again; run `harnessd pair` whenever you need a new link.

### Sign-in: owner, browser and agents
Every `/api` and `/v1` route requires a bearer token — loopback alone is not authentication, since any website could otherwise POST to `127.0.0.1:7700`. The gateway decides who is calling from the token, never from the request body.

- **Browser (owner):** on first start (while no browser is signed in) the gateway prints a one-time sign-in link. Opening it in a browser on this computer signs that browser in as the owner (the link works once, for 10 minutes; requests from other machines are refused). Later starts only say to run `harnessd pair`. Lost the sign-in (cleared browser data, new browser, expired after 30 days)? Run `harnessd pair` (or `cargo run --release -- pair`) and open the new link; it works even if another browser is still signed in. Signed-in browsers can be removed with `DELETE /api/principals/<id>`. Too many attempts with wrong links make the gateway refuse unknown links for up to 10 minutes; a fresh link from `harnessd pair` still works.
- **Approvals are tied to who asked:** an approval can only be used by the same requester (the owner, or the same agent) in the same chat session for the same action. The approvals list and inbox show who asked.
- **Scripts/CLI (owner):** the owner token lives in `<data_dir>/auth-token` (mode 0600). It is never printed and never handed out over HTTP.

```bash
export HARNESS_TOKEN="$(cat ~/.local/share/harness/auth-token)"   # path varies by OS/data dir
curl -H "Authorization: Bearer $HARNESS_TOKEN" http://127.0.0.1:7700/api/health
# or pin your own token:  HARNESS_TOKEN=... cargo run --release
```

- **Agents:** the owner issues each agent its own token for one chat session (`POST /api/principals/agents`). Agent tokens can only run tools and sandbox commands in that session and post inbox cards; they cannot see or decide approvals, secrets, settings or keys. When an action needs approval, the agent gets an approval id, you approve it, and the agent's next identical request runs it once.

Limits: a program running as your own OS user can read `<data_dir>/auth-token` and the database, so this protects you from agents that only hold their own token and from commands in the sandbox (which cannot read the data folder), not from an unsandboxed program running as you.

**Git settings and hooks:** TOOL's file tools work on a repository's files; its git settings and hooks are changed from a normal terminal. Files linked under more than one name aren't changed in place.

State-changing requests with a foreign `Origin`/`Referer` are rejected (CSRF defense), and CORS is limited to the gateway UI and Vite dev origins.

### Option B: Prebuilt Native Installers
Not included in this archive (the AppImage/.deb/APK binaries were omitted to keep it lightweight, and no Tauri project is present yet). Build from source (Option A) or see `docs/PACKAGING.md` for the packaging plan.

---

## Phone Layout, Usage Meter & Side Questions

- **Phone layout ([docs/mobile-shell.md](docs/mobile-shell.md)):** Tabs (`Home`, `Agent`, `Images`) and tiles under `More` (`Temporary chat`, `Library`, `Projects`, `Artifacts`, `Code`, `Scheduled`, `Plugins`, `Voice`, `Settings`, `Device & OS`). Honest limits: the Images tab makes local geometric patterns only (no image model yet), agents cannot be started from the phone, scheduled tasks can be written down and managed, but nothing runs by itself yet, Watch Later is kept on this phone only and is not encrypted, and remote chat from a real phone is not wired yet. Native OS integration contracts live in [mobile-shell/README.md](mobile-shell/README.md) (not wired yet; no iOS target in this repo).
- **Temporary chat ([docs/temporary-chat.md](docs/temporary-chat.md)):** In-memory only (`POST /api/temp-chat/reply`). The messages are kept only in the open page and are gone when you close or leave it. Spending and usage figures and one audit line are kept, without chat text. If you pick a cloud model, its provider receives the messages and may keep them.
- **Usage meter ([docs/usage-meter.md](docs/usage-meter.md)) & provider balances ([docs/provider-balances.md](docs/provider-balances.md)):** Owner-only gateway routes (`GET /api/usage-meter`, `GET /api/usage-meter/history`, `PUT/DELETE /api/usage-meter/balance/<provider>`) with `exact` / `estimated` / `unknown` certainty labels — unknown values are never shown as `0`. The composer meter (`web/src/components/usage-meter/`) is mounted in the phone layout composer (`web/src/mobile/home/Composer.tsx`); wiring it into the full desktop layout (`web/src/App.tsx`) is pending.
- **Slash commands & `/btw` side questions ([docs/commands.md](docs/commands.md)):** Context-aware side questions (`gateway/src/btw/`, `web/src/components/BtwPanel.tsx`) with citations and a local-model default. Side questions are stored with the chat on the computer (read-only against main chat history).
- **Onboarding, Desktop Parity Hub, Quote + Side Question, and Accessibility/i18n (on `main`, pending wiring):** Reusable `FirstLaunchFlow`, `EmptyStateCard`, and `ErrorStateCard` live in `web/src/components/onboarding/`; Desktop Parity Hub components live in `web/src/components/desktop-parity/`; **Quote + Side Question** components live in `web/src/components/quote-side/`; and accessibility & i18n helpers live in `web/src/i18n/` ([docs/accessibility-i18n.md](docs/accessibility-i18n.md)). All are pending wiring into `App.tsx`.

---

## Running the Automated Test Suite

```bash
cd gateway && cargo test
```
Rust unit & integration tests across Phases 0–9, including security regression tests (auth rejection, foreign-Origin CSRF block, approval-code separation, endpoint validation, Local Only hard block).

```bash
cd web && npm test
```
Web UI tests (requires Node 22+, running `node --test "src/**/*.test.mjs"`). For manual desktop and mobile verification, see [docs/ui-qa-checklist.md](docs/ui-qa-checklist.md).
