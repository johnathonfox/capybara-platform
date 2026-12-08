# F-50 option B: SEC's ticker map as a golden fixture, fetched with the
# operator's declared User-Agent (SEC fair access; www.sec.gov refuses a
# generic client). The value reaches curl through --variable, never argv or
# the log. Read only.
# paper-run-secrets: SEC_USER_AGENT
# paper-run-deadline: 120
NEEDS_OPEN=0
echo "captured_at $(date -u +%FT%TZ)"
code=$(curl -sS -m 90 --variable %SEC_USER_AGENT --expand-user-agent '{{SEC_USER_AGENT}}' --compressed \
  -o /tmp/b -w '%{http_code}' https://www.sec.gov/files/company_tickers_exchange.json) || code=000
echo "TICKERS HTTP $code bytes $(wc -c < /tmp/b)"
if [ "$code" = 200 ]; then
  echo "TICKERS sha256 $(sha256sum < /tmp/b | cut -d' ' -f1)"
  echo "TICKERS_GZB64_BEGIN"; gzip -9cn /tmp/b | base64; echo "TICKERS_GZB64_END"
else
  fail "ticker map (HTTP $code)"; echo "body: $(head -c 300 /tmp/b)"
fi
echo "RESULT failures=$failures"
