# Index watch open items (W3, W7, W8, W10, W12, W13): what the paper host
# holds since Friday. Read-only GETs.
# paper-run-deadline: 60
NEEDS_OPEN=0
for p in "/watch/reviews" "/watch/recommendations" "/watch/scores" "/watch/events?kind=earnings" "/watch/prints" "/marketdata/feeds"; do
  core GET "$p"
  expect 200 "$p"
  echo "== $p"
  head -c 2500 /tmp/body; echo
done
echo "== earnings events (any)"
core GET "/watch/events"
grep -o '"kind":"earnings[^}]*' /tmp/body | head -5
grep -o '"kind":"[a-z_]*"' /tmp/body | sort | uniq -c
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
