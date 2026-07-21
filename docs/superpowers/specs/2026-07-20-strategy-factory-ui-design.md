# Strategy Factory UI (+ promotions read endpoint) — Design

**Status:** approved (autonomous follow-up per user "work autonomously to finish these up").
**Branch:** `followups-strategy-factory-ui` (on `main` — Phase 4 complete).
**Depends on:** `services/core-api` strategy_registry (slice M), the `web/` React app
(Phase 2 slice H). A post-Phase-4 follow-up (the agent-pipeline UI the user asked for).

## Goal

Give the operator a **read-only** view of the strategy factory's output: which
strategies the LLM pipeline authored, their status, and — the interesting part —
**why** each was approved or rejected (the deterministic gate's verdict, violations,
backtest metrics, and any `stated ≠ recomputed` flags). Monitoring only: no
triggering factory runs, no mutations, no live-order surface.

## Non-negotiable constraints (inherited)

- **Money is never a float.** The `spec`/`report` JSON carries decimal **strings**;
  the UI renders them as-is (never `parseFloat`) — matches the existing
  `types.ts` string-money convention.
- **Read-only.** Every new endpoint + every UI action is a GET; no POST/PUT from the
  UI. No new mutation path.
- **Auth unchanged.** The registry GETs sit behind the existing `require_auth`
  session gate (GET is a safe method → session cookie suffices, no CSRF token). The
  new promotions GET mounts in the same protected router. No auth change.
- **Additive-only backend.** One new read endpoint + one new `db.rs` query. No
  schema/migration change (reads the existing `strategy_promotions` table), no proto
  change, no change to any existing endpoint.
- **No new frontend deps.** Uses the existing stack (React 18, MUI v6,
  react-router-dom v6, the `api/client.ts` wrapper, vitest + testing-library).

## Component 1 — backend: promotions read endpoint (`core-api` strategy_registry)

The `strategy_promotions` table (report JSONB + verdict) is written but never
readable. Add the read side:

- **`db.rs`**: `pub async fn list_promotions(pool: &PgPool, id: &str) -> Result<Vec<PromotionRow>, sqlx::Error>`
  — `SELECT promotion_id, id, version, report, verdict, created_at FROM
  strategy_promotions WHERE id = $1 ORDER BY created_at DESC`. New public struct:
  ```rust
  pub struct PromotionRow {
      pub promotion_id: i64, pub id: String, pub version: i32,
      pub report: serde_json::Value,   // the PromotionReport JSONB (gate + backtest)
      pub verdict: Verdict,            // existing enum, serde "Pass"/"Fail"
      pub created_at: DateTime<Utc>,
  }
  ```
- **`http.rs`**: `GET /strategies/{id}/promotions` → `Json(Vec<PromotionRow>)` (empty
  array if none — NOT 404; a strategy may have zero promotion attempts). Mounted on
  the same `strategy_registry::router`, so it inherits `require_auth`.
- **Tests:** a Postgres-gated (`#[ignore]`, `SUBMIT_TEST_URL`) db+http test (mirroring
  the existing registry IT): register → record a Pass and a Fail promotion → `GET
  …/promotions` returns both newest-first with the right verdict + report; unknown id
  → `[]`. Verified against the live `capybara-pg` Postgres.

## Component 2 — web API client + proxy

- **`web/vite.config.ts`**: add `"/strategies": CORE_API` to the dev proxy (mirrors
  `/orders`, `/positions`).
- **`web/src/api/strategies.ts`** (new):
  ```ts
  export type StrategyStatus = "candidate" | "approved" | "rejected" | "retired";
  export interface StrategyRow { id: string; version: number; spec: SpecJson; status: StrategyStatus; created_at: string; }
  export interface PromotionRow { promotion_id: number; id: string; version: number; report: PromotionReportJson; verdict: "Pass" | "Fail"; created_at: string; }
  export function listStrategies(status: StrategyStatus): Promise<StrategyRow[]>;   // GET /strategies?status=
  export function getStrategy(id: string): Promise<StrategyRow[]>;                  // GET /strategies/{id} (all versions)
  export function listPromotions(id: string): Promise<PromotionRow[]>;             // GET /strategies/{id}/promotions
  ```
  All GET (no `csrf`). `SpecJson`/`PromotionReportJson` are permissive typed views
  (see Component 4) — money fields typed `string`.

## Component 3 — screens + routing

- **`web/src/screens/StrategyFactory.tsx`** (route `/factory`, behind `RequireAuth`):
  a status filter (MUI `Tabs` or `ToggleButtonGroup`: Candidate | Approved | Rejected
  | Retired, default Approved) → `listStrategies(status)` on mount + on tab change
  (the `AuthProvider`-style `useEffect` + `active`-flag pattern) → an MUI `Table`
  (`id`, `version`, `status` `Chip`, `created_at`) mirroring `PositionsTable`'s house
  style, each row a `Link` to `/factory/:id`. Loading `CircularProgress`, error
  `Alert`, explicit empty-state row.
- **`web/src/screens/StrategyDetail.tsx`** (route `/factory/:id`): `getStrategy(id)` +
  `listPromotions(id)` on mount. Renders: a header (id, latest status); the **spec**
  (key fields extracted — `spec_version`, `kind`/signal set, universe, risk caps —
  plus a collapsible raw-JSON `<pre>`); and the **promotion history** — per row: the
  `verdict` (green Pass / red Fail `Chip`), the gate **violations** list (each
  violation's kind + stated-vs-recomputed where present — this is the
  "never trust model numbers" surfacing), and the **backtest summary** (sharpe,
  max_drawdown_pct, total_return_pct, num_trades) — all decimal strings rendered
  verbatim. A back link to `/factory`.
- **`web/src/App.tsx`**: add `<Route path="/factory" …>` and `<Route
  path="/factory/:id" …>`, both `RequireAuth`-wrapped.
- **`web/src/screens/Dashboard.tsx`**: add a nav `Button`/`Link` "Strategy Factory" →
  `/factory` in the `AppBar` (and the factory screens get a "← Dashboard" link).

## Component 4 — types

`web/src/api/types.ts` (or inline in `strategies.ts`): permissive typed views of the
opaque JSONB. The `spec` is rendered mostly as raw JSON + a few safely-optional
extracted fields (`spec_version`, `id`, `name?`, `kind?`), so the UI never breaks if
a spec shape evolves. The `report` (PromotionReport) view:
```ts
interface PromotionReportJson {
  spec_id: string; version: number | null;
  backtest: { sharpe: string; max_drawdown_pct: string; total_return_pct: string; num_trades: number };
  // flattened GateReport:
  verdict: "Pass" | "Fail";
  violations: Array<{ kind?: string; metric?: string; stated?: string; recomputed?: string; [k: string]: unknown }>;
  recomputed?: Record<string, unknown>;
  stated?: Record<string, unknown> | null;
}
```
Fields optional/permissive — the UI degrades gracefully (renders what's present),
never throws on an unexpected shape.

## Testing

- **Backend:** the Postgres-gated `#[ignore]` promotions test (Component 1), + the
  full offline gate stays green (fmt + clippy `-D warnings` + `cargo test
  --workspace`); no existing test changes.
- **Frontend (vitest + testing-library, next-to-source `*.test.tsx`):**
  - `StrategyFactory` renders a table row per returned strategy for the selected
    status, shows the empty-state when none, and links each row to `/factory/:id`
    (mock the `api/strategies` module).
  - `StrategyDetail` renders the spec summary + a promotion row per returned
    promotion with the correct verdict chip and the violations/backtest values
    (esp. a Fail with a `stated ≠ recomputed` violation — the load-bearing "surfaces
    why it was rejected" case).
  - `api/strategies` builds the right URLs (`/strategies?status=approved`,
    `/strategies/{id}/promotions`) and passes no CSRF on GET.
  - `npm run typecheck` (tsc) + `npm run build` clean; `npm run test` green.

## File structure

```
services/core-api/src/strategy_registry/
  db.rs      # + list_promotions + PromotionRow
  http.rs    # + GET /strategies/{id}/promotions
  tests (services/core-api/tests/…)   # + promotions read IT (#[ignore])
web/
  vite.config.ts                 # + "/strategies" proxy
  src/
    api/strategies.ts            # NEW — client + types
    screens/StrategyFactory.tsx  # NEW — list by status
    screens/StrategyDetail.tsx   # NEW — spec + promotion history
    App.tsx                      # + /factory, /factory/:id routes
    screens/Dashboard.tsx        # + nav link
    (…).test.tsx                 # NEW — component + api tests
```

## Out of scope

- Triggering factory runs / any mutation from the UI (scheduler owns that).
- Live-updating (WebSocket) factory state — this is a fetch-on-load view; a refresh
  button is enough. (WS factory events are a later refinement.)
- Rendering the full agent transcript / per-agent debate turns — the `Candidate`
  transcript isn't persisted to the registry (only the spec + claims + report are);
  surfacing it would need a transcript store (later).
- Cost/telemetry dashboards (the `/metrics` Prometheus data → Grafana, separate).
- Any change to auth, the order path, or existing endpoints.
