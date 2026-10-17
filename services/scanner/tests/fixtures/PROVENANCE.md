# Scanner fixtures: provenance

Captured from Alpaca's **paper** trading host, never written by hand
(CLAUDE.md: golden fixtures are captured real wire frames).

| File | Captured | Request | Status | How |
|---|---|---|---|---|
| `alpaca/assets_census_2026-10-17.ndjson` | 2026-10-17T03:11:03Z | `GET /v2/assets?status=active&asset_class=us_equity` | 200 | paper-run `assets-census`, run 38997792985 |

`assets_census_2026-10-17.ndjson` holds 18 of that response's asset objects
(14,409 on the first run, 03:09Z), one per line, each exactly as sent: the list was split only at the
`},{` between objects, and each line's sha256 was printed on the host and
matched against this file before it was committed. The 18 were chosen to
cover every kind the scanner's universe rule excludes (`universe::non_equity`)
and the equities whose names say "units" or "right" that it must keep.
