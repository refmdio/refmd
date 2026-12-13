/**
 * RefMD Micro-WASI TypeScript / JavaScript Plugin SDK (`@refmdio/plugin-sdk`).
 *
 * Works inside RefMD's sandboxed `refmd-js-runtime.wasm` (Boa on Micro-WASI)
 * across Desktop and Web clients.
 */

export interface RefmdHostBridge {
  call(method: string, params?: Record<string, unknown>): unknown;
  log(...args: unknown[]): void;
}

declare global {
  // Provided at runtime by `refmd-js-runtime.wasm`.
  // eslint-disable-next-line no-var
  var RefMD: RefmdHostBridge | undefined;
  // eslint-disable-next-line no-var
  var __refmd_handle:
    | ((method: string, params: Record<string, unknown>) => unknown)
    | undefined;
}

export type PluginHandler = (
  method: string,
  params: Record<string, unknown>,
) => unknown;

export interface DocumentSummary {
  document: string;
  workspace: string;
  title?: string;
  path?: string;
  [key: string]: unknown;
}

export interface DocumentContent {
  document: string;
  workspace?: string;
  title?: string;
  text: string;
  [key: string]: unknown;
}

export type DataPlace =
  | { workspace: string }
  | { document: string }
  | { type_document: string };

export interface FetchRequest {
  url: string;
  method?: string;
  headers?: Record<string, string>;
  body?: string;
}

export interface FetchResponse {
  status: number;
  headers: Record<string, string>;
  body: string;
}

function bridge(): RefmdHostBridge {
  const g = globalThis.RefMD;
  if (!g) {
    throw new Error(
      "RefMD host bridge is unavailable outside refmd-js-runtime.wasm",
    );
  }
  return g;
}

/** Calls any RefMD host function declared in `docs/plugins.md`. */
export function call<T = unknown>(
  method: string,
  params: Record<string, unknown> = {},
): T {
  return bridge().call(method, params) as T;
}

/** Writes a diagnostic message to Micro-WASI stderr (shown in Settings -> Plugins). */
export function log(...args: unknown[]): void {
  if (globalThis.RefMD) {
    globalThis.RefMD.log(...args);
  } else {
    console.error(...args);
  }
}

/** Registers the plugin request handler on `globalThis.__refmd_handle`. */
export function definePlugin(handler: PluginHandler): PluginHandler {
  globalThis.__refmd_handle = handler;
  return handler;
}

/** Typed wrappers for common RefMD host calls. */
export const host = {
  notify(title: string, body = ""): void {
    call("notify", { title, body });
  },
  timeNow(): number {
    return call<number>("time.now");
  },
  timeOffset(): number {
    return call<number>("time.offset");
  },
  documentGet(document: string): DocumentContent {
    return call<DocumentContent>("document.get", { document });
  },
  documentsList(workspace?: string): DocumentSummary[] {
    return call<DocumentSummary[]>(
      "documents.list",
      workspace ? { workspace } : {},
    );
  },
  dataGet<T = unknown>(place: DataPlace): T | null {
    return call<T | null>("data.get", { place });
  },
  dataSet(place: DataPlace, value: unknown): void {
    call("data.set", { place, value });
  },
  fetch(request: FetchRequest): FetchResponse {
    return call<FetchResponse>("network.fetch", { ...request });
  },
};
