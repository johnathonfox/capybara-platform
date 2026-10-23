# F-44 D slice 0 (docs/superpowers/specs/2026-10-23-f44d-scout-swing-funnel-design.md),
# read-only: Alpaca's multi-symbol daily bars with an `end` bound, the request
# the swing funnel's stage 2 makes for its whole shortlist. `limit=100` forces
# paging over three symbols' ~90 sessions, so the golden test sees how a page
# cuts across symbols and how `next_page_token` chains. Each page is printed
# as is and again gzip+base64, with the sha256 and byte count of the
# response bytes, so a fixture saved from the log is checked against the
# frame curl received. Sends no order and needs no flat account.
# paper-run-deadline: 60
NEEDS_OPEN=0
SYMS="NVDA,SPY,CTVA"
token=""; page=0
echo "captured_at $(date -u +%FT%TZ)"
while :; do
  q="symbols=$SYMS&timeframe=1Day&start=2026-06-15T00:00:00Z&end=2026-10-23T03:59:00Z&limit=100&adjustment=split&feed=sip&sort=asc"
  [ -n "$token" ] && q="$q&page_token=$token"
  code=$(curl -sS -m 30 -o /tmp/bars -w '%{http_code}' \
    --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
    --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
    --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
    "$DATA/v2/stocks/bars?$q") || code=000
  page=$((page + 1))
  echo "BARS page $page HTTP $code bytes $(wc -c < /tmp/bars) query $q"
  if [ "$code" != 200 ]; then fail "bars page $page (HTTP $code)"; break; fi
  echo "BARS page $page sha256 $(sha256sum < /tmp/bars | cut -d' ' -f1)"
  echo "BARS_PAGE_${page}_BEGIN"; cat /tmp/bars; echo; echo "BARS_PAGE_${page}_END"
  echo "BARS_PAGE_${page}_GZB64_BEGIN"; gzip -9cn /tmp/bars | base64; echo "BARS_PAGE_${page}_GZB64_END"
  token=$(sed -n 's/.*"next_page_token":"\([^"]*\)".*/\1/p' /tmp/bars)
  if [ -z "$token" ] || [ "$page" -ge 6 ]; then break; fi
done
echo "BARS pages $page"
echo "RESULT read-only; nothing was sent; failures=$failures"
[ "$failures" -eq 0 ]
