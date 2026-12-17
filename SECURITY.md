# Security Policy

## Local-First Security Invariants
- `harnessd` binds to `127.0.0.1` only by default. Never bind `0.0.0.0` without explicit transport authorization.
- Egress is deny-by-default. Paid API calls (Claude, Gemini, OpenAI-compatible) require explicit user BYOK configuration and carry a data-residency label (`Local` | `Fleet` | `Self-hosted` | `Third-party API`).
- API keys are stored in the OS keychain or encrypted local secret store — never in plaintext config files, logs, or chat history.
- Subprocess-isolated hardware and software probes time out cleanly and never execute untrusted model code.
- Telemetry is off by default.

## Reporting a Vulnerability
Please report security issues privately to the project maintainers before public disclosure.
- Acknowledgement target: <= 2 business days
- Triage target: <= 5 business days
- Critical fix target: <= 14 days
