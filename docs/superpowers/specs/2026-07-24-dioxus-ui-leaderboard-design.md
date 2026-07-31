# Dioxus UI Foundation + Confidence Leaderboard — Design

**Status:** design, pending spec review
**Date:** 2026-07-24
**Scope class:** new networked frontend service (SSR) + additive order-path change + new read endpoint. Security-sensitive (auth surface).

## Goal

Begin replacing the React SPA (`web/`, ~1,800 lines) with a Rust **Dioxus
fullstack (SSR)** application, and ship the **confidence leaderboard** as its
first screen. This sub-project (SP1) delivers the Dioxus foundation (shell,
auth, shared types, styling, deploy) plus the leaderboard end to end
(backend + screen), ranking strategies on a **backtest + live-P&L composite**.
(Corrected post-whole-branch-review: as shipped, SP1 ranks on backtest
metrics only — live-P&L attribution needs close/bracket-child lineage, a
follow-on slice; see "The confidence leaderboard" below.)

## Program context (the full rebuild, decomposed)

The React→Dioxus rebuild ships as sequential sub-projects, each its own
spec→plan→SDD; React stays live until parity, then is deleted:

- **SP1 (this spec):** Dioxus fullstack foundation + confidence leaderboard pilot
- SP2: Auth screens + Dashboard (live market data over the gateway WebSocket)
- SP3: Order path UI (order ticket + positions/orders blotter)
- SP4: Strategy factory + strategy detail
- SP5: cutover — delete `web/`, retire the React toolchain

Only SP1 is designed here. The others are named so the foundation is built to
receive them (routing, auth, API-client, and type-sharing patterns are
established once, in SP1).

## Non-negotiable constraints (inherited)

- **One order path / one auth authority.** web-ui contains ZERO trading logic
  and is NOT an auth authority. core-api remains the only risk gate and the only
  session/auth store. web-ui's SSR server functions forward the browser's
  existing core-api session cookie to core-api; web-ui holds no credentials.
- **No LLM/model-stated numbers in the ranking.** The leaderboard ranks on
  DETERMINISTIC metrics only — the promotion engine's recomputed backtest
  metrics + realized P&L from filled orders. The LLM analyst's self-reported
  `confidence` field is never used (CLAUDE.md: "Never trust model-stated
  numbers").
- **Money is never a float.** All money/qty are `rust_decimal::Decimal` in code
  and decimal strings on the wire, including the new `strategy_id` P&L
  aggregation and everything the leaderboard renders.
- **Additive contracts discipline.** The order-path `strategy_id` addition is
  additive (new nullable column, new optional request field). No proto/topic
  breaking change; no golden fixture mutated.
- **No secrets in code/logs/manifests.**

## Architecture

### New service: `services/web-ui` (Dioxus fullstack, SSR)

- A single Dioxus-fullstack crate producing an **SSR server binary** + a **WASM
  client bundle** from shared component code. Added as a workspace member.
- Boots the standard health/metrics runtime (`/healthz`, `/readyz`, `/metrics`)
  like every service, and additionally serves the SSR app + WASM assets on the
  app path.
- **Server functions** are the only thing that talks to core-api. They run on
  the SSR server, forward the inbound request's core-api session cookie (and
  CSRF token where core-api requires it) to core-api over HTTP, and return typed
  results to the client. The browser never calls core-api cross-origin; it calls
  web-ui's own server-function endpoints (same origin), and web-ui proxies.
- **Styling: Tailwind.** Compiled via the Dioxus asset pipeline. No MUI.

### Shared types: WASM-safe `contracts`

- The Dioxus client compiles to WASM and should reuse `contracts`' prost/spec
  structs so wire types are single-sourced. `contracts`' deps are WASM-safe
  EXCEPT `jsonschema` (validation, non-WASM). Plan step: attempt a
  `wasm32-unknown-unknown` build of `contracts` with `jsonschema` behind a
  non-default `validation` feature (server-only); if that carve-out is more than
  mechanical, fall back to a thin `contracts-types` sub-crate holding only the
  serde/prost types the frontend needs. A compile spike decides this in the plan.

### Auth flow (SSR, cookie-forwarding)

1. Browser loads web-ui (SSR). Unauthenticated → the app shows a login view that
   posts credentials to a web-ui **server function**, which proxies to core-api
   `/auth/login` (+ MFA/TOTP as today) and relays core-api's `Set-Cookie` back
   to the browser. The session cookie is core-api's, scoped so both web-ui and
   core-api accept it (same parent domain in deploy; for local, via the ingress
   host).
2. Subsequent data calls: browser → web-ui server function → core-api (cookie +
   CSRF forwarded) → data. `RequireAuth`-equivalent guard on protected views.
3. core-api's existing auth (session, CSRF, TOTP, rate-limit, `require_auth`) is
   unchanged and remains authoritative. web-ui adds no new auth logic — it is a
   cookie-forwarding proxy.

### Deployment

- New Dockerfile stage/target for web-ui: needs the `wasm32-unknown-unknown`
  target + the Dioxus CLI (`dx`) to build the client bundle, then the SSR server
  binary. Documented as distinct from the plain-service Dockerfile.
- New k8s Deployment + Service (`services.yaml`), local-overlay image tag,
  Tiltfile wiring. `CORE_API_URL` env (server-side proxy target). No new secret
  (auth is cookie-forwarded; web-ui stores nothing).

## The confidence leaderboard

> **Corrected post-whole-branch-review (SP1 implementation):** this section's
> "live realized P&L" / "live-P&L composite" wording turned out to be wrong.
> The cash-flow aggregate only ever captures the ENTRY leg of a trade —
> explicit closes carry `strategy_id: None`, and bracket/OCO child legs (the
> dominant way bot positions close, per cardinal rule #6) are broker-generated
> and never inserted into `order_submissions`. True live-P&L attribution
> requires close-leg + bracket-child lineage (tracing a close back to the
> position/entry it settles) — a separate future slice, not built here. As
> shipped, SP1 ranks **on backtest metrics only** (`W_PNL = 0.0`); the
> entry-only cash-flow figure (`entry_cash_flow`) is returned and rendered as
> a display/audit column, not as a ranking input.
>
> **Superseded (2026-07-27):** the above is now stale. Live realized P&L is
> delivered via FIFO lot attribution — see
> `docs/superpowers/specs/2026-07-27-live-pnl-fifo-attribution-design.md` —
> the field is `realized_pnl`, and `W_PNL` is restored to `0.2`.

### Metric — deterministic composite

Per strategy (keyed by the registry `id`), combine:

- **Backtest metrics** from `strategy_promotions.report` (JSONB): `sharpe`,
  `win_rate`, risk/reward — the promotion engine's recomputed, gated values.
  Use the latest promotion per strategy id.
- **Entry-leg cash flow** from filled `oms_orders` attributed to the strategy
  (see attribution below), as `Decimal` — display/audit only; see the
  corrected-post-review note above (not full live P&L, and does not affect
  ranking as shipped).

Ranked by a **transparent weighted composite score**: a weighted sum of the
min-max-normalized components (weights are named constants, config-overridable),
with **every raw metric shown in the row** so the ranking is auditable — never a
black-box number. Strategies with no promotion report are listed unranked
(shown, flagged "no backtest") rather than dropped.

### Order-path strategy attribution (additive)

Today `oms_orders` has no `strategy_id`; bot-runtime knows its `STRATEGY_ID` but
the link is lost at submission. Add it additively:

- `OrderRequest` gains an optional `strategy_id: Option<String>` (absent for
  manual human orders; set by bot-runtime to its configured id).
- The submit path persists it; `oms_orders` gets a nullable `strategy_id TEXT`
  column (new migration, additive) carried through the OMS projection.
- bot-runtime tags the orders it places with its `strategy_id`.
- This is an **order-path change** → money-path review discipline (property/gold
  tests unaffected; additive column; manual orders unchanged with NULL).

### Backend endpoint

- New core-api `GET /leaderboard` (behind `require_auth`, like other protected
  routes): returns the ranked list — per strategy: `id`, latest backtest metrics
  (decimal strings), `entry_cash_flow` (decimal string, from `SUM` over filled
  `oms_orders` grouped by `strategy_id` — entry legs only, display/audit, not
  full P&L; see the corrected note above), the composite score, and rank.
  Bounded/ordered query. The aggregation is a read-only SQL aggregate; the
  math stays in `Decimal`.

### Frontend

- A Dioxus `/leaderboard` route: a server function calls `GET /leaderboard`
  (cookie-forwarded); the screen renders the ranked table (Tailwind), raw metrics
  visible, sortable by column, composite rank default. Read-only.

## Testing

- **web-ui:** server-function → core-api request mapping (unit); auth guard
  redirects unauthenticated; a WASM build check in CI; an SSR render smoke test
  of the leaderboard route.
- **Attribution:** OrderRequest round-trips `strategy_id`; manual order (no id)
  stores NULL; bot order stores its id; existing order-path tests stay green
  (additive).
- **Leaderboard backend:** composite scoring + normalization unit-tested
  (deterministic, decimal); the aggregate query gated as a postgres IT.
- **Security review** on the auth-forwarding + the order-path attribution slices.

## Decisions

1. dioxus-fullstack (SSR); Tailwind; new `services/web-ui`.
2. web-ui is a cookie-forwarding proxy; core-api stays the sole auth + risk
   authority; zero trading logic in web-ui.
3. Leaderboard ranks on a deterministic backtest + live-P&L composite; raw
   metrics always shown; LLM stated-confidence never used. **Corrected
   post-whole-branch-review:** true live-P&L attribution needs close-leg +
   bracket-child lineage, not built in SP1 — as shipped, ranking uses backtest
   metrics only (`W_PNL = 0.0`) and `entry_cash_flow` is display-only.
4. Live-P&L needs additive order-path `strategy_id` attribution — built in
   SP1, but attribution alone only covers ENTRY legs (see #3); full live-P&L
   is a follow-on slice pending close/bracket-child lineage.
5. Shared types via a WASM-safe `contracts` carve-out (spike-decided; fallback
   `contracts-types` sub-crate).
6. React `web/` stays until SP5; SP1 adds web-ui alongside it.

## Risks / follow-ups

- **Dioxus/`dx` build tooling in Docker** is new (wasm target + CLI) — the plan
  proves the image build before wiring k8s.
- **`contracts` WASM carve-out** may be non-trivial if `jsonschema` is deeply
  entangled — the spike gates which path (feature-gate vs `contracts-types`).
- **Cookie scoping across web-ui ↔ core-api** must be validated in the local
  deploy (same-site/host); documented, not guessed.
- SP2–SP5 (dashboard, order UI, factory, cutover) are out of scope here.

---

# Program status appendix

The section above designs SP1 only. What follows records what later
sub-projects actually shipped, so the roadmap in "Program context" does not
drift away from the tree. Each entry states what is proven and what is not.

## SP4 — strategy factory + strategy detail (shipped 2026-07-31)

Branch `sp4-strategy-factory`. Two read-only screens — `/factory` (a
status-filtered list) and `/factory/:id` (spec summary, collapsible raw JSON,
promotion history with verdict, backtest line, and full violations) — plus
three `#[server]` GET proxies (`strategies`, `strategy`,
`strategy_promotions`). No new backend: core-api's `/strategies` routes have
existed since slice M.

### Scope: strict React parity, by decision

The port reproduces `web/src/screens/StrategyFactory.tsx` and
`StrategyDetail.tsx` and nothing else. Three alternatives were raised during
scoping and **declined**:

- **Any mutation** — approve, reject, retire, trigger, promote, edit. Declined
  outright. This is not merely conservatism: `docs/BACKLOG.md` R-BL1 records
  that `POST /strategies/{id}/versions/{version}/promotion` has no admin gate,
  so a logged-in human can hand-write `{"verdict": "Pass"}` and forge an
  approval. That hazard stays latent exactly as long as no browser-reachable
  proxy exists under `/strategies` POST. SP4 adds **zero** — verified by
  independent grep, not by convention.
- **Merging the factory list into the leaderboard.** Considered; parity chosen.
- **Rendering the agent transcript.** Not possible — the registry persists only
  spec, claims, and report.

### Accepted consequences of that scope

Both are real defects in the product; neither is a defect in the port.

- **R-BL2 — `approved` does not mean the strategy trades, and nothing on the
  screen says so.** The status chip is the registry's own status, not a
  deployment state. Ported verbatim, including the silence.
- **R-BL3 — the `Retired` tab is unreachable and always empty.** No code path
  sets that status (`Verdict::to_status` maps only Pass→Approved and
  Fail→Rejected). The tab is ported anyway, and renders "No strategies at this
  status." forever. A comment at the tab strip says so, so nobody goes hunting
  for a missing transition bug.

### What is proven

Unit coverage plus a live run in a real browser
(`docs/verification/2026-07-31-sp4-factory.md`, 7 of 7 rungs):

- **Cold-load hydration of both screens**, with `web-ui_bg.wasm` confirmed
  loaded from inside the page and **zero console messages**. This is the
  MEMORY-recorded `use_server_future` hydration crash; neither screen uses a
  suspending hook and neither reintroduced it.
- **Tab→refetch reactivity at the wire** — one `POST /api/strategies` per
  click. Worth naming: this rested on library-source reading plus a single
  manual observation, with no regression test behind it.
- **A failed fetch renders the banner alone.** An earlier revision showed the
  amber "Could not load strategies" *above* a table announcing "No strategies at
  this status." — the `docs/BACKLOG.md` B4-BL6 shape ("we couldn't ask" reading
  as "there is nothing"), which this project had already shipped once. Fixed
  structurally with a total `FetchOutcome` selector matched once, so exactly one
  of loading/failed/ready can render; confirmed live with
  `querySelectorAll('table').length` → 0.
- **LLM-authored content stays inert.** A spec `name` of `<b>bold</b>
  <script>alert(1)</script>` renders as literal characters through SSR *and*
  hydration — checked in the DOM (`innerHTML` shows `&lt;b&gt;`,
  `childElementCount` 0, zero `<b>` elements), not by trusting the framework.
  No `dangerous_inner_html` anywhere under `factory/`.
- **Violations survive an unfamiliar future.** They are decoded from the
  **externally-tagged** serde shape (`{"StatedNeqRecomputed": {...}}`, a
  single-key object keyed by the Rust variant name) — a flat-`{kind, ...}`
  assumption would blank every violation, and violations are the entire reason a
  rejected strategy is legible. A variant name this code has never seen renders
  as its own kind; a keyless `{}` renders a stable fallback rather than
  vanishing. Both confirmed live.
- **Metrics are decimal strings end to end** (CLAUDE.md #4): `stated=2.10
  recomputed=1.04` with trailing zeros intact in the DOM. Zero `f64`/`f32` under
  `factory/`.
- **`id` is shape-validated before path splicing** (`is_registry_shaped`, shared
  with the close/cancel proxies), and the list's link builder percent-encodes.

### What is not proven

- **Nothing about the promotion pipeline.** Every registry row in the live run
  was inserted by hand with SQL — running the LLM factory costs real money and
  the branch is read-only. The run proves the screens render what the registry
  holds; it says nothing about what the pipeline writes into it.
- **Pagination.** `GET /strategies?status=` and `GET /strategies/{id}/promotions`
  are unbounded `SELECT`s. Fine at four rows; untested at scale.
- **Screen-reader behaviour.** F-BL1 (the four status tabs carry no
  `tablist`/`tab`/`aria-selected` semantics, which MUI's `Tabs` gave the React
  screen for free) was confirmed present in the accessibility tree, but no
  assistive technology was driven.
- **`rsx` handler wiring generally** — T-BL1 still stands: nothing in this repo
  renders an `rsx` tree in a test, so the live run is the only evidence the
  markup is wired to the state at all.

### One disclosed parity break

`serde_json::to_string_pretty` renders the raw spec dump **alphabetized**, not
in wire order, because `serde_json::Map` is `BTreeMap`-backed and
`preserve_order` is enabled nowhere in the workspace. React's `JSON.stringify`
preserves insertion order. It fires on every normal detail view, not an edge
case, and review caught it **undisclosed** — no test, no doc.

It is disclosed and pinned by test rather than fixed: `preserve_order` applies
workspace-wide through Cargo feature unification, so enabling it would flip
`Map` to `IndexMap` for core-api, agent-runner, and the order path — a
behavioural change across services parsing untrusted upstream jsonb, traded for
a cosmetic ordering difference on one display-only screen. No key or value is
lost, only reordered; verified live.

### Residuals

Filed in `docs/BACKLOG.md` rather than fixed: **F-BL1** (tabs lack ARIA tab
semantics), **F-BL2** (only the newest version is ever visible, and no promotion
entry says which version it belongs to — inherited verbatim from the React
screen, so fixing it would have been a parity break), **F-BL3** (an unknown id
still renders "No promotion attempts yet." beneath "No such strategy").

**Next: SP5 — cutover, delete `web/`, retire the React toolchain.**
