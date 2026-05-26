---
title: 'Docker'
description: 'Run llmrails with Docker Compose. The official image, persistent etcd volume, env-var overrides, and graceful upgrades.'
---

The fastest way to run llmrails. Pull the official image, point it at an etcd container, expose ports 3000 + 3001. Hot-reloadable config means you almost never need to restart.

## Minimum compose file

```yaml
version: '3'

services:
  etcd:
    image: bitnami/etcd:3.5
    environment:
      ALLOW_NONE_AUTHENTICATION: 'yes'
      ETCD_ADVERTISE_CLIENT_URLS: 'http://etcd:2379'
    volumes:
      - etcd-data:/bitnami/etcd
    ports:
      - "2379:2379"

  llmrails:
    image: llmrails/llmrails:latest
    environment:
      LLMRAILS_DEPLOYMENT_ETCD_HOST: http://etcd:2379
      LLMRAILS_ADMIN_KEY: ${LLMRAILS_ADMIN_KEY:-change-me-in-prod}
    ports:
      - "3000:3000"   # Proxy API
      - "3001:3001"   # Admin API + UI
    depends_on:
      - etcd

volumes:
  etcd-data:
```

`docker compose up -d` and you're running. Visit `http://localhost:3001/ui/` for the dashboard, hit `http://localhost:3000/v1/chat/completions` for the OpenAI-compatible endpoint.

The `quickstart/docker-compose.yaml` in the repo is a slightly fancier version of this — it generates a random admin key on first run and prints the connection details.

## Image variants

| Tag | What |
| :--- | :--- |
| `llmrails/llmrails:latest` | Latest stable release. Auto-built on every tag. |
| `llmrails/llmrails:vX.Y.Z` | Pinned semver release. Pin this in production. |
| `llmrails/llmrails:main` | Bleeding edge (HEAD of `main`). Don't run in production. |

All images are multi-arch (amd64 + arm64), distroless-based, ~80 MiB compressed.

## Mount a config file

For anything beyond the simplest case, mount a config.yaml:

```yaml
services:
  llmrails:
    image: llmrails/llmrails:latest
    volumes:
      - ./config.yaml:/etc/llmrails/config.yaml:ro
    command: ["llmrails", "--config", "/etc/llmrails/config.yaml"]
```

See [Configuration Reference](../reference/configuration.md) for the full schema.

## Environment-only mode

Every config knob has a matching env var (`LLMRAILS_<UPPERCASE_SNAKE>`):

```yaml
services:
  llmrails:
    image: llmrails/llmrails:latest
    environment:
      LLMRAILS_DEPLOYMENT_ETCD_HOST: http://etcd-0:2379,http://etcd-1:2379,http://etcd-2:2379
      LLMRAILS_DEPLOYMENT_ETCD_PREFIX: /llmrails
      LLMRAILS_SERVER_PROXY_LISTEN: 0.0.0.0:3000
      LLMRAILS_SERVER_ADMIN_LISTEN: 0.0.0.0:3001
      LLMRAILS_ADMIN_KEY: ${LLMRAILS_ADMIN_KEY}
      LLMRAILS_OBSERVABILITY_OTEL_ENDPOINT: http://otel-collector:4317
      RUST_LOG: llmrails=info
```

Full list: [Environment Variables](../reference/environment-variables.md).

## Persistence

| Data | Storage | Survives `docker compose down`? |
| :--- | :--- | :--- |
| Models, API keys, Routes, etc. | etcd | Yes, if etcd has a volume. |
| Audit log | etcd | Yes. |
| Spend buckets | etcd | Yes. |
| Event log | In-memory ring | **No.** Ship to a sink (Loki / Splunk / webhook) for retention. |
| Activity log (MCP) | In-memory ring | **No.** Same. |

The compose file above mounts `etcd-data` — without it, every restart resets your config.

## Health checks

llmrails exposes two probe endpoints on the **proxy** port (3000), both unauthenticated:

- `GET /healthz` — **liveness.** Always `200 OK` while the HTTP handler is running.
- `GET /readyz` — **readiness.** `200 OK` when control plane is live; `503` when boot-loaded from a stale disk snapshot (etcd unreachable). Body includes `control_plane_degraded` and `snapshot_age_secs` for diagnostics.

```yaml
services:
  llmrails:
    healthcheck:
      test: ["CMD", "wget", "-q", "-O", "-", "http://localhost:3000/healthz"]
      interval: 5s
      timeout: 2s
      retries: 3
```

For Kubernetes, point the liveness probe at `/healthz` and the readiness probe at `/readyz` on the proxy port. Both deliberately bypass the auth middleware so kubelet doesn't need credentials.

## Graceful upgrades

1. `docker compose pull llmrails` — fetch the new image.
2. `docker compose up -d llmrails` — rolling-style restart. New container starts, old one is killed after the new one is healthy.
3. Verify: `curl http://localhost:3001/llmrails/admin/openapi` returns 200 and `X-llmrails-Version` header shows the new version.

etcd persists every config — the new container picks up the existing state immediately.

For zero-downtime, run the [Kubernetes deployment](./kubernetes.md) with multiple replicas. Single-container Docker has a brief gap between old-killed and new-ready.

## Resource sizing

| Profile | CPU | Memory | Notes |
| :--- | :--- | :--- | :--- |
| Dev | 0.5 vCPU | 256 MiB | Plenty for testing. |
| Small prod | 2 vCPU | 1 GiB | Handles ~500 rps comfortably. |
| Medium prod | 8 vCPU | 4 GiB | ~5K rps; tune `RUST_LOG=warn` to avoid log-format overhead at this scale. |
| Large prod | 16 vCPU | 8 GiB | ~15K rps per pod; consider sharding with [Cluster Mode](../features/cluster-mode.md). |

Memory is dominated by streaming connections (each open SSE request holds ~32 KiB of read buffer). 1 KiB/req baseline is a safe approximation for capacity planning.

## Production hardening

Before pointing public traffic at it, walk through the [Production Checklist](./production-checklist.md).

## Related docs

- [Quick Start](../getting-started/quick-start.md) — five-minute Docker setup with curl example.
- [Kubernetes Deployment](./kubernetes.md) — for production.
- [etcd Setup](./etcd.md) — sizing and TLS for the control plane.
- [Production Checklist](./production-checklist.md).
