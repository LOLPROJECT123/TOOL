# ADR-0001: Local-First Rust Gateway Daemon + Multi-Runtime Sidecar Architecture

## Status
Accepted (2026-12-16)

## Context
The harness must run on Windows, macOS, and Linux hosts (with iOS/iPadOS, Android, and Web/PWA clients), auto-detect OS/compute/local models rapidly on first launch, survive client disconnects and restarts without data loss, and support ecosystems across Rust, TypeScript/Node, and Python.

## Decision
1. **Core Daemon (`gateway/`):** Rust binary (`harnessd`) binding strictly to `127.0.0.1`, owning SQLite WAL event-sourced state, subprocess-isolated OS/compute/local-model probing, fit math, model provider routing (Local + Claude + Gemini), metrics ledger, auto-compactor, and warm-pool preload.
2. **TypeScript/Node Sidecar (`adapters/node-sidecar/`):** Lightweight JSON-RPC/HTTP worker bridge for JS/TS-native features (Playwright, Yjs CRDT, MCP JS servers) that Rust does not natively host.
3. **Web/PWA Frontend (`web/`):** React + TypeScript + Vanilla CSS shared design system (WCAG 2.2 AA) served locally or inside Tauri 2.
4. **Pluggable Agent Runtimes (`packages/runtime-adapters/`):** Core durable SQLite event-sourced runtime shipped natively, with adapter contracts for LangGraph and Pi/Hermes-style harnesses.
5. **License:** Apache-2.0 for core and SDKs. Free with no monetization.
