# F-44 D slice 1 review, read-only: whether Alpaca lists a reverse split's
# ticker change as a name change too. Slice 0's market page holds a listed
# reverse split that renames (VTAK to VJET, ex 2026-10-05), and the SDK's
# reverse-split model drops the wire's `new_symbol`, so the swing funnel can
# name the post-split ticker only if a name change carries it. Two reads:
#   1. RENAMES: every name change processed 2026-09-15..2026-10-23;
#   2. VJET: the ten excluded types plus name_change for symbols=VTAK,VJET.
# Every body is printed gzip+base64 between markers, with the sha256 and byte
# count of the response bytes. Sends no order and needs no flat account.
# paper-run-deadline: 120
NEEDS_OPEN=0
ca() {
  code=$(curl -sS -m 60 -o /tmp/ca -w '%{http_code}' \
    --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
    --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
    --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
    "$DATA/v1/corporate-actions?$1") || code=000
}
read_paged() {
  name=$1; token=""; page=0
  while :; do
    q="$2&limit=1000"
    [ -n "$token" ] && q="$q&page_token=$token"
    ca "$q"; page=$((page + 1))
    echo "$name page $page HTTP $code bytes $(wc -c < /tmp/ca) query $q"
    if [ "$code" != 200 ]; then echo "$name body $(head -c 300 /tmp/ca)"; fail "$name page $page (HTTP $code)"; break; fi
    echo "$name page $page sha256 $(sha256sum < /tmp/ca | cut -d' ' -f1)"
    echo "${name}_PAGE_${page}_GZB64_BEGIN"; gzip -9cn /tmp/ca | base64; echo "${name}_PAGE_${page}_GZB64_END"
    token=$(sed -n 's/.*"next_page_token":"\([^"]*\)".*/\1/p' /tmp/ca)
    if [ -z "$token" ] || [ "$page" -ge 5 ]; then break; fi
  done
  echo "$name pages $page"
}
TYPES="reverse_split,forward_split,unit_split,stock_dividend,spin_off,cash_merger,stock_merger,stock_and_cash_merger,redemption,worthless_removal,name_change"
echo "captured_at $(date -u +%FT%TZ)"
read_paged RENAMES "types=name_change&start=2026-09-15&end=2026-10-23"
read_paged VJET "symbols=VTAK,VJET&types=$TYPES&start=2026-09-01&end=2026-10-23"
echo "RESULT read-only; nothing was sent; failures=$failures"
[ "$failures" -eq 0 ]
