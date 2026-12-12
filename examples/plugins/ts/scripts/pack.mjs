import fs from "node:fs";
import path from "node:path";

function encodeLEB128(value) {
  const out = [];
  do {
    let byte = value & 0x7f;
    value >>>= 7;
    if (value !== 0) byte |= 0x80;
    out.push(byte);
  } while (value !== 0);
  return Buffer.from(out);
}

function customSection(name, data) {
  const nameBuf = Buffer.from(name, "utf8");
  const nameLen = encodeLEB128(nameBuf.length);
  const payloadLen = encodeLEB128(nameLen.length + nameBuf.length + data.length);
  return Buffer.concat([Buffer.from([0x00]), payloadLen, nameLen, nameBuf, data]);
}

const runtimeCandidates = [
  process.env.REFMD_JS_RUNTIME,
  "runtime/refmd-js-runtime.wasm",
  "dist/raw.wasm",
].filter(Boolean);

const runtimePath = runtimeCandidates.find((p) => fs.existsSync(p));
if (!runtimePath) {
  console.log(
    "Bundled JS at dist/bundle.js.\n" +
      "Place `refmd-js-runtime.wasm` at `runtime/refmd-js-runtime.wasm` (or set REFMD_JS_RUNTIME=/path/to/refmd_js_runtime.wasm),\n" +
      "then re-run `node scripts/pack.mjs` (or `refmd plugin pack <runtime.wasm> --script dist/bundle.js --locales-dir locales -o dist/ts.wasm`)."
  );
  process.exit(0);
}

const parts = [fs.readFileSync(runtimePath)];
parts.push(customSection("refmd-plugin", fs.readFileSync("manifest.json")));
parts.push(customSection("refmd-script", fs.readFileSync("dist/bundle.js")));

if (fs.existsSync("locales")) {
  const locales = {};
  for (const file of fs.readdirSync("locales")) {
    if (file.endsWith(".json")) {
      locales[file.slice(0, -5)] = JSON.parse(fs.readFileSync(path.join("locales", file), "utf8"));
    }
  }
  if (Object.keys(locales).length > 0) {
    parts.push(customSection("refmd-locales", Buffer.from(JSON.stringify(locales), "utf8")));
  }
}

if (fs.existsSync("templates")) {
  const templates = {};
  for (const file of fs.readdirSync("templates")) {
    const full = path.join("templates", file);
    if (fs.statSync(full).isFile()) {
      templates[path.parse(file).name] = fs.readFileSync(full, "utf8");
    }
  }
  if (Object.keys(templates).length > 0) {
    parts.push(customSection("refmd-templates", Buffer.from(JSON.stringify(templates), "utf8")));
  }
}

if (fs.existsSync("style.css")) {
  parts.push(customSection("refmd-style", fs.readFileSync("style.css")));
}

const outPath = "dist/ts.wasm";
fs.writeFileSync(outPath, Buffer.concat(parts));
console.log(`Packed ${outPath} (${fs.statSync(outPath).size} bytes)`);
