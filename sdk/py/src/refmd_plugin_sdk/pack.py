"""Zero-dependency WebAssembly custom-section packer for RefMD Python plugins."""

from __future__ import annotations

import argparse
import json
import pathlib
import sys
from typing import Any


def encode_leb128(value: int) -> bytes:
    if value < 0:
        raise ValueError(f"LEB128 requires non-negative integer, got {value}")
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


def append_custom_section(wasm: bytes, name: str, data: bytes) -> bytes:
    name_bytes = name.encode("utf-8")
    name_len = encode_leb128(len(name_bytes))
    payload_len = encode_leb128(len(name_len) + len(name_bytes) + len(data))
    return wasm + b"\x00" + payload_len + name_len + name_bytes + data


def pack_plugin(
    wasm: bytes,
    manifest_json: str,
    *,
    script: str | None = None,
    locales: dict[str, dict[str, Any]] | None = None,
    templates: dict[str, str] | None = None,
    style: str | None = None,
) -> bytes:
    if len(wasm) < 8 or wasm[:4] != b"\x00asm":
        raise ValueError("input is not a valid WebAssembly module")
    json.loads(manifest_json)
    out = append_custom_section(wasm, "refmd-plugin", manifest_json.encode("utf-8"))
    if script:
        out = append_custom_section(out, "refmd-script", script.encode("utf-8"))
    if locales:
        out = append_custom_section(
            out, "refmd-locales", json.dumps(locales).encode("utf-8")
        )
    if templates:
        out = append_custom_section(
            out, "refmd-templates", json.dumps(templates).encode("utf-8")
        )
    if style:
        out = append_custom_section(out, "refmd-style", style.encode("utf-8"))
    return out


def cli(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="refmd-py-pack",
        description="Pack a Python plugin into refmd-py-runtime.wasm.",
    )
    parser.add_argument("wasm", type=pathlib.Path, help="Base refmd-py-runtime.wasm")
    parser.add_argument("-o", "--output", type=pathlib.Path, required=True)
    parser.add_argument("--manifest", type=pathlib.Path, default=pathlib.Path("manifest.json"))
    parser.add_argument("--script", type=pathlib.Path, default=pathlib.Path("src/plugin.py"))
    parser.add_argument("--locales-dir", type=pathlib.Path, default=None)
    parser.add_argument("--templates-dir", type=pathlib.Path, default=None)
    parser.add_argument("--style", type=pathlib.Path, default=None)
    args = parser.parse_args(argv)

    locales: dict[str, dict[str, Any]] = {}
    if args.locales_dir and args.locales_dir.is_dir():
        for f in sorted(args.locales_dir.glob("*.json")):
            locales[f.stem] = json.loads(f.read_text("utf-8"))

    templates: dict[str, str] = {}
    if args.templates_dir and args.templates_dir.is_dir():
        for f in sorted(args.templates_dir.iterdir()):
            if f.is_file():
                templates[f.stem] = f.read_text("utf-8")

    packed = pack_plugin(
        args.wasm.read_bytes(),
        args.manifest.read_text("utf-8"),
        script=args.script.read_text("utf-8") if args.script and args.script.is_file() else None,
        locales=locales or None,
        templates=templates or None,
        style=args.style.read_text("utf-8") if args.style and args.style.is_file() else None,
    )
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_bytes(packed)
    print(f"Packed {args.output} ({len(packed)} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(cli(sys.argv[1:]))
