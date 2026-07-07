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

# Dev-only Secret. Password defaults to a random throwaway (override by exporting
# POSTGRES_PASSWORD). Never checked in; prod projects this from Secrets Manager.
POSTGRES_PASSWORD="${POSTGRES_PASSWORD:-$(openssl rand -hex 16)}"
kubectl -n trading create secret generic trading-secrets \
  --from-literal=POSTGRES_PASSWORD="$POSTGRES_PASSWORD" \
  --dry-run=client -o yaml | kubectl apply -f -

echo "k3d cluster '${CLUSTER}' ready (dev trading-secrets created). Next: 'tilt up' (or 'just dev')."
