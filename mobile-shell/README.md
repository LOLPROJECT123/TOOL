# Mobile Shell OS Integration Contracts (#141)

This directory defines the native OS integration contracts and machine-readable capability manifest for iOS and Android shells wrapping the Harness phone layout (`web/src/mobile/os/`).

> **Honest status:** There is currently **no Xcode iOS target** or native Android project in this repository. Files under `ios/` and `android/` are reference contract scaffolds for future native builds and Fable security review. Plain mobile web (PWA) cannot install native home-screen widgets or push notification relays.

## Architecture & Entry Points

| Entry Point | Platform Surface | Deep-Link URI | Required Scope |
| --- | --- | --- | --- |
| `widget` | iOS WidgetKit / Android AppWidget | `harness://intent/approve_pending` | `read_inbox` |
| `ios_app_intent` | iOS App Intents (Siri, Shortcuts, Action Button) | `harness://intent/quick_ask` | `share_capture` |
| `android_shortcut` | Android Static Shortcuts | `harness://intent/quick_ask`, `harness://intent/approve_pending`, `harness://intent/watch_later` | `share_capture` / `approve_only` |
| `android_tile` | Android Quick Settings Tile | `harness://intent/quick_ask` | `share_capture` |
| `share_sheet` | iOS Share Extension / Android `ACTION_SEND` | `harness://intent/share_to_harness?kind=url` | `share_capture` |
| `notification_action` | Interactive push actions (`approve_exact_hash`, `deny`, `quick_reply`) | `harness://intent/approve_pending?card_id=<id>` | `approve_only` / `share_capture` |
| `watch_later` | Local sanitized reference queue | `harness://intent/watch_later?kind=url` | `share_capture` |

Machine-readable definitions live in [manifest.json](./manifest.json).

## Security Rules (Fable Review)

1. **Same device scopes and pairing as gateway**:
   - All native OS entry points reuse the paired device's existing credentials stored in OS-protected storage (iOS Keychain / Android Keystore) inside the app shell.
   - No parallel authentication channel or ambient bypass is introduced.
   - A 403 from the gateway always surfaces as `"This device may not do this."`.

2. **Zero auth tokens in deep-link URLs**:
   - Only the `harness://intent/<action>` scheme and host are accepted.
   - `parseIntentUri` in `web/src/mobile/os/intents.ts` rejects any non-`harness://` scheme, userinfo, port, fragment, path traversal, unknown action, disallowed query parameter, or parameter matching secret/token patterns (`token`, `auth`, `access_token`, `api_key`, `code`, `approval_code`, `payload_hash`, `secret`, `password`, `cookie`, `jwt`, `sig`, etc.).

3. **Zero secrets in push notification payloads**:
   - Push notification payloads may carry only non-sensitive metadata (such as `card_id` and a plain count summary).
   - They must **never** include approval codes, auth tokens, API keys, full file paths, or chat transcripts.
   - Approval actions (`approve_exact_hash`, `deny`) bind the exact keyed `payload_hash` and single-use code via `POST /api/phone/approvals/{id}/decide`. There is no decide-by-id bypass.
   - OpenSpec changes and summaries that cannot be shown exactly on a phone screen (`can_approve_here: false`) must still be approved on the owner's computer.

4. **Local Only respected**:
   - Share-sheet capture defaults to `local_only: true` and disables external URL fetching.
   - Inbound shared payloads are sanitized to strip secrets, hidden bidi/zero-width/control characters, URL userinfo, unsafe schemes, secret query parameters, and full absolute file paths.

5. **Watch Later privacy**:
   - Persists only sanitized metadata (`id`, `kind`, `title`, `url`, `addedAt`, `localOnly`), bounded to 50 items.
   - Never stores chat transcripts, raw message bodies, approval codes, or secrets.

6. **Gateway reachability (honest posture)**:
   - The gateway currently listens on `127.0.0.1` and refuses non-loopback `Host` headers.
   - Remote phone access and push relay transport are separate follow-up work and are not faked here.
