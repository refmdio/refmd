# Operating a Server

This document describes how to run a RefMD server: its components, its
configuration, backups, and upgrades. The server never holds keys that decrypt
protected content, so its operator cannot read workspaces, and losing the
server's data loses ciphertext that clients may still hold locally (threat
model, N1).

## 1. Components

| Component | Purpose |
| --- | --- |
| RefMD server | One Elixir release, built by the repository's `Dockerfile`, serving the API, the WebSocket channels, the web client, and published pages on port 4000 |
| PostgreSQL 19 or later | Accounts, logs, keys, and every stored object |
| Attachment storage | A local directory, or an S3-compatible bucket |
| Reverse proxy | Terminates TLS 1.3 with hybrid post-quantum key exchange (X25519MLKEM768), which the native clients require, such as nginx with OpenSSL 3.5 or later or Caddy 2.10 or later, and forwards WebSocket upgrades |
| SMTP relay | Login codes and invitations |

`deploy/compose.yaml` runs the server and PostgreSQL on one host, with
`deploy/refmd.env.example` as the template of its configuration.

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
| `REFMD_OIDC_PROVIDERS` | Optional JSON object mapping additional OIDC provider slugs (e.g. `{"okta": {"client_id": "...", "client_secret": "...", "base_url": "...", "redirect_uri": "...", "name": "Okta"}}`) for multi-provider OIDC sign-in at `/auth/user/<slug>` |
| `REFMD_GITHUB_CLIENT_ID`, `REFMD_GITHUB_CLIENT_SECRET`, `REFMD_GITHUB_REDIRECT_URI` | GitHub OAuth2 application credentials, when `github` is enabled |
| `REFMD_SMTP_RELAY`, `REFMD_SMTP_PORT`, `REFMD_SMTP_USERNAME`, `REFMD_SMTP_PASSWORD` | The SMTP relay; port 587 by default |
| `REFMD_MAIL_FROM` | The sender address of login codes and invitations |
| `REFMD_STORAGE_DIR` | The attachment directory, `/var/lib/refmd/storage` by default |
| `REFMD_S3_ENDPOINT`, `REFMD_S3_BUCKET`, `REFMD_S3_REGION`, `REFMD_S3_PREFIX`, `REFMD_S3_ACCESS_KEY_ID`, `REFMD_S3_SECRET_ACCESS_KEY` | An S3-compatible bucket for attachments, used instead of the directory when `REFMD_S3_BUCKET` is set; the region is `us-east-1` by default |
| `REFMD_PUBLICATION_URL` | A separate origin (ideally a separate site / eTLD+1), such as `https://pages.example.net`, from which published pages are served; it must reach the same server. When set to a host distinct from `PHX_HOST`, `HostGuard` restricts that host to `/p/*`, `/sitemap.xml`, `/robots.txt`, and `/favicon.ico` and refuses `/p/*` on `PHX_HOST` |
| `REFMD_ALLOWED_HOSTS` | Optional comma-separated list of additional HTTP `Host` values accepted by `HostGuard` (besides `PHX_HOST` and `REFMD_PUBLICATION_URL`) |
| `REFMD_TRASH_RETENTION_DAYS`, `REFMD_HISTORY_RETENTION_DAYS` | Bounds and default of the retention periods that workspaces choose, as `MIN:MAX:DEFAULT`; `1:365:30` and `1:3650:365` by default |
| `REFMD_WORKSPACE_QUOTA_MB`, `REFMD_ACCOUNT_QUOTA_MB` | Storage quotas per workspace and per account, in mebibytes; unlimited when unset (synchronization, section 13). Everything stored in a workspace, by any member or guest, counts toward the quota of the account that created it |
| `REFMD_MAX_ATTACHMENT_MB` | Maximum size of a single attachment in mebibytes; `100` (100 MiB) by default. Advertised to clients via `GET /api/server` (`limits.attachment_bytes`) |
| `REFMD_TRUSTED_PROXIES` | Comma-separated CIDR blocks or IPs of reverse proxies trusted to supply `X-Forwarded-Proto` and `X-Forwarded-For` (fail-closed when unset; supports `loopback` and `private` presets). Governs SSL detection, rate limiting, and OAuth/DPoP transport checks uniformly |
| `REFMD_BEHIND_PROXY` | Legacy compatibility flag (`true`/`1`): when `REFMD_TRUSTED_PROXIES` is unset, falls back to the `private` CIDR preset (loopback + RFC 1918 / RFC 6598 / RFC 4193) rather than trusting public IPs. Prefer setting `REFMD_TRUSTED_PROXIES` explicitly |
| `REFMD_PUBLIC_READYZ` | Set to `true` (or `1`) to expose `GET /readyz` to non-private peers (by default `/readyz` answers only loopback and private network probes) |
| `REFMD_METRICS_TOKEN` | Optional bearer token for `GET /metrics` (Prometheus text exposition); when unset, `/metrics` answers only loopback requests |
| `REFMD_RATE_LIMIT_BACKEND` | Set to `postgres` to share rate-limit counters across application nodes via PostgreSQL (`ets` per-node by default) |
| `REFMD_VAPID_PUBLIC_KEY` | Optional base64url VAPID public key enabling Web Push subscription registration (`GET /api/push/vapid-key`, `POST/DELETE /api/push/subscriptions`) |
| `DNS_CLUSTER_QUERY`, `REFMD_CLUSTER_STRATEGY`, `RELEASE_COOKIE`, `REFMD_NODE_ADDRESS` | Clustering of application nodes (section 4); set `REFMD_CLUSTER_STRATEGY=postgres` (or `DNS_CLUSTER_QUERY=postgres`) when headless DNS is unavailable |
| `REFMD_FEDERATION_ENABLED` | Decentralized server-to-server sync and `@handle:server` cross-server invitations; enabled (`true`) by default. Set to `false` (`0` / `off`) to run an isolated single-server instance |
| `REFMD_SERVER_NAME`, `REFMD_FEDERATION_DELEGATE_SERVER` | Logical server name appearing in `@localpart:server_name` handles (defaults to `PHX_HOST`), and optional delegated HTTPS target (`host:port`) advertised at `GET /.well-known/refmd/server` |
| `REFMD_SERVER_KEY_ENCRYPTION_SECRET` | Dedicated secret used to encrypt the server's ML-DSA-87 signing key at rest in PostgreSQL (recommended over the default fallback to `SECRET_KEY_BASE` so rotating `SECRET_KEY_BASE` does not invalidate stored server keys) |
| `REFMD_FEDERATION_ALLOWLIST`, `REFMD_FEDERATION_DENYLIST`, `REFMD_FEDERATION_ALLOWED_CIDRS` | Optional comma-separated peer server allowlist, denylist, and CIDR exceptions for internal split-horizon peer servers |
| `POOL_SIZE` | Database connections, 10 by default |

Serving published pages from a separate origin keeps their content away from
the origin of the web client, even though they run no scripts.

## 3. Starting and Upgrading

1. Build or pull the image, and fill in the environment.
2. Run the migrations: `bin/refmd eval 'Refmd.Release.migrate()'`.
3. Start the server: `bin/refmd start` (the image's default command).

An upgrade replaces the image and runs the migrations before the new server
starts. Migrations only add to the schema within a major version, so a server
of the previous release keeps working while they run.

When upgrading from a pre-decentralized release, decentralized server-to-server
sync is enabled by default (set `REFMD_FEDERATION_ENABLED=false` to disable it).
Existing legacy workspaces are rebuilt automatically the next time an owner
opens the web app or an updated desktop client, preserving documents, folders,
attachments, comments, trash states, members, roles, Git Sync configuration, and
restricted-device scopes; legacy share-link URLs are invalidated and must be
re-issued. Once a user sets a handle (`@name:domain`) in account settings or
initial setup, cross-server invitations work immediately.

Retention runs daily at 03:17 UTC as a background job (synchronization,
section 8.3).

Sign-in, registration, login codes, token requests, invitations, account
lookups, and guest registration are rate limited per client address (and per
email address for sign-in and email delivery). The counters are kept in memory
on each node, so with several nodes each limit applies per node.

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
nodes. `deploy/compose.cluster.yaml` runs a cluster of nodes on one host as an
example.

Each workspace and account is served by a process on every node that receives
its connections. They order their writes through PostgreSQL, so a node can
fail at any time without losing stored objects. Background jobs run on one
node at a time.

## 5. Backups

Back up PostgreSQL with point-in-time recovery, such as continuous archiving
of its write-ahead log, and the attachment storage, such as bucket versioning
or file system snapshots. Both together restore a consistent state; an
attachment chunk restored without its manifest is deleted after a day.

Backups contain ciphertext, account data, server-visible metadata, and
published pages in plaintext (requirements, section 2.7). Protect them like
the database.

## 6. Administration

`bin/refmd eval 'Refmd.Release.admin()' COMMAND` administers a running
deployment's database (`mix refmd.admin COMMAND` in a development checkout),
written `admin COMMAND` below:

| Command | Effect |
| --- | --- |
| `admin users` | Lists users with their state, account, and registration time |
| `admin create-user EMAIL` | Creates a user, also while registration needs an invitation; the user signs in with an email code, a passkey, OpenID Connect, or an operator login code |
| `admin disable EMAIL` | Disables a user: sign-in, sessions, access tokens, and connections are refused |
| `admin enable EMAIL` | Enables a disabled user |
| `admin sign-out EMAIL` | Ends every session and token of a user, for example after a device is lost |
| `admin login-code EMAIL` | Issues a one-time login code (section 7) |
| `admin usage` | Lists the stored bytes of every account and workspace with its creator |
| `admin retention` | Applies retention now instead of at the daily run |

Disabling a user does not remove the user's account or workspaces: other
members keep their access, and the content stays encrypted.

## 7. Account Recovery by the Operator

A user who has lost every login method can be given a one-time login code:

```
bin/refmd eval 'Refmd.Release.admin()' login-code user@example.com
```

The code restores access to the account's login only. Content stays encrypted
under keys that the user's devices or recovery key hold (threat model, C9).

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

Ready-to-adapt reverse proxy templates live under `deploy/proxy/` (`Caddyfile`,
`nginx.conf`, and `traefik.yaml`). When publishing RefMD on a public domain:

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
  `/p/*`, `/robots.txt`, and `/favicon.ico`, while `/p/*` is refused on
  `PHX_HOST`. Use a separate eTLD+1 domain for `REFMD_PUBLICATION_URL` when you
  want a separate browser SameSite cookie boundary.
- **Large ML-DSA-87 headers**: Native and CLI clients send post-quantum DPoP
  proofs (~10 KiB) in HTTP headers. Nginx deployments must set
  `large_client_header_buffers 4 32k;` and `client_max_body_size 16m;`.
- **OAuth callback URLs**: Configure external IdP callbacks as
  `https://<PHX_HOST>/auth/user/oidc/callback` and
  `https://<PHX_HOST>/auth/user/github/callback`.
- **Decentralized server-to-server endpoints**: Unless `REFMD_FEDERATION_ENABLED=false`,
  peer servers contact `GET /.well-known/refmd/server`,
  `GET /_refmd/key/v1/server`, and `/_refmd/federation/v1/*` over HTTPS. Ensure
  your reverse proxy forwards these paths unchanged and keeps generous header
  limits for ML-DSA-87 signatures (`large_client_header_buffers 4 32k;` in
  Nginx).
