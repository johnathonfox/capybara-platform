# Market-data status after a deploy, read-only (F-15, F-25). Sends no order:
# it prints feed-handlers' arming report and the counters these fixes added,
# so a session that cannot reach the host can see them.
#   F-15: under DATA_SOURCE=live_paper the Alpaca feeds are armed (no
#         `data_source` disarm), and no 406 connection-limit refusal counted.
#   F-25: the equity feed is armed on the SIP tape, the consolidator is
#         producing bars, and how many duplicate prints it dropped (a rolling
#         deploy's two feed-handlers pods deliver the same prints).
NEEDS_OPEN=0
preflight

# metric URL NAME: the total of one counter over all its labels, 0 if absent.
metric() {
  curl -sS -m 10 "$1/metrics" | grep "^$2[{ ]" | awk '{s+=$NF} END {print s+0}'
}

echo "-- feed-handlers /feeds"
code=$(curl -sS -m 10 -o /tmp/body -w '%{http_code}' http://feed-handlers:8080/feeds) || code=000
echo "   HTTP $code $(cat /tmp/body)"
expect 200 "feed-handlers answers /feeds"
if grep -q '"disarmed_reason":"data_source"' /tmp/body; then
  fail "F-15: a feed is disarmed by DATA_SOURCE on the live_paper host"
else
  pass "F-15: no feed is disarmed by DATA_SOURCE (live_paper)"
fi
if grep -q '"tape":"sip"' /tmp/body; then
  pass "F-25: the equity feed is armed on SIP"
else
  fail "F-25: the equity feed is not armed on SIP"
fi

FH=http://feed-handlers:8080
CO=http://consolidator:8080
refused=$(metric "$FH" feed_connection_limit_refused_total)
trades=$(metric "$FH" feed_trades_produced_total)
reconnects=$(metric "$FH" feed_reconnects_total)
echo "feed-handlers: trades produced $trades, reconnects $reconnects, connection-limit refusals $refused"
[ "$refused" = 0 ] && pass "F-15: no 406 connection-limit refusal" \
  || fail "F-15: $refused connection-limit refusal(s)"
[ "$trades" -gt 0 ] 2>/dev/null && pass "F-25: SIP trades are flowing ($trades)" \
  || echo "note: no trade produced yet by this pod"

bars=$(metric "$CO" consolidator_bars_produced_total)
dups=$(metric "$CO" consolidator_trades_duplicate_total)
late=$(metric "$CO" consolidator_trades_already_emitted_total)
agg=$(metric "$CO" consolidator_agg_errors_total)
echo "consolidator: bars produced $bars, duplicate prints dropped $dups, already-emitted $late, other agg errors $agg"
[ "$bars" -gt 0 ] 2>/dev/null && pass "F-25: the consolidator is producing bars ($bars)" \
  || echo "note: no bar produced yet by this consolidator pod"

# Where a silent tape stops (2026-10-15: no print stored after 16:56Z). Every
# counter of both services, twice, SPAN seconds apart: what moves between the
# reads shows how far prints get. Liveness probes climbing while trades stay
# put mean the socket answers but carries no print; unknown or overlap
# climbing mean prints arrive and are dropped before the bus.
counters() {
  curl -sS -m 10 "$1/metrics" | grep -E "^$2" | grep -vE '_(bucket|sum|count)[{ ]' | sort
}
SPAN=45
counters "$FH" feed_ > /tmp/fh0; counters "$CO" consolidator_ > /tmp/co0
echo "-- SIP latest trades at Alpaca (REST, read only)"
code=$(curl -sS -m 30 -o /tmp/body -w '%{http_code}' \
  --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
  --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
  --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
  "$DATA/v2/stocks/trades/latest?symbols=AAPL,MSFT,SPY,SOXL,SOXS&feed=sip") || code=000
echo "   HTTP $code $(cat /tmp/body)"
echo "-- waiting ${SPAN}s between counter reads"
sleep "$SPAN"
counters "$FH" feed_ > /tmp/fh1; counters "$CO" consolidator_ > /tmp/co1
for side in fh co; do
  echo "-- $side counters (then | +${SPAN}s)"
  awk 'FNR == NR { k = $0; sub(/ [^ ]*$/, "", k); a[k] = $NF; keys[k] = 1; next }
       { k = $0; sub(/ [^ ]*$/, "", k); b[k] = $NF; keys[k] = 1 }
       END { for (k in keys) { x = (k in a) ? a[k] : "-"; y = (k in b) ? b[k] : "-"
             printf "   %s %s | %s%s\n", k, x, y, (x != y) ? "  <- moved" : "" } }' \
    /tmp/${side}0 /tmp/${side}1 | sort
done
finish
