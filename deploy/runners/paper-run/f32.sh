# F-32: a sell limit below the market is sized at the market (PLAN "Sell
# limits judged at the market"). AAPL, regular session.
preflight
touch_instrument AAPL.US

quote AAPL
stop=$(px "$bid - 30")
c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"AAPL.US\",\"side\":\"sell\",\"order_type\":\"stop_limit\",\"stop_price\":\"$stop\",\"limit_price\":\"1.00\",\"qty\":\"100\",\"time_in_force\":\"day\"}"
expect 422 "F-32: a sell stop-limit of 100 at a 1.00 limit is refused"
expect_body exceeds_notional "F-32: refused as exceeds_notional"
expect_body "(100 at " "F-32: the refusal names the market price"
if [ -n "$(order_status "$c")" ]; then
  fail "F-32: the order was PLACED; cancelling it now"
  core POST /positions/AAPL.US/cancel-orders
fi

quote AAPL
lim=$(px "$ask + 50")
c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"AAPL.US\",\"side\":\"sell\",\"order_type\":\"limit\",\"limit_price\":\"$lim\",\"qty\":\"1\",\"time_in_force\":\"day\"}"
expect 202 "control: a sell limit of 1 at the ask + 50 is placed"
wait_status "$c" new 15
core POST /positions/AAPL.US/cancel-orders
expect 200 "control: the resting sell limit is cancelled"
wait_status "$c" canceled 15
finish
