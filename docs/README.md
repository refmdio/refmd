# RefMD Documentation

RefMD is an end-to-end encrypted Markdown workspace that works offline, syncs across your devices, and supports team collaboration, AI agents, and self-hosting.

## Getting Started

New to RefMD? Start here to create an account, back up your recovery key, and connect your devices:

- [Quickstart](getting-started/quickstart.md) — Create your account and write your first note
- [Devices & Recovery](getting-started/devices-and-recovery.md) — Save your recovery key, add a second device, and revoke lost devices
- [Clients](getting-started/clients.md) — Compare the Web app, Desktop app, CLI, and companion browser extension

## User Guides

Everyday workflows for writing, collaborating, and automating your notes:

- [Writing & Search](guides/writing-and-search.md) — Editor modes, Markdown, wiki links, tags, Neovim mode, full-text search, and version history
- [Sharing & Collaboration](guides/sharing-and-collaboration.md) — Workspaces, member roles, cross-server invitations, encrypted share links, and comments
- [Publishing](guides/publishing.md) — Publish notes as public web pages with automatic previews and RSS feeds
- [Plugins & Themes](guides/plugins-and-themes.md) — Built-in plugins (Bases, Canvas, Journal, Slides, Math, Mermaid, PDF, Converter), themes, and languages
- [Git Sync](guides/git-sync.md) — Sync a workspace with a Git repository over HTTPS or SSH
- [Command-Line Client](guides/cli.md) — Read, edit, search, and manage workspaces from the terminal
- [AI Agents (MCP)](guides/ai-agents.md) — Connect Claude, Cursor, ChatGPT, and other MCP tools to approved workspaces

## Self-Hosting

Run RefMD on your own server:

- [Install with Docker Compose](self-hosting/install.md) — Get a server running with HTTPS and verify your first sign-in
- [Configuration](self-hosting/configuration.md) — Authentication providers, email, quotas, and environment variables
- [Storage & Scaling](self-hosting/storage-and-scaling.md) — S3-compatible object storage, multi-node clustering, and metrics
- [Federation](self-hosting/federation.md) — Cross-server invitations, allowlists/denylists, and domain delegation
- [Backup & Upgrade](self-hosting/backup-and-upgrade.md) — Database and attachment backups, upgrades, and operator CLI commands
- [Releases & Verification](self-hosting/releases.md) — Release artifacts, signature verification, and SBOMs

## Developers

Extend RefMD with custom plugins and themes:

- [Plugin Quickstart](developers/plugin-quickstart.md) — Scaffold, build, and install your first WebAssembly plugin
- [Plugin API Reference](developers/plugin-api.md) — Module format, host API, capabilities, views, and templates
- [Themes](developers/themes.md) — Create custom color schemes, stylesheets, and theme packages

## Architecture & Specifications

Technical specifications for contributors and security auditors:

- [Architecture Overview](architecture/overview.md) — System design, technology stack, and dependency policy
- [Requirements](architecture/requirements.md) — Functional, security, accessibility, and localization requirements
- [Sync Protocol](architecture/sync-protocol.md) — Channels, server API, presence, attachments, and quotas
- [Local Storage](architecture/local-storage.md) — On-device encrypted database and search indexing
- [Accessibility](architecture/accessibility.md) — WCAG 2.2 AA evaluation
- [Threat Model](architecture/security/threat-model.md) — Security guarantees, trust boundaries, and non-goals
- [Authorization](architecture/security/authorization.md) — Workspace membership, roles, and verification rules
- [Cryptographic Algorithms](architecture/crypto/algorithms.md) — Post-quantum and symmetric cryptographic primitives
- [Key Hierarchy](architecture/crypto/key-hierarchy.md) — Key derivation, device enrollment, and key rotation
- [Wire Format](architecture/crypto/wire-format.md) — Canonical binary encoding
