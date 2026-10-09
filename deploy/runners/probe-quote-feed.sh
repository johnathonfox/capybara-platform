#!/usr/bin/env bash
# Refuse to arm an equity quote feed this host's Alpaca account cannot read.
#
# ALPACA_QUOTE_FEED (S18b) pins the tape every equity latest quote asks for:
# the risk check's, the protective sweep's, the extended-hours close's and the
# ticket's. If the account is not entitled to that tape, Alpaca refuses every
# one of those reads (a Basic plan answers `feed=sip` with 403 "subscription
# does not permit querying recent SIP data"), and the risk check is left with
# no equity quote. This host's own account has no recorded SIP entitlement
# (tools/backfill `SIP_EMBARGO_MINUTES`), so the deploy asks first, before the
# overlay is applied.
#
# Read-only. It renders the devbox overlay; if that pins a feed, it runs one
# short-lived pod that holds only ALPACA_KEY_ID and ALPACA_SECRET_KEY (by
# secretKeyRef, never printed or passed on a command line) and asks Alpaca for
# AAPL's latest quote three ways: the account default, `feed=sip` and
# `feed=iex`. Each HTTP status and body is printed. A body carries a quote or
# Alpaca's refusal, never a credential. They are the source of the golden
# frames in services/core-api/tests/fixtures/ (LATEST_QUOTE_PROVENANCE.md).
#
# Exit 0 when nothing is pinned, or the pinned feed answered 200 with an AAPL
# quote. Exit 1 otherwise, naming what Alpaca answered, so `kubectl apply`
# never runs with a pin that has not been seen to work. An Alpaca outage at
# deploy time therefore blocks the deploy too: re-run it, or unpin.
#
# Usage: probe-quote-feed.sh            (from the repo root, KUBECONFIG set)
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"
export KUBECONFIG="${KUBECONFIG:-/etc/rancher/k3s/k3s.yaml}"
NS=trading
IMAGE=curlimages/curl:8.10.1
SYMBOL=AAPL

rendered="$(kubectl kustomize deploy/k8s/overlays/devbox)"
# The trading-config ConfigMap's data, one `KEY: value` per line.
config_value() {
  awk -v k="$1:" '$1 == k { v = $2; gsub(/"/, "", v); print v; exit }' <<<"$rendered"
}
feed="$(config_value ALPACA_QUOTE_FEED)"
base="$(config_value ALPACA_DATA_REST_URL)"
base="${base:-https://data.alpaca.markets}"

if [ -z "$feed" ]; then
  echo "ALPACA_QUOTE_FEED is unset: equity quotes use the account's default tape; nothing to check"
  exit 0
fi
case "$feed" in
  sip|iex) ;;
  *) echo "::error::ALPACA_QUOTE_FEED=$feed is not sip or iex; core-api would refuse to boot"; exit 1 ;;
esac

pod="quote-feed-probe-${GITHUB_RUN_ID:-manual}-${GITHUB_RUN_ATTEMPT:-0}"
# The pod's own script. Keys reach curl as headers from the pod's environment;
# nothing here echoes them, and curl's error text never includes headers.
probe='for f in default sip iex; do
  q=""; [ "$f" = default ] || q="&feed=$f"
  code=$(curl -sS -m 10 -o /tmp/body -w "%{http_code}" \
    -H "APCA-API-KEY-ID: $ALPACA_KEY_ID" -H "APCA-API-SECRET-KEY: $ALPACA_SECRET_KEY" \
    "$BASE/v2/stocks/quotes/latest?symbols=$SYMBOL$q") || code=000
  echo "== $f HTTP $code"
  cat /tmp/body 2>/dev/null || true
  echo
  rm -f /tmp/body
done'
overrides="$(POD="$pod" IMAGE="$IMAGE" BASE="$base" SYMBOL="$SYMBOL" PROBE="$probe" python3 -c '
import json, os
key = lambda name: {"name": name, "valueFrom": {"secretKeyRef": {"name": "trading-secrets", "key": name}}}
print(json.dumps({"spec": {"containers": [{
    "name": os.environ["POD"],
    "image": os.environ["IMAGE"],
    "stdin": True,
    "command": ["sh", "-c", os.environ["PROBE"]],
    "env": [key("ALPACA_KEY_ID"), key("ALPACA_SECRET_KEY"),
            {"name": "BASE", "value": os.environ["BASE"]},
            {"name": "SYMBOL", "value": os.environ["SYMBOL"]}],
}]}}))
')"

echo "ALPACA_QUOTE_FEED=$feed: asking $base for $SYMBOL's latest quote (default, sip, iex) with this host's keys"
if ! out="$(kubectl -n "$NS" run "$pod" --rm -i --quiet --restart=Never \
    --image="$IMAGE" --overrides="$overrides" --pod-running-timeout=2m </dev/null)"; then
  kubectl -n "$NS" delete pod "$pod" --ignore-not-found >/dev/null 2>&1 || true
  echo "::error::the quote-feed probe pod did not run to completion; the pin is unverified, so the deploy stops here"
  exit 1
fi
echo "$out"

status="$(awk -v f="$feed" '$1 == "==" && $2 == f { print $4; exit }' <<<"$out")"
body="$(awk -v f="$feed" 'seen { print; exit } $1 == "==" && $2 == f { seen = 1 }' <<<"$out")"
if [ "$status" = "200" ] && grep -q "\"$SYMBOL\"" <<<"$body" && grep -q '"bp"' <<<"$body"; then
  echo "ALPACA_QUOTE_FEED=$feed answered with a quote for $SYMBOL: this host's account can read it"
  exit 0
fi
echo "::error::ALPACA_QUOTE_FEED=$feed was not answered with a quote (HTTP ${status:-none}): ${body:0:300}"
echo "::error::every equity latest quote would fail with this pin. Unpin it in deploy/k8s/overlays/devbox, or re-run once Alpaca answers."
exit 1
