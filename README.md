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

### 🌐 Multi-Provider Support

| Provider | Chat Completions | Streaming | Embeddings |
|---|:---:|:---:|:---:|
| 🟢 OpenAI | ✅ | ✅ | ✅ |
| 🟠 Anthropic | ✅ | ✅ | — |
| 🔵 Gemini | ✅ | ✅ | ✅ |
| 🐋 DeepSeek | ✅ | ✅ | — |
| 🔌 OpenAI-Compatible | ✅ | ✅ | ✅ |

### 🚦 Traffic Management

- Rate limiting — RPM, RPD, TPM, TPD, and concurrent request limits
- Per-model and per-key access control
- Request validation with JSON Schema

### 🛡️ Security & Auth

- API key authentication on all proxy requests
- Per-key model allowlist
- Admin API key protection

### 📊 Observability

- OpenTelemetry distributed tracing (Jaeger / Zipkin)
- Prometheus metrics export
- Structured logging via [`logforth`](https://crates.io/crates/logforth)

### 🎨 Admin & Management

- RESTful Admin API with OpenAPI spec + Scalar UI
- React-based Admin Dashboard
- Model CRUD / API Key CRUD / Chat Playground
- etcd-backed dynamic configuration (no restarts needed)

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
- [ ] More providers: Azure, Bedrock, Ollama...
- [ ] Kubernetes Helm chart
- [ ] New protocol support
    - [ ] OpenAI Responses API
    - [ ] Anthropic Messages API
    - [ ] Google Gemini GenerateContent API
- [ ] Multimodal APIs: Image, audio, video
- [ ] MCP proxy

## Community

- Contribute via [CONTRIBUTING.md](CONTRIBUTING.md) — setup, code style, and PR guidelines
- Join our [Discord server](https://discord.gg/mAZzcRtP) for real-time chat with the community and maintainers
- Use [GitHub Discussions](https://github.com/llmrails/llmrails/discussions) for questions, ideas, and architecture discussions
- Use [GitHub Issues](https://github.com/llmrails/llmrails/issues) for bug reports, feature requests, and actionable tasks
- Follow repository activity for ongoing documentation and product updates

---

## License

This project is licensed under the [Apache License 2.0](LICENSE).
