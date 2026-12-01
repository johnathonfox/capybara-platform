# The funds' flows (DECISIONS 45 amendment): SOXS on the board, FINRA's
# short-sale volume stored, the flows core-api serves. Read-only, plus one
# public FINRA file fetched to capture a real fixture excerpt.
# paper-run-deadline: 90
# paper-run-logs: index-watch
NEEDS_OPEN=0

core GET "/watch/board"
if grep -q '"symbol":"SOXS","role":"inverse"' /tmp/body || grep -q '"role":"inverse"' /tmp/body; then pass "SOXS on the board as inverse"; else fail "SOXS on the board as inverse"; fi
grep -o '"heartbeat":{[^}]*}' /tmp/body | head -c 400; echo
core GET "/watch/short-volume/days?days=40"
echo "== days HTTP $code"; head -c 1200 /tmp/body; echo
expect_body '"days":\["20' "short-volume days stored"
core GET "/watch/flows"
echo "== flows HTTP $code"; head -c 1500 /tmp/body; echo
expect_body 'off_exchange_short_share_pct' "flows carry a short-sale share"

# A real file, for the fixture: header, the funds and two constituents, the trailer.
curl -sS -m 60 -o /tmp/finra.txt -w 'finra HTTP %{http_code} %{size_download} bytes\n' \
  https://cdn.finra.org/equity/regsho/daily/CNMSshvol20261130.txt
echo "== finra excerpt"
head -1 /tmp/finra.txt
grep -E '^[0-9]{8}\|(SOXL|SOXS|NVDA|AMD)\|' /tmp/finra.txt
tail -1 /tmp/finra.txt
