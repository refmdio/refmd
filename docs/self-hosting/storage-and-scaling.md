# Storage & Scaling

Single-host deployments store attachments on local disk (`REFMD_STORAGE_DIR`). When running multiple RefMD nodes for high availability, switch attachment storage to an S3-compatible bucket and connect nodes into an Erlang cluster.

## S3-compatible attachment storage

Set `REFMD_S3_BUCKET` and its companion variables in `refmd.env`:

```dotenv
REFMD_S3_ENDPOINT=https://s3.example.com
REFMD_S3_BUCKET=refmd-attachments
REFMD_S3_REGION=us-east-1
REFMD_S3_PREFIX=prod/
REFMD_S3_ACCESS_KEY_ID=...
REFMD_S3_SECRET_ACCESS_KEY=...
```

When `REFMD_S3_BUCKET` is set, all encrypted attachment chunks are stored in the bucket instead of `REFMD_STORAGE_DIR`.

## Redundant multi-node architecture

A standard high-availability deployment consists of:

- **Two or more RefMD application nodes** behind a load balancer that forwards WebSocket upgrades (sticky sessions are not required).
- **A replicated PostgreSQL 19+ cluster** with automatic failover reachable via `DATABASE_URL` (such as a managed PostgreSQL service or Patroni behind a virtual address).
- **Shared S3-compatible object storage** for attachments.
- **Shared rate limiting** via `REFMD_RATE_LIMIT_BACKEND=postgres`.

## Enabling Erlang clustering

Application nodes form an Erlang cluster so stored objects are broadcast to connected clients across every node.

| Variable | Meaning |
| --- | --- |
| `RELEASE_COOKIE` | Shared random secret identical on every node |
| `DNS_CLUSTER_QUERY` | DNS name resolving to all node addresses (such as a Kubernetes headless service or Docker Compose service name) |
| `REFMD_CLUSTER_STRATEGY` | Set to `postgres` (or set `DNS_CLUSTER_QUERY=postgres`) to discover peers through PostgreSQL heartbeats (5-second interval, 30-second TTL) when headless DNS is unavailable |
| `REFMD_NODE_ADDRESS` | Explicit node address when a host has multiple network interfaces |

When neither `DNS_CLUSTER_QUERY` nor `REFMD_CLUSTER_STRATEGY=postgres` is set, Erlang distribution is disabled. Restrict Erlang distribution ports (`4369` and the dynamic range) to private traffic between application nodes only.

### Testing a 2-node cluster with Docker Compose

Pair `--scale refmd=2` with a load balancer and `REFMD_S3_*` storage, adding:

```yaml
services:
  refmd:
    environment:
      DNS_CLUSTER_QUERY: refmd
      RELEASE_COOKIE: ${RELEASE_COOKIE:?set RELEASE_COOKIE}
      REFMD_RATE_LIMIT_BACKEND: postgres
    ports: !override
      - "127.0.0.1::4000"
```

### Failure behavior and background jobs

- Each workspace and account is served on every node that receives connections, with writes ordered through PostgreSQL—a node can fail at any time without losing stored objects.
- Scheduled cron jobs (such as daily retention at `03:17 UTC`) run once across the cluster via Oban leader election, while federation outbox delivery runs concurrently across nodes.

## Prometheus metrics

`GET /metrics` exposes Prometheus text metrics:

- Without `REFMD_METRICS_TOKEN`, `/metrics` responds only to direct, non-proxied loopback requests (`404` if `X-Forwarded-For` or `Forwarded` is present).
- Set `REFMD_METRICS_TOKEN` to scrape `/metrics` remotely with `Authorization: Bearer <token>`.
