# F-36: Alpaca's REST trades for minutes the nightly comparison found short
# of prints, to diff by exchange and trade id against the prints md_trades
# holds for the same minutes (devbox-diagnostics `prints`, same list). Which
# prints are missing, and when inside the minute, tells a dropped stretch of
# the stream from a kind of print the stream never carries.
#
# Read only: one market-data GET per page, no order and no core-api call, so
# no flat check and no teardown.
#
# Trades are printed 100 to a line: a job log is read back by its last
# 5,000 lines, and one busy minute of one symbol can exceed that.
#
# 2026-10-16, second pass: the 2026-10-15 minutes short on every equity that
# no deploy explains and the first pass's log did not reach (13:30, 13:39,
# 13:46, 19:50Z on SOXS, the thinnest tape; SOXL's 16:35Z), and two deploy
# minutes as controls (14:34, 18:13Z).
NEEDS_OPEN=0
MINUTES="SOXS.US@2026-10-15T13:30 SOXS.US@2026-10-15T13:39 SOXS.US@2026-10-15T13:46
SOXS.US@2026-10-15T14:34 SOXL.US@2026-10-15T16:35 SOXS.US@2026-10-15T18:13
SOXS.US@2026-10-15T19:50 SOXS.US@2026-10-15T19:55"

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
    # The trades array alone (its key may come first or last), split one
    # object per line, then joined 100 to a line tagged with the minute.
    sed 's/^.*"trades":\[//; s/\][^]]*$//; s/},{/}\n{/g' /tmp/body | grep '^{' \
      | awk -v m="$m" '{ printf "%s%s", (NR % 100 == 1 ? "REST " m " " : " "), $0 } NR % 100 == 0 { print "" } END { if (NR % 100) print "" }'
    # The token is base64: escape what a query string would misread.
    token=$(sed -n 's/.*"next_page_token":"\([^"]*\)".*/\1/p' /tmp/body | sed 's/+/%2B/g; s#/#%2F#g; s/=/%3D/g')
    [ -n "$token" ] || break
  done
  echo "-- $m: $pages page(s)"
done
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
