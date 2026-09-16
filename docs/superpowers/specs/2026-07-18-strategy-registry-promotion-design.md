# Phase 3 Slice M — strategy registry + promotion gates — Design

**Status:** approved (brainstorming), ready for implementation plan.
**Branch:** `phase-3-registry-promotion` (stacked on `phase-3-bot-runtime`).
**Depends on:** `crates/contracts` (spec types + `parse_any`), `tools/backtester`
(reused as a gate via a new lib surface), `services/core-api` (Postgres + auth +
migration pattern). Slice M of Phase 3 — the LAST slice before Phase 4.

## Goal

Build the deterministic substrate the phase-4 LLM strategy factory writes to and
reads from: a persisted, versioned **strategy registry** plus a **promotion
pipeline** that recomputes every derived metric from spec geometry, runs a
backtest gate, compares against optional sidecar claims (flagging
`stated ≠ recomputed`), and records a verdict + lifecycle status. **No LLM in
slice M** — this is the deterministic gauntlet phase 4 plugs into.

## Non-negotiable constraints (inherited)

- **Never trust model-stated numbers (LESSONS `48cef61` / DECISIONS ADR-16).**
  ALWAYS recompute derived metrics from spec geometry and gate on the
  *recomputed* value — even when a claim is present. `stated ≠ recomputed` is
  itself an (enforced) violation. This structurally kills the legacy bug where
  the gate recomputed R:R only when the model *omitted* it, so a stated lie
  (claimed 2.5, real 1.37) bypassed the floor.
- **Money is never a float.** All metrics/thresholds are `rust_decimal::Decimal`;
  the spec's `f64` params convert to `Decimal` at the boundary.
- **Additive-only (principle #3).** The strategy spec schema is UNTOUCHED — stated
  claims are a **sidecar** object carried alongside the spec, never inside it, so
  the strict executable contract stays pure (spec-engine never sees LLM
  assertions). No proto change. The registry is a new additive core-api subdomain
  (new migration `0005_strategy_registry.sql`), leaving oms/submit/auth/admin and
  every published topic/schema unchanged.
- **Determinism.** Same spec + same bars + same config → identical
  `PromotionReport` and verdict (the backtester is already deterministic; the
  geometry gate is pure).
- **One order path unaffected.** The registry is a store + gate; it never touches
  the order flow. bot-runtime's file-based loader (`STRATEGY_SPEC_PATH`, slice L)
  is unchanged — the approved-registry-spec → running-bot bridge is deferred to
  phase 4.
- **The spec stays strict; claims are lenient intermediate data.** The candidate
  spec is validated via `contracts::spec::parse_any` (reject/retry). The sidecar
  `StatedMetrics` is optional, lenient input (an agent's claim), never trusted.

## Component 1 — `crates/promotion` (pure gate library, the keystone)

A new pure crate. No IO, all `Decimal`, deterministic. Modules:

- **`geometry`** — recompute derived metrics straight from a spec's geometry:
  - **signal_based:** `risk_reward = take_profit_pct / stop_loss_pct` (nearest-
    target reward:risk). A **stop-only spec** (no `take_profit_pct`) has **no
    fixed target → `risk_reward = None`**, tagged explicitly ("no fixed target");
    a stated R:R against a `None` recompute is itself a `stated ≠ recomputed`
    flag. `max_loss_per_position_pct = stop_loss_pct × position_fraction`
    (position fraction from `Sizing::FixedFraction.position_pct` or
    `VolTarget.max_position_pct`). Gross-exposure sanity: `position_fraction ×
    Risk.max_positions` vs `Risk.max_gross_exposure`. Kill-switch bounds
    (`daily_loss_kill_pct` / `max_drawdown_kill_pct` in (0,100)).
  - **DCA:** exposure from `max_invested` (+ `buy_amount` / `max_buys`); no
    per-position stop (documented exception — no R:R).
  - Output: `RecomputedMetrics { risk_reward: Option<Decimal>,
    max_loss_per_position_pct: Decimal, gross_exposure: Decimal, .. }`.
- **`claims`** — `StatedMetrics { risk_reward: Option<Decimal>, expected_return:
  Option<Decimal>, max_loss_pct: Option<Decimal> }` — the optional sidecar claim
  (all fields optional; a candidate may carry none).
- **`check`** — compares recomputed vs stated and applies threshold gates:
  - `Violation` variants: `StatedNeqRecomputed { metric, stated, recomputed }`
    (Decimal compare within a small configured tolerance), `RiskRewardBelowMin
    { recomputed, min }`, `MaxLossAboveCeiling { recomputed, ceiling }`,
    `GrossExposureExceedsCap`, `KillSwitchOutOfBounds`.
  - Each violation carries an `enforce: bool` (enforced → fails the verdict;
    shadow → recorded only), mirroring the legacy shadow-then-enforce rollout.
    Default config: `stated ≠ recomputed` is **enforced**; threshold gates are
    configurable with sane defaults (e.g. min R:R, max per-position loss).
  - Returns `GateReport { recomputed: RecomputedMetrics, stated:
    Option<StatedMetrics>, violations: Vec<Violation>, verdict: Pass | Fail }`
    (`Fail` iff any enforced violation).

Phase 4's agent-runner can call this crate directly too (shared, like spec-engine).

## Component 2 — `tools/promote` (offline promotion runner, CLI)

A CLI binary (sibling of `tools/backtester`). Heavy compute stays offline —
core-api never backtests synchronously.

```
promote --spec <spec.json> --bars <bars.ndjson> [--claims <claims.json>]
        [--capital <decimal>] [--fee-bps 0] [--slippage-bps 0]
        [--config <gate-config.json>] [--registry-url <core-api>]  # bearer from $BOT_SERVICE_TOKEN (#99)
        [--out <promotion-report.json>] [--submit]
```

Flow: load + validate the spec (`parse_any`); load the optional sidecar claims;
run the **geometry gate** (`crates/promotion`); run the **backtest gate** — drive
the backtester over the bars fixture → `Metrics` (Sharpe / max-drawdown /
win-rate / num-trades) → threshold gates (min Sharpe, max drawdown ceiling, min
trades) folded into the same `GateReport`; assemble a `PromotionReport { spec_id,
version?, recomputed, stated, backtest_metrics, violations, verdict }`; write it
to `--out` and, with `--submit`, POST it to the core-api registry.

**Backtester lib surface (small lift, same pattern as slice L's roll_up lift).**
`tools/backtester` gains a thin `lib.rs` exposing `run_backtest(spec, bars, cfg)
-> Report` (its existing `main.rs` becomes a CLI wrapper over it), so `promote`
links it directly — deterministic, no subprocess. No behavior change to the
backtester (its goldens stay byte-stable).

## Component 3 — `services/core-api/src/strategy_registry/` (persisted registry)

New migration `services/core-api/migrations/0005_strategy_registry.sql` + a
`strategy_registry/{mod.rs,db.rs}` subdomain, following the `oms` current-state +
append-log pattern (named `StrategyRegistry` / `strategy_registry` to avoid
colliding with the instrument `contracts::registry::Registry`).

Tables (all money/metrics `numeric`, never float; `jsonb` for spec/report;
`timestamptz DEFAULT now()`):
- `strategies (id text, version int, spec jsonb, status smallint, created_at)`,
  PRIMARY KEY `(id, version)`. `status`: candidate | approved | rejected |
  retired.
- `strategy_promotions (id text, version int, report jsonb, verdict smallint,
  created_at)` — append-only promotion-report log, FK `(id, version)`.

Endpoints (auth-protected — bearer token or human session, reusing slice-L's
`require_auth`):
- `POST /strategies` — body = an `AnySpec` JSON; validated via `parse_any`
  (reject a bad spec 422); inserts `(id, next version, status=candidate)`.
  Returns `{ id, version, status }`.
- `POST /strategies/{id}/versions/{version}/promotion` — body = a
  `PromotionReport`; stores it append-only and transitions the row's status
  (`verdict=Pass → approved`, `Fail → rejected`).
- `GET /strategies?status=<s>` — list rows by status.
- `GET /strategies/{id}` — the strategy's versions with latest status + latest
  verdict + spec.

## Testing

- **`crates/promotion` unit tests** — the load-bearing keystone:
  - **The legacy `48cef61` case:** a spec whose geometry computes R:R = 1.37 with
    a sidecar claim of 2.5 is flagged `StatedNeqRecomputed` AND fails the verdict
    when the R:R floor is enforced.
  - Stop-only spec → `risk_reward = None`; a stated R:R against `None` is flagged.
  - `max_loss_per_position` / gross-exposure / kill-switch recomputes on known
    values; DCA geometry (no R:R). Enforce-vs-shadow verdict logic.
  - Determinism: same inputs → identical `GateReport`.
- **`tools/promote`** — a **promotion-report golden**: a fixed spec + bars fixture
  + claims → a byte-stable `PromotionReport` (geometry + backtest metrics +
  violations + verdict), plus run-twice-identical determinism. Backtester goldens
  stay byte-unchanged after the lib lift.
- **core-api registry** — a Postgres-gated integration test (`--ignored`,
  throwaway pg): register a candidate (status=candidate), attach a Pass promotion
  (→ approved) and a Fail promotion (→ rejected), list-by-status, get-by-id; a
  schema-invalid candidate is 422-rejected; a re-register bumps `version`.
- **Live smoke:** none (offline slice). Phase 4 wires the factory that drives this
  end-to-end.

## Out of scope (YAGNI / later)

- Any LLM / agent code (Phase 4).
- The approved-registry-spec → running-bot deployment bridge (bot-runtime keeps
  file-based loading; a phase-4 / small follow-up concern).
- Walk-forward / parameter-sweep backtesting (single backtest gate for v1).
- Capital allocation, live drift/drawdown auto-pause, human-approval UI
  (Phase 4 / later).
- A stated-metrics field inside the spec schema (claims stay sidecar).
- grid / rebalance spec kinds (their own additive slices).
