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
#
# The Secret is rebuilt on every run and applied with `kubectl apply`, whose
# three-way merge DELETES a key the previous apply wrote and this one omits.
# So every key this script does not deliberately change must be read back and
# re-applied, and a failed READ must never be mistaken for "nothing stored":
# before #117 every read swallowed its errors (`2>/dev/null || true`), and a
# re-run against a flaky API, an expired context or an RBAC failure applied a
# Secret without the broker and LLM keys exactly like a re-run without `.env`.
#
# So the Secret is read ONCE, here, as `KEY base64` lines. Only a confirmed
# NotFound (a fresh cluster) means "nothing stored"; any other failure aborts
# before anything is applied. Values stay base64 from this read all the way to
# the apply — decoding into a shell variable would silently strip a trailing
# newline (`$(…)` does) — and are handed to kubectl on stdin as a manifest,
# never as argv, so they are not visible in the process list either.
read_err="$(mktemp)"
trap 'rm -f "$read_err"' EXIT
if stored_listing="$(kubectl -n trading get secret trading-secrets \
  -o 'go-template={{range $k, $v := .data}}{{$k}}{{" "}}{{$v}}{{"\n"}}{{end}}' 2>"$read_err")"; then
  secret_exists=1
elif grep -q '(NotFound)' "$read_err"; then
  secret_exists=""
  stored_listing=""
else
  # kubectl's own error names the object and the failure, never a value.
  echo "ERROR: could not read the existing trading-secrets, so re-applying it could" \
    "delete stored keys. Nothing was applied. kubectl said:" >&2
  head -n 3 "$read_err" >&2
  exit 1
fi

# The stored value of $1, still base64. Empty when absent.
stored_b64() {
  printf '%s\n' "$stored_listing" | awk -v k="$1" '$1 == k { print $2 }'
}

# base64 of $1 without line wrapping (portable: macOS base64 has no -w).
b64() {
  printf '%s' "$1" | base64 | tr -d '\n'
}

# The manifest's `data`, built as `"KEY":"base64"` pairs. Keys are fixed
# upper-case names and base64 needs no JSON escaping.
secret_data=""
put() {
  secret_data+="${secret_data:+,}\"$1\":\"$2\""
  managed_keys+="$1 "
}
managed_keys=" "

# Keys kept from the existing Secret rather than supplied this run. Names only:
# nothing this script prints may ever contain a value.
kept=()

# Precedence for the credentials this script can generate: an explicit
# (non-empty) env var, then whatever the cluster already holds, then a fresh
# random value.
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
generated_b64() { # KEY RANDOM_BYTES
  if [ -n "${!1:-}" ]; then
    b64 "${!1}"
  elif [ -n "$(stored_b64 "$1")" ]; then
    stored_b64 "$1"
  else
    b64 "$(openssl rand -hex "$2")"
  fi
}
stored_pg_b64="$(stored_b64 POSTGRES_PASSWORD)"
pg_b64="$(generated_b64 POSTGRES_PASSWORD 16)"
if [ -n "$stored_pg_b64" ] && [ "$pg_b64" = "$stored_pg_b64" ]; then
  pg_state="postgres password reused from the existing Secret"
else
  # Worth announcing: on a cluster whose postgres PV already exists, this is the
  # state that needs an ALTER USER before anything can authenticate.
  pg_state="postgres password NEWLY GENERATED"
fi
# PGPASSWORD is the SAME value under a second key, and it is not redundant.
# `envFrom` projects secret KEYS as env var names verbatim — it cannot rename —
# so a service reading PGPASSWORD never sees POSTGRES_PASSWORD. Without this key
# every service silently fell back to `env_or("PGPASSWORD", "trading")` while
# Postgres had initialised with the random value above, and the whole stack ran
# health-only against a database it could not authenticate to. Postgres itself
# reads POSTGRES_PASSWORD (secretKeyRef in infra.yaml), so both keys are needed.
put POSTGRES_PASSWORD "$pg_b64"
put PGPASSWORD "$pg_b64"

# Same reasoning: rotating these silently costs a `rollout restart` at best, and
# a bot-runtime stuck on `core-api returned 401: unauthenticated` at worst.
put BOT_SERVICE_TOKEN "$(generated_b64 BOT_SERVICE_TOKEN 32)"
put MCP_API_TOKEN "$(generated_b64 MCP_API_TOKEN 32)"

# Alpaca PAPER credentials are passed through, never generated — a random
# string would arm the order path against a broker that rejects it. Supply them
# on the first bootstrap the same way as any other override:
#
#   set -a; source .env; set +a; ./deploy/k3d/bootstrap.sh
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
# Pass-through keys resolve as: a NON-EMPTY env var, then the value the cluster
# already stores, else absent. An empty env var never blanks a stored key (a
# `.env` line like `KEY=` exports ""). Absent keys are omitted entirely rather
# than written as empty strings — an empty ALPACA_KEY_ID is not the same as an
# absent one: `SubmitConfig::from_env` reads it with `std::env::var`, which
# accepts "" happily, and every broker request then fails 401 in a way that
# reads as a credential problem rather than a configuration one. Every env read
# is `:-`-defaulted: under `set -u` a bare `$MOONSHOT_API_KEY` used to abort the
# whole bootstrap after the cluster existed but before this Secret did (#117).
#
# Removing one on purpose is a deliberate act, not a side effect of a missing
# env var:
#   kubectl -n trading patch secret trading-secrets --type=json \
#     -p '[{"op":"remove","path":"/data/<KEY>"}]'

# The Alpaca keys are a PAIR: a key id from the environment must never be
# matched with a stored secret from some other account's key, so they are taken
# together from one source or not at all.
have_alpaca=""
if [ -n "${ALPACA_KEY_ID:-}" ] && [ -n "${ALPACA_SECRET_KEY:-}" ]; then
  put ALPACA_KEY_ID "$(b64 "$ALPACA_KEY_ID")"
  put ALPACA_SECRET_KEY "$(b64 "$ALPACA_SECRET_KEY")"
  have_alpaca=1
  broker_state="broker credentials supplied (PAPER)"
else
  if [ -n "${ALPACA_KEY_ID:-}" ]; then
    echo "WARNING: ALPACA_KEY_ID is set but ALPACA_SECRET_KEY is not; ignoring the half pair." >&2
  elif [ -n "${ALPACA_SECRET_KEY:-}" ]; then
    echo "WARNING: ALPACA_SECRET_KEY is set but ALPACA_KEY_ID is not; ignoring the half pair." >&2
  fi
  stored_alpaca_id="$(stored_b64 ALPACA_KEY_ID)"
  stored_alpaca_secret="$(stored_b64 ALPACA_SECRET_KEY)"
  if [ -n "$stored_alpaca_id" ] && [ -n "$stored_alpaca_secret" ]; then
    put ALPACA_KEY_ID "$stored_alpaca_id"
    put ALPACA_SECRET_KEY "$stored_alpaca_secret"
    kept+=(ALPACA_KEY_ID ALPACA_SECRET_KEY)
    have_alpaca=1
    broker_state="broker credentials kept from the existing Secret (PAPER)"
  else
    managed_keys+="ALPACA_KEY_ID ALPACA_SECRET_KEY "
    broker_state="NO broker credentials - trading disabled, market data only"
  fi
fi

# Kimi (MOONSHOT_API_KEY), from Moonshot AI, is optional like the other two:
# absent simply means LLM_PROVIDER=kimi is unselectable (a boot error, never a
# silent downgrade).
llm_state="NO llm credentials - factory runs against a MOCK provider"
have_moonshot=""
for key in ANTHROPIC_API_KEY DEEPSEEK_API_KEY MOONSHOT_API_KEY; do
  if [ -n "${!key:-}" ]; then
    value_b64="$(b64 "${!key}")"
  else
    value_b64="$(stored_b64 "$key")"
    [ -n "$value_b64" ] && kept+=("$key")
  fi
  if [ -z "$value_b64" ]; then
    managed_keys+="$key "
    continue
  fi
  put "$key" "$value_b64"
  llm_state="llm credentials supplied"
  [ "$key" != MOONSHOT_API_KEY ] || have_moonshot=1
done

# Market-data vendor keys for idea-scout (PLAN B10): Massive, Finnhub, FRED.
# Same pass-through rules as above (non-empty env, else stored, else absent),
# never generated. idea-scout stays disarmed (IDEA_SCOUT_ENABLED=false) until
# an operator arms it, and refuses to arm with any of these missing.
data_state="NO data-vendor keys - idea-scout cannot be armed"
for key in MASSIVE_API_KEY FINNHUB_API_KEY FRED_API_KEY; do
  if [ -n "${!key:-}" ]; then
    value_b64="$(b64 "${!key}")"
  else
    value_b64="$(stored_b64 "$key")"
    [ -n "$value_b64" ] && kept+=("$key")
  fi
  if [ -z "$value_b64" ]; then
    managed_keys+="$key "
    continue
  fi
  put "$key" "$value_b64"
  data_state="data-vendor keys supplied"
done

# Anything else already in the Secret — a key added by hand, or by a later
# version of this script — is carried forward byte for byte, for the same
# reason.
while read -r key value_b64; do
  [ -n "$key" ] || continue
  case "$managed_keys" in *" $key "*) continue ;; esac
  put "$key" "$value_b64"
  kept+=("$key")
done <<<"$stored_listing"

printf '{"apiVersion":"v1","kind":"Secret","metadata":{"name":"trading-secrets","namespace":"trading"},"type":"Opaque","data":{%s}}\n' \
  "$secret_data" | kubectl apply -f -

# Name the keys a service in the LOCAL overlay needs but did not get, so an
# armed cluster that is about to crash-loop says why here rather than in a pod
# log later. Read from the overlay rather than assumed, so disarming it there
# silences the warning.
local_overlay="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)/deploy/k8s/overlays/local/kustomization.yaml"
if [ -z "$have_alpaca" ] && grep -Eq '^[[:space:]]*-[[:space:]]*(RECONCILE_ENABLED|SUBMIT_ENABLED)=true' "$local_overlay"; then
  echo "WARNING: ALPACA_KEY_ID and ALPACA_SECRET_KEY are missing, but the local overlay sets" \
    "SUBMIT_ENABLED/RECONCILE_ENABLED=true, so core-api will fail at boot. Supply them:" \
    "set -a; source .env; set +a; ./deploy/k3d/bootstrap.sh" >&2
fi
# `moonshot` is llm::gate's accepted alias for `kimi`.
if [ -z "$have_moonshot" ] \
  && grep -Eq '^[[:space:]]*-[[:space:]]*LLM_PROVIDER=(kimi|moonshot)[[:space:]]*$' "$local_overlay"; then
  echo "WARNING: MOONSHOT_API_KEY is missing, but the local overlay sets LLM_PROVIDER to kimi," \
    "so agent-runner will fail at boot." >&2
fi
if [ "${#kept[@]}" -gt 0 ]; then
  echo "kept from the existing trading-secrets (no new value supplied): ${kept[*]}"
fi
[ -n "$secret_exists" ] || echo "trading-secrets did not exist; created it."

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

echo "k3d cluster '${CLUSTER}' ready (dev trading-secrets created; ${pg_state}; ${broker_state}; ${llm_state}; ${data_state})."
echo "Next: 'tilt up' (or 'just dev')."
# Reminder, because it has cost real time: this Secret keeps a stable name, so
# changing it leaves every Deployment spec byte-identical and Kubernetes rolls
# NOTHING. (The trading-config ConfigMap is the opposite since 2026-08-11: its
# name carries a content hash, so a config change rolls by itself; see
# deploy/k8s/base/kustomization.yaml.) Re-running this script updates the
# stored values while every running pod keeps the old ones. After changing a
# credential:
#   kubectl -n trading rollout restart deploy
