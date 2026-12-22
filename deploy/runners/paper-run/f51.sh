# F-51: a bot's entry while the account holds positions it does not trade.
# The fix is in bot-runtime (which positions reach the spec's limits), so
# this shows the two facts it rests on, against the deployed core-api:
#   1. `GET /positions` answers for the whole account, naming other holdings
#      by registry-shaped ids (`BRZE.US`), which the bot now filters by;
#   2. a bot-shaped entry (market, bracket legs, a strategy_id) is accepted,
#      fills and is guarded at the broker while those are held, and a bot's
#      close leaves them alone.
# AAPL, 1 share, regular session. Only AAPL must be flat: the rest is the
# operator's.
FLAT_SCOPE=AAPL
preflight
others() { broker /v2/positions; tr '{' '\n' < /tmp/body | sed -n 's/.*"symbol":"\([^"]*\)".*"qty":"\([^"]*\)".*/\1 \2/p' | grep -v '^AAPL ' | sort; }
before=$(others); echo "others before: $(echo "$before" | tr '\n' ';')"
[ -n "$before" ] || { fail "nothing else is held, so this proves nothing"; echo "RESULT failures=$failures"; exit 1; }
touch_instrument AAPL.US
core GET /positions
for s in $(echo "$before" | cut -d' ' -f1); do expect_body "\"$s.US\"" "core-api lists $s.US among the account's positions"; done
quote AAPL
[ -n "$bid" ] || { fail "no quote"; finish; exit 1; }
k=$(coid); used "$k"
core POST /orders "{\"client_order_id\":\"$k\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"order_class\":\"bracket\",\"qty\":\"1\",\"time_in_force\":\"day\",\"take_profit\":{\"limit_price\":\"$(px "$bid * 1.06")\"},\"stop_loss\":{\"stop_price\":\"$(px "$bid * 0.97")\"},\"strategy_id\":\"paper-run\"}"
expect 202 "bot-shaped entry accepted with other positions held"
wait_status "$k" filled 60
frame f51-entry "/v2/orders:by_client_order_id?client_order_id=$k&nested=true"
expect_body '"order_class":"bracket"' "held as a bracket at the broker"
core POST /positions/AAPL.US/close "{\"client_order_id\":\"$(coid)\"}"
wait_gone AAPL 45
after=$(others)
if [ "$before" = "$after" ]; then pass "every other position unchanged"; else fail "other positions changed: $after"; fi
finish
