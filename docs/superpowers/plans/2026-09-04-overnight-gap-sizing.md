# F-11 Overnight Gap Sizing Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Refuse a bot order whose resulting overnight position could lose more than the spec's daily-loss kill budget in a p1 overnight gap, and warn the operator on the same condition.

**Architecture:** A batch job derives per-instrument overnight gap percentiles from bars already in Timescale and writes them to `instrument_gap_stats`. core-api reads them through a TTL cache modelled exactly on `ShortabilityCache`. A pure function turns (resulting position, price, gap stat, equity, kill pct) into a three-valued verdict. Enforcement lives in `submit::http` on the authenticated principal — bots refused, operator warned — following the `extended_hours` precedent, because the risk engine judges the order and not the caller.

**Tech Stack:** Rust, sqlx, rust_decimal, proptest, TimescaleDB, axum.

**Spec:** `docs/superpowers/specs/2026-09-03-overnight-gap-sizing-design.md`

## Global Constraints

- **Money is never a float.** Decimal strings on the wire, `rust_decimal::Decimal` in code. `Decimal::from_str_exact`, never `from_str`, for values that get subtracted.
- **Percentiles are stored `numeric`**, read as `Decimal`. The gap *series* may be f64 during computation (it is statistics over ratios, not money), but the stored p1 and everything downstream of it is `Decimal`.
- **Three-valued, never two.** `Known` / `NotApplicable` / `Unknown`. `Unknown` must never render or behave as "within budget".
- **Regular-session prints only** when deriving a gap. `common::session` owns the boundary. An extended-hours print is not "the open".
- **`thiserror` in library crates, `anyhow` only at binary edges.**
- **Workspace lints:** `cargo clippy --workspace --all-targets -- -D warnings` must pass.
- **Additive only.** No published schema, topic payload, or golden fixture is mutated in place.
- **Golden fixtures are captured real wire frames**, never hand-written.

---

### Task 1: `instrument_gap_stats` table

**Files:**
- Create: `crates/marketdata-store/migrations/0004_instrument_gap_stats.sql` (confirm the next free number with `ls crates/marketdata-store/migrations/`)
- Test: `crates/marketdata-store/tests/gap_stats_migration_it.rs`

**Interfaces:**
- Consumes: nothing.
- Produces: table `instrument_gap_stats` with columns `instrument_id text primary key`, `sample_count int not null`, `window_start_ns bigint not null`, `window_end_ns bigint not null`, `p1_gap_pct numeric not null`, `p5_gap_pct numeric not null`, `p50_gap_pct numeric not null`, `computed_at timestamptz not null default now()`.

- [ ] **Step 1: Write the failing test**

```rust
//! Requires TIMESCALE_TEST_URL, like every other marketdata-store integration test.
use sqlx::Row;

#[tokio::test]
#[ignore = "requires TIMESCALE_TEST_URL"]
async fn gap_stats_table_has_the_expected_shape() {
    let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();

    let rows = sqlx::query(
        "SELECT column_name, data_type, is_nullable \
         FROM information_schema.columns WHERE table_name = 'instrument_gap_stats' \
         ORDER BY column_name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();

    let cols: Vec<(String, String, String)> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();

    let names: Vec<&str> = cols.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "computed_at", "instrument_id", "p1_gap_pct", "p5_gap_pct",
            "p50_gap_pct", "sample_count", "window_end_ns", "window_start_ns",
        ]
    );

    // Money-adjacent columns MUST be numeric. A double precision here would put
    // the whole gap figure back on a float, which is the rule this repo does not
    // bend (CLAUDE.md principle #4).
    for name in ["p1_gap_pct", "p5_gap_pct", "p50_gap_pct"] {
        let c = cols.iter().find(|c| c.0 == name).unwrap();
        assert_eq!(c.1, "numeric", "{name} must be numeric, not a float");
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `TIMESCALE_TEST_URL=postgres://trading:trading@localhost:5433/marketdata cargo test -p marketdata-store gap_stats -- --ignored`
Expected: FAIL — the assertion on `names` fails with an empty vector, because the table does not exist.

- [ ] **Step 3: Write the migration**

```sql
-- Per-instrument overnight gap percentiles, derived from md_bars_1m by
-- tools/gap-stats. Not a hypertable: one row per instrument, rewritten in
-- place, never a time series.
--
-- Percentiles are `numeric`, not `double precision`. They are multiplied by a
-- position's notional to produce a dollar figure that gates an order, so they
-- are money-adjacent and must not pass through a float (CLAUDE.md #4).
--
-- Percentages are stored SIGNED and negative for a downward gap: p1_gap_pct for
-- SOXL is about -14.44. Callers take the absolute value when computing a loss;
-- storing the sign keeps the row readable as what it is.
CREATE TABLE IF NOT EXISTS instrument_gap_stats (
    instrument_id   text        PRIMARY KEY,
    sample_count    int         NOT NULL,
    window_start_ns bigint      NOT NULL,
    window_end_ns   bigint      NOT NULL,
    p1_gap_pct      numeric     NOT NULL,
    p5_gap_pct      numeric     NOT NULL,
    p50_gap_pct     numeric     NOT NULL,
    computed_at     timestamptz NOT NULL DEFAULT now()
);
```

- [ ] **Step 4: Run test to verify it passes**

Run: `TIMESCALE_TEST_URL=postgres://trading:trading@localhost:5433/marketdata cargo test -p marketdata-store gap_stats -- --ignored`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add crates/marketdata-store/migrations/0004_instrument_gap_stats.sql \
        crates/marketdata-store/tests/gap_stats_migration_it.rs
git commit -m "feat(marketdata-store): instrument_gap_stats table for F-11"
```

---

### Task 2: Gap computation (pure)

**Files:**
- Create: `tools/gap-stats/Cargo.toml`, `tools/gap-stats/src/lib.rs`, `tools/gap-stats/src/gap.rs`
- Modify: root `Cargo.toml` — add `tools/gap-stats` to `members`
- Test: inline `#[cfg(test)] mod tests` in `tools/gap-stats/src/gap.rs`

**Interfaces:**
- Consumes: nothing.
- Produces:
  - `pub struct SessionClose { pub session_date: i64, pub open_px: Decimal, pub close_px: Decimal }`
  - `pub fn overnight_gaps(sessions: &[SessionClose]) -> Vec<Decimal>` — `(open[i] - close[i-1]) / close[i-1] * 100`, signed, in percent
  - `pub struct Percentiles { pub p1: Decimal, pub p5: Decimal, pub p50: Decimal }`
  - `pub fn percentiles(gaps: &[Decimal]) -> Option<Percentiles>` — `None` for an empty slice

- [ ] **Step 1: Write the failing test**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal { Decimal::from_str_exact(s).unwrap() }

    fn session(date: i64, open: &str, close: &str) -> SessionClose {
        SessionClose { session_date: date, open_px: d(open), close_px: d(close) }
    }

    #[test]
    fn a_gap_is_open_against_the_previous_close_not_the_same_session() {
        // Two sessions -> exactly one gap. The first session has no predecessor
        // and therefore contributes no gap at all.
        let s = vec![session(1, "100", "110"), session(2, "99", "105")];
        // (99 - 110) / 110 * 100 = -10
        assert_eq!(overnight_gaps(&s), vec![d("-10")]);
    }

    #[test]
    fn a_single_session_yields_no_gaps() {
        assert!(overnight_gaps(&[session(1, "100", "110")]).is_empty());
    }

    #[test]
    fn an_upward_gap_is_positive() {
        let s = vec![session(1, "100", "100"), session(2, "105", "105")];
        assert_eq!(overnight_gaps(&s), vec![d("5")]);
    }

    #[test]
    fn a_zero_previous_close_is_skipped_rather_than_dividing_by_zero() {
        let s = vec![session(1, "100", "0"), session(2, "50", "50")];
        assert!(overnight_gaps(&s).is_empty());
    }

    #[test]
    fn percentiles_pick_the_nearest_rank_and_p1_is_the_worst_tail() {
        // 100 samples: -100 .. -1. Nearest-rank p1 is the 1st of 100 ascending.
        let gaps: Vec<Decimal> = (1..=100).map(|i| Decimal::from(-i)).collect();
        let p = percentiles(&gaps).unwrap();
        assert_eq!(p.p1, d("-100"), "p1 must be the WORST tail, not the best");
        assert_eq!(p.p5, d("-96"));
        assert_eq!(p.p50, d("-51"));
    }

    #[test]
    fn percentiles_of_nothing_is_none_rather_than_zero() {
        assert!(percentiles(&[]).is_none(), "zero would read as 'no gap risk'");
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p gap-stats gap::`
Expected: FAIL to compile — `SessionClose`, `overnight_gaps`, `percentiles` do not exist.

- [ ] **Step 3: Write minimal implementation**

```rust
//! Overnight gap statistics, as pure arithmetic over completed sessions.
//!
//! Nothing here reads a database or a clock, so the whole computation is
//! testable without either.

use rust_decimal::Decimal;

/// One completed regular-hours session's opening and closing print.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionClose {
    /// Session date as days since epoch. Only used for ordering and provenance.
    pub session_date: i64,
    pub open_px: Decimal,
    pub close_px: Decimal,
}

/// Signed overnight gap percentages: `(open - prev_close) / prev_close * 100`.
///
/// Negative is a downward gap, which is the direction that jumps a long's stop.
/// The first session contributes nothing — it has no predecessor — so N sessions
/// yield at most N-1 gaps.
///
/// A zero previous close is skipped rather than producing an infinity: it means
/// the vendor gave us a session we cannot reason about, and a fabricated value
/// here would flow into a number that gates orders.
pub fn overnight_gaps(sessions: &[SessionClose]) -> Vec<Decimal> {
    let hundred = Decimal::from(100);
    sessions
        .windows(2)
        .filter_map(|w| {
            let prev_close = w[0].close_px;
            if prev_close.is_zero() {
                return None;
            }
            Some((w[1].open_px - prev_close) / prev_close * hundred)
        })
        .collect()
}

/// Nearest-rank percentiles over the gap distribution.
#[derive(Debug, Clone, PartialEq)]
pub struct Percentiles {
    /// The 1st percentile — the WORST tail, the number this feature gates on.
    pub p1: Decimal,
    pub p5: Decimal,
    pub p50: Decimal,
}

/// `None` for an empty sample. A zero would be indistinguishable from "this
/// instrument never gaps", which is the opposite of "we have no idea".
pub fn percentiles(gaps: &[Decimal]) -> Option<Percentiles> {
    if gaps.is_empty() {
        return None;
    }
    let mut sorted = gaps.to_vec();
    sorted.sort();
    let pick = |pct: usize| -> Decimal {
        // Nearest-rank on the ASCENDING series, so p1 is the worst loss.
        let rank = (pct * sorted.len()).div_ceil(100).max(1);
        sorted[rank - 1]
    };
    Some(Percentiles { p1: pick(1), p5: pick(5), p50: pick(50) })
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p gap-stats gap::`
Expected: PASS (6 tests)

- [ ] **Step 5: Commit**

```bash
git add tools/gap-stats Cargo.toml
git commit -m "feat(gap-stats): pure overnight gap and percentile computation"
```

---

### Task 3: Gap-stats job over real bars

**Files:**
- Create: `tools/gap-stats/src/sessions.rs`, `tools/gap-stats/src/main.rs`
- Create: `tools/gap-stats/tests/fixtures/SOXL_1m_bars.ndjson` — **captured, not written**, see Step 1
- Test: `tools/gap-stats/tests/golden_sessions.rs`

**Interfaces:**
- Consumes: Task 2's `SessionClose`, `overnight_gaps`, `percentiles`.
- Produces: `pub fn sessions_from_bars(bars: &[Bar]) -> Vec<SessionClose>` where `Bar` is `{ ts_ns: i64, open: Decimal, close: Decimal }`; binary `gap-stats` writing `instrument_gap_stats`.

- [ ] **Step 1: Capture the fixture (NOT hand-written)**

Fabricated fixtures are banned here for cause — the legacy system's stayed green while real frames failed (`docs/legacy/LESSONS.md`). Capture real bars from the marketdata database:

```bash
psql "$TIMESCALE_TEST_URL" -tAc \
  "SELECT json_build_object('ts_ns', ts_ns, 'open', open, 'close', close) \
   FROM md_bars_1m WHERE instrument_id = 'SOXL.US' \
   ORDER BY ts_ns LIMIT 5000" \
  > tools/gap-stats/tests/fixtures/SOXL_1m_bars.ndjson
```

Write `tools/gap-stats/tests/fixtures/PROVENANCE.md` recording the query, the date, and the row count.

- [ ] **Step 2: Write the failing test**

```rust
//! Sessions derived from REAL captured bars. Hand-written bars would let a
//! session-boundary bug pass: ~59% of a US equity's 1m bars fall outside
//! regular hours (F-2), and only real data has that shape.
use gap_stats::sessions::{sessions_from_bars, Bar};
use rust_decimal::Decimal;

fn load() -> Vec<Bar> {
    let raw = include_str!("fixtures/SOXL_1m_bars.ndjson");
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            Bar {
                ts_ns: v["ts_ns"].as_i64().unwrap(),
                open: Decimal::from_str_exact(v["open"].as_str().unwrap()).unwrap(),
                close: Decimal::from_str_exact(v["close"].as_str().unwrap()).unwrap(),
            }
        })
        .collect()
}

#[test]
fn sessions_are_derived_from_real_bars() {
    let sessions = sessions_from_bars(&load());
    assert!(!sessions.is_empty(), "real bars must yield at least one session");
    // One session per date, never more.
    let mut dates: Vec<i64> = sessions.iter().map(|s| s.session_date).collect();
    let before = dates.len();
    dates.dedup();
    assert_eq!(before, dates.len(), "sessions must be unique per date");
}

#[test]
fn extended_hours_bars_do_not_become_the_open() {
    // The earliest bar of a day is typically pre-market. The session open must
    // be the first REGULAR-hours print, so it must not equal the day's first bar
    // whenever that bar is outside RTH.
    let bars = load();
    let sessions = sessions_from_bars(&bars);
    let first_session = &sessions[0];
    let day_first_bar = bars
        .iter()
        .find(|b| common::session::session_date(b.ts_ns) == first_session.session_date)
        .unwrap();
    if !common::session::is_regular_hours(day_first_bar.ts_ns) {
        assert_ne!(
            first_session.open_px, day_first_bar.open,
            "an extended-hours print must not stand in for the session open"
        );
    }
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test -p gap-stats --test golden_sessions`
Expected: FAIL to compile — `sessions_from_bars` does not exist.

- [ ] **Step 4: Write the implementation**

Check `common::session`'s actual exported names first (`grep -n "pub fn" crates/common/src/session.rs`) and use them; the test above assumes `session_date` and `is_regular_hours`.

```rust
//! Fold 1m bars into one regular-hours session per date.

use crate::gap::SessionClose;
use rust_decimal::Decimal;

#[derive(Debug, Clone)]
pub struct Bar {
    pub ts_ns: i64,
    pub open: Decimal,
    pub close: Decimal,
}

/// One `SessionClose` per date, built from REGULAR-HOURS bars only.
///
/// The filter is the point. ~59% of a US equity's 1m bars fall outside regular
/// trading hours (`F-2`), and a pre-market print is itself a partial move
/// toward the open — using it as "the open" measures a smaller gap than the one
/// a stop actually faces, which would understate exactly the risk this feature
/// exists to bound.
pub fn sessions_from_bars(bars: &[Bar]) -> Vec<SessionClose> {
    let mut out: Vec<SessionClose> = Vec::new();
    for bar in bars.iter().filter(|b| common::session::is_regular_hours(b.ts_ns)) {
        let date = common::session::session_date(bar.ts_ns);
        match out.last_mut() {
            // Bars arrive ordered, so the running last entry is this date's.
            Some(s) if s.session_date == date => s.close_px = bar.close,
            _ => out.push(SessionClose {
                session_date: date,
                open_px: bar.open,
                close_px: bar.close,
            }),
        }
    }
    out
}
```

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test -p gap-stats`
Expected: PASS

- [ ] **Step 6: Write the binary**

```rust
//! Recompute `instrument_gap_stats` for every instrument in the registry.
//! Batch job: reads bars, writes one row per instrument, exits.
use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    common::telemetry::init("gap-stats");
    let cfg = marketdata_store::PgConfig::from_env();
    let pool = marketdata_store::connect(&cfg).await?;
    let registry = contracts::registry::load()?;

    for instrument in registry.instruments() {
        // Crypto trades continuously: it has no overnight gap, and computing one
        // would invent a number. Skipped here, surfaced as NotApplicable by the
        // reader in Task 4.
        if instrument.asset_class == "crypto" {
            continue;
        }
        let bars = fetch_bars_for(&pool, &instrument.id).await?;
        let sessions = gap_stats::sessions::sessions_from_bars(&bars);
        let gaps = gap_stats::gap::overnight_gaps(&sessions);
        let Some(p) = gap_stats::gap::percentiles(&gaps) else {
            tracing::warn!(instrument = %instrument.id, "no gaps computed; row left absent");
            continue;
        };
        sqlx::query(
            "INSERT INTO instrument_gap_stats \
             (instrument_id, sample_count, window_start_ns, window_end_ns, \
              p1_gap_pct, p5_gap_pct, p50_gap_pct, computed_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7, now()) \
             ON CONFLICT (instrument_id) DO UPDATE SET \
               sample_count = EXCLUDED.sample_count, \
               window_start_ns = EXCLUDED.window_start_ns, \
               window_end_ns = EXCLUDED.window_end_ns, \
               p1_gap_pct = EXCLUDED.p1_gap_pct, \
               p5_gap_pct = EXCLUDED.p5_gap_pct, \
               p50_gap_pct = EXCLUDED.p50_gap_pct, \
               computed_at = now()",
        )
        .bind(&instrument.id)
        .bind(gaps.len() as i32)
        .bind(sessions.first().map(|s| s.session_date).unwrap_or_default())
        .bind(sessions.last().map(|s| s.session_date).unwrap_or_default())
        .bind(p.p1)
        .bind(p.p5)
        .bind(p.p50)
        .execute(&pool)
        .await?;
    }
    Ok(())
}
```

- [ ] **Step 7: Commit**

```bash
git add tools/gap-stats
git commit -m "feat(gap-stats): derive session gaps from real bars and persist"
```

---

### Task 4: `GapStatsCache` in core-api

**Files:**
- Create: `services/core-api/src/risk/gap_stats.rs`
- Modify: `services/core-api/src/risk/mod.rs` — add `pub mod gap_stats;`
- Test: inline `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: nothing from earlier tasks at compile time; reads the Task 1 table at runtime.
- Produces:
  - `pub enum UnknownReason { NoRow, TooFewSamples, Stale }`
  - `pub enum GapStat { Known { p1_pct: Decimal, sample_count: i32 }, NotApplicable, Unknown(UnknownReason) }`
  - `pub struct GapStatsCache` with `pub fn new(ttl: Duration, min_samples: i32, max_age: Duration) -> Self` and `pub async fn get_or_fetch<F, Fut>(&self, instrument_id: &str, is_crypto: bool, fetch: F) -> GapStat`

- [ ] **Step 1: Write the failing test**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::time::Duration;

    fn cache() -> GapStatsCache {
        GapStatsCache::new(Duration::from_secs(60), 100, Duration::from_secs(60 * 60 * 24 * 30))
    }

    fn row(samples: i32, age_secs: u64) -> GapRow {
        GapRow {
            p1_gap_pct: Decimal::from_str_exact("-14.44").unwrap(),
            sample_count: samples,
            age: Duration::from_secs(age_secs),
        }
    }

    #[tokio::test]
    async fn crypto_is_not_applicable_and_never_queries() {
        let mut called = false;
        let stat = cache()
            .get_or_fetch("BTC-USD.X", true, || { called = true; async { None } })
            .await;
        assert_eq!(stat, GapStat::NotApplicable);
        assert!(!called, "crypto must not hit the database at all");
    }

    #[tokio::test]
    async fn a_missing_row_is_unknown_not_zero() {
        let stat = cache().get_or_fetch("NEW.US", false, || async { None }).await;
        assert_eq!(stat, GapStat::Unknown(UnknownReason::NoRow));
    }

    #[tokio::test]
    async fn too_few_samples_is_unknown() {
        let stat = cache().get_or_fetch("THIN.US", false, || async { Some(row(3, 0)) }).await;
        assert_eq!(stat, GapStat::Unknown(UnknownReason::TooFewSamples));
    }

    #[tokio::test]
    async fn a_stale_window_is_unknown_rather_than_quietly_trusted() {
        // The stats job stopping is the failure mode that would silently disable
        // the whole cap; staleness has to be visible.
        let stat = cache()
            .get_or_fetch("OLD.US", false, || async { Some(row(500, 60 * 60 * 24 * 400)) })
            .await;
        assert_eq!(stat, GapStat::Unknown(UnknownReason::Stale));
    }

    #[tokio::test]
    async fn a_good_row_is_known() {
        let stat = cache().get_or_fetch("SOXL.US", false, || async { Some(row(500, 0)) }).await;
        match stat {
            GapStat::Known { p1_pct, sample_count } => {
                assert_eq!(p1_pct, Decimal::from_str_exact("-14.44").unwrap());
                assert_eq!(sample_count, 500);
            }
            other => panic!("expected Known, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_second_call_within_the_ttl_does_not_refetch() {
        let c = cache();
        let mut calls = 0;
        for _ in 0..2 {
            c.get_or_fetch("SOXL.US", false, || { calls += 1; async { Some(row(500, 0)) } }).await;
        }
        assert_eq!(calls, 1, "the TTL cache must absorb the second call");
    }

    #[tokio::test]
    async fn an_unknown_result_is_not_cached() {
        // Mirrors ShortabilityCache: only a definitive answer is pinned, so a
        // transient database failure is retried on the next order rather than
        // held for the whole TTL.
        let c = cache();
        let mut calls = 0;
        for _ in 0..2 {
            c.get_or_fetch("NEW.US", false, || { calls += 1; async { None } }).await;
        }
        assert_eq!(calls, 2);
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p core-api gap_stats::`
Expected: FAIL to compile — nothing in the module exists.

- [ ] **Step 3: Write the implementation**

Model it on `services/core-api/src/risk/shortability.rs` — same I/O-agnostic closure shape, same "only cache a definitive answer" rule.

```rust
//! Per-instrument overnight gap statistics with a short-TTL in-memory cache.
//!
//! Deliberately I/O-agnostic in the same way as [`super::shortability`]:
//! `get_or_fetch` takes the fetch as a closure, so production wires it to the
//! marketdata pool while tests inject values and assert cache hits without a
//! database.

use std::collections::HashMap;
use std::future::Future;
use std::time::{Duration, Instant};

use rust_decimal::Decimal;
use tokio::sync::Mutex;

/// Why a statistic could not be used. Never collapsed into "no risk".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownReason {
    NoRow,
    TooFewSamples,
    Stale,
}

/// Three-valued by design. `Unknown` must never behave as `Known { p1: 0 }`:
/// "we could not judge this" and "this cannot gap" are different facts, and
/// collapsing them is the SP3 B5 / F-7 shape this repo has already hit twice.
#[derive(Debug, Clone, PartialEq)]
pub enum GapStat {
    Known { p1_pct: Decimal, sample_count: i32 },
    /// Crypto: trades continuously, so there is no overnight gap to measure.
    NotApplicable,
    Unknown(UnknownReason),
}

/// One row as read from `instrument_gap_stats`.
#[derive(Debug, Clone)]
pub struct GapRow {
    pub p1_gap_pct: Decimal,
    pub sample_count: i32,
    pub age: Duration,
}

pub struct GapStatsCache {
    ttl: Duration,
    min_samples: i32,
    max_age: Duration,
    entries: Mutex<HashMap<String, (Instant, GapStat)>>,
}

impl GapStatsCache {
    pub fn new(ttl: Duration, min_samples: i32, max_age: Duration) -> Self {
        Self { ttl, min_samples, max_age, entries: Mutex::new(HashMap::new()) }
    }

    pub async fn get_or_fetch<F, Fut>(
        &self,
        instrument_id: &str,
        is_crypto: bool,
        fetch: F,
    ) -> GapStat
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Option<GapRow>>,
    {
        if is_crypto {
            return GapStat::NotApplicable;
        }
        {
            let entries = self.entries.lock().await;
            if let Some((at, stat)) = entries.get(instrument_id) {
                if at.elapsed() < self.ttl {
                    return stat.clone();
                }
            }
        }
        let stat = match fetch().await {
            None => GapStat::Unknown(UnknownReason::NoRow),
            Some(row) if row.sample_count < self.min_samples => {
                GapStat::Unknown(UnknownReason::TooFewSamples)
            }
            Some(row) if row.age > self.max_age => GapStat::Unknown(UnknownReason::Stale),
            Some(row) => GapStat::Known {
                p1_pct: row.p1_gap_pct,
                sample_count: row.sample_count,
            },
        };
        // Only a definitive answer is cached. An Unknown is retried on the next
        // order rather than pinned for the whole TTL.
        if matches!(stat, GapStat::Known { .. }) {
            self.entries
                .lock()
                .await
                .insert(instrument_id.to_string(), (Instant::now(), stat.clone()));
        }
        stat
    }
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p core-api gap_stats::`
Expected: PASS (7 tests)

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/risk/gap_stats.rs services/core-api/src/risk/mod.rs
git commit -m "feat(core-api): three-valued gap statistic cache"
```

---

### Task 5: The budget check (pure, property-tested)

**Files:**
- Create: `services/core-api/src/risk/overnight_gap.rs`
- Modify: `services/core-api/src/risk/mod.rs` — add `pub mod overnight_gap;`
- Modify: `services/core-api/Cargo.toml` — add `proptest` under `[dev-dependencies]` if absent
- Test: inline `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: Task 4's `GapStat`, `UnknownReason`.
- Produces:
  - `pub struct GapBudget { pub worst_case: Decimal, pub budget: Decimal }`
  - `pub enum GapVerdict { WithinBudget(GapBudget), Breach(GapBudget), NotApplicable, Unknown(UnknownReason) }`
  - `pub fn evaluate(net_qty_after: Decimal, price: Decimal, stat: &GapStat, equity: Decimal, daily_loss_kill_pct: Decimal) -> GapVerdict`

- [ ] **Step 1: Write the failing test**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::gap_stats::{GapStat, UnknownReason};
    use proptest::prelude::*;
    use rust_decimal::Decimal;

    fn d(s: &str) -> Decimal { Decimal::from_str_exact(s).unwrap() }
    fn soxl() -> GapStat { GapStat::Known { p1_pct: d("-14.44"), sample_count: 500 } }

    #[test]
    fn the_live_soxl_position_is_within_budget() {
        // 10 shares at $106, p1 -14.44%, equity $32,214, kill 5%.
        // worst_case = 10 * 106 * 0.1444 = 153.064 ; budget = 1610.70
        let v = evaluate(d("10"), d("106"), &soxl(), d("32214"), d("5"));
        match v {
            GapVerdict::WithinBudget(b) => {
                assert_eq!(b.worst_case, d("153.064"));
                assert_eq!(b.budget, d("1610.70"));
            }
            other => panic!("expected WithinBudget, got {other:?}"),
        }
    }

    #[test]
    fn a_large_position_breaches() {
        let v = evaluate(d("120"), d("106"), &soxl(), d("32214"), d("5"));
        assert!(matches!(v, GapVerdict::Breach(_)));
    }

    #[test]
    fn a_short_is_judged_on_absolute_size() {
        let long = evaluate(d("120"), d("106"), &soxl(), d("32214"), d("5"));
        let short = evaluate(d("-120"), d("106"), &soxl(), d("32214"), d("5"));
        assert_eq!(long, short, "gap risk does not care about direction");
    }

    #[test]
    fn a_flat_result_never_breaches() {
        assert!(matches!(
            evaluate(Decimal::ZERO, d("106"), &soxl(), d("32214"), d("5")),
            GapVerdict::WithinBudget(_)
        ));
    }

    #[test]
    fn unknown_propagates_and_is_not_within_budget() {
        let v = evaluate(
            d("100000"), d("106"),
            &GapStat::Unknown(UnknownReason::NoRow),
            d("32214"), d("5"),
        );
        assert_eq!(v, GapVerdict::Unknown(UnknownReason::NoRow));
        assert!(!matches!(v, GapVerdict::WithinBudget(_)),
            "an unmeasured instrument must never report as within budget");
    }

    #[test]
    fn crypto_is_not_applicable() {
        let v = evaluate(d("100000"), d("106"), &GapStat::NotApplicable, d("32214"), d("5"));
        assert_eq!(v, GapVerdict::NotApplicable);
    }

    proptest! {
        /// Growing the position can never turn a breach back into a pass.
        #[test]
        fn worst_case_is_monotonic_in_quantity(a in 1i64..10_000, b in 1i64..10_000) {
            let (small, large) = if a <= b { (a, b) } else { (b, a) };
            let vs = evaluate(Decimal::from(small), d("106"), &soxl(), d("32214"), d("5"));
            let vl = evaluate(Decimal::from(large), d("106"), &soxl(), d("32214"), d("5"));
            if matches!(vs, GapVerdict::Breach(_)) {
                prop_assert!(matches!(vl, GapVerdict::Breach(_)));
            }
        }

        /// A zero gap can never breach, whatever the size.
        #[test]
        fn a_zero_gap_never_breaches(qty in 1i64..1_000_000) {
            let flat = GapStat::Known { p1_pct: Decimal::ZERO, sample_count: 500 };
            let v = evaluate(Decimal::from(qty), d("106"), &flat, d("32214"), d("5"));
            prop_assert!(matches!(v, GapVerdict::WithinBudget(_)));
        }
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p core-api overnight_gap::`
Expected: FAIL to compile — `evaluate`, `GapVerdict`, `GapBudget` do not exist.

- [ ] **Step 3: Write the implementation**

```rust
//! The overnight gap budget check: does this order's RESULTING position risk
//! more in a p1 overnight gap than the spec's daily-loss kill allows?
//!
//! Pure arithmetic. No clock, no I/O, no principal — the caller decides what a
//! breach means (`submit::http` refuses a bot and warns the operator).

use rust_decimal::Decimal;

use crate::risk::gap_stats::{GapStat, UnknownReason};

/// The two figures a caller shows the operator. Both are money.
#[derive(Debug, Clone, PartialEq)]
pub struct GapBudget {
    pub worst_case: Decimal,
    pub budget: Decimal,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GapVerdict {
    WithinBudget(GapBudget),
    Breach(GapBudget),
    NotApplicable,
    Unknown(UnknownReason),
}

/// Evaluate the RESULTING net position, not the order in isolation: an order
/// that reduces exposure can never breach, and the same order can be safe or
/// unsafe depending on what is already held.
///
/// `daily_loss_kill_pct` is a percentage (5 means 5%), from the spec's
/// `Risk.daily_loss_kill_pct`. `p1_pct` is signed and negative for a downward
/// gap, so its magnitude is what matters here.
pub fn evaluate(
    net_qty_after: Decimal,
    price: Decimal,
    stat: &GapStat,
    equity: Decimal,
    daily_loss_kill_pct: Decimal,
) -> GapVerdict {
    let p1_pct = match stat {
        GapStat::NotApplicable => return GapVerdict::NotApplicable,
        GapStat::Unknown(reason) => return GapVerdict::Unknown(*reason),
        GapStat::Known { p1_pct, .. } => *p1_pct,
    };
    let hundred = Decimal::from(100);
    // Absolute quantity: a short gaps against its holder just as a long does,
    // and the risk engine's only net rule is about crossing zero, not direction.
    let worst_case = net_qty_after.abs() * price * (p1_pct.abs() / hundred);
    let budget = equity * (daily_loss_kill_pct / hundred);
    let figures = GapBudget { worst_case, budget };
    if worst_case > budget {
        GapVerdict::Breach(figures)
    } else {
        GapVerdict::WithinBudget(figures)
    }
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p core-api overnight_gap::`
Expected: PASS (6 unit + 2 property tests)

- [ ] **Step 5: Mutation-check the tests**

A green suite is not evidence. Temporarily change `if worst_case > budget` to `if false`, re-run, and confirm `a_large_position_breaches` and `worst_case_is_monotonic_in_quantity` FAIL. Then change `GapStat::Unknown(reason) => return GapVerdict::Unknown(*reason)` to return `WithinBudget` with zeroes and confirm `unknown_propagates_and_is_not_within_budget` FAILS. Revert both. If either mutation passes, the test is decorative — fix it before continuing.

- [ ] **Step 6: Commit**

```bash
git add services/core-api/src/risk/overnight_gap.rs services/core-api/src/risk/mod.rs services/core-api/Cargo.toml
git commit -m "feat(core-api): overnight gap budget check with property tests"
```

---

### Task 6: Enforcement on the principal

**Files:**
- Modify: `services/core-api/src/submit/http.rs` — the `place` handler, beside the `extended_hours` check at ~line 373
- Test: `services/core-api/tests/overnight_gap_http_it.rs`

**Interfaces:**
- Consumes: Task 4's `GapStatsCache`, Task 5's `evaluate` / `GapVerdict`.
- Produces: HTTP behaviour only. No new public Rust surface.

- [ ] **Step 1: Write the failing test**

```rust
//! The split that matters: a bot is refused, the operator is not.
//!
//! This mirrors the `extended_hours` precedent — the check reads the
//! AUTHENTICATED PRINCIPAL, not `strategy_id`, because strategy_id is
//! wire-settable metadata a bot could simply omit.

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn a_bot_order_breaching_the_gap_budget_is_refused() {
    let app = spawn_app_with_gap_stats("SOXL.US", "-14.44", 500).await;
    let resp = app
        .post_order_as_bot(json!({
            "instrument_id": "SOXL.US", "side": "buy", "qty": "120",
            "order_type": "market", "time_in_force": "day"
        }))
        .await;
    assert_eq!(resp.status(), 422);
    let body = resp.text().await.unwrap();
    assert!(body.contains("overnight_gap_exceeds_daily_kill"), "got: {body}");
    // Both figures must be named; "too big" is not actionable.
    assert!(body.contains("gap risk"), "the response must quote the numbers");
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn the_same_order_from_the_operator_is_accepted() {
    let app = spawn_app_with_gap_stats("SOXL.US", "-14.44", 500).await;
    let resp = app
        .post_order_as_operator(json!({
            "instrument_id": "SOXL.US", "side": "buy", "qty": "120",
            "order_type": "market", "time_in_force": "day"
        }))
        .await;
    assert_ne!(resp.status(), 422, "the operator is warned, never blocked");
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn an_unmeasured_instrument_does_not_block_a_bot() {
    // Unknown must not fail closed: that would block every new instrument and
    // all crypto. It is allowed, and surfaced elsewhere.
    let app = spawn_app_without_gap_stats().await;
    let resp = app
        .post_order_as_bot(json!({
            "instrument_id": "SOXL.US", "side": "buy", "qty": "120",
            "order_type": "market", "time_in_force": "day"
        }))
        .await;
    assert_ne!(resp.status(), 422);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading cargo test -p core-api --test overnight_gap_http_it -- --ignored`
Expected: FAIL — the bot order returns 202, not 422.

- [ ] **Step 3: Write the implementation**

Insert immediately after the `extended_hours` principal check in `place`, before `submit_order`:

```rust
    // Overnight gap budget (F-11). On the PRINCIPAL, beside the extended_hours
    // check and for the same reason: the risk engine judges the order, not the
    // caller, and `strategy_id` is wire-settable metadata a bot could omit.
    //
    // A bot is refused; the operator is warned and allowed through. Unknown is
    // NOT a refusal — failing closed would block every unmeasured instrument
    // and all crypto — but it is never silent either.
    let gap = gap_verdict_for(&st, &req).await;
    if let crate::risk::overnight_gap::GapVerdict::Breach(ref b) = gap {
        if is_service_principal(user.as_ref()) {
            return err(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "overnight_gap_exceeds_daily_kill: {} {} would carry gap risk \
                     of {} against a daily kill budget of {}",
                    req.qty, req.instrument_id, b.worst_case, b.budget
                ),
            );
        }
        tracing::warn!(
            instrument_id = %req.instrument_id,
            worst_case = %b.worst_case,
            budget = %b.budget,
            "operator order exceeds the overnight gap budget; allowed"
        );
    }
    if let crate::risk::overnight_gap::GapVerdict::Unknown(reason) = gap {
        // Counted, not swallowed: if the stats job stops, every instrument
        // decays to Unknown and the cap silently stops applying. This metric is
        // how that becomes visible.
        metrics::counter!("overnight_gap_unknown", "reason" => format!("{reason:?}")).increment(1);
    }
```

Implement `gap_verdict_for` in the same module: read the resulting net position via `db::net_position`, the price from the quote cache, equity from `st.client.get_account()`, and `daily_loss_kill_pct` from the spec — falling back to `GapVerdict::Unknown(UnknownReason::NoRow)` if any input is unavailable, never to a zero.

- [ ] **Step 4: Run tests to verify they pass**

Run: `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading cargo test -p core-api --test overnight_gap_http_it -- --ignored`
Expected: PASS (3 tests)

- [ ] **Step 5: Run the full gate**

```bash
cargo fmt --all --check ; echo "FMT=$?"
cargo clippy --workspace --all-targets -- -D warnings ; echo "CLIPPY=$?"
cargo test --workspace ; echo "TEST=$?"
```

All three must be 0. Do not pipe `fmt --check` into anything — the pipe's exit status masks the drift.

- [ ] **Step 6: Commit**

```bash
git add services/core-api/src/submit/http.rs services/core-api/tests/overnight_gap_http_it.rs
git commit -m "feat(core-api): refuse bot orders breaching the overnight gap budget"
```

---

### Task 7: Live paper verification

**Files:**
- Create: `docs/verification/2026-09-04-f11-overnight-gap.md`

**Interfaces:**
- Consumes: everything above.
- Produces: the verification record. No code.

This is not optional. CLAUDE.md: any change to the order path is **not done** until it has run against the live Alpaca **paper** account. A green `cargo test`, clean clippy and a green WASM build are explicitly not evidence — all three passed while every authed route crashed on a cold page load for two entire slices.

- [ ] **Step 1: Populate real statistics**

```bash
TIMESCALE_TEST_URL=... cargo run -p gap-stats
psql "$TIMESCALE_TEST_URL" -c "SELECT instrument_id, sample_count, p1_gap_pct FROM instrument_gap_stats ORDER BY p1_gap_pct"
```

Confirm `SOXL.US` p1 is near **-14.44** and `SOXS.US` near **-15.01** — the figures `F-11` measured independently. A large divergence means the session derivation is wrong, not that the market changed.

- [ ] **Step 2: Verify a bot breach is refused, live**

Against the k3d cluster (the armed environment — the devbox is disarmed and cannot exercise this), submit an oversized `SOXL` order with a service token. Expect **422** naming both figures. Record the exact request and response.

- [ ] **Step 3: Verify the operator is warned, not blocked**

Submit the same order as the operator. Expect acceptance, plus the `operator order exceeds the overnight gap budget` warning in core-api's logs. **Cancel the order immediately** and confirm the account is flat.

- [ ] **Step 4: Verify a normal-sized order still passes**

Submit a 1-share `SOXL` order as a bot. Expect **202**. This is the regression that matters: a cap that refuses everything is not a working cap.

- [ ] **Step 5: Write the verification note and close F-11**

Record what was run, the exact figures, and the account state at the end (must be flat — 0 positions, 0 open orders — and say so). Move `F-11` in `docs/BACKLOG.md` from Open to a `FIXED` section with the commit hashes.

- [ ] **Step 6: Commit**

```bash
git add docs/verification/2026-09-04-f11-overnight-gap.md docs/BACKLOG.md
git commit -m "docs: live paper verification for F-11; close the backlog entry"
```
