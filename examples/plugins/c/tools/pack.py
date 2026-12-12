#!/usr/bin/env python3
"""Zero-CLI RefMD WebAssembly custom-section packer (Python 3 stdlib only)."""
import json
import pathlib
import sys


def encode_leb128(value: int) -> bytes:
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            byte |= 0x80
        out.append(byte)
        if not value:
            break
    return bytes(out)


def custom_section(name: str, data: bytes) -> bytes:
    name_bytes = name.encode("utf-8")
    name_len = encode_leb128(len(name_bytes))
    payload_len = encode_leb128(len(name_len) + len(name_bytes) + len(data))
    return b"\x00" + payload_len + name_len + name_bytes + data


def main() -> None:
    if len(sys.argv) != 3:
        sys.exit(f"usage: {sys.argv[0]} <raw.wasm> <out.wasm>")
    raw_path, out_path = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
    parts = [raw_path.read_bytes()]
    parts.append(custom_section("refmd-plugin", pathlib.Path("manifest.json").read_bytes()))

    locales_dir = pathlib.Path("locales")
    if locales_dir.is_dir():
        locales = {}
        for f in sorted(locales_dir.glob("*.json")):
            locales[f.stem] = json.loads(f.read_text("utf-8"))
        if locales:
            parts.append(custom_section("refmd-locales", json.dumps(locales).encode("utf-8")))

    templates_dir = pathlib.Path("templates")
    if templates_dir.is_dir():
        templates = {f.stem: f.read_text("utf-8") for f in sorted(templates_dir.iterdir()) if f.is_file()}
        if templates:
            parts.append(custom_section("refmd-templates", json.dumps(templates).encode("utf-8")))

    style = pathlib.Path("style.css")
    if style.is_file():
        parts.append(custom_section("refmd-style", style.read_bytes()))

    out_path.parent.mkdir(parents=True, exist_ok=True)
    data = b"".join(parts)
    out_path.write_bytes(data)
    print(f"Packed {out_path} ({len(data)} bytes)")


if __name__ == "__main__":
    main()
