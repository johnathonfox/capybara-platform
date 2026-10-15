# F-28: an order that REDUCES a position over the overnight-gap budget (PLAN
# "F-28 paper"). SOXL, regular session.
#
# SUPERSEDED as written by `F-29` (2026-10-15). It built its over-budget long
# with dollar-sized buys, which the gate then left unchecked (`NoSize`); it now
# sizes them at notional / price and refuses the buy that crosses the budget,
# so as the service principal this scenario stops at that buy. Its record,
# `docs/verification/2026-10-14-f28-reducing-orders.md`, stands. Re-proving
# F-28 now needs a long built over budget some other way (the operator's own
# orders are warned, not refused).
#
# A service principal cannot reach an over-budget position with qty-sized
# orders: the gate refuses the step that crosses the budget. Dollar-sized
# buys were not checked by the gate then, so the long was built with those,
# each under the 25,000 `max_notional`, until `GET /risk/overnight-gap/positions`
# read `breach`.
# Then a qty BUY of 1 must be refused (it adds), and a qty SELL of 5 is the
# F-28 case: refused before the fix, placed and counted after it.
preflight
touch_instrument SOXL.US

# counter NAME{LABELS}: core-api's value for one counter, 0 if absent.
counter() {
  curl -sS -m 10 "$CORE/metrics" | grep -F "$1 " | awk '{s+=$NF} END {print s+0}'
}
REFUSED='overnight_gap_refused_total{reason="Breach"}'
ALLOWED='overnight_gap_breach_allowed_total{reason="reduces_position"}'

broker /v2/assets/SOXL
echo "asset: $(cat /tmp/body)"
if ! grep -q '"fractionable":true' /tmp/body; then
  echo "ABORT: SOXL is not fractionable, so a dollar-sized buy cannot build the position; nothing was sent"
  exit 5
fi

# `buys`, not `n`: lib.sh's wait_status counts down a global `n`.
buys=0
over=0
while [ "$buys" -lt 3 ]; do
  b=$(coid); used "$b"
  core POST /orders "{\"client_order_id\":\"$b\",\"instrument_id\":\"SOXL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"notional\":\"24000\",\"time_in_force\":\"day\",\"strategy_id\":\"paper-run\"}"
  buys=$((buys + 1))
  if [ "$code" != 202 ]; then fail "dollar-sized buy $buys of 24000 (HTTP $code)"; break; fi
  wait_status "$b" filled 30 || break
  sleep 3
  core GET /risk/overnight-gap/positions
  if grep -q '"verdict":"breach"' /tmp/body; then over=1; break; fi
done
if [ "$over" = 1 ]; then
  pass "SOXL long is over the gap budget after $buys dollar-sized buys"
else
  fail "SOXL long never read breach after $buys dollar-sized buys"
  finish
  exit 1
fi

r0=$(counter "$REFUSED"); a0=$(counter "$ALLOWED")
c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"SOXL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"qty\":\"1\",\"time_in_force\":\"day\",\"strategy_id\":\"paper-run\"}"
expect 422 "control: a qty buy of 1 adds to the over-budget long"
expect_body overnight_gap_exceeds_daily_kill "control: refused by the gap gate"
r1=$(counter "$REFUSED")

x=$(coid); used "$x"
core POST /orders "{\"client_order_id\":\"$x\",\"instrument_id\":\"SOXL.US\",\"side\":\"sell\",\"order_type\":\"market\",\"qty\":\"5\",\"time_in_force\":\"day\",\"strategy_id\":\"paper-run\"}"
xcode=$code
r2=$(counter "$REFUSED"); a2=$(counter "$ALLOWED")
echo "$REFUSED: $r0 -> $r1 (control) -> $r2 (sell)"
echo "$ALLOWED: $a0 -> $a2"
if [ "$xcode" = 202 ]; then
  echo "OUTCOME allowed"
  wait_status "$x" filled 30
  [ "$a2" -gt "$a0" ] && pass "F-28: the reducing sell was allowed and counted" \
    || fail "F-28: the reducing sell was allowed but not counted"
  [ "$r2" = "$r1" ] && pass "F-28: the reducing sell was not counted as refused" \
    || fail "F-28: the refusal counter moved on the reducing sell"
else
  echo "OUTCOME refused (HTTP $xcode)"
  fail "F-28: a qty sell of 5 that reduces the over-budget long was refused"
fi

core GET /risk/overnight-gap/positions
frame f28-position /v2/positions/SOXL
finish
