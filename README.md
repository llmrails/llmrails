[![Build Status](https://github.com/llmrails/llmrails/actions/workflows/build.yaml/badge.svg?branch=main)](https://github.com/llmrails/llmrails/actions/workflows/build.yaml)
[![License](https://img.shields.io/badge/License-Apache%202.0-blue.svg)](https://github.com/llmrails/llmrails/blob/main/LICENSE)

<h1 align="center">llmrails</h1>

<p align="center">
  <strong>An open source, high-performance AI Gateway and LLM proxy built in Rust.</strong><br/>
  <em>Unified OpenAI-compatible API for OpenAI, Anthropic, Gemini, DeepSeek, and any OpenAI-compatible provider.</em><br/><br/>
  🦀 <strong>Rust</strong> • 🔌 <strong>OpenAI Compatible</strong> • 🗄️ <strong>etcd</strong>
</p>


## Why Teams Use llmrails as Their Enterprise AI Gateway

- 🦀 **Rust + Tokio** — Extreme performance with low resource footprint; ships as a single binary
- 🔌 **OpenAI-Compatible** — One API to call all LLMs; drop-in replacement with zero code changes
- ⚡ **Dynamic Config** — Hot-reload via etcd; update models and keys without restarting
- 🛡️ **Enterprise-Grade Control** — API key auth, rate limiting (RPM / TPM / concurrent), and per-model access control
- 📊 **Observability** — OpenTelemetry distributed tracing and Prometheus metrics out of the box
- 🎨 **Admin UI** — Built-in management dashboard for models, API keys, and a chat playground

---

## Features

### 🌐 OpenAI-Compatible Endpoint Surface

| Endpoint | Status | Provider Coverage |
|---|:---:|---|
| `POST /v1/chat/completions` | ✅ | All 18 providers |
| `POST /v1/messages` (Anthropic) | ✅ | Anthropic + bridge from any chat provider |
| `POST /v1/responses` | ✅ | OpenAI (native) + bridge |
| `POST /v1/embeddings` | ✅ | OpenAI, Azure, Gemini, … |
| `POST /v1/images/generations` | ✅ | OpenAI, Azure |
| `POST /v1/images/edits` | ✅ | OpenAI |
| `POST /v1/images/variations` | ✅ | OpenAI |
| `POST /v1/audio/transcriptions` | ✅ | OpenAI, Azure |
| `POST /v1/audio/translations` | ✅ | OpenAI, Azure |
| `POST /v1/audio/speech` | ✅ | OpenAI, Azure |
| `/v1/files` CRUD + `/content` | ✅ | Gateway-owned storage (local FS, S3-compatible) |
| `/v1/batches` CRUD + `/cancel` | ✅ | OpenAI + Anthropic Message Batches + Bedrock `CreateModelInvocationJob`; supervised poller + SQLite-backed state |
| `GET /healthz` / `GET /readyz` | ✅ | Kubernetes probe targets |

### 🌐 Multi-Provider Support

| Provider | Chat | Streaming | Embeddings | Images | Audio | Vision | Tools |
|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| 🟢 OpenAI | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| 🟠 Anthropic | ✅ | ✅ | — | — | — | ✅ | ✅ |
| 🔵 Gemini (OpenAI-compat) | ✅ | ✅ | ✅ | — | — | ✅ | ✅ |
| 🔵 Gemini Native | ✅ | ✅ | — | — | — | ✅ + Files API | ✅ |
| 🟣 Azure OpenAI | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| 🟡 Bedrock | ✅ | ✅ | — | — | — | ✅ | ✅ |
| 🐋 DeepSeek | ✅ | ✅ | — | — | — | — | ✅ |
| 🔌 OpenAI-Compatible | ✅ | ✅ | ✅ | — | — | depends | ✅ |

### 🖼️ Multimodal

- `image_url` schemes accepted on every chat-shape endpoint: inline `data:`, gateway-managed `file:<id>`, external `http(s)://`
- SSRF-hardened external fetcher when the upstream can't dereference URLs server-side (Bedrock, gemini-native) — blocks RFC1918 / loopback / link-local / multicast / IPv6 ULA at DNS-resolver layer
- Gemini Files API integration for oversized payloads — per-key, per-content-hash cache with 47h TTL; `file:<id>` over the route's inline ceiling auto-uploads and references `fileUri`
- Per-API-key file isolation; cross-key access returns 403
- See [`docs/features/multimodal.md`](./docs/features/multimodal.md)

### 🔌 Plugins

- WebAssembly plugin host with a stable ABI ([`docs/internals/plugins.md`](./docs/internals/plugins.md))
- Three reference plugins in [`examples/plugins/`](./examples/plugins) — rejection-at-edge, response-header injection, and a fail-closed maintenance-window gate
- Authoring guide and annotated examples in [`docs/guides/authoring-a-plugin.md`](./docs/guides/authoring-a-plugin.md) and [`docs/reference/plugin-examples.md`](./docs/reference/plugin-examples.md)

Plus Cohere, Groq, xAI, Fireworks, Mistral, Moonshot, ModelScope, OpenRouter, SiliconFlow, StepFun, Zhipu (chat-only).

### 🚦 Traffic Management

- Rate limiting — RPM, RPD, TPM, TPD, and concurrent request limits
- Per-model and per-key access control
- Request validation with JSON Schema
- Per-provider `reqwest::Client` bulkhead — slow upstreams cannot starve fast ones
- `Retry-After` honored on `429` with capped backoff
- Streaming response cache via SSE-frame capture + replay

### 🛡️ Security & Auth

- API key authentication on all proxy requests
- Per-key model allowlist
- Admin API key protection
- Optional OIDC admin auth (Okta / Auth0 / Keycloak / Google) with `groups`-claim → RBAC mapping

### 📊 Observability

- OpenTelemetry distributed tracing (Jaeger / Tempo / Honeycomb)
- W3C `traceparent` propagation to upstream providers — distributed traces stitch through the gateway
- OTel-pushed metrics with custom histogram buckets for LLM latency (covers o1/opus 30s-5min flows)
- Inter-token (TTBT) histogram, proxy-overhead histogram, cache hit/miss, upstream-attempt counter
- Structured logging via [`logforth`](https://crates.io/crates/logforth)

### 🎨 Admin & Management

- RESTful Admin API with OpenAPI spec + Scalar UI
- React-based Admin Dashboard
- Model CRUD / API Key CRUD / Chat Playground
- etcd-backed dynamic configuration (no restarts needed)
- Graceful degraded-mode boot when etcd is unreachable — serves from disk snapshot

### ☸️ Kubernetes

- Production-shaped Helm chart at [`charts/llmrails/`](./charts/llmrails) with autoscaling, ingress, PDB, NetworkPolicy, securityContext (non-root, read-only FS), and OTel exporter env wiring

---

## Architecture

```
Client → llmrails Gateway → [Auth] → [Model Validation] → [Rate Limit] → [Plugins] → Upstream Provider
                              ↓
                            etcd (config) ← Admin API ← Admin UI
```

---

## Quick Start

Requires Docker with the Compose plugin.

```bash
git clone https://github.com/llmrails/llmrails.git
cd llmrails/quickstart
./quickstart.sh
```

The script copies `docker-compose.yaml` and `config.yaml` to `~/.llmrails/`, generates a random Admin Key, and starts llmrails with etcd. When it finishes, it prints your Admin Key and the URLs:

- Proxy API: `http://127.0.0.1:3000`
- Admin API: `http://127.0.0.1:3001/llmrails/admin`
- Admin UI:  `http://127.0.0.1:3001/ui`
- API Docs:  `http://127.0.0.1:3001/openapi`

Stop with `cd ~/.llmrails && docker compose down`.

For model configuration and your first request, see the [Quick Start documentation](docs/getting-started/quick-start.md).

---

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md) for the full contribution guide including branching, code style, and PR expectations.

### Prerequisites

- [Rust](https://rustup.rs/) (latest stable)
- [Node.js](https://nodejs.org/) LTS + [pnpm](https://pnpm.io/) (`corepack enable pnpm`)
- [Docker](https://docs.docker.com/get-docker/) & Docker Compose (for etcd and the test environment)
- `protobuf-compiler` — `sudo apt install protobuf-compiler` (Debian/Ubuntu) or `brew install protobuf` (macOS)

### Build & Run

1. Build the UI (bundled into the gateway binary)

    ```bash
    cargo build -p llmrails-admin-ui --features build-ui
    ```

    Or, for UI-only development with hot reload:

    ```bash
    cd crates/admin-ui/ui
    pnpm install --frozen-lockfile
    pnpm dev
    ```

2. Build & run the gateway

    ```bash
    cargo run
    ```

    > If you skip step 1, the gateway still builds and starts; the `/ui` route just returns 404 until UI assets are embedded.

## Roadmap

- [ ] Guardrails: content filtering and safety checks
- [ ] Load Balancing / Fallback: across providers
- [ ] Cost tracking & usage analytics
- [ ] Semantic caching: cache responses based on query intent, not exact match
- [x] More providers: Azure, Bedrock, plus 14 OpenAI-compatible aggregators (OpenRouter, Groq, Fireworks, xAI, Mistral, DeepSeek, …)
- [x] Kubernetes Helm chart (autoscaling + ingress + PDB + NetworkPolicy in [`charts/llmrails/`](./charts/llmrails))
- [x] Protocol surfaces
    - [x] OpenAI Responses API
    - [x] Anthropic Messages API
    - [x] Google Gemini GenerateContent API (`gemini-native` provider)
- [x] Multimodal: Image inputs end-to-end across OpenAI / Anthropic / Bedrock / Gemini (audio + video on the roadmap)
- [x] MCP proxy ([`docs/features/mcp.md`](./docs/features/mcp.md))
- [x] Batches API across OpenAI / Anthropic / Bedrock ([`docs/features/batches.md`](./docs/features/batches.md))
- [x] Semantic cache with shadow-mode rollout ([`docs/features/semantic-cache.md`](./docs/features/semantic-cache.md))
- [x] WASM plugin host with stable ABI + three reference plugins (fail-open rejection, response mutation, fail-closed window gate) ([`docs/internals/plugins.md`](./docs/internals/plugins.md))
- [ ] Audio + video multimodal inputs
- [ ] More providers: Ollama, vLLM-compatible aggregators
- [ ] Performance benchmarks + regression detection in CI
- [x] Live demo / playground via docker-compose ([`examples/demo/`](./examples/demo/))
- [ ] Public docs site — Mintlify config in [`docs/`](./docs/), deployment pending sister-repo setup

## Community

- Contribute via [CONTRIBUTING.md](CONTRIBUTING.md) — setup, code style, and PR guidelines
- Join our [Discord server](https://discord.gg/mAZzcRtP) for real-time chat with the community and maintainers
- Use [GitHub Discussions](https://github.com/llmrails/llmrails/discussions) for questions, ideas, and architecture discussions
- Use [GitHub Issues](https://github.com/llmrails/llmrails/issues) for bug reports, feature requests, and actionable tasks
- Follow repository activity for ongoing documentation and product updates

---

## License

This project is licensed under the [Apache License 2.0](LICENSE).
