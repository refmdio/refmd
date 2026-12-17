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
// The client's page, its selector of the current build, unhashed Neovim
// assets, and the page's own files change with each release; network answers
// first, cache when offline.
const current = (url) =>
  url.pathname === "/" ||
  url.pathname.startsWith("/s/") ||
  url.pathname.startsWith("/nvim/") ||
  /^\/rekindle\/entry(-[0-9a-f]+)?\.js$/.test(url.pathname) ||
  /^\/(css\/client|manifest|images\/(icon|apple-touch-icon))[-.]/.test(url.pathname);

// App SPA navigation routes (deep links to workspaces, documents, settings)
// share the same client HTML shell as "/". Exclude all server-rendered,
// API, auth, OAuth, federation, metrics, and public routes.
const appNavigation = (request, url) =>
  request.mode === "navigate" &&
  !/^\/(api|oauth|auth|login|logout|register|account|consent|p|socket|_refmd|_share-target|\.well-known|healthz|readyz|metrics|sitemap\.xml|robots\.txt|favicon\.ico|dev)(\/|$)/.test(
    url.pathname,
  );

self.addEventListener("fetch", (event) => {
  const request = event.request;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;

  // Handle PWA Web Share Target locally inside the Service Worker so shared
  // plaintext title/text/URL never hits the RefMD server over HTTP. Browsers
  // never transmit URL fragments (#...) over the network.
  if (request.method === "POST" && url.pathname === "/_share-target") {
    event.respondWith(
      (async () => {
        try {
          const form = await request.formData();
          const params = new URLSearchParams();
          for (const key of ["share_title", "share_text", "share_url"]) {
            const val = form.get(key);
            if (typeof val === "string" && val.trim().length > 0) {
              params.set(key, val.slice(0, 16384));
            }
          }
          const encoded = params.toString();
          const dest = encoded ? `/#refmd_share=${encoded}` : "/";
          return Response.redirect(dest, 303);
        } catch {
          return Response.redirect("/", 303);
        }
      })(),
    );
    return;
  }

  if (request.method !== "GET") return;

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
  } else if (current(url) || appNavigation(request, url)) {
    // Share links and SPA deep links fall back to "/" when offline.
    // Only the canonical root HTML response may refresh the cached "/" shell
    // so non-SPA 200 responses can never poison offline startup.
    const isShellRoute =
      url.pathname === "/" || url.pathname.startsWith("/s/") || appNavigation(request, url);
    const key = isShellRoute ? "/" : request;
    event.respondWith(
      fetch(request)
        .then((response) => {
          const contentType = (response.headers.get("content-type") || "").toLowerCase();
          const mayCache =
            response.ok &&
            !response.redirected &&
            (!isShellRoute || (url.pathname === "/" && contentType.includes("text/html")));
          if (mayCache) {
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

// Web Push notifications (zero-knowledge wakeups or generic activity alerts).
self.addEventListener("push", (event) => {
  let title = "RefMD";
  let body = "";
  let url = "/";
  if (event.data) {
    try {
      const payload = event.data.json();
      if (typeof payload.title === "string" && payload.title) title = payload.title;
      if (typeof payload.body === "string") body = payload.body;
      if (
        typeof payload.url === "string" &&
        payload.url.startsWith("/") &&
        !payload.url.startsWith("//")
      ) {
        url = payload.url;
      }
    } catch {
      body = event.data.text();
    }
  }
  event.waitUntil(
    self.registration.showNotification(title, {
      body,
      icon: "/images/icon-192.png",
      badge: "/images/icon-192.png",
      data: { url },
    }),
  );
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const targetUrl =
    (event.notification.data && typeof event.notification.data.url === "string"
      ? event.notification.data.url
      : "/") || "/";
  event.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((clients) => {
      for (const client of clients) {
        if (client.url.startsWith(self.location.origin) && "focus" in client) {
          return client.focus();
        }
      }
      if (self.clients.openWindow) return self.clients.openWindow(targetUrl);
    }),
  );
});
