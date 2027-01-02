import {
  normalizeAllowedOrigin,
  originToMatchPattern,
  validatePluginTargetUrl,
} from "./origins.js";

const api = globalThis.browser ?? globalThis.chrome;

const DEFAULT_ORIGINS = ["https://app.refmd.io"];
const STORAGE_KEY_ORIGINS = "allowedOrigins";
const DYNAMIC_SCRIPT_ID = "refmd-companion-custom-origins";
const ALLOWED_METHODS = new Set(["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"]);
const FORBIDDEN_REQUEST_HEADERS = new Set([
  "host",
  "content-length",
  "connection",
  "cookie",
  "origin",
  "referer",
]);
const MAX_BODY_BYTES = 64 * 1024 * 1024;
const FETCH_TIMEOUT_MS = 30_000;
const STREAM_IDLE_TIMEOUT_MS = 60_000;
const STREAM_MAX_LIFETIME_MS = 300_000;
const MAX_REDIRECTS = 5;

async function loadCustomOrigins() {
  const stored = await api.storage.local.get(STORAGE_KEY_ORIGINS);
  const raw = Array.isArray(stored[STORAGE_KEY_ORIGINS])
    ? stored[STORAGE_KEY_ORIGINS]
    : [];
  const unique = new Set();
  for (const item of raw) {
    const normalized = normalizeAllowedOrigin(item);
    if (normalized && !DEFAULT_ORIGINS.includes(normalized)) {
      unique.add(normalized);
    }
  }
  return [...unique].sort();
}

async function saveCustomOrigins(origins) {
  await api.storage.local.set({ [STORAGE_KEY_ORIGINS]: origins });
}

async function syncDynamicContentScripts() {
  const customOrigins = await loadCustomOrigins();
  try {
    await api.scripting.unregisterContentScripts({ ids: [DYNAMIC_SCRIPT_ID] });
  } catch {
    // Ignore when no dynamic script is currently registered.
  }
  if (customOrigins.length === 0) {
    return;
  }
  const matches = [
    ...new Set(customOrigins.map(originToMatchPattern).filter(Boolean)),
  ];
  if (matches.length === 0) {
    return;
  }
  await api.scripting.registerContentScripts([
    {
      id: DYNAMIC_SCRIPT_ID,
      matches,
      js: ["content.js"],
      runAt: "document_start",
      persistAcrossSessions: true,
    },
  ]);
}

function decodeBase64(b64) {
  if (typeof b64 !== "string") {
    throw { code: "invalid", message: "body must be a base64 string" };
  }
  // Rough upper bound before decoding to avoid allocating huge buffers.
  const estimatedBytes = Math.ceil((b64.length * 3) / 4);
  if (estimatedBytes > MAX_BODY_BYTES + 4) {
    throw { code: "limit", message: "request body larger than 64 MiB" };
  }
  let binary;
  try {
    binary = atob(b64);
  } catch {
    throw { code: "invalid", message: "body is not valid base64" };
  }
  if (binary.length > MAX_BODY_BYTES) {
    throw { code: "limit", message: "request body larger than 64 MiB" };
  }
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

function encodeBase64(bytes) {
  if (bytes.length === 0) {
    return "";
  }
  const chunkSize = 0x8000;
  let binary = "";
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const slice = bytes.subarray(i, i + chunkSize);
    binary += String.fromCharCode.apply(null, slice);
  }
  return btoa(binary);
}

async function readResponseBytes(response) {
  const declared = response.headers.get("content-length");
  if (declared !== null) {
    const len = Number(declared);
    if (Number.isFinite(len) && len > MAX_BODY_BYTES) {
      try {
        await response.body?.cancel();
      } catch {
        // Ignore cancel errors.
      }
      throw { code: "limit", message: "response body larger than 64 MiB" };
    }
  }

  if (!response.body) {
    const buf = new Uint8Array(await response.arrayBuffer());
    if (buf.length > MAX_BODY_BYTES) {
      throw { code: "limit", message: "response body larger than 64 MiB" };
    }
    return buf;
  }

  const reader = response.body.getReader();
  const chunks = [];
  let total = 0;
  while (true) {
    const { done, value } = await reader.read();
    if (done) {
      break;
    }
    if (!value || value.byteLength === 0) {
      continue;
    }
    total += value.byteLength;
    if (total > MAX_BODY_BYTES) {
      try {
        await reader.cancel();
      } catch {
        // Ignore cancel errors.
      }
      throw { code: "limit", message: "response body larger than 64 MiB" };
    }
    chunks.push(value);
  }

  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

function extractHeaders(headers) {
  const result = {};
  headers.forEach((value, name) => {
    const lower = name.toLowerCase();
    if (Object.prototype.hasOwnProperty.call(result, lower)) {
      result[lower] = `${result[lower]}, ${value}`;
    } else {
      result[lower] = value;
    }
  });
  return result;
}

async function handlePluginFetch(sender, request) {
  if (!sender || sender.id !== api.runtime.id || typeof sender.url !== "string") {
    throw { code: "denied", message: "unauthorized sender" };
  }
  let senderOrigin;
  try {
    senderOrigin = new URL(sender.url).origin;
  } catch {
    throw { code: "denied", message: "invalid sender origin" };
  }

  const customOrigins = await loadCustomOrigins();
  const isAllowed =
    DEFAULT_ORIGINS.includes(senderOrigin) || customOrigins.includes(senderOrigin);
  if (!isAllowed) {
    throw {
      code: "denied",
      message: "this RefMD origin is not enabled in RefMD Companion",
    };
  }

  if (!request || typeof request !== "object") {
    throw { code: "invalid", message: "missing fetch request" };
  }

  const target = validatePluginTargetUrl(request.url, senderOrigin);
  let method =
    typeof request.method === "string" ? request.method.toUpperCase() : "GET";
  if (!ALLOWED_METHODS.has(method)) {
    throw { code: "invalid", message: "unsupported method" };
  }

  const targetPattern = originToMatchPattern(target);
  if (targetPattern === null) {
    // WebExtensions Manifest V3 match patterns do not support IPv6 literals
    // such as `http://[::1]:<port>`; signal `unavailable` so the plugin worker
    // falls back to direct browser CORS XHR.
    throw {
      code: "unavailable",
      message: "WebExtensions match patterns do not support IPv6 literal origins",
    };
  }
  const hasPermission = await api.permissions.contains({
    origins: [targetPattern],
  });
  if (!hasPermission) {
    if (target.protocol === "http:") {
      // Allow worker fallback to direct CORS XHR when local loopback server
      // supports CORS and Companion optional loopback permission wasn't granted yet.
      throw {
        code: "unavailable",
        message:
          "RefMD Companion does not hold local loopback permission yet; click RefMD Companion to grant local loopback access",
      };
    }
    throw {
      code: "denied",
      message:
        "RefMD Companion needs HTTPS permission; click the RefMD Companion icon to grant access",
    };
  }

  const headers = new Headers();
  if (request.headers && typeof request.headers === "object") {
    for (const [name, value] of Object.entries(request.headers)) {
      if (typeof value !== "string") {
        continue;
      }
      const lower = name.toLowerCase();
      if (
        FORBIDDEN_REQUEST_HEADERS.has(lower) ||
        lower.startsWith("proxy-") ||
        lower.startsWith("sec-")
      ) {
        continue;
      }
      try {
        headers.set(name, value);
      } catch {
        // Skip headers rejected by the browser runtime.
      }
    }
  }

  let body;
  if (typeof request.body === "string" && request.body.length > 0) {
    const decoded = decodeBase64(request.body);
    if (method !== "GET" && method !== "HEAD") {
      body = decoded;
    }
  }

  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), FETCH_TIMEOUT_MS);
  try {
    let currentUrl = target;
    let response = null;
    for (let hop = 0; hop <= MAX_REDIRECTS; hop += 1) {
      response = await fetch(currentUrl.href, {
        method,
        headers,
        body,
        credentials: "omit",
        redirect: "manual",
        cache: "no-store",
        signal: controller.signal,
      });

      if (response.type === "opaqueredirect") {
        return {
          status: 302,
          headers: {},
          body: "",
        };
      }

      if (![301, 302, 303, 307, 308].includes(response.status)) {
        break;
      }
      const location = response.headers.get("location");
      if (!location) {
        break;
      }
      let nextUrl;
      try {
        nextUrl = new URL(location, currentUrl.href);
      } catch {
        break;
      }
      // Never follow redirects to a different origin, scheme, or port without
      // returning the redirect to the plugin's capability layer first.
      if (nextUrl.origin !== target.origin) {
        try {
          await response.body?.cancel();
        } catch {
          // Ignore cancel errors.
        }
        return {
          status: response.status,
          headers: extractHeaders(response.headers),
          body: "",
        };
      }
      if (hop === MAX_REDIRECTS) {
        throw { code: "failed", message: "too many redirects" };
      }
      try {
        await response.body?.cancel();
      } catch {
        // Ignore cancel errors.
      }
      if (
        response.status === 303 ||
        ((response.status === 301 || response.status === 302) && method === "POST")
      ) {
        method = "GET";
        body = undefined;
      }
      currentUrl = nextUrl;
    }

    const bytes = await readResponseBytes(response);
    return {
      status: response.status,
      headers: extractHeaders(response.headers),
      body: encodeBase64(bytes),
    };
  } catch (err) {
    if (err && typeof err === "object" && typeof err.code === "string") {
      throw err;
    }
    if (err && err.name === "AbortError") {
      throw { code: "failed", message: "the server did not answer within 30 seconds" };
    }
    throw {
      code: "failed",
      message: err instanceof Error ? err.message : String(err),
    };
  } finally {
    clearTimeout(timer);
  }
}

async function handlePopupControl(message) {
  if (message.kind === "get_status") {
    const customOrigins = await loadCustomOrigins();
    const hasHttpsPermission = await api.permissions.contains({
      origins: ["https://*/*"],
    });
    const hasLoopbackPermission = await api.permissions.contains({
      origins: ["http://localhost/*", "http://127.0.0.1/*"],
    });
    return {
      ok: true,
      defaultOrigins: DEFAULT_ORIGINS,
      customOrigins,
      hasHttpsPermission,
      hasLoopbackPermission,
    };
  }

  if (message.kind === "enable_origin") {
    const normalized = normalizeAllowedOrigin(message.origin);
    if (!normalized) {
      return { ok: false, error: "Only HTTPS or localhost RefMD origins can be enabled." };
    }
    const customOrigins = await loadCustomOrigins();
    if (!DEFAULT_ORIGINS.includes(normalized) && !customOrigins.includes(normalized)) {
      customOrigins.push(normalized);
      customOrigins.sort();
      await saveCustomOrigins(customOrigins);
      await syncDynamicContentScripts();
    }
    if (typeof message.tabId === "number") {
      try {
        await api.scripting.executeScript({
          target: { tabId: message.tabId },
          files: ["content.js"],
        });
      } catch {
        // Tab may not be injectable or already closed; next load uses registered script.
      }
    }
    return { ok: true, customOrigins };
  }

  if (message.kind === "disable_origin") {
    const normalized = normalizeAllowedOrigin(message.origin);
    const customOrigins = (await loadCustomOrigins()).filter(
      (origin) => origin !== normalized
    );
    await saveCustomOrigins(customOrigins);
    await syncDynamicContentScripts();
    if (typeof message.tabId === "number") {
      try {
        await api.scripting.executeScript({
          target: { tabId: message.tabId },
          func: () => {
            document.documentElement?.removeAttribute("data-refmd-extension");
          },
        });
      } catch {
        // Ignore when tab is not scriptable.
      }
    }
    return { ok: true, customOrigins };
  }

  return { ok: false, error: "unknown control message" };
}

api.runtime.onInstalled.addListener(() => {
  syncDynamicContentScripts().catch(() => {});
});

api.runtime.onStartup.addListener(() => {
  syncDynamicContentScripts().catch(() => {});
});

async function handlePluginStream(port, request) {
  let cancelled = false;
  let timedOut = false;
  let lifetimeTimer = null;
  let stepTimer = null;

  try {
    const sender = port.sender;
    if (!sender || sender.id !== api.runtime.id || typeof sender.url !== "string") {
      throw { code: "denied", message: "unauthorized sender" };
    }
    let senderOrigin;
    try {
      senderOrigin = new URL(sender.url).origin;
    } catch {
      throw { code: "denied", message: "invalid sender origin" };
    }
    const customOrigins = await loadCustomOrigins();
    const isAllowed =
      DEFAULT_ORIGINS.includes(senderOrigin) || customOrigins.includes(senderOrigin);
    if (!isAllowed) {
      throw {
        code: "denied",
        message: "this RefMD origin is not enabled in RefMD Companion",
      };
    }
    if (!request || typeof request !== "object") {
      throw { code: "invalid", message: "missing stream request" };
    }

    const target = validatePluginTargetUrl(request.url, senderOrigin);
    let method =
      typeof request.method === "string" ? request.method.toUpperCase() : "GET";
    if (!ALLOWED_METHODS.has(method)) {
      throw { code: "invalid", message: "unsupported method" };
    }

    const targetPattern = originToMatchPattern(target);
    if (targetPattern === null) {
      throw {
        code: "unavailable",
        message: "WebExtensions match patterns do not support IPv6 literal origins",
      };
    }
    const hasPermission = await api.permissions.contains({
      origins: [targetPattern],
    });
    if (!hasPermission) {
      throw {
        code: target.protocol === "http:" ? "unavailable" : "denied",
        message: "RefMD Companion lacks host permission for this target",
      };
    }

    const headers = new Headers();
    if (request.headers && typeof request.headers === "object") {
      for (const [name, value] of Object.entries(request.headers)) {
        if (typeof value !== "string") {
          continue;
        }
        const lower = name.toLowerCase();
        if (
          FORBIDDEN_REQUEST_HEADERS.has(lower) ||
          lower.startsWith("proxy-") ||
          lower.startsWith("sec-")
        ) {
          continue;
        }
        try {
          headers.set(name, value);
        } catch {
          // Skip headers rejected by the browser runtime.
        }
      }
    }

    let body;
    if (typeof request.body === "string" && request.body.length > 0) {
      const decoded = decodeBase64(request.body);
      if (method !== "GET" && method !== "HEAD") {
        body = decoded;
      }
    }

    const controller = new AbortController();
    lifetimeTimer = setTimeout(() => {
      timedOut = true;
      controller.abort();
    }, STREAM_MAX_LIFETIME_MS);
    stepTimer = setTimeout(() => {
      timedOut = true;
      controller.abort();
    }, FETCH_TIMEOUT_MS);

    port.onMessage.addListener((msg) => {
      if (msg && msg.kind === "cancel") {
        cancelled = true;
        controller.abort();
      }
    });
    port.onDisconnect.addListener(() => {
      cancelled = true;
      controller.abort();
    });

    let currentUrl = target;
    let response = null;
    for (let hop = 0; hop <= MAX_REDIRECTS; hop += 1) {
      response = await fetch(currentUrl.href, {
        method,
        headers,
        body,
        credentials: "omit",
        redirect: "manual",
        cache: "no-store",
        signal: controller.signal,
      });
      if (response.type === "opaqueredirect") {
        port.postMessage({ kind: "head", status: 302, headers: {} });
        port.postMessage({ kind: "end", error: null });
        return;
      }
      if (![301, 302, 303, 307, 308].includes(response.status)) {
        break;
      }
      const location = response.headers.get("location");
      if (!location) {
        break;
      }
      let nextUrl;
      try {
        nextUrl = new URL(location, currentUrl.href);
      } catch {
        break;
      }
      if (nextUrl.origin !== target.origin) {
        try {
          await response.body?.cancel();
        } catch {
          // Ignore cancel errors.
        }
        port.postMessage({
          kind: "end",
          error: { code: "denied", message: "cross-origin redirect denied" },
        });
        return;
      }
      if (hop === MAX_REDIRECTS) {
        throw { code: "failed", message: "too many redirects" };
      }
      try {
        await response.body?.cancel();
      } catch {
        // Ignore cancel errors.
      }
      if (
        response.status === 303 ||
        ((response.status === 301 || response.status === 302) && method === "POST")
      ) {
        method = "GET";
        body = undefined;
      }
      currentUrl = nextUrl;
    }

    clearTimeout(stepTimer);
    stepTimer = null;

    const declared = response.headers.get("content-length");
    if (declared !== null) {
      const len = Number(declared);
      if (Number.isFinite(len) && len > MAX_BODY_BYTES) {
        try {
          await response.body?.cancel();
        } catch {
          // Ignore cancel errors.
        }
        throw { code: "limit", message: "response body larger than 64 MiB" };
      }
    }

    port.postMessage({
      kind: "head",
      status: response.status,
      headers: extractHeaders(response.headers),
    });

    if (!response.body) {
      const buf = new Uint8Array(await response.arrayBuffer());
      if (buf.length > MAX_BODY_BYTES) {
        throw { code: "limit", message: "response body larger than 64 MiB" };
      }
      if (buf.length > 0 && !cancelled) {
        port.postMessage({ kind: "chunk", data: encodeBase64(buf) });
      }
      if (!cancelled) {
        port.postMessage({ kind: "end", error: null });
      }
      return;
    }

    const reader = response.body.getReader();
    // Keep the MV3 service worker alive during slow SSE/NDJSON inference pauses.
    const keepalive = setInterval(() => {
      try {
        if (typeof chrome !== "undefined" && chrome.runtime?.getPlatformInfo) {
          chrome.runtime.getPlatformInfo(() => {});
        }
      } catch {
        // Ignore keepalive errors.
      }
    }, 20_000);
    let total = 0;
    try {
    while (!cancelled) {
      stepTimer = setTimeout(() => {
        timedOut = true;
        controller.abort();
      }, STREAM_IDLE_TIMEOUT_MS);
      const { done, value } = await reader.read();
      clearTimeout(stepTimer);
      stepTimer = null;
      if (done) {
        break;
      }
      if (!value || value.byteLength === 0) {
        continue;
      }
      total += value.byteLength;
      if (total > MAX_BODY_BYTES) {
        try {
          await reader.cancel();
        } catch {
          // Ignore cancel errors.
        }
        throw { code: "limit", message: "response body larger than 64 MiB" };
      }
      if (!cancelled) {
        port.postMessage({ kind: "chunk", data: encodeBase64(value) });
      }
    }
    if (!cancelled) {
      port.postMessage({ kind: "end", error: null });
    }
    } finally {
      clearInterval(keepalive);
    }
  } catch (err) {
    if (cancelled) {
      return;
    }
    const code = timedOut
      ? "timeout"
      : err && typeof err.code === "string"
        ? err.code
        : "failed";
    const message = timedOut
      ? "stream timed out"
      : err && typeof err.message === "string"
        ? err.message
        : err instanceof Error
          ? err.message
          : String(err);
    try {
      port.postMessage({ kind: "end", error: { code, message } });
    } catch {
      // Port already closed.
    }
  } finally {
    if (lifetimeTimer !== null) {
      clearTimeout(lifetimeTimer);
    }
    if (stepTimer !== null) {
      clearTimeout(stepTimer);
    }
  }
}

api.runtime.onConnect.addListener((port) => {
  if (!port || port.name !== "refmd-stream") {
    return;
  }
  let started = false;
  port.onMessage.addListener((msg) => {
    if (!started && msg && msg.kind === "open") {
      started = true;
      handlePluginStream(port, msg.request).catch(() => {});
    }
  });
});

api.runtime.onMessage.addListener((message, sender, sendResponse) => {
  if (!message || typeof message !== "object") {
    return false;
  }

  if (message.kind === "fetch") {
    handlePluginFetch(sender, message.request)
      .then((result) => sendResponse({ ok: true, result }))
      .catch((err) => {
        const code = err && typeof err.code === "string" ? err.code : "failed";
        const msg =
          err && typeof err.message === "string"
            ? err.message
            : err instanceof Error
              ? err.message
              : String(err);
        sendResponse({ ok: false, error: { code, message: msg } });
      });
    return true;
  }

  // Popup control actions are accepted only from the extension's own pages.
  if (sender && sender.id === api.runtime.id && !sender.tab) {
    handlePopupControl(message)
      .then((reply) => sendResponse(reply))
      .catch((err) =>
        sendResponse({
          ok: false,
          error: err instanceof Error ? err.message : String(err),
        })
      );
    return true;
  }

  return false;
});
