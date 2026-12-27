export function isLoopbackHostname(hostname) {
  return (
    hostname === "localhost" ||
    hostname === "127.0.0.1" ||
    hostname === "[::1]" ||
    hostname === "::1"
  );
}

function effectivePort(parsed) {
  if (parsed.port) {
    const port = Number(parsed.port);
    return Number.isInteger(port) && port > 0 && port <= 65535 ? port : null;
  }
  if (parsed.protocol === "https:") {
    return 443;
  }
  if (parsed.protocol === "http:") {
    return 80;
  }
  return null;
}

export function normalizeAllowedOrigin(raw) {
  if (typeof raw !== "string" || !raw) {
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

/**
 * Validates a plugin `network.fetch` / `network.stream` target URL against
 * RefMD's capability rules and blocks requests targeting `senderOrigin`
 * (including cross-alias or cross-scheme loopback equivalence on the same port).
 */
export function validatePluginTargetUrl(rawUrl, senderOrigin) {
  if (typeof rawUrl !== "string" || rawUrl.length === 0) {
    throw { code: "invalid", message: "no url" };
  }
  let target;
  try {
    target = new URL(rawUrl);
  } catch {
    throw {
      code: "invalid",
      message: "not an HTTPS or explicit-port loopback HTTP URL without user information",
    };
  }
  if (target.username || target.password) {
    throw {
      code: "invalid",
      message: "not an HTTPS or explicit-port loopback HTTP URL without user information",
    };
  }
  if (target.protocol === "https:") {
    // Valid HTTPS target.
  } else if (target.protocol === "http:") {
    // Loopback HTTP requires one of the three exact loopback hosts AND an
    // explicit port in the URL string (`new URL("http://localhost:80/")` omits
    // `.port` in WHATWG URL, so verify explicit `:port` in the raw authority).
    if (!isLoopbackHostname(target.hostname)) {
      throw {
        code: "invalid",
        message: "plain HTTP is permitted only for explicit-port loopback (127.0.0.1, [::1], localhost)",
      };
    }
    const afterScheme = rawUrl.slice("http://".length);
    const authority = afterScheme.split(/[/?#]/, 1)[0] ?? "";
    const portMatch = authority.startsWith("[")
      ? /^\[\:\:1\]:([1-9][0-9]{0,4})$/i.exec(authority)
      : /^(?:127\.0\.0\.1|localhost):([1-9][0-9]{0,4})$/i.exec(authority);
    const explicitPort = portMatch ? Number(portMatch[1]) : 0;
    if (!explicitPort || explicitPort > 65535) {
      throw {
        code: "invalid",
        message: "loopback HTTP requires an explicit port between 1 and 65535",
      };
    }
  } else {
    throw {
      code: "invalid",
      message: "not an HTTPS or explicit-port loopback HTTP URL without user information",
    };
  }

  if (typeof senderOrigin === "string" && senderOrigin.length > 0) {
    let senderUrl = null;
    try {
      senderUrl = new URL(senderOrigin);
    } catch {
      senderUrl = null;
    }
    if (senderUrl) {
      const targetPort = effectivePort(target);
      const senderPort = effectivePort(senderUrl);
      const exactSame =
        target.protocol === senderUrl.protocol &&
        target.hostname === senderUrl.hostname &&
        targetPort === senderPort;
      const loopbackSamePort =
        isLoopbackHostname(target.hostname) &&
        isLoopbackHostname(senderUrl.hostname) &&
        targetPort !== null &&
        targetPort === senderPort;
      if (exactSame || loopbackSamePort) {
        throw { code: "denied", message: "plugins cannot reach the client's server" };
      }
    }
  }
  return target;
}

/**
 * Converts an origin or URL into a WebExtensions match pattern (`scheme://host/*`).
 * Ports are omitted because Chromium and Firefox reject ports in match patterns,
 * and IPv6 bracketed hosts return `null` because MV3 match patterns forbid `[` / `]`.
 */
export function originToMatchPattern(raw) {
  let parsed;
  try {
    parsed = raw instanceof URL ? raw : new URL(raw);
  } catch {
    return null;
  }
  if (!parsed.hostname || parsed.hostname.startsWith("[") || parsed.hostname.includes(":")) {
    return null;
  }
  return `${parsed.protocol}//${parsed.hostname}/*`;
}
