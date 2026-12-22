# PLAN.md — build plan

Work one phase per session where possible. Check boxes as tasks land.
Phases 2–4 get planned in detail when phase 1 ships — the seed lists below
capture what the legacy harvest proved is core, so nothing gets lost.

## Phase 0 — foundations  (ships: one-command deploy)

- [x] Cargo workspace matching the layout in CLAUDE.md; every service is an
      empty binary that boots, logs via `tracing`, and serves `/healthz`
- [x] `crates/contracts`: prost build for `contracts/proto/`, serde structs
      for the strategy spec, loader + validator for `instruments.yaml`
      (including slashless order-stream symbol normalization), round-trip tests
- [x] CI (GitHub Actions): fmt, clippy `-D warnings`, check, test on every PR;
      multi-arch images (arm64 primary — Apple Silicon dev, Graviton prod)
- [x] `deploy/k8s`: base manifests + overlays `local|ci|devbox|prod`;
      k3d bootstrap script; `justfile` targets `dev`, `test`, `replay`
- [x] Observability baseline in `crates/common`: tracing subscriber +
      Prometheus exporter + clock-drift (NTP offset) in `/healthz` — a skewed
      clock corrupts trading decisions silently; Grafana in the local overlay

**Milestone:** `just dev` brings up the full (empty) stack on a laptop; CI green.

> Status (2026-07-07): all phase 0 deliverables landed and verified. Green:
> `cargo fmt/clippy -D warnings/test` (13 tests), `validate_contracts.py`,
> services serve `/healthz`+`/readyz`+`/metrics`. `kustomize build` succeeds for
> all four overlays (local = 22 resources incl. Grafana; ci/devbox/prod = 20,
> no Grafana; prod core-api replicas=2; Postgres password only via secretKeyRef).
> The `gateway` image builds via the Dockerfile and the running container serves
> health + metrics. **Milestone verified end-to-end:** `just dev`'s path
> (bootstrap.sh + `tilt ci`) built all six service images into the k3d registry
> and reported "SUCCESS. All workloads are healthy" — all six services +
> redpanda/postgres/redis Available with passing `/readyz`, and in-cluster
> `/healthz` reported clock state `ok` (offset −1 ms). One follow-up: Grafana
> (the sole addon with no Tilt-built image) is pruned under `tilt ci`; the
> manifest is valid (kustomize/kubectl render + run it) — fix by rendering with
> the kustomize binary in the Tiltfile or labeling the addon into Tilt's set.

## Phase 1 — data spine  (ships: gap-free live candles)

- [x] `crates/bus`: topic constants, typed producers/consumers, CI check that
      schema changes are additive-only within a version
- [x] `feed-handlers`: Alpaca equities websocket (free IEX feed),
      normalize → `md.trades.v1`. Streaming path (timed JSON handshake,
      fresh-socket-per-retry, 1s→30s reset-on-clean backoff, full resubscribe)
      + **REST gap backfill** on reconnect (disconnect-window fetch, client-side
      pacing via `common::rate::RateGate`, overlap deduped downstream by the
      Timescale writer's `ON CONFLICT`). **Live smoke done** 2026-07-09: the
      handler authenticated to Alpaca IEX and streamed real AAPL/SPY trades
      (also surfaced + fixed a rustls-0.23 CryptoProvider bug that blocked live
      TLS). REST fetch itself unit-tested; live REST smoke still pending.
- [x] Fixture capture: real wire frames as the golden set — 204 genuine Alpaca
      IEX trade frames captured live 2026-07-09 via the `CAPTURE_PATH` tee
      (`tools/replay/tests/fixtures/`, with provenance). The no-`event_id`
      `accepted` trade_update and slashless crypto fill belong to the phase-2
      order stream (capture mechanism is ready; deferred with the order path).
- [x] Raw-payload capture: tee vendor frames as NDJSON (`marketdata::capture`,
      shared format) — env-gated `CAPTURE_PATH` in feed-handlers; object-storage
      sink (MinIO/S3) is a later deploy detail.
- [x] `tools/replay`: play captures onto the local bus at 1x/Nx/max, via the
      SAME `decode_trade_batch` normalizer (replay → identical trades → identical
      candles), threading the captured `ts_recv_ns`.
- [x] `tools/synth`: random-walk trade generator + mock broker fills
      (trade generator done — deterministic SplitMix64 walk → `md.trades.v1`;
      mock broker fills defer to phase 2 with the OMS/order path)
- [x] Bar aggregator: trades → 1m bars → `md.bars.1m.v1`
      (`marketdata::bars::Aggregator` — deterministic decimal OHLCV; the
      `consolidator` service consumes `md.trades.v1` and produces bars, with a
      wall-clock flush for quiet instruments)
- [x] Timescale writer: consume topics → hypertables (compression policy on)
      (all four `md.*` topics — trades/quotes/bars/crypto_mid — land in
      `consolidator` hypertables; at-least-once via bus manual-commit +
      `ON CONFLICT DO NOTHING`; compression after 7 days; verified
      end-to-end: synth → bus → hypertables, with dedup and DB-outage
      resilience)
- [x] Crypto: Coinbase/Kraken/Binance websockets → consolidator →
      `md.crypto_mid.v1` with venue-deviation vs the Alpaca crypto quote
      (three venue ws feeds → `Quote` on `md.quotes.v1`, opt-in via
      `CRYPTO_VENUES`; a `consolidator` `crypto_mid` task computes the
      size-weighted global mid with a 2-of-3 quorum + USDT fold + Alpaca
      venue-deviation, all `rust_decimal`. Mid math heavily unit-tested; live
      venue smoke against real exchanges deferred to the user — exact venue
      frame shapes need live confirmation. NOTE: venue-deviation is wired
      end-to-end but emits 0 until an Alpaca-crypto-quote producer lands
      (tracked follow-up) — the global mid is complete.)
- [x] Golden replay test #1 wired into CI (`tools/replay/tests/golden_replay.rs`:
      replays the real captured fixture through `decode_trade_batch` +
      `Aggregator`, asserts the 1m bars byte-match a frozen, pipeline-derived
      golden — mutation-tested to confirm it can fail. Runs offline in
      `cargo test --workspace`.)

**Milestone:** replaying a recorded day yields byte-identical candles every
run; a live paper feed streams into Grafana on the dev box.

> Status (2026-07-09): all Phase 1 deliverables landed. Byte-identical-candle
> milestone **verified**: the golden replay test freezes bars derived from a
> real captured Alpaca fixture and is mutation-tested to fail on drift. Live
> feed **verified** end-to-end: the feed handler authenticated to Alpaca IEX
> and streamed real AAPL/SPY trades (fixed a rustls CryptoProvider bug found
> in the process). Data spine proven: synth/replay → bus → 1m bars +
> TimescaleDB hypertables (dedup + DB-outage resilience). Green:
> `fmt`/`clippy -D warnings`/`test --workspace`/`check_proto_additive`/
> `validate_contracts`. Follow-ups (not milestone-blocking): live paper REST
> smoke; live crypto-venue smoke (exact Coinbase/Kraken/Binance frame shapes);
> Timescale writer DB-down-at-boot hardening; Grafana dashboards on the devbox.
> Work lives on the local stacked branches (`phase-1-*`), unpushed, PR-ready.

## Phase 2 seeds — core per the legacy harvest (plan when phase 1 ships)

> **Phase 2 COMPLETE** (manual trading; was "in progress" until 2026-10-01).
> Decomposed into 8 slices, one
> branch/PR each (design: `docs/superpowers/specs/2026-07-09-broker-ingestion-design.md`):
> **A** broker ingestion · **B** OMS state machine · **C** pre-trade risk ·
> **D** submission arm · **E** reconciliation · **F** auth · **G** gateway
> fan-out · **H** web UI. Build order A→B→C→D→E→F→G→H.
> - [x] **A — broker ingestion**: `trade_updates` → `broker.order_updates.v1`
>   (new `broker.proto`); faithful decoder + feed-handlers socket + replay
>   dispatch; real-frame golden test + live paper smoke. Branch
>   `phase-2-broker-ingestion`.
> - [x] **B — OMS state machine**: consume `broker.order_updates.v1`, project
>   authoritative order state into Postgres (`oms_orders` + idempotency ledger),
>   emit `orders.OrderEvent` on `oms.order_events.v1`. Pure state machine +
>   A→B offline golden + live smoke (real order → FILLED event on the bus).
>   Branch `phase-2-oms` (stacked on A).
> - [x] **C — pre-trade risk engine**: pure `risk::validate::evaluate` in
>   core-api — 5 validators (shape, bracket legs, marketability, freshness,
>   size caps) grounded in LESSONS §2; `Decision{Accept|Reject(violations)}`.
>   13 unit + 4 proptest (totality). Pure library; DLQ/wiring deferred to D.
>   Branch `phase-2-risk` (stacked on B).
> - [x] **D — submission arm**: order-intake HTTP (`POST /orders`,
>   `POST /positions/{id}/close`) → risk (C) → paced Alpaca submit; crypto GTC;
>   protective close `min(ledger, qty_available)`; rejection DLQ (Postgres table
>   + `oms.rejections.v1`); write-ahead intent ledger (`order_submissions`),
>   env-gated `SUBMIT_ENABLED`. Pure mapping/sizing/context unit-tested; 3 DB
>   integration tests (real Postgres); full offline gate + opus review green.
>   Live paper smoke PASSED (202 submit / 422+DLQ / 502 vendor-err / close sells
>   `min(ledger, avail)` GTC → flat); smoke caught + fixed two bugs (crypto close
>   used slashed position symbol; REST quote-age default too tight).
>   Branch `phase-2-submission` (stacked on C), PR #15.
> - [x] **E — reconciliation**: periodic Alpaca-REST-truth sweep in core-api →
>   `RECONCILE`-tagged `BrokerOrderUpdate` synthetics on `broker.order_updates.v1`
>   (B projects + dedups; content-addressed `recon:` keys on the broker's
>   `updated_at`) + stale-`pending` resolution (`order_submissions` →
>   `submitted`/`failed`). Shares ONE `Arc<TradingClient>` (global RateGate) with
>   D; env-gated `RECONCILE_ENABLED`; NO proto change (`Source::RECONCILE`
>   reserved by A). Pure convert/pending unit-tested (11 convert tests); real-
>   capture golden (50 orders, mutation-tested); DB integration test; full offline
>   gate + opus review green (READY TO MERGE, no Critical/Important; 2 review
>   findings fixed: poll-time key fallback → skip; presence map covers all fetched
>   orders). Live paper smoke PASSED: reconcile-only path recovered a "lost" fill
>   (RECONCILE `source=2` on wire → `oms_orders` FILLED), re-sweeps idempotent
>   (`updates_emitted: 0`), pending present→`submitted` / bogus-aged→`failed`;
>   flattened to 0 positions. Branch `phase-2-reconcile` (stacked on D), PR #16.
> - [x] **F — auth backend**: session login with mandatory MFA/TOTP, CSRF
>   double-submit (webhook paths exempt), inbound rate limiting — the JSON API +
>   middleware in front of the D order routes (H's React UI consumes it).
>   Server-side opaque sessions in Postgres (sha256-only storage), argon2id
>   passwords, `totp-rs` (RFC 6238), in-process fixed-window rate limiter (keyed
>   by username; pruned + hard-capped, fail-closed). `require_auth` guards the
>   order routes: 401 no/expired session, 403 unsafe-method CSRF mismatch
>   (constant-time synchronizer-token), exempt prefixes bypass entirely for
>   cookieless webhooks (LESSONS §7). First-run `/auth/setup` atomic via
>   advisory-lock tx. Migration `0003_auth.sql` (users+sessions); NO
>   proto/contract change; env-gated `AUTH_ENABLED` (default true, secure).
>   27 unit tests (incl. RFC 6238 KAT vectors) + gated DB & HTTP integration
>   (real Postgres, serialized) + full offline gate + opus review (READY TO
>   MERGE, no Critical). 3 review/security fixes: rate-limiter memory DoS
>   (attacker-keyed unbounded map), setup TOCTOU race, webhook-exemption
>   session-gate ordering. Live smoke PASSED: real binary/HTTP —
>   setup→confirm→login(real TOTP)→me→logout, 401 unauth / 403 no-CSRF / 409
>   re-setup, correct cookie flags on the wire, no secret leakage, session
>   invalidated on logout. Branch `phase-2-auth` (stacked on E).
> - [x] **G — websocket gateway**: the authenticated client edge —
>   snapshot-then-stream from a Redis last-value cache, quotes conflated to
>   ~10 Hz/symbol, typed `quote.update` / `order.update` / `position.update`.
>   Read-only fan-out: three `bus::Consumer` loops (Quote / CryptoMid /
>   OrderEvent) write the Redis LVC and broadcast typed deltas over an in-process
>   `tokio::broadcast`; `GET /ws` authenticates by forwarding the session cookie
>   to core-api `/auth/me` (F), sends a snapshot on subscribe, then streams
>   conflated deltas (per-client, per-symbol). Positions derived (net signed
>   `filled_qty`). NO proto/contract change; money stays decimal strings on the
>   wire. 13 unit tests + gated Redis LVC & ws end-to-end integration (real
>   redis:7, serialized) + full offline gate + opus review (READY TO MERGE, no
>   Critical/Important — auth gate, read-only, no-float, concurrency all clean).
>   2 fixes: workspace-dep build gap (Task-4 rust_decimal_macros), gated-IT
>   serialization (shared-Redis race). Live smoke PASSED: real gateway binary
>   authenticating against the real core-api over a real socket (cookie → 101 /
>   none|bogus → 401), real ws client subscribe → snapshot from real Redis
>   (decimal-string price) → ping/pong; no secret leakage. Branch
>   `phase-2-gateway` (stacked on F).
> - [x] **H — React web UI**: the manual-trading SPA — the Phase 2 finale.
>   Vite+React+TS+MUI in `web/` (out of the Cargo workspace), consuming F's auth
>   (setup/MFA-enroll/login) and the write side (`POST /orders`,
>   `/positions/{id}/close`) plus G's `/ws` (snapshot-then-stream). One websocket
>   folded through a pure reducer into live QuotesTable/PositionsTable/OrdersBlotter
>   + an OrderTicket (qty XOR notional, bracket legs). Money stays decimal STRINGS
>   wire→state→DOM (no float coercion anywhere); CSRF via in-memory token +
>   `x-csrf-token` with one-shot 403 refetch/retry; read-only ws (subscribe/ping
>   only). Same-origin via a Vite dev proxy — NO CORS layer, NO backend/proto/
>   contract change (pure frontend addition). 29 Vitest+RTL tests (reducer, csrf
>   retry, order-request mapping, auth guard, ws lifecycle) + full offline gate
>   (test/typecheck/`vite build`) + opus whole-branch review (READY TO MERGE, no
>   Critical/Important; all 6 cardinal constraints grep-verified). One plan-bug fix
>   (tsconfig coherence) + one sound label fix. Branch `phase-2-web` (stacked on G).
>   **Live browser smoke PASSED (2026-07-16 — first browser render of the platform):**
>   full local stack (Postgres+Redis+Redpanda + core-api AUTH+SUBMIT + gateway +
>   feed-handlers broker stream, paper `.env`) behind `npm run dev`; fresh `/setup`
>   MFA enrollment → login → dashboard → `BTC-USD.X` paper order → risk gate →
>   Alpaca paper fill → OMS → gateway → ws snapshot/blotter (net 0.030, decimal
>   string) → **Close → flat**. The risk engine correctly rejected en route
>   (`exceeds_notional` $33k>$25k on an AAPL test; crypto `stale_quote` 32.7s>30s
>   default → smoke used a 300s `SUBMIT_MAX_QUOTE_AGE_NS`; the ~30s crypto REST
>   quote lag noted in slice D is real). Quote cells blank in this minimal bring-up
>   (order stream only, no `md.quotes` feed) — cosmetic. NO code bugs found.**

- Order reconciliation job: broker truth vs local state, idempotent, with
  reconcile-synthetic events tagged apart from stream events
- [x] Emergency controls: cancel-all + flatten-all, admin-gated — **DONE**
  (branch `phase-2-emergency`, stacked on `phase-2-web`; spec+plan
  `docs/superpowers/{specs,plans}/2026-07-16-emergency-controls.*`). `/admin/{orders/cancel-all,
  positions/flatten-all,panic}` behind `require_auth`→`require_admin` (role=="admin",
  fail-closed 403). Flatten stays ON the one order path: enumerates `net_positions`,
  emergency market-sell per long via D's `submit_order` with a new server-side-only
  `is_emergency` flag (`#[serde(skip_deserializing)]`) that skips marketability/
  freshness/size-caps but keeps shape — so an exit is never blocked. Cancel-all is a
  direct broker `DELETE /v2/orders` (no order created). Best-effort 200 summary
  {canceled,flattened,errors} + `admin_actions` jsonb audit (migration `0004_admin.sql`).
  NO proto/contract change. 8 tasks + 4 review-caught fixes (wire-settable bypass
  flags → server-side-only; require_admin 500→403 fail-closed; parse_cancel_all
  per-element resilience; shorts reported honestly not silent). 291 workspace tests +
  full gate + opus review (READY TO MERGE, all 6 cardinal constraints verified).
  **Live paper smoke PASSED:** panic→flatten(emergency sell)+audit, cancel-all cancels
  a real resting order, auth negatives 401/403/403, re-run no-op; no code bugs.
  **Follow-up:** the close path (D + flatten) is LONG-ONLY — shorts are reported for
  manual cover, not auto-bought-to-cover (platform-wide gap; add short-cover later).
- Client-side broker rate pacing: cancellation-safe min-interval gate on all
  outbound trading calls
- Asset-class order rules: crypto uses GTC; protective closes read broker
  `qty_available` and sell `min(ledger, available)`
- Validators: market-calendar-aware, order-type-aware, with a rejection DLQ
- Auth: MFA/TOTP, CSRF double-submit (webhook paths exempt), rate limiting
- Watchlist; warm positions cache; typed ws events
  (`quote.update` / `order.update` / `position.update`)

## Phase 3–4 seeds

> **Phase 3 COMPLETE** (deterministic strategy engine; was "in progress"
> until 2026-10-01). Decomposed into 5
> slices: **I** spec-engine core · **J** backtester · **K** spec v0.2 (grid/dca/
> rebalance) · **L** bot-runtime · **M** registry + promotion gates.
> - [x] **I — spec-engine core**: THE deterministic interpreter for the v0.1
>   signal_based spec (branch `phase-3-spec-engine`, spec+plan
>   `docs/superpowers/{specs,plans}/2026-07-17-spec-engine-core.*`). Pure crate
>   `spec-engine` shared by bot-runtime + backtester (one interpreter, never
>   forked). Stateful `Interpreter::new()` (cross-field validation) + `on_bar()`
>   (fed timeframe bars incrementally) → abstract `Intent`s (Enter/Exit/Halt),
>   never orders. All 5 signals (SmaCross/RSI/zscore/news/funding), incremental
>   decimal indicators (Wilder RSI, population stddev, realized vol), FixedFraction
>   + VolTarget sizing, exit priority (stop>trailing>take_profit>time>signal),
>   risk kill-switches + position/exposure gates, bidirectional position
>   reconciliation. **Determinism is the keystone** (no clock/RNG/IO, all Decimal)
>   — proptest asserts identical intents across two runs + totality (never panics);
>   golden intent-sequence fixture. 55 tests + full offline gate + opus whole-branch
>   review (all cardinal constraints verified; 6 fixes incl. a Critical
>   reconciliation gap — a restart with an open position could double-enter +
>   miss stops). NO proto/contract change. Branch stacked on `phase-2-emergency`.
> - [x] **J — backtester**: `tools/backtester` CLI drives the SAME `spec-engine::Interpreter`
>   over historical bars (branch `phase-3-backtester`, spec+plan
>   `docs/superpowers/{specs,plans}/2026-07-17-backtester.*`). `BarSource` trait
>   (NDJSON file v1; Timescale a fast-follow) → 1m→timeframe roll-up → per-bar loop
>   (resolve prev-bar queued intents → fills → apply → mark-to-market → build EvalCtx
>   post-fill → `on_bar` → queue). Fill model: **no look-ahead** (T intents fill on
>   T+1 open ± slippage; stop/trailing/take-profit gap-vs-intrabar-vs-level), fractional
>   Decimal qty (crypto-safe), fees. Portfolio (cash+long positions, pnl, day_start/peak),
>   metrics (return/CAGR/Sharpe[pop-stddev]/max-drawdown/win-rate), JSON `Report`. Golden
>   test drives a full entry→exit round-trip through `engine::run` (byte-stable, self-
>   verifying) + determinism (run-twice-identical) — and one-interpreter parity confirmed
>   (same intents as spec-engine's own golden). All Decimal, no clock/RNG. 32 crate tests +
>   378-test workspace gate + opus review (all 5 cardinal constraints verified). NO
>   proto/contract change. Stacked on `phase-3-spec-engine`.
> - [x] **K — spec v0.2 (`kind` discriminator + DCA)**: additive contract evolution
>   (branch `phase-3-spec-v0.2`, spec+plan `docs/superpowers/{specs,plans}/2026-07-17-spec-v0.2-dca.*`).
>   v0.1 stays FROZEN; mints a NEW `strategy_spec_v0.2.schema.json` (`spec_version` 0.2)
>   with a top-level `kind` discriminator (`signal_based` → the v0.1 body; `dca` → a DCA
>   body). Rust: `StrategySpecV2`/`Kind`/`DcaSpec`/`Cadence`/`AnySpec` + `parse_any`
>   (dispatch on `spec_version`, two-gate: schema-then-typed; DCA money is string-only
>   Decimal). New additive `Intent::Buy{symbol, notional}`; a pure deterministic
>   `DcaInterpreter` (cadence every_n_bars/daily/weekly from `bar.ts_ns`, `max_buys`/
>   `max_invested` caps, `take_profit_pct` sell-all, risk-kill→Halt); a `StrategyEngine`
>   dispatch enum {SignalBased(Interpreter), Dca(DcaInterpreter)}. Backtester learns
>   `Intent::Buy` (next-bar-open fractional fill + weighted-avg accumulate-merge) + a DCA
>   golden. **v0.1 goldens byte-unchanged** (signal_based path identical). 411-test
>   workspace gate + opus review (all 5 cardinal constraints; additive-only verified by an
>   empty v0.1 diff). Grid + rebalance are their own additive follow-up slices. NO proto
>   change. Stacked on `phase-3-backtester`.
> - [x] L — bot-runtime: run specs live via spec-engine → the one order path.
>   9 tasks (branch `phase-3-bot-runtime`, commits c5259ee..acdb911): shared roll-up
>   lift (`spec_engine::timeframe::Roller`); core-api broker-truth reads (`GET /positions`,
>   `GET /account/equity`) + **symbol-scoped** `POST /positions/{id}/cancel-orders`
>   (never account-wide — bot role is 403'd from `/admin/*`); additive service-bearer-token
>   auth inside `require_auth` (human session/CSRF flow unchanged); bot-runtime crate
>   (env config + health-only gate, spec load + stopless-boot reject, proto→Bar convert,
>   `CoreApiClient`/`HttpCoreApiClient` + `PeakTracker`, `Intent`→`OrderAction` translation
>   with bracket/oto protection, driver + `bus::Consumer` loop). Keystone parity test proves
>   the live driver reproduces spec-engine's own golden intent sequence (one interpreter,
>   end-to-end). Captured-real Alpaca fixtures; live paper-smoke runbook. Full offline gate
>   green (workspace tests + fmt + clippy -D warnings + contracts). NO proto change. Opus
>   whole-branch review: ready to merge. Stacked on `phase-3-spec-v0.2`.
> - [x] **M — registry + promotion gates**: the deterministic gauntlet Phase 4
>   plugs into (branch `phase-3-registry-promotion`, spec+plan
>   `docs/superpowers/{specs,plans}/2026-07-18-strategy-registry-promotion.*`).
>   A new pure `crates/promotion` (`geometry` recompute from spec geometry only
>   — signal_based R:R/max-loss/gross-exposure-vs-spec's-own-cap/kill-switch
>   bounds, stop-only → `None`, DCA's dollar-capped exposure; `claims` sidecar
>   `StatedMetrics`; `check` — `stated ≠ recomputed` is ALWAYS enforced even
>   when a value recomputes, structurally killing the legacy `48cef61` bug
>   where a stated lie only got caught if the model omitted the number; plus
>   backtest-metric threshold gates folded into the same `GateReport`). A small
>   `tools/backtester` lib-surface lift (`run_backtest`, goldens byte-stable)
>   feeds a new offline `tools/promote` CLI that assembles a `PromotionReport`
>   and (`--submit`) POSTs it to a new `services/core-api/src/strategy_registry/`
>   subdomain (migration `0005_strategy_registry.sql`; versioned `strategies` +
>   append-only `strategy_promotions`; `POST /strategies`, `POST
>   /strategies/{id}/versions/{v}/promotion`, `GET /strategies?status=`, `GET
>   /strategies/{id}`, all auth-protected behind slice-L's `require_auth`).
>   Postgres-gated integration test proves register→promote→version-bump.
>   Additive-only: spec schema untouched, claims stay sidecar, NO proto change.
>   Full workspace gate green (fmt + clippy `-D warnings` + `cargo test
>   --workspace`). Stacked on `phase-3-spec-v0.2`. **Phase 3 complete — Phase 4
>   (LLM strategy factory) is next.**

- Spec v0.2: strategy `kind` discriminator (signal_based | grid | dca |
  rebalance) — the legacy grid/DCA engines don't fit the signal/entry/exit
  shape; additive change when it lands
- Promotion gates recompute every metric from spec geometry; stated ≠
  recomputed is itself a flag
- Router hygiene: token floors for reasoning models (tiny max_tokens returns
  empty strings), adaptive retries under throttling, CoT-leak validator;
  lenient parsing for intermediate agent outputs only
- Injection guardrails on extracted news/social text before any model call

## Legacy decommission checklist (run before cutover)

- [ ] Verify the live archive dir now — the default is /tmp/capybara_archives;
      if unconfigured, blobs are already being lost on every reboot
- [ ] `pg_dump -Fc` full baseline + schema-only dump, then CSV/JSONL per
      docs/legacy/DATA_EXPORT.md (JSONL for agent_runs, opportunities,
      monthly_statements, lifecycle events — preserve `audit_hash` and
      `event_metadata` byte-for-byte or chain verification breaks)
- [ ] Encrypt the export at rest: it contains plaintext Alpaca creds, TOTP
      seeds, and Plaid tokens, and production runs live money
- [ ] Archive to a read-only S3 bucket with a Glacier lifecycle; do not import
      legacy rows into the new system's tables
- [x] Rotate Alpaca, Plaid, and every credential that ever touched the legacy
      repo (operator, reported 2026-10-22)
- [ ] Freeze the legacy repo read-only

## Go-live: the `livebox` host, manual trading first (operator question 2026-10-22)

"Is this stable enough to stand up a live instance?" Answer: not yet for bots
or agent-sourced trades; a manual-only instance on a small account after the
items below. Live is still the values-file promotion of principle 7, and no
real-money run happens without the operator's explicit go-ahead.

- [ ] Alerts outside the app: a push or email when a position is
      unprotected, risk checks are degraded, or the data feed or broker
      stream drops. Nothing pages anyone today.
- [ ] Database backups: **deferred by the operator 2026-10-22** ("this isn't
      a system of record"; to be fixed, not yet). The broker holds orders,
      positions and cash, and reconcile rebuilds from it. A lost disk would
      cost the platform's own history: the order and decision log, realized
      P&L per version, past ideas, the strategy registry, and the
      idempotency keys of any order in flight. Nothing archives WAL or
      snapshots Postgres today, though OVERVIEW describes both;
      `deploy/terraform` is a README.
- [x] Credentials that touched the legacy repo rotated (operator,
      2026-10-22).
- [ ] Arm `livebox` as its overlay header lists: its own broker account
      with credentials supplied out of band; `ALPACA_TRADING_REST_URL` on
      the live host; the `gap-stats` CronJob with this host's data keys,
      run once before orders are armed (CI enforces it); and a decision on
      two stacks trading one account.
- [ ] Stage 1, manual only: `SUBMIT_ENABLED`, `BROKER_STREAM_ENABLED` and
      `RECONCILE_ENABLED` on; no bot runners; `AGENT_SUBMIT_ENABLED` off; a
      small funded account with risk limits below paper's.
- [ ] Before bots trade live: F-3 items 2 and 3 proven live; the operator
      decides again on F-26's resting half (accepted for paper on
      2026-10-15); a stretch on paper with no new order-path defect.

## Post-Phase-4 delivered (as of 2026-09-08)

Shipped beyond the phase plan and merged to main:
- Strategy Factory UI (`/factory`) — browse strategies + spec/promotion verdicts.
- Streaming Alpaca crypto-trades feed (SIP equities + crypto WS) → `md.trades.v1`.
- Live data spine on TimescaleDB (real crypto → `md_bars_1m`); consolidator +
  factory bar-fetch on a dedicated `marketdata` DB (`MARKETDATA_DB`).
- `SOXL.US` registry instrument.
- **Full short trading** — `side: long|short` specs, `Side::Short` interpreter +
  direction-aware exits, backtester short P&L, pre-trade shortability gate
  (broker per-asset `shortable` flag), side-aware brackets, auto buy-to-cover
  close/flatten, bot short entries. Fulfils the short-cover gap noted above.
  Verified live up to the broker; a *filled* short needs an open market — the
  paper account itself is short-enabled and margin-enabled (confirmed
  2026-08-02, `docs/verification/2026-08-02-shorting-is-enabled.md`).
- Timescale-backed backtester `BarSource` (fulfils the "Timescale a fast-follow"
  note above).
- **Dioxus `web-ui` rebuild** (replaced `web/`, deleted in SP5; roadmap in
  `docs/superpowers/specs/2026-07-24-dioxus-ui-leaderboard-design.md`). SP1
  (foundation + confidence leaderboard) and SP2 (dashboard + live market data)
  shipped and merged. SP3 — order-path UI
  (`docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md`) — Branches
  1–3 (security prerequisites, typed WS + read-only panels, the order ticket)
  shipped and merged, Branch 3 verified live against Alpaca paper (real
  browser-minted `client_order_id`, duplicate replay, CSRF, crypto GTC
  coercion, all confirmed at the broker). **Branch 4 (per-row Close /
  Cancel-open-orders) shipped and merged — per-row arm-then-confirm, the close
  idempotency key minted at arm time (fixes finding B4-C1), a stale-ledger
  confirm refusal, and `failed > 0` on a 200 cancel rendered as an error —
  unit-tested (307 `web-ui` tests). Live-verified against Alpaca paper
  2026-07-30: 7 of 8 rungs passed; rung 8 found the stale-ledger refusal
  UNREACHABLE in the running app (the ledger figure it compared against came
  from a one-shot fetch that never refetched), which is fixed by re-seeding
  the fetches and by an authoritative `GET /positions/ledger` re-read inside
  the confirm handler before the close is sent. Making that figure move in
  turn made both staleness-refusal paths destroy the arm-time idempotency
  key of a close that may still have been resting at the broker (B4-C1
  reopened); a refusal now refuses **without** disarming a key that may be
  live, and `ActionOutcome::Refused` keeps `action::settle` from mistaking a
  client-side refusal for a broker answer. A third door onto the same finding
  was then closed: `action::arm` sourced its carry-over from a phase test that
  matched only `Settled`, so re-arming an *already-armed* row carrying a live
  key minted fresh — which is precisely what the panel's own "arm it again to
  act on the new figure" copy instructs after a fill moves the ledger.
  **Two live Alpaca paper runs on 2026-07-30, both passing** —
  `docs/verification/2026-07-30-sp3-b4-live-paper.md`. The first, at
  `adef5a5`, covered five items: the staleness refusal reaches the running app
  with zero HTTP requests even on a force-enabled button; the refetch measured
  6 requests per 3 fills in 21 ms with no storm; Route A key preservation
  proven with a real filled broker order and a byte-identical replay answered
  `200 duplicate`; `ledger_unverified` fails closed; one broker order per key.
  The second, at `35ada8e`, exercised the **third door specifically** — which
  the first run predated and could not have covered: an ambiguous close, then
  re-arming the already-armed row over the live key, then a real fill moving
  the ledger, then following the stale note's own instruction. The wire body
  was byte-identical to the original key, core-api answered `200 duplicate`,
  and the broker held exactly one order for it. Different-instrument,
  Cancel-orders and post-`Done` arms each minted fresh, as required. Across
  both runs, four minted keys placed **zero** broker orders.

  **Corrected 2026-10-01 — this passage was wrong twice.** It read: "Still not
  proven, and not provable here: the SHORT double-cover B4-C1 is actually
  about, which this paper account cannot exercise (no short opens; crypto
  cannot be shorted at Alpaca at all)". Both halves are false.

  - **B4-C1 WAS proven** — reproduced live 2026-08-05, where a double-close
    flipped a real short position long, then fixed at the source (`beca24d`,
    closing `T-BL2`). Record:
    `docs/verification/2026-08-05-b4c1-double-close-short.md`.
  - **The account IS short-enabled** (`shorting_enabled: true`, margin
    multiplier 4). Shortability is *per asset*: `AAPL`/`SPY` are
    `shortable: true`; `SOXL` and every crypto pair are not. CLAUDE.md's
    Testing section says in as many words: "An earlier version of this rule
    asserted the account was not short-enabled and told every report to repeat
    it — five did, and none re-tested it. **Do not reinstate that.**" This
    passage was a sixth; it survived the retraction because the correction
    landed in CLAUDE.md and was never propagated here.

  Still genuinely unproven from that run: the rsx handler wiring, which no test
  in this repo renders. Eight residual defects found by review and live verification are
  filed in `docs/BACKLOG.md` (B4-BL1..B4-BL8) rather than fixed here —
  B4-BL1 and B4-BL2 are further doors onto B4-C1 and are the ones to read
  first. **Branch 5 (admin panic screen) shipped — the last slice of SP3.**
  A role-gated `/admin/panic` behind a typed-phrase confirmation
  (`PANIC CLOSE EVERYTHING`, exact match, no trim, no case fold), built on two
  pure WASM-safe modules (response classification, and the phrase + in-flight
  state machine) plus one `#[server]` proxy — 344 `web-ui` tests. Review caught
  three things worth remembering: the screen originally rendered the green
  "Clean sweep: nothing is unprotected" **whenever `unprotected` was empty,
  errors or no errors** — which is exactly the shape core-api returns from
  `enumeration_failure` and `task_lost` to mean *"we do not know"*, so the one
  screen those functions rely on to say so said the opposite. That is now a
  three-way banner (Clean / Unclear / Unprotected) with the green block
  reachable only through the `Clean` arm, so no code path can claim clean while
  `errors` is non-empty. The fire button also stayed armed after a settled
  sweep (one click re-ran the whole thing) and now clears the typed phrase on
  settle; and a late response is matched on a minted attempt id rather than on
  phase shape. **Live-verified against Alpaca paper 2026-07-31, 7 of 7 rungs
  passing** — `docs/verification/2026-07-31-sp3-b5-live-paper.md`: cold-load
  hydration with no console error; the gate refusing a non-admin at the nav, at
  the route with the URL typed directly, and at core-api independently (403);
  nine phrase near-misses; a clean sweep with the position flat at the broker;
  the button re-disarming, proven past a force-enabled click (zero requests);
  the 409 rendering informational and placing nothing; and **both** alarming
  banners — a real `unprotected: ["BTC-USD.X"]`, and the `Unclear` state
  against a genuine 500 carrying `unprotected: []` with a non-empty `errors`
  (staged with a fault-injecting pass-through that failed only the mop-up's
  order listing, so nothing was mutated at the broker). Account left flat.
  **Not proven:** the five non-`Swept` outcome variants were never rendered in
  a browser, the sweep was only exercised with one crypto instrument in the
  book, and the reload-mid-sweep gap is real and unfixed. Five residuals filed
  in `docs/BACKLOG.md` (B5-BL1..B5-BL5); B5-BL1 (a reload mid-sweep destroys
  the only visible copy of the unprotected report) is the one to read first.
  **SP4 (strategy factory UI) shipped — `/factory` and `/factory/:id`.** Two
  read-only screens plus three `#[server]` GET proxies (`strategies`,
  `strategy`, `strategy_promotions`); **zero mutation anywhere**, which is what
  keeps R-BL1 (a non-admin human can forge an approval through `POST
  /strategies/.../promotion`) latent rather than reachable from a browser. The
  scope was **strict React parity by decision** — merging the factory list into
  the leaderboard, and adding approve/retire controls, were both considered and
  declined (*2026-10-09: revisited by DECISIONS 22, strategy briefs; the
  browser gains a request to author, still no registry write*). Violations
  are decoded from the **externally-tagged** shape
  (`{"StatedNeqRecomputed": {...}}`, never a flat `{kind, ...}`), so a variant
  name this code has never seen still renders instead of vanishing; metrics stay
  `String` end to end with trailing zeros intact. Review across the four
  implementation tasks caught: a failure banner rendering *above* a table
  claiming "No strategies at this status." (the B4-BL6 shape, this project's
  second time) — fixed with a total `FetchOutcome` selector so exactly one of
  loading/failed/ready ever renders; rows keyed `id` rather than `id:version`,
  which is genuinely non-unique since `list_by_status` can return several
  versions of one id at one status; and an **undisclosed** parity break where
  `serde_json::to_string_pretty` alphabetizes the raw spec dump
  (`serde_json::Map` is `BTreeMap`-backed) — disclosed and pinned by test rather
  than fixed, because `preserve_order` unifies workspace-wide onto core-api and
  the order path. **Live-verified 2026-07-31, 7 of 7 rungs passing** —
  `docs/verification/2026-07-31-sp4-factory.md`: cold-load hydration of both
  screens with `web-ui_bg.wasm` confirmed loaded and **zero console messages**;
  all four tabs filtering with the refetch confirmed at the wire (one request
  per click — reactivity that had no regression test behind it); the failed
  fetch rendering the banner **alone**, with `querySelectorAll('table').length`
  → 0; `<b>bold</b>` in an LLM-authored spec `name` staying literal, verified in
  the DOM through SSR *and* hydration; a `StatedNeqRecomputed` violation showing
  `stated=2.10 recomputed=1.04` with trailing zeros intact beside an unknown
  variant and a keyless `{}` that both still render; and the alphabetization
  matching its own doc. Registry rows were seeded by direct SQL — no LLM
  pipeline run, no broker contact, no order placed. **Not proven:** anything
  about what the pipeline actually writes (every row was hand-inserted),
  pagination (both list endpoints are unbounded `SELECT`s), and screen-reader
  behaviour. R-BL2 (approved ≠ deployed) and R-BL3 (the Retired tab is
  unreachable and always empty) were deferred at the time as consequences of
  SP4's strict-React-parity scope. **SP5 deleted `web/`, so that scope no
  longer exists and neither entry is a consequence of anything** — both were
  re-justified in `docs/BACKLOG.md` on their own merits: R-BL2's copy fix now
  has no defense left and is the cheapest open item in that file; R-BL3 is
  held open by an unmade product decision (does retirement exist as a concept?)
  rather than by scope. Three residuals filed in `docs/BACKLOG.md` — F-BL1 (the tabs
  have no ARIA tab semantics), F-BL2 (only the newest version is ever visible,
  and no promotion entry says which version it belongs to — inherited from the
  React screen, re-justified in SP5 and split from the purely-additive half
  now tracked as F-BL5), F-BL3 (an unknown id still claims "No promotion
  attempts yet."). SP5 (cutover, delete `web/`) — done: the operator-bootstrap
  runbook (`docs/runbooks/operator-bootstrap.md`) replaced the React
  `/setup` wizard and `web/` was deleted (47 tracked files; last state at
  commit `be6220a`). SP5 also re-filed every backlog entry whose stated
  justification was React parity (R-BL2, R-BL3, F-BL2, F-BL5, F-BL6 bullet 1),
  recorded the open question T-BL3 raises now that the no-`Content-Type` close
  body may have lost its last caller, and filed the four Dioxus test gaps
  T-BL4–T-BL7 — one of which (`ws/socket.rs`'s connection lifecycle) lost its
  only coverage anywhere when `web/src/ws/GatewayClient.test.ts` was deleted.
  Live-verified — `docs/verification/2026-07-31-sp5-cutover.md`.

- **MCP server** (`services/mcp-server`) — 9 read tools plus 4 gated action
  tools over core-api's own surface, deployed and verified on k3d
  (`b6aeb5a`, `eafc90b`, `4f6f777`). Fulfils the "MCP server" line below.
- **Pre-market gap scanner** (`services/scanner`) — ranks the US equity
  universe by pre-market gap, 04:00–09:30 ET (`85ef89d`). It never appeared on
  the roadmap below, and it is **not** the "dark-pool scanner" there, which
  still needs a specialist vendor feed.
- **Account P&L provenance** — `GET /account/pnl` and the account panel's
  breakdown: realized P&L per instrument, cash fees by kind, and lifetime
  funding, all folded from the ledger with no broker call (`F-14`, PR #59).

## Trade ideas + on-demand equities (decided 2026-10-01)

v1's opportunities flow, rebuilt per DECISIONS 20–21: agents with real market
data propose a trade idea; the operator loads it into the order ticket, sizes
it and submits. Runs alongside the strategy factory. Prerequisite merged or
in review: reduce-only closes skip the entry gates (PR #174).

Defaults chosen (change before the PR that uses them):
- Committee depth "lean": technical, news and fundamentals analysts; macro
  once a day; one bull/bear round; research manager; trader; risk manager
  with the three risk views folded in. About 10 calls per idea.
- Candidates: deterministic top 5 from movers plus v1's mechanical screener
  (funnel only; its own docs show no predictive power). No LLM picker yet.
- Budgets: $2 per run, $20 per day, enforced at claim time in core-api.
- "Analyze symbol" skips the re-analysis cooldown but still excludes held
  names unless overridden.
- Ideas are good for one session (v1 placed DAY brackets).

**Track A: any US equity is tradable (DECISIONS 20)**
- [x] A1 `contracts`: synthetic `SYM.US` identity (`Registry::instrument`,
      `resolve_broker`, symbol grammar, static/synthetic consistency check,
      mirrored in `validate_contracts.py`). Pure; no runtime change.
- [x] A2 core-api + marketdata: resolve synthetic equities on read and exit
      paths (trade_updates normalize, reconcile convert, `map_positions` stops
      dropping unmapped equities, close/flatten/panic/protection). Live paper.
- [x] A3 core-api: opening gate — `AssetCache` (replaces shortability cache),
      `Listing`, `not_tradable`, service principals refused, env flag
      `SUBMIT_DYNAMIC_EQUITIES` (off in base). Live paper, mandatory.
- [x] A4 web-ui: free-text symbol in the ticket (`resolve_choice`). Live paper.

**Track B: trade ideas (DECISIONS 21)**
- [x] B1 `contracts/schemas/trade_idea_v0.1.schema.json`, `contracts::idea`,
      pure `crates/trade-idea` gate (geometry, recomputed R:R >= 1.5, stated
      vs recomputed, 5% entry band, tick size, direction consistency).
- [x] B2 core-api: `trade_ideas`, contexts, `idea_runs`, `idea_scans`,
      `macro_snapshots`; state machine; human vs service routes; expiry sweep;
      server-side gate re-run; daily budget at claim.
- [x] B3 `crates/context-sources` traits + vendor boundary test; idea-scout
      adapters for Alpaca and the operator's own crates.io clients:
      `massive-rs` 0.3, `finnhub-client-rs` 0.2, `fred-client-rs` 0.2
      (versions in `[workspace.dependencies]`; no new vendor clients).
      Fixtures captured 2026-10-01 (#183). massive-rs 0.3 / finnhub-client-rs
      0.2 decode money as `Decimal` from the raw token (massive-rs#7,
      finnhub-client-rs#1); both published 2026-10-02, B3 merged in #184.
- [x] B4 `services/idea-scout`: universe (movers + snapshots), Decimal port of
      the mechanical screener, filters (price, spread, volume, held names,
      earnings blackout, news availability), post-close pass, context loop.
      Live scan record: `docs/verification/2026-10-02-b4-idea-scout-live-scan.md`.
- [x] B5 `llm`: export `compute_cost`, `BudgetExceeded`; `BudgetedProvider`
      per-run cap; refuse to boot live with zero prices.
- [x] B6 agent-runner: idea pipeline + prompts + worker (off by default).
      One live-LLM run needs keys and an explicit OK for the spend.
      Live run record: `docs/verification/2026-10-02-b6-idea-committee-live-run.md`.
- [x] B7 web-ui: Ideas list and detail, "Analyze symbol", budget line.
- [x] B8 Order link: `order_submissions.idea_id`, `OrderRequest.idea_id`
      (metadata only, never affects risk), idea -> `submitted`. Live paper.
- [x] B9 web-ui: "Load into ticket" (`/trading/idea/:id`), dollars -> shares,
      stale-price warning, link kept across reload. Needs A4. Live paper.
- [ ] B10 Deploy overlays (both workers off by default), runbook,
      `docs/verification/` record from one armed devbox session.
      Overlays + runbook landed: `idea-scout` Deployment and image build,
      `IDEA_SCOUT_ENABLED`/`IDEA_WORKER_ENABLED=false` in base, vendor keys
      passed through by `bootstrap.sh`, `docs/runbooks/trade-ideas.md`.
      2026-10-03: both run automatically on devbox (daily cap $5, committee
      on scoped `IDEA_LLM_*` so the factory stays on mock); every other
      overlay is enforced off by `check_overlay_policy.py`. Open: the record
      from the first automatic devbox day.

## UI review + redesign (started 2026-10-06)

A design review of `services/web-ui` against the legacy dashboard, then an
audit of what the backend knows that the UI never shows (87 verified gaps,
22 UI-only). Design canvas: claude.ai artifact "Capybara UI Review" (boards
1–8). This slice ships the design system, the app shell, and the 17
"quick wins" whose API already exists, plus the per-strategy cancel and
narrower sweeps.

- [x] Design tokens in `input.css` (`@theme` semantic roles; dark mode by
      re-pointing the palette variables, no per-screen `dark:` classes);
      IBM Plex; `components/ui.rs` (button intents, chips, `format_et`).
- [x] App shell (`components/shell.rs`): mode strip on every page, grouped
      side nav with active state and a polled drift badge, account bar
      (equity + today, account-wide) on every protected screen, theme toggle.
      Replaces the per-screen `NavHeader`.
- [x] Order path: Buy/Sell segmented side, submit coloured by side and
      naming the mode, protection selector (none / bracket / stop-only oto /
      post-fill `protective_stop_px`), inline field errors; blotter with
      time, origin, side/status chips, tabs, row cap, refetch on terminal
      status, cancel from working rows; kill switch gains cancel-all and
      flatten-all cards.
- [x] Strategies: halted state from risk-state, the bot's working orders
      with per-order cancel (`/orders/working/cancel`), readable spec lines,
      extended-hours chip, mode-aware activation copy, promotion fingerprint
      and gate thresholds.
- [x] Data: quote sizes + age, last-1m-bar age, chart instrument/timeframe
      pickers (rolled up from 1m), scanner in-window warning, WS session
      re-check (`Status::SignedOut`), committee transcript/models/tokens.
- [x] Adversarial review, 2026-10-08: a bug/contract pass (6 areas) and a
      security pass (5 attack surfaces), each finding checked by three
      independent refuters; 39 confirmed, 6 refuted. Fixed in this PR:
      post-fill stop refused on crypto sells (core-api would buy back what was sold), single
      stops checked against the entry and given a recomputed max loss,
      bracket/stop-only refused on dollar or fractional sizes, post-fill
      orders resume after a reload with the same key, narrow sweeps take a
      typed phrase and never claim "Clean sweep", blotter arm tied to the
      orders on screen, mode refetched every 60s, anti-framing headers,
      fonts self-hosted, login/setup forms POST and stay disabled until
      hydrated, WS "Open" only after the server's first frame (so the
      signed-out recheck can run), dark-mode text on live/buy/sell fills,
      crypto specs no longer "Regular hours only", numeric violation counts,
      calendar-aware bar-age chip, chart/risk banners tagged with what they
      were fetched for. A second-round review of those fixes confirmed 10
      more (sweep banners claiming outcomes the report does not prove, a
      refetch error revoking admin mid-sweep, selector/validation
      disagreements, extended-hours bar stalls muted); fixed in `21e239c`.
      A last finding narrowed the post-fill refusal to crypto: on a stock
      core-api's stop is buy-to-close, the only broker-held stop an
      extended-hours or auction short can carry. Server-side hardening
      (BACKLOG `F-18`) is fixed in code (`ce4226e` + its review fixes) and
      waits on the direct-POST checks below.
- [ ] **Live paper verification** (mandatory: this touches the order path and
      account-mutating UI): ticket each protection mode, blotter cancel,
      strategy working-order cancel, cancel-all, flatten-all. Also owed by
      the read slices below, whose code is shipped but which are not done
      until this runs: the account bar against Alpaca's own account page
      (gap #24, a new broker read); the blotter Source column on a bot order
      and a manual one (gap #13); the Order path card RUNNING, then a tiny
      crypto order going awaiting_ack → confirmed (gap #45, which touches
      the reconcile loop); cancel-all on an empty book, then its Sweep
      history row from a second browser (gap #82); a crypto buy with a
      post-fill stop reading "Stop <px>" in the Stop column, then the column
      after cancelling that stop (gap #1); "Ask the broker" on a settled
      pending row answering "placed" for a real order id and "no order" for
      a never-sent one, and a bearer GET of that lookup getting 403 (gap
      #11); the gap strip's counts against the devbox's statistics, and 1
      SOXL held in regular hours reading within budget in the Overnight gap
      column, its title naming the last stored 1m close and its age, and
      EXPLAIN ANALYZE of that bar read on the devbox Timescale (gap #20);
      the Vendor feeds card on the devbox (equities ARMED ·
      IEX, broker order updates ARMED, crypto quotes NOT ARMED
      (CRYPTO_VENUES), Alpaca crypto NOT ARMED (ALPACA_CRYPTO_ENABLED)), and
      a crypto buy and sell whose fills both arrive through the broker
      stream (gap #56). Leave the account flat. Needs
      `ALPACA_KEY_ID`/`ALPACA_SECRET_KEY` (paper) in the session environment,
      or the devbox.
- [x] **F-18 live paper checks**, by direct `POST /orders` (curl or MCP, not
      the ticket, which refuses these first): a crypto sell with
      `protective_stop_px` → 400; a buy limit with the stop above the limit →
      400; an AAPL bracket with qty 1.5 → 422 `fractional_order_class`; a
      BTC bracket → 422 `crypto_order_class`; an equity sell that trims a
      long with a post-fill stop → filled, and no protective order placed
      (core-api log: "post-fill protection skipped"). Leave the account flat.
      Done 2026-10-12 through the `paper-run` job:
      `docs/verification/2026-10-12-f18-core-api-refusals.md`.
- [x] `GET /account/summary` (gap #24): one paced broker `get_account`,
      decimals at their wire scale, absent PDT/day-trade fields as `null`
      (never `false`). The account bar adds buying power (margin),
      non-marginable buying power (what crypto is checked against), and
      cash, all signed (a margin debit is negative cash); chips for PDT /
      day-trade count / transfers; a red account-wide banner for the broker's
      refusal flags; and an amber one for a non-ACTIVE account or crypto
      status ("may be refused": a status alone does not prove refusal).
      Checked locally against a stub serving the captured account frame
      (clean and `trading_blocked`). Code only: the paper run is open, in
      Live paper verification above.
- [x] `risk_degraded` on `GET /capabilities` (gap #47): `risk_health`
      re-probes every minute (Redis `PING`; the count of usable
      `instrument_gap_stats` rows, fresh within 30 days from 100+ gaps) and
      reports `quote_cache`, `gap_stats` (unreachable) or `gap_stats_stale`
      (reachable, nothing usable: the likeliest state, since nothing
      schedules `tools/gap-stats`). Gauge `risk_dependency_degraded{dep}`
      makes it alertable without the UI. The shell banner says what stops
      being refused: bot equity entries over the gap budget (operator orders
      are always allowed with a warning); a lost quote cache is as severe as
      lost statistics when armed (a bot's market entry is priced for the
      check only from it), amber when disarmed. Checked locally (no Redis, no
      marketdata DB: both lines). The quote cache's boot connection is never
      rebuilt (restart to recover); a marketdata pool built at boot
      reconnects on its own, and one boot never built reads
      `gap_stats_unconnected` (restart). `risk_checked` names what was
      probed, so `/system` claims "answering" only for those. Not done:
      per-instrument coverage (gap #20).
- [x] `GET /orders/rejections[?strategy_id=&limit=]` (gap #10): the
      durable `order_rejections` audit read back newest first, attributed
      from the request echo's own `strategy_id`/`strategy_version`, with an
      exact `total` from its own count. Pool-only and mounted beside the
      leaderboard, so it answers on a disarmed host; the strategy filter
      walks `order_rejections_strategy_idx` (migration 0022). The blotter's
      old "Rejected" tab is now "Broker rejected", beside a new "Rejected by
      risk" tab (account-wide, every caller; "Strategy · id vN" or "No
      strategy", never "Bot"/"Manual"); strategy detail shows that
      strategy's count and newest five, entries only (a bot's exits go
      through the close route, which carries no strategy).
- [x] Order attribution (gap #13): `GET /orders` rows carry
      `strategy_id`/`strategy_version`/`idea_id` from their submission row
      (a `-prot-N` leg inherits its entry's, as the OMS resolves it; EXTERNAL
      carries none), looked up only for the limited page. The blotter gains a
      Source column ("{id} · vN" linked to the strategy, "Manual · from
      idea" linked to the idea) and re-seeds once for an order placed while
      the page is open. New `GET /ideas/{id}/orders` (pool-only, always
      mounted) lists every attempt from `order_submissions`, so a refused or
      failed attempt shows; the idea page renders it with post-fill legs
      nested. Not linked: a bracket's broker-minted legs and exits. Position
      owner stays deferred (fifo.rs exposes realized P&L only). Code only:
      the blotter hosts Cancel, so its paper run is open, in Live paper
      verification above.
- [x] Fleet view (gap #31): `GET /strategy-fleet` (outside the
      `/strategies/{id}` namespace, so it shadows no legal spec id; `drift`
      already does, see BACKLOG) lists every activated strategy from the
      pointer with its liveness (running / starting / never deployed /
      stopped reporting / wrong version, from the drift alarm's own
      classifier) and the active version's halt, plus every bot still
      reporting a version with no pointer (stopping, or running without
      activation). `/factory` shows "Running now", an Active column, and
      feeds the drift banner from the same snapshot; green only for
      confirmed-running and not halted, and no copy says "live".
- [x] Order-path liveness (gap #45): `/capabilities.reconcile_enabled`
      and `GET /system/order-path` (mounted regardless of arming): the
      reconcile loop's last pass from an in-process beat (running / fetch
      failing / recovery failing / protection failing / stalled / off; a
      sweep that could not read its candidates is protection failing, never
      running; "this core-api instance"), and whether the newest submitted order reached
      `oms_order_events` via the stream or reconcile (confirmed / reconcile
      only / not recording / unconfirmed), indexed by migration 0023. The
      dashboard shows an Order path card; the shell an amber banner when armed
      with reconcile off. Checked locally with reconcile on and off. Code
      only: it touches the reconcile loop (records a beat after each pass),
      so its paper run is open, in Live paper verification above. Knobs: `RECONCILE_STALE_SECS` (3×interval+120),
      `BROKER_UPDATE_ACK_GRACE_SECS` (120).
- [x] Sweep history (gap #82): `GET /admin/actions` (admin only,
      pool-only, mounted outside the submission arm) reads the
      `admin_actions` audit back newest first with a total. `/admin/panic`
      gains Sweep history: every sweep from any tab, device or the MCP tools
      (actor verbatim), a past-tense status, details framed "not current
      state", never `role=alert`; a record that does not parse is "NOT a
      clean sweep", and a panic start with no completion is reported as
      possibly interrupted. Re-read after each sweep on the page. Code
      only: the page can mutate account state, so its paper run is open, in
      Live paper verification above.
- [ ] Record the refusals answered before an order is recorded, so
      "Rejected by risk" is complete for bots: `overnight_gap_exceeds_daily_kill`
      and `market_closed_for_entry` 422 a bot entry in `place` before
      `submit_order` mints a key, and write no `order_rejections` row (the
      UI names them as absent today). An order-path write change: its own
      slice and paper run.
- [x] Platform health (gap #46): `GET /system/health` (human only)
      fans out to each service's own `/readyz` through new headless
      `<app>-probe` Services (`publishNotReadyAddresses`, so a not-ready
      pod's own answer is read; the normal Services keep their gating), from
      `SYSTEM_HEALTH_TARGETS` on core-api's own Deployment env (strict at
      boot). A down service is a row, never a 5xx; nothing of the target is
      echoed. `/system` shows a card per service, one clock line, the order
      path, risk dependencies and bots; a nav dot on System, never green
      unless core-api said ok. Not covered: worker-loop liveness (a ready
      feed handler may produce nothing), bot-runtime, and infra probes
      (Redis, Redpanda, the marketdata DB).
- [x] Stop status per position (gap #1): `GET /positions/protection`
      answers, per broker position, whether live broker-held stops cover it
      (the protective sweep's own predicate, `plan::live_stops`, read per
      symbol with `status=all` as the sweep reads it, so a bracket's `held`
      leg counts) and whether a platform order on that side asked for one
      (un-retired `order_submissions` rows with a stop level; an
      opposite-side row never counts). Positions are read again after the
      orders and judged against the second read; symbol reads are capped
      (requested positions first) and the answer is cached briefly,
      single-flight, with at most one pass per
      `POSITION_PROTECTION_MIN_INTERVAL_MS` (5000) whatever mutated: inside
      it a caller gets the last pass marked `stale`, which the UI never
      shows green and re-asks after the interval. An alarm needs a request:
      a manual position with no stop reads "No stop"; quantity settled
      inside the arming grace (`PROTECTION_ALARM_GRACE_SECS`, 90) or an
      entry still filling is not an alarm, but an older uncovered quantity
      is. A bracket entry that has not fully filled holds its stop leg
      dormant, so that leg is not counted (one definition with the sweep
      since `F-20`: `plan::coverage`); a recorded stop older than the 500 orders read is
      "unknown", not an alarm. The Positions panel gains a Stop column, a red account-wide
      alarm and the symbols left unchecked; the Trading nav item a count.
      Checked locally against a stub: an unprotected bot obligation (alarm,
      badge) and the captured stop leg re-pointed at BTC (covered). Code
      only: the paper run is open, in Live paper verification above.
- [x] Unconfirmed submissions (gap #11): `GET /orders/submissions`
      (pool-only, mounted outside the arm: the rows outlive
      `SUBMIT_ENABLED`) lists `pending` rows, always first, and `failed` rows
      from the last day, newest first, with the OMS ledger's status when the
      broker feed recorded the id, and `?ids=` for any status. A pending row
      younger than `SUBMISSION_SETTLE_SECS` (default 5 × (3 × HTTP timeout +
      3) = 240s; strict at boot) is "still being sent", not unconfirmed.
      `GET /orders/submissions/{id}/broker` (human only, on the arm) asks
      the broker once and never writes the row; "no order" is conclusive
      only once settled. Migration 0024 indexes it. The trading screen shows
      an account-wide "Unconfirmed order submissions" alert with "Ask the
      broker", and this browser's unresolved keys gain core-api's record of
      each. Checked locally against a stub (lookup answers "no order").
      Code only: it is a new broker read, so its paper run is open, in Live
      paper verification above.
- [x] Overnight-gap visibility, read-only (gap #20 part 1):
      `GET /risk/overnight-gap/stats` classifies every registry US equity
      by the gate's own rules (`GapStatsCache::classify`, pinned to
      `get_or_fetch` by a proptest), keeping a stale or thin row's
      percentiles; `GET /risk/overnight-gap/positions` judges each ledger
      position with `overnight_gap::evaluate`, priced at a two-sided quote
      or else the newest stored 1m close (read with a bound computed in
      Rust, its source and age shown), with one paced account read only
      when some row can use it (account-wide; unknown reasons: no row, too
      few gaps, stale, no price, a stale price, account or statistics
      unavailable). A bar prices a verdict only while it has missed at most
      30 minutes of regular trading (`common::session::
      us_regular_secs_between`; holidays read as stale, never current). The
      positions panel gains an Overnight gap column (never a verdict for
      another quantity, flat included, nor against an unreadable ledger;
      re-read when the ledger's quantities move and every 5 minutes, never
      per order event; ages stamped with the answer's time) and a total
      that is context, not a verdict, withheld while the ledger disagrees;
      a strip above it says how many equities have usable statistics, and
      what the gate does not limit. It said the gate could not price a bot's
      equity market entry (BACKLOG `F-22`: the quote cache holds no equity
      quotes, so `F-11` limited only limit orders) until `F-22` was fixed in
      code (2026-10-10); it now names a dollar-sized bot buy (`F-29`) and an
      entry the gate cannot price. Neither route touches the gate's cache or
      the enforcement query. Nothing schedules `tools/gap-stats`: BACKLOG
      `F-21`. Code only: the panel hosts Close and Cancel, so its paper run
      is open, in Live paper verification above.
- [x] Vendor feed arming report (gap #56): feed-handlers records each
      boot decision on a status board (armed, or the reason and the setting
      that disarmed it: `flag_off`, `credentials_absent`, `config_invalid`,
      `unknown_venue`, `no_instruments`, `bus_client_invalid`) and each
      spawned feed's guard marks it stopped (returned / failed / panicked);
      `GET /feeds` serves it (`contracts::feeds`, never a URL, host or
      credential). core-api passes it through on `GET /feeds` (bounded
      client; any failure is a 503, never "nothing armed";
      `FEED_HANDLERS_URL`). The dashboard gains a Vendor feeds card, quote
      rows that say NOT ARMED / NO USD TOUCH / STOPPED instead of an empty
      row (a stopped feed is red and keeps its age; venues are counted
      distinct; a stopped venue that costs the mid quorum is a red VENUE
      STOPPED chip, and a cached mid is greyed when fewer than 2 venues are
      armed and alive or the report is unreadable; a venue that is alive but
      silent still shows its cached mid until the connection-state
      follow-up), and a chart chip naming the setting when there are no live
      1m bars, or red when the armed trade feed stopped. Armed means
      configured and alive, not connected: Alpaca's 406 (BACKLOG `F-15`)
      still reads ARMED until the connection-state follow-up. Checked
      locally against a real feed-handlers. Code only: it touches the boot
      of the broker stream, so its paper run is open, in Live paper
      verification above.
- [x] Stored market-data feed state (gap #59): `GET /marketdata/feeds`
      counts what each (stream, source, instrument) stored in the last 15
      minutes (trades excluding correction replacements, quotes, the crypto
      mid) and the newest live-built 1m bar in 4 days, from its own lazy
      two-connection marketdata pool with a 10s cache; every hypertable
      bound is bound from Rust (no `now()`), and an IT proves the plan
      excludes out-of-window chunks. A failed read is a 503. The dashboard's
      Market-data feeds panel sets it against the `/feeds` arming report:
      an armed feed with nothing stored warns, a feed off on purpose is a
      neutral line naming its setting, and an unknown report lists only
      what was stored. IEX rows (and the chart chip on an IEX tape) read
      closed outside IEX's 08:00-17:00 ET. Quote headers and empty cells
      say why equities show no bid, ask or mid. Not order-path: no paper
      run needed; run the EXPLAIN on the devbox's Timescale before merge.
- [ ] Follow-up needing a core-api route (gap audit "needs read route"):
      per-order cancel (an order-path write: its own slice and paper run).

### Claude Haiku 5.5 on the cheap tier (2026-10-08)

- [x] The cheap Anthropic model is `claude-haiku-5-5` (code default and
      devbox), at $0.10/$0.50 per MTok for prompts of 100K tokens or fewer.
      The provider survives its API changes: a `temperature` 400 in any
      wording is learned and the field omitted; only `text` blocks are the
      answer (it thinks by default); `stop_reason` is read, and the router,
      after metering the billed call, names a refusal (`Refused`, not retried
      by the committee) and a budget spent before any text
      (`TokensExhausted`), and counts cut-short text
      (`llm_truncated_total`). Devbox cheap floor 2048 for thinking room;
      effort stays at the model default (`medium`) until there are evals to
      tune it against.
- [ ] **Live check**: the devbox committee's next premarket run (08:30 ET)
      on Haiku 5.5. Cheap turns name `claude-haiku-5-5`; the cheap turns'
      cost is about a tenth of B6's (~$0.001 against ~$0.009) while the run
      total stays close to B6's, since the frontier calls dominate; no turn
      failed on a 400, a refusal or exhausted tokens, and any turn flagged
      "stopped at its token limit" is noted. Record it in
      `docs/verification/`.
      **Partly verified 2026-10-09**
      (`docs/verification/2026-10-09-haiku-5-5-committee.md`). The 08:31 ET
      run claimed and reported 5 ideas on `claude-haiku-5-5` and
      `claude-opus-5-5` at $0.066-$0.072 each (B6: $0.074), and no turn failed.
      Still open: the per-turn cheap cost and any token-limit flags, which
      are on each idea's Runs view rather than in the logs.

### Claude Opus 5.6 on the frontier tier (2026-12-22)

- [x] The frontier Anthropic model is `claude-opus-5-6` (code default and
      devbox), at Opus 5.5's prices ($4/$20 per MTok), so no `*_LLM_PRICE_*`
      or cap moves. The provider already handles what it refuses
      (`temperature`) and its leading `thinking` blocks. Effort is unset, so
      it runs at the model default, `medium`. Starts `sweep` version 10
      (logged in the pre-registration). The cheap tier stays on Haiku 5.5.
- [ ] **Live check** after the deploy: the factory's boot cycle, a frontier
      sweep and an idea run answer on `claude-opus-5-6` with no 400, refusal
      or exhausted tokens, at about their Opus 5.5 cost. The API refuses the
      model to an organization without 30-day retention. To go back:
      `ANTHROPIC_MODEL_FRONTIER=claude-opus-5-5`, and a new sweep version.

### Overnight-gap statistics in-cluster, `F-21` (2026-10-09)

- [x] A `gap-stats` CronJob (`deploy/k8s/base/jobs.yaml`) runs `backfill
      --equities --resume --days 1095` and then `gap-stats`, weeknights at
      20:40 ET. Both tools ship in the consolidator image. Base keeps it
      suspended and only the devbox overlay enables it; the deploy starts its
      first run.
- [x] **Live on the paper host, 2026-10-09:** 3,114,773 SIP minutes loaded
      and 5 of 5 equities written with 751 gaps each. core-api cleared
      `gap_stats_stale` at 01:40Z
      (`docs/verification/2026-10-09-f21-gap-stats-in-cluster.md`).
- [ ] The operator confirms that the "Risk checks degraded" banner is gone
      and that the gap strip counts 5 of 5.
- [x] The first scheduled run (2026-10-09 20:40 ET) succeeds; it should
      resume about a day. **Done:** the four weeknight runs through
      2026-10-14 all succeeded (the 10-09 run left the job history as the
      fourth success, and no failed run is kept). The newest,
      `gap-stats-29867080`, resumed from a day before its newest
      backfill-written minute, ran 11 s and wrote all 5 equities (752
      sessions, 751 gaps each)
      (`docs/verification/2026-10-14-f25-live-sip-bars.md`).

### Realized P&L per version, gap #34 (S14, 2026-10-09)

- [x] `GET /strategies/{id}/pnl`, from the leaderboard's own FIFO
      attribution split by version (`fifo::realized_pnl_versions_of`).
      Newest version first; the unrecorded bucket is last, as `null`, and
      never v1. Its total is the leaderboard's figure, pinned by a proptest
      and `strategy_pnl_db_it.rs`. It also returns the handovers that
      re-based the strategy and the account-wide count of partly filled
      orders no realized figure counts (BACKLOG `F-23`).
- [x] The strategy page's "Realized P&L by version" card, labelled
      ATTRIBUTED (the R-BL5 display gate, 2026-08-04). The newest version
      shows even when it closed nothing, and quiet older versions are
      counted. Browser-checked locally: ready, and a real failed read.
      Not order-path: no paper order needed.
- [ ] Devbox read check: for a strategy that has traded, `/pnl`'s
      `realized_pnl_total` equals `/leaderboard`'s `realized_pnl`.

### Market session chip, gap #23 (S16, 2026-10-09)

- [x] `GET /market/session` (always mounted) answers from the order path's
      own cached `/v3/clock` read (`TradingClient::session_clock`, shared
      with routing, so the chip shows the phase routing uses, half days and
      holidays included). Without a broker answer it uses the fixed windows,
      as routing does, and says so: `source: schedule`, a `fallback_reason`,
      `is_market_day: null`. An unmodelled broker phase is now cached until
      its `phase_until` instead of re-read on every order. `common::session`
      gains `us_session_phase_until`, `us_next_regular_open` and
      `us_next_regular_close`.
- [x] The shell's chip: MARKET OPEN (with CLOSES HH:MM on an early close),
      PRE-MARKET, AFTER-HOURS, CLOSED / CLOSED · HOLIDAY; `(SCHEDULE)` and a
      warning tone when the windows answered; SESSION UNKNOWN on a failed
      read; SESSION … while loading or once the reported phase has ended.
      Browser-checked locally: the schedule answer, and a stub `/v3/clock`
      for after-hours and a holiday.
- [ ] Golden `/v3/clock` frames from the paper account (the 2026-09-16
      instants plus two DST weekends), captured by the operator on the
      host, with tests pinning the half day (post until 17:00) and
      Christmas (`is_market_day: false`).
- [ ] Devbox read check: `/market/session` says `source: broker` with the
      right phase for the hour, and no "broker session clock unavailable"
      lines. Read-only; no order placed.
      Partly checked 2026-10-09 15:50Z (`devbox-diagnostics` run
      37954635023). core-api at `b39cc39` had been Ready for 81 min with 0
      restarts. All 97 log lines were INFO, with no session-clock warning.
      core-api does not log requests, so the logs cannot show whether the chip
      was read. The broker phase needs the operator's eye on the chip.
      2026-10-09, during the regular session: the operator reports the chip
      "shows market open properly", which is the broker's phase. Recorded in
      `docs/verification/2026-10-09-s15-position-valuation-aapl.md`.

### Position market value, unrealized P&L and exposure, gap #25 (S15, 2026-10-09)

- [x] `GET /positions` rows gain the broker's own `side`, `market_value`,
      `cost_basis`, `unrealized_pl`, `unrealized_plpc` and `current_price`:
      decimal strings at the broker's scale, `null` when omitted, never
      recomputed. They come from `TradingClient::list_positions_valued`.
      `list_positions`, which panic, reconcile and protection read, is
      unchanged (the extracted `broker_position` is pinned by the captured
      frame). Additive: bot-runtime, idea-scout and MCP read the first three
      fields only.
- [x] The positions panel adds "Mkt value" and "Unrealized" (with % of
      cost), a 10-column `COLS` for every full-width row (the Close confirm
      included), and an account-wide totals line: long, short, net and
      unrealized, broker-reported, with an "as of" time. Totals are withheld,
      never partial, when the broker could not be read, left a position
      unvalued, or sent a market value whose sign disagrees with its
      quantity. Broker positions are re-read every 60 s. Browser-checked
      locally against the captured positions frame; the confirm row spans
      the table.
- [x] Review round (2 confirmed, 4 refuted). Totals are also withheld when the
      broker holds a position core-api could not list: core-api names those
      in an `x-positions-unmapped` header, leaving the array body unchanged.
      The totals line no longer claims a ledger disagreement when the ledger
      read failed or has not answered.
- [x] **Live paper (operator, devbox UI), run on AAPL instead,
      2026-10-09** (`docs/verification/2026-10-09-s15-position-valuation-aapl.md`):
      a long and a short, each closed, and the account left flat (`[]`).
      The panel showed the broker's value, unrealized and totals for both
      sides. Not seen on the host: a screenshot of the Close confirm row (the
      full-width outcome row did span the table). The original BTC wording
      follows.
      Buy about $15 of BTC/USD.
      Market value ≈ qty × price and unrealized ≈ value − cost. Arm Close:
      the confirm row spans the table. Close: the row and totals clear.
      bot-runtime and idea-scout show no `/positions` parse errors, and the
      account is left as found.
      Consumers, 2026-10-09: no live reader exercised the new shape after the
      deploy. The `bot-runtime` Deployment is a 0-replica image anchor, no
      `bot-runtime-<strategy>` runner exists on the host, and idea-scout
      reads positions only in its 08:30 ET scan. Compatibility is pinned
      instead by decode tests in both crates that use the exact S15 body.
      mcp-server passes the JSON through unchanged.
- [x] **S15b (market hours):** 1 AAPL long and 1 AAPL short on paper, each
      `/v2/positions` frame captured on the host, then closed. The frames
      become fixtures, and golden tests pin the short's signs (qty,
      `market_value`, `cost_basis`, `side: short`). Until then, totals are
      withheld for a short whose market value is not negative.
      Long: done, as fixture and golden test in `669d7f9`. Short: the run on
      2026-10-09 showed Mkt value −$334.64 at qty −1, so a short's market value
      is negative and the totals summed it. That evidence is the operator's
      screenshot; no frame was captured before the cover. Short: captured
      2026-10-12 by the `paper-run` job as
      `tests/fixtures/alpaca_positions_aapl_short.json`, pinned by
      `positions_account_golden::decodes_a_captured_aapl_short_with_negative_signs`.

### Ticket quote strip (S18, operator request 2026-10-09)

The operator: "i don't like how it doesn't surface the bid/ask spread and
current prices on the buy/sell screen." Decisions: the risk check's own
quote; an indicative cost on a market order's review; the last 1m close.

- [x] core-api `submit::quote_view::risk_quote`: the one place the risk
      touch is chosen (paced REST latest quote, then the LVC, the fresher
      wins). `build_market_context` calls it, so its reads and their order
      are unchanged. `GET /market/quote/{instrument_id}` is humans only and
      serves that touch plus the newest 1m close. It is cached and shared per
      instrument for `QUOTE_VIEW_CACHE_MS` (5 s, floor 1 s). An unknown
      instrument is a 404 and costs no broker call.
- [x] The ticket's strip shows bid, ask, spread ($ and bps), mid, the
      quote's age and source, and the last 1m close. It flags a quote older
      than the 30 s gate and a crossed book, and a zero or one-sided quote
      reads "No quote". The review step shows an indicative market-order
      cost ("not sent, and the fill may differ") and the plain limit or stop
      notional that was computed but never shown.
- [x] Review round: 4 confirmed, 5 refuted (`1fe25fa`).
- [x] Devbox (`ff950e9`, 2026-10-09, about 15:15 ET): the operator's
      screenshot shows the strip on AAPL.US. It read Bid 338.24, Ask 338.27,
      Spread 0.03 (0.9 bps), Mid 338.255, "Quote 3s old · broker latest
      quote · Last 1m close 338.28 (41s old)", under a PAPER badge. That
      spread is 0.03 / 338.255 = 0.89 bps. Not seen on the host: a market
      review's indicative line (it was checked locally). Pacing comes from
      `market_quote_it` (two reads, one broker call), not from host logs:
      core-api logs neither requests nor successful quote reads at INFO.

### Quote tape (S18b, operator request 2026-10-09)

The operator asked "does it show realtime updates for the sip feed?" and
chose "pin SIP + label it" over live streaming. They then set the variable
to sip in the host's environment. The deploy reads no such variable, so the
pin lives in the devbox overlay.

- [x] core-api `ALPACA_QUOTE_FEED` (`sip`, `iex`, unset = account default;
      anything else fails boot) pins every equity latest quote: risk, the
      protective sweep, the extended-hours close and the strip together.
      `/market/quote` adds `quote_feed`, `bid_exchange`, `ask_exchange` and
      `last_source`. The strip names the tape and the last close's source,
      and never guesses (`f94a22a`). Review: 0 confirmed across two lenses.
- [x] Devbox overlay `ALPACA_QUOTE_FEED=sip`. A deploy step
      (`deploy/runners/probe-quote-feed.sh`) asks Alpaca with the host's
      keys before applying and stops on a refused pin. The paper host's
      account had no recorded SIP entitlement.
- [x] Review round on the pin and the deploy checks (2026-10-09, 9 + 14
      findings confirmed across two runs), fixed: the probe never puts the
      keys on curl's argv and never attaches (it runs, waits and reads logs);
      it reads Alpaca's calendar, so a holiday or half day is not a "delayed
      tape"; it refuses a value its reader would not accept and a
      `trading-secrets` key that would override the overlay; risk health no
      longer lists the observed-only `quote_feed` as checked or "answering";
      docs say what deleting the line really does (account default, SIP when
      entitled; `iex` means IEX).
- [x] The trade stream stays IEX (operator: "quotes only for now", after
      the review found live SIP bars would fold prints Alpaca's bars exclude
      and displace them in gap-stats: BACKLOG `F-25`; growth: `F-24`). Ready
      for the switch: the probe covers `ALPACA_DATA_FEED`, and
      `deploy/runners/check-trade-stream.sh` (the deploy's last step, a no-op
      on IEX) reads the new feed-handlers pod's SIP log lines (now tagged
      with their stream's `url`) and, during the session, its trade counter.
- [x] `F-25`, then `ALPACA_DATA_FEED=sip` on devbox (2026-10-14; see the
      `F-25` block below).
- [x] The probe's three answers (default, sip, iex) stored as golden
      fixtures with a decode test (`tests/market_data_golden.rs`, provenance
      `tests/fixtures/MARKET_DATA_PROVENANCE.md`; from the `b17a131` deploy,
      2026-10-10). Default and sip are byte-identical: the paper account's
      default tape is SIP. IEX after the close answered a `0.01` bid against
      a `335.99` ask, which the risk engine's mid-priced notional halved:
      BACKLOG `F-30`, fixed below. `gap_gate_it` now serves the SIP frame,
      re-keyed.
- [ ] Devbox: the strip on AAPL.US reads "SIP NBBO", and core-api logs no
      `latest_quote failed`.
- [x] A pin that lapses after the deploy probe no longer costs risk its
      quote (review finding): a read refused for the pinned feed (a 4xx other
      than 404/429) is asked once more with no feed, the account default.
      The fallback is logged, counted (`equity_quote_feed_refused_total`),
      shown on the strip ("account's default feed (SIP refused)") and
      reported by the risk-health probe as `quote_feed` (amber banner) for 30
      minutes after the last refused read. A request the default refuses too
      stays a broker error and is not blamed on the feed
      (`market_quote_it`, 3 tests).
- [x] Paper, regular hours, the order path on the SIP quote:
      1. a limit buy of 1 AAPL at the strip's ask + 0.05. Risk refuses it as
         `marketable` (422), quoting the touch it judged; that is the SIP
         quote doing its job, and nothing is placed;
      2. a market buy of 1 AAPL. Risk sizes it on the SIP quote's mid, and it
         fills;
      3. Close. Record the strip's touch before each step, and leave the
         account as found.
      Done 2026-10-12 through the `paper-run` job, on the SIP touch the pod
      read before each step (since F-30 the market buy is sized at the ask,
      not the mid): `docs/verification/2026-10-12-f30-size-cap-higher-side.md`.

### Bare tickers on the ticket (operator request 2026-10-09)

The operator: "any chance we can remove the requirement for me to type
TICKER.US". The wire keeps canonical ids; only the ticket's box changed.

- [x] `order::ticket::resolve_typed`: a registry id in any case; a registry
      crypto pair by base or pair in any spelling (`btc/usd`, `BTCUSD`,
      `BTC-USD`); a US stock symbol (`aapl`, `f`, `brk.b`) as its `SYM.US`
      id. A pair's base that is also a stock ticker (`BTC`, `ETH`) is never
      picked: the ticket shows both and the operator chooses. The ambiguity
      is computed from the registry, so a new pair makes its base a choice
      on its own. `.us` picks the stock.
- [x] The box keeps what was typed while the draft holds the resolved id on
      every keystroke, so validation, Review (one click, no blur first) and
      the request see the canonical id; a line under the box names it. The
      quote is asked only once the id holds still for 350 ms (one paced
      broker read per symbol, not per prefix), and the strip shows
      "Loading" rather than the previous symbol's quote meanwhile. Ideas
      still seed stock ids (`typed_instrument_id`).
- [ ] Devbox: type `aapl`, `btc/usd`, and `btc` (pick crypto); the review
      shows `AAPL.US` / `BTC-USD.X`; a $10 `btc/usd` buy and its close on
      paper, account left flat.
- [x] Review fixes (1c2eeab): the strip shows an answer, quote or failure,
      only for the id it was asked about; every crypto pair on a typed base
      is offered and none is picked.

### Bracket levels, slice 1: rule-based (operator request 2026-10-09)

The operator: "for bracket orders, is it possible to send it to the trading
analyst to get pricing recommendations for stoploss/take profit." Decided:
rule-based now, the analyst next ($0.25 an ask, its own $2/day); bars from
Alpaca's daily bars (any US stock).

- [x] `trade_idea::levels`: `atr` (moved from idea-scout, which now calls
      it: one ATR) and `suggest`: stop `k` ATRs from the entry, target `r`
      risks past it, both rounded away from the entry onto the tick grid, so
      the stop is never tighter than `k` ATRs and the recomputed R:R never
      below `r` (proptest).
- [x] core-api `GET /market/levels/{id}?side=&entry=` (`submit::levels`),
      humans only: split-adjusted daily bars on the pinned feed (one paced
      read per symbol per session phase, refusal fallback flagged), today's
      bar left out until the regular session closes, the gap tails when the
      gate trusts them. `LEVELS_ATR_MULT` (1, ≥ the gate's 0.5 noise floor),
      `LEVELS_REWARD_MULT` (2, ≥ the gate's 1.5), `LEVELS_BARS_LOOKBACK` (80);
      a bad value fails boot.
- [x] Ticket: "Suggest levels" under a bracket's take-profit and stop-loss;
      "Use these levels" fills those two fields only, and only while the
      instrument, side and entry are the ones asked for, and never past a
      stop-loss limit it would strand on the wrong side. A stop-limit asks
      from the end of its fill range nearest the stop. No suggestion for a
      market order (no entry is invented) or crypto (no brackets).
- [x] Review (wf_017ec330-e8c, four findings, all confirmed and fixed): the
      close settles 2 minutes before today's bar counts; the stop-limit
      entry; stale marking on a failed or empty answer; the stop-loss limit
      guard.
- [x] Golden frame: the deploy probe prints AAPL's daily bars (a44c29a);
      committed as `alpaca_daily_bars_aapl.json` (80 sessions, 2026-06-17 to
      2026-10-09), decoded through `daily_bars_from`, `completed_bars`, `atr`
      (6.7518, matching an independent computation) and `suggest`
      (`market_data_golden`).
- [ ] Paper: an AAPL bracket limit about $1 under the bid, Suggest → Use →
      Review (same R:R) → Submit → the blotter shows the legs → Cancel; Suggest
      for `F` too. Account left flat.
- [x] Slices 2-3 code: "Ask the analyst" (DECISIONS 24). Operator
      2026-10-19: on a click, $0.25 an ask, $2 and 20 asks a day, paper host
      only.
      - core-api: `levels_asks` (migration 0028) is the queue and the spend
        ledger; `POST /market/levels/{id}/analyst` (humans, beside the
        levels route, its facts from the same bars), `GET /levels-asks/{id}`,
        and the worker's claim/result/fail. A claim is refused past the
        daily cap counting every claim in flight; an unclaimed ask expires
        after 2 minutes, a lapsed claim fails at its cap. Each result is
        checked (`trade_idea::levels::check_analyst`: sides, tick grid,
        R:R >= 1.5, 0.5-5 ATR stop, stated vs recomputed).
      - agent-runner: the levels worker (`LEVELS_WORKER_ENABLED`), one
        frontier call per ask behind `LEVELS_RUN_CAP_USD`, strict JSON with
        one retry; prompt `levels_analyst.md`.
      - Ticket: "Ask the analyst" under the suggested levels, the proposal
        with core-api's check and the analyst's rationale as text, "Use the
        analyst's levels" only for a passing, current answer. Used levels
        are kept: never refilled, taken off with their instrument.
      - Overlays: armed in devbox only, both flags together, with caps and
        prices (`check_overlay_policy.py`, tests).
- [ ] Slices 2-3 paper: on the paper host, ask the analyst for a stock,
      see the answer and its check, use it on a 1-share bracket that
      reaches Alpaca with both legs; cancel, flat. The ask's cost recorded.
      - Partly seen 2026-10-20: two asks from the operator's ticket (BRZE,
        SOXL) were answered in 6 to 8 s at $0.014304 and $0.01758, and a
        BRZE bracket followed with both legs. Whether it used the analyst's
        levels was not read, and the position is open
        (`docs/verification/2026-10-20-ticket-click-through.md`).

### Bracket by default (operator request 2026-10-19)

The operator: "update the order page to be a bracket order by default and
have the trading analyst suggest a bracket." Chosen: a bracket wherever the
order can carry one, its levels filled in (rule-based), market orders
measured from the quote; the analyst on a click (slices 2-3 above).

- [x] Ticket: a new ticket, a scanner row and "Start a new order" begin as a
      bracket (`default_protection`); none where the broker takes no legs
      (crypto, extended hours, an auction, a fractional or dollar size), on a
      sell from a long or one the ticket cannot rule out, and on a buy
      against a short. The default follows the order until the operator
      picks a protection, then is theirs. A trade idea keeps its own.
- [x] Levels fill in by themselves while the take-profit and stop-loss are
      empty or the ticket's own (`levels::auto_owned`), once the ask holds
      still 700 ms; never over typed prices; off again when the instrument
      or side changes (`levels::left_behind`). A market order is measured
      from its touch (ask for a buy, bid for a sell, as the gap gate prices
      it, F-22), kept until "Suggest levels" measures again.
- [ ] Paper: on the paper host, a new ticket for a stock shows Bracket with
      levels; a 1-share market bracket placed from it reaches Alpaca with
      both legs; cancelled or closed, the touched symbol left flat. Covers
      slice 1's paper box and #230's click-through too.
      - Partly seen 2026-10-20: the operator's BRZE *limit* bracket from the
        ticket reached Alpaca with both legs, filled, and was guarded by a
        GTC stop when its DAY legs ended at the close. It is still open by
        choice, so this box stays open
        (`docs/verification/2026-10-20-ticket-click-through.md`).

### Keep me signed in for 30 days (operator request 2026-10-20)

The operator: "can we add the ability to have my login saved for 30 days in
a browser session". Chosen: an opt-in box on the sign-in form. A ticked
sign-in gets a 30-day session, in the stored session and the cookie alike, so
it survives closing the browser; an unticked one keeps today's 12 hours.

- [x] core-api: `POST /auth/login` takes `remember` (additive; absent is
      false). `SESSION_REMEMBER_TTL_SECS` sets the length (default 2,592,000;
      0 turns the option off, and a login asking for it gets the ordinary
      length). Public `GET /auth/login-options` returns `remember_secs`, or
      null when off.
- [x] web-ui: a "Keep me signed in for 30 days" checkbox, never pre-ticked,
      labelled from `login-options` and left out when the option is off.
- [x] Paper host, 2026-10-20: after main's run 822 (`bce6f4c`, #283)
      deployed at 13:18Z, the operator signed in with the box ticked: "deployed,
      signed in with the box ticked, it works". The cookie's 30-day Max-Age
      and stored expiry are checked by `auth_http_it`. A Max-Age cookie
      persists across a browser restart; that was not observed separately.

### Dormant bracket legs and market-entry gap pricing, `F-20` + `F-22` (operator choice 2026-10-10)

The operator asked what else was in the backlog and chose these two. Both are
order-path changes: code and tests land now, and each owes its paper run.
Hosted CI is blocked (an Actions billing issue) since 2026-10-09 22:43Z, so the
deploy and the paper checks wait on it.

- [x] `F-20`, one coverage definition for the sweep and the Stop column
      (`plan::coverage`): live reducing stops split into active and dormant.
      Advanced orders (`bracket`, `oto`, `otoco`) pair by their shared
      `created_at`; a live entry-side parent makes its group's stop legs
      dormant whatever their own status, and anything unpaired keeps the
      display route's earlier bound (warned and counted,
      `protective_stop_multileg_unpaired_total`). `protection_state`,
      `uncovered_qty` and `sweep_verdict` judge active coverage only, and
      `protection_view` uses the same function.
- [x] `F-20`, arming: `min(fill, qty_available, armable_qty)`, where
      `armable_qty` leaves a still-filling entry's filled shares to the leg
      that covers them on completion (the residual window is BACKLOG
      `F-26`). A discount that turns Protected into Unprotected warns and
      counts `protective_stop_dormant_leg_discounted_total`.
- [x] `F-20`, by-id stops: a recorded stop missing from the symbol's page is
      looked up by id at most once per pass (`order_by_id`, same paced GET,
      body kept). One found live is appended to the epoch's read, and every
      new epoch carries in each recorded stop of the group the pass has seen
      live, found by id or listed on an earlier page (merged by id, never
      counted twice). On a SHORT, where `qty_available` caps nothing, a row
      that can arm first has every remaining row's off-page stop looked up,
      so it never arms beside a recorded stop of the group the pass has seen
      live, whatever the row order or epoch boundary; while another row's
      stop on its side is known only by a lookup that failed, it does not
      arm: a loud `Failed`, retried next pass. On a LONG a row looks up only
      its own stop, as
      before: `qty_available` caps the arm. Each lookup is its own step under
      `SWEEP_LOCK_EPOCH_MS`; a row whose own stop is live is decided without
      that check (it makes no broker call), so the panic-wait arithmetic
      holds (`DEFAULT_SWEEP_LOCK_EPOCH_MS`) and a group whose rows' own stops
      are all live pays the read pairs it did before `F-20`.
      `report_uncovered` judges the final read, which
      holds them, with no paced call of its own; its counter gains
      `reason=entry_still_filling|no_row_can_arm`.
- [x] `F-20` tests: `plan.rs` units on the captured bracket groups and a
      proptest (fails if either `pending_fill` accumulation is dropped);
      `protect_sweep_it` (resting bracket vs a dead stop, filled bracket
      holds, manual-reduce partial long and short, wash-trade 403 `Failed`;
      the #162 proptest with a resting or partial group), each checked to
      fail on the behaviour it guards. The by-id credit, each test checked to
      fail with only its mechanism removed: the in-epoch append,
      `a_short_does_not_over_arm_beside_a_stop_found_off_the_page`; resolving
      before a short row may arm,
      `a_short_row_judged_before_the_owner_of_an_off_page_stop_does_not_over_arm`
      (also fails without the append); the carry of stops found by id,
      `a_short_does_not_over_arm_after_an_epoch_boundary_beside_off_page_stops`,
      `an_off_page_recorded_stop_is_credited_by_the_uncovered_report` (two
      epochs, half-size control) and the 30-stop waiter test; the carry of
      stops listed on an earlier page,
      `a_short_does_not_over_arm_after_a_listed_stop_falls_off_the_page`
      (with a control that fails if a stop both listed and carried counts
      twice); a failed lookup,
      `a_short_row_does_not_arm_while_another_row_s_stop_lookup_fails` (the
      owner before and after the stopless row, and a long control that still
      arms); long rows not waiting on others' lookups,
      `a_long_s_new_fill_arms_on_the_first_read_beside_older_off_page_stops`
      (20 off-page stops, a Close contending 1s in); no extra read pair,
      `a_covered_group_s_lookups_cost_no_extra_read_pair` (long and short,
      the call count at `f5f55c8`, where the same test passes).
- [x] `F-20` paper, AAPL, 2 shares, regular hours, account flat first:
      1. Y: a bracket BUY LIMIT about 10% under the bid;
      2. X: a market BUY with a post-fill stop. A wash-trade 403 on X's stop
         reproduces `F-20` with no cancel (record it); otherwise cancel X's
         stop from the blotter;
      3. the sweep logs the dormant-leg WARN and re-arms X's stop for 2 (or
         fails loudly); the Stop column agrees;
      4. controls: a resting OTO BUY LIMIT for 1; a marketable bracket BUY for
         1 (take-profit `new`, stop `held`: `broker_holds`); a market OTO for
         1;
      5. every `status=all` frame stored as a fixture with provenance
         (resting and filled bracket and OTO), settling the OTO
         `order_class` and the shared `created_at`.
      Done 2026-10-14 (runs 38574609021, 38575606308): step 2 took the
      `placed` branch (no wash-trade 403; `cancel-orders` stood in for the
      blotter), the sweep WARNed and re-armed 2, the counter went 0 -> 1, the
      protection view never counted the leg; the controls held (bracket B
      entered at market: a marketable limit is refused 422 `marketable`). OTO
      is `oto` on parent and leg; every group shares `created_at`. Frames:
      `tests/fixtures/alpaca_orders_f20_*.json`, `tests/f20_frames_golden.rs`.
- [x] `F-20` record: `docs/verification/2026-10-14-f20-dormant-bracket-legs.md`,
      ending "Account left flat: 0 positions, 0 open orders". Not provable
      on paper: a true partial fill, and the by-id credit past 500 orders on
      a symbol (both covered by the tests above).
- [x] `F-22`, order of checks in `place`: principal, `client_order_id` and
      idea; the extended-session conversion; the #90 out-of-hours refusal;
      the new pure `pre_submit_refusal` (orphan `strategy_version`,
      `protective_stop_px`; `submit_order_with` still runs it for close and
      flatten); then the gap gate; then the write-ahead. A request already
      dead reaches none of the gate's reads or counters, and a converted
      extended entry is priced at the limit it is sent with.
- [x] `F-22`, pricing (`submit::gap_gate`, pure; `http::overnight_gap_gate`,
      its reads): a limit above zero; else the risk quote's `max(bid, ask)`
      when two-sided and current (a stop order raised to its trigger); else
      the newest stored 1m close under `OVERNIGHT_GAP_BAR_READ_TIMEOUT_MS`
      (default 500); else `StalePrice`/`NoPrice`. Crypto is `NotApplicable`
      before any read, and a statistic that is not Known ends the gate before
      the account read. Any Unknown is allowed and counted by reason; a
      notional DCA buy is `NoSize`, unchecked (operator, 2026-10-10; BACKLOG
      `F-29`). `build_market_context` reuses the gate's quote, so a bot market
      entry with a Known statistic makes the same paced calls as before.
- [x] `F-22`, signals: `overnight_gap_unknown{reason}` keeps `NoRow`,
      `TooFewSamples` and `Stale` byte for byte and adds PascalCase reasons;
      new `overnight_gap_priced_total{source}` and
      `overnight_gap_refused_total{reason="Breach"}`; a bot's refusal reads
      "... priced at P (source)". New BACKLOG rows from the design: `F-27`
      (a limit verdict prices the whole position at the limit), `F-28`
      (`evaluate`'s false reducing-order claim; doc corrected), `F-29`.
- [x] `F-22` tests: `gap_gate` units and a proptest (a quote never prices
      below the mid); `tests/gap_gate_it.rs` (10 Postgres-gated cases: over
      budget at the ask with no write-ahead, within budget on one quote read,
      the bar fallback, `NoPrice` then the risk engine's `unpriced_size`, no
      statistic and crypto with no account read, a limit priced at its limit,
      an out-of-hours entry and the own-terms refusals answered before any
      read, a notional buy counted `NoSize`), each failing on the pre-`F-22`
      handler; `submit_http_it`'s malformed-id test seeds a Known statistic so
      it is not vacuous. web-ui: the Overnight gap column, its strip and the
      quote-cache banner no longer say a bot market entry is not gap-limited
      (that banner is amber now: losing the cache no longer switches the check
      off).
- [x] `F-22` paper, SOXL, regular hours, account flat first: the operator, on
      the host, sends the bot body (`sink.rs`: market, qty, OTO stop) with the
      service token, sized so N × ask > `max_notional` AND N × ask × |p1| >
      budget (nothing can fill, whichever check refuses it). Expect a 422
      `overnight_gap_exceeds_daily_kill … priced at <ask> (quote)`,
      `overnight_gap_priced_total{source="quote"}` +1 and no
      `order_submissions` row. Control: qty 1 placed with exactly one quote
      read, then closed. (The latest-quote frames are already captured, from
      the deploy probe: `92ad61d`; `gap_gate_it` serves the SIP one.)
- [x] `F-22` record: `docs/verification/2026-10-12-f22-gap-gate-market-entries.md`
      (the F-11 record's shape), ending "Account left flat: 0 positions, 0
      open orders".

### The size cap judges the quote's higher side, `F-30` (operator choice 2026-10-11)

The probe's IEX frame (a `0.01` bid against a `335.99` ask) showed the risk
engine checking a market order's notional at the quote mid, half its price.
The operator picked this from the backlog.

- [x] `risk::validate::reference_price`: the limit, else a two-sided
      quote's higher side `max(bid, ask)` (raised to the stop for a `stop`
      order), else the stop, else none (`UnpricedSize` fails closed). A
      one-sided quote is no price (its only side may be the stub), and a 0/0
      quote no longer estimates 0 and passes. The `exceeds_notional` message
      names the quantity and price it judged. What changes outcome: an order
      within half a spread of the cap, a buy stop above the market, and a
      market order on a quote that is not two-sided (now `unpriced_size`;
      Close and flatten are unaffected). Tests: units and a proptest in
      `validate.rs` (all fail with the mid restored), and `market_data_golden`
      on the captured IEX and SIP frames. Review: 5 findings, all fixed or
      filed (`F-31`, `F-32`).
- [x] Paper, AAPL, regular hours, account flat first: a market buy of 80
      (about $27k) gives a 422 `exceeds_notional` reading "(80 at <ask>)",
      and nothing is placed. The old build refused it too; the evidence is
      the figure, the ask and not the mid. A market buy of 1 fills and is
      closed. Record:
      `docs/verification/2026-10-12-f30-size-cap-higher-side.md`, ending
      "Account left flat: 0 positions, 0 open orders".

### Sell limits judged at the market, `F-32` (operator choice 2026-10-11)

Found by the `F-30` review: the size cap took a limit as the price, which bounds
a buy but not a sell. A sell limit below the market trades at the market, and
while the market is closed (or for any stop-limit) `marketability` does not
refuse it, so a million AAPL at 0.01 was sized at 10,000.

- [x] `risk::validate::reference_price`: a sell's limit is raised to the
      two-sided quote's higher side; buys, sells above the market, and sells
      with no two-sided quote keep their limit. Only a `limit`/`stop_limit`
      order's limit is a price (a stray `limit_price` on a market order was
      taken as one: review find). Closes `F-31`'s size-cap half when the
      check's quote is two-sided. Ticket: the review's notional line says so
      for a sell. Tests: units and a proptest in `validate.rs` (the raise and
      the stray-limit tests fail with their fix removed; two more guard the
      raise's reach), and `market_data_golden` on the IEX frame. Review: 6
      findings, all fixed or documented.
- [x] Paper, AAPL, regular hours, account flat first: a sell stop-limit for
      100 with the stop about $30 under the market and a limit of 1.00 (a
      stop-limit is not checked for marketability) gives a 422
      `exceeds_notional` reading "(100 at <ask>)", and nothing is placed. The
      old build would have placed it; if it is placed, the deploy did not land:
      cancel it at once. Control: a sell limit of 1 at the ask + $50 rests,
      then is cancelled. Record:
      recorded with F-30 in
      `docs/verification/2026-10-12-f30-size-cap-higher-side.md`, ending
      "Account left flat: 0 positions, 0 open orders".

### No extended limit from a stub quote, `F-31` (operator choice 2026-10-12)

A stub-quote hole the probe's IEX frame exposed: an extended-hours limit is
priced through the touch, so a `0.01` stub bid sent a sell (a Close, or a bot's
converted short-open) at `0.01`. Its review found another, in the protective
sweep, filed as BACKLOG `F-33`.

- [x] `close::extended_close_limit_px` prices nothing from a touch wider than
      `CLOSE_EXTENDED_MAX_SPREAD_BPS` (default 500, clamped 1..2,000, so no
      setting admits the stub's 9,999.7) of its higher side; both callers
      treat that as "no usable touch" (an operator's Close is refused and a
      service principal's queues a market order for the next open, see "No
      unannounced market close" below; an entry stays market, so a bot's,
      which carries a protective stop, is refused out of hours and a plain
      service market order queues). WARN and
      `extended_limit_refused_total{reason="spread"}` when it happens. Tests:
      units and a proptest in `close.rs`, `market_data_golden` on the IEX and
      SIP frames, all failing with the bound removed.
- [x] Paper, after hours (16:00-20:00 ET), account flat first: Close a 1-share
      AAPL long; on the SIP tape it goes out as an extended limit about 15 bps
      through the bid and fills, showing normal books are unaffected. The stub
      cannot be forced on SIP: the IEX golden frame covers it. Done
      2026-10-14 with `F-34`'s run: limit 342.49 against a 343.00 bid, filled
      at 343.00. Record:
      `docs/verification/2026-10-14-f34-f31-after-hours-close.md`.

### Bounded market-data retention, `F-24` (operator choice 2026-10-14)

Raw market data was compressed after 7 days and never deleted, on the disk
the paper host's Postgres shares with CI and the image builds.

- [x] `services/consolidator/src/retention.rs`: a retention policy per raw
      hypertable from `MD_RETENTION_{TRADES,QUOTES,CRYPTO_MID}_DAYS` (base:
      30; `0`/unset keeps all; a week or less is refused), applied
      idempotently on every start. No retention on `md_bars_1m` (1095-day
      readers). The deploy refuses under 5 GB free (warns under 15);
      `devbox-diagnostics` prints hypertable sizes and their jobs. Tests:
      units, and `tests/retention_it.rs` on TimescaleDB 2.17.2 in a throwaway
      database, each failing with its guard removed.
- [x] Paper host: after the deploy, `devbox-diagnostics` shows three
      retention jobs at 30 days and none on bars, plus the hypertable sizes
      and free space. Record:
      `docs/verification/2026-10-14-f24-retention.md` (2026-10-14: three
      jobs at 30 days, each already run successfully; none on bars; bars
      382 MB, trades 82 MB; 27G free).

### A reducing order passes the gap gate, `F-28` (operator choice 2026-10-14)

The gate judges the position an order leaves behind, so a trim of an
over-budget long was a `Breach`, and a service caller's was refused like an
entry: refusing it kept the larger position.

- [x] `gap_gate::reduces` (smaller, on the same side or flat; a flip is not
      a reduction, even to a smaller position), carried on the gate's
      verdict from the ledger position it already reads. `place` allows a
      reducing breach from every principal, warns, and counts
      `overnight_gap_breach_allowed_total{reason="reduces_position"}`; all
      else unchanged. Tests: units, a proptest, and `gap_gate_it` (trim
      placed and counted, an add and a flip refused, the operator's trim
      counted), each failing with its guard removed.
- [x] Paper, before the fix (run 38579730543, build `dba74bd`): with 404.67
      SOXL over budget, a service market sell of 5 got 422
      `overnight_gap_exceeds_daily_kill`. Reproduced.
- [x] Paper, after the fix (run 38582021737, build `8652eb7`): the same
      `f28` scenario's sell of 5 was placed, filled, warned and counted
      (`breach_allowed{reduces_position}` 0 -> 1, refused unchanged), and the
      buy of 1 still refused. Record:
      `docs/verification/2026-10-14-f28-reducing-orders.md`.

### A stub quote never closes a protected position, `F-33` (2026-10-14)

Picked by this session once the operator set auto mode, after F-28.

- [x] `ThroughBand::max_spread_bps` (`PROTECTIVE_MAX_SPREAD_BPS`, 500,
      clamped 1-2,000): a touch wider than it is `Unchecked(WideQuote)`, so
      the stop is placed as before and counted, never closed on. Tests:
      units on the captured IEX stub, the band proptest, `protect_sweep_it`
      (long and short in the regular session), each failing without it.
- [x] Paper (run 38589197722, build `dbc0f25`): real SIP books are still
      judged; a stop under the bid placed as a stop, one over the ask
      closed by the protective path; nothing unchecked. Record:
      `docs/verification/2026-10-14-f33-stub-quote-protective-close.md`.

### F-27 and F-34 (operator request 2026-10-14, after PR #217 merged)

- [x] `F-27`: the gap gate values the held shares an order keeps at the
      market and only its own at its limit or stop (`price_position`);
      units, a proptest, `gap_gate_it`, the mutation checked.
- [x] `F-27` paper, before the fix (run 38608955913, build `1495476`): a
      bot buy limit of 311 SOXL at 55.69 beside 291 held (75% of budget)
      was placed.
- [x] `F-27` paper, after the fix (run 38611512424, build `9cd5c4b`): the
      same shape (313 @ 55.10 beside 292.57 held) refused 422, "priced at
      55.10 (limit); the 292.571940806 held at 110.23 (quote)", 6,750.42
      against 5,886.36. Record:
      `docs/verification/2026-10-14-f27-held-shares-at-market.md`.
- [x] `F-34`: an extended-hours touch older than
      `CLOSE_EXTENDED_MAX_QUOTE_AGE_SECS` (300) prices nothing
      (`stale_quote`); an unpriced Close writes an `order_rejections` row
      the Rejected tab lists. Units and `close_extended_it`, each mutation
      checked.
- [x] `F-34` paper (2026-10-14, 16:37 ET, build `a4c1abc`): the
      operator's Close of 1 AAPL was priced from a current touch, a sell
      limit at 342.49 (bid 343.00 less 15 bps), `extended_hours` true, filled
      at 343.00; no rejection row. The `stale_quote` refusal cannot be forced
      on SIP AAPL; `close_extended_it` covers it. Record:
      `docs/verification/2026-10-14-f34-f31-after-hours-close.md`.

### A cancel after a partial fill counts in realized P&L, `F-23` (operator request 2026-10-14)

Asked for together with F-25 and F-15.

- [x] `fetch_fills` reads every order that moved shares, at its last fill
      event's time (`oms_order_events`), not the cancel's; the adjustments
      join uses the same time. `/strategies/{id}/pnl` reports
      `filled_orders_not_counted` (no fill price or no side) and the
      strategy page names it. Test: `strategy_pnl_db_it` (a cancelled
      partial counted at its fill time), failing three ways without the fix.
- [x] Paper (run 38600692631, scenario `f23`): a buy of 5 AAPL filled 4
      @ 344.5 and was cancelled, closed @ 344.44; `/strategies/{id}/pnl`
      credits v1 -0.24, the broker's own figure. Record:
      `docs/verification/2026-10-14-f23-cancel-after-partial.md`.

### Live SIP bars are Alpaca's bars, `F-25` (operator request 2026-10-14)

Asked for together with F-23 and F-15. Then the paper host's trade stream
moves to SIP.

- [x] Conditions and tape on `Trade` (additive, fields 9-10);
      `marketdata::eligibility` (Alpaca's minute-bar table); the aggregator
      applies it and dedupes each minute on `(exchange, seq)`; md_trades
      keeps conditions and flags (migration 0005) and corrections re-derive
      by the same rules; `backfill --resume` anchors on its own rows; the
      feeds panel calls a retired tape "not armed", not "stalled"; golden
      bars regenerated from the unchanged capture.
- [x] `ALPACA_DATA_FEED=sip` in the devbox overlay.
- [x] Paper host: deploy; `check-trade-stream.sh` accepts the SIP stream
      (every devbox deploy since `7709032`, 2026-10-14; e.g. run
      38653410912: SIP authenticated and subscribed, 1,442 trades).
- [x] `backfill` compares each SIP page, read-only, with the live bars
      stored for those minutes and logs the tally (`compare::Tally`), so the
      nightly gap-stats run reports how far live bars are from Alpaca's.
- [ ] Paper host: live SIP bars compared with Alpaca's REST bars for the
      same minutes (the gap-stats run after the deploy); record in
      `docs/verification/`. **First night, 2026-10-14: not equal.** 2,000 of
      2,158 minutes exact, `live_only` 0, and every differing minute logged
      short of prints, never long: BACKLOG `F-36`
      (`docs/verification/2026-10-14-f25-live-sip-bars.md`).
- [x] The comparison classes each differing minute (short, long, price
      only, mixed; md_trades holding more volume prints than the live bar
      folded, as many, or fewer) and lists them by time, so a night's log
      says why bars are apart (2026-10-15; Postgres test and mutation
      checks; `-p backfill` joins CI's Postgres-gated step).
- [ ] The 2026-10-15 run's classes for the 14th's and 15th's minutes, then
      `F-36`'s fix. **Classes read 2026-10-16:** every differing minute
      short and `stored_as_bar`; the 15th's are deploy handovers and frames
      Alpaca never delivered (open, closing minutes, the cross), about 2% of
      minutes against 6% on the 14th. The repair (REST replacement) is the
      operator's decision; BACKLOG `F-36`.

### One live market-data environment per account, `F-15` (operator request 2026-10-14)

The operator asked for F-23, F-25 and F-15 together. `DATA_SOURCE` was set in
every overlay and read by nothing, so `local` declared `replay` while holding
one of the account's two Alpaca market-data sockets. Built to the 2026-09-30
design (`docs/superpowers/specs/2026-09-30-one-vendor-connection-per-account-design.md`).

- [x] feed-handlers reads `DATA_SOURCE` once (`config::DataSource`); unset or
      unknown stops it. A label that is not live opens no Alpaca market-data
      socket (equities, Alpaca crypto trades) and records `data_source` on
      `/feeds`. Not gated: the broker order stream, and the public crypto
      venues (`CRYPTO_VENUES` only). A 406 "connection limit exceeded" is an
      ERROR and counted (`feed_connection_limit_refused_total`).
- [x] CI: valid label in every overlay, each live label held once, `none`
      with no `CRYPTO_VENUES` (`check_overlay_policy.py` and its unit test).
- [x] Paper host (build `7709032`, run 38598781633 `md-status`): under
      `live_paper` no feed is disarmed by `DATA_SOURCE`, the equity stream
      is armed on SIP and subscribed, no 406 counted. Record:
      `docs/verification/2026-10-14-f15-data-source.md`.
- [ ] Slice 3 (capture distribution for `replay`): needs the operator's
      answers on where captures live, how far back, and real-time or
      free-running replay. Not started.

### The remaining backlog (operator request 2026-10-14: "work through the remaining backlog items")

- [x] `F-21a`: `check_overlay_policy.py` fails an overlay that arms
      `SUBMIT_ENABLED` while its `gap-stats` CronJob is suspended (`local`
      exempt). Unit tests; the real render passes on all five overlays and
      fails with livebox armed.
- [x] `SB-1`: a derived brief lineage with versions and no brief behind
      any of them is refused 409 `lineage_collision`; named, it is allowed.
      `briefs_http_it`, failing without the check.
- [x] `SB-2`: a brief asking for shorts on an equity the broker will not
      short is made long-only (`not_shortable`) at create, from the paced
      asset read behind a cache; unknown keeps the operator's choice. The
      form and list say why. Units, `briefs_http_it`, a web-ui label test.
- [x] `F-16` runtime half: egress NetworkPolicies for bot runners, the
      anchor, mcp-server, web-ui, gateway and strategy-controller
      (`deploy/k8s/base/networkpolicy.yaml`). Every devbox deploy proves
      them (`check-egress-policy.sh`). Paper host `eb579cc`: core-api 200,
      Alpaca and a public host 000. Record:
      `docs/verification/2026-10-14-f16-egress-policies.md`.
- [x] `F-35` (found writing F-16): strategy-controller names the anchor's
      hashed `trading-config-<hash>` on every runner and rolls a runner whose
      ConfigMap differs, instead of the literal name kustomize never creates.
      Units, each failing without its change. Live proof waits for an
      activated strategy.
- [x] `F-26` measure first (2026-10-15, run 38744285239): a bracket buy
      limit for 5 AAPL filled 3, both legs `held` for 5; cancelling the parent
      cancelled both legs 2 ms later; the sweep armed the 3 shares 24.6 s
      after that. Frames stored as fixtures
      (`services/core-api/tests/fixtures/F26_ORDERS_PROVENANCE.md`). Record:
      `docs/verification/2026-10-15-f26-partial-bracket-legs.md`.

### Part-filled bracket entries, `F-26` (operator request 2026-10-15: "work on f-26")

- [x] The fill trigger runs the sweep's own pass over the instrument when an
      ATTACHED entry ends cancelled or expired part filled
      (`plan::attached_entry_ended_part_filled`, `protect::sweep_now`), instead
      of waiting a pass for it.
- [x] `plan::coverage`: live legs all `held` under a cancelled or expired
      parent are dormant (never activated); legs past `held` still guard.
      Goldens on the captured frames, units, the proptest's model, four
      `protect_sweep_it` cases; three mutations caught.
- [x] Paper on `b8fb731` (run 38750008791): the fill trigger fired 65 ms after
      the cancel, but the broker's order list still showed the entry filling
      0.9 s later, so its sweep armed nothing; the periodic pass armed the 2
      shares 18.2 s after the cancel.
- [x] The fill trigger waits, within `FILL_PROTECTION_LIST_CATCH_UP_MS` (5 s),
      for the order list to show the entry ended (`await_list_catch_up`,
      `plan::listed_live`). Two `protect_sweep_it` cases; the mutation is
      caught.
- [x] `F-37` (found by the paper runs; 3 of 5 cancelled partials): a cancel
      that loses the race to the entry's last fill leaves a complete position
      whose legs Alpaca cancels 0.19-1.1 s later (unguarded 42.0, 18.4, 58.5
      s). An order with no protection row that ends cancelled or expired now
      sweeps its instrument at once, in a task of its own
      (`protect_after_order_ended`). Two `protect_sweep_it` cases; mutations
      caught.
- [x] Paper on `80c33ea` (run 38757072258): a cancelled 4-of-5 entry got its
      4-share stop 2.1 s after the fill trigger (24.6 s before the fixes); the
      legs' own cancels swept and found it covered; the scenario's cancel of
      the stop was re-armed in 1.8 s, and the close still cancelled it first.
      Account left flat.
- [x] Decide the remaining `F-26` window (a resting part-filled limit
      bracket's filled shares, the operator's or the service token's).
      **Operator, 2026-10-15: accept it as visible** ("if it's still filling
      it's hard to stop out an order"). It reads "still filling" in the
      protection view, and cancelling the remainder protects the filled
      shares within seconds. BACKLOG `F-26` (resting half): ACCEPTED.

### Dollar-sized bot buys are gap-checked, `F-29` (operator request 2026-10-15: "fix the overnight gap check for f-29")

Reverses the operator's 2026-10-10 choice to keep DCA unchecked.

- [x] `gap_gate::order_size` (qty, else notional) and `shares` (notional /
      the gate's price); the orchestration prices a notional before
      projecting its position; `NoSize` only for neither size; the refusal
      names the dollars. Units, a proptest, five `gap_gate_it` cases, a
      mutation check.
- [x] Paper (`f29.sh`, service principal, SOXL, regular session, build
      `d2ae466`): $53,943.81 from flat and $24,000 beside a $24,000 position
      refused `overnight_gap_exceeds_daily_kill`, naming their dollars; the
      first $24,000 placed, priced at the quote; `NoSize` stayed 0. The
      before (both $24,000 buys placed unchecked, to a breach) is `F-28`'s
      record. Account left flat. Record:
      `docs/verification/2026-10-15-f29-notional-gap-check.md`.

### SIP prints lost to a slow client, `F-36` (operator request 2026-10-15: "work on f-36")

- [x] Diagnose from the paper host's data (devbox-diagnostics `bars_day`):
      stored prints equal every bar's folded count (none late); receive lag
      to 175 s in the closing hour; 23 stream-wide silences, each ending in a
      fresh print. Serial `send` measured at 161 prints a second.
- [x] Pipelined produce (`Producer::enqueue`, `publish::Publisher`):
      5,000 prints in 28 ms against 31 s, in order.
- [x] `BACKFILL_ENABLED=true` on devbox.
- [x] Late and backfilled prints rebuild their stored bar
      (`corrections::rebuild_late`).
- [ ] Paper host, 2026-10-15 session: receive lag in milliseconds all day,
      no stream silences, stored = folded or rebuilt; then that night's
      comparison of live bars with Alpaca's. Record:
      `docs/verification/2026-10-15-f36-slow-client.md`. **Session held**
      (closing-hour p99 1.65 s against 152 s; no silence but Alpaca's
      outage; every late minute rebuilt). **Comparison not equal:** 11–16
      short minutes per equity, from deploy handovers and frames Alpaca
      never delivered.
- [x] Nightly repair (operator choice 2026-10-16, fix (a)): `backfill
      --repair-live` replaces each differing live SIP bar with Alpaca's and
      clears `emitted_trade_count`, so the consolidator never rebuilds it
      short again; the gap-stats CronJob passes it. Postgres test (four
      mutations fail it) and a manifest test.
- [x] Paper host: the first nightly run with the repair (2026-10-17
      00:40Z) logs `replaced` for the 14th–16th. `replaced` = `differed`
      for every equity (AAPL 58, SPY 56, SOXL 62, SOXS 61, MSFT 63), and
      SOXS 10-15 19:59 reads Alpaca's 608626 / 2305 with
      `emitted_trade_count` cleared. Record: "Nightly repair, first run" in
      `docs/verification/2026-10-15-f36-slow-client.md`.
- [ ] Paper host: the next run (Monday 2026-10-19 20:40 ET) counts no
      differing minute in its overlap with the first. `--resume` now
      anchors on the replaced bars, so that overlap is the 16th only.
      - 2026-10-20 00:40Z: **did not hold.** The 16th shows 18 new
        differing minutes across the five equities, none the first run
        listed.
      - Our prints did not change, and none carries a correction.
        Alpaca's bars did: where the print can be named, Alpaca's bar now
        leaves out an average-price (`W`), qualified-contingent (`7`),
        prior-reference (`P`) or derivatively-priced (`4`) trade it held on
        10-17 (MSFT 18:25, 500,000 shares).
      - `replaced` = `differed` again (AAPL 10, SPY 13, SOXL 9, SOXS 7,
        MSFT 12), and SOXS 10-15 19:59 still reads 608626 / 2305.
      - Record: "Nightly repair, second run" in
        `docs/verification/2026-10-15-f36-slow-client.md`.
      - As worded the box cannot hold, since Alpaca revises a day's bars
        after its first read. The operator decides whether that closes
        F-36 (each day is read twice).
- [x] Deploy handover (operator request 2026-10-16): feed-handlers reads
      ready only once each armed Alpaca market-data stream has read Alpaca's
      answer to its subscribe (bounded, `FEED_READY_MAX_WAIT_SECS`), and the
      old pod streams 5 s more (`preStop`). Units, a stand-in-socket test
      (two mutations fail it), the real binary three ways.
- [x] Paper host: the new pod's log orders "feed authenticated and
      subscribed" (02:42:37.154Z) before "every armed Alpaca market-data
      stream is live; ready" (.227), deploy of `4e7d0c0`.
- [x] After a deploy inside a session, that night's comparison lists no
      short minute at the deploy. 2026-10-16 had four (about 15:21, 15:35,
      16:16 and 16:54Z), and the 2026-10-17 00:40Z comparison lists no
      differing minute at any of them, where every deploy of the 15th left
      one. The 15:35Z rollout started `main`'s pod without the gate, so only
      the old pod's `preStop` covered it.

### The runner says what each bar decided (operator request 2026-10-16)

An RSI(2) strategy sent no order for a day and its log could not say whether
it had decided not to trade or seen nothing.

- [x] Each signal reports what it last computed (`spec_engine::Reading`:
      RSI and its thresholds, SMA fast/slow, z, news score, funding). The
      interpreter keeps each symbol's last flags (`Interpreter::readings`).
      No decision reads either, and the backtester runs the same code.
- [x] bot-runtime logs one INFO line per live decision, "bar closed:
      decision": the bar, close, the position seen, each signal's reading
      and verdict, and the order asked for or "no order". Units at each
      layer. On the golden parity sequence the real `on_closed_bar` logged
      all six bars, entries, exits and holds alike.
- [x] Paper host: a runner's log shows the line on a live bar close.
      Deployed `e94c02c` 2026-10-16 15:21Z; `bot-runtime-aapl-us-f1fd` (15m,
      enters on RSI(14) < 50) logged at 15:31:00.875Z for the 15:15Z bar:
      close 345.54, position flat, `rsi_soft_dip: RSI(14) 60.24 (enter below
      50) -> no signal`, decision "no order". The warm-up replay logged no
      decision lines, as intended. The session's earlier bars predate the
      line, so why that bot sent no order before 15:15Z is not shown by it.
      A docs push to `main` (`c821caf`) deployed `main` at 15:35Z, which
      dropped this branch's code from the host (this line, the F-36
      handover, `--repair-live`) until `9b4ebe6` (this branch with `main`
      merged in) was deployed at 16:16Z. The line was back at 16:31Z: RSI(14)
      57.26, flat, no order. Until this branch merges, any push to `main`
      does the same.

### A restarted runner decides the bucket it was owed, `F-40` (operator request 2026-10-20: "start on F-40")

Live, a bucket is decided when the next bucket's first minute arrives. Warm-up
fed every bucket that had ended by boot to the indicators, so a runner
restarted between a bucket's end and that minute never decided the bucket:
a daily runner lost the last session, and an intraday one lost the session's
last bucket or a bucket that ended during the restart.

- [x] Warm-up hands the newest stored bucket to the live roller even when it
      has ended (`warmup::SeedBuilder::finish`, `SeedSplit::newest_ended`),
      and the next minute decides it. Nothing is persisted: with no later
      minute stored, no runner has decided it.
- [x] If the minute that closes it ended before boot, the previous runner may
      have received it from the feed while the store lagged, so the bucket is
      warmed, never decided twice (`driver::Buckets`, `ended_before_boot`).
- [x] Tests: a daily bucket is decided at the next session across a Sunday
      restart; a lagging store does not decide a bucket twice; a proptest
      replaces the runner at random moments (M5 to D1, mid-session and
      between sessions) and the two runners decide exactly what one
      uninterrupted runner does. Restoring the old warm-up fails the first
      and the proptest; dropping the guard fails the second.
- [x] Paper host, 2026-10-21: the runners restarted at 00:44Z (`2095b0c`,
      `devbox/f40-overnight`) and each logged "the newest stored bucket has
      ended but was never decided". `soxl-us-c48c` decided Tuesday's bar at
      08:01:00Z and `aapl-us-f1fd` Tuesday's 19:45Z bucket at 13:31:00Z,
      once each and with no order
      (`docs/verification/2026-10-21-f40-owed-bucket.md`).

### A broker split reaches the ledger, `F-43` (operator request 2026-10-20: "start F-43, follow broker truth")

AMTD's 1:60 reverse split (2026-10-19) left the paper account holding
0.166666667 shares and core-api's ledger saying 10, because reconcile never
read corporate actions. The operator chose to follow broker truth.

- [x] Captured Alpaca's records read-only (paper-run `amtd-split`): a split
      is two `SPLIT` legs sharing a `group_id`, REMOVE (old shares, negative)
      and ADD (new shares, positive), posted after the morning's fills.
- [x] Reconcile walks `SPLIT` from inception every pass (`ingest_splits`,
      before the divergence check) and records each leg as a
      `position_adjustments` row of kind `KIND_SPLIT`, signed as given:
      `net_position` moves by exactly what the broker's position moved.
- [x] FIFO applies a split's legs together: each open lot's size times
      added/removed, its price divided by it, so cost and owner are kept and
      nothing is realized (`FillSource::Split`). Mapped before, a REMOVE leg
      would have been a zero-price sale.
- [x] Tests: golden on the captured page; FIFO forward and reverse splits,
      leg order, lot owners, account-wide P&L; Postgres: AMTD's fills and
      legs give `net_position` 0.166666667 and FIFO split legs; the reconcile
      tick walks splits from inception and writes both legs once. Mutations
      (splits mapped as fees, FIFO ignoring legs, the walk unwired) each fail
      a test.
- [x] Paper host, 2026-10-20 (`e0215b5`): core-api's first pass logged
      "recorded split leg" for both AMTD.US legs (-10, 0.166666667) and
      "split ingest wrote rows" (2 of 2), and no pass since has logged
      "ledger disagrees with broker truth"; 14 of 14 passes had before the
      deploy. Record: `docs/verification/2026-10-20-f43-split-ledger.md`.

### The committee that never passes an idea, `F-44` (operator request 2026-10-20: "do both, start with the replay tomorrow")

Since 2026-10-04 every completed committee run has ended at the research
manager with `no_trade` (`docs/verification/2026-10-20-idea-committee-census.md`).
The operator chose both fixes, in order: first recalibrate the manager,
judged by a dry run on the stored runs before any live prompt changes; then
change what idea-scout hands the committee, as its own PR.

- [x] Replay tool: `ideas::replay` rebuilds what the manager read on a stored
      run (the brief's header plus the stored analysts' and debate's outputs,
      assembled as `committee::run` assembles them), flags a run whose
      outputs were cut to the transcript limit as inexact, and takes the
      session's macro note for a run that reused it. `committee::decide`
      runs steps 3 to 5 alone, and `run` calls it, so the replay and the
      live committee send the same requests.
- [x] `idea_replay` (agent-runner's second binary, in its image): replays
      every completed run under a candidate prompt set and judges each idea
      with `worker::runner_gate` (the same `check_idea` core-api runs). Dry
      run: a read-only session, SELECTs only, and no claim or report. Spend
      is capped per run and in total (`REPLAY_CAP_USD`), and the total can
      never be exceeded.
- [x] Tests: the rebuilt input equals what the manager was sent, and
      `decide` alone sends what the full committee sends; golden on two real
      stored runs (SAIQ with its own macro turn, GM reusing the session's;
      `services/agent-runner/tests/fixtures/PROVENANCE.md`). Swapping two
      reports or preferring the session's macro note over the run's own each
      fails a test.
- [x] Candidate prompt: `prompts/candidates/f44/idea_research_manager.md`. It
      has no default to no trade; it plans an entry zone within 5% instead
      of chasing; and it leaves the filtering to the risk manager and the
      gate. A subdirectory is never deployed (the ConfigMap takes top-level
      files only).
- [x] paper-run harness: a scenario that declares `# paper-run-image:
      agent-runner` runs in the deployed agent-runner image, with no broker
      key and no core-api token: only agent-runner's ConfigMaps, PGPASSWORD,
      ANTHROPIC_API_KEY (the one key allowed in that mode), the live prompts
      and a candidate set. `f44-replay` is that run.
- [x] Paper host, 2026-10-21 (`f9fb872`, paper-run run 39662299077): all 125
      completed runs replayed for $9.24. Under the live prompt the sampled 25
      repeat their stored `no_trade`. Under the candidate:
      - 109 reach the trader and the risk manager;
      - the risk manager approves 50 and rejects 52, mostly on stops too
        close for the stock's ATR;
      - all 50 approved ideas pass the gate.

      10 replies were cut at their token limit (manager 4, risk manager 6).
      Record: `docs/verification/2026-10-21-f44-replay.md`. Reported to the
      operator; the live prompt is unchanged.
- [x] Live (operator 2026-10-22: "raise the limits and switch the manager
      live"): `prompts/idea_research_manager.md` is the replayed candidate
      (sha256 `1855ed76…`), and the limits rise from 800 (1024 after the
      frontier floor) to 2048 for the manager and from 1500 to 4096 for the
      risk manager.
- [x] Prompt caching on committee runs (operator 2026-10-22). The bull,
      bear, manager and risk manager share `prompts/idea_committee.md` as
      their system prompt. They read the case file as cached blocks (the
      header and reports, then the bull case, then the bear case), and get
      their own instructions after it as a system message. So each reads
      what the one before it wrote to the cache. The analysts and the
      trader are sent as before.
      - The llm crate's `Message` takes a breakpoint, and `Usage` reports
        cache writes and reads. The Anthropic provider sends `cache_control`
        blocks and mid-conversation system messages. A model that rejects
        those messages (400) gets them folded into its system prompt instead,
        learned per model like `temperature`.
      - Metering and the per-run cap price cache writes and reads
        (`LLM_PRICE_*_CACHE_{WRITE,READ}_PER_1K`; derived 1.25x and 0.1x of
        input when unset). The worst case reserves input at the dearer
        cache-write price.
      - Transcripts record `cache_write_tokens` and `cache_read_tokens`.
      - Tests: the wire format, the usage, the pricing and the cap; the four
        roles share a byte-identical cached prefix, and the others are
        unchanged. Mutations (no `cache_control`, an unpriced write, the
        bear's blocks reordered, the case file uncached) each fail a test.
- [x] Paper host, 2026-10-22 (`408f9b8`, paper-run run 39806077435):
      `f44-replay` under the live prompts on 51 runs since 10-14 ($3.53).
      - Decisions: 29 approved, all gate Pass; 0 replies cut; the manager
        decided as the candidate replay did on 46 of 51.
      - Every risk-manager call read the cache, and metering matched to the
        cent.
      - The fault it found: a breakpoint on the turn's last block is not
        read by a later request that adds a block after it, so the risk
        manager re-wrote the bear case.
      Record: `docs/verification/2026-10-22-f44-live-caching.md`.
- [x] Fix: the case file ends on an uncached block (`CASE_END`) for every
      role that adds nothing after it. A test holds the invariant, and
      removing the block fails it.
- [x] Live, 2026-10-22 21:58Z to 22:08Z (operator's Analyze, `408f9b8`):
      the committee's first approvals. NVDA, SOXL and MU short, each gate
      Pass; SOXS rejected by the risk manager. Their transcripts show the
      cache fault live: the bear read nothing the bull cached.
- [x] Paper host, after the fix (`6bc5c59`, paper-run run 39863753317): the
      risk manager read the whole case file and wrote none of it (runs 110
      and 111: 2,190 of 2,190 and 2,415 of 2,415 tokens). The other 4 runs
      failed: Anthropic credit balance too low.
- [ ] A live run after the fix records reads on the bear, the manager and
      the risk manager. Needs Anthropic credit.
- [x] idea-scout: rank swing setups rather than top movers, and leave out
      corporate-action repricings, non-shortable names as shorts and sub-$5
      frenzies (with #235). Design 2026-10-23, from a three-design panel:
      `docs/superpowers/specs/2026-10-23-f44d-scout-swing-funnel-design.md`.
      A second funnel, `swing_v1`, behind `IDEA_SCAN_FUNNEL` (default
      `movers`): stage 1 keeps liquid shares by dollar volume with the
      four exclusions; stage 2 admits named setups (trend pullback, base
      break, climax reversal, each with a short) only when their level,
      stop and reward to risk meet the manager's and the gate's limits.
      Judged by an LLM-free dry run of both funnels over past sessions
      before the paper host uses it. Slices, each its own PR:
  - [x] 0. Probes: `ca-types`, `ca-ahead` (corporate actions, every
        type, named cases, announced ahead), `bars-many` (multi-symbol
        bars, three pages); `ideas-census.sh` onto main. Seven frames,
        each matched to the sha256 its run printed, are golden fixtures
        in `crates/context-sources` (provenance there). Found: the feed
        selects by processing date, which lags by up to 22 days; it lists
        announced splits, spin-offs and removals ahead but never a merger;
        no redemption in 2026 so far. The spec took all three.
  - [x] 1. Sources and vocabulary, no behaviour change: bars with
        `until`, the asset list's shortability, the corporate-actions
        source, the drop reasons, the drops ledger, a byte-for-byte
        snapshot of today's funnel. The snapshot came first, from main's
        code, and stays byte-identical. The review found that a listed
        reverse split can rename (VTAK to VJET) and the SDK's model drops
        the new ticker; Alpaca lists no name change for it either, so it
        is a recorded gap until the SDK carries `new_symbol`.
  - [x] 2. The swing funnel behind the switch (default `movers`):
        `swing_v1` behind `IDEA_SCAN_FUNNEL`, base `movers`; the movers
        output gains only `rank_facts.funnel`, its snapshot still pinned
        byte for byte. Same-symbol mergers skipped (operator, 2026-10-23).
        Reviewed (six lenses, two skeptics each); the review's fixes landed,
        among them a missing facts hash or an empty asset list now counting
        as down rather than as an answer.
  - [x] 3. `idea_scan_dryrun` through a new harness mode; the record
        against pre-registered criteria G0–G4. Lands in two parts, since the
        harness runs only the deployed image.
        - [x] The tool (both funnels on past sessions, bounded at each
              session; movers rebuilt from the session's grouped bars; no
              quotes; news, corporate actions and later splits as of the scan
              morning; `--twice` from each scan's own recorded answers),
              `compare`, the harness's `idea-scout` mode (idea-scout's
              ConfigMaps and exactly its four vendor data keys), and
              `f44d-scan-dryrun` with G0–G4 in its header before any run.
              Reviewed (six lenses, two skeptics each); the review's fixes
              landed, among them G1 judging each limit up to the 6-dp
              rounding of the recorded facts. Found on the way: `F-45`, the
              live news check pages one request per article.
        - [x] The run on the paper host, 2026-10-24 (paper-run runs
              40096068759 and 40097413652, read-only): **go-live not
              allowed.** G0 fails, 2 of 12 movers sessions reproduced. On 6
              misses a posted name sits below the replay's 15-deep walk,
              likely unseen live drops (spread or held). On 4 the inputs
              differ (the rebuilt movers on 2, PSKY, SKYD), so no deeper walk
              reaches the registered 10. The rebuilt movers agree on 72 of 74
              scheduled-post flags. G1 and G2 pass. G3's yield failed at
              the defaults, five candidates on 2 of 12 sessions, held back by
              the per-family quota. The registered loosening's step 2
              (`IDEA_SWING_SHORTLIST` 500, `IDEA_SWING_MAX_PER_SETUP` 3)
              passes, with five on all 12, and the threshold commit makes
              those the defaults. G4, never gated: the pullback family hit
              its target first on 0 of 32. Record:
              `docs/verification/2026-10-24-f44d-scan-dryrun.md`. Found:
              `F-46`, the movers funnel posted SKYD's spin-off ex-date as a
              +52% move (it was −24%). G0's way forward is the operator's
              call.
  - [x] 4. Go-live on devbox; five live sessions against the live gate;
        the live record. Operator decision 2026-10-24, "option 2, breakout
        setups only": G0 is overridden (DECISIONS 21's addendum) and only
        the breakout family is armed, at 5 per family so a scan still posts
        up to 5 (at 3, G3's yield clause cannot pass).
        - [x] The devbox lines (`IDEA_SCAN_FUNNEL=swing`,
              `IDEA_SWING_SETUPS=base_break,base_breakdown`,
              `IDEA_SWING_MAX_PER_SETUP=5`), the runbook's two funnels and
              live gate, and the DECISIONS 21 addendum. The setting was
              replayed first, read-only: at 3 per family
              (`f44d-scan-dryrun-breakout`, paper-run run 40133403178), then
              at 5 (`f44d-scan-dryrun-breakout5`, run 40135411849):
              - G1–G3 pass at 5 (70 candidates over 16 sessions; 5 on 8 of
                the 12 census sessions). At 3 the yield clause cannot pass;
              - every session has at least 1;
              - 47 of the 70 are shorts;
              - G4: 25.0% long, 28.6% short, inside the movers sets' bands.

              Recorded as a section of the dry-run record.
        - [x] Five live scan days, 2026-10-26 to 2026-10-30, against the
              live gate (a day the scout skipped for the pause, or a scan
              day whose idea expired unjudged after the pause held it, moves
              the window later; see the runbook). The committee needs
              Anthropic credit: the 10-23 scan's four runs failed on the
              balance.
              **Day 1 (10-26) ran on the capped calendar (F-47)**: the fix
              deployed at 14:01Z, after the 08:30 ET scan. AMT (reports 10-27)
              would have been dropped by the blackout, and HWM (10-29) read
              "earnings unknown"
              (`docs/verification/2026-10-26-f47-calendar-fix.md`). **Day 1
              counts** (operator decision 2026-11-02: "count day 1"); the
              live record notes its capped calendar.
              **The pause held 10-27 and 10-28** (paused 10-26 14:44Z,
              resumed 10-28 16:58Z): neither counts, and the window runs on
              from 10-29. The week's trades from the 10-26 ideas:
              `docs/verification/2026-10-30-week-idea-trades.md` (two fills,
              both shorts stopped, −$73.53).
              **From the deploy of DECISIONS 27 (reported earnings), the
              funnel's blackout skips reports already out**: from the 10-29
              scan on. **The change stays in for the rest of the gate**
              (operator decision 2026-11-02: "keep the earnings change");
              the live record says so. **The five days: 10-26, 10-29,
              10-30, 11-02, 11-03. The gate passed:** 24 of 25 scan ideas
              approved, no clause broken.
        - [x] The live record, `docs/verification/2026-11-03-f44d-scan-live.md`
              (written 2026-12-11 from devbox-diagnostics run 48805553817);
              F-44's box above; a #235 comment.

### Reported earnings are a past catalyst, not upcoming risk (operator request 2026-10-28: "if it's issued read the sentiment and allow the trade")

DECISIONS 27. A SOFI idea was flagged "earnings in 0 days" all of 10-27 for
a report issued before that day's open.
- [x] Code: `EarningsEvent::issued_at` and the calendar's actuals
      (context-sources); Massive's per-ticker sentiment label on each
      article; the blackout and `earnings_in_days` skip reports already
      out; the context's lookback (`IDEA_EARNINGS_LOOKBACK_DAYS`, 5), the
      report's surprise and the label counts since it
      (`IDEA_REPORT_NEWS_LIMIT`, 20); `earnings_reported_days_ago`
      (migration 0030); the gate's `EarningsReported` flag in place of
      `EarningsUnknown`; the committee's "Last earnings" line; the idea
      page's "Last earnings (already out)".
- [x] Paper host: the operator's Analyze of SOFI (reported 10-27 before the
      open) carries `EarningsReported { days_ago: 1 }`, the +5.8% EPS and
      +7.1% revenue surprise, and 3 positive, 1 neutral, 0 negative labels
      on 4 articles since; the committee's rationale quotes the surprise
      (`docs/verification/2026-10-28-reported-earnings.md`).

### ETF look-through: the committee reads an ETF's holdings (operator request 2026-10-24: "scan the underlying companies in the etf for earnings and sentiment")

Design: `docs/superpowers/specs/2026-10-24-etf-lookthrough-design.md`.
- **What it does:** for an ETF idea, deterministic code in idea-scout looks
  up the fund's holdings and pulls their earnings dates from the calendar it
  already fetches. It also gives the committee the fund's identity, its
  leverage and the decay from the daily reset, plus the holdings' vendor
  sentiment counts and breadth.
- **The gate:** it flags a holding that reports inside the hold, instead of
  `EarningsUnknown` on every ETF.
- **The source:** an admin setting, `ishares`, `massive` or `off` (operator:
  "an admin ui to just set if it should use massive or ishares").
- **Prompted by** "Next earnings date unknown." on a SOXL committee run.

- [x] S0. Holdings probe on the paper host (paper-run run 40140074720, read-only): Massive's
      ETF Global answers 403 on this plan; iShares' `latest-holdings.csv` for
      SOXX parses (34 rows, 30 of them equities at 99.96% of weight; weights
      are percent strings summing to 100.00; holdings as of Thursday 10-22, one
      session behind the last close); leverage cannot be read from the broker's name or
      margins. Seven captured frames are fixtures. Record:
      `docs/verification/2026-10-24-etf-holdings-probe.md`.
- [x] S1. Calendar probe: `idea_scan_dryrun calendar` and `etf-calendar-probe.sh`
      (paper-run run 40211726793, read-only). **Finnhub caps a request at
      1,500 rows, latest dates first**, so a window in earnings season loses
      its earliest dates. That includes the scout's own 14-day lookahead, so
      the scan's blackout and the gate's earnings flag were reading a short
      calendar. Fixed on this branch: the adapter splits a full page until
      every window is under the cap (BACKLOG F-47). A past window under the
      cap comes back whole. TSM, ASML and four other foreign listings
      (9.29% of SOXX) are not in the calendar; ARM and TSEM are. Record:
      `docs/verification/2026-10-25-etf-calendar-probe.md`.
      - [x] Rerun `etf-calendar-probe` once the split deploys (paper-run
            run 40335980190, 2026-10-26): the 30-day window lists 4,212
            rows, and loses nothing to its halves. Record:
            `docs/verification/2026-10-26-f47-calendar-fix.md`.
- [ ] S2. Fund identity, leverage registry (`contracts/registry/funds.yaml`), decay (dark).
- [ ] S3. Holdings (iShares and Massive adapters behind the setting) and holding earnings (dark).
- [ ] S4. Vendor sentiment counts and breadth (dark).
- [ ] S5. Typed gate flags, the idea page's holdings table, and the admin source setting with each source's status (`etf_holdings_source`, a key in the DECISIONS 26 settings store; the look-through's own migration is 0031; 0030 is the reported-earnings fact).
- [ ] S6. Judged by `idea_replay` against pre-registered gates, then switched on for devbox.
- [ ] S7. Optional: paraphrased top-holding headlines.

### Pause the daily idea scan from the UI (operator request 2026-10-24: "an admin toggle to turn off the daily analysis of the scanner/ideas")

Design: `docs/superpowers/specs/2026-10-24-idea-scan-pause-design.md`
(DECISIONS 26).
- **The switch:** admins set "Daily idea scan" to on or paused on `/ideas`.
- **While paused:**
  - idea-scout runs no scheduled scan;
  - core-api refuses scan candidates and holds unanalysed scan ideas from the
    committee and from context gathering;
  - the operator's Analyze requests still run.
- **What stays:** env still arms the services; the setting only pauses them.
- **The settings store:** core-api's `admin_settings`, with history. It is
  generic, so the ETF look-through's holdings source reuses it.

- [x] Settings store and routes in core-api, the ideas changes, idea-scout's
      gate and report, the Ideas screen control and strip lines, DECISIONS 26
      and the runbook. Tested with unit tests and Postgres integration tests.
      A review's findings are fixed: a resume after the slot does not scan
      that day across a restart, and a scan that already ran wins over a
      later pause.
- [ ] On the paper host after deploy:
      - the scout's report carries `scan_paused: false`;
      - an admin pause shows on the strip within a tick, and the next
        weekday's slot does not scan;
      - an Analyze still completes while paused;
      - Resume.

### The operator's phone: Telegram, `telegram-bot` (operator request 2026-10-22: "design a telegram bot interface")

Design and alternatives: `docs/superpowers/specs/2026-10-22-telegram-bot-design.md`
(DECISIONS 25). A thin client of core-api on the operator's phone: alerts
first, then read-only commands, then, in a later slice and with the
operator's own token, actions. Nothing the bot does is a new order path.

- [x] Slice 1 scaffold (2026-10-23): `services/telegram-bot` on teloxide 0.17
      (rustls, long polling, one replica, `Recreate`). An alert poller over
      `/capabilities`, `/system/order-path`, `/feeds`, `/positions/protection`,
      pending submissions, `/strategies/drift`, both budgets, both worker
      reports and every service's `/readyz`, through a state machine that
      fires once, reminds, resolves and says "could not check". Commands
      `/status /positions /orders /account /ideas /budget /help`, every figure
      core-api's own. Gate: the operator's user id in a private chat; the bot
      leaves any group. Health-only unless `TELEGRAM_ENABLED` and every
      credential is set. 34 unit tests; clippy clean.
- [x] Design panel (2026-10-23, five independent designs judged on three
      lenses; spec section "Design panel"): the cheap, uncontested grafts
      are in. One operator id (`TELEGRAM_OPERATOR_USER_ID`, a list refused);
      the bearer slot named `CORE_API_TOKEN`; `allowed_updates` pinned and
      forwards dropped; `stale:equities`/`stale:crypto` from
      `/marketdata/feeds` against `/feeds` and `/market/session` (the
      reconnecting-socket case `feed:` cannot see); a 409 on `getUpdates`
      paged as a leaked-token signal; `/livez` as the liveness probe; a
      daily digest as the dead-man line; readyz probes joined, their names
      interned (a per-cycle `Box::leak` is gone); the egress proof runs a
      second pod under the bot's policy label. Contested points are the
      spec's open decisions.
- [x] Deployment: `telegram-secrets` (token and allowed id, this pod alone),
      `BOT_SERVICE_TOKEN` by secretKeyRef, `telegram-bot-egress` (namespace
      pods on 8080, DNS, NTP, Telegram's two published subnets on 443 and
      nothing else), `core-api-probe`, the CI "Telegram credentials" step,
      `check_overlay_policy.py` (devbox-only; actions false everywhere),
      `check_vendor_isolation.py` (no broker client, ever).
- [ ] Arm it on the paper host: a BotFather token and the operator's numeric
      user id into the `capybara-paper` environment, `TELEGRAM_ENABLED=true`
      in the devbox overlay (`docs/runbooks/telegram-bot.md`). Then the live
      check: the start-up line, one alert fired and resolved (disarm
      protection or stop a feed), each command answered, a stranger's
      message dropped, a group left. Record it under `docs/verification/`.
- [ ] Slice 2: the operator's own token (`operator_tokens`, `POST /auth/tokens`,
      a third `require_auth` branch, additive `submitted_via`), then `/close`
      and `/cancel` with inline confirmation, then the ticket flow. Each its
      own PR; `TELEGRAM_ACTIONS_ENABLED` stays false in the policy check
      until the first ships.
- [ ] Open decisions (spec, "Open decisions for the operator"): quiet hours
      and a daily digest; whether a flatten-all ever comes from the phone.

### Day-trading scanner, `F-39`, epic #224 (operator request 2026-10-17: "start work on the tickets for the scanner")

Eleven issues in dependency order (#225–#235); one small PR each. The epic's
order holds: `universe_facts` (#226) is the join table every later fact
source adds to.

- [x] #225 code: the scanner's universe leaves out warrants, units and
      rights, and the board publishes `dropped_non_equity`. The issue's
      proposed check, `is_equity_symbol`, is grammar only and accepts
      `CDIOW`, so the rule was chosen from Alpaca's own asset list instead
      (paper-run `assets-census`, 2026-10-17): the symbol's suffix (Nasdaq's
      fifth letter W/U/R, NYSE's `.WS`/`.U`/`.RT`) found 840 of 13,209, all
      warrants, units or rights; "warrant" in the name adds 11 and a
      trailing "right(s)" 1, with no share caught. "Units" and "right" in a
      name are NOT used: they name partnerships (ET, PAA, MNR) and ADSs (AMX).
      One known miss: ZKPU, a unit on a three-letter base, until #226's asset
      type. Tests read 18 captured asset objects; three mutations each fail
      them. The web-ui board shows the count beside "Unrankable".
- [x] #225 paper host: one pre-market pass (Monday 2026-10-19 from 04:00
      ET) logs about 850 left out, `scanned` falls by about that, and no
      warrant, unit or right is in the top 50. Verified 2026-10-19
      (`docs/verification/2026-10-19-scanner-premarket.md`): 851 left out,
      `scanned` 12,354 on all 200 pre-market passes, none in the regular
      board's top 50 (the pre-market board had expired before it was read). The scanner was not armed on
      the paper host when #225 deployed (`SCANNER_ENABLED` was set only in
      `local`). It is armed there from 2026-10-17 (operator: "arm the scanner
      and workers on the dev box"), together with the strategy factory.
- [x] #226 probe (paper-run `massive-reference`, 2026-10-17): the Massive
      plan serves the ticker list (13,255 active stocks, 14 pages in 13 s),
      ticker details (~0.19 s, with cap, shares and SIC) and the #228
      snapshot. 12,813 of Alpaca's 13,209 scannable symbols join by exact
      symbol. The 396 that do not are almost all NYSE preferreds and rights,
      which the vendors spell differently. Massive's type is a fact, not a
      verdict:
      - `UNIT` covers partnership units (MNR, $1.8B) as well as SPAC units
        (ZKPU); SIC 6770 marks the SPACs;
      - it types HAVAR (a right) and OIMAU (a unit) `CS`;
      - #225's rule agrees with it on 828 symbols and misses only ZKPU among
        the real non-equities.
      Six bodies kept as golden fixtures in `crates/context-sources`.
- [x] #226 code: `tools/universe-facts`, a weekday 20:15 ET CronJob (devbox
      on, base suspended). It runs after the extended close, so the day's bar
      is final; a run started mid-session stops its baseline at yesterday.
      - It writes `universe_facts` (marketdata DB, the consolidator's
        migration 0006) and the Redis hash `facts:universe` (RENAMEd into
        place, 5-day TTL).
      - Each row holds the type, market cap, share-class shares, SIC, cap
        tier, and ADV20 (NULL unless the symbol printed in all 20
        sessions).
      - A fact the vendor does not send is NULL, never zero. A details
        record from another market (`ET`'s OTC line) is not used.
      - Nothing is written unless every step got its data.
      - Goldens decode the captured bodies.
      - Units cover the cap bands, the baseline and the join, and four
        mutations each fail them.
      - A Postgres-gated test covers the write.
      - Runbook: `docs/runbooks/universe-facts.md`.
- [x] #226 paper host: the deploy's first run (or the 20:15 ET slot) writes
      ≥ 12k rows with `as_of` = the last session; verification record under
      `docs/verification/`. Done 2026-10-17 16:14Z, on the Job's retry:
      13,209 rows, `as_of` 2026-10-16 on every row, `facts:universe` 13,209
      fields (`docs/verification/2026-10-17-universe-facts-first-run.md`).
      378 NYSE preferreds get no vendor facts (Massive spells them
      differently; BACKLOG `F-39`).
      - First run (2026-10-17, `a1adda7`) did all of its reading: 13,209
        symbols, a 20-session baseline to `as_of` 2026-10-16, and 12,831
        details calls with none failing. It then failed at the write:
        `relation "universe_facts" does not exist`. The host's cached image
        build had reused a consolidator binary from before migration 0006:
        `sqlx::migrate!` embeds the files at compile time and cargo did not
        rebuild for a new one.
      - [x] Fix: a build.rs in every `migrate!` caller (consolidator,
        core-api, bank-sync, backfill, universe-facts) tracks its migrations
        directory, and `scripts/check_migration_rebuilds.py` (CI) fails a
        caller without one. Reproduced locally: a new migration file left the
        consolidator `Fresh` before the build.rs and `Dirty` after it.
        Diagnostics now prints every attempt of a CronJob run.
      - That fix deployed at 16:02:56Z while the Job's retry was still
        reading; the rebuilt consolidator applied 0006 at its start, and the
        retry wrote at 16:14:26Z.
- [x] #227 probe (paper-run `scanner-windows`, 2026-10-17, read-only, on
      Friday's data):
      - after the close, the snapshot's `dailyBar.c` is the official closing
        print (AAPL 343.46, the 16:00:00 closing cross; its last after-hours
        trade was 342.62), so the change since the close reads from the
        snapshot;
      - `dailyBar.v` is the whole 04:00–20:00 day, NOT the regular session
        the issue assumed (SOXL 115,276,660 by the daily bar and by the sum
        of its minute bars), so no window's volume comes from it;
      - Alpaca's bars stamp the closing auction 16:00:00, in the first
        after-hours bar (TSLA 3.5M of 4.6M "after-hours" shares);
      - `/v2/calendar` carries early closes (`close` 13:00, `session_close`
        1700 on 11-27 and 12-24);
      - half-hour bars from 09:30 line up and match the minute bars exactly.
      Four bodies kept as fixtures in `services/scanner/tests/fixtures`.
- [x] #227 code: `should_scan` returns a `Window` (pre-market, regular,
      after-hours) from the calendar's own hours for the day, so an early
      close moves the after-hours window to 13:00–17:00.
      - Each window publishes under its own key
        (`scan:{premarket,regular,afterhours}:latest`); core-api serves
        `GET /scanner/{window}` (404 for any other name).
      - Rows gain `session_close` and `chg_vs_close_pct`, after-hours only
        (during the session `dailyBar.c` is the running price). The
        after-hours board ranks by the change; `gap_pct` keeps yesterday's
        close on every board.
      - `premkt_vol` is now `window_vol`: bars since the window opened, from
        16:01 after hours so the closing auction is not counted.
      - The web-ui screen has a tab per window, with Close and Chg columns
        after hours, and warns per window when a board should be publishing.
      - Units cover the 09:30 and 16:00 edges, a holiday, early closes and
        DST. Goldens read the captured calendar and the after-close snapshot
        (AAPL −0.2446% hand-checked). Nine mutations each fail them.
- [x] #227 paper host: one regular pass and one after-hours pass publish
      their boards, and one after-hours row's `chg_vs_close_pct` is
      hand-checked against the vendor's own after-hours print.
      - 2026-10-19: pre-market (200 passes) and regular (13:46Z, 300 ranked)
        published; after hours is still to read. The regular board's top
        five were reverse splits ranked on unadjusted closes (BACKLOG F-41).
      - 2026-10-19 16:21Z: F-41 fixed by #274 and verified on the host. The
        regular board ranks today's splits on today's share basis, tagged
        (`docs/verification/2026-10-19-f41-split-board.md`).
      - 2026-10-19 20:49Z: the after-hours board published (300 ranked).
        SXTC, NWGL and NCPL's changes recompute to four places from `last`
        and the official closing cross Alpaca stamps 20:00:00Z
        (`docs/verification/2026-10-19-scanner-windows.md`). Its volume
        column was missing until 16:30 ET: BACKLOG F-42, below.
- [x] F-42 code: the after-hours board's volume no longer fails before
      16:30 ET. `volume_spans` leaves out a span that has not started;
      Alpaca refused the half-hour span from 16:30 with a 400 "end should not
      be before start" (probe `ah-vol`, 2026-10-19), and that one refusal
      failed the whole volume read. A unit covers 16:00, 16:01, 16:29 and
      16:30, and fails without the filter.
- [x] F-42 paper host, 2026-10-20 (`e0215b5`): all 27 after-hours passes
      from 20:00:36Z to 20:29:50Z published (300 ranked) with no "window
      volumes unavailable" warning, which is the only path to a board without
      volumes. On 10-19 all 26 had it. At 16:39 ET the top 10 carry
      `window_vol` (`docs/verification/2026-10-19-scanner-windows.md`, "F-42
      on the host").
- [ ] #228 Massive all-tickers snapshot as the whole-universe fact source.
      - Measured 2026-10-19 09:21 ET: every ticker's newest `min` bar was
        16.3 minutes old (Alpaca's SIP trades seconds old), so on this plan
        the snapshot is 15-minute delayed and cannot feed a live board.
      - Measured again after hours, 2026-10-19 16:49 ET: the newest `min`
        bar of any of 13,285 tickers was 16.4 minutes old, and no ticker
        carries `lastTrade` or `lastQuote`. The same delay in every window
        (`docs/verification/2026-10-19-scanner-windows.md`).
      - Real time needs Massive's Stocks Advanced plan ($199/month on
        massive.com/pricing, 2026-10-19). The key reads as Starter ($29/month:
        15-minute delayed, snapshots, no trades or quotes, hence no
        `lastTrade`). Developer ($79/month) adds trades but is still delayed.
        Not yet known on Advanced: whether `day` carries the pre-market and
        after-hours volume, which is #228's point (on Starter it was all
        zeros at 09:21 ET). The operator chose (2026-10-19) to build it now,
        off behind a flag, until the plan is upgraded.
- [x] #228 code, off everywhere: `SCANNER_MASSIVE_SNAPSHOT=true` makes each
      pass read Massive's whole-market snapshot (`services/scanner/src/
      massive.rs`) when its newest trade is under
      `SCANNER_MASSIVE_MAX_AGE_SECS` (120) old, with Alpaca's batches for any
      symbol it does not name. Otherwise the pass reads Alpaca as today, and
      counts the refusal (`scanner_massive_refused_total`). Each board says
      which (`facts_source`). The overlays set it `false`.
      - Measured first (`docs/verification/2026-10-19-massive-snapshot.md`):
        after the close `day.c` and `prevDay.c` equal Alpaca's daily bars on
        five symbols. `prevDay` is split-adjusted (AMTD 29.874 = 0.4979 × 60),
        so a Massive row is tagged with today's split, never rescaled
        (`rank::apply_splits`).
      - Goldens on three captured Starter bodies (pre-market, after close,
        a split ex-date); units for the real-time check, the mapping and the
        splits. Six mutations each fail them.
- [ ] #228 arming, after upgrading to Stocks Advanced:
      1. paper-run `massive-snapshot` in each window: most tickers carry
         `lastTrade`, the newest under a minute old. Keep one body as a
         fixture, with a golden for `lastTrade` and `lastQuote`.
      2. Before the open, `min.av` against Alpaca's pre-market volume for
         the same symbols. If they match, every row can carry a pre-market
         volume, which is what #228 was for.
      3. `SCANNER_MASSIVE_SNAPSHOT=true` in devbox. Read the scanner's log
         for `facts_source=massive`, and compare a board row for row with an
         Alpaca pass in the same minute.
- [x] #229 code (operator 2026-12-07, "do b"): `ScanSpec` v0.1
      (`contracts/schemas/scan_spec_v0.1.schema.json`, CI-validated
      presets under `contracts/scans/`, parsed strictly and evaluated in
      `contracts::scan`). Six presets: top movers, gappers up and down,
      volume surge, mid and large caps moving, halted. The scanner now
      enriches every rankable row (universe facts and halts for the whole
      universe), reads window volume for at most 1,500 symbols a pass (the
      default board's, then each volume-reading spec's leading candidates,
      300 a request), and publishes one bounded board per spec and window
      (`scan:<window>:spec:<name>`) with its matched and unmeasured counts;
      a predicate on an unknown value excludes and counts the row. core-api
      serves `GET /scanner/specs` and `GET /scanner/{window}/{spec}`
      (pass-through, 404 unless both are known); the screen gets a row of
      screens above the filter bar. Specs saved from the page: not yet.
- [ ] #229 paper host: a regular pass publishes every spec board, and one
      spec's rows and counts are checked against the default board by hand.
- [ ] #229 `ScanSpec`: named, versioned presets published as bounded boards.
- [x] #230 code: a scanner row pre-fills the order ticket (`SYM.US`).
      - Each row of a board gets Buy and Sell links to
        `/trading/scan/{symbol}/{side}/{limit}`. A symbol the ticket cannot
        name as a US stock (a crypto pair's, or one outside the order path's
        grammar) shows "—" with the reason instead.
      - The trading screen checks the link (`order::from_scan`), then fills a
        day limit at the row's last price. The price goes onto the tick,
        never worse for the side: a sub-penny print would be refused at
        Alpaca (`42210000`). Size, protection and extended hours are left
        as on a new ticket.
      - Nothing is sent. The operator reviews and submits as with any
        order, and core-api's gates run as usual.
      - Units cover the fill, registry and `SYM.US` ids, share classes,
        refusals and the tick. Five mutations each fail them.
- [ ] #230 paper host, regular hours: fill the ticket from a scanner row
      (cold load of the link included), choose a size and a bracket, submit
      it, see the order and its legs at Alpaca, then flatten to 0/0.
      Verification record under `docs/verification/`.
- [x] #231 stage 1 code: every shown row carries `adv20` (from the
      `facts:universe` hash #226 writes, one HMGET for the shown rows) and
      `vol_x_adv20` = `window_vol` ÷ `adv20`. It is unknown when either side
      is, and refused against a zero ADV20. The document carries
      `facts_as_of`. The web-ui shows "Vol / ADV20" with a header that says
      it is not relative volume and how old its base is.
      - A failed or empty facts read costs the column, not the board.
      - universe-facts' tests parse their own written value with the
        scanner's reader and pin the key.
      - A Redis-gated test (`FACTS_TEST_REDIS`) round-trips the hash.
      - Five mutations each fail the tests.
- [x] #231 stage 1 paper host: one row's `vol_x_adv20` hand-checked as its
      published `window_vol` ÷ the `adv20` in `universe_facts`. Verified
      2026-10-19 on four regular-board rows to four places (SLN 7.5312, FUFU
      35.9935, AAME 144.1708, IRON 1.667), `facts_as_of` 2026-10-16.
- [ ] #231 stage 2: time-of-day RVOL from a per-symbol cumulative-volume
      curve (the only figure that may be labelled RVOL).
- [x] Filter bar (operator 2026-12-07, after the Signal8 review): the
      scanner screen gains one-click filters for direction (up, down,
      both), minimum move (2/5/10/20/50%), cap bands (nano to large,
      several at once), window dollar volume ($100K/$1M/$10M) and sector,
      over the published top rows. Rows gain `dollar_vol` (window volume ×
      last, an estimate), `market_cap_usd`, `cap_tier` (from
      `universe_facts`) and `sector`, mapped from the SIC code by our own
      range table onto the eleven market sectors (the SEC's office grouping
      files semiconductors under Manufacturing, so it is not used). A cap
      or sector filter hides rows whose fact is unknown and the board
      counts them; the volume filters fail open as before.
- [ ] Filter bar, paper host: the regular board shows the new columns and
      a cap and sector filter narrows it, checked on the page.
- [x] F-50 option B code (operator 2026-12-08: "go with b"): universe-facts
      reads no Massive. Type from Nasdaq Trader's symbol directory, share
      count (cover page, else weighted basic) and SIC from SEC EDGAR, ADV20
      and closes from Alpaca's daily bars; cap = shares × close for common
      lines only. `SEC_USER_AGENT` (the operator's contact) reaches the host
      through trading-secrets (#368). Golden: the directory, two SEC frames
      and four submissions captured 2026-12-08.
- [x] F-50 option B, golden: SEC's `company_tickers_exchange.json` captured
      with the operator's `SEC_USER_AGENT` (www.sec.gov refuses a generic
      client): paper-run run 48159586564, 10,341 rows.
- [x] F-50 option B, paper host: a run writes `universe_facts` and
      `facts:universe` with caps, SICs and ADV20; the scanner's cap and
      sector filters and the big-caps-moving and volume-surge screens read
      them again.
      Done 2026-12-09: `docs/verification/2026-12-09-universe-facts-free-sources.md`
      (with_cap 4,091 vs Massive's 5,887; META/GLD/BWA typed from the next
      run, #372).
- [ ] #232 EDGAR facts: dilution, delist watch, distress, recent filings.
- [x] #233 code: the scanner reads Nasdaq Trader's public halts RSS each
      pass (`SCANNER_HALTS_URL`, devbox only) and puts the latest halt on a
      row (`halted` while no resumption has passed, shown however old;
      `resumed` only on the day it halted or resumed), with the day's halt
      count; the document carries `halts_read_at_ns` (null when off or
      unread, so no halt means "not checked") and `halted_now`. The screen
      shows a Halt column (`HALTED 10:10 T1`, `RES LUDP ×2`, the code's
      meaning in the tooltip) and a Halts filter (any, halted now, halted
      today). Golden: 51 items of the 2026-12-08 01:03Z/01:05Z reads.
- [ ] #233 paper host: during a session, a row's halt matches the feed and
      the "Halts read" line shows.
- [ ] #233 Trading halts feed; halted/resumed state per row. Source
      (DECISIONS 46): Nasdaq Trader's public halts RSS, reachable from the
      paper host (2026-12-07, 209 halts); Alpaca's `statuses`/`lulds` only
      once feed-handlers' whole-market subscription is measured.
- [ ] #234 Short interest, float, days-to-cover, squeeze score. Source
      (DECISIONS 46): FINRA's short-interest data first, Massive's only if
      that cannot be read; float from Massive with the stale-float guard
      (FFAI 344M vs about 12.7M). Probe:
      `docs/verification/2026-12-07-scanner-data-probe.md`.
- [ ] #235 idea-scout reads `universe_facts` and the scanner boards (last).

### Strategies on any US stock, epic #254 (operator request 2026-10-17, DECISIONS 23)

The operator asked for a searchable instrument picker on the strategy page
and chose "bots trade any stock". Design approved 2026-10-17 as recommended:
`docs/superpowers/specs/2026-10-17-strategies-on-any-us-stock-design.md`.
One small PR per ticket, in order. After S4 the operator can author and
backtest on any stock; S5 and S6 make it tradable.

- [x] #255 S0: the factory picks the bar session from the spec, as the gate
      does; warm-up on no stored history says so at WARN. Merged 2026-10-18
      (`f972eb3`); on the paper host.
- [x] #256 S1: the `followed_equities` set (asset check, cap 20, unfollow
      only when nothing holds it) and `GET /universe/search`. Merged
      2026-10-18 (`b0c8cba`); on the paper host.
- [x] #257 S2 code: backfill, gap-stats and a loader cover the followed set.
      Merged 2026-10-18 (`4b82f31`); on the paper host.
      - Code (PR stacked on #263): `backfill --equities` and `gap-stats`
        cover the registry's equities then the followed set, read from the
        trading DB with the credentials the jobs already hold. A named
        `--instrument` outside the registry must be followed.
      - The `history-loader` CronJob (`backfill --load-followed`, every 10
        minutes, devbox only) claims up to 3 equities still missing their
        history, loads 3 years of SIP minutes and the gap statistic, and
        marks each `loaded`, or `none` again with the failure counted.
        Every `history_state` write is in `crates/followed-store`.
- [x] #257 S2 paper host, 2026-10-21: the operator's WORX brief followed
      WORX at 13:02:38Z, and the 13:10Z history-loader run loaded it
      (`history_state: loaded`; the 13:30Z run found nothing missing). Record:
      `docs/verification/2026-10-21-followed-equity-worx.md`.
- [x] #258 S3 code: briefs on followed equities (wait for history, never fail
      at $0), the gate's one-year history rule, activation held for
      non-registry instruments. Merged 2026-10-18 (`48168af`); on the paper
      host.
      - Code (PR stacked on #264): a brief takes `nvda` or `NVDA.US` and
        follows the stock in the transaction that queues it, under the
        followed set's lock (listing Tradable, unknown fails closed, the cap).
        The claim skips a brief whose followed stock is not `loaded`, and the
        list and detail say `waiting_for: history`.
      - The gate refuses a pass on under `PROMOTION_MIN_HISTORY_DAYS` of
        stored history (365 in base; 0 in code, whose 30-day window could
        never hold a year), and every verdict records `history_span`.
      - Activation of a version on a stock outside the registry is refused
        until `BOT_FOLLOWED_EQUITIES` (#261) is armed.
- [x] #258 S3 paper host, 2026-10-21: S4's end-to-end brief, below. The
      WORX brief waited for history, then the agents authored and registered
      `worx-us-e8ca` v1 ($0.13). The gate judged it and refused it on Sharpe
      (`SharpeBelowMin`): a verdict on the strategy, not on missing history
      (`docs/verification/2026-10-21-followed-equity-worx.md`).
- [x] #259 S4: the searchable picker. Paper host: a brief on a non-registry
      stock end to end. Done 2026-10-21 with the operator's WORX brief from
      `/factory` (S3 above). The picker's labels on the host were not
      observed.
      - Code (PR stacked on #265): the brief form's dropdown is a search box
        over `GET /universe/search`, settled 200 ms after typing. Each hit
        says what a brief on it will do (in the registry; followed, history
        loaded or loading; not followed, so the brief follows it and loads
        its history first). Text submitted without a pick resolves by the
        ticket's rule, and the line under the box names the instrument, or
        warns when no listed stock matches it. "No match" and "search
        unavailable" read differently. A queued brief waiting on its stock's
        history shows a WAITING FOR HISTORY chip.
      - Checked locally in headless Chromium on a cold load of `/factory`
        (2026-10-17, local core-api and Postgres, seeded stock list): hits
        and labels, keyboard pick, typed fallback, ambiguity, no match,
        the outage message and the chip. No broker here, so no brief was
        submitted; the paper-host run waits for a deploy.
- [ ] #260 S5: feed-handlers stream the followed set at runtime. Paper host:
      live bars for a followed equity; reconnect measured at the cap.
      - Code (PR stacked on #266):
        - feed-handlers polls `followed_equities` every 60 s and turns a change
          into `unsubscribe`/`subscribe` on the live SIP socket, with no
          reconnect. A reconnect subscribes the registry's equities, then the
          set. A failed read keeps the subscriptions it had, and the cap
          applies again.
        - The Alpaca normalizer resolves a followed symbol to its `SYM.US`
          id; anything else unknown is still dropped and counted.
        - The real captured IEX frames decode identically for a followed AAPL
          as for the registry's.
        - A reconnect's REST backfill takes followed symbols within a 10 s
          budget, after the registry's.
        - `GET /feeds` and the dashboard card list the followed ids.
      - 2026-10-21: feed-handlers subscribed WORX at 13:02:59Z, the poll
        after the follow, with no reconnect. Its stored live bars for
        13:31-13:37Z equal Alpaca's SIP bars on volume and trade count,
        7 of 7 minutes (`docs/verification/2026-10-21-followed-equity-worx.md`).
      - Still open: a reconnect measured with the set at its cap (20).
- [ ] #261 S6: bots open followed equities (`BOT_FOLLOWED_EQUITIES`, gap
      gate fails closed), the CLAUDE.md line. Live paper run: a bot on a
      non-registry stock opens one bracket-protected position, then 0/0.
      - Code done (PR stacked on S5): the service principal may open a
        `SYM.US` outside the registry only where `BOT_FOLLOWED_EQUITIES` is
        armed and the id is followed (one primary-key read in `place`; a
        failed read refuses). Operators keep decision 20's rule. A bot's
        entry on a followed equity with no known gap statistic is refused
        and counted (D2); reductions keep F-28. One reading of the flag also
        lifts S3's activation hold. Armed in devbox only, pinned by
        `check_overlay_policy.py`. Units, a proptest over the rule and five
        ITs on real Postgres.
      - Still open: the LIVE PAPER RUN, after a deploy and in a regular
        session. Follow a non-registry stock, load its history, brief it,
        get it approved, activate it; the bot opens one bracket-protected
        position, its legs are seen at Alpaca, and it closes to 0/0.

### Reserved strategy ids and per-worker models, `F-19` + `SB-3` (operator request 2026-10-14)

- [x] `F-19`: `register` refuses a spec id that is a static route under
      `/strategies/` (`RESERVED_STRATEGY_IDS`, today `drift`) with 422
      `reserved_id` and nothing stored. The router builds that route from the
      list, and a source test fails on any literal static segment there.
      Units and `strategy_registry_http_it`, each failing without its change.
- [x] `SB-3`: the LLM provider is built through the scoped reader, so
      `BRIEF_ANTHROPIC_MODEL_*` / `IDEA_ANTHROPIC_MODEL_*` (and the
      DeepSeek/Kimi equivalents) override the shared model ids per worker.
      Each worker's boot line names its models. Unset, as on devbox, nothing
      changes. `gate` units fail on the old construction.
- [x] Paper host (build `1a8501b`, deployed 21:08Z): both workers' boot
      lines name `claude-opus-5-5` / `claude-haiku-5-5` (factory on mock),
      and a service-token `POST /strategies` with id `drift` answered 422
      `reserved_id` with no candidate stored (run 38638286551). Record:
      `docs/verification/2026-10-14-f19-sb3-paper-host.md`.

### No unannounced market close (operator choice 2026-10-12)

The operator, on learning that an after-hours Close with no usable quote
queued a market order for the 09:30 open: "we don't really want market
orders". Chosen: refuse that close and send nothing; keep the overnight
close (no session to trade in) as a market order for the open, but say so.
The refusal is the operator's Close only: a service principal's exit with no
price still queues a market order for the open, because bot-runtime does not
retry a refused exit (a halt sends one exit per symbol, the interpreter stops
tracking a position it has exited, a crossover exit fires once), so refusing
it could lose the exit with no one watching (review, 2026-10-12). SIP is
available out of hours and devbox reads it, so on the paper host the refusal
is reached by a failed quote read (the SDK's three attempts, the first and two
retries, all failing) or by a non-SIP tape.

- [x] core-api: `close_position` prices an extended-session close after the
      instrument lock and BEFORE the position read and any pre-close cancel;
      with no reliable price (`no_quote`, `no_usable_touch`, `spread`) it
      answers `422` with violation `close_unpriced`, nothing written or
      cancelled, so the position keeps its broker-held stop. Counted as
      `close_refused_total{reason}`. Regular session, crypto and overnight
      are unchanged. Tests: `close_extended_it` (a failed read and the IEX
      stub are refused with nothing but quote reads; the SIP frame closes at
      a 335.52 extended limit; overnight is still a market order), the
      refusal tests failing with the old fallback.
- [x] web-ui: the Close confirm names the order this session sends (market
      in the regular session and for crypto; an extended-hours limit, or
      nothing, before and after it; a market order that waits for the open
      overnight). The screen re-reads `GET /market/session` on every arm.
- [x] Review fixes. (1) A same-key retry of a close is answered from its
      stored row before the close prices or cancels anything, by the rule
      `POST /orders` uses (`replay_answer`): a retry of a placed close was
      refused `close_unpriced` ("Nothing was sent") when its quote read
      failed, and, older, a retry while the close rested found the share
      reserved and cancelled the close it repeated. (2) A service
      principal's unpriced close queues a market order for the open
      (`unpriced_close`), as above. (3) A close that cancelled a resting
      order first re-reads its touch before sending (the paced calls age it
      by seconds); a re-read that prices nothing keeps the earlier price,
      never refusing once the stop is gone. (4) web-ui: the confirm describes
      no session while the arm's re-read is in flight (dioxus keeps the old
      value meanwhile) and drops a phase past its `phase_until` when the
      confirm is built, saying the session is unknown instead. Tests:
      `close_extended_it` (both same-key cases, the service close on the IEX
      stub, the reserved-share close re-reading after its cancel), each
      failing on the code before it; units for the principal rule, the
      re-read choice, `settled_session` and `current_phase`. Filed, not
      fixed: the extended limit can be priced from a stale quote, and the
      refusal writes no rejection row (BACKLOG `F-34`).
- [ ] Paper, after hours, with the F-31 item above: the Close confirm reads
      "extended-hours limit" and the close fills as one; then the same
      `POST /positions/{id}/close` resent with that close's
      `client_order_id` answers `200` with `duplicate: true` and the broker
      holds one order. Overnight (after 20:00 ET), arm a Close on an equity,
      read the "waits for the next regular open" wording, and disarm without
      confirming.

## Strategy briefs (decided 2026-10-09, DECISIONS 22)

The operator found no way to create a strategy ("there isn't really a
workflow to create strategies") and chose **brief → agents**, with live LLM
spend on the paper host under per-run and daily caps. The design is recorded
in the S17 plan (core-api `strategy_briefs` queue; agent-runner brief worker
on `BRIEF_LLM_*`; a `/factory` form and briefs list).

- [x] C1: `promotion::lineage` is shared with core-api; `contracts::brief_ops`
      (types, vocabularies, `check_new_brief`); a strategy-controller test
      pins the 51-character deployable lineage limit.
- [x] C2/C3: migration 0025, `briefs::{config, state, db, http, sweep,
      status}`, mounted in core-api; `briefs_http_it.rs` (9 Postgres ITs:
      roles, duplicates and lineage clashes, open/daily limits, the daily
      cap as a hard ceiling, version checks, core-api's own verdict,
      retries, the sweep, late reports, cancel).
- [x] C4/C5: agent-runner brief worker (claim, lease heartbeat, bars
      precheck, `run_one_brief` behind `BudgetedProvider`, checkpoint on
      register, report), its own status route, tests (stub-core-api units;
      `brief_worker_it.rs`: a brief authored, registered and judged by
      core-api's real gate; a brief without history failed at $0).
- [x] C6/C7: web-ui `/factory` New strategy form (admin only), briefs list
      with core-api's verdict, budget and worker lines. Browser-checked
      locally against core-api and a mock-provider brief worker: queue,
      duplicate returned, bad lineage held back, a no-history brief failed
      at $0, a mock run's turns recorded.
- [x] C8: base off; devbox armed with caps and prices;
      `check_overlay_policy.py` (off outside devbox; an armed overlay needs
      registry submission, caps and prices); deploy credentials; agent-runner
      gets `PGPASSWORD` for the gate window; `docs/runbooks/strategy-briefs.md`;
      BACKLOG `SB-1`..`SB-3`.
- [x] C9: crypto history for the gate (`backfill --crypto` in the gap-stats
      CronJob).
- [x] Review round on C1-C5 (14 confirmed findings, `8d823ef`).
- [x] C11: live check on the paper host: a brief authored, registered and
      judged by core-api, within its cap; activation untouched
      (`docs/verification/2026-10-09-s17-first-live-brief.md`: MSFT brief,
      v1 rejected by the gate, $0.0516 of $2, no orders).
- [ ] C11 remainder on the host: a brief cancelled while queued; a crypto
      brief failing `insufficient_history` at $0 before the first crypto
      backfill (20:40 ET); non-admin and service-token refusals. All
      covered by the ITs; not yet run on the host.
- [x] Review round on C6-C9 (13 confirmed findings, `e09b3fc`).

## SOXL desk (decided 2026-11-27/29, DECISIONS 28–45)

Design: `docs/superpowers/specs/2026-11-27-soxl-desk-design.md`. **D1 and D2
are built; nothing trades.** The design was reviewed against the code and
SOXL's price history on 2026-11-29 (DECISIONS 36–40), and the order below is
that review's: evidence, then a small first version, then everything else.
Task ids are labels, not an order: tasks added on 2026-11-29 took the next
free numbers (D2c, D14–D20). Tasks marked *blocked* wait on an open decision
in the design's "Open decisions" list — ask the operator, never pick a value.
One small PR per task, as everywhere else.

### Built

- [x] D0. Start confirmed by the operator 2026-11-29 ("go ahead and start
      coding it").
- [x] D1. Pure indicator crate `crates/indicators` (`rust_decimal`, no I/O,
      WASM-safe); `trade_idea::levels::atr` and `Ohlc` moved into it and
      re-exported at the old path, so trade-idea, core-api and idea-scout
      share one implementation; spec-engine takes the dependency in D2, when
      ATR exits arrive. Layout decided 2026-11-29: `indicators` plus
      a separate `market-mood` crate (created with D7). No `ta`/`yata`
      dev-dependency yet: their ATRs are `f64`, and the existing tests check
      Wilder's arithmetic by hand.
- [ ] D2. ATR-multiple stop, target and trailing exits, additive to the v0.2
      spec as an optional `exit.atr` block (in place like `side`, not a v0.3:
      one optional field did not justify a new version across 41 match
      sites). Each leg is the nearer of `multiple × ATR` and its percent twin;
      resolved once at entry and carried in `Intent::Enter::exit_override`, so
      bot-runtime's bracket and the backtester's fills use the levels the
      interpreter evaluates; ATR over a bounded `4 × period + 1` window; no
      entry until it is computable; promotion `risk_reward` is the worst case
      over any ATR. Schema, structs, example
      `examples/v0.2/atr-exits-aapl-trend.json`, tests in contracts,
      spec-engine, bot-runtime, backtester, promotion and web-ui. Specs
      without `exit.atr` decide and fill exactly as before. Design: the desk
      spec's "ATR exits as built". Code in; **not done until paper-verified**
      (it changes the bracket bot-runtime sends): an ATR spec's entry on the
      paper host must show its broker-held legs at the resolved levels, then
      the account left flat. The authoring session had no Alpaca credentials.
      The paper check runs with D15.
- [x] D10i. Factory reserved from SOXL/SOXS and its schedule emptied, SPY
      order-path brief added (DECISIONS 33). Remaining admin step: deactivate
      the SOXL/SOXS (and any other) strategy versions still active on the
      paper host.

### Monitoring, phase 1: the index watch (DECISIONS 44)

The desk is paused (the window study, D14, hit its stop rule). This is what
runs meanwhile: alerts only, nothing trades. It is the alerting half of D21
and of 43's news poll; D21's `block` and extended-hours exit, and D9's deep
analysis, stay where they are.

- [x] W1. `index-watch` (new batch job), core-api's `watch_*` tables and
      routes (migration 0031), agent-runner's triage worker, telegram-bot's
      watch feed and staleness alert, and web-ui's `/watch` page. Armed on
      the paper host only. Runbook: `docs/runbooks/index-watch.md`. Code in;
      Verified on the paper host 2026-11-30
      (`docs/verification/2026-11-30-index-watch-w1.md`): ticking, news
      triaged with its cost, an event on the board. The phone is W2. Found
      and fixed on the way: the triage worker stopped at boot on a prompt
      the deploy synced a minute later (#323).
- [x] W2. Arm telegram-bot on the paper host (`TELEGRAM_ENABLED=true` in
      the devbox overlay). *Blocked on the operator:* a BotFather token and
      the operator's numeric user id in the capybara-paper environment
      (`docs/runbooks/telegram-bot.md`). Until then events are on `/watch`
      only.
- [x] W3. Phase 2, *not started:* a frontier second opinion on a major item,
      and the 30-minute sweep of 42 over what the watch has seen.
      The sweep half became W5. The second opinion built 2026-12-03 as a
      take on each page (operator: "Review on page alerts"; migration 0039,
      core-api and agent-runner `watch/review.rs`, `prompts/watch_review.md`,
      the bot's `review:` feed). Ticks when a page's take reaches the phone
      from the paper host.
      **Done 2026-12-04:** six page takes on Opus 5.5 (~$0.05 each) for
      the open's gap pages, and the operator confirmed they reach the
      phone (2026-12-06).

The desk's features on the watch (DECISIONS 45, operator 2026-11-30):
recommendations to a notification area only, each graded against SOXL.

- [x] W4. Scores (direction, risk), the "why" line, news mood, the stance and
      its recommendations, grading at `1h`/`close`/`1d`/`5d`, the
      Notifications, Desk read and Track record panels on `/watch`.
      Pre-registration:
      `docs/verification/2026-11-30-recommendation-grading-preregistration.md`.
      Done when the paper host shows scores ticking and a graded
      recommendation.
- [x] W5. The 30-minute LLM sweep (supersedes W3's second half): risk level,
      action, thesis, evidence, invalidation and expiry from the watch's
      board, events, news and scores; its recommendations graded the same
      way.
      Built 2026-11-30 (DECISIONS 45, W5 note; migration 0034; core-api
      `watch/sweep.rs`, agent-runner `watch/sweep.rs`,
      `prompts/watch_sweep.md`; the LLM sweep panel on `/watch`). Done when
      the paper host shows a finished sweep and its first recommendation.
      **Done 2026-11-30:** sweep #1 on Haiku 5.5 ($0.0013), recommendation
      #3 (`docs/verification/2026-11-30-watch-sweep-w5.md`). Version 2 of
      the source (SOXL's row out of the snapshot; for/against relative to
      the action) followed the same day.
- [x] W6. The daily brief at 5:00am PT on `/watch`.
      Built 2026-11-30 (DECISIONS 45, W6 note; migration 0035; core-api
      `watch/morning.rs`, agent-runner `watch/morning.rs`,
      `prompts/watch_morning.md`; the Daily brief panel on `/watch`). A
      report with no call of its own. Done when the paper host shows a
      written brief. **Done 2026-11-30:** brief #1 on Opus 5.5 ($0.084)
      (`docs/verification/2026-11-30-watch-morning-w6.md`); its cut summary
      and SOXL figures fixed the same day.
- [ ] W7. Recommendations to Telegram (needs W2).
      Built 2026-11-30: telegram-bot's `rec:` feed, a cursor over
      `/watch/recommendations?after_id=` (added, oldest first), audible,
      labelled unvalidated, no price. Done when one reaches the phone.
      Deployed and its cursor verified 2026-12-01 (`docs/verification/
      2026-12-01-watch-telegram-batch.md`); no new recommendation has been
      issued since, so none has reached the phone yet.
- [x] W7a. The funds' flows and the stocks' short sales (DECISIONS 45,
      amended 2026-11-30): SOXS on the board, volume for both funds,
      FINRA's daily short-sale volume for every watched name, the
      index-weighted share for the stocks in the sweep and the brief (sweep
      source versions 3 and 4). Verified on the paper host 2026-12-01: 14
      sessions backfilled, 31 rows each.
- [x] W9. The stocks' earnings (operator 2026-11-30, "1 and backlog 2"):
      Finnhub's calendar into the sweep, the brief, the page and a
      heads-up on the phone the weekday before a heavy name reports (sweep
      source version 5). Not the rules' scores.
- [x] W12. Earnings results on the phone (operator 2026-12-01: "can we add
      support so i get notifications after the reports"). An `earnings`
      event once Finnhub has a report's actuals (dated today or the previous
      session): beat, miss or met on EPS, with EPS and revenue surprises
      recomputed. Same notify weight as the heads-up. Built; ticks when the
      first heavy report's result reaches the phone on the paper host.
      **Done:** Marvell's result reached the phone (operator, 2026-12-03).
- [x] W13. Price panel on `/watch` (operator 2026-12-01): SOXX (the ICE
      Semiconductor Index's stand-in) and SOXL, 1m/5m candles with the
      session VWAP, display only. Built; ticks when both charts draw on the
      paper host with SOXX's bars arriving.
      **Done 2026-12-04:** both charts drew in the operator's browser
      with SOXX's bars, checked again after #350 and #352.
- [x] W14. Gap alerts every 15 minutes, up and down, 2% steps from the
      last regular close, overnight included (operator 2026-12-02).
      Verified on the paper host 2026-12-03: overnight checks 15 minutes
      apart, the second sent one alert, and it reached the phone
      (`docs/verification/2026-12-03-w14-gap-checks.md`).
- [x] W10. **Backlog (operator 2026-11-30).** Earnings in the rules' risk
      score: risk raised when heavy names report within the horizon. It
      changes the rules' definition, so it starts a new `rules` version,
      pre-registered first.
      Built 2026-12-03, pre-registered as `rules` record 2 (the record's
      run log): "Earnings by next session", the weight reporting today (not
      out) or the next session, 5/15/25% for normal/elevated/extreme; sweep
      version 8. Ticks when the paper host's scores show the input.
      **Done 2026-12-04:** the paper host's desk read shows "Earnings by
      next session" among the risk inputs.
- [x] W11. **Backlog (earnings came first).** Revenue growth, margins and
      valuation for the stocks, index-weighted, from Finnhub's basic
      financials (the client already has `basic_financials`), into the
      daily brief only, as background: they move quarterly and say little
      on a 1–5 day horizon.
      Built 2026-12-03 (migration 0038, index-watch `fundamentals.rs`,
      core-api `watch/fundamentals.rs`, `GET /watch/fundamentals`). Ticks
      when the paper host stores all 29 names and Finnhub's raw keys match
      the ones read; then a golden frame of `/stock/metric` is saved from a
      stored `raw`.
      **Verified 2026-12-04 on the paper host:** all 29 names stored, every
      key read present in Finnhub's frame (NVDA: 131 numeric metrics),
      coverage 99.4% of the weight (P/E 91%: INTC has none); the brief's
      section reads index revenue growth 55.6% TTM, gross margin 59.2%,
      P/E 27.6, P/S 8.5. NVDA's frame saved as the golden fixture
      (`services/index-watch/tests/fixtures/finnhub/`).
- [x] W8. **Backlog (operator 2026-11-30: "lets do a first and backlog b").**
      Live off-exchange trades in the index's stocks: the share of each
      stock's volume printed off-exchange today, and block prints in the
      heavy names, from the SIP trade feed (trades reported to FINRA's
      facilities). Prints carry no side, so they say something is
      unusual, never which way. Needs every trade for 29 stocks (NVDA
      alone trades millions of times a day): it belongs in feed-handlers,
      not the watch. Worth more if the desk moves to intraday calls; wait
      for the sweep's version-4 record before adding it as an input.
      Built 2026-12-03, display only (operator: "Collect and show only"):
      feed-handlers `prints.rs` on the existing SIP socket, core-api
      `GET /watch/prints`, the panel on `/watch`. Not an input to anything.
      Ticks when the paper host's panel fills through a regular session
      without new reconnects.
      **Done 2026-12-04:** the panel counted all 29 names from 07:45 ET
      through the whole regular session without a restart (paper-run
      `watch-status`, 2026-12-06).

### 1. Evidence first (DECISIONS 36)

Nothing under 2 to 5 starts until D14 has run against its pass marks. **D14
ran on 2026-11-30 and hit its stop rule: sections 2 to 5 wait for the
operator's call on the design.**

- [x] D14. **Run 2026-11-30: STOP. No measure passed; the build goes back to
      the operator** (`docs/verification/2026-11-29-d14-window-study.md`).
      The window study, judged
      on the underlying stocks (DECISIONS 41). Needs 1-minute bars since
      2021-08-25 for the index's constituents, SOXL and QQQ, and the
      current holdings weights, loaded (`tools/backfill`). Read-only: a job
      on the paper host or a research notebook over an export; no order
      path. Not SOXX: the operator does not accept a backtest on SOXX.
      - [x] The daily split, overnight against intraday, 2016–2026: the
            drift has been overnight, and the intraday session's average
            cannot be told from zero
            (`docs/verification/2026-11-29-soxl-overnight-intraday.md`).
      - [x] Pass marks and the result that stops the build, written into
            the record before the run: the moderate set (operator,
            2026-11-29), `docs/verification/2026-11-29-d14-window-study.md`.
            The data pull is paper-run scenarios `d14-bars-1` and `-2` (30-minute and
            daily bars; 1-minute against 5-minute moves to D11).
      - [ ] The composite: each constituent's return over the window the
            desk would trade (30 minutes after the open to 30 minutes before
            the close), weighted by index weight, by year, with the first
            and last half hours beside it. Labelled survivorship-biased
            (today's weights applied to the past).
      - [ ] For each of the five core measures (DECISIONS 34, relative
            strength now the composite against QQQ): does its reading at the
            window's start say anything about the composite's window return,
            out of sample? This is what passes or fails.
      - [ ] Each passing measure also tested on each constituent alone, the
            basket check (DECISIONS 35): an edge carried by one or two names
            does not pass.
      - [ ] SOXL shown beside the composite in the report: the same windows'
            SOXL returns after costs, and how closely SOXL tracked 3 × the
            composite. Reported, not a gate.
      - [ ] 1-minute against 5-minute decision bars: moved to D11 (30-minute
            data cannot show it).
      - [ ] Where the overnight move happens (DECISIONS 42): each
            close-to-open move split into after hours (4:00–8:00pm ET), the
            dark stretch with no trading in the stack (8:00pm–4:00am, plus
            weekends and holidays) and pre-market (4:00–9:30am); the share
            of the worst moves that landed in the dark stretch; spread and
            volume available to exit into during the tradable stretches.
      - [ ] Record in `docs/verification/`.
- [ ] D15. Broker measurements on the paper account (AAPL or SPY, whole
      shares, regular hours, account left flat), with D2's paper check.
      Frames kept as fixtures; one record in `docs/verification/`.
      1. A second bracket BUY while the first bracket's legs rest: with a
         market parent, then a limit parent under the take-profit. Accepted,
         or refused as a wash trade (403 `40310000`)? Measured both ways
         before (2026-08-04 refused, 2026-10-14 accepted).
      2. Changing a resting bracket stop leg's price through Alpaca's order
         replace. Accepted? Does the leg keep its pairing with the target,
         and is the position ever without a stop in between?
      3. Selling part of a bracketed position. Refused for `qty_available` 0,
         as measured 2026-08-20? And after the legs are cancelled and
         re-placed for the remainder?
      4. D2: an `exit.atr` spec's entry shows its broker-held legs at the
         resolved levels.

### 2. The first version (DECISIONS 36–38, 40)

The existing `signal_based` spec with additive fields. One bracket in, the
whole position out. Each field is optional, and specs without it decide
identically.

- [ ] D2c. `exit.atr.timeframe` (default: the spec's own bars): ATR on a
      named higher timeframe. The interpreter is fed that timeframe's bars
      (or rolls them); warm-up reaches `4 × period + 1` of them (57 daily
      bars for ATR(14), against a 600-bar seed at the spec's timeframe); the
      backtester does the same. Paper check, as D2.
- [ ] D2b. Input-only instruments: a spec field for symbols the signals read
      but the spec never trades (Ring 1 constituents for breadth), same
      additive-in-place rule. The backtester merges the input streams in
      timestamp order (it takes one symbol today). Split from D2 2026-11-29.
- [ ] D17. Input data path (DECISIONS 38): registry entries marked
      input-only, generated from the holdings file (D4), never tradable and
      outside the followed list; feed-handlers subscribes them on Alpaca's
      minute-bar channel (trades stay for SOXL and the other traded
      equities); the consolidator stores those bars with their provenance.
- [ ] D4. ETF look-through S2–S3 (fund identity, leverage registry, holdings
      adapters) — shared with the committee; the desk's Ring 1 source.
- [ ] D3. The core measures as pass/fail spec signals, math in
      `crates/indicators`: price against EMA(20) and its slope; ADX(14);
      equal- against index-weighted breadth over the input instruments; the
      slope of the constituents' weighted composite against QQQ (DECISIONS
      41); ATR(14) as a percent of price with 10-session realized
      volatility. **Only the measures D14 supports are built into
      the first version.** Property tests on the risk paths they touch.
      (This task's 2026-11-27 list was breadth, VWAP, RVOL/OBV and
      bars-since-trend-start. DECISIONS 34 made all but breadth research
      candidates; they are computed and stored under D10l and decide
      nothing.)
- [ ] D16. Market calendar and session gates (DECISIONS 38): a calendar file
      under `contracts/registry/` (holidays, early closes), written from
      Alpaca's `/v2/calendar` by a batch job and validated in CI; additive
      spec fields for an entry window (minutes after the regular open) and a
      flatten (minutes before the session's close); spec-engine reads the
      session's open and close for a bar's date from the calendar, never a
      fixed clock. Backtester and bot-runtime load the same file; a date
      missing from it allows no entry. Tests include an early close.
- [ ] D18. Desk limits in the spec (DECISIONS 37), additive: sizing by a
      fixed dollar loss at the resolved stop against a dollar capital line,
      floored to whole shares, the smallest of every cap; exposure and loss
      measured on the instrument's own position and P&L (core-api's fills
      ledger), not account equity; a daily stop (close, no new entries that
      session, reset at the next open) and a drawdown kill (flatten, halt
      until a person re-arms, no new version). Property tests. The mechanism
      is not blocked; its amounts are (D10).
- [ ] D10e. The same limits in the order path, keyed on the instrument
      (DECISIONS 37): the SOXL position cap (the cash line: no margin), the
      day's realized SOXL loss, the session window; refuse, never resize
      (F-11). Reservation while the desk is armed: an operator's opening
      order on SOXL is refused, and a service order on SOXL must carry the
      desk's strategy id; an opening order on SOXS is refused from everyone;
      a closing order always passes. Spread and liquidity gate; slippage and
      partial-fill recording. Rules sit in `submit::http`; the validator
      stays blind to the caller. Live-paper verification required.
- [ ] D19. The backtester simulates broker-held legs (DECISIONS 38, BACKLOG
      F-48): after an entry fills, its stop and target rest; each later
      bar's low and high are tested before the interpreter's own close-based
      exits; stop first when one bar holds both; a fill is at the level, or
      at the open if the bar gapped through. The entry intent carries the
      two prices fixed at entry instead of percents. Every existing spec's
      backtest changes: re-run the promotion gate's goldens and record the
      difference before it merges.
- [ ] D10k. The snapshot builder, shared by live and the backtester
      (DECISIONS 34, 38): a cycle decides when every input's bar for the
      minute has arrived or a deadline has passed; a name that missed is
      marked missing, never carried forward silently; the as-decided bars
      are stored and the nightly repair (F-36) never rewrites them. The pure
      core's decimal newtypes and `DecisionArtifact` wait for D20.
- [ ] D10c. Data-quality gate, first-version size (DECISIONS 32, 40): stale
      or missing bars, missing input names, and a trading halt or limit band
      on SOXL (feed-handlers subscribes Alpaca's status and limit-band
      channels for SOXL) allow no new risk. No zero-fill. The full per-input
      state model follows with the scores. Before D10.
- [ ] D10m. First-version lifecycle (DECISIONS 40): FLAT → PENDING_ENTRY →
      OPEN → EXITING → COOLDOWN, with the state (entry time, the levels
      resolved at entry, the cooldown's end) stored in core-api and re-read
      at boot, so a restart resets nothing. SCALING, TRIMMING and trims wait
      for D15 and D6. *Blocked: cooldown length.*
- [ ] D10g. Decision log and exact replay, first-version size: the
      as-decided snapshot reference, config hash and code commit, each rule's
      outcome, the intent, its fills and slippage. The LLM message and its
      versions join when the sweep does (D9).
- [ ] D5. Target realism gate at spec registration, recomputed from history
      over the hold the spec allows: hours, from 1-minute bars, for a
      flat-daily desk. The design's multi-day figures apply only if
      overnight holds are allowed.
- [ ] D10j. `/desk` page (read-only): status bar, account-wide position,
      recommendations with the desk's verdicts, scores and decisions (NO
      TRADE included), trade history with slippage, daily brief, charts;
      a deterministic "why" panel with every rule outcome; per-trade entry,
      exit reason, excursions and R; revenue net of fees, slippage and the
      desk's LLM spend, with benchmarks; every row links to its replay
      record. Reuses `/factory/:id`'s P&L and order views. Panels for lanes
      that are logged only show stored values and say they decided nothing.
      After D10g.
- [ ] D10. *Blocked: pass marks (D14), size amount, capital line, daily stop
      and drawdown amounts, overnight holds.* (Size basis decided 2026-11-29:
      loss at the stop, in dollars.) The SOXL desk spec itself: a
      `signal_based` spec using the fields above, with the entry window 30
      minutes after the open and the flatten 30 minutes before the session's
      close.

### 3. Validate the first version (DECISIONS 35, 36, 38)

- [ ] D10f. Leverage-arithmetic tests: daily-reset compounding and the
      look-through decay formula against recorded SOXL and index history.
- [ ] D11. Walk-forward backtest of the first version on SOXL 1-minute
      history: parameters fixed per window; pass marks set before the first
      run; every run logged (spec hash, window, result); the most recent six
      months held back and run once at the end; ablation per measure; the
      broker's legs simulated (D19). No model runs: a model has read this
      history (DECISIONS 39). Record in `docs/verification/`.
- [ ] D10q. *Blocked: basket thresholds.* Basket backtest (DECISIONS 35):
      `--basket weights.csv` outer loop, weighted report, coverage and
      survivorship labels, per-name table beside the SOXL result.
- [ ] D12. Paper period on devbox (60–90 days, no mid-period changes). An
      operations gate: no unprotected position, flat when required (early
      closes included), slippage inside the model, every decision replays,
      the daily stop and the order path's limits each seen to act. Results
      inside the backtest's range. The logged lanes (section 4) are compared
      forward here.
- [ ] D10p. Decision-flip count (DECISIONS 38, replacing "rebuild from
      trades"): replay the first version's rules over the paper period on the
      bars as seen live and on the repaired bars, and count the decisions
      that differ. Rebuild SOXL alone from historical SIP trades through the
      F-25 filter only if flips appear. The 30 inputs use Alpaca's bars.
- [ ] D13. *Blocked: human approval window; the live host and the sweep; the
      operator's written go.* Live, small, by values-file promotion. Before
      arming: the account holds no SOXL or SOXS and carries no margin debit.

- [ ] D21. 24-hour risk monitoring (DECISIONS 42). Deterministic watch over
      every tradable hour (4:00am–8:00pm ET): SOXL and the constituents'
      bars, gaps, halts and data quality, with the Telegram bot's alerts.
      The news sweep is woken by a 2-minute news poll and by significant
      events, with a 30-minute check regardless, around the clock (DECISIONS
      43), under the desk's LLM budget. What it may do: alert; set a `block` on
      the next session's entries; and, only if overnight holds are ever
      allowed, exit a held position with an extended-hours limit (the
      verified F-3 path). It never enters. The dark stretch (8:00pm–4:00am
      ET, weekends, holidays) is watched for news only; nothing can be
      exited then. LLM budget decided 2026-11-29: $10 a day, $0.50 of it
      reserved for triage.

### 4. Logged only until earned (DECISIONS 36, 39)

Computed and stored beside the first version; none decides anything. A lane
earns authority only by beating the first version in the forward comparison,
and its clock restarts when its model or prompt changes.

- [ ] D10l. The five core measures and the research candidates (VWAP, RVOL,
      OBV, bars-since-trend-start), scored and stored; a candidate joins the
      spec only after ablation.
- [ ] D10d. Three scores with contributions and horizons; NO TRADE logged;
      timeframe-conflict check; hysteresis that never delays exits. They
      decide nothing until they beat the first version's rules.
- [ ] D9. (News source decided 2026-11-29: the Alpaca news API. Budget
      decided 2026-11-29: $10 a day, $0.50 reserved for triage; both caps
      set in the overlay, as the brief worker's are.) `desk.signals.v1` contract with a status field
      (`running`; `off` by `config` or `budget`); agent-runner two-tier
      sweep (prompts as data files) on its own 30-minute snapshot;
      bot-runtime consumer that stores every message beside the desk's own
      verdict. Shadow first. When it earns authority: `block`, and `reduce`
      as `block` until the order path can move a stop; `consider_entry`
      stays logged only; off on purpose = the desk's own rules; configured
      on and silent for 60 minutes = `block` (DECISIONS 39).
- [ ] D10o. News pre-processor: dedup, recap filter, weight-tier tagging from
      current weights, published/ingested timestamps.
- [ ] D7. *Blocked: mood data gaps.* Desk Mood Index in the `market-mood`
      crate; batch inputs through `context-sources`; `md.mood.v1` contract;
      per-bar incremental compute.
- [ ] D8. `mood_1m` hypertable, continuous aggregates and retention in
      consolidator; mcp-server tool returning Rust-computed trend features.
- [ ] D10b. Price-context risk level (DECISIONS 31): extension, leadership,
      concentration, earnings clustering → size multiplier and add block;
      drawdown-recovery statistic and time/volume-at-price profile in the
      indicator crate. Sizing reduction only; live only after D11 shows it
      works.
- [ ] D10h. *Blocked: depth and NAV data.* Dislocation gate (DECISIONS 34
      replaces the relative-value score), blocking only; order-book depth
      analytics after a depth feed exists.

### 5. Deferred (DECISIONS 40)

- [ ] D6. Adds: one capped add in its own bracket, with a 60-minute /
      momentum-fade exit. After D15's measurements and the first version's
      paper period.
- [ ] D10n. Collared limit entries and exits; escalating emergency exits.
      Needs a rule in `risk::validate::marketability`, which refuses a plain
      marketable limit today, and limit entries in bot-runtime's sink, which
      sends only market orders. Live-paper verification required (order
      path). *Blocked: seconds before an emergency exit escalates.*
- [ ] D20. A `desk` spec kind with the pure core, the decimal newtypes and
      the scores deciding (DECISIONS 32, 34). Only if D10d's scores beat the
      first version forward.
- [ ] Partial exits and trims as separate brackets placed at entry, and
      moving the broker's stop (tighten only). After D15.

## CI on a dedicated VM (operator 2026-12-11: "reduce costs and increase speed", DECISIONS 47)

- [x] `ci.yml`: `rust`, `contracts` and `integration` follow the repo
      variable `CI_RUNNER` (`self-hosted` puts them on the `capybara-ci` VM).
      The hosted-only steps are skipped there, and a per-runner build
      directory persists. Unset, nothing changes.
- [x] Runbook: `docs/runbooks/ci-runner.md` (Fedora Server, two runners,
      isolation, housekeeping, switch on and back).
- [ ] The operator builds the VM and registers both runners.
- [ ] `gh variable set CI_RUNNER --body self-hosted`; compare a warm run's
      job times with the hosted ones, and record them.

## Agent run fingerprints (operator request 2026-12-21)

Why: the sweep's version was bumped by hand nine times in its first week and
missed once (`docs/verification/2026-11-30-recommendation-grading-preregistration.md`,
2026-12-03), and prompts are hot-reloaded, so no stored run said which prompt
made it.

- [x] R1. Record it. `llm::fingerprint`, fed by `BudgetedProvider`: per model
      role, a stable id over prompt, model, tier, token limit and temperature,
      and a hash of what it read. Stored as `fingerprint` (migration 0043) on
      sweeps, morning briefs, page reviews, news triage, levels asks, idea
      runs and strategy-brief runs, failed runs included. Hashes only.
      It cannot see code, so `watch::sweep::VERSION` stays; a test now fails
      when the snapshot gains or renames a field without a new version.
      Recording changes no prompt, model or snapshot: no new `sweep` version.
- [ ] R1 host check: after the deploy, a new sweep, triage and idea run each
      carry a fingerprint, and two cheap sweeps under one prompt share an id
      (devbox-diagnostics, `agents=yes`). Sweep #1012 (2026-12-22 02:03 UTC)
      carries one; the rest still to be seen.
      A run in flight while the two services roll can be refused by an older
      core-api (unknown field) and lapse at its cap.
- [x] R2. The recommendation record split by version, with the agents behind
      each sweep version. `watch_recommendations.version` (migration 0044)
      labels what is stored, with the run log's corrections (sweep #1 is
      version 1; rows labelled 5 from 2026-12-01 17:45 UTC are 6; the rules'
      record 2 from the first score with W10's input). The rules now send
      `RULES_VERSION`. `/watch` shows the current versions, earlier ones
      folded, and warns when one version's tier ran more than one agent.
- [ ] R2 host check: the panel's current versions read rules v2 and sweep v9.
- [x] The scheduled factory stores a row per run (`contracts::factory_run`,
      migration 0045, `POST`/`GET /factory/runs`): outcome, version, cost,
      error and fingerprint, failures included. Read it in devbox-diagnostics
      (`agents=yes`) or with the MCP tool `list_factory_runs`.
- [ ] Host check: the first scheduled run after the deploy (due about 16:32Z on
      2026-12-23) leaves a row with a version and an architect fingerprint.

## The scheduled factory: no run per deploy, and a cap (2026-12-22)

- [x] A brief runs when its lineage's newest registered version is a full
      `FACTORY_SCHEDULE_INTERVAL_SECS` old (`factory::due`), read from core-api
      at boot and waited for if it does not answer. It ran at every start
      before: the SPY exercise went from version 81 to 83 in three deploys.
      `FACTORY_RUN_CAP_USD` ($0.50 on the paper host) caps each brief;
      check_overlay_policy.py requires it and the prices wherever a live
      factory is armed, `local` excepted.
- [x] The deploy's egress check asks Telegram up to four times: one slow
      answer turned the 2026-12-22 deploy red and skipped the equity-stream
      check after it.
- [ ] Host check: the boot after the deploy logs "every brief ran within the
      interval" and registers no version; the next one is written about a day
      after version 83 (2026-12-22 15:51 UTC).

## MCP read tools for ideas, watch and scanner (2026-12-22)

- [x] Fifteen read tools in `services/mcp-server/src/research.rs`; list results
      wrapped as `{"items": [...]}` and refusals marked `isError` (both change
      what the nine older read tools return); read-only bearer while the actions
      are off; `MCP_ALLOWED_HOSTS`.
- [ ] Operator: add `MCP_API_TOKEN` to `trading-secrets` on the paper host. The
      service is health-only there until then.

## F-51: a bot's limits count its own symbols only (2026-12-22)

- [x] `bot-runtime` filters `GET /positions` to the spec's universe before the
      interpreter's limits see it; a blocked entry signal logs its reason;
      replay and live paper record in
      `docs/verification/2026-12-22-f51-bot-limits-own-symbols.md`.
- [ ] See an entry decided by a deployed bot while something else is held (needs
      an activated strategy; all three were off on 2026-12-22).

## Nice-to-haves — re-adopted roadmap (2026-07-23)

Previously dropped, now back on the roadmap. Each is its own feature
(brainstorm → spec → plan → SDD). Ordered by tractability:

**This list goes stale.** Two of its four "self-contained" items had already
shipped by the time anyone re-read it, and one of those was recorded as
delivered in the section above at the same time — the file contradicted itself
for six weeks. Check a row against the tree before planning to build it. Struck
rows are kept, not deleted, so the drift stays visible.

**Self-contained (buildable from existing data/APIs):**
- ~~Confidence leaderboard~~ — **SHIPPED** in SP1, and listed as delivered
  above since 2026-07-23. `services/core-api/src/leaderboard.rs` ranks on a
  named 0.5/0.3/0.2 composite of recomputed Sharpe, recomputed total return and
  real FIFO-attributed realized P&L — no model-stated numbers, every raw metric
  returned so a rank can be rechecked by hand.
- ~~MCP server~~ — **SHIPPED**: `services/mcp-server`. See the delivered
  section above.
- PDF statements — account/trade statements from OMS/positions data (+ a PDF lib).
- ~~Telegram delivery~~ — **STARTED 2026-10-23**: `services/telegram-bot`,
  alerts from core-api's read routes and read-only commands (not off the
  bus: the alert facts are core-api's judgements, which a second reader of
  the order-event topic would only re-derive). See "The operator's phone"
  above and `docs/runbooks/telegram-bot.md`.

**Need a decision or external access:**
- ~~Net-worth UI~~ — **SHIPPED 2026-10-04** (read-only): `services/bank-sync` on
  `plaid-client-rs`, `/banking/*` in core-api (human-only), `/net-worth` in web-ui.
  See `docs/runbooks/net-worth.md`. ACH funding is out of scope: Alpaca funds
  individual Trading API accounts through its dashboard, not an API.
- StockTwits/FinBERT social sentiment — untrusted social input (length-cap + paraphrase per LESSONS) + a sentiment model; feeds agents only, never the order path.
- Dark-pool scanner — needs a specialized market-data vendor feed.
- Local LLMs — architecture decision: today LLMs run only via the internal router (Anthropic + DeepSeek; Bedrock/Gemini dormant). Adding a local provider is a router change + local model infra.

## Parking lot — EMPTY (everything in it shipped)

**Corrected 2026-10-01.** This section was headed "do not start" and listed:

- ~~OMS / risk engine / gateway / web — phase 2~~ → `services/core-api/src/{oms,risk}/`,
  `services/gateway/`, `services/web-ui/`. Phase 2 slices A–H all ticked.
- ~~spec-engine + backtester + registry — phase 3~~ → `crates/spec-engine/`,
  `tools/backtester/`, `services/core-api/src/strategy_registry/`. Slices I–M
  all ticked, and line 327 of this file already says "Phase 3 complete".
- ~~Anything involving an LLM — phase 4~~ → `crates/llm/`,
  `services/agent-runner/`, armed in the `local` overlay with `LLM_PROVIDER=kimi`.

All three were shipped and running in-cluster while this section still told a
reader not to begin them. Nothing is parked. If something is deferred, it
belongs in `docs/BACKLOG.md` with a reason, or in the nice-to-haves above with
a tractability note — not in a list whose only instruction is "do not start".
