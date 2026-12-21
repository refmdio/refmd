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
 * Converts an origin or URL into a WebExtensions match pattern (`scheme://host/*`).
 * Ports are omitted because Chromium and Firefox reject ports in match patterns.
 */
export function originToMatchPattern(raw) {
  let parsed;
  try {
    parsed = raw instanceof URL ? raw : new URL(raw);
  } catch {
    return null;
  }
  return `${parsed.protocol}//${parsed.hostname}/*`;
}
