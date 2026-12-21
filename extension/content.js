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
