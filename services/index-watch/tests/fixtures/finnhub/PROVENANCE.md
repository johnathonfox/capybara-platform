# Finnhub fixtures

## `metric_nvda_2026-12-04.json`

NVDA's basic financials `metric` object from Finnhub's
`/stock/metric?metric=all`, as index-watch read it on `capybara-paper` on
2026-12-04 (W11) and stored it in `watch_fundamentals.raw`. Captured with the
paper-run harness (`deploy/runners/paper-run/w11-fundamentals.sh`:
`GET /watch/fundamentals?raw=NVDA` through core-api), the object's text cut
from the response unchanged.

Not the whole wire frame: `Finnhub::basic_metrics` keeps the `metric`
object's numeric entries only (131 of them here), and the response's
`series` is not read at all. It is what `fundamentals::map` is given, so it
is the frame its key names are tested against.
