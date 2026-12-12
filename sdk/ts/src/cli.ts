#!/usr/bin/env node
import fs from "node:fs";
import path from "node:path";
import { packPlugin } from "./pack.js";

function usage(): never {
  console.error(
    "Usage: refmd-pack <base.wasm> -o <out.wasm> [--manifest manifest.json] [--script dist/bundle.js] [--locales-dir locales] [--templates-dir templates] [--style style.css]",
  );
  process.exit(2);
}

const args = process.argv.slice(2);
if (args.length === 0 || args.includes("-h") || args.includes("--help")) {
  usage();
}

let wasmPath = "";
let outPath = "";
let manifestPath = "manifest.json";
let scriptPath = "";
let localesDir = "";
let templatesDir = "";
let stylePath = "";

for (let i = 0; i < args.length; i++) {
  const a = args[i];
  if (a === "-o" || a === "--output") outPath = args[++i] ?? "";
  else if (a === "--manifest") manifestPath = args[++i] ?? "";
  else if (a === "--script") scriptPath = args[++i] ?? "";
  else if (a === "--locales-dir") localesDir = args[++i] ?? "";
  else if (a === "--templates-dir") templatesDir = args[++i] ?? "";
  else if (a === "--style") stylePath = args[++i] ?? "";
  else if (!wasmPath && !a.startsWith("-")) wasmPath = a;
  else usage();
}

if (!wasmPath || !outPath) usage();

const locales: Record<string, Record<string, string>> = {};
if (localesDir && fs.existsSync(localesDir)) {
  for (const file of fs.readdirSync(localesDir).sort()) {
    if (file.endsWith(".json")) {
      locales[file.slice(0, -5)] = JSON.parse(
        fs.readFileSync(path.join(localesDir, file), "utf8"),
      );
    }
  }
}

const templates: Record<string, string> = {};
if (templatesDir && fs.existsSync(templatesDir)) {
  for (const file of fs.readdirSync(templatesDir).sort()) {
    const full = path.join(templatesDir, file);
    if (fs.statSync(full).isFile()) {
      templates[path.parse(file).name] = fs.readFileSync(full, "utf8");
    }
  }
}

const packed = packPlugin({
  wasm: fs.readFileSync(wasmPath),
  manifestJson: fs.readFileSync(manifestPath, "utf8"),
  script: scriptPath ? fs.readFileSync(scriptPath, "utf8") : undefined,
  locales: Object.keys(locales).length > 0 ? locales : undefined,
  templates: Object.keys(templates).length > 0 ? templates : undefined,
  style: stylePath ? fs.readFileSync(stylePath, "utf8") : undefined,
});

fs.mkdirSync(path.dirname(path.resolve(outPath)), { recursive: true });
fs.writeFileSync(outPath, packed);
console.log(`Packed ${outPath} (${packed.length} bytes)`);
