package org.harness.localfirst

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.widget.RemoteViews

/**
 * Home-screen status widget provider for org.harness.localfirst (#141).
 *
 * Security rules:
 * - Renders an honest neutral status label with zero fake counts and zero background
 *   network calls inside [onUpdate].
 * - Every [PendingIntent] uses an explicit [ComponentName] targeting [MainActivity]
 *   with [PendingIntent.FLAG_UPDATE_CURRENT] and [PendingIntent.FLAG_IMMUTABLE].
 * - Intent URIs are strictly static and token-free, routed through [IntentSanitizer].
 */
class HarnessStatusWidgetProvider : AppWidgetProvider() {
    override fun onUpdate(
        context: Context,
        appWidgetManager: AppWidgetManager,
        appWidgetIds: IntArray,
    ) {
        val views = buildRemoteViews(context)
        for (appWidgetId in appWidgetIds) {
            appWidgetManager.updateAppWidget(appWidgetId, views)
        }
    }

    companion object {
        const val NEUTRAL_STATUS_TEXT = "Open TOOL to check waiting items"
        const val QUICK_ASK_URI = "harness://intent/quick_ask?privacy=local_only"
        const val APPROVE_PENDING_URI = "harness://intent/approve_pending"

        private const val QUICK_ASK_REQUEST_CODE = 1412
        private const val APPROVE_PENDING_REQUEST_CODE = 1413

        fun buildRemoteViews(context: Context): RemoteViews {
            val views = RemoteViews(context.packageName, R.layout.widget_harness_status)
            views.setTextViewText(R.id.widget_status_text, NEUTRAL_STATUS_TEXT)

            val quickAskPendingIntent = buildExplicitLaunchPendingIntent(
                context = context,
                requestCode = QUICK_ASK_REQUEST_CODE,
                uriString = QUICK_ASK_URI,
            )
            val approvalsPendingIntent = buildExplicitLaunchPendingIntent(
                context = context,
                requestCode = APPROVE_PENDING_REQUEST_CODE,
                uriString = APPROVE_PENDING_URI,
            )

            views.setOnClickPendingIntent(R.id.widget_btn_quick_ask, quickAskPendingIntent)
            views.setOnClickPendingIntent(R.id.widget_btn_approvals, approvalsPendingIntent)
            views.setOnClickPendingIntent(R.id.widget_status_root, approvalsPendingIntent)
            return views
        }

        fun buildExplicitLaunchPendingIntent(
            context: Context,
            requestCode: Int,
            uriString: String,
        ): PendingIntent {
            val launchIntent = Intent().apply {
                component = ComponentName(context, MainActivity::class.java)
                action = Intent.ACTION_VIEW
                data = Uri.parse(uriString)
                flags = Intent.FLAG_ACTIVITY_NEW_TASK or
                    Intent.FLAG_ACTIVITY_CLEAR_TOP or
                    Intent.FLAG_ACTIVITY_SINGLE_TOP
            }
            return PendingIntent.getActivity(
                context,
                requestCode,
                launchIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        }
    }
}
