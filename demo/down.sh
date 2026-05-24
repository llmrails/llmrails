#!/usr/bin/env bash
# Tear down the demo stack + clean docker volumes so the next
# `./up.sh` starts from a clean slate.

set -euo pipefail
cd "$(dirname "$0")"

if docker compose version >/dev/null 2>&1; then
  COMPOSE="docker compose"
else
  COMPOSE="docker-compose"
fi

echo "→ Tearing down llmrails demo stack ..."
$COMPOSE down -v --remove-orphans

echo "✓ Demo stack stopped + volumes purged."
