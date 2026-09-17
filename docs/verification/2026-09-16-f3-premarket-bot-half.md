# F-3 slice 4 — the pre-market run (R2 proven; bot half NOT exercised)

**2026-09-16, 03:50–10:15 ET, pre-market into the regular open.** Alpaca
**paper** account `PA34F0YHZ7B7`. Unattended: user-systemd timers ran the
capture (`broker.ndjson` every 60s, core-api and `bot-runtime-soxl-long-only`
logs) and the R2 script. Setup, vehicle and checklist are in `tasks/todo.md`
("F-3 slice 4, bot half — scheduled live run").

## Rig

- k3d (`k3d-capybara`), the one armed stack. core-api image
  `capybara_core-api:f11-order-1789504038@sha256:59f0ea29…` (contains
  `submit::extended_expiry`, `c06f551`); bot image `tilt-951b4015246bc2d3`.
- `soxl-long-only` **v70** active and running: v42 re-versioned with only
  `schedule.sessions: extended` (`timeframe: 15m`, `evaluate: on_bar_close`).
- Expiry sweep bound: `EXTENDED_EXIT_MAX_AGE_SECS` unset → default **300s**.
- No pod restarted during the window. The last restart was 12h earlier,
  when Docker Desktop was restarted.

## 1. R2 — PROVEN: Alpaca does NOT end an extended `day` order at 09:30

Operator order through the platform (`POST /orders` as `capyop`): `AAPL.US`
buy 1, limit 165.67 (50% of last 331.335), `extended_hours: true`, tif `day`.
core-api `202`, broker id `c9315359-…`.

| ET | broker `status` | `extended_hours` | `expires_at` |
|---|---|---|---|
| 04:05:02 (placed) | `new` | true | 2026-09-17T00:00:00Z |
| 04:12:00 | `new` | true | same |
| 09:25:00 | `new` | true | same |
| 09:29:31 | `new` | true | same |
| **09:29:59** | `new` | true | same |
| **09:30:30** | `new` | true | same |
| 09:31:00 | `new` | true | same |
| 09:35:00 | `new` | true | same |
| 09:35:06 (after cancel) | `canceled` | true | same |

A pre-market extended `day` limit rests **across the regular open** and is
due to expire at 20:00 ET (`expires_at` 00:00Z). `expired_at`
stayed null and `updated_at` never moved from placement. This is the premise
`submit::extended_expiry` was built on. Until today it was inferred from
docs, and now it has been observed live.

## 2. The expiry sweep saw the operator's order and left it

core-api logged `extended-hours orders past their lifetime` on **319 passes**,
from 04:10:13 ET, 5m11s after placement, which matches the 300s `Stale` bound.
The last pass was at 09:34:36. **Every pass was
`ExpiryStats { expired: 1, ours: 0, canceled: 0, errors: 0 }`**, including the
passes after 09:30, when the `SessionEnded` rule also applied. The order was
correctly identified as expired and correctly NOT cancelled, because an
operator placed it (`strategy_id IS NULL`). It was cancelled at 09:35:01 through
`POST /positions/AAPL.US/cancel-orders` → `{"canceled":1,"failed":0}`.

## 3. Bot half — NOT exercised, and waiting more mornings will not fix it

The SOXL bot placed nothing, and its log has one line in six hours, a
clock-drift sample. Counters since its restart: `bot_bars_accepted_total 64`,
`bot_timeframe_bars_total 8`. It was alive, but it was starved of bars.

**The live equity feed cannot deliver most of the extended session.**
`feed-handlers` has `ALPACA_DATA_FEED` unset, so it uses the IEX default
(`services/feed-handlers/src/config.rs`). SOXL 1m bars in `md_bars_1m`:

| ET date | 04:00–07:59 | 08:00–09:29 | 09:30–15:59 | ≥17:00 |
|---|---|---|---|---|
| 2026-08-10 … 08-17 (backfill) | 237–240 | — | 384–390 | present |
| 2026-08-18 … 09-15 (live feed) | **0** every day | 0–53 | 354–390 | **0** every day |
| 2026-09-16 | **0** | 21 | — | — |

- The last pre-08:00 bar is 2026-08-17 11:59Z; the last ≥17:00 bar is 2026-08-14.
  Everything after that comes from the live stream. The zeros before 08:00
  and after 17:00 are consistent with IEX's own trading hours (08:00–17:00 ET).
  Live pre-market coverage is at most 08:00–09:30, and even that is sparse:
  21 of 90 minutes today, so only a few 15m buckets could close.
- **The gate trades on bars the bot will never see.** The 1095-day promotion
  backtest reads the same table. Through 2026-08-17 that table is
  `tools/backfill` data from Alpaca's historical bars endpoint, with every
  pre-market minute present. v42's "15 pre-market entries" were earned on
  input the live bot does not receive. The earlier estimate of "under ~10%
  odds per morning" assumed backtest-shaped input, so it overstates the real
  odds.
- **Provenance is mislabelled.** The live IEX bars carry `source = 1`
  (`ALPACA_SIP`). The only equity source in the last 7 days is 1, so a reader
  cannot tell backfilled SIP minutes from live IEX minutes. That contradicts
  the "provenance survives" claim in `tools/backfill/src/main.rs`.

Unticked checklist items: bot entry routed as a marketable extended limit;
the sweep cancelling a stale bot order (`ours > 0`); re-arm after a missed
exit. **They stay open, blocked on the equity feed.** The `.env` note says
"sip after the Algo Trader Plus upgrade". Until SIP is in place, or the bot is
fed another way, an `extended` equity spec on k3d cannot trade 04:00–08:00 or
17:00–20:00.

## 4. Invariant at 09:30 — held, but trivially

From broker snapshots: no SOXL position and no SOXL order at any point in the
window. The only SOXL order visible was yesterday's canceled RTH buy. No bot
exit was resting across the open. This is true only because the bot never
traded, so it proves nothing about the bot path.

## 5. Seen in passing (other bots on the same account)

- **A false `POSITION UNPROTECTED` WARN during a bot close.** The BTC
  mean-reversion bot exited at 08:01 ET:
  - 08:01:08: the close cancelled the protective stop and re-armed the position for the sweep.
  - 08:01:10: a market sell was sent.
  - 08:01:11: the sweep tried to place a stop for the still-listed position. Alpaca returned `403 40310000 insufficient balance for BTC (available: 0)`, because the sell had reserved it, and core-api logged `WARN POSITION UNPROTECTED` (`ProtectStats { failed: 1 }`).
  - 08:02:13: the obligation was retired ("broker holds no position"), after the sell filled at 76147.32.

  The position was never actually at risk; it was being closed. But the only
  alarm-level line of the morning was a false alarm. Not fixed here.

  **Filed and fixed 2026-09-17 as #168**, where it turned out to be the visible
  end of a race rather than a logging defect: the exit's two calls straddled
  the instrument lock, so the sweep could act mid-close. See
  `docs/verification/2026-09-17-bot-exit-lock-gap.md`.
- The SOXS intraday bot traded in RTH: bought 34 at 09:41 and was flat by
  10:00, then bought 35 at 10:01. At 10:11 the protection sweep reported
  `broker_holds: 1`.
- `AUTH_DEV_BYPASS_MFA is active` WARN on both `capyop` logins. That is k3d dev
  config. The script sent a valid TOTP anyway.

## Account

This run's footprint is flat. The one AAPL order never filled and was cancelled
09:35:02. **The account as a whole is not flat.** At 10:15 ET it holds
`SOXS 35` (`qty_available 0`), with a resting sell-limit leg. Both belong to the
k3d SOXS bot and have nothing to do with this run. At 03:50 it held the BTC
bot's `BTCUSD 0.040632165`, which that bot has since closed. Equity is $32,106.54.
