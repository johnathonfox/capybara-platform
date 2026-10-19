# #227 after-hours window volume, read-only: does Alpaca's bars endpoint
# refuse a span that starts in the future (the scanner's 30Min span from
# 16:30 ET, asked between 16:00 and 16:30), and does it take a span whose
# end is in the future (the 1Min span to 16:29, asked before 16:29)? No order.
# paper-run-deadline: 120
NEEDS_OPEN=0
now=$(date -u +%s)
at() { date -u -d "@$(( now + $1 ))" +%Y-%m-%dT%H:%M:00Z; }
echo "now $(date -u +%FT%TZ)"
bars() {
  code=$(curl -sS -m 30 -o /tmp/t -w '%{http_code}' -G \
    --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
    --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
    --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
    --data-urlencode "symbols=AAPL,TSLA,SOXL" --data-urlencode "feed=sip" \
    --data-urlencode "limit=10000" "$@" "$DATA/v2/stocks/bars") || code=000
  echo "HTTP $code $(head -c 400 /tmp/t)"
}
echo "== A: 30Min, start now+10m, no end (the 16:30 span before 16:30)"
bars --data-urlencode "timeframe=30Min" --data-urlencode "start=$(at 600)"
[ "$code" = 400 ] || fail "A: expected 400, got $code"
echo "== B: 1Min, start now-10m, end now+20m (the minute span before 16:29)"
bars --data-urlencode "timeframe=1Min" --data-urlencode "start=$(at -600)" --data-urlencode "end=$(at 1200)"
[ "$code" = 200 ] || fail "B: expected 200, got $code"
echo "== C: 1Min, start now+5m, end now+20m (the minute span before 16:01)"
bars --data-urlencode "timeframe=1Min" --data-urlencode "start=$(at 300)" --data-urlencode "end=$(at 1200)"
echo "== D: 30Min, start now-10m, no end (the 16:30 span after 16:30)"
bars --data-urlencode "timeframe=30Min" --data-urlencode "start=$(at -600)"
[ "$code" = 200 ] || fail "D: expected 200, got $code"
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
