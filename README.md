# RefMD

**End-to-end encrypted, real-time collaborative Markdown workspace** — for the web, desktop, command line, and AI agents.

RefMD encrypts documents, titles, folder hierarchies, comments, attachments, and edit history on the client using NIST post-quantum cryptography (**ML-KEM-1024**, **ML-DSA-87**, and **AES-256-GCM**) before anything leaves the device. The server only stores and relays ciphertext it cannot read.

Clients keep an encrypted local copy (Loro CRDTs on SQLCipher) for offline editing and automatic conflict-free merge on reconnect, with role-based access control, sandboxed WebAssembly plugins, and custom themes.

## Clients

| Client | Platform | Notes |
| --- | --- | --- |
| **Web App** | Modern browsers (WASM + OPFS) | Served directly by the RefMD server; installable as a PWA |
| **Desktop App** | Linux, macOS, Windows | Native GPUI client with bundled `refmd` CLI |
| **CLI & MCP** | Linux, macOS, Windows | `refmd` CLI and stdio [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) server (`refmd mcp`) |

Pre-built Desktop and CLI binaries are published on [GitHub Releases](https://github.com/refmdio/refmd/releases).

## Self-Hosting

RefMD ships as a single container image (server, web client, and official plugins) on GHCR (`ghcr.io/refmdio/refmd`) for `linux/amd64` and `linux/arm64`, signed with Cosign.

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
- **Extensibility**: [Plugins](docs/plugins.md) · [Themes](docs/themes.md) · [Git sync plugin](docs/plugins/git.md) · [Journal plugin](docs/plugins/journal.md)
- **Operations**: [Operating a server](docs/operations.md) · [Releases](docs/release.md)

## Development

The development environment (Elixir 1.20 / OTP 29, pinned Rust toolchain, PostgreSQL 19, Wasmtime, and native GUI libraries) is managed with **Nix Flakes**:

```sh
nix develop              # Default development shell
nix develop .#verify     # Includes ProVerif & hax for protocol verification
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
(cd plugins && cargo build --release --target wasm32-unknown-unknown)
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
