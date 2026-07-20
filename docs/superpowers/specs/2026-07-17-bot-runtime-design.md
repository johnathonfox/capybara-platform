# Phase 3 Slice L — bot-runtime — Design

**Status:** approved (brainstorming), ready for implementation plan.
**Branch:** `phase-3-bot-runtime` (stacked on `phase-3-spec-v0.2`).
**Depends on:** `crates/spec-engine` (the `StrategyEngine` it drives), `crates/contracts`
(`parse_any`/`AnySpec`, proto `Bar`), `crates/bus` (typed `Consumer<Bar>`),
`services/core-api` (the one order path — `POST /orders`, `/positions/{id}/close`),
`crates/common` (service runtime). Slice L of Phase 3 — where a spec runs LIVE on paper.

## Goal

Run a registry-approved strategy spec **live** on paper, driving the **same**
`spec-engine` the backtester uses (slice J), over the **one** order path
(`POST /orders` → gateway → OMS → risk → Alpaca). The backtest and live differ
**only** in the fill model, never in the decisions — the interpreter is never forked
(principle #8). This is the service that turns a validated spec into real (paper) orders.

## Non-negotiable constraints (inherited)

- **One interpreter (principle #8).** bot-runtime constructs and drives
  `spec_engine::StrategyEngine`; it NEVER reimplements interpretation. Same crate as J.
- **One order path (principle #2).** A bot is just another client of `POST /orders` —
  gateway → OMS → risk → Alpaca. bot-runtime opens no other route to the broker.
- **LLMs propose, deterministic systems execute (principle #1).** No LLM anywhere near
  this service; it runs a deterministic spec.
- **Broker-side protection (principle #6).** Every directional bot position is guarded by
  a broker-held bracket/OCO at Alpaca — never an in-memory "mental stop".
- **Money is never a float.** All prices/sizes are `rust_decimal::Decimal` in code,
  decimal strings on the wire.
- **Bots never call the vendor.** Only the order-path service (core-api) and feed
  handlers touch Alpaca. bot-runtime reaches the broker *only* through core-api HTTP.
- **Paper is the default.** Live is a values-file promotion, never a code branch.
- **Determinism.** Same spec + same bars → identical intent sequence in backtest and live.

## Service shape & scope

`services/bot-runtime` becomes a real service (today it is a phase-0 health-only stub).

- **One spec per process** (matches the k8s deployment-per-strategy model). Configuration
  is env-only (house convention — no config constants in code):
  - `STRATEGY_SPEC_PATH` — path to the strategy-spec JSON (loaded + validated at boot).
  - `STRATEGY_ID` — attribution id stamped on orders (`origin=BOT`, `strategy_id`).
  - `CORE_API_URL` — base URL of the one order path (e.g. `http://core-api:8080`).
  - `BOT_SERVICE_TOKEN` — the service bearer token presented to core-api (from a k8s Secret).
  - `KAFKA_BROKERS` — bar bus (default `localhost:9092`).
- **Env-gated:** if `STRATEGY_SPEC_PATH` is unset/empty, boot **health-only** (log
  "no spec configured; bot-runtime idle") — mirrors how consolidator/gateway/core-api
  degrade to health-only rather than crashing when a dependency is absent.
- **`main()`** follows the house pattern: `common::telemetry::init()` → read env config →
  load + validate spec (`contracts::spec::parse_any`) → `StrategyEngine::from_any` →
  build the core-api HTTP client (`reqwest`, the house client) → `tokio::spawn` the bar
  consumer loop → `common::run_service("bot-runtime", extra).await` (blocks; serves
  `/healthz` `/readyz` `/metrics`). A boot-time spec/config error aborts startup (fail
  fast — a misconfigured bot must not run).

## Market data → interpreter

1. **Consume** `md.bars.1m.v1` via `bus::Consumer::<contracts::proto::market::Bar>::subscribe(&brokers, "bot-runtime-<strategy_id>")`.
   The consumer loop mirrors `services/gateway/src/ingest.rs`: `loop { match consumer.recv().await { Ok(bar) => …, Err(e) => { warn + metric; continue } } }` — one bad frame logs, counts, and the loop continues.
2. **Filter** to the spec's `Universe::Static` symbol set (bars are keyed by `instrument_id`; the spec's symbols are canonical instrument ids — no mapping needed).
3. **Convert** each proto `Bar` (string OHLCV, `ts_open_ns`) → `spec_engine::Bar` (Decimal OHLCV, `ts_ns`) at the boundary.
4. **Roll up** 1m → the spec's `schedule.timeframe` with a **streaming `Roller`** (see below): accumulate 1m bars into the current epoch-aligned bucket; when a 1m bar arrives in a later bucket, **emit the completed bucket bar** and feed it to the interpreter. (M1 specs pass through.)
5. On each **closed timeframe bar** for a symbol:
   - **Refresh positions + equity FIRST** (Section: Positions & equity), so `EvalCtx.positions` reflects broker truth before the interpreter reconciles — this is the same ordering the backtester uses (`tools/backtester/src/engine.rs`): resolve fills → build ctx → `on_bar`. Feeding a stale ctx makes spec-engine spuriously drop exit tracking.
   - Build `EvalCtx { positions, equity, day_start_equity, peak_equity, news: None, funding: None }` (news/funding feeds are not live yet — they produce no signal, as in J).
   - `let intents = engine.on_bar(symbol, &bar, &ctx);`
   - **Translate** each intent to an order action (Section: Intent → order translation).

### Shared roll-up (DRY — lift out of the backtester)

`timeframe::roll_up` currently lives in the backtester **binary** crate
(`tools/backtester/src/timeframe.rs`), so bot-runtime cannot import it. Lift the timeframe
logic into a shared **`spec_engine::timeframe`** module (spec-engine already owns `Bar`
and depends on `contracts` for `Timeframe`):

- `pub fn roll_up(bars: &[Bar], tf: Timeframe) -> Vec<Bar>` — the existing batch function,
  moved verbatim (bucket = `ts_ns.div_euclid(width) * width`; open=first, high=max,
  low=min, close=last, volume=sum; bucket `ts_ns` = first contributing bar's ts).
- `pub struct Roller { tf: Timeframe, cur: Option<Bar> }` with
  `pub fn push(&mut self, bar: Bar) -> Option<Bar>` (returns the just-completed bucket bar
  when `bar` opens a new bucket; otherwise folds into `cur` and returns `None`) and
  `pub fn flush(&mut self) -> Option<Bar>` (emit the final partial bucket at shutdown).
  The streaming `Roller` and the batch `roll_up` **must agree** on identical inputs
  (unit test asserts `roll_up(bars) == bars.map(Roller::push).chain(flush)`).

The backtester switches its `use` to `spec_engine::timeframe::roll_up` (no behaviour
change — the golden reports stay byte-stable). One roll-up, two drivers.

## Positions & equity — broker-truth reads on core-api (new, additive)

spec-engine's `EvalCtx` needs live positions (for reconciliation + exits) and equity
(for `target_fraction` sizing + the daily-loss / max-drawdown kill switches). There is no
positions/equity query today. Add two **broker-truth** read endpoints to core-api (core-api
already touches the vendor for submission, so this stays within "only the order-path service
touches the broker"):

- **`GET /positions`** → `[{ instrument_id, qty, avg_price }]` — backed by a new
  `TradingClient.list_positions()` REST method (same pattern as slice E's `list_orders`).
  Maps to `spec_engine::Position { symbol, qty, avg_price }`.
- **`GET /account/equity`** → `{ equity, last_equity }` — backed by a new
  `TradingClient.get_account()` REST method. `equity` = current account equity;
  `last_equity` = equity at the prior market close.

bot-runtime holds the small stateful pieces the broker cannot give:
- `day_start_equity` = the account's `last_equity` (prior-close equity) — the kill-switch's
  intraday baseline.
- `peak_equity` = a running max of observed `equity` since the process started (seeded from
  the first read). Reset semantics: peak only ever rises (max-drawdown is peak-to-trough).

Both reads happen once per closed timeframe bar (bar cadence, low volume), before `EvalCtx`
is built. A read failure logs + increments a metric and **skips** this bar's evaluation
(no decision on stale/absent truth) rather than trading blind.

## Intent → order translation (principle #6)

The interpreter emits abstract intents; bot-runtime translates each into an order action on
the one order path. Every request carries `origin=BOT` + `strategy_id` (attribution).

- **`Enter { symbol, side: Long, target_fraction }`** → a bracketed entry:
  - `notional = target_fraction × equity` (Decimal), submitted as the order `notional`.
  - `order_class = "bracket"` with a **stop_loss** child (`stop_price = mark × (1 − stop_loss_pct/100)`) and, when the spec sets `take_profit_pct`, a **take_profit** child (`limit_price = mark × (1 + take_profit_pct/100)`), where `mark` is the latest bar close. Alpaca holds these protective legs — no in-memory stop.
  - **Live specs must define `stop_loss_pct`.** A signal_based spec without a stop is rejected at **boot** (fail fast) — a live directional position with no broker stop violates principle #6. (The backtester tolerates stopless specs; live does not.)
  - When only a stop is defined (no take_profit), submit a single protective stop child using the order class core-api supports for a stop-only protective leg (verify against core-api's bracket/OTO support during implementation; do not invent an unsupported class).
- **`Exit { symbol, reason }`** (the *dynamic* exits a static bracket cannot express —
  `TrailingStop`, `TimeStop`, `Signal`; also `StopLoss`/`TakeProfit` as a spec-engine
  backstop) → `POST /positions/{instrument_id}/close` (the broker-truth close that already
  sells `min(ledger, broker qty_available)`), **and cancel the resting bracket** for that
  symbol so the protective legs do not later fire on a flat position.
- **`Halt { reason }`** → close **all** of this strategy's positions, cancel all resting
  orders for the strategy, and **stop submitting** further orders (set a `halted` flag; the
  process stays up and observable — `/metrics` shows the halt — but places no new orders).
- **`Buy { symbol, notional }` (DCA)** — a plain accumulating notional buy (no bracket).
  **Documented exception to principle #6:** DCA *cost-averages* a long; a per-buy hard stop
  is semantically wrong (you are averaging in, not taking a directional stop). DCA protection
  is the interpreter's `take_profit` (sell-all) and the risk kill switches, which arrive as
  `Exit`/`Halt` intents and close via `/positions/close`. Principle #6 targets stopped
  directional positions; DCA accumulation is a distinct kind. (If a hard per-position stop on
  DCA is later required, it is an additive change to this arm.)

Bracket geometry, sizing, and the close/cancel calls are the **only** live-specific logic;
the *decisions* (which intents, when) come entirely from spec-engine, identical to backtest.

## Auth — service bearer token (additive to core-api)

core-api today protects `/orders` with the session-cookie + CSRF flow (humans) or leaves it
open when auth is disabled — neither fits a headless bot. Add a **service-token** path:

- A middleware accepts `Authorization: Bearer <token>` and validates it (constant-time
  compare) against the `BOT_SERVICE_TOKEN` env secret. On success the request is treated as
  an authenticated **service** caller with `origin=BOT`; on missing/invalid token → `401`.
- Applies to the bot-reachable routes: `POST /orders`, `POST /positions/{id}/close`,
  `GET /positions`, `GET /account/equity`. These are added to the CSRF-exempt service set
  (server-to-server; no browser, no cookie, no CSRF double-submit).
- **Purely additive:** the human session-cookie + CSRF flow is untouched. When
  `BOT_SERVICE_TOKEN` is unset, the service path is disabled (no token → no service auth),
  and the existing behaviour is unchanged.
- The bot never logs the token; it is read from env once and sent only in the `Authorization`
  header over the in-cluster connection.

## Determinism & testing

- **Parity test (the slice-L keystone).** A recorded 1m-bar fixture fed through **both** the
  backtester and a bot-runtime **dry-run** mode (translate intents to a recorded list instead
  of HTTP) yields an **identical intent sequence**. This proves one-interpreter parity live —
  the live path decides exactly what the backtest decides. Analogue of J's golden.
- **Unit:**
  - `timeframe::Roller` ≡ batch `roll_up` on the same bars (streaming vs batch agreement),
    including the partial final bucket via `flush`.
  - Proto `Bar` → `spec_engine::Bar` conversion (string → Decimal, `ts_open_ns` → `ts_ns`).
  - Intent → `OrderRequest` mapping: `Enter` → bracketed notional with correct stop/tp
    prices off a known mark; `Buy` → plain notional; `Exit` → close call + bracket cancel;
    `Halt` → close-all + stop. Stopless signal_based spec → **boot rejection**.
  - core-api service-token middleware: valid token → allowed; missing/invalid → 401; human
    session flow still works (regression).
  - `TradingClient.list_positions()` / `get_account()` decode a captured real Alpaca payload
    (golden fixture — captured wire frame, never hand-written, per LESSONS).
- **DB / integration:** `GET /positions` and `GET /account/equity` return broker-truth shapes
  (mock broker client) mapped to the documented JSON.
- **Live paper smoke (final gate):** a simple bracketed signal_based spec, run against the
  full local stack (core-api + paper Alpaca creds + Redpanda replay of bars), places a real
  bracketed **paper** order and closes it on an `Exit`. Verifies the end-to-end live path.
  Requires bringing up the stack + paper creds (as in Phase 2 slice smokes).

## Out of scope (YAGNI / later slices)

- Multi-spec-per-process (one spec per deployment for v1).
- `Universe::Screen` resolution (needs ADV data; a runtime concern for a later slice).
- grid / rebalance kinds (their own additive slices, after M).
- Crash-resume state serialization (peak_equity/halted are in-memory; add when a
  restart-recovery requirement lands — noted as a slice-M/registry concern).
- News / funding live feeds (EvalCtx carries `None`; those signals stay dormant, as in I/J).
- A dashboard view of bot P&L (web is a later concern; `origin=BOT`/`strategy_id` already
  make the attribution queryable).
