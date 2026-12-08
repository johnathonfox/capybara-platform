# #233 golden capture: Nasdaq Trader's public trading-halts RSS, as sent,
# for the halts parser's fixture. Read only: one GET, no credentials.
# paper-run-deadline: 120
NEEDS_OPEN=0
hc=$(curl -sS -m 30 -D /tmp/hh -o /tmp/halts -w '%{http_code}' 'https://www.nasdaqtrader.com/rss.aspx?feed=tradehalts') || hc=000
echo "== HTTP $hc bytes=$(wc -c < /tmp/halts) sha256=$(sha256sum /tmp/halts | cut -c1-64)"
echo "== headers: $(grep -i 'content-type\|cache-control\|last-modified' /tmp/hh | tr -d '\r' | tr '\n' ' ')"
echo "== BEGIN BODY BASE64"
base64 -w 0 /tmp/halts; echo
echo "== END BODY"
echo "RESULT failures=$failures"
