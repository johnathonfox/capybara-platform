# Short Trading + Timescale BarSource — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Steps use `- [ ]` checkboxes.

**Goal:** Full short-position support end-to-end (spec → interpreter → backtest → risk/gate → order path → bots), gated by the broker's per-asset `shortable` flag, plus a Timescale-backed backtester `BarSource`.

**Architecture:** Additive throughout — long-only is the default path at every layer, so a half-landed feature never regresses existing long strategies. Slices 1→6 are strictly dependency-ordered; slice 7 (Timescale bars) is independent.

**Tech Stack:** Rust (tokio, sqlx, rust_decimal, serde, proptest), JSON-Schema contracts.

**Design spec:** `docs/superpowers/specs/2026-07-23-short-trading-design.md` (read for the *why* and the short-geometry table).

## Global Constraints

- **Money is never a float** — decimal strings on the wire, `rust_decimal` in code.
- **Additive-only within a contract version** — the v0.2 schema change adds an *optional* field; v0.1 schema is frozen and untouched; no golden fixture mutated in place.
- **One interpreter** — `spec-engine` is shared by bots and backtester; short logic lives there once.
- **Vendor calls only from feed-handlers and core-api** — the shortability lookup lives in core-api's order path, NEVER in the factory/agents or the pure promotion recompute.
- **Short geometry** (E=entry, S=stop, T=target): short ⇒ S>E, T<E, risk=`S−E`, reward=`E−T`, `max_loss_pct=(S−E)/E`, P&L=`qty·(E−exit)`, protective bracket = buy-stop@S + buy-limit@T.
- **`clippy -D warnings` + `cargo fmt --all --check`** clean at every commit; property tests on the risk/geometry slices.

---

### Task 1: Contract — additive `side` field on signal_based specs

**Files:**
- Modify: `contracts/schemas/strategy_spec_v0.2.schema.json` (`$defs/signal_based_spec` properties)
- Modify: `crates/contracts/src/spec.rs` (the signal_based spec struct — add `side`)
- Create: `contracts/schemas/examples/v0.2/short-spy-trend.json` (a `side: "short"` example)
- Test: `crates/contracts` spec round-trip tests + `scripts/validate_contracts.py`

**Interfaces:**
- Produces: a `Side`/`SpecSide` enum on the parsed spec (`long`|`short`, default `long`) that Task 2 reads.

- [ ] Add `"side": { "enum": ["long","short"], "default": "long" }` to `signal_based_spec` properties; do NOT add to `required`.
- [ ] Add `side` to the Rust spec struct with `#[serde(default)]` → `SpecSide::Long`; strict parse still rejects unknown keys (verify existing deny-unknown behavior is preserved).
- [ ] Failing test: an existing example (no `side`) parses as long; the new `short-spy-trend.json` parses as short; an invalid `side` value is rejected. Run, watch fail.
- [ ] Implement, run tests green.
- [ ] `python3 scripts/validate_contracts.py` passes (now N+ examples). Commit.

### Task 2: spec-engine `Side::Short` + direction-aware interpreter (core)

**Files:**
- Modify: `crates/spec-engine/src/lib.rs` (`enum Side` → add `Short`)
- Modify: `crates/spec-engine/src/interpreter.rs` (emit `Enter{side}` from spec; direction-aware stop/target/trailing/time/signal exits) and `Interpreter::new` cross-field validation
- Test: interpreter unit tests for a short spec

**Interfaces:**
- Consumes: Task 1's spec `side`.
- Produces: `Intent::Enter { side: Side::Short, .. }` and direction-correct `Exit` intents.

- [ ] Add `Short` to `Side`. (Note `Intent::Enter` already carries `side`.)
- [ ] Interpreter sets `Enter.side` from the spec `side`. Exit predicates become direction-aware: short stops when price ≥ S, targets when price ≤ T; trailing/time/signal mirrored.
- [ ] `Interpreter::new` validation: for short specs, require stop above / target below entry geometry (inverse of the existing long checks); reject inconsistent short specs with `InvalidSpec`.
- [ ] Failing tests: a short spec over rising prices emits a stop-out Exit; over falling prices a take-profit Exit; a short spec with stop below entry is rejected. Run, fail.
- [ ] Implement, green. Determinism preserved (pure). Commit.

### Task 3: Backtester short P&L + golden/determinism tests

**Files:**
- Modify: `tools/backtester/src/portfolio.rs` (short position: signed qty, entry credit, mark-to-market and realized P&L `qty·(E−exit)`, stop/target fills on the correct side)
- Modify: `tools/backtester/src/run.rs` if entry/exit dispatch assumes long
- Test: `tools/backtester` — short-strategy golden + determinism (backtest == interpreter decisions) for a short spec

**Interfaces:**
- Consumes: Task 2's `Enter{side: Short}` / `Exit` intents.

- [ ] Represent a short as a negative-qty (or side-tagged) position; equity/mark and `CompletedTrade` P&L use `qty·(E−exit)` for shorts (short profits as price falls).
- [ ] Failing tests: short strategy over synthetic *falling* bars → positive total return; over *rising* bars → hits stop (bounded loss). Determinism test extended to a short spec (identical decisions live vs backtest). Run, fail.
- [ ] Implement, green. No existing long golden changes value. Commit.

### Task 4: Risk engine — shortability gate + side-aware validation + gate recompute (money-critical)

**Files:**
- Create: `services/core-api/src/risk/shortability.rs` (fetch + short-TTL cache of Alpaca asset `shortable` flag; `GET /v2/assets/{symbol}`)
- Modify: `services/core-api/src/risk/validate.rs` (`NotShortable` violation on a short order for a non-shortable asset; side-aware `bracket_legs`; `marketability` already side-correct) and `services/core-api/src/risk/request.rs`/reject codes for the new violation
- Modify: `services/core-api/src/submit/http.rs build_market_context` to include the shortability lookup alongside quote/clock
- Modify: `crates/promotion/src/geometry.rs` + `crates/promotion/src/claims.rs`/`check.rs` (recompute `risk`/`reward`/`max_loss_pct` with SHORT formulas when `side == short`)
- Test: proptest over both directions in `crates/promotion`; unit tests for `shortability` + `NotShortable`

**Interfaces:**
- Consumes: the order's implied side + spec `side`; the broker `shortable` flag.
- Produces: `Violation::NotShortable`; direction-correct recomputed geometry feeding the existing `StatedNeqRecomputed` gate.

- [ ] **Shortability lookup:** failing test — a short order on a `shortable=false` asset yields `NotShortable`; a shortable asset passes; cache hit avoids a second fetch. Implement the module (async fetch, TTL cache, injectable for tests). Green.
- [ ] **Side-aware bracket legs:** failing test — a short bracket with stop *below*/target *above* entry is rejected; stop *above*/target *below* passes (inverse of long). Implement in `validate.rs`. Green.
- [ ] **Gate recompute (the must-not-be-wrong step):** failing proptest — for random E,S,T with short geometry, recomputed `risk=S−E`, `reward=E−T`, `max_loss_pct=(S−E)/E`, and `StatedNeqRecomputed` fires iff stated≠recomputed; long direction unchanged. Implement in `promotion/geometry.rs`. Green.
- [ ] `clippy -D warnings`, fmt clean. Commit.

### Task 5: Close/flatten auto buy-to-cover

**Files:**
- Modify: `services/core-api/src/submit/close.rs` (`closeable_qty` → side-aware, returns side+qty)
- Modify: `services/core-api/src/submit/http.rs` (`close_position` branches on net-position sign)
- Modify: `services/core-api/src/admin/flatten.rs` (`build_emergency_close` side from sign; remove the short-reject early return)
- Test: unit tests for side-aware close in `close.rs`; flatten sign-branch test

**Interfaces:**
- Consumes: signed `net_position` (already exists).

- [ ] Failing tests: long ledger → `("sell", min(ledger, avail))`; short ledger → `("buy", abs(ledger))`; flat → nothing closeable; emergency flatten covers a short (buy) instead of erroring. Run, fail.
- [ ] Implement side-aware `closeable_qty` (return `(side, qty)`), update `close_position` + `flatten` to branch on sign; TIF stays asset-class-derived. Green. Commit.

### Task 6: bot-runtime sink honors side

**Files:**
- Modify: `services/bot-runtime/src/sink.rs` (`intent_to_action`/`build_enter_body` use `Enter.side`; open short = `"sell"`)
- Test: `bot-runtime` sink tests — a short `Enter` builds a `sell` open; `Exit` routes through side-aware close

- [ ] Failing test: `Intent::Enter{side: Short}` → order body `side:"sell"`; long → `"buy"`. Run, fail.
- [ ] Implement (stop discarding `side`). Green. Commit.

### Task 7: Timescale-backed backtester BarSource (independent)

**Files:**
- Create: `tools/backtester/src/timescale_bars.rs` (async `fetch_bars` over `md_bars_1m`, `MARKETDATA_DB`, decimal OHLCV → `spec_engine::Bar` — mirrors `agent-runner factory/bars.rs`)
- Modify: `tools/backtester/src/main.rs` (CLI: `--instrument/--from/--to/--span` as an alternative to `--bars <file>`; async fetch → existing `run_backtest(spec, &bars, cfg)` slice)
- Test: postgres-gated `#[ignore]` integration test (seed md_bars_1m, fetch, assert), like the factory bars test

**Interfaces:**
- Produces: `Vec<spec_engine::Bar>` fed to the existing `run_backtest` slice API — NO `block_on`, NO `BarSource` trait change.

- [ ] Failing (postgres-gated) test: seeded `md_bars_1m` rows fetch back in ts order with decimal OHLCV. Run (ignored).
- [ ] Implement async reader + CLI wiring (mutually-exclusive arg group with `--bars`). Green (`cargo build`, unit tests; ignored PG test documented). Commit.

---

## Notes for the executor
- Dispatch one implementer per task, sequentially (never parallel — shared crates). Task review (spec + quality) after each; whole-branch review at the end.
- Task 4 is the money slice — insist on the proptest over both directions before marking complete.
- After each task: append `Task N: complete (...)` to `.superpowers/sdd/progress.md`.
- Existing long behavior must stay byte-identical (goldens untouched, long golden backtest unchanged).
