#!/bin/sh
# Builds the desktop client for this platform and packages it:
# AppImage and Debian package on Linux, application bundle and disk image on
# macOS, MSI installer on Windows. Signing happens in the release workflow
# (docs/release.md) with credentials from its secret store.
#
# Usage: packaging/package.sh VERSION
set -eu
version=${1:?usage: packaging/package.sh VERSION}
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

# The official plugins are embedded in the desktop client.
(cd plugins && cargo build --release --locked --target wasm32-unknown-unknown)
cargo build --release --locked -p app --features desktop --bin desktop

case "$(uname -s)" in
  Linux*) formats=appimage,deb; executable=desktop ;;
  Darwin*) formats=app,dmg; executable=desktop ;;
  MINGW*|MSYS*|CYGWIN*) formats=wix; executable=desktop.exe ;;
  *) echo "unsupported platform" >&2; exit 1 ;;
esac

mkdir -p dist/stage
case "$executable" in
  *.exe) cp "target/release/$executable" dist/stage/refmd-desktop.exe ;;
  *) cp "target/release/$executable" dist/stage/refmd-desktop && strip dist/stage/refmd-desktop ;;
esac

# On Windows, REFMD_SIGN_COMMAND signs the executable before it is packaged
# and the installer afterwards.
if [ -n "${REFMD_SIGN_COMMAND:-}" ] && [ -f dist/stage/refmd-desktop.exe ]; then
  eval "$REFMD_SIGN_COMMAND dist/stage/refmd-desktop.exe"
fi

# The version comes from the release tag.
config=packaging/Packager.generated.toml
{ printf 'version = "%s"\n' "$version"; cat packaging/Packager.toml; } > "$config"
# On macOS, cargo-packager signs with this identity and notarizes with the
# APPLE_* credentials in the environment.
if [ -n "${APPLE_SIGNING_IDENTITY:-}" ]; then
  awk -v identity="$APPLE_SIGNING_IDENTITY" \
    '{ print } /^\[macos\]$/ { printf "signing-identity = \"%s\"\n", identity }' "$config" > "$config.tmp"
  mv "$config.tmp" "$config"
fi
package() {
  cargo packager --release --config "$config" --formats "$formats" \
    --out-dir "$root/dist/packages" --binaries-dir "$root/dist/stage"
}
# linuxdeploy's strip does not know the section types of newer system
# libraries, and the AppImage tools that cargo-packager downloads may lack
# read and execute permissions for others, which appimagetool refuses.
export NO_STRIP=1
package || { chmod -R a+rX "$HOME/.cache/.cargo-packager" 2>/dev/null; package; }
rm -f "$config"

if [ -n "${REFMD_SIGN_COMMAND:-}" ]; then
  for installer in dist/packages/*.msi; do
    [ -f "$installer" ] && eval "$REFMD_SIGN_COMMAND \"$installer\""
  done
fi
