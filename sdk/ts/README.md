# `@refmdio/sdk`

TypeScript, JavaScript, and AssemblyScript SDK + custom-section packer for [RefMD](https://github.com/refmdio/refmd) Micro-WASI plugins.

## TypeScript / JavaScript

```ts
import { definePlugin, host, log } from "@refmdio/sdk";

definePlugin((method, params) => {
  if (method === "plugin.activate") {
    log("Plugin activated!");
    return null;
  }
  if (method === "command.run") {
    host.notify("Hello", `Ran ${String(params.command ?? "")}`);
    return { ok: true };
  }
  throw new Error(`unknown method: ${method}`);
});
```

Pack your bundled script into `refmd-js-runtime.wasm` (published on RefMD GitHub Releases):

```sh
npx refmd-pack runtime/refmd-js-runtime.wasm \
  --manifest manifest.json \
  --script dist/bundle.js \
  --locales-dir locales \
  -o dist/my-plugin.wasm
```

## AssemblyScript

```ts
import { refmdAlloc, refmdDealloc, readRequest, packResponse, hostCall } from "@refmdio/sdk/assembly";
```

## Host API & Tests

`host.*` provides typed wrappers for all 46 host API methods in [`../host-api.json`](../host-api.json) (documents, links, history, comments, folders, attachments, CRDT plugin data, credentials, settings, workspace, commands, views, timers, presence, notifications, progress, time, `fetch`, and `networkStream`).

```sh
npm test
```
