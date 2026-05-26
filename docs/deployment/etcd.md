---
title: 'etcd Setup'
description: 'Size, secure, and back up the etcd cluster behind llmrails. Capacity planning, TLS configuration, snapshot strategy, and what to do when etcd fails.'
---

llmrails uses etcd as its sole control-plane store. Every configurable entity — models, API keys, routes, budgets, MCP servers, the audit log, spend buckets in cluster mode — lives there. Sizing and securing etcd is the single most important deployment decision after the proxy itself.

## What lives in etcd

| Prefix | Owner | Volume |
| :--- | :--- | :--- |
| `/models/&lt;uuid>` | Model entity | Small. ~1 KiB/row, ≤1 000 typical. |
| `/apikeys/&lt;uuid>` | API Key | ~500 B/row. Up to your team size. |
| `/providers/&lt;uuid>` | Provider | A handful. |
| `/routes/&lt;uuid>` | Route | Tens to hundreds. |
| `/budgets/&lt;uuid>` | Budget | Tens to hundreds. |
| `/mcp-servers/&lt;uuid>`, `/mcp-tool-groups/&lt;uuid>` | MCP entities | Tens. |
| `/pricing/&lt;uuid>` | Pricing overrides | Tens to hundreds. |
| `/webhooks/&lt;uuid>` | Webhook configs | Handful. |
| `/llmrails-audit/&lt;ts>-&lt;nonce>` | Audit rows | Bounded by `audit.retention_days`. |
| `/llmrails-pods/&lt;pod-id>` | Pod registry | Tiny, TTL'd. |
| `/llmrails-spend-pod/&lt;pod-id>` | Per-pod spend snapshot (cluster mode) | ~10 KiB/pod, refreshed every 5s. |
| `/llmrails-ratelimit-pod/&lt;pod-id>` | Per-pod rate-limit consumption (cluster mode) | Similar. |
| `/llmrails-runtime-settings` | Runtime knobs singleton | Tiny. |

Total steady-state etcd dataset for a typical deployment: **&lt;100 MiB**. Anything bigger is almost certainly audit-log accumulation — verify `audit.retention_days` is set.

## Recommended topology

| Workload | etcd nodes | Notes |
| :--- | :--- | :--- |
| Dev / staging | 1 | Bundled subchart, single replica. |
| Production, single region | 3 | Tolerates one node loss. |
| Production, multi-AZ | 3 | One per AZ; tolerates one AZ loss. |
| Multi-region active-active | Separate etcd per region | llmrails pods in each region point at their local etcd. Cross-region config drift is your problem — manage via GitOps. |

**Five-node etcd is rarely worth it.** 3-node tolerates one failure and writes are faster. Five-node tolerates two failures but pays a write-latency penalty that affects every config change.

## Sizing

| Pod count (llmrails) | Heartbeat writes/min | Spend writes/min | etcd CPU | etcd disk IOPS |
| :--- | :--- | :--- | :--- | :--- |
| 3 | 60 | 36 | 0.1 vCPU | 100 |
| 10 | 200 | 120 | 0.5 vCPU | 300 |
| 50 | 1000 | 600 | 2 vCPU | 1500 |
| 200 | 4000 | 2400 | 8 vCPU | 5000+ — split etcd or shard. |

Beyond 50 pods, consider splitting cluster-mode coordination state (spend, rate-limit) into a dedicated etcd cluster from the config etcd, so a heartbeat storm can't slow down config writes.

## TLS

```yaml
deployment:
  etcd:
    host:
      - "https://etcd-0:2379"
      - "https://etcd-1:2379"
      - "https://etcd-2:2379"
    prefix: /llmrails
    timeout: 30
    tls:
      ca_file: /etc/llmrails/etcd-ca.pem
      cert_file: /etc/llmrails/etcd-client.pem
      key_file: /etc/llmrails/etcd-client.key
      insecure_skip_verify: false
```

Mount the certs from a Secret in Kubernetes:

```yaml
volumes:
  - name: etcd-certs
    secret:
      secretName: llmrails-etcd-client-certs
volumeMounts:
  - name: etcd-certs
    mountPath: /etc/llmrails
    readOnly: true
```

For etcd's peer-to-peer TLS, follow [etcd's official guide](https://etcd.io/docs/v3.5/op-guide/security/). The llmrails-to-etcd client side is what the snippet above configures.

## Backups

The bundled subchart enables periodic snapshots. If you run etcd elsewhere, schedule snapshots yourself:

```bash
# Daily cron
etcdctl --endpoints=https://etcd-0:2379 \
  --cacert=ca.pem --cert=client.pem --key=client.key \
  snapshot save /backups/llmrails-$(date +%Y-%m-%d).db

# Ship to S3 / GCS / Azure Blob
aws s3 cp /backups/llmrails-$(date +%Y-%m-%d).db s3://my-backups/etcd/llmrails/
```

Test restores at least quarterly:

```bash
etcdctl snapshot restore /backups/llmrails-2026-05-13.db \
  --data-dir /var/lib/etcd-restored
```

## Disaster recovery

If etcd quorum is lost:

1. **llmrails keeps serving.** Each pod has the last-known config snapshot in memory and continues processing requests. Config changes block until etcd recovers.

2. **No new requests are budget-blocked beyond what the local snapshot knew about.** In cluster mode, spend totals freeze at the last sync; budgets become per-pod-tolerant until etcd is back.

3. **Restore the cluster.** Either rebuild from a snapshot (above) or fail over to a standby etcd cluster (multi-region setups).

4. **Verify with `llmrails_etcd_reconnect_total{result="success"}` metric.** Each successful reconnect bumps the counter; when it advances after the outage, hot-reload has resumed.

## Compaction

etcd needs periodic compaction to reclaim space from old revisions. The bundled subchart enables `auto-compaction-mode: periodic` with `--auto-compaction-retention: 1h`. If you run etcd yourself, do the same.

Without compaction, the `mvcc: database space exceeded` error eventually fires and writes start failing. Recovery is an offline defrag (`etcdctl defrag`).

## Monitoring

| Metric (etcd) | Alert at |
| :--- | :--- |
| `etcd_server_has_leader` | `&lt; 1` for >30s |
| `etcd_disk_backend_commit_duration_seconds_p99` | `> 0.5` for >5 min |
| `etcd_mvcc_db_total_size_in_bytes / etcd_server_quota_backend_bytes` | `> 0.8` |
| `etcd_network_peer_round_trip_time_seconds_p99` | `> 0.1` for >5 min |

| Metric (llmrails) | Alert at |
| :--- | :--- |
| `rate(llmrails_etcd_reconnect_total{result="failure"}[5m])` | `> 0` for >5 min — sustained connect retries |
| `rate(llmrails_background_task_panics_total{task="etcd-watch"}[5m])` | `> 0` — the watch supervisor itself crashed |

## Related docs

- [Cluster Mode](../features/cluster-mode.md) — how llmrails uses etcd beyond config storage.
- [Production Checklist](./production-checklist.md).
- [Configuration Reference](../reference/configuration.md) — `deployment.etcd` schema.
