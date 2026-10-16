# F-3: a bot's out-of-hours path, end to end, on paper (BACKLOG F-3, spec
# docs/superpowers/specs/2026-08-21-extended-hours-execution-spec.md, slice 4).
# Runs ONLY in the pre-market or after-hours session, and only usefully while
# a `sessions: extended` spec covering SOXL.US is active (soxl-us-c48c v2,
# `f3-register`): that is what authorizes a service principal's SOXL order out
# of hours.
#
# Acting as bot-runtime does, through core-api's own routes:
#   1. ENTRY: a market buy of 1 SOXL carrying `protective_stop_px` (the
#      PostFill shape `sink::entry_protection` picks out of hours). core-api
#      should send it as a LIMIT through the ask, `extended_hours`, TIF day
#      (`route_entry_to_extended_session`); once it fills, the fill trigger
#      should place a standalone stop, which Alpaca accepts out of hours.
#      If it rests unfilled past EXTENDED_EXIT_MAX_AGE_SECS (300 s), the
#      expiry sweep should cancel it by id as a BOT's order (`ours > 0`).
#   2. EXIT: POST /positions/SOXL.US/close with no `cancel_resting`, as an
#      equity bot's exit sends it. The stop reserves the share, so the close
#      should cancel it (`balance_is_reserved`) and send a LIMIT through the
#      bid, `extended_hours`. If that limit misses for 300 s, the protection
#      sweep should cancel it (`reclaim_stale_extended_exit`) and re-arm a
#      stop; the next attempt is the bot's next bar. Up to three attempts.
#
# A bot's extended price is always at or through the touch, so a miss cannot
# be asked for; whether the miss branch ran is reported as such.
#
# Teardown is the scenario's own: if a missed exit leaves the share held, it
# is left guarded by the re-armed stop rather than cancelled into another
# unguarded resting limit, and reported NOT FLAT.
#
# Only SOXL must be flat (operator choice 2026-10-16: "scope f3 to only require
# SOXL flat"): bots trade this account, and an AAPL bot's position must not
# stop the run. Everything this sends or closes is SOXL.
# paper-run-deadline: 1500
NEEDS_OPEN=0
FLAT_SCOPE=SOXL
preflight
SYM=SOXL
ID=SOXL.US
touch_instrument "$ID"

broker /v2/clock
hhmm=$(sed -n 's/.*"timestamp":"[0-9-]*T\([0-9][0-9]\):\([0-9][0-9]\).*/\1\2/p' /tmp/body)
case "$hhmm" in
  04[1-5]?|0[5-8]??|09[01]?) echo "session: pre-market ($hhmm ET)" ;;
  16[1-5]?|1[78]??|19[0-3]?) echo "session: after-hours ($hhmm ET)" ;;
  *) echo "ABORT: $hhmm ET is not inside 04:10-09:19 or 16:10-19:39 ET; nothing was sent"; exit 4 ;;
esac
core GET "/strategies/soxl-us-c48c/active"
core GET /market/session

# open_of TYPE: the id of SOXL's open sell order of TYPE ("" if none).
open_of() {
  broker "/v2/orders?status=open&symbols=$SYM"
  tr '{' '\n' < /tmp/body | grep "\"type\":\"$1\"" | grep '"side":"sell"' \
    | sed -n 's/.*"id":"\([0-9a-f-]*\)".*/\1/p' | head -1
}
held() { broker "/v2/positions/$SYM"; [ "$code" = 200 ]; }
wait_stop() {
  n=${1:-30}
  while [ "$n" -gt 0 ]; do
    s=$(open_of stop)
    if [ -n "$s" ]; then echo "$s"; return 0; fi
    sleep 1; n=$((n - 1))
  done
  return 1
}

# ---- 1. Entry ---------------------------------------------------------------
quote "$SYM"
[ -n "$bid" ] || { fail "no SOXL quote"; finish; exit 1; }
stp=$(px "$bid * 0.92")
k1=$(coid); used "$k1"
core POST /orders "{\"client_order_id\":\"$k1\",\"instrument_id\":\"$ID\",\"side\":\"buy\",\"order_type\":\"market\",\"qty\":\"1\",\"time_in_force\":\"day\",\"protective_stop_px\":\"$stp\",\"strategy_id\":\"paper-run\"}"
if [ "$code" = 422 ] && grep -q market_closed_for_entry /tmp/body; then
  fail "the entry was refused as one that would queue for the open: no active sessions: extended spec covers $ID"
  finish; exit 1
fi
expect 202 "bot entry accepted out of hours"
frame f3-entry-order "/v2/orders:by_client_order_id?client_order_id=$k1"
expect_body '"extended_hours":true' "entry sent with extended_hours"
expect_body '"type":"limit"' "entry sent as a limit"
expect_body '"time_in_force":"day"' "entry TIF day"

n=60; s=""
while [ "$n" -gt 0 ]; do
  s=$(order_status "$k1")
  case "$s" in filled | canceled | expired | rejected) break ;; esac
  sleep 1; n=$((n - 1))
done
if [ "$s" != filled ]; then
  echo "entry not filled in 60 s (status ${s:-none}); waiting for the expiry sweep (ours > 0)"
  n=420
  while [ "$n" -gt 0 ]; do
    s=$(order_status "$k1")
    case "$s" in filled | canceled | expired | rejected) break ;; esac
    sleep 5; n=$((n - 5))
  done
  frame f3-entry-after-expiry "/v2/orders:by_client_order_id?client_order_id=$k1"
  case "$s" in
    canceled) pass "a resting bot extended entry was cancelled by id (the expiry sweep's ours > 0)"; echo "OUTCOME entry_expired" ;;
    filled) echo "the entry filled late" ;;
    *) fail "the resting bot entry was neither filled nor cancelled (status ${s:-none})" ;;
  esac
fi
if ! held; then
  echo "no SOXL position; the exit half did not run"
  finish; exit $?
fi
pass "entry filled"
stop_id=$(wait_stop 30) && pass "PostFill stop placed out of hours ($stop_id)" || fail "no stop within 30 s of the fill"
frame f3-postfill-stop "/v2/orders?status=open&symbols=$SYM"
core GET '/positions/protection?fresh=1'

# ---- 2. Exit, as an equity bot sends it --------------------------------------
attempt=0; missed=0
while held && [ "$attempt" -lt 3 ]; do
  attempt=$((attempt + 1))
  k=$(coid); used "$k"
  core POST "/positions/$ID/close" "{\"client_order_id\":\"$k\"}"
  case "$code" in 2*) pass "attempt $attempt: bot close accepted (HTTP $code)" ;; *) fail "attempt $attempt: close refused (HTTP $code)"; break ;; esac
  frame "f3-exit-$attempt" "/v2/orders:by_client_order_id?client_order_id=$k"
  expect_body '"extended_hours":true' "attempt $attempt: exit sent with extended_hours"
  expect_body '"type":"limit"' "attempt $attempt: exit sent as a limit"
  n=90; s=""
  while [ "$n" -gt 0 ]; do
    s=$(order_status "$k")
    case "$s" in filled | canceled | expired | rejected) break ;; esac
    sleep 1; n=$((n - 1))
  done
  if [ "$s" = filled ]; then
    pass "attempt $attempt: the extended exit filled"
    wait_gone "$SYM" 30
    break
  fi
  missed=$((missed + 1))
  echo "attempt $attempt: MISSED (status ${s:-none} after 90 s); waiting for the stale-exit reclaim and the re-arm"
  n=480; reclaimed=""; rearmed=""
  while [ "$n" -gt 0 ]; do
    s=$(order_status "$k")
    [ "$s" = filled ] && break
    [ "$s" = canceled ] && reclaimed=yes
    if [ -n "$reclaimed" ]; then
      r=$(open_of stop)
      if [ -n "$r" ]; then rearmed=$r; break; fi
    fi
    sleep 5; n=$((n - 5))
  done
  frame "f3-after-reclaim-$attempt" "/v2/orders?status=all&symbols=$SYM&limit=8&direction=desc"
  if [ "$s" = filled ]; then
    pass "attempt $attempt: the extended exit filled late"
    wait_gone "$SYM" 30
    break
  fi
  if [ -n "$reclaimed" ]; then pass "attempt $attempt: the stale extended exit was cancelled"; else fail "attempt $attempt: the stale extended exit was not cancelled within 480 s"; fi
  if [ -n "$rearmed" ]; then pass "attempt $attempt: protection re-armed ($rearmed)"; else fail "attempt $attempt: no stop re-armed"; fi
  core GET '/positions/protection?fresh=1'
done
[ "$missed" -gt 0 ] && echo "OUTCOME missed $missed exit(s), reclaim and re-arm exercised" || echo "OUTCOME every exit filled; the miss branch did not run"

# ---- Own teardown --------------------------------------------------------------
if held; then
  r=$(open_of stop)
  broker "/v2/positions/$SYM"; echo "position: $(cat /tmp/body)"
  broker "/v2/orders?status=open&symbols=$SYM"; echo "open orders: $(cat /tmp/body)"
  echo "NOT FLAT: 1 $SYM held after $attempt attempts, guarded by stop ${r:-NONE}; the operator must check the account"
  echo "RESULT failures=$((failures + 1))"
  exit 1
fi
finish
