# F-22: the gap gate prices a bot's market entry at the quote (PLAN "F-22
# paper"). SOXL, regular session, the bot body from bot-runtime's sink.rs.
preflight
touch_instrument SOXL.US

metric() {
  curl -sS -m 10 "$CORE/metrics" | grep '^overnight_gap_priced_total' | grep 'source="quote"' | awk '{s+=$NF} END {print s+0}'
}
before=$(metric)
quote SOXL
# Over the size cap AND over the gap budget (5% of equity, about $1,600 on
# this account): $60k x SOXL's gap statistic clears the budget, so the gate
# refuses first. A first run at $26k was within the budget and the size cap
# refused it instead (2026-10-12).
qty=$(awk "BEGIN { q = int(60000 / $ask) + 1; print q }")
stp=$(px "$ask * 0.9")
c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"SOXL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"qty\":\"$qty\",\"time_in_force\":\"day\",\"order_class\":\"oto\",\"stop_loss\":{\"stop_price\":\"$stp\"},\"strategy_id\":\"paper-run\"}"
expect 422 "F-22: a bot market entry of $qty SOXL is refused"
expect_body overnight_gap_exceeds_daily_kill "F-22: refused by the gap gate"
expect_body "(quote)" "F-22: priced from the quote"
after=$(metric)
echo "overnight_gap_priced_total{source=quote}: $before -> $after"
[ "$after" -gt "$before" ] && pass "F-22: the quote-priced counter moved" || fail "F-22: the counter did not move"
[ -z "$(order_status "$c")" ] && pass "F-22: nothing reached the broker" || fail "F-22: the broker holds $c"

quote SOXL
stp=$(px "$ask * 0.9")
c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"SOXL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"qty\":\"1\",\"time_in_force\":\"day\",\"order_class\":\"oto\",\"stop_loss\":{\"stop_price\":\"$stp\"},\"strategy_id\":\"paper-run\"}"
expect 202 "control: a 1-share bot entry is placed"
wait_status "$c" filled 30
core POST /positions/SOXL.US/close '{"cancel_resting":true}'
expect 202 "control: the bot exit is placed"
wait_gone SOXL
finish
