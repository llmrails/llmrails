---
title: 'Batches'
description: 'OpenAI-shaped /v1/batches API mirrored across OpenAI, Anthropic Message Batches, and Bedrock CreateModelInvocationJob. Per-pod SQLite-backed state, supervised poller, file bridging.'
---

`/v1/batches` exposes a stateful batch-job runtime that mirrors OpenAI's batch API and translates the same wire shape to Anthropic Message Batches and Bedrock's `CreateModelInvocationJob`. Callers `POST` an input file id + endpoint + provider, get back a `batch-<uuid>`, poll status, and download the output file on completion — same shape regardless of which upstream actually ran the job.

It is **opt-in via `LLMRAILS_BATCH_PATH`**. The default deployment ships the handlers as stateless OpenAI passthroughs; the path env var flips on the stateful runtime that supervises every job.

## TL;DR

- **One wire shape, three providers.** Callers always speak OpenAI batch shape; the gateway translates to per-provider native APIs and back.
- **Opt in via env.** Set `LLMRAILS_BATCH_PATH=/var/lib/llmrails/batches.db` (or a path under your Helm PVC). With the var unset, `/v1/batches` is a pure pass-through for OpenAI routes and rejects Anthropic / Bedrock with 400.
- **Per-pod SQLite.** State sits in WAL-mode SQLite next to the gateway. The Helm chart can switch the workload to `StatefulSet` + PVC so the DB survives restarts.
- **Supervised poller** with capped-exponential backoff (5s → 120s). Boot replays in-flight jobs so crash + restart doesn't drop work.
- **File bridging.** Input files uploaded to the gateway's `/v1/files` are forwarded to upstream's file API on first submit; the upstream file id replaces the gateway id in the batch body. Metadata records the original gateway id so observability stays threaded.

## Lifecycle

The state machine mirrors OpenAI's batch lifecycle so existing tooling works unchanged:

```
validating ──► in_progress ──► finalizing ──► completed
                    │
                    ├──► cancelling ──► cancelled
                    │
                    └──► expired (when upstream reports past expires_at)
```

- `validating` — the gateway accepted the request and queued it. Almost always brief; transitions to `in_progress` after the first poll cycle confirms upstream took the job.
- `in_progress` — upstream is running the batch.
- `finalizing` — upstream reports completion and the gateway is downloading the output file (Anthropic + Bedrock only — OpenAI returns the output file id inline with the status).
- `completed` — terminal. `output_file_id` is set.
- `cancelling` / `cancelled` — operator-initiated cancel; the cancel race with upstream completion is resolved in favour of `cancelled` for accounting clarity.
- `expired` — terminal. Upstream reports the job past its expiry window without producing output.

## Per-provider notes

### OpenAI

Stateless passthrough to OpenAI's `/v1/batches` when the route resolves to an OpenAI provider. With `LLMRAILS_BATCH_PATH` set, the gateway also mirrors status locally so cross-pod queries don't hit OpenAI every time.

### Anthropic Message Batches

Translates the OpenAI JSONL input shape (one `{custom_id, method, url, body}` per line) into Anthropic's inline `requests: [{custom_id, params}]` array. The translator accepts both Anthropic-native and OpenAI-batch JSONL on a per-line basis.

Status mapping:
- `in_progress` → `InProgress`
- `canceling` → `Cancelling`
- `ended + cancel_initiated_at set` → `Cancelled` (operator-cancel wins over wall-clock)
- `ended + ended_at >= expires_at` → `Expired`
- `ended` (other) → `Completed`

`request_counts` collapses Anthropic's 5-bucket shape (`processing` / `succeeded` / `errored` / `canceled` / `expired`) into OpenAI's 3-bucket shape (`total` / `completed` / `failed`) so client tooling reads it correctly.

Anthropic's `results_url` is materialised into a gateway-managed output file once the batch reaches terminal status — clients see the same `output_file_id` shape they'd get from OpenAI.

### Bedrock

Bedrock's `CreateModelInvocationJob` uses AWS native SDKs (`aws-sdk-bedrockruntime` + `aws-sdk-s3`). The runtime stages the input file to S3 (from the gateway's FileStore bytes when bridging) and references it in the job submission. The output file materialises back into the gateway FileStore when the job completes.

Status mapping from AWS lifecycle:
- `Submitted` → `Validating`
- `InProgress` → `InProgress`
- `Completed` → `Completed`
- `Failed` → terminal failure
- `Stopping` → `Cancelling`
- `Stopped` → `Cancelled`

### Cross-format JSONL translation

A built-in OpenAI → Anthropic-on-Bedrock JSONL translator lets callers submit a single OpenAI-shaped input file and have it run on Anthropic models served via Bedrock. Per-line semantics:

- OpenAI ChatCompletion body → Anthropic Messages body (system → `system` field, role mapping, tool-call shapes).
- One JSONL line → one Anthropic batch entry.

Other cross-format translations (Anthropic → Bedrock-native, OpenAI → Gemini, etc.) are not implemented today.

## File bridging

When the input `file_id` references a gateway-managed `/v1/files` entry (`purpose=batch`), the gateway uploads the bytes to upstream's file API on first submit and records the upstream id under `metadata.llmrails.gateway_input_file_id` in the batch entity. Subsequent polls + cancels use the upstream id; the operator's original gateway id remains queryable for cross-system traceability.

Cross-key references return 403 — a caller can only batch files they own.

## Helm configuration

Two opt-in toggles in `charts/llmrails/values.yaml`:

```yaml
outbox:
  enabled: false
  persistence:
    enabled: false
batches:
  enabled: false
  path: /var/lib/llmrails/batches.db
  persistence:
    enabled: false
    size: 10Gi
    storageClass: ""
    accessModes: [ReadWriteOnce]
```

When EITHER `outbox.persistence.enabled` OR `batches.persistence.enabled` is true, the chart switches the workload from `Deployment` to `StatefulSet` with per-subsystem `volumeClaimTemplates`. Both subsystems can share the StatefulSet — each gets its own PVC.

The four combinations (default / batches-only-emptyDir / batches+PVC / both+PVC) are tested in CI's helm-smoke job.

## Metrics

| Metric | Labels | Notes |
|---|---|---|
| `llmrails_batch_jobs_total` | `provider`, `terminal_status` | Counter incremented once per job on its transition into a terminal state. |
| `llmrails_batch_jobs_active` | `provider` | Gauge of jobs the poller is currently supervising. |
| `llmrails_batch_poll_total` | `provider`, `result`={`success`,`transient_failure`,`hard_failure`,`unsupported`} | Counter per poll attempt. Drives alerting on stuck pollers. |
| `llmrails_batch_job_duration_seconds` | — | Histogram of end-to-end batch wall-time. |

## Limitations

- **Per-pod state.** SQLite lives next to the pod; multi-pod deployments need affinity (StatefulSet) so each batch always polls from the same pod. Cross-pod query is not supported in v0.2.x.
- **Cross-format JSONL is OpenAI → Anthropic-on-Bedrock only.** Other directions land as follow-ups when operator demand surfaces.
- **No retry on hard failure.** A `hard_failure` poll result marks the job terminal with `error`; the operator decides whether to resubmit.

## Related

- [Routes](./routes) — batch endpoint dispatch follows the same route resolution as chat completions.
- [Files API](../reference/admin-api) — input/output files use the same `/v1/files` storage layer (purpose `batch`).
- [Multimodal](./multimodal) — sibling feature for vision input; uses the same FileStore + per-key isolation pattern.
