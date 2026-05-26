---
title: 'Cluster Mode'
description: 'Multi-pod llmrails deployments share spend, rate-limit, and budget state through etcd. Pod registry, periodic sync, lock-free reads, and how the merged view stays consistent under burst.'
---

Cluster mode lets a fleet of llmrails pods share spend, rate-limit, and budget state without a synchronous coordinator on the request path. Every pod still answers in microseconds; coordination happens out-of-band through etcd.

## When you need it

| Single pod | Cluster |
| :--- | :--- |
| Dev, staging, low-traffic prod (≤1K rps per pod) | Multi-region, multi-AZ, or >1K rps per pod |
| Budgets enforced per-pod | Budgets enforced across the fleet |
| Spend tracking accurate per-pod | Spend totals merged across the fleet |
| Rate-limit counters per-pod | RPM/TPM/concurrent counters slice across the fleet |

If two pods serve the same API key, you almost certainly want cluster mode — otherwise each pod's budgets and rate limits apply independently, and a `block` budget set to $100/month is actually $100 × pod_count.

## Enable

Cluster mode is opt-in via `deployment.cluster.enabled: true` (default `false`). When enabled, every pod registers itself in `/llmrails/pods/` and discovers its peers, then slices the configured per-key / per-model rate-limits across the live pod count.

```yaml
deployment:
  cluster:
    enabled: true
```

Or via env: `LLMRAILS_DEPLOYMENT_CLUSTER_ENABLED=true`.

With `enabled: false` the gateway behaves as a single node — rate limits are not sliced, spend totals are per-pod only. Single-pod deployments and dev environments should leave it off.

The only other thing to configure is etcd. Make sure all pods point at the same etcd cluster:

```yaml
deployment:
  etcd:
    host:
      - "http://etcd-0:2379"
      - "http://etcd-1:2379"
      - "http://etcd-2:2379"
    prefix: /llmrails
```

## How it works

```text
┌───────┐       heartbeat every 3s            ┌──────────┐
│ Pod A │ ─────────────────────────────────▶ │   etcd   │
│       │ ◀─────────────────────────────────▶│  /llmrails- │
│       │       spend snapshot every 5s      │   pods/  │
└───┬───┘                                    │  /llmrails- │
    │                                        │  spend-  │
    │ list peers + merge their snapshots     │   pod/   │
    ▼                                        └──────────┘
┌───────┐       same protocol
│ Pod B │ ◀───────────────────────────────
│       │
└───────┘
```

### Pod registry

Every pod publishes a heartbeat to `/llmrails-pods/<pod-id>` every **3 seconds** with TTL ~10s. A peer that hasn't refreshed in 10s is treated as stale and dropped from the merged view.

| Heartbeat field | Notes |
| :--- | :--- |
| `pod_id` | Random UUID generated at boot. |
| `version` | Build metadata. |
| `ts` | Last heartbeat unix-seconds. |
| `address` | Internal address (informational only — pods do not RPC each other). |

The Admin UI's **Cluster** page shows the live registry.

### Spend sync

Every pod writes its own spend buckets to `/llmrails-spend-pod/<pod-id>` every **5 seconds**:

```json
{
  "pod_id": "...",
  "ts": 1778538342,
  "buckets": [
    {
      "scope_kind": "key",
      "scope_id": "<key-uuid>",
      "period_label": "2026-05-13",
      "cost_usd": 4.21,
      "input_tokens": 123456,
      "output_tokens": 23456,
      "requests": 471
    },
    ...
  ]
}
```

Every other pod watches this prefix. Local read paths (budget evaluation, the `/spend` admin endpoint) merge `local + Σ peers` to produce the cluster-wide view. The merge is **lock-free** — it's a single ArcSwap snapshot read.

A separate prune task drops peer snapshots whose `ts` is older than 30s, so a pod that vanished without de-registering can't poison the merged view forever.

### Rate-limit sync

Per-key / per-model rate limit counters use the same pattern: each pod publishes its current consumption every second to `/llmrails-ratelimit-pod/<pod-id>`. On admission, a request consults the merged total before deciding whether to allow.

For RPM and TPM, the merged total is "consumption seen by the cluster as of the last sync" — so a single pod can briefly admit slightly over its slice during a 1-second sync window. The error is bounded by `pod_count × per_pod_slice`. In practice: with 4 pods and a 1000 RPM limit, the worst-case overshoot is ~10 requests per minute. Acceptable for billing-protection limits; not for safety-critical caps.

For **concurrent** limits, the protocol uses a local-only counter — concurrency caps are enforced per-pod because cross-pod consensus on in-flight count would add a synchronous etcd round-trip per request.

## Failure modes

| Scenario | Behaviour |
| :--- | :--- |
| etcd unreachable | Pods continue serving with their last-known peer snapshot. Budgets degrade to per-pod accounting. Rate limits degrade to per-pod slices. |
| One pod's clock skewed | Heartbeats with `ts &lt; now - 30s` are pruned from the merged view. Skew >30s effectively removes that pod from cluster accounting. |
| A pod publishes garbage | Schema validation on snapshot parse. Garbage rows are dropped silently and `llmrails_cluster_invalid_peer_total&#123;pod}` bumps. |
| Pod count drops mid-burst | Remaining pods see a lower peer count → their slice of the rate limit grows on the next sync. No request is dropped. |

## Observability

| Signal | What |
| :--- | :--- |
| `llmrails_cluster_pod_count` | Gauge — count of live peers (including self). |
| `llmrails_cluster_sync_seconds&#123;kind}` | Histogram — spend / rate-limit sync round-trip. |
| `llmrails_cluster_stale_peers_total` | Counter — peer snapshots dropped as stale. |
| `llmrails_cluster_invalid_peer_total&#123;pod}` | Counter — peer snapshots dropped as malformed. |
| Admin UI `/cluster` | Pod table, sync recency, this pod's id. |
| Spend dashboard banner | "Cluster mode active — totals merged from this pod + N peer pods" when cluster mode is live. |

## Sizing

| Knob | Default | When to change |
| :--- | :--- | :--- |
| Heartbeat interval | 3s | Don't lower — adds load to etcd without buying anything. Raise to 10s in low-rps deployments. |
| Spend sync interval | 5s | Lower if you need tighter cross-pod budget accuracy; the cost is etcd writes. Don't go below 1s. |
| Stale-peer cutoff | 30s | Tighten to 10s if you expect short-lived pods and care about quick reclaim. |

These knobs are baked-in constants today; runtime configuration is a follow-up. File an issue if you need them tunable from config.

## Related docs

- [Spend & Budgets](./budgets-and-spend.md)
- [Rate Limiting](../guides/rate-limiting.md)
- [Kubernetes Deployment](../deployment/kubernetes.md) — recommended pod sizing.
- [etcd Setup](../deployment/etcd.md) — sizing your control plane for cluster sync traffic.
