// Per-install gateway auth for the local UI.
//
// The gateway requires `Authorization: Bearer <token>` on every /api and
// /v1 route (loopback alone is not authentication — any website could POST
// to 127.0.0.1). The same-origin UI obtains the token once from
// GET /api/auth/bootstrap (loopback + X-Harness-Bootstrap header only) and
// keeps it in sessionStorage. This wrapper patches window.fetch so every
// existing fetch('/api/...') call site sends the token without changes.

const STORAGE_KEY = 'harness-auth-token'
const originalFetch = window.fetch.bind(window)
let tokenPromise: Promise<string | null> | null = null

async function bootstrapToken(): Promise<string | null> {
  const cached = sessionStorage.getItem(STORAGE_KEY)
  if (cached) return cached
  try {
    const res = await originalFetch('/api/auth/bootstrap', {
      headers: { 'X-Harness-Bootstrap': '1' },
    })
    if (!res.ok) return null
    const data = await res.json()
    if (typeof data?.token === 'string' && data.token) {
      sessionStorage.setItem(STORAGE_KEY, data.token)
      return data.token
    }
  } catch {
    // Gateway offline; callers surface their own connection errors.
  }
  return null
}

function getToken(): Promise<string | null> {
  if (!tokenPromise) tokenPromise = bootstrapToken()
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
  if (!isGatewayUrl(url) || url.includes('/api/auth/bootstrap')) {
    return originalFetch(input, init)
  }
  const attempt = async (token: string | null): Promise<Response> => {
    const headers = new Headers(init?.headers ?? (input instanceof Request ? input.headers : undefined))
    if (token && !headers.has('Authorization')) {
      headers.set('Authorization', `Bearer ${token}`)
    }
    return originalFetch(input, { ...init, headers })
  }
  const res = await attempt(await getToken())
  if (res.status === 401) {
    // Token rotated (gateway restarted with a new token): re-bootstrap once.
    sessionStorage.removeItem(STORAGE_KEY)
    tokenPromise = null
    return attempt(await getToken())
  }
  return res
}
