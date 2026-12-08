# #233 golden capture: Nasdaq Trader's public trading-halts RSS, as sent,
# for the halts parser's fixture: the channel head and the first 25 items,
# one line each, plus the whole body's size and digest. Read only.
# paper-run-deadline: 120
NEEDS_OPEN=0
hc=$(curl -sS -m 30 -o /tmp/halts -w '%{http_code}' 'https://www.nasdaqtrader.com/rss.aspx?feed=tradehalts') || hc=000
echo "== HTTP $hc bytes=$(wc -c < /tmp/halts) sha256=$(sha256sum /tmp/halts | cut -c1-64) items=$(grep -o '<item>' /tmp/halts | wc -l)"
tr -d '\r\n' < /tmp/halts | sed 's#</item>#</item>\n#g' > /tmp/lines
echo "== HEAD $(head -1 /tmp/lines | sed 's#<item>.*##')"
head -25 /tmp/lines | sed 's#^.*<item>#<item>#' | sed 's/^/== ITEM /'
echo "== TAIL $(tail -1 /tmp/lines)"
echo "== CODES $(grep -o '<ndaq:ReasonCode>[^<]*' /tmp/halts | sed 's/.*>//' | sort | uniq -c | tr '\n' ' ')"
echo "RESULT failures=$failures"
