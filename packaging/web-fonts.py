#!/usr/bin/env python3
"""Builds the font subsets the web client loads on demand (docs/technology.md,
section 3.2).

The source is Noto Sans JP, from a pinned release of Noto CJK under the SIL
Open Font License, checked against its SHA-256. Its code points that the
bundled Latin font does not cover are split into OpenType subsets:

1. the characters of the interface's Japanese messages, loaded as soon as the
   interface is in Japanese;
2. kana, punctuation, symbols, and full-width forms;
3. the kanji of JIS X 0208 level 1, then of level 2, the most frequent first;
4. everything else.

Each subset is named by its SHA-384 hash and compressed with Brotli and gzip.
A manifest lists each subset's file, hash, and code point ranges; the client
embeds it at build time.

Usage: packaging/web-fonts.py [--out DIR] [--cache DIR] [--require]
Without fontTools this prints a warning and exits, unless --require is given:
the client then shows Latin text only.
"""

import argparse
import gzip
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

SOURCE = {
    "name": "NotoSansJP-Regular.otf",
    "url": "https://github.com/notofonts/noto-cjk/raw/Sans2.004/Sans/SubsetOTF/JP/NotoSansJP-Regular.otf",
    "sha256": "dff723ba59d57d136764a04b9b2d03205544f7cd785a711442d6d2d085ac5073",
}
LICENSE = {
    "name": "LICENSE",
    "url": "https://github.com/notofonts/noto-cjk/raw/Sans2.004/LICENSE",
    "sha256": "6a73f9541c2de74158c0e7cf6b0a58ef774f5a780bf191f2d7ec9cc53efe2bf2",
}
LATIN = os.path.join(ROOT, "crates/app/assets/fonts/IBMPlexSans-Regular.ttf")
CATALOG = os.path.join(ROOT, "crates/app/locales/app.yml")

# Code points per subset, which keeps each to roughly 100–300 KB.
CHUNK = 600


def fetch(item, cache):
    """The cached file of `item`, downloaded first if needed; its hash is
    checked either way."""
    path = os.path.join(cache, item["name"])
    if not os.path.exists(path):
        os.makedirs(cache, exist_ok=True)
        print(f"downloading {item['url']}", file=sys.stderr)
        with urllib.request.urlopen(item["url"], timeout=120) as response:
            data = response.read()
        with open(path + ".part", "wb") as file:
            file.write(data)
        os.replace(path + ".part", path)
    with open(path, "rb") as file:
        digest = hashlib.sha256(file.read()).hexdigest()
    if digest != item["sha256"]:
        os.remove(path)
        sys.exit(f"{item['name']} has SHA-256 {digest}, not {item['sha256']}")
    return path


def interface_code_points():
    """The characters of the Japanese messages of the interface."""
    points = set()
    with open(CATALOG, encoding="utf-8") as file:
        for line in file:
            found = re.match(r'^\s+ja:\s*"(.*)"\s*$', line)
            if found:
                points.update(ord(c) for c in found.group(1))
    return points


def jis_levels():
    """The kanji of JIS X 0208 levels 1 and 2, from the EUC-JP codec: rows
    16–47 hold level 1 and rows 48–84 level 2."""
    levels = ([], [])
    for row in range(16, 85):
        for cell in range(1, 95):
            try:
                char = bytes([0xA0 + row, 0xA0 + cell]).decode("euc_jp")
            except UnicodeDecodeError:
                continue
            levels[0 if row < 48 else 1].append(ord(char))
    return levels


def ranges(points):
    """Sorted code points as compact hexadecimal ranges: `3041-3096,30fc`."""
    parts = []
    points = sorted(points)
    start = previous = None
    for point in points + [None]:
        if start is not None and (point is None or point != previous + 1):
            parts.append(f"{start:x}" if start == previous else f"{start:x}-{previous:x}")
            start = None
        if point is not None and start is None:
            start = point
        previous = point
    return ",".join(parts)


def chunks(points, size):
    points = sorted(points)
    return [points[index : index + size] for index in range(0, len(points), size)]


def compress(path):
    data = open(path, "rb").read()
    with open(path + ".gz", "wb") as raw:
        with gzip.GzipFile(fileobj=raw, mode="wb", compresslevel=9, mtime=0) as file:
            file.write(data)
    try:
        import brotli

        open(path + ".br", "wb").write(brotli.compress(data, quality=11))
    except ImportError:
        if shutil.which("brotli"):
            subprocess.run(["brotli", "-f", "-q", "11", "-o", path + ".br", path], check=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", default=os.path.join(ROOT, "priv/static/fonts/web"))
    parser.add_argument("--cache", default=os.path.join(ROOT, "_build/fonts"))
    parser.add_argument("--require", action="store_true")
    args = parser.parse_args()
    try:
        from fontTools import subset
        from fontTools.ttLib import TTFont
    except ImportError:
        if args.require:
            sys.exit("fontTools is required: pip install fonttools brotli")
        print("warning: fontTools is missing; the web client gets no Japanese font", file=sys.stderr)
        return

    source = fetch(SOURCE, args.cache)
    license_path = fetch(LICENSE, args.cache)
    font = TTFont(source)
    available = set(font.getBestCmap())
    latin = set(TTFont(LATIN).getBestCmap())
    remaining = available - latin

    groups = []
    interface = interface_code_points() & remaining
    groups.append(("ja", [sorted(interface)]))
    remaining -= interface
    level1, level2 = (set(level) & remaining for level in jis_levels())
    others = remaining - level1 - level2
    # Kana and symbols: everything below the CJK ideographs, and the
    # full-width and half-width forms.
    symbols = {p for p in others if p < 0x3400 or 0xFF00 <= p <= 0xFFEF}
    others -= symbols
    groups.append((None, [sorted(symbols)]))
    groups.append((None, chunks(level1, CHUNK)))
    groups.append((None, chunks(level2, CHUNK)))
    groups.append((None, chunks(others, CHUNK)))

    os.makedirs(args.out, exist_ok=True)
    options = subset.Options()
    options.name_IDs = ["*"]
    options.name_languages = ["*"]
    options.notdef_outline = True
    options.recalc_timestamp = False
    options.drop_tables += ["DSIG"]
    entries = []
    files = {"manifest.json", "OFL.txt"}
    for language, parts in groups:
        for points in parts:
            if not points:
                continue
            subsetter = subset.Subsetter(options)
            subsetter.populate(unicodes=points)
            part = TTFont(source)
            subsetter.subset(part)
            temporary = os.path.join(args.out, "subset.tmp")
            part.save(temporary)
            data = open(temporary, "rb").read()
            digest = hashlib.sha384(data).digest()
            name = digest[:16].hex() + ".otf"
            path = os.path.join(args.out, name)
            os.replace(temporary, path)
            compress(path)
            files.update({name, name + ".gz", name + ".br"})
            entries.append(
                {
                    "file": name,
                    "sha384": digest.hex(),
                    "size": len(data),
                    "ranges": ranges(points),
                    "language": language,
                }
            )
            print(f"{name}: {len(points)} code points, {len(data) // 1024} KB", file=sys.stderr)

    manifest = {
        "family": font["name"].getDebugName(1),
        "source": {"url": SOURCE["url"], "sha256": SOURCE["sha256"]},
        "license": "OFL-1.1",
        "subsets": entries,
    }
    with open(os.path.join(args.out, "manifest.json"), "w") as file:
        json.dump(manifest, file, separators=(",", ":"))
    shutil.copyfile(license_path, os.path.join(args.out, "OFL.txt"))
    for name in os.listdir(args.out):
        if name not in files:
            os.remove(os.path.join(args.out, name))
    total = sum(entry["size"] for entry in entries)
    print(f"{len(entries)} subsets, {total // 1024} KB in all", file=sys.stderr)


if __name__ == "__main__":
    main()
