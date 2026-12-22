# The last 100 sweeps as core-api lists them (cost, model, tier, answer), to
# size the sweep eval. Read-only: one core-api GET.
# paper-run-deadline: 60
NEEDS_OPEN=0
core GET '/watch/sweeps?limit=100' > /dev/null
echo "SWEEPS HTTP $code bytes $(wc -c < /tmp/body)"
echo SW_BEGIN; gzip -9cn /tmp/body | base64 | tr -d '\n' | fold -w 4000; echo; echo SW_END
echo "RESULT read-only; nothing was sent"
[ "$code" = 200 ]
