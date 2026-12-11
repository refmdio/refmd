// The web client's service worker: it keeps the client's own files, so that
// the client starts without a network connection (requirements, section 2.4).
// It never stores or answers API requests, WebSocket traffic, or the
// server's sign-in pages; documents live in the client's encrypted storage,
// not here.
const CACHE = "refmd-client-v2";
const SHELL = ["/", "/css/client.css", "/rekindle/entry.js", "/manifest.webmanifest"];

self.addEventListener("install", (event) => {
  event.waitUntil(caches.open(CACHE).then((cache) => cache.addAll(SHELL)));
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  // Only this worker's own older caches are removed; other caches of the
  // origin, such as installed themes, belong to the client.
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys.filter((key) => key.startsWith("refmd-client-") && key !== CACHE).map((key) => caches.delete(key)),
        ),
      )
      .then(() => self.clients.claim()),
  );
});

// Files of one client build never change: their directory names the build.
// Font subsets for large scripts and the official plugins' modules, loaded
// on demand, are named by their hashes.
const immutable = (url) =>
  url.pathname.startsWith("/rekindle/web/") ||
  /^\/fonts\/web\/[0-9a-f]{32}\.otf$/.test(url.pathname) ||
  /^\/plugins\/web\/[0-9a-f]{32}\.wasm$/.test(url.pathname);
// The client's page, its selector of the current build, and the page's own
// files, under their plain or digested names, change with each release; the
// network answers first, the cache when offline.
const current = (url) =>
  url.pathname === "/" ||
  url.pathname.startsWith("/s/") ||
  /^\/rekindle\/entry(-[0-9a-f]+)?\.js$/.test(url.pathname) ||
  /^\/(css\/client|js\/client|manifest|images\/(icon|apple-touch-icon))[-.]/.test(url.pathname);

self.addEventListener("fetch", (event) => {
  const request = event.request;
  const url = new URL(request.url);
  if (request.method !== "GET" || url.origin !== self.location.origin) return;

  if (immutable(url)) {
    event.respondWith(
      caches.match(request).then(
        (cached) =>
          cached ||
          fetch(request).then((response) => {
            if (response.ok) {
              const copy = response.clone();
              caches.open(CACHE).then((cache) => cache.put(request, copy));
            }
            return response;
          }),
      ),
    );
  } else if (current(url)) {
    // Every page of the client is the same page; share links read their
    // secret from the fragment, which is not part of the request.
    const key = url.pathname.startsWith("/s/") ? "/" : request;
    event.respondWith(
      fetch(request)
        .then((response) => {
          // A page that redirected, such as "/" to the sign-in page for a
          // visitor without a session, is not the client's page.
          if (response.ok && !response.redirected) {
            const copy = response.clone();
            caches.open(CACHE).then((cache) => cache.put(key, copy));
            if (url.pathname.startsWith("/rekindle/entry")) prune(response.clone());
          }
          return response;
        })
        .catch(() => caches.match(key).then((cached) => cached || Response.error())),
    );
  }
});

// The selector names the current build; files of other builds are removed.
async function prune(selector) {
  const match = /Rekindle generation: ([A-Za-z0-9_-]+)/.exec(await selector.text());
  if (!match) return;
  const keep = `/rekindle/web/${match[1]}/`;
  const cache = await caches.open(CACHE);
  for (const request of await cache.keys()) {
    const path = new URL(request.url).pathname;
    if (path.startsWith("/rekindle/web/") && !path.startsWith(keep)) await cache.delete(request);
  }
}
