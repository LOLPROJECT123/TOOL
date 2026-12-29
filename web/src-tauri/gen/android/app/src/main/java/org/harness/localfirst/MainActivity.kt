package org.harness.localfirst

import android.content.Intent
import android.os.Bundle
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import org.json.JSONObject
import java.lang.ref.WeakReference

class MainActivity : TauriActivity() {
  private var webViewRef: WeakReference<WebView>? = null
  private var pendingEnvelope: SanitizedOsIntent? = null

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    captureIntent(intent)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    captureIntent(intent)
    dispatchPendingIntentIfReady()
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    webViewRef = WeakReference(webView)
    dispatchPendingIntentIfReady()
  }

  override fun onDestroy() {
    webViewRef = null
    super.onDestroy()
  }

  private fun captureIntent(intent: Intent?) {
    val envelope = IntentSanitizer.fromIntent(intent) ?: return
    pendingEnvelope = envelope
  }

  private fun dispatchPendingIntentIfReady() {
    val webView = webViewRef?.get() ?: return
    val envelope = pendingEnvelope ?: return
    pendingEnvelope = null

    val quotedPayload = JSONObject.quote(envelope.toJsonString())
    val script =
      "(function(p){if(typeof window.__harnessReceiveOsIntent==='function'){window.__harnessReceiveOsIntent(p);}else{window.__harnessPendingOsIntent=p;}})(" +
        quotedPayload +
        ");"
    webView.post {
      webView.evaluateJavascript(script, null)
    }
  }
}
