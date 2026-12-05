# Releases

This document describes how RefMD releases are versioned, built, signed, and
verified. The requirement is section 2.7 of [Requirements](requirements.md):
native client releases are signed.

## 1. Versions

RefMD uses Semantic Versioning. A release tag `vX.Y.Z` builds every artifact
from the same commit, so the server, the clients, and the command-line client
of a release share its version. The synchronization protocol has its own
version, reported by `GET /api/server` (synchronization, section 2.2); a
release changes it only with a major version.

Builds use the locked dependencies and the Rust release pinned in
`rust-toolchain.toml`.

## 2. Artifacts

| Artifact | Platforms | Format |
| --- | --- | --- |
| Server | Linux x86-64 and ARM64 | Container image |
| Desktop client | macOS 13 and later, ARM64 and x86-64 | Disk image (`.dmg`) with an application bundle |
| Desktop client | Windows 10 (22H2) and 11, x86-64 | Installer (`.msi`) |
| Desktop client | Linux x86-64 | AppImage and Debian package |
| Command-line client | macOS, Windows, Linux | Archive with the `refmd` executable |
| Official plugins | All | WebAssembly modules, also bundled with the clients |

The web client is part of the server image. Desktop packages are made with
cargo-packager from the desktop executable, configured by
`crates/app/packager.json`; the release workflow adds the release's version
and the platform's signing identity to that configuration.

## 3. Signing

| Artifact | Signature | Verified by |
| --- | --- | --- |
| macOS application and disk image | Developer ID code signature with the hardened runtime, notarized by Apple and stapled | Gatekeeper |
| Windows installer and executables | Authenticode signature with a time stamp | Windows SmartScreen and `Get-AuthenticodeSignature` |
| Every artifact, including Linux packages and the container image | Sigstore signature from the release workflow's identity, with the artifact's SHA-256 in `SHA256SUMS` | `cosign verify-blob` or `cosign verify` |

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
2. The changelog describes user-visible changes and any change to the
   protocol or to server configuration.
3. The tag is pushed; the release workflow builds, signs, and uploads every
   artifact, and publishes the release only when all succeed.
