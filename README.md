# RefMD

RefMD is an end-to-end encrypted, collaborative Markdown editor for desktop
and the web. Documents, titles, folders, comments, and history are encrypted
on the device with post-quantum cryptography, so the server stores and relays
data it cannot read.

RefMD is under active development and is not ready for use.

## Documentation

- [Requirements](docs/requirements.md)
- [Technology](docs/technology.md)
- [Threat model](docs/security/threat-model.md)
- [Authorization](docs/security/authorization.md)
- [Cryptographic algorithms](docs/crypto/algorithms.md)
- [Key hierarchy](docs/crypto/key-hierarchy.md)
- [Wire format](docs/crypto/wire-format.md)
- [Synchronization](docs/sync.md)
- [Local storage](docs/storage.md)
- [Plugins](docs/plugins.md)
- [Themes](docs/themes.md)
- [Git synchronization plugin](docs/plugins/git.md)
- [Journal plugin](docs/plugins/journal.md)
- [Command-line client](docs/cli.md)
- [Model Context Protocol server](docs/mcp.md)
- [Operating a server](docs/operations.md)
- [Releases](docs/release.md)

## Development

Requirements:

- Elixir 1.20 on Erlang/OTP 29
- Rust through rustup; the pinned release in `rust-toolchain.toml` is
  installed on first use
- Docker, or PostgreSQL 19

Start PostgreSQL, set up the project, then start the server:

```sh
docker compose up -d --wait
mix setup
mix phx.server
```

Open <http://localhost:4000> for the web client. Run the desktop client with:

```sh
mix rekindle.dev desktop
```

Build the official plugins, which the desktop client bundles:

```sh
(cd plugins && cargo build --release --target wasm32-unknown-unknown)
```

Run the tests and checks:

```sh
mix test
mix precommit
```

## License

RefMD is licensed under either of

- [Apache License, Version 2.0](LICENSE-APACHE), or
- [MIT license](LICENSE-MIT)

at your option.
