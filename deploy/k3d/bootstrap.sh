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

# Read a value the cluster already stores. Empty output is the "nothing stored"
# answer — including on a first bootstrap, where neither the Secret nor the
# cluster exists yet — so every failure here is swallowed on purpose.
existing_secret() {
  kubectl -n trading get secret trading-secrets -o "jsonpath={.data.$1}" 2>/dev/null \
    | base64 -d 2>/dev/null || true
}

# Precedence: an explicit env var, then whatever the cluster already holds, then
# a fresh random value.
#
# That middle step is not tidiness. `postgres` initialised its data directory
# with the password from the FIRST bootstrap and keeps it in the PV forever, so
# minting a new one on a re-run left every database-backed service failing
# `password authentication failed for user "trading"` against a database that
# was working perfectly — core-api, consolidator and strategy-controller all at
# once, with nothing in any diff to explain it. Re-running this script must not
# rotate a credential nobody asked it to rotate. (2026-08-12, found during the
# O-3a verification; see docs/verification/2026-08-12-o-3a-deferred-boot.md.)
#
# Rotating on purpose still works — pass the value in:
#   POSTGRES_PASSWORD=… ./deploy/k3d/bootstrap.sh
# then ALTER the database role to match, because the PV will not follow:
#   kubectl -n trading exec deploy/postgres -- \
#     psql -U trading -d trading -c "ALTER USER trading PASSWORD '…'"
stored_pg_password="$(existing_secret POSTGRES_PASSWORD)"
POSTGRES_PASSWORD="${POSTGRES_PASSWORD:-$stored_pg_password}"
POSTGRES_PASSWORD="${POSTGRES_PASSWORD:-$(openssl rand -hex 16)}"
if [ -n "$stored_pg_password" ] && [ "$POSTGRES_PASSWORD" = "$stored_pg_password" ]; then
  pg_state="postgres password reused from the existing Secret"
else
  # Worth announcing: on a cluster whose postgres PV already exists, this is the
  # state that needs an ALTER USER before anything can authenticate.
  pg_state="postgres password NEWLY GENERATED"
fi

# Same reasoning: rotating these silently costs a `rollout restart` at best, and
# a bot-runtime stuck on `core-api returned 401: unauthenticated` at worst.
BOT_SERVICE_TOKEN="${BOT_SERVICE_TOKEN:-$(existing_secret BOT_SERVICE_TOKEN)}"
BOT_SERVICE_TOKEN="${BOT_SERVICE_TOKEN:-$(openssl rand -hex 32)}"
MCP_API_TOKEN="${MCP_API_TOKEN:-$(existing_secret MCP_API_TOKEN)}"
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

# LLM credentials for the strategy factory, passed through the same way and for
# the same reason: nothing is generated, because a random string would not fail
# loudly — `llm::gate::provider_from_env` falls back to a MOCK provider when no
# key is present, and agent-runner then logs `llm provider resolved mode=mock`
# and runs the whole factory against a model that invents its answers. Absent
# keys are a legitimate configuration (the factory simply produces nothing);
# absent keys with the scheduler ENABLED are not, hence the closing message.
ANTHROPIC_API_KEY="${ANTHROPIC_API_KEY:-}"
DEEPSEEK_API_KEY="${DEEPSEEK_API_KEY:-}"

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

llm_state="NO llm credentials - factory runs against a MOCK provider"
if [ -n "$ANTHROPIC_API_KEY" ]; then
  secret_args+=(--from-literal=ANTHROPIC_API_KEY="$ANTHROPIC_API_KEY")
  llm_state="llm credentials supplied"
fi
if [ -n "$DEEPSEEK_API_KEY" ]; then
  secret_args+=(--from-literal=DEEPSEEK_API_KEY="$DEEPSEEK_API_KEY")
  llm_state="llm credentials supplied"
fi

kubectl -n trading create secret generic trading-secrets \
  "${secret_args[@]}" \
  --dry-run=client -o yaml | kubectl apply -f -

# The factory's prompts and brief schedule, mounted into agent-runner rather
# than baked into the image — CLAUDE.md keeps prompts as hot-reloadable data
# files, "never compiled in", and the runtime image carries only the binary.
# Created from the real files under services/agent-runner/ so those stay the
# single source of truth; kustomize cannot read them, because a
# configMapGenerator may not reference paths outside its own root.
#
# No content hash on these, so editing a prompt does NOT roll the pod. That is
# the intended behaviour for prompts (PromptStore re-reads them), but the brief
# schedule is loaded once at startup — after editing factory_schedule.yaml, run
# `kubectl -n trading rollout restart deploy/agent-runner`.
kubectl -n trading create configmap agent-prompts \
  --from-file=services/agent-runner/prompts/ \
  --dry-run=client -o yaml | kubectl apply -f -
kubectl -n trading create configmap factory-schedule \
  --from-file=factory_schedule.yaml=services/agent-runner/factory_schedule.yaml \
  --dry-run=client -o yaml | kubectl apply -f -

echo "k3d cluster '${CLUSTER}' ready (dev trading-secrets created; ${pg_state}; ${broker_state}; ${llm_state})."
echo "Next: 'tilt up' (or 'just dev')."
# Reminder, because it has cost real time: this Secret and the trading-config
# ConfigMap both use a stable name (disableNameSuffixHash), so changing either
# leaves every Deployment spec byte-identical and Kubernetes rolls NOTHING.
# Re-running this script updates the stored values while every running pod keeps
# the old ones. After changing a credential:
#   kubectl -n trading rollout restart deploy
