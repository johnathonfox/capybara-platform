# Pod-side helpers for deploy/runners/paper-run.sh. Sourced (concatenated)
# ahead of one scenario and run by `sh` in a curlimages/curl pod.
#
# Environment (set by paper-run.sh): BOT_SERVICE_TOKEN, ALPACA_KEY_ID and
# ALPACA_SECRET_KEY by secretKeyRef; CORE (core-api's service URL), TRADING
# (the Alpaca PAPER trading API, hard-coded by the runner) and DATA (Alpaca
# market data). The secrets reach curl through `--variable %NAME` and
# `--expand-header`, so no argv and no log line ever holds one.
#
# Orders go ONLY through core-api's own routes (CLAUDE.md principle 2): POST
# /orders, /positions/{id}/close and /positions/{id}/cancel-orders, as the
# service principal. Alpaca is only READ, for broker truth.

set -u
failures=0
touched=""

# A fresh idempotency key in core-api's shape.
coid() { echo "capy-$(cat /proc/sys/kernel/random/uuid)"; }

# core METHOD PATH [JSON]: call core-api as the service principal. Sets
# $code; the body is left in /tmp/body.
core() {
  if [ $# -ge 3 ]; then
    code=$(curl -sS -m 90 -o /tmp/body -w '%{http_code}' -X "$1" \
      --variable %BOT_SERVICE_TOKEN \
      --expand-header 'Authorization: Bearer {{BOT_SERVICE_TOKEN}}' \
      -H 'content-type: application/json' --data "$3" "$CORE$2") || code=000
    echo "-- core $1 $2 $3"
  else
    code=$(curl -sS -m 90 -o /tmp/body -w '%{http_code}' -X "$1" \
      --variable %BOT_SERVICE_TOKEN \
      --expand-header 'Authorization: Bearer {{BOT_SERVICE_TOKEN}}' \
      "$CORE$2") || code=000
    echo "-- core $1 $2"
  fi
  echo "   HTTP $code $(cat /tmp/body 2>/dev/null)"
}

# broker PATH: GET from the paper trading API. Sets $code, body in /tmp/body.
broker() {
  code=$(curl -sS -m 30 -o /tmp/body -w '%{http_code}' \
    --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
    --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
    --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
    "$TRADING$1") || code=000
}

# quote SYMBOL: the SIP latest quote. Sets $bid and $ask (empty on failure).
quote() {
  code=$(curl -sS -m 30 -o /tmp/body -w '%{http_code}' \
    --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
    --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
    --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
    "$DATA/v2/stocks/quotes/latest?symbols=$1&feed=sip") || code=000
  bid=$(sed -n 's/.*"bp":\([0-9.]*\).*/\1/p' /tmp/body)
  ask=$(sed -n 's/.*"ap":\([0-9.]*\).*/\1/p' /tmp/body)
  echo "-- quote $1 (sip) HTTP $code bid $bid ask $ask: $(cat /tmp/body)"
}

# Decimal arithmetic for test prices, rounded to the cent: px EXPR.
px() { awk "BEGIN { printf \"%.2f\", $1 }"; }

pass() { echo "PASS $1"; }
fail() { echo "FAIL $1"; failures=$((failures + 1)); }

# expect CODE LABEL: the last call answered CODE.
expect() { if [ "$code" = "$1" ]; then pass "$2 (HTTP $code)"; else fail "$2 (HTTP $code, want $1)"; fi; }

# expect_body TEXT LABEL: the last body contains TEXT.
expect_body() { if grep -qF -- "$1" /tmp/body; then pass "$2"; else fail "$2 (body lacks '$1')"; fi; }

# Record a key so the runner can show its order_submissions row.
used() { echo "COID $1"; }

# Note an instrument for teardown: touch INSTRUMENT_ID.
touch_instrument() { case " $touched " in *" $1 "*) ;; *) touched="$touched $1" ;; esac; }

# order_status COID: the broker's status for a key ("" if none). The order's
# own status, not a leg's: an OTO or bracket lists its legs (with their own
# statuses) AFTER the parent's fields, so match no `[` before it.
order_status() {
  broker "/v2/orders:by_client_order_id?client_order_id=$1"
  sed -n 's/^[^[]*"status":"\([a-z_]*\)".*/\1/p' /tmp/body | head -1
}

# wait_status COID STATUS [SECONDS]: poll until the broker reports STATUS.
wait_status() {
  n=${3:-30}
  while [ "$n" -gt 0 ]; do
    s=$(order_status "$1")
    if [ "$s" = "$2" ]; then pass "$1 reached $2"; return 0; fi
    sleep 1; n=$((n - 1))
  done
  fail "$1 did not reach $2 (last: ${s:-none}): $(cat /tmp/body)"
  return 1
}

# wait_gone SYMBOL [SECONDS]: poll until the broker holds no position in
# SYMBOL, so a scenario's own close has filled before teardown looks.
wait_gone() {
  n=${2:-30}
  while [ "$n" -gt 0 ]; do
    broker "/v2/positions/$1"
    if [ "$code" = 404 ]; then pass "$1 position closed"; return 0; fi
    sleep 1; n=$((n - 1))
  done
  fail "$1 position still open after the close"
  return 1
}

# frame NAME PATH: print a broker GET's body, labelled so it can be copied
# byte for byte into a golden fixture (the line after `== frame NAME`). The
# sha256 is of the body plus the newline `echo` adds, so a fixture copied
# from the log (the session cannot download it) can be checked exactly.
frame() {
  broker "$2"
  echo "== frame $1 HTTP $code sha256 $({ cat /tmp/body; echo; } | sha256sum | cut -d' ' -f1)"
  cat /tmp/body
  echo
}

# FLAT_SCOPE: the symbols a scenario needs flat, space-separated (`SOXL`).
# Unset, the whole account must be flat, which is every scenario's default.
# A scenario sets it when bots trade the account beside it (operator choice
# 2026-10-16 for `f3`: "scope f3 to only require SOXL flat"). Its teardown
# touches only its own instruments either way, so a bot's position on
# another symbol is never cancelled or closed.
FLAT_SCOPE="${FLAT_SCOPE:-}"

# is_flat: no position and no open order, on FLAT_SCOPE's symbols when it is
# set, else on the whole account.
is_flat() {
  if [ -n "$FLAT_SCOPE" ]; then
    for sym in $FLAT_SCOPE; do
      broker "/v2/positions/$sym"; [ "$code" = 404 ] || return 1
      broker "/v2/orders?status=open&symbols=$sym"
      [ "$(tr -d ' \n' < /tmp/body)" = "[]" ] || return 1
    done
    return 0
  fi
  broker /v2/positions; p=$(tr -d ' \n' < /tmp/body)
  broker '/v2/orders?status=open'; o=$(tr -d ' \n' < /tmp/body)
  [ "$p" = "[]" ] && [ "$o" = "[]" ]
}

# What is_flat covers, for the log.
flat_scope() { if [ -n "$FLAT_SCOPE" ]; then echo "$FLAT_SCOPE"; else echo "the account"; fi; }

# Flat before anything is sent (the whole account, or FLAT_SCOPE's symbols),
# so a run never touches positions or orders it did not make, and the market
# open unless NEEDS_OPEN=0.
preflight() {
  # Printed either way: with a scope, what else the account holds is the
  # record of what the run left alone.
  broker /v2/positions; echo "positions: $(cat /tmp/body)"
  broker '/v2/orders?status=open'; echo "open orders: $(cat /tmp/body)"
  if ! is_flat; then
    echo "ABORT: $(flat_scope) is not flat; nothing was sent"
    exit 3
  fi
  if [ -n "$FLAT_SCOPE" ]; then
    echo "preflight: $FLAT_SCOPE flat (no position, no open order); the rest of the account is not this run's"
  else
    echo "preflight: the account is flat (0 positions, 0 open orders)"
  fi
  broker /v2/clock
  echo "clock: $(cat /tmp/body)"
  if [ "${NEEDS_OPEN:-1}" = 1 ] && ! grep -q '"is_open":true' /tmp/body; then
    echo "ABORT: the market is closed; nothing was sent"
    exit 4
  fi
}

# Undo whatever the scenario left: cancel each touched instrument's open
# orders and close any position, through core-api, then prove the account
# flat.
teardown() {
  for id in $touched; do
    # Only when something rests: a close that just filled would otherwise be
    # "cancelled" and counted as a failure.
    broker "/v2/orders?status=open&symbols=${id%.*}"
    if [ "$(tr -d ' \n' < /tmp/body)" != "[]" ]; then
      core POST "/positions/$id/cancel-orders"
    fi
  done
  sleep 2
  for id in $touched; do
    sym=${id%.*}
    broker "/v2/positions/$sym"
    if [ "$code" = 200 ]; then
      core POST "/positions/$id/close" '{}'
    fi
  done
  n=60
  while [ "$n" -gt 0 ]; do
    if is_flat; then
      if [ -n "$FLAT_SCOPE" ]; then
        echo "$FLAT_SCOPE left flat: no position, no open order"
        broker /v2/positions; echo "the rest of the account, untouched: positions $(cat /tmp/body)"
      else
        echo "Account left flat: 0 positions, 0 open orders"
      fi
      return 0
    fi
    sleep 1; n=$((n - 1))
  done
  broker /v2/positions; echo "positions: $(cat /tmp/body)"
  broker '/v2/orders?status=open'; echo "open orders: $(cat /tmp/body)"
  echo "NOT FLAT after teardown ($(flat_scope)): the operator must check the account"
  failures=$((failures + 1))
}

finish() {
  teardown
  echo "RESULT failures=$failures"
  [ "$failures" -eq 0 ]
}
