# SP4 — Strategy Factory UI (Dioxus) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Port the React strategy-factory surface to the Dioxus app: a `/factory` list filtered by lifecycle status, and a `/factory/:id` detail screen showing the spec, version history, and every promotion attempt with its verdict and violations.

**Architecture:** One pure WASM-safe module (`services/web-ui/src/factory/`) for the wire types and the two decoding rules that are easy to get wrong, three `#[server]` GET proxies, and two screens. **No backend change.**

**Scope: strict React parity**, chosen deliberately after the alternatives were put and declined. Two known consequences are filed rather than designed around — see "What parity costs" below.

**Tech Stack:** Rust, Dioxus 0.7.9 fullstack (SSR + hydrate), Tailwind v4.

**Base:** `main` @ `0bbbf84`. Branch: `sp4-strategy-factory` (already created, one commit).

**Source of requirements:** the React implementation — `web/src/screens/StrategyFactory.tsx`, `web/src/screens/StrategyDetail.tsx`, `web/src/api/strategies.ts`, `web/src/App.tsx` — plus the phase-4 design `docs/superpowers/specs/2026-07-20-strategy-factory-ui-design.md` for the decisions behind it. Read the React source; it *is* the spec.

---

## The endpoints, verified against `0bbbf84`

All three live in `services/core-api/src/strategy_registry/http.rs`, mounted on the protected router behind `require_auth`. **All are GET. This branch adds no mutation.**

| Method | Path | Response | Notes |
|---|---|---|---|
| GET | `/strategies?status=<s>` | `Vec<StrategyRow>` | `status` is **required**; missing or unrecognized ⇒ **400**. There is no list-everything mode. |
| GET | `/strategies/{id}` | `Vec<StrategyRow>`, all versions newest-first | **404** when the id has no rows |
| GET | `/strategies/{id}/promotions` | `Vec<PromotionRow>`, newest-first | **`[]`, not 404**, for an unknown id — deliberate |

```rust
StrategyRow  { id: String, version: i32, spec: Value, status: StrategyStatus, created_at: DateTime<Utc> }
PromotionRow { promotion_id: i64, id: String, version: i32, report: Value, verdict: Verdict, created_at: DateTime<Utc> }
```

`StrategyStatus` serializes **lowercase**: `"candidate" | "approved" | "rejected" | "retired"`.
`Verdict` serializes **capitalized**: `"Pass" | "Fail"`.

`spec` and `report` are **opaque jsonb**. Treat every field inside as optional — v0.1 and v0.2 specs differ, and a future version must not break the screen.

---

## Two decoding rules that are easy to get wrong

### 1. Violations are EXTERNALLY tagged

`promotion::check::Violation` uses serde's default struct-variant form: a
**single-key object keyed by the Rust variant name**, whose value is the
variant's own fields. Not a flat `{kind, ...}`.

```jsonc
{ "StatedNeqRecomputed": { "metric": "sharpe", "stated": "2.10",
                           "recomputed": "1.04", "enforce": true } }
```

React decodes this with `violationKind` (the sole key) and `violationDetail`
(its value), `web/src/api/strategies.ts:67-77`. Port both as pure functions
with tests. **A flat-shape assumption renders every violation as blank** — and
violations are the whole reason a rejected strategy is legible.

### 2. Money and metrics are decimal STRINGS

`sharpe`, `max_drawdown_pct`, `total_return_pct`, `stated`, `recomputed` are
all strings on the wire. Render verbatim. Never parse to a float, never round
for display. `num_trades` is a genuine number. CLAUDE.md principle #4.

---

## What parity costs — filed, not designed around

Both were raised before scope was chosen and are recorded in `docs/BACKLOG.md`:

- **R-BL3 — the `Retired` tab is always empty.** No code path sets that status; `Verdict::to_status` maps only Pass→Approved and Fail→Rejected. Port the tab, and add a code comment at the tab list saying it is unreachable today so the next reader does not hunt for the bug.
- **R-BL2 — `approved` does not mean the strategy trades.** `bot-runtime` reads `STRATEGY_SPEC_PATH`, never the registry, and that variable appears in **zero** deploy overlays. Parity means the screen does not say so. Do not add the clarifying copy in this branch — it was declined. Do not add anything that *implies* deployment either.

---

## Global Constraints

- **This branch adds NO `#[server]` function that POSTs to `/strategies`.** Both registry POSTs lack an admin gate (`docs/BACKLOG.md` R-BL1): a logged-in human can forge an approval, bypassing the geometry gate and the backtest. A GET proxy is trivially copy-pasteable into a POST one, so the absence of any POST proxy here is load-bearing. Every proxy in this branch uses `forward_get`.
- **`use_resource`, never `use_server_future`.** Any suspending hook under `RequireAuth` reintroduces a hydration crash that leaves every protected route permanently non-interactive. `grep -rn "use_server_future(" services/web-ui/src/` must return **zero**.
- **Path segments must be validated, not merely encoded.** `{id}` is spliced into a URL. Percent-encoding leaves `.` and `-` unencoded, so dot-segments survive. Reuse the `is_registry_shaped` predicate already in `services/web-ui/src/api.rs` (added in SP3 Branch 4 for exactly this) rather than writing a second one.
- **Opaque JSON renders as TEXT, never markup.** `spec` and `report` are LLM-authored — `name` and `notes` are free-text fields the architect fills. No `dangerous_inner_html` anywhere in this branch.
- **No server error message reaches a screen or a log.** The panic screen's display exception is scoped to `admin/`; it does not extend here. Surface codes only.
- **Money is never a float.** No `f64`/`f32` under `factory/`.
- **Additive only.** No core-api change, no proto, topic, migration, or schema change. React `web/` untouched.
- **WASM green every task:** `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
- **Full gate every task:** `cargo test --workspace`; `cargo fmt --all --check` **run bare — piping masks the exit code and a fmt-dirty commit reached main that way once**; `cargo clippy --workspace --all-targets -- -D warnings`.
- **Live paper verification is mandatory** (CLAUDE.md, Testing). Task 5. This branch places no orders, but the screens must be driven in a real browser.
- Conventional commits, one per task.

---

## File Structure

**Create:**
- `services/web-ui/src/factory/mod.rs` — module doc + declarations
- `services/web-ui/src/factory/types.rs` — wire types, `violation_kind`, `violation_detail`, `status_label`. Pure.
- `services/web-ui/src/screens/factory.rs` — the `/factory` list
- `services/web-ui/src/screens/strategy_detail.rs` — the `/factory/:id` detail

**Modify:**
- `services/web-ui/src/lib.rs` — `pub mod factory;`
- `services/web-ui/src/api.rs` — three GET proxies
- `services/web-ui/src/app.rs` — two routes
- `services/web-ui/src/components/mod.rs` — nav entry
- `services/web-ui/src/screens/mod.rs` — declarations

---

## Task 1: pure wire types and the two decoding rules

**Files:** create `factory/mod.rs`, `factory/types.rs`; modify `lib.rs`.

**Produces:** `StrategyStatus`, `Verdict`, `StrategyRow`, `PromotionRow`, `BacktestSummary`, `violation_kind`, `violation_detail`, `status_label`, `ALL_STATUSES`.

- [ ] **Step 1: Write the failing tests**

Create `services/web-ui/src/factory/types.rs` with only a `mod tests` block covering:

- A real `StrategyRow` JSON round-trips, with `status` lowercase (`"approved"`) and `spec` preserved as an opaque `serde_json::Value`.
- A `StrategyRow` whose `spec` is `{}` still deserializes — the spec is opaque and every field inside is optional.
- A `PromotionRow` deserializes with `verdict` capitalized (`"Pass"`), `promotion_id` as an `i64`, and `report` opaque.
- **`violation_kind` returns the sole key** of `{"StatedNeqRecomputed":{...}}` — assert it is `"StatedNeqRecomputed"`, not a fallback and not empty.
- **`violation_detail` returns the variant's own fields** — assert `metric == "sharpe"`, `stated == "2.10"`, `recomputed == "1.04"` as **strings**.
- A violation with **no keys** (`{}`) yields a stable fallback kind and an empty detail rather than panicking.
- A violation with an **unfamiliar variant name** still yields that name — the UI must render a violation it has never seen rather than dropping it.
- `status_label` maps each of the four statuses to its display string, and `ALL_STATUSES` has all four in the React tab order (Candidate, Approved, Rejected, Retired).
- Metrics survive verbatim: assert `"2.10"` deserializes and renders as `"2.10"`, **trailing zero intact** — the guard against anyone introducing a float round-trip.

- [ ] **Step 2: Run to verify it fails** — `cargo test -p web-ui factory::`

- [ ] **Step 3: Implement**

Write `types.rs` above the tests, opening with:

```rust
//! Wire types for the strategy registry's three GET endpoints, plus the two
//! decoding rules that are easy to get wrong.
//!
//! **Violations are EXTERNALLY tagged.** `promotion::check::Violation` uses
//! serde's default struct-variant form: a single-key object keyed by the Rust
//! variant name, whose value is the variant's own fields — never a flat
//! `{kind, ...}`. A flat-shape assumption renders every violation blank, and
//! violations are the entire reason a rejected strategy is legible.
//!
//! **`spec` and `report` are opaque.** Both are jsonb written by a pipeline
//! whose spec version can change (v0.1 vs v0.2 differ). Every field inside is
//! optional; the screens render what is present plus the raw JSON, and must
//! never fail on an unfamiliar shape.
//!
//! **Metrics are decimal strings.** `sharpe`, `max_drawdown_pct`,
//! `total_return_pct`, `stated`, `recomputed` are all `String` on the wire and
//! render verbatim (CLAUDE.md #4). `num_trades` is a real number.
```

- `StrategyStatus` — `#[serde(rename_all = "lowercase")]`, four variants, deriving `PartialEq, Eq, Clone, Copy`.
- `Verdict` — `Pass` / `Fail`. Serde's default already capitalizes these; **assert it in a test rather than assuming**.
- `StrategyRow` / `PromotionRow` — mirror the Rust structs above. `spec`/`report` are `serde_json::Value`. `created_at` is a `String`: the wire carries RFC3339 and the UI displays it without computing on it, so do not pull in a date crate.
- `BacktestSummary` — all fields optional; metrics `Option<String>`, `num_trades: Option<u64>`.
- `violation_kind(v: &serde_json::Value) -> String` — the sole object key, or a stable fallback.
- `violation_detail(v: &serde_json::Value) -> serde_json::Map<String, Value>` — the value under that key, or empty.
- **No blanket `#[serde(default)]` on container fields.** SP3 Branch 5 shipped a bug where exactly that let `{}` deserialize into a "clean" report. Nothing safety-critical hangs on it here, but default only what the wire genuinely omits.

Create `factory/mod.rs` declaring `pub mod types;`, and add `pub mod factory;` to `lib.rs` alphabetically.

- [ ] **Step 4: Run to verify pass.**
- [ ] **Step 5: Gate and commit.**

---

## Task 2: the three `#[server]` GET proxies

**Files:** modify `services/web-ui/src/api.rs`.

**Produces:**
- `api::strategies(status: String) -> Result<Vec<StrategyRow>, ServerFnError>`
- `api::strategy(id: String) -> Result<Vec<StrategyRow>, ServerFnError>`
- `api::strategy_promotions(id: String) -> Result<Vec<PromotionRow>, ServerFnError>`

**Read `api::orders` / `api::positions` first** — they are this codebase's existing GET-proxy pattern (`forward_get`, cookie forwarding, status handling, error hygiene). Match them; do not invent a new shape.

**Non-negotiables:**
1. **Every one of these is a GET via `forward_get`.** No POST proxy to `/strategies` exists in this branch, and none may be added. See R-BL1 — those routes have no admin gate, so a POST proxy would put a forged-approval path one copy-paste away.
2. **Validate `id` with the existing `is_registry_shaped`** before splicing it into the path — do not rely on percent-encoding, which leaves `.` and `-` intact. Reject with an `Err`, matching how `close_position` handles a malformed instrument id.
3. **Validate `status` too** — core-api 400s on an unrecognized value, and the UI should never send one. Accept only the four known statuses.
4. Nothing logs a response body. Path, numeric status, fixed error kind only.
5. `GET /strategies/{id}/promotions` returns **`[]` for an unknown id, not 404** — empty is not an error.
6. `GET /strategies/{id}` returns **404** for an unknown id — that *is* an error state the detail screen must render as "no such strategy", distinct from "no promotions yet".

- [ ] **Step 1:** Write failing tests — one per proxy asserting the validation guard rejects a malformed id or an unrecognized status **before** any network call. Note there is no `require_same_origin` on GET proxies in this codebase (they are not mutations), so the guard under test is the *validation*, not an origin check. Check how the existing GET proxies are tested and match that; **if they have no tests, say so in your report** and test the pure validation instead.
- [ ] **Steps 2-4:** red, implement, green.
- [ ] **Step 5: Verify no POST proxy crept in** — `grep -n "forward_post" services/web-ui/src/api.rs` must show no new occurrence referencing `/strategies`.
- [ ] **Step 6: Gate and commit.**

---

## Task 3: the `/factory` list screen

**Files:** create `screens/factory.rs`; modify `screens/mod.rs`, `app.rs`, `components/mod.rs`.

**React parity target — `web/src/screens/StrategyFactory.tsx`:**
- Status tab filter across all four statuses, **defaulting to Approved**.
- Table columns: **id, version, status chip, created_at**.
- Each row links to `/factory/:id`.
- No pagination, no refresh button, no live updates. React has none; parity means none here.

**Requirements:**
- `use_resource`, never `use_server_future`. The resource must re-run when the selected status changes — read how `use_resource` dependency tracking works in this codebase before assuming.
- Rows keyed on **`id`**, never an index.
- A loading state and an empty state, **distinct from each other** — "no strategies with this status" must not look like "still loading". This app has shipped that confusion before (`docs/BACKLOG.md` B4-BL6).
- **Add a code comment at the tab list** noting `Retired` is unreachable today (R-BL3), so the next reader does not hunt for a bug.
- Nav entry alongside Dashboard / Leaderboard / Trading. Not capability-gated — these are read-only endpoints behind `require_auth`, same as the leaderboard.
- No `<form>`; tab controls are `r#type: "button"`.

- [ ] Steps: failing tests for the pure helpers (status label, empty-vs-loading state selection, row href construction), red, implement, green, grep-verify no `use_server_future(` and no `dangerous_inner_html`, regenerate and **commit** Tailwind if any class is new, gate, commit.

---

## Task 4: the `/factory/:id` detail screen

**Files:** create `screens/strategy_detail.rs`; modify `screens/mod.rs`, `app.rs`.

**React parity target — `web/src/screens/StrategyDetail.tsx`:**
- Fetches `GET /strategies/{id}` and `GET /strategies/{id}/promotions` **concurrently** (React uses `Promise.all`). Two independent `use_resource`s is the idiomatic Dioxus equivalent — but each needs its **own** loading and error state, because they fail independently and `/promotions` returning `[]` is normal while `/strategies/{id}` 404ing is not.
- **Spec summary**: `spec_version`, `kind`, universe, risk caps — each rendered only if present.
- **Collapsible raw JSON** of the spec, rendered as **text**.
- **Promotion history**, newest first: verdict chip (Pass/Fail), a backtest line (sharpe / max_dd / total return / num_trades), and the violations list showing `stated=… recomputed=…`.

**Requirements:**
- **Every violation renders** — none dropped, truncated, or summarised — decoded via `violation_kind` / `violation_detail`. An unfamiliar variant name still renders.
- **Metrics render verbatim as strings.** `"2.10"` displays as `2.10`. No float parsing, no rounding.
- Raw JSON is a **text node**. No `dangerous_inner_html`.
- The 404 case renders as "no such strategy", distinct from "no promotions yet" (`[]`).
- Rows keyed on `promotion_id` for promotions and `version` for versions — never an index.
- `use_resource`, never `use_server_future`.

- [ ] Steps: failing tests for the pure helpers (spec-summary field extraction from an opaque `Value`, backtest line formatting, violation line formatting including the missing-field and unknown-variant cases), red, implement, green, greps, Tailwind if needed, gate, commit.

---

## Task 5: docs and the mandatory live verification

- [ ] **Step 1:** Update `PLAN.md` (SP4 shipped, SP5 remaining) and add an SP4 section to the Dioxus rebuild roadmap `docs/superpowers/specs/2026-07-24-dioxus-ui-leaderboard-design.md`, in the honest register the SP3 spec uses. State plainly what is and is not proven, and that the scope was strict React parity by decision, with R-BL2 and R-BL3 accepted consequences.

- [ ] **Step 2: Live verification.** This branch places **no orders** — it is read-only — so the setup is lighter than SP3's, but the screens must be driven in a real browser.

Postgres + core-api + web-ui suffice; **Redpanda/Redis/gateway are not needed**, since nothing here reads market data or the order path. `AUTH_ENABLED=true` (with auth off, `/auth/me` is never mounted, `RequireAuth` fails closed, and no screen is reachable). `dx serve --web`, **never bare `dx serve`** — bare builds the server half only, producing SSR HTML with no WASM and no handlers bound, indistinguishable from the hydration bug until you confirm the page loads `web-ui_bg.wasm`. `dx serve` does not build the Tailwind bundle; rebuild it first. Check port 8080 for a pre-existing k3d cluster and use other ports. Never k3d/Tilt/Compose. Never print or log a credential.

**You will need registry rows** — a fresh database has none. Insert them directly with SQL rather than running the LLM pipeline; this branch is read-only and the pipeline costs real money. Craft rows that exercise the hard cases: a **Fail** promotion with a `StatedNeqRecomputed` violation carrying string metrics, a strategy with **multiple versions**, a strategy with **zero promotions**, and a spec with an **unfamiliar shape** (missing `kind`, extra unknown fields).

Rungs:
1. **Cold-load hydration** of `/factory` and `/factory/:id` — fresh full page load, console open, controls interactive. Report any console error verbatim.
2. **Status tabs** — each of the four filters the list; **Retired is empty** (expected, R-BL3); the default tab is Approved.
3. **Detail renders the hard cases** — the multi-version strategy shows all versions newest-first; the zero-promotion strategy shows "no promotions yet" and **not** an error; an unknown id shows "no such strategy".
4. **Violations render in full** — the `StatedNeqRecomputed` entry shows its kind, metric, and both `stated` and `recomputed`, **as strings with trailing zeros intact** (`2.10`, not `2.1`).
5. **The raw JSON is text, not markup** — insert a spec whose `name` contains `<b>bold</b>` and confirm it renders as literal characters. This is LLM-authored content reaching a browser; verify it directly rather than trusting the framework.

Record results — including surprises — at the **committed** path `docs/verification/2026-07-31-sp4-factory.md`. `.superpowers/sdd/` is gitignored and SP3 Branch 4 nearly lost its record that way.

- [ ] **Step 3:** File any residuals in `docs/BACKLOG.md`, and commit.

---

## Definition of done

- [ ] Both screens match the React surface: status tabs defaulting to Approved, id/version/status/created_at columns, spec summary + collapsible raw JSON, promotion history with verdict, backtest line, and full violations.
- [ ] Violations decoded from the **externally-tagged** shape; an unknown variant still renders.
- [ ] Metrics render verbatim as strings, trailing zeros intact.
- [ ] Zero `#[server]` functions POSTing to `/strategies`.
- [ ] `grep -rn "use_server_future(" services/web-ui/src/` returns nothing.
- [ ] No `dangerous_inner_html`; the `<b>bold</b>` case verified live.
- [ ] `id` validated with `is_registry_shaped` before path splicing.
- [ ] No `f64`/`f32` under `factory/`.
- [ ] All four gates exit 0 (`fmt --check` run bare); Tailwind regenerated and committed if classes changed.
- [ ] Live verification ran; results recorded at a committed path.

## Out of scope

- **Any mutation.** No approve, reject, retire, trigger, promote, or edit. Declined explicitly during scoping.
- **The R-BL1 auth fix.** Filed; deliberately not bundled.
- **The "approved ≠ deployed" clarifying copy (R-BL2)** and **removing the empty Retired tab (R-BL3)** — parity consequences, filed and accepted.
- **Merging the factory list into the leaderboard.** Considered; strict parity was chosen.
- **Rendering the agent transcript** — not persisted to the registry; only spec, claims, and report are.
- **Pagination.** Both list endpoints are unbounded `SELECT`s; fine at current scale, filed as a general concern.
