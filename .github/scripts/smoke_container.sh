#!/usr/bin/env bash
set -euo pipefail

image="${1:?usage: smoke_container.sh <image>}"
work_dir="$(mktemp -d)"
cleanup() {
  docker compose -f "$work_dir/compose.yaml" down -v >/dev/null 2>&1 || true
  rm -rf "$work_dir"
}
trap cleanup EXIT

jwk="$(docker run --rm "$image" /app/bin/refmd eval 'Refmd.Release.gen_oauth_key()' | grep '^{' | tail -n 1)"

cat > "$work_dir/refmd.env" <<EOF
PHX_HOST=localhost
SECRET_KEY_BASE=$(openssl rand -hex 48)
TOKEN_SIGNING_SECRET=$(openssl rand -hex 48)
REFMD_OAUTH_REFRESH_SECRET=$(openssl rand -hex 48)
REFMD_OAUTH_SIGNING_JWK=$jwk
EOF

cat > "$work_dir/compose.yaml" <<EOF
services:
  postgres:
    image: postgres:19
    environment:
      POSTGRES_USER: refmd
      POSTGRES_PASSWORD: ci-only-password
      POSTGRES_DB: refmd
    healthcheck:
      test: ["CMD", "pg_isready", "-U", "refmd"]
      interval: 2s
      timeout: 5s
      retries: 30
  migrate:
    image: $image
    env_file: refmd.env
    environment:
      DATABASE_URL: ecto://refmd:ci-only-password@postgres/refmd
      PHX_SERVER: "false"
    command: ["/app/bin/refmd", "eval", "Refmd.Release.migrate()"]
    depends_on:
      postgres:
        condition: service_healthy
    restart: "no"
  refmd:
    image: $image
    env_file: refmd.env
    environment:
      DATABASE_URL: ecto://refmd:ci-only-password@postgres/refmd
      PHX_SERVER: "true"
    ports:
      - "127.0.0.1:4000:4000"
    depends_on:
      postgres:
        condition: service_healthy
      migrate:
        condition: service_completed_successfully
    healthcheck:
      test: ["CMD", "bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/4000"]
      interval: 2s
      timeout: 5s
      retries: 30
EOF

docker compose -f "$work_dir/compose.yaml" up -d --no-build --wait refmd
curl -fsS -o /dev/null http://127.0.0.1:4000/login
test "$(curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:4000/api/socket-token)" = "401"
docker compose -f "$work_dir/compose.yaml" run --rm --no-deps refmd /app/bin/refmd eval 'Refmd.Release.admin()' users
