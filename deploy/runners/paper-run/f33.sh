# F-33: a protective stop is judged against a real book, not against a stub
# (PLAN "F-33 paper"). AAPL, regular session.
#
# The fix makes a touch wider than PROTECTIVE_MAX_SPREAD_BPS (500) too wide to
# judge, so the stop is placed unchecked instead of being read as through and
# closed at market. A stub side cannot be made to appear on the paper host's
# SIP feed (tests/protect_sweep_it.rs covers it), so this proves the other
# half on real books: they are still JUDGED.
#   A: a post-fill stop 5% under the bid is not through: placed as a stop,
#      with no "unchecked" count of any reason.
#   B: a post-fill stop a dollar over the ask is through, within the band:
#      the protective path closes the position at market (#165), as before.
preflight
touch_instrument AAPL.US

# sum NAME: core-api's total for a counter over all its labels, 0 if absent.
sum() {
  curl -sS -m 10 "$CORE/metrics" | grep "^$1[{ ]" | awk '{s+=$NF} END {print s+0}'
}
UNCHECKED=protective_stop_marketability_unchecked_total
THROUGH=protective_stop_through_market_total

# A
u0=$(sum "$UNCHECKED")
quote AAPL
a=$(coid); used "$a"
core POST /orders "{\"client_order_id\":\"$a\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"qty\":\"1\",\"time_in_force\":\"day\",\"protective_stop_px\":\"$(px "$bid * 0.95")\",\"strategy_id\":\"paper-run\"}"
expect 202 "A: a market buy of 1 with a stop 5% under the bid is placed"
wait_status "$a" filled 30
wait_status "$a-prot-0" new 30
u1=$(sum "$UNCHECKED")
echo "$UNCHECKED (all reasons): $u0 -> $u1"
[ "$u1" = "$u0" ] && pass "A: the stop was judged against the book (nothing unchecked)" \
  || fail "A: the stop was placed unchecked"
frame f33-a-stop "/v2/orders:by_client_order_id?client_order_id=$a-prot-0"
teardown

# B
t0=$(sum "$THROUGH"); u0=$(sum "$UNCHECKED")
quote AAPL
b=$(coid); used "$b"
core POST /orders "{\"client_order_id\":\"$b\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"qty\":\"1\",\"time_in_force\":\"day\",\"protective_stop_px\":\"$(px "$ask + 1")\",\"strategy_id\":\"paper-run\"}"
expect 202 "B: a market buy of 1 with a stop a dollar over the ask is placed"
wait_status "$b" filled 30
wait_gone AAPL 30
t1=$(sum "$THROUGH"); u1=$(sum "$UNCHECKED")
echo "$THROUGH (all actions): $t0 -> $t1; $UNCHECKED: $u0 -> $u1"
[ "$t1" -gt "$t0" ] && pass "B: the stop was judged through the book" \
  || fail "B: the through counter did not move"
[ "$u1" = "$u0" ] && pass "B: nothing was placed unchecked" \
  || fail "B: a stop was placed unchecked"
frame f33-b-close "/v2/orders:by_client_order_id?client_order_id=$b-prot-0"
finish
