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

RefMD ships as a single container image on GHCR (`ghcr.io/refmdio/refmd`):

```sh
cp deploy/refmd.env.example deploy/refmd.env
# Configure PHX_HOST, 48-byte secrets (SECRET_KEY_BASE, TOKEN_SIGNING_SECRET,
# REFMD_OAUTH_REFRESH_SECRET), and REFMD_OAUTH_SIGNING_JWK:
#   docker run --rm ghcr.io/refmdio/refmd:latest /app/bin/refmd eval 'Refmd.Release.gen_oauth_key()'

POSTGRES_PASSWORD="<strong-password>" \
  docker compose -f deploy/compose.yaml up -d
```

For multi-node deployments (Erlang clustering via DNS or PostgreSQL discovery and S3-compatible attachment storage), see [Operating a Server](docs/operations.md) and [`deploy/compose.cluster.yaml`](deploy/compose.cluster.yaml).

## Documentation

Full architecture, cryptography, and operations documentation is published on **[HexDocs](https://refmd.hexdocs.pm)** and stored in [`docs/`](https://github.com/refmdio/refmd/tree/main/docs):

- **Overview**: [Requirements](docs/requirements.md) · [Technology](docs/technology.md) · [Accessibility](docs/accessibility.md)
- **Security & Cryptography**: [Threat model](docs/security/threat-model.md) · [Authorization](docs/security/authorization.md) · [Cryptographic algorithms](docs/crypto/algorithms.md) · [Key hierarchy](docs/crypto/key-hierarchy.md) · [Wire format](docs/crypto/wire-format.md)
- **Architecture**: [Synchronization](docs/sync.md) · [Local storage](docs/storage.md)
- **Clients & Automation**: [Command-line client](docs/cli.md) · [Model Context Protocol server](docs/mcp.md)
- **Extensibility**: [Plugins](docs/plugins.md) · [Themes](docs/themes.md) · [Git synchronization](docs/plugins/git.md) · [Journal plugin](docs/plugins/journal.md)
- **Operations**: [Operating a server](docs/operations.md) · [Releases](docs/release.md)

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
