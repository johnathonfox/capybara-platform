# Per-stock earnings history for /watch/:symbol (operator 2026-12-16): what
# Finnhub's plan returns for one symbol's calendar over a wide window, and
# for its EPS surprises. Read only; the key reaches curl through --variable,
# never argv or the log.
# paper-run-secrets: FINNHUB_API_KEY
# paper-run-deadline: 120
NEEDS_OPEN=0
fh() {  # fh NAME PATH_AND_QUERY
  code=$(curl -sS -m 30 --variable %FINNHUB_API_KEY --expand-header 'X-Finnhub-Token: {{FINNHUB_API_KEY}}' \
    -o /tmp/b -w '%{http_code}' "https://finnhub.io/api/v1$2") || code=000
  echo "$1 HTTP $code bytes $(wc -c < /tmp/b)"
  echo "$1 body: $(head -c 1500 /tmp/b)"
  sleep 1.2
}
fh CAL_NVDA "/calendar/earnings?symbol=NVDA&from=2025-09-01&to=2027-04-30"
fh CAL_MU "/calendar/earnings?symbol=MU&from=2025-09-01&to=2027-04-30"
fh SURP_NVDA "/stock/earnings?symbol=NVDA"
fh SURP_MU "/stock/earnings?symbol=MU&limit=8"
echo "RESULT failures=$failures"
