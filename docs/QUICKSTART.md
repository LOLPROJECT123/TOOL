# Harness — Fresh-Machine Quickstart & 3-Mode Verification (Apache-2.0, $0 Local-First)

## Prerequisites
- Rust toolchain (`cargo`), Node.js 20+, and (optional) a local LLM runner (`llama.cpp` `llama-server`, `ollama`, or `mlx-lm`).
- Zero paid subscriptions or accounts required. Optional BYOK keys supported for Claude, Gemini, OpenAI, OpenRouter, or any OpenAI-compatible API.

## 1. Build & Start
```bash
# Build frontend
cd web && npm install && npm run build

# Build & test Rust core gateway (binds 127.0.0.1:7700 only)
cd ../gateway && cargo test && cargo run
```
Open `http://127.0.0.1:7700` in your browser (or launch via Tauri 2 shell on Windows/macOS/Linux/iOS/Android).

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
1. **Mode 1 (Full Internet / LAN):** Pair a phone via `/api/fleet/pair`, choose LAN/mDNS (default), Headscale, WireGuard, or optional Tailscale, and verify Services (Jellyfin/Plex/Home Assistant) + Fleet idle borrowing.
2. **Mode 2 (Free In-Flight Messaging Tier):** Pick any subset of iMessage (own 8GB Mac bridge default), WhatsApp (dedicated number), or Messenger; test `@coder` commands and single-use approval codes (`approve A3F9`; bare `yes` is always rejected).
3. **Mode 3 (Offline / Airplane Mode):** Tap **Pre-Flight Sync**, enable Airplane Mode, queue tasks in the idempotent outbox, reconnect, and verify exactly-once execution.
