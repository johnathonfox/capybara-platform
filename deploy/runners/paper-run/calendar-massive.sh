# The market calendar (#339), and how the Massive users are faring since the
# plan dropped to free. Read-only.
# paper-run-deadline: 60
# paper-run-logs: index-watch idea-scout scanner
NEEDS_OPEN=0

core GET "/market/calendar?start=2026-11-20&end=2026-12-31"
echo "== calendar HTTP $code"; head -c 3000 /tmp/body; echo
expect 200 "the broker's calendar"
core GET "/watch/board"
echo "== board market"; grep -o '"market":{[^}]*}[^}]*}[^}]*}' /tmp/body | head -c 600; echo
expect_body '"today_session"' "the board carries today's session"
echo "== universe-facts job runs"
kubectl -n trading get jobs -l app=universe-facts --sort-by=.metadata.creationTimestamp 2>&1 | tail -6 || true
kubectl -n trading get cronjobs 2>&1 | head -20 || true
