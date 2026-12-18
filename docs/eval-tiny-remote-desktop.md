# Evaluation: 0.5 MB Remote-Desktop Transport (`LewisOrton/tailremote`) vs. Guacamole / noVNC / WebRTC / RustDesk

- **Issue:** #17
- **Date:** 2026-12-18
- **Verdict:** **REFERENCE / OPTIONAL EXTERNAL SIDECAR ONLY (do NOT vendor or link)** — `TailRemote` (`LewisOrton/tailremote`) is **AGPL-3.0**, which is incompatible with directly embedding into `Apache-2.0` `harnessd`. However, its **WebRTC + hardware HEVC/H.264 + browser-viewer-only over LAN/Tailscale** architecture is the right blueprint for Harness's screen takeover, with adaptive low-bitrate H.264/AV1 or keyframe-diff fallback for flight-Wi-Fi conditions.

## 1. Verified Metadata (TailRemote)

| Field | Value (verified via GitHub API, 2026-12-18) |
|---|---|
| Repository | `https://github.com/LewisOrton/tailremote` |
| Language | C |
| License (SPDX) | **`AGPL-3.0`** (strong network copyleft — cannot be statically/dynamically linked or copied into Apache-2.0 `harnessd`) |
| GitHub Stars | 10,502 |
| Last Pushed | `2026-12-18T05:09:13Z` (actively maintained) |
| Native Host Size | ~0.5 MB vendor-reported (~0.49 MB Windows, ~0.52 MB macOS, ~293 KB Linux/Omarchy) |
| Transport / Protocol | Peer-to-peer **WebRTC** (hardware-accelerated HEVC/H.264, up to 120 fps vendor-reported) to any standard web browser over LAN or Tailscale (WireGuard) |

## 2. Transport Comparison (Including Flight-Wi-Fi Conditions)

| Transport | License | Binary / Client | Protocol | Sourced Latency / Flight-Wi-Fi Behavior (300–700 ms RTT, 0.5–3 Mbps, 2–5% loss) | Security & Local-First Model |
|---|---|---|---|---|---|
| **TailRemote** (`LewisOrton/tailremote`) | `AGPL-3.0` | ~0.5 MB native C host (vendor-reported); browser viewer (0 install) | WebRTC (UDP/SRTP + HW HEVC/H.264) over LAN/Tailscale | LAN: single-digit ms (vendor-reported; not independently measured here). Flight Wi-Fi: UDP WebRTC avoids TCP head-of-line blocking and adapts bitrate smoothly; HEVC requires ~30–50% less bandwidth than H.264, though high RTT still affects interactive cursor feel. | DTLS-SRTP + WireGuard/Tailscale mesh; no mandatory cloud relay. **AGPL-3.0 blocks direct code reuse.** |
| **Native WebRTC in Rust (`webrtc-rs` / `str0m` + HW encode)** | `MIT` / `Apache-2.0` | Built into `harnessd`; browser PWA viewer (0 install) | WebRTC (UDP/SRTP + H.264/VP8/AV1) | Same UDP congestion control (GCC) advantage as TailRemote on lossy flight Wi-Fi; can drop to 5–15 fps / 300–800 kbps for agent supervision without TCP stalls. | Full Harness bearer auth, Local Only lock, single-use approval gates, zero third-party relays on LAN/Tailscale. |
| **Apache Guacamole** | `Apache-2.0` | Heavy (Java servlet + `guacd` C daemon + RDP/VNC server) | Custom HTTP/WebSocket tunnel over TCP | TCP-based: suffers head-of-line blocking under 2–5% packet loss on flight Wi-Fi, though aggressive PNG/WebP tile compression handles static UIs at low bandwidth. | Self-hosted, Apache-2.0, but operationally heavy for a local-first single-binary daemon. |
| **noVNC (RFB over WebSocket)** | `MPL-2.0` | Requires external VNC server + `websockify` | RFB over WebSocket (TCP) | High bandwidth on motion; TCP head-of-line stalls on flight Wi-Fi; poor mobile/HiDPI ergonomics. | Weak default auth unless wrapped in SSH/Tailscale/Harness auth. |
| **RustDesk** | `AGPL-3.0` | Heavy native client + optional self-hosted `hbbs`/`hbbr` relay | Custom UDP/TCP + VP8/VP9/AV1/H.264 | Good adaptive bitrate on constrained links; requires dedicated client app (not pure browser PWA). | End-to-end encrypted, self-hostable, but **`AGPL-3.0`** + heavy client footprint. |

> **Honesty note:** No live flight-Wi-Fi packet-loss benchmark was executed in this research-only PR; latency/bandwidth characteristics above are sourced from protocol properties (UDP/WebRTC GCC vs. TCP head-of-line blocking) and upstream project documentation.

## 3. Security Model & TailRemote-Specific Risks

### Omitted Upstream Risks in TailRemote (Must Mitigate Before Any Pilot)
1. **No authentication beyond tailnet membership:** TailRemote trusts any device on the same Tailscale/LAN network with no per-session user auth or bearer token — any compromised or shared tailnet peer can connect and take over the host desktop.
2. **Plain-HTTP signaling in Headscale mode:** Signaling falls back to unencrypted HTTP when paired with self-hosted Headscale, exposing SDP/session setup to on-path inspection or tampering.
3. **Unaudited hand-rolled C WebRTC stack:** TailRemote achieves its ~0.5 MB size via a custom, unaudited C WebRTC implementation rather than a hardened/fuzzed stack (`libwebrtc` / `str0m`), introducing memory-safety and remote-code-execution risk on network-facing parsers.
4. **Destructive auto-update bug already shipped:** Upstream has already shipped a destructive auto-update bug; auto-updating an unverified native binary with full desktop input privileges is unacceptable.

### Harness Security Invariants for Screen Takeover
1. **Zero cloud relays in Local Only mode:** Any remote-desktop transport must bind loopback/LAN/Tailscale only when Local Only is enabled (no public STUN/TURN servers).
2. **Approval-gated input injection:** Viewing the screen and injecting mouse/keyboard input must be separate permissions; input takeover must remain gated by Harness's single-use approval code and audit log.
3. **Host-header & bearer auth:** WebRTC signaling (`SDP` offer/answer) must run over Harness's authenticated `/api` routes (covered by PR #9 DNS-rebinding Host check and bearer token).

## 4. Recommendation

- **Do NOT vendor or link `TailRemote` or `RustDesk`** due to `AGPL-3.0` incompatibility with `Apache-2.0` `harnessd` (plus TailRemote's unaudited C WebRTC stack and lack of built-in auth).
- **Adopt the WebRTC browser-viewer pattern cleanly in Apache-2.0 Rust** when implementing real screen takeover:
  - Browser-native **WebRTC** viewer inside `web/` (zero client install, works on desktop/iOS/Android PWAs).
  - Pure-Rust memory-safe WebRTC (`str0m` or `webrtc-rs`, MIT/Apache-2.0) in `gateway/` with a low-bandwidth "flight Wi-Fi" preset (e.g., 5–10 fps, 500 kbps cap, keyframe-on-change) and LAN/Tailscale-only ICE candidates under Local Only mode.
- **Strict guardrails for any optional TailRemote sidecar pilot:** If tested externally as a short-term sidecar, it **must** be:
  - **Pinned** to an exact audited release/commit with SHA-256 verification and **auto-update disabled**,
  - **Supervised** by `harnessd` (started on demand only, killed on idle/session end),
  - **Mesh-only** (loopback/Tailscale ACL-restricted, never public, never plain-HTTP Headscale signaling), and
  - **Gated by Harness approvals** (never left running unsupervised with open desktop input).
