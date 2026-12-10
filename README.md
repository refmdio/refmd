# RefMD

**End-to-end encrypted, real-time collaborative Markdown workspace** — for the web, desktop, command line, and AI agents.

RefMD encrypts documents, titles, folder hierarchies, comments, attachments, and edit history on your device using **post-quantum cryptography** (ML-KEM-1024 + ML-DSA-87 + AES-256-GCM) before anything leaves your machine. The server only stores and relays ciphertext it cannot read.

## Highlights

- **Zero-Knowledge Post-Quantum E2EE** — All workspace keys live on your devices, protected by an encrypted recovery key and verified device-to-device enrollment.
- **Rendered Editing & Flexible Modes** — Switch seamlessly between **Rendered editing**, **Plain Markdown**, **Split view**, and **View** modes, with built-in support for wiki links (`[[Note]]`), hover page previews, embeds (`![[Note#Heading]]`), inline-editable tables, callouts, footnotes, math, Mermaid diagrams, and optional **Neovim** mode.
- **Offline-First & Real-Time Collaboration** — Powered by CRDTs (Loro) and encrypted local SQLite/SQLCipher on both Desktop and Web (OPFS). Keep editing offline; changes merge automatically when reconnected, with live presence cursors and inline comment threads.
- **Granular Workspace RBAC** — Role-based permissions (`Edit`, `Delete`, `Purge`, `Comment`, `ManageComments`, `Share`, `ManageSharing`, `Publish`, `ViewAudit`, `ManageMembers`, `ManageRoles`, `ManageWorkspace`, and `Automation` to control whether members may connect CLI/MCP agents).
- **WASM Plugin System & Themes** — Sandboxed WebAssembly plugins (Mermaid, math, Git sync, journal, bases, canvas, and more) plus custom themes.
- **CLI, MCP Server & AI Agent Skill** — Built-in `refmd` CLI and stdio `refmd mcp` server with least-privilege restricted devices (`refmd login --restricted`) and `refmd skill install` for AI coding agents.
- **Flexible Authentication** — Password, Passkeys (WebAuthn), email login codes, Google / generic OIDC, and GitHub OAuth2.

## Clients

| Client | Platform | Notes |
| --- | --- | --- |
| **Web App** | Modern browsers (WASM + OPFS) | Served directly by the RefMD server; installable as a PWA |
| **Desktop App** | Linux, macOS, Windows | Native GPUI client with bundled `refmd` CLI and official plugins |
| **CLI & MCP** | Linux, macOS, Windows | `refmd` command-line client, `refmd mcp` stdio server, `refmd skill install` |

Download pre-built Desktop and CLI binaries from [GitHub Releases](https://github.com/refmdio/refmd/releases).

## Self-Hosting

RefMD ships as a single unified container image (Server + Web client WASM + official plugins) on GHCR for `linux/amd64` and `linux/arm64`, signed with Cosign.

```sh
cp deploy/refmd.env.example deploy/refmd.env
# Configure PHX_HOST, SECRET_KEY_BASE, TOKEN_SIGNING_SECRET,
# REFMD_OAUTH_REFRESH_SECRET, and REFMD_OAUTH_SIGNING_JWK (ML-DSA-87)

POSTGRES_PASSWORD="<strong-password>" \
  docker compose -f deploy/compose.yaml up -d
```

For multi-node high availability (Erlang clustering + S3-compatible attachment storage), see [Operating a Server](docs/operations.md) and [`deploy/compose.cluster.yaml`](deploy/compose.cluster.yaml).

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
