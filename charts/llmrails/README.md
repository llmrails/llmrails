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
| `outbox.enabled` | `false` | Crash-durable event delivery — bus persists each batch to a local SQLite outbox before fan-out, replays on boot. |
| `outbox.persistence.enabled` | `false` | When true, switches the workload to **StatefulSet** with a PVC per replica so the outbox survives pod reschedule. Without it, the outbox mounts an `emptyDir` and is lost on reschedule. |
| `outbox.path` | `/var/lib/llmrails/outbox/outbox.sqlite` | File path inside the pod. Chart mounts the parent directory as the outbox volume. |
| `batches.enabled` | `false` | Cross-provider batch runtime — `/v1/batches` mirrors per-job state to local SQLite and a supervised poller advances each job. Default is the stateless OpenAI passthrough (no gateway-side state). |
| `batches.persistence.enabled` | `false` | When true, switches the workload to **StatefulSet** with a per-replica PVC so batch state survives pod reschedule. Without it, the batches state mounts an `emptyDir` and is lost on reschedule. Either persistence flag (outbox or batches) triggers StatefulSet mode; enabling both yields two PVC claim templates. |
| `batches.path` | `/var/lib/llmrails/batches/batches.sqlite` | File path inside the pod. Chart mounts the parent directory as the batches volume. |
| `cache.semantic.embedCacheCapacity` | `1024` | Process-wide SLRU of embedding vectors keyed by `(provider, model, text)`. Per-route enable + threshold lives in etcd (`route.cache.semantic.*`); this is the only process-level knob. See `docs/features/semantic-cache.md`. |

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

## Files API backend

`/v1/files` is **disabled by default** — `files.backend=disabled`.
Pick a backend explicitly:

### Local FS (single-pod, dev / quickstart)

```yaml
files:
  backend: local
  local:
    root: /var/lib/llmrails/files
```

Mount a PVC at that path if you want persistence across pod restarts:

```yaml
# Quick PVC sketch — add the actual PVC + volume/volumeMount blocks
# to the Deployment via `extraVolumes` / `extraVolumeMounts` (TODO:
# expose those chart values when the first operator asks).
```

Doesn't survive replica scale-out (each pod has its own FS) — use
the S3 backend for any multi-pod deployment.

### S3 (multi-pod, production)

Works with AWS S3, MinIO, Cloudflare R2, GCS S3-compat.

```yaml
files:
  backend: s3
  s3:
    bucket: my-llmrails-files
    prefix: llmrails-files          # multiple instances can share a bucket
    region: us-east-1
    endpointUrl: ""                 # leave empty for real AWS S3
    credentialsSecretName: ""       # leave empty for IRSA / GKE workload identity
```

For static credentials, create a Secret first and point at it:

```bash
kubectl -n llmrails create secret generic llmrails-aws-creds \
  --from-literal=AWS_ACCESS_KEY_ID="$AWS_KEY" \
  --from-literal=AWS_SECRET_ACCESS_KEY="$AWS_SECRET"

helm upgrade llmrails ./charts/llmrails \
  --set files.s3.credentialsSecretName=llmrails-aws-creds \
  --set files.s3.bucket=my-llmrails-files \
  --set files.backend=s3
```

For EKS with IRSA or GKE with workload identity, just leave
`credentialsSecretName` empty — the AWS SDK picks the role
automatically. Pass the role's IAM ARN via the chart's
`serviceAccount.annotations` block.

Requires a binary built with the `s3-files` cargo feature.
The `ghcr.io/llmrails/llmrails` image ships with it on; if you're
building locally make sure `cargo build --release --features s3-files`.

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

### Maintainer release checklist

After publishing a new chart release (`oci://ghcr.io/llmrails/charts/llmrails`),
bump `PREV_CHART_VERSION` in `.github/workflows/helm-smoke.yaml`'s
`upgrade-smoke` job to the just-released version. That job pulls the
named chart from OCI and exercises `helm upgrade` to HEAD; leaving it
pinned to the prior-prior release narrows the upgrade gap the test
covers.

## Uninstall

```bash
helm uninstall llmrails -n llmrails
```

This removes the gateway. The etcd backend (and any data it holds —
providers, models, routes, api keys, …) survives. Drop them yourself
when desired.
