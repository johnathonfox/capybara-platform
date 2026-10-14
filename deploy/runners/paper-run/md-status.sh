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
finish
