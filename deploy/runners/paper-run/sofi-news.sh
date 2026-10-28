# Has SOFI's report been issued, and how is it read? (operator 2026-10-28:
# "can we check if it's issued already, i think if it's issued read the
# sentiment and allow the trade"). Massive's news for SOFI since 10-26: per
# article its time, title (cut to 140 characters) and Massive's sentiment
# label for SOFI. Titles are vendor text, printed for the operator, never fed
# to a model. Read-only: Massive only, no core-api, no order.
# paper-run-deadline: 120
# paper-run-secrets: MASSIVE_API_KEY
NEEDS_OPEN=0
M=https://api.massive.com
UA=capybara-paper-probe/1
echo "now $(date -u +%FT%TZ)"
: > /tmp/news
code=$(curl -sS -m 60 -A "$UA" -o /tmp/news -w '%{http_code}' \
  --variable %MASSIVE_API_KEY \
  --expand-header 'Authorization: Bearer {{MASSIVE_API_KEY}}' \
  "$M/v2/reference/news?ticker=SOFI&published_utc.gte=2026-10-26T00:00:00Z&order=asc&sort=published_utc&limit=50") || code=000
echo "NEWS HTTP $code bytes $(wc -c < /tmp/news) sha256 $(sha256sum < /tmp/news | cut -c1-64)"
tr -d '\n' < /tmp/news | sed 's/},{"id":/}\n{"id":/g' | while IFS= read -r a; do
  t=$(echo "$a" | sed -n 's/.*"published_utc":"\([^"]*\)".*/\1/p')
  ti=$(echo "$a" | sed -n 's/.*"title":"\([^"]*\)".*/\1/p' | cut -c1-140)
  s=$(echo "$a" | grep -o '"ticker":"SOFI","sentiment":"[a-z]*"' | sed 's/.*"sentiment":"//; s/"//' | tr '\n' ',')
  echo "ARTICLE $t | SOFI ${s:-none} | $ti"
done
echo "RESULT read-only; nothing was sent"
