# F-36: Alpaca's REST trades for minutes the nightly comparison found short
# of prints, one trade per line, to diff by exchange and trade id against the
# prints md_trades holds for the same minutes (devbox-diagnostics `prints`,
# same list). Which prints are missing, and when inside the minute, tells a
# dropped stretch of the stream from a kind of print the stream never carries.
#
# Read only: one market-data GET per page, no order and no core-api call, so
# no flat check and no teardown.
#
# 2026-10-16: the 2026-10-15 minutes short on every equity that no deploy
# explains (13:30, 13:39, 13:46, 19:50, 19:55, 19:59, 20:00Z), on SOXS, the
# thinnest tape, plus SOXL's 16:35Z.
NEEDS_OPEN=0
MINUTES="SOXS.US@2026-10-15T13:30 SOXS.US@2026-10-15T13:39 SOXS.US@2026-10-15T13:46
SOXL.US@2026-10-15T16:35 SOXS.US@2026-10-15T19:50 SOXS.US@2026-10-15T19:55
SOXS.US@2026-10-15T19:59 SOXS.US@2026-10-15T20:00"

for m in $MINUTES; do
  sym=${m%%.*}
  at=${m#*@}
  token=""
  pages=0
  while :; do
    code=$(curl -sS -m 60 -o /tmp/body -w '%{http_code}' \
      --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
      --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
      --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
      "$DATA/v2/stocks/$sym/trades?start=$at:00Z&end=$at:59.999999999Z&feed=sip&limit=10000${token:+&page_token=$token}") || code=000
    pages=$((pages + 1))
    if [ "$code" != 200 ]; then
      fail "$m: HTTP $code $(head -c 300 /tmp/body)"
      break
    fi
    # One trade object per line, each tagged with the minute it answers.
    sed 's/^{"trades":\[//; s/\],"symbol".*$//; s/},{/}\n{/g' /tmp/body | grep '^{' | sed "s/^/REST $m /"
    # The token is base64: escape what a query string would misread.
    token=$(sed -n 's/.*"next_page_token":"\([^"]*\)".*/\1/p' /tmp/body | sed 's/+/%2B/g; s#/#%2F#g; s/=/%3D/g')
    [ -n "$token" ] || break
  done
  echo "-- $m: $pages page(s)"
done
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
