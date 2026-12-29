# Mobile Shell OS Integration Contracts (#141)

This directory defines the planned native OS integration contracts and machine-readable manifest for iOS and Android shells wrapping the Harness phone layout (`web/src/mobile/os/`).

> **Honest status (`android_partially_wired`):** On Android (`web/src-tauri/gen/android`, package `org.harness.localfirst`), static app shortcuts (`android_shortcut`), the Quick Settings tile (`android_tile`), and the `text/plain` `ACTION_SEND` share target (`share_sheet.android_wired`) are wired through `IntentSanitizer.kt` and `MainActivity.kt` with fail-closed validation and zero auto-execution. Home-screen widgets (`widget`), iOS App Intents / Share Extension (`ios_app_intent`, `share_sheet.ios_wired`), and push/notification posting (`notification_action` — only the immutable launch `PendingIntent` builder exists) are **not wired yet**. There is currently **no Xcode iOS target** in this repository. Watch Later works on this phone only (not encrypted).

## What Can Work With Today's Phone Pairing

Phone pairing covers only health checks and the two approval routes (`/api/phone/approvals` and `/api/phone/approvals/{id}/decide`).

- Only `approve_pending` (`read_approvals`) can work with today's phone pairing.
- `owner_session` is **not** a phone scope. Quick Ask, Share to Harness, Watch Later sync, widgets, and Quick Reply need a new, narrow scope decided separately. The owner's sign-in is **never** stored on a phone.
- The single-use approval code is shown **only on the computer**, so a notification can never finish an approval by itself.

## Architecture & Entry Points

| Entry Point | Platform Surface | Planned Link | Scope Status | Wiring Status |
| --- | --- | --- | --- | --- |
| `widget` | iOS WidgetKit / Android AppWidget | `harness://intent/approve_pending` | Needs a new narrow scope | Not wired |
| `ios_app_intent` | iOS App Intents (Siri, Shortcuts, Action Button) | `harness://intent/quick_ask` | Needs a new narrow scope | Not wired (no Xcode target) |
| `android_shortcut` | Android Static Shortcuts (`quick_ask`, `approve_pending`, `share_to_harness`, `watch_later`) | `harness://intent/quick_ask`, `harness://intent/approve_pending`, `harness://intent/share_to_harness?kind=url&privacy=local_only`, `harness://intent/watch_later?kind=url` | `read_approvals` (`approve_pending`) / needs a new narrow scope | **Android wired** (`res/xml/shortcuts.xml`) |
| `android_tile` | Android Quick Settings Tile | `harness://intent/quick_ask` | Needs a new narrow scope | **Android wired** (`HarnessQuickAskTileService.kt`) |
| `share_sheet` | iOS Share Extension / Android `ACTION_SEND` | `harness://intent/share_to_harness?kind=url` | Needs a new narrow scope | **Android `text/plain` wired**; iOS not wired |
| `notification_action` | Notification tap opening the app | `harness://intent/approve_pending?card_id=<id>` | `decide_approvals` (+ `read_approvals` to view card) / needs a new narrow scope | Not wired (launch `PendingIntent` builder only) |
| `watch_later` | Local list on this phone only | `harness://intent/watch_later?kind=url` | Needs a new narrow scope for sync | On-device only (not encrypted) |

Machine-readable definitions live in [manifest.json](./manifest.json).

## Security Rules

1. **Privacy in links (`local_only` only)**:
   - A link or shared item may only ask for `local_only`, never for less.
   - `parseIntentUri` in `web/src/mobile/os/intents.ts` rejects non-`harness://` schemes, userinfo, ports, fragments, hidden/control/tag characters, whitespace, path traversal, duplicate keys, unknown parameters, any `privacy` value other than `local_only`, sign-in details, and non-normal link forms.
   - Links always parse with `autoExecute: false` and never change anything by themselves.

2. **Push notifications (off until turned on)**:
   - Push notifications are **off** until the owner turns them on.
   - No hosted service is required.
   - The only text that may pass Apple or Google push servers is a fixed generic line such as `"Something is waiting in TOOL"`.
   - Push payloads use a strict **allowlist**: only `kind` (`approval_waiting`, `inbox_update`, or `reminder`), optional `card_id` (`[A-Za-z0-9_-]{1,64}`), and optional non-negative whole-number `count`, capped at 256 bytes total.

3. **Approvals & Android notification behavior**:
   - On Android, a notification only opens the app through an explicit, immutable activity intent. No broadcast receiver or background service decides anything, and the lock screen shows only a generic line.
   - On iOS, notification actions require authentication and foreground launch (`UNNotificationActionOptions.authenticationRequired` + `.foreground`).
   - Card text and fingerprint always come from the list just read from the computer, never from the notification or the link. An unknown `card_id` opens the full list.
   - Finishing an approval requires both the card's exact fingerprint and the single-use code shown only on the computer.

4. **Shared text & Watch Later**:
   - Native code passes raw shared text on and never routes by itself.
   - The owner reads shared text before it is sent. Shared links are never fetched automatically.
   - Known token shapes, tracking parameters (`utm_*`, `fbclid`, `gclid`, `igshid`, `si`), hidden characters, and folder/network paths are removed before preview. A link can still be private by itself.
   - Watch Later is kept on this phone only, not encrypted. Anyone who can open the browser can read it.

5. **Reachability**:
   - The gateway currently listens on `127.0.0.1` and refuses non-loopback `Host` headers. Remote phone access and push transport are separate follow-up work.
