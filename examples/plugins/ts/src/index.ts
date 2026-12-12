// RefMD TypeScript plugin entry point (runs inside RefMD's Boa Micro-WASI JS runtime).
// Both `RefMD.*` and standard `console.log/warn/error` are provided by `refmd-js-runtime.wasm`.
declare const RefMD: {
  call(method: string, params?: Record<string, unknown>): unknown;
  log(...args: unknown[]): void;
};

export function handle(method: string, params: Record<string, unknown>): unknown {
  switch (method) {
    case "plugin.activate":
      console.log("TypeScript plugin activated!");
      return null;
    case "command.run":
      RefMD.call("notifications.show", {
        text: `Hello from TypeScript plugin (${String(params.command ?? "")})!`,
      });
      return { ok: true };
    default:
      throw new Error(`unknown method: ${method}`);
  }
}

(globalThis as Record<string, unknown>).__refmd_handle = handle;
