# Dioxus Foundation + Leaderboard Screen — Plan (SP1, part 2 of 2)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Stand up `services/web-ui` — a Dioxus 0.7 fullstack (SSR) app — with cookie-forwarding auth to core-api, Tailwind + Dioxus Primitives styling, shared `contracts` types in WASM, and the confidence-leaderboard screen consuming the `GET /leaderboard` endpoint shipped in part 1. React `web/` stays live and untouched.

**Architecture:** A new workspace crate builds an SSR **server** binary + a **WASM client** from one component tree (Dioxus `web`/`server` cargo features). Data reaches the browser only through `#[server]` functions that run on the SSR server and proxy to core-api over HTTP, forwarding the browser's core-api session cookie — so core-api stays the sole auth + risk authority and the browser never calls core-api cross-origin. Deterministic plumbing only; zero trading logic in web-ui.

**Tech Stack:** Rust, Dioxus 0.7.9 (`fullstack`/`web`/`server`), axum, reqwest, Tailwind, dioxus-free-icons (icons), `contracts`, `common` (server-only). NOTE (from the Task-1 spike): a headless component library is NOT adopted in SP1 — the two SP1 screens are a table + a form, which need none. `dioxus-primitives` on crates.io is a dead `0.0.0` placeholder (real components are git-only at `DioxusLabs/dioxus-components`); the component-library decision defers to the first screen that needs a dialog/menu (SP2+). `trading-charts-dioxus` (0.2.0, exists but low-adoption) is deferred to later chart screens and re-evaluated then.

## Global Constraints

- **web-ui is a cookie-forwarding proxy, not an authority.** Zero trading/risk logic. core-api remains the only risk gate and the only session/auth store. `#[server]` functions forward the inbound core-api session cookie (+ CSRF where required) to core-api; web-ui holds no credentials and mints no sessions.
- **One order path preserved.** web-ui reads only; it places no orders in SP1. (The leaderboard is read-only.)
- **Money is never a float.** Every money value stays a decimal string end to end (`GET /leaderboard` already returns strings). web-ui never parses money into f64.
- **No LLM/model-stated numbers rendered as truth.** The leaderboard ranks on backtest metrics; `entry_cash_flow` is shown as a labeled display-only column (part-1 correction — NOT presented as P&L).
- **Additive / non-destructive.** New crate + new k8s service + Tilt/Docker wiring. React `web/` is NOT modified or removed (that's SP5). No proto/topic/fixture/contract mutated. If `contracts` needs a feature gate for WASM, it must be additive (a non-default `validation` feature; server keeps validation on).
- **No secrets in code/logs/manifests.** No new secret is required (auth is cookie-forwarded). `CORE_API_URL` is the only new config.
- **UI stack for SP1:** Tailwind (styling) + dioxus-free-icons (icons). NO headless component library in SP1 (the spike found `dioxus-primitives` is a dead crates.io placeholder; a table + a form need no primitives — deferred to SP2+). adui-dioxus and dioxus-ui-system remain rejected (they collide with Tailwind). trading-charts-dioxus deferred to later chart screens.
- **Verify with `cargo test --workspace` and CHECK THE EXIT CODE** (a "test result" grep masks compile failures; `cargo check` skips `#[cfg(test)]`). `cargo fmt --all --check` + `cargo clippy --workspace --all-targets -- -D warnings` clean at every commit. For the WASM client, also verify it builds for `wasm32-unknown-unknown` (see Task 1).
- **Stage only changed files** (NEVER `git add -A`). Conventional commits, attribution disabled. Work on a new branch `sp1-dioxus-frontend` off `main`.

---

### Task 1: Foundation spike + `services/web-ui` scaffold (pins the toolchain)

This is a **research spike + minimal scaffold**. Its report is load-bearing: it pins the exact versions, feature flags, dx-in-Docker approach, cookie-extraction mechanism, and the `common`-server coexistence pattern that Tasks 2–6 depend on. Do the spike work in a scratch dir / throwaway edits; leave the workspace with ONLY the committed scaffold.

**Files:**
- Create: `services/web-ui/Cargo.toml`, `services/web-ui/src/main.rs`, `services/web-ui/src/app.rs`
- Modify: root `Cargo.toml` (add `services/web-ui` member; add Dioxus deps to `[workspace.dependencies]`)

**Interfaces:**
- Produces: a `web-ui` crate that (a) compiles for the default/server build and (b) has a WASM client that builds; a trivial `App` component; a `main` that serves the Dioxus app.

- [ ] **Step 1 — Spike, record ALL of these in the task report (a "Foundation Findings" section):**
  1. Exact current `dioxus` version (0.7.x) and the `dioxus-cli` (`dx`) version that matches it. Confirm via crates.io / `cargo search dioxus` / `dx --version`.
  2. The cargo feature layout for a fullstack crate that produces both a web (WASM) client and a server binary: `dioxus = { version = "0.7", features = ["fullstack"] }`, plus crate features `web = ["dioxus/web"]` and `server = ["dioxus/server", "dep:axum", "dep:tokio", ...]`. Confirm the exact `dioxus/*` sub-features for 0.7 (they changed from 0.6).
  3. **How a `#[server]` function reads the inbound HTTP request headers** (needed to forward the core-api session cookie in Task 4). In Dioxus 0.7 server functions this is typically `dioxus::prelude::server_context()` / an `extract::<Parts, _>()` helper — determine the EXACT API and record a minimal working snippet that reads a request header inside a `#[server]` fn.
  4. **How to run a custom axum server** (`serve_dioxus_application`) AND still expose the platform's `/healthz`/`/readyz`/`/metrics`. Options: (a) build the axum Router with `.serve_dioxus_application(...)` then `.merge()` a health router, or (b) run `common`'s server on a second port. Decide and record which; prefer (a) — one listener, Dioxus app + health routes merged — and confirm `common::server` exposes a way to get a health `Router` (if it only offers `run_service`, note that Task 6 may need a small `common` helper to return the health `Router` without binding; record this as a dependency for Task 6).
  5. **dx-in-Docker:** confirm the build needs `rustup target add wasm32-unknown-unknown` + `dx build --platform web` (or `dx bundle`) then the server binary. Record the exact `dx` build commands and outputs (where the WASM/asset bundle lands, what the server expects at runtime). This feeds Task 6's Dockerfile.
  6. **Verify the three UI crates exist on crates.io and their current versions + WASM-compat:** `dioxus-primitives`, `dioxus-heroicons` (or the current equivalent icon crate for Dioxus 0.7 — record the real name if it differs), `trading-charts-dioxus` (record real crate name; if it doesn't exist as a published crate, note it and flag for the controller — do NOT invent a dependency). Record exact names + versions; do not add them to Cargo.toml yet (Task 3 adds primitives/icons; charts are later).

- [ ] **Step 2 — Scaffold `services/web-ui/Cargo.toml`** (pin versions from Step 1; this is the template — adjust `dioxus/*` sub-features to the confirmed 0.7 set):

```toml
[package]
name = "web-ui"
version.workspace = true
edition.workspace = true

[dependencies]
dioxus = { workspace = true }
common = { workspace = true }
contracts = { workspace = true, default-features = false }  # Task 2 makes this WASM-safe
serde = { workspace = true }
serde_json = { workspace = true }
# server-only:
axum = { workspace = true, optional = true }
tokio = { workspace = true, optional = true }
reqwest = { workspace = true, optional = true }
tracing = { workspace = true, optional = true }
anyhow = { workspace = true, optional = true }

[features]
default = ["server"]
web = ["dioxus/web"]
server = ["dioxus/server", "dep:axum", "dep:tokio", "dep:reqwest", "dep:tracing", "dep:anyhow"]
```

  Add `dioxus = { version = "0.7.x", features = ["fullstack"] }` to root `[workspace.dependencies]` and `"services/web-ui"` to `members`.

- [ ] **Step 3 — Trivial app** `services/web-ui/src/app.rs`:

```rust
use dioxus::prelude::*;

#[component]
pub fn App() -> Element {
    rsx! {
        div { id: "app-root",
            h1 { "Capybara" }
            p { "web-ui is alive" }
        }
    }
}
```

- [ ] **Step 4 — `main.rs`** using the coexistence pattern chosen in Step 1.4. Minimal form (default `launch`, health merge deferred to Task 6 if it needs the custom-server path):

```rust
mod app;
use app::App;
use dioxus::prelude::*;

fn main() {
    // Dioxus decides web vs server at build time via the enabled feature.
    dioxus::launch(App);
}
```

  If Step 1.4 concluded a custom axum server is needed now, use the `serve_dioxus_application` form under `#[cfg(feature = "server")]` instead and record why.

- [ ] **Step 5 — Verify both build targets.**
  - Server/default: `cargo build -p web-ui` → exit 0.
  - WASM client: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown` → exit 0 (run `rustup target add wasm32-unknown-unknown` first if missing). If `contracts` breaks the WASM build here (the `jsonschema` dep), that is EXPECTED and is exactly what Task 2 fixes — record the error and proceed; do NOT hack contracts in this task. If the ONLY WASM blocker is `contracts`, temporarily drop the `contracts` dep to prove the rest of the crate builds for WASM, then restore it and leave the WASM build red pending Task 2 (note this clearly in the report).
  - `cargo test --workspace` EXIT 0 (the new crate has no tests yet; the workspace must still compile). fmt + clippy clean for the non-WASM build.

- [ ] **Step 6 — Commit.** Stage `services/web-ui/**` + root `Cargo.toml`. Commit: `feat(web-ui): scaffold Dioxus 0.7 fullstack crate (foundation spike)`. Status: if the WASM build is blocked only by `contracts`, report DONE_WITH_CONCERNS naming that as the Task 2 handoff.

---

### Task 2: Turn the WASM client build green (contracts feature-gate + `common` server-only)

The Task-1 spike found the WASM client build is blocked by TWO deps, not one: (a) `contracts` pulls `jsonschema` (non-WASM validation), and (b) `web-ui` depends on `common` unconditionally, but `common` pulls `tokio` "full" (mio/socket2 — not WASM). Fix both: gate `contracts`' validation behind a non-default feature, AND make `web-ui`'s `common` dependency server-feature-only (the browser client has no need for server runtime code). Goal: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown` → exit 0.

**Files:**
- Modify: `crates/contracts/Cargo.toml` (feature-gate `jsonschema`), `crates/contracts/src/lib.rs` (gate the validation module), any server-side consumer that sets `default-features = false` on contracts.
- Modify: `services/web-ui/Cargo.toml` (move `common` from an unconditional dep to `optional = true`, enabled only under the `server` feature).

**Interfaces:**
- Produces: `contracts` builds for `wasm32-unknown-unknown` with `default-features = false`; a `validation` feature re-enables jsonschema; `web-ui`'s WASM client compiles neither `common` nor `contracts`-validation.

- [ ] **Step 0 — `common` server-only in web-ui.** In `services/web-ui/Cargo.toml`, change `common = { workspace = true }` to `common = { workspace = true, optional = true }` and add `dep:common` to the existing `server = [...]` feature list (alongside `dep:axum` etc.). The WASM/`web` build must not reference `common` in any non-`#[cfg(feature="server")]` code — if the trivial `app.rs`/`main.rs` touch `common`, gate those uses. Verify: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown` no longer fails on `common` (it may still fail on `contracts` until the steps below).

- [ ] **Step 1 — Identify the validation surface.** Grep `crates/contracts/src` for `jsonschema` usage and the module(s) that own it (likely the registry/schema validation). List every workspace crate that calls those functions (`grep -rl "contracts::.*validate\|Registry::.*validate" services crates tools`). These become `features = ["validation"]` consumers.

- [ ] **Step 2 — Gate the dep + module.** In `crates/contracts/Cargo.toml`:

```toml
[dependencies]
jsonschema = { workspace = true, optional = true }
# ... existing prost/serde/serde_json/serde_yaml/rust_decimal/thiserror stay non-optional

[features]
default = ["validation"]
validation = ["dep:jsonschema"]
```

  In `crates/contracts/src/lib.rs`, gate the validation module: `#[cfg(feature = "validation")] pub mod validate;` (use the real module name). Ensure the prost/spec/registry TYPE definitions and their serde impls remain available WITHOUT the feature (only the jsonschema-calling code is gated).

- [ ] **Step 3 — Keep server consumers validating.** For each crate found in Step 1 that needs validation, set its `contracts` dep to `features = ["validation"]` (default-features stays on for them, so this is usually already satisfied — only crates that set `default-features = false` need the explicit feature). `web-ui` keeps `default-features = false` (no validation in the browser).

- [ ] **Step 4 — Verify.**
  - `cargo build -p contracts --no-default-features --target wasm32-unknown-unknown` → exit 0 (types compile to WASM without jsonschema).
  - `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown` → exit 0 (the Task 1 blocker is gone).
  - `cargo test --workspace` EXIT 0 (server-side validation still compiled + tests green — the `validation` feature is on by default for everyone who had it). fmt + clippy clean.

- [ ] **Step 5 — Commit.** Stage the touched Cargo.toml/lib.rs (+ any consumer Cargo.toml). Commit: `refactor(contracts): gate jsonschema validation behind a feature for WASM`.

- [ ] **Step 6 — Fallback note:** If gating proves non-mechanical (validation is entangled with the type defs), STOP and report DONE_WITH_CONCERNS recommending the `contracts-types` sub-crate split instead (move pure serde/prost types into `crates/contracts-types`, have `contracts` re-export them + own validation). Do not force a messy gate.

---

### Task 3: Tailwind + icons (styled UI renders)

Wire the Tailwind asset pipeline and adopt the icon crate (`dioxus-free-icons`). Prove it by rendering a Tailwind-styled element and one icon. NO headless component library in SP1 (spike finding — see Global Constraints); the leaderboard table and login form are built with plain rsx + Tailwind.

**Files:**
- Create: `services/web-ui/assets/tailwind.css` (Tailwind entry), `services/web-ui/tailwind.config.*` (or the Tailwind v4 equivalent per Task-1 findings), `services/web-ui/src/components/mod.rs` + a small demo component
- Modify: `services/web-ui/Cargo.toml` (add `dioxus-free-icons` at the version from Task 1), `services/web-ui/src/app.rs` (mount the Tailwind stylesheet via `asset!`/`document::Stylesheet`)

**Interfaces:**
- Produces: `components::` module with a reusable styled element + the `rank_row_class` helper; Tailwind CSS served; the icon crate rendering.

- [ ] **Step 1 — Adopt the icon crate.** Add `dioxus-free-icons` (Task-1 version, with the icon-pack feature you need, e.g. Heroicons/Lucide) to `web-ui/Cargo.toml`; confirm it builds for BOTH targets (server + `wasm32`). Do NOT add `dioxus-primitives` (dead crates.io placeholder) or `trading-charts-dioxus` (deferred to chart screens) — SP1 needs neither.

- [ ] **Step 2 — Tailwind pipeline.** Follow the Dioxus 0.7 Tailwind guide from Task 1's findings: create the input CSS with the Tailwind directives, generate the output, and reference it in `app.rs` via Dioxus's asset system (`asset!` macro / `document::Stylesheet`). Record the exact build command (e.g. `npx tailwindcss` / the Tailwind v4 CLI / the `dx`-integrated path) — Task 6 bakes it into the Docker build.

- [ ] **Step 3 — Demo component with a test.** In `services/web-ui/src/components/mod.rs`, add a small pure helper that is unit-testable without a renderer — a function that maps a rank to a Tailwind class string:

```rust
/// Row emphasis class for a leaderboard rank: top-3 get a highlight.
pub fn rank_row_class(rank: Option<u32>) -> &'static str {
    match rank {
        Some(1) => "bg-amber-100 font-semibold",
        Some(2) | Some(3) => "bg-amber-50",
        Some(_) => "",
        None => "text-slate-400 italic", // unranked (no backtest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn top_ranks_and_unranked_get_distinct_classes() {
        assert!(rank_row_class(Some(1)).contains("font-semibold"));
        assert_ne!(rank_row_class(Some(2)), rank_row_class(Some(1)));
        assert!(rank_row_class(None).contains("italic"));
        assert_eq!(rank_row_class(Some(9)), "");
    }
}
```

- [ ] **Step 4 — Render a styled element + icon** in the demo component (a Tailwind-styled button + one `dioxus-free-icons` icon) mounted in `App`, to prove the integration compiles for both targets.

- [ ] **Step 5 — Verify.** `cargo test -p web-ui` (the `rank_row_class` test passes). Both build targets green (server + `wasm32`). `cargo test --workspace` EXIT 0; fmt + clippy clean.

- [ ] **Step 6 — Commit.** Commit: `feat(web-ui): Tailwind + icons integration`.

---

### Task 4: Cookie-forwarding auth (server function proxy + login + guard) — SECURITY REVIEW

web-ui authenticates by forwarding the browser's core-api session cookie through `#[server]` functions to core-api. This task builds: a `core_proxy` server helper that reads the inbound cookie and calls core-api; a `login` server function proxying `POST /auth/login`; a `me`/session-check; and a client-side guard that redirects unauthenticated users to the login view.

**Files:**
- Create: `services/web-ui/src/server/mod.rs` + `services/web-ui/src/server/proxy.rs` (server-only; `#[cfg(feature = "server")]`), `services/web-ui/src/api.rs` (the `#[server]` functions), `services/web-ui/src/screens/login.rs`, `services/web-ui/src/auth.rs` (client guard)
- Modify: `services/web-ui/src/app.rs` (routes: `/login`, guarded routes)

**Interfaces:**
- Consumes: Task 1's confirmed request-header API inside `#[server]`; `CORE_API_URL` env (server-side).
- Produces: `#[server] async fn login(username, password, totp) -> Result<bool, ServerFnError>`; `#[server] async fn current_user() -> Result<Option<UserView>, ServerFnError>`; `proxy::forward_get(path) / forward_post(path, body)` that attach the inbound cookie; a `RequireAuth`-style component.

- [ ] **Step 1 — The proxy helper (server-only), with a unit test on the pure part.** `services/web-ui/src/server/proxy.rs`:

```rust
//! Server-only: forward the browser's core-api session cookie to core-api.
//! web-ui stores no credentials; it relays the inbound Cookie header verbatim
//! and passes core-api's Set-Cookie back. core-api stays the auth authority.
#![cfg(feature = "server")]

/// Build the core-api URL for a path. Pure, unit-tested.
pub fn core_url(base: &str, path: &str) -> String {
    format!("{}{}", base.trim_end_matches('/'), path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn core_url_joins_without_double_slash() {
        assert_eq!(core_url("http://core:8080/", "/leaderboard"), "http://core:8080/leaderboard");
    }
}
```

  Add the request-scoped functions using Task 1's confirmed API: read the inbound `Cookie` header via the server context, `reqwest` to `core_url(CORE_API_URL, path)` with that cookie attached, return the body + relay any `Set-Cookie`. Keep the cookie value out of all logs.

- [ ] **Step 2 — `#[server]` auth functions** in `services/web-ui/src/api.rs`. Write the real proxy bodies (no `unimplemented!` in committed code — Task 1 pinned the server-context API):

```rust
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct UserView { pub username: String, pub role: String }

#[server(Login)]
pub async fn login(username: String, password: String, totp: Option<String>) -> Result<bool, ServerFnError> {
    // server-only: proxy POST /auth/login (+ MFA) to core-api via server::proxy,
    // relay Set-Cookie to the browser, return whether auth succeeded. Never log
    // credentials. On failure no cookie is set.
    ...
}

#[server(CurrentUser)]
pub async fn current_user() -> Result<Option<UserView>, ServerFnError> {
    // proxy GET /auth/me with the forwarded cookie; None if unauthenticated.
    ...
}
```

- [ ] **Step 3 — Login screen** (`screens/login.rs`): a form (username/password/optional TOTP) that calls `login(...)` and on success navigates to the leaderboard; on failure shows an inline error. Styled with Tailwind (plain rsx form controls — no component library). Never store the password in a signal longer than the submit.

- [ ] **Step 4 — Guard** (`auth.rs`): a component/hook using `use_server_future(current_user)`; if `None`, redirect to `/login`; else render children. Extract the decision into a pure fn for testing:

```rust
use crate::api::UserView;
// (Route type from app.rs)
pub fn redirect_if_anon(user: &Option<UserView>) -> bool {
    user.is_none()
}
```

  Wrap the protected routes in `app.rs`.

- [ ] **Step 5 — Tests.** Unit-test `core_url` and `redirect_if_anon` (`Some` → false, `None` → true). Full auth round-trip is a manual/integration check in Task 6 (needs a running core-api).

- [ ] **Step 6 — Verify + commit.** Both targets build; `cargo test --workspace` EXIT 0; fmt + clippy clean. Commit: `feat(web-ui): cookie-forwarding auth (login proxy + guard)`.

- [ ] **Step 7 — SECURITY REVIEW.** Controller dispatches `security-reviewer` over this task: the cookie/credentials are never logged; web-ui adds no auth logic of its own (pure forward); the proxy can't be tricked into forwarding to a non-core-api host (CORE_API_URL is server-config, not client-supplied); no open redirect in the login-success navigation; CSRF token forwarded where core-api requires it for the mutating `/auth/login`.

---

### Task 5: Leaderboard server function + screen (the pilot)

The read-only pilot screen: a `#[server]` function proxies `GET /leaderboard` (cookie-forwarded) and the screen renders the ranked table with Tailwind, every raw metric shown, `entry_cash_flow` clearly labeled display-only (not P&L), unranked strategies visually distinct.

**Files:**
- Create: `services/web-ui/src/screens/leaderboard.rs`, and a `LeaderboardEntry` view struct in `services/web-ui/src/api.rs` (mirrors core-api's JSON: `rank: Option<u32>`, `id`, `sharpe/total_return_pct/max_drawdown_pct: Option<String>`, `num_trades: Option<i64>`, `entry_cash_flow: String`, `score: Option<String>`)
- Modify: `services/web-ui/src/app.rs` (route `/` or `/leaderboard` → the screen, behind the guard)

**Interfaces:**
- Consumes: Task 4's proxy; the `GET /leaderboard` JSON shape from part 1.
- Produces: `#[server] async fn leaderboard() -> Result<Vec<LeaderboardEntry>, ServerFnError>`; the `Leaderboard` screen component.

- [ ] **Step 1 — View type + server fn** in `api.rs`:

```rust
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct LeaderboardEntry {
    pub rank: Option<u32>,
    pub id: String,
    pub sharpe: Option<String>,
    pub total_return_pct: Option<String>,
    pub max_drawdown_pct: Option<String>,
    pub num_trades: Option<i64>,
    pub entry_cash_flow: String,
    pub score: Option<String>,
}

#[server(GetLeaderboard)]
pub async fn leaderboard() -> Result<Vec<LeaderboardEntry>, ServerFnError> {
    // proxy GET /leaderboard with the forwarded cookie; deserialize the array.
    // (server-only body; concrete, no unimplemented!)
}
```

- [ ] **Step 2 — Pure display helpers with tests** in `leaderboard.rs`:

```rust
/// How a metric cell renders when the value is absent (no backtest).
pub fn metric_cell(v: &Option<String>) -> String {
    v.clone().unwrap_or_else(|| "—".to_string())
}

/// The rank cell: number, or "—" (unranked = no backtest).
pub fn rank_cell(rank: Option<u32>) -> String {
    rank.map(|r| r.to_string()).unwrap_or_else(|| "—".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn absent_metrics_render_as_dash() {
        assert_eq!(metric_cell(&None), "—");
        assert_eq!(metric_cell(&Some("1.5".into())), "1.5");
        assert_eq!(rank_cell(None), "—");
        assert_eq!(rank_cell(Some(2)), "2");
    }
}
```

- [ ] **Step 3 — The screen.** Render a Tailwind table: columns Rank, Strategy, Score, Sharpe, Return %, Max DD %, Trades, and **"Entry cash flow"** (with a tooltip/subtext: "attributed entry legs only — not realized P&L; see roadmap"). Use `use_server_future(leaderboard)`; loading + error states; `rank_row_class` (Task 3) for row emphasis; unranked rows visually muted. No money value is parsed to f64 — all metric strings render verbatim.

- [ ] **Step 4 — Route it** behind the auth guard in `app.rs` as the default authenticated screen.

- [ ] **Step 5 — Verify.** `cargo test -p web-ui` (display-helper tests pass); both targets build; `cargo test --workspace` EXIT 0; fmt + clippy clean.

- [ ] **Step 6 — Commit.** Commit: `feat(web-ui): confidence leaderboard screen`.

---

### Task 6: Dockerfile + k8s + Tilt + local deploy verify

Package web-ui: a Docker build that runs the wasm/dx client build + Tailwind + the server binary, a k8s Deployment + Service, the local overlay + Tiltfile wiring, and a live verification against the running cluster. Also handles the `common` health-route coexistence if Task 1 deferred it.

**Files:**
- Create: `services/web-ui/Dockerfile` (or a new stage — web-ui needs dx + wasm target + tailwind, distinct from the plain-service Dockerfile), `services/web-ui/README.md`
- Modify: `deploy/k8s/base/services.yaml` (web-ui Deployment + Service), `deploy/k8s/overlays/local/kustomization.yaml` (image tag), `Tiltfile` (add web-ui — note its build differs from the `SERVICE=` arg pattern), possibly `crates/common/src/server.rs` (expose a health `Router` if Task 1.4 needs it) + `services/web-ui/src/main.rs` (merge health routes into the Dioxus axum server).

**Interfaces:**
- Consumes: everything above; `CORE_API_URL` env; the health-router decision from Task 1.4.

- [ ] **Step 1 — Health coexistence.** If Task 1.4 chose the custom-axum-server path, implement it now: build the axum Router via `serve_dioxus_application(...)`, `.merge()` the platform health routes so `/healthz`/`/readyz`/`/metrics` work, bind the standard `BIND_ADDR`. If `common::server` only offers `run_service` (binds internally), add a small additive `common::server::health_router() -> axum::Router` that returns the health routes without binding, and use it here (keep `run_service` working via that helper). Add/adjust a unit test for any new `common` helper.

- [ ] **Step 2 — Dockerfile.** A multi-stage build: base with Rust + `rustup target add wasm32-unknown-unknown` + `dx` (dioxus-cli, pinned to Task 1's version) + node/npx for Tailwind (or the confirmed Tailwind path); run the client/Tailwind build then the server build (`dx build --platform web` + `cargo build --release -p web-ui --features server`, per Task 1's confirmed commands); runtime stage copies the server binary + the built web assets. The librdkafka builder deps are irrelevant here (web-ui has no bus dep) — keep the image lean. Document the differences from the plain Dockerfile in the README.

- [ ] **Step 3 — k8s + Tilt.** Add web-ui Deployment + Service to `services.yaml` mirroring a sibling (env: `CORE_API_URL=http://core-api:8080`; `BIND_ADDR`; NO new secret). Add the local-overlay image tag. Wire into the Tiltfile — because web-ui's Docker build differs from the shared `SERVICE=`-arg image, give it its own `docker_build` with its own Dockerfile/context rather than the `services` loop. `kubectl kustomize deploy/k8s/overlays/local` must render web-ui and stay valid on all overlays.

- [ ] **Step 4 — README** (`services/web-ui/README.md`): what it is (Dioxus SSR, cookie-forwarding proxy, zero trading logic), the UI stack, `CORE_API_URL`, the dx/wasm/Tailwind build, and that it coexists with (does not replace) `web/` until SP5.

- [ ] **Step 5 — Local deploy verify.** `cargo test --workspace` EXIT 0. Then bring web-ui up on the existing k3d cluster (`tilt up`/`tilt ci` — the cluster from the MCP-server deploy is reusable). Port-forward web-ui; confirm `/healthz` → 200, the app HTML renders, and — with a logged-in core-api session — the leaderboard screen loads real data (or an empty/"no strategies" state if none). Document the result (and any dx-in-Docker issues) in the report. If a live cluster run isn't possible, build the image locally (`docker build`) to prove the Dockerfile, and say so.

- [ ] **Step 6 — Commit.** Commit: `chore(web-ui): Dockerfile, k8s manifest, Tilt wiring + local deploy`.

---

## Notes for the executor

- Sequential; each task depends on the prior. **Task 1 is a spike** — its "Foundation Findings" report pins versions/APIs/commands that Tasks 2–6 rely on; thread those findings into each later dispatch. If Task 1 finds a hard blocker (e.g. `trading-charts-dioxus` unpublished, or Dioxus 0.7 fullstack can't do custom-axum + health merge), STOP and surface it before continuing.
- **Security review** on Task 4 (auth/cookie forwarding). Whole-branch review at the end (most capable model), then `superpowers:finishing-a-development-branch`.
- **React `web/` is untouched.** This adds a parallel service; SP5 (a later sub-project) does the cutover.
- The leaderboard renders `entry_cash_flow` as an explicitly-labeled display column, never as P&L (honoring the part-1 correction). Real live-P&L is a separate queued slice (close-leg/bracket-child lineage attribution).
- WASM builds are part of the gate for Tasks 1–5: a green `cargo test --workspace` is necessary but NOT sufficient — also confirm `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown` exit 0.
- After each task: append `Task N: complete (...)` to `.superpowers/sdd/progress.md`.
