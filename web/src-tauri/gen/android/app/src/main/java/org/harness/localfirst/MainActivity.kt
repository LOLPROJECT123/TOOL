package org.harness.localfirst

import android.content.Intent
import android.os.Bundle
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import java.lang.ref.WeakReference

class MainActivity : TauriActivity() {
  private var webViewRef: WeakReference<WebView>? = null
  private var pendingEnvelope: SanitizedOsIntent? = null

  private inner class OsIntentBridge {
    @JavascriptInterface
    fun takePendingIntentJson(): String? = synchronized(this@MainActivity) {
      val json = pendingEnvelope?.toJsonString()
      pendingEnvelope = null
      json
    }
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    if (savedInstanceState == null) {
      captureIntent(intent)
    }
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    captureIntent(intent)
    notifyWebView()
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    webViewRef = WeakReference(webView)
    webView.addJavascriptInterface(OsIntentBridge(), BRIDGE_NAME)
  }

  override fun onDestroy() {
    webViewRef = null
    super.onDestroy()
  }

  private fun captureIntent(intent: Intent?) {
    val envelope = IntentSanitizer.fromIntent(intent) ?: return
    synchronized(this) {
      pendingEnvelope = envelope
    }
  }

  private fun notifyWebView() {
    val webView = webViewRef?.get() ?: return
    webView.post {
      webView.evaluateJavascript(NOTIFY_OS_INTENT_JS, null)
    }
  }

  companion object {
    private const val BRIDGE_NAME = "__harnessOsIntentBridge"
    private const val NOTIFY_OS_INTENT_JS =
      "if (typeof window.__harnessNotifyOsIntent === 'function') { window.__harnessNotifyOsIntent(); }"
  }
}
