# F-18: core-api refuses the shapes the ticket refuses, by direct POST
# /orders (PLAN "F-18 live paper checks").
preflight
touch_instrument AAPL.US

c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"BTC-USD.X\",\"side\":\"sell\",\"order_type\":\"market\",\"qty\":\"0.001\",\"time_in_force\":\"gtc\",\"protective_stop_px\":\"1000\"}"
expect 400 "F-18: a crypto sell with protective_stop_px is refused"

quote AAPL
lim=$(px "$bid - 20"); stp=$(px "$bid - 10")
c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"limit\",\"limit_price\":\"$lim\",\"qty\":\"1\",\"time_in_force\":\"day\",\"protective_stop_px\":\"$stp\"}"
expect 400 "F-18: a buy limit with its stop above the limit is refused"

tp=$(px "$ask + 20"); sl=$(px "$bid - 20")
c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"order_class\":\"bracket\",\"qty\":\"1.5\",\"time_in_force\":\"day\",\"take_profit\":{\"limit_price\":\"$tp\"},\"stop_loss\":{\"stop_price\":\"$sl\"}}"
expect 422 "F-18: an AAPL bracket of 1.5 is refused"
expect_body fractional_order_class "F-18: refused as fractional_order_class"

c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"BTC-USD.X\",\"side\":\"buy\",\"order_type\":\"market\",\"order_class\":\"bracket\",\"qty\":\"0.001\",\"time_in_force\":\"gtc\",\"take_profit\":{\"limit_price\":\"500000\"},\"stop_loss\":{\"stop_price\":\"1000\"}}"
expect 422 "F-18: a BTC bracket is refused"
expect_body crypto_order_class "F-18: refused as crypto_order_class"

c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"qty\":\"2\",\"time_in_force\":\"day\"}"
expect 202 "F-18 setup: a market buy of 2 is placed"
wait_status "$c" filled 30
quote AAPL
stp=$(px "$bid - 20")
c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"AAPL.US\",\"side\":\"sell\",\"order_type\":\"market\",\"qty\":\"1\",\"time_in_force\":\"day\",\"protective_stop_px\":\"$stp\"}"
expect 202 "F-18: a sell that trims the long, with a post-fill stop, is placed"
wait_status "$c" filled 30
sleep 5
broker '/v2/orders?status=open&symbols=AAPL'
echo "open AAPL orders after the trim: $(cat /tmp/body)"
[ "$(tr -d ' \n' < /tmp/body)" = "[]" ] && pass "F-18: no protective order was placed for the trim" || fail "F-18: an order rests after the trim"
core POST /positions/AAPL.US/close '{}'
expect 202 "F-18 teardown: Close of the remaining share is placed"
wait_gone AAPL
finish
