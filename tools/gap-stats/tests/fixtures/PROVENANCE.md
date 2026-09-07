# Gap-stats golden fixture — provenance

`SOXL_1m_bars.ndjson` — REAL 1-minute bars for `SOXL.US`, captured 2026-09-04
from the k3d cluster's `marketdata` database (`md_bars_1m`), covering the six
most recent trading dates held there.

Captured, never written. Hand-authored fixtures are banned here for cause: the
legacy system's fabricated ones stayed green while real frames failed
(`docs/legacy/LESSONS.md`).

## What it pins

The capture is deliberately **not** filtered to regular hours — it carries the
pre-market and after-hours bars too. That is the point. About 59% of a US
equity's 1m bars fall outside regular trading hours (`F-2`), and a fixture
pre-filtered to RTH would let a broken session filter pass: the derivation
would have nothing left to get wrong.

Expected regular-hours sessions, computed independently (Python + zoneinfo, not
by the code under test):

| date | open | close |
|---|---|---|
| 2026-08-19 | 132.57 | 120.59 |
| 2026-08-20 | 119.6 | 122.195 |
| 2026-08-21 | 126.465 | 120.625 |
| 2026-09-02 | 104.51 | 106.36 |
| 2026-09-03 | 103.11 | 106.82 |
| 2026-09-04 | 111.165 | 116.13 |

Note the dates are not contiguous — 2026-08-21 to 2026-09-02 skips a weekend
and more. Sessions are paired by ADJACENCY in the sorted series, not by
calendar arithmetic, so a gap across a market holiday is still one overnight
gap. That is correct: the stop was exposed across the whole interval.

## Whole-history cross-check

Against the full 758-session history in the same table (2023-08-18 to
2026-09-04), this derivation yields p1 **-13.51%**, p5 -7.38%, p50 +0.49%, and
17.7% of nights worse than -3%. `F-11` independently measured p1 -14.44%, p5
-8.41%, p50 +0.45%, and 18.5% over two years of SIP **daily** bars to
2026-08-20. Different window and different vendor series, same distribution —
which is the check that matters.

## Regenerate

```sh
kubectl -n trading exec deploy/postgres -- sh -c "psql -U trading -d marketdata -tAc \"
WITH days AS (
  SELECT DISTINCT (ts_open AT TIME ZONE 'America/New_York')::date AS d
  FROM md_bars_1m WHERE instrument_id='SOXL.US' ORDER BY d DESC LIMIT 6
)
SELECT json_build_object('ts_ns', ts_open_ns, 'open', open::text, 'close', close::text)
FROM md_bars_1m
WHERE instrument_id='SOXL.US'
  AND (ts_open AT TIME ZONE 'America/New_York')::date IN (SELECT d FROM days)
ORDER BY ts_open_ns\"" | sed '/^$/d' > SOXL_1m_bars.ndjson
```

Never hand-edit. If the expected table above changes, the capture changed —
find out why before updating it.
