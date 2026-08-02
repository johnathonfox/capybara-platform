# Alpaca Crypto-Trades Feed Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Stream real Alpaca crypto trades (BTC/ETH) into `md.trades.v1` so the existing consolidator Aggregator produces continuous 24/7 crypto 1m bars in `md_bars_1m` for the factory scheduler.

**Architecture:** Extract the hardened connect→auth→subscribe→stream→reconnect loop from the equity feed (`stream.rs`) into a shared `run_stream(params, registry, backfiller)` core, then add a second, independently-gated feed task that calls it with the crypto websocket URL (`wss://stream.data.alpaca.markets/v1beta3/crypto/us`) and the crypto symbol set. Crypto trade frames are byte-identical in shape to equity ones and the registry already maps `"BTC/USD" → BTC-USD.X` under the `alpaca` venue, so the existing `marketdata::alpaca::decode_trade_batch` normalizes them with **zero changes**. Equities separately move to the full SIP tape via one env flag.

**Tech Stack:** Rust (tokio, tokio-tungstenite, futures-util, anyhow, serde_json, metrics, tracing), `bus::Producer`, `contracts::registry::Registry`, `marketdata::alpaca::decode_trade_batch`.

## Global Constraints

- Additive only: **no** proto/contract/schema change, **no** change to `md.trades.v1` or the `md_bars_1m` table. (Crypto trades reuse `Source::AlpacaSip`; distinct crypto provenance is a noted follow-up, not this plan.)
- Every feed is env-gated and **disabled by default** (operator stop survives restart — LESSONS §2 / CLAUDE.md §7). New gate: `ALPACA_CRYPTO_ENABLED` (default `false`).
- Credentials come from env only (`ALPACA_KEY_ID`/`ALPACA_SECRET_KEY`); never in code, manifests, logs, or captured. Absent creds ⇒ feed disabled health-only, never a crash.
- Reconnect hardening carried verbatim: timed handshake, fresh socket per retry, backoff resets only on clean connect, full re-subscribe after every reconnect (LESSONS §2).
- One deterministic bar path: subscribe **trades only**; bars come from the consolidator Aggregator, never Alpaca's pre-baked bars.
- The equity feed's existing behavior and tests must stay green — the Task 1 extraction is behavior-preserving.
- `just lint` gate: `cargo fmt --all --check` AND `cargo clippy --workspace --all-targets -- -D warnings`. `cargo test --workspace` green.

---

### Task 1: Extract the shared streaming core from `stream.rs`

Behavior-preserving refactor: pull the vendor-agnostic reconnect/handshake/stream loop out of the equity-specific `run`, so a second feed can reuse it. The equity path keeps its REST gap-backfill; the crypto path (Task 3) passes no backfiller.

**Files:**
- Modify: `services/feed-handlers/src/stream.rs`

**Interfaces:**
- Produces (used by Task 3):
  - `pub struct StreamParams { pub ws_url: String, pub api_key: String, pub api_secret: String, pub brokers: String, pub capture_path: Option<String>, pub capture_source: String, pub symbols: Vec<String> }`
  - `pub async fn run_stream(params: StreamParams, registry: std::sync::Arc<Registry>, backfiller: Option<RestBackfiller>) -> anyhow::Result<()>`

- [ ] **Step 1: Add `StreamParams` and re-point `session`/`handshake` at its fields**

Replace the `session` and `handshake` signatures so they take the individual connection fields instead of `&FeedConfig`. New/changed code in `stream.rs`:

```rust
/// The parameters one streaming session needs, independent of which Alpaca
/// feed (equities SIP/IEX or crypto) produced them. Lets the equity and crypto
/// feeds share one hardened reconnect loop (`run_stream`).
pub struct StreamParams {
    pub ws_url: String,
    pub api_key: String,
    pub api_secret: String,
    pub brokers: String,
    pub capture_path: Option<String>,
    /// Tag written into each captured frame's `source` field. Purely
    /// provenance for the capture file — trade *resolution* uses the registry
    /// `alpaca` venue key inside `decode_trade_batch`, not this value.
    pub capture_source: String,
    pub symbols: Vec<String>,
}

async fn session(
    params: &StreamParams,
    registry: &Registry,
    producer: &Producer,
    backoff: &mut Backoff,
    capture: &mut Option<CaptureWriter>,
    last_ts: &mut HashMap<String, i64>,
) -> anyhow::Result<()> {
    let (mut ws, _) = connect_async(&params.ws_url)
        .await
        .context("websocket connect")?;

    tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&mut ws, params))
        .await
        .context("handshake timed out")??;

    backoff.reset();
    info!(symbol_count = params.symbols.len(), "feed authenticated and subscribed");

    stream_frames(&mut ws, registry, producer, capture, &params.capture_source, last_ts).await
}

async fn handshake(ws: &mut Ws, params: &StreamParams) -> anyhow::Result<()> {
    expect_ok(&next_frame(ws).await?, "connected")?;

    ws.send(Message::Text(auth_message(&params.api_key, &params.api_secret)))
        .await
        .context("send auth")?;
    expect_ok(&next_frame(ws).await?, "authenticated")?;

    ws.send(Message::Text(subscribe_message(&params.symbols)))
        .await
        .context("send subscribe")?;
    let confirm = next_frame(ws).await?;
    reject_errors(&confirm)?;
    Ok(())
}
```

Thread `capture_source` through `stream_frames` (it currently hardcodes the module const `CAPTURE_SOURCE`):

```rust
async fn stream_frames(
    ws: &mut Ws,
    registry: &Registry,
    producer: &Producer,
    capture: &mut Option<CaptureWriter>,
    capture_source: &str,
    last_ts: &mut HashMap<String, i64>,
) -> anyhow::Result<()> {
    while let Some(message) = ws.next().await {
        match message.context("read frame")? {
            Message::Text(text) => {
                if let Some(writer) = capture {
                    let frame = CapturedFrame {
                        source: capture_source.to_string(),
                        ts_recv_ns: now_unix_ns(),
                        payload: text.to_string(),
                    };
                    match writer.write_frame(&frame) {
                        Ok(()) => metrics::counter!(M_FRAMES_CAPTURED).increment(1),
                        Err(err) => warn!(error = %err, "capture write failed"),
                    }
                }
                handle_batch(text.as_str(), registry, producer, last_ts).await
            }
            Message::Ping(payload) => ws.send(Message::Pong(payload)).await.context("pong")?,
            Message::Close(frame) => {
                warn!(?frame, "server closed the stream");
                return Ok(());
            }
            _ => {}
        }
    }
    Ok(())
}
```

- [ ] **Step 2: Add `run_stream` and make the equity `run` delegate to it**

Keep the module const `CAPTURE_SOURCE = "alpaca"` for the equity path. Replace the body of `run` so it builds `StreamParams` + the equity backfiller and calls the shared core:

```rust
/// Run one Alpaca stream forever: reconnect-with-backoff around a single
/// connected session, re-subscribing the full demanded set each time. An
/// optional `backfiller` fills the disconnect window after a session ends
/// (equities only today; the crypto feed passes `None`).
pub async fn run_stream(
    params: StreamParams,
    registry: Arc<Registry>,
    mut backfiller: Option<RestBackfiller>,
) -> anyhow::Result<()> {
    describe_metrics();
    describe_backfill_metrics();
    let producer = Producer::connect(&params.brokers).context("connect kafka producer")?;
    info!(symbol_count = params.symbols.len(), url = %params.ws_url, "feed handler starting");

    let mut capture = match &params.capture_path {
        Some(path) => {
            info!(path = %path, "raw-payload capture enabled");
            Some(CaptureWriter::create(path).context("open capture file")?)
        }
        None => None,
    };

    let mut last_ts: HashMap<String, i64> = HashMap::new();
    let mut backoff = Backoff::new();
    loop {
        match session(&params, &registry, &producer, &mut backoff, &mut capture, &mut last_ts).await {
            Ok(()) => warn!("feed session ended; reconnecting"),
            Err(err) => warn!(error = %err, "feed session failed; reconnecting"),
        }
        metrics::counter!(M_RECONNECTS).increment(1);

        if let Some(backfiller) = backfiller.as_mut() {
            backfill_gaps(backfiller, &params.symbols, &registry, &producer, &last_ts).await;
        }

        tokio::time::sleep(backoff.next_delay()).await;
    }
}

/// The equities entry point (unchanged behavior): build `StreamParams` from the
/// equity `FeedConfig`, wire the REST backfiller when enabled, and run.
pub async fn run(config: FeedConfig, registry: Arc<Registry>) -> anyhow::Result<()> {
    let backfiller = config.backfill_enabled.then(|| {
        info!("REST gap backfill enabled");
        RestBackfiller::new(
            config.rest_base_url.clone(),
            config.api_key.clone(),
            config.api_secret.clone(),
            Duration::from_millis(config.rest_min_interval_ms),
        )
    });
    let params = StreamParams {
        ws_url: config.ws_url,
        api_key: config.api_key,
        api_secret: config.api_secret,
        brokers: config.brokers,
        capture_path: config.capture_path,
        capture_source: CAPTURE_SOURCE.to_string(),
        symbols: demanded_symbols(&registry),
    };
    run_stream(params, registry, backfiller).await
}
```

`run` still calls `demanded_symbols`, so keep that import. Leave `handle_batch`, `next_frame`, `expect_ok`, `reject_errors`, `backfill_gaps`, `describe_metrics` unchanged.

- [ ] **Step 3: Run the existing feed-handlers tests to confirm no behavior change**

Run: `cargo test -p feed-handlers`
Expected: PASS — the existing `expect_ok_*` / `error_frame_is_rejected` tests are untouched and still green.

- [ ] **Step 4: Confirm the crate compiles and lints**

Run: `cargo clippy -p feed-handlers --all-targets -- -D warnings`
Expected: exit 0, no warnings.

- [ ] **Step 5: Commit**

```bash
git add services/feed-handlers/src/stream.rs
git commit -m "refactor(feed-handlers): extract shared run_stream core from the equity feed"
```

---

### Task 2: Crypto-trades feed config

Add `CryptoTradesConfig`, gated by `ALPACA_CRYPTO_ENABLED`, defaulting the crypto stream URL and reusing the existing `crypto_symbols(registry, "alpaca")` (already returns `["BTC/USD","ETH/USD"]`).

**Files:**
- Modify: `services/feed-handlers/src/config.rs`

**Interfaces:**
- Consumes: `crypto_symbols(registry, "alpaca")` (existing, returns `Vec<String>`).
- Produces (used by Task 3):
  - `pub struct CryptoTradesConfig { pub ws_url: String, pub api_key: String, pub api_secret: String, pub brokers: String, pub capture_path: Option<String> }`
  - `pub fn from_env() -> anyhow::Result<Option<CryptoTradesConfig>>` and `pub fn resolve(enabled: bool, api_key: Option<String>, api_secret: Option<String>) -> anyhow::Result<Option<CryptoTradesConfig>>` — `Ok(None)` when disabled; `Err` when enabled but uncredentialed; `Ok(Some(_))` when enabled + credentialed. (Same tri-state contract as `BrokerStreamConfig::from_env`.)

- [ ] **Step 1: Write the failing tests**

Add to the `tests` module in `config.rs`:

```rust
#[test]
fn crypto_trades_config_disabled_by_default() {
    // ALPACA_CRYPTO_ENABLED unset => None, regardless of creds. Pure parse of
    // an explicitly-passed flag keeps this hermetic (no std::env mutation).
    assert!(CryptoTradesConfig::resolve(false, Some("k".into()), Some("s".into())).unwrap().is_none());
}

#[test]
fn crypto_trades_config_enabled_and_credentialed_yields_some_with_crypto_url() {
    let cfg = CryptoTradesConfig::resolve(true, Some("k".into()), Some("s".into()))
        .unwrap()
        .expect("enabled + credentialed => Some");
    assert_eq!(cfg.ws_url, "wss://stream.data.alpaca.markets/v1beta3/crypto/us");
    assert_eq!(cfg.api_key, "k");
}

#[test]
fn crypto_trades_config_enabled_without_creds_is_err() {
    assert!(CryptoTradesConfig::resolve(true, None, Some("s".into())).is_err());
}
```

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -p feed-handlers crypto_trades_config`
Expected: FAIL — `CryptoTradesConfig` not found.

- [ ] **Step 3: Implement `CryptoTradesConfig`**

Add to `config.rs`. Split a pure `resolve` (unit-testable, no `std::env`) beneath `from_env` (mirrors the gate pattern used elsewhere):

```rust
/// Alpaca crypto market-data stream settings. Separate socket/endpoint from
/// the equity feed (SIP/IEX is an equities-only distinction); reuses the same
/// Alpaca credentials. Gated by `ALPACA_CRYPTO_ENABLED` (default false).
pub struct CryptoTradesConfig {
    pub ws_url: String,
    pub api_key: String,
    pub api_secret: String,
    pub brokers: String,
    pub capture_path: Option<String>,
}

impl CryptoTradesConfig {
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        Self::resolve(
            common::config::env_parse("ALPACA_CRYPTO_ENABLED", false),
            std::env::var("ALPACA_KEY_ID").ok(),
            std::env::var("ALPACA_SECRET_KEY").ok(),
        )
    }

    /// Pure resolution given already-read env values — no `std::env`, so the
    /// gate/credential logic is hermetically testable.
    pub fn resolve(
        enabled: bool,
        api_key: Option<String>,
        api_secret: Option<String>,
    ) -> anyhow::Result<Option<Self>> {
        if !enabled {
            return Ok(None);
        }
        let api_key = api_key.filter(|k| !k.is_empty()).context("ALPACA_KEY_ID not set")?;
        let api_secret = api_secret.filter(|s| !s.is_empty()).context("ALPACA_SECRET_KEY not set")?;
        Ok(Some(Self {
            ws_url: common::config::env_or(
                "ALPACA_CRYPTO_STREAM_URL",
                "wss://stream.data.alpaca.markets/v1beta3/crypto/us",
            ),
            api_key,
            api_secret,
            brokers: common::config::env_or("KAFKA_BROKERS", "localhost:9092"),
            capture_path: std::env::var("CAPTURE_PATH").ok(),
        }))
    }
}
```

Note: `resolve` reads `ALPACA_CRYPTO_STREAM_URL`/`KAFKA_BROKERS`/`CAPTURE_PATH` via `env_or`/`env::var` — acceptable because the tests assert the default URL (no override env set in the test process); the gate + credential branches, the part with real logic, are exercised purely.

- [ ] **Step 4: Run to verify pass**

Run: `cargo test -p feed-handlers crypto_trades_config`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add services/feed-handlers/src/config.rs
git commit -m "feat(feed-handlers): CryptoTradesConfig gated by ALPACA_CRYPTO_ENABLED"
```

---

### Task 3: Crypto-trades feed task + `main.rs` wiring

Add the crypto feed module that builds `StreamParams` from `CryptoTradesConfig` and runs the shared core with no backfiller, and spawn it from `main.rs` when enabled.

**Files:**
- Create: `services/feed-handlers/src/crypto_trades.rs`
- Modify: `services/feed-handlers/src/main.rs`

**Interfaces:**
- Consumes: `stream::{StreamParams, run_stream}` (Task 1); `CryptoTradesConfig` (Task 2); `crypto_symbols(registry, "alpaca")`.
- Produces: `pub async fn run(config: CryptoTradesConfig, registry: std::sync::Arc<Registry>) -> anyhow::Result<()>`.

- [ ] **Step 1: Write the failing test**

Create `crypto_trades.rs` with a `build_params` helper (pure, testable) and a test that it demands the crypto symbols and the crypto capture tag:

```rust
//! The Alpaca crypto market-data feed task: connect to the crypto websocket,
//! subscribe to BTC/ETH trades, and stream them onto `md.trades.v1` via the
//! shared `run_stream` core. Crypto frames share the exact `{"T":"t",...}`
//! shape of equity trades and the registry maps `"BTC/USD" -> BTC-USD.X` under
//! the `alpaca` venue, so `decode_trade_batch` normalizes them unchanged.

use std::sync::Arc;

use contracts::registry::Registry;

use crate::config::{crypto_symbols, CryptoTradesConfig};
use crate::stream::{run_stream, StreamParams};

/// The capture-file provenance tag for crypto frames (distinct from the equity
/// feed's "alpaca" tag so mixed capture files are separable). Registry
/// resolution still uses the `alpaca` venue key inside `decode_trade_batch`.
const CAPTURE_SOURCE: &str = "alpaca_crypto";

fn build_params(config: CryptoTradesConfig, registry: &Registry) -> StreamParams {
    StreamParams {
        ws_url: config.ws_url,
        api_key: config.api_key,
        api_secret: config.api_secret,
        brokers: config.brokers,
        capture_path: config.capture_path,
        capture_source: CAPTURE_SOURCE.to_string(),
        symbols: crypto_symbols(registry, "alpaca"),
    }
}

/// Run the crypto feed forever (reconnect-with-backoff via `run_stream`). No
/// REST backfill today — crypto REST backfill is a separate endpoint (noted
/// follow-up), so the shared core is called with `None`.
pub async fn run(config: CryptoTradesConfig, registry: Arc<Registry>) -> anyhow::Result<()> {
    let params = build_params(config, &registry);
    run_stream(params, registry, None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> CryptoTradesConfig {
        CryptoTradesConfig {
            ws_url: "wss://stream.data.alpaca.markets/v1beta3/crypto/us".to_string(),
            api_key: "k".to_string(),
            api_secret: "s".to_string(),
            brokers: "localhost:9092".to_string(),
            capture_path: None,
        }
    }

    #[test]
    fn build_params_demands_the_alpaca_crypto_symbols_and_crypto_url() {
        let registry = Registry::load_default().unwrap();
        let params = build_params(cfg(), &registry);
        assert_eq!(params.ws_url, "wss://stream.data.alpaca.markets/v1beta3/crypto/us");
        assert_eq!(params.capture_source, "alpaca_crypto");
        let mut symbols = params.symbols.clone();
        symbols.sort();
        assert_eq!(symbols, vec!["BTC/USD".to_string(), "ETH/USD".to_string()]);
    }
}
```

- [ ] **Step 2: Run to verify it fails (module not declared)**

Run: `cargo test -p feed-handlers crypto_trades`
Expected: FAIL — `crypto_trades` module not declared in `main.rs` / unresolved `run_stream`,`StreamParams` (confirm Task 1 exported them `pub`).

- [ ] **Step 3: Declare the module and wire the spawn in `main.rs`**

In `main.rs`, add `mod crypto_trades;` near the other `mod` lines, and add a spawn helper + call it in `main` after `spawn_crypto_venues(&registry);`:

```rust
mod crypto_trades;

// ... inside main(), after spawn_crypto_venues(&registry);
    spawn_crypto_trades(&registry);

/// Spawn the Alpaca crypto market-data feed when enabled (`ALPACA_CRYPTO_ENABLED`)
/// and credentialed. Disabled by default so an operator stop survives a restart
/// (LESSONS §2); enabled-but-uncredentialed is logged and skipped, not a crash.
fn spawn_crypto_trades(registry: &Arc<Registry>) {
    match config::CryptoTradesConfig::from_env() {
        Ok(Some(config)) => {
            let registry = registry.clone();
            tokio::spawn(async move {
                if let Err(err) = crypto_trades::run(config, registry).await {
                    tracing::error!(error = %err, "crypto trades feed task exited");
                }
            });
        }
        Ok(None) => tracing::info!("ALPACA_CRYPTO_ENABLED off; crypto trades feed disabled"),
        Err(err) => {
            tracing::warn!(error = %err, "crypto trades feed enabled but credentials absent; disabled")
        }
    }
}
```

- [ ] **Step 4: Run to verify pass**

Run: `cargo test -p feed-handlers crypto_trades`
Expected: PASS.

- [ ] **Step 5: Lint + full feed-handlers tests**

Run: `cargo clippy -p feed-handlers --all-targets -- -D warnings && cargo test -p feed-handlers`
Expected: exit 0, all tests pass.

- [ ] **Step 6: Commit**

```bash
git add services/feed-handlers/src/crypto_trades.rs services/feed-handlers/src/main.rs
git commit -m "feat(feed-handlers): Alpaca crypto trades feed -> md.trades.v1 (gated)"
```

---

### Task 4: Equities on the SIP tape (config only)

With Algo Trader Plus, the equity feed should stream the full consolidated SIP tape instead of free IEX. This is a values/env change — `FeedConfig` already derives `wss://stream.data.alpaca.markets/v2/{ALPACA_DATA_FEED}`.

**Files:**
- Modify: the env source that configures the feed-handlers deployment (overlay values and/or `.env.example`).

- [ ] **Step 1: Locate where feed-handlers env is set**

Run: `grep -rn "ALPACA_DATA_FEED\|feed-handlers" deploy/k8s .env.example 2>/dev/null`
Expected: find the overlay/env file(s) that configure the feed-handlers deployment.

- [ ] **Step 2: Set `ALPACA_DATA_FEED=sip`**

Add/replace `ALPACA_DATA_FEED=sip` in the located env source (values/overlay). If `.env.example` documents feed vars, set it there too with a comment: `# sip requires Algo Trader Plus; free tier uses iex`.

- [ ] **Step 3: Verify the derived URL by inspection**

Confirm `config.rs:from_env` builds `wss://stream.data.alpaca.markets/v2/sip` when `ALPACA_DATA_FEED=sip`. (No new code — the `format!` already does this.)

- [ ] **Step 4: Commit**

```bash
git add -p   # stage only the ALPACA_DATA_FEED lines — never git add -A (tracked .env files hold real secrets)
git commit -m "chore(deploy): stream the SIP equities tape (Algo Trader Plus)"
```

---

### Task 5 (LIVE — controller/operator step, not a subagent): paper smoke + real-frame golden

Subagents have no Alpaca creds and must not make live vendor calls, so this task is run by the controller/operator after Tasks 1–4 land. It captures a **real** crypto trade frame (LESSONS: golden fixtures are captured real frames, never hand-written) and wires an offline golden decode test from it.

- [ ] **Step 1: Bring up infra + run the crypto feed with capture**

With `ALPACA_KEY_ID`/`ALPACA_SECRET_KEY` (paper) in env, Redpanda up, and `CAPTURE_PATH` set:
```
ALPACA_CRYPTO_ENABLED=true CAPTURE_PATH=/tmp/crypto_capture.ndjson \
  KAFKA_BROKERS=localhost:9092 cargo run -p feed-handlers
```
Expected: log `feed authenticated and subscribed`; within seconds, captured frames appear in `/tmp/crypto_capture.ndjson` and `feed_trades_produced_total` increments.

- [ ] **Step 2: Extract one real trade-batch frame as a fixture**

Copy a single captured `"T":"t"` batch payload to `tools/replay/tests/fixtures/alpaca_crypto_trades.ndjson` with a provenance note (source, capture date), mirroring the existing equity fixture layout under `tools/replay/tests/fixtures/`.

- [ ] **Step 3: Add an offline golden decode test**

In the marketdata/replay test surface, add a test that reads the captured fixture, runs `decode_trade_batch(frame, &Registry::load_default().unwrap(), 0)`, and asserts a normalized `BTC-USD.X` trade with a non-empty decimal `price`/`size` and `ts_event_ns`/`ts_recv_ns`/`seq` all set. Run the crate's tests. Expected: PASS.

- [ ] **Step 4: Confirm end-to-end into `md_bars_1m`**

With feed + consolidator running against the plain `md_bars_1m` table, after ≥1 minute query:
`SELECT instrument_id, span, count(*) FROM md_bars_1m WHERE instrument_id='BTC-USD.X' GROUP BY 1,2;`
Expected: ≥1 `BTC-USD.X` / `1m` row — real crypto bars, live.

- [ ] **Step 5: Commit the fixture + golden test**

```bash
git add tools/replay/tests/fixtures/alpaca_crypto_trades.ndjson <the test file>
git commit -m "test(feed-handlers): real captured crypto trade frame golden decode"
```

---

## Self-Review

**Spec coverage:** crypto WS trades feed (Tasks 1–3) ✓; SIP equities (Task 4) ✓; concurrent gating (each feed independently env-gated) ✓; websocket-only live path ✓; no proto/contract change (reuses `decode_trade_batch`, `Source::AlpacaSip`, `md_bars_1m`) ✓; real-frame golden + live smoke (Task 5) ✓; run into `md_bars_1m` for the scheduler ✓.

**Type consistency:** `StreamParams` fields (Task 1) match `build_params` (Task 3); `run_stream(params, registry, backfiller)` signature consistent across Tasks 1/3; `CryptoTradesConfig` fields (Task 2) match the `cfg()` test constructor and `build_params` consumption (Task 3); `crypto_symbols(registry, "alpaca")` returns `["BTC/USD","ETH/USD"]` (verified against config.rs:224 test).

**Placeholders:** none — every code step carries real code; Task 4 is config with exact var name; Task 5 is an explicitly-flagged live/operator step (its "which file" lookups are genuine discovery, not deferred implementation).
