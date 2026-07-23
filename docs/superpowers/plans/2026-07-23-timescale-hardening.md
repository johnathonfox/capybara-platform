# Timescale Hardening + Shared Reader + Polish — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Steps use `- [ ]` checkboxes.

**Goal:** (1) de-duplicate the Timescale `md_bars_1m` reader into one shared crate; (2) make the consolidator's writer self-heal if Postgres is down at boot; (3) small logged-minor polish.

**Architecture:** Behavior-preserving refactor + a resilience change to the consolidator boot path. Lower-risk than a feature slice — but the consolidator change touches data-durability, so it gets a real review.

**Tech Stack:** Rust (tokio, sqlx, rust_decimal, spec-engine, common).

## Global Constraints
- **Behavior-preserving** where noted — existing tests stay green; no golden/fixture mutated; money is `Decimal`, never f64.
- `clippy -D warnings` + `cargo fmt --all --check` clean at every commit. Verify with `cargo test --workspace` and CHECK THE EXIT CODE (a grep for "test result" masks compile failures; `cargo check` skips `#[cfg(test)]`).
- Stage only changed files (NEVER `git add -A` — tracked secret env files). Conventional commits, attribution disabled.

---

### Task 1: Shared `marketdata-store` crate (de-dup the Timescale reader)

The read-side `PgConfig`(`MARKETDATA_DB`)/`build_options`/`connect`/`fetch_bars` over `md_bars_1m` is byte-duplicated in `services/agent-runner/src/factory/bars.rs` and `tools/backtester/src/timescale_bars.rs` (and `PgConfig`/`connect` in `services/consolidator/src/db.rs`). Extract once.

**Files:**
- Create: `crates/marketdata-store/Cargo.toml` + `crates/marketdata-store/src/lib.rs` — `PgConfig` (host/port/user/password from `PG*`, database from `MARKETDATA_DB` default `marketdata`), `build_options`, `connect(&PgConfig) -> PgPool`, `fetch_bars(&PgPool, instrument_id, span, from_ns, to_ns) -> Result<Vec<spec_engine::Bar>, MarketDataStoreError>`. Deps (all `{ workspace = true }`): `sqlx` (postgres/runtime-tokio/tls-rustls/macros/rust_decimal/chrono), `rust_decimal`, `spec-engine`, `common`, `thiserror`. Move the postgres-gated `#[ignore]` reader ITs here.
- Modify: root `Cargo.toml` (add member + `[workspace.dependencies]` entry).
- Modify: `services/agent-runner/src/factory/bars.rs` — use `marketdata_store::{PgConfig, connect, fetch_bars}`; keep the `FactoryError::Bars` mapping at the call boundary (map the store error). Delete the duplicated impl.
- Modify: `tools/backtester/src/timescale_bars.rs` — use the shared crate; delete the duplicate.
- Modify: `services/consolidator/src/db.rs` — re-use `marketdata_store::{PgConfig, build_options, connect}`; KEEP `run_migrations` + `ensure_database` local (write-specific).

**Interfaces:**
- Produces: `marketdata_store::{PgConfig, build_options, connect, fetch_bars, MarketDataStoreError}`.

- [ ] Create the crate with the reader + a `build_options_maps_every_part` unit test and the `from_env_defaults_database_to_marketdata` test (moved from the old sites). Move the postgres-gated fetch ITs.
- [ ] Migrate the three consumers; delete duplicated code; adjust `Cargo.toml`s.
- [ ] `cargo test --workspace` EXIT 0 (existing agent-runner/backtester/consolidator tests still green — behavior-preserving), fmt + clippy clean. Commit.

### Task 2: Consolidator writer self-heal (DB-unreachable-at-boot hardening)

Today (`services/consolidator/src/main.rs`): if Postgres is unreachable at boot, `connect` fails once and the writer is disabled for the whole process lifetime while the pod still reports Ready. Make it self-heal.

**Files:**
- Modify: `services/consolidator/src/main.rs` — replace the one-shot connect with a **connect-with-backoff** task: retry `ensure_database` + `connect` + `run_migrations` on a bounded exponential backoff until success, THEN `persist::spawn_all`. The service still serves health immediately; writer comes up whenever Postgres does.
- Modify (if a helper is cleaner): add a small `connect_with_backoff` in `services/consolidator/src/db.rs` (pure-ish, unit-testable retry/backoff schedule).
- Optionally reflect writer-not-yet-up in `/readyz` if the shared server exposes a readiness hook without large churn; otherwise a clear log is acceptable (note which you chose).

**Interfaces:** Consumes `marketdata_store::connect` (from Task 1) + local `run_migrations`/`ensure_database`.

- [ ] Failing test: the backoff schedule helper produces the expected increasing delays and is bounded (unit-testable without a real DB). Run, fail.
- [ ] Implement the retry loop (spawned task); on repeated failure it keeps trying, never permanently disables. Log each attempt (no secrets). Once connected → migrate → spawn writer.
- [ ] `cargo test --workspace` EXIT 0, fmt + clippy clean. Commit.

### Task 3: Polish (logged minors — do the worthwhile, skip the rest with rationale)

**Files:**
- Modify: `services/agent-runner/src/pipeline/**` (the re-ask path) — when a live provider returns unparseable JSON, the re-ask must include a short error hint (e.g. "previous output was not valid JSON; return exactly one JSON object") instead of resending the identical prompt. Add/adjust a unit test.
- Verify only: guardrail `strip_control` Unicode `Cf`/bidi handling — confirm whether PR #31 already covers it; if so, note "already handled, no change"; if not, extend `strip_control` to drop `Cf`/bidi-override code points + test.
- **Explicitly SKIP** the backtester `resolve_buy_*`/`resolve_sell_*` DRY dedup — the Task-3 reviewer judged the duplication *easier to audit line-by-line for a money-path function*; deduping reduces auditability. Document the skip in the report.
- **Defer** the `close_position` handler mock-seam test — it needs abstracting the concrete `alpaca::TradingClient` behind a trait (more than polish); the pure `closeable_side_qty` logic is already unit-tested. Note as a follow-up, do not build here.

- [ ] Re-ask error-hint change + test; run.
- [ ] Guardrail verification (change only if genuinely uncovered).
- [ ] `cargo test --workspace` EXIT 0, fmt + clippy clean. Commit.

---
## Notes for the executor
- One implementer per task, sequential (Task 2 depends on Task 1's `marketdata_store::connect`). Review after each; whole-branch review at the end.
- Task 1 is behavior-preserving — the review's job is to confirm NO behavior changed and the duplication is truly gone.
- After each task: append `Task N: complete (...)` to `.superpowers/sdd/progress.md`.
