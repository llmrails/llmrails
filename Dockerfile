# Stage 1: Build UI
FROM node:lts-slim AS ui-builder
RUN corepack enable pnpm
WORKDIR /app
COPY crates/admin-ui/ui/package.json crates/admin-ui/ui/pnpm-lock.yaml ./ui/
RUN cd ui && pnpm install --frozen-lockfile
COPY crates/admin-ui/ui/ ./ui/
RUN cd ui && pnpm build
# Vite writes to ../ui-dist/ → /app/ui-dist/

# Stage 2: Build Rust binary
FROM rust:bookworm AS builder
RUN apt-get update && apt-get install -y protobuf-compiler pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY Cargo.toml Cargo.lock build.rs ./
COPY src/ src/
COPY crates/ crates/
# Pre-built UI from stage 1 (matches rust_embed folder = "ui-dist/" in crates/admin-ui/src/lib.rs)
COPY --from=ui-builder /app/ui-dist/ crates/admin-ui/ui-dist/
RUN cargo build --locked --release --features wasm-plugins

# Stage 3: Runtime (Google Distroless — minimal CVE surface)
# cc-debian12 already includes OpenSSL, CA certificates, and tzdata.
FROM gcr.io/distroless/cc-debian12:nonroot

COPY --from=builder /app/target/release/llmrails /usr/local/bin/llmrails
COPY config.yaml /etc/llmrails/config.yaml

EXPOSE 3000 3001
WORKDIR /etc/llmrails
ENTRYPOINT ["llmrails"]
