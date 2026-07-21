# Strategy Factory UI Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give the operator a read-only view of the strategy factory's output — a new `GET /strategies/{id}/promotions` core-api endpoint, then a React "Strategy Factory" list + detail screen that reads the registry and surfaces WHY each strategy was approved or rejected (verdict, violations, backtest).

**Architecture:** One additive `db.rs` query (`list_promotions`) + one additive `http.rs` route, both read-only and mounted on the existing `strategy_registry::router` (inherits `require_auth` automatically at the `main.rs` merge point — no auth code changes). On the frontend: one new typed API client module (`api/strategies.ts`), two new screens (`StrategyFactory` list, `StrategyDetail`), wired into the existing `react-router-dom` v6 `Routes` behind the existing `RequireAuth` wrapper, with a nav link added to `Dashboard`'s `AppBar`.

**Tech Stack:** Rust/axum/sqlx (core-api), React 18 + TypeScript + MUI v6 + react-router-dom v6 (web), vitest + testing-library (web tests), Postgres 16 (`capybara-pg` container) for integration tests.

## Global Constraints

- **Money/decimals are strings, everywhere.** Every numeric value inside `spec`/`report` JSONB is a decimal string on the wire (never a JSON number). The UI renders these fields verbatim — never `parseFloat`. (Plain risk-cap numbers like `max_positions`/`max_gross_exposure` ARE real JSON numbers — they come from `f64`/`u32` Rust fields, not `Decimal` — so those alone are typed `number` in TypeScript.)
- **Read-only, additive-only.** Every new endpoint and UI action is a GET. No POST/PUT/mutation path is added. No schema/migration change (`strategy_promotions` already exists). No existing endpoint changes behavior.
- **Auth unchanged.** `GET /strategies/{id}/promotions` mounts on the existing `strategy_registry::router`, which `services/core-api/src/main.rs` already merges into the auth-protected `protected_extra` router. Do not touch `main.rs`, `auth/`, or `require_auth`.
- **No new frontend dependencies.** Use only what's already in `web/package.json` (React 18.3, MUI 6.1, react-router-dom 6.26, vitest, testing-library). Do not edit `package.json`.
- **Permissive/optional types for opaque JSON.** `SpecJson` and `PromotionReportJson` (and `ViolationJson`) have every field optional plus an index signature — the UI must render what's present and never throw on an unfamiliar shape.
- **`ViolationJson` wire shape is externally-tagged, not flat.** `promotion::check::Violation` has no `#[serde(tag = ...)]`, so serde's default struct-variant serialization applies: a single-key object keyed by the Rust variant name, e.g. `{"StatedNeqRecomputed": {"metric": "RiskReward", "stated": "2.5", "recomputed": "1.37", "enforce": true}}` — verified empirically against the real `promotion::check::check` output (see Task 3's design note). Do not model it as a flat `{kind, metric, stated, recomputed}` object.
- **Explicit-path git staging.** Never `git add -A` or `git add .`. Stage the exact files each task touches.
- **Every Rust task ends with:** `cargo fmt --all --check` (core-api files only need to be clean — an unrelated pre-existing drift in `services/agent-runner/src/guardrail.rs` on this branch is out of scope; do not touch it), `cargo clippy --workspace --all-targets -- -D warnings`, and the task's `cargo test` command.
- **Every web task ends with:** `npm --prefix web run typecheck` and the task's `npm --prefix web run test -- <path>` (or the full `npm --prefix web run test` on the final task).
- **Postgres IT tests use the shared `capybara-pg` container, not a disposable one.** `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading`. The promotions tests use a `pool_no_truncate()` helper (no `TRUNCATE`), a `unique_id(prefix)` generator, and per-id `cleanup_id()` — never the file's existing `TRUNCATE`-based `pool()`. **Run `--ignored` tests in these two files with `--test-threads=1`**: the pre-existing `TRUNCATE`-based tests in the same file race a concurrently-running `pool_no_truncate()` test otherwise (this was reproduced directly while verifying this plan — see Task 1).

---

## Task 1: `db.rs` — `Verdict` serde + `PromotionRow` + `list_promotions`, plus the Postgres-gated read IT

**Files:**
- Modify: `services/core-api/src/strategy_registry/db.rs`
- Modify: `services/core-api/tests/strategy_registry_db_it.rs`

**Interfaces:**
- Consumes: existing `db::insert_candidate(pool, id, spec) -> Result<StrategyRow, sqlx::Error>`, `db::record_promotion(pool, id, version, report, verdict) -> Result<StrategyStatus, sqlx::Error>`, existing `Verdict` enum (`Pass`/`Fail`), `Verdict.code() -> i16` (private).
- Produces: `pub fn Verdict::from_code(code: i16) -> Option<Verdict>` (module-private helper, mirrors `StrategyStatus::from_code`); `Verdict` now also implements `serde::Serialize` (bare `"Pass"`/`"Fail"` strings); `pub struct PromotionRow { promotion_id: i64, id: String, version: i32, report: serde_json::Value, verdict: Verdict, created_at: DateTime<Utc> }` (derives `Serialize`); `pub async fn list_promotions(pool: &PgPool, id: &str) -> Result<Vec<PromotionRow>, sqlx::Error>`. Task 2's `http.rs` calls `db::list_promotions` and returns `Vec<PromotionRow>` as JSON.

- [ ] **Step 1: Write the failing unit tests for `Verdict`'s new serde output and code round-trip**

Open `services/core-api/src/strategy_registry/db.rs`. In the `#[cfg(test)] mod tests` block, immediately after the existing `verdict_maps_to_the_matching_status` test, add:

```rust
    /// `PromotionRow::verdict`'s wire format for `GET .../promotions`: a bare
    /// `"Pass"`/`"Fail"` string (unit-variant default), matching
    /// `promotion::check::Verdict`'s own serialization exactly — the web
    /// client's `PromotionRow.verdict: "Pass" | "Fail"` type depends on this.
    #[test]
    fn verdict_serializes_to_bare_pass_fail_strings() {
        assert_eq!(
            serde_json::to_value(Verdict::Pass).unwrap(),
            serde_json::json!("Pass")
        );
        assert_eq!(
            serde_json::to_value(Verdict::Fail).unwrap(),
            serde_json::json!("Fail")
        );
    }

    #[test]
    fn verdict_code_round_trips() {
        assert_eq!(
            Verdict::from_code(Verdict::Pass.code()),
            Some(Verdict::Pass)
        );
        assert_eq!(
            Verdict::from_code(Verdict::Fail.code()),
            Some(Verdict::Fail)
        );
        assert_eq!(Verdict::from_code(9), None);
    }
```

- [ ] **Step 2: Run the tests to confirm they fail to compile**

Run: `cargo test -p core-api --lib verdict_serializes_to_bare_pass_fail_strings`
Expected: FAIL — compile error, `Verdict` has no `from_code` and does not implement `Serialize`.

- [ ] **Step 3: Add `Serialize` to `Verdict` and implement `from_code`**

In the same file, change the `Verdict` enum derive and add `from_code` to its `impl` block:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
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

    /// Decode `strategy_promotions.verdict` (SMALLINT, `CHECK (verdict IN (0,
    /// 1))`) back to `Verdict`. `None` is unreachable in practice — the CHECK
    /// constraint guarantees 0 or 1 — but the read path stays honest about
    /// the boundary rather than assuming the column is always trustworthy.
    fn from_code(code: i16) -> Option<Self> {
        match code {
            0 => Some(Verdict::Pass),
            1 => Some(Verdict::Fail),
            _ => None,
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
```

(Only the derive line and the new `from_code` method are new — `from_report_json` and `to_status` are unchanged, shown for placement context.)

- [ ] **Step 4: Run the tests to confirm they pass**

Run: `cargo test -p core-api --lib verdict_serializes_to_bare_pass_fail_strings verdict_code_round_trips`
Expected: PASS (2 tests).

- [ ] **Step 5: Add `PromotionRow` and `list_promotions`**

In the same file, immediately after `get_by_id` (right before the `#[cfg(test)]` block), add:

```rust
/// A single row from `strategy_promotions`: one promotion attempt's full
/// report (opaque jsonb — core-api never parses beyond `verdict`) plus the
/// decoded verdict and timestamp. Read-only counterpart to `record_promotion`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PromotionRow {
    pub promotion_id: i64,
    pub id: String,
    pub version: i32,
    pub report: serde_json::Value,
    pub verdict: Verdict,
    pub created_at: DateTime<Utc>,
}

fn row_to_promotion(row: sqlx::postgres::PgRow) -> Result<PromotionRow, sqlx::Error> {
    let verdict_code: i16 = row.try_get("verdict")?;
    let verdict = Verdict::from_code(verdict_code).unwrap_or(Verdict::Fail);
    Ok(PromotionRow {
        promotion_id: row.try_get("promotion_id")?,
        id: row.try_get("id")?,
        version: row.try_get("version")?,
        report: row.try_get("report")?,
        verdict,
        created_at: row.try_get("created_at")?,
    })
}

/// Every promotion attempt recorded against `id` (any version), newest
/// first. `Vec::new()` for an id with none — a strategy may have zero
/// promotion attempts, so an empty result is never an error condition.
pub async fn list_promotions(pool: &PgPool, id: &str) -> Result<Vec<PromotionRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT promotion_id, id, version, report, verdict, created_at
         FROM strategy_promotions WHERE id = $1 ORDER BY created_at DESC",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    rows.into_iter().map(row_to_promotion).collect()
}
```

- [ ] **Step 6: Compile-check**

Run: `cargo test -p core-api --lib`
Expected: PASS, 148 tests (146 existing + the 2 new `Verdict` tests from Step 1).

- [ ] **Step 7: Write the Postgres-gated `list_promotions` IT test**

Open `services/core-api/tests/strategy_registry_db_it.rs`. Immediately after the existing `pool()` helper, add the non-truncating helper + id utilities:

```rust
/// Like `pool()` but WITHOUT the table-wide `TRUNCATE` — `SUBMIT_TEST_URL`
/// points at the shared local `capybara-pg` container (not a disposable
/// per-run Postgres), so a promotions test must not wipe rows other tests or
/// manual runs left behind. Callers use `unique_id` + `cleanup_id` instead.
async fn pool_no_truncate() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

/// A strategy id that can't collide with another test or a manual run:
/// `prefix` + current nanosecond timestamp.
fn unique_id(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

/// Deletes only `id`'s own rows (promotions first, for the FK) — never a
/// table-wide `TRUNCATE`.
async fn cleanup_id(pool: &sqlx::PgPool, id: &str) {
    sqlx::query("DELETE FROM strategy_promotions WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM strategies WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}
```

Then, at the end of the file (after the existing `insert_candidate_then_promotions_transition_status_and_a_reregister_bumps_version` test), add:

```rust
/// `list_promotions`: newest-first ordering, the decoded `verdict` matches
/// what was recorded, the full `report` (including a real `violations` entry
/// in serde's externally-tagged wire shape) round-trips through jsonb
/// untouched, and an id with no attempts (or that never existed) is `[]`.
#[tokio::test]
#[ignore]
async fn list_promotions_returns_newest_first_with_correct_verdict_and_report_and_empty_for_unknown_id(
) {
    let pool = pool_no_truncate().await;
    let id = unique_id("it-promotions-list");

    let candidate = db::insert_candidate(
        &pool,
        &id,
        &serde_json::json!({"spec_version": "0.1", "id": id}),
    )
    .await
    .unwrap();
    assert_eq!(candidate.version, 1);

    let pass_report = serde_json::json!({
        "verdict": "Pass",
        "spec_id": id,
        "backtest": {"sharpe": "1.2", "max_drawdown_pct": "5", "total_return_pct": "10", "num_trades": 3},
        "violations": [],
    });
    db::record_promotion(&pool, &id, 1, &pass_report, Verdict::Pass)
        .await
        .unwrap();

    let fail_report = serde_json::json!({
        "verdict": "Fail",
        "spec_id": id,
        "backtest": {"sharpe": "0.1", "max_drawdown_pct": "30", "total_return_pct": "-2", "num_trades": 1},
        "violations": [
            {"StatedNeqRecomputed": {"metric": "RiskReward", "stated": "2.5", "recomputed": "1.37", "enforce": true}}
        ],
    });
    db::record_promotion(&pool, &id, 1, &fail_report, Verdict::Fail)
        .await
        .unwrap();

    let promotions = db::list_promotions(&pool, &id).await.unwrap();
    assert_eq!(promotions.len(), 2);
    assert_eq!(promotions[0].verdict, Verdict::Fail); // newest first
    assert_eq!(
        promotions[0].report["violations"][0]["StatedNeqRecomputed"]["metric"],
        "RiskReward"
    );
    assert_eq!(promotions[1].verdict, Verdict::Pass);

    let none = db::list_promotions(&pool, "definitely-unknown-strategy-id")
        .await
        .unwrap();
    assert!(none.is_empty());

    cleanup_id(&pool, &id).await;
}
```

- [ ] **Step 8: Run the IT test against the live Postgres**

Precondition: the `capybara-pg` container is running (`docker ps --filter name=capybara-pg` shows `Up`). If not, this step is deferred to whenever Postgres is available — it does not block `cargo test -p core-api` (which skips `#[ignore]`d tests by default).

Run: `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading cargo test -p core-api --test strategy_registry_db_it -- --ignored --test-threads=1`
Expected: PASS, 2 tests (`insert_candidate_then_promotions_transition_status_and_a_reregister_bumps_version` + the new `list_promotions_...` test). **Do not omit `--test-threads=1`**: running these two tests concurrently races the pre-existing test's table-wide `TRUNCATE` against the new test's inserts on the shared `capybara-pg` instance and fails intermittently with a foreign-key violation (reproduced directly while writing this plan).

- [ ] **Step 9: Run the task-level gate**

Run, in order:
1. `cargo fmt -p core-api` (formats only the two files this task touched)
2. `cargo fmt --all --check` — expect it to report ONLY the pre-existing, out-of-scope drift in `services/agent-runner/src/guardrail.rs` (confirm via `git status --short services/agent-runner/src/guardrail.rs` showing no changes — that file is untouched by this task) — nothing under `services/core-api/`
3. `cargo clippy -p core-api --all-targets -- -D warnings` — expect clean
4. `cargo test -p core-api --lib` — expect 148 passed

- [ ] **Step 10: Commit**

```bash
git add services/core-api/src/strategy_registry/db.rs services/core-api/tests/strategy_registry_db_it.rs
git commit -m "feat(core-api): list_promotions read query + PromotionRow"
```

---

## Task 2: `http.rs` — `GET /strategies/{id}/promotions` route, plus the Postgres-gated HTTP IT

**Files:**
- Modify: `services/core-api/src/strategy_registry/http.rs`
- Modify: `services/core-api/tests/strategy_registry_http_it.rs`

**Interfaces:**
- Consumes: Task 1's `db::list_promotions(pool, id) -> Result<Vec<PromotionRow>, sqlx::Error>`; existing `router(state: StrategyRegistryState) -> Router`, `err(code, msg) -> Response`.
- Produces: `GET /strategies/{id}/promotions` → `200 Json(Vec<PromotionRow>)`, `[]` (never 404) for an id with zero promotion attempts or an unknown id.

- [ ] **Step 1: Add the route to `router()`**

In `services/core-api/src/strategy_registry/http.rs`, change:

```rust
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
```

to:

```rust
pub fn router(state: StrategyRegistryState) -> Router {
    Router::new()
        .route("/strategies", post(register).get(list))
        .route("/strategies/{id}", get(get_one))
        .route("/strategies/{id}/promotions", get(list_promotions))
        .route(
            "/strategies/{id}/versions/{version}/promotion",
            post(promote),
        )
        .with_state(state)
}
```

- [ ] **Step 2: Add the handler**

In the same file, immediately after `get_one` (right before the `#[cfg(test)]` block), add:

```rust
/// `GET /strategies/{id}/promotions` — every promotion attempt recorded
/// against `id`, newest first. An id with zero attempts (never promoted, or
/// unknown entirely) returns `[]`, NOT 404 — a strategy legitimately has no
/// promotion history until the first promotion attempt runs, and this
/// endpoint answers "what's the history" rather than "does this id exist"
/// (existence is `GET /strategies/{id}`'s job).
async fn list_promotions(
    State(st): State<StrategyRegistryState>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match db::list_promotions(&st.pool, &id).await {
        Ok(rows) => (StatusCode::OK, Json(rows)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, id, "list_promotions failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}
```

- [ ] **Step 3: Compile-check**

Run: `cargo test -p core-api --lib`
Expected: PASS, 148 tests (unchanged from Task 1 — this task adds no unit tests, only wiring + an IT).

- [ ] **Step 4: Write the Postgres-gated HTTP IT tests**

Open `services/core-api/tests/strategy_registry_http_it.rs`. Immediately after the existing `pool()` helper, add:

```rust
/// Like `pool()` but WITHOUT the table-wide `TRUNCATE` — `SUBMIT_TEST_URL`
/// points at the shared local `capybara-pg` container, so the promotions
/// tests below (which run alongside this file's TRUNCATE-based tests) must
/// not wipe rows those tests are mid-use of. Run this file's `--ignored`
/// tests with `--test-threads=1`: a concurrent `TRUNCATE` from another test
/// in this file can otherwise delete a row before a `pool_no_truncate` test
/// reads it back (observed directly while verifying this suite).
async fn pool_no_truncate() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

/// A strategy id that can't collide with another test or a manual run:
/// `prefix` + current nanosecond timestamp.
fn unique_id(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

/// Deletes only `id`'s own rows (promotions first, for the FK) — never a
/// table-wide `TRUNCATE`.
async fn cleanup_id(pool: &sqlx::PgPool, id: &str) {
    sqlx::query("DELETE FROM strategy_promotions WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM strategies WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}
```

Then, at the end of the file (after the existing `register_then_list_then_get_then_promote_full_flow` test), add:

```rust
/// A strategy that was just registered but never promoted has an empty
/// promotion history — `[]`, not 404.
#[tokio::test]
#[ignore]
async fn get_promotions_returns_empty_array_for_a_strategy_with_no_promotion_attempts() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState { pool: pool.clone() });

    let id = unique_id("it-http-promotions-empty");
    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let mut spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    spec["id"] = serde_json::Value::String(id.clone());
    let resp = post_json(&app, "/strategies", spec).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    let resp = get(&app, &format!("/strategies/{id}/promotions")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let rows: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 0);

    cleanup_id(&pool, &id).await;
}

/// A Pass and a Fail promotion both come back through the HTTP surface,
/// newest first, with the real serde-flattened `PromotionReport` wire shape
/// (violations as externally-tagged single-key objects) intact.
#[tokio::test]
#[ignore]
async fn get_promotions_returns_pass_and_fail_rows_newest_first() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState { pool: pool.clone() });

    let id = unique_id("it-http-promotions-full");
    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let mut spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    spec["id"] = serde_json::Value::String(id.clone());
    let resp = post_json(&app, "/strategies", spec).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    let resp = post_json(
        &app,
        &format!("/strategies/{id}/versions/1/promotion"),
        serde_json::json!({"verdict": "Pass", "spec_id": id}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = post_json(
        &app,
        &format!("/strategies/{id}/versions/1/promotion"),
        serde_json::json!({
            "verdict": "Fail",
            "spec_id": id,
            "violations": [
                {"StatedNeqRecomputed": {"metric": "RiskReward", "stated": "2.5", "recomputed": "1.37", "enforce": true}}
            ],
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = get(&app, &format!("/strategies/{id}/promotions")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let rows: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["verdict"], "Fail"); // newest first
    assert_eq!(
        rows[0]["report"]["violations"][0]["StatedNeqRecomputed"]["metric"],
        "RiskReward"
    );
    assert_eq!(rows[1]["verdict"], "Pass");

    cleanup_id(&pool, &id).await;
}

/// An id that was never registered at all is also `[]`, not 404 — mirrors
/// `list_by_status`'s "always answer, filter can be empty" convention rather
/// than `get_by_id`'s "existence check" convention.
#[tokio::test]
#[ignore]
async fn get_promotions_for_an_unknown_id_is_an_empty_array_not_404() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState { pool });

    let resp = get(
        &app,
        "/strategies/definitely-unknown-strategy-id/promotions",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let rows: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 0);
}
```

Note: the empty-history test uses the full `btc-reversion-v1.json` fixture (with a unique overridden `id`), NOT a minimal `{"spec_version", "id"}` literal — `POST /strategies` validates the full spec via `contracts::spec::parse_any` (schema-strict), so a minimal literal 422s. This differs from Task 1's db-level IT, which calls `db::insert_candidate` directly and bypasses HTTP-level schema validation.

- [ ] **Step 5: Run the IT tests against the live Postgres**

Run: `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading cargo test -p core-api --test strategy_registry_http_it -- --ignored --test-threads=1`
Expected: PASS, 7 tests (4 existing + 3 new).

- [ ] **Step 6: Run the task-level gate**

Run, in order:
1. `cargo fmt -p core-api`
2. `cargo fmt --all --check` — expect it to report only the pre-existing `guardrail.rs` drift, nothing under `services/core-api/`
3. `cargo clippy -p core-api --all-targets -- -D warnings` — expect clean
4. `cargo clippy --workspace --all-targets -- -D warnings` — expect clean (confirms no cross-crate regressions)
5. `cargo test -p core-api` — expect all non-`#[ignore]`d tests pass, the ignored ones reported as `ignored`

- [ ] **Step 7: Commit**

```bash
git add services/core-api/src/strategy_registry/http.rs services/core-api/tests/strategy_registry_http_it.rs
git commit -m "feat(core-api): GET /strategies/{id}/promotions read endpoint"
```

---

## Task 3: `web/vite.config.ts` proxy + `web/src/api/strategies.ts` client/types + unit test

**Files:**
- Modify: `web/vite.config.ts`
- Create: `web/src/api/strategies.ts`
- Create: `web/src/api/strategies.test.ts`

**Interfaces:**
- Consumes: `web/src/api/client.ts`'s `request<T>(path, opts?) -> Promise<T>` (GET needs no `opts`).
- Produces: `StrategyStatus`, `SpecJson`, `StrategyRow`, `BacktestSummaryJson`, `ViolationJson`, `PromotionReportJson`, `PromotionRow` types; `violationKind(v: ViolationJson) -> string`; `violationDetail(v: ViolationJson) -> Record<string, unknown>`; `listStrategies(status: StrategyStatus) -> Promise<StrategyRow[]>`; `getStrategy(id: string) -> Promise<StrategyRow[]>`; `listPromotions(id: string) -> Promise<PromotionRow[]>`. Tasks 4 and 5 import all of these from `../api/strategies`.

**Design note — the real `ViolationJson` wire shape.** The design doc sketched `violations: Array<{kind?, metric?, stated?, recomputed?}>`, but `promotion::check::Violation` (`crates/promotion/src/check.rs`) has no `#[serde(tag = ...)]` attribute, so serde's DEFAULT struct-variant serialization applies: an externally-tagged single-key object. Empirically confirmed by running a throwaway probe against the real `check()` function:

```
[
  {
    "StatedNeqRecomputed": {
      "metric": "RiskReward",
      "stated": "2.5",
      "recomputed": "1.37",
      "enforce": true
    }
  }
]
```

So `ViolationJson` is `Record<string, Record<string, unknown> | undefined>`, and reading a violation's kind/detail requires unwrapping that single dynamic key — hence the `violationKind`/`violationDetail` helpers below.

- [ ] **Step 1: Add the `/strategies` proxy entry**

In `web/vite.config.ts`, change the `proxy` object from:

```ts
    proxy: {
      "/auth": CORE_API,
      "/orders": CORE_API,
      "/positions": CORE_API,
      "/ws": { target: GATEWAY, ws: true },
    },
```

to:

```ts
    proxy: {
      "/auth": CORE_API,
      "/orders": CORE_API,
      "/positions": CORE_API,
      "/strategies": CORE_API,
      "/ws": { target: GATEWAY, ws: true },
    },
```

- [ ] **Step 2: Write the failing api test**

Create `web/src/api/strategies.test.ts`:

```ts
import { describe, it, expect, beforeEach, vi } from "vitest";
import {
  listStrategies, getStrategy, listPromotions, violationKind, violationDetail,
  type ViolationJson,
} from "./strategies";
import { setCsrf } from "./csrf";

function ok(body: unknown) {
  return { ok: true, status: 200, json: async () => body, text: async () => JSON.stringify(body) } as Response;
}

describe("strategies api", () => {
  beforeEach(() => { setCsrf(null); vi.restoreAllMocks(); });

  it("listStrategies builds /strategies?status=<s> with no csrf header", async () => {
    const spy = vi.spyOn(globalThis, "fetch").mockResolvedValue(ok([]));
    await listStrategies("approved");
    expect(spy.mock.calls[0][0]).toBe("/strategies?status=approved");
    const init = spy.mock.calls[0][1] as RequestInit;
    expect((init.headers as Record<string, string>)["x-csrf-token"]).toBeUndefined();
  });

  it("getStrategy builds /strategies/{id}, encoding the id", async () => {
    const spy = vi.spyOn(globalThis, "fetch").mockResolvedValue(ok([]));
    await getStrategy("btc reversion/v1");
    expect(spy.mock.calls[0][0]).toBe("/strategies/btc%20reversion%2Fv1");
  });

  it("listPromotions builds /strategies/{id}/promotions", async () => {
    const spy = vi.spyOn(globalThis, "fetch").mockResolvedValue(ok([]));
    await listPromotions("btc-reversion-v1");
    expect(spy.mock.calls[0][0]).toBe("/strategies/btc-reversion-v1/promotions");
  });

  it("violationKind/violationDetail unwrap the externally-tagged wire shape", () => {
    const v: ViolationJson = {
      StatedNeqRecomputed: { metric: "RiskReward", stated: "2.5", recomputed: "1.37", enforce: true },
    };
    expect(violationKind(v)).toBe("StatedNeqRecomputed");
    expect(violationDetail(v)).toMatchObject({ stated: "2.5", recomputed: "1.37" });
  });

  it("violationKind falls back to 'violation' for an empty object", () => {
    expect(violationKind({})).toBe("violation");
    expect(violationDetail({})).toEqual({});
  });
});
```

- [ ] **Step 3: Run the test to confirm it fails**

Run: `npm --prefix web run test -- src/api/strategies.test.ts`
Expected: FAIL — `web/src/api/strategies.ts` does not exist yet.

- [ ] **Step 4: Create `web/src/api/strategies.ts`**

```ts
import { request } from "./client";

export type StrategyStatus = "candidate" | "approved" | "rejected" | "retired";

export interface SpecUniverseJson {
  asset_class?: string;
  symbols?: string[];
  [k: string]: unknown;
}

export interface SpecRiskJson {
  max_positions?: number;
  max_gross_exposure?: number;
  daily_loss_kill_pct?: number;
  max_drawdown_kill_pct?: number;
  venue_deviation_max_bps?: number;
  [k: string]: unknown;
}

export interface SpecSignalJson {
  id?: string;
  type?: string;
  [k: string]: unknown;
}

/**
 * Permissive view of the opaque `spec` JSONB. Every field optional — the UI
 * renders what's present plus the raw JSON, and never throws on an
 * unfamiliar spec shape (v0.1 vs v0.2, or a future spec version).
 */
export interface SpecJson {
  spec_version?: string;
  id?: string;
  name?: string;
  /** Present on v0.2 specs only (internally-tagged `kind`): "signal_based" | "dca". */
  kind?: string;
  universe?: SpecUniverseJson;
  signals?: SpecSignalJson[];
  risk?: SpecRiskJson;
  [k: string]: unknown;
}

export interface StrategyRow {
  id: string;
  version: number;
  spec: SpecJson;
  status: StrategyStatus;
  created_at: string;
}

export interface BacktestSummaryJson {
  sharpe?: string;
  max_drawdown_pct?: string;
  total_return_pct?: string;
  num_trades?: number;
}

/**
 * One gate violation. The wire shape is serde's default EXTERNALLY-TAGGED
 * struct-variant representation: a single-key object keyed by the Rust
 * variant name (e.g. `"StatedNeqRecomputed"`), value the variant's own
 * fields (`metric`, `stated`, `recomputed`, `enforce`, …) — never a flat
 * `{kind, metric, ...}` object. Money/decimal fields inside are strings.
 * Verified directly against `promotion::check::Violation`'s real
 * serialization (see `docs/superpowers/plans/2026-07-20-strategy-factory-ui.md`).
 */
export type ViolationJson = Record<string, Record<string, unknown> | undefined>;

/** The single (and only) key of an externally-tagged `ViolationJson` object. */
export function violationKind(v: ViolationJson): string {
  return Object.keys(v)[0] ?? "violation";
}

/** The variant's own fields — `{}` for a shape with no matching key. */
export function violationDetail(v: ViolationJson): Record<string, unknown> {
  return v[violationKind(v)] ?? {};
}

export interface PromotionReportJson {
  spec_id?: string;
  version?: number | null;
  backtest?: BacktestSummaryJson;
  verdict?: "Pass" | "Fail";
  violations?: ViolationJson[];
  recomputed?: Record<string, unknown>;
  stated?: Record<string, unknown> | null;
  [k: string]: unknown;
}

export interface PromotionRow {
  promotion_id: number;
  id: string;
  version: number;
  report: PromotionReportJson;
  verdict: "Pass" | "Fail";
  created_at: string;
}

export function listStrategies(status: StrategyStatus): Promise<StrategyRow[]> {
  return request<StrategyRow[]>(`/strategies?status=${encodeURIComponent(status)}`);
}

export function getStrategy(id: string): Promise<StrategyRow[]> {
  return request<StrategyRow[]>(`/strategies/${encodeURIComponent(id)}`);
}

export function listPromotions(id: string): Promise<PromotionRow[]> {
  return request<PromotionRow[]>(`/strategies/${encodeURIComponent(id)}/promotions`);
}
```

- [ ] **Step 5: Run the test to confirm it passes**

Run: `npm --prefix web run test -- src/api/strategies.test.ts`
Expected: PASS, 5 tests.

- [ ] **Step 6: Run the task-level gate**

Run: `npm --prefix web run typecheck` — expect clean.
Run: `npm --prefix web run test -- src/api/strategies.test.ts` — expect 5 passed.

- [ ] **Step 7: Commit**

```bash
git add web/vite.config.ts web/src/api/strategies.ts web/src/api/strategies.test.ts
git commit -m "feat(web): strategies API client — listStrategies/getStrategy/listPromotions"
```

---

## Task 4: `StrategyFactory` list screen + test

**Files:**
- Create: `web/src/screens/StrategyFactory.tsx`
- Create: `web/src/screens/StrategyFactory.test.tsx`

**Interfaces:**
- Consumes: Task 3's `listStrategies(status) -> Promise<StrategyRow[]>`, `StrategyRow`, `StrategyStatus` from `../api/strategies`; `ApiError` from `../api/client`.
- Produces: `export function StrategyFactory(): JSX.Element` — a status-filtered table, each row linking to `/factory/:id`. Task 6 routes `/factory` to this component.

- [ ] **Step 1: Write the failing test**

Create `web/src/screens/StrategyFactory.test.tsx`:

```tsx
import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { StrategyFactory } from "./StrategyFactory";
import * as strategiesApi from "../api/strategies";
import type { StrategyRow } from "../api/strategies";

function renderFactory() {
  return render(<MemoryRouter><StrategyFactory /></MemoryRouter>);
}

describe("StrategyFactory", () => {
  beforeEach(() => vi.restoreAllMocks());

  it("renders a table row per strategy at the selected status, linking to /factory/:id", async () => {
    const rows: StrategyRow[] = [
      { id: "btc-reversion-v1", version: 2, spec: { spec_version: "0.1" }, status: "approved", created_at: "2026-07-18T00:00:00Z" },
    ];
    vi.spyOn(strategiesApi, "listStrategies").mockResolvedValue(rows);

    renderFactory();

    await waitFor(() => expect(screen.getByText("btc-reversion-v1")).toBeInTheDocument());
    expect(screen.getByRole("link", { name: "btc-reversion-v1" })).toHaveAttribute(
      "href", "/factory/btc-reversion-v1",
    );
    expect(strategiesApi.listStrategies).toHaveBeenCalledWith("approved");
  });

  it("shows the empty-state row when no strategies match the status", async () => {
    vi.spyOn(strategiesApi, "listStrategies").mockResolvedValue([]);

    renderFactory();

    await waitFor(() => expect(screen.getByText("No strategies at this status.")).toBeInTheDocument());
  });
});
```

- [ ] **Step 2: Run the test to confirm it fails**

Run: `npm --prefix web run test -- src/screens/StrategyFactory.test.tsx`
Expected: FAIL — `web/src/screens/StrategyFactory.tsx` does not exist yet.

- [ ] **Step 3: Create `web/src/screens/StrategyFactory.tsx`**

```tsx
import { useEffect, useState } from "react";
import { Link as RouterLink } from "react-router-dom";
import {
  AppBar, Toolbar, Typography, Container, Paper, Tabs, Tab, Table, TableBody,
  TableCell, TableHead, TableRow, Chip, CircularProgress, Alert, Box, Link,
} from "@mui/material";
import { listStrategies, type StrategyRow, type StrategyStatus } from "../api/strategies";
import { ApiError } from "../api/client";

const STATUSES: StrategyStatus[] = ["candidate", "approved", "rejected", "retired"];
const STATUS_LABELS: Record<StrategyStatus, string> = {
  candidate: "Candidate", approved: "Approved", rejected: "Rejected", retired: "Retired",
};

function describeError(e: unknown): string {
  if (e instanceof ApiError) return e.code ? `Failed: ${e.code}` : `Error ${e.status}`;
  return "Failed to load strategies.";
}

export function StrategyFactory() {
  const [status, setStatus] = useState<StrategyStatus>("approved");
  const [rows, setRows] = useState<StrategyRow[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    setLoading(true);
    setError(null);
    listStrategies(status)
      .then((r) => { if (active) setRows(r); })
      .catch((e) => { if (active) setError(describeError(e)); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [status]);

  return (
    <>
      <AppBar position="static">
        <Toolbar>
          <Typography variant="h6" sx={{ flexGrow: 1 }}>Strategy Factory</Typography>
          <Link component={RouterLink} to="/" color="inherit" underline="hover">← Dashboard</Link>
        </Toolbar>
      </AppBar>
      <Container maxWidth="lg" sx={{ mt: 3 }}>
        <Paper sx={{ p: 2 }}>
          <Tabs
            value={status}
            onChange={(_, v: StrategyStatus) => setStatus(v)}
            sx={{ mb: 2 }}
          >
            {STATUSES.map((s) => <Tab key={s} value={s} label={STATUS_LABELS[s]} />)}
          </Tabs>
          {loading ? (
            <Box sx={{ display: "flex", justifyContent: "center", py: 4 }}><CircularProgress /></Box>
          ) : error ? (
            <Alert severity="error">{error}</Alert>
          ) : (
            <Table size="small">
              <TableHead>
                <TableRow>
                  <TableCell>ID</TableCell>
                  <TableCell align="right">Version</TableCell>
                  <TableCell>Status</TableCell>
                  <TableCell>Created</TableCell>
                </TableRow>
              </TableHead>
              <TableBody>
                {rows.length === 0 ? (
                  <TableRow><TableCell colSpan={4}>No strategies at this status.</TableCell></TableRow>
                ) : rows.map((r) => (
                  <TableRow key={`${r.id}:${r.version}`} hover>
                    <TableCell>
                      <Link component={RouterLink} to={`/factory/${encodeURIComponent(r.id)}`}>{r.id}</Link>
                    </TableCell>
                    <TableCell align="right">{r.version}</TableCell>
                    <TableCell><Chip size="small" label={r.status} /></TableCell>
                    <TableCell>{r.created_at}</TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          )}
        </Paper>
      </Container>
    </>
  );
}
```

- [ ] **Step 4: Run the test to confirm it passes**

Run: `npm --prefix web run test -- src/screens/StrategyFactory.test.tsx`
Expected: PASS, 2 tests.

- [ ] **Step 5: Run the task-level gate**

Run: `npm --prefix web run typecheck` — expect clean.
Run: `npm --prefix web run test -- src/screens/StrategyFactory.test.tsx` — expect 2 passed.

- [ ] **Step 6: Commit**

```bash
git add web/src/screens/StrategyFactory.tsx web/src/screens/StrategyFactory.test.tsx
git commit -m "feat(web): StrategyFactory list screen"
```

---

## Task 5: `StrategyDetail` screen + test

**Files:**
- Create: `web/src/screens/StrategyDetail.tsx`
- Create: `web/src/screens/StrategyDetail.test.tsx`

**Interfaces:**
- Consumes: Task 3's `getStrategy(id) -> Promise<StrategyRow[]>`, `listPromotions(id) -> Promise<PromotionRow[]>`, `violationKind`, `violationDetail`, `StrategyRow`, `PromotionRow`, `ViolationJson` from `../api/strategies`; `ApiError` from `../api/client`; `useParams` from `react-router-dom`.
- Produces: `export function StrategyDetail(): JSX.Element`. Task 6 routes `/factory/:id` to this component.

- [ ] **Step 1: Write the failing test**

Create `web/src/screens/StrategyDetail.test.tsx`:

```tsx
import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter, Routes, Route } from "react-router-dom";
import { StrategyDetail } from "./StrategyDetail";
import * as strategiesApi from "../api/strategies";
import type { StrategyRow, PromotionRow } from "../api/strategies";

function renderDetail(id: string) {
  return render(
    <MemoryRouter initialEntries={[`/factory/${id}`]}>
      <Routes>
        <Route path="/factory/:id" element={<StrategyDetail />} />
      </Routes>
    </MemoryRouter>,
  );
}

describe("StrategyDetail", () => {
  beforeEach(() => vi.restoreAllMocks());

  it("renders the spec summary and a Fail promotion's verdict, violations, and backtest", async () => {
    const versions: StrategyRow[] = [{
      id: "btc-reversion-v1", version: 1, status: "rejected", created_at: "2026-07-18T00:00:00Z",
      spec: {
        spec_version: "0.1", id: "btc-reversion-v1", name: "BTC mean reversion",
        universe: { asset_class: "crypto", symbols: ["BTC-USD.X", "ETH-USD.X"] },
        risk: { max_positions: 2, max_gross_exposure: 0.5, daily_loss_kill_pct: 2, max_drawdown_kill_pct: 8 },
      },
    }];
    const promotions: PromotionRow[] = [{
      promotion_id: 1, id: "btc-reversion-v1", version: 1, verdict: "Fail", created_at: "2026-07-19T00:00:00Z",
      report: {
        spec_id: "btc-reversion-v1", version: 1, verdict: "Fail",
        backtest: { sharpe: "0.10", max_drawdown_pct: "30", total_return_pct: "-2.5", num_trades: 1 },
        violations: [
          { StatedNeqRecomputed: { metric: "RiskReward", stated: "2.5", recomputed: "1.37", enforce: true } },
        ],
      },
    }];
    vi.spyOn(strategiesApi, "getStrategy").mockResolvedValue(versions);
    vi.spyOn(strategiesApi, "listPromotions").mockResolvedValue(promotions);

    renderDetail("btc-reversion-v1");

    await waitFor(() => expect(screen.getByText(/spec_version=0.1/)).toBeInTheDocument());
    expect(screen.getByText(/BTC-USD.X, ETH-USD.X/)).toBeInTheDocument();
    expect(screen.getByText("Fail")).toBeInTheDocument(); // verdict chip
    expect(screen.getByText(/StatedNeqRecomputed/)).toBeInTheDocument();
    expect(screen.getByText(/stated=2.5\s+recomputed=1.37/)).toBeInTheDocument();
    expect(screen.getByText(/sharpe=0.10/)).toBeInTheDocument();
  });

  it("shows 'no promotion attempts yet' when the promotion list is empty", async () => {
    const versions: StrategyRow[] = [{
      id: "new-strategy", version: 1, status: "candidate", created_at: "2026-07-20T00:00:00Z",
      spec: { spec_version: "0.1", id: "new-strategy" },
    }];
    vi.spyOn(strategiesApi, "getStrategy").mockResolvedValue(versions);
    vi.spyOn(strategiesApi, "listPromotions").mockResolvedValue([]);

    renderDetail("new-strategy");

    await waitFor(() => expect(screen.getByText("No promotion attempts yet.")).toBeInTheDocument());
  });
});
```

- [ ] **Step 2: Run the test to confirm it fails**

Run: `npm --prefix web run test -- src/screens/StrategyDetail.test.tsx`
Expected: FAIL — `web/src/screens/StrategyDetail.tsx` does not exist yet.

- [ ] **Step 3: Create `web/src/screens/StrategyDetail.tsx`**

```tsx
import { useEffect, useState } from "react";
import { useParams, Link as RouterLink } from "react-router-dom";
import {
  AppBar, Toolbar, Typography, Container, Paper, Chip, CircularProgress, Alert, Box, Link,
  Divider, List, ListItem, ListItemText,
} from "@mui/material";
import {
  getStrategy, listPromotions, violationKind, violationDetail,
  type StrategyRow, type PromotionRow, type ViolationJson,
} from "../api/strategies";
import { ApiError } from "../api/client";

function describeError(e: unknown): string {
  if (e instanceof ApiError) return e.code ? `Failed: ${e.code}` : `Error ${e.status}`;
  return "Failed to load strategy.";
}

function asString(v: unknown): string | undefined {
  return typeof v === "string" ? v : undefined;
}

function ViolationItem({ v }: { v: ViolationJson }) {
  const kind = violationKind(v);
  const detail = violationDetail(v);
  const metric = asString(detail.metric);
  const stated = asString(detail.stated);
  const recomputed = detail.recomputed === null ? "none" : asString(detail.recomputed);
  const hasComparison = stated !== undefined || recomputed !== undefined;
  return (
    <ListItem disableGutters>
      <ListItemText
        primary={metric ? `${kind} — ${metric}` : kind}
        secondary={hasComparison ? `stated=${stated ?? "—"}  recomputed=${recomputed ?? "—"}` : undefined}
      />
    </ListItem>
  );
}

function PromotionEntry({ p }: { p: PromotionRow }) {
  const bt = p.report.backtest;
  const violations = p.report.violations ?? [];
  return (
    <Box sx={{ mb: 2 }}>
      <Box sx={{ display: "flex", alignItems: "center", gap: 1, mb: 1 }}>
        <Chip size="small" label={p.verdict} color={p.verdict === "Pass" ? "success" : "error"} />
        <Typography variant="body2" color="text.secondary">{p.created_at}</Typography>
      </Box>
      {bt && (
        <Typography variant="body2">
          sharpe={bt.sharpe ?? "—"} · max_drawdown_pct={bt.max_drawdown_pct ?? "—"} ·{" "}
          total_return_pct={bt.total_return_pct ?? "—"} · num_trades={bt.num_trades ?? "—"}
        </Typography>
      )}
      {violations.length > 0 && (
        <List dense disablePadding>
          {violations.map((v, i) => <ViolationItem key={i} v={v} />)}
        </List>
      )}
    </Box>
  );
}

export function StrategyDetail() {
  const { id = "" } = useParams<{ id: string }>();
  const [versions, setVersions] = useState<StrategyRow[]>([]);
  const [promotions, setPromotions] = useState<PromotionRow[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    setLoading(true);
    setError(null);
    Promise.all([getStrategy(id), listPromotions(id)])
      .then(([v, p]) => { if (active) { setVersions(v); setPromotions(p); } })
      .catch((e) => { if (active) setError(describeError(e)); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [id]);

  const latest = versions[0];
  const spec = latest?.spec;

  return (
    <>
      <AppBar position="static">
        <Toolbar>
          <Typography variant="h6" sx={{ flexGrow: 1 }}>{id}</Typography>
          {latest && <Chip size="small" label={latest.status} sx={{ mr: 2 }} />}
          <Link component={RouterLink} to="/factory" color="inherit" underline="hover" sx={{ mr: 2 }}>
            ← Strategy Factory
          </Link>
          <Link component={RouterLink} to="/" color="inherit" underline="hover">Dashboard</Link>
        </Toolbar>
      </AppBar>
      <Container maxWidth="lg" sx={{ mt: 3 }}>
        {loading ? (
          <Box sx={{ display: "flex", justifyContent: "center", py: 4 }}><CircularProgress /></Box>
        ) : error ? (
          <Alert severity="error">{error}</Alert>
        ) : (
          <>
            <Paper sx={{ p: 2, mb: 2 }}>
              <Typography variant="h6" gutterBottom>Spec</Typography>
              {spec ? (
                <>
                  <Typography variant="body2">
                    spec_version={spec.spec_version ?? "—"}
                    {spec.kind ? ` · kind=${spec.kind}` : ""}
                    {spec.name ? ` · ${spec.name}` : ""}
                  </Typography>
                  {spec.universe && (
                    <Typography variant="body2">
                      universe: {spec.universe.asset_class ?? "—"} — {(spec.universe.symbols ?? []).join(", ")}
                    </Typography>
                  )}
                  {spec.risk && (
                    <Typography variant="body2">
                      risk: max_positions={spec.risk.max_positions ?? "—"} max_gross_exposure=
                      {spec.risk.max_gross_exposure ?? "—"} daily_loss_kill_pct=
                      {spec.risk.daily_loss_kill_pct ?? "—"} max_drawdown_kill_pct=
                      {spec.risk.max_drawdown_kill_pct ?? "—"}
                    </Typography>
                  )}
                  <details>
                    <summary>Raw spec JSON</summary>
                    <pre>{JSON.stringify(spec, null, 2)}</pre>
                  </details>
                </>
              ) : (
                <Typography variant="body2">No versions found.</Typography>
              )}
            </Paper>
            <Paper sx={{ p: 2 }}>
              <Typography variant="h6" gutterBottom>Promotion history</Typography>
              {promotions.length === 0 ? (
                <Typography variant="body2">No promotion attempts yet.</Typography>
              ) : (
                promotions.map((p, i) => (
                  <Box key={p.promotion_id}>
                    <PromotionEntry p={p} />
                    {i < promotions.length - 1 && <Divider sx={{ mb: 2 }} />}
                  </Box>
                ))
              )}
            </Paper>
          </>
        )}
      </Container>
    </>
  );
}
```

- [ ] **Step 4: Run the test to confirm it passes**

Run: `npm --prefix web run test -- src/screens/StrategyDetail.test.tsx`
Expected: PASS, 2 tests.

- [ ] **Step 5: Run the task-level gate**

Run: `npm --prefix web run typecheck` — expect clean.
Run: `npm --prefix web run test -- src/screens/StrategyDetail.test.tsx` — expect 2 passed.

- [ ] **Step 6: Commit**

```bash
git add web/src/screens/StrategyDetail.tsx web/src/screens/StrategyDetail.test.tsx
git commit -m "feat(web): StrategyDetail screen — spec summary + promotion history"
```

---

## Task 6: Wire up routes + Dashboard nav link

**Files:**
- Modify: `web/src/App.tsx`
- Modify: `web/src/screens/Dashboard.tsx`

**Interfaces:**
- Consumes: Task 4's `StrategyFactory`, Task 5's `StrategyDetail`, existing `RequireAuth`.
- Produces: `/factory` and `/factory/:id` routes reachable from the app, and a "Strategy Factory" nav link on the Dashboard `AppBar`.

- [ ] **Step 1: Add the routes to `App.tsx`**

In `web/src/App.tsx`, change:

```tsx
import { Routes, Route } from "react-router-dom";
import { Login } from "./screens/Login";
import { SetupWizard } from "./screens/SetupWizard";
import { Dashboard } from "./screens/Dashboard";
import { RequireAuth } from "./auth/RequireAuth";

export function App() {
  return (
    <Routes>
      <Route path="/setup" element={<SetupWizard />} />
      <Route path="/login" element={<Login />} />
      <Route path="/" element={<RequireAuth><Dashboard /></RequireAuth>} />
    </Routes>
  );
}
```

to:

```tsx
import { Routes, Route } from "react-router-dom";
import { Login } from "./screens/Login";
import { SetupWizard } from "./screens/SetupWizard";
import { Dashboard } from "./screens/Dashboard";
import { StrategyFactory } from "./screens/StrategyFactory";
import { StrategyDetail } from "./screens/StrategyDetail";
import { RequireAuth } from "./auth/RequireAuth";

export function App() {
  return (
    <Routes>
      <Route path="/setup" element={<SetupWizard />} />
      <Route path="/login" element={<Login />} />
      <Route path="/" element={<RequireAuth><Dashboard /></RequireAuth>} />
      <Route path="/factory" element={<RequireAuth><StrategyFactory /></RequireAuth>} />
      <Route path="/factory/:id" element={<RequireAuth><StrategyDetail /></RequireAuth>} />
    </Routes>
  );
}
```

- [ ] **Step 2: Add the nav link to `Dashboard.tsx`**

In `web/src/screens/Dashboard.tsx`, add the router import (right after the `useState` import):

```tsx
import { useState } from "react";
import { Link as RouterLink } from "react-router-dom";
import {
  AppBar, Toolbar, Typography, Button, Container, Grid, Paper, Chip, Snackbar, Alert,
} from "@mui/material";
```

Then, in the `AppBar`'s `Toolbar`, change:

```tsx
          <Typography variant="body2" sx={{ mr: 2 }}>{user?.username} ({user?.role})</Typography>
          <Button color="inherit" onClick={signOut}>Logout</Button>
```

to:

```tsx
          <Button color="inherit" component={RouterLink} to="/factory" sx={{ mr: 1 }}>Strategy Factory</Button>
          <Typography variant="body2" sx={{ mr: 2 }}>{user?.username} ({user?.role})</Typography>
          <Button color="inherit" onClick={signOut}>Logout</Button>
```

- [ ] **Step 3: Run the existing Dashboard test to confirm the nav-link addition doesn't break it**

Run: `npm --prefix web run test -- src/screens/Dashboard.test.tsx`
Expected: PASS, 1 test (the pre-existing `shows the panels and submits an order via placeOrder` test — it doesn't assert on the new button, so it should be unaffected by the addition).

- [ ] **Step 4: Run the task-level gate**

Run: `npm --prefix web run typecheck` — expect clean.
Run: `npm --prefix web run build` — expect a clean production build.
Run: `npm --prefix web run test -- src/screens/Dashboard.test.tsx src/screens/StrategyFactory.test.tsx src/screens/StrategyDetail.test.tsx` — expect all passed.

- [ ] **Step 5: Commit**

```bash
git add web/src/App.tsx web/src/screens/Dashboard.tsx
git commit -m "feat(web): wire /factory routes + Dashboard nav link"
```

---

## Task 7: Full gate — backend + frontend, including the live-Postgres IT suite

**Files:** none (verification only).

**Interfaces:** none — this task runs every check across everything Tasks 1–6 touched, as a final confirmation nothing drifted between task-level gates.

- [ ] **Step 1: Full backend gate**

Run, in order:
1. `cargo fmt --all --check` — expect it to report ONLY the pre-existing `services/agent-runner/src/guardrail.rs` drift (confirm with `git status --short services/agent-runner/` showing no changes from this plan's work) — nothing under `services/core-api/`.
2. `cargo clippy --workspace --all-targets -- -D warnings` — expect clean.
3. `cargo test -p core-api` — expect all non-ignored tests pass (148 lib tests), ignored tests reported as `ignored`, not run.
4. `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading cargo test -p core-api --test strategy_registry_db_it -- --ignored --test-threads=1` — expect 2 passed.
5. `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading cargo test -p core-api --test strategy_registry_http_it -- --ignored --test-threads=1` — expect 7 passed.

- [ ] **Step 2: Full frontend gate**

Run, in order:
1. `npm --prefix web install` — only if `node_modules` is missing or `package-lock.json` changed (it hasn't: no new dependencies were added by this plan).
2. `npm --prefix web run typecheck` — expect clean.
3. `npm --prefix web run build` — expect a clean production build.
4. `npm --prefix web run test` — expect all test files pass (14 files / 38 tests as of this plan's authoring — the exact count will be 14/38 if run immediately after Task 6 with no other branch changes).

- [ ] **Step 3: Confirm the working tree matches expectations**

Run: `git status --short`
Expected: clean (everything from Tasks 1–6 was already committed at the end of each task).

- [ ] **Step 4: Push / open PR (only if the user asks)**

This step is intentionally NOT auto-run — per repo convention (`CLAUDE.md`: "one small PR per PLAN.md task"), stop here and let the user decide whether to push / open a PR for this branch (`followups-strategy-factory-ui`).

---

## Self-Review

**Spec coverage** — every section of `docs/superpowers/specs/2026-07-20-strategy-factory-ui-design.md` maps to a task:
- Component 1 (backend promotions read endpoint + `PromotionRow` + Postgres IT) → Tasks 1–2.
- Component 2 (web API client + proxy) → Task 3.
- Component 3 (screens + routing: `StrategyFactory`, `StrategyDetail`, `App.tsx`, `Dashboard.tsx` nav) → Tasks 4–6.
- Component 4 (permissive types) → folded into Task 3 (`SpecJson`, `PromotionReportJson`, `ViolationJson`).
- Testing section's four bullets (list-renders-rows/empty-state/links, detail-renders-verdict+violations+backtest, api URL-building+no-CSRF, typecheck+build+test) → Tasks 3, 4, 5, 7 respectively.
- "Out of scope" bullets (no factory-run triggers, no live WS updates, no transcript rendering, no cost dashboards, no auth changes) — none of the 7 tasks add any of these; confirmed by re-reading Tasks 1–6 against that list.

**Placeholder scan** — no "TBD"/"implement later"/hand-wave steps; every step above contains complete, runnable code exactly as verified in the workspace (see "Verification" below) — none of it is speculative.

**Type consistency** — verified names/signatures used consistently across tasks:
- `PromotionRow` (Rust, Task 1) and `PromotionRow` (TS, Task 3) both use `promotion_id`/`id`/`version`/`report`/`verdict`/`created_at`.
- `db::list_promotions` (Task 1) is the only function `http::list_promotions` (Task 2) calls.
- `listStrategies`/`getStrategy`/`listPromotions` (Task 3) are the only functions Tasks 4–5 import from `api/strategies`.
- `violationKind`/`violationDetail` (Task 3) are the only accessors Task 5's `ViolationItem` uses to read a `ViolationJson`.
- `StrategyFactory`/`StrategyDetail` (Tasks 4–5) are the exact component names Task 6's `App.tsx` imports and routes.

## Verification

This plan's code was written into the workspace and fully exercised before being transcribed into this document, then reverted (clean `git status` afterward — only this plan file remains, untracked):

- **Backend:** `cargo test -p core-api --lib` → **148 passed**. `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading cargo test -p core-api --test strategy_registry_db_it -- --ignored --test-threads=1` → **2 passed** (against the live `capybara-pg` container). `SUBMIT_TEST_URL=... cargo test -p core-api --test strategy_registry_http_it -- --ignored --test-threads=1` → **7 passed**. `cargo fmt -p core-api` → clean (only the two touched files reformatted). `cargo clippy -p core-api --all-targets -- -D warnings` → clean. `cargo clippy --workspace --all-targets -- -D warnings` → clean.
- **Frontend:** `npm --prefix web run typecheck` → clean. `npm --prefix web run build` → clean production build (943 modules). `npm --prefix web run test` → **38 passed across 14 files** (including the pre-existing `Dashboard.test.tsx`, confirming the nav-link addition didn't regress it).
- **Reverted:** `git checkout -- services/core-api web && git clean -fd web/src services/core-api` → working tree clean (`git status` reports "nothing to commit, working tree clean").

## Spec ambiguities resolved during verification

1. **`ViolationJson`'s wire shape.** The design doc sketched a flat `{kind?, metric?, stated?, recomputed?}` object. Empirically confirmed (via a throwaway probe against the real `promotion::check::check()`, reverted afterward) that `promotion::check::Violation`'s actual serialization is serde's default externally-tagged struct-variant form: a single-key object keyed by the Rust variant name. Resolved by modeling `ViolationJson` as `Record<string, Record<string, unknown> | undefined>` with `violationKind`/`violationDetail` helpers, rather than the design's flat shape — this is what actually renders the "stated ≠ recomputed" case correctly.
2. **Table-wide `TRUNCATE` vs. the shared `capybara-pg` container.** The two existing IT test files' `pool()` helper does `TRUNCATE strategy_promotions, strategies` on every call — fine for a disposable per-run Postgres, unsafe for the shared local `capybara-pg` container this plan verifies against. Resolved with a second `pool_no_truncate()` helper (no `TRUNCATE`) plus `unique_id`/`cleanup_id`, used only by the new promotions tests; the pre-existing tests and their `pool()` helper are untouched.
3. **Parallel `--ignored` test execution races the `TRUNCATE`.** Discovered directly while verifying: running a file's `--ignored` tests with the default thread pool let a pre-existing `TRUNCATE`-based test delete a row a new `pool_no_truncate()`-based test was mid-use of, surfacing as an intermittent foreign-key violation. Resolved by documenting `--test-threads=1` as required for both IT files' `--ignored` runs (Tasks 1, 2, and 7).
4. **`POST /strategies` requires a schema-valid spec.** The Task 2 HTTP IT initially used a minimal `{"spec_version", "id"}` literal (matching Task 1's db-level IT, which bypasses HTTP validation via direct `db::insert_candidate` calls) and got 422s. Resolved by using the full `btc-reversion-v1.json` fixture with an overridden `id`, matching the existing HTTP IT tests' own pattern.
5. **Pre-existing `cargo fmt` drift outside this plan's scope.** `services/agent-runner/src/guardrail.rs` fails `cargo fmt --all --check` on this branch already (confirmed via `git status` showing it untouched by this work). Documented as out-of-scope in Global Constraints and each backend task's gate step, rather than silently reformatting an unrelated file.
