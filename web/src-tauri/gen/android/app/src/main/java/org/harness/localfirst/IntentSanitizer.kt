package org.harness.localfirst

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import org.json.JSONObject

/**
 * Pure, fail-closed validator for incoming Android intents (#141).
 *
 * Security rules:
 * - Zero auth tokens, pair codes, or sign-in details in links.
 * - Links may only ask for `local_only` privacy.
 * - Shared text is strictly bounded before filtering, stripped of ASCII control
 *   characters (except `\n` and `\t`), tagged `untrusted_share`, and never
 *   auto-executed, auto-submitted, or auto-fetched.
 * - Notifications only open the app through an explicit, immutable activity
 *   [PendingIntent] with generic lock-screen text.
 * - JSON envelopes are serialized solely with [JSONObject].
 */
sealed class SanitizedOsIntent {
    abstract fun toJsonString(): String

    data class IntentUri(
        val uri: String,
        val action: String,
        val params: Map<String, String>,
    ) : SanitizedOsIntent() {
        override fun toJsonString(): String {
            val obj = JSONObject()
            obj.put("envelope_type", "intent_uri")
            obj.put("uri", uri)
            obj.put("action", action)
            obj.put("auto_execute", false)
            return obj.toString()
        }
    }

    data class Share(
        val kind: String,
        val title: String,
        val text: String,
        val sourceTrust: String = SOURCE_TRUST_UNTRUSTED_SHARE,
        val autoExecute: Boolean = false,
        val autoSubmit: Boolean = false,
        val autoFetch: Boolean = false,
    ) : SanitizedOsIntent() {
        override fun toJsonString(): String {
            val obj = JSONObject()
            obj.put("envelope_type", "share")
            obj.put("kind", kind)
            obj.put("title", title)
            obj.put("text", text)
            obj.put("source_trust", sourceTrust)
            obj.put("auto_execute", autoExecute)
            obj.put("auto_submit", autoSubmit)
            obj.put("auto_fetch", autoFetch)
            return obj.toString()
        }
    }

    companion object {
        const val SOURCE_TRUST_UNTRUSTED_SHARE = "untrusted_share"
    }
}

object IntentSanitizer {
    const val SCHEME = "harness"
    const val HOST = "intent"
    const val MAX_URI_LENGTH = 512
    const val MAX_SHARE_SUBJECT_LENGTH = 240
    const val MAX_SHARE_TEXT_LENGTH = 1000
    const val GENERIC_NOTIFICATION_TEXT = "Something is waiting in TOOL"

    private const val NOTIFICATION_REQUEST_CODE = 1410

    private val SAFE_ID = Regex("\\A[A-Za-z0-9_-]{1,64}\\z")
    private val ALLOWED_KINDS = setOf("text", "url", "file_ref")
    private val ALLOWED_PRIVACY = setOf("local_only")

    private val ALLOWED_PARAMS_BY_ACTION: Map<String, Set<String>> = mapOf(
        "quick_ask" to setOf("privacy"),
        "approve_pending" to setOf("card_id"),
        "share_to_harness" to setOf("kind", "privacy"),
        "watch_later" to setOf("kind"),
    )

    private val FORBIDDEN_PARAM_NAMES = setOf(
        "token",
        "code",
        "auth",
        "key",
        "secret",
        "bearer",
        "password",
        "session",
        "authorization",
        "access_token",
        "refresh_token",
        "id_token",
        "api_key",
        "apikey",
        "access_key",
        "accesskey",
        "passwd",
        "pwd",
        "private_key",
        "credential",
        "credentials",
        "session_token",
        "session_id",
        "ticket",
        "cookie",
        "jwt",
        "sig",
        "signature",
        "approval_code",
        "payload_hash",
        "nonce",
        "otp",
        "pair",
        "pairing_code",
    )

    fun fromIntent(intent: Intent?): SanitizedOsIntent? {
        if (intent == null) return null
        return when (intent.action) {
            Intent.ACTION_VIEW -> validateViewUri(intent.data)
            Intent.ACTION_SEND -> validateSendIntent(intent)
            else -> null
        }
    }

    fun validateViewUri(uri: Uri?): SanitizedOsIntent.IntentUri? {
        if (uri == null) return null
        val raw = uri.toString()
        if (raw.isEmpty() || raw.length > MAX_URI_LENGTH) return null
        if (raw.any { it.isWhitespace() || isAsciiControl(it) }) return null
        if (raw.contains('#')) return null

        val scheme = uri.scheme ?: return null
        if (scheme != SCHEME) return null

        val host = uri.host ?: return null
        if (host != HOST) return null

        if (uri.userInfo != null) return null
        if (uri.port != -1) return null
        if (uri.fragment != null) return null

        val rawPath = uri.path ?: return null
        if (rawPath.contains("..") || rawPath.contains('\\')) return null
        val segments = rawPath.split('/').filter { it.isNotEmpty() }
        if (segments.size != 1) return null

        val action = segments[0]
        val allowedParams = ALLOWED_PARAMS_BY_ACTION[action] ?: return null

        val parsedParams = linkedMapOf<String, String>()
        val encodedQuery = uri.encodedQuery
        if (encodedQuery != null && encodedQuery.isNotEmpty()) {
            val pairs = encodedQuery.split('&')
            for (pair in pairs) {
                if (pair.isEmpty()) return null
                val eqIndex = pair.indexOf('=')
                if (eqIndex <= 0) return null
                val key = Uri.decode(pair.substring(0, eqIndex))
                val value = Uri.decode(pair.substring(eqIndex + 1))

                if (parsedParams.containsKey(key)) return null
                if (isForbiddenParamName(key)) return null
                if (!allowedParams.contains(key)) return null

                when (key) {
                    "card_id" -> if (!SAFE_ID.matches(value)) return null
                    "kind" -> if (!ALLOWED_KINDS.contains(value)) return null
                    "privacy" -> if (!ALLOWED_PRIVACY.contains(value)) return null
                }

                parsedParams[key] = value
            }
        }

        val builder = Uri.Builder()
            .scheme(SCHEME)
            .authority(HOST)
            .appendPath(action)
        for (key in parsedParams.keys.sorted()) {
            builder.appendQueryParameter(key, parsedParams[key])
        }
        val normalized = builder.build().toString()
        if (raw != normalized) return null

        return SanitizedOsIntent.IntentUri(
            uri = normalized,
            action = action,
            params = parsedParams,
        )
    }

    fun validateSendIntent(intent: Intent): SanitizedOsIntent.Share? {
        val rawType = intent.type?.trim()?.lowercase() ?: return null
        val isPlainText = rawType == "text/plain" || rawType.startsWith("text/plain;")
        if (!isPlainText) return null

        val rawSubject = intent.getCharSequenceExtra(Intent.EXTRA_SUBJECT)?.toString()
        val rawText = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()
        if (rawSubject.isNullOrEmpty() && rawText.isNullOrEmpty()) return null

        val subject = sanitizeShareField(rawSubject, MAX_SHARE_SUBJECT_LENGTH)
        val text = sanitizeShareField(rawText, MAX_SHARE_TEXT_LENGTH)
        if (subject.isEmpty() && text.isEmpty()) return null

        return SanitizedOsIntent.Share(
            kind = "text",
            title = subject,
            text = text,
            sourceTrust = SanitizedOsIntent.SOURCE_TRUST_UNTRUSTED_SHARE,
            autoExecute = false,
            autoSubmit = false,
            autoFetch = false,
        )
    }

    /**
     * Build an explicit, immutable activity [PendingIntent] for opening pending
     * approvals from a notification tap. Never embeds approval codes or card bodies.
     */
    fun buildNotificationLaunchIntent(context: Context, cardId: String?): PendingIntent {
        val builder = Uri.Builder()
            .scheme(SCHEME)
            .authority(HOST)
            .appendPath("approve_pending")
        if (cardId != null && SAFE_ID.matches(cardId)) {
            builder.appendQueryParameter("card_id", cardId)
        }
        val intent = Intent(context, MainActivity::class.java).apply {
            action = Intent.ACTION_VIEW
            data = builder.build()
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or
                Intent.FLAG_ACTIVITY_CLEAR_TOP or
                Intent.FLAG_ACTIVITY_SINGLE_TOP
        }
        return PendingIntent.getActivity(
            context,
            NOTIFICATION_REQUEST_CODE,
            intent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
    }

    private fun isForbiddenParamName(name: String): Boolean {
        val lower = name.lowercase()
        if (FORBIDDEN_PARAM_NAMES.contains(lower)) return true
        return lower.contains("token") ||
            lower.contains("secret") ||
            lower.contains("password") ||
            lower.contains("apikey") ||
            lower.contains("api_key") ||
            lower.contains("access_key") ||
            lower.contains("credential") ||
            lower.contains("cookie") ||
            lower.contains("signature") ||
            lower.contains("pairing") ||
            lower.contains("session") ||
            lower.contains("ticket")
    }

    private fun sanitizeShareField(raw: String?, maxLength: Int): String {
        if (raw.isNullOrEmpty()) return ""
        var end = if (raw.length > maxLength) maxLength else raw.length
        if (end > 0 && end < raw.length && raw[end - 1].isHighSurrogate()) {
            end -= 1
        }
        val bounded = if (end < raw.length) raw.substring(0, end) else raw
        val out = StringBuilder(bounded.length)
        for (ch in bounded) {
            if (!isDisallowedControlChar(ch)) {
                out.append(ch)
            }
        }
        return out.toString()
    }

    private fun isAsciiControl(ch: Char): Boolean {
        val code = ch.code
        return code in 0x00..0x1F || code == 0x7F
    }

    private fun isDisallowedControlChar(ch: Char): Boolean {
        if (ch == '\n' || ch == '\t') return false
        val code = ch.code
        return code in 0x00..0x1F ||
            code in 0x7F..0x9F ||
            code == 0x200E ||
            code == 0x200F ||
            code == 0x2028 ||
            code == 0x2029 ||
            code in 0x202A..0x202E ||
            code in 0x2066..0x2069
    }
}
