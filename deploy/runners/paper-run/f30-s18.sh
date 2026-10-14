# F-30 (size cap at the quote's higher side) and S18's order-path items, on
# AAPL in the regular session (PLAN "The size cap judges the quote's higher
# side" and "Ticket quote strip").
preflight
touch_instrument AAPL.US

quote AAPL
c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"qty\":\"80\",\"time_in_force\":\"day\"}"
expect 422 "F-30: a market buy of 80 is refused"
expect_body exceeds_notional "F-30: refused as exceeds_notional"
expect_body "(80 at " "F-30: the refusal names its price"
[ -z "$(order_status "$c")" ] && pass "F-30: nothing reached the broker" || fail "F-30: the broker holds $c"

quote AAPL
lim=$(px "$ask + 0.05")
c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"limit\",\"limit_price\":\"$lim\",\"qty\":\"1\",\"time_in_force\":\"day\"}"
expect 422 "S18: a limit buy at the ask + 0.05 is refused"
expect_body marketable "S18: refused as marketable"

c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"qty\":\"1\",\"time_in_force\":\"day\"}"
expect 202 "control: a market buy of 1 is placed"
wait_status "$c" filled 30
broker /v2/orders:by_client_order_id?client_order_id="$c"; echo "filled order: $(cat /tmp/body)"

core POST /positions/AAPL.US/close '{}'
expect 202 "control: Close of the 1-share long is placed"
wait_gone AAPL
finish
