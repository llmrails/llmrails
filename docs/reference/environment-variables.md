---
title: 'Environment Variables'
description: 'Every environment variable llmrails honours. Maps 1:1 to config.yaml fields plus a few build- and runtime-only knobs.'
---

Every static config field can be set as an environment variable using the prefix `LLMRAILS_` and snake-cased path. Env vars **override** `config.yaml` values, so env-only deployments (Docker, Kubernetes ConfigMap) don't need a config file at all.

A few env vars are runtime-only and have no `config.yaml` equivalent — those are listed separately at the bottom.

## Naming convention

`config.yaml`:
```yaml
deployment:
  etcd:
    host:
      - "http://etcd:2379"
    prefix: /llmrails
```

Equivalent env vars:
```bash
LLMRAILS_DEPLOYMENT_ETCD_HOST=http://etcd:2379
LLMRAILS_DEPLOYMENT_ETCD_PREFIX=/llmrails
```

- Path elements are joined with `_`.
- All uppercase.
- Array fields take a comma-separated list (`"a,b,c"`).
- Boolean fields take `true` / `false`, `1` / `0`, `yes` / `no` (case-insensitive).

## Static config (1:1 with config.yaml)

### etcd

| Env var | Maps to | Default |
| :--- | :--- | :--- |
| `LLMRAILS_DEPLOYMENT_ETCD_HOST` | `deployment.etcd.host` | required |
| `LLMRAILS_DEPLOYMENT_ETCD_PREFIX` | `deployment.etcd.prefix` | `/llmrails` |
| `LLMRAILS_DEPLOYMENT_ETCD_TIMEOUT` | `deployment.etcd.timeout` | `30` |
| `LLMRAILS_DEPLOYMENT_ETCD_USERNAME` | `deployment.etcd.username` | "" |
| `LLMRAILS_DEPLOYMENT_ETCD_PASSWORD` | `deployment.etcd.password` | "" |
| `LLMRAILS_DEPLOYMENT_ETCD_TLS_ENABLED` | `deployment.etcd.tls.enabled` | `false` |
| `LLMRAILS_DEPLOYMENT_ETCD_TLS_CA_FILE` | `deployment.etcd.tls.ca_file` | — |
| `LLMRAILS_DEPLOYMENT_ETCD_TLS_CERT_FILE` | `deployment.etcd.tls.cert_file` | — |
| `LLMRAILS_DEPLOYMENT_ETCD_TLS_KEY_FILE` | `deployment.etcd.tls.key_file` | — |
| `LLMRAILS_DEPLOYMENT_ETCD_TLS_INSECURE_SKIP_VERIFY` | `deployment.etcd.tls.insecure_skip_verify` | `false` |

### Admin auth

| Env var | Notes |
| :--- | :--- |
| `LLMRAILS_ADMIN_KEY` | Bootstrap admin key. Shorthand for `deployment.admin.admin_key[0].key`. |

For multiple admin keys with profiles, use `config.yaml` or create proper `AccessProfile` entities in etcd.

### Server bindings

| Env var | Maps to | Default |
| :--- | :--- | :--- |
| `LLMRAILS_SERVER_PROXY_LISTEN` | `server.proxy.listen` | `0.0.0.0:3000` |
| `LLMRAILS_SERVER_PROXY_TLS_ENABLED` | `server.proxy.tls.enabled` | `false` |
| `LLMRAILS_SERVER_PROXY_TLS_CERT_FILE` | `server.proxy.tls.cert_file` | — |
| `LLMRAILS_SERVER_PROXY_TLS_KEY_FILE` | `server.proxy.tls.key_file` | — |
| `LLMRAILS_SERVER_ADMIN_LISTEN` | `server.admin.listen` | `127.0.0.1:3001` |
| `LLMRAILS_SERVER_ADMIN_TLS_ENABLED` | `server.admin.tls.enabled` | `false` |
| `LLMRAILS_SERVER_ADMIN_TLS_CERT_FILE` | `server.admin.tls.cert_file` | — |
| `LLMRAILS_SERVER_ADMIN_TLS_KEY_FILE` | `server.admin.tls.key_file` | — |

### Observability

| Env var | Maps to | Default |
| :--- | :--- | :--- |
| `LLMRAILS_OBSERVABILITY_OTEL_ENDPOINT` | `observability.otel_endpoint` | "" |
| `LLMRAILS_OBSERVABILITY_TRACE_SAMPLE_RATIO` | `observability.trace_sample_ratio` | `1.0` |
| `LLMRAILS_OBSERVABILITY_PROMETHEUS_ENABLED` | `observability.prometheus.enabled` | `true` |
| `LLMRAILS_OBSERVABILITY_PROMETHEUS_LISTEN` | `observability.prometheus.listen` | `0.0.0.0:9090` |
| `LLMRAILS_OBSERVABILITY_SERVICE_NAME` | `observability.service_name` | `llmrails` |
| `LLMRAILS_OBSERVABILITY_SERVICE_NAMESPACE` | `observability.service_namespace` | — |

### Audit

| Env var | Maps to | Default |
| :--- | :--- | :--- |
| `LLMRAILS_AUDIT_RETENTION_DAYS` | `audit.retention_days` | `30` |
| `LLMRAILS_AUDIT_RING_CAPACITY` | `audit.ring_capacity` | `10000` |

### Capture

| Env var | Maps to | Default |
| :--- | :--- | :--- |
| `LLMRAILS_CAPTURE_ENABLED` | `capture.enabled` | `false` |
| `LLMRAILS_CAPTURE_SAMPLE_RATIO` | `capture.sample_ratio` | `1.0` |
| `LLMRAILS_CAPTURE_MAX_BODY_BYTES` | `capture.max_body_bytes` | `16384` |

## Runtime-only (no `config.yaml` equivalent)

### Logging

| Env var | Notes |
| :--- | :--- |
| `RUST_LOG` | Standard `env_logger` directive. Examples: `llmrails=info`, `llmrails=warn,llmrails::config=debug`. Production-recommended: `llmrails=warn`. |
| `RUST_BACKTRACE` | `1` for short backtraces, `full` for verbose. Off by default. |

### OpenTelemetry (advanced)

The OTel SDK honours its standard env vars in addition to llmrails's config:

| Env var | Notes |
| :--- | :--- |
| `OTEL_EXPORTER_OTLP_HEADERS` | Custom headers for the OTLP exporter (`key1=val1,key2=val2`). Useful for token-auth on managed OTel backends. |
| `OTEL_RESOURCE_ATTRIBUTES` | Extra resource attributes (`pod=llmrails-0,zone=us-east-1a`). Merged with what llmrails sets. |

See [OpenTelemetry SDK env spec](https://opentelemetry.io/docs/specs/otel/configuration/sdk-environment-variables/) for the full list.

### Boot debug

| Env var | Notes |
| :--- | :--- |
| `LLMRAILS_DUMP_CONFIG` | If set to `1`, log the effective merged config (with secrets redacted) on boot. Helpful when env-only deployments behave unexpectedly. |

### Feature subsystem opt-ins

These flip on subsystems that ship dormant by default (the gateway is fully functional without them). Setting any of them changes the workload shape — for the persistent ones the Helm chart switches to `StatefulSet` + PVC; see [Batches](../features/batches.md#helm-configuration) and [Multimodal](../features/multimodal.md) for the operator surfaces.

| Env var | Notes |
| :--- | :--- |
| `LLMRAILS_BATCH_PATH` | Path to the SQLite file that mirrors `/v1/batches` state for cross-pod queries. Unset = stateless OpenAI passthrough only; Anthropic + Bedrock batches require this. |
| `LLMRAILS_OUTBOX_PATH` | Path to the SQLite file that durably stores event-bus emissions before the cross-pod sink confirms them. Crash-recovery on boot replays anything that wasn't flushed. |
| `LLMRAILS_MULTIMODAL_FETCHER_MAX_BYTES` | Hard ceiling on bytes the SSRF-hardened external fetcher will accumulate per `http(s)://` image URL. Default `10485760` (10 MiB). Raised per-call to ~25 MiB on gemini-native routes for the oversized-file fallback. |
| `LLMRAILS_SEMANTIC_EMBED_CACHE_CAPACITY` | LRU capacity (entries) for the embed-vector cache in front of the semantic-cache lookup. Default `1024`. Higher = fewer re-embeds at the cost of memory. |

## Examples

### Docker — env-only

```bash
docker run --rm \
  -e LLMRAILS_DEPLOYMENT_ETCD_HOST=http://etcd:2379 \
  -e LLMRAILS_ADMIN_KEY=$(openssl rand -hex 24) \
  -e RUST_LOG=llmrails=info \
  -p 3000:3000 -p 3001:3001 \
  llmrails/llmrails:latest
```

### Kubernetes — Secret + ConfigMap

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: llmrails-config
data:
  LLMRAILS_DEPLOYMENT_ETCD_HOST: "http://etcd-0:2379,http://etcd-1:2379,http://etcd-2:2379"
  LLMRAILS_DEPLOYMENT_ETCD_PREFIX: "/llmrails/prod"
  LLMRAILS_OBSERVABILITY_OTEL_ENDPOINT: "http://otel-collector.observability:4317"
  LLMRAILS_OBSERVABILITY_TRACE_SAMPLE_RATIO: "0.02"
  RUST_LOG: "llmrails=warn"
---
apiVersion: v1
kind: Secret
metadata:
  name: llmrails-secrets
type: Opaque
stringData:
  LLMRAILS_ADMIN_KEY: "<random-32-byte-secret>"
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: llmrails
spec:
  template:
    spec:
      containers:
        - name: llmrails
          image: llmrails/llmrails:v1.0.0
          envFrom:
            - configMapRef:
                name: llmrails-config
            - secretRef:
                name: llmrails-secrets
```

## Related docs

- [Configuration Reference](./configuration.md)
- [Docker Deployment](../deployment/docker.md)
- [Kubernetes Deployment](../deployment/kubernetes.md)
