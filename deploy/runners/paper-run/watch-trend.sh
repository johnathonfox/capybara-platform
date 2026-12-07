# After #361: does the board carry SOXL's daily trend? Read-only GET.
# paper-run-deadline: 60
core GET "/watch/board"
expect 200 "board"
echo "== trend sessions: $(grep -o '"session":"[0-9-]*"' /tmp/body | wc -l)"
echo "== first: $(grep -o '"session":"[0-9-]*"' /tmp/body | head -1)"
echo "== last 3:"; grep -o '{"session":"[0-9-]*"[^}]*}' /tmp/body | tail -3
echo "== heartbeat errors:"; grep -o '"errors":\[[^]]*\]' /tmp/body | head -3
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
