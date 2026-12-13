import test from "node:test";
import assert from "node:assert/strict";
import { definePlugin, host } from "../dist/index.js";
import { packPlugin } from "../dist/pack.js";

test("definePlugin registers handler and host.notify bridges to RefMD.call", () => {
  const calls = [];
  globalThis.RefMD = {
    call(method, params) {
      calls.push({ method, params });
      return { ok: true };
    },
    log() {},
  };
  definePlugin((method, params) => {
    if (method === "command.run") {
      host.notify("Hello", String(params.command ?? ""));
      return { ok: true };
    }
    return null;
  });
  const out = globalThis.__refmd_handle("command.run", { command: "demo" });
  assert.deepEqual(out, { ok: true });
  assert.equal(calls.length, 1);
  assert.equal(calls[0].method, "notify");
  assert.deepEqual(calls[0].params, { title: "Hello", body: "demo" });
});

test("packPlugin appends refmd-plugin and refmd-script custom sections", () => {
  const bare = Uint8Array.from([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
  const packed = packPlugin({
    wasm: bare,
    manifestJson: JSON.stringify({
      id: "com.example.ts",
      name: "TS",
      version: "0.1.0",
      publisher: "Example",
      format: 1,
    }),
    script: "globalThis.__refmd_handle = () => null;",
    locales: { en: { title: "TS" } },
  });
  const text = Buffer.from(packed).toString("latin1");
  assert.ok(text.includes("refmd-plugin"));
  assert.ok(text.includes("refmd-script"));
  assert.ok(text.includes("refmd-locales"));

  // Re-packing replaces existing refmd-* sections idempotently.
  const repacked = packPlugin({
    wasm: packed,
    manifestJson: JSON.stringify({
      id: "com.example.ts",
      name: "TS",
      version: "0.2.0",
      publisher: "Example",
      format: 1,
    }),
    script: "globalThis.__refmd_handle = () => null;",
  });
  const repackedText = Buffer.from(repacked).toString("latin1");
  assert.equal(repackedText.split("refmd-plugin").length - 1, 1);
  assert.ok(repackedText.includes("0.2.0"));
  assert.ok(!repackedText.includes("0.1.0"));
  assert.ok(!repackedText.includes("refmd-locales"));
});
