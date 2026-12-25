# Harness — Fresh-Machine Quickstart & 3-Mode Verification (Apache-2.0, $0 Local-First)

## Prerequisites
- Rust toolchain (`cargo`), Node.js 22+ (required for `npm test` native TypeScript stripping), and (optional) a local LLM runner (`llama.cpp` `llama-server`, `ollama`, or `mlx-lm`).
- Zero paid subscriptions or accounts required. Optional BYOK keys supported for Claude, Gemini, OpenAI, OpenRouter, or any OpenAI-compatible API.

## 1. Build & Start
```bash
# Build frontend
cd web && npm install && npm run build

# Build & test Rust core gateway (binds 127.0.0.1:7700 only)
cd ../gateway && cargo test && cargo run
```
Open the one-time owner pairing link printed by the gateway on first start (`http://127.0.0.1:7700/#pair=...`). To pair another window later, run `harnessd pair` (or `cargo run --release -- pair` from `gateway/`) and open the link it prints. Opening bare `http://127.0.0.1:7700` without signing in first displays an unsigned-in alert banner. (You can also launch via Tauri 2 shell on Windows/macOS/Linux/iOS/Android.)

Optional Node/TS sidecar (for JS/TS plugins, Playwright, Yjs, MCP servers):
```bash
node adapters/node-sidecar/index.mjs
```

Shared-session CLI:
```bash
node adapters/cli/harness-cli.mjs help
node adapters/cli/harness-cli.mjs airplane-test
```

## 2. Verify All Three Connectivity Modes
1. **Mode 1 (this computer):** Use the app in a browser on this computer. No other computer can be linked yet. You can add a phone under Needs you in the Terminal tab: its token can only list approvals and, if you allow it, approve or deny one with its code. The gateway accepts connections from this computer only, so a phone needs a forward to it (for example an SSH tunnel); no phone app ships yet.
2. **Mode 2 (messaging, not connected yet):** No iMessage, WhatsApp or Messenger bridge ships, and TOOL sends no messages. With the owner sign-in, `POST /api/messaging/inbound` takes a text as if it had arrived (`sender_id` must be a built-in one such as `owner_phone`; other senders are ignored) and answers in the same request: `approve <code>` and `deny <code>` decide a pending approval, and a bare `yes` is rejected. No task or `@coder` command is run.
3. **Mode 3 (Offline / Airplane Mode):** Tap **Pre-Flight Sync**, enable Airplane Mode, queue tasks in the idempotent outbox, reconnect, and verify exactly-once execution.
