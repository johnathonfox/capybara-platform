# MCP Server Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Expose the platform's read + gated-action surface to an AI/MCP client over an HTTP/SSE MCP server (`services/mcp-server`), a thin deterministic translator that maps every action 1:1 to an existing core-api endpoint so the risk gate always executes.

**Architecture:** New Rust service. MCP protocol via the official `rmcp` SDK over its Streamable-HTTP transport, mounted as a tower service inside the standard `common::run_service` axum app. Read tools proxy core-api over HTTP (service-to-service `Authorization: Bearer <BOT_SERVICE_TOKEN>`); the bars tool reads TimescaleDB directly via the shared `marketdata-store` crate. Action tools are compiled into a separate router that is only combined into the handler when `MCP_ACTIONS_ENABLED=true` — unarmed, they are not advertised or callable. Two small additive core-api GET endpoints (`/orders`, `/account/portfolio-history`) back two of the read tools. Design spec: `docs/superpowers/specs/2026-07-23-mcp-server-design.md`.

**Tech Stack:** Rust (tokio, axum 0.8, rmcp, reqwest, sqlx, rust_decimal, serde), `common`, `marketdata-store`, `contracts`.

## Global Constraints

- **Thin translator, zero trading logic.** Every action tool maps to exactly one existing core-api endpoint; the deterministic risk gate in core-api executes every order. No order/risk/spec logic lives in `mcp-server`.
- **One order path.** `submit_order` → core-api `POST /orders` only. No direct broker/vendor calls from `mcp-server` (bars are the only direct data read, TimescaleDB, never a vendor API).
- **Money is never a float.** Decimal strings on the wire; `rust_decimal::Decimal` in code. Passthrough of Alpaca portfolio-history JSON is display-only telemetry, never parsed into an execution input.
- **Actions off by default.** `MCP_ACTIONS_ENABLED` default `false`; action tools must be absent from `list_tools` and uncallable when unarmed.
- **Two-layer auth.** The MCP HTTP endpoint requires bearer `MCP_API_TOKEN` (reject unauthenticated with 401); the server authenticates to core-api with `BOT_SERVICE_TOKEN`. Both from env; **never** in code, manifests, or logs. Fail closed when a required token is unset (serve health only; log a warning that names the missing var, never its value).
- **No secrets in logs.** Never log `MCP_API_TOKEN`, `BOT_SERVICE_TOKEN`, or any `Authorization` header value.
- **Additive only.** New service + two new core-api GET routes. No proto/schema/topic/fixture mutated. New core-api routes sit behind the existing `require_auth` wrap (they join `submit::router`).
- **Verify with `cargo test --workspace` and CHECK THE EXIT CODE** (a grep for "test result" masks compile failures; `cargo check` skips `#[cfg(test)]`). `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` clean at every commit.
- **Stage only changed files** (NEVER `git add -A` — tracked secret env files). Conventional commits, attribution disabled. Branch: `mcp-server` (already created).

---

### Task 1: core-api `GET /orders` (list from `oms_orders`)

Adds the order-list read endpoint the `list_orders` MCP tool needs. Lives in the submit module (has the `PgPool`), so it inherits the existing auth wrap via `submit::router` → `protected_extra`. `oms_orders` columns: `order_id, broker_order_id, instrument_id, side smallint, status smallint, origin smallint, qty numeric, filled_qty numeric, avg_fill_px numeric?, limit_px numeric?, reason text, ts_ns bigint, updated_at`. Side/Status/Origin are the prost enums `contracts::proto::orders::{Side, Status, Origin}` (map ints → `as_str_name()` for a friendly, stable name; unknown ints → the numeric string so nothing is silently dropped).

**Files:**
- Create: `services/core-api/src/submit/orders.rs`
- Modify: `services/core-api/src/submit/http.rs` (add route + import), `services/core-api/src/submit.rs` (add `pub mod orders;` where the submit submodules are declared)
- Test: unit tests inside `services/core-api/src/submit/orders.rs`.

**Interfaces:**
- Produces: `submit::orders::{OrderView, OrderRow, order_row_to_view}` and the `GET /orders` route (optional `?status=<name>` filter, `?limit=<n>` default 100 max 500).

- [ ] **Step 1: Write the failing test** — add to a new `services/core-api/src/submit/orders.rs`:

```rust
//! `GET /orders`: the read side of the OMS projection. Backs the MCP
//! `list_orders` tool. Pure row→view mapping (unit-tested) + the DB query
//! shell. Money stays decimal strings; enum smallints render to their stable
//! proto name (`Side::Buy` → "SIDE_BUY"), unknown ints fall back to the number.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use contracts::proto::orders::{Origin, Side, Status};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::submit::SubmitState;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OrderView {
    pub order_id: String,
    pub broker_order_id: String,
    pub instrument_id: String,
    pub side: String,
    pub status: String,
    pub origin: String,
    pub qty: String,
    pub filled_qty: String,
    pub avg_fill_px: Option<String>,
    pub limit_px: Option<String>,
    pub reason: String,
    pub ts_ns: i64,
}

/// One `oms_orders` row's typed columns, decoupled from sqlx so the mapping is
/// unit-testable without a database.
pub struct OrderRow {
    pub order_id: String,
    pub broker_order_id: String,
    pub instrument_id: String,
    pub side: i16,
    pub status: i16,
    pub origin: i16,
    pub qty: Decimal,
    pub filled_qty: Decimal,
    pub avg_fill_px: Option<Decimal>,
    pub limit_px: Option<Decimal>,
    pub reason: String,
    pub ts_ns: i64,
}

fn side_name(v: i16) -> String {
    Side::try_from(v as i32)
        .map(|s| s.as_str_name().to_string())
        .unwrap_or_else(|_| v.to_string())
}
fn status_name(v: i16) -> String {
    Status::try_from(v as i32)
        .map(|s| s.as_str_name().to_string())
        .unwrap_or_else(|_| v.to_string())
}
fn origin_name(v: i16) -> String {
    Origin::try_from(v as i32)
        .map(|o| o.as_str_name().to_string())
        .unwrap_or_else(|_| v.to_string())
}

pub fn order_row_to_view(r: OrderRow) -> OrderView {
    OrderView {
        order_id: r.order_id,
        broker_order_id: r.broker_order_id,
        instrument_id: r.instrument_id,
        side: side_name(r.side),
        status: status_name(r.status),
        origin: origin_name(r.origin),
        qty: r.qty.to_string(),
        filled_qty: r.filled_qty.to_string(),
        avg_fill_px: r.avg_fill_px.map(|d| d.to_string()),
        limit_px: r.limit_px.map(|d| d.to_string()),
        reason: r.reason,
        ts_ns: r.ts_ns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_enums_to_names_and_money_to_strings() {
        let row = OrderRow {
            order_id: "o1".into(),
            broker_order_id: "b1".into(),
            instrument_id: "BTC-USD.X".into(),
            side: Side::Buy as i16,
            status: Status::Filled as i16,
            origin: Origin::Manual as i16,
            qty: Decimal::new(1, 3),        // 0.001
            filled_qty: Decimal::new(1, 3), // 0.001
            avg_fill_px: Some(Decimal::new(658062, 1)), // 65806.2
            limit_px: None,
            reason: String::new(),
            ts_ns: 42,
        };
        let v = order_row_to_view(row);
        assert_eq!(v.side, Side::Buy.as_str_name());
        assert_eq!(v.status, Status::Filled.as_str_name());
        assert_eq!(v.origin, Origin::Manual.as_str_name());
        assert_eq!(v.qty, "0.001");
        assert_eq!(v.avg_fill_px.as_deref(), Some("65806.2"));
        assert_eq!(v.limit_px, None);
    }

    #[test]
    fn unknown_enum_int_falls_back_to_number_not_dropped() {
        assert_eq!(side_name(99), "99");
    }
}
```

- [ ] **Step 2: Run the test to verify it fails** — register the module (in `services/core-api/src/submit.rs` add `pub mod orders;`), then `cargo test -p core-api maps_enums_to_names`. Expected: the two unit tests compile and PASS in isolation once the enum mapping is present (they exercise only the pure mapper).

- [ ] **Step 3: Add the query shell + route.** In `services/core-api/src/submit/orders.rs` add:

```rust
#[derive(Debug, Deserialize)]
pub struct OrdersQuery {
    /// Optional case-insensitive proto status name (e.g. "filled", "accepted").
    pub status: Option<String>,
    /// Row cap; defaults to 100, hard-capped at 500 (no unbounded scans).
    pub limit: Option<i64>,
}

fn parse_status_filter(name: &str) -> Option<i16> {
    let upper = name.trim().to_uppercase();
    // Accept both "FILLED" and "STATUS_FILLED".
    let candidate = if upper.starts_with("STATUS_") {
        upper
    } else {
        format!("STATUS_{upper}")
    };
    (0..=64)
        .filter_map(|i| Status::try_from(i).ok())
        .find(|s| s.as_str_name() == candidate)
        .map(|s| s as i16)
}

pub async fn list_orders(
    State(st): State<SubmitState>,
    Query(q): Query<OrdersQuery>,
) -> axum::response::Response {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let status_filter = match q.status.as_deref() {
        Some(name) => match parse_status_filter(name) {
            Some(code) => Some(code),
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("unknown status filter: {name}") })),
                )
                    .into_response();
            }
        },
        None => None,
    };

    let rows = sqlx::query_as::<_, (String, String, String, i16, i16, i16, Decimal, Decimal, Option<Decimal>, Option<Decimal>, String, i64)>(
        "SELECT order_id, broker_order_id, instrument_id, side, status, origin, \
                qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns \
         FROM oms_orders \
         WHERE ($1::smallint IS NULL OR status = $1) \
         ORDER BY updated_at DESC LIMIT $2",
    )
    .bind(status_filter)
    .bind(limit)
    .fetch_all(&st.pool)
    .await;

    match rows {
        Ok(rows) => {
            let views: Vec<OrderView> = rows
                .into_iter()
                .map(|(order_id, broker_order_id, instrument_id, side, status, origin, qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns)| {
                    order_row_to_view(OrderRow {
                        order_id, broker_order_id, instrument_id, side, status, origin,
                        qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns,
                    })
                })
                .collect();
            (StatusCode::OK, Json(views)).into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": format!("list_orders: {e}") })),
        )
            .into_response(),
    }
}
```

  Then register the route in `services/core-api/src/submit/http.rs`'s `router` fn: the `POST /orders` place handler already exists on that path, so add `.get(...)` to the same route entry:

```rust
        .route("/orders", post(place).get(crate::submit::orders::list_orders))
```

- [ ] **Step 4: Add a postgres-gated integration test** mirroring the repo's `#[ignore]` DB-IT pattern (see other core-api DB tests): insert one `oms_orders` row, call `list_orders`, assert one mapped `OrderView`. Mark `#[ignore]` (runs only with a live DB in CI's postgres job). Keep it minimal.

- [ ] **Step 5: Verify + commit.** `cargo test --workspace` EXIT 0; fmt + clippy clean. Stage only the files you touched (`git add services/core-api/src/submit/orders.rs services/core-api/src/submit/http.rs services/core-api/src/submit.rs`) and commit: `feat(core-api): add GET /orders list endpoint from oms_orders`.

---

### Task 2: core-api `GET /account/portfolio-history` (Alpaca proxy)

Backs the `get_portfolio_history` MCP tool. Keeps the vendor call inside core-api (CLAUDE.md: only core-api/feed-handlers touch vendors). Adds one method to `TradingClient` and one handler on `submit::router`. Alpaca `GET /v2/account/portfolio/history` returns display-only chart JSON — pass the body through verbatim as `serde_json::Value`; never parse into an execution input.

**Files:**
- Modify: `services/core-api/src/submit/alpaca.rs` (add `portfolio_history_query` + `get_portfolio_history`)
- Modify: `services/core-api/src/submit/http.rs` (add handler + route)
- Test: unit test the query-pair builder in `alpaca.rs`.

**Interfaces:**
- Consumes: `TradingClient::auth`, `self.client`, `self.base` (confirm the base-URL field name used by the other GET methods in `alpaca.rs` and reuse it).
- Produces: `TradingClient::get_portfolio_history(period, timeframe) -> Result<serde_json::Value, VendorError>`; route `GET /account/portfolio-history?period=&timeframe=`.

- [ ] **Step 1: Write the failing test** — in `services/core-api/src/submit/alpaca.rs` add a pure query-pair helper + test:

```rust
/// Query pairs for `GET /v2/account/portfolio/history`. Both params optional;
/// Alpaca applies its own defaults when omitted. Display-only telemetry.
pub(crate) fn portfolio_history_query(
    period: Option<&str>,
    timeframe: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut q = Vec::new();
    if let Some(p) = period {
        q.push(("period", p.to_string()));
    }
    if let Some(t) = timeframe {
        q.push(("timeframe", t.to_string()));
    }
    q
}

#[cfg(test)]
mod portfolio_history_tests {
    use super::*;

    #[test]
    fn builds_only_supplied_params() {
        assert_eq!(portfolio_history_query(None, None), Vec::<(&str, String)>::new());
        assert_eq!(
            portfolio_history_query(Some("1M"), Some("1D")),
            vec![("period", "1M".to_string()), ("timeframe", "1D".to_string())]
        );
    }
}
```

- [ ] **Step 2: Run to verify it fails** — `cargo test -p core-api portfolio_history`. Expected: FAIL (helper not yet present) → passes once added.

- [ ] **Step 3: Add the client method.** In `impl TradingClient` in `alpaca.rs`:

```rust
    /// Alpaca portfolio history (`GET /v2/account/portfolio/history`). Returns
    /// the vendor JSON verbatim — display-only chart data, never an execution
    /// input, so it is not parsed into decimals here.
    pub async fn get_portfolio_history(
        &self,
        period: Option<&str>,
        timeframe: Option<&str>,
    ) -> Result<serde_json::Value, VendorError> {
        let url = format!("{}/v2/account/portfolio/history", self.base);
        let resp = self
            .auth(self.client.get(&url))
            .query(&portfolio_history_query(period, timeframe))
            .send()
            .await?;
        let value = resp.error_for_status()?.json::<serde_json::Value>().await?;
        Ok(value)
    }
```

- [ ] **Step 4: Add the handler + route.** In `submit/http.rs`:

```rust
#[derive(Debug, serde::Deserialize)]
struct PortfolioHistoryQuery {
    period: Option<String>,
    timeframe: Option<String>,
}

async fn portfolio_history(
    State(st): State<SubmitState>,
    axum::extract::Query(q): axum::extract::Query<PortfolioHistoryQuery>,
) -> axum::response::Response {
    match st
        .client
        .get_portfolio_history(q.period.as_deref(), q.timeframe.as_deref())
        .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, format!("portfolio_history: {e}")),
    }
}
```

  Register in `router`: `.route("/account/portfolio-history", get(portfolio_history))`.

- [ ] **Step 5: Verify + commit.** `cargo test --workspace` EXIT 0; fmt + clippy clean. Commit only the two touched files: `feat(core-api): add GET /account/portfolio-history proxy`.

---

### Task 3: `mcp-server` scaffold — crate, config, core-api client (+ rmcp research spike)

Stand up the new service: it boots the standard runtime (health/metrics), loads config, and holds a `CoreApiClient` that attaches the `BOT_SERVICE_TOKEN` bearer to core-api requests. **No MCP tools or transport yet** — those are Tasks 4–6. This task also pins `rmcp` and confirms its Streamable-HTTP + multi-router API for the later tasks.

**Files:**
- Create: `services/mcp-server/Cargo.toml`, `services/mcp-server/src/main.rs`, `services/mcp-server/src/config.rs`, `services/mcp-server/src/core_client.rs`
- Modify: root `Cargo.toml` (add `services/mcp-server` member + `rmcp`/`reqwest`/`schemars` in `[workspace.dependencies]` as needed)

**Interfaces:**
- Produces: `McpConfig`, `CoreApiClient::{new, authed, get, get_with_query, post_json}`.

- [ ] **Step 1: Research spike (rmcp).** Confirm on crates.io / docs.rs the current `rmcp` version and the exact feature flags for: the `#[tool_router]`/`#[tool]`/`#[tool_handler]` macros, the Streamable-HTTP server transport (`transport-streamable-http-server`), and `LocalSessionManager`. Confirm the **multi-router** pattern Task 5 needs (two `#[tool_router(router = <name>)]` impl blocks combined into one, and `#[tool_handler(router = self.<field>)]`). Record the confirmed version + feature list + exact combine syntax in the task report. **If Streamable-HTTP or the multi-router combine is unavailable in the current release,** stop and report DONE_WITH_CONCERNS with the specific gap and the fallback (hand-rolled JSON-RPC-over-SSE via axum, or a single router that errors action calls when disabled) — do not silently diverge from the plan.

- [ ] **Step 2: Create the crate.** `services/mcp-server/Cargo.toml`:

```toml
[package]
name = "mcp-server"
version.workspace = true
edition.workspace = true

[dependencies]
common = { workspace = true }
marketdata-store = { workspace = true }
spec-engine = { workspace = true }
contracts = { workspace = true }
rmcp = { workspace = true }
reqwest = { workspace = true }
tokio = { workspace = true }
axum = { workspace = true }
serde = { workspace = true }
serde_json = { workspace = true }
rust_decimal = { workspace = true }
schemars = { workspace = true }
thiserror = { workspace = true }
tracing = { workspace = true }
anyhow = { workspace = true }
```

  Add to root `Cargo.toml` `members`: `"services/mcp-server",`. In `[workspace.dependencies]` add (pin to the versions confirmed in Step 1; reuse `reqwest`/`schemars` entries if they already exist — prefer `rmcp::schemars` in code to avoid a version split): `rmcp = { version = "<confirmed>", features = ["server", "macros", "transport-streamable-http-server"] }`, `reqwest = { version = "0.12", features = ["json"] }`, `schemars = "<match rmcp>"`.

- [ ] **Step 3: Write config with a passing test.** `services/mcp-server/src/config.rs`:

```rust
//! Env-driven config. Secrets (MCP_API_TOKEN, BOT_SERVICE_TOKEN) are read but
//! NEVER logged. Fail-closed posture is enforced by the caller (main): missing
//! required tokens => health-only, warn naming the var (not the value).

use common::config::env_or;

#[derive(Debug, Clone)]
pub struct McpConfig {
    pub core_api_url: String,
    pub actions_enabled: bool,
    /// Bearer required on the MCP endpoint. `None` => serve health only.
    pub api_token: Option<String>,
    /// Bearer sent to core-api. `None` => serve health only.
    pub bot_service_token: Option<String>,
}

fn env_bool(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(v) => matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes"),
        Err(_) => default,
    }
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.filter(|s| !s.trim().is_empty())
}

impl McpConfig {
    pub fn from_env() -> Self {
        Self {
            core_api_url: env_or("CORE_API_URL", "http://localhost:8080"),
            actions_enabled: env_bool("MCP_ACTIONS_ENABLED", false),
            api_token: non_empty(std::env::var("MCP_API_TOKEN").ok()),
            bot_service_token: non_empty(std::env::var("BOT_SERVICE_TOKEN").ok()),
        }
    }

    /// The MCP endpoint can only serve when both bearer tokens are present.
    pub fn can_serve_mcp(&self) -> bool {
        self.api_token.is_some() && self.bot_service_token.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(api: Option<&str>, bot: Option<&str>) -> McpConfig {
        McpConfig {
            core_api_url: "http://x".into(),
            actions_enabled: false,
            api_token: api.map(|s| s.to_string()),
            bot_service_token: bot.map(|s| s.to_string()),
        }
    }

    #[test]
    fn cannot_serve_mcp_without_both_tokens() {
        assert!(!cfg(None, None).can_serve_mcp());
        assert!(!cfg(Some("a"), None).can_serve_mcp());
        assert!(!cfg(None, Some("b")).can_serve_mcp());
        assert!(cfg(Some("a"), Some("b")).can_serve_mcp());
    }
}
```

  (Confirm `common::config::env_or` exists — it is used by `services/core-api/src/main.rs`. The `env_bool` helper is local on purpose to avoid inventing a `common` API.)

- [ ] **Step 4: Run config test** — `cargo test -p mcp-server can_serve_mcp`. Expected PASS.

- [ ] **Step 5: Write the core-api client with a passing request-builder test.** `services/mcp-server/src/core_client.rs`:

```rust
//! Thin authenticated HTTP client to core-api. Attaches the service bearer to
//! every request; carries zero trading logic. The request builder is pure and
//! unit-tested (no network).

use reqwest::{Client, Method, RequestBuilder};

#[derive(Clone)]
pub struct CoreApiClient {
    client: Client,
    base_url: String,
    bot_service_token: String,
}

impl CoreApiClient {
    pub fn new(base_url: String, bot_service_token: String) -> Self {
        Self { client: Client::new(), base_url, bot_service_token }
    }

    /// Build an authenticated request to `base_url + path`. Pure — no send.
    pub fn authed(&self, method: Method, path: &str) -> RequestBuilder {
        let url = format!("{}{}", self.base_url.trim_end_matches('/'), path);
        self.client
            .request(method, url)
            .bearer_auth(&self.bot_service_token)
    }

    pub async fn get(&self, path: &str) -> reqwest::Result<reqwest::Response> {
        self.authed(Method::GET, path).send().await
    }

    pub async fn get_with_query(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> reqwest::Result<reqwest::Response> {
        self.authed(Method::GET, path).query(query).send().await
    }

    pub async fn post_json(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> reqwest::Result<reqwest::Response> {
        self.authed(Method::POST, path).json(body).send().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authed_sets_url_and_bearer() {
        let c = CoreApiClient::new("http://core:8080/".into(), "sekret".into());
        let req = c.authed(Method::GET, "/positions").build().unwrap();
        assert_eq!(req.url().as_str(), "http://core:8080/positions");
        let auth = req.headers().get(reqwest::header::AUTHORIZATION).unwrap();
        assert_eq!(auth, "Bearer sekret");
    }
}
```

- [ ] **Step 6: Write `main.rs` (health-only boot for now).** `services/mcp-server/src/main.rs`:

```rust
//! MCP server: a thin, deterministic translator exposing the platform's read +
//! gated-action surface over MCP (Streamable-HTTP). Tools land in Tasks 4-6;
//! this boot serves health/metrics and logs its posture.

mod config;
mod core_client;

use config::McpConfig;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cfg = McpConfig::from_env();
    if !cfg.can_serve_mcp() {
        tracing::warn!(
            "MCP endpoint disabled: set MCP_API_TOKEN and BOT_SERVICE_TOKEN to enable (serving health only)"
        );
    }
    tracing::info!(actions_enabled = cfg.actions_enabled, "mcp-server posture");
    // Task 6 merges the MCP router here; for now, health/metrics only.
    common::run_service("mcp-server", axum::Router::new()).await
}
```

- [ ] **Step 7: Verify + commit.** `cargo test --workspace` EXIT 0; `cargo run -p mcp-server` boots and `/healthz` returns 200 (spot-check, then stop it); fmt + clippy clean. Commit only the new/changed files: `feat(mcp-server): scaffold service, config, and core-api client`.

---

### Task 4: Read tools (always on)

Add the read MCP tools as methods on a `Server` handler struct, each mapping to a `CoreApiClient` call (or, for bars, `marketdata_store::fetch_bars`). Build these in one `#[tool_router(router = read_router)]` impl so Task 5's action tools can live in a second router. Tool logic is thin: call downstream, pass JSON through (`get_portfolio` merges two calls). Unit-test the request-shaping helpers and the merge/bar mapping directly (no live core-api needed).

**Files:**
- Create: `services/mcp-server/src/server.rs` (the `Server` struct + read tools), `services/mcp-server/src/tools/mod.rs`, `services/mcp-server/src/tools/read.rs` (param structs + pure helpers), `services/mcp-server/src/bars.rs` (BarView mapping)
- Modify: `services/mcp-server/src/main.rs` (`mod server; mod tools; mod bars;`)

**Interfaces:**
- Consumes: `CoreApiClient`, `marketdata_store::{PgConfig, connect, fetch_bars}`, `spec_engine::Bar`.
- Produces: `Server` (read tools: `list_strategies`, `get_strategy`, `list_promotions`, `get_portfolio`, `list_positions`, `get_account`, `get_bars`, `list_orders`, `get_portfolio_history`), `bars::bar_to_view`, `tools::read::merge_portfolio`.

- [ ] **Step 1: Write the bars view + a passing test.** `services/mcp-server/src/bars.rs`:

```rust
//! Map `spec_engine::Bar` (Decimal OHLCV) to a JSON-friendly view with decimal
//! strings — money is never a float on the wire.
use serde::Serialize;
use spec_engine::Bar;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BarView {
    pub ts_ns: i64,
    pub open: String,
    pub high: String,
    pub low: String,
    pub close: String,
    pub volume: String,
}

pub fn bar_to_view(b: &Bar) -> BarView {
    BarView {
        ts_ns: b.ts_ns,
        open: b.open.to_string(),
        high: b.high.to_string(),
        low: b.low.to_string(),
        close: b.close.to_string(),
        volume: b.volume.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    #[test]
    fn renders_ohlcv_as_decimal_strings() {
        let b = Bar {
            open: Decimal::new(100, 0),
            high: Decimal::new(1105, 1),
            low: Decimal::new(99, 0),
            close: Decimal::new(101, 0),
            volume: Decimal::new(5, 0),
            ts_ns: 7,
        };
        let v = bar_to_view(&b);
        assert_eq!(v.high, "110.5");
        assert_eq!(v.ts_ns, 7);
    }
}
```

- [ ] **Step 2: Run** — `cargo test -p mcp-server bar_to_view` (after adding `mod bars;`). Expected PASS.

- [ ] **Step 3: Define tool param structs + a merge helper with a passing test.** `services/mcp-server/src/tools/mod.rs` = `pub mod read;` (and `pub mod action;` added in Task 5). `services/mcp-server/src/tools/read.rs`:

```rust
//! Read-tool parameter shapes (JsonSchema for MCP advertisement) and pure
//! helpers that don't need a live downstream.
use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct GetStrategyParams {
    /// Strategy id.
    pub id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct ListStrategiesParams {
    /// Optional status filter passed through to core-api.
    pub status: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct GetBarsParams {
    pub instrument_id: String,
    /// Bar span, e.g. "1m". Defaults to "1m".
    pub span: Option<String>,
    pub from_ns: i64,
    pub to_ns: i64,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct ListOrdersParams {
    pub status: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct PortfolioHistoryParams {
    pub period: Option<String>,
    pub timeframe: Option<String>,
}

/// Merge core-api `/positions` (array) + `/account/equity` (object) into one
/// portfolio object. Pure — the two JSON bodies come from the caller.
pub fn merge_portfolio(positions: serde_json::Value, account: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "positions": positions, "account": account })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_portfolio_nests_both_payloads() {
        let pos = serde_json::json!([{ "instrument_id": "BTC-USD.X", "qty": "0.001" }]);
        let acct = serde_json::json!({ "equity": "100000", "last_equity": "99000" });
        let merged = merge_portfolio(pos.clone(), acct.clone());
        assert_eq!(merged["positions"], pos);
        assert_eq!(merged["account"]["equity"], "100000");
    }
}
```

- [ ] **Step 4: Run** — `cargo test -p mcp-server merge_portfolio`. Expected PASS.

- [ ] **Step 5: Write the `Server` handler + read tools.** `services/mcp-server/src/server.rs` (reconcile the rmcp import paths / wrapper types / `ErrorData` constructor / `ToolRouter` path with the version pinned in Task 3):

```rust
//! The MCP server handler. Holds the downstream clients and hosts the tool
//! methods. Read tools live in `read_router`; action tools (Task 5) in
//! `action_router`. Zero trading logic — every tool is a thin translator.

use std::sync::Arc;

use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::{tool, tool_router};
use sqlx::PgPool;

use crate::bars::bar_to_view;
use crate::core_client::CoreApiClient;
use crate::tools::read::*;

#[derive(Clone)]
pub struct Server {
    pub core: CoreApiClient,
    /// TimescaleDB pool for the bars tool; None if unconfigured/unreachable.
    pub bars_pool: Option<Arc<PgPool>>,
    pub tool_router: rmcp::handler::server::router::tool::ToolRouter<Self>,
}

fn tool_err(msg: impl Into<String>) -> rmcp::ErrorData {
    rmcp::ErrorData::internal_error(msg.into(), None)
}

/// Decode a core-api response; on non-2xx, surface its status + body so the MCP
/// client sees the real verdict (e.g. a 422 risk rejection), never a silent OK.
async fn passthrough(resp: reqwest::Response) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
    let status = resp.status();
    let body = resp
        .json::<serde_json::Value>()
        .await
        .map_err(|e| tool_err(format!("decode: {e}")))?;
    if status.is_success() {
        Ok(Json(body))
    } else {
        Ok(Json(serde_json::json!({ "status": status.as_u16(), "body": body })))
    }
}

#[tool_router(router = read_router)]
impl Server {
    #[tool(name = "list_strategies", description = "List strategies, optional status filter")]
    async fn list_strategies(
        &self,
        Parameters(p): Parameters<ListStrategiesParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let query: Vec<(&str, String)> = p.status.map(|s| vec![("status", s)]).unwrap_or_default();
        let resp = self.core.get_with_query("/strategies", &query).await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "get_strategy", description = "Get one strategy by id")]
    async fn get_strategy(
        &self,
        Parameters(p): Parameters<GetStrategyParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self.core.get(&format!("/strategies/{}", p.id)).await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "list_promotions", description = "List promotions for a strategy id")]
    async fn list_promotions(
        &self,
        Parameters(p): Parameters<GetStrategyParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self.core.get(&format!("/strategies/{}/promotions", p.id)).await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "list_positions", description = "Current broker positions")]
    async fn list_positions(&self) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self.core.get("/positions").await.map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "get_account", description = "Account equity snapshot")]
    async fn get_account(&self) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self.core.get("/account/equity").await.map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "get_portfolio", description = "Positions + account equity merged")]
    async fn get_portfolio(&self) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let positions = self.core.get("/positions").await
            .map_err(|e| tool_err(format!("core-api positions: {e}")))?
            .json::<serde_json::Value>().await.map_err(|e| tool_err(format!("decode positions: {e}")))?;
        let account = self.core.get("/account/equity").await
            .map_err(|e| tool_err(format!("core-api equity: {e}")))?
            .json::<serde_json::Value>().await.map_err(|e| tool_err(format!("decode equity: {e}")))?;
        Ok(Json(merge_portfolio(positions, account)))
    }

    #[tool(name = "list_orders", description = "List OMS orders, optional status filter")]
    async fn list_orders(
        &self,
        Parameters(p): Parameters<ListOrdersParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(s) = p.status { query.push(("status", s)); }
        if let Some(l) = p.limit { query.push(("limit", l.to_string())); }
        let resp = self.core.get_with_query("/orders", &query).await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "get_portfolio_history", description = "Alpaca portfolio history (display-only)")]
    async fn get_portfolio_history(
        &self,
        Parameters(p): Parameters<PortfolioHistoryParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(x) = p.period { query.push(("period", x)); }
        if let Some(x) = p.timeframe { query.push(("timeframe", x)); }
        let resp = self.core.get_with_query("/account/portfolio-history", &query).await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "get_bars", description = "1m OHLCV bars from TimescaleDB")]
    async fn get_bars(
        &self,
        Parameters(p): Parameters<GetBarsParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let pool = self.bars_pool.as_ref().ok_or_else(|| tool_err("bars store unconfigured"))?;
        let span = p.span.as_deref().unwrap_or("1m");
        let bars = marketdata_store::fetch_bars(pool, &p.instrument_id, span, p.from_ns, p.to_ns)
            .await
            .map_err(|e| tool_err(format!("bars: {e}")))?;
        let views: Vec<_> = bars.iter().map(bar_to_view).collect();
        Ok(Json(serde_json::to_value(views).map_err(|e| tool_err(format!("serialize: {e}")))?))
    }
}
```

  The generated `read_router()` associated fn is consumed in Task 5/6.

- [ ] **Step 6: Verify + commit.** `cargo test --workspace` EXIT 0 (unit tests for `bar_to_view`, `merge_portfolio` pass; tool methods compile). fmt + clippy clean. Commit: `feat(mcp-server): read tools (strategies, portfolio, bars, orders)`.

---

### Task 5: Action tools + arming gate — SECURITY REVIEW

Add the gated action tools in a **second** router (`action_router`) and combine it into the handler only when `MCP_ACTIONS_ENABLED=true`. When unarmed, action tools are absent from `list_tools` and uncallable. Each action maps 1:1 to a core-api endpoint (`submit_order` → `POST /orders`; the risk gate executes there). Security-sensitive (order placement) — gets a `security-reviewer` pass.

**Files:**
- Create: `services/mcp-server/src/tools/action.rs` (param structs)
- Modify: `services/mcp-server/src/server.rs` (`action_router` impl + `Server::{build_router, new, tool_names}`), `services/mcp-server/src/tools/mod.rs` (add `pub mod action;`)

**Interfaces:**
- Consumes: `CoreApiClient::post_json`, core-api routes `POST /orders`, `POST /positions/{id}/close`, `POST /admin/orders/cancel-all`, `POST /admin/positions/flatten-all`.
- Produces: action tools `submit_order`, `close_position`, `cancel_all_orders`, `flatten_all`; `Server::build_router(bool) -> ToolRouter<Server>`, `Server::new(...)`, `Server::tool_names()`.

- [ ] **Step 1: Write the arming test first.** In `services/mcp-server/src/server.rs`:

```rust
#[cfg(test)]
mod arming_tests {
    use super::*;

    fn test_server(actions: bool) -> Server {
        let core = crate::core_client::CoreApiClient::new("http://x".into(), "t".into());
        Server::new(core, None, actions)
    }

    #[test]
    fn actions_absent_when_disarmed() {
        let names = test_server(false).tool_names();
        assert!(names.iter().any(|n| n == "list_positions"));
        assert!(!names.iter().any(|n| n == "submit_order"),
            "submit_order must NOT be advertised when disarmed");
    }

    #[test]
    fn actions_present_when_armed() {
        let names = test_server(true).tool_names();
        assert!(names.iter().any(|n| n == "submit_order"));
        assert!(names.iter().any(|n| n == "flatten_all"));
    }
}
```

  Add `Server::tool_names(&self) -> Vec<String>` reading advertised names off the tool router (use the rmcp `ToolRouter` API confirmed in Task 3, e.g. `self.tool_router.list_all().iter().map(|t| t.name.to_string()).collect()`).

- [ ] **Step 2: Run — expect FAIL** (`Server::new`/`build_router`/`tool_names` and `submit_order` not yet present).

- [ ] **Step 3: Add the action param structs.** `services/mcp-server/src/tools/action.rs`:

```rust
//! Action-tool parameter shapes. `submit_order` mirrors core-api's OrderRequest
//! (decimal-string money/qty) but this crate does NOT validate it — core-api's
//! risk gate is the sole authority. The order object is forwarded verbatim.
use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct SubmitOrderParams {
    /// The full order object, forwarded verbatim to core-api POST /orders.
    pub order: serde_json::Value,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct ClosePositionParams {
    pub instrument_id: String,
}
```

  (If `serde_json::Value` doesn't derive `JsonSchema` under the pinned schemars, wrap with the schemars escape hatch or a typed subset confirmed in Task 3 — keep the value forwarded verbatim.)

- [ ] **Step 4: Add the action router + combine helper.** In `server.rs`:

```rust
use crate::tools::action::*;

#[tool_router(router = action_router)]
impl Server {
    #[tool(name = "submit_order", description = "Submit an order (risk gate runs in core-api)")]
    async fn submit_order(
        &self,
        Parameters(p): Parameters<SubmitOrderParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self.core.post_json("/orders", &p.order).await
            .map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await // surfaces 202 / 422-with-violations / 502 verbatim
    }

    #[tool(name = "close_position", description = "Close a position (side-aware cover in core-api)")]
    async fn close_position(
        &self,
        Parameters(p): Parameters<ClosePositionParams>,
    ) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self.core
            .post_json(&format!("/positions/{}/close", p.instrument_id), &serde_json::json!({}))
            .await.map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "cancel_all_orders", description = "Cancel all open orders")]
    async fn cancel_all_orders(&self) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self.core.post_json("/admin/orders/cancel-all", &serde_json::json!({}))
            .await.map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }

    #[tool(name = "flatten_all", description = "Flatten all positions")]
    async fn flatten_all(&self) -> Result<Json<serde_json::Value>, rmcp::ErrorData> {
        let resp = self.core.post_json("/admin/positions/flatten-all", &serde_json::json!({}))
            .await.map_err(|e| tool_err(format!("core-api: {e}")))?;
        passthrough(resp).await
    }
}

impl Server {
    /// Read tools always; action tools ONLY when armed. An unarmed action tool
    /// is not in the router => not advertised, not callable.
    pub fn build_router(actions_enabled: bool) -> rmcp::handler::server::router::tool::ToolRouter<Self> {
        let mut router = Self::read_router();
        if actions_enabled {
            router = router + Self::action_router();
        }
        router
    }

    pub fn new(core: CoreApiClient, bars_pool: Option<Arc<PgPool>>, actions_enabled: bool) -> Self {
        Self { core, bars_pool, tool_router: Self::build_router(actions_enabled) }
    }

    pub fn tool_names(&self) -> Vec<String> {
        self.tool_router.list_all().iter().map(|t| t.name.to_string()).collect()
    }
}
```

  Confirm the router-combine operator (`+`, `.merge()`, or `.with_router()`) and `list_all()`/name-field against the pinned rmcp version from Task 3 and adjust.

- [ ] **Step 5: Run** — `cargo test -p mcp-server arming`. Expected PASS (both arming tests green).

- [ ] **Step 6: Verify + commit.** `cargo test --workspace` EXIT 0; fmt + clippy clean. Commit: `feat(mcp-server): gated action tools (submit_order, close, cancel, flatten)`.

- [ ] **Step 7: SECURITY REVIEW.** After the task review, the controller dispatches a `security-reviewer` pass over this task's diff + Task 3's config, focused on: the arming gate actually prevents advertisement/call when disarmed; no order/risk logic leaked into mcp-server; `submit_order` cannot bypass core-api's gate; no secret logging; error passthrough doesn't leak tokens/internal paths.

---

### Task 6: MCP transport + endpoint auth (Streamable-HTTP) — SECURITY REVIEW

Mount the rmcp Streamable-HTTP service at `/mcp` inside the standard runtime, guarded by an axum middleware that requires `Authorization: Bearer <MCP_API_TOKEN>` (401 otherwise). Wire `main` to build the `Server` from config and serve. Networked-auth slice — gets a `security-reviewer` pass.

**Files:**
- Create: `services/mcp-server/src/auth.rs` (bearer middleware + unit test)
- Modify: `services/mcp-server/src/main.rs` (build Server + bars pool, mount MCP router behind auth), `services/mcp-server/src/server.rs` (impl `ServerHandler` / `#[tool_handler]` so `Server` is servable)

**Interfaces:**
- Consumes: `McpConfig`, `Server`, rmcp `StreamableHttpService` + `LocalSessionManager`.
- Produces: `auth::{McpAuth, require_mcp_token}`; a mounted `/mcp` route in the service router.

- [ ] **Step 1: Write the auth middleware with failing tests.** `services/mcp-server/src/auth.rs`:

```rust
//! Bearer gate for the MCP endpoint. Fail closed. Never logs the token.
use axum::{
    body::Body,
    extract::State,
    http::{header, Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

#[derive(Clone)]
pub struct McpAuth {
    pub token: Arc<String>,
}

fn bearer(req: &Request<Body>) -> Option<String> {
    let raw = req.headers().get(header::AUTHORIZATION)?.to_str().ok()?;
    raw.strip_prefix("Bearer ").map(str::to_string)
}

pub async fn require_mcp_token(
    State(auth): State<McpAuth>,
    req: Request<Body>,
    next: Next,
) -> Response {
    match bearer(&req) {
        Some(t) if t == *auth.token => next.run(req).await,
        _ => (StatusCode::UNAUTHORIZED, "unauthorized").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Router};
    use tower::ServiceExt;

    fn app() -> Router {
        Router::new()
            .route("/mcp", get(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn_with_state(
                McpAuth { token: Arc::new("secret".into()) },
                require_mcp_token,
            ))
    }

    #[tokio::test]
    async fn rejects_without_bearer() {
        let resp = app().oneshot(Request::builder().uri("/mcp").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn accepts_matching_bearer() {
        let resp = app().oneshot(
            Request::builder().uri("/mcp").header(header::AUTHORIZATION, "Bearer secret").body(Body::empty()).unwrap()
        ).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn rejects_wrong_bearer() {
        let resp = app().oneshot(
            Request::builder().uri("/mcp").header(header::AUTHORIZATION, "Bearer nope").body(Body::empty()).unwrap()
        ).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
}
```

- [ ] **Step 2: Run** — `cargo test -p mcp-server auth` (after `mod auth;`). Expected PASS.

- [ ] **Step 3: Make `Server` servable.** In `server.rs`, add the `ServerHandler` impl bound to the stored router (reconcile with the pinned rmcp API):

```rust
use rmcp::{ServerHandler, model::{ServerInfo, ServerCapabilities, Implementation}};

#[rmcp::tool_handler(router = self.tool_router)]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            server_info: Implementation {
                name: "capybara-mcp-server".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
            ..Default::default()
        }
    }
}
```

- [ ] **Step 4: Mount the transport in `main.rs`.** Replace the health-only boot:

```rust
mod auth;
mod bars;
mod config;
mod core_client;
mod server;
mod tools;

use std::sync::Arc;

use config::McpConfig;
use core_client::CoreApiClient;
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use server::Server;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cfg = McpConfig::from_env();
    tracing::info!(actions_enabled = cfg.actions_enabled, "mcp-server posture");

    let extra = if cfg.can_serve_mcp() {
        let core = CoreApiClient::new(
            cfg.core_api_url.clone(),
            cfg.bot_service_token.clone().expect("checked by can_serve_mcp"),
        );
        // Bars store is best-effort: unreachable => get_bars errors, the rest
        // of the service still serves.
        let bars_pool = match marketdata_store::connect(&marketdata_store::PgConfig::from_env()).await {
            Ok(p) => Some(Arc::new(p)),
            Err(e) => {
                tracing::warn!(error = %e, "bars store unavailable; get_bars will error");
                None
            }
        };
        let actions_enabled = cfg.actions_enabled;
        let mcp_service = StreamableHttpService::new(
            move || Ok(Server::new(core.clone(), bars_pool.clone(), actions_enabled)),
            Arc::new(LocalSessionManager::default()),
            StreamableHttpServerConfig::default(),
        );
        let mcp_auth = auth::McpAuth { token: Arc::new(cfg.api_token.clone().expect("checked")) };
        axum::Router::new()
            .nest_service("/mcp", mcp_service)
            .layer(axum::middleware::from_fn_with_state(mcp_auth, auth::require_mcp_token))
    } else {
        tracing::warn!("MCP endpoint disabled: set MCP_API_TOKEN and BOT_SERVICE_TOKEN to enable (health only)");
        axum::Router::new()
    };

    common::run_service("mcp-server", extra).await
}
```

  Reconcile `StreamableHttpService::new` signature, module path, the service-factory return type (`Result<Server, std::io::Error>`), and `nest_service` vs `route_service` with the pinned rmcp version.

- [ ] **Step 5: Verify.** `cargo test --workspace` EXIT 0. Manual smoke (document in report): with both tokens set, `curl -sS localhost:<port>/mcp` without a bearer → 401; `/healthz` → 200. fmt + clippy clean. Commit: `feat(mcp-server): streamable-http transport + bearer-gated /mcp endpoint`.

- [ ] **Step 6: SECURITY REVIEW.** Controller dispatches a `security-reviewer` pass over this task's diff: unauthenticated `/mcp` rejected (401, fail-closed); no token logged; `allowed_hosts`/`allowed_origins` posture sane for the deployment (consider setting them); endpoint unreachable without `MCP_API_TOKEN`; health/metrics remain unauthenticated by design (no secrets there).

---

### Task 7: Deployment manifest + docs

Add the k8s manifest for the new service (following an existing service's manifest) and a short README. No secrets in manifests — tokens come from the same secret mechanism the other services use.

**Files:**
- Create: `deploy/k8s/base/mcp-server.yaml` (Deployment + Service), `services/mcp-server/README.md`
- Modify: `deploy/k8s/base/kustomization.yaml` (add the resource); overlays only if the other services set per-overlay values there.

**Interfaces:** none (ops).

- [ ] **Step 1:** Copy an existing service manifest (e.g. `deploy/k8s/base/consolidator.yaml` or `agent-runner.yaml`) as the template; set name/image to `mcp-server`; wire `CORE_API_URL`, `MCP_ACTIONS_ENABLED=false`, `PG*`/`MARKETDATA_DB` (for bars), and `MCP_API_TOKEN`/`BOT_SERVICE_TOKEN` as secret refs (never literals). Add to `kustomization.yaml`.
- [ ] **Step 2:** Write `services/mcp-server/README.md`: what it is, the tool list, the two required tokens, `MCP_ACTIONS_ENABLED` arming, paper-default, and "actions off by default; risk gate always runs in core-api".
- [ ] **Step 3:** Run whatever manifest validation CI runs (check the workflow); `cargo test --workspace` EXIT 0 (unchanged). Commit: `chore(mcp-server): k8s manifest + README`.

---

## Notes for the executor

- One implementer per task, sequential. Tasks 1–2 (core-api endpoints) are independent of the mcp-server crate and reviewable on their own; Tasks 3–6 build the service in order (each depends on the prior). Task 3's **research spike output is load-bearing** for Tasks 4–6 — capture the pinned rmcp version, feature flags, and exact macro/router-combine/transport syntax in its report and thread that into the Task 4–6 dispatches.
- **Security reviews:** Task 5 (action gate) and Task 6 (endpoint auth) each get a dedicated `security-reviewer` pass in addition to the normal task review, per the repo's security rules (order placement + networked auth surface).
- The rmcp macro/transport code in Tasks 4–6 is written against the official docs but is version-sensitive; treat the Task 3 report as the source of truth and adjust import paths / attribute syntax / router-combine operator to match. The *tool logic* (request shaping, portfolio merge, bar mapping, arming gate) is version-independent and fully specified.
- After each task: append `Task N: complete (...)` to `.superpowers/sdd/progress.md`.
- Whole-branch review at the end (most-capable model), then `superpowers:finishing-a-development-branch`.
