# #384: forward P/E and PEG on stored fundamentals. Read only.
# paper-run-deadline: 120
NEEDS_OPEN=0
core GET "/watch/fundamentals" > /dev/null
echo "fund HTTP $code"
echo "with forward_pe: $(grep -o '"forward_pe":"[^"]*"' /tmp/body | wc -l) / rows: $(grep -o '"symbol":"' /tmp/body | wc -l)"
grep -o '{[^{}]*"symbol":"\(NVDA\|MU\|AMD\|INTC\)"[^{}]*}' /tmp/body | grep -o '"\(symbol\|forward_pe\|forward_peg\)":[^,}]*' | tr '\n' ' '; echo
echo "RESULT failures=$failures"
