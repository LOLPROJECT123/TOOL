# Evaluation: oi-kit (Open Intelligence Kit) for TOOL

- **Issue:** #49
- **Date:** 2026-12-22
- **Verdict:** **REJECT** as a dependency. Two ideas are worth borrowing without adding any crate (see "Borrow").

## Why

1. TOOL already has what the spike set out to test, and in a form that fits its rules: reversible compaction with hash-checked originals. The toolkit's compaction hides messages and leaves restoring them to the host.
2. TOOL's controls work per call. One toolkit call can put several requests on the wire (four on repeated server errors, three when it recovers from a full context window).
3. The toolkit's HTTP client follows redirects unless the host asks otherwise. A host has to know to change that.
4. It adds a lot: 115 crate names the gateway does not have today, and a second major version of the HTTP library.
5. It is an alpha release.

Revisit if a later, stable release lets the host supply the HTTP client and set the retry count, and there is a concrete need TOOL cannot meet itself.

## Which project

| Field | Value (checked 2026-12-22) |
|---|---|
| Project | Open Intelligence Kit (`oi-kit-*` crates), the reusable parts behind the goose agent |
| Source | <https://github.com/aaif-goose/goose>, folder `crates/` |
| Docs | <https://goose-docs.ai/docs/oi-kit/> |
| Licence | Apache-2.0 (same as the gateway) |
| Version tested | `0.1.0-alpha.16`, published 2026-11-25 on crates.io |
| Commit | `766923df7a16679ee430eac43c9fc9c73caf4b33`, tag `oi-kit-v0.1.0-alpha.16` |
| Newer | Tag `oi-kit-v0.1.0-alpha.17` exists; it was not on crates.io when checked |
| Crates used | `oi-kit-agent`, `oi-kit-providers`, `oi-kit-provider-types`, `oi-kit-context-management` (all pinned with `=`), `rmcp 3.17.0` |

The related repository `aaif-goose/oi-kit-inference` (local model runtime) was not evaluated.

## What was run

`spikes/oi-kit` is a separate workspace with a committed lockfile. The toolkit sits behind the `oi` feature, off by default. A scripted server on 127.0.0.1 stands in for the model and records every request. Six tests pass with `cargo test --features oi`; they are not part of CI.

- One round trip through the toolkit's state machine: system prompt, history, one tool definition, a tool call back, the tool result, a final reply.
- The toolkit's compaction step, in both of its modes, on an 81-message history with twenty 4 KiB tool outputs.
- Its overflow recovery, its retry behaviour and its redirect behaviour.

The summary text came from the script. **Summary quality was not measured at all.**

## Safety check before building

Read before the first build: the build scripts and procedural macros in the Windows dependency tree (searched for network use, program starts and file writes), and the four toolkit crates (searched for the same, plus telemetry).

- Build scripts: compiler version probes, writes into the build folder, and `zstd-sys` compiling its bundled C. `rmcp` runs `git config` only inside its own source checkout. No downloads found.
- Telemetry: no telemetry or analytics exporter found in the four crates. They emit `tracing` spans (model name, token counts) and have a request logger; both do nothing unless the host installs a subscriber or logger. The spike installs neither, so there was no switch to turn off.
- Run time, read from source and **not exercised**:
  - `oi-kit-agent` contains the MCP client. Adding a stdio extension starts a program; for package-runner commands it first asks `api.osv.dev` about the package (`OSV_ENDPOINT` overrides the address).
  - The model catalogue is compiled in. A function to refresh it from the network exists; nothing in these crates calls it.
  - The default provider client does not turn off the system proxy.

This is a text search and a reading of the relevant parts, not an audit of about 66,000 lines of toolkit code or of the other crates. No vulnerability database was consulted.

## Results

### Round trip and prefix

Two requests (440 and 631 bytes). The second starts with exactly the message bytes of the first, the tool list was identical, and no timestamp or other text was added to the system prompt. A fake key placed in the history arrived unchanged: the toolkit does not redact.

### Compaction

Context limit set to 20,000 estimated tokens (bytes divided by four), threshold 0.5.

| | Full request | Summary call | Request after | Summary call shares with the full request |
|---|---|---|---|---|
| In-band (default) | 88,042 B, 82 messages | 91,531 B | 751 B, 4 messages | the first 81 messages |
| Standalone | 88,042 B, 82 messages | 87,432 B | 751 B, 4 messages | nothing |

- **What the model loses:** everything except the summary, a "your context was compacted" note and the latest prompt. No old tool output remained. The 751 B figure depends on the length of the scripted summary.
- **What is kept:** all 81 originals stayed in the conversation with their content unchanged, marked hidden from the model.
- **Undo:** no restore function was found in the two crates. A few lines of host code that put the visibility flags back reproduced the earlier request byte for byte. Nothing checks that the originals are unaltered.
- **Prefix:** both modes change the prefix once compaction applies. In-band keeps it for the summary call itself, so a provider cache can serve that call.
- **Oversized input (read from source):** if the summarising model also overflows, standalone summarising retries with more and more tool results left out of what the summariser sees.

### Against what TOOL does now

From reading `gateway/src/runtime/offload.rs` and `gateway/src/providers/`; TOOL was not run for this comparison, so there are no TOOL byte counts here.

| | oi-kit | TOOL |
|---|---|---|
| Summary | Written by a model (one extra call) | Cut from the messages: first 140 characters of each, at most 60 listed; no model call |
| Originals | In the conversation, flagged hidden | Copied to blobs first, checked against the event hash chain |
| Undo | Host must write it | Owner "Put back", verified, refused on any mismatch |
| Recent turns | Latest prompt | Last 4 turns and pinned messages kept word for word |
| Large tool output | Stays until compaction | Over 8 KiB: a short pointer of at most 2 KiB goes in the prompt |
| Prefix report | None | Each session request is compared with the previous one |

The model-written summary can carry far more meaning than TOOL's cut lines. That is a judgement; it was not measured.

## Can TOOL's controls wrap it

A wrapper around the toolkit's `Provider` trait sees each logical call, including the summary call, because compaction takes its model from the host.

| Control | Fit |
|---|---|
| Spend permit (one per call) | **Does not fit as is.** Measured: one `complete()` sent 4 requests on HTTP 500; `CompactingProvider` sent 3 for one call. The retry count is chosen by the provider, so a wrapper cannot set it. |
| Local Only / endpoint check | The host can check the address before building the client, but redirects are followed by default. Measured: a 307 moved the request body to a second server; `with_same_origin_redirects()` refused it. |
| Egress redaction and canary | A wrapper can redact messages before the toolkit serialises them. TOOL redacts the outgoing request today; a wrapper would also need to cover tool definitions and tool results. |
| Model integrity | Can be checked before each call to a local server. The toolkit's in-process model loading was not evaluated. |
| Hash-chained event log | The host owns storage, so it can append events. Compaction changes flags on stored messages, which would have to become new events. |

The request counts above are what reached the local test servers. They do not show that the toolkit opens no other connection.

## Cost

| Item | Value | How measured |
|---|---|---|
| Crates in the spike tree | 262 packages | `cargo tree -e normal,build`, Windows MSVC target, feature `oi` |
| New to the gateway | 115 crate names; 134 name+version pairs | compared with `gateway/Cargo.lock` (245 packages) |
| With HTTPS (`rustls-tls`) | 44 more lockfile entries, among them `aws-lc-sys` (C code, `cmake`), `ring` and `quinn` | `cargo update --workspace` on a copy; **not built** |
| HTTP library | `reqwest 0.13.5`; the gateway uses 0.12 | `cargo tree -i reqwest` |
| Clean debug build | 595 s with the feature, 12 s without | `CARGO_BUILD_JOBS=3` on a 12-core Windows laptop that was also running other builds; one run each |
| Licences | No copyleft found. Mostly MIT / Apache-2.0; also Unicode-3.0, BSD-3-Clause (`zstd`), Zlib, CC0 and MIT-0 choices | licence fields from `cargo metadata`, Windows tree |

Adoption would also mean writing the glue the spike needed (session type, effect type, storage), mapping toolkit messages to TOOL events, and following an alpha API.

**Platforms:** built and tested on Windows x86_64 only. The dependency tree resolves for Linux, macOS, Android, iOS and `wasm32-unknown-unknown`; none of those was built. GPU features were not enabled.

## Borrow (no dependency)

1. **Structured summary layout.** The toolkit asks for user intent, files, errors and fixes, pending tasks and current work as JSON. TOOL could offer a model-written summary of this shape on top of its reversible blobs, labelled as model-written, paid for through the spend gate, with the extractive summary as the fallback.
2. **Ask for the summary on the live prefix.** Appending the request to the conversation lets a provider cache serve most of that call.

Each would be its own issue and needs its own quality measurement.

## Addendum 46

- **Offline skill bundle format:** worth a small later issue only if owners need to carry skills to a machine without git. The skill import gate already works offline from a local git repository at an exact commit.
- **Hash-pinned MiniLM weights:** not now. No gateway feature computes embeddings today. If one is added, pin the file's SHA-256 through the existing model integrity check. No weights were downloaded.

## Not tested

Streaming; TLS and any real provider; MCP extensions; the toolkit's in-process inference; Python and Kotlin bindings; platforms other than Windows; summary quality; behaviour under a system proxy; a release-build size.

## How the crates were fetched

On the test machine Windows could not reach the certificate revocation server, so Cargo could not contact crates.io. The revocation check was not turned off. A small loopback mirror fetched from crates.io with curl's `--ssl-revoke-best-effort` (certificates are still validated, and a revocation list that cannot be reached is tolerated); Cargo verified each crate's checksum against the index as usual.
