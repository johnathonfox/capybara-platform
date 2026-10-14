# F-20 controls (PLAN "F-20 paper" step 4) and the order frames it asks for
# (step 5). Each control runs alone and is torn down before the next: a
# second buy beside a resting sell leg is a wash-trade refusal.
preflight
touch_instrument AAPL.US
start=$(date -u +%Y-%m-%dT%H:%M:%SZ)

# A: a market OTO buy of 1.
quote AAPL
sl=$(px "$bid - 20")
a=$(coid); used "$a"
core POST /orders "{\"client_order_id\":\"$a\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"order_class\":\"oto\",\"qty\":\"1\",\"time_in_force\":\"day\",\"stop_loss\":{\"stop_price\":\"$sl\"},\"strategy_id\":\"paper-run\"}"
expect 202 "control A: a market OTO buy of 1 is placed"
wait_status "$a" filled 30
sleep 2
frame oto-filled "/v2/orders?status=all&nested=true&symbols=AAPL&after=$start"
teardown

# B: a filled bracket buy of 1; then a sweep pass. A MARKET entry: a limit
# through the touch is refused 422 `marketable` (risk/validate.rs, run
# 38574609021), bracket parent or not. Its frame lists only B's orders.
bstart=$(date -u +%Y-%m-%dT%H:%M:%SZ)
quote AAPL
tp=$(px "$ask + 20"); sl=$(px "$bid - 20")
b=$(coid); used "$b"
core POST /orders "{\"client_order_id\":\"$b\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"order_class\":\"bracket\",\"qty\":\"1\",\"time_in_force\":\"day\",\"take_profit\":{\"limit_price\":\"$tp\"},\"stop_loss\":{\"stop_price\":\"$sl\"},\"strategy_id\":\"paper-run\"}"
expect 202 "control B: a market bracket buy of 1 is placed"
wait_status "$b" filled 30
sleep 70
frame bracket-filled "/v2/orders?status=all&nested=true&symbols=AAPL&after=$bstart"
teardown

# C: a resting OTO buy limit of 1, about 10% under the bid.
quote AAPL
lim=$(px "$bid * 0.90"); sl=$(px "$bid * 0.85")
c=$(coid); used "$c"
core POST /orders "{\"client_order_id\":\"$c\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"limit\",\"limit_price\":\"$lim\",\"order_class\":\"oto\",\"qty\":\"1\",\"time_in_force\":\"day\",\"stop_loss\":{\"stop_price\":\"$sl\"},\"strategy_id\":\"paper-run\"}"
expect 202 "control C: a resting OTO buy limit of 1 is placed"
wait_status "$c" new 15
frame oto-resting "/v2/orders?status=open&nested=true&symbols=AAPL"
finish
