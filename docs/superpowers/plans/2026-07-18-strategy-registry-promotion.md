# Strategy Registry + Promotion Gates Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build Phase 3 Slice M — the deterministic substrate the phase-4 LLM
strategy factory will write to and read from: a pure promotion-gate library
(`crates/promotion`) that recomputes every derived risk/reward metric from a
strategy spec's own geometry and gates on it (never trusting a model-stated
claim), an offline CLI (`tools/promote`) that runs that gate plus a backtest
gate and assembles a `PromotionReport`, and a persisted, versioned strategy
registry in `services/core-api` that stores candidates and their promotion
history. No LLM code lands in this slice — this is the deterministic gauntlet
Phase 4 plugs into.

**Architecture:** `crates/promotion` is a pure, IO-free `Decimal` library
(geometry recompute → sidecar-claim comparison → threshold gates →
`GateReport`). `tools/backtester` gains a thin `lib.rs` surface
(`run_backtest`) so `tools/promote` can drive the exact same backtest engine
in-process — no subprocess, fully deterministic. `tools/promote` composes the
geometry gate + backtest gate into a `PromotionReport` and, with `--submit`,
POSTs it to a new `services/core-api/src/strategy_registry/` subdomain
(Postgres, migration `0005_strategy_registry.sql`) mounted behind the
existing slice-L `require_auth` middleware.

**Tech Stack:** Rust workspace crates (`rust_decimal`, `serde`/`serde_json`,
`sqlx` + Postgres, `axum`, `clap`, `reqwest::blocking`). No new external
services, no proto changes, no LLM calls.

## Global Constraints

- **Never trust model-stated numbers.** ALWAYS recompute every derived metric
  from spec geometry and gate on the *recomputed* value even when a stated
  claim is present; `stated ≠ recomputed` is itself an enforced violation
  (LESSONS `48cef61` / DECISIONS ADR-16). Keystone case: a spec whose geometry
  computes R:R 1.37 with a stated claim of 2.5 must be flagged AND fail the
  enforced floor.
- **Money is never a float.** `rust_decimal::Decimal` in code; `numeric` in
  Postgres; every spec `f64` param converts to `Decimal` at the boundary.
- **Additive-only.** The strategy spec schema (v0.1 and v0.2) is UNTOUCHED —
  stated claims are a sidecar object, never inside the spec. Only a new
  migration `0005_strategy_registry.sql` is added; existing `oms`/`submit`/
  `auth`/`admin` subdomains and every published topic/schema are unchanged.
  No proto change.
- **Determinism.** Same spec + same bars + same config → an identical
  `PromotionReport` and verdict, byte-for-byte.
- **Backtester goldens stay byte-stable** after the `lib.rs` lift — no
  behavior change, only code relocation + visibility changes.
- **One order path unaffected.** The registry is a store + gate; it never
  touches order flow. bot-runtime's file-based spec loader is unchanged.
- **The spec stays strict; claims are lenient intermediate data.** Candidate
  specs are validated via `contracts::spec::parse_any` (reject/retry). The
  sidecar `StatedMetrics` is optional, lenient input (an agent's claim, never
  trusted), so it carries no `deny_unknown_fields`.
- **Workspace lints are a hard gate.** Every task's final verification step
  MUST run BOTH `cargo fmt --all --check` AND
  `cargo clippy --workspace --all-targets -- -D warnings` — not clippy alone.
- **Git hygiene.** Stage explicit paths, never `git add -A`. One
  conventional-commit commit per task.

---

## File Structure

```
crates/promotion/                       NEW — pure gate library
  Cargo.toml
  src/
    lib.rs                              module wiring only
    geometry.rs                         RecomputedMetrics + recompute() (Task 1)
    claims.rs                           StatedMetrics sidecar (Task 2)
    check.rs                            GateConfig/Violation/GateReport/check() (Task 2)
                                         + BacktestThresholds/fold_backtest_gates (Task 4)

tools/backtester/                       MODIFIED — lib surface lift (Task 3)
  src/
    lib.rs                              NEW — pub mod wiring + re-exports
    run.rs                              NEW — run_inputs/resolve_single_symbol/
                                         run_backtest + all relocated golden tests
    main.rs                             REWRITTEN — thin CLI wrapper only
    bars.rs, engine.rs, fills.rs,        UNCHANGED (already pub at file level;
    metrics.rs, portfolio.rs, report.rs  only their `mod` wrapper moves)

tools/promote/                          NEW — offline promotion-runner CLI
  Cargo.toml
  src/
    main.rs                             Cli + run() + assembly (Task 5) + --submit (Task 8)
    report.rs                           PromotionReport/BacktestSummary (Task 5)
    submit.rs                           NEW — --submit POST wiring (Task 8)

services/core-api/
  migrations/
    0005_strategy_registry.sql          NEW (Task 6)
  src/
    lib.rs                              MODIFIED — + pub mod strategy_registry (Task 6)
    strategy_registry/
      mod.rs                            NEW (Task 6, extended Task 7)
      db.rs                             NEW — strategies/strategy_promotions IO (Task 6)
      http.rs                           NEW — /strategies endpoints (Task 7)
    main.rs                             MODIFIED — wire strategy_registry router (Task 7)
  Cargo.toml                            MODIFIED — chrono "serde" feature (Task 6)
  tests/
    strategy_registry_db_it.rs          NEW — Postgres-gated (Task 6)

Cargo.toml                              MODIFIED — + crates/promotion (Task 1),
                                         + tools/promote (Task 5)
PLAN.md                                 MODIFIED — mark Slice M done (Task 9)
```

---

### Task 1: `crates/promotion` scaffold + geometry recompute

**Files:**
- Create: `crates/promotion/Cargo.toml`
- Create: `crates/promotion/src/lib.rs`
- Create: `crates/promotion/src/geometry.rs`
- Modify: `Cargo.toml` (root workspace members)

**Interfaces:**
- Consumes: `contracts::spec::{AnySpec, Kind, Risk, Sizing, DcaSpec}` (all
  pre-existing, read from `crates/contracts/src/spec.rs`).
- Produces (used by Task 2 and Task 5):
  `promotion::geometry::RecomputedMetrics { risk_reward: Option<Decimal>,
  max_loss_per_position_pct: Option<Decimal>, gross_exposure_fraction:
  Option<Decimal>, max_gross_exposure_cap: Decimal, daily_loss_kill_pct:
  Decimal, max_drawdown_kill_pct: Decimal, dca_exposure_usd: Option<Decimal> }`
  and `promotion::geometry::recompute(spec: &AnySpec) -> RecomputedMetrics`.

- [ ] **Step 1: Add the new crate to the workspace**

Read the current root `Cargo.toml` members list, then edit it:

```toml
[workspace]
resolver = "2"
members = [
    "crates/contracts",
    "crates/spec-engine",
    "crates/bus",
    "crates/marketdata",
    "crates/common",
    "crates/promotion",
    "services/feed-handlers",
    "services/consolidator",
    "services/core-api",
    "services/gateway",
    "services/bot-runtime",
    "services/agent-runner",
    "tools/replay",
    "tools/synth",
    "tools/backtester",
]
```

(Only the `"crates/promotion",` line is new — everything else is unchanged.)

- [ ] **Step 2: Create the crate manifest**

`crates/promotion/Cargo.toml`:

```toml
[package]
name = "promotion"
version.workspace = true
edition.workspace = true

[dependencies]
contracts = { path = "../contracts" }
rust_decimal = { workspace = true }
serde = { workspace = true }
```

- [ ] **Step 3: Write the failing geometry tests**

`crates/promotion/src/geometry.rs` (full file — tests only for now; the
functions under test don't exist yet, so this fails to compile):

```rust
//! Recompute derived risk/reward metrics straight from a strategy spec's
//! geometry — never from a model's stated claim (LESSONS `48cef61` /
//! DECISIONS ADR-16: "never trust model-stated numbers"). Pure, deterministic,
//! all `Decimal`; no IO.

use contracts::spec::{AnySpec, DcaSpec, Kind, Risk, Sizing};
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;
use serde::Serialize;

/// Every derived metric this crate recomputes from a spec's geometry. `None`
/// fields are honest "not applicable" markers, not zeros — a stop-only spec's
/// `risk_reward` is `None` ("no fixed target"), and DCA's
/// `max_loss_per_position_pct`/`gross_exposure_fraction` are `None` (DCA has
/// no per-position stop and no equity-fraction sizing to compare against
/// `Risk.max_gross_exposure` — see `dca_exposure_usd` for its own dollar-based
/// exposure instead).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct RecomputedMetrics {
    /// `take_profit_pct / stop_loss_pct` (nearest-target reward:risk). `None`
    /// when the spec has no `take_profit_pct` (a stop-only spec has no fixed
    /// target) or the spec kind is DCA (no per-position stop at all).
    pub risk_reward: Option<Decimal>,
    /// `stop_loss_pct × position_fraction` — the fraction of total equity a
    /// single stopped-out position can lose. `None` for DCA (no stop).
    pub max_loss_per_position_pct: Option<Decimal>,
    /// `position_fraction × Risk.max_positions` — total equity fraction if
    /// every allowed position were open at once. `None` for DCA (sizing is
    /// dollar-based, not an equity fraction — see `dca_exposure_usd`).
    pub gross_exposure_fraction: Option<Decimal>,
    /// `Risk.max_gross_exposure`, carried through unchanged (both kinds share
    /// the same `Risk` struct) so `check` can gate the recomputed exposure
    /// against the spec's OWN declared cap, not an external threshold.
    pub max_gross_exposure_cap: Decimal,
    /// `Risk.daily_loss_kill_pct`, carried through for kill-switch bounds gating.
    pub daily_loss_kill_pct: Decimal,
    /// `Risk.max_drawdown_kill_pct`, carried through for kill-switch bounds gating.
    pub max_drawdown_kill_pct: Decimal,
    /// DCA-only: the capped total notional exposure in dollars — `max_invested`
    /// if set, else `buy_amount * max_buys` if `max_buys` is set, else `None`
    /// (uncapped: a documented v1 exception, no dollar ceiling to gate on).
    /// `None` for signal_based specs (not applicable).
    pub dca_exposure_usd: Option<Decimal>,
}

/// `f64` spec params convert to `Decimal` at the boundary here (cardinal
/// principle: "money is never a float"). Deliberately `Decimal::from_f64`
/// (the shortest-round-trip conversion), NOT `from_f64_retain` —
/// spec-engine/backtester use `from_f64_retain` for internal fill-price
/// arithmetic where exactness-to-the-input-bits matters, but this crate's
/// output feeds human-facing promotion reports and stated-vs-recomputed
/// tolerance comparisons, where `from_f64_retain`'s full-binary-precision
/// noise (e.g. `5.48_f64` retains as `5.480000000000000426325641455`) would
/// corrupt an otherwise-exact comparison. A non-finite `f64` (NaN/Infinity)
/// cannot actually arise here: `serde_json` cannot represent either, so every
/// spec field that reaches this function already round-tripped through JSON.
fn f64_to_decimal(value: f64) -> Decimal {
    Decimal::from_f64(value).unwrap_or(Decimal::ZERO)
}

/// `Sizing::FixedFraction.position_pct` or `Sizing::VolTarget.max_position_pct`,
/// as a fraction (0..1, not a percent number).
fn position_fraction(sizing: &Sizing) -> Decimal {
    let pct = match sizing {
        Sizing::FixedFraction { position_pct } => *position_pct,
        Sizing::VolTarget {
            max_position_pct, ..
        } => *max_position_pct,
    };
    f64_to_decimal(pct) / Decimal::from(100)
}

/// Recompute every derived metric for the signal_based shape (v0.1's
/// `StrategySpec` and v0.2's `Kind::SignalBased` share this exact geometry:
/// `exit`/`sizing`/`risk`).
fn recompute_signal_based(
    stop_loss_pct: f64,
    take_profit_pct: Option<f64>,
    sizing: &Sizing,
    risk: &Risk,
) -> RecomputedMetrics {
    let stop = f64_to_decimal(stop_loss_pct);
    let risk_reward = take_profit_pct.map(|tp| {
        if stop.is_zero() {
            Decimal::ZERO
        } else {
            f64_to_decimal(tp) / stop
        }
    });
    let fraction = position_fraction(sizing);
    RecomputedMetrics {
        risk_reward,
        max_loss_per_position_pct: Some(stop * fraction),
        gross_exposure_fraction: Some(fraction * Decimal::from(risk.max_positions)),
        max_gross_exposure_cap: f64_to_decimal(risk.max_gross_exposure),
        daily_loss_kill_pct: f64_to_decimal(risk.daily_loss_kill_pct),
        max_drawdown_kill_pct: f64_to_decimal(risk.max_drawdown_kill_pct),
        dca_exposure_usd: None,
    }
}

/// DCA has no per-position stop (documented exception — no R:R, no
/// `max_loss_per_position_pct`, no equity-fraction `gross_exposure_fraction`);
/// its exposure is dollar-capped instead (`dca_exposure_usd`).
fn recompute_dca(dca: &DcaSpec) -> RecomputedMetrics {
    let dca_exposure_usd = dca
        .max_invested
        .or_else(|| dca.max_buys.map(|n| dca.buy_amount * Decimal::from(n)));
    RecomputedMetrics {
        risk_reward: None,
        max_loss_per_position_pct: None,
        gross_exposure_fraction: None,
        max_gross_exposure_cap: f64_to_decimal(dca.risk.max_gross_exposure),
        daily_loss_kill_pct: f64_to_decimal(dca.risk.daily_loss_kill_pct),
        max_drawdown_kill_pct: f64_to_decimal(dca.risk.max_drawdown_kill_pct),
        dca_exposure_usd,
    }
}

/// Recompute every derived metric from `spec`'s geometry, dispatching on
/// version/kind. Never IO, never reads a stated claim — that comparison is
/// `check`'s job (Task 2).
pub fn recompute(spec: &AnySpec) -> RecomputedMetrics {
    match spec {
        AnySpec::V1(v1) => recompute_signal_based(
            v1.exit.stop_loss_pct,
            v1.exit.take_profit_pct,
            &v1.sizing,
            &v1.risk,
        ),
        AnySpec::V2(v2) => match &v2.kind {
            Kind::SignalBased(body) => recompute_signal_based(
                body.exit.stop_loss_pct,
                body.exit.take_profit_pct,
                &body.sizing,
                &body.risk,
            ),
            Kind::Dca(dca) => recompute_dca(dca),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::{
        Cadence, DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule, Signal,
        Sizing, SpecAssetClass, StrategySpec, StrategySpecV2, Timeframe, Universe, UniverseStatic,
    };

    fn risk(max_positions: u32, max_gross_exposure: f64) -> Risk {
        Risk {
            max_positions,
            max_gross_exposure,
            daily_loss_kill_pct: 5.0,
            max_drawdown_kill_pct: 25.0,
            venue_deviation_max_bps: None,
        }
    }

    fn v1_spec(
        stop_loss_pct: f64,
        take_profit_pct: Option<f64>,
        position_pct: f64,
        max_positions: u32,
        max_gross_exposure: f64,
    ) -> StrategySpec {
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "geometry-test".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![Signal::SmaCross {
                id: "x".to_string(),
                fast: 1,
                slow: 2,
            }],
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
                stop_loss_pct,
                take_profit_pct,
                trailing_stop_pct: None,
                time_stop_bars: None,
            },
            sizing: Sizing::FixedFraction { position_pct },
            risk: risk(max_positions, max_gross_exposure),
            schedule: Schedule {
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    #[test]
    fn recomputes_the_legacy_48cef61_geometry_as_137_risk_reward() {
        // The legacy bug: a model claimed R:R 2.5 while the spec's own
        // geometry (take_profit=5.48%, stop=4%) computes 1.37. This test
        // proves the GEOMETRY side of that fixture recomputes to exactly
        // 1.37 — Task 2's keystone test adds the stated=2.5 claim and
        // asserts the flag+fail.
        let spec = AnySpec::V1(v1_spec(4.0, Some(5.48), 25.0, 5, 1.0));
        let m = recompute(&spec);
        assert_eq!(m.risk_reward, Some(Decimal::new(137, 2)));
    }

    #[test]
    fn stop_only_spec_has_no_fixed_target_so_risk_reward_is_none() {
        let spec = AnySpec::V1(v1_spec(4.0, None, 25.0, 5, 1.0));
        let m = recompute(&spec);
        assert_eq!(m.risk_reward, None);
    }

    #[test]
    fn max_loss_per_position_is_stop_times_position_fraction() {
        let spec = AnySpec::V1(v1_spec(4.0, Some(5.48), 25.0, 5, 1.0));
        let m = recompute(&spec);
        // 4% stop * 25% position size = 1.00% of equity at risk per position.
        assert_eq!(m.max_loss_per_position_pct, Some(Decimal::ONE));
    }

    #[test]
    fn gross_exposure_is_position_fraction_times_max_positions() {
        let spec = AnySpec::V1(v1_spec(4.0, Some(5.48), 25.0, 5, 1.0));
        let m = recompute(&spec);
        // 25% * 5 positions = 125% of equity if every position were open at once.
        assert_eq!(m.gross_exposure_fraction, Some(Decimal::new(125, 2)));
        assert_eq!(m.max_gross_exposure_cap, Decimal::ONE);
    }

    #[test]
    fn kill_switch_bounds_are_carried_through_unchanged() {
        let spec = AnySpec::V1(v1_spec(4.0, Some(5.48), 25.0, 5, 1.0));
        let m = recompute(&spec);
        assert_eq!(m.daily_loss_kill_pct, Decimal::from(5));
        assert_eq!(m.max_drawdown_kill_pct, Decimal::from(25));
    }

    #[test]
    fn vol_target_sizing_uses_max_position_pct() {
        let mut spec = v1_spec(4.0, Some(5.48), 0.0, 5, 1.0);
        spec.sizing = Sizing::VolTarget {
            annual_vol_target_pct: 15.0,
            max_position_pct: 10.0,
        };
        let m = recompute(&AnySpec::V1(spec));
        // 4% * 10% = 0.40% of equity at risk per position.
        assert_eq!(m.max_loss_per_position_pct, Some(Decimal::new(40, 2)));
    }

    fn dca_spec(buy_amount: Decimal, max_buys: Option<u32>, max_invested: Option<Decimal>) -> DcaSpec {
        DcaSpec {
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::Crypto,
                symbols: vec!["BTC-USD.X".to_string()],
            }),
            buy_amount,
            cadence: Cadence::EveryNBars { every_n_bars: 7 },
            max_buys,
            max_invested,
            take_profit_pct: None,
            risk: risk(1, 1.0),
            schedule: Schedule {
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    fn v2_dca(dca: DcaSpec) -> AnySpec {
        AnySpec::V2(StrategySpecV2 {
            spec_version: "0.2".to_string(),
            id: "dca-geometry-test".to_string(),
            name: None,
            notes: None,
            kind: Kind::Dca(dca),
        })
    }

    #[test]
    fn dca_has_no_risk_reward_and_no_per_position_stop_metrics() {
        let spec = v2_dca(dca_spec(Decimal::from(100), Some(52), Some(Decimal::from(5200))));
        let m = recompute(&spec);
        assert_eq!(m.risk_reward, None);
        assert_eq!(m.max_loss_per_position_pct, None);
        assert_eq!(m.gross_exposure_fraction, None);
    }

    #[test]
    fn dca_exposure_prefers_max_invested_when_set() {
        let spec = v2_dca(dca_spec(Decimal::from(100), Some(52), Some(Decimal::from(5200))));
        let m = recompute(&spec);
        assert_eq!(m.dca_exposure_usd, Some(Decimal::from(5200)));
    }

    #[test]
    fn dca_exposure_falls_back_to_buy_amount_times_max_buys_without_max_invested() {
        let spec = v2_dca(dca_spec(Decimal::from(100), Some(52), None));
        let m = recompute(&spec);
        assert_eq!(m.dca_exposure_usd, Some(Decimal::from(5200)));
    }

    #[test]
    fn dca_exposure_is_none_when_uncapped() {
        let spec = v2_dca(dca_spec(Decimal::from(100), None, None));
        let m = recompute(&spec);
        assert_eq!(m.dca_exposure_usd, None);
    }

    #[test]
    fn recompute_is_deterministic() {
        let spec = AnySpec::V1(v1_spec(4.0, Some(5.48), 25.0, 5, 1.0));
        assert_eq!(recompute(&spec), recompute(&spec));
    }
}
```

- [ ] **Step 4: Wire the crate root**

`crates/promotion/src/lib.rs`:

```rust
//! `crates/promotion` — the deterministic promotion gate: recompute every
//! derived metric from a strategy spec's own geometry (never trust a
//! model-stated claim), compare against an optional sidecar claim, and gate
//! on thresholds. Pure: no IO, no clock, no RNG — every type is `Decimal`.
//! Shared by `tools/promote` (Phase 3) and, later, `agent-runner` (Phase 4).
//! See `docs/superpowers/specs/2026-07-18-strategy-registry-promotion-design.md`.

pub mod geometry;
```

- [ ] **Step 5: Run the tests — verify they FAIL first, then pass**

Run: `cargo test -p promotion 2>&1 | tail -20`
Expected (before Step 3/4 are both in place, if run mid-edit): compile error
(`recompute`/`RecomputedMetrics` not found). Once both files above are saved:

Expected: `test result: ok. 11 passed; 0 failed`

- [ ] **Step 6: Format + lint**

Run: `cargo fmt --all --check`
Expected: no output (clean).

Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: `Finished` with no warnings.

- [ ] **Step 7: Commit**

```bash
git add Cargo.toml crates/promotion/Cargo.toml crates/promotion/src/lib.rs crates/promotion/src/geometry.rs
git commit -m "feat(promotion): scaffold crates/promotion + geometry recompute"
```

---

### Task 2: `claims` sidecar + `check` gate (the keystone)

**Files:**
- Create: `crates/promotion/src/claims.rs`
- Create: `crates/promotion/src/check.rs`
- Modify: `crates/promotion/src/lib.rs`
- Modify: `crates/promotion/Cargo.toml` (add `serde_json` dev-dependency)

**Interfaces:**
- Consumes: `promotion::geometry::RecomputedMetrics` (Task 1).
- Produces (used by Task 4, Task 5, Task 7):
  `promotion::claims::StatedMetrics { risk_reward: Option<Decimal>,
  expected_return_pct: Option<Decimal>, max_loss_pct: Option<Decimal> }`;
  `promotion::check::{GateConfig, Verdict, Violation, GateReport, check}` with
  `pub fn check(recomputed: RecomputedMetrics, stated: Option<StatedMetrics>,
  config: &GateConfig) -> GateReport`.

- [ ] **Step 1: Write the failing sidecar-claim test**

`crates/promotion/src/claims.rs` (full file):

```rust
//! The sidecar stated-metrics claim — an agent's (untrusted) assertion about
//! its own strategy, carried ALONGSIDE the spec, never inside it (the spec
//! schema stays additive-only/untouched). Every field optional: a candidate
//! may carry none, some, or all of them. Lenient by design (LESSONS: "the
//! spec stays strict; claims are lenient intermediate data") — no
//! `deny_unknown_fields`, so an agent-authored superset of fields still
//! deserializes.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct StatedMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_reward: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_return_pct: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_loss_pct: Option<Decimal>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_with_every_field_absent() {
        let claims: StatedMetrics = serde_json::from_str("{}").unwrap();
        assert_eq!(claims, StatedMetrics::default());
    }

    #[test]
    fn deserializes_a_partial_claim() {
        let claims: StatedMetrics = serde_json::from_str(r#"{"risk_reward": "2.5"}"#).unwrap();
        assert_eq!(claims.risk_reward, Some(Decimal::new(25, 1)));
        assert_eq!(claims.expected_return_pct, None);
    }

    #[test]
    fn tolerates_an_unknown_field_lenient_intermediate_data() {
        let claims: StatedMetrics =
            serde_json::from_str(r#"{"risk_reward": "2.5", "confidence": "high"}"#).unwrap();
        assert_eq!(claims.risk_reward, Some(Decimal::new(25, 1)));
    }
}
```

- [ ] **Step 2: Add the dev-dependency and wire the module**

Edit `crates/promotion/Cargo.toml` to add:

```toml
[dev-dependencies]
serde_json = { workspace = true }
```

Edit `crates/promotion/src/lib.rs` to add `pub mod claims;` after `pub mod geometry;`:

```rust
pub mod claims;
pub mod geometry;
```

- [ ] **Step 3: Run the claims tests**

Run: `cargo test -p promotion claims:: 2>&1 | tail -10`
Expected: `test result: ok. 3 passed; 0 failed`

- [ ] **Step 4: Write the failing check-gate tests (the keystone)**

`crates/promotion/src/check.rs` (full file):

```rust
//! Compare `geometry::recompute`'s output against an optional sidecar claim
//! and gate on configured thresholds. "Never trust model-stated numbers"
//! (LESSONS `48cef61` / DECISIONS ADR-16): the recomputed value is ALWAYS
//! what gates the verdict, even when a claim is present — `stated ≠
//! recomputed` is itself an (enforced-by-default) violation, so a stated lie
//! can never bypass the floor the way it did in the legacy system.

use rust_decimal::Decimal;
use serde::Serialize;

use crate::claims::StatedMetrics;
use crate::geometry::RecomputedMetrics;

/// Every threshold + the tolerance + enforce/shadow switches, one place.
/// Defaults are deliberately conservative; a caller (`tools/promote`, a
/// future agent-runner) can override any of them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GateConfig {
    pub stated_tolerance: Decimal,
    pub min_risk_reward: Decimal,
    pub max_loss_per_position_ceiling_pct: Decimal,
    pub enforce_stated_mismatch: bool,
    pub enforce_risk_reward_floor: bool,
    pub enforce_max_loss_ceiling: bool,
    pub enforce_gross_exposure_cap: bool,
    pub enforce_kill_switch_bounds: bool,
}

impl Default for GateConfig {
    /// Mirrors the legacy shadow-then-enforce rollout: `stated ≠ recomputed`
    /// and kill-switch bounds are enforced from day one (the exact bug class
    /// that motivated this crate); the numeric threshold gates start
    /// enforced too but with a conservative floor/ceiling a caller can
    /// shadow-mode by flipping the matching `enforce_*` flag to `false`
    /// without touching the threshold itself.
    fn default() -> Self {
        Self {
            stated_tolerance: Decimal::new(1, 2), // 0.01
            min_risk_reward: Decimal::new(15, 1), // 1.5
            max_loss_per_position_ceiling_pct: Decimal::from(5),
            enforce_stated_mismatch: true,
            enforce_risk_reward_floor: true,
            enforce_max_loss_ceiling: true,
            enforce_gross_exposure_cap: true,
            enforce_kill_switch_bounds: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Verdict {
    Pass,
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum StatedMetric {
    RiskReward,
    MaxLossPct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum KillSwitchField {
    DailyLossKillPct,
    MaxDrawdownKillPct,
}

/// One gate failure or flag. Every variant carries `enforce` — `true` means
/// this violation fails the verdict; `false` records it for visibility only
/// (the legacy system's shadow-mode pattern, generalized to every gate here).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub enum Violation {
    /// A stated claim disagrees with the geometry-recomputed value — flagged
    /// EVEN THOUGH a value was recomputed (the structural fix for the legacy
    /// bug, which only recomputed when the model omitted a number).
    /// `recomputed = None` covers "stated a number against a spec with no
    /// fixed target" (e.g. R:R claimed on a stop-only spec).
    StatedNeqRecomputed {
        metric: StatedMetric,
        stated: Decimal,
        recomputed: Option<Decimal>,
        enforce: bool,
    },
    RiskRewardBelowMin {
        recomputed: Decimal,
        min: Decimal,
        enforce: bool,
    },
    MaxLossAboveCeiling {
        recomputed: Decimal,
        ceiling: Decimal,
        enforce: bool,
    },
    GrossExposureExceedsCap {
        recomputed: Decimal,
        cap: Decimal,
        enforce: bool,
    },
    KillSwitchOutOfBounds {
        field: KillSwitchField,
        value: Decimal,
        enforce: bool,
    },
}

impl Violation {
    pub fn is_enforced(&self) -> bool {
        match self {
            Violation::StatedNeqRecomputed { enforce, .. }
            | Violation::RiskRewardBelowMin { enforce, .. }
            | Violation::MaxLossAboveCeiling { enforce, .. }
            | Violation::GrossExposureExceedsCap { enforce, .. }
            | Violation::KillSwitchOutOfBounds { enforce, .. } => *enforce,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GateReport {
    pub recomputed: RecomputedMetrics,
    pub stated: Option<StatedMetrics>,
    pub violations: Vec<Violation>,
    pub verdict: Verdict,
}

fn verdict_of(violations: &[Violation]) -> Verdict {
    if violations.iter().any(Violation::is_enforced) {
        Verdict::Fail
    } else {
        Verdict::Pass
    }
}

/// `|stated - recomputed| > tolerance`, OR a stated value against a `None`
/// recompute (no fixed target/no per-position stop to compare against) — both
/// are `stated ≠ recomputed`.
fn mismatches(stated: Decimal, recomputed: Option<Decimal>, tolerance: Decimal) -> bool {
    match recomputed {
        Some(r) => (stated - r).abs() > tolerance,
        None => true,
    }
}

fn check_stated(
    stated: &StatedMetrics,
    recomputed: &RecomputedMetrics,
    config: &GateConfig,
    out: &mut Vec<Violation>,
) {
    if let Some(claimed_rr) = stated.risk_reward {
        if mismatches(claimed_rr, recomputed.risk_reward, config.stated_tolerance) {
            out.push(Violation::StatedNeqRecomputed {
                metric: StatedMetric::RiskReward,
                stated: claimed_rr,
                recomputed: recomputed.risk_reward,
                enforce: config.enforce_stated_mismatch,
            });
        }
    }
    if let Some(claimed_loss) = stated.max_loss_pct {
        if mismatches(
            claimed_loss,
            recomputed.max_loss_per_position_pct,
            config.stated_tolerance,
        ) {
            out.push(Violation::StatedNeqRecomputed {
                metric: StatedMetric::MaxLossPct,
                stated: claimed_loss,
                recomputed: recomputed.max_loss_per_position_pct,
                enforce: config.enforce_stated_mismatch,
            });
        }
    }
    // `expected_return_pct` has no geometry-level counterpart — it is
    // compared against the BACKTEST'S recomputed total return by
    // `tools/promote` (Task 5), not here.
}

fn check_risk_reward_floor(m: &RecomputedMetrics, config: &GateConfig, out: &mut Vec<Violation>) {
    if let Some(rr) = m.risk_reward {
        if rr < config.min_risk_reward {
            out.push(Violation::RiskRewardBelowMin {
                recomputed: rr,
                min: config.min_risk_reward,
                enforce: config.enforce_risk_reward_floor,
            });
        }
    }
}

fn check_max_loss_ceiling(m: &RecomputedMetrics, config: &GateConfig, out: &mut Vec<Violation>) {
    if let Some(loss) = m.max_loss_per_position_pct {
        if loss > config.max_loss_per_position_ceiling_pct {
            out.push(Violation::MaxLossAboveCeiling {
                recomputed: loss,
                ceiling: config.max_loss_per_position_ceiling_pct,
                enforce: config.enforce_max_loss_ceiling,
            });
        }
    }
}

/// Compares the recomputed exposure against the SPEC'S OWN declared cap
/// (`RecomputedMetrics.max_gross_exposure_cap`, from `Risk.max_gross_exposure`)
/// — a self-consistency check on the spec's geometry, not an external
/// threshold (design: "position_fraction × Risk.max_positions vs
/// Risk.max_gross_exposure").
fn check_gross_exposure_cap(m: &RecomputedMetrics, config: &GateConfig, out: &mut Vec<Violation>) {
    if let Some(exposure) = m.gross_exposure_fraction {
        if exposure > m.max_gross_exposure_cap {
            out.push(Violation::GrossExposureExceedsCap {
                recomputed: exposure,
                cap: m.max_gross_exposure_cap,
                enforce: config.enforce_gross_exposure_cap,
            });
        }
    }
}

fn check_kill_switch_bounds(m: &RecomputedMetrics, config: &GateConfig, out: &mut Vec<Violation>) {
    let zero = Decimal::ZERO;
    let hundred = Decimal::from(100);
    if m.daily_loss_kill_pct <= zero || m.daily_loss_kill_pct >= hundred {
        out.push(Violation::KillSwitchOutOfBounds {
            field: KillSwitchField::DailyLossKillPct,
            value: m.daily_loss_kill_pct,
            enforce: config.enforce_kill_switch_bounds,
        });
    }
    if m.max_drawdown_kill_pct <= zero || m.max_drawdown_kill_pct >= hundred {
        out.push(Violation::KillSwitchOutOfBounds {
            field: KillSwitchField::MaxDrawdownKillPct,
            value: m.max_drawdown_kill_pct,
            enforce: config.enforce_kill_switch_bounds,
        });
    }
}

/// Run every gate over an already-recomputed spec + an optional stated
/// claim, returning the full report. The verdict is `Fail` iff any violation
/// is enforced — a shadow-mode-only violation (`enforce: false`) is still
/// recorded but never fails the gate.
pub fn check(
    recomputed: RecomputedMetrics,
    stated: Option<StatedMetrics>,
    config: &GateConfig,
) -> GateReport {
    let mut violations = Vec::new();
    if let Some(s) = &stated {
        check_stated(s, &recomputed, config, &mut violations);
    }
    check_risk_reward_floor(&recomputed, config, &mut violations);
    check_max_loss_ceiling(&recomputed, config, &mut violations);
    check_gross_exposure_cap(&recomputed, config, &mut violations);
    check_kill_switch_bounds(&recomputed, config, &mut violations);
    let verdict = verdict_of(&violations);
    GateReport {
        recomputed,
        stated,
        violations,
        verdict,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_metrics() -> RecomputedMetrics {
        RecomputedMetrics {
            risk_reward: Some(Decimal::new(137, 2)), // 1.37, the legacy fixture
            max_loss_per_position_pct: Some(Decimal::ONE),
            gross_exposure_fraction: Some(Decimal::new(125, 2)),
            max_gross_exposure_cap: Decimal::new(15, 1),
            daily_loss_kill_pct: Decimal::from(5),
            max_drawdown_kill_pct: Decimal::from(25),
            dca_exposure_usd: None,
        }
    }

    #[test]
    fn the_legacy_48cef61_stated_lie_is_flagged_and_fails_the_verdict() {
        // The exact legacy bug: geometry recomputes R:R=1.37, the model
        // (falsely) claims 2.5. The old gate only recomputed when the model
        // OMITTED a number, so a stated lie sailed through; this gate
        // ALWAYS recomputes and compares, so the lie is caught even though a
        // recomputed value existed all along.
        let stated = StatedMetrics {
            risk_reward: Some(Decimal::new(25, 1)), // 2.5
            expected_return_pct: None,
            max_loss_pct: None,
        };
        let report = check(base_metrics(), Some(stated), &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report.violations.iter().any(|v| matches!(
            v,
            Violation::StatedNeqRecomputed {
                metric: StatedMetric::RiskReward,
                stated,
                recomputed: Some(r),
                enforce: true,
            } if *stated == Decimal::new(25, 1) && *r == Decimal::new(137, 2)
        )));
    }

    #[test]
    fn a_stated_risk_reward_against_a_none_recompute_is_flagged() {
        let mut metrics = base_metrics();
        metrics.risk_reward = None; // stop-only spec
        let stated = StatedMetrics {
            risk_reward: Some(Decimal::new(25, 1)),
            expected_return_pct: None,
            max_loss_pct: None,
        };
        let report = check(metrics, Some(stated), &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::StatedNeqRecomputed { recomputed: None, .. })));
    }

    #[test]
    fn a_stated_claim_within_tolerance_is_not_flagged() {
        let stated = StatedMetrics {
            risk_reward: Some(Decimal::new(1371, 3)), // 1.371, within 0.01 of 1.37
            expected_return_pct: None,
            max_loss_pct: None,
        };
        let report = check(base_metrics(), Some(stated), &GateConfig::default());
        assert!(report
            .violations
            .iter()
            .all(|v| !matches!(v, Violation::StatedNeqRecomputed { .. })));
    }

    #[test]
    fn no_stated_claim_means_no_stated_mismatch_violations() {
        let report = check(base_metrics(), None, &GateConfig::default());
        assert!(report
            .violations
            .iter()
            .all(|v| !matches!(v, Violation::StatedNeqRecomputed { .. })));
    }

    #[test]
    fn risk_reward_below_the_configured_floor_fails() {
        let mut metrics = base_metrics();
        metrics.risk_reward = Some(Decimal::ONE); // 1.0 < default min 1.5
        let report = check(metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::RiskRewardBelowMin { enforce: true, .. })));
    }

    #[test]
    fn a_shadow_mode_violation_is_recorded_but_does_not_fail_the_verdict() {
        let mut metrics = base_metrics();
        metrics.risk_reward = Some(Decimal::ONE);
        let mut config = GateConfig::default();
        config.enforce_risk_reward_floor = false;
        let report = check(metrics, None, &config);
        assert_eq!(report.verdict, Verdict::Pass);
        assert!(report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::RiskRewardBelowMin { enforce: false, .. })));
    }

    #[test]
    fn max_loss_above_the_ceiling_fails() {
        let mut metrics = base_metrics();
        metrics.max_loss_per_position_pct = Some(Decimal::from(10)); // > 5% default ceiling
        let report = check(metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
    }

    #[test]
    fn gross_exposure_above_the_spec_declared_cap_fails() {
        let mut metrics = base_metrics();
        metrics.gross_exposure_fraction = Some(Decimal::from(2)); // > 1.5 declared cap
        let report = check(metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
    }

    #[test]
    fn kill_switch_bounds_out_of_range_fails() {
        let mut metrics = base_metrics();
        metrics.daily_loss_kill_pct = Decimal::ZERO; // not in (0, 100)
        let report = check(metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report.violations.iter().any(|v| matches!(
            v,
            Violation::KillSwitchOutOfBounds {
                field: KillSwitchField::DailyLossKillPct,
                ..
            }
        )));
    }

    #[test]
    fn a_clean_spec_with_no_claim_passes() {
        let report = check(base_metrics(), None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Pass);
        assert!(report.violations.is_empty());
    }

    #[test]
    fn dca_geometry_with_no_claim_passes_without_gating_on_none_fields() {
        let dca_metrics = RecomputedMetrics {
            risk_reward: None,
            max_loss_per_position_pct: None,
            gross_exposure_fraction: None,
            max_gross_exposure_cap: Decimal::ONE,
            daily_loss_kill_pct: Decimal::from(5),
            max_drawdown_kill_pct: Decimal::from(25),
            dca_exposure_usd: Some(Decimal::from(5200)),
        };
        let report = check(dca_metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Pass);
        assert!(report.violations.is_empty());
    }

    #[test]
    fn check_is_deterministic() {
        let stated = StatedMetrics {
            risk_reward: Some(Decimal::new(25, 1)),
            expected_return_pct: None,
            max_loss_pct: None,
        };
        let a = check(base_metrics(), Some(stated), &GateConfig::default());
        let b = check(base_metrics(), Some(stated), &GateConfig::default());
        assert_eq!(a, b);
    }
}
```

- [ ] **Step 5: Wire the crate root**

Edit `crates/promotion/src/lib.rs` to its final form for this task:

```rust
pub mod check;
pub mod claims;
pub mod geometry;
```

- [ ] **Step 6: Run the tests**

Run: `cargo test -p promotion 2>&1 | tail -25`
Expected: `test result: ok. 26 passed; 0 failed` (11 geometry + 3 claims + 12 check).

- [ ] **Step 7: Format + lint**

Run: `cargo fmt --all --check`
Expected: no output.

Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: `Finished` with no warnings.

- [ ] **Step 8: Commit**

```bash
git add crates/promotion/Cargo.toml crates/promotion/src/lib.rs crates/promotion/src/claims.rs crates/promotion/src/check.rs
git commit -m "feat(promotion): stated-claim comparison + threshold gates (48cef61 keystone)"
```

---

### Task 3: `tools/backtester` lib surface lift

No behavior change — this task relocates existing code so `tools/promote`
can call the backtest pipeline in-process. Every golden test's assertions
stay byte-for-byte identical; only module visibility and file location move.

**Files:**
- Create: `tools/backtester/src/lib.rs`
- Create: `tools/backtester/src/run.rs` (relocates `RunInputs`/`run_inputs`/
  `resolve_single_symbol` + the ENTIRE existing `#[cfg(test)] mod tests` block
  out of `main.rs`, verbatim, plus one new test)
- Modify: `tools/backtester/src/main.rs` (rewritten to a thin CLI wrapper —
  all business logic and tests removed, since they now live in `run.rs`)
- No change: `bars.rs`, `engine.rs`, `fills.rs`, `metrics.rs`, `portfolio.rs`,
  `report.rs` (every top-level item in them is already `pub` or `pub(crate)`;
  only their `mod` declaration moves from `main.rs` to `lib.rs`)

**Interfaces:**
- Consumes: nothing new (same `contracts`/`spec-engine` surface as before).
- Produces (used by Task 5 `tools/promote`):
  `backtester::{run_backtest, BacktestConfig}` with
  `pub fn run_backtest(any_spec: &AnySpec, raw_bars: &[spec_engine::Bar], cfg:
  &BacktestConfig) -> anyhow::Result<Report>`; `backtester::bars::{BarSource,
  NdjsonBarSource}`; `backtester::Report`; `backtester::Metrics` (via
  `backtester::report::Report`/`backtester::metrics::Metrics`, both `pub mod`).

- [ ] **Step 1: Create `lib.rs`**

`tools/backtester/src/lib.rs`:

```rust
//! Library surface for the backtester: `run_backtest` drives the exact same
//! spec-engine pipeline `main.rs`'s CLI wraps — Slice M's small lift so
//! `tools/promote` (and any future gate) can call the backtester directly,
//! deterministically, with no subprocess. No behavior change: every module
//! below is byte-for-byte the same as before the lift; only visibility
//! (`mod` -> `pub mod`) changed, and the `main.rs`-private orchestration
//! functions moved into `run.rs`.

pub mod bars;
pub mod engine;
pub mod fills;
pub mod metrics;
pub mod portfolio;
pub mod report;
mod run;

pub use run::{resolve_single_symbol, run_backtest, run_inputs, BacktestConfig, RunInputs};
```

- [ ] **Step 2: Create `run.rs`** (relocated logic + relocated tests + one new test)

`tools/backtester/src/run.rs`:

```rust
//! The pipeline `main()` used to run entirely inline before the Slice M lib
//! lift: extract the four things every spec kind needs uniformly
//! (`run_inputs`), resolve the single backtest symbol, and drive the full
//! parse→engine→roll-up→run→report flow (`run_backtest`) without touching
//! the filesystem — `main.rs` now owns ONLY argument parsing and file IO
//! around this. No behavior change from the pre-lift `main.rs`: every line
//! below is the same computation, just relocated so `tools/promote` (Slice
//! M) can call `run_backtest` directly, deterministically, with no
//! subprocess.

use contracts::spec::{AnySpec, Exit, Kind, Timeframe, Universe};
use rust_decimal::Decimal;
use spec_engine::StrategyEngine;

use crate::fills::FillConfig;
use crate::report::Report;

/// What `run_inputs` extracts per kind: the fields `run_backtest` needs
/// regardless of which spec variant it parsed.
pub struct RunInputs<'a> {
    pub id: &'a str,
    pub universe: &'a Universe,
    pub timeframe: Timeframe,
    pub exit_for_fills: Exit,
}

/// Extract the four things `run_backtest` needs uniformly from either spec
/// version/kind. The `dca` arm's `exit_for_fills` is a synthetic `Exit` —
/// DCA never emits StopLoss/TrailingStop/TimeStop, so the sentinel
/// `stop_loss_pct: 100.0` is never evaluated; only `take_profit_pct` (the
/// DCA spec's own optional sell-all trigger) is real.
pub fn run_inputs(any_spec: &AnySpec) -> RunInputs<'_> {
    match any_spec {
        AnySpec::V1(v1) => RunInputs {
            id: &v1.id,
            universe: &v1.universe,
            timeframe: v1.schedule.timeframe,
            exit_for_fills: v1.exit.clone(),
        },
        AnySpec::V2(v2) => match &v2.kind {
            Kind::SignalBased(body) => RunInputs {
                id: &v2.id,
                universe: &body.universe,
                timeframe: body.schedule.timeframe,
                exit_for_fills: body.exit.clone(),
            },
            Kind::Dca(dca) => RunInputs {
                id: &v2.id,
                universe: &dca.universe,
                timeframe: dca.schedule.timeframe,
                exit_for_fills: Exit {
                    stop_loss_pct: 100.0,
                    take_profit_pct: dca.take_profit_pct,
                    trailing_stop_pct: None,
                    time_stop_bars: None,
                },
            },
        },
    }
}

/// Backtests are single-symbol: a `Universe::Static` with exactly one
/// symbol. `Universe::Screen` resolution and multi-symbol runs are out of scope.
pub fn resolve_single_symbol(universe: &Universe) -> anyhow::Result<String> {
    match universe {
        Universe::Static(u) if u.symbols.len() == 1 => Ok(u.symbols[0].clone()),
        Universe::Static(_) => anyhow::bail!(
            "backtester supports exactly one symbol per run (multi-symbol is out of scope)"
        ),
        Universe::Screen(_) => anyhow::bail!(
            "backtester does not resolve Universe::Screen — pass a Universe::Static spec"
        ),
    }
}

/// The three CLI-supplied numeric knobs `run_backtest` needs that aren't
/// derivable from the spec itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BacktestConfig {
    pub capital: Decimal,
    pub fee_bps: Decimal,
    pub slippage_bps: Decimal,
}

/// Drive the full backtest pipeline over already-validated `any_spec` and
/// already-parsed 1-minute `raw_bars`: build the engine, resolve the single
/// symbol, roll bars up to the spec's timeframe, run the bar loop, and
/// assemble the `Report`. Exactly the computation `main()` used to run
/// inline — this is the lib surface `tools/promote` links directly (no
/// subprocess, deterministic).
pub fn run_backtest(
    any_spec: &AnySpec,
    raw_bars: &[spec_engine::Bar],
    cfg: &BacktestConfig,
) -> anyhow::Result<Report> {
    let mut engine = StrategyEngine::from_any(any_spec)
        .map_err(|e| anyhow::anyhow!("invalid spec (engine): {e}"))?;
    let inputs = run_inputs(any_spec);
    let symbol = resolve_single_symbol(inputs.universe)?;
    let rolled = spec_engine::timeframe::roll_up(raw_bars, inputs.timeframe);

    let fill_config = FillConfig {
        fee_bps: cfg.fee_bps,
        slippage_bps: cfg.slippage_bps,
    };
    let output = crate::engine::run(
        &mut engine,
        &inputs.exit_for_fills,
        &symbol,
        &rolled,
        cfg.capital,
        &fill_config,
    );
    Ok(Report::from_output(inputs.id, cfg.capital, output))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bars;
    use crate::engine;
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, OrderType, Risk, Schedule, Signal as SpecSignal,
        Sizing, SpecAssetClass, StrategySpec, UniverseStatic,
    };

    /// SmaCross(1,2), 5% stop, FixedFraction 25%, D1 — built directly
    /// against `contracts::spec` (spec-engine's own private test helper of
    /// the same shape isn't exported).
    fn golden_spec() -> StrategySpec {
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "backtester-golden".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![SpecSignal::SmaCross {
                id: "fast_slow".to_string(),
                fast: 1,
                slow: 2,
            }],
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
                stop_loss_pct: 5.0,
                take_profit_pct: None,
                trailing_stop_pct: None,
                time_stop_bars: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.0,
                daily_loss_kill_pct: 50.0,
                max_drawdown_kill_pct: 50.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    // 6 flat daily bars (open=high=low=close), closes 10,10,12,11.4,13,20 —
    // the SAME close sequence as spec-engine's own
    // `golden_intent_sequence_over_a_fixed_bar_fixture` test, for
    // decision-parity confidence, with real OHLC so the fill model has
    // valid prices. ts_ns values are `i * 86_400_000_000_000` (day-spaced),
    // written as literals since D1 bucket width equals exactly one day, so
    // `timeframe::roll_up` is a byte-for-byte no-op on this fixture (each
    // bar lands alone in its own bucket).
    const GOLDEN_BARS_NDJSON: &str = concat!(
        "{\"ts_ns\":0,\"open\":\"10.0\",\"high\":\"10.0\",\"low\":\"10.0\",\"close\":\"10.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":86400000000000,\"open\":\"10.0\",\"high\":\"10.0\",\"low\":\"10.0\",\"close\":\"10.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":172800000000000,\"open\":\"12.0\",\"high\":\"12.0\",\"low\":\"12.0\",\"close\":\"12.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":259200000000000,\"open\":\"11.4\",\"high\":\"11.4\",\"low\":\"11.4\",\"close\":\"11.4\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":345600000000000,\"open\":\"13.0\",\"high\":\"13.0\",\"low\":\"13.0\",\"close\":\"13.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":432000000000000,\"open\":\"20.0\",\"high\":\"20.0\",\"low\":\"20.0\",\"close\":\"20.0\",\"volume\":\"0\"}\n",
    );

    /// Runs the same pipeline `main()` does (parse spec, parse bars, roll
    /// up, run, build report) without touching the filesystem or CLI
    /// argument parsing — exercises every module from earlier tasks together.
    fn run_golden() -> report::Report {
        let spec = golden_spec();
        let any_spec = AnySpec::V1(spec.clone());
        let mut engine = StrategyEngine::from_any(&any_spec).unwrap();
        let symbol = resolve_single_symbol(&spec.universe).unwrap();
        let raw_bars = bars::parse_ndjson(GOLDEN_BARS_NDJSON.as_bytes()).unwrap();
        let rolled = spec_engine::timeframe::roll_up(&raw_bars, spec.schedule.timeframe);
        let config = FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        };
        let output = engine::run(
            &mut engine,
            &spec.exit,
            &symbol,
            &rolled,
            Decimal::from(100_000),
            &config,
        );
        report::Report::from_output(&spec.id, Decimal::from(100_000), output)
    }

    // b1=10: fast=10,slow=None -> [] (warmup)
    // b2=10: fast=10,slow=10, not above -> []
    // b3=12: fast=12,slow=11, cross above -> Enter queued
    // b4=11.4: Enter fills at open=11.4 (qty = round(25000/11.4, 8dp) =
    //          2192.98245614 — `fills::resolve_enter` sizes FRACTIONALLY,
    //          never truncated to a whole share/unit, per its own doc
    //          comment and `resolve_enter_sizes_fractional_qty_for_...`
    //          test: whole-unit truncation would zero out small crypto
    //          notionals like 0.005 BTC); that same bar's close(11.4) hits
    //          the INTERPRETER's own 5% stop off its internal entry=12
    //          (level=11.4) -> Exit(StopLoss) queued
    // b5=13: Exit fills at open=13 — our recomputed level is off OUR fill
    //        price 11.4 (plan assumption #3: 11.4*0.95=10.83), not the
    //        interpreter's internal 11.4; this bar is flat, so the fill
    //        lands at 13 either way; pnl=(13-11.4)*2192.98245614=
    //        3508.771929824; interpreter re-enters (cross above again) ->
    //        Enter queued
    // b6=20: Enter fills at open=20 (qty=round(0.25*103508.771929824/20,
    //        8dp)=1293.85964912); still holding at end of data ->
    //        open_position, not force-closed
    //
    // This exercises the full Intent::Exit resolve-and-apply path
    // end-to-end through `engine::run` (queued Exit -> `fills::resolve_exit`
    // -> `portfolio.apply_fill` -> a completed `Trade` in `output.trades`),
    // not just in isolation — b4's stop-loss decision resolves and fills on
    // b5, producing exactly one completed `Trade` asserted below. Expected
    // values below are captured from an actual `run_golden()` output (hand
    // arithmetic on the fractional-qty path is error-prone at 8dp) and
    // cross-checked against the pnl/equity identities: pnl =
    // (exit_price - entry_price) * qty, final_equity = starting_capital +
    // pnl (no fees, one closed trade, one still-open position marked at its
    // own fill price so it contributes zero mark-to-market pnl of its own).
    #[test]
    fn golden_report_over_a_fixed_bar_fixture_is_hand_verified() {
        let report = run_golden();
        let day_ns = 86_400_000_000_000i64;
        let final_equity = "103508.771929824".parse::<Decimal>().unwrap();

        let expected_curve = vec![
            engine::EquityPoint {
                ts_ns: 0,
                equity: Decimal::from(100_000),
            },
            engine::EquityPoint {
                ts_ns: day_ns,
                equity: Decimal::from(100_000),
            },
            engine::EquityPoint {
                ts_ns: 2 * day_ns,
                equity: Decimal::from(100_000),
            },
            engine::EquityPoint {
                ts_ns: 3 * day_ns,
                equity: Decimal::from(100_000),
            },
            engine::EquityPoint {
                ts_ns: 4 * day_ns,
                equity: final_equity,
            },
            engine::EquityPoint {
                ts_ns: 5 * day_ns,
                equity: final_equity,
            },
        ];
        assert_eq!(report.equity_curve, expected_curve);

        // The completed round-trip trade: Enter fills on b4, StopLoss Exit
        // decided on b4 and fills on b5 — the whole point of this golden
        // test is proving that round trip resolves through `engine::run`.
        assert_eq!(report.trades.len(), 1);
        assert_eq!(report.metrics.num_trades, 1);
        let trade = &report.trades[0];
        assert_eq!(trade.entry_ts_ns, 3 * day_ns);
        assert_eq!(trade.entry_price, Decimal::new(114, 1));
        assert_eq!(trade.exit_ts_ns, 4 * day_ns);
        assert_eq!(trade.exit_price, Decimal::from(13));
        assert_eq!(trade.qty, "2192.98245614".parse::<Decimal>().unwrap());
        let pnl = "3508.771929824".parse::<Decimal>().unwrap();
        assert_eq!(trade.pnl, pnl);
        assert_eq!(
            trade.pnl,
            (trade.exit_price - trade.entry_price) * trade.qty
        );
        assert_eq!(trade.reason, spec_engine::ExitReason::StopLoss);

        let open = report
            .open_position
            .as_ref()
            .expect("a position should still be open at end of data");
        assert_eq!(open.qty, "1293.85964912".parse::<Decimal>().unwrap());
        assert_eq!(open.avg_price, Decimal::from(20));
        assert_eq!(open.entry_ts_ns, 5 * day_ns);

        assert_eq!(report.halted, None);
        assert_eq!(report.final_equity, final_equity);
        assert_eq!(report.final_equity, Decimal::from(100_000) + pnl);
        assert_eq!(
            report.metrics.total_return_pct,
            "3.50877192982400".parse::<Decimal>().unwrap()
        );
        assert_eq!(report.metrics.max_drawdown_pct, Decimal::ZERO);
        assert_eq!(report.metrics.win_rate_pct, Decimal::from(100));
        assert_eq!(report.metrics.avg_win, pnl);
        assert_eq!(report.metrics.avg_loss, Decimal::ZERO);
        // cagr/sharpe involve `checked_powd`/`sqrt` and are precisely
        // covered by metrics.rs's own known-value tests; here we only
        // sanity-check a finite, correctly-signed result rather than
        // re-deriving the irrational exact value.
        assert!(report.metrics.cagr_pct > Decimal::ZERO);
    }

    #[test]
    fn running_the_same_backtest_twice_yields_byte_identical_json() {
        let json_a = run_golden().to_json().unwrap();
        let json_b = run_golden().to_json().unwrap();
        assert_eq!(json_a, json_b);
    }

    fn golden_dca_spec() -> contracts::spec::DcaSpec {
        contracts::spec::DcaSpec {
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::Crypto,
                symbols: vec!["BTC-USD.X".to_string()],
            }),
            buy_amount: Decimal::from(1200),
            cadence: contracts::spec::Cadence::EveryNBars { every_n_bars: 1 },
            max_buys: None,
            max_invested: None,
            take_profit_pct: None,
            risk: Risk {
                max_positions: 1,
                max_gross_exposure: 1.0,
                daily_loss_kill_pct: 50.0,
                max_drawdown_kill_pct: 50.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    // 4 flat daily bars, opens 100,100,300,150 — chosen so every accumulate-merge
    // lands on an exact (non-repeating) Decimal.
    const DCA_GOLDEN_BARS_NDJSON: &str = concat!(
        "{\"ts_ns\":0,\"open\":\"100.0\",\"high\":\"100.0\",\"low\":\"100.0\",\"close\":\"100.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":86400000000000,\"open\":\"100.0\",\"high\":\"100.0\",\"low\":\"100.0\",\"close\":\"100.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":172800000000000,\"open\":\"300.0\",\"high\":\"300.0\",\"low\":\"300.0\",\"close\":\"300.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":259200000000000,\"open\":\"150.0\",\"high\":\"150.0\",\"low\":\"150.0\",\"close\":\"150.0\",\"volume\":\"0\"}\n",
    );

    fn run_dca_golden() -> report::Report {
        let dca_spec = golden_dca_spec();
        let any_spec = AnySpec::V2(contracts::spec::StrategySpecV2 {
            spec_version: "0.2".to_string(),
            id: "dca-golden".to_string(),
            name: None,
            notes: None,
            kind: Kind::Dca(dca_spec.clone()),
        });
        let mut engine = StrategyEngine::from_any(&any_spec).unwrap();
        let symbol = resolve_single_symbol(&dca_spec.universe).unwrap();
        let raw_bars = bars::parse_ndjson(DCA_GOLDEN_BARS_NDJSON.as_bytes()).unwrap();
        let rolled = spec_engine::timeframe::roll_up(&raw_bars, dca_spec.schedule.timeframe);
        let exit_for_fills = Exit {
            stop_loss_pct: 100.0, // sentinel: DCA never emits StopLoss/TrailingStop/TimeStop
            take_profit_pct: dca_spec.take_profit_pct,
            trailing_stop_pct: None,
            time_stop_bars: None,
        };
        let config = FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        };
        let output = engine::run(
            &mut engine,
            &exit_for_fills,
            &symbol,
            &rolled,
            Decimal::from(100_000),
            &config,
        );
        report::Report::from_output("dca-golden", Decimal::from(100_000), output)
    }

    #[test]
    fn dca_golden_report_accumulates_a_position_via_weighted_average_buys() {
        let report = run_dca_golden();
        let day_ns = 86_400_000_000_000i64;

        let expected_curve = vec![
            engine::EquityPoint {
                ts_ns: 0,
                equity: Decimal::from(100_000),
            },
            engine::EquityPoint {
                ts_ns: day_ns,
                equity: Decimal::from(100_000),
            },
            engine::EquityPoint {
                ts_ns: 2 * day_ns,
                equity: Decimal::from(102_400),
            },
            engine::EquityPoint {
                ts_ns: 3 * day_ns,
                equity: Decimal::from(100_000),
            },
        ];
        assert_eq!(report.equity_curve, expected_curve);
        assert_eq!(report.trades, vec![]); // no take_profit set -> no Exit ever fires

        let open = report
            .open_position
            .as_ref()
            .expect("still accumulating buys at end of data");
        assert_eq!(open.qty, Decimal::from(24));
        assert_eq!(open.avg_price, Decimal::from(150));
        assert_eq!(open.entry_ts_ns, day_ns); // position first opened on bar2's fill
        assert_eq!(open.trailing_high, Decimal::from(300));

        assert_eq!(report.halted, None);
        assert_eq!(report.final_equity, Decimal::from(100_000));
    }

    #[test]
    fn running_the_dca_backtest_twice_yields_byte_identical_json() {
        let json_a = run_dca_golden().to_json().unwrap();
        let json_b = run_dca_golden().to_json().unwrap();
        assert_eq!(json_a, json_b);
    }

    #[test]
    fn resolve_single_symbol_rejects_multi_symbol_and_screen_universes() {
        let mut spec = golden_spec();
        if let Universe::Static(u) = &mut spec.universe {
            u.symbols.push("MSFT.US".to_string());
        }
        assert!(resolve_single_symbol(&spec.universe).is_err());

        let screen_universe = Universe::Screen(contracts::spec::UniverseScreen {
            asset_class: SpecAssetClass::UsEquity,
            screen: contracts::spec::Screen {
                min_adv_usd: None,
                min_price: None,
                max_symbols: None,
            },
        });
        assert!(resolve_single_symbol(&screen_universe).is_err());
    }

    #[test]
    fn run_backtest_matches_the_manual_pipeline_byte_for_byte() {
        // Proves this task's lift changed nothing: driving the SAME golden
        // spec+bars through the new `run_backtest` entry point produces
        // byte-identical JSON to the pre-lift manual pipeline (`run_golden`).
        let spec = golden_spec();
        let any_spec = AnySpec::V1(spec.clone());
        let raw_bars = bars::parse_ndjson(GOLDEN_BARS_NDJSON.as_bytes()).unwrap();
        let report = run_backtest(
            &any_spec,
            &raw_bars,
            &BacktestConfig {
                capital: Decimal::from(100_000),
                fee_bps: Decimal::ZERO,
                slippage_bps: Decimal::ZERO,
            },
        )
        .unwrap();
        assert_eq!(report.to_json().unwrap(), run_golden().to_json().unwrap());
    }
}
```

- [ ] **Step 3: Rewrite `main.rs` as a thin CLI wrapper**

`tools/backtester/src/main.rs` (full file, replacing the old one):

```rust
//! CLI over spec-engine, driven over historical bars. Same interpreter as
//! live — that is the point. Phase 3, Slice J; Slice M lifted the pipeline
//! into `lib.rs`'s `run_backtest` so `tools/promote` can call it directly,
//! deterministically, with no subprocess — this file is now only argument
//! parsing + file IO.

use std::path::PathBuf;

use backtester::bars::{BarSource, NdjsonBarSource};
use backtester::{run_backtest, BacktestConfig};
use clap::Parser;
use rust_decimal::Decimal;

/// Drives `spec_engine::StrategyEngine` over historical bars, offline —
/// simulates fills/portfolio/equity for a strategy spec (either kind) and
/// writes a JSON report. Never touches the broker order path.
#[derive(Parser, Debug)]
#[command(name = "backtester")]
struct Cli {
    /// Path to a validated strategy spec JSON file.
    #[arg(long)]
    spec: PathBuf,
    /// Path to an NDJSON file of 1m bars (one JSON object per line).
    #[arg(long)]
    bars: PathBuf,
    /// Starting capital, e.g. `100000`.
    #[arg(long)]
    capital: Decimal,
    /// Fee, in basis points of fill notional, charged on every fill.
    #[arg(long, default_value = "0")]
    fee_bps: Decimal,
    /// Slippage, in basis points, applied adversely to every fill.
    #[arg(long, default_value = "0")]
    slippage_bps: Decimal,
    /// Where to write the JSON report; stdout if omitted.
    #[arg(long)]
    out: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let spec_json = std::fs::read_to_string(&cli.spec)
        .map_err(|e| anyhow::anyhow!("reading spec {}: {e}", cli.spec.display()))?;
    let any_spec =
        contracts::spec::parse_any(&spec_json).map_err(|e| anyhow::anyhow!("invalid spec: {e}"))?;

    let source = NdjsonBarSource::new(&cli.bars);
    let raw_bars = source
        .bars()
        .map_err(|e| anyhow::anyhow!("reading bars {}: {e}", cli.bars.display()))?;

    let report = run_backtest(
        &any_spec,
        &raw_bars,
        &BacktestConfig {
            capital: cli.capital,
            fee_bps: cli.fee_bps,
            slippage_bps: cli.slippage_bps,
        },
    )?;
    let json = report
        .to_json()
        .map_err(|e| anyhow::anyhow!("serializing report: {e}"))?;

    match cli.out {
        Some(path) => std::fs::write(&path, json)
            .map_err(|e| anyhow::anyhow!("writing report {}: {e}", path.display()))?,
        None => println!("{json}"),
    }
    Ok(())
}
```

- [ ] **Step 4: Run the tests — confirm byte-stable goldens**

Run: `cargo test -p backtester 2>&1 | tail -20`
Expected: `test result: ok. 33 passed; 0 failed` (the same 32 tests that
existed before this task, relocated, plus 1 new
`run_backtest_matches_the_manual_pipeline_byte_for_byte` test).

- [ ] **Step 5: Confirm the CLI binary still builds and runs**

Run: `cargo build -p backtester 2>&1 | tail -5`
Expected: `Finished` with no errors.

- [ ] **Step 6: Format + lint**

Run: `cargo fmt --all --check`
Expected: no output.

Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: `Finished` with no warnings.

- [ ] **Step 7: Commit**

```bash
git add tools/backtester/src/lib.rs tools/backtester/src/run.rs tools/backtester/src/main.rs
git commit -m "refactor(backtester): lift pipeline into lib.rs run_backtest surface"
```

---

### Task 4: backtest-metric threshold gates folded into `crates/promotion`

**Files:**
- Modify: `crates/promotion/src/check.rs` (additive: new struct, new
  `Violation` variants, new `GateConfig` fields, new function; nothing from
  Task 2 is removed or renamed)

**Interfaces:**
- Consumes: nothing new from other crates — `BacktestThresholds` is a
  neutral struct so `crates/promotion` has NO dependency on `tools/backtester`;
  Task 5's `tools/promote` maps `backtester::Metrics`'s `sharpe`/
  `max_drawdown_pct`/`num_trades` fields into it at the call site.
- Produces (used by Task 5): `promotion::check::{BacktestThresholds,
  fold_backtest_gates}` with `pub fn fold_backtest_gates(report: GateReport,
  bt: &BacktestThresholds, config: &GateConfig) -> GateReport`.

- [ ] **Step 1: Write the failing backtest-gate tests**

Append to the `#[cfg(test)] mod tests` block in `crates/promotion/src/check.rs`
(after `check_is_deterministic`, still inside the closing `}` of `mod tests`):

```rust

    #[test]
    fn sharpe_below_the_floor_fails() {
        let report = check(base_metrics(), None, &GateConfig::default());
        let bt = BacktestThresholds {
            sharpe: Decimal::new(-5, 1), // -0.5 < default min 0
            max_drawdown_pct: Decimal::from(10),
            num_trades: 5,
        };
        let report = fold_backtest_gates(report, &bt, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::SharpeBelowMin { enforce: true, .. })));
    }

    #[test]
    fn max_drawdown_above_the_ceiling_fails() {
        let report = check(base_metrics(), None, &GateConfig::default());
        let bt = BacktestThresholds {
            sharpe: Decimal::ONE,
            max_drawdown_pct: Decimal::from(30), // > default ceiling 25
            num_trades: 5,
        };
        let report = fold_backtest_gates(report, &bt, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::MaxDrawdownAboveCeiling { enforce: true, .. })));
    }

    #[test]
    fn too_few_trades_fails() {
        let report = check(base_metrics(), None, &GateConfig::default());
        let bt = BacktestThresholds {
            sharpe: Decimal::ONE,
            max_drawdown_pct: Decimal::from(10),
            num_trades: 0, // < default min 1
        };
        let report = fold_backtest_gates(report, &bt, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert!(report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::TooFewTrades { enforce: true, .. })));
    }

    #[test]
    fn backtest_gates_pass_with_healthy_metrics() {
        let report = check(base_metrics(), None, &GateConfig::default());
        let bt = BacktestThresholds {
            sharpe: Decimal::ONE,
            max_drawdown_pct: Decimal::from(10),
            num_trades: 5,
        };
        let report = fold_backtest_gates(report, &bt, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Pass);
        assert!(report.violations.is_empty());
    }

    #[test]
    fn fold_backtest_gates_preserves_prior_geometry_violations() {
        // A geometry violation already in the report survives folding — the
        // combined report still fails even when the backtest itself is healthy.
        let mut metrics = base_metrics();
        metrics.daily_loss_kill_pct = Decimal::ZERO;
        let report = check(metrics, None, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail); // pre-fold: already failing
        let bt = BacktestThresholds {
            sharpe: Decimal::ONE,
            max_drawdown_pct: Decimal::from(10),
            num_trades: 5,
        };
        let report = fold_backtest_gates(report, &bt, &GateConfig::default());
        assert_eq!(report.verdict, Verdict::Fail);
        assert_eq!(report.violations.len(), 1); // unchanged, no new backtest violations
    }
```

- [ ] **Step 2: Run to confirm it fails to compile**

Run: `cargo test -p promotion 2>&1 | tail -15`
Expected: compile error — `BacktestThresholds`/`fold_backtest_gates`/
`Violation::SharpeBelowMin` etc. not found.

- [ ] **Step 3: Add the new `GateConfig` fields**

Edit the `GateConfig` struct in `crates/promotion/src/check.rs` to its new
full form:

```rust
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GateConfig {
    pub stated_tolerance: Decimal,
    pub min_risk_reward: Decimal,
    pub max_loss_per_position_ceiling_pct: Decimal,
    pub min_sharpe: Decimal,
    pub max_drawdown_ceiling_pct: Decimal,
    pub min_trades: u32,
    pub enforce_stated_mismatch: bool,
    pub enforce_risk_reward_floor: bool,
    pub enforce_max_loss_ceiling: bool,
    pub enforce_gross_exposure_cap: bool,
    pub enforce_kill_switch_bounds: bool,
    pub enforce_min_sharpe: bool,
    pub enforce_max_drawdown_ceiling: bool,
    pub enforce_min_trades: bool,
}
```

And its `Default` impl:

```rust
impl Default for GateConfig {
    /// Mirrors the legacy shadow-then-enforce rollout: `stated ≠ recomputed`
    /// and kill-switch bounds are enforced from day one (the exact bug class
    /// that motivated this crate); the numeric threshold gates start
    /// enforced too but with a conservative floor/ceiling a caller can
    /// shadow-mode by flipping the matching `enforce_*` flag to `false`
    /// without touching the threshold itself.
    fn default() -> Self {
        Self {
            stated_tolerance: Decimal::new(1, 2), // 0.01
            min_risk_reward: Decimal::new(15, 1), // 1.5
            max_loss_per_position_ceiling_pct: Decimal::from(5),
            min_sharpe: Decimal::ZERO,
            max_drawdown_ceiling_pct: Decimal::from(25),
            min_trades: 1,
            enforce_stated_mismatch: true,
            enforce_risk_reward_floor: true,
            enforce_max_loss_ceiling: true,
            enforce_gross_exposure_cap: true,
            enforce_kill_switch_bounds: true,
            enforce_min_sharpe: true,
            enforce_max_drawdown_ceiling: true,
            enforce_min_trades: true,
        }
    }
}
```

- [ ] **Step 4: Add the new `Violation` variants + update `is_enforced`**

Add these three variants inside the `Violation` enum (after
`KillSwitchOutOfBounds`, before the closing `}`):

```rust
    SharpeBelowMin {
        recomputed: Decimal,
        min: Decimal,
        enforce: bool,
    },
    MaxDrawdownAboveCeiling {
        recomputed: Decimal,
        ceiling: Decimal,
        enforce: bool,
    },
    TooFewTrades {
        recomputed: u32,
        min: u32,
        enforce: bool,
    },
```

Update `impl Violation { pub fn is_enforced(&self) -> bool { ... } }`'s match
to its new full form:

```rust
impl Violation {
    pub fn is_enforced(&self) -> bool {
        match self {
            Violation::StatedNeqRecomputed { enforce, .. }
            | Violation::RiskRewardBelowMin { enforce, .. }
            | Violation::MaxLossAboveCeiling { enforce, .. }
            | Violation::GrossExposureExceedsCap { enforce, .. }
            | Violation::KillSwitchOutOfBounds { enforce, .. }
            | Violation::SharpeBelowMin { enforce, .. }
            | Violation::MaxDrawdownAboveCeiling { enforce, .. }
            | Violation::TooFewTrades { enforce, .. } => *enforce,
        }
    }
}
```

- [ ] **Step 5: Add `BacktestThresholds` + `fold_backtest_gates`**

Append after `check_kill_switch_bounds` and before `pub fn check(...)`:

```rust
/// The subset of a backtest's output needed for threshold gating — kept
/// separate from any specific backtest report type (e.g. `backtester::Metrics`)
/// so this crate has no dependency on the backtester tool; `tools/promote`
/// maps `backtester::Metrics` into this at the call site.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BacktestThresholds {
    pub sharpe: Decimal,
    pub max_drawdown_pct: Decimal,
    pub num_trades: u32,
}

fn check_backtest_gates(bt: &BacktestThresholds, config: &GateConfig, out: &mut Vec<Violation>) {
    if bt.sharpe < config.min_sharpe {
        out.push(Violation::SharpeBelowMin {
            recomputed: bt.sharpe,
            min: config.min_sharpe,
            enforce: config.enforce_min_sharpe,
        });
    }
    if bt.max_drawdown_pct > config.max_drawdown_ceiling_pct {
        out.push(Violation::MaxDrawdownAboveCeiling {
            recomputed: bt.max_drawdown_pct,
            ceiling: config.max_drawdown_ceiling_pct,
            enforce: config.enforce_max_drawdown_ceiling,
        });
    }
    if bt.num_trades < config.min_trades {
        out.push(Violation::TooFewTrades {
            recomputed: bt.num_trades,
            min: config.min_trades,
            enforce: config.enforce_min_trades,
        });
    }
}

/// Fold backtest-metric threshold gates into an existing `GateReport` (from
/// `check`), appending violations and recomputing the verdict. Kept separate
/// from `check` (Task 2) so the geometry-only gate stays callable on its own
/// (e.g. a quick pre-backtest sanity check) — `tools/promote` (Task 5) calls
/// both in sequence.
pub fn fold_backtest_gates(
    mut report: GateReport,
    bt: &BacktestThresholds,
    config: &GateConfig,
) -> GateReport {
    check_backtest_gates(bt, config, &mut report.violations);
    report.verdict = verdict_of(&report.violations);
    report
}
```

- [ ] **Step 6: Run the tests**

Run: `cargo test -p promotion 2>&1 | tail -30`
Expected: `test result: ok. 31 passed; 0 failed` (26 from Task 2 + 5 new).

- [ ] **Step 7: Format + lint**

Run: `cargo fmt --all --check`
Expected: no output.

Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: `Finished` with no warnings.

- [ ] **Step 8: Commit**

```bash
git add crates/promotion/src/check.rs
git commit -m "feat(promotion): fold backtest-metric threshold gates into the gate report"
```

---

### Task 5: `tools/promote` CLI + `PromotionReport` assembly + golden

**Files:**
- Modify: `crates/promotion/src/check.rs` (add `Serialize`/`Deserialize` +
  `#[serde(default)]` to `GateConfig` so `tools/promote --config` can load a
  partial JSON override)
- Modify: `Cargo.toml` (root workspace members — add `tools/promote`)
- Create: `tools/promote/Cargo.toml`
- Create: `tools/promote/src/report.rs`
- Create: `tools/promote/src/main.rs`

**Interfaces:**
- Consumes: `promotion::{geometry, claims::StatedMetrics, check::{self,
  GateConfig, GateReport, BacktestThresholds}}` (Tasks 1/2/4);
  `backtester::{run_backtest, BacktestConfig, bars::{BarSource,
  NdjsonBarSource}}` (Task 3); `contracts::spec::{parse_any, AnySpec}`.
- Produces (used by Task 8): `promote::report::{PromotionReport,
  BacktestSummary}` (in `tools/promote/src/report.rs`, module path
  `crate::report::PromotionReport`); the `run(cli: &Cli) ->
  anyhow::Result<PromotionReport>` function and private `Cli` struct in
  `main.rs`, which Task 8 extends with `--registry-url`/`--token`/`--submit`.

- [ ] **Step 1: Add `Serialize`/`Deserialize` to `GateConfig`**

Edit the `GateConfig` struct definition in `crates/promotion/src/check.rs`
to add derives and a struct-level default:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GateConfig {
```

(Only the derive line changes — the fields themselves are unchanged from
Task 4. `#[serde(default)]` at struct level means any field ABSENT from a
JSON override falls back to `GateConfig::default()`'s value for that field,
so a `--config` file only needs to name the knobs it's overriding.)

Add a JSON round-trip test to the end of `check.rs`'s `mod tests` block:

```rust

    #[test]
    fn gate_config_deserializes_with_partial_overrides() {
        let config: GateConfig = serde_json::from_str(r#"{"min_risk_reward": "2.0"}"#).unwrap();
        assert_eq!(config.min_risk_reward, Decimal::from(2));
        // every other field falls back to the default
        assert_eq!(config.min_trades, GateConfig::default().min_trades);
        assert_eq!(
            config.enforce_stated_mismatch,
            GateConfig::default().enforce_stated_mismatch
        );
    }
```

Run: `cargo test -p promotion 2>&1 | tail -10`
Expected: `test result: ok. 32 passed; 0 failed`

- [ ] **Step 2: Add `tools/promote` to the workspace**

Edit the root `Cargo.toml` members list:

```toml
[workspace]
resolver = "2"
members = [
    "crates/contracts",
    "crates/spec-engine",
    "crates/bus",
    "crates/marketdata",
    "crates/common",
    "crates/promotion",
    "services/feed-handlers",
    "services/consolidator",
    "services/core-api",
    "services/gateway",
    "services/bot-runtime",
    "services/agent-runner",
    "tools/replay",
    "tools/synth",
    "tools/backtester",
    "tools/promote",
]
```

- [ ] **Step 3: Create the crate manifest**

`tools/promote/Cargo.toml`:

```toml
[package]
name = "promote"
version.workspace = true
edition.workspace = true

[dependencies]
contracts = { path = "../../crates/contracts" }
spec-engine = { path = "../../crates/spec-engine" }
promotion = { path = "../../crates/promotion" }
backtester = { path = "../backtester" }
rust_decimal = { workspace = true }
serde = { workspace = true }
serde_json = { workspace = true }
anyhow = { workspace = true }
clap = { workspace = true }
```

- [ ] **Step 4: Write `PromotionReport`**

`tools/promote/src/report.rs`:

```rust
//! The full promotion report `tools/promote` assembles: geometry
//! (`crates/promotion`) + backtest metrics (`tools/backtester`) merged into
//! one `GateReport`, plus spec identity. This is what `--out` writes and
//! (Task 8) `--submit` POSTs to core-api's
//! `POST /strategies/{id}/versions/{v}/promotion`.

use promotion::check::GateReport;
use rust_decimal::Decimal;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BacktestSummary {
    pub sharpe: Decimal,
    pub max_drawdown_pct: Decimal,
    pub total_return_pct: Decimal,
    pub num_trades: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PromotionReport {
    pub spec_id: String,
    /// The registry version this report is FOR, if known. Unset when
    /// running the gate offline before ever registering the spec; required
    /// (Task 8) when `--submit`ting to a specific `(id, version)`.
    pub version: Option<i32>,
    pub backtest: BacktestSummary,
    #[serde(flatten)]
    pub gate: GateReport,
}

impl PromotionReport {
    /// Serialize to pretty JSON — mirrors `backtester::Report::to_json`'s
    /// never-panic-in-practice convention (an all-Decimal/String/Vec/enum
    /// struct with no non-string map keys and no floats).
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}
```

- [ ] **Step 5: Write the failing CLI + golden tests**

`tools/promote/src/main.rs` (full file):

```rust
//! Offline promotion runner: recompute geometry + run the backtest gate over
//! a spec+bars(+optional sidecar claims) -> a `PromotionReport`. Heavy
//! compute stays offline — core-api never backtests synchronously. Task 8
//! adds `--submit` to POST the finished report to the registry.

mod report;

use std::path::PathBuf;

use backtester::bars::{BarSource, NdjsonBarSource};
use backtester::{run_backtest, BacktestConfig};
use clap::Parser;
use contracts::spec::AnySpec;
use promotion::check::{self, BacktestThresholds, GateConfig};
use promotion::claims::StatedMetrics;
use promotion::geometry;
use rust_decimal::Decimal;

use crate::report::{BacktestSummary, PromotionReport};

#[derive(Parser, Debug)]
#[command(name = "promote")]
struct Cli {
    /// Path to a validated strategy spec JSON file (either v0.1 or v0.2).
    #[arg(long)]
    spec: PathBuf,
    /// Path to an NDJSON file of 1m bars for the backtest gate.
    #[arg(long)]
    bars: PathBuf,
    /// Optional sidecar stated-claims JSON (an agent's untrusted assertion).
    #[arg(long)]
    claims: Option<PathBuf>,
    /// Starting capital for the backtest gate.
    #[arg(long)]
    capital: Decimal,
    #[arg(long, default_value = "0")]
    fee_bps: Decimal,
    #[arg(long, default_value = "0")]
    slippage_bps: Decimal,
    /// Optional `GateConfig` JSON override (partial — unset fields default).
    #[arg(long)]
    config: Option<PathBuf>,
    /// The registry version this report is for, if already known.
    #[arg(long)]
    version: Option<i32>,
    /// Where to write the JSON report; stdout if omitted.
    #[arg(long)]
    out: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let report = run(&cli)?;
    let json = report
        .to_json()
        .map_err(|e| anyhow::anyhow!("serializing report: {e}"))?;
    match &cli.out {
        Some(path) => std::fs::write(path, &json)
            .map_err(|e| anyhow::anyhow!("writing report {}: {e}", path.display()))?,
        None => println!("{json}"),
    }
    Ok(())
}

fn run(cli: &Cli) -> anyhow::Result<PromotionReport> {
    let spec_json = std::fs::read_to_string(&cli.spec)
        .map_err(|e| anyhow::anyhow!("reading spec {}: {e}", cli.spec.display()))?;
    let any_spec =
        contracts::spec::parse_any(&spec_json).map_err(|e| anyhow::anyhow!("invalid spec: {e}"))?;

    let claims = load_claims(cli.claims.as_deref())?;
    let config = load_config(cli.config.as_deref())?;

    let recomputed = geometry::recompute(&any_spec);
    let gate = check::check(recomputed, claims, &config);

    let source = NdjsonBarSource::new(&cli.bars);
    let raw_bars = source
        .bars()
        .map_err(|e| anyhow::anyhow!("reading bars {}: {e}", cli.bars.display()))?;
    let backtest_report = run_backtest(
        &any_spec,
        &raw_bars,
        &BacktestConfig {
            capital: cli.capital,
            fee_bps: cli.fee_bps,
            slippage_bps: cli.slippage_bps,
        },
    )?;
    let bt = BacktestThresholds {
        sharpe: backtest_report.metrics.sharpe,
        max_drawdown_pct: backtest_report.metrics.max_drawdown_pct,
        num_trades: backtest_report.metrics.num_trades,
    };
    let gate = check::fold_backtest_gates(gate, &bt, &config);

    Ok(PromotionReport {
        spec_id: spec_id_of(&any_spec),
        version: cli.version,
        backtest: BacktestSummary {
            sharpe: backtest_report.metrics.sharpe,
            max_drawdown_pct: backtest_report.metrics.max_drawdown_pct,
            total_return_pct: backtest_report.metrics.total_return_pct,
            num_trades: backtest_report.metrics.num_trades,
        },
        gate,
    })
}

fn spec_id_of(spec: &AnySpec) -> String {
    match spec {
        AnySpec::V1(v1) => v1.id.clone(),
        AnySpec::V2(v2) => v2.id.clone(),
    }
}

fn load_claims(path: Option<&std::path::Path>) -> anyhow::Result<Option<StatedMetrics>> {
    match path {
        Some(p) => {
            let text = std::fs::read_to_string(p)
                .map_err(|e| anyhow::anyhow!("reading claims {}: {e}", p.display()))?;
            let claims: StatedMetrics =
                serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("invalid claims JSON: {e}"))?;
            Ok(Some(claims))
        }
        None => Ok(None),
    }
}

fn load_config(path: Option<&std::path::Path>) -> anyhow::Result<GateConfig> {
    match path {
        Some(p) => {
            let text = std::fs::read_to_string(p)
                .map_err(|e| anyhow::anyhow!("reading gate config {}: {e}", p.display()))?;
            serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("invalid gate config JSON: {e}"))
        }
        None => Ok(GateConfig::default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_temp(name: &str, contents: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("promote_test_{}_{name}", std::process::id()));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(contents.as_bytes()).unwrap();
        path
    }

    /// SmaCross(1,2), stop=5%, take_profit=6.85% (R:R = 6.85/5 = 1.37, the
    /// same keystone ratio `crates/promotion`'s own tests use), FixedFraction
    /// 25%, D1 — built via the Rust type (not hand-written JSON) so the
    /// serialized form is GUARANTEED schema-valid (mirrors
    /// `contracts::spec`'s own `round_trips_through_typed_form` proof).
    fn golden_spec() -> contracts::spec::StrategySpec {
        use contracts::spec::*;
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "promote-golden".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![Signal::SmaCross {
                id: "fast_slow".to_string(),
                fast: 1,
                slow: 2,
            }],
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
                stop_loss_pct: 5.0,
                take_profit_pct: Some(6.85),
                trailing_stop_pct: None,
                time_stop_bars: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.0,
                daily_loss_kill_pct: 50.0,
                max_drawdown_kill_pct: 50.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    // Same 6-bar golden fixture as `backtester::run` golden tests (closes
    // 10,10,12,11.4,13,20): one completed StopLoss round trip + one still-open
    // position, final_equity=103508.771929824, total_return_pct≈3.51%.
    const GOLDEN_BARS_NDJSON: &str = concat!(
        "{\"ts_ns\":0,\"open\":\"10.0\",\"high\":\"10.0\",\"low\":\"10.0\",\"close\":\"10.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":86400000000000,\"open\":\"10.0\",\"high\":\"10.0\",\"low\":\"10.0\",\"close\":\"10.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":172800000000000,\"open\":\"12.0\",\"high\":\"12.0\",\"low\":\"12.0\",\"close\":\"12.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":259200000000000,\"open\":\"11.4\",\"high\":\"11.4\",\"low\":\"11.4\",\"close\":\"11.4\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":345600000000000,\"open\":\"13.0\",\"high\":\"13.0\",\"low\":\"13.0\",\"close\":\"13.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":432000000000000,\"open\":\"20.0\",\"high\":\"20.0\",\"low\":\"20.0\",\"close\":\"20.0\",\"volume\":\"0\"}\n",
    );

    fn golden_cli(claims_path: Option<PathBuf>) -> Cli {
        let spec_json = serde_json::to_string(&golden_spec()).unwrap();
        Cli {
            spec: write_temp("spec.json", &spec_json),
            bars: write_temp("bars.ndjson", GOLDEN_BARS_NDJSON),
            claims: claims_path,
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            config: None,
            version: None,
            out: None,
        }
    }

    #[test]
    fn promotion_report_is_byte_stable_across_two_runs() {
        let claims_path = write_temp("claims_stable.json", r#"{"risk_reward": "1.37"}"#);
        let cli = golden_cli(Some(claims_path));
        let report_a = run(&cli).unwrap();
        let report_b = run(&cli).unwrap();
        assert_eq!(report_a.to_json().unwrap(), report_b.to_json().unwrap());
    }

    #[test]
    fn promotion_report_passes_with_a_matching_claim_and_a_healthy_backtest() {
        let claims_path = write_temp("claims_pass.json", r#"{"risk_reward": "1.37"}"#);
        let cli = golden_cli(Some(claims_path));
        let report = run(&cli).unwrap();
        assert_eq!(report.spec_id, "promote-golden");
        assert_eq!(report.gate.recomputed.risk_reward, Some(Decimal::new(137, 2)));
        assert!(report.gate.violations.is_empty(), "{:?}", report.gate.violations);
        assert_eq!(report.gate.verdict, promotion::check::Verdict::Pass);
    }

    #[test]
    fn promotion_report_flags_a_mismatched_claim_and_fails() {
        let bad_claims = write_temp("claims_bad.json", r#"{"risk_reward": "2.5"}"#);
        let cli = golden_cli(Some(bad_claims));
        let report = run(&cli).unwrap();
        assert_eq!(report.gate.verdict, promotion::check::Verdict::Fail);
        assert!(report
            .gate
            .violations
            .iter()
            .any(|v| matches!(v, promotion::check::Violation::StatedNeqRecomputed { .. })));
    }

    #[test]
    fn promotion_report_runs_without_claims() {
        let cli = golden_cli(None);
        let report = run(&cli).unwrap();
        assert!(report
            .gate
            .violations
            .iter()
            .all(|v| !matches!(v, promotion::check::Violation::StatedNeqRecomputed { .. })));
    }
}
```

- [ ] **Step 6: Run the tests**

Run: `cargo test -p promote 2>&1 | tail -20`
Expected: `test result: ok. 4 passed; 0 failed`

- [ ] **Step 7: Confirm the full workspace still builds**

Run: `cargo build --workspace 2>&1 | tail -10`
Expected: `Finished` with no errors.

- [ ] **Step 8: Format + lint**

Run: `cargo fmt --all --check`
Expected: no output.

Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: `Finished` with no warnings.

- [ ] **Step 9: Commit**

```bash
git add Cargo.toml crates/promotion/src/check.rs tools/promote/Cargo.toml tools/promote/src/report.rs tools/promote/src/main.rs
git commit -m "feat(promote): offline CLI assembling geometry + backtest gates into a PromotionReport"
```

---

### Task 6: migration `0005` + `strategy_registry/db.rs`

**Files:**
- Create: `services/core-api/migrations/0005_strategy_registry.sql`
- Create: `services/core-api/src/strategy_registry/mod.rs`
- Create: `services/core-api/src/strategy_registry/db.rs`
- Modify: `services/core-api/src/lib.rs` (add `pub mod strategy_registry;`)
- Modify: `services/core-api/Cargo.toml` (add chrono's `serde` feature — no
  existing core-api code serializes a `chrono::DateTime` yet, so this feature
  isn't already enabled anywhere in the workspace)
- Create: `services/core-api/tests/strategy_registry_db_it.rs` (Postgres-gated)

**Interfaces:**
- Consumes: nothing new from other crates — pure `sqlx`/Postgres IO, mirrors
  `oms/db.rs`'s advisory-lock pattern and `admin/db.rs`'s simple
  `record_*`-style shape.
- Produces (used by Task 7): `core_api::strategy_registry::db::{StrategyRow,
  StrategyStatus, Verdict, insert_candidate, record_promotion,
  list_by_status, get_by_id}`.

- [ ] **Step 1: Write the migration**

`services/core-api/migrations/0005_strategy_registry.sql`:

```sql
-- Strategy registry (Slice M): a persisted, versioned strategy spec store
-- plus an append-only promotion-report log. `strategies` PK is (id, version)
-- — a re-register bumps the version rather than overwriting. `status`:
-- 0=candidate, 1=approved, 2=rejected, 3=retired. `spec`/`report` are jsonb
-- transport only — every numeric value inside them is a decimal STRING
-- (never a JSON number), matching the spec's own strict typed contract and
-- the platform's "money is never a float" rule.

CREATE TABLE IF NOT EXISTS strategies (
    id         TEXT        NOT NULL,
    version    INT         NOT NULL,
    spec       JSONB       NOT NULL,
    status     SMALLINT    NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (id, version)
);
CREATE INDEX IF NOT EXISTS strategies_status_idx ON strategies (status);

-- Append-only promotion-report log: one row per promotion attempt against a
-- specific (id, version); never updated in place (mirrors `oms_order_events`'s
-- append-only audit pattern). `verdict`: 0=Pass, 1=Fail. `promotion_id` is a
-- surrogate PK (distinct from the strategy's own text `id` column).
CREATE TABLE IF NOT EXISTS strategy_promotions (
    promotion_id BIGSERIAL   PRIMARY KEY,
    id           TEXT        NOT NULL,
    version      INT         NOT NULL,
    report       JSONB       NOT NULL,
    verdict      SMALLINT    NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    FOREIGN KEY (id, version) REFERENCES strategies (id, version)
);
CREATE INDEX IF NOT EXISTS strategy_promotions_id_version_idx
    ON strategy_promotions (id, version);
```

- [ ] **Step 2: Enable chrono's `serde` feature for core-api**

Edit `services/core-api/Cargo.toml`'s `chrono` line:

```toml
chrono = { workspace = true, features = ["serde"] }
```

- [ ] **Step 3: Write the failing db.rs unit tests**

`services/core-api/src/strategy_registry/db.rs` (full file):

```rust
//! The `strategies` + `strategy_promotions` Postgres subdomain (Slice M): a
//! versioned strategy-spec store plus an append-only promotion-report log.
//! Named `strategy_registry`/`StrategyRegistry` throughout — NOT `registry`/
//! `Registry`, which is reserved for `contracts::registry::Registry` (the
//! instrument registry); colliding names here would be a constant source of
//! import confusion.

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};

/// `strategies.status` / the outcome a promotion transitions it to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyStatus {
    Candidate,
    Approved,
    Rejected,
    Retired,
}

impl StrategyStatus {
    fn code(self) -> i16 {
        match self {
            StrategyStatus::Candidate => 0,
            StrategyStatus::Approved => 1,
            StrategyStatus::Rejected => 2,
            StrategyStatus::Retired => 3,
        }
    }

    fn from_code(code: i16) -> Option<Self> {
        match code {
            0 => Some(StrategyStatus::Candidate),
            1 => Some(StrategyStatus::Approved),
            2 => Some(StrategyStatus::Rejected),
            3 => Some(StrategyStatus::Retired),
            _ => None,
        }
    }
}

/// A promotion report's `verdict` field, as read off the incoming JSON body
/// (`"Pass"` / `"Fail"` — `promotion::check::Verdict`'s default `Serialize`
/// output). core-api never links `crates/promotion` directly: the report is
/// stored as opaque `jsonb`, and only this one field is parsed out to drive
/// the status transition + `strategy_promotions.verdict` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail,
}

impl Verdict {
    fn code(self) -> i16 {
        match self {
            Verdict::Pass => 0,
            Verdict::Fail => 1,
        }
    }

    /// Parse the `report["verdict"]` string field. `None` on anything other
    /// than the exact two strings `promotion::check::Verdict` serializes to
    /// — the caller (`http.rs`) treats that as a malformed report (422).
    pub fn from_report_json(report: &serde_json::Value) -> Option<Self> {
        match report.get("verdict").and_then(|v| v.as_str()) {
            Some("Pass") => Some(Verdict::Pass),
            Some("Fail") => Some(Verdict::Fail),
            _ => None,
        }
    }

    fn to_status(self) -> StrategyStatus {
        match self {
            Verdict::Pass => StrategyStatus::Approved,
            Verdict::Fail => StrategyStatus::Rejected,
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct StrategyRow {
    pub id: String,
    pub version: i32,
    pub spec: serde_json::Value,
    pub status: StrategyStatus,
    pub created_at: DateTime<Utc>,
}

fn row_to_strategy(row: sqlx::postgres::PgRow) -> Result<StrategyRow, sqlx::Error> {
    let status_code: i16 = row.try_get("status")?;
    let status = StrategyStatus::from_code(status_code).unwrap_or(StrategyStatus::Candidate);
    Ok(StrategyRow {
        id: row.try_get("id")?,
        version: row.try_get("version")?,
        spec: row.try_get("spec")?,
        status,
        created_at: row.try_get("created_at")?,
    })
}

/// Insert a new candidate row for `id`, bumping the version past whatever
/// versions already exist for it (starts at 1 for a brand-new id). Serialized
/// per-id via the same advisory-xact-lock pattern `oms::db::process` uses, so
/// two concurrent registrations for the same id can't race the version bump.
pub async fn insert_candidate(
    pool: &PgPool,
    id: &str,
    spec: &serde_json::Value,
) -> Result<StrategyRow, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    let next_version: i32 = sqlx::query(
        "SELECT COALESCE(MAX(version), 0) + 1 AS next_version FROM strategies WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?
    .try_get("next_version")?;

    let row = sqlx::query(
        "INSERT INTO strategies (id, version, spec, status)
         VALUES ($1, $2, $3, $4)
         RETURNING id, version, spec, status, created_at",
    )
    .bind(id)
    .bind(next_version)
    .bind(spec)
    .bind(StrategyStatus::Candidate.code())
    .fetch_one(&mut *tx)
    .await?;

    let strategy = row_to_strategy(row)?;
    tx.commit().await?;
    Ok(strategy)
}

/// Append a promotion-report row and transition `strategies.status` in one
/// transaction (Pass -> approved, Fail -> rejected). Returns the new status.
pub async fn record_promotion(
    pool: &PgPool,
    id: &str,
    version: i32,
    report: &serde_json::Value,
    verdict: Verdict,
) -> Result<StrategyStatus, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO strategy_promotions (id, version, report, verdict) VALUES ($1,$2,$3,$4)",
    )
    .bind(id)
    .bind(version)
    .bind(report)
    .bind(verdict.code())
    .execute(&mut *tx)
    .await?;

    let new_status = verdict.to_status();
    sqlx::query("UPDATE strategies SET status = $1 WHERE id = $2 AND version = $3")
        .bind(new_status.code())
        .bind(id)
        .bind(version)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(new_status)
}

/// All strategy rows at the given status, newest first.
pub async fn list_by_status(
    pool: &PgPool,
    status: StrategyStatus,
) -> Result<Vec<StrategyRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, version, spec, status, created_at FROM strategies
         WHERE status = $1 ORDER BY created_at DESC",
    )
    .bind(status.code())
    .fetch_all(pool)
    .await?;
    rows.into_iter().map(row_to_strategy).collect()
}

/// Every version of `id`, newest version first.
pub async fn get_by_id(pool: &PgPool, id: &str) -> Result<Vec<StrategyRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, version, spec, status, created_at FROM strategies
         WHERE id = $1 ORDER BY version DESC",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    rows.into_iter().map(row_to_strategy).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_code_round_trips() {
        for s in [
            StrategyStatus::Candidate,
            StrategyStatus::Approved,
            StrategyStatus::Rejected,
            StrategyStatus::Retired,
        ] {
            assert_eq!(StrategyStatus::from_code(s.code()), Some(s));
        }
    }

    #[test]
    fn verdict_parses_pass_and_fail_from_report_json() {
        assert_eq!(
            Verdict::from_report_json(&serde_json::json!({"verdict": "Pass"})),
            Some(Verdict::Pass)
        );
        assert_eq!(
            Verdict::from_report_json(&serde_json::json!({"verdict": "Fail"})),
            Some(Verdict::Fail)
        );
        assert_eq!(
            Verdict::from_report_json(&serde_json::json!({"verdict": "garbage"})),
            None
        );
        assert_eq!(Verdict::from_report_json(&serde_json::json!({})), None);
    }

    #[test]
    fn verdict_maps_to_the_matching_status() {
        assert_eq!(Verdict::Pass.to_status(), StrategyStatus::Approved);
        assert_eq!(Verdict::Fail.to_status(), StrategyStatus::Rejected);
    }
}
```

- [ ] **Step 4: Wire the subdomain module**

`services/core-api/src/strategy_registry/mod.rs`:

```rust
//! The strategy registry (Slice M): `strategies` + `strategy_promotions`.
//! Named `strategy_registry`/`StrategyRegistry` to avoid colliding with
//! `contracts::registry::Registry` (the instrument registry). `http.rs` and
//! its `pub use` land in Task 7.

pub mod db;
```

Edit `services/core-api/src/lib.rs` to its new full form (inserting
`strategy_registry` alphabetically between `risk` and `submit`):

```rust
pub mod admin;
pub mod auth;
pub mod oms;
pub mod reconcile;
pub mod risk;
pub mod strategy_registry;
pub mod submit;
```

- [ ] **Step 5: Run the unit tests**

Run: `cargo test -p core-api strategy_registry:: 2>&1 | tail -15`
Expected: `test result: ok. 3 passed; 0 failed`

- [ ] **Step 6: Write the Postgres-gated integration test**

`services/core-api/tests/strategy_registry_db_it.rs` (full file):

```rust
//! Postgres-gated strategy-registry integration. Run with a throwaway
//! postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test strategy_registry_db_it -- --ignored`.

use core_api::strategy_registry::db::{self, StrategyStatus, Verdict};
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE strategy_promotions, strategies")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
#[ignore]
async fn insert_candidate_then_promotions_transition_status_and_a_reregister_bumps_version() {
    let pool = pool().await;
    let spec = serde_json::json!({"spec_version": "0.1", "id": "it-strategy"});

    let candidate = db::insert_candidate(&pool, "it-strategy", &spec).await.unwrap();
    assert_eq!(candidate.version, 1);
    assert_eq!(candidate.status, StrategyStatus::Candidate);

    // a Pass promotion approves it
    let pass_report = serde_json::json!({"verdict": "Pass", "spec_id": "it-strategy"});
    let status = db::record_promotion(&pool, "it-strategy", 1, &pass_report, Verdict::Pass)
        .await
        .unwrap();
    assert_eq!(status, StrategyStatus::Approved);

    // re-register bumps the version rather than overwriting
    let candidate2 = db::insert_candidate(&pool, "it-strategy", &spec).await.unwrap();
    assert_eq!(candidate2.version, 2);
    assert_eq!(candidate2.status, StrategyStatus::Candidate);

    // a Fail promotion on the new version rejects it, independent of v1
    let fail_report = serde_json::json!({"verdict": "Fail", "spec_id": "it-strategy"});
    let status2 = db::record_promotion(&pool, "it-strategy", 2, &fail_report, Verdict::Fail)
        .await
        .unwrap();
    assert_eq!(status2, StrategyStatus::Rejected);

    let approved = db::list_by_status(&pool, StrategyStatus::Approved).await.unwrap();
    assert_eq!(approved.len(), 1);
    assert_eq!(approved[0].version, 1);

    let rejected = db::list_by_status(&pool, StrategyStatus::Rejected).await.unwrap();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].version, 2);

    let versions = db::get_by_id(&pool, "it-strategy").await.unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].version, 2); // newest first
    assert_eq!(versions[1].version, 1);
}
```

- [ ] **Step 7: Run the integration test against a throwaway Postgres**

```bash
docker run -d --rm --name promote-pg-test -e POSTGRES_USER=trading \
  -e POSTGRES_PASSWORD=trading -e POSTGRES_DB=trading -p 55432:5432 postgres:16
sleep 3
SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
  cargo test -p core-api --test strategy_registry_db_it -- --ignored
docker stop promote-pg-test
```

Expected: `test result: ok. 1 passed; 0 failed`

- [ ] **Step 8: Format + lint**

Run: `cargo fmt --all --check`
Expected: no output.

Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: `Finished` with no warnings.

- [ ] **Step 9: Commit**

```bash
git add services/core-api/migrations/0005_strategy_registry.sql services/core-api/Cargo.toml services/core-api/src/lib.rs services/core-api/src/strategy_registry/mod.rs services/core-api/src/strategy_registry/db.rs services/core-api/tests/strategy_registry_db_it.rs
git commit -m "feat(core-api): strategy_registry migration + db.rs (candidates + promotion log)"
```

---

### Task 7: core-api `/strategies` endpoints + router + auth wiring

**Files:**
- Create: `services/core-api/src/strategy_registry/http.rs`
- Modify: `services/core-api/src/strategy_registry/mod.rs` (add `pub mod
  http;` + re-export)
- Modify: `services/core-api/src/main.rs` (build + merge the
  `strategy_registry` router into the auth-protected surface)

**Interfaces:**
- Consumes: `core_api::strategy_registry::db` (Task 6).
- Produces (used by Task 8's `--submit` and any future caller):
  `core_api::strategy_registry::{router, StrategyRegistryState}` mounted at
  `POST /strategies`, `GET /strategies?status=`, `GET /strategies/{id}`,
  `POST /strategies/{id}/versions/{version}/promotion` — all behind
  slice-L's `require_auth` (bearer service token OR human session+CSRF).

- [ ] **Step 1: Write the failing http.rs unit tests**

`services/core-api/src/strategy_registry/http.rs` (full file):

```rust
//! `/strategies` HTTP surface (Slice M): register a candidate spec, attach a
//! promotion report (verdict-driven status transition), list by status, get
//! by id. Auth-protected — mounted behind slice-L's `require_auth` exactly
//! like D's submit routes (bearer service token OR human session+CSRF).

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;

use crate::strategy_registry::db::{self, StrategyStatus, Verdict};

#[derive(Clone)]
pub struct StrategyRegistryState {
    pub pool: sqlx::PgPool,
}

pub fn router(state: StrategyRegistryState) -> Router {
    Router::new()
        .route("/strategies", post(register).get(list))
        .route("/strategies/{id}", get(get_one))
        .route(
            "/strategies/{id}/versions/{version}/promotion",
            post(promote),
        )
        .with_state(state)
}

fn err(code: StatusCode, msg: String) -> axum::response::Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

fn spec_id_of(spec: &contracts::spec::AnySpec) -> String {
    match spec {
        contracts::spec::AnySpec::V1(v1) => v1.id.clone(),
        contracts::spec::AnySpec::V2(v2) => v2.id.clone(),
    }
}

/// `POST /strategies` — body is an `AnySpec` JSON, validated via
/// `contracts::spec::parse_any` (reject a bad spec 422, mirroring D's
/// `submit_order` risk-rejection status code convention). The spec's own
/// `id` field names the strategy; the row's version auto-bumps.
async fn register(
    State(st): State<StrategyRegistryState>,
    Json(spec_json): Json<serde_json::Value>,
) -> axum::response::Response {
    let spec_text = spec_json.to_string();
    let any_spec = match contracts::spec::parse_any(&spec_text) {
        Ok(s) => s,
        Err(e) => return err(StatusCode::UNPROCESSABLE_ENTITY, format!("invalid spec: {e}")),
    };
    let id = spec_id_of(&any_spec);

    match db::insert_candidate(&st.pool, &id, &spec_json).await {
        Ok(row) => (
            StatusCode::CREATED,
            Json(json!({ "id": row.id, "version": row.version, "status": row.status })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "insert_candidate failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `POST /strategies/{id}/versions/{version}/promotion` — body is a
/// `PromotionReport` JSON (`tools/promote`'s `--submit` output). core-api
/// never links `crates/promotion`/`tools/promote`: only the `verdict` string
/// field is parsed out (`db::Verdict::from_report_json`); the whole body is
/// stored as opaque `jsonb`. A report with no recognizable `verdict` is a
/// 422 (malformed, not a registry-level rejection).
async fn promote(
    State(st): State<StrategyRegistryState>,
    Path((id, version)): Path<(String, i32)>,
    Json(report): Json<serde_json::Value>,
) -> axum::response::Response {
    let Some(verdict) = Verdict::from_report_json(&report) else {
        return err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "promotion report has no recognizable verdict field".into(),
        );
    };
    match db::record_promotion(&st.pool, &id, version, &report, verdict).await {
        Ok(status) => (
            StatusCode::OK,
            Json(json!({ "id": id, "version": version, "status": status })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, id, version, "record_promotion failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

#[derive(Deserialize)]
struct StatusQuery {
    status: Option<String>,
}

fn parse_status(raw: &str) -> Option<StrategyStatus> {
    match raw {
        "candidate" => Some(StrategyStatus::Candidate),
        "approved" => Some(StrategyStatus::Approved),
        "rejected" => Some(StrategyStatus::Rejected),
        "retired" => Some(StrategyStatus::Retired),
        _ => None,
    }
}

/// `GET /strategies?status=<s>` — list rows at that status. A missing or
/// unrecognized `status` query param is a 400 — the endpoint always filters;
/// there is no "list everything" mode in v1 (YAGNI).
async fn list(
    State(st): State<StrategyRegistryState>,
    Query(q): Query<StatusQuery>,
) -> axum::response::Response {
    let Some(status) = q.status.as_deref().and_then(parse_status) else {
        return err(
            StatusCode::BAD_REQUEST,
            "missing or unrecognized ?status= (candidate|approved|rejected|retired)".into(),
        );
    };
    match db::list_by_status(&st.pool, status).await {
        Ok(rows) => (StatusCode::OK, Json(rows)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "list_by_status failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `GET /strategies/{id}` — every version of `id`, newest first.
async fn get_one(
    State(st): State<StrategyRegistryState>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match db::get_by_id(&st.pool, &id).await {
        Ok(rows) if rows.is_empty() => {
            err(StatusCode::NOT_FOUND, format!("unknown strategy {id}"))
        }
        Ok(rows) => (StatusCode::OK, Json(rows)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, id, "get_by_id failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_status_recognizes_every_named_status() {
        assert_eq!(parse_status("candidate"), Some(StrategyStatus::Candidate));
        assert_eq!(parse_status("approved"), Some(StrategyStatus::Approved));
        assert_eq!(parse_status("rejected"), Some(StrategyStatus::Rejected));
        assert_eq!(parse_status("retired"), Some(StrategyStatus::Retired));
        assert_eq!(parse_status("bogus"), None);
    }

    #[test]
    fn spec_id_of_reads_the_v1_example_fixtures_id() {
        let v1_json =
            include_str!("../../../../../contracts/schemas/examples/btc-reversion-v1.json");
        let v1 = contracts::spec::parse_any(v1_json).unwrap();
        assert_eq!(spec_id_of(&v1), "btc-reversion-v1");
    }
}
```

- [ ] **Step 2: Wire the subdomain module's http surface**

Edit `services/core-api/src/strategy_registry/mod.rs` to its new full form:

```rust
//! The strategy registry (Slice M): `strategies` + `strategy_promotions`.
//! Named `strategy_registry`/`StrategyRegistry` to avoid colliding with
//! `contracts::registry::Registry` (the instrument registry).

pub mod db;
pub mod http;

pub use http::{router, StrategyRegistryState};
```

- [ ] **Step 3: Run the unit tests**

Run: `cargo test -p core-api strategy_registry:: 2>&1 | tail -20`
Expected: `test result: ok. 5 passed; 0 failed` (3 from `db.rs` + 2 new from
`http.rs`).

- [ ] **Step 4: Wire the router into `main.rs`'s auth-protected surface**

Read `services/core-api/src/main.rs` first to confirm line numbers, then edit
it. The `submit_router` match block (the one that builds D's order routes +
admin routes when `pool` and `submit_cfg` are both available) gets ONE new
sibling — a `strategy_registry_router` built whenever the DB is up,
independent of whether the submission arm itself is configured (the registry
has no broker dependency). Insert this right after the existing
`submit_router` `match` block closes (i.e. right before the `let auth_cfg =
AuthConfig::from_env();` line):

```rust
    let strategy_registry_router = match pool.clone() {
        Some(pool) => {
            let state = core_api::strategy_registry::StrategyRegistryState { pool };
            tracing::info!("strategy registry ENABLED");
            core_api::strategy_registry::router(state)
        }
        None => {
            tracing::info!("strategy registry disabled (no DB)");
            Router::new()
        }
    };
    let protected_extra = submit_router.merge(strategy_registry_router);
```

Then change every remaining reference to `submit_router` below that point to
`protected_extra`: the `(true, Some(pool))` branch's
`auth_http::build_router(auth_state, mw_state, submit_router)` becomes
`auth_http::build_router(auth_state, mw_state, protected_extra)`, and the
`(false, _) => submit_router` branch becomes `(false, _) => protected_extra`
(auth-disabled mode leaves the registry unauthenticated too, exactly
mirroring today's behavior for D's submit routes).

- [ ] **Step 5: Confirm the service still builds**

Run: `cargo build -p core-api 2>&1 | tail -10`
Expected: `Finished` with no errors.

- [ ] **Step 6: Format + lint**

Run: `cargo fmt --all --check`
Expected: no output.

Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: `Finished` with no warnings.

- [ ] **Step 7: Commit**

```bash
git add services/core-api/src/strategy_registry/http.rs services/core-api/src/strategy_registry/mod.rs services/core-api/src/main.rs
git commit -m "feat(core-api): /strategies endpoints, auth-protected like D's submit routes"
```

---

### Task 8: `--submit` POST wiring in `tools/promote`

**Files:**
- Create: `tools/promote/src/submit.rs`
- Modify: `tools/promote/src/main.rs` (add `mod submit;` + `--registry-url`/
  `--token`/`--submit` CLI flags + the submit call in `main()`)
- Modify: `tools/promote/Cargo.toml` (add `reqwest` with the `blocking`
  feature as a regular dependency; add `axum`/`tokio` as dev-dependencies for
  the offline stub-server test)

**Interfaces:**
- Consumes: `crate::report::PromotionReport` (Task 5).
- Produces: `promote::submit::{submit_report, SubmitError}` with `pub fn
  submit_report(base_url: &str, spec_id: &str, version: i32, token: &str,
  report: &PromotionReport) -> Result<(), SubmitError>` — called from
  `main()` only, no other task depends on it.

- [ ] **Step 1: Add the dependencies**

Edit `tools/promote/Cargo.toml` to its new full form:

```toml
[package]
name = "promote"
version.workspace = true
edition.workspace = true

[dependencies]
contracts = { path = "../../crates/contracts" }
spec-engine = { path = "../../crates/spec-engine" }
promotion = { path = "../../crates/promotion" }
backtester = { path = "../backtester" }
rust_decimal = { workspace = true }
serde = { workspace = true }
serde_json = { workspace = true }
anyhow = { workspace = true }
clap = { workspace = true }
reqwest = { workspace = true, features = ["blocking"] }
thiserror = { workspace = true }

[dev-dependencies]
axum = { workspace = true }
tokio = { workspace = true }
```

- [ ] **Step 2: Write the failing submit tests**

`tools/promote/src/submit.rs` (full file):

```rust
//! `--submit`: POST the finished `PromotionReport` to core-api's registry.
//! Synchronous (`reqwest::blocking`) — `tools/promote` runs one CLI
//! invocation end to end; there is no reason to pull in an async runtime for
//! a single outbound call.

use crate::report::PromotionReport;

#[derive(Debug, thiserror::Error)]
pub enum SubmitError {
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),
    #[error("registry returned {0}: {1}")]
    Status(u16, String),
}

/// POST the report to `{base_url}/strategies/{spec_id}/versions/{version}/promotion`,
/// bearer-authenticated — mirrors bot-runtime's `HttpCoreApiClient` auth
/// pattern (Slice L).
pub fn submit_report(
    base_url: &str,
    spec_id: &str,
    version: i32,
    token: &str,
    report: &PromotionReport,
) -> Result<(), SubmitError> {
    let url = format!(
        "{}/strategies/{spec_id}/versions/{version}/promotion",
        base_url.trim_end_matches('/')
    );
    let client = reqwest::blocking::Client::new();
    let resp = client.post(&url).bearer_auth(token).json(report).send()?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().unwrap_or_default();
        return Err(SubmitError::Status(status.as_u16(), text));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::BacktestSummary;
    use promotion::check::{GateReport, Verdict};
    use promotion::geometry::RecomputedMetrics;
    use rust_decimal::Decimal;

    fn fixture_report() -> PromotionReport {
        PromotionReport {
            spec_id: "promote-golden".to_string(),
            version: Some(1),
            backtest: BacktestSummary {
                sharpe: Decimal::ONE,
                max_drawdown_pct: Decimal::ZERO,
                total_return_pct: Decimal::from(10),
                num_trades: 1,
            },
            gate: GateReport {
                recomputed: RecomputedMetrics {
                    risk_reward: Some(Decimal::new(137, 2)),
                    max_loss_per_position_pct: Some(Decimal::ONE),
                    gross_exposure_fraction: Some(Decimal::new(125, 2)),
                    max_gross_exposure_cap: Decimal::ONE,
                    daily_loss_kill_pct: Decimal::from(50),
                    max_drawdown_kill_pct: Decimal::from(50),
                    dca_exposure_usd: None,
                },
                stated: None,
                violations: vec![],
                verdict: Verdict::Pass,
            },
        }
    }

    /// Spins up a real HTTP server on a background OS thread with its OWN
    /// tokio runtime, and drives it from a PLAIN (non-async) `#[test]` using
    /// `reqwest::blocking` on the main thread — deliberately NOT a
    /// `#[tokio::test]`: `reqwest::blocking` manages its own internal
    /// runtime, and calling it from inside an ambient tokio runtime risks a
    /// "cannot start a runtime from within a runtime" panic. Binding the
    /// `TcpListener` synchronously here (before spawning the thread) avoids
    /// any port-selection race.
    fn spawn_stub_server(
        status: axum::http::StatusCode,
    ) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = std_listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
                let app = axum::Router::new().route(
                    "/strategies/{id}/versions/{version}/promotion",
                    axum::routing::post(move || async move { status }),
                );
                axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    })
                    .await
                    .unwrap();
            });
        });
        // give the background thread a moment to start listening
        std::thread::sleep(std::time::Duration::from_millis(100));
        (addr, handle)
    }

    #[test]
    fn submit_posts_the_report_and_succeeds_on_a_200() {
        let (addr, handle) = spawn_stub_server(axum::http::StatusCode::CREATED);
        let base_url = format!("http://{addr}");
        let result = submit_report(&base_url, "promote-golden", 1, "test-token", &fixture_report());
        assert!(result.is_ok(), "{result:?}");
        handle.join().unwrap();
    }

    #[test]
    fn submit_surfaces_a_non_success_status() {
        let (addr, handle) = spawn_stub_server(axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        let base_url = format!("http://{addr}");
        let result = submit_report(&base_url, "promote-golden", 1, "test-token", &fixture_report());
        match result {
            Err(SubmitError::Status(422, _)) => {}
            other => panic!("expected Status(422, _), got {other:?}"),
        }
        handle.join().unwrap();
    }
}
```

- [ ] **Step 3: Wire `--registry-url`/`--token`/`--submit` into `main.rs`**

Edit `tools/promote/src/main.rs`: add `mod submit;` alongside `mod report;`
at the top:

```rust
mod report;
mod submit;
```

Add three fields to the end of the `Cli` struct (after `out`):

```rust
    /// Core-api base URL to POST the finished report to (with `--submit`).
    #[arg(long)]
    registry_url: Option<String>,
    /// Bearer token for the registry POST (with `--submit`).
    #[arg(long)]
    token: Option<String>,
    /// POST the finished report to `--registry-url` (requires `--version`,
    /// `--registry-url`, and `--token`).
    #[arg(long)]
    submit: bool,
```

Replace `fn main()` with its new full form:

```rust
fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let report = run(&cli)?;
    let json = report
        .to_json()
        .map_err(|e| anyhow::anyhow!("serializing report: {e}"))?;

    if cli.submit {
        let version = cli
            .version
            .ok_or_else(|| anyhow::anyhow!("--submit requires --version"))?;
        let registry_url = cli
            .registry_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("--submit requires --registry-url"))?;
        let token = cli
            .token
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("--submit requires --token"))?;
        submit::submit_report(registry_url, &report.spec_id, version, token, &report)
            .map_err(|e| anyhow::anyhow!("submit: {e}"))?;
    }

    match &cli.out {
        Some(path) => std::fs::write(path, &json)
            .map_err(|e| anyhow::anyhow!("writing report {}: {e}", path.display()))?,
        None => println!("{json}"),
    }
    Ok(())
}
```

Finally, update the four existing golden-test `Cli` constructions in
`main.rs`'s `mod tests` (`golden_cli`) to include the three new fields —
edit the `Cli { ... }` literal inside `golden_cli` to its new full form:

```rust
    fn golden_cli(claims_path: Option<PathBuf>) -> Cli {
        let spec_json = serde_json::to_string(&golden_spec()).unwrap();
        Cli {
            spec: write_temp("spec.json", &spec_json),
            bars: write_temp("bars.ndjson", GOLDEN_BARS_NDJSON),
            claims: claims_path,
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            config: None,
            version: None,
            out: None,
            registry_url: None,
            token: None,
            submit: false,
        }
    }
```

- [ ] **Step 4: Run every `tools/promote` test**

Run: `cargo test -p promote 2>&1 | tail -25`
Expected: `test result: ok. 6 passed; 0 failed` (4 golden tests from Task 5 +
2 new submit tests).

- [ ] **Step 5: Manually exercise `--submit` end to end (optional smoke, not
  part of the automated gate)**

This step is informational — it is NOT required for the task to pass, since
Step 4's offline stub-server test already proves the wiring. Skip it unless
a live core-api + Postgres is already running locally.

- [ ] **Step 6: Format + lint**

Run: `cargo fmt --all --check`
Expected: no output.

Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: `Finished` with no warnings.

- [ ] **Step 7: Commit**

```bash
git add tools/promote/Cargo.toml tools/promote/src/submit.rs tools/promote/src/main.rs
git commit -m "feat(promote): --submit POSTs the finished PromotionReport to the registry"
```

---

### Task 9: workspace gate + `PLAN.md` wrap

**Files:**
- Modify: `PLAN.md` (mark Slice M done, matching the style of the K/L entries)

**Interfaces:** none — this task only runs the full-workspace verification
gate and updates the plan-tracking document; no code changes.

- [ ] **Step 1: Run the full workspace test suite**

Run: `cargo test --workspace 2>&1 | tail -40`
Expected: every crate's `test result: ok.` line, `0 failed` throughout. The
Postgres-gated `strategy_registry_db_it` test stays `--ignored` in this run
(no Postgres needed for the default `just test`/`cargo test --workspace`
gate) — confirm its line reads `... 0 filtered out; ... ignored` rather than
failing.

- [ ] **Step 2: Run `just contracts`(schema validation — unaffected by this
  slice, but confirms nothing was accidentally broken)**

Run: `python3 scripts/validate_contracts.py`
Expected: exits 0, no schema/registry diffs (this slice makes NO proto or
schema changes — a validator failure here would mean something in Tasks 1-8
touched `contracts/` incorrectly).

- [ ] **Step 3: Run the full workspace lint gate**

Run: `cargo fmt --all --check`
Expected: no output.

Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: `Finished` with no warnings.

- [ ] **Step 4: Update `PLAN.md`**

Read `PLAN.md`'s Phase 3 section (the `M — registry + promotion gates`
line), then replace:

```markdown
- [ ] M — registry + promotion gates (recompute metrics from geometry).
```

with (matching the K/L entries' level of detail):

```markdown
- [x] **M — registry + promotion gates**: the deterministic gauntlet Phase 4
  plugs into (branch `phase-3-registry-promotion`, spec+plan
  `docs/superpowers/{specs,plans}/2026-07-18-strategy-registry-promotion.*`).
  A new pure `crates/promotion` (`geometry` recompute from spec geometry only
  — signal_based R:R/max-loss/gross-exposure-vs-spec's-own-cap/kill-switch
  bounds, stop-only → `None`, DCA's dollar-capped exposure; `claims` sidecar
  `StatedMetrics`; `check` — `stated ≠ recomputed` is ALWAYS enforced even
  when a value recomputes, structurally killing the legacy `48cef61` bug
  where a stated lie only got caught if the model omitted the number; plus
  backtest-metric threshold gates folded into the same `GateReport`). A small
  `tools/backtester` lib-surface lift (`run_backtest`, goldens byte-stable)
  feeds a new offline `tools/promote` CLI that assembles a `PromotionReport`
  and (`--submit`) POSTs it to a new `services/core-api/src/strategy_registry/`
  subdomain (migration `0005_strategy_registry.sql`; versioned `strategies` +
  append-only `strategy_promotions`; `POST /strategies`, `POST
  /strategies/{id}/versions/{v}/promotion`, `GET /strategies?status=`, `GET
  /strategies/{id}`, all auth-protected behind slice-L's `require_auth`).
  Postgres-gated integration test proves register→promote→version-bump.
  Additive-only: spec schema untouched, claims stay sidecar, NO proto change.
  Full workspace gate green (fmt + clippy `-D warnings` + `cargo test
  --workspace`). Stacked on `phase-3-spec-v0.2`. **Phase 3 complete — Phase 4
  (LLM strategy factory) is next.**
```

- [ ] **Step 5: Commit**

```bash
git add PLAN.md
git commit -m "docs: mark phase 3 slice M (registry + promotion gates) done in PLAN.md"
```

---

## Self-Review

**1. Spec coverage** — every section of
`docs/superpowers/specs/2026-07-18-strategy-registry-promotion-design.md`
maps to a task:
- Component 1 (`crates/promotion`: geometry/claims/check) → Tasks 1, 2, 4.
- Component 2 (`tools/promote` CLI + backtester lib lift) → Tasks 3, 5, 8.
- Component 3 (core-api `strategy_registry`) → Tasks 6, 7.
- The `48cef61` keystone case → Task 1 (geometry-only) + Task 2 (full
  stated-vs-recomputed Fail assertion).
- Stop-only → `risk_reward = None` → Task 1 + Task 2 (claim-against-`None`
  case).
- DCA geometry (no R:R, dollar-capped exposure) → Task 1 + Task 2's
  `dca_geometry_with_no_claim_passes_without_gating_on_none_fields` test.
- Backtest threshold gates folded into the same `GateReport` → Task 4.
- `PromotionReport` assembly + golden + determinism → Task 5.
- Postgres-gated registry integration test (register, Pass→approved,
  Fail→rejected, list-by-status, get-by-id, version bump on re-register) →
  Task 6.
- 422 on a schema-invalid candidate → Task 7's `register` handler.
- `--submit` → Task 8.
- "No live smoke" (design's explicit non-requirement) → honored; Task 8 Step
  5 documents the optional manual check as informational only, not gated.
- Global constraints (never-trust-stated, money-never-float, additive-only,
  determinism, byte-stable goldens, fmt+clippy gate, no `git add -A`) →
  stated verbatim in the header and enforced by every task's tests/steps.

**2. Placeholder scan** — every step above contains complete, compilable
code (full file contents for new files; exact insertion/replacement text for
edits to existing files) with no "TBD", "handle appropriately", or "similar
to Task N" shorthand. The one intentionally-non-gated step (Task 8 Step 5) is
explicitly marked optional/informational, not a disguised placeholder.

**3. Type consistency** — traced across tasks:
- `RecomputedMetrics` (Task 1) fields are used identically in Task 2's
  `check`/`fold_backtest_gates`, Task 5's `report.gate.recomputed`, and Task
  8's `fixture_report()`.
- `GateConfig`/`Violation`/`GateReport`/`Verdict` (Task 2, extended Task 4)
  are the exact types `tools/promote` (Task 5) imports as
  `promotion::check::{...}` and that Task 8's test constructs directly.
- `BacktestThresholds` (Task 4) field names/types
  (`sharpe`/`max_drawdown_pct`/`num_trades`) match `backtester::Metrics`'s
  own fields exactly, confirmed against `tools/backtester/src/metrics.rs`,
  so Task 5's `run()` maps them with no conversion.
- `run_backtest`/`BacktestConfig` (Task 3) signatures are used identically by
  the rewritten `main.rs` (Task 3) and `tools/promote`'s `run()` (Task 5).
- `PromotionReport`/`BacktestSummary` (Task 5) are the exact types Task 8's
  `submit_report`/`fixture_report` use.
- `StrategyStatus`/`Verdict` (Task 6, `db.rs`) are used identically in Task
  7's `http.rs` (`parse_status`, `Verdict::from_report_json`) and the
  Postgres-gated test.
- No renamed/drifted identifier found between any two tasks.

## Resolved ambiguities and interface findings (for the caller)

- **DCA's exposure has no equity-fraction basis.** The design's Component 1
  bullet says DCA's "exposure" comes "from `max_invested` (+ `buy_amount` /
  `max_buys`)" but doesn't reconcile this with `RecomputedMetrics`'s
  otherwise equity-fraction-based `gross_exposure`/`max_loss_per_position_pct`
  fields — and geometry recompute has no starting-capital input to convert a
  dollar amount into a fraction anyway. Resolved by making
  `gross_exposure_fraction`/`max_loss_per_position_pct` `None` for DCA (an
  honest "not applicable," not a fabricated 0) and adding a DCA-only
  `dca_exposure_usd: Option<Decimal>` dollar field that `check` does not gate
  on in v1 (documented YAGNI, consistent with the design's "capital
  allocation... Phase 4/later" note).
- **"Gross-exposure sanity" is a self-consistency check, not an external
  threshold.** The design's phrase "position_fraction × Risk.max_positions
  vs Risk.max_gross_exposure" compares the recomputed exposure against the
  SPEC'S OWN declared `Risk.max_gross_exposure` cap — not a
  separately-configured `GateConfig` threshold. `check_gross_exposure_cap`
  (Task 2) compares against `RecomputedMetrics.max_gross_exposure_cap`
  (carried straight from the spec's `Risk`), with only the `enforce` flag
  coming from `GateConfig`.
- **`rust_decimal::Decimal::from_f64` vs `from_f64_retain`.** Verified by
  direct experiment: `from_f64_retain(5.48)` (used elsewhere in
  spec-engine/backtester for internal fill-price math) yields
  `5.480000000000000426325641455` — full binary-precision noise that would
  corrupt this crate's exact stated-vs-recomputed comparisons and byte-stable
  goldens. `crates/promotion::geometry` deliberately uses `Decimal::from_f64`
  instead (shortest-round-trip conversion, verified to give clean `1.37` for
  the `5.48/4.0` keystone case) — a documented, deliberate deviation from the
  codebase's existing convention, scoped to this one new crate.
- **`chrono`'s `serde` feature was never enabled anywhere in the workspace.**
  Confirmed via `cargo tree -e features`: only `alloc`/`std` reach `chrono`
  transitively through `sqlx-postgres`. Task 6 adds `features = ["serde"]` to
  core-api's own `chrono` dependency line (additive, core-api-scoped) so
  `StrategyRow.created_at: DateTime<Utc>` can derive `Serialize`.
  Confirmed no other crate in the workspace serializes a `chrono::DateTime`
  today, so this is new capability, not a fix to something broken.
- **`PromotionReport.version` is `Option<i32>`, not required.** The design's
  own field list writes `version?` (with the question mark) for exactly this
  reason: the gate can run offline before a spec is ever registered. Task 5
  introduces the field as `Option<i32>` (populated by a `--version` CLI flag
  from the start) so Task 8's `--submit` needs no later struct change — it
  only adds the runtime requirement that `--submit` demands `--version` be
  `Some`.
- **`reqwest::blocking` chosen over async/tokio for `tools/promote`.** The
  design doesn't specify sync vs. async for the CLI's outbound POST. Since
  the whole tool is a single offline invocation ending in at most one HTTP
  call, `reqwest::blocking` (Task 8) avoids pulling `#[tokio::main]` into an
  otherwise fully synchronous CLI — mirrors `tools/backtester`'s own
  synchronous `main()`. The Task 8 test deliberately drives the stub server
  from a background thread with its own tokio runtime rather than
  `#[tokio::test]`, to avoid the well-known "runtime within a runtime" panic
  that `reqwest::blocking` triggers when called from an ambient async context.

