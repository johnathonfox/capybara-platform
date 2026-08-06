#!/usr/bin/env bash
# Create the local k3d cluster + registry for `just dev`. Idempotent.
set -euo pipefail
CLUSTER=capybara
REGISTRY=capybara-registry
REG_PORT=5000

command -v k3d >/dev/null || { echo "k3d not installed — see https://k3d.io"; exit 1; }
command -v kubectl >/dev/null || { echo "kubectl not installed"; exit 1; }

k3d registry create "$REGISTRY" --port "$REG_PORT" 2>/dev/null || true
if ! k3d cluster list 2>/dev/null | awk 'NR>1{print $1}' | grep -qx "$CLUSTER"; then
  k3d cluster create "$CLUSTER" \
    --registry-use "k3d-${REGISTRY}:${REG_PORT}" \
    --agents 1 \
    --port "8080:80@loadbalancer" \
    --wait
fi
kubectl create namespace trading --dry-run=client -o yaml | kubectl apply -f -

# Dev-only Secret. Values default to random throwaways (override by exporting
# the matching env var). Never checked in; prod projects this from Secrets
# Manager. BOT_SERVICE_TOKEN is the service-to-service bearer (core-api accepts
# it, mcp-server presents it); MCP_API_TOKEN gates mcp-server's /mcp endpoint —
# both must be present for mcp-server to serve MCP (else it runs health-only).
POSTGRES_PASSWORD="${POSTGRES_PASSWORD:-$(openssl rand -hex 16)}"
BOT_SERVICE_TOKEN="${BOT_SERVICE_TOKEN:-$(openssl rand -hex 32)}"
MCP_API_TOKEN="${MCP_API_TOKEN:-$(openssl rand -hex 32)}"
# PGPASSWORD is the SAME value under a second key, and it is not redundant.
# `envFrom` projects secret KEYS as env var names verbatim — it cannot rename —
# so a service reading PGPASSWORD never sees POSTGRES_PASSWORD. Without this key
# every service silently fell back to `env_or("PGPASSWORD", "trading")` while
# Postgres had initialised with the random value above, and the whole stack ran
# health-only against a database it could not authenticate to. Postgres itself
# reads POSTGRES_PASSWORD (secretKeyRef in infra.yaml), so both keys are needed.
kubectl -n trading create secret generic trading-secrets \
  --from-literal=POSTGRES_PASSWORD="$POSTGRES_PASSWORD" \
  --from-literal=PGPASSWORD="$POSTGRES_PASSWORD" \
  --from-literal=BOT_SERVICE_TOKEN="$BOT_SERVICE_TOKEN" \
  --from-literal=MCP_API_TOKEN="$MCP_API_TOKEN" \
  --dry-run=client -o yaml | kubectl apply -f -

echo "k3d cluster '${CLUSTER}' ready (dev trading-secrets created). Next: 'tilt up' (or 'just dev')."
