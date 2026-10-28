# Has SOFI's report been issued, and how is it read? (operator 2026-10-28:
# "can we check if it's issued already, i think if it's issued read the
# sentiment and allow the trade"). Massive's news for SOFI since 10-26, with
# its per-ticker `insights` sentiment labels. The body is kept whole (base64)
# so it can become a captured fixture for reported-earnings work. Read-only:
# Massive only, no core-api, no order.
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
[ -s /tmp/news ] && echo "KEEP massive/news_sofi_2026-10-28.json b64 $(base64 -w0 < /tmp/news)"
echo "RESULT read-only; nothing was sent"
