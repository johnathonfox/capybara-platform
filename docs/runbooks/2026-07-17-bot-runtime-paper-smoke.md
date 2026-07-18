# bot-runtime live paper smoke (manual, not automated)

Final gate for Phase 3 slice L: prove a real bracketed order reaches Alpaca paper
and closes correctly, end to end through the one order path.

## Prerequisites
- Paper Alpaca credentials in `.env` (never committed).
- Local stack up: `just dev` (k3d + tilt) or the docker-compose equivalent for
  Redpanda + Postgres + core-api + bot-runtime, per `PLAN.md`'s phase-0 setup.
- `SUBMIT_ENABLED=true`, `BOT_SERVICE_TOKEN=<some-secret>` set on core-api;
  the SAME `BOT_SERVICE_TOKEN` set on bot-runtime.

## Steps

1. Write a minimal bracketed `signal_based` spec to `/tmp/paper-smoke-spec.json` —
   a single `SmaCross(1,2)` signal, `stop_loss_pct: 2.0`, `take_profit_pct: 4.0`,
   `FixedFraction { position_pct: 5.0 }`, `Universe::Static` with one liquid symbol
   already in `contracts/registry/instruments.yaml` (e.g. `AAPL.US`), `Timeframe::M1`
   (fastest feedback loop for a manual smoke).
2. Set on bot-runtime: `STRATEGY_SPEC_PATH=/tmp/paper-smoke-spec.json`,
   `STRATEGY_ID=paper-smoke-1`, `CORE_API_URL=http://core-api:8080`,
   `KAFKA_BROKERS=<redpanda address>`. Restart bot-runtime; confirm the boot log
   line `bot-runtime booting with a loaded spec` (not `no spec configured`).
3. Replay or wait for live 1m bars for the chosen symbol to reach `md.bars.1m.v1`
   (`just replay <capture>` once phase 1's replay tool is wired, or wait for the
   live feed handler during market hours).
4. Watch bot-runtime's logs for an `Enter` translation once the SmaCross condition
   fires. Confirm in the Alpaca paper dashboard (or `GET /v2/orders` via curl) that
   a **bracket** order landed with both a stop-loss and take-profit child leg held
   at the broker (principle #6 — never an in-memory stop).
5. Confirm `curl -H "Authorization: Bearer $BOT_SERVICE_TOKEN" http://core-api:8080/positions`
   shows the new position, and `.../account/equity` returns a live snapshot.
6. Force (or wait for) an `Exit` — either let price hit the stop/take-profit, or
   temporarily lower `stop_loss_pct` to a value that triggers quickly. Confirm the
   position closes via `POST /positions/{id}/close` (visible in core-api's logs/DB
   `order_submissions` table) and the bracket's resting child orders are canceled
   (no orphaned stop/take-profit order left open on a flat position).
7. Tear down: unset `STRATEGY_SPEC_PATH` (or stop the deployment) so the paper
   account doesn't keep trading after the smoke.

## Pass criteria
- Exactly one bracketed paper order was placed and is visible at Alpaca.
- The position closed on the `Exit` intent, and no orphaned bracket child order
  remained open afterward.
- `bot-runtime`'s `/metrics` shows no `bot_*_errors_total` increments during the run.
