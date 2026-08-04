# R-BL5 — Registry→Execution Bridge Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make an `approved` registry version actually run — an admin activates
`(id, version)` in the database, `bot-runtime` boots that version's spec from the
registry, exits when the pointer changes, and the P&L handover between versions
is accounted correctly.

**Architecture:** Four slices, one branch each, merged in order. (1) Version the
attribution key end to end — additive column, additive request field, `StrategyKey`
in the FIFO engine. (2) An admin-only active-version pointer in the registry
database, gated on `require_admin` — deliberately a *different* guard from the rest
of the registry, because `agent-runner` holds the service token. (3) `bot-runtime`
boots its spec from the registry at the pointed-to version and exits cleanly when
the pointer moves; k8s restarts it onto the new spec. (4) A handover event modelled
as a synthetic transfer pair at the first bar close the new version sees, so FIFO's
"P&L accrues to whoever opened the lot" rule needs no exception.

**Tech Stack:** Rust (tokio, axum, sqlx, rust_decimal, proptest), Postgres,
Dioxus 0.7 for the one copy fix.

## Global Constraints

Copied verbatim from `CLAUDE.md` and
`docs/superpowers/specs/2026-08-02-versioned-attribution-and-handover-design.md`.
Every task's requirements implicitly include this section.

- **Money is never a float.** Prices and sizes are decimal strings on the wire,
  `rust_decimal::Decimal` in code. The mark is a decimal string on the wire.
- **LLMs propose, deterministic systems execute.** No LLM output ever sits in a
  live order path.
- **One order path.** Every order flows gateway → OMS → risk engine → Alpaca.
- **Activation must be gated on `require_admin` — a human admin, never the service
  token.** `strategy_registry::guard::may_write` admits `ROLE_SERVICE`, and
  `agent-runner` holds that token. If activation sat behind `may_write`, the LLM
  pipeline could author → promote → activate into live execution with no human in
  the loop. There must be a test asserting the service token is refused.
- **Refuse to activate a version that is not `approved`**, or activation becomes a
  way around the promotion gauntlet R-BL4 exists to enforce.
- **Additive only.** Nullable columns, optional request fields, new tables. No proto
  change, no `oms_orders` change, **no golden fixture touched**, no mutation of a
  published schema or topic payload.
- **Determinism.** Same fills + same handovers → same P&L, always.
- **Restart ≠ handover.** A pod eviction, crash, or ordinary deploy all restart the
  process. The handover fires only when the active version actually differs from the
  one the previous process booted with — which requires *persisting* the booted
  version, not inferring it.
- **Errors:** `thiserror` in library crates, `anyhow` only at binary edges.
- **Config via env + overlay values.** No config constants in code, no secrets in
  code or manifests.
- **Lints:** `cargo clippy --workspace --all-targets -- -D warnings` must pass, and
  `cargo fmt --all --check` must be clean. Check `fmt --check` bare or with
  `; echo $?` — piping it into `tail` masks its exit code.
- **Conventional commits**, one small PR per slice.
- **Live paper verification is mandatory** for slices 3 and 4 (both touch the order
  path). Leave the Alpaca paper account flat (0 positions, 0 open orders) and say so.

## Operator decisions already made (do not re-derive)

- **Deactivate = the bot exits and leaves the position open**, still protected by its
  broker-held bracket/OCO. Deactivate means "stop deciding", not "stop holding".
  Nothing is flattened, and core-api does not refuse a deactivate on a non-flat
  strategy.
- **bot-runtime fetches the spec body from the registry**, not from a file. A file
  plus a version number would let the file drift from the version it claims to be.
  `STRATEGY_SPEC_PATH` stays working as an explicit local/dev override.
- All four slices land; one branch per slice, merged in order.

## File Structure

**Slice 1 — versioned attribution**
- Create `services/core-api/migrations/0007_strategy_version_attribution.sql` — one
  nullable column.
- Modify `services/core-api/src/risk/request.rs` — `OrderRequest.strategy_version`.
- Modify `services/core-api/src/submit/db.rs` — `write_ahead` persists it.
- Modify `services/core-api/src/submit/http.rs` — boundary validation.
- Modify `services/core-api/src/leaderboard/fifo.rs` — `StrategyKey`, `FillSource`,
  `realized_pnl_by_strategy`, `realized_pnl_by_id`.
- Modify `services/core-api/src/leaderboard.rs` — select the version, sum by id.

**Slice 2 — the active-version pointer**
- Create `services/core-api/migrations/0008_strategy_active_version.sql` — pointer
  table + append-only activation audit log.
- Modify `services/core-api/src/strategy_registry/db.rs` — `activate`, `deactivate`,
  `get_active`.
- Modify `services/core-api/src/strategy_registry/http.rs` — three routes, one of
  them behind a *different* guard.
- Modify `services/core-api/tests/strategy_registry_http_it.rs` — the guard-seam
  assertions.

**Slice 3 — bot-runtime reads the registry**
- Create `services/bot-runtime/src/registry_client.rs` — the registry read surface.
- Create `services/bot-runtime/src/active_watch.rs` — the poll-and-exit decision,
  pure and separately tested.
- Modify `services/bot-runtime/src/config.rs` — `SpecSource`, poll interval.
- Modify `services/bot-runtime/src/main.rs` — registry boot + watcher wiring.
- Modify `services/bot-runtime/src/sink.rs` — tag `strategy_version`.
- Modify `deploy/k8s/overlays/{local,devbox}/` — set `STRATEGY_ID`.
- Modify `services/web-ui/src/screens/strategy_detail.rs` — R-BL2's copy is now false.

**Slice 4 — handover accounting**
- Create `services/core-api/migrations/0009_strategy_handovers.sql` — handovers +
  running-version tables.
- Create `services/core-api/src/strategy_registry/handover.rs` — the
  restart-≠-handover decision, in one transaction.
- Modify `services/core-api/src/strategy_registry/http.rs` — the report endpoint.
- Modify `services/core-api/src/leaderboard.rs` — merge handovers into the fill stream.
- Modify `services/bot-runtime/src/driver.rs` — report the first bar's close.

---

## Slice 1 — version the attribution key

No behaviour change. Every existing row and every existing caller keeps working;
this only makes the finer key expressible so slice 4 can use it.

### Task 1: The nullable column and the request field

**Files:**
- Create: `services/core-api/migrations/0007_strategy_version_attribution.sql`
- Modify: `services/core-api/src/risk/request.rs:52` (after `strategy_id`)
- Test: `services/core-api/src/risk/request.rs` (its existing `mod tests`)

**Interfaces:**
- Consumes: nothing.
- Produces: `OrderRequest.strategy_version: Option<i32>`.

- [ ] **Step 1: Write the failing test**

In `services/core-api/src/risk/request.rs`'s `mod tests`:

```rust
/// `strategy_version` is caller-set metadata like `strategy_id`: absent on
/// manual orders, present on bot orders once R-BL5's pointer supplies it.
/// Nullable on purpose — every row that predates this stays readable, and
/// `(strategy_id, NULL)` is a legitimate bucket meaning "attributed to a
/// strategy, version unrecorded", never silently folded into version 1.
#[test]
fn strategy_version_defaults_to_none_and_is_wire_settable() {
    let manual: OrderRequest = serde_json::from_str(
        r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market"}"#,
    )
    .unwrap();
    assert_eq!(manual.strategy_version, None);

    let bot: OrderRequest = serde_json::from_str(
        r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market","strategy_id":"btc-reversion-v1","strategy_version":3}"#,
    )
    .unwrap();
    assert_eq!(bot.strategy_version, Some(3));
}
```

- [ ] **Step 2: Run it and confirm it fails**

Run: `cargo test -p core-api strategy_version_defaults_to_none_and_is_wire_settable`
Expected: FAIL — `no field 'strategy_version' on type 'OrderRequest'`.

- [ ] **Step 3: Add the field**

In `services/core-api/src/risk/request.rs`, directly after the `strategy_id` field:

```rust
    /// The registry version of `strategy_id` that produced this order (R-BL5's
    /// active pointer supplies it). Nullable: rows predating this, and file-mode
    /// bot boots, record `None`. Wire-settable metadata — like `strategy_id` it
    /// MUST NOT influence risk evaluation, sizing, or the order sent to the
    /// broker. A `strategy_version` with no `strategy_id` is a caller bug and is
    /// rejected at the boundary rather than stored as an orphan.
    #[serde(default)]
    pub strategy_version: Option<i32>,
```

- [ ] **Step 4: Write the migration**

Create `services/core-api/migrations/0007_strategy_version_attribution.sql`:

```sql
-- Versioned attribution (R-BL5). `order_submissions.strategy_id` alone cannot
-- express the split a strategy-version handover exists to make: two versions of
-- one strategy are one bucket. Nullable on purpose -- every existing row
-- predates this and must stay readable, and (strategy_id, NULL) is a distinct,
-- legitimate bucket meaning "attributed to a strategy, version unrecorded".
-- It is never silently folded into version 1.
--
-- No index: the leaderboard joins on client_order_id and reads this as a payload
-- column, never filters on it.
ALTER TABLE order_submissions ADD COLUMN IF NOT EXISTS strategy_version INTEGER;
```

- [ ] **Step 5: Run the test and confirm it passes**

Run: `cargo test -p core-api strategy_version_defaults_to_none_and_is_wire_settable`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add services/core-api/migrations/0007_strategy_version_attribution.sql services/core-api/src/risk/request.rs
git commit -m "feat(core-api): add nullable strategy_version to order attribution"
```

### Task 2: Persist it, and reject an orphan version at the boundary

**Files:**
- Modify: `services/core-api/src/submit/db.rs:32-51` (`write_ahead`)
- Modify: `services/core-api/src/submit/http.rs:361-368` (`submit_order`)
- Test: `services/core-api/src/submit/http.rs` (add a `mod tests` case), plus the
  existing DB integration test file for `order_submissions`.

**Interfaces:**
- Consumes: `OrderRequest.strategy_version` from Task 1.
- Produces: `db::write_ahead(pool, client_order_id, req, strategy_id, strategy_version)`
  — note the new fifth parameter, `Option<i32>`.

- [ ] **Step 1: Write the failing test for the boundary rejection**

In `services/core-api/src/submit/http.rs`, add or extend `mod tests`:

```rust
/// A `strategy_version` with no `strategy_id` is a caller bug: it would store
/// an orphan that no attribution key can ever name. Reject at the boundary,
/// the same posture `client_id::validate_optional` takes -- never normalize.
#[test]
fn orphan_strategy_version_is_rejected() {
    let orphan = OrderRequest {
        instrument_id: "AAPL.US".into(),
        side: "buy".into(),
        order_type: "market".into(),
        strategy_version: Some(3),
        ..Default::default()
    };
    assert!(orphan_strategy_version(&orphan));

    let paired = OrderRequest {
        strategy_id: Some("btc-reversion-v1".into()),
        strategy_version: Some(3),
        ..orphan.clone()
    };
    assert!(!orphan_strategy_version(&paired));

    let neither = OrderRequest {
        strategy_id: None,
        strategy_version: None,
        ..orphan.clone()
    };
    assert!(!orphan_strategy_version(&neither));

    // A strategy_id with no version is the normal pre-R-BL5 shape and must
    // stay legal -- file-mode bot boots send exactly this.
    let id_only = OrderRequest {
        strategy_id: Some("btc-reversion-v1".into()),
        strategy_version: None,
        ..orphan
    };
    assert!(!orphan_strategy_version(&id_only));
}
```

- [ ] **Step 2: Run it and confirm it fails**

Run: `cargo test -p core-api orphan_strategy_version_is_rejected`
Expected: FAIL — `cannot find function 'orphan_strategy_version'`.

- [ ] **Step 3: Implement the predicate and wire it into the shared submit path**

In `services/core-api/src/submit/http.rs`, above `submit_order`:

```rust
/// A `strategy_version` with no `strategy_id` names nothing: the attribution key
/// is `(id, version)`, so a version alone is unaddressable. Pure and separately
/// tested so the rule is pinned independently of the handler plumbing.
fn orphan_strategy_version(req: &OrderRequest) -> bool {
    req.strategy_version.is_some() && req.strategy_id.is_none()
}
```

Then, as the first statement in `submit_order` (before `client_order_id` is
minted, so a rejected request never reserves a key):

```rust
    if orphan_strategy_version(&req) {
        return err(
            StatusCode::BAD_REQUEST,
            "strategy_version requires strategy_id".into(),
        );
    }
```

- [ ] **Step 4: Persist the column**

In `services/core-api/src/submit/db.rs`, change `write_ahead`'s signature and INSERT:

```rust
pub async fn write_ahead(
    pool: &PgPool,
    client_order_id: &str,
    req: &OrderRequest,
    strategy_id: Option<&str>,
    strategy_version: Option<i32>,
) -> Result<WriteAhead, sqlx::Error> {
```

and in the INSERT, add the column and bind:

```rust
    let inserted = sqlx::query(
        "INSERT INTO order_submissions
           (client_order_id, instrument_id, side, request, status, ts_submitted, strategy_id, strategy_version)
         VALUES ($1,$2,$3,$4,'pending', extract(epoch from now())::bigint * 1000000000, $5, $6)
         ON CONFLICT (client_order_id) DO NOTHING",
    )
    .bind(client_order_id)
    .bind(&req.instrument_id)
    .bind(side_code(&req.side))
    .bind(&request)
    .bind(strategy_id)
    .bind(strategy_version)
    .execute(pool)
    .await?;
```

At the call site in `submit/http.rs` (currently line 368):

```rust
    match db::write_ahead(
        &st.pool,
        &client_order_id,
        &req,
        req.strategy_id.as_deref(),
        req.strategy_version,
    )
    .await
```

- [ ] **Step 5: Run the tests and confirm they pass**

Run: `cargo test -p core-api orphan_strategy_version_is_rejected && cargo test -p core-api`
Expected: PASS, and no other core-api test breaks. If a DB integration test
constructs `write_ahead` directly, add `None` as its fifth argument.

- [ ] **Step 6: Commit**

```bash
git add services/core-api/src/submit/db.rs services/core-api/src/submit/http.rs
git commit -m "feat(core-api): persist strategy_version; reject an orphan version at the boundary"
```

### Task 3: `StrategyKey` in the FIFO engine

This is the money math. The compatibility property in Step 5 is the one that
matters: versioning the key must never move a per-id total.

**Files:**
- Modify: `services/core-api/src/leaderboard/fifo.rs` (whole file)
- Test: same file's `mod tests`

**Interfaces:**
- Consumes: nothing from earlier tasks.
- Produces:
  - `pub struct StrategyKey { pub id: String, pub version: Option<i32> }`
    (derives `Debug, Clone, PartialEq, Eq, PartialOrd, Ord`)
  - `pub enum FillSource { Order(String), Handover(i64) }` with
    `pub fn sort_key(&self) -> String`
  - `pub struct Fill { ts_ns, source: FillSource, instrument_id, side, qty, price,
    strategy: Option<StrategyKey> }` — note `strategy_id: Option<String>` and
    `order_id: String` are both **gone**
  - `pub fn realized_pnl_by_strategy(&[Fill]) -> BTreeMap<StrategyKey, Decimal>`
  - `pub fn realized_pnl_by_id(&[Fill]) -> BTreeMap<String, Decimal>`

- [ ] **Step 1: Write the failing tests**

In `services/core-api/src/leaderboard/fifo.rs`'s `mod tests`, add:

```rust
/// Two versions of ONE strategy on one instrument are two buckets, and their
/// sum is the single-bucket total. This is the split a handover exists to make.
#[test]
fn two_versions_of_one_strategy_are_distinct_buckets_that_sum_to_the_whole() {
    let v2 = StrategyKey { id: "r".into(), version: Some(2) };
    let v3 = StrategyKey { id: "r".into(), version: Some(3) };
    let fills = vec![
        keyed_fill(1, "o1", "X", Side::Buy, "1", "100", Some(v2.clone())),
        keyed_fill(2, "o2", "X", Side::Buy, "1", "200", Some(v3.clone())),
        keyed_fill(3, "o3", "X", Side::Sell, "2", "250", None),
    ];
    let pnl = realized_pnl_by_strategy(&fills);
    assert_eq!(pnl.get(&v2), Some(&dec("150")));
    assert_eq!(pnl.get(&v3), Some(&dec("50")));
    assert_eq!(realized_pnl_by_id(&fills).get("r"), Some(&dec("200")));
}

/// `(id, NULL)` is its own bucket, NEVER folded into version 1.
#[test]
fn an_unversioned_key_is_not_version_one() {
    let unversioned = StrategyKey { id: "r".into(), version: None };
    let v1 = StrategyKey { id: "r".into(), version: Some(1) };
    let fills = vec![
        keyed_fill(1, "o1", "X", Side::Buy, "1", "100", Some(unversioned.clone())),
        keyed_fill(2, "o2", "X", Side::Sell, "1", "110", None),
    ];
    let pnl = realized_pnl_by_strategy(&fills);
    assert_eq!(pnl.get(&unversioned), Some(&dec("10")));
    assert_eq!(pnl.get(&v1), None);
}
```

And the compatibility property, alongside the existing proptests:

```rust
proptest! {
    // THE compatibility property. The leaderboard lists strategies, not
    // versions, so it sums across versions for its row -- and that sum must
    // not move for any data. Versions label buckets; they never affect lot
    // matching, so erasing every version must leave the per-id totals
    // byte-identical.
    #[test]
    fn per_id_totals_are_invariant_under_erasing_versions(fills in arbitrary_fills()) {
        let with_versions = realized_pnl_by_id(&fills);
        let erased: Vec<Fill> = fills
            .iter()
            .cloned()
            .map(|mut f| {
                f.strategy = f.strategy.map(|k| StrategyKey { id: k.id, version: None });
                f
            })
            .collect();
        prop_assert_eq!(with_versions, realized_pnl_by_id(&erased));
    }
}
```

- [ ] **Step 2: Run them and confirm they fail**

Run: `cargo test -p core-api --lib fifo`
Expected: FAIL — `cannot find type 'StrategyKey'`.

- [ ] **Step 3: Implement the key, the source, and both aggregations**

Replace `Fill` and `Lot` in `services/core-api/src/leaderboard/fifo.rs`:

```rust
/// The attribution key. `version: None` means "attributed to a strategy,
/// version unrecorded" -- a legitimate, distinct bucket for every row that
/// predates R-BL5, never folded into version 1. `Ord` is derived so the
/// output map is deterministic (`None` sorts before every `Some`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct StrategyKey {
    pub id: String,
    pub version: Option<i32>,
}

/// Where a fill came from. A `Handover` fill is SYNTHETIC: it moved no money
/// and touched no broker, so it must never be counted anywhere that counts
/// trades. Modelled as a sum type rather than a bool + order_id so a synthetic
/// fill cannot carry a real order id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FillSource {
    Order(String),
    Handover(i64),
}

impl FillSource {
    /// Deterministic tiebreaker within one `ts_ns`. The `handover:` prefix
    /// keeps synthetic fills in a stable, self-consistent order against real
    /// order ids at the same nanosecond -- determinism is the requirement
    /// here, not a claim that either ordering is economically preferable.
    pub fn sort_key(&self) -> String {
        match self {
            FillSource::Order(id) => id.clone(),
            FillSource::Handover(h) => format!("handover:{h:020}"),
        }
    }

    pub fn is_synthetic(&self) -> bool {
        matches!(self, FillSource::Handover(_))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fill {
    pub ts_ns: i64,
    pub source: FillSource,
    pub instrument_id: String,
    pub side: Side,
    pub qty: Decimal,
    pub price: Decimal,
    pub strategy: Option<StrategyKey>,
}

struct Lot {
    remaining: Decimal,
    price: Decimal,
    is_long: bool, // opening buy => long; opening sell => short
    strategy: Option<StrategyKey>,
}
```

In `realized_pnl_by_strategy`, change the signature, the sort, the map type, and
the three places that touch the strategy field:

```rust
pub fn realized_pnl_by_strategy(fills: &[Fill]) -> BTreeMap<StrategyKey, Decimal> {
    let mut sorted: Vec<&Fill> = fills.iter().collect();
    sorted.sort_by(|a, b| {
        a.ts_ns
            .cmp(&b.ts_ns)
            .then_with(|| a.source.sort_key().cmp(&b.source.sort_key()))
    });

    let mut pnl: BTreeMap<StrategyKey, Decimal> = BTreeMap::new();
```

`if let Some(sid) = &front.strategy_id` becomes `if let Some(key) = &front.strategy`
with `*pnl.entry(key.clone())…`, and both `Lot` constructions use
`strategy: f.strategy.clone()`.

Then add the id-level rollup:

```rust
/// Per-STRATEGY totals, summed across versions. This is what the leaderboard
/// shows: one row per strategy. The finer per-version key exists for R-BL5's
/// handover and for a future per-version view; nothing exposes it today.
pub fn realized_pnl_by_id(fills: &[Fill]) -> BTreeMap<String, Decimal> {
    let mut out: BTreeMap<String, Decimal> = BTreeMap::new();
    for (key, pnl) in realized_pnl_by_strategy(fills) {
        *out.entry(key.id).or_insert(Decimal::ZERO) += pnl;
    }
    out
}
```

- [ ] **Step 4: Update the existing test helpers**

The existing `fill(...)` helper takes `strat: Option<&str>`. Keep it building an
unversioned key so every existing test reads unchanged, and add a keyed variant:

```rust
fn fill(ts: i64, id: &str, inst: &str, side: Side, qty: &str, px: &str, strat: Option<&str>) -> Fill {
    keyed_fill(
        ts, id, inst, side, qty, px,
        strat.map(|s| StrategyKey { id: s.into(), version: None }),
    )
}

fn keyed_fill(
    ts: i64, id: &str, inst: &str, side: Side, qty: &str, px: &str,
    strategy: Option<StrategyKey>,
) -> Fill {
    Fill {
        ts_ns: ts,
        source: FillSource::Order(id.into()),
        instrument_id: inst.into(),
        side,
        qty: dec(qty),
        price: dec(px),
        strategy,
    }
}
```

Existing assertions like `pnl.get("a")` become `realized_pnl_by_id(&fills).get("a")`
where the test is about an id total, or `pnl.get(&StrategyKey { id: "a".into(),
version: None })` where it is about the bucket. The multi-strategy naive-reference
proptest and `arbitrary_fills` build `Fill`s by hand — update those struct literals
to the new field names.

- [ ] **Step 5: Run the whole fifo suite and confirm it passes**

Run: `cargo test -p core-api --lib fifo`
Expected: PASS, including `per_id_totals_are_invariant_under_erasing_versions` and
every pre-existing proptest (conservation, sign long/short, determinism,
multi-strategy drain, flip-through-zero).

- [ ] **Step 6: Commit**

```bash
git add services/core-api/src/leaderboard/fifo.rs
git commit -m "feat(core-api): key FIFO attribution on (strategy_id, version)"
```

### Task 4: Read the version in the leaderboard, with the row total unchanged

**Files:**
- Modify: `services/core-api/src/leaderboard.rs:172-215`
- Test: the existing leaderboard DB integration test

**Interfaces:**
- Consumes: `fifo::{StrategyKey, FillSource, Fill, realized_pnl_by_id}` from Task 3;
  `order_submissions.strategy_version` from Task 1.
- Produces: no signature change. `StrategyMetrics` is untouched.

- [ ] **Step 1: Select the column and build the key**

In `fetch_metrics`, add to the fill query's SELECT list, after `sub.strategy_id`:

```sql
                sub.strategy_version AS strategy_version \
```

and in the `filter_map` that builds fills, replace the `strategy_id` line:

```rust
                strategy: r
                    .get::<Option<String>, _>("strategy_id")
                    .map(|id| fifo::StrategyKey {
                        id,
                        version: r.get::<Option<i32>, _>("strategy_version"),
                    }),
```

along with `source: fifo::FillSource::Order(r.get("order_id")),`.

- [ ] **Step 2: Sum across versions for the row**

Replace `let realized = fifo::realized_pnl_by_strategy(&fills);` with:

```rust
    // One row per STRATEGY, summed across versions -- the leaderboard lists
    // strategies, not versions. `fifo`'s per-version key exists for R-BL5's
    // handover; exposing it is deliberately not in this slice, and
    // `per_id_totals_are_invariant_under_erasing_versions` pins that this sum
    // does not move for existing data.
    let realized = fifo::realized_pnl_by_id(&fills);
```

- [ ] **Step 3: Run the suite**

Run: `cargo test -p core-api` then `just lint`
Expected: PASS and clean. Run `cargo fmt --all --check` bare — do not pipe it.

- [ ] **Step 4: Commit and open the slice-1 PR**

```bash
git add services/core-api/src/leaderboard.rs
git commit -m "feat(core-api): read strategy_version into the leaderboard's fill stream"
```

Then open the PR for slice 1. Body must state: no behaviour change, one nullable
column, one optional request field, per-id totals property-tested invariant.

---

## Slice 2 — the admin-only active-version pointer

### Task 5: The pointer table and its audit log

**Files:**
- Create: `services/core-api/migrations/0008_strategy_active_version.sql`

**Interfaces:**
- Consumes: `strategies (id, version)` from `0005_strategy_registry.sql`.
- Produces: tables `strategy_active_versions`, `strategy_activation_events`.

- [ ] **Step 1: Write the migration**

```sql
-- R-BL5: which version of a strategy is live. Selection lives in the DATABASE,
-- set administratively -- not in a values file. CLAUDE.md #7 ("live is a
-- values-file promotion, never a code branch") governs paper->live ENVIRONMENT
-- promotion and does not reach strategy selection. The registry is already
-- keyed (id, version), so the active pointer belongs beside what it points at,
-- and it buys a real deactivate, which does not otherwise exist for bots at all.
--
-- One row per strategy at most: a strategy is running one version or none.
-- Deactivate DELETEs the row. The FK guarantees the pointer can only name a
-- version that exists; core-api additionally refuses to activate a version that
-- is not `approved` (status = 1), or activation becomes a way around the
-- promotion gauntlet R-BL4 exists to enforce.
CREATE TABLE IF NOT EXISTS strategy_active_versions (
    id           TEXT        PRIMARY KEY,
    version      INT         NOT NULL,
    activated_by TEXT        NOT NULL,
    activated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    FOREIGN KEY (id, version) REFERENCES strategies (id, version)
);

-- Append-only audit of every activation and deactivation, mirroring
-- `strategy_promotions`/`oms_order_events`. The pointer table above holds only
-- the current state and loses its history on the next flip; "who turned this on,
-- and when" is a question an operator will ask about a bot that traded.
-- `version` NULL means deactivated.
CREATE TABLE IF NOT EXISTS strategy_activation_events (
    event_id   BIGSERIAL   PRIMARY KEY,
    id         TEXT        NOT NULL,
    version    INT,
    actor      TEXT        NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS strategy_activation_events_id_idx
    ON strategy_activation_events (id, event_id DESC);
```

- [ ] **Step 2: Verify it applies**

Run the local Postgres container from `docs/runbooks` / the memory recipe, then
`cargo run -p core-api` and confirm the migration applies cleanly with no error in
the log. Expected: startup completes, `\d strategy_active_versions` shows the table.

- [ ] **Step 3: Commit**

```bash
git add services/core-api/migrations/0008_strategy_active_version.sql
git commit -m "feat(core-api): add the strategy active-version pointer and its audit log"
```

### Task 6: `activate` / `deactivate` / `get_active`

**Files:**
- Modify: `services/core-api/src/strategy_registry/db.rs` (append)
- Test: same file's `mod tests` for the pure parts; DB behaviour is covered by the
  integration test in Task 8.

**Interfaces:**
- Consumes: `StrategyStatus` (existing, in this file).
- Produces:
  - `pub enum ActivationOutcome { Activated, UnknownVersion, NotApproved(StrategyStatus) }`
  - `pub async fn activate(pool, id: &str, version: i32, actor: &str) -> Result<ActivationOutcome, sqlx::Error>`
  - `pub async fn deactivate(pool, id: &str, actor: &str) -> Result<bool, sqlx::Error>` (true = a pointer was removed)
  - `pub async fn get_active(pool, id: &str) -> Result<Option<i32>, sqlx::Error>`

- [ ] **Step 1: Write the failing test for the approval rule**

In `services/core-api/src/strategy_registry/db.rs`'s `mod tests`:

```rust
/// The one rule activation adds beyond the FK: only an APPROVED version may be
/// activated. Without it, activation is a way around the promotion gauntlet
/// R-BL4 exists to enforce -- a candidate could be pointed at and traded.
#[test]
fn only_approved_status_is_activatable() {
    assert!(is_activatable(StrategyStatus::Approved));
    assert!(!is_activatable(StrategyStatus::Candidate));
    assert!(!is_activatable(StrategyStatus::Rejected));
    assert!(!is_activatable(StrategyStatus::Retired));
}
```

- [ ] **Step 2: Run it and confirm it fails**

Run: `cargo test -p core-api only_approved_status_is_activatable`
Expected: FAIL — `cannot find function 'is_activatable'`.

- [ ] **Step 3: Implement**

Append to `services/core-api/src/strategy_registry/db.rs`:

```rust
/// Whether a version at this status may be pointed at. Pure and separately
/// tested: this predicate is the whole "activation is not a promotion bypass"
/// decision, and a change to it should have to break a test that says so.
pub fn is_activatable(status: StrategyStatus) -> bool {
    matches!(status, StrategyStatus::Approved)
}

/// Why an activation did or did not take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivationOutcome {
    Activated,
    /// No such `(id, version)` in `strategies`.
    UnknownVersion,
    /// The version exists but is not `approved`; carries what it actually is so
    /// the caller can say which, rather than a bare refusal.
    NotApproved(StrategyStatus),
}

/// Point `id` at `version`. Serialized per-id via the same advisory-xact-lock
/// pattern `insert_candidate` uses, so a concurrent activate/deactivate cannot
/// interleave between the status read and the pointer write. Records an audit
/// event in the same transaction -- a pointer that moved with no event, or an
/// event with no move, would both be lies.
pub async fn activate(
    pool: &PgPool,
    id: &str,
    version: i32,
    actor: &str,
) -> Result<ActivationOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    let existing: Option<i16> =
        sqlx::query_scalar("SELECT status FROM strategies WHERE id = $1 AND version = $2")
            .bind(id)
            .bind(version)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(code) = existing else {
        return Ok(ActivationOutcome::UnknownVersion);
    };
    let status = StrategyStatus::from_code(code).unwrap_or(StrategyStatus::Candidate);
    if !is_activatable(status) {
        return Ok(ActivationOutcome::NotApproved(status));
    }

    sqlx::query(
        "INSERT INTO strategy_active_versions (id, version, activated_by)
         VALUES ($1, $2, $3)
         ON CONFLICT (id) DO UPDATE
           SET version = EXCLUDED.version,
               activated_by = EXCLUDED.activated_by,
               activated_at = now()",
    )
    .bind(id)
    .bind(version)
    .bind(actor)
    .execute(&mut *tx)
    .await?;

    sqlx::query("INSERT INTO strategy_activation_events (id, version, actor) VALUES ($1,$2,$3)")
        .bind(id)
        .bind(version)
        .bind(actor)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(ActivationOutcome::Activated)
}

/// Remove `id`'s pointer. Returns whether one was there. Deliberately does NOT
/// check whether the strategy holds an open position: deactivate means "stop
/// deciding", not "stop holding" (operator decision, 2026-08-04). The position
/// stays open under its broker-held bracket/OCO, which is what protects it --
/// principle #6 is exactly why leaving it is safe.
pub async fn deactivate(pool: &PgPool, id: &str, actor: &str) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    let removed = sqlx::query("DELETE FROM strategy_active_versions WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 1;

    if removed {
        sqlx::query(
            "INSERT INTO strategy_activation_events (id, version, actor) VALUES ($1, NULL, $2)",
        )
        .bind(id)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(removed)
}

/// The active version of `id`, or `None` when nothing is pointed at. This is
/// the value `bot-runtime` polls; it is deliberately a plain `Option<i32>`
/// rather than a 404, so "unknown strategy" and "not active" do not collapse
/// into one status code the poller has to disambiguate.
pub async fn get_active(pool: &PgPool, id: &str) -> Result<Option<i32>, sqlx::Error> {
    sqlx::query_scalar("SELECT version FROM strategy_active_versions WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
}
```

- [ ] **Step 4: Run the test and confirm it passes**

Run: `cargo test -p core-api only_approved_status_is_activatable`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/strategy_registry/db.rs
git commit -m "feat(core-api): activate/deactivate/get_active for the version pointer"
```

### Task 7: The routes, behind `require_admin` — not `may_write`

This is the security core of R-BL5. `may_write` admits `ROLE_SERVICE`, and
`agent-runner` holds that token; activation behind `may_write` would let the LLM
pipeline author → promote → activate with no human in the loop.

**Files:**
- Modify: `services/core-api/src/strategy_registry/http.rs:45-62` (`router`) and
  append three handlers
- Test: same file's `mod tests`

**Interfaces:**
- Consumes: `db::{activate, deactivate, get_active, ActivationOutcome}` from Task 6;
  `crate::admin::guard::require_admin` (existing).
- Produces: routes
  - `POST /strategies/{id}/versions/{version}/activate` — admin only
  - `POST /strategies/{id}/deactivate` — admin only
  - `GET  /strategies/{id}/active` — any authenticated principal

- [ ] **Step 1: Write the failing router test**

In `services/core-api/src/strategy_registry/http.rs`'s `mod tests`:

```rust
/// R-BL5's hard constraint, stated as a test. Activation is gated on
/// `require_admin`, deliberately a DIFFERENT guard from the rest of the
/// registry: `guard::may_write` admits ROLE_SERVICE, and `agent-runner` holds
/// that token. If activation shared that guard, the LLM pipeline could author
/// -> promote -> activate into live execution with no human in the loop, which
/// is principle #1 exactly. A values file could not be written by agent-runner;
/// a registry row can.
#[tokio::test]
async fn the_service_token_may_register_but_may_not_activate() {
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use tower::ServiceExt;

    let activate = HttpRequest::builder()
        .uri("/strategies/x/versions/1/activate")
        .method("POST")
        .body(Body::empty())
        .unwrap();
    let resp = router_for_guard_test()
        .oneshot(with_role(activate, "service"))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "the service token must never reach activation"
    );

    let activate_admin = HttpRequest::builder()
        .uri("/strategies/x/versions/1/activate")
        .method("POST")
        .body(Body::empty())
        .unwrap();
    let resp = router_for_guard_test()
        .oneshot(with_role(activate_admin, "admin"))
        .await
        .unwrap();
    assert_ne!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "an admin must pass the guard (it may still 404 on the unknown id)"
    );
}
```

with these helpers in the same `mod tests`:

```rust
/// The activation guard mounted over a stub handler -- the guard is what is
/// under test, not the DB. Mirrors `guard.rs`'s own test shape.
fn router_for_guard_test() -> Router {
    Router::new()
        .route(
            "/strategies/{id}/versions/{version}/activate",
            post(|| async { StatusCode::OK }),
        )
        .route(
            "/strategies/{id}/deactivate",
            post(|| async { StatusCode::OK }),
        )
        .layer(axum::middleware::from_fn(
            crate::admin::guard::require_admin,
        ))
}

fn with_role(
    mut req: axum::http::Request<axum::body::Body>,
    role: &str,
) -> axum::http::Request<axum::body::Body> {
    req.extensions_mut().insert(crate::auth::session::AuthedUser {
        username: "u".to_string(),
        role: role.to_string(),
        csrf_token: "t".to_string(),
    });
    req
}
```

- [ ] **Step 2: Run it and confirm it fails**

Run: `cargo test -p core-api the_service_token_may_register_but_may_not_activate`
Expected: FAIL — the routes do not exist yet.

- [ ] **Step 3: Add the third sub-router**

Replace `router` in `services/core-api/src/strategy_registry/http.rs`:

```rust
/// The registry surface, split by WHICH guard each route needs -- three
/// sub-routers, not two.
///
/// - `admin_writes`: activation. `require_admin` ONLY. R-BL5's hard constraint:
///   `guard::may_write` admits ROLE_SERVICE and `agent-runner` holds that token,
///   so sharing that guard would let the LLM pipeline author -> promote ->
///   activate with no human in the loop.
/// - `writes`: register + promote. `guard::require_registry_writer` (service or
///   admin) -- `agent-runner` and `tools/promote` are the legitimate callers.
/// - `reads`: everything else, any authenticated session, including
///   `GET /strategies/{id}/active`, which `bot-runtime` polls with its service
///   token. Reading the pointer grants nothing; writing it is the decision.
///
/// They must be built separately and merged, because axum's `.layer()` applies
/// to the routes registered before it -- one Router with one layer would gate
/// all of them alike, which is the whole thing this split exists to prevent.
pub fn router(state: StrategyRegistryState) -> Router {
    let admin_writes = Router::new()
        .route(
            "/strategies/{id}/versions/{version}/activate",
            post(activate),
        )
        .route("/strategies/{id}/deactivate", post(deactivate))
        .layer(axum::middleware::from_fn(
            crate::admin::guard::require_admin,
        ))
        .with_state(state.clone());

    let writes = Router::new()
        .route("/strategies", post(register))
        .route(
            "/strategies/{id}/versions/{version}/promotion",
            post(promote),
        )
        .layer(axum::middleware::from_fn(guard::require_registry_writer))
        .with_state(state.clone());

    let reads = Router::new()
        .route("/strategies", get(list))
        .route("/strategies/{id}", get(get_one))
        .route("/strategies/{id}/promotions", get(list_promotions))
        .route("/strategies/{id}/active", get(get_active))
        .with_state(state);

    admin_writes.merge(writes).merge(reads)
}
```

- [ ] **Step 4: Add the three handlers**

Append to `services/core-api/src/strategy_registry/http.rs`:

```rust
/// `POST /strategies/{id}/versions/{version}/activate` — point `id` at
/// `version`. **Admin only** (see `router`). Refuses a version that is not
/// `approved` with 409: activation must not be a way around the promotion
/// gauntlet. A `(id, version)` that does not exist is a 404.
async fn activate(
    State(st): State<StrategyRegistryState>,
    axum::Extension(user): axum::Extension<crate::auth::session::AuthedUser>,
    Path((id, version)): Path<(String, i32)>,
) -> axum::response::Response {
    let actor = user.username;
    match db::activate(&st.pool, &id, version, &actor).await {
        Ok(db::ActivationOutcome::Activated) => {
            tracing::info!(id, version, %actor, "strategy version activated");
            (
                StatusCode::OK,
                Json(json!({ "id": id, "version": version, "active": true })),
            )
                .into_response()
        }
        Ok(db::ActivationOutcome::UnknownVersion) => err(
            StatusCode::NOT_FOUND,
            format!("unknown strategy {id} version {version}"),
        ),
        Ok(db::ActivationOutcome::NotApproved(status)) => {
            tracing::warn!(id, version, ?status, %actor, "activation refused: not approved");
            err(
                StatusCode::CONFLICT,
                format!("version {version} of {id} is not approved"),
            )
        }
        Err(e) => {
            tracing::error!(error = %e, id, version, "activate failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `POST /strategies/{id}/deactivate` — remove `id`'s pointer. **Admin only.**
/// Deliberately succeeds whether or not a pointer was there (idempotent), and
/// deliberately does NOT check for open positions: deactivate means "stop
/// deciding", not "stop holding". The bot exits and the position stays open
/// under its broker-held bracket/OCO.
async fn deactivate(
    State(st): State<StrategyRegistryState>,
    axum::Extension(user): axum::Extension<crate::auth::session::AuthedUser>,
    Path(id): Path<String>,
) -> axum::response::Response {
    let actor = user.username;
    match db::deactivate(&st.pool, &id, &actor).await {
        Ok(removed) => {
            tracing::info!(id, removed, %actor, "strategy deactivated");
            (
                StatusCode::OK,
                Json(json!({ "id": id, "active": false, "was_active": removed })),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, id, "deactivate failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `GET /strategies/{id}/active` — the version `id` is pointed at, or `null`.
/// Readable by any authenticated principal, including `bot-runtime`'s service
/// token, which polls it. Never 404s: "no such strategy" and "not active" would
/// then share a status code, and the poller must distinguish "idle" from "the
/// request failed" — a 404 would make an idle bot indistinguishable from a
/// misconfigured one.
async fn get_active(
    State(st): State<StrategyRegistryState>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match db::get_active(&st.pool, &id).await {
        Ok(version) => {
            (StatusCode::OK, Json(json!({ "id": id, "version": version }))).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, id, "get_active failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}
```

Note: the `Extension<AuthedUser>` extractor is safe here *because* `require_admin`
has already run and injected it — unlike inside a guard, where reading the
extension by hand is what makes mislayering fail closed with 403 instead of 500.

- [ ] **Step 5: Run the tests and confirm they pass**

Run: `cargo test -p core-api the_service_token_may_register_but_may_not_activate`
Expected: PASS — service 403s, admin does not.

- [ ] **Step 6: Commit**

```bash
git add services/core-api/src/strategy_registry/http.rs
git commit -m "feat(core-api): admin-gated activate/deactivate; readable active pointer"
```

### Task 8: Prove the guard seam against the real merged router

The per-route unit test above mounts a stub. This asserts the property against
`router()` itself, the same way `strategy_registry_http_it.rs` already does for
`require_registry_writer` — because "these two routers merged and each kept its own
layer" is a claim that compiles either way.

**Files:**
- Modify: `services/core-api/tests/strategy_registry_http_it.rs`

**Interfaces:**
- Consumes: `strategy_registry::router` from Task 7.
- Produces: nothing.

- [ ] **Step 1: Write the failing test**

Following the existing file's conventions for building the real router:

```rust
/// Against the REAL merged router, not a stub: a `service` principal reaches
/// `POST /strategies` (201/5xx -- anything but 403) and is refused at
/// `POST /strategies/{id}/versions/{version}/activate` with 403. Two different
/// guards on two routers merged into one surface is exactly the kind of claim
/// that compiles whether or not it is true.
#[tokio::test]
async fn service_principal_passes_register_and_is_refused_at_activate() {
    let app = real_router();

    let register = app
        .clone()
        .oneshot(with_role(post_req("/strategies", "{}"), "service"))
        .await
        .unwrap();
    assert_ne!(register.status(), StatusCode::FORBIDDEN);

    let activate = app
        .oneshot(with_role(
            post_req("/strategies/x/versions/1/activate", ""),
            "service",
        ))
        .await
        .unwrap();
    assert_eq!(activate.status(), StatusCode::FORBIDDEN);
}

/// The read half: `bot-runtime` polls the pointer with its service token, so
/// the GET must NOT inherit the admin guard.
#[tokio::test]
async fn service_principal_may_read_the_active_pointer() {
    let resp = real_router()
        .oneshot(with_role(get_req("/strategies/x/active"), "service"))
        .await
        .unwrap();
    assert_ne!(resp.status(), StatusCode::FORBIDDEN);
}
```

Reuse whatever router/request-builder helpers the file already has; add them
following the existing pattern if it names them differently.

- [ ] **Step 2: Run and confirm it fails, then passes**

Run: `cargo test -p core-api --test strategy_registry_http_it`
Expected: FAIL first if the routes are misassembled; PASS once Task 7 is correct.

- [ ] **Step 3: Run the whole suite and lint**

Run: `cargo test --workspace` then `just lint`
Expected: green, clippy clean.

- [ ] **Step 4: Commit and open the slice-2 PR**

```bash
git add services/core-api/tests/strategy_registry_http_it.rs
git commit -m "test(core-api): pin the activation guard seam against the real router"
```

---

## Slice 3 — bot-runtime boots from the registry and exits on pointer change

### Task 9: The registry read client

**Files:**
- Create: `services/bot-runtime/src/registry_client.rs`
- Modify: `services/bot-runtime/src/lib.rs` (add `pub mod registry_client;`)

**Interfaces:**
- Consumes: `GET /strategies/{id}/active` and `GET /strategies/{id}` from slice 2.
- Produces:
  - `pub trait RegistryClient { async fn active_version(&self, id: &str) -> Result<Option<i32>, CoreApiError>; async fn spec_at(&self, id: &str, version: i32) -> Result<Option<String>, CoreApiError>; }`
  - `pub struct HttpRegistryClient` implementing it.

- [ ] **Step 1: Write the failing test**

In the new file's `mod tests`, using the `spawn_stub` pattern from
`core_api_client.rs`:

```rust
#[tokio::test]
async fn active_version_reads_the_pointer_and_distinguishes_a_version_from_null() {
    let app = Router::new()
        .route("/strategies/live/active", get(|| async {
            Json(serde_json::json!({ "id": "live", "version": 3 }))
        }))
        .route("/strategies/idle/active", get(|| async {
            Json(serde_json::json!({ "id": "idle", "version": serde_json::Value::Null }))
        }));
    let base = spawn_stub(app).await;
    let client = HttpRegistryClient::new(base, "t".into());

    assert_eq!(client.active_version("live").await.unwrap(), Some(3));
    assert_eq!(client.active_version("idle").await.unwrap(), None);
}

/// The spec body comes from the REGISTRY at the pointed-to version, never from
/// a file alongside a version number -- a file plus a version would let the two
/// drift, and the whole point of the pointer is that it names what actually runs.
#[tokio::test]
async fn spec_at_picks_the_requested_version_out_of_the_id_listing() {
    let app = Router::new().route("/strategies/r", get(|| async {
        Json(serde_json::json!([
            { "id": "r", "version": 3, "spec": {"id": "r", "marker": "v3"}, "status": "approved", "created_at": "2026-08-04T00:00:00Z" },
            { "id": "r", "version": 2, "spec": {"id": "r", "marker": "v2"}, "status": "approved", "created_at": "2026-08-03T00:00:00Z" }
        ]))
    }));
    let base = spawn_stub(app).await;
    let client = HttpRegistryClient::new(base, "t".into());

    let v2 = client.spec_at("r", 2).await.unwrap().expect("version 2 is listed");
    assert!(v2.contains("v2"), "must return v2's spec, not the newest");
    assert_eq!(client.spec_at("r", 99).await.unwrap(), None);
}
```

- [ ] **Step 2: Run it and confirm it fails**

Run: `cargo test -p bot-runtime registry_client`
Expected: FAIL — the module does not exist.

- [ ] **Step 3: Implement**

```rust
//! The bot's READ view of the strategy registry (R-BL5). Selection lives in the
//! database: `active_version` is the pointer an admin sets, and `spec_at` is the
//! spec body at that version. The bot never writes the pointer -- activation is
//! `require_admin` and the bot holds a service token, deliberately.
//!
//! Separate from `CoreApiClient` on purpose: that trait is the bot's
//! BROKER-facing surface (orders, positions, equity) and this one is
//! configuration. Bundling them would put "which spec am I" behind a trait whose
//! doc says "the bot's ONLY path to the broker".

use crate::core_api_client::CoreApiError;

#[derive(serde::Deserialize)]
struct ActiveView {
    version: Option<i32>,
}

#[derive(serde::Deserialize)]
struct StrategyRowView {
    version: i32,
    spec: serde_json::Value,
}

/// Internal trait, same posture as `CoreApiClient`: only this crate implements
/// or consumes it and it never crosses a crate boundary as a `dyn` object.
#[allow(async_fn_in_trait)]
pub trait RegistryClient {
    /// The version `id` is pointed at. `None` means nothing is active -- an
    /// idle strategy, which is a normal state, not an error.
    async fn active_version(&self, id: &str) -> Result<Option<i32>, CoreApiError>;
    /// The spec body at `(id, version)`, as JSON text ready for
    /// `contracts::spec::parse_any`. `None` when that version is not listed.
    async fn spec_at(&self, id: &str, version: i32) -> Result<Option<String>, CoreApiError>;
}

#[derive(Clone)]
pub struct HttpRegistryClient {
    http: reqwest::Client,
    base_url: String,
    bearer_token: String,
}

impl HttpRegistryClient {
    pub fn new(base_url: String, bearer_token: String) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url,
            bearer_token,
        }
    }

    async fn get_text(&self, path: &str) -> Result<String, CoreApiError> {
        let url = format!("{}{path}", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .get(&url)
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(CoreApiError::Status(status.as_u16(), text));
        }
        Ok(text)
    }
}

impl RegistryClient for HttpRegistryClient {
    async fn active_version(&self, id: &str) -> Result<Option<i32>, CoreApiError> {
        let text = self.get_text(&format!("/strategies/{id}/active")).await?;
        let view: ActiveView =
            serde_json::from_str(&text).map_err(|e| CoreApiError::Parse(e.to_string()))?;
        Ok(view.version)
    }

    async fn spec_at(&self, id: &str, version: i32) -> Result<Option<String>, CoreApiError> {
        let text = self.get_text(&format!("/strategies/{id}")).await?;
        let rows: Vec<StrategyRowView> =
            serde_json::from_str(&text).map_err(|e| CoreApiError::Parse(e.to_string()))?;
        Ok(rows
            .into_iter()
            .find(|r| r.version == version)
            .map(|r| r.spec.to_string()))
    }
}
```

- [ ] **Step 4: Run the tests and confirm they pass**

Run: `cargo test -p bot-runtime registry_client`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add services/bot-runtime/src/registry_client.rs services/bot-runtime/src/lib.rs
git commit -m "feat(bot-runtime): read the active pointer and versioned spec from the registry"
```

### Task 10: The spec source, and the poll-and-exit decision

**Files:**
- Modify: `services/bot-runtime/src/config.rs`
- Create: `services/bot-runtime/src/active_watch.rs`
- Modify: `services/bot-runtime/src/lib.rs`

**Interfaces:**
- Consumes: `RegistryClient` from Task 9.
- Produces:
  - `pub enum SpecSource { Registry { strategy_id: String }, File { path: String } }`
  - `BotConfig { spec_source, strategy_id, core_api_url, bot_service_token, kafka_brokers, active_poll_secs: u64 }`
  - `pub fn should_exit(booted: Option<i32>, observed: Option<i32>) -> bool`
  - `pub async fn watch<R: RegistryClient>(client: &R, id: &str, booted: Option<i32>, poll_secs: u64)`

- [ ] **Step 1: Write the failing tests**

In `services/bot-runtime/src/active_watch.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    /// The pointer moving is the ONLY thing that ends the process. Everything
    /// else -- an unchanged pointer, a failed read -- must keep it running.
    #[test]
    fn only_a_changed_pointer_ends_the_process() {
        assert!(!should_exit(Some(3), Some(3)), "unchanged: keep running");
        assert!(should_exit(Some(3), Some(4)), "flipped to a new version");
        assert!(should_exit(Some(3), None), "deactivated");
        assert!(should_exit(None, Some(1)), "activated while idle");
        assert!(!should_exit(None, None), "still idle: keep running");
    }
}
```

In `services/bot-runtime/src/config.rs`'s `mod tests`:

```rust
/// STRATEGY_ID selects registry mode; STRATEGY_SPEC_PATH is the explicit
/// local/dev override kept working for the parity test and local runs. Neither
/// set is health-only boot, unchanged.
#[test]
fn strategy_id_selects_registry_mode_and_spec_path_is_the_override() {
    let registry = resolve(None, Some("btc-reversion-v1".into()), None, None, None, None).unwrap();
    assert_eq!(
        registry.spec_source,
        SpecSource::Registry { strategy_id: "btc-reversion-v1".into() }
    );

    let file = resolve(Some("/specs/foo.json".into()), None, None, None, None, None).unwrap();
    assert_eq!(file.spec_source, SpecSource::File { path: "/specs/foo.json".into() });

    assert_eq!(resolve(None, None, None, None, None, None), None);
    assert_eq!(resolve(Some(String::new()), Some(String::new()), None, None, None, None), None);
}

/// A deployment that sets BOTH gets registry mode: the pointer is the
/// authority, and silently preferring a file over the active version would
/// reintroduce exactly the drift this slice exists to remove.
#[test]
fn registry_mode_wins_when_both_are_set() {
    let cfg = resolve(
        Some("/specs/foo.json".into()),
        Some("btc-reversion-v1".into()),
        None, None, None, None,
    )
    .unwrap();
    assert_eq!(
        cfg.spec_source,
        SpecSource::Registry { strategy_id: "btc-reversion-v1".into() }
    );
}

#[test]
fn active_poll_secs_defaults_and_honors_an_explicit_value() {
    let dflt = resolve(None, Some("s".into()), None, None, None, None).unwrap();
    assert_eq!(dflt.active_poll_secs, 30);
    let explicit = resolve(None, Some("s".into()), None, None, None, Some("5".into())).unwrap();
    assert_eq!(explicit.active_poll_secs, 5);
    // Garbage falls back to the default rather than aborting: a mistyped poll
    // interval must not take a trading bot down.
    let garbage = resolve(None, Some("s".into()), None, None, None, Some("soon".into())).unwrap();
    assert_eq!(garbage.active_poll_secs, 30);
}
```

- [ ] **Step 2: Run them and confirm they fail**

Run: `cargo test -p bot-runtime config` and `cargo test -p bot-runtime active_watch`
Expected: FAIL — `SpecSource` and `should_exit` do not exist.

- [ ] **Step 3: Implement the config change**

In `services/bot-runtime/src/config.rs`, replace `BotConfig` and `resolve`:

```rust
/// Where this process's spec comes from. `Registry` is the R-BL5 bridge: the
/// active pointer names a version and the spec body comes from the registry at
/// that version. `File` is the explicit local/dev override -- kept so the
/// parity test and a laptop run need no database.
#[derive(Debug, Clone, PartialEq)]
pub enum SpecSource {
    Registry { strategy_id: String },
    File { path: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct BotConfig {
    pub spec_source: SpecSource,
    pub strategy_id: String,
    pub core_api_url: String,
    pub bot_service_token: String,
    pub kafka_brokers: String,
    pub active_poll_secs: u64,
}

/// Default seconds between active-pointer polls. Named rather than inline per
/// the no-magic-numbers rule; overridable via `ACTIVE_POLL_SECS`.
const DEFAULT_ACTIVE_POLL_SECS: u64 = 30;

/// Pure resolution given each var's already-read value. `None` when NEITHER
/// `STRATEGY_ID` nor `STRATEGY_SPEC_PATH` is set/non-empty — the health-only
/// boot gate, unchanged in shape. `STRATEGY_ID` wins when both are set: the
/// pointer is the authority, and preferring a file would reintroduce the drift
/// between "the version we claim to run" and "the spec we actually loaded".
pub fn resolve(
    strategy_spec_path: Option<String>,
    strategy_id: Option<String>,
    core_api_url: Option<String>,
    bot_service_token: Option<String>,
    kafka_brokers: Option<String>,
    active_poll_secs: Option<String>,
) -> Option<BotConfig> {
    let id = strategy_id.filter(|s| !s.is_empty());
    let path = strategy_spec_path.filter(|s| !s.is_empty());
    let spec_source = match (&id, path) {
        (Some(id), _) => SpecSource::Registry {
            strategy_id: id.clone(),
        },
        (None, Some(path)) => SpecSource::File { path },
        (None, None) => return None,
    };
    Some(BotConfig {
        spec_source,
        strategy_id: id.unwrap_or_default(),
        core_api_url: core_api_url.unwrap_or_else(|| "http://core-api:8080".to_string()),
        bot_service_token: bot_service_token.unwrap_or_default(),
        kafka_brokers: kafka_brokers.unwrap_or_else(|| "localhost:9092".to_string()),
        active_poll_secs: active_poll_secs
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_ACTIVE_POLL_SECS),
    })
}
```

and `from_env` reads the sixth var:

```rust
pub fn from_env() -> Option<BotConfig> {
    resolve(
        std::env::var("STRATEGY_SPEC_PATH").ok(),
        std::env::var("STRATEGY_ID").ok(),
        std::env::var("CORE_API_URL").ok(),
        std::env::var("BOT_SERVICE_TOKEN").ok(),
        std::env::var("KAFKA_BROKERS").ok(),
        std::env::var("ACTIVE_POLL_SECS").ok(),
    )
}
```

Update the three existing `resolve` tests to pass the sixth argument and to read
`spec_source` instead of `strategy_spec_path`.

- [ ] **Step 4: Implement the watcher**

Create `services/bot-runtime/src/active_watch.rs`:

```rust
//! Poll the active-version pointer and end the process when it moves (R-BL5,
//! decision 2: restart, not hot-reload).
//!
//! Reading the pointer only at boot would mean flipping it administratively did
//! nothing until someone restarted the pod. Instead the process polls and exits
//! cleanly when the pointer differs from the version it booted with; k8s
//! restarts it onto the new spec. Administrative control with restart semantics
//! and no hot-reload machinery — and no cold-start dead zone, because
//! `spec_engine::indicators` holds a rolling window and returns `None` until it
//! fills, so a hot-swapped spec would be blind for `period` bars.
//!
//! A DEACTIVATE (`observed == None`) also ends the process, and the position it
//! holds is deliberately left OPEN, still protected by its broker-held
//! bracket/OCO (principle #6). Deactivate means "stop deciding", not "stop
//! holding" — operator decision, 2026-08-04.

use crate::registry_client::RegistryClient;

/// Whether an observed pointer value ends this process. Pure and separately
/// tested: this predicate is the entire restart policy.
pub fn should_exit(booted: Option<i32>, observed: Option<i32>) -> bool {
    booted != observed
}

/// Poll until the pointer differs from `booted`, then return. A failed read is
/// logged, metered and RETRIED -- core-api being briefly unreachable must never
/// look like a deactivation and take a running bot down.
pub async fn watch<R: RegistryClient>(client: &R, id: &str, booted: Option<i32>, poll_secs: u64) {
    let period = std::time::Duration::from_secs(poll_secs.max(1));
    loop {
        tokio::time::sleep(period).await;
        match client.active_version(id).await {
            Ok(observed) => {
                if should_exit(booted, observed) {
                    tracing::info!(
                        strategy_id = id,
                        ?booted,
                        ?observed,
                        "active version changed; exiting so the supervisor restarts onto it"
                    );
                    return;
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, strategy_id = id, "active-pointer poll failed; retrying");
                metrics::counter!("bot_active_poll_errors_total").increment(1);
            }
        }
    }
}
```

- [ ] **Step 5: Run the tests and confirm they pass**

Run: `cargo test -p bot-runtime`
Expected: PASS, including the pre-existing `parity.rs` test (file mode is
unchanged).

- [ ] **Step 6: Commit**

```bash
git add services/bot-runtime/src/config.rs services/bot-runtime/src/active_watch.rs services/bot-runtime/src/lib.rs
git commit -m "feat(bot-runtime): registry spec source and the poll-and-exit watcher"
```

### Task 11: Wire the boot path, and tag orders with the version

**Files:**
- Modify: `services/bot-runtime/src/main.rs` (whole file)
- Modify: `services/bot-runtime/src/sink.rs:139-235`

**Interfaces:**
- Consumes: `SpecSource`, `active_watch::watch`, `HttpRegistryClient` from Tasks 9–10;
  `OrderRequest.strategy_version` from slice 1.
- Produces: `HttpOrderSink::new(client, strategy_id, strategy_version: Option<i32>)`
  — note the new third argument.

- [ ] **Step 1: Write the failing sink test**

In `services/bot-runtime/src/sink.rs`'s `mod tests`:

```rust
#[test]
fn build_enter_body_with_a_version_tags_both_id_and_version() {
    let body = build_enter_body_tagged(
        "AAPL.US", Side::Long, d("25000"), d("11.4"), None, "btc-reversion-v1", Some(3),
    );
    assert_eq!(body["strategy_id"], "btc-reversion-v1");
    assert_eq!(body["strategy_version"], 3);
}

/// File mode has no version. The body must carry the id ALONE -- core-api
/// rejects a version with no id, and `(id, NULL)` is the legitimate
/// "version unrecorded" bucket, never version 1.
#[test]
fn build_enter_body_without_a_version_omits_it_entirely() {
    let body = build_enter_body_tagged(
        "AAPL.US", Side::Long, d("25000"), d("11.4"), None, "btc-reversion-v1", None,
    );
    assert_eq!(body["strategy_id"], "btc-reversion-v1");
    assert!(body.get("strategy_version").is_none());
}

/// No id means no version either — never an orphan, which core-api 400s.
#[test]
fn an_empty_strategy_id_suppresses_the_version_too() {
    let body = build_enter_body_tagged(
        "AAPL.US", Side::Long, d("25000"), d("11.4"), None, "", Some(3),
    );
    assert!(body.get("strategy_id").is_none());
    assert!(body.get("strategy_version").is_none());
}
```

- [ ] **Step 2: Run and confirm it fails**

Run: `cargo test -p bot-runtime sink`
Expected: FAIL — arity mismatch on `build_enter_body_tagged`.

- [ ] **Step 3: Implement the sink change**

Add a `strategy_version: Option<i32>` parameter to `build_enter_body_tagged` and
`build_buy_body_tagged`, and in both, inside the existing `if !strategy_id.is_empty()`
block:

```rust
    if !strategy_id.is_empty() {
        body["strategy_id"] = json!(strategy_id);
        // Only inside this block: a version with no id is an orphan core-api
        // rejects at the boundary, and the two must travel together.
        if let Some(v) = strategy_version {
            body["strategy_version"] = json!(v);
        }
    }
```

Add the field to `HttpOrderSink`, thread it through `new`, and pass it at both
call sites in `submit`.

- [ ] **Step 4: Rewrite the boot path**

Replace `services/bot-runtime/src/main.rs`:

```rust
//! Executes a strategy spec via spec-engine at full tick rate. Orders go to
//! core-api only; NetworkPolicy enforces it. Phase 3, slice L; registry bridge
//! R-BL5.
//!
//! **Registry mode (`STRATEGY_ID` set):** the spec comes from the strategy
//! registry at the version an admin has pointed `STRATEGY_ID` at. No pointer
//! means idle — a normal state, not an error. The process polls the pointer and
//! EXITS when it moves, so the supervisor restarts it onto the new version
//! (decision 2: restart, not hot-reload). It exits on a deactivate too, and
//! deliberately leaves any open position in place, protected by its broker-held
//! bracket/OCO.
//!
//! **File mode (`STRATEGY_SPEC_PATH` set, `STRATEGY_ID` not):** the explicit
//! local/dev override. Orders carry no `strategy_version` — `(id, NULL)` is the
//! legitimate "version unrecorded" attribution bucket.
//!
//! Neither set -> health-only boot (mirrors how consolidator/gateway/core-api
//! degrade rather than crash when a dependency is absent). A boot-time
//! spec/config error aborts startup — fail fast, a misconfigured bot must not run.

use bot_runtime::config::SpecSource;
use bot_runtime::registry_client::RegistryClient;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let cfg = match bot_runtime::config::from_env() {
        Some(cfg) => cfg,
        None => {
            tracing::info!("no spec configured; bot-runtime idle");
            return common::run_service("bot-runtime", axum::Router::new()).await;
        }
    };

    let registry = bot_runtime::registry_client::HttpRegistryClient::new(
        cfg.core_api_url.clone(),
        cfg.bot_service_token.clone(),
    );

    // (spec JSON, booted version). `None` version in file mode AND in the
    // idle-in-registry-mode case below.
    let (spec_json, booted_version) = match &cfg.spec_source {
        SpecSource::File { path } => {
            let json = std::fs::read_to_string(path)
                .map_err(|e| anyhow::anyhow!("reading spec {path}: {e}"))?;
            (Some(json), None)
        }
        SpecSource::Registry { strategy_id } => {
            match registry.active_version(strategy_id).await {
                Ok(Some(version)) => {
                    let json = registry
                        .spec_at(strategy_id, version)
                        .await
                        .map_err(|e| anyhow::anyhow!("fetching spec {strategy_id} v{version}: {e}"))?
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "active pointer names {strategy_id} v{version}, which the registry does not list"
                            )
                        })?;
                    (Some(json), Some(version))
                }
                Ok(None) => {
                    tracing::info!(strategy_id, "no active version; idle until one is activated");
                    (None, None)
                }
                // A failed read at boot is fatal, unlike a failed poll: booting
                // "idle" because core-api happened to be down would look
                // identical to a deliberate deactivation, and the pod would sit
                // there trading nothing while its pointer said otherwise.
                Err(e) => {
                    return Err(anyhow::anyhow!(
                        "reading active pointer for {strategy_id}: {e}"
                    ))
                }
            }
        }
    };

    // Poll in BOTH states. An idle process that never polls would need a manual
    // restart before an activation took effect, which is the failure this whole
    // slice exists to remove.
    if let SpecSource::Registry { strategy_id } = &cfg.spec_source {
        let id = strategy_id.clone();
        let poll_secs = cfg.active_poll_secs;
        let watcher = registry.clone();
        tokio::spawn(async move {
            bot_runtime::active_watch::watch(&watcher, &id, booted_version, poll_secs).await;
            // Exit 0, not a panic: this is a clean, expected end-of-life. The
            // supervisor restarts the pod onto whatever the pointer now says.
            std::process::exit(0);
        });
    }

    let Some(spec_json) = spec_json else {
        return common::run_service("bot-runtime", axum::Router::new()).await;
    };

    let any_spec =
        contracts::spec::parse_any(&spec_json).map_err(|e| anyhow::anyhow!("invalid spec: {e}"))?;
    bot_runtime::spec_boot::assert_live_safe(&any_spec)?;
    let mut engine = spec_engine::StrategyEngine::from_any(&any_spec)
        .map_err(|e| anyhow::anyhow!("invalid spec (engine): {e}"))?;

    tracing::info!(
        strategy_id = %cfg.strategy_id,
        version = ?booted_version,
        "bot-runtime booting with a loaded spec"
    );

    let inputs = bot_runtime::spec_boot::spec_inputs(&any_spec);
    let client = bot_runtime::core_api_client::HttpCoreApiClient::new(
        cfg.core_api_url.clone(),
        cfg.bot_service_token.clone(),
    );
    let mut sink = bot_runtime::sink::HttpOrderSink::new(
        client.clone(),
        cfg.strategy_id.clone(),
        booted_version,
    );

    let brokers = cfg.kafka_brokers.clone();
    let group = format!("bot-runtime-{}", cfg.strategy_id);
    tokio::spawn(async move {
        if let Err(e) = bot_runtime::driver::run_consumer_loop(
            &brokers, &group, inputs, &mut engine, &client, &mut sink,
        )
        .await
        {
            tracing::error!(error = %e, "bot-runtime consumer loop exited");
        }
    });

    common::run_service("bot-runtime", axum::Router::new()).await
}
```

- [ ] **Step 5: Run everything**

Run: `cargo test -p bot-runtime && cargo test --workspace && just lint`
Expected: green. `parity.rs` must still pass unchanged — file mode is untouched.

- [ ] **Step 6: Commit**

```bash
git add services/bot-runtime/src/main.rs services/bot-runtime/src/sink.rs
git commit -m "feat(bot-runtime): boot the active registry version and tag orders with it"
```

### Task 12: Overlays, and the copy that activation makes false

`STRATEGY_SPEC_PATH` appearing in zero overlays is half of why nothing trades. A
bridge nothing configures is still a bridge nobody crosses.

**Files:**
- Modify: `deploy/k8s/overlays/local/` and `deploy/k8s/overlays/devbox/` bot-runtime
  env (exact file path: find it with the grep in Step 1)
- Modify: `services/web-ui/src/screens/strategy_detail.rs` (R-BL2's note)

**Interfaces:**
- Consumes: `STRATEGY_ID` / `ACTIVE_POLL_SECS` from Task 10.
- Produces: nothing code-facing.

- [ ] **Step 1: Find the current state**

Run:
```bash
grep -rn "STRATEGY_SPEC_PATH\|STRATEGY_ID\|bot-runtime" deploy/k8s/ | sort
```
Expected: confirms `STRATEGY_SPEC_PATH` has zero occurrences and shows where
bot-runtime's env block lives. If `STRATEGY_ID` is *already* set in an overlay,
note it: that deployment flips into registry mode with this change, which is the
intent — it will find no pointer and idle.

- [ ] **Step 2: Set `STRATEGY_ID` in the local and devbox overlays**

Add to bot-runtime's env, with this comment:

```yaml
        # R-BL5: registry mode. The spec comes from the strategy registry at
        # whatever version an admin has activated for this id -- NOT from a
        # file. No active pointer means this pod idles until one is set, and it
        # exits (and is restarted onto the new version) when the pointer moves.
        - name: STRATEGY_ID
          value: btc-reversion-v1
        - name: ACTIVE_POLL_SECS
          value: "30"
```

Leave `prod` alone — promoting a strategy into the live account is a separate,
deliberate act.

- [ ] **Step 3: Fix the now-false copy on `/factory/:id`**

R-BL2's fix added a note on `Approved` saying deployment "is a separate manual
values-file step". Activation makes that false. Find it:

```bash
grep -n "values-file\|values file" services/web-ui/src/screens/strategy_detail.rs
```

Replace the claim with one that matches what now exists — approval still is not
execution, but the mechanism is an admin activation, not a values file. Keep it to
one sentence, matching the surrounding copy's tone.

- [ ] **Step 4: Verify the manifests still build**

Run: `kustomize build deploy/k8s/overlays/local > /dev/null && echo ok`
Expected: `ok`.

- [ ] **Step 5: Run the web-ui tests**

Run: `cargo test -p web-ui`
Expected: PASS. If a test asserts the old copy string, update it — and check
whether it is a `RequireAuth` route that only ever renders the "Loading…" shell
(`services/web-ui/src/testing.rs`), in which case the assertion is not proving
what it appears to.

- [ ] **Step 6: Commit**

```bash
git add deploy/k8s/overlays services/web-ui/src/screens/strategy_detail.rs
git commit -m "feat(deploy): configure bot-runtime registry mode; correct the approved-vs-deployed copy"
```

### Task 13: Live paper verification of the bridge

Mandatory — this slice changes the order path. Standing authorization: run it,
don't ask. A green `cargo test --workspace`, clean clippy and a green WASM build
are **not** evidence.

**Files:**
- Create: `docs/verification/2026-08-04-r-bl5-bridge.md`

- [ ] **Step 1: Bring up the local rig**

Plain `docker run` Postgres, then `cargo run -p core-api`, then `cargo run -p
bot-runtime` with `STRATEGY_ID` set and `BOT_SERVICE_TOKEN` matching core-api's.
Never k3d/Tilt/Compose. Prefer a **crypto** instrument — it fills same-session;
equities can sit unfilled outside RTH.

- [ ] **Step 2: Prove the idle path**

With no pointer set, start bot-runtime. Expected in the log: `no active version;
idle until one is activated`, health endpoint up, zero orders.

- [ ] **Step 3: Prove the admin guard at the wire, not just in a test**

```bash
curl -sS -X POST -H "Authorization: Bearer $BOT_SERVICE_TOKEN" \
  http://localhost:8080/strategies/<id>/versions/<v>/activate -i | head -1
```
Expected: `HTTP/1.1 403 Forbidden`. This is the constraint the whole design rests
on; prove it against the running server.

- [ ] **Step 4: Prove the approval rule**

Activate a **candidate** version as an admin. Expected: `409` and the pointer
unchanged. Then activate an approved version. Expected: `200`, and
`GET /strategies/<id>/active` returns that version.

- [ ] **Step 5: Prove the boot and a real fill**

Restart bot-runtime. Expected: it boots with that version, and when the spec's
entry condition fires, an order reaches Alpaca paper. Confirm at the broker, and
confirm `order_submissions` has both `strategy_id` and `strategy_version` set:

```sql
SELECT client_order_id, strategy_id, strategy_version FROM order_submissions ORDER BY ts_submitted DESC LIMIT 5;
```

- [ ] **Step 6: Prove exit-on-change and exit-on-deactivate**

Activate a different approved version. Expected: within `ACTIVE_POLL_SECS`, the
log shows `active version changed; exiting…` and the process exits 0. Then
deactivate and confirm the same, with the position **still open** at the broker
and its bracket legs still resting — that is the decided behaviour, not a defect.

- [ ] **Step 7: Leave the account flat**

Close every position and cancel every open order. Verify `0 positions, 0 open
orders` at the broker and say so explicitly in the verification doc.

- [ ] **Step 8: Write the verification record and commit**

Record what was proven, what was NOT, and the exact commands. Then:

```bash
git add docs/verification/2026-08-04-r-bl5-bridge.md
git commit -m "docs: live-paper verification of the R-BL5 registry bridge"
```

Open the slice-3 PR.

---

## Slice 4 — handover accounting

### Task 14: The handover and running-version tables

**Files:**
- Create: `services/core-api/migrations/0009_strategy_handovers.sql`

**Interfaces:**
- Produces: `strategy_handovers`, `strategy_running_versions`.

- [ ] **Step 1: Write the migration**

```sql
-- R-BL5 decision 3 + the versioned-attribution design: a strategy version
-- handover, modelled as a REAL TRANSFER rather than as an exception in the
-- money math. The decided rule is transfer at fair value -- the position marks
-- to market, the old version books its P&L to that mark, the new version
-- measures its delta from there. Plain FIFO would instead land the entire gain
-- on the OLD version when the new one eventually closes, because P&L accrues to
-- whoever opened the lot.
--
-- So a handover expands, at replay time, into a synthetic pair of fills at
-- `mark_px`: one consuming the old lots, one opening equivalent lots for the
-- new version. `fifo`'s rule is then untouched -- no special case, no second
-- code path to keep in step -- and it is deterministic and replayable forever,
-- which is the property the whole engine rests on.
--
-- `qty` is SIGNED: positive long, negative short. Money is numeric, never float.
CREATE TABLE IF NOT EXISTS strategy_handovers (
    handover_id   BIGSERIAL   PRIMARY KEY,
    instrument_id TEXT        NOT NULL,
    from_id       TEXT        NOT NULL,
    from_version  INT,
    to_id         TEXT        NOT NULL,
    to_version    INT         NOT NULL,
    qty           NUMERIC     NOT NULL,
    mark_px       NUMERIC     NOT NULL,
    ts_ns         BIGINT      NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS strategy_handovers_ts_idx ON strategy_handovers (ts_ns, handover_id);

-- What the PREVIOUS process actually booted with -- distinct from
-- `strategy_active_versions`, which is administrative INTENT. The gap between
-- them is the whole point.
--
-- THE TRAP THIS TABLE EXISTS FOR: restart is not handover. Pod evictions,
-- crashes and ordinary deploys all restart the process. Emitting a handover on
-- "process started" would re-base on every one of them and inflate the old
-- version's attributed P&L without bound, silently. The event fires only when
-- the version actually differs from what the previous process booted with --
-- which requires PERSISTING the booted version, not inferring it.
CREATE TABLE IF NOT EXISTS strategy_running_versions (
    id          TEXT        PRIMARY KEY,
    version     INT         NOT NULL,
    observed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
```

- [ ] **Step 2: Verify it applies, then commit**

Run core-api against the local Postgres and confirm clean startup.

```bash
git add services/core-api/migrations/0009_strategy_handovers.sql
git commit -m "feat(core-api): add strategy handover and running-version tables"
```

### Task 15: The restart-≠-handover decision, in one transaction

The comparison lives **server-side**, in a transaction, so the trap has exactly one
implementation and a retry is a no-op.

**Files:**
- Create: `services/core-api/src/strategy_registry/handover.rs`
- Modify: `services/core-api/src/strategy_registry/mod.rs`

**Interfaces:**
- Consumes: the tables from Task 14.
- Produces:
  - `pub struct MarkedPosition { pub instrument_id: String, pub qty: Decimal, pub mark_px: Decimal }`
  - `pub fn handover_needed(prior: Option<i32>, booted: i32) -> bool`
  - `pub async fn record_running_version(pool, id: &str, booted: i32, ts_ns: i64, marks: &[MarkedPosition]) -> Result<usize, sqlx::Error>` (returns handover rows written)

- [ ] **Step 1: Write the failing test**

```rust
#[cfg(test)]
mod tests {
    use super::*;

    /// THE trap, named for it. A restart at the SAME version emits nothing.
    /// Pod evictions, crashes and ordinary deploys all restart the process; if
    /// this returned true for them, every one would re-base the position and
    /// inflate the old version's attributed P&L without bound — and it would be
    /// silent when it happened.
    #[test]
    fn a_restart_at_the_same_version_is_not_a_handover() {
        assert!(!handover_needed(Some(3), 3), "plain restart: no handover");
        assert!(handover_needed(Some(2), 3), "the version actually changed");
        assert!(
            !handover_needed(None, 3),
            "first ever boot has nothing to hand over FROM"
        );
    }
}
```

- [ ] **Step 2: Run it and confirm it fails**

Run: `cargo test -p core-api a_restart_at_the_same_version_is_not_a_handover`
Expected: FAIL — module does not exist.

- [ ] **Step 3: Implement**

```rust
//! Strategy-version handovers (R-BL5 decision 3). `bot-runtime` reports "I am
//! now running version N, and here is what I hold at this bar's close"; THIS
//! module decides whether that is a handover.
//!
//! The comparison is server-side and inside a transaction on purpose. It is the
//! single most likely way this feature becomes wrong in production, and it is
//! silent when it happens — so it has exactly one implementation, and a retry of
//! the same report is a no-op rather than a second re-basing.

use rust_decimal::Decimal;
use sqlx::PgPool;

/// One position at the handover mark. `qty` is SIGNED: positive long, negative
/// short.
#[derive(Debug, Clone, PartialEq)]
pub struct MarkedPosition {
    pub instrument_id: String,
    pub qty: Decimal,
    pub mark_px: Decimal,
}

/// Whether a boot at `booted` hands over from `prior`. Pure and separately
/// tested — see the test named for the trap.
pub fn handover_needed(prior: Option<i32>, booted: i32) -> bool {
    matches!(prior, Some(p) if p != booted)
}

/// Record that `id` is now running `booted`, emitting a handover row per
/// non-zero position IF and only if the previous process booted a different
/// version. Returns how many handover rows were written.
///
/// Idempotent by construction: the second call with the same `booted` sees the
/// running version already equal to it and writes nothing.
pub async fn record_running_version(
    pool: &PgPool,
    id: &str,
    booted: i32,
    ts_ns: i64,
    marks: &[MarkedPosition],
) -> Result<usize, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    let prior: Option<i32> =
        sqlx::query_scalar("SELECT version FROM strategy_running_versions WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;

    let mut written = 0usize;
    if handover_needed(prior, booted) {
        for m in marks.iter().filter(|m| !m.qty.is_zero()) {
            sqlx::query(
                "INSERT INTO strategy_handovers
                   (instrument_id, from_id, from_version, to_id, to_version, qty, mark_px, ts_ns)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
            )
            .bind(&m.instrument_id)
            .bind(id)
            .bind(prior)
            .bind(id)
            .bind(booted)
            .bind(m.qty)
            .bind(m.mark_px)
            .bind(ts_ns)
            .execute(&mut *tx)
            .await?;
            written += 1;
        }
    }

    sqlx::query(
        "INSERT INTO strategy_running_versions (id, version) VALUES ($1,$2)
         ON CONFLICT (id) DO UPDATE SET version = EXCLUDED.version, observed_at = now()",
    )
    .bind(id)
    .bind(booted)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(written)
}
```

Add `pub mod handover;` to `services/core-api/src/strategy_registry/mod.rs`.

- [ ] **Step 4: Run and confirm it passes**

Run: `cargo test -p core-api a_restart_at_the_same_version_is_not_a_handover`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/strategy_registry/handover.rs services/core-api/src/strategy_registry/mod.rs
git commit -m "feat(core-api): record running version, emitting a handover only on a real change"
```

### Task 16: The report endpoint

**Files:**
- Modify: `services/core-api/src/strategy_registry/http.rs`

**Interfaces:**
- Consumes: `handover::{record_running_version, MarkedPosition}` from Task 15.
- Produces: `POST /strategies/{id}/running-version`, gated by
  `guard::require_registry_writer` (service **or** admin) — bot-runtime is the
  legitimate caller and holds the service token. This is a *report of fact*, not
  a selection: it grants nothing and cannot start or stop execution.

- [ ] **Step 1: Write the failing test**

```rust
/// The report endpoint is service-writable, unlike activation. bot-runtime
/// holds the service token and is the only legitimate caller; the endpoint
/// reports what the bot already observed and cannot change what runs.
#[test]
fn running_version_body_parses_signed_qtys_as_decimals() {
    let body: RunningVersionBody = serde_json::from_str(
        r#"{"version":3,"ts_ns":1700000000000000000,"marks":[
             {"instrument_id":"BTC-USD.X","qty":"0.5","mark_px":"65806.20"},
             {"instrument_id":"AAPL.US","qty":"-10","mark_px":"212.5"}]}"#,
    )
    .unwrap();
    assert_eq!(body.version, 3);
    let marks = body.to_marks().expect("both qtys and marks are valid decimals");
    assert_eq!(marks[0].qty, "0.5".parse::<rust_decimal::Decimal>().unwrap());
    assert_eq!(marks[1].qty, "-10".parse::<rust_decimal::Decimal>().unwrap());
    assert_eq!(marks[1].mark_px, "212.5".parse::<rust_decimal::Decimal>().unwrap());
}

/// Money is never a float: a JSON number for qty or mark is a malformed body,
/// not something to coerce.
#[test]
fn a_non_string_money_field_is_rejected() {
    let parsed: Result<RunningVersionBody, _> = serde_json::from_str(
        r#"{"version":3,"ts_ns":1,"marks":[{"instrument_id":"X","qty":0.5,"mark_px":"1"}]}"#,
    );
    assert!(parsed.is_err(), "qty must be a decimal STRING on the wire");
}
```

- [ ] **Step 2: Run it and confirm it fails**

Run: `cargo test -p core-api running_version_body`
Expected: FAIL — `RunningVersionBody` does not exist.

- [ ] **Step 3: Implement**

Add to `services/core-api/src/strategy_registry/http.rs`:

```rust
/// One position at the reported mark. Money is a decimal STRING on the wire and
/// is parsed to `Decimal` at this boundary — a JSON number would be a float,
/// which this platform does not permit for money.
#[derive(Deserialize)]
pub(crate) struct MarkBody {
    instrument_id: String,
    qty: String,
    mark_px: String,
}

/// `bot-runtime`'s report: "I am running `version`, and at `ts_ns` I held
/// these." The MARK is the first bar close the new spec sees — the same input
/// the spec itself acts on, so no gap is attributed to whichever version
/// happened to be booting. A live quote at boot would be more precise and less
/// reproducible; reproducibility wins, because the leaderboard replays this
/// number forever.
#[derive(Deserialize)]
pub(crate) struct RunningVersionBody {
    version: i32,
    ts_ns: i64,
    #[serde(default)]
    marks: Vec<MarkBody>,
}

impl RunningVersionBody {
    pub(crate) fn to_marks(&self) -> Option<Vec<handover::MarkedPosition>> {
        self.marks
            .iter()
            .map(|m| {
                Some(handover::MarkedPosition {
                    instrument_id: m.instrument_id.clone(),
                    qty: m.qty.parse().ok()?,
                    mark_px: m.mark_px.parse().ok()?,
                })
            })
            .collect()
    }
}

/// `POST /strategies/{id}/running-version` — bot-runtime reports the version it
/// booted plus what it holds at the first bar close it saw. core-api decides
/// whether that is a handover (see `handover`'s module doc: restart ≠ handover,
/// and the comparison is server-side and transactional so a retry is a no-op).
async fn running_version(
    State(st): State<StrategyRegistryState>,
    Path(id): Path<String>,
    Json(body): Json<RunningVersionBody>,
) -> axum::response::Response {
    let Some(marks) = body.to_marks() else {
        return err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "qty and mark_px must be decimal strings".into(),
        );
    };
    match handover::record_running_version(&st.pool, &id, body.version, body.ts_ns, &marks).await {
        Ok(written) => {
            if written > 0 {
                tracing::info!(id, version = body.version, handovers = written, "strategy handover recorded");
            }
            (
                StatusCode::OK,
                Json(json!({ "id": id, "version": body.version, "handovers_recorded": written })),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, id, "record_running_version failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}
```

Register it on the **`writes`** router (service or admin), not `admin_writes`:

```rust
        .route("/strategies/{id}/running-version", post(running_version))
```

and add `use crate::strategy_registry::handover;` to the imports.

- [ ] **Step 4: Run and confirm it passes**

Run: `cargo test -p core-api running_version`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/strategy_registry/http.rs
git commit -m "feat(core-api): accept bot-runtime's running-version report"
```

### Task 17: Replay handovers into the fill stream

**Files:**
- Modify: `services/core-api/src/leaderboard.rs` (`fetch_metrics`)
- Test: `services/core-api/src/leaderboard/fifo.rs` `mod tests`

**Interfaces:**
- Consumes: `fifo::{FillSource, StrategyKey}` from slice 1; `strategy_handovers`
  from Task 14.
- Produces: no signature change.

- [ ] **Step 1: Write the failing tests**

In `services/core-api/src/leaderboard/fifo.rs`'s `mod tests`:

```rust
fn handover_pair(hid: i64, ts: i64, inst: &str, qty: &str, mark: &str,
                 from: StrategyKey, to: StrategyKey) -> Vec<Fill> {
    let q: Decimal = dec(qty);
    let (close_side, open_side) = if q > Decimal::ZERO {
        (Side::Sell, Side::Buy)
    } else {
        (Side::Buy, Side::Sell)
    };
    vec![
        Fill { ts_ns: ts, source: FillSource::Handover(hid), instrument_id: inst.into(),
               side: close_side, qty: q.abs(), price: dec(mark), strategy: Some(from) },
        Fill { ts_ns: ts, source: FillSource::Handover(hid + 1), instrument_id: inst.into(),
               side: open_side, qty: q.abs(), price: dec(mark), strategy: Some(to) },
    ]
}

/// Transfer at fair value: the OLD version books everything up to the mark and
/// the NEW version starts from zero. A close at the mark immediately after
/// attributes EXACTLY zero to the new version.
#[test]
fn a_handover_then_a_close_at_the_mark_attributes_zero_to_the_new_version() {
    let v2 = StrategyKey { id: "r".into(), version: Some(2) };
    let v3 = StrategyKey { id: "r".into(), version: Some(3) };
    let mut fills = vec![keyed_fill(1, "o1", "X", Side::Buy, "1", "100", Some(v2.clone()))];
    fills.extend(handover_pair(10, 2, "X", "1", "150", v2.clone(), v3.clone()));
    fills.push(keyed_fill(3, "o2", "X", Side::Sell, "1", "150", None));

    let pnl = realized_pnl_by_strategy(&fills);
    assert_eq!(pnl.get(&v2), Some(&dec("50")), "old version books up to the mark");
    assert_eq!(pnl.get(&v3), Some(&dec("0")), "new version measures its delta from the mark");
}

/// A SHORT handover carries the correct sign. B4-C1 is a standing reminder that
/// the short path gets less exercise than the long one, and this is where the
/// sign errors live.
#[test]
fn a_short_handover_attributes_with_the_correct_sign() {
    let v2 = StrategyKey { id: "r".into(), version: Some(2) };
    let v3 = StrategyKey { id: "r".into(), version: Some(3) };
    let mut fills = vec![keyed_fill(1, "o1", "X", Side::Sell, "1", "100", Some(v2.clone()))];
    fills.extend(handover_pair(10, 2, "X", "-1", "90", v2.clone(), v3.clone()));
    fills.push(keyed_fill(3, "o2", "X", Side::Buy, "1", "80", None));

    let pnl = realized_pnl_by_strategy(&fills);
    assert_eq!(pnl.get(&v2), Some(&dec("10")), "short gained 100 -> 90");
    assert_eq!(pnl.get(&v3), Some(&dec("10")), "and 90 -> 80 belongs to the new version");
}

/// The property that protects the leaderboard: a handover splits a total
/// between two versions, it never CHANGES it. The row the operator sees must
/// not move because a version flipped.
#[test]
fn a_handover_never_changes_the_per_id_total() {
    let v2 = StrategyKey { id: "r".into(), version: Some(2) };
    let v3 = StrategyKey { id: "r".into(), version: Some(3) };
    let without = vec![
        keyed_fill(1, "o1", "X", Side::Buy, "1", "100", Some(v2.clone())),
        keyed_fill(3, "o2", "X", Side::Sell, "1", "180", None),
    ];
    let mut with = vec![keyed_fill(1, "o1", "X", Side::Buy, "1", "100", Some(v2.clone()))];
    with.extend(handover_pair(10, 2, "X", "1", "150", v2, v3));
    with.push(keyed_fill(3, "o2", "X", Side::Sell, "1", "180", None));

    assert_eq!(realized_pnl_by_id(&without), realized_pnl_by_id(&with));
}
```

Add the proptest form of the zero property alongside the existing money proptests:

```rust
proptest! {
    // Money arithmetic must never panic, and a handover at price P followed by
    // a close at P attributes exactly zero to the new version -- for ANY mark.
    #[test]
    fn handover_then_close_at_the_mark_is_always_zero(entry in 1i64..=1000, mark in 1i64..=1000) {
        let v2 = StrategyKey { id: "r".into(), version: Some(2) };
        let v3 = StrategyKey { id: "r".into(), version: Some(3) };
        let mut fills = vec![keyed_fill(1, "o1", "X", Side::Buy, "1", &entry.to_string(), Some(v2.clone()))];
        fills.extend(handover_pair(10, 2, "X", "1", &mark.to_string(), v2, v3.clone()));
        fills.push(keyed_fill(3, "o2", "X", Side::Sell, "1", &mark.to_string(), None));
        prop_assert_eq!(realized_pnl_by_strategy(&fills).get(&v3), Some(&Decimal::ZERO));
    }
}
```

- [ ] **Step 2: Run and confirm they pass**

Run: `cargo test -p core-api --lib fifo`
Expected: PASS with **no engine change** — the whole point of the synthetic-transfer
model is that `fifo` needs no special case. If any of these fail, the bug is in
the test's construction of the pair, not in the engine.

- [ ] **Step 3: Merge handovers into `fetch_metrics`**

In `services/core-api/src/leaderboard.rs`, after the `fill_rows` query:

```rust
    // Handovers replay as synthetic transfer pairs at the mark: one fill
    // consuming the old version's lots, one opening equivalent lots for the new
    // version. They moved no money and touched no broker -- `FillSource::
    // Handover` marks them so nothing that counts trades ever counts them
    // (nothing does today; `num_trades` comes from the backtest report).
    let handover_rows = sqlx::query(
        "SELECT handover_id, instrument_id, from_id, from_version, to_id, to_version, \
                qty, mark_px, ts_ns \
         FROM strategy_handovers ORDER BY ts_ns, handover_id",
    )
    .fetch_all(pool)
    .await?;

    let mut fills: Vec<fifo::Fill> = fills;
    for r in &handover_rows {
        let handover_id: i64 = r.get("handover_id");
        let qty: Decimal = r.get("qty");
        let mark_px: Decimal = r.get("mark_px");
        let ts_ns: i64 = r.get("ts_ns");
        let instrument_id: String = r.get("instrument_id");
        if qty.is_zero() {
            continue;
        }
        // A long position (qty > 0) is consumed by a Sell and reopened by a
        // Buy; a short inverts both. Getting this backwards is exactly the
        // sign error `a_short_handover_attributes_with_the_correct_sign` pins.
        let (close_side, open_side) = if qty > Decimal::ZERO {
            (fifo::Side::Sell, fifo::Side::Buy)
        } else {
            (fifo::Side::Buy, fifo::Side::Sell)
        };
        fills.push(fifo::Fill {
            ts_ns,
            source: fifo::FillSource::Handover(handover_id * 2),
            instrument_id: instrument_id.clone(),
            side: close_side,
            qty: qty.abs(),
            price: mark_px,
            strategy: Some(fifo::StrategyKey {
                id: r.get("from_id"),
                version: r.get::<Option<i32>, _>("from_version"),
            }),
        });
        fills.push(fifo::Fill {
            ts_ns,
            source: fifo::FillSource::Handover(handover_id * 2 + 1),
            instrument_id,
            side: open_side,
            qty: qty.abs(),
            price: mark_px,
            strategy: Some(fifo::StrategyKey {
                id: r.get("to_id"),
                version: Some(r.get::<i32, _>("to_version")),
            }),
        });
    }
```

The `handover_id * 2` / `* 2 + 1` pairing keeps the close sorting before the open
within one handover, deterministically.

- [ ] **Step 4: Run the suite and lint**

Run: `cargo test -p core-api && just lint`
Expected: green, clippy clean.

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/leaderboard.rs services/core-api/src/leaderboard/fifo.rs
git commit -m "feat(core-api): replay handovers as synthetic transfer pairs in the P&L engine"
```

### Task 18: bot-runtime reports its first bar

**Files:**
- Modify: `services/bot-runtime/src/registry_client.rs` (add the write call)
- Modify: `services/bot-runtime/src/driver.rs`
- Modify: `services/bot-runtime/src/main.rs` (thread it in)

**Interfaces:**
- Consumes: `POST /strategies/{id}/running-version` from Task 16.
- Produces: `RegistryClient::report_running_version(&self, id, version, ts_ns, marks) -> Result<(), CoreApiError>`,
  and `run_consumer_loop` gains a `first_bar_report: Option<FirstBarReport>` parameter.

- [ ] **Step 1: Write the failing test**

In `services/bot-runtime/src/driver.rs`'s `mod tests`:

```rust
/// The report fires ONCE, on the first closed bar, carrying that bar's close as
/// the mark and the positions read for that same bar — the same input the spec
/// itself acts on. Not at boot: at boot there is no bar yet, and a live quote
/// would be less reproducible, which matters because the leaderboard replays
/// this number forever.
#[tokio::test]
async fn the_running_version_report_fires_once_on_the_first_bar_with_that_bars_close() {
    let reporter = RecordingReporter::default();
    let mut state = FirstBarReport::new("r".into(), 3);

    on_closed_bar_reporting(&mut state, &reporter, &bar(100), &positions_of("X", "2")).await;
    on_closed_bar_reporting(&mut state, &reporter, &bar(110), &positions_of("X", "2")).await;

    let reports = reporter.reports.lock().unwrap();
    assert_eq!(reports.len(), 1, "exactly one report, on the FIRST bar only");
    assert_eq!(reports[0].version, 3);
    assert_eq!(reports[0].marks[0].2, Decimal::from(100), "the FIRST bar's close");
}

/// A failed report must not stop the bot trading: core-api being briefly
/// unreachable is an accounting gap to retry, not a reason to stop deciding.
#[tokio::test]
async fn a_failed_report_is_retried_on_the_next_bar_and_does_not_halt_trading() {
    let reporter = FailingThenOkReporter::default();
    let mut state = FirstBarReport::new("r".into(), 3);

    on_closed_bar_reporting(&mut state, &reporter, &bar(100), &positions_of("X", "2")).await;
    assert!(!state.is_reported(), "a failed report must not latch");
    on_closed_bar_reporting(&mut state, &reporter, &bar(110), &positions_of("X", "2")).await;
    assert!(state.is_reported());
}
```

- [ ] **Step 2: Run and confirm it fails**

Run: `cargo test -p bot-runtime running_version_report`
Expected: FAIL — `FirstBarReport` does not exist.

- [ ] **Step 3: Implement**

Add to `registry_client.rs`'s trait and `HttpRegistryClient`:

```rust
    /// Report the version this process booted plus what it holds at the first
    /// bar close it saw. core-api decides whether that is a handover — the
    /// restart-≠-handover comparison lives there, in a transaction, so there is
    /// exactly one implementation of the trap and a retry is a no-op.
    async fn report_running_version(
        &self,
        id: &str,
        version: i32,
        ts_ns: i64,
        marks: &[(String, Decimal, Decimal)],
    ) -> Result<(), CoreApiError>;
```

with a body that POSTs `{"version":..,"ts_ns":..,"marks":[{"instrument_id":..,
"qty":"..","mark_px":".."}]}`, every money field `to_string()`'d — decimal
strings on the wire, never JSON numbers.

In `driver.rs`, add the latch and the per-bar hook:

```rust
/// Latches the once-per-process running-version report. Reported only on
/// SUCCESS: a failed report leaves the latch open so the next bar retries it.
/// core-api is idempotent on this, so a duplicate report is harmless while a
/// dropped one silently loses a handover.
pub struct FirstBarReport {
    strategy_id: String,
    version: i32,
    reported: bool,
}

impl FirstBarReport {
    pub fn new(strategy_id: String, version: i32) -> Self {
        Self { strategy_id, version, reported: false }
    }
    pub fn is_reported(&self) -> bool {
        self.reported
    }
}
```

and a function called from `on_closed_bar`, after positions are read and BEFORE
intents are submitted (so the mark is the bar the new version acts on):

```rust
async fn on_closed_bar_reporting<R: RegistryClient>(
    state: &mut FirstBarReport,
    reporter: &R,
    bar: &Bar,
    positions: &[spec_engine::Position],
) {
    if state.reported {
        return;
    }
    let marks: Vec<(String, Decimal, Decimal)> = positions
        .iter()
        .map(|p| (p.symbol.clone(), p.qty, bar.close))
        .collect();
    match reporter
        .report_running_version(&state.strategy_id, state.version, bar.ts_ns, &marks)
        .await
    {
        Ok(()) => state.reported = true,
        Err(e) => {
            tracing::warn!(error = %e, "running-version report failed; retrying next bar");
            metrics::counter!("bot_running_version_report_errors_total").increment(1);
        }
    }
}
```

Thread `Option<&mut FirstBarReport>` and the reporter through `on_closed_bar` and
`run_consumer_loop`; `main.rs` constructs it only in registry mode with a known
version. Add the test doubles (`RecordingReporter`, `FailingThenOkReporter`,
`positions_of`) to the test module.

- [ ] **Step 4: Run everything**

Run: `cargo test --workspace && just lint`
Expected: green, clippy clean, `parity.rs` still passing.

- [ ] **Step 5: Commit**

```bash
git add services/bot-runtime/src
git commit -m "feat(bot-runtime): report the booted version and first-bar marks"
```

### Task 19: Live paper verification of the handover, and close-out

- [ ] **Step 1: Stage a real version flip with an open position**

With the local rig from Task 13: activate v_a, let the bot open a **crypto**
position (fills same-session), confirm the fill at the broker.

- [ ] **Step 2: Prove restart ≠ handover FIRST**

Restart bot-runtime with the pointer UNCHANGED. Then:

```sql
SELECT count(*) FROM strategy_handovers;
```
Expected: **0**. This is the trap; prove it before proving the positive case, so a
handover row appearing later is unambiguous evidence of the flip rather than of
the restart.

- [ ] **Step 3: Flip the pointer and prove the handover**

Activate v_b. The bot exits, restarts, and on its first bar posts the report.
Expected: exactly one `strategy_handovers` row per open position, with
`from_version = v_a`, `to_version = v_b`, a signed `qty` matching the broker, and
`mark_px` equal to that bar's close.

- [ ] **Step 4: Prove the leaderboard row did not move**

Record `GET /leaderboard`'s `realized_pnl` for the strategy before and after the
flip, with no fills in between. Expected: identical — a handover splits a total
between versions, it never changes it.

- [ ] **Step 5: Leave the account flat**

Close everything, cancel everything, verify `0 positions, 0 open orders`, and say
so explicitly.

- [ ] **Step 6: Write the verification record**

Create `docs/verification/2026-08-04-r-bl5-handover.md`. Record what was proven,
and state plainly what was **not**: nothing exposes per-version P&L on any screen,
so the design's "must be labelled attributed" display constraint is not yet
triggered — it becomes a hard gate for whoever first surfaces a per-version figure.

- [ ] **Step 7: Close out the backlog and the plan**

- Mark `R-BL5` FIXED in `docs/BACKLOG.md`, keeping the entry (the file's rule:
  fixed entries are kept, marked FIXED, not deleted). If any part is unfinished,
  **split it** rather than marking the whole thing fixed — a live gap inside an
  entry headed FIXED is exactly how R-BL5 went uncounted in the first place.
- File a new entry for the residue the design names and this work does not close:
  the pointer selects *which version* runs, not *whether the strategy runs at all*.
  A pod that does not exist cannot poll a pointer, so a brand-new approved strategy
  still needs someone to create its deployment.
- File a new entry for the missing operator UI: activation is curl-only today.
- Update `PLAN.md`'s checkboxes.

```bash
git add docs/BACKLOG.md PLAN.md docs/verification/2026-08-04-r-bl5-handover.md
git commit -m "docs: close R-BL5; file the deployment-existence and activation-UI residue"
```

Open the slice-4 PR.

---

## Self-review notes

**Spec coverage.** Design slice 1 → Tasks 1–4 (column, request field,
`StrategyKey`, engine, compatibility property, leaderboard row unchanged). Design
slice 2 → Tasks 14–18 (handover table, the mark as the first bar close, the restart
trap, replay as synthetic pairs, the "must not be counted as trades" property via
`FillSource`). R-BL5 decision 1 → Tasks 5–8 (database pointer, `require_admin` not
`may_write`, approved-only, the service-token-refused test). Decision 2 → Tasks
10–11 (poll and exit, no hot-reload). Decision 3 → Tasks 15–18. Decision 4 →
unchanged by construction (deployment-per-strategy; the exit trick is per-pod with
no coordination).

**Deliberately not in scope**, matching the design's own "Not in scope" plus the
operator's decisions: unrealized P&L; exposing per-version P&L on any screen;
deciding whether a strategy runs at all (filed as residue in Task 19); an
activation UI (filed); flattening on deactivate (decided against — the position
stays open under its broker bracket).

**The two highest-risk points**, both with tests named for them:
`a_restart_at_the_same_version_is_not_a_handover` (silent when wrong, unbounded
inflation of the old version's attributed P&L) and
`the_service_token_may_register_but_may_not_activate` (principle #1 — the LLM
pipeline reaching live execution with no human in the loop).
