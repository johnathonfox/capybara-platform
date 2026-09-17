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
# Alpaca PAPER credentials are passed through, never generated — a random
# string would arm the order path against a broker that rejects it. Supply them
# on the first bootstrap the same way as any other override:
#
#   set -a; source .env; set +a; ./deploy/k3d/bootstrap.sh
#
# Absent keys do not abort this script: a cluster with no broker credentials is
# a configuration someone can want, but NOT with the local overlay as it stands
# (SUBMIT_ENABLED/RECONCILE_ENABLED=true make core-api fail at boot without
# them), so the script names the missing keys when that combination arises.
#
# These are PAPER keys. The local overlay deliberately leaves
# ALPACA_TRADING_REST_URL unset so core-api's default
# (https://paper-api.alpaca.markets) applies; live credentials belong only in
# the live account (CLAUDE.md principle 7) and must never be sourced from a
# developer .env.
#
# LLM credentials for the strategy factory are passed through the same way and
# for the same reason: nothing is generated, because a random string would not
# fail loudly — `llm::gate::provider_from_env` falls back to a MOCK provider
# when no key is present, and agent-runner then logs `llm provider resolved
# mode=mock` and runs the whole factory against a model that invents its
# answers.
#
# Pass-through keys follow the same precedence as the generated ones above: a
# NON-EMPTY env var, then whatever the cluster already stores, else absent. An
# empty env var never blanks a stored key (a `.env` line like `KEY=` exports
# ""). Before #117 these came from the environment only, and the Secret is
# rebuilt by `create --dry-run | apply` — whose three-way merge DELETES a key
# the previous apply wrote and this one omits. So re-running this script
# without `.env` sourced silently removed every vendor key, and with the local
# overlay's RECONCILE_ENABLED=true core-api then panicked at its next restart.
# Every key read below is `:-`-defaulted: under `set -u` a bare
# `$MOONSHOT_API_KEY` used to abort the whole bootstrap after the cluster
# existed but before this Secret did, leaving Postgres unable to start.
#
# Rotating one on purpose still works — pass the new value in. Removing one on
# purpose is a deliberate act, not a side effect of a missing env var:
#   kubectl -n trading patch secret trading-secrets --type=json \
#     -p '[{"op":"remove","path":"/data/<KEY>"}]'
passthrough() {
  local value="${!1:-}"
  if [ -z "$value" ]; then
    value="$(existing_secret "$1")"
  fi
  printf '%s' "$value"
}

# Keys kept from the existing Secret rather than supplied this run. Names only:
# nothing this script prints may ever contain a value.
kept=()

# Built as an array so absent keys can be omitted entirely rather than written
# as empty strings — an empty ALPACA_KEY_ID is not the same as an absent one.
# `SubmitConfig::from_env` reads it with `std::env::var`, which accepts ""
# happily, and every broker request then fails 401 in a way that reads as a
# credential problem rather than a configuration one.
secret_args=(
  --from-literal=POSTGRES_PASSWORD="$POSTGRES_PASSWORD"
  --from-literal=PGPASSWORD="$POSTGRES_PASSWORD"
  --from-literal=BOT_SERVICE_TOKEN="$BOT_SERVICE_TOKEN"
  --from-literal=MCP_API_TOKEN="$MCP_API_TOKEN"
)
managed_keys=" POSTGRES_PASSWORD PGPASSWORD BOT_SERVICE_TOKEN MCP_API_TOKEN "

# The Alpaca keys are a PAIR: a key id from the environment must never be
# matched with a stored secret from some other account's key, so they are taken
# together from one source or not at all.
managed_keys+="ALPACA_KEY_ID ALPACA_SECRET_KEY "
env_alpaca_id="${ALPACA_KEY_ID:-}"
env_alpaca_secret="${ALPACA_SECRET_KEY:-}"
alpaca_id=""
alpaca_secret=""
if [ -n "$env_alpaca_id" ] && [ -n "$env_alpaca_secret" ]; then
  alpaca_id="$env_alpaca_id"
  alpaca_secret="$env_alpaca_secret"
  broker_state="broker credentials supplied (PAPER)"
else
  if [ -n "$env_alpaca_id" ]; then
    echo "WARNING: ALPACA_KEY_ID is set but ALPACA_SECRET_KEY is not; ignoring the half pair." >&2
  elif [ -n "$env_alpaca_secret" ]; then
    echo "WARNING: ALPACA_SECRET_KEY is set but ALPACA_KEY_ID is not; ignoring the half pair." >&2
  fi
  stored_alpaca_id="$(existing_secret ALPACA_KEY_ID)"
  stored_alpaca_secret="$(existing_secret ALPACA_SECRET_KEY)"
  if [ -n "$stored_alpaca_id" ] && [ -n "$stored_alpaca_secret" ]; then
    alpaca_id="$stored_alpaca_id"
    alpaca_secret="$stored_alpaca_secret"
    kept+=(ALPACA_KEY_ID ALPACA_SECRET_KEY)
    broker_state="broker credentials kept from the existing Secret (PAPER)"
  else
    broker_state="NO broker credentials - trading disabled, market data only"
  fi
fi
if [ -n "$alpaca_id" ]; then
  secret_args+=(
    --from-literal=ALPACA_KEY_ID="$alpaca_id"
    --from-literal=ALPACA_SECRET_KEY="$alpaca_secret"
  )
fi

# Kimi (MOONSHOT_API_KEY), from Moonshot AI, is optional like the other two:
# absent simply means LLM_PROVIDER=kimi is unselectable (a boot error, never a
# silent downgrade).
llm_state="NO llm credentials - factory runs against a MOCK provider"
have_moonshot=""
for key in ANTHROPIC_API_KEY DEEPSEEK_API_KEY MOONSHOT_API_KEY; do
  managed_keys+="$key "
  value="$(passthrough "$key")"
  [ -n "$value" ] || continue
  [ -n "${!key:-}" ] || kept+=("$key")
  secret_args+=(--from-literal="$key=$value")
  llm_state="llm credentials supplied"
  [ "$key" != MOONSHOT_API_KEY ] || have_moonshot=1
done

# Anything else already in the Secret — a key added by hand, or by a later
# version of this script — is carried forward as it is, for the same reason.
while IFS= read -r key; do
  [ -n "$key" ] || continue
  case "$managed_keys" in *" $key "*) continue ;; esac
  secret_args+=(--from-literal="$key=$(existing_secret "$key")")
  kept+=("$key")
done < <(kubectl -n trading get secret trading-secrets \
  -o 'go-template={{range $k, $v := .data}}{{$k}}{{"\n"}}{{end}}' 2>/dev/null || true)

kubectl -n trading create secret generic trading-secrets \
  "${secret_args[@]}" \
  --dry-run=client -o yaml | kubectl apply -f -

# Name the keys a service in the LOCAL overlay needs but did not get, so an
# armed cluster that is about to crash-loop says why here rather than in a pod
# log later. Read from the overlay rather than assumed, so disarming it there
# silences the warning.
local_overlay="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)/deploy/k8s/overlays/local/kustomization.yaml"
if [ -z "$alpaca_id" ] && grep -Eq '^[[:space:]]*-[[:space:]]*(RECONCILE_ENABLED|SUBMIT_ENABLED)=true' "$local_overlay"; then
  echo "WARNING: ALPACA_KEY_ID and ALPACA_SECRET_KEY are missing, but the local overlay sets" \
    "SUBMIT_ENABLED/RECONCILE_ENABLED=true, so core-api will fail at boot. Supply them:" \
    "set -a; source .env; set +a; ./deploy/k3d/bootstrap.sh" >&2
fi
if grep -Eq '^[[:space:]]*-[[:space:]]*LLM_PROVIDER=kimi' "$local_overlay" \
  && [ -z "$have_moonshot" ]; then
  echo "WARNING: MOONSHOT_API_KEY is missing, but the local overlay sets LLM_PROVIDER=kimi," \
    "so agent-runner will fail at boot." >&2
fi
if [ "${#kept[@]}" -gt 0 ]; then
  echo "kept from the existing trading-secrets (no new value supplied): ${kept[*]}"
fi

# The factory's prompts and brief schedule, mounted into agent-runner rather
# than baked into the image — CLAUDE.md keeps prompts as hot-reloadable data
# files, "never compiled in", and the runtime image carries only the binary.
#
# This is a first-boot seed, NOT the only path any more. The same script runs
# as a Tilt `local_resource` watching both inputs, so editing a prompt
# re-applies it without re-running this bootstrap. That gap was `F-6`, found on
# 2026-08-16: the cluster was running a prompt one commit behind, and had never
# received a fix at all, while every pod reported healthy.
"$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)/scripts/sync-agent-configmaps.sh"

echo "k3d cluster '${CLUSTER}' ready (dev trading-secrets created; ${pg_state}; ${broker_state}; ${llm_state})."
echo "Next: 'tilt up' (or 'just dev')."
# Reminder, because it has cost real time: this Secret and the trading-config
# ConfigMap both use a stable name (disableNameSuffixHash), so changing either
# leaves every Deployment spec byte-identical and Kubernetes rolls NOTHING.
# Re-running this script updates the stored values while every running pod keeps
# the old ones. After changing a credential:
#   kubectl -n trading rollout restart deploy
