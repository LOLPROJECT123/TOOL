const CACHE_NAME = 'harness-pwa-v3';
const SHELL_ASSETS = ['/', '/index.html', '/manifest.webmanifest', '/look.js', '/register-worker.js'];

const fresh = (urls) => urls.map((u) => new Request(u, { cache: 'reload' }));

// The page is stored together with the script and style files it names, so it
// can open without the server right after an update. If one of them cannot be
// fetched, the install fails, the previous worker and its cache stay, and a
// later page load tries again.
async function storeShell() {
  const cache = await caches.open(CACHE_NAME);
  await cache.addAll(fresh(SHELL_ASSETS));
  const page = await (await cache.match('/')).text();
  const files = [...page.matchAll(/(?:src|href)="(\/assets\/[^"]+)"/g)].map((m) => m[1]);
  await cache.addAll(fresh([...new Set(files)]));
}

self.addEventListener('install', (event) => {
  event.waitUntil(storeShell());
  self.skipWaiting();
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches.keys().then((keys) =>
      Promise.all(keys.filter((k) => k !== CACHE_NAME).map((k) => caches.delete(k)))
    )
  );
  self.clients.claim();
});

// Network first; the cache answers only when the network does not. It holds the
// page's own files. Nothing under /api or /v1 is handled here, so no API answer
// or chat text is stored.
self.addEventListener('fetch', (event) => {
  const url = new URL(event.request.url);
  if (/^\/(api|v1)(\/|$)/.test(url.pathname)) {
    return;
  }
  // A page load asks the server again, so an update shows up by itself, and so
  // do the files whose names an update does not change.
  const again = event.request.mode === 'navigate' || SHELL_ASSETS.includes(url.pathname);
  const options = again ? { cache: 'no-cache' } : undefined;
  event.respondWith(
    fetch(event.request, options)
      .then((resp) => {
        if (resp.ok && event.request.method === 'GET') {
          const clone = resp.clone();
          // Stored without the part after #, which the server never sees.
          const key = new URL(url);
          key.hash = '';
          caches.open(CACHE_NAME).then((c) => c.put(key.href, clone));
        }
        return resp;
      })
      .catch(() => caches.match(event.request, { ignoreVary: true }))
  );
});
