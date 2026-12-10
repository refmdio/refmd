# RefMD

**End-to-end encrypted, real-time collaborative Markdown workspace** — for the web, desktop, command line, and AI agents.

RefMD encrypts documents, titles, folder hierarchies, comments, attachments, and edit history on the client using NIST post-quantum cryptography (**ML-KEM-1024 + ML-DSA-87 + AES-256-GCM**) before anything leaves the device. The server only stores and relays ciphertext it cannot read.

## Highlights

- **Zero-Knowledge Post-Quantum E2EE** — Workspace keys stay on your devices. New devices join via emoji-verified device-to-device enrollment, and a recovery key restores access if all devices are lost.
- **Flexible Markdown Editing** — Switch between **Rendered editing** (live WYSIWYG blocks), **Plain Markdown**, **Split view**, and read-only **View** modes, with optional **Neovim** mode (WASI-sandboxed). Supports wiki links (`[[Note]]`), hover page previews, embeds (`![[Note#Heading]]`), inline-editable tables, callouts, footnotes, math, and Mermaid diagrams.
- **Offline-First & Real-Time Collaboration** — Built on **Loro CRDTs** and encrypted **SQLite / SQLCipher** locally on both Desktop and Web (**OPFS**). Edits work offline and merge automatically on reconnect, with encrypted live presence cursors and inline comment threads.
- **Granular Workspace RBAC** — Custom roles composed from 13 permissions: editing, soft-delete, permanent purge, commenting, comment moderation, link sharing, share management, public page publishing, encrypted audit log access, member/role/workspace administration, and automation access (controlling whether members may connect CLI/MCP agents).
- **Sandboxed WASM Plugins & Custom Themes** — Capability-gated WebAssembly plugins run isolated from the host and each other. Bundled official plugins include:
  - **Mermaid** & **Math** — Diagram and LaTeX formula renderers
  - **PDF Viewer** — In-app viewer for encrypted PDF attachments
  - **Journal** — Timestamped micro-journal timeline with tags, replies, and activity heatmap
  - **Bases** — Table, Cards, and Kanban database views over Markdown front matter and tags
  - **Canvas** — Infinite whiteboard with cards, groups, arrows, and freehand vector shapes
  - **Slides** — Slide deck preview rendered from Markdown
  - **Git** — Bidirectional HTTPS sync between a workspace and a Git repository
- **CLI, MCP Server & Agent Skill** — Includes the `refmd` CLI and a stdio [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) server (`refmd mcp`). Enroll automation tools as **restricted devices** (`refmd login --restricted`) that receive encryption keys only for approved workspaces and permissions, and install the CLI/MCP agent guide (`SKILL.md`) via `refmd skill install`.
- **Flexible Authentication** — Password, Passkeys (WebAuthn), one-time email codes, OIDC (Google or custom provider), and GitHub OAuth2.

## Clients

| Client | Platform | Notes |
| --- | --- | --- |
| **Web App** | Modern browsers (WASM + OPFS) | Served directly by the RefMD server; installable as a PWA |
| **Desktop App** | Linux, macOS, Windows | Native GPUI client with bundled `refmd` CLI and official plugins |
| **CLI & MCP** | Linux, macOS, Windows | `refmd` CLI, `refmd mcp` stdio server, `refmd share` guest access, `refmd skill install` |

Pre-built Desktop and CLI binaries are published on [GitHub Releases](https://github.com/refmdio/refmd/releases).

## Self-Hosting

RefMD ships as a single unified container image (Server + Web client WASM + official plugins) on GHCR (`ghcr.io/refmdio/refmd`) for `linux/amd64` and `linux/arm64`, signed with Cosign.

```sh
cp deploy/refmd.env.example deploy/refmd.env
# Set PHX_HOST, generate 48-byte secrets (`openssl rand -base64 48`) for
# SECRET_KEY_BASE, TOKEN_SIGNING_SECRET, and REFMD_OAUTH_REFRESH_SECRET,
# and generate REFMD_OAUTH_SIGNING_JWK (ML-DSA-87) with:
#   docker run --rm ghcr.io/refmdio/refmd:latest /app/bin/refmd eval 'Refmd.Release.gen_oauth_key()'

POSTGRES_PASSWORD="<strong-password>" \
  docker compose -f deploy/compose.yaml up -d
```

For multi-node high availability (Erlang clustering via DNS or PostgreSQL discovery + S3-compatible attachment storage), see [Operating a Server](docs/operations.md) and [`deploy/compose.cluster.yaml`](deploy/compose.cluster.yaml).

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
