# F-44 D slice 0 (docs/superpowers/specs/2026-10-23-f44d-scout-swing-funnel-design.md),
# read-only, after ca-types. Two reads the swing funnel's corporate-actions
# rule depends on:
#   1. AHEAD: every excluded type with a processing date after today, so the
#      record shows whether Alpaca lists an announced action before it is
#      processed (`pending_corporate_action` needs that, else it never fires);
#   2. REDEMPTIONS: redemptions over 2026 so far, since ca-types' six-week
#      window held none and the mapping's golden test needs a real one.
# Every body is printed gzip+base64 between markers, with the sha256 and byte
# count of the response bytes, so a fixture saved from the log is checked
# against the frame curl received. Sends no order and needs no flat account.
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

# read NAME QUERY: one paged read, at most 5 pages of 1000.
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

echo "captured_at $(date -u +%FT%TZ)"
read_paged AHEAD "types=$TYPES&start=2026-10-24&end=2026-12-31"
read_paged REDEMPTIONS "types=redemption&start=2026-01-01&end=2026-10-23"
echo "RESULT read-only; nothing was sent; failures=$failures"
[ "$failures" -eq 0 ]
