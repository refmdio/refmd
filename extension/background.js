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

function normalizeAllowedOrigin(raw) {
  if (typeof raw !== "string") {
    return null;
  }
  let parsed;
  try {
    parsed = new URL(raw);
  } catch {
    return null;
  }
  if (parsed.username || parsed.password) {
    return null;
  }
  if (parsed.protocol === "https:") {
    return parsed.origin;
  }
  if (
    parsed.protocol === "http:" &&
    (parsed.hostname === "localhost" || parsed.hostname === "127.0.0.1")
  ) {
    return parsed.origin;
  }
  return null;
}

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
  await api.scripting.registerContentScripts([
    {
      id: DYNAMIC_SCRIPT_ID,
      matches: customOrigins.map((origin) => `${origin}/*`),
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

function validateTargetUrl(rawUrl, senderOrigin) {
  if (typeof rawUrl !== "string" || rawUrl.length === 0) {
    throw { code: "invalid", message: "no url" };
  }
  let target;
  try {
    target = new URL(rawUrl);
  } catch {
    throw { code: "invalid", message: "not an HTTPS URL without user information" };
  }
  if (target.protocol !== "https:" || target.username || target.password) {
    throw { code: "invalid", message: "not an HTTPS URL without user information" };
  }
  if (target.origin === senderOrigin) {
    throw { code: "denied", message: "plugins cannot reach the client's server" };
  }
  return target;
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

  const target = validateTargetUrl(request.url, senderOrigin);
  const method =
    typeof request.method === "string" ? request.method.toUpperCase() : "GET";
  if (!ALLOWED_METHODS.has(method)) {
    throw { code: "invalid", message: "unsupported method" };
  }

  const hasPermission = await api.permissions.contains({
    origins: [`${target.origin}/*`],
  });
  if (!hasPermission) {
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
    const response = await fetch(target.href, {
      method,
      headers,
      body,
      credentials: "omit",
      redirect: "follow",
      cache: "no-store",
      signal: controller.signal,
    });

    // If the server redirected to a different origin, withhold the body and
    // return a 302 with Location so the RefMD plugin capability layer checks
    // the new origin's grant before following it.
    if (response.url) {
      let finalOrigin = null;
      try {
        finalOrigin = new URL(response.url).origin;
      } catch {
        finalOrigin = null;
      }
      if (finalOrigin && finalOrigin !== target.origin) {
        try {
          await response.body?.cancel();
        } catch {
          // Ignore cancel errors.
        }
        return {
          status: 302,
          headers: { location: response.url },
          body: "",
        };
      }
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
    return {
      ok: true,
      defaultOrigins: DEFAULT_ORIGINS,
      customOrigins,
      hasHttpsPermission,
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
