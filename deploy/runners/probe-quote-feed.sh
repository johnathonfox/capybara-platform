#!/usr/bin/env bash
# Refuse to arm an equity feed this host's Alpaca account cannot read.
#
# Two settings in the devbox overlay pick an equity tape, and both depend on
# what the account is entitled to:
#   - ALPACA_QUOTE_FEED (S18b) pins every equity latest quote: the risk
#     check's, the protective sweep's, the extended-hours close's and the
#     ticket's. Refused, core-api falls back to the account's default feed,
#     loudly (logged, counted, labelled on the strip, an amber risk banner),
#     so the pin would be a lie rather than a blind spot.
#   - ALPACA_DATA_FEED picks feed-handlers' equity trade stream (bars, the
#     last 1m close) and the scanner's snapshots; idea-scout reads it too.
#     Refused, the stream retries forever while /feeds and /readyz stay
#     green (deploy/runners/check-trade-stream.sh is the check for that,
#     after the rollout).
# A Basic plan answers `feed=sip` latest quotes with 403 "subscription does
# not permit querying recent SIP data". This host's own account has no
# recorded SIP entitlement (tools/backfill `SIP_EMBARGO_MINUTES`), so the
# deploy asks first, before the overlay is applied.
#
# Read-only. It renders the devbox overlay. If either setting names a feed,
# it runs one short-lived pod that holds only ALPACA_KEY_ID and
# ALPACA_SECRET_KEY (by secretKeyRef, with no service-account token) and asks
# Alpaca for AAPL's latest quote three ways: the account default, `feed=sip`
# and `feed=iex`. The keys never appear on a command line: curl reads them
# from its environment (`--variable %NAME` with `--expand-header`), so `ps` on
# the host shows only `{{ALPACA_KEY_ID}}`. Each HTTP status and body is
# printed. A body carries a quote or Alpaca's refusal, never a credential.
# Captured from a deploy log, the bodies are to become the latest-quote golden
# frames (PLAN.md, "Quote tape (S18b)"; not captured yet).
#
# It also asks for AAPL's split-adjusted daily bars on the pinned quote feed,
# the read core-api makes for the ticket's suggested bracket levels. That
# answer is printed (it is that read's golden frame) and never judged: a
# refusal there costs the ticket its suggestion, not the deploy, so it is a
# warning.
#
# The pod is run, waited on and read with `kubectl logs`, never attached:
# this step has no terminal, and an attach with stdin at EOF loses output.
#
# A REST answer proves the quote pin. For the trade stream it is necessary,
# not sufficient: the stream itself is checked after the rollout.
#
# It also reads today's session from Alpaca's calendar, so the freshness rule
# knows holidays and half days, and hands it to the post-rollout stream check
# as EQUITY_SESSION_TODAY / EQUITY_SIP_WINDOW (via $GITHUB_ENV).
#
# Exit 0 when nothing names a feed, or every named feed answered 200 with a
# two-sided AAPL quote (while that tape is quoting today, one no older than
# 15 minutes, which a delayed tape would fail). Exit 1 otherwise, naming what
# Alpaca answered, so `kubectl apply` never runs with a feed that has not
# been seen to work. An Alpaca outage at deploy time therefore blocks the
# deploy too: re-run it.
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
# A trading-config value as the pod will see it: the rendered `KEY: value`,
# with one level of YAML quotes removed. Empty when the key is absent.
config_value() {
  KEY="$1" python3 -c '
import os, re, sys
key = os.environ["KEY"]
for line in sys.stdin:
    m = re.match(r"^\s+" + re.escape(key) + r":\s?(.*)$", line.rstrip("\n"))
    if m:
        v = m.group(1)
        if len(v) >= 2 and v[0] == v[-1] and v[0] in "\"\x27":
            v = v[1:-1]
        print(v)
        break
' <<<"$rendered"
}
# core-api trims and lowercases its value; feed-handlers takes its value as
# written. Each is judged the way its reader will read it.
quote_feed="$(config_value ALPACA_QUOTE_FEED | tr -d '[:space:]' | tr '[:upper:]' '[:lower:]')"
data_feed="$(config_value ALPACA_DATA_FEED)"
base="$(config_value ALPACA_DATA_REST_URL)"
base="${base:-https://data.alpaca.markets}"
trading="$(config_value ALPACA_TRADING_REST_URL)"
trading="${trading:-https://paper-api.alpaca.markets}"
today_et="$(TZ=America/New_York date +%F)"
# The daily-bars read core-api makes (LEVELS_BARS_LOOKBACK, default 80): the
# newest 80 sessions, from a start that holds them (weekends, holidays).
bars_limit=80
bars_start="$(TZ=America/New_York date -d "$today_et - $(( bars_limit * 3 / 2 + 15 )) days" +%F)"

# Exact values only. feed-handlers turns its equity feed off on anything but
# lowercase iex/sip/delayed_sip, idea-scout refuses to start on delayed_sip,
# and core-api refuses to boot on anything but sip/iex.
case "$quote_feed" in
  ""|sip|iex) ;;
  *) echo "::error::ALPACA_QUOTE_FEED=$quote_feed is not sip or iex; core-api would refuse to boot"; exit 1 ;;
esac
case "$data_feed" in
  ""|sip|iex) ;;
  *) echo "::error::ALPACA_DATA_FEED='$data_feed' is not exactly sip or iex; feed-handlers would turn its equity feed off, or idea-scout would not start"; exit 1 ;;
esac

# trading-secrets is read AFTER the ConfigMap (envFrom order in
# deploy/k8s/base/services.yaml), so a key there would silently beat the
# overlay. Key names only; values are never read.
secret_keys="$(kubectl -n "$NS" get secret trading-secrets -o go-template='{{range $k, $v := .data}}{{$k}}{{"\n"}}{{end}}' 2>/dev/null || true)"
for k in ALPACA_QUOTE_FEED ALPACA_DATA_FEED ALPACA_STREAM_URL ALPACA_DATA_REST_URL; do
  if grep -qx "$k" <<<"$secret_keys"; then
    echo "::error::trading-secrets defines $k, which overrides the overlay's value; remove that key from the Secret"
    exit 1
  fi
done

feeds="$(printf '%s\n%s\n' "$quote_feed" "$data_feed" | sed '/^$/d' | sort -u)"
if [ -z "$feeds" ]; then
  echo "ALPACA_QUOTE_FEED and ALPACA_DATA_FEED are unset: equity quotes use the account's default tape and the trade stream is IEX; nothing to check"
  exit 0
fi

pod="quote-feed-probe-${GITHUB_RUN_ID:-manual}-${GITHUB_RUN_ATTEMPT:-0}"
# The pod's own script. curl imports the keys from its environment and
# expands them into the headers itself, so its argv holds only the
# `{{...}}` templates. Nothing here echoes them, and curl's error text never
# includes headers.
probe='for f in default sip iex; do
  q=""; [ "$f" = default ] || q="&feed=$f"
  code=$(curl -sS -m 10 -o /tmp/body -w "%{http_code}" \
    --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
    --expand-header "APCA-API-KEY-ID: {{ALPACA_KEY_ID}}" \
    --expand-header "APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}" \
    "$BASE/v2/stocks/quotes/latest?symbols=$SYMBOL$q") || code=000
  echo "== $f HTTP $code"
  cat /tmp/body 2>/dev/null || true
  echo
  rm -f /tmp/body
done
q=""; [ -z "$BARS_FEED" ] || q="&feed=$BARS_FEED"
code=$(curl -sS -m 10 -o /tmp/body -w "%{http_code}" \
  --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
  --expand-header "APCA-API-KEY-ID: {{ALPACA_KEY_ID}}" \
  --expand-header "APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}" \
  "$BASE/v2/stocks/$SYMBOL/bars?timeframe=1Day&adjustment=split&sort=desc&limit=$BARS_LIMIT&start=$BARS_START$q") || code=000
echo "== bars HTTP $code"
cat /tmp/body 2>/dev/null || true
echo
rm -f /tmp/body
code=$(curl -sS -m 10 -o /tmp/body -w "%{http_code}" \
  --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
  --expand-header "APCA-API-KEY-ID: {{ALPACA_KEY_ID}}" \
  --expand-header "APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}" \
  "$TRADING/v2/calendar?start=$TODAY&end=$TODAY") || code=000
echo "== calendar HTTP $code"
cat /tmp/body 2>/dev/null || true
echo'
overrides="$(POD="$pod" IMAGE="$IMAGE" BASE="$base" TRADING="$trading" TODAY="$today_et" SYMBOL="$SYMBOL" BARS_FEED="$quote_feed" BARS_LIMIT="$bars_limit" BARS_START="$bars_start" PROBE="$probe" python3 -c '
import json, os
key = lambda name: {"name": name, "valueFrom": {"secretKeyRef": {"name": "trading-secrets", "key": name}}}
print(json.dumps({"spec": {"automountServiceAccountToken": False, "containers": [{
    "name": os.environ["POD"],
    "image": os.environ["IMAGE"],
    "command": ["sh", "-c", os.environ["PROBE"]],
    "env": [key("ALPACA_KEY_ID"), key("ALPACA_SECRET_KEY"),
            {"name": "BASE", "value": os.environ["BASE"]},
            {"name": "TRADING", "value": os.environ["TRADING"]},
            {"name": "TODAY", "value": os.environ["TODAY"]},
            {"name": "SYMBOL", "value": os.environ["SYMBOL"]},
            {"name": "BARS_FEED", "value": os.environ["BARS_FEED"]},
            {"name": "BARS_LIMIT", "value": os.environ["BARS_LIMIT"]},
            {"name": "BARS_START", "value": os.environ["BARS_START"]}],
}]}}))
')"

echo "pinned: ALPACA_QUOTE_FEED=${quote_feed:-unset} ALPACA_DATA_FEED=${data_feed:-unset}"
echo "asking $base for $SYMBOL's latest quote (default, sip, iex) and daily bars (feed ${quote_feed:-default}), and $trading for today's session, with this host's keys"
cleanup() { kubectl -n "$NS" delete pod "$pod" --ignore-not-found --wait=false >/dev/null 2>&1 || true; }
cleanup
trap cleanup EXIT
kubectl -n "$NS" run "$pod" --restart=Never --image="$IMAGE" --overrides="$overrides" >/dev/null
# Its five requests (three quotes, the daily bars, the calendar) take seconds;
# allow for an image pull.
deadline=$(( $(date +%s) + 150 ))
phase=""
while :; do
  phase="$(kubectl -n "$NS" get pod "$pod" -o jsonpath='{.status.phase}' 2>/dev/null || true)"
  case "$phase" in Succeeded|Failed) break ;; esac
  [ "$(date +%s)" -lt "$deadline" ] || break
  sleep 2
done
out="$(kubectl -n "$NS" logs "$pod" 2>/dev/null || true)"
if [ "$phase" != Succeeded ] || ! grep -q '^== calendar ' <<<"$out"; then
  echo "$out"
  echo "::error::the feed probe pod did not finish its five requests (three quotes, the daily bars, the calendar; phase: ${phase:-none}); the pinned feeds are unverified, so the deploy stops here"
  exit 1
fi
echo "$out"

# Today's session, from the calendar answer: "no" on a holiday, "yes" with
# the minutes (ET) each tape quotes continuously (SIP 04:15 to close + 3h55,
# IEX 08:15 to close + 55m; a half day closes at 13:00), or "unknown" when
# the calendar did not answer, in which case no age is judged.
session="$(TODAY="$today_et" python3 -c '
import json, os, sys
lines = sys.stdin.read().split("\n")
for i, line in enumerate(lines):
    p = line.split()
    if p[:2] == ["==", "calendar"] and len(p) >= 4:
        if p[3] != "200":
            print("unknown " + p[3]); sys.exit()
        try:
            days = json.loads(lines[i + 1])
        except (IndexError, ValueError):
            break
        day = next((d for d in days if d.get("date") == os.environ["TODAY"]), None)
        if day is None:
            print("no"); sys.exit()
        h, m = (int(x) for x in day["close"].split(":"))
        close = h * 60 + m
        print(f"yes {4 * 60 + 15}-{close + 3 * 60 + 55} {8 * 60 + 15}-{close + 55}"); sys.exit()
print("unknown")
' <<<"$out")"
case "$session" in
  yes*) echo "today ($today_et ET): a session; SIP quotes $(cut -d' ' -f2 <<<"$session"), IEX $(cut -d' ' -f3 <<<"$session") (minutes after midnight ET)" ;;
  no) echo "today ($today_et ET): no session (holiday or weekend), so no quote age is judged" ;;
  *) code="${session#unknown}"; echo "today ($today_et ET): the calendar did not give a session (HTTP ${code# }), so no quote age is judged" ;;
esac
if [ -n "${GITHUB_ENV:-}" ]; then
  echo "EQUITY_SESSION_TODAY=${session%% *}" >>"$GITHUB_ENV"
  [ "${session%% *}" = yes ] && echo "EQUITY_SIP_WINDOW=$(cut -d' ' -f2 <<<"$session")" >>"$GITHUB_ENV"
fi

# The daily bars are printed above for their own sake and only warned on.
bars_status="$(awk '$1 == "==" && $2 == "bars" { print $4; exit }' <<<"$out")"
if [ "$bars_status" = 200 ]; then
  echo "daily bars (feed ${quote_feed:-default}) answered 200: the ticket's suggested levels can be computed"
else
  echo "::warning::daily bars (feed ${quote_feed:-default}) answered HTTP ${bars_status:-none}: the ticket's suggested bracket levels will be unavailable until Alpaca serves them"
fi

# Judge each named feed's answer. A quote must be two-sided, for AAPL, and,
# while that tape is quoting today, no older than 15 minutes: a delayed tape
# answers 200 with a quote that old.
fail=0
refused=0
badkeys=0
for f in $feeds; do
  verdict="$(FEED="$f" SYMBOL="$SYMBOL" SESSION="$session" python3 -c '
import json, os, sys
from datetime import datetime, timezone
from zoneinfo import ZoneInfo
feed, sym = os.environ["FEED"], os.environ["SYMBOL"]
lines = sys.stdin.read().split("\n")
status, body = None, ""
for i, line in enumerate(lines):
    parts = line.split()
    if parts[:2] == ["==", feed] and len(parts) >= 4:
        status, body = parts[3], (lines[i + 1] if i + 1 < len(lines) else "")
        break
if status != "200":
    shown = status or "none"
    print(f"HTTP {shown}: {body[:300]}"); sys.exit()
try:
    q = json.loads(body)["quotes"][sym]
    bid, ask = float(q["bp"]), float(q["ap"])
    ts = datetime.fromisoformat(q["t"].replace("Z", "+00:00"))
except Exception as e:
    print(f"HTTP 200 without a usable {sym} quote ({type(e).__name__}): {body[:300]}"); sys.exit()
if not (bid > 0 and ask > 0):
    print(f"HTTP 200 with a one-sided {sym} quote: {body[:300]}"); sys.exit()
now = datetime.now(timezone.utc)
et = now.astimezone(ZoneInfo("America/New_York"))
minutes = et.hour * 60 + et.minute
age = (now - ts).total_seconds()
session = os.environ["SESSION"].split()
if session[0] == "yes":
    lo, hi = (int(x) for x in session[1 if feed == "sip" else 2].split("-"))
    if lo <= minutes <= hi and age > 15 * 60:
        print(f"HTTP 200, but the quote is {int(age // 60)} minutes old while {feed} is quoting today: a delayed tape"); sys.exit()
print("ok")
' <<<"$out")"
  if [ "$verdict" = ok ]; then
    echo "feed=$f answered with a usable two-sided quote for $SYMBOL: this host's account can read it"
  else
    echo "::error::feed=$f was not answered with a usable quote: $verdict"
    fail=1
    case "$verdict" in
      "HTTP 401"*) badkeys=1 ;;
      "HTTP 403"*|*"delayed tape"*) refused=1 ;;
    esac
  fi
done
if [ "$fail" -ne 0 ]; then
  if [ "$badkeys" -ne 0 ]; then
    echo "::error::Alpaca did not accept this host's keys (HTTP 401): check ALPACA_KEY_ID / ALPACA_SECRET_KEY in the capybara-paper environment (paper keys). The feed setting is not the cause, and nothing was applied."
  elif [ "$refused" -ne 0 ]; then
    echo "::error::Alpaca refused that feed to this account, or served it delayed: it has no real-time SIP. Set the line to iex in deploy/k8s/overlays/devbox/kustomization.yaml (deleting ALPACA_QUOTE_FEED leaves quotes on the account default)."
  else
    echo "::error::Alpaca or the probe did not answer usefully; nothing was applied. Re-run the job once Alpaca answers."
  fi
  exit 1
fi
