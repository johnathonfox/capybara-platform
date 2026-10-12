# S15b: capture a 1-share AAPL short's /v2/positions frame (PLAN "S15b").
preflight
touch_instrument AAPL.US

c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"AAPL.US\",\"side\":\"sell\",\"order_type\":\"market\",\"qty\":\"1\",\"time_in_force\":\"day\"}"
expect 202 "S15b: a sell of 1 while flat (a short) is placed"
wait_status "$c" filled 30
sleep 2
broker /v2/positions
echo "== positions HTTP $code"
cat /tmp/body
echo
expect_body '"side":"short"' "S15b: the broker reports a short"
c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"qty\":\"1\",\"time_in_force\":\"day\"}"
expect 202 "S15b: the cover is placed"
wait_status "$c" filled 30
finish
