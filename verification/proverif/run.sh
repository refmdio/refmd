#!/usr/bin/env bash
# Extracts the protocol models from crates/protocol with hax and checks every
# analysis in this directory with ProVerif.
#
# Each analysis file states its expected verdicts, in query order, in a line
# `(* EXPECT: true false ... *)`. ProVerif reports `true` when a property holds
# and `false` when it found an attack trace; a reachability query written as
# `query event(E)` reports `false` when E is reachable. The run fails on any
# verdict that differs, on any query ProVerif cannot decide, and on an
# extraction that hax reports as incomplete.
#
# Usage: run.sh [--no-extract] [analysis.pv ...]
#
# Environment: CARGO_HAX (default `cargo-hax`), PROVERIF (default `proverif`),
# PROVERIF_TIMEOUT in seconds (default 600).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
cargo_hax=${CARGO_HAX:-cargo-hax}
proverif=${PROVERIF:-proverif}
timeout_seconds=${PROVERIF_TIMEOUT:-600}
extraction="$here/extraction"

extract=1
if [ "${1:-}" = "--no-extract" ]; then
  extract=0
  shift
fi

if [ "$extract" = 1 ]; then
  # hax builds with its own nightly toolchain, which is older than the
  # workspace's pinned release. The crate is extracted from a copy whose
  # manifests omit `rust-version`; nothing else changes.
  work=$(mktemp -d "${TMPDIR:-/tmp}/refmd-proverif.XXXXXX")
  trap 'rm -rf "$work"' EXIT
  mkdir -p "$work/crates"
  cp "$root/Cargo.toml" "$root/Cargo.lock" "$work/"
  sed -i -e '/^rust-version = /d' -e 's|^members = .*|members = ["crates/protocol"]|' "$work/Cargo.toml"
  mkdir -p "$work/crates/protocol"
  cp -r "$root/crates/protocol/Cargo.toml" "$root/crates/protocol/build.rs" \
    "$root/crates/protocol/hax.toml" "$root/crates/protocol/src" "$work/crates/protocol/"
  sed -i '/^rust-version.workspace = true$/d' "$work/crates/protocol/Cargo.toml"

  (cd "$work/crates/protocol" && "$cargo_hax" hax extract)

  rm -rf "$extraction"
  for scenario in "$work"/crates/protocol/proofs/*/; do
    name=$(basename "$scenario")
    mkdir -p "$extraction/$name"
    cp "$scenario/proverif/extraction/lib.pvl" "$scenario/proverif/extraction/missingdecl.pvl" \
      "$extraction/$name/"
  done
fi

status=0

for lib in "$extraction"/*/lib.pvl; do
  if grep -q 'INCOMPLETE MODEL' "$lib"; then
    echo "incomplete extraction: $lib" >&2
    status=1
  fi
done

# Symbols that models.pvl defines are removed from the abstract declarations.
defined=$(grep -oE '^(letfun|fun|const|reduc) [A-Za-z0-9_]+' "$here/models.pvl" | awk '{print $2}' | sort -u)
for missing in "$extraction"/*/missingdecl.pvl; do
  model="${missing%.pvl}.model.pvl"
  cp "$missing" "$model"
  for name in $defined; do
    sed -i -E "/^(fun|const) $name[(: ]/d" "$model"
  done
done

if [ "$#" -gt 0 ]; then
  analyses=("$@")
else
  analyses=("$here"/*.pv)
fi

for analysis in "${analyses[@]}"; do
  scenario=$(sed -n 's/^(\* SCENARIO: \([a-z0-9-]*\) \*)$/\1/p' "$analysis")
  expected=$(sed -n 's/^(\* EXPECT: \(.*\) \*)$/\1/p' "$analysis" | xargs)
  if [ -z "$scenario" ] || [ -z "$expected" ]; then
    echo "$analysis: missing SCENARIO or EXPECT line" >&2
    status=1
    continue
  fi
  echo "== $(basename "$analysis")"
  if ! out=$(timeout "$timeout_seconds" "$proverif" \
    -lib "$here/lib/primitives" \
    -lib "$here/lib/result" \
    -lib "$here/lib/cryptolib" \
    -lib "$here/models" \
    -lib "$extraction/$scenario/missingdecl.model" \
    -lib "$extraction/$scenario/lib" \
    "$analysis" 2>&1); then
    printf '%s\n' "$out" | tail -20
    echo "$analysis: ProVerif failed" >&2
    status=1
    continue
  fi
  printf '%s\n' "$out" | grep '^RESULT' || true
  # A failed injective query is followed by "RESULT (but ...)", the verdict of
  # its non-injective form, which is not a query of its own.
  got=$(printf '%s\n' "$out" | grep '^RESULT' | grep -v '^RESULT (but ' \
    | grep -oE ' is (true|false|cannot be proved)' \
    | sed -e 's/ is //' -e 's/cannot be proved/unknown/' | xargs)
  if [ "$got" != "$expected" ]; then
    echo "$(basename "$analysis"): expected verdicts: $expected" >&2
    echo "$(basename "$analysis"): got:               $got" >&2
    status=1
  fi
done

exit "$status"
