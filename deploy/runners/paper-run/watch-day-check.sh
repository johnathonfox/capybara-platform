# The board's moves over 5, 15 and the move window, every row. Read only.
# paper-run-deadline: 300
NEEDS_OPEN=0
for n in 1 2 3; do
core GET "/watch/board" > /dev/null
echo "board HTTP $code as_of $(grep -o '"as_of_ns":[0-9]*' /tmp/body)"
grep -o '{[^{}]*"symbol":"[A-Z]*"[^{}]*}' /tmp/body | while read -r r; do
  echo "$r" | grep -o '"\(symbol\|move_5m_atr\|move_15m_atr\|move_window_atr\|last_trade_ns\)":[^,}]*' | tr '\n' ' '; echo
done | grep -v '"move_5m_atr":null "move_15m_atr":null' | head -40
sleep 50
done
echo "RESULT failures=$failures"
