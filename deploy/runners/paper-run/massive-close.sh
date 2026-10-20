# Issue #228: what Massive's all-tickers snapshot holds after the close, set
# against Alpaca's, before the scanner reads it. For five liquid symbols:
# - Massive's snapshot, raw (for a fixture): `day`, `prevDay`, `min`,
#   `updated`, and `lastTrade`/`lastQuote` if the plan carries them;
# - Alpaca's SIP snapshot for the same five: `dailyBar` (its `c` is the
#   official close after 16:00, measured 2026-10-16) and `prevDailyBar`;
# - the closing cross itself: Alpaca's SIP trades stamped 20:00:00Z, where
#   condition `6` marks the closing print.
# The question: is Massive's `day.c` that closing print after hours, or does it
# follow the after-hours trades? And is `prevDay` the previous session?
#
# Read only: GETs to Massive and Alpaca's market data, no order, no core-api
# call, so no flat check and no teardown.
# paper-run-deadline: 120
# paper-run-secrets: MASSIVE_API_KEY
NEEDS_OPEN=0
M=https://api.massive.com
SYMS=AAPL,TSLA,SOXL,NVDA,SPY
day=$(date -u +%F)
echo "now $(date -u +%FT%TZ)"

aget() {
  code=$(curl -sS -m 30 -o "$2" -w '%{http_code}' \
    --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
    --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
    --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
    "$1") || code=000
}

code=$(curl -sS -m 60 -o /tmp/few -w '%{http_code}' \
  --variable %MASSIVE_API_KEY \
  --expand-header 'Authorization: Bearer {{MASSIVE_API_KEY}}' \
  "$M/v2/snapshot/locale/us/markets/stocks/tickers?tickers=$SYMS") || code=000
echo "MASSIVE HTTP $code"
[ "$code" = 200 ] || fail "massive snapshot HTTP $code"
echo "RAW massive $(cat /tmp/few)"
echo "SHA massive $(sha256sum < /tmp/few | cut -d' ' -f1) bytes $(wc -c < /tmp/few)"

aget "$DATA/v2/stocks/snapshots?symbols=$SYMS&feed=sip" /tmp/snap
echo "ALPACA snapshots HTTP $code $(cat /tmp/snap)"
[ "$code" = 200 ] || fail "alpaca snapshots HTTP $code"

for s in $(echo "$SYMS" | tr ',' ' '); do
  aget "$DATA/v2/stocks/$s/trades?feed=sip&start=${day}T20:00:00Z&end=${day}T20:00:01Z&limit=100" /tmp/t
  # Only the prints carrying condition 6 (the closing print); the rest of the
  # second is noise for this question.
  cross=$(tr -d '\n' < /tmp/t | sed 's/},{/}\n{/g' | grep '"6"' | sed -n 's/.*"p":\([0-9.]*\).*"t":"\([^"]*\)".*/\1 \2/p' | head -3 | tr '\n' ';')
  echo "CROSS $s HTTP $code $cross"
done
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
