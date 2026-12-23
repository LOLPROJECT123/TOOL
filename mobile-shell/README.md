# Mobile Shell OS Integration Contracts (#141)

This directory defines the native OS integration contracts and machine-readable capability manifest for iOS and Android shells wrapping the Harness phone layout (`web/src/mobile/os/`).

> **Honest status:** `web/src-tauri/gen/android` (`org.harness.localfirst`) exists in this repository, while `mobile-shell/android/` is an **unwired reference contract scaffold** not yet registered there. There is currently **no Xcode iOS target** in this repository. Plain mobile web (PWA) cannot install native home-screen widgets or push notification relays.

## Architecture & Entry Points

| Entry Point | Platform Surface | Deep-Link URI | Required Scope |
| --- | --- | --- | --- |
| `widget` | iOS WidgetKit / Android AppWidget | `harness://intent/approve_pending` | `owner_session` (reads `GET /api/inbox/lanes`; approval-only `Device` tokens receive 403) |
| `ios_app_intent` | iOS App Intents (Siri, Shortcuts, Action Button) | `harness://intent/quick_ask` | `owner_session` |
| `android_shortcut` | Android Static Shortcuts (`quick_ask`, `approve_pending`, `share_to_harness`, `watch_later`) | `harness://intent/quick_ask`, `harness://intent/approve_pending`, `harness://intent/share_to_harness?kind=url&privacy=local_only`, `harness://intent/watch_later?kind=url` | `owner_session` / `read_approvals` |
| `android_tile` | Android Quick Settings Tile | `harness://intent/quick_ask` | `owner_session` |
| `share_sheet` | iOS Share Extension / Android `ACTION_SEND` | `harness://intent/share_to_harness?kind=url` | `owner_session` |
| `notification_action` | Interactive push actions (`approve_exact_hash`, `deny`, `quick_reply`) | `harness://intent/approve_pending?card_id=<id>` | `decide_approvals` (+ `read_approvals` to view card) / `owner_session` |
| `watch_later` | Local sanitized reference queue | `harness://intent/watch_later?kind=url` | `owner_session` |

Machine-readable definitions live in [manifest.json](./manifest.json).

## Security Rules (Fable Review)

1. **Real gateway scopes and pairing**:
   - All native OS entry points reuse the paired device's existing credentials stored in OS-protected storage (iOS Keychain / Android Keystore) inside the app shell.
   - Real gateway scopes only: `read_approvals` (`GET /api/phone/approvals`), `decide_approvals` (`POST /api/phone/approvals/{id}/decide`), and `owner_session` (`GET /api/inbox/lanes`, chat, share capture, Watch Later).
   - Approval-only `Device` tokens receive HTTP 403 on `/api/inbox/lanes`, which always surfaces as `"This device may not do this."`.

2. **Zero auth tokens in deep-link URLs & non-auto-execution**:
   - Only the `harness://intent/<action>` scheme and host are accepted.
   - `parseIntentUri` in `web/src/mobile/os/intents.ts` rejects any non-`harness://` scheme, userinfo, port, fragment, control/hidden/tag characters, internal whitespace, path traversal, duplicate query parameters, unknown actions, disallowed query parameters, and credential/token patterns (including `hpo_`/`hpd_`/`hpa_`, `github_pat_`, PEM headers, `pair`, `pairing_code`, `code`, `approval_code`, `payload_hash`, `token`, `secret`, `password`, etc.).
   - Deep links always parse with `autoExecute: false`: they open the relevant screen and never mutate state without explicit user confirmation.

3. **Zero secrets in push notification payloads & unlocked foreground confirmation**:
   - Push notification payloads are recursively validated to block secrets, approval codes, pair codes, hidden/bidi characters, absolute file paths, and chat transcripts at any nesting depth.
   - `approve_exact_hash` and `deny` require unlocked foreground confirmation (`UNNotificationActionOptions.authenticationRequired` + `.foreground` on iOS) with **both** the exact keyed `payload_hash` and single-use `code` via `POST /api/phone/approvals/{id}/decide`. There is no decide-by-id bypass.
   - `quick_reply` opens the composer in the unlocked foreground (`GET /api/inbox/lanes -> opens chat composer`) instead of sending unreviewed text from a lock screen.
   - OpenSpec changes and summaries that cannot be shown exactly on a phone screen (`can_approve_here: false`) must still be approved on the owner's computer.

4. **Untrusted share fencing & Local Only respected**:
   - Share-sheet capture defaults to `local_only: true`, disables external URL fetching, marks `sourceTrust: 'untrusted_share'`, and sets `autoSubmit: false`.
   - `formatUntrustedShareForComposer` wraps sanitized payloads in `<untrusted_shared_content>...</untrusted_shared_content>` (neutralizing any embedded closing tags) for composer prefill only.
   - Inbound shared payloads strip secrets, hidden bidi/zero-width/control/tag characters, URL userinfo, unsafe schemes, secret query/fragment parameters (including `#pair=`), URL-path secrets, and absolute file paths in both `title` and `text`.

5. **Watch Later privacy**:
   - Persists only sanitized metadata (`id`, `kind`, `title`, `url`, `addedAt`, `localOnly`), bounded to 50 items, and re-sanitizes entries on load from `localStorage` (dropping non-`http(s):` URLs).
   - Never stores chat transcripts, raw message bodies, approval codes, or secrets.

6. **Gateway reachability (honest posture)**:
   - The gateway currently listens on `127.0.0.1` and refuses non-loopback `Host` headers.
   - Remote phone access and push relay transport are separate follow-up work and are not faked here.
