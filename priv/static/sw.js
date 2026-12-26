// The web client's service worker: it keeps the client's own files, so that
// the client starts without a network connection (requirements, section 2.4).
// It never stores or answers server JSON endpoints, WebSocket traffic, or the
// server's sign-in pages; documents live in the client's encrypted storage,
// not here.
const CACHE = "refmd-client-v3";
const DEFAULT_STYLESHEET = "/css/client.css";
const DEFAULT_ENTRY = "/rekindle/entry.js";
const MAX_KEPT_GENERATIONS = 2;
const recentGenerations = [];

function recordGeneration(generation) {
  if (!generation) return;
  const existing = recentGenerations.indexOf(generation);
  if (existing !== -1) recentGenerations.splice(existing, 1);
  recentGenerations.unshift(generation);
  if (recentGenerations.length > MAX_KEPT_GENERATIONS) {
    recentGenerations.length = MAX_KEPT_GENERATIONS;
  }
}

function sameOriginAssetPath(raw) {
  if (!raw) return null;
  try {
    const resolved = new URL(raw.replace(/&amp;/g, "&"), self.location.origin);
    if (resolved.origin !== self.location.origin) return null;
    if (resolved.pathname.startsWith("/@rekindle/")) return null;
    return `${resolved.pathname}${resolved.search}`;
  } catch {
    return null;
  }
}

function extractEntryAsset(html) {
  const scriptPattern = /<script\b[^>]*>/gi;
  let tag;
  while ((tag = scriptPattern.exec(html)) !== null) {
    if (!/\btype\s*=\s*["']module["']/i.test(tag[0])) continue;
    const src = /\bsrc\s*=\s*["']([^"']+)["']/i.exec(tag[0]);
    const path = src && sameOriginAssetPath(src[1]);
    if (path) return path;
  }
  return null;
}

function extractShellAssets(html) {
  const stylesheets = [];
  const linkPattern = /<link\b[^>]*>/gi;
  let tag;
  while ((tag = linkPattern.exec(html)) !== null) {
    if (!/\brel\s*=\s*["']stylesheet["']/i.test(tag[0])) continue;
    const href = /\bhref\s*=\s*["']([^"']+)["']/i.exec(tag[0]);
    const path = href && sameOriginAssetPath(href[1]);
    if (path) stylesheets.push(path);
  }
  if (stylesheets.length === 0) stylesheets.push(DEFAULT_STYLESHEET);

  const entry = extractEntryAsset(html) || DEFAULT_ENTRY;
  return [...stylesheets, entry];
}

function extractHtmlGenerations(html) {
  const generations = new Set();
  const pattern = /\/rekindle\/web\/([A-Za-z0-9_-]+)\//g;
  let match;
  while ((match = pattern.exec(html)) !== null) {
    generations.add(match[1]);
  }
  return generations;
}

function parseEntryGeneration(source) {
  const match = /Rekindle generation: ([A-Za-z0-9_-]+)/.exec(source);
  return match ? match[1] : null;
}

async function installShell() {
  const cache = await caches.open(CACHE);
  const rootResponse = await fetch("/", {
    cache: "no-cache",
    credentials: "same-origin",
    redirect: "follow",
  });
  const contentType = (rootResponse.headers.get("content-type") || "").toLowerCase();
  if (!rootResponse.ok || rootResponse.redirected || !contentType.includes("text/html")) {
    throw new Error("failed to fetch root shell");
  }
  const html = await rootResponse.clone().text();
  for (const generation of extractHtmlGenerations(html)) {
    recordGeneration(generation);
  }
  const shellUrls = Array.from(new Set(["/manifest.webmanifest", ...extractShellAssets(html)]));
  await Promise.all(
    shellUrls.map(async (assetUrl) => {
      const response = await fetch(assetUrl, {
        cache: "no-cache",
        credentials: "same-origin",
      });
      if (!response.ok) {
        throw new Error(`failed to fetch shell asset: ${assetUrl}`);
      }
      if (assetUrl.startsWith("/rekindle/entry")) {
        const gen = parseEntryGeneration(await response.clone().text());
        recordGeneration(gen);
      }
      await cache.put(assetUrl, response);
    }),
  );
  await cache.put("/", rootResponse);
}

self.addEventListener("install", (event) => {
  event.waitUntil(installShell().then(() => self.skipWaiting()));
});

self.addEventListener("activate", (event) => {
  // Only this worker's own older caches are removed; other caches of the
  // origin, such as installed themes, belong to the client.
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys
            .filter((key) => key.startsWith("refmd-client-") && key !== CACHE)
            .map((key) => caches.delete(key)),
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
// first (bypassing the browser HTTP disk cache), cache when offline.
const current = (url) =>
  url.pathname === "/" ||
  url.pathname.startsWith("/s/") ||
  url.pathname.startsWith("/nvim/") ||
  /^\/rekindle\/entry(-[0-9a-f]+)?\.js$/.test(url.pathname) ||
  /^\/(css\/client|manifest|images\/(icon|apple-touch-icon))[-.]/.test(url.pathname);

// App SPA navigation routes (deep links to workspaces, documents, settings)
// share the same client HTML shell as "/". Exclude all server-rendered,
// JSON, auth, OAuth, federation, metrics, and public routes.
const appNavigation = (request, url) =>
  request.mode === "navigate" &&
  !/^\/(api|oauth|auth|login|logout|register|account|consent|p|socket|guest_socket|_refmd|_share-target|\.well-known|healthz|readyz|metrics|sitemap\.xml|robots\.txt|favicon\.ico|dev)(\/|$)/.test(
    url.pathname,
  );

function fetchFresh(request) {
  // Fetch Standard forbids `new Request(navRequest, { cache: "no-cache" })`
  // when `navRequest.mode === "navigate"`.
  if (request.mode === "navigate") {
    return fetch(request.url, {
      cache: "no-cache",
      credentials: "same-origin",
      redirect: "follow",
    });
  }
  return fetch(new Request(request, { cache: "no-cache" }));
}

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
      fetchFresh(request)
        .then((response) => {
          const contentType = (response.headers.get("content-type") || "").toLowerCase();
          const isCanonicalRootHtml =
            url.pathname === "/" && contentType.includes("text/html");
          const mayCache =
            response.ok && !response.redirected && (!isShellRoute || isCanonicalRootHtml);
          if (mayCache) {
            const copy = response.clone();
            if (isCanonicalRootHtml) {
              const htmlCopy = response.clone();
              caches.open(CACHE).then(async (cache) => {
                await cache.put(key, copy);
                const html = await htmlCopy.text();
                for (const generation of extractHtmlGenerations(html)) {
                  recordGeneration(generation);
                }
              });
            } else {
              const entryClone = url.pathname.startsWith("/rekindle/entry")
                ? response.clone()
                : null;
              caches.open(CACHE).then(async (cache) => {
                await cache.put(key, copy);
                if (entryClone) {
                  await prune(cache, entryClone, `${url.pathname}${url.search}`);
                }
              });
            }
          }
          if (request.mode === "navigate" && response.redirected) {
            return Response.redirect(response.url, 302);
          }
          return response;
        })
        .catch(() => caches.match(key).then((cached) => cached || Response.error())),
    );
  }
});

// Prunes superseded `/rekindle/web/<generation>/` assets while preserving the
// active generation, any generation referenced by the cached "/" HTML shell,
// and up to `MAX_KEPT_GENERATIONS` recent builds so an older entry script can
// never evict a newer deployment's bundles.
async function prune(cache, selector, fetchedEntryPath) {
  const generation = parseEntryGeneration(await selector.text());
  if (!generation) return;

  const keep = new Set([generation]);
  const rootShell = await cache.match("/");
  if (rootShell) {
    const html = await rootShell.text();
    for (const htmlGen of extractHtmlGenerations(html)) {
      keep.add(htmlGen);
    }
    const shellEntryPath = extractEntryAsset(html);
    if (shellEntryPath) {
      const cachedShellEntry = await cache.match(shellEntryPath);
      if (cachedShellEntry) {
        const shellGen = parseEntryGeneration(await cachedShellEntry.text());
        if (shellGen) keep.add(shellGen);
      }
      // If cached "/" references a different entry script than the one just
      // fetched, do not allow the older entry script to prune anything.
      if (shellEntryPath !== fetchedEntryPath) {
        return;
      }
    }
  }

  recordGeneration(generation);
  for (const recent of recentGenerations) {
    keep.add(recent);
  }

  for (const request of await cache.keys()) {
    const path = new URL(request.url).pathname;
    if (!path.startsWith("/rekindle/web/")) continue;
    const rest = path.slice("/rekindle/web/".length);
    const slash = rest.indexOf("/");
    const cachedGen = slash === -1 ? rest : rest.slice(0, slash);
    if (!keep.has(cachedGen)) {
      await cache.delete(request);
    }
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
