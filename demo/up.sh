#!/usr/bin/env bash
# Bring up the llmrails demo stack + seed entities so a curl can
# round-trip through the gateway to the mock upstream and back.

set -euo pipefail

cd "$(dirname "$0")"

if ! command -v docker >/dev/null 2>&1; then
  echo "docker (with Compose plugin) is required" >&2
  exit 1
fi

# Compose v2 syntax (`docker compose`); falls back to `docker-compose`
# for older installs.
if docker compose version >/dev/null 2>&1; then
  COMPOSE="docker compose"
elif command -v docker-compose >/dev/null 2>&1; then
  COMPOSE="docker-compose"
else
  echo "Neither 'docker compose' (v2) nor 'docker-compose' (v1) found" >&2
  exit 1
fi

echo "→ Starting llmrails demo stack ..."
$COMPOSE up -d

# seed.sh polls /healthz and bails after 5 minutes if the gateway
# doesn't come up — so we just defer to it for readiness.
./seed.sh
