# Pluggable Agent Runtime Adapters

The gateway runs only its own runtime and doesn't start these adapters.

This harness ships a **Native Durable Runtime** inside `gateway/` (Rust + SQLite WAL hash-chained event log) and exposes a shared event/checkpoint contract so two additional runtimes plug in cleanly without rewriting UI or storage:

1. **Native Durable Runtime (`native`, default, Apache-2.0)** — In-process Rust loop with SQLite WAL event log, resumable replay (`after_seq`), idempotency keys, approvals, warm pool, and auto-compactor.
2. **LangGraph Adapter (`langgraph`, MIT)** — Python sidecar executing stateful graphs and HITL interrupts, persisting every step back into `harnessd`'s SQLite event log via `POST /api/sessions/:id/events`.
3. **Pi / Hermes Pattern Adapter (`pi_hermes`, MIT)** — TypeScript/Node sidecar (`adapters/node-sidecar/index.mjs`) providing minimal 4-tool core, progressive `SKILL.md` disclosure, session-tree branching, Playwright, Yjs CRDT, and MCP stdio tool servers.
