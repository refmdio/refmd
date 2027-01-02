# Releases

This document describes how RefMD releases are versioned, built, signed, and
verified. The requirement is section 2.7 of [Requirements](../architecture/requirements.md):
native client releases are signed.

## 1. Versions

RefMD uses Semantic Versioning. A release tag `vX.Y.Z` builds every artifact
from the same commit, so the server, the clients, and the command-line client
of a release share its version. The synchronization protocol has its own
version, reported by `GET /api/server` ([Synchronization](../architecture/sync-protocol.md), section 2.3); a
release changes it only with a major version.

Builds use the locked dependencies and the Rust release pinned in
`rust-toolchain.toml`.

## 2. Artifacts

| Artifact | Platforms | Format |
| --- | --- | --- |
| Server | Linux x86-64 and ARM64 | Container image |
| Desktop client | macOS 13 and later, ARM64 and x86-64 | Disk image (`.dmg`) with an application bundle |
| Desktop client | Windows 10 (22H2) and 11, x86-64 | Installer (`.msi`) |
| Desktop client | Linux x86-64 | Debian package (`.deb`) and tarball (`.tar.gz`) |
| Command-line client | macOS (ARM64, x86-64), Windows (x86-64), Linux (x86-64) | Archive (`.zip` / `.tar.gz`) with the `refmd` executable |

The web client is part of the server image. Desktop packages are made with
cargo-packager from `crates/app/packager.json` and bundle both the
`refmd-desktop` executable and the `refmd` command-line client; the release
workflow adds the release's version and the platform's signing identity to that
configuration.

In addition to core `vX.Y.Z` releases (`.github/workflows/release.yml`),
independent workflows publish official plugins, SDKs, the browser extension,
container images, and documentation:

- **Official Plugins** (`.github/workflows/release-plugins.yml`, on `plugins-v*`
  tags or `workflow_dispatch`): builds and tests the official `refmd_plugin_*.wasm`
  modules and publishes a Cosign-signed GitHub Release (`RefMD Official Plugins vX.Y.Z`).
- **Plugin SDKs** (`.github/workflows/release-sdk.yml`, on `sdk-v*` tags or
  `workflow_dispatch`): publishes `refmd-sdk` to crates.io,
  `@refmdio/sdk` to npm with `--provenance`, pushes the Go submodule tag
  `sdk/go/vX.Y.Z`, and publishes `refmd-js-runtime.wasm`, `refmd_plugin.h`,
  `refmd-zig-sdk-vX.Y.Z.tar.gz`, and `refmd-moonbit-sdk-vX.Y.Z.tar.gz` as a
  Cosign-signed GitHub Release (`RefMD Plugin SDK vX.Y.Z`).
- **Browser Extension** (`.github/workflows/release-extension.yml`, on
  `extension-v*` tags or `workflow_dispatch`): validates and packages the
  Chromium and Firefox Manifest V3 archives of RefMD Companion, uploads updates
  to the Chrome Web Store and Firefox Add-ons (AMO), and publishes a
  Cosign-signed GitHub Release (`RefMD Companion vX.Y.Z`).
- **Container Image** (`.github/workflows/container.yml`, on pushes to `main`
  excluding docs/workflow-only paths, and `workflow_dispatch` with an optional
  `tag` input): builds multi-arch (`linux/amd64`, `linux/arm64`) images, runs
  an amd64 deployment `smoke-test` gate, and publishes Cosign-signed images to
  GHCR (`latest`, `v0.0.0-<short8>`, `sha-<short12>`) under Sigstore identity
  `https://github.com/refmdio/refmd/.github/workflows/container.yml@refs/heads/main`.
- **Pre-release** (`.github/workflows/prerelease.yml`, `workflow_dispatch`):
  publishes unsigned Desktop, CLI, and RefMD Companion browser extension
  artifacts with an unsigned `SHA256SUMS` file as a GitHub Pre-release (default
  tag `v0.0.0-<short8>`).
- **HexDocs** (`.github/workflows/hexdocs.yml`, on non-prerelease
  `release: [published]` or `workflow_dispatch`): publishes the Hex package and
  ExDoc documentation to `https://refmd.hexdocs.pm`.

## 3. Signing

| Artifact | Signature | Verified by |
| --- | --- | --- |
| macOS application and disk image | Developer ID code signature with the hardened runtime, notarized by Apple and stapled | Gatekeeper |
| macOS standalone `refmd` CLI | Developer ID code signature with the hardened runtime (`codesign --options runtime --timestamp`), zipped and notarized by Apple | Gatekeeper / `codesign --verify` |
| Windows installer and executables | Authenticode signature with a time stamp | Windows SmartScreen and `Get-AuthenticodeSignature` |
| GitHub Release artifacts (including Linux packages, CLI archives, and plugins) | SHA-256 listed in `SHA256SUMS`, signed with a Sigstore bundle (`SHA256SUMS.sigstore.json`) from the release workflow's OIDC identity | `sha256sum --check` and `cosign verify-blob` |
| Container image | Signed directly in GHCR by multi-arch manifest index digest with the workflow's Sigstore identity (not listed in `SHA256SUMS`) | `cosign verify` |

Signing keys never enter the repository. The release workflow obtains the
Apple and Windows signing credentials from the CI secret store and signs with
Sigstore through the workflow's OpenID Connect identity, so a Sigstore
signature proves that the artifact was built by this repository's release
workflow from the tagged commit. The workflow refuses to publish a release
unless every artifact is signed.

## 4. Verifying a Release

Check a downloaded artifact against the release's checksums and signature:

```sh
sha256sum --check --ignore-missing SHA256SUMS
cosign verify-blob \
  --bundle SHA256SUMS.sigstore.json \
  --certificate-identity-regexp '^https://github.com/refmdio/refmd/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  SHA256SUMS
```

Check the server image before running it:

```sh
cosign verify ghcr.io/refmdio/refmd:vX.Y.Z \
  --certificate-identity-regexp '^https://github.com/refmdio/refmd/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

## 5. Release Checklist

1. Every check of continuous integration passes on the commit, including the
   protocol analyses, the container deployment, and the clients' sign-in and
   synchronization against a running server.
2. Commit history and documentation accurately reflect user-visible, protocol,
   and server configuration changes (release notes are generated automatically
   via `gh release create --generate-notes`).
3. The tag is pushed; the release workflow builds, signs, and uploads every
   artifact, and publishes the release only when all succeed.
