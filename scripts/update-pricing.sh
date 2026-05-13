#!/usr/bin/env bash
# Refresh the vendored pricing table from BerriAI/litellm.
#
# Usage: scripts/update-pricing.sh
#
# Run from the repo root or any subdirectory. Writes to
# crates/llmrails-core/data/pricing.json and prints a one-line diff summary so
# the change is reviewable. Failures (network, non-200, empty body) exit
# non-zero and leave the existing file in place.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SOURCE_URL="https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json"
TARGET="$REPO_ROOT/crates/llmrails-core/data/pricing.json"
TMP="$(mktemp)"
trap 'rm -f "$TMP"' EXIT

echo "→ fetching $SOURCE_URL"
http_status=$(curl -fsSL -o "$TMP" -w '%{http_code}' "$SOURCE_URL")
if [[ "$http_status" != "200" ]]; then
  echo "✗ unexpected HTTP $http_status" >&2
  exit 1
fi

if [[ ! -s "$TMP" ]]; then
  echo "✗ downloaded file is empty" >&2
  exit 1
fi

# Cheap sanity check: must be JSON with a sample_spec key.
if ! grep -q '"sample_spec"' "$TMP"; then
  echo "✗ downloaded file does not look like the LiteLLM pricing table" >&2
  exit 1
fi

if cmp -s "$TMP" "$TARGET"; then
  echo "  no changes; pricing table is already current"
  exit 0
fi

old_models=$(grep -c '"litellm_provider"' "$TARGET" || true)
new_models=$(grep -c '"litellm_provider"' "$TMP")
echo "  models: $old_models → $new_models"

mv "$TMP" "$TARGET"
trap - EXIT

echo "✓ wrote $TARGET"
echo "  run \`cargo test -p llmrails-core --lib pricing\` to verify the new file parses"
