// Owner sign-in for the local UI.
//
// The gateway requires `Authorization: Bearer <token>` on every /api and
// /v1 route (loopback alone is not authentication — any website could POST
// to 127.0.0.1). The gateway no longer hands its root token to whoever asks.
// Instead this browser pairs once: on first start (no browser signed in yet)
// the gateway prints a one-time link (`http://127.0.0.1:7700/#pair=...`);
// any other time, run `harnessd pair` for a new one,
// and opening it trades the code for an owner session that can be removed
// later. The code sits in the URL fragment, so it is never sent to a server
// in a request line or Referer; it is cleared from the address bar at once.
//
// This wrapper patches window.fetch so every existing fetch('/api/...')
// call site sends the session token without changes.

import { paired, signedOut } from './mobile/shell/reach'

const STORAGE_KEY = 'harness-owner-session'
const LEGACY_KEY = 'harness-auth-token'
const BANNER_ID = 'harness-pair-banner'
const originalFetch = window.fetch.bind(window)

sessionStorage.removeItem(LEGACY_KEY)

function readPairCode(): string | null {
  const m = /(?:^#|&)pair=([A-Za-z0-9]+)/.exec(window.location.hash)
  if (!m) return null
  // Forget the code right away so it is not kept in history or bookmarks.
  history.replaceState(null, '', window.location.pathname + window.location.search)
  return m[1]
}

function showBanner(message: string) {
  let el = document.getElementById(BANNER_ID)
  if (!el) {
    el = document.createElement('div')
    el.id = BANNER_ID
    el.setAttribute('role', 'alert')
    el.style.cssText =
      'position:fixed;left:0;right:0;top:0;z-index:9999;padding:10px 16px;background:#fff4ce;color:#3b2f00;font:14px/1.4 system-ui,sans-serif;border-bottom:1px solid #e0c96b'
    document.body.prepend(el)
  }
  el.textContent = message
}

function hideBanner() {
  document.getElementById(BANNER_ID)?.remove()
}

const NOT_SIGNED_IN =
  'This window is not signed in to Harness. In a terminal, run "harnessd pair" and open the link it prints. The link works once, for 10 minutes. What was already open stays visible until you reload.'

// This page has worked with a token, so it may show that session's things.
let usedToken = false

async function pair(code: string): Promise<string | null> {
  try {
    const res = await originalFetch('/api/auth/pair', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ code }),
    })
    if (!res.ok) {
      showBanner(
        res.status === 429
          ? 'Too many sign-in attempts with links that do not work. Run "harnessd pair" in a terminal; a new link works right away.'
          : res.status === 403
            ? 'Sign-in links work only in a browser on the computer running Harness. Run "harnessd pair" there.'
            : 'That sign-in link did not work: it was already used, has expired, or was cut short. Run "harnessd pair" in a terminal for a new one.',
      )
      return null
    }
    const data = await res.json()
    if (typeof data?.token === 'string' && data.token) {
      // Whatever the page still holds may be another owner's.
      paired()
      localStorage.setItem(STORAGE_KEY, data.token)
      hideBanner()
      // Open forms and chats would keep their words, so start the page afresh.
      // The token is stored and the code is gone from the address: no loop.
      if (usedToken) {
        window.location.reload()
        // What the old page still asks for waits here until the page is gone,
        // and is not sent with the new token.
        return await new Promise<never>(() => {})
      }
      usedToken = true
      return data.token
    }
  } catch {
    // Gateway offline; callers surface their own connection errors.
  }
  return null
}

let tokenPromise: Promise<string | null> | null = null

function getToken(): Promise<string | null> {
  if (!tokenPromise) {
    const code = readPairCode()
    const stored = code ? null : localStorage.getItem(STORAGE_KEY)
    if (stored) usedToken = true
    tokenPromise = code ? pair(code) : Promise.resolve(stored)
  }
  return tokenPromise
}

function isGatewayUrl(url: string): boolean {
  try {
    const u = new URL(url, window.location.origin)
    return u.origin === window.location.origin && (u.pathname.startsWith('/api/') || u.pathname.startsWith('/v1/'))
  } catch {
    return false
  }
}

window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url
  if (!isGatewayUrl(url) || url.includes('/api/auth/pair')) {
    return originalFetch(input, init)
  }
  const token = await getToken()
  const headers = new Headers(init?.headers ?? (input instanceof Request ? input.headers : undefined))
  if (token && !headers.has('Authorization')) {
    headers.set('Authorization', `Bearer ${token}`)
  }
  const res = await originalFetch(input, { ...init, headers })
  if (res.status === 401) {
    // Never paired, or the session was removed or expired. Empty the page once
    // per session: later 401s must not remove what was said about the first.
    if (token && localStorage.getItem(STORAGE_KEY) === token) {
      localStorage.removeItem(STORAGE_KEY)
      signedOut()
    }
    tokenPromise = null
    showBanner(NOT_SIGNED_IN)
  }
  return res
}

// A new sign-in link opened in an already-open tab only changes the hash.
window.addEventListener('hashchange', () => {
  const code = readPairCode()
  if (code) tokenPromise = pair(code)
})

// Start pairing (or show the notice) as soon as the page loads.
void getToken().then((t) => {
  if (!t && !document.getElementById(BANNER_ID)) showBanner(NOT_SIGNED_IN)
})
