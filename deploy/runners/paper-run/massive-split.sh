# Issue #228: whether Massive's snapshot `prevDay` is split-adjusted. The
# scanner puts an unadjusted previous close on today's share basis itself
# (F-41, Alpaca's bars are unadjusted); a vendor that had already adjusted it
# would be adjusted twice. 2026-10-19 was the ex-date of AMTD 1:60, CAPS 1:30,
# OBAI 1:20, FRGT 1:10 and GP 1:5 (Alpaca corporate actions, F-41 record), so
# their previous session is Friday's: unadjusted, AMTD closed 0.4979.
# Prints Massive's snapshot and Alpaca's for those five, raw.
#
# Read only: GETs to Massive and Alpaca's market data, no order, no core-api
# call, so no flat check and no teardown.
# paper-run-deadline: 120
# paper-run-secrets: MASSIVE_API_KEY
NEEDS_OPEN=0
M=https://api.massive.com
SYMS=AMTD,CAPS,OBAI,FRGT,GP
echo "now $(date -u +%FT%TZ)"
code=$(curl -sS -m 60 -o /tmp/few -w '%{http_code}' \
  --variable %MASSIVE_API_KEY \
  --expand-header 'Authorization: Bearer {{MASSIVE_API_KEY}}' \
  "$M/v2/snapshot/locale/us/markets/stocks/tickers?tickers=$SYMS") || code=000
echo "MASSIVE HTTP $code"
[ "$code" = 200 ] || fail "massive snapshot HTTP $code"
echo "RAW massive $(cat /tmp/few)"
echo "SHA massive $(sha256sum < /tmp/few | cut -d' ' -f1) bytes $(wc -c < /tmp/few)"
code=$(curl -sS -m 30 -o /tmp/snap -w '%{http_code}' \
  --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
  --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
  --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
  "$DATA/v2/stocks/snapshots?symbols=$SYMS&feed=sip") || code=000
echo "ALPACA snapshots HTTP $code $(cat /tmp/snap)"
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
