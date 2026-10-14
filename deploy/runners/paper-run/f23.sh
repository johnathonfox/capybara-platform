# F-23: an order that fills in part and is then cancelled counts in realized
# P&L, at its fill time (PLAN "F-23 paper"). AAPL, regular session.
#
# A partial fill cannot be asked for. Alpaca paper fills an eligible order in
# part "for a random size 10% of the time", then re-evaluates the rest while
# it stays marketable. core-api refuses a buy limit at or through the ask
# (risk::validate marketability), so each attempt rests a limit buy at the
# BID, tagged with its own strategy id: it fills when the ask ticks down to
# it, and after a partial the rest waits for the next such tick. The attempt
# polls the broker each second:
#   - partially_filled: cancel at once. If the cancel wins, that is the case:
#     close it untagged at market, then /strategies/{id}/pnl must credit
#     version 1 exactly (close avg - buy avg) x filled qty. Before F-23 the
#     partial order was not read at all and the strategy had no row;
#   - filled in full (or the rest filled before the cancel): close, retry;
#   - nothing within F23_WAIT seconds: cancel, retry.
preflight
touch_instrument AAPL.US
QTY=5
TRIES=${F23_TRIES:-30}

# filled_qty COID: the broker's filled quantity for a key ("" if none).
filled_qty() {
  broker "/v2/orders:by_client_order_id?client_order_id=$1"
  sed -n 's/^[^[]*"filled_qty":"\([0-9.]*\)".*/\1/p' /tmp/body | head -1
}
avg_px() {
  broker "/v2/orders:by_client_order_id?client_order_id=$1"
  sed -n 's/^[^[]*"filled_avg_price":"\([0-9.]*\)".*/\1/p' /tmp/body | head -1
}
# settle COID: poll until the broker's status is terminal; echo it.
settle() {
  n=40
  while [ "$n" -gt 0 ]; do
    s=$(order_status "$1")
    case "$s" in filled | canceled | expired | rejected) echo "$s"; return 0 ;; esac
    sleep 0.5; n=$((n - 1))
  done
  echo "${s:-none}"
}
# close_and_wait: close the position through core-api, retrying while its
# ledger has not yet seen the fill, then wait for the broker to be flat.
close_and_wait() {
  t=3
  while [ "$t" -gt 0 ]; do
    core POST /positions/AAPL.US/close '{}'
    case "$code" in 2*) break ;; esac
    sleep 2; t=$((t - 1))
  done
  wait_gone AAPL 30
}

WAIT=${F23_WAIT:-20}
got=""; strat=""; i=0
while [ "$i" -lt "$TRIES" ]; do
  i=$((i + 1))
  quote AAPL
  [ -n "$bid" ] || { fail "attempt $i: no quote"; break; }
  k=$(coid); used "$k"
  s_id="pf23-$(date +%s)-$i"
  core POST /orders "{\"client_order_id\":\"$k\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"limit\",\"limit_price\":\"$bid\",\"qty\":\"$QTY\",\"time_in_force\":\"day\",\"strategy_id\":\"$s_id\",\"strategy_version\":1}"
  # A bid read a moment ago can be at the ask by now: core-api refuses that
  # as marketable (422), which is a retry, not a failure.
  if [ "$code" = 422 ] && grep -q marketable /tmp/body; then continue; fi
  if [ "$code" != 202 ]; then fail "attempt $i: the buy was not placed"; break; fi
  n=$WAIT; st=""
  while [ "$n" -gt 0 ]; do
    sleep 1; n=$((n - 1))
    st=$(order_status "$k")
    case "$st" in partially_filled | filled) break ;; esac
  done
  [ "$st" = filled ] || core POST /positions/AAPL.US/cancel-orders
  st=$(settle "$k"); fq=$(filled_qty "$k")
  echo "attempt $i: -> $st, filled ${fq:-0} of $QTY"
  case "$st:${fq:-0}" in
    canceled:0 | canceled:) ;;
    canceled:*) got=$k; strat=$s_id; break ;;
    filled:*) close_and_wait ;;
    *) fail "attempt $i: the buy ended $st"; break ;;
  esac
done

if [ -z "$got" ]; then
  echo "no cancel-after-partial in $i attempts; nothing to check (not a failure of F-23)"
  echo "F23 RESULT: not reached"
  finish
  exit $?
fi

pass "attempt $i: $got was cancelled after a partial fill"
frame f23-partial-canceled "/v2/orders:by_client_order_id?client_order_id=$got"
buy_px=$(avg_px "$got"); fq=$(filled_qty "$got")
close_and_wait
broker "/v2/orders?status=closed&symbols=AAPL&limit=1&direction=desc"
echo "== frame f23-close HTTP $code"; cat /tmp/body; echo
# The list answer is an array of one plain order (no legs), so its first
# filled_avg_price is the close's.
sell_px=$(sed -n 's/[^{]*{[^{}]*"filled_avg_price":"\([0-9.]*\)".*/\1/p' /tmp/body | head -1)
if [ -z "$sell_px" ] || [ -z "$buy_px" ] || [ -z "$fq" ]; then
  fail "could not read the broker's prices (buy '$buy_px', sell '$sell_px', qty '$fq')"
  finish
  exit $?
fi
want=$(awk "BEGIN { printf \"%.6f\", ($sell_px - $buy_px) * $fq }")
echo "expected v1 realized: ($sell_px - $buy_px) x $fq = $want"

# The ledger learns both orders from the broker stream; give it a moment.
n=30; got_row=""
while [ "$n" -gt 0 ]; do
  core GET "/strategies/$strat/pnl"
  if grep -q '"version":1' /tmp/body; then got_row=1; break; fi
  sleep 1; n=$((n - 1))
done
if [ -z "$got_row" ]; then
  fail "/strategies/$strat/pnl has no version 1 row: the partial order was not counted"
else
  have=$(sed -n 's/.*"version":1,"realized_pnl":"\([-0-9.]*\)".*/\1/p' /tmp/body)
  if awk "BEGIN { exit !(($have - $want) < 0.000001 && ($want - $have) < 0.000001) }"; then
    pass "/strategies/$strat/pnl credits v1 $have, the broker's ($sell_px - $buy_px) x $fq"
  else
    fail "/strategies/$strat/pnl credits v1 $have, want $want"
  fi
fi
core GET /leaderboard
grep -o "{[^{}]*\"$strat\"[^{}]*}" /tmp/body | head -1 | sed 's/^/leaderboard row: /'
echo "F23 RESULT: reached after $i attempts"
finish
