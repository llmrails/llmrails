# llmrails — docker-compose demo

A single-host stack that brings up the gateway + a mock upstream + Prometheus + Grafana, pre-seeded with a Provider / Model / Route / ApiKey so a `curl` round-trips through the proxy in under 2 minutes. No real LLM keys required — the mock upstream echoes whatever you send.

## Quick start

```sh
cd demo
./up.sh
```

`up.sh` runs `docker compose up -d` and then `seed.sh`, which polls `/healthz` and registers the entities. When it finishes you'll see a `curl` command printed; paste it into your shell:

```sh
curl http://127.0.0.1:3000/v1/chat/completions \
  -H 'Authorization: Bearer demo-caller-key' \
  -H 'Content-Type: application/json' \
  -d '{
    "model": "demo-chat",
    "messages": [{"role": "user", "content": "hello from llmrails"}]
  }'
```

Response — the mock upstream is in echo mode, so the completion content mirrors what you sent.

## What's in the stack

| Service | URL | Purpose |
|---|---|---|
| llmrails proxy | http://127.0.0.1:3000 | The gateway. Where your `curl`s go. |
| llmrails admin | http://127.0.0.1:3001 | CRUD for providers / models / routes / api keys. Authenticated with `Authorization: Bearer demo-admin-key`. |
| mock-upstream | http://127.0.0.1:18000 | [`llm-d-inference-sim`](https://github.com/llm-d/llm-d-inference-sim) in echo mode. Exposed for debugging — usually only the gateway talks to it. |
| Prometheus | http://127.0.0.1:9090 | Scrapes the gateway every 5s. |
| Grafana | http://127.0.0.1:3030 | Login `admin / admin` (or anonymous viewer). Auto-loads the six [in-tree dashboards](../grafana/). |

## Drive traffic through the dashboards

After `up.sh` succeeds, run a few completions in a loop and open Grafana:

```sh
for _ in $(seq 1 30); do
  curl -s http://127.0.0.1:3000/v1/chat/completions \
    -H 'Authorization: Bearer demo-caller-key' \
    -H 'Content-Type: application/json' \
    -d '{
      "model": "demo-chat",
      "messages": [{"role": "user", "content": "ping"}]
    }' >/dev/null
done
```

Then visit http://127.0.0.1:3030/dashboards (filter by the `llmrails` tag). The overview, cache, and system-health dashboards should have data within seconds.

## What's seeded

`seed.sh` creates four entities:

| Entity | Name | Notes |
|---|---|---|
| Provider | `mock-openai` | OpenAI-type, pointed at `http://mock-upstream:8000/v1`. The `api_key` is `demo-key-not-real`; the mock ignores it. |
| Model | `sim-model` | Resolves to the provider above; `model` field is `sim-model` (what the mock expects). |
| Route | `demo-chat` | Weighted single-attempt route on `sim-model`. Response cache enabled (60s TTL) so retries demo the cache dashboard. |
| ApiKey | `demo-caller-key` | Allowed to call `demo-chat`. This is what `Authorization: Bearer …` carries on caller traffic. |

The admin key is `demo-admin-key` (set via `LLMRAILS_ADMIN_KEY` in the compose file). **Do not deploy this stack to anywhere that isn't your laptop** — keys are checked-in defaults.

## Tweaking

- **Swap in a real LLM provider:** edit `seed.sh` (or use the admin API directly) to register an `openai` / `anthropic` / `bedrock` provider with a real key. The mock-upstream service stays running but nothing routes to it.
- **Add more routes:** `curl ${ADMIN_URL}/llmrails/admin/routes -d ...` against `http://127.0.0.1:3001`. The admin API is documented at [`docs/reference/admin-api.md`](../docs/reference/admin-api.md).
- **Change retention or scrape intervals:** edit [`prometheus.yml`](./prometheus.yml).
- **Add your own dashboards:** drop JSON into `../grafana/dashboards/`; Grafana's file provider picks them up within ~30s.

## Tear down

```sh
./down.sh
```

Stops every service and **removes the volumes** so the next `./up.sh` starts from a clean slate. If you want to keep state across runs, replace the `down -v` in [`down.sh`](./down.sh) with plain `down`.

## Image source

The default `llmrails` image is `ghcr.io/llmrails/llmrails:dev` — the latest commit on `main`. Pin a release with `LLMRAILS_IMAGE=ghcr.io/llmrails/llmrails:0.3.0 ./up.sh`.

## Troubleshooting

| Symptom | Likely cause |
|---|---|
| `seed.sh` prints "llmrails did not come up after 30 attempts" | Container failed to start. `docker compose logs llmrails` will show why — most often a port conflict on 3000/3001 with something else on the host. |
| Grafana shows "No data" on every panel | Prometheus hasn't scraped yet (5s interval), or the gateway hasn't received any traffic. Drive a few `curl`s through `:3000` and wait a beat. |
| Chat completion returns 401 | You sent the request without `Authorization: Bearer demo-caller-key`, or seed.sh hasn't completed yet. |
| Chat completion returns 502 | Mock upstream isn't healthy. `docker compose logs mock-upstream`. |

## See also

- [`grafana/README.md`](../grafana/README.md) — what each dashboard shows + how to import into a non-demo Grafana.
- [`docs/getting-started/quick-start.md`](../docs/getting-started/quick-start.md) — production-shaped setup (no Grafana / mock-upstream baked in).
- [`docs/reference/admin-api.md`](../docs/reference/admin-api.md) — full Admin API spec, for when you want to register real providers.
