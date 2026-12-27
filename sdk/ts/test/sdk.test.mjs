import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { definePlugin, host } from "../dist/index.js";
import { packPlugin } from "../dist/pack.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const hostApiSpec = JSON.parse(
  fs.readFileSync(path.join(__dirname, "../../host-api.json"), "utf8"),
);

test("definePlugin registers handler and host wrappers cover every host API method", () => {
  const calls = [];
  globalThis.RefMD = {
    call(method, params) {
      calls.push({ method, params });
      if (method === "attachment.delete") return { deleted: true };
      return null;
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
  assert.deepEqual(globalThis.__refmd_handle("command.run", { command: "demo" }), { ok: true });

  host.timeNow();
  host.timeOffset();
  host.documentsList("ws1");
  host.documentsQuery({ workspace: "ws1" });
  host.documentGet("doc1");
  host.documentCreate({ workspace: "ws1", title: "Note" });
  host.documentEdit({ document: "doc1", text: "updated" });
  host.documentRename("doc1", "Renamed");
  host.documentMove("doc1", "f1");
  host.documentDelete("doc1");
  host.search({ query: "hello" });
  host.linksOutgoing("doc1");
  host.linksBacklinks("doc1");
  host.historyList("doc1", 10);
  host.historyGet("doc1", "0000000000000001:0");
  host.commentsList("doc1");
  host.commentsCreate({ document: "doc1", text: "Looks good", range: { start: 0, end: 5 } });
  host.commentsResolve("doc1", "thr1", true);
  host.foldersList("ws1");
  host.folderCreate("ws1", "Folder");
  host.folderRename("f1", "Renamed");
  host.folderMove("f1", null);
  host.folderDelete("f1");
  host.attachmentsList("doc1");
  host.attachmentGet("att1");
  host.attachmentCreate({ document: "doc1", name: "a.png", type: "image/png", content: "AA==" });
  assert.equal(host.attachmentDelete("att1"), true);
  host.dataGet({ workspace: "ws1" });
  host.dataSet({ workspace: "ws1" }, { count: 1 });
  host.dataPatch({ workspace: "ws1" }, [{ op: "set", path: ["count"], value: 2 }]);
  host.credentialGet("token");
  host.credentialSet("token", "secret");
  host.fetch({ url: "https://example.com" });
  host.networkStream({ url: "http://localhost:11434/api/chat", format: "lines" });
  host.networkCancel("stream-1");
  host.settingsGet();
  host.settingsSet({ enabled: true });
  host.workspaceOpen({ document: "doc1" });
  host.workspaceTabs();
  host.commandsList();
  host.commandsRun("new_tab");
  host.viewUpdate("inst1", []);
  host.viewTimer("inst1", "tick", 100, true);
  host.viewPresence("inst1", { cursor: [12, 34] });
  host.progressSet("Syncing", 1, 5);
  host.progressClear();

  const calledMethods = new Set(calls.map((c) => c.method));
  for (const { name } of hostApiSpec.methods) {
    assert.ok(calledMethods.has(name), `expected host wrapper for ${name}`);
  }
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
