//! `crates/promotion` — the deterministic promotion gate: recompute every
//! derived metric from a strategy spec's own geometry (never trust a
//! model-stated claim), compare against an optional sidecar claim, and gate
//! on thresholds. Pure: no IO, no clock, no RNG — every type is `Decimal`.
//! Shared by `tools/promote` (Phase 3) and, later, `agent-runner` (Phase 4).
//! See `docs/superpowers/specs/2026-07-18-strategy-registry-promotion-design.md`.

pub mod check;
pub mod claims;
pub mod geometry;
pub mod lineage;
pub mod report;
