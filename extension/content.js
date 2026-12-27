(() => {
  if (globalThis.__refmdCompanionInjected) {
    globalThis.__refmdCompanionMarkReady?.();
    return;
  }
  globalThis.__refmdCompanionInjected = true;

  const api = globalThis.browser ?? globalThis.chrome;
  const CHANNEL = "refmd-extension";
  const VERSION = 1;
  const ATTR = "data-refmd-extension";

  function markReady() {
    if (document.documentElement) {
      document.documentElement.setAttribute(ATTR, String(VERSION));
    }
  }

  markReady();
  if (!document.documentElement) {
    document.addEventListener("DOMContentLoaded", markReady, { once: true });
  }

  function postToPage(payload) {
    window.postMessage(
      { channel: CHANNEL, version: VERSION, ...payload },
      window.location.origin
    );
  }

  globalThis.__refmdCompanionMarkReady = () => {
    markReady();
    postToPage({ kind: "ready" });
  };
  postToPage({ kind: "ready" });

  const activeStreams = new Map();

  window.addEventListener("message", (event) => {
    if (event.source !== window || event.origin !== window.location.origin) {
      return;
    }
    const data = event.data;
    if (
      !data ||
      typeof data !== "object" ||
      data.channel !== CHANNEL ||
      data.version !== VERSION
    ) {
      return;
    }

    if (data.kind === "ping") {
      markReady();
      postToPage({ kind: "pong", id: data.id });
      return;
    }

    if (data.kind === "stream_cancel") {
      const port = activeStreams.get(data.id);
      if (port) {
        activeStreams.delete(data.id);
        try {
          port.postMessage({ kind: "cancel" });
          port.disconnect();
        } catch {
          // Ignore disconnect errors.
        }
      }
      return;
    }

    if (data.kind === "stream_open") {
      const id = data.id;
      let port;
      try {
        port = api.runtime.connect({ name: "refmd-stream" });
      } catch (err) {
        postToPage({
          kind: "stream_end",
          id,
          error: {
            code: "unavailable",
            message: err instanceof Error ? err.message : String(err),
          },
        });
        return;
      }
      activeStreams.set(id, port);
      let ended = false;
      port.onMessage.addListener((msg) => {
        if (!msg || typeof msg !== "object") {
          return;
        }
        if (msg.kind === "head") {
          postToPage({
            kind: "stream_head",
            id,
            status: msg.status,
            headers: msg.headers,
          });
        } else if (msg.kind === "chunk") {
          postToPage({
            kind: "stream_chunk",
            id,
            data: msg.data,
          });
        } else if (msg.kind === "end") {
          ended = true;
          activeStreams.delete(id);
          postToPage({
            kind: "stream_end",
            id,
            error: msg.error ?? null,
          });
          try {
            port.disconnect();
          } catch {
            // Ignore disconnect errors.
          }
        }
      });
      port.onDisconnect.addListener(() => {
        activeStreams.delete(id);
        if (!ended) {
          ended = true;
          postToPage({
            kind: "stream_end",
            id,
            error: { code: "unavailable", message: "RefMD Companion stream disconnected" },
          });
        }
      });
      port.postMessage({ kind: "open", request: data.request });
      return;
    }

    if (data.kind !== "fetch") {
      return;
    }

    const id = data.id;
    api.runtime
      .sendMessage({ kind: "fetch", request: data.request })
      .then((reply) => {
        if (!reply || typeof reply !== "object") {
          postToPage({
            kind: "fetch_result",
            id,
            ok: false,
            error: {
              code: "unavailable",
              message: "RefMD Companion did not respond",
            },
          });
          return;
        }
        postToPage({
          kind: "fetch_result",
          id,
          ok: Boolean(reply.ok),
          result: reply.result,
          error: reply.error,
        });
      })
      .catch((err) => {
        postToPage({
          kind: "fetch_result",
          id,
          ok: false,
          error: {
            code: "unavailable",
            message: err instanceof Error ? err.message : String(err),
          },
        });
      });
  });
})();
