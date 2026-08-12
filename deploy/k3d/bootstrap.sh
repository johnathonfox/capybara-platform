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
# Alpaca PAPER credentials, passed through from the environment only — there is
# no default and nothing is generated, because a random string would arm the
# order path against a broker that rejects it. Supply them the same way as any
# other override:
#
#   set -a; source .env; set +a; ./deploy/k3d/bootstrap.sh
#
# Leave them unset and the cluster comes up exactly as before: feed-handlers
# logs "alpaca credentials absent; feed disabled (health only)" and core-api
# serves no order path. That is a legitimate configuration, not a failure, so
# this does not abort — but it is worth knowing which one you got, hence the
# closing message.
#
# These are PAPER keys. The local overlay deliberately leaves
# ALPACA_TRADING_REST_URL unset so core-api's default
# (https://paper-api.alpaca.markets) applies; live credentials belong only in
# the live account (CLAUDE.md principle 7) and must never be sourced from a
# developer .env.
ALPACA_KEY_ID="${ALPACA_KEY_ID:-}"
ALPACA_SECRET_KEY="${ALPACA_SECRET_KEY:-}"

# Built as an array so the two Alpaca keys can be omitted entirely rather than
# written as empty strings — an empty ALPACA_KEY_ID is not the same as an absent
# one. `SubmitConfig::from_env` reads it with `std::env::var`, which accepts ""
# happily, and every broker request then fails 401 in a way that reads as a
# credential problem rather than a configuration one.
secret_args=(
  --from-literal=POSTGRES_PASSWORD="$POSTGRES_PASSWORD"
  --from-literal=PGPASSWORD="$POSTGRES_PASSWORD"
  --from-literal=BOT_SERVICE_TOKEN="$BOT_SERVICE_TOKEN"
  --from-literal=MCP_API_TOKEN="$MCP_API_TOKEN"
)
if [ -n "$ALPACA_KEY_ID" ] && [ -n "$ALPACA_SECRET_KEY" ]; then
  secret_args+=(
    --from-literal=ALPACA_KEY_ID="$ALPACA_KEY_ID"
    --from-literal=ALPACA_SECRET_KEY="$ALPACA_SECRET_KEY"
  )
  broker_state="broker credentials supplied (PAPER)"
else
  broker_state="NO broker credentials - trading disabled, market data only"
fi

kubectl -n trading create secret generic trading-secrets \
  "${secret_args[@]}" \
  --dry-run=client -o yaml | kubectl apply -f -

echo "k3d cluster '${CLUSTER}' ready (dev trading-secrets created; ${broker_state})."
echo "Next: 'tilt up' (or 'just dev')."
# Reminder, because it has cost real time: this Secret and the trading-config
# ConfigMap both use a stable name (disableNameSuffixHash), so changing either
# leaves every Deployment spec byte-identical and Kubernetes rolls NOTHING.
# Re-running this script updates the stored values while every running pod keeps
# the old ones. After changing a credential:
#   kubectl -n trading rollout restart deploy
