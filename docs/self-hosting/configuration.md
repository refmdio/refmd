# Server Configuration

RefMD reads its configuration from environment variables at startup.

## Core & database

| Variable | Meaning |
| --- | --- |
| `PHX_SERVER` | Set to `true` (or `1`) to start the HTTP endpoint (set in the container image; set `false` for one-off migration tasks) |
| `PHX_HOST` | The public host name (for example, `refmd.example.com`) |
| `PORT` | HTTP listen port (`4000` by default) |
| `DATABASE_URL` | PostgreSQL connection URL (`ecto://user:password@host/database`) |
| `ECTO_IPV6` | Set to `true` (or `1`) to enable IPv6 socket options for PostgreSQL connections |
| `POOL_SIZE` | Database connection pool size (`10` by default) |
| `REFMD_WEB_CLIENT` | Set to `false` (or `0` / `off`) to disable the browser web client while keeping sign-in, OAuth, API, WebSocket sync, and published pages active for desktop and CLI clients; enabled by default |

## Secrets

| Variable | Meaning |
| --- | --- |
| `SECRET_KEY_BASE`, `TOKEN_SIGNING_SECRET`, `REFMD_OAUTH_REFRESH_SECRET` | Random secrets of at least 48 bytes |
| `REFMD_OAUTH_SIGNING_JWK` | ML-DSA-87 key that signs access tokens, generated with `bin/refmd eval 'Refmd.Release.gen_oauth_key()'` |
| `REFMD_SERVER_KEY_ENCRYPTION_SECRET` | Dedicated secret used to encrypt the server's ML-DSA-87 signing key at rest in PostgreSQL (recommended over the default fallback to `SECRET_KEY_BASE` so rotating `SECRET_KEY_BASE` does not invalidate stored server keys) |

## Authentication & email

| Variable | Meaning |
| --- | --- |
| `REFMD_LOGIN_METHODS` | Comma-separated enabled login methods: `password`, `email_code`, `oidc`, `github`, `passkey` (`password,email_code,passkey` by default) |
| `REFMD_REGISTRATION` | `open`, or `invite_only` to admit only invited addresses |
| `REFMD_OIDC_BASE_URL`, `REFMD_OIDC_CLIENT_ID`, `REFMD_OIDC_CLIENT_SECRET`, `REFMD_OIDC_REDIRECT_URI`, `REFMD_OIDC_NAME` | OpenID Connect provider settings when `oidc` is enabled (`REFMD_OIDC_NAME` sets custom button text; Google is auto-detected from `accounts.google.com`) |
| `REFMD_OIDC_PROVIDERS` | Optional JSON object mapping additional OIDC provider slugs (for example, `{"okta": {"client_id": "...", "client_secret": "...", "base_url": "...", "redirect_uri": "...", "name": "Okta"}}`) for multi-provider sign-in at `/auth/user/<slug>`. Requires `oidc` in `REFMD_LOGIN_METHODS`; slugs `"oidc"` and `"github"` are reserved |
| `REFMD_GITHUB_CLIENT_ID`, `REFMD_GITHUB_CLIENT_SECRET`, `REFMD_GITHUB_REDIRECT_URI` | GitHub OAuth2 application credentials when `github` is enabled |
| `REFMD_SMTP_RELAY`, `REFMD_SMTP_PORT`, `REFMD_SMTP_USERNAME`, `REFMD_SMTP_PASSWORD` | SMTP relay settings (`587` by default) |
| `REFMD_MAIL_FROM` | Sender address for login codes and invitations |

Configure external OAuth callback URLs at your identity provider as:

- `https://<PHX_HOST>/auth/user/oidc/callback`
- `https://<PHX_HOST>/auth/user/<slug>/callback` (for `REFMD_OIDC_PROVIDERS`)
- `https://<PHX_HOST>/auth/user/github/callback`

## Storage, retention, and quotas

| Variable | Meaning |
| --- | --- |
| `REFMD_STORAGE_DIR` | Local attachment directory (`/var/lib/refmd/storage` by default) |
| `REFMD_S3_ENDPOINT`, `REFMD_S3_BUCKET`, `REFMD_S3_REGION`, `REFMD_S3_PREFIX`, `REFMD_S3_ACCESS_KEY_ID`, `REFMD_S3_SECRET_ACCESS_KEY` | S3-compatible bucket for attachments, used instead of `REFMD_STORAGE_DIR` when `REFMD_S3_BUCKET` is set (`us-east-1` by default) |
| `REFMD_TRASH_RETENTION_DAYS`, `REFMD_HISTORY_RETENTION_DAYS` | Bounds and default of workspace retention periods as `MIN:MAX:DEFAULT` (`1:365:30` and `1:3650:365` by default) |
| `REFMD_WORKSPACE_QUOTA_MB`, `REFMD_ACCOUNT_QUOTA_MB` | Storage quotas per workspace and per account in MiB; unlimited when unset ([Sync Protocol](../architecture/sync-protocol.md), section 13) |
| `REFMD_MAX_ATTACHMENT_MB` | Maximum size of a single attachment in MiB (`100` by default; advertised via `GET /api/server`) |

## Reverse proxy, published pages, and security

| Variable | Meaning |
| --- | --- |
| `REFMD_TRUSTED_PROXIES` | Trusted reverse-proxy CIDRs/IPs, or `loopback` / `private` preset for `X-Forwarded-Proto` and `X-Forwarded-For` (fail-closed when unset) |
| `REFMD_BEHIND_PROXY` | Legacy compatibility flag (`true`/`1`); falls back to `private` when `REFMD_TRUSTED_PROXIES` is unset. Prefer `REFMD_TRUSTED_PROXIES` |
| `REFMD_PUBLICATION_URL` | Separate origin (ideally a separate registrable domain, such as `refmd-pages.example`) serving published pages (`/p/*`, `/sitemap.xml`, `/robots.txt`, `/favicon.ico`), isolating published content and cookies from `PHX_HOST` |
| `REFMD_ALLOWED_HOSTS` | Optional comma-separated list of additional HTTP `Host` values accepted by HTTP `Host` header validation (besides `PHX_HOST` and `REFMD_PUBLICATION_URL`) |
| `REFMD_PUBLIC_READYZ` | Set to `true` (or `1`) to expose `GET /readyz` to non-private peers |
| `REFMD_METRICS_TOKEN` | Optional bearer token for `GET /metrics` (Prometheus exposition); when unset, `/metrics` answers only direct, non-proxied loopback requests |
| `REFMD_RATE_LIMIT_BACKEND` | Set to `postgres` to share rate-limit counters across application nodes via PostgreSQL (`ets` per-node by default) |

- **Host validation**: HTTP `Host` header validation rejects unrecognized or malformed `Host` headers with `421`. When `REFMD_PUBLICATION_URL` uses a different host from `PHX_HOST`, `/p/*` is refused on `PHX_HOST` and served exclusively on the publication host.
- **Rate limiting**: Sign-in, registration, login codes, token requests, invitations, account lookups, and guest registration are rate limited per client address (and per email address for sign-in and email delivery).

## Optional browser features (Web Push, Git relay, offline PWA)

| Variable | Meaning |
| --- | --- |
| `REFMD_VAPID_PUBLIC_KEY`, `REFMD_VAPID_PRIVATE_KEY`, `REFMD_VAPID_SUBJECT` | Optional VAPID key pair and contact subject (for example, `mailto:ops@refmd.example.com`; also reads `VAPID_PUBLIC_KEY`, `VAPID_PRIVATE_KEY`, `VAPID_SUBJECT`) enabling Web Push subscription registration (`GET /api/push/vapid-key`, `POST/DELETE /api/push/subscriptions`; stored in memory per node, max 16 per user) |
| `REFMD_GIT_RELAY_ENABLED`, `REFMD_GIT_RELAY_URL`, `REFMD_GIT_RELAY_ALLOWED_PORTS`, `REFMD_GIT_RELAY_ALLOWED_HOSTS` | Zero-knowledge Git TCP/WebSocket relay for browser Git sync: enabled by default (`false`/`0`/`off` disables), optional external relay URL, allowed destination ports (default `443,22`), and optional hostname allowlist |

The web client can be installed as a PWA (`/manifest.webmanifest`). Its service worker (`/sw.js`) caches only the client's own static assets (never API responses or sign-in pages) so the app launches offline against local browser storage. Your reverse proxy must serve `/sw.js` from the same origin without rewriting its path.
