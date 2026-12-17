# Finnhub metric keys for NVDA (forward P/E, growth). Read only.
# paper-run-deadline: 120
NEEDS_OPEN=0
core GET "/watch/fundamentals?raw=NVDA" > /dev/null
echo "fund HTTP $code"
tr ',' '\n' < /tmp/body | grep -i -E 'pe|peg|growth|eps|forward|estimate' | head -80
echo "RESULT failures=$failures"
