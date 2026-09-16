# Out-of-hours routing follows the broker's session (#93) and a bot's queued entry is refused (#90) — verified 2026-09-16

## The broker knows half days and holidays
`GET /v3/clock?markets=NYSE` (paper), evaluated with `time=`:

| instant (UTC) | ET | phase | until |
|---|---|---|---|
| 2025-11-28 18:30 | Fri 13:30, half day | `post` | 17:00 ET |
| 2025-11-28 22:30 | Fri 17:30, half day | `closed` | Mon 04:00 |
| 2025-12-25 15:00 | Christmas 10:00 | `closed` (`is_market_day: false`) | Dec 26 04:00 |
| 2026-09-16 09:00 | 05:00 | `pre` | 09:30 |
| 2026-09-19 15:00 | Saturday | `closed` | Mon 04:00 |

`common::session`'s fixed windows call the half day's 13:30 "regular" and
Christmas 10:00 "regular". core-api's routing now asks the broker
(`TradingClient::us_session_phase`, cached until `phase_until`), falling back
to the fixed windows only when the broker cannot answer
(`session_phase_fallback_total`).

## #90 live, k3d (ARMED, paper), post-market 16:53–16:55 ET
A service-principal (bot) `AAPL.US buy market qty 1 gtc` carrying
`protective_stop_px`; no active AAPL spec declares `sessions: extended`, so
extended routing declines.

| core-api | response | broker |
|---|---|---|
| `gap92-1789591218` (before) | 202 submitted | **`accepted` market order, queued for the open** (cancelled by the test) |
| `sess90-1789592020` (`sha256:22d4a3c0…`) | 422 `market_closed_for_entry: … (session phase AfterHours)` | order not found |

After: `out_of_hours_bot_entries_refused_total 1`, no
`session_phase_fallback_total` series (the phase came from `/v3/clock`).

## Regression: extended routing still works on the broker phase
Same image. A bot `SOXL.US buy market qty 1` with `protective_stop_px`
(`soxl-long-only` v70 declares `sessions: extended`) → broker order `limit
104.75, extended_hours: true, day`, **filled**; the PostFill stop reserved it
(`qty_available 0`). Operator Close → the stop cancelled, `limit 104.41,
extended_hours: true`, **filled**.

Account after every run: 0 open orders, 0 positions.

## Not changed
`bot-runtime`'s `entry_protection` still uses the fixed windows (a bot may not
call the broker). On a half-day afternoon it builds a bracket; core-api now
refuses that entry instead of letting it queue. `protect::plan`'s extended
order expiry still compares fixed-window phases.
