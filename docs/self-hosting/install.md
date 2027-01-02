# Install with Docker Compose

This guide takes you from a fresh Linux host to a running, HTTPS-secured RefMD server using Docker Compose.

RefMD servers never hold keys that can decrypt your notes. Even as the server operator, you only store and relay ciphertext ([Threat Model](../architecture/security/threat-model.md)).

## Requirements

- **Docker** and **Docker Compose**
- **PostgreSQL 19+** (included in the Compose file below)
- A **domain name** pointed at your server
- A **TLS 1.3 reverse proxy** with hybrid post-quantum key exchange (`X25519MLKEM768`), which native clients require: **Caddy 2.10+** (Go 1.24+, enabled automatically), **Nginx with OpenSSL 3.5+**, or **Traefik (Go 1.24+)**
- An **SMTP relay** if you want email login codes and email workspace invitations

## 1. Generate secrets

Create a directory for your deployment and generate the required random secrets and ML-DSA-87 OAuth signing key:

```sh
mkdir -p refmd && cd refmd

# Generate 48-byte base64 secrets (run once per secret)
openssl rand -base64 48   # SECRET_KEY_BASE
openssl rand -base64 48   # TOKEN_SIGNING_SECRET
openssl rand -base64 48   # REFMD_OAUTH_REFRESH_SECRET
openssl rand -base64 48   # REFMD_SERVER_KEY_ENCRYPTION_SECRET

# Generate the ML-DSA-87 OAuth signing JWK
docker run --rm ghcr.io/refmdio/refmd:latest /app/bin/refmd eval 'Refmd.Release.gen_oauth_key()'
```

## 2. Create `refmd.env`

Create `refmd.env` and fill in your domain and the secrets you generated above:

```dotenv
PHX_HOST=refmd.example.com
POSTGRES_PASSWORD=replace-with-a-strong-db-password

SECRET_KEY_BASE=replace-with-secret-1
TOKEN_SIGNING_SECRET=replace-with-secret-2
REFMD_OAUTH_REFRESH_SECRET=replace-with-secret-3
REFMD_SERVER_KEY_ENCRYPTION_SECRET=replace-with-secret-4
REFMD_OAUTH_SIGNING_JWK={"kty":"..."}

# Trust the reverse proxy on the local host or Docker bridge
REFMD_TRUSTED_PROXIES=private

# Optional: SMTP for email login codes and invitations
# REFMD_SMTP_RELAY=smtp.example.com
# REFMD_SMTP_PORT=587
# REFMD_SMTP_USERNAME=apikey
# REFMD_SMTP_PASSWORD=replace-me
# REFMD_MAIL_FROM=RefMD <noreply@refmd.example.com>
```

Restrict file permissions:

```sh
chmod 600 refmd.env
```

For all optional environment variables (OIDC, GitHub OAuth, registration modes, quotas, S3 storage), see [Configuration](configuration.md).

## 3. Create `compose.yaml`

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

## 4. Start the stack and check health

```sh
docker compose --env-file refmd.env up -d
```

Verify that PostgreSQL migrations completed and the server responds locally:

```sh
curl -fsS http://127.0.0.1:4000/healthz
curl -fsS http://127.0.0.1:4000/readyz
```

- `/healthz` checks liveness (no database query).
- `/readyz` checks database readiness (`SELECT 1`) and responds only to loopback and private network peers by default (`404` from public IPs).

## 5. Configure your reverse proxy (TLS 1.3)

Put a TLS 1.3 reverse proxy in front of `127.0.0.1:4000` that forwards WebSocket upgrades and preserves `/sw.js` at the root origin (for offline PWA startup).

> **Header size note**: Native, CLI, and federated requests send post-quantum signatures (~10 KiB) in HTTP headers. On Nginx, you must set `large_client_header_buffers 4 32k;`.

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

# Optional separate origin for published pages (`REFMD_PUBLICATION_URL`)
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

## 6. Create your first account

Open `https://refmd.example.com` in your browser, click **Create account**, and save your recovery key.

If you set `REFMD_REGISTRATION=invite_only`, create your first user from the server shell:

```sh
docker compose exec refmd /app/bin/refmd eval 'Refmd.Release.admin()' create-user you@example.com
```

## Next steps

- Configure OIDC, GitHub OAuth, SMTP, and quotas: [Configuration](configuration.md)
- Add S3 attachment storage or multiple nodes: [Storage & Scaling](storage-and-scaling.md)
- Set up backups and upgrades: [Backup & Upgrade](backup-and-upgrade.md)
