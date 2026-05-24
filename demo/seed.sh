#!/usr/bin/env bash
# Seed the demo gateway with:
#   - A Provider pointing at the mock-upstream
#   - A Model that resolves to that provider
#   - A Route named `demo-chat` exposing the model
#   - An ApiKey `demo-caller-key` that's allowed to call `demo-chat`
#
# Re-runnable: each call is idempotent against the admin API (PUT
# semantics where supported; the script swallows 409-conflict on
# re-runs so you can keep tweaking config.yaml + restarting).

set -euo pipefail

ADMIN_URL="${ADMIN_URL:-http://127.0.0.1:3001}"
ADMIN_KEY="${ADMIN_KEY:-demo-admin-key}"
PROXY_URL="${PROXY_URL:-http://127.0.0.1:3000}"
CALLER_KEY="${CALLER_KEY:-demo-caller-key}"

if ! command -v curl >/dev/null 2>&1; then
  echo "curl is required" >&2
  exit 1
fi

post() {
  local path="$1"
  local body="$2"
  curl --silent --show-error --fail-with-body \
    -X POST "${ADMIN_URL}${path}" \
    -H "Authorization: Bearer ${ADMIN_KEY}" \
    -H "Content-Type: application/json" \
    -d "${body}" || true
}

echo "→ Waiting for llmrails admin at ${ADMIN_URL}/healthz ..."
for i in $(seq 1 30); do
  if curl --silent --fail "${PROXY_URL}/healthz" >/dev/null 2>&1; then
    echo "  ready."
    break
  fi
  if [[ "$i" -eq 30 ]]; then
    echo "  llmrails did not come up after 30 attempts (5min). Aborting." >&2
    exit 1
  fi
  sleep 10
done

echo "→ Registering Provider 'mock-openai' pointing at the in-stack mock-upstream ..."
PROVIDER_ID=$(post /llmrails/admin/providers '{
  "name": "mock-openai",
  "type": "openai",
  "config": {
    "api_key": "demo-key-not-real",
    "api_base": "http://mock-upstream:8000/v1"
  }
}' | jq -r '.id // .name // empty')

if [[ -z "${PROVIDER_ID}" ]]; then
  PROVIDER_ID=$(curl --silent -H "Authorization: Bearer ${ADMIN_KEY}" \
    "${ADMIN_URL}/llmrails/admin/providers" | jq -r '.[] | select(.name=="mock-openai") | .id // .name')
fi
echo "  provider: ${PROVIDER_ID}"

echo "→ Registering Model 'sim-model' on the mock provider ..."
post /llmrails/admin/models "$(jq -n --arg pid "$PROVIDER_ID" '{
  name: "sim-model",
  model: "sim-model",
  provider_id: $pid
}')" >/dev/null

echo "→ Registering Route 'demo-chat' ..."
post /llmrails/admin/routes '{
  "name": "demo-chat",
  "strategy": "weighted",
  "attempts": [{ "model_name": "sim-model", "weight": 1 }],
  "cache": { "enabled": true, "ttl_seconds": 60 }
}' >/dev/null

echo "→ Registering caller ApiKey ..."
post /llmrails/admin/api_keys "$(jq -n --arg key "$CALLER_KEY" '{
  name: "demo-caller",
  key: $key,
  models: ["demo-chat"]
}')" >/dev/null

echo ""
echo "✓ Demo stack ready."
echo ""
echo "Try it:"
echo ""
echo "  curl ${PROXY_URL}/v1/chat/completions \\"
echo "    -H 'Authorization: Bearer ${CALLER_KEY}' \\"
echo "    -H 'Content-Type: application/json' \\"
echo "    -d '{"
echo "      \"model\": \"demo-chat\","
echo "      \"messages\": [{\"role\": \"user\", \"content\": \"hello from llmrails\"}]"
echo "    }'"
echo ""
echo "Dashboards: http://127.0.0.1:3030  (admin / admin)"
echo "Prometheus: http://127.0.0.1:9090"
echo ""
