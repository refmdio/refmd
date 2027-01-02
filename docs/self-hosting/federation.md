# Federation

RefMD servers can collaborate directly with other RefMD servers without a central authority. Users on different servers invite each other to encrypted workspaces using `@handle:server` addresses.

Federation is **enabled by default**. Set `REFMD_FEDERATION_ENABLED=false` (or `0` / `off`) to run a completely isolated single-server instance.

## Configuration

| Variable | Meaning |
| --- | --- |
| `REFMD_FEDERATION_ENABLED` | Enable decentralized server-to-server sync and `@handle:server` invitations (`true` by default) |
| `REFMD_SERVER_NAME` | Logical server domain appearing in `@localpart:server_name` handles (defaults to `PHX_HOST`) |
| `REFMD_FEDERATION_DELEGATE_SERVER` | Optional delegated HTTPS target (`host:port`) advertised at `GET /.well-known/refmd/server` when the logical server name differs from the host running RefMD |
| `REFMD_SERVER_KEY_ENCRYPTION_SECRET` | Dedicated secret encrypting the server's ML-DSA-87 signing key at rest in PostgreSQL |
| `REFMD_FEDERATION_ALLOWLIST` | Optional comma-separated list of peer servers allowed to federate (when set, all other peers are rejected) |
| `REFMD_FEDERATION_DENYLIST` | Optional comma-separated static list of blocked peer servers (merged with dynamic `admin federation block` entries) |
| `REFMD_FEDERATION_ALLOWED_CIDRS` | Optional comma-separated CIDR exceptions for internal split-horizon peer servers |

## Reverse proxy endpoints

When federation is enabled, ensure your reverse proxy forwards these endpoints unchanged over HTTPS (and allows ~10 KiB headers for post-quantum server-to-server signatures):

- `GET /.well-known/refmd/server`
- `GET /.well-known/refmd/client`
- `GET /_refmd/key/v1/server`
- `/_refmd/federation/v1/*`

## Managing peer servers (dynamic blocklist)

You can block or unblock remote servers without restarting RefMD:

```sh
# Block a remote server with an optional reason
docker compose exec refmd /app/bin/refmd eval 'Refmd.Release.admin()' federation block spam.example "abuse"

# List dynamically blocked servers
docker compose exec refmd /app/bin/refmd eval 'Refmd.Release.admin()' federation blocked

# Remove a server from the blocklist
docker compose exec refmd /app/bin/refmd eval 'Refmd.Release.admin()' federation unblock spam.example
```

Dynamic blocks are stored in PostgreSQL, merged with `REFMD_FEDERATION_DENYLIST`, and refreshed in memory every 15 seconds.
