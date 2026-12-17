#!/usr/bin/env node
/**
 * Harness Node/TypeScript Sidecar Bridge (Phase 0/1 foundation)
 * Provides a loopback-only JSON/HTTP worker bridge for JS/TS-native capabilities
 * (Playwright, Yjs CRDT blackboard, MCP JS servers, Pi/Hermes extension hooks)
 * alongside the primary Rust `harnessd` core daemon.
 */
import http from "node:http";
import os from "node:os";

const PORT = Number(process.env.HARNESS_SIDECAR_PORT || 7701);
const HOST = "127.0.0.1"; // Strictly loopback-only

const server = http.createServer((req, res) => {
  res.setHeader("Content-Type", "application/json");
  if (req.url === "/health") {
    res.end(
      JSON.stringify({
        status: "ok",
        sidecar: "node-ts-bridge",
        node: process.version,
        platform: os.platform(),
        arch: os.arch(),
        capabilities: ["pi_hermes_extensions", "yjs_crdt_ready", "mcp_stdio_ready"],
      })
    );
    return;
  }
  res.statusCode = 404;
  res.end(JSON.stringify({ error: "not_found" }));
});

server.listen(PORT, HOST, () => {
  console.log(JSON.stringify({ event: "sidecar_started", host: HOST, port: PORT }));
});
