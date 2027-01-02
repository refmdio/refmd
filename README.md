# RefMD

**End-to-end encrypted, local-first, decentralized collaborative Markdown workspace** — for the web, desktop, command line, and AI agents.

RefMD encrypts both content and metadata on the client using NIST post-quantum cryptography (**ML-KEM-1024**, **ML-DSA-87**, and **AES-256-GCM**) before anything leaves the device. The server only stores and relays ciphertext it cannot read.

## Features

- **Zero-Knowledge Post-Quantum Encryption** — Workspace keys never leave your devices. New devices join via verified device-to-device enrollment, and an encrypted recovery key restores access if all devices are lost.
- **Offline-First & Real-Time Collaboration** — Powered by Loro CRDTs and encrypted SQLite (SQLCipher) locally on both Desktop and Web (OPFS). Edits work offline and merge automatically on reconnect, with encrypted live presence, inline comments, encrypted share links, and optional public page publishing.
- **Markdown Workspace & Extensibility** — Switch between WYSIWYG, plain Markdown, split view, and read-only view, with an optional WASI-sandboxed Neovim mode. Supports wiki links (`[[Note]]`), embeds, tables, math, and diagrams, and extends through capability-gated WebAssembly plugins and custom themes.
- **Team Permissions & CLI / MCP** — Role-based access control per workspace, a full-featured `refmd` CLI, and a built-in [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) server (`refmd mcp`, stdio and Streamable HTTP with Bearer / OAuth 2.1, plus guest `refmd share mcp`) that lets you grant AI agents encryption keys only for approved workspaces.
- **Self-Hostable & Decentralized** — Distributed as a single Cosign-signed container image (`linux/amd64`, `linux/arm64`) with Passkey (WebAuthn), OIDC, GitHub OAuth2, email code, and password authentication, plus optional multi-node Erlang clustering and S3-compatible attachment storage. Independent RefMD servers synchronize encrypted workspaces directly with no central server, letting people collaborate across servers using `@handle:server` invitations.

## Clients

| Client | Platform | Notes |
| --- | --- | --- |
| **Web App** | Modern browsers (WASM + OPFS) | Served directly by the RefMD server; installable as a PWA |
| **Desktop App** | Linux, macOS, Windows | Native GPUI client with bundled `refmd` CLI |
| **CLI & MCP** | Linux, macOS, Windows | `refmd` CLI, `refmd mcp` (stdio & Streamable HTTP), `refmd share mcp`, and `refmd skill install` |

Pre-built Desktop and CLI binaries are published on [GitHub Releases](https://github.com/refmdio/refmd/releases).

## Self-Hosting

RefMD ships as a single container image on GHCR (`ghcr.io/refmdio/refmd`, `linux/amd64` and `linux/arm64`). Generate `REFMD_OAUTH_SIGNING_JWK` and start with Docker Compose:

```sh
docker run --rm ghcr.io/refmdio/refmd:latest /app/bin/refmd eval 'Refmd.Release.gen_oauth_key()'
```

See [Install with Docker Compose](docs/self-hosting/install.md) for the complete `compose.yaml`, environment configuration, reverse-proxy templates, multi-node Erlang clustering, and S3 attachment storage.

## Documentation

Full documentation is published on **[HexDocs](https://refmd.hexdocs.pm)** and indexed in [`docs/`](docs/README.md):

- **Getting Started**: [Quickstart](docs/getting-started/quickstart.md) · [Devices & Recovery](docs/getting-started/devices-and-recovery.md) · [Clients](docs/getting-started/clients.md)
- **User Guides**: [Writing & Search](docs/guides/writing-and-search.md) · [Sharing & Collaboration](docs/guides/sharing-and-collaboration.md) · [Publishing](docs/guides/publishing.md) · [Plugins & Themes](docs/guides/plugins-and-themes.md) · [Git Sync](docs/guides/git-sync.md) · [CLI](docs/guides/cli.md) · [AI Agents (MCP)](docs/guides/ai-agents.md)
- **Self-Hosting**: [Install](docs/self-hosting/install.md) · [Configuration](docs/self-hosting/configuration.md) · [Storage & Scaling](docs/self-hosting/storage-and-scaling.md) · [Federation](docs/self-hosting/federation.md) · [Backup & Upgrade](docs/self-hosting/backup-and-upgrade.md) · [Releases](docs/self-hosting/releases.md)
- **Developers**: [Plugin Quickstart](docs/developers/plugin-quickstart.md) · [Plugin API](docs/developers/plugin-api.md) · [Themes](docs/developers/themes.md)
- **Architecture & Specifications**: [Overview](docs/architecture/overview.md) · [Requirements](docs/architecture/requirements.md) · [Sync Protocol](docs/architecture/sync-protocol.md) · [Local Storage](docs/architecture/local-storage.md) · [Threat Model](docs/architecture/security/threat-model.md) · [Authorization](docs/architecture/security/authorization.md) · [Cryptographic Algorithms](docs/architecture/crypto/algorithms.md) · [Key Hierarchy](docs/architecture/crypto/key-hierarchy.md) · [Wire Format](docs/architecture/crypto/wire-format.md) · [Accessibility](docs/architecture/accessibility.md)

## Development

The development environment (Elixir 1.20 / OTP 29, pinned Rust toolchain, PostgreSQL 19, Wasmtime, and native GUI libraries) is managed with **Nix Flakes**:

```sh
nix develop              # Default development shell
nix develop .#verify     # Includes ProVerif, hax, and Lean 4 for protocol verification
```

Inside `nix develop`, start PostgreSQL and run the server:

```sh
docker compose up -d --wait
mix setup
mix phx.server
```

Open <http://localhost:4000> for the web client, or run the desktop client with:

```sh
mix rekindle.dev desktop
```

Build the official WASM plugins (bundled by the desktop client):

```sh
(cd plugins && cargo build --release --target wasm32-wasip1)
```

Run tests, formatting, docs, and Nix checks:

```sh
mix test
mix precommit
mix docs
nix fmt
nix flake check
```

## License

RefMD is dual-licensed under either of:

- [Apache License, Version 2.0](https://github.com/refmdio/refmd/blob/main/LICENSE-APACHE), or
- [MIT License](https://github.com/refmdio/refmd/blob/main/LICENSE-MIT)

at your option.
