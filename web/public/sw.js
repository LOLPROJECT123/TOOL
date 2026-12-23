const CACHE_NAME = 'harness-pwa-v2';
const SHELL_ASSETS = ['/', '/index.html', '/manifest.webmanifest'];

self.addEventListener('install', (event) => {
  event.waitUntil(
    caches
      .open(CACHE_NAME)
      .then((cache) => cache.addAll(SHELL_ASSETS.map((u) => new Request(u, { cache: 'reload' }))))
  );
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
  // A page load asks the server again, so an update shows up by itself.
  const options = event.request.mode === 'navigate' ? { cache: 'no-cache' } : undefined;
  event.respondWith(
    fetch(event.request, options)
      .then((resp) => {
        if (resp.ok && event.request.method === 'GET') {
          const clone = resp.clone();
          caches.open(CACHE_NAME).then((c) => c.put(event.request, clone));
        }
        return resp;
      })
      .catch(() => caches.match(event.request))
  );
});
