# llmrails Helm chart

Deploys [llmrails](https://github.com/llmrails/llmrails) — a Rust AI
gateway with OpenAI-compatible API surface — onto a Kubernetes
cluster.

## TL;DR

```bash
# 1. Generate secret material (do this once; rotate periodically)
ADMIN_KEY=$(openssl rand -hex 32)

# 2. Bring up etcd (the canonical control-plane backend). Bitnami's
#    chart is the easiest path for a fresh cluster:
helm install etcd oci://registry-1.docker.io/bitnamicharts/etcd \
  --namespace llmrails --create-namespace

# 3. Install llmrails pointing at it
helm install llmrails ./charts/llmrails \
  --namespace llmrails \
  --set secrets.adminKey="$ADMIN_KEY" \
  --set gateway.config.deployment.etcd.host[0]=http://etcd.llmrails:2379

# 4. Verify
kubectl -n llmrails port-forward svc/llmrails 3000:3000 &
curl -s http://localhost:3000/healthz
```

## Requirements

| Component | Version |
|---|---|
| Kubernetes | ≥ 1.24 |
| Helm | ≥ 3.12 |
| etcd | ≥ 3.5 (external; Bitnami chart works) |

## Values

Full reference in [`values.yaml`](./values.yaml). The minimum surface
operators must populate:

| Key | Default | Notes |
|---|---|---|
| `image.repository` | `ghcr.io/llmrails/llmrails` | Override for an internal mirror. |
| `image.tag` | `""` (= `.Chart.AppVersion`) | Pin explicitly when rolling forward to a tested binary. |
| `replicaCount` | `2` | Bumped automatically when `autoscaling.enabled=true`. |
| `secrets.adminKey` | `""` | **Required** unless `secrets.existingAdminKeySecret` is set. |
| `gateway.config.deployment.etcd.host` | `[http://etcd:2379]` | Point at your etcd Service. |

## Secret strategies

Two modes — pick one per secret slot:

### Chart-managed (dev / quickstart)

Provide plaintext via `--set` or a values file. The chart renders a
`Secret` named `<release>-<slot>` (e.g. `llmrails-admin`). Useful for
demos and air-gapped lab clusters.

```yaml
secrets:
  adminKey: "your-token-here"
  sessionHmacKey: "0123…"            # required if oidc.enabled
  oidcClientId: "your-client-id"     # required if oidc.enabled
  oidcClientSecret: "your-secret"    # required if oidc.enabled
```

### Externally-managed (recommended for prod)

Wire pre-existing Secrets from sealed-secrets, external-secrets-operator,
or vault-csi-driver. The chart skips its own Secret rendering.

```yaml
secrets:
  existingAdminKeySecret: my-llmrails-admin
  existingSessionHmacSecret: my-llmrails-session
  existingOidcSecret: my-llmrails-oidc
```

Each referenced Secret must carry the env-var-named keys
(`LLMRAILS_ADMIN_KEY`, `LLMRAILS_SESSION_HMAC_KEY`,
`LLMRAILS_OIDC_CLIENT_ID`, `LLMRAILS_OIDC_CLIENT_SECRET`).

## etcd

The chart does not bundle an etcd subchart — operators almost always
have an existing or preferred deployment, and bundling complicates the
upgrade story (lifecycle of stateful data shouldn't follow the gateway
chart's release cadence).

Canonical install:

```bash
helm install etcd oci://registry-1.docker.io/bitnamicharts/etcd \
  --namespace llmrails \
  --set auth.rbac.create=false \
  --set replicaCount=3
```

Then in your llmrails values:

```yaml
gateway:
  config:
    deployment:
      etcd:
        host: ["http://etcd.llmrails:2379"]
```

For TLS to etcd, uncomment the `tls:` block in
`gateway.config.deployment.etcd` and mount the certificate Secret
through `extraEnvFrom` or `extraEnv` referencing
`LLMRAILS_ETCD_CA_FILE` / `LLMRAILS_ETCD_CERT_FILE` /
`LLMRAILS_ETCD_KEY_FILE`.

## OIDC admin auth

Set `oidc.enabled=true` and provide:

| Key | Example |
|---|---|
| `oidc.issuer` | `https://your-tenant.auth0.com/` |
| `oidc.redirectUrl` | `https://llmrails.example.com/admin/oidc/callback` |
| `oidc.groupsClaim` | `groups` (or your IdP's convention) |
| `secrets.oidcClientId` | (from IdP) |
| `secrets.oidcClientSecret` | (from IdP) |
| `secrets.sessionHmacKey` | `openssl rand -hex 32` |

The `groupsClaim` value flows into `Principal.groups`, which the RBAC
plugin consults for `access_profile` mapping.

## Observability

llmrails emits traces and metrics via OpenTelemetry OTLP (push, not
scrape). Wire your collector through `extraEnv`:

```yaml
extraEnv:
  - name: OTEL_EXPORTER_OTLP_ENDPOINT
    value: http://otel-collector.observability:4317
  - name: OTEL_EXPORTER_OTLP_PROTOCOL
    value: grpc
```

When the endpoint env vars aren't set, the OTel exporters stay off
(no `failed to export` log spam — see `init_observability`).

## Autoscaling

```yaml
autoscaling:
  enabled: true
  minReplicas: 2
  maxReplicas: 10
  targetCPUUtilizationPercentage: 70
```

For request-latency-based autoscaling, install
[prometheus-adapter](https://github.com/kubernetes-sigs/prometheus-adapter)
and add a custom metric to `autoscaling.customMetrics`:

```yaml
autoscaling:
  customMetrics:
    - type: Pods
      pods:
        metric:
          name: llmrails_request_latency_p99
        target:
          type: AverageValue
          averageValue: "500m"   # 500ms p99
```

## Upgrade

Patch / minor:

```bash
helm upgrade llmrails ./charts/llmrails -f my-values.yaml
```

The chart annotates the pod template with a checksum of the rendered
ConfigMap, so config changes trigger a rolling restart automatically.

Breaking-version upgrades will land in the chart's `CHANGELOG.md`
(roadmap) with explicit migration notes.

## Uninstall

```bash
helm uninstall llmrails -n llmrails
```

This removes the gateway. The etcd backend (and any data it holds —
providers, models, routes, api keys, …) survives. Drop them yourself
when desired.
