#!/usr/bin/env bash
# After the rollout: did Alpaca accept the SIP trade stream?
#
# feed-handlers never exits on a refused stream. It retries forever (1-30 s
# backoff), /feeds keeps saying armed and running, and /readyz stays 200, so
# "Wait for rollout" passes with no equity data arriving. The pre-apply probe
# (probe-quote-feed.sh) proves only that REST SIP answers; a websocket
# refusal (insufficient subscription, or a connection limit) shows up only
# here. Nothing in this script calls Alpaca: it reads the new pod's own log
# and its /metrics.
#
# When the devbox overlay sets ALPACA_DATA_FEED=sip, it waits up to
# TRADE_STREAM_WAIT_SECS (default 120) for the newest Running feed-handlers
# pod to log, in this order:
#   1. "feed handler starting" with a .../v2/sip URL;
#   2. "feed authenticated and subscribed";
#   3. no "alpaca stream error frame", and no "feed session failed/ended"
#      after the last subscribe.
# Only the SIP stream's own lines count (each carries its `url`, and an error
# frame its `source`): with ALPACA_CRYPTO_ENABLED the crypto stream logs the
# same messages.
#
# During today's extended session it also needs feed_trades_produced_total >
# 0: SIP prints for the registry's five equities (plus any followed ones,
# DECISIONS 23, which only add prints) every few seconds then (the
# 2026-09-30 record measured 16-40 trades a minute after hours), while IEX
# is dark after 17:00. The session comes from Alpaca's calendar, read by the
# pre-apply probe and handed over as EQUITY_SESSION_TODAY / EQUITY_SIP_WINDOW
# (minutes after midnight ET); without them, weekdays 04:15-19:55 ET. Outside
# the session, on a holiday, or while the crypto stream shares the counter,
# no trade is required, and the check says so instead of claiming one.
#
# Exit 1 leaves the deploy red. The overlay is already applied, so the fix is
# a new commit: remove ALPACA_DATA_FEED=sip from the overlay (back to IEX).
# The deploy never rolls the host backwards on its own.
#
# Usage: check-trade-stream.sh          (from the repo root, KUBECONFIG set)
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"
export KUBECONFIG="${KUBECONFIG:-/etc/rancher/k3s/k3s.yaml}"
NS=trading
WAIT="${TRADE_STREAM_WAIT_SECS:-120}"

rendered="$(kubectl kustomize deploy/k8s/overlays/devbox)"
config_value() {
  awk -v k="$1:" '$1 == k { v = $2; gsub(/"/, "", v); print v; exit }' <<<"$rendered"
}
data_feed="$(config_value ALPACA_DATA_FEED)"
if [ "$data_feed" != sip ]; then
  echo "ALPACA_DATA_FEED is ${data_feed:-unset} (IEX): nothing to check"
  exit 0
fi
crypto="$(config_value ALPACA_CRYPTO_ENABLED)"

in_session="$(SESSION="${EQUITY_SESSION_TODAY:-}" WINDOW="${EQUITY_SIP_WINDOW:-}" python3 -c '
import os
from datetime import datetime
from zoneinfo import ZoneInfo
et = datetime.now(ZoneInfo("America/New_York"))
m = et.hour * 60 + et.minute
session, window = os.environ["SESSION"], os.environ["WINDOW"]
if session == "no":
    print("no")
elif session == "yes" and "-" in window:
    lo, hi = (int(x) for x in window.split("-"))
    print("yes" if lo <= m <= hi else "no")
else:
    print("yes" if et.weekday() < 5 and 4 * 60 + 15 <= m <= 19 * 60 + 55 else "no")
')"
if [ "$crypto" = true ] && [ "$in_session" = yes ]; then
  echo "ALPACA_CRYPTO_ENABLED=true: crypto trades share feed_trades_produced_total, so no trade count is required"
  in_session=shared
fi

newest_pod() {
  kubectl -n "$NS" get pods -l app=feed-handlers --field-selector=status.phase=Running \
    --sort-by=.metadata.creationTimestamp -o jsonpath='{range .items[*]}{.metadata.name} {.status.podIP}{"\n"}{end}' \
    | tail -1
}

# Prints "ok", or why not yet.
judge() {
  local log="$1"
  python3 -c '
import json, sys
SIP = "/v2/sip"
start = sub = None
before = None       # the last failure before any subscribe (auth refused, limit hit)
err = None          # an error frame: Alpaca refused something; sticky
dropped = None      # a session that ended after subscribing; cleared by a later subscribe
for i, line in enumerate(sys.stdin):
    try:
        f = json.loads(line).get("fields", {})
    except ValueError:
        continue
    msg, url = f.get("message", ""), str(f.get("url", ""))
    if msg == "feed handler starting":
        # The equity stream (/v2/<feed>); a crypto stream (/v1beta3/...) does not count.
        if "/v2/" in url:
            start = (i, url)
    elif msg == "feed authenticated and subscribed":
        if SIP in url:
            sub, dropped = i, None
    elif msg == "alpaca stream error frame":
        # source 1 is ALPACA_SIP; another source is another stream.
        if str(f.get("source", "1")) == "1":
            err = "alpaca stream error frame: " + str(f.get("frame", ""))[:300]
    elif msg.startswith("feed session") and SIP in url:
        why = msg + (": " + str(f.get("error")) if f.get("error") else "")
        if sub is None:
            before = why
        else:
            dropped = why
if err:
    print("refused: " + err)
elif dropped:
    # It reconnects within seconds when it can, so this is only a failure if
    # it is still the last word at the deadline.
    print("waiting: the session dropped after subscribing (" + dropped + ")")
elif start is None:
    print("waiting: no \"feed handler starting\" line yet")
elif "/v2/sip" not in start[1]:
    print("refused: the stream URL is " + start[1] + ", not /v2/sip")
elif sub is None:
    print("waiting: not authenticated and subscribed yet" + (" (last: " + before + ")" if before else ""))
else:
    print("ok")
' <<<"$log"
}

# An unreachable /metrics reads as 0 and is retried until the deadline.
trades_produced() {
  { curl -sS -m 5 "http://$1:8080/metrics" 2>/dev/null || true; } \
    | awk '$1 ~ /^feed_trades_produced_total/ { s += $NF } END { printf "%d\n", s }'
}

deadline=$(( $(date +%s) + WAIT ))
state="waiting: no Running feed-handlers pod"
trades=0
while :; do
  read -r pod ip <<<"$(newest_pod)" || true
  if [ -n "${pod:-}" ]; then
    log="$(kubectl -n "$NS" logs "$pod" --tail=2000 2>/dev/null || true)"
    state="$(judge "$log")"
    if [ "$state" = ok ] && [ "$in_session" = yes ]; then
      trades="$(trades_produced "$ip" || true)"
      [ "${trades:-0}" -gt 0 ] || state="waiting: subscribed, but no trade produced yet (or /metrics unreadable)"
    fi
  fi
  case "$state" in ok|refused:*) break ;; esac
  [ "$(date +%s)" -lt "$deadline" ] || break
  sleep 10
done

echo "feed-handlers pod: ${pod:-none}"
if [ -n "${log:-}" ]; then
  echo "--- its stream lines"
  grep -E '"feed handler starting"|"feed authenticated and subscribed"|"feed session|"alpaca stream error frame"' <<<"$log" | tail -20 || true
fi
case "$state" in
  ok)
    if [ "$in_session" = yes ]; then
      echo "SIP trade stream accepted: subscribed, and $trades trades produced so far"
    elif [ "$in_session" = shared ]; then
      echo "SIP trade stream accepted: authenticated and subscribed. Trades were not counted (the crypto stream shares the counter); confirm SIP rows in the market-data feeds panel."
    else
      echo "SIP trade stream accepted: authenticated and subscribed. Outside today's extended session no trades are expected, so none were required; confirm trades at the next session (devbox-diagnostics, service=feed-handlers)."
    fi
    ;;
  *)
    echo "::error::the SIP trade stream is not working after ${WAIT}s: ${state#*: }"
    echo "::error::the overlay is applied. To go back to IEX, remove ALPACA_DATA_FEED=sip from deploy/k8s/overlays/devbox/kustomization.yaml and push."
    exit 1
    ;;
esac
