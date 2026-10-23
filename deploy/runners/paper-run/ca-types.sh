# F-44 D slice 0 (docs/superpowers/specs/2026-10-23-f44d-scout-swing-funnel-design.md),
# read-only: Alpaca's corporate actions for every type the swing funnel
# excludes, captured as raw frames for the corporate-actions mapping's golden
# test. Two reads:
#   1. the named cases the dry run must catch (CTVA's spin-off, the 10-19
#      reverse splits, the pinned takeover targets), one page, printed as is;
#   2. the whole market over the process dates 2026-09-15..2026-10-23, paged
#      (at most 10 pages of 1000), each page gzip+base64 between markers so
#      the exact bytes survive the job log.
# Sends no order and needs no flat account.
# paper-run-deadline: 120
NEEDS_OPEN=0
TYPES="reverse_split,forward_split,unit_split,stock_dividend,spin_off,cash_merger,stock_merger,stock_and_cash_merger,redemption,worthless_removal"
ca() {
  code=$(curl -sS -m 60 -o /tmp/ca -w '%{http_code}' \
    --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
    --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
    --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
    "$DATA/v1/corporate-actions?$1") || code=000
}

echo "captured_at $(date -u +%FT%TZ)"
NAMED="CTVA,AMTD,CAPS,FRGT,GP,INNI,OBAI,SLN,PTC,OPCH,PCRX,BMBL"
ca "symbols=$NAMED&types=$TYPES&start=2026-09-01&end=2026-10-23&limit=1000"
echo "NAMED HTTP $code bytes $(wc -c < /tmp/ca) query symbols=$NAMED&types=$TYPES&start=2026-09-01&end=2026-10-23&limit=1000"
echo "NAMED_BODY_BEGIN"; cat /tmp/ca; echo; echo "NAMED_BODY_END"
[ "$code" = 200 ] || fail "named corporate actions (HTTP $code)"

token=""; page=0
while :; do
  q="types=$TYPES&start=2026-09-15&end=2026-10-23&limit=1000"
  [ -n "$token" ] && q="$q&page_token=$token"
  ca "$q"; page=$((page + 1))
  echo "MARKET page $page HTTP $code bytes $(wc -c < /tmp/ca) query $q"
  if [ "$code" != 200 ]; then fail "market page $page (HTTP $code)"; break; fi
  echo "MARKET_PAGE_${page}_GZB64_BEGIN"; gzip -9c /tmp/ca | base64; echo "MARKET_PAGE_${page}_GZB64_END"
  token=$(sed -n 's/.*"next_page_token":"\([^"]*\)".*/\1/p' /tmp/ca)
  if [ -z "$token" ] || [ "$page" -ge 10 ]; then break; fi
done
echo "MARKET pages $page"
echo "RESULT read-only; nothing was sent; failures=$failures"
[ "$failures" -eq 0 ]
