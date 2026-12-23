// Reference contract scaffold — NOT yet registered in web/src-tauri/gen/android (org.harness.localfirst).
// Issue #141: Reference Share-Sheet Intent Filter + Quick Settings Tile contract.
//
// Security invariants:
// - ZERO auth tokens, pair codes, or credentials in intent extras or deep-link URIs.
// - Real gateway scopes only: `read_approvals`, `decide_approvals`, `owner_session`.
// - Deep links never auto-execute mutations (`autoExecute = false`); approval/deny actions
//   require unlocked foreground confirmation with exact `payload_hash` and single-use `code`.
// - Share payloads are passed to `web/src/mobile/os/intents.ts` `sanitizeSharePayload`
//   with `localOnly = true` and `sourceTrust = "untrusted_share"` (`autoSubmit = false`).
// - Full absolute file paths are never forwarded; only the basename reference is kept.

package ai.harness.mobile.os

import android.net.Uri

enum class DeviceScope(val wireName: String) {
    READ_APPROVALS("read_approvals"),
    DECIDE_APPROVALS("decide_approvals"),
    OWNER_SESSION("owner_session"),
}

enum class ShareKind(val wireName: String) {
    TEXT("text"),
    URL("url"),
    FILE_REF("file_ref"),
}

data class SanitizedIntentEnvelope(
    val deepLink: Uri,
    val requiredScope: DeviceScope,
    val kind: ShareKind,
    val localOnly: Boolean = true,
    val autoExecute: Boolean = false,
)

object ShareTargetContract {
    const val SCHEME = "harness"
    const val HOST = "intent"

    private val SAFE_ID = Regex("\\A[A-Za-z0-9_-]{1,64}\\z")

    fun quickAskUri(localOnly: Boolean = true): Uri =
        Uri.Builder()
            .scheme(SCHEME)
            .authority(HOST)
            .appendPath("quick_ask")
            .appendQueryParameter("privacy", if (localOnly) "local_only" else "standard")
            .build()

    fun approvePendingUri(cardId: String? = null): Uri {
        val builder = Uri.Builder()
            .scheme(SCHEME)
            .authority(HOST)
            .appendPath("approve_pending")
        if (cardId != null && SAFE_ID.matches(cardId)) {
            builder.appendQueryParameter("card_id", cardId)
        }
        return builder.build()
    }

    fun shareToHarness(kind: ShareKind, localOnly: Boolean = true): SanitizedIntentEnvelope =
        SanitizedIntentEnvelope(
            deepLink = Uri.Builder()
                .scheme(SCHEME)
                .authority(HOST)
                .appendPath("share_to_harness")
                .appendQueryParameter("kind", kind.wireName)
                .appendQueryParameter("privacy", if (localOnly) "local_only" else "standard")
                .build(),
            requiredScope = DeviceScope.OWNER_SESSION,
            kind = kind,
            localOnly = localOnly,
            autoExecute = false,
        )

    fun watchLater(kind: ShareKind): SanitizedIntentEnvelope =
        SanitizedIntentEnvelope(
            deepLink = Uri.Builder()
                .scheme(SCHEME)
                .authority(HOST)
                .appendPath("watch_later")
                .appendQueryParameter("kind", kind.wireName)
                .build(),
            requiredScope = DeviceScope.OWNER_SESSION,
            kind = kind,
            localOnly = true,
            autoExecute = false,
        )
}

// AndroidManifest.xml integration note (web/src-tauri/gen/android):
// - Register `ACTION_SEND` (text/plain) targeting `ShareTargetContract.shareToHarness`.
// - Register a `TileService` subclass invoking `ShareTargetContract.quickAskUri(localOnly = true)`.
// - Register `res/xml/shortcuts.xml` on the launcher Activity.
