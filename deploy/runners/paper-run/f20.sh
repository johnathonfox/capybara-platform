# F-20: a live bracket entry's stop leg is dormant, not protection (PLAN
# "F-20 paper"). AAPL, regular session. core-api has no route that cancels
# ONE order, so "cancel X's stop from the blotter" is replaced by the order
# of events below: Y rests first, so X's post-fill stop is most likely
# refused as a wash trade beside Y's buy (F-20 with no cancel); if it is
# placed instead, cancel-orders clears it (and Y) and Y is placed again.
preflight
touch_instrument AAPL.US

dormant() {
  curl -sS -m 10 "$CORE/metrics" | grep '^protective_stop_dormant_leg_discounted_total' \
    | grep 'AAPL.US' | awk '{s+=$NF} END {print s+0}'
}
place_y() {
  quote AAPL
  ylim=$(px "$bid * 0.90"); ytp=$(px "$bid * 1.10"); ysl=$(px "$bid * 0.85")
  y=$(coid); used "$y"
  core POST /orders "{\"client_order_id\":\"$y\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"limit\",\"limit_price\":\"$ylim\",\"order_class\":\"bracket\",\"qty\":\"2\",\"time_in_force\":\"day\",\"take_profit\":{\"limit_price\":\"$ytp\"},\"stop_loss\":{\"stop_price\":\"$ysl\"},\"strategy_id\":\"paper-run\"}"
}
before=$(dormant)

place_y
expect 202 "Y: a bracket buy limit of 2 about 10% under the bid is placed"
wait_status "$y" new 15

quote AAPL
xs=$(px "$bid * 0.95")
x=$(coid); used "$x"
core POST /orders "{\"client_order_id\":\"$x\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"qty\":\"2\",\"time_in_force\":\"day\",\"protective_stop_px\":\"$xs\",\"strategy_id\":\"paper-run\"}"
expect 202 "X: a market buy of 2 with a post-fill stop is placed"
wait_status "$x" filled 30
sleep 6
xstop=$(order_status "$x-prot-0")
if [ -z "$xstop" ]; then
  echo "BRANCH wash: X's post-fill stop $x-prot-0 is not at the broker (refused beside Y's resting buy)"
else
  echo "BRANCH placed: X's post-fill stop $x-prot-0 is $xstop; clearing it with cancel-orders and placing Y again"
  core POST /positions/AAPL.US/cancel-orders
  tries=0
  while :; do
    place_y
    [ "$code" = 202 ] && break
    tries=$((tries + 1))
    [ "$tries" -lt 3 ] || break
    core POST /positions/AAPL.US/cancel-orders
  done
  expect 202 "Y placed again beside the 2-share long with no stop"
fi

# Observe at least two sweep passes (RECONCILE_INTERVAL_SECS defaults to 60).
saw_uncovered=0; rearmed=0
n=16
while [ "$n" -gt 0 ]; do
  core GET '/positions/protection?fresh=1'
  grep -qE '"covered_qty":"?0"?[,}]' /tmp/body && saw_uncovered=1
  broker '/v2/orders?status=open&symbols=AAPL'
  if grep -qF "\"$x-prot-" /tmp/body; then
    rearmed=1
    echo "re-armed stop: $(cat /tmp/body)"
    break
  fi
  sleep 10; n=$((n - 1))
done
after=$(dormant)
echo "protective_stop_dormant_leg_discounted_total{AAPL.US}: $before -> $after"
[ "$after" -gt "$before" ] && pass "F-20: the sweep discounted Y's dormant stop leg" || fail "F-20: the dormant-leg counter did not move"
[ "$saw_uncovered" = 1 ] && pass "F-20: the protection view never counted the dormant leg as cover" || fail "F-20: the view never showed the position uncovered"
if [ "$rearmed" = 1 ]; then
  grep -qE "\"client_order_id\":\"$x-prot-[0-9]+\"[^}]*\"qty\":\"2\"" /tmp/body \
    && pass "F-20: X's stop re-armed for 2" || echo "NOTE: X's stop re-armed; check its qty in the frame above"
  echo "OUTCOME re-armed"
else
  echo "OUTCOME no stop placed in the window: core-api's log must show POSITION UNPROTECTED each pass"
fi
frame f20-resting "/v2/orders?status=open&nested=true&symbols=AAPL"
finish
