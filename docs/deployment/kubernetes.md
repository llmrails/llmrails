---
title: 'Kubernetes'
description: 'Reference Kubernetes deployment of llmrails. Multi-replica config, HPA, PodDisruptionBudget, NetworkPolicy, and etcd StatefulSet sizing.'
---

> **Status:** llmrails does not yet ship an official Helm chart or set of
> reference manifests. This document is a deployment **recipe** — adapt the
> snippets below to your cluster's manifest convention (Helm, Kustomize,
> Argo, Pulumi). Contributions of a packaged chart are very welcome.

Stateless deployment, etcd StatefulSet for the control plane, HPA on request volume, PodDisruptionBudget for safe rolling updates.

## Container image

Build from source until pre-built images are published:

```bash
docker build -t your-registry/llmrails:v0.1.0 .
docker push your-registry/llmrails:v0.1.0
```

The container expects:

- `/etc/llmrails/config.yaml` mounted from a ConfigMap or Secret.
- `LLMRAILS_ADMIN_KEY` (or the key embedded in `config.yaml`) sourced from a Secret.
- Outbound network access to etcd and to upstream provider hostnames.

## Reference manifests

The pieces below describe the shape of a production deployment. Apply them in the order they appear.

| Kind | Purpose |
| :--- | :--- |
| `Deployment` (llmrails) | Stateless pods, 3+ replicas. |
| `Service` (llmrails) | ClusterIP, exposes 3000 (proxy) + 3001 (admin). |
| `Ingress` (llmrails) | Routes `/v1/*` to 3000 and `/llmrails/admin/*` to 3001. |
| `HorizontalPodAutoscaler` | Scales on CPU + custom metric `llmrails_inflight_requests`. |
| `PodDisruptionBudget` | `minAvailable: 2` so a node drain doesn't take the whole gateway down. |
| `NetworkPolicy` | Restricts ingress to the LB and egress to etcd + provider hostnames. |
| `Secret` (admin-keys) | Holds the admin keys, mounted as env vars. |
| `StatefulSet` (etcd) | 3 replicas, PVC per pod, 10 GiB. |
| `Service` (etcd headless) | Used for peer discovery. |
| `Service` (etcd client) | Used by llmrails pods. |
| `ServiceMonitor` (optional) | Prometheus scrape for both `/metrics` endpoints. |

## Sizing

| Cluster size | Replica count | CPU req / limit | Memory req / limit |
| :--- | :--- | :--- | :--- |
| ≤500 rps total | 3 | 250m / 1 | 256Mi / 1Gi |
| ≤5K rps total | 3–5 | 500m / 4 | 512Mi / 2Gi |
| ≤25K rps total | 8–12 | 1 / 4 | 1Gi / 2Gi |
| >25K rps total | 16+ | 1 / 4 | 1Gi / 2Gi |

3 replicas is the **minimum** in production — that gives you `minAvailable: 2` for `PodDisruptionBudget` and a quorum for an in-cluster etcd StatefulSet.

Memory is dominated by in-flight streaming connections. Plan ~32 KiB per concurrent SSE connection + ~50 MiB baseline.

## Horizontal Pod Autoscaler

CPU-based scaling works for most workloads. For latency-sensitive deployments, use a custom metric:

```yaml
apiVersion: autoscaling/v2
kind: HorizontalPodAutoscaler
metadata:
  name: llmrails
spec:
  scaleTargetRef:
    apiVersion: apps/v1
    kind: Deployment
    name: llmrails
  minReplicas: 3
  maxReplicas: 20
  metrics:
    - type: Pods
      pods:
        metric:
          name: llmrails_inflight_requests
        target:
          type: AverageValue
          averageValue: "100"   # scale up if avg in-flight exceeds 100/pod
```

`llmrails_inflight_requests` is exported on `/metrics` (port 9090, configurable).

## Graceful shutdown

llmrails listens for `SIGTERM`:

1. Stops accepting new connections.
2. Drains in-flight requests up to `terminationGracePeriodSeconds` (set this to 30 — long enough for streaming responses to complete).
3. Flushes the event bus.
4. Exits.

Set in the pod spec:

```yaml
terminationGracePeriodSeconds: 30
```

If you have especially long-running streaming clients (Claude-style agentic conversations), bump to 60-90s — anything still in flight at the grace deadline is force-closed mid-stream.

## etcd

The bundled subchart is fine for clusters up to ~50K rps. Beyond that, run a dedicated etcd cluster (operator or hosted) and point llmrails at it via `etcd.externalHost`.

See [etcd Setup](./etcd.md) for capacity planning, TLS configuration, and backup strategy.

## Networking

```yaml
# NetworkPolicy: lock down egress to the providers + etcd
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata:
  name: llmrails-egress
spec:
  podSelector:
    matchLabels:
      app: llmrails
  policyTypes: ["Egress"]
  egress:
    - to:
        - podSelector:
            matchLabels:
              app: etcd
      ports:
        - port: 2379
    - to: []  # Internet egress for upstream providers
      ports:
        - port: 443
```

Combine with a tighter `egress` that names provider hostnames (api.openai.com, api.anthropic.com, etc.) if your network policy fabric supports DNS-based egress.

## Observability

| Signal | How to scrape |
| :--- | :--- |
| Prometheus metrics | `ServiceMonitor` scrapes `/metrics` on port 9090 from each pod. |
| OTel traces | Pods export to the OpenTelemetry collector configured via `LLMRAILS_OBSERVABILITY_OTEL_ENDPOINT`. |
| Event log (per-request) | Default sink is stdout (`access_log` target). Ship to Loki via your logging stack. |
| Webhooks | Configurable per-event-type; see [Webhooks](../features/webhooks.md). |

A starter Grafana dashboard ships at `grafana/dashboards/llmrails.json` — import it into your Grafana instance.

## Rolling upgrades

A `Deployment` `RollingUpdate` strategy with `maxSurge: 1, maxUnavailable: 0` gives zero-downtime upgrades: each new pod must pass its readiness probe before the next old pod is killed.

Zero-downtime guarantee requires:
- `minAvailable >= 2` in PDB
- `PreStop` hook with `sleep 5` (gives Service endpoint propagation time)
- `terminationGracePeriodSeconds >= 30`

Set all three explicitly in your Deployment spec.

## Production hardening

See the [Production Checklist](./production-checklist.md).

## Related docs

- [Cluster Mode](../features/cluster-mode.md) — what multi-replica gives you beyond load distribution.
- [etcd Setup](./etcd.md) — control plane sizing.
- [Production Checklist](./production-checklist.md).
