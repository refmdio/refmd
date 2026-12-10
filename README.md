# RefMD

**End-to-end encrypted, real-time collaborative Markdown workspace** — for the web, desktop, command line, and AI tools.

RefMD encrypts your documents, titles, folder structure, comments, attachments, and edit history on your device before anything is sent to the server. The server only stores and relays encrypted data it cannot read. Encryption uses post-quantum algorithms standardized by NIST (**ML-KEM-1024**, **ML-DSA-87**, and **AES-256-GCM**).

## What RefMD Does

- **End-to-End Encrypted by Default** — Your encryption keys stay on your own devices. New devices join an account by confirming a matching set of emoji on an existing device, and a personal recovery key lets you regain access if you lose all devices.
- **Flexible Markdown Editing** — Edit in **Rendered editing** (WYSIWYG-style live blocks), **Plain Markdown**, **Split view** (Markdown beside live preview), or read-only **View** mode, with optional **Neovim** keybindings and runtime. Supports wiki links (`[[Note]]`), hover page previews, embeds (`![[Note#Heading]]`), inline-editable tables, callouts, footnotes, math formulas, and Mermaid diagrams.
- **Offline-First & Real-Time Collaboration** — Edits are stored locally in an encrypted SQLite database (both on Desktop and inside the browser) so you can keep working offline. When you reconnect, concurrent edits from multiple people merge automatically, with live cursors and inline comment threads.
- **Role-Based Workspace Permissions** — Workspace owners can define custom roles with fine-grained permissions: editing, moving to trash, permanent deletion, commenting, moderating others' comments, sharing links, managing others' share links, publishing public pages, reading the encrypted audit log, managing members/roles/workspace settings, and allowing AI/CLI automation access.
- **Sandboxed Plugins & Custom Themes** — Extend RefMD with WebAssembly plugins that run in isolation and only access what you explicitly allow (built-in plugins include Mermaid diagrams, math, PDF viewer, slides, journal, bases, canvas, and Git sync), plus built-in and installable custom themes.
- **Command-Line Client & AI Tool Integration** — Includes the `refmd` command-line tool and a built-in [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) server (`refmd mcp`) so AI coding agents can read and edit workspaces. You can enroll automation tools as **restricted devices** (`refmd login --restricted`) that only receive encryption keys for the specific workspaces you approve, and install the agent usage guide with `refmd skill install`.
- **Multiple Sign-In Options** — Supports passwords, Passkeys (WebAuthn), one-time email login codes, OpenID Connect (such as Google), and GitHub.

## Clients

| Client | Platform | Notes |
| --- | --- | --- |
| **Web App** | Modern browsers | Served directly by the RefMD server; works offline and can be installed to your home screen as a web app (PWA) |
| **Desktop App** | Linux, macOS, Windows | Native desktop application with the `refmd` CLI and official plugins bundled |
| **CLI & MCP** | Linux, macOS, Windows | Standalone `refmd` command-line client, `refmd mcp` server for AI tools, and `refmd skill install` |

Pre-built Desktop and CLI binaries are published on [GitHub Releases](https://github.com/refmdio/refmd/releases).

## Self-Hosting

RefMD is distributed as a single container image on GitHub Container Registry (`ghcr.io/refmdio/refmd`) that includes the server, web app, and official plugins for both `linux/amd64` and `linux/arm64` (signed with Cosign).

1. Copy the example environment file and fill in your domain and secrets:

   ```sh
   cp deploy/refmd.env.example deploy/refmd.env
   ```

   Set `PHX_HOST` to your domain, generate 48-byte random values (`openssl rand -base64 48`) for `SECRET_KEY_BASE`, `TOKEN_SIGNING_SECRET`, and `REFMD_OAUTH_REFRESH_SECRET`, and generate the OAuth signing key (`REFMD_OAUTH_SIGNING_JWK`) with:

   ```sh
   docker run --rm ghcr.io/refmdio/refmd:latest /app/bin/refmd eval 'Refmd.Release.gen_oauth_key()'
   ```

2. Start PostgreSQL and the RefMD server (place an HTTPS reverse proxy in front of port `4000`):

   ```sh
   POSTGRES_PASSWORD="<strong-password>" \
     docker compose -f deploy/compose.yaml up -d
   ```

For running multiple server instances behind a load balancer (with S3-compatible attachment storage and automatic node clustering), see [Operating a Server](docs/operations.md) and [`deploy/compose.cluster.yaml`](deploy/compose.cluster.yaml).

## Documentation

All guides and technical specifications are published on **[HexDocs](https://refmd.hexdocs.pm)** and stored in [`docs/`](https://github.com/refmdio/refmd/tree/main/docs):

- **Getting Started & Overview**: [Requirements](docs/requirements.md) · [Technology](docs/technology.md) · [Accessibility](docs/accessibility.md)
- **Clients & AI Tools**: [Command-line client](docs/cli.md) · [Model Context Protocol (MCP) server](docs/mcp.md)
- **Plugins & Themes**: [Plugins](docs/plugins.md) · [Themes](docs/themes.md) · [Git sync plugin](docs/plugins/git.md) · [Journal plugin](docs/plugins/journal.md)
- **Self-Hosting & Releases**: [Operating a server](docs/operations.md) · [Releases](docs/release.md)
- **Security & Protocol Specifications**: [Threat model](docs/security/threat-model.md) · [Authorization](docs/security/authorization.md) · [Cryptographic algorithms](docs/crypto/algorithms.md) · [Key hierarchy](docs/crypto/key-hierarchy.md) · [Wire format](docs/crypto/wire-format.md) · [Synchronization](docs/sync.md) · [Local storage](docs/storage.md)

## Development

The development toolchain (Elixir 1.20 / Erlang/OTP 29, pinned Rust, PostgreSQL 19, Wasmtime, and native GUI libraries) is managed with [Nix Flakes](https://nixos.org/):

```sh
nix develop              # Default development shell
nix develop .#verify     # Adds formal protocol verification tools (ProVerif & hax)
```

Inside `nix develop`, start PostgreSQL and run the server:

```sh
docker compose up -d --wait
mix setup
mix phx.server
```

Open <http://localhost:4000> for the web app, or launch the desktop app with:

```sh
mix rekindle.dev desktop
```

Build the official WebAssembly plugins (bundled into the desktop app):

```sh
(cd plugins && cargo build --release --target wasm32-unknown-unknown)
```

Run tests, checks, documentation builds, and formatting:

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
