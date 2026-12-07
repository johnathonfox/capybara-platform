# Does today's trend candle follow after-hours prints? Compare the SOXL row's
# last with the trend's last close. Read-only GET.
# paper-run-deadline: 60
core GET "/watch/board"
expect 200 "board"
echo "== soxl row: $(grep -o '{[^{}]*"symbol":"SOXL"[^{}]*}' /tmp/body | grep -o '"last[a-z_]*":[^,]*' | tr '\n' ' ')"
echo "== trend last: $(grep -o '"trend":\[[^]]*\]' /tmp/body | grep -o '{[^}]*}' | tail -1)"
echo "== phase: $(grep -o '"session_phase":"[a-z_]*"' /tmp/body)"
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
