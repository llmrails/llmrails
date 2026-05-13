---
title: 'Configuration Reference'
description: 'Every field in config.yaml documented. Server bindings, etcd, admin keys, observability, capture, and runtime knobs.'
---

The `config.yaml` schema, field-by-field. Static config — what llmrails reads on boot, before connecting to etcd. Dynamic entities (Models, Routes, API keys, etc.) live in etcd and are managed via the Admin API, not this file.

Every field also has an environment-variable override; see [Environment Variables](./environment-variables.md).

## Top-level structure

```yaml
deployment:
  etcd: ...
  admin: ...
server:
  proxy: ...
  admin: ...
observability:
  ...
audit:
  ...
capture:
  ...
```

## `deployment.etcd`

```yaml
deployment:
  etcd:
    host:
      - "http://etcd-0:2379"
      - "http://etcd-1:2379"
      - "http://etcd-2:2379"
    prefix: /llmrails
    timeout: 30
    username: ""
    password: ""
    tls:
      enabled: false
      ca_file: /path/to/ca.pem
      cert_file: /path/to/client.pem
      key_file: /path/to/client.key
      insecure_skip_verify: false
```

| Field | Type | Default | Notes |
| :--- | :--- | :--- | :--- |
| `host` | `string[]` | required | One or more etcd endpoints. Client failover happens within this list. |
| `prefix` | string | `/llmrails` | All etcd keys are namespaced under this prefix. Use distinct prefixes for distinct environments sharing one etcd cluster. |
| `timeout` | seconds | `30` | Per-operation timeout on the etcd client. Don't go below 5. |
| `username` / `password` | string | "" | Basic auth. Use TLS + client cert instead in production. |
| `tls.enabled` | bool | `false` | Enables `https://` on all `host` entries — verify with the leading scheme on the endpoint URL. |
| `tls.ca_file` | path | — | PEM-encoded CA for verifying etcd's cert. |
| `tls.cert_file` / `tls.key_file` | path | — | Client cert for mTLS. Required if etcd is configured with `--client-cert-auth`. |
| `tls.insecure_skip_verify` | bool | `false` | Disables CA verification. **Never** `true` in production. |

## `deployment.admin`

```yaml
deployment:
  admin:
    admin_key:
      - key: <random-secret>
      - key: <readonly-secret>
        access_profile: readonly
```

| Field | Type | Default | Notes |
| :--- | :--- | :--- | :--- |
| `admin_key[].key` | string | required | Plain-text admin secret. Sent as `Authorization: Bearer &lt;key>` to the admin API. **Rotate via this file + restart, or use the access-profile system + admin-key entities (the etcd-managed kind).** |
| `admin_key[].access_profile` | string | — empty = full admin | Restricts the key. Built-in profiles: `readonly` (GET only). Custom profiles defined as `AccessProfile` entities in etcd. |

Best practice: use this static list only as a bootstrap key. Once the gateway is up, create proper `AccessProfile` + scoped admin entries via the Admin UI and remove the static one.

## `server.proxy`

```yaml
server:
  proxy:
    listen: 0.0.0.0:3000
    tls:
      enabled: false
      cert_file: cert.pem
      key_file: key.pem
```

| Field | Default | Notes |
| :--- | :--- | :--- |
| `listen` | `0.0.0.0:3000` | Address + port for the proxy API (the OpenAI-compatible endpoint). |
| `tls.enabled` | `false` | Terminate TLS on the proxy itself. Most deployments use an Ingress / LB for this and leave proxy TLS off. |
| `tls.cert_file` / `tls.key_file` | — | PEM cert + key when `tls.enabled: true`. |

## `server.admin`

```yaml
server:
  admin:
    listen: 127.0.0.1:3001
    tls:
      enabled: false
```

| Field | Default | Notes |
| :--- | :--- | :--- |
| `listen` | `127.0.0.1:3001` | Admin API + UI address. **Bind to a private interface in production.** |
| `tls.*` | — | Same shape as `server.proxy.tls`. |

## `observability`

```yaml
observability:
  otel_endpoint: "http://otel-collector:4317"
  trace_sample_ratio: 0.05
  prometheus:
    enabled: true
    listen: 0.0.0.0:9090
  service_name: llmrails
  service_namespace: production
```

| Field | Default | Notes |
| :--- | :--- | :--- |
| `otel_endpoint` | "" — disabled | OTLP gRPC endpoint. Empty disables OTel export. |
| `trace_sample_ratio` | `1.0` (100%) | Probability of tracing a request. Set to `0.01`–`0.05` in production for cost control. |
| `prometheus.enabled` | `true` | Whether to expose `/metrics` on a separate port. |
| `prometheus.listen` | `0.0.0.0:9090` | Address for the Prometheus endpoint. |
| `service_name` | `llmrails` | OTel `service.name` resource attribute. |
| `service_namespace` | — | OTel `service.namespace` — useful when running multiple llmrails deployments. |

## `audit`

```yaml
audit:
  retention_days: 30
  ring_capacity: 10000
```

| Field | Default | Notes |
| :--- | :--- | :--- |
| `retention_days` | `30` | etcd-side rows older than this are pruned by a 1-hour background task. |
| `ring_capacity` | `10000` | In-memory ring size. Older entries fall off; durable rows still live in etcd. |

## `capture`

```yaml
capture:
  enabled: false
  sample_ratio: 0.01
  max_body_bytes: 16384
```

| Field | Default | Notes |
| :--- | :--- | :--- |
| `enabled` | `false` | Master switch for prompt + completion capture in the event log. **Privacy decision — opt in explicitly.** |
| `sample_ratio` | `1.0` (100%) | Probability a request gets its body captured when `enabled` is true. |
| `max_body_bytes` | `16384` | Bodies longer than this are truncated. Applies to request + response separately. |

## Full example

```yaml
deployment:
  etcd:
    host:
      - "https://etcd-0:2379"
      - "https://etcd-1:2379"
      - "https://etcd-2:2379"
    prefix: /llmrails/prod
    tls:
      enabled: true
      ca_file: /etc/llmrails/etcd-ca.pem
      cert_file: /etc/llmrails/etcd-client.pem
      key_file: /etc/llmrails/etcd-client.key
  admin:
    admin_key:
      - key: ${LLMRAILS_BOOTSTRAP_ADMIN_KEY}

server:
  proxy:
    listen: 0.0.0.0:3000
  admin:
    listen: 127.0.0.1:3001

observability:
  otel_endpoint: "http://otel-collector.observability:4317"
  trace_sample_ratio: 0.02
  prometheus:
    enabled: true
    listen: 0.0.0.0:9090
  service_namespace: prod-us-east

audit:
  retention_days: 365

capture:
  enabled: true
  sample_ratio: 0.001
  max_body_bytes: 32768
```

## Reload semantics

Static config is read once at boot — restart to apply changes. For zero-downtime: roll your pods (the [Kubernetes deployment](../deployment/kubernetes.md) handles this with rolling updates + a PodDisruptionBudget).

Dynamic config (everything in etcd) hot-reloads via the watch protocol with sub-100ms propagation.

## Related docs

- [Environment Variables](./environment-variables.md) — every config field has a matching env var.
- [Admin API](./admin-api.md) — manages dynamic config.
- [Deployment: Docker](../deployment/docker.md) and [Kubernetes](../deployment/kubernetes.md) — where these knobs typically live.
