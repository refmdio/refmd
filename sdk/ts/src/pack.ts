/**
 * Zero-dependency WebAssembly custom-section packer for RefMD plugins.
 *
 * Appends `refmd-plugin`, `refmd-script`, `refmd-locales`, `refmd-templates`,
 * and `refmd-style` custom sections to any core `.wasm` module (such as
 * `refmd-js-runtime.wasm` or an AssemblyScript `raw.wasm`).
 */

export interface PackOptions {
  /** Base WebAssembly core module bytes (must start with `\0asm`). */
  wasm: Uint8Array;
  /** Raw UTF-8 `manifest.json` text. */
  manifestJson: string;
  /** Optional bundled JS source embedded into `refmd-script`. */
  script?: string;
  /** Optional map of language tag -> key/value catalog. */
  locales?: Record<string, Record<string, string>>;
  /** Optional map of template name -> HTML source. */
  templates?: Record<string, string>;
  /** Optional plugin CSS stylesheet. */
  style?: string;
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function decodeLEB128(
  bytes: Uint8Array,
  offset: number,
): { value: number; next: number } {
  let value = 0;
  let shift = 0;
  let i = offset;
  while (i < bytes.length) {
    const byte = bytes[i++];
    value |= (byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) {
      return { value: value >>> 0, next: i };
    }
    shift += 7;
    if (shift > 35) {
      throw new Error("invalid LEB128 in WebAssembly module");
    }
  }
  throw new Error("truncated LEB128 in WebAssembly module");
}

const REFMD_SECTIONS = new Set([
  "refmd-plugin",
  "refmd-templates",
  "refmd-style",
  "refmd-locales",
  "refmd-script",
]);

/**
 * Strips any existing canonical RefMD custom sections from `wasm` so repeated
 * `packPlugin` invocations are idempotent.
 */
export function stripRefmdSections(wasm: Uint8Array): Uint8Array {
  if (
    wasm.length < 8 ||
    wasm[0] !== 0x00 ||
    wasm[1] !== 0x61 ||
    wasm[2] !== 0x73 ||
    wasm[3] !== 0x6d
  ) {
    throw new Error("input is not a valid WebAssembly module");
  }
  const parts: Uint8Array[] = [wasm.subarray(0, 8)];
  let offset = 8;
  while (offset < wasm.length) {
    const sectionStart = offset;
    const sectionId = wasm[offset++];
    const { value: payloadLen, next: payloadStart } = decodeLEB128(wasm, offset);
    const sectionEnd = payloadStart + payloadLen;
    if (sectionEnd > wasm.length) {
      throw new Error("truncated section in WebAssembly module");
    }
    let keep = true;
    if (sectionId === 0x00) {
      const { value: nameLen, next: nameStart } = decodeLEB128(
        wasm,
        payloadStart,
      );
      if (nameStart + nameLen <= sectionEnd) {
        const name = decoder.decode(wasm.subarray(nameStart, nameStart + nameLen));
        if (REFMD_SECTIONS.has(name)) {
          keep = false;
        }
      }
    }
    if (keep) {
      parts.push(wasm.subarray(sectionStart, sectionEnd));
    }
    offset = sectionEnd;
  }
  return concatBytes(parts);
}

export function encodeLEB128(value: number): Uint8Array {
  if (!Number.isInteger(value) || value < 0) {
    throw new RangeError(`LEB128 requires non-negative integer, got ${value}`);
  }
  const out: number[] = [];
  let v = value >>> 0;
  do {
    let byte = v & 0x7f;
    v >>>= 7;
    if (v !== 0) byte |= 0x80;
    out.push(byte);
  } while (v !== 0);
  return Uint8Array.from(out);
}

export function encodeCustomSection(
  name: string,
  data: Uint8Array,
): Uint8Array {
  const nameBytes = encoder.encode(name);
  const nameLen = encodeLEB128(nameBytes.length);
  const payloadLen = encodeLEB128(
    nameLen.length + nameBytes.length + data.length,
  );
  const out = new Uint8Array(
    1 + payloadLen.length + nameLen.length + nameBytes.length + data.length,
  );
  let offset = 0;
  out[offset++] = 0x00;
  out.set(payloadLen, offset);
  offset += payloadLen.length;
  out.set(nameLen, offset);
  offset += nameLen.length;
  out.set(nameBytes, offset);
  offset += nameBytes.length;
  out.set(data, offset);
  return out;
}

function concatBytes(parts: Uint8Array[]): Uint8Array {
  let total = 0;
  for (const part of parts) total += part.length;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}

export function packPlugin(options: PackOptions): Uint8Array {
  const { wasm, manifestJson, script, locales, templates, style } = options;
  if (
    wasm.length < 8 ||
    wasm[0] !== 0x00 ||
    wasm[1] !== 0x61 ||
    wasm[2] !== 0x73 ||
    wasm[3] !== 0x6d
  ) {
    throw new Error("input is not a valid WebAssembly module");
  }
  // Validate manifest JSON syntax early.
  JSON.parse(manifestJson);

  const parts: Uint8Array[] = [
    stripRefmdSections(wasm),
    encodeCustomSection("refmd-plugin", encoder.encode(manifestJson)),
  ];
  if (script && script.length > 0) {
    parts.push(encodeCustomSection("refmd-script", encoder.encode(script)));
  }
  if (locales && Object.keys(locales).length > 0) {
    parts.push(
      encodeCustomSection(
        "refmd-locales",
        encoder.encode(JSON.stringify(locales)),
      ),
    );
  }
  if (templates && Object.keys(templates).length > 0) {
    parts.push(
      encodeCustomSection(
        "refmd-templates",
        encoder.encode(JSON.stringify(templates)),
      ),
    );
  }
  if (style && style.length > 0) {
    parts.push(encodeCustomSection("refmd-style", encoder.encode(style)));
  }
  return concatBytes(parts);
}
