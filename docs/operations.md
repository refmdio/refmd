# Operating a Server

This document describes how to run a RefMD server: its components, its
configuration, backups, and upgrades. The server never holds keys that decrypt
protected content, so its operator cannot read workspaces, and losing the
server's data loses ciphertext that clients may still hold locally ([Threat Model](security/threat-model.md), N1).

## 1. Components

| Component | Purpose |
| --- | --- |
| RefMD server | One Elixir release, built by the repository's `Dockerfile`, serving the API, the WebSocket channels, the web client, and published pages on port 4000 |
| PostgreSQL 19 or later | Accounts, logs, keys, and every stored object |
| Attachment storage | A local directory, or an S3-compatible bucket |
| Reverse proxy | Terminates TLS 1.3 with hybrid post-quantum key exchange (X25519MLKEM768), which the native clients require, such as nginx with OpenSSL 3.5 or later or Caddy 2.10 or later, and forwards WebSocket upgrades |
| SMTP relay | Login codes and invitations |

Run the server and PostgreSQL on one host with Docker Compose (`compose.yaml` + `refmd.env` configured per section 2):

```yaml
services:
  migrate:
    image: ${REFMD_IMAGE:-ghcr.io/refmdio/refmd:latest}
    env_file: refmd.env
    environment:
      DATABASE_URL: ecto://refmd:${POSTGRES_PASSWORD:?set POSTGRES_PASSWORD}@postgres/refmd
      PHX_SERVER: "false"
    command: ["/app/bin/refmd", "eval", "Refmd.Release.migrate()"]
    depends_on:
      postgres:
        condition: service_healthy
    restart: "no"

  refmd:
    image: ${REFMD_IMAGE:-ghcr.io/refmdio/refmd:latest}
    env_file: refmd.env
    environment:
      DATABASE_URL: ecto://refmd:${POSTGRES_PASSWORD:?set POSTGRES_PASSWORD}@postgres/refmd
      PHX_SERVER: "true"
    ports:
      - "127.0.0.1:${REFMD_PORT:-4000}:4000"
    volumes:
      - storage:/var/lib/refmd/storage
    depends_on:
      postgres:
        condition: service_healthy
      migrate:
        condition: service_completed_successfully
    healthcheck:
      test: ["CMD", "bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/4000"]
      interval: 10s
      timeout: 5s
      retries: 10
      start_period: 15s
    restart: unless-stopped

  postgres:
    image: postgres:19
    environment:
      POSTGRES_USER: refmd
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD:?set POSTGRES_PASSWORD}
      POSTGRES_DB: refmd
    volumes:
      - postgres:/var/lib/postgresql
    healthcheck:
      test: ["CMD", "pg_isready", "-U", "refmd"]
      interval: 2s
      timeout: 5s
      retries: 30
    restart: unless-stopped

volumes:
  storage:
  postgres:
```

## 2. Configuration

The server reads its configuration from environment variables when it starts.

| Variable | Meaning |
| --- | --- |
| `PHX_SERVER` | Set to `true` (or `1`) to start the HTTP endpoint (set in the container image; omit or set `false` for one-off migration tasks) |
| `REFMD_WEB_CLIENT` | Set to `false` (or `0` / `off`) to disable the browser web client while keeping sign-in, OAuth, API, WebSocket sync, and published pages active for desktop and CLI clients; enabled by default |
| `PHX_HOST` | The public host name |
| `PORT` | The port the server listens on, 4000 by default |
| `DATABASE_URL` | The PostgreSQL connection, `ecto://user:password@host/database` |
| `ECTO_IPV6` | Set to `true` (or `1`) to enable IPv6 socket options for PostgreSQL connections |
| `SECRET_KEY_BASE`, `TOKEN_SIGNING_SECRET`, `REFMD_OAUTH_REFRESH_SECRET` | Random secrets of at least 48 bytes |
| `REFMD_OAUTH_SIGNING_JWK` | The ML-DSA-87 key that signs access tokens, from `bin/refmd eval 'Refmd.Release.gen_oauth_key()'` |
| `REFMD_LOGIN_METHODS` | Enabled login methods, separated by commas: `password`, `email_code`, `oidc`, `github`, `passkey`; `password,email_code,passkey` by default |
| `REFMD_REGISTRATION` | `open`, or `invite_only` to admit only invited addresses |
| `REFMD_OIDC_BASE_URL`, `REFMD_OIDC_CLIENT_ID`, `REFMD_OIDC_CLIENT_SECRET`, `REFMD_OIDC_REDIRECT_URI`, `REFMD_OIDC_NAME` | An OpenID Connect provider, when `oidc` is enabled (`REFMD_OIDC_NAME` is optional custom branding; Google is auto-detected from `accounts.google.com`) |
| `REFMD_OIDC_PROVIDERS` | Optional JSON object mapping additional OIDC provider slugs (e.g. `{"okta": {"client_id": "...", "client_secret": "...", "base_url": "...", "redirect_uri": "...", "name": "Okta"}}`) for multi-provider OIDC sign-in at `/auth/user/<slug>`. Requires `oidc` in `REFMD_LOGIN_METHODS`; slugs `"oidc"` and `"github"` are reserved |
| `REFMD_GITHUB_CLIENT_ID`, `REFMD_GITHUB_CLIENT_SECRET`, `REFMD_GITHUB_REDIRECT_URI` | GitHub OAuth2 application credentials, when `github` is enabled |
| `REFMD_SMTP_RELAY`, `REFMD_SMTP_PORT`, `REFMD_SMTP_USERNAME`, `REFMD_SMTP_PASSWORD` | The SMTP relay; port 587 by default |
| `REFMD_MAIL_FROM` | The sender address of login codes and invitations |
| `REFMD_STORAGE_DIR` | The attachment directory, `/var/lib/refmd/storage` by default |
| `REFMD_S3_ENDPOINT`, `REFMD_S3_BUCKET`, `REFMD_S3_REGION`, `REFMD_S3_PREFIX`, `REFMD_S3_ACCESS_KEY_ID`, `REFMD_S3_SECRET_ACCESS_KEY` | An S3-compatible bucket for attachments, used instead of the directory when `REFMD_S3_BUCKET` is set; the region is `us-east-1` by default |
| `REFMD_PUBLICATION_URL` | Separate origin (ideally a distinct eTLD+1) serving published pages (section 9) |
| `REFMD_ALLOWED_HOSTS` | Optional comma-separated list of additional HTTP `Host` values accepted by `HostGuard` (besides `PHX_HOST` and `REFMD_PUBLICATION_URL`) |
| `REFMD_TRASH_RETENTION_DAYS`, `REFMD_HISTORY_RETENTION_DAYS` | Bounds and default of the retention periods that workspaces choose, as `MIN:MAX:DEFAULT`; `1:365:30` and `1:3650:365` by default |
| `REFMD_WORKSPACE_QUOTA_MB`, `REFMD_ACCOUNT_QUOTA_MB` | Storage quotas per workspace and per account, in mebibytes; unlimited when unset ([Synchronization](sync.md), section 13). Everything stored in a workspace, by any member or guest, counts toward the quota of its attributed owner |
| `REFMD_MAX_ATTACHMENT_MB` | Maximum size of a single attachment in mebibytes; `100` (100 MiB) by default. Advertised to clients via `GET /api/server` (`limits.attachment_bytes`) |
| `REFMD_TRUSTED_PROXIES` | Trusted reverse-proxy CIDRs/IPs or `loopback`/`private` preset for `X-Forwarded-Proto` and `X-Forwarded-For` (fail-closed when unset; section 9) |
| `REFMD_BEHIND_PROXY` | Legacy compatibility flag (`true`/`1`): falls back to the `private` preset when `REFMD_TRUSTED_PROXIES` is unset; prefer `REFMD_TRUSTED_PROXIES` |
| `REFMD_PUBLIC_READYZ` | Set to `true` (or `1`) to expose `GET /readyz` to non-private peers (section 9) |
| `REFMD_METRICS_TOKEN` | Optional bearer token for `GET /metrics` (Prometheus text exposition); when unset, `/metrics` answers only direct, non-proxied loopback requests (requests carrying `X-Forwarded-For` or `Forwarded` receive `404`) |
| `REFMD_RATE_LIMIT_BACKEND` | Set to `postgres` to share rate-limit counters across application nodes via PostgreSQL (`ets` per-node by default) |
| `REFMD_VAPID_PUBLIC_KEY` | Optional base64url VAPID public key (also falls back to `VAPID_PUBLIC_KEY`) enabling Web Push subscription registration (`GET /api/push/vapid-key`, `POST/DELETE /api/push/subscriptions`; subscriptions are stored in-memory per node, max 16 per user) |
| `REFMD_GIT_RELAY_ENABLED`, `REFMD_GIT_RELAY_URL`, `REFMD_GIT_RELAY_ALLOWED_PORTS`, `REFMD_GIT_RELAY_ALLOWED_HOSTS` | Zero-knowledge Git TCP/WebSocket relay for browser Git sync: enabled by default (`false`/`0`/`off` disables), optional external relay URL, allowed destination ports (default `443,22`), and optional hostname allowlist |
| `DNS_CLUSTER_QUERY`, `REFMD_CLUSTER_STRATEGY`, `RELEASE_COOKIE`, `REFMD_NODE_ADDRESS` | Erlang node clustering (section 4) |
| `REFMD_FEDERATION_ENABLED` | Decentralized server-to-server sync and `@handle:server` cross-server invitations; enabled (`true`) by default. Set to `false` (`0` / `off`) to run an isolated single-server instance |
| `REFMD_SERVER_NAME`, `REFMD_FEDERATION_DELEGATE_SERVER` | Logical server name appearing in `@localpart:server_name` handles (defaults to `PHX_HOST`), and optional delegated HTTPS target (`host:port`) advertised at `GET /.well-known/refmd/server` |
| `REFMD_SERVER_KEY_ENCRYPTION_SECRET` | Dedicated secret used to encrypt the server's ML-DSA-87 signing key at rest in PostgreSQL (recommended over the default fallback to `SECRET_KEY_BASE` so rotating `SECRET_KEY_BASE` does not invalidate stored server keys) |
| `REFMD_FEDERATION_ALLOWLIST`, `REFMD_FEDERATION_DENYLIST`, `REFMD_FEDERATION_ALLOWED_CIDRS` | Optional comma-separated peer server allowlist, static denylist (merged with dynamic `admin federation block` entries), and CIDR exceptions for internal split-horizon peer servers |
| `POOL_SIZE` | Database connections, 10 by default |

## 3. Starting and Upgrading

1. Build or pull the image, and fill in the environment.
2. Run the migrations: `bin/refmd eval 'Refmd.Release.migrate()'`.
3. Start the server: `bin/refmd start` (the image's default command).

An upgrade replaces the image and runs the migrations before the new server
starts. Migrations only add to the schema within a major version, so a server
of the previous release keeps working while they run.

Retention runs daily at 03:17 UTC as a background job ([Synchronization](sync.md),
section 8.3).

Sign-in, registration, login codes, token requests, invitations, account
lookups, and guest registration are rate limited per client address (and per
email address for sign-in and email delivery). Counters are kept per node in
ETS by default, or shared across nodes in PostgreSQL when
`REFMD_RATE_LIMIT_BACKEND=postgres`.

## 4. Redundant Configuration

The standard redundant configuration runs:

- two or more application nodes behind a load balancer that forwards
  WebSocket upgrades; connections need no affinity to a node;
- a replicated PostgreSQL cluster with automatic failover, whose primary
  `DATABASE_URL` reaches after a failover, such as a managed service or a
  Patroni cluster behind a virtual address;
- S3-compatible object storage for attachments, shared by every node.

The application nodes form an Erlang cluster, through which they announce
stored objects to each other's connections. Either set `DNS_CLUSTER_QUERY` to a
DNS name that resolves to the addresses of every node (such as a headless
service), or set `REFMD_CLUSTER_STRATEGY=postgres` (or
`DNS_CLUSTER_QUERY=postgres`) to discover peers through PostgreSQL heartbeats
(`Refmd.Cluster.Postgres`, 5-second interval, 30-second TTL) when headless DNS
is unavailable. Set `RELEASE_COOKIE` to the same random secret on every node.
Each node names itself by its address, or by `REFMD_NODE_ADDRESS` when it has
several. When neither `DNS_CLUSTER_QUERY` nor `REFMD_CLUSTER_STRATEGY=postgres`
is set, Erlang distribution is turned off. Allow
the Erlang distribution ports, 4369 and the dynamic range, only between the
nodes. To test a multi-node cluster with Docker Compose (`--scale refmd=2`, paired with a load balancer and `REFMD_S3_*` storage), add:

```yaml
services:
  refmd:
    environment:
      DNS_CLUSTER_QUERY: refmd
      RELEASE_COOKIE: ${RELEASE_COOKIE:?set RELEASE_COOKIE}
    ports: !override
      - "127.0.0.1::4000"
```

Each workspace and account is served by a process on every node that receives
its connections. They order their writes through PostgreSQL, so a node can
fail at any time without losing stored objects. Scheduled cron jobs (such as
daily retention) run once via Oban leader election, while federation outbox
delivery runs concurrently across nodes.

## 5. Backups

Back up PostgreSQL with point-in-time recovery, such as continuous archiving
of its write-ahead log, and the attachment storage, such as bucket versioning
or file system snapshots. Both together restore a consistent state; an
attachment chunk restored without its manifest is deleted after a day.

Backups contain ciphertext, account data, server-visible metadata, and
published pages in plaintext ([Requirements](requirements.md), section 2.7).
Protect them like the database.

## 6. Administration

`bin/refmd eval 'Refmd.Release.admin()' COMMAND` administers a running
deployment's database (`mix refmd.admin COMMAND` in a development checkout),
written `admin COMMAND` below:

| Command | Effect |
| --- | --- |
| `admin users` | Lists users with their state, account, and registration time |
| `admin create-user EMAIL` | Creates a user, also while registration needs an invitation; the user signs in with an email code, a passkey, OpenID Connect, or an operator login code |
| `admin delete-user EMAIL [--force]` | Permanently deletes a user account (requires `--force` when shared workspaces exist) |
| `admin disable EMAIL` | Disables a user: sign-in, sessions, access tokens, and connections are refused |
| `admin enable EMAIL` | Enables a disabled user |
| `admin sign-out EMAIL` | Ends every session and token of a user, for example after a device is lost |
| `admin clear-password EMAIL` | Clears a user's password login method |
| `admin change-email OLD_EMAIL NEW_EMAIL` | Changes a user's email address |
| `admin login-code EMAIL` | Issues a one-time login code (section 7) |
| `admin workspaces [EMAIL]` | Lists workspaces (all, or belonging to one user) |
| `admin delete-workspace WORKSPACE_ID` | Permanently deletes a workspace from the server |
| `admin usage` | Lists the stored bytes of every account and workspace with its creator |
| `admin retention` | Applies retention now instead of at the daily run |
| `admin federation block SERVER [REASON]` | Adds a remote server to the dynamic database-backed blocklist (merged with `REFMD_FEDERATION_DENYLIST` and cached in ETS with 15-second refresh) |
| `admin federation unblock SERVER` | Removes a server from the dynamic blocklist |
| `admin federation blocked` | Lists dynamically blocked remote servers and reasons |

Disabling a user does not remove the user's account or workspaces: other
members keep their access, and the content stays encrypted.

## 7. Account Recovery by the Operator

A user who has lost every login method can be given a one-time login code:

```
bin/refmd eval 'Refmd.Release.admin()' login-code user@example.com
```

The code restores access to the account's login only. Content stays encrypted
under keys that the user's devices or recovery key hold ([Threat Model](security/threat-model.md), C9).

## 8. Web App and Offline Start

The web client can be installed as an app from the browser, including on
phones and tablets, through its web app manifest (`/manifest.webmanifest`).
Its service worker (`/sw.js`) keeps the client's own files, including deep-link
shell fallbacks and Neovim runtime assets, so that the client loads without a
network connection and opens the account held in encrypted browser storage
(OPFS); it never stores API responses or sign-in pages. A reverse proxy
must serve `/sw.js` from the same origin as the client, without rewriting its
path.

## 9. Public HTTP Surface and Reverse Proxy Hardening

When publishing RefMD on a public domain behind a TLS 1.3 post-quantum reverse proxy:

- **Health checks**: `GET /healthz` (liveness, no database query) and
  `GET /readyz` (readiness, `SELECT 1` against PostgreSQL) bypass `HostGuard`
  and HTTPS redirects so container orchestrator probes hitting the Pod IP over
  plain HTTP succeed. `/readyz` responds only to loopback and private network
  peers by default (`404` from public IPs).
- **Trusted proxies**: Set `REFMD_TRUSTED_PROXIES` to the exact CIDR or IP of
  your reverse proxy, or `private` for Docker Compose bridge networks (where
  host proxies arrive via the bridge gateway such as `172.17.0.1`) and
  Kubernetes/cloud ingress, or `loopback` only for same-host native /
  host-network runs. Untrusted peers cannot spoof `X-Forwarded-Proto` or
  `X-Forwarded-For`.
- **Host validation and separate publication origin**: `HostGuard` rejects
  malformed or unrecognized `Host` headers (`421`). When `REFMD_PUBLICATION_URL`
  is set to a different host than `PHX_HOST`, the publication host serves only
  `/p/*`, `/sitemap.xml`, `/robots.txt`, and `/favicon.ico`, while `/p/*` is
  refused on `PHX_HOST`. Serving published pages from a separate origin (ideally
  a distinct eTLD+1) isolates their content and SameSite cookies from the web
  client.
- **Large ML-DSA-87 headers**: Native, CLI, and federated peer requests send
  post-quantum DPoP proofs and S2S signatures (~10 KiB) in HTTP headers. Nginx
  deployments must set `large_client_header_buffers 4 32k;` and
  `client_max_body_size 16m;`.
- **OAuth callback URLs**: Configure external IdP callbacks as
  `https://<PHX_HOST>/auth/user/oidc/callback`,
  `https://<PHX_HOST>/auth/user/<slug>/callback` (for `REFMD_OIDC_PROVIDERS`),
  and `https://<PHX_HOST>/auth/user/github/callback`.
- **Decentralized server-to-server endpoints**: Unless
  `REFMD_FEDERATION_ENABLED=false`, forward `GET /.well-known/refmd/server`,
  `GET /.well-known/refmd/client`, `GET /_refmd/key/v1/server`, and
  `/_refmd/federation/v1/*` unchanged over HTTPS.

### Caddy (2.10+ / Go 1.24+, automatic `X25519MLKEM768`)

```caddyfile
refmd.example.com {
	encode zstd gzip
	reverse_proxy 127.0.0.1:4000 {
		header_up Host {host}
		header_up X-Forwarded-Proto {scheme}
		flush_interval -1
	}
}

# Optional separate publication origin (`REFMD_PUBLICATION_URL`)
pages.refmd.example.com {
	encode zstd gzip
	@published path /p/* /sitemap.xml /robots.txt /favicon.ico
	handle @published {
		reverse_proxy 127.0.0.1:4000 {
			header_up Host {host}
			header_up X-Forwarded-Proto {scheme}
		}
	}
	handle {
		respond "Not found" 404
	}
}
```

### Nginx (with OpenSSL 3.5+)

```nginx
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      '';
}

upstream refmd_upstream {
    server 127.0.0.1:4000;
    keepalive 32;
}

server {
    listen 443 ssl;
    listen [::]:443 ssl;
    http2 on;
    server_name refmd.example.com;

    ssl_certificate     /etc/letsencrypt/live/refmd.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/refmd.example.com/privkey.pem;
    ssl_protocols       TLSv1.3;
    ssl_ecdh_curve      X25519MLKEM768:SecP256r1MLKEM768:X25519;

    large_client_header_buffers 4 32k;
    client_max_body_size 16m;

    location / {
        proxy_pass http://refmd_upstream; # no trailing slash
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
        proxy_buffering off;
    }
}
```

### Traefik (dynamic file provider, Go 1.24+)

```yaml
http:
  routers:
    refmd-app:
      rule: "Host(`refmd.example.com`)"
      entryPoints: [websecure]
      tls: { certResolver: letsencrypt, options: refmd-tls13 }
      service: refmd
  services:
    refmd:
      loadBalancer:
        passHostHeader: true
        servers:
          - url: "http://127.0.0.1:4000"
tls:
  options:
    refmd-tls13:
      minVersion: VersionTLS13
```
