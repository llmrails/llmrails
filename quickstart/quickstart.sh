#!/usr/bin/env sh
set -e

REPO="llmrails/llmrails"

# Resolve this script's directory so we can copy the bundled compose + config.
SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"

# --- Colors ---
info()  { printf '\033[1;34m[llmrails]\033[0m %s\n' "$1"; }
ok()    { printf '\033[1;32m[llmrails]\033[0m %s\n' "$1"; }
err()   { printf '\033[1;31m[llmrails]\033[0m %s\n' "$1" >&2; }

# --- Preflight checks ---
check_commands() {
    if ! command -v docker >/dev/null 2>&1; then
        err "Docker is not installed. Please install it from https://docs.docker.com/get-docker/"
        exit 1
    fi
    if ! docker compose version >/dev/null 2>&1; then
        err "Docker Compose V2 plugin is required. Please install Docker Compose V2."
        exit 1
    fi
    if ! docker info >/dev/null 2>&1; then
        err "Docker daemon is not running. Please start Docker and try again."
        exit 1
    fi
    if [ ! -f "${SCRIPT_DIR}/docker-compose.yaml" ] || [ ! -f "${SCRIPT_DIR}/config.yaml" ]; then
        err "Bundled docker-compose.yaml and config.yaml not found next to quickstart.sh."
        err "Run this script from inside a cloned llmrails repo (quickstart/ directory)."
        exit 1
    fi
}

# --- Portable sed -i ---
sedi() {
    if sed --version >/dev/null 2>&1; then
        sed -i "$@"
    else
        sed -i '' "$@"
    fi
}

# --- Generate random hex string ---
rand_hex() {
    if command -v openssl >/dev/null 2>&1; then
        openssl rand -hex 16
    elif [ -c /dev/urandom ]; then
        head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n'
    else
        err "Cannot generate random key. Install openssl or ensure /dev/urandom is available."
        exit 1
    fi
}

# --- Main ---
main() {
    info "llmrails Quick Start"
    info "================="
    echo

    check_commands

    LLMRAILS_DIR="${LLMRAILS_DIR:-$HOME/.llmrails}"
    mkdir -p "$LLMRAILS_DIR"

    ADMIN_KEY=$(rand_hex)

    info "Staging configuration files in ${LLMRAILS_DIR}..."
    cp "${SCRIPT_DIR}/docker-compose.yaml" "${LLMRAILS_DIR}/docker-compose.yaml"
    cp "${SCRIPT_DIR}/config.yaml" "${LLMRAILS_DIR}/config.yaml"

    # Replace default admin key with a random one
    sedi "s/key: admin/key: ${ADMIN_KEY}/" "${LLMRAILS_DIR}/config.yaml"

    info "Starting llmrails and etcd..."
    cd "$LLMRAILS_DIR"
    docker compose pull || { err "Failed to pull images. Check your network and try again."; exit 1; }
    docker compose up -d

    info "Waiting for llmrails to be ready..."
    i=0
    while [ $i -lt 30 ]; do
        if curl -sf http://127.0.0.1:3001/openapi >/dev/null 2>&1; then
            break
        fi
        i=$((i + 1))
        sleep 1
    done

    if [ $i -ge 30 ]; then
        err "llmrails did not start within 30 seconds. Check logs with: docker compose -f ${LLMRAILS_DIR}/docker-compose.yaml logs"
        exit 1
    fi

    echo
    ok "llmrails is running!"
    echo
    echo "  Proxy API:   http://127.0.0.1:3000"
    echo "  Admin API:   http://127.0.0.1:3001/llmrails/admin"
    echo "  Admin UI:    http://127.0.0.1:3001/ui"
    echo "  API Docs:    http://127.0.0.1:3001/openapi"
    echo "  Admin Key:   ${ADMIN_KEY}"
    echo
    echo "  Export it:    export ADMIN_KEY=${ADMIN_KEY}"
    echo
    echo "  Next steps:"
    echo "    1. Open the Admin UI to configure models and API keys."
    echo "    2. Or use the Admin API directly (see docs)."
    echo
    echo "  Documentation: https://github.com/${REPO}#readme"
    echo
    echo "  Stop llmrails:   cd ${LLMRAILS_DIR} && docker compose down"
    echo
}

main "$@"
