# Short Trading + Timescale BarSource — Design

**Status:** proposed (awaiting review)
**Date:** 2026-07-23
**Scope class:** money-path mini-phase (post-Phase-4 fast-follow, upgraded to full short trading per operator decision)

## Goal

Let strategies hold **short** positions end-to-end — authored in the spec,
interpreted deterministically, backtested with correct P&L, risk-gated with
correct short geometry, executed by bots, and auto-covered on close/flatten.
Plus a **Timescale-backed backtester `BarSource`** so the backtester can read
`md_bars_1m` directly instead of only NDJSON files.

Today the platform is **long-only by construction**: `spec-engine`'s `Side` enum
has only `Long`; the bot sink hardcodes `"buy"`; the spec schema has no position
side; the close/flatten paths hardcode `"sell"` and the emergency flatten
explicitly rejects shorts ("cover manually").

## Non-goals / out of scope

- **Margin/borrow accounting, locate/HTB fees.** v1 reads the broker's per-asset
  `shortable` flag as the authoritative gate; it does NOT model locate/HTB fees
  or margin maintenance.
- **No hardcoded `asset_class` short block.** Shortability is per-asset, decided
  by Alpaca's `shortable` flag — verified: BTC/USD `shortable=false` (crypto not
  shortable at Alpaca), and SOXL `shortable=false` (leveraged ETFs are HTB), so
  both are gated out *by the broker's flag*, not by a platform rule. Any asset
  Alpaca marks shortable is allowed.
- **Pairs/net-exposure strategies** across instruments. Each spec is still one
  instrument; a strategy is long *or* short, not both.
- **New DCA short semantics.** DCA (`Intent::Buy`) stays long-accumulate only.

## Cardinal invariant (unchanged, now must hold for shorts)

> LLMs propose, deterministic systems decide; the gate recomputes risk/reward
> from spec **geometry** and rejects on `stated ≠ recomputed`.

For a short this geometry **inverts**, and the recompute MUST invert with it or
the platform's core safety check silently breaks. This is the highest-risk slice.

## Short geometry (the math the whole feature turns on)

For entry `E`, stop `S`, target `T` (all decimal prices):

| | Long | Short |
|---|---|---|
| Stop is | **below** entry (`S < E`) | **above** entry (`S > E`) |
| Target is | **above** entry (`T > E`) | **below** entry (`T < E`) |
| Risk / share | `E − S` | `S − E` |
| Reward / share | `T − E` | `E − T` |
| `max_loss_pct` | `(E − S) / E` | `(S − E) / E` |
| Position P&L | `qty · (exit − E)` | `qty · (E − exit)` |
| Protective bracket | sell-stop @ S, sell-limit @ T | **buy**-stop @ S, **buy**-limit @ T |
| Marketability (open) | buy: limit ≥ ask rejects | sell: limit ≤ bid rejects (already correct) |

`risk_reward = reward / risk` is unchanged in *form*; only the two terms flip.

## Architecture — 7 dependency-ordered slices

### Slice 1 — Contract: spec `side` (additive, additive-only)
Add an **optional** `side` field to `$defs/signal_based_spec` in
`contracts/schemas/strategy_spec_v0.2.schema.json`:
`"side": { "enum": ["long", "short"], "default": "long" }`. NOT added to
`required` — every existing spec (no `side`) parses as `long`, so this is a
purely additive change within v0.2 (CLAUDE.md rule 3). The frozen v0.1 schema is
untouched. `contracts::spec` deserializes it (default long). Validator
(`scripts/validate_contracts.py`) + a new example spec confirm both branches.

### Slice 2 — spec-engine `Side::Short` + short geometry (the core)
- Add `Short` to `Side` (`crates/spec-engine/src/lib.rs:82`). `Intent::Enter`
  already carries `side` — the interpreter sets it from the spec's `side`.
- Interpreter emits `Enter { side: Short }` on entry signals for a short spec;
  exit logic (stop/target/trailing/time/signal) is **direction-aware**: a short
  stops out when price rises to `S`, targets when price falls to `T`.
- `Interpreter::new` cross-field validation gains short checks (stop above /
  target below entry for shorts; the inverse of the existing long checks).
- Shared by bots AND backtester (one interpreter) — so this slice is where
  determinism for shorts is established.

### Slice 3 — Backtester short P&L + tests
- `tools/backtester/src/portfolio.rs` handles a short position: negative qty (or
  an explicit side), entry credits, P&L `qty·(E−exit)`, stop/target fills on the
  correct side.
- Golden/property tests: a short strategy over synthetic falling bars profits;
  over rising bars hits its stop. Determinism test (backtest == live decisions)
  extended to a short spec.

### Slice 4 — Risk engine: side-aware + gating (money-critical)
- **Shortability gate:** reject a short when the broker marks the asset
  non-shortable — read Alpaca's per-asset `shortable` flag (fetched alongside the
  existing quote/clock in `build_market_context`, cached briefly) and fail with a
  new `NotShortable` violation when false. This uniformly covers crypto
  (`shortable=false`) and non-shortable equities like SOXL; any asset Alpaca
  marks shortable passes. NO `asset_class` hardcode.
- **Bracket legs** (`risk/validate.rs bracket_legs`): for a short, require
  stop_price **above** and take-profit **below** entry (inverse of long).
- **Risk/reward recompute in the promotion gate** (`crates/promotion` /
  `agent-runner` recompute): compute `risk`, `reward`, `max_loss_pct` with the
  **short** formulas above when `side == short`; keep `stated ≠ recomputed`
  enforcement. Property tests over both directions — this is the slice that must
  not be wrong.

### Slice 5 — Close/flatten auto buy-to-cover
- `submit/close.rs::closeable_qty` → side-aware: return `(side, qty)`. Long
  (`ledger > 0`) → `("sell", min(ledger, avail))`; short (`ledger < 0`) →
  `("buy", abs(ledger))` (no `qty_available` clamp — that's a sell/fee-shave
  concept; a cover buys the whole short).
- `submit/http.rs::close_position` and `admin/flatten.rs` branch on `net`
  position sign instead of hardcoding `"sell"`; remove flatten's short-reject
  early return. TIF stays asset-class-derived.

### Slice 6 — bot-runtime sink honors side
- `sink.rs`: `intent_to_action`/`build_enter_body` use `Intent::Enter.side`
  (open short = `"sell"`) instead of hardcoding `"buy"`; `Exit` already routes
  through the now-side-aware `close_position`.

### Slice 7 — Timescale-backed backtester BarSource (independent)
- Add an **async** reader in `tools/backtester` mirroring
  `agent-runner factory/bars.rs::fetch_bars` over `md_bars_1m` (MARKETDATA_DB,
  decimal OHLCV → `spec_engine::Bar`). Do NOT `block_on` the sync `BarSource`
  trait — `run_backtest(spec, &[Bar], cfg)` already takes a materialized slice,
  so an async free function feeds it directly (the factory scheduler already
  works this way).
- Backtester CLI gains `--instrument/--from/--to/--span` as an alternative to
  `--bars <file>`. Postgres-gated integration test (like the factory bars test).

## Decisions (defaults; flag to change)

1. **Shortability:** pre-trade check on the broker's per-asset `shortable` flag
   (no locate/HTB fee handling); the flag is authoritative. Belt-and-suspenders:
   a broker rejection at submit still fails the order (502) as today.
2. **No `asset_class` short block.** Shorts are gated by the `shortable` flag,
   so crypto and HTB equities (SOXL) are excluded because Alpaca says so, not by
   platform rule — "allowed if Alpaca supports it," per operator decision.
3. **Spec `side`:** additive-optional, default `long`; all existing specs
   unchanged; strict parse still rejects unknown keys.
4. **Cover qty:** buy `abs(short_qty)`, unclamped by `qty_available`.
5. **`Side` stays a spec/interpreter concept**, not a new topic — `oms_orders`
   already stores buy/sell + signed net position; no OMS schema change.

## Testing posture

- Property tests on Slice 4 (risk recompute) over both directions — the money
  slice.
- Determinism test (Slice 3) extended to a short spec: identical decisions in
  backtest and live.
- Golden short-strategy backtest (Slice 3).
- Unit tests for side-aware `closeable_qty`, flatten sign-branching (Slice 5).
- No golden fixture is mutated in place; new example spec + fixtures only.

## Rollout / risk

- Slices 1→6 are strictly ordered (each compiles/tests green before the next).
- Slice 7 is independent and can land any time.
- Every slice is additive; long-only behavior is the default path throughout, so
  a half-landed feature never regresses existing long strategies.
- Executed via subagent-driven-development: fresh implementer + task review per
  slice, whole-branch review at the end, checkpoint at the mini-phase boundary.
