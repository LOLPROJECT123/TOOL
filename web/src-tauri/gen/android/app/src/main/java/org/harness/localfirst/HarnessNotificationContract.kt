package org.harness.localfirst

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build

/**
 * Pure Kotlin helper defining the fail-closed Android notification contract (#141).
 *
 * Security rules:
 * - Always displays the fixed generic line [FIXED_NOTIFICATION_TEXT]; never leaks
 *   prompts, secrets, card bodies, or single-use approval codes.
 * - Optional `card_id` values are strictly validated against [SAFE_CARD_ID]; invalid
 *   IDs are rejected cleanly and omitted so the generic pending list opens instead.
 * - Every action uses an explicit [ComponentName] targeting [MainActivity] with
 *   [PendingIntent.FLAG_IMMUTABLE] and [PendingIntent.FLAG_UPDATE_CURRENT].
 * - Zero `RemoteInput` or auto-approve bypasses: approval codes stay computer-only
 *   and tapping the notification opens the unlocked foreground UI for confirmation.
 */
object HarnessNotificationContract {
    const val CHANNEL_ID = "harness_waiting_updates"
    const val CHANNEL_NAME = "Waiting updates"
    const val FIXED_NOTIFICATION_TEXT = "Something is waiting in TOOL"
    const val ACTION_OPEN_PENDING = "harness://intent/approve_pending"
    const val DEFAULT_REQUEST_CODE = 1414

    private val SAFE_CARD_ID = Regex("\\A[A-Za-z0-9_-]{1,64}\\z")

    fun isValidCardId(cardId: String): Boolean = SAFE_CARD_ID.matches(cardId)

    /**
     * Returns [cardId] only when it matches [SAFE_CARD_ID]; otherwise returns `null`.
     */
    fun validateCardId(cardId: String?): String? {
        if (cardId == null) return null
        return if (isValidCardId(cardId)) cardId else null
    }

    /**
     * Builds the canonical `harness://intent/approve_pending` URI, appending
     * `?card_id=<validated>` only when [cardId] passes strict validation.
     */
    fun buildOpenPendingUri(cardId: String? = null): Uri {
        val base = Uri.parse(ACTION_OPEN_PENDING)
        val validCardId = validateCardId(cardId) ?: return base
        return base.buildUpon()
            .appendQueryParameter("card_id", validCardId)
            .build()
    }

    /**
     * Builds an explicit [Intent] targeting [MainActivity] with the validated URI.
     */
    fun buildOpenPendingIntent(
        context: Context,
        cardId: String? = null,
    ): Intent = Intent().apply {
        component = ComponentName(context, MainActivity::class.java)
        action = Intent.ACTION_VIEW
        data = buildOpenPendingUri(cardId)
        flags = Intent.FLAG_ACTIVITY_NEW_TASK or
            Intent.FLAG_ACTIVITY_CLEAR_TOP or
            Intent.FLAG_ACTIVITY_SINGLE_TOP
    }

    /**
     * Builds an explicit, immutable activity [PendingIntent] for notification taps
     * and actions. No `RemoteInput`, no background receivers, no auto-approve.
     */
    fun buildOpenPendingPendingIntent(
        context: Context,
        cardId: String? = null,
        requestCode: Int = DEFAULT_REQUEST_CODE,
    ): PendingIntent = PendingIntent.getActivity(
        context,
        requestCode,
        buildOpenPendingIntent(context, cardId),
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )

    /**
     * Creates the local notification channel on Android O+ with [NotificationManager.IMPORTANCE_DEFAULT].
     * Requires no push service or hosted backend.
     */
    fun ensureNotificationChannel(context: Context) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        val channel = NotificationChannel(
            CHANNEL_ID,
            CHANNEL_NAME,
            NotificationManager.IMPORTANCE_DEFAULT,
        ).apply {
            description = FIXED_NOTIFICATION_TEXT
            lockscreenVisibility = Notification.VISIBILITY_PUBLIC
        }
        manager.createNotificationChannel(channel)
    }
}
