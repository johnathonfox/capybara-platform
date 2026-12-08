# #233 golden capture, part 2: every item that is not a LULD pause (news,
# regulatory and multi-day halts, the ones still halted) plus the date span
# of the whole feed. Read only.
# paper-run-deadline: 120
NEEDS_OPEN=0
hc=$(curl -sS -m 30 -o /tmp/halts -w '%{http_code}' 'https://www.nasdaqtrader.com/rss.aspx?feed=tradehalts') || hc=000
echo "== HTTP $hc bytes=$(wc -c < /tmp/halts) items=$(grep -o '<item>' /tmp/halts | wc -l) at $(date -u +%FT%TZ)"
tr -d '\r\n' < /tmp/halts | sed 's#</item>#</item>\n#g' > /tmp/lines
echo "== DATES $(grep -o '<ndaq:HaltDate>[^<]*' /tmp/halts | sed 's/.*>//' | sort | uniq -c | tr '\n' ' ')"
echo "== NORESUME $(grep -c '<ndaq:ResumptionDate />' /tmp/lines)"
echo "== MARKETS $(grep -o '<ndaq:Market>[^<]*' /tmp/halts | sed 's/.*>//' | sort | uniq -c | tr '\n' ' ')"
grep -v '<ndaq:ReasonCode>LUDP<' /tmp/lines | grep '<item>' | sed 's#^.*<item>#<item>#' | sed 's#<description>.*</description>##' | sed 's/^/== ITEM /'
echo "RESULT failures=$failures"
