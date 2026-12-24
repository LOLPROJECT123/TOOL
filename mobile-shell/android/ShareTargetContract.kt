// Reference contract scaffold — NOT yet registered in web/src-tauri/gen/android (org.harness.localfirst).
// Issue #141: Reference Share-Sheet Intent Filter + Quick Settings Tile contract.
//
// Rules:
// - ZERO auth tokens, pair codes, or sign-in details in intent extras or links.
// - Links may ONLY ask for `local_only` privacy (never less).
// - Native code passes raw shared text on and never routes or sends by itself.
// - Owner sign-in is NEVER stored on a phone. Phone pairing covers only health
//   checks and the two approval routes; everything else needs a new narrow scope.
// - Notifications MUST only open the app through an explicit, immutable
//   activity PendingIntent (`FLAG_IMMUTABLE`). No BroadcastReceiver or Service
//   decides anything, and the lock screen shows a generic line only
//   (e.g. "Something is waiting in TOOL").
// - Card text and fingerprint always come from the list just read from the
//   computer, never from the notification or the link. An unknown id opens the list.

package org.harness.localfirst

import android.net.Uri

enum class DeviceScope(val wireName: String) {
    READ_APPROVALS("read_approvals"),
    DECIDE_APPROVALS("decide_approvals"),
    NEEDS_NEW_SCOPE("needs_new_scope"),
}

enum class ShareKind(val wireName: String) {
    TEXT("text"),
    URL("url"),
    FILE_REF("file_ref"),
}

data class IntentEnvelope(
    val deepLink: Uri,
    val requiredScope: DeviceScope,
    val kind: ShareKind,
    val autoExecute: Boolean = false,
)

object ShareTargetContract {
    const val SCHEME = "harness"
    const val HOST = "intent"

    private val SAFE_ID = Regex("\\A[A-Za-z0-9_-]{1,64}\\z")

    fun quickAskUri(): Uri =
        Uri.Builder()
            .scheme(SCHEME)
            .authority(HOST)
            .appendPath("quick_ask")
            .appendQueryParameter("privacy", "local_only")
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

    fun shareToHarness(kind: ShareKind): IntentEnvelope =
        IntentEnvelope(
            deepLink = Uri.Builder()
                .scheme(SCHEME)
                .authority(HOST)
                .appendPath("share_to_harness")
                .appendQueryParameter("kind", kind.wireName)
                .appendQueryParameter("privacy", "local_only")
                .build(),
            requiredScope = DeviceScope.NEEDS_NEW_SCOPE,
            kind = kind,
            autoExecute = false,
        )

    fun watchLater(kind: ShareKind): IntentEnvelope =
        IntentEnvelope(
            deepLink = Uri.Builder()
                .scheme(SCHEME)
                .authority(HOST)
                .appendPath("watch_later")
                .appendQueryParameter("kind", kind.wireName)
                .build(),
            requiredScope = DeviceScope.NEEDS_NEW_SCOPE,
            kind = kind,
            autoExecute = false,
        )
}

// AndroidManifest.xml integration note (web/src-tauri/gen/android):
// - Register `ACTION_SEND` (text/plain) forwarding raw text to the web view without auto-routing.
// - Register a `TileService` subclass invoking an explicit, immutable activity intent for `quickAskUri()`.
// - Register `res/xml/shortcuts.xml` on `org.harness.localfirst.MainActivity`.
