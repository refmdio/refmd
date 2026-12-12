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

const parts = [fs.readFileSync("dist/raw.wasm")];
parts.push(customSection("refmd-plugin", fs.readFileSync("manifest.json")));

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

if (fs.existsSync("style.css")) {
  parts.push(customSection("refmd-style", fs.readFileSync("style.css")));
}

const outPath = "dist/as.wasm";
fs.writeFileSync(outPath, Buffer.concat(parts));
console.log(`Packed ${outPath} (${fs.statSync(outPath).size} bytes)`);
