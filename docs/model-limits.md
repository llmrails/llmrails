# Model Limits

Per-model rate-limit enforcement is part of the rate-limit plugin. This
doc covers what's enforced, how to configure it, how distributed
slicing works, and the operational signals you should watch.

## What's enforced

Each [`Model`](../src/config/entities/models.rs) entity has an optional
`rate_limit` block:

```yaml
name: prod-gpt-4o
provider_id: <uuid>
model: gpt-4o
rate_limit:
  rpm: 1000        # requests per minute
  rpd: 1000000     # requests per day
  tpm: 50000       # input+output tokens per minute
  tpd: 500000000   # input+output tokens per day
  concurrency: 50  # max in-flight requests
```

The rate-limit plugin enforces every configured metric independently.
First metric to exceed → 429 with `Retry-After` and the OpenAI-shaped
`x-ratelimit-*` headers. RPM/RPD are checked **before** the upstream
call (cost = 1 per request); TPM/TPD are checked **after** the upstream
returns with the actual token usage. Concurrency is RAII: incremented
on accept, decremented when the response finishes (success or error).

The same plugin enforces equivalent limits on each API key
(`apikey.rate_limit`). When both apply, the stricter wins and is the
one reported in response headers.

## Single-node vs cluster mode

By default the limiters are **per-pod**: each gateway tracks its own
counter in memory via `skp_ratelimit::FixedWindow`. At N pods behind a
load balancer, the effective global limit is N × configured.

Cluster mode opts in to global slicing:

```yaml
deployment:
  cluster:
    enabled: true
```

When enabled, every gateway:

1. Writes `/llmrails/pods/{pod_id}` to etcd every 5 s with its
   heartbeat timestamp.
2. Watches the same prefix and counts peers whose heartbeat is
   newer than 15 s.
3. Slices every configured limit by the live pod count:
   `effective_limit = max(1, ceil(limit / pod_count))`.

Convergence after a pod death is bounded by the 15 s stale window. A
new pod joining is visible to peers within ~5 s (one heartbeat). The
hot path is a single `AtomicU64::load(Relaxed)` — zero allocations,
zero locks.

### Failure modes

| Scenario | Behaviour |
|---|---|
| Cluster mode off | `pod_count == 1`; slicing is a no-op. |
| Cluster mode on, etcd unreachable at boot | Warning logged, registry not started, `pod_count == 1`. **Fail-open**: the gateway keeps serving traffic with full local quota. |
| Cluster mode on, etcd flaps mid-flight | Heartbeats fail (warned). Peers prune this pod after 15 s and resize their slices; this pod's local count converges toward 1. Re-registration is automatic when etcd recovers. |
| Pod count = 0 | Floor at 1. The local pod always counts itself. |
| Limit = 0 with multi-pod | `slice(0) == 1` — admits one request per pod rather than hard-locking the model. |

### Header semantics in cluster mode

The `x-ratelimit-limit-*` headers reflect the **per-pod slice**, not
the operator-configured global. e.g. configured `rpm=1000` across 4
pods will set `x-ratelimit-limit-requests: 250`. The 429 message
references the slice for the same reason. Operators should reason in
slice-terms when debugging a hot pod, and in global terms when
configuring.

## Live consumption — UI

`/ui/model-limits` shows per-model consumption bars for every
configured metric. It hits `GET /llmrails/admin/ratelimit/stats?scope=model`
which calls `incoming(commit=false)` on each (model, metric) tuple —
zero impact on counters, sub-millisecond on hashmap-backed storage.
Auto-refreshes every 5 s.

## Observability

Two new metrics ship through the OTel recorder:

| Metric | Type | Labels | When emitted |
|---|---|---|---|
| `llmrails_ratelimit_throttled_total` | counter | `scope`, `metric` | every 429 (hot path) |
| `llmrails_ratelimit_consumption_pct` | gauge | `scope`, `metric` | sampled when the admin stats endpoint is hit |

Cardinality is bounded to `{model, apikey} × {rpm, rpd, tpm, tpd, concurrency}`
= **10 series total**. No per-key / per-model labels — this is an
intentional design choice for 10K+ key deployments. If you need
per-model breakdown for alerting, query the snapshot endpoint and
forward the JSON; the metric is meant for "is the gateway shedding
load right now?" alerts.

Throttled requests also stamp the active OTel span:

- `llmrails.ratelimit.throttled=true`
- `llmrails.ratelimit.scope=model|apikey`
- `llmrails.ratelimit.metric=rpm|rpd|tpm|tpd|concurrency`

## Load testing

`scripts/load-test-model-limits.js` ships a k6 script that hammers a
model at a configurable rps and asserts throttling kicks in.

```sh
# Install k6 (one-time)
brew install k6

# Smoke at 1k rps for 60s against the default sim provider
GATEWAY_URL=http://127.0.0.1:3001 \
ADMIN_KEY=admin \
API_KEY=<your-proxy-key> \
MODEL_NAME=test-model \
TARGET_RPS=1000 \
DURATION=60s \
  k6 run scripts/load-test-model-limits.js
```

The script asserts:

- Median latency stays under 200 ms (or whatever you set
  `LATENCY_THRESHOLD_MS` to).
- Total throttled count matches the (configured limit × duration)
  budget within 5 %.

## Known follow-ups

- Etcd lease-based registry (instead of heartbeat) for faster
  convergence on pod death.
- Per-model breakdown via histogram metric if operators ask for it.
- "Show me the global limit, not the slice" header surface — both
  the per-pod slice and the configured global, distinguished by
  header name.
