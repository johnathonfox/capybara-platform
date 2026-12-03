# W13 (#342): SOXX's 1m bars since it joined the registry, against SOXL's,
# and the /watch page's SSR shell. Read-only: one SELECT in the marketdata DB.
# paper-run-deadline: 60
NEEDS_OPEN=0
PG=$(kubectl -n trading get pod -l app=postgres -o name | head -1)
echo "== 1m bars per instrument and New York day, SOXX and SOXL, since 2026-12-01"
kubectl -n trading exec "$PG" -- psql -U trading -d marketdata -At -F ' | ' -c "
  SELECT instrument_id, (ts_open AT TIME ZONE 'America/New_York')::date AS ny_day,
         count(*) AS bars,
         min(ts_open AT TIME ZONE 'America/New_York') AS first_ny,
         max(ts_open AT TIME ZONE 'America/New_York') AS last_ny
  FROM md_bars_1m
  WHERE instrument_id IN ('SOXX.US','SOXL.US') AND ts_open >= '2026-12-01'
  GROUP BY 1, 2 ORDER BY 1, 2;" 2>&1 | tee /tmp/bars_census
if grep -q "^SOXX.US | 2026-12-03" /tmp/bars_census; then pass "SOXX has today's 1m bars"; else fail "no SOXX bars today"; fi
if grep -q "^SOXL.US | 2026-12-03" /tmp/bars_census; then pass "SOXL has today's 1m bars"; else fail "no SOXL bars today"; fi
echo "== the latest SOXX bars"
kubectl -n trading exec "$PG" -- psql -U trading -d marketdata -At -F ' | ' -c "
  SELECT ts_open AT TIME ZONE 'America/New_York', open, high, low, close, volume, source
  FROM md_bars_1m WHERE instrument_id = 'SOXX.US' ORDER BY ts_open DESC LIMIT 5;" 2>&1
