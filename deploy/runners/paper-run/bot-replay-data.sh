# Why soxl-us-fa0a, active since 2026-10-23, has sent no order (operator
# 2026-12-22: "go ahead" to the replay check). Read-only: SOXL's 1m SIP bars
# since 10-01 for a replay through the backtester, and what the paper account
# held over that time (fills and splits since 10-01, positions now), since a
# spec's max_positions counts every position in the account. Sends nothing.
# paper-run-deadline: 240
NEEDS_OPEN=0
echo "captured_at $(date -u +%FT%TZ)"
: > /tmp/all; token=""; page=0
while :; do
  q="symbols=SOXL&timeframe=1Min&start=2026-10-01T00:00:00Z&end=2026-12-22T16:30:00Z&limit=10000&adjustment=split&feed=sip&sort=asc"
  [ -n "$token" ] && q="$q&page_token=$token"
  code=$(curl -sS -m 60 -o /tmp/page -w '%{http_code}' \
    --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
    --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
    --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
    "$DATA/v2/stocks/bars?$q") || code=000
  if [ "$code" != 200 ]; then fail "bars page $page (HTTP $code)"; break; fi
  cat /tmp/page >> /tmp/all; echo >> /tmp/all
  token=$(sed -n 's/.*"next_page_token":"\([^"]*\)".*/\1/p' /tmp/page)
  page=$((page + 1))
  if [ -z "$token" ] || [ "$page" -ge 12 ]; then break; fi
  sleep 0.3
done
echo "BARS pages $page"
tr '{' '\n' < /tmp/all | sed -n 's/.*"c":\([0-9.]*\),"h":\([0-9.]*\),"l":\([0-9.]*\),"n":[0-9]*,"o":\([0-9.]*\),"t":"\([^"]*\)","v":\([0-9]*\).*/\5,\4,\2,\3,\1,\6/p' > /tmp/rows
echo "BARS rows $(wc -l < /tmp/rows) sha256 $(sha256sum < /tmp/rows | cut -d' ' -f1)"
echo BARS_BEGIN; gzip -9cn /tmp/rows | base64 | tr -d '\n' | fold -w 4000; echo; echo BARS_END
dump() { echo "${1}_BEGIN HTTP $code"; cat /tmp/body; echo; echo "${1}_END"; }
broker '/v2/account/activities?activity_types=FILL,SPLIT&after=2026-09-15T00:00:00Z&page_size=100&direction=asc'; dump ACTIVITY
broker /v2/positions; dump POSITIONS
broker '/v2/orders?status=open&limit=100&nested=true'; dump OPEN
echo "RESULT read-only; nothing was sent; failures=$failures"
[ "$failures" -eq 0 ]
