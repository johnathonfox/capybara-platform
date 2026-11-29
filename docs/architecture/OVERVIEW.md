# Architecture overview

The written record of the design process. CLAUDE.md holds the binding rules;
this file holds the shape and the reasoning. Companion: DECISIONS.md.

## The system in one paragraph

Four planes. Clients (the Dioxus web app, the MCP server) talk to a trading
core (gateway → OMS → risk engine → Alpaca) that owns every order regardless
of origin, and a settlement layer keeps that core's ledger reconciled against
the broker. A
strategy-automation lane runs beside it: a multi-agent LLM strategy factory
emits machine-readable strategy specs, validation gates (backtest → paper →
optional human approval) promote them into a versioned registry, and a
deterministic bot runtime executes them. Underneath, a data platform ingests
every vendor once, normalizes onto a stream bus, and serves agents, bots,
and dashboards from our own stores. LLMs propose; deterministic systems
validate and execute. No LLM sits in any live order path.

## Order path

Every order — human tap or bot signal — flows gateway → OMS → pre-trade risk
engine → Alpaca, and there is no other route. **Corrected 2026-10-01:** this
sentence used to end "(bot NetworkPolicies allow only the bus and core-api)".
There are **no NetworkPolicy resources in `deploy/` at all**, and never have
been. What actually holds the invariant is the dependency graph —
`alpaca-rs-client` is reachable only from `crates/marketdata`,
`services/core-api` and `services/feed-handlers`, so `bot-runtime`,
`agent-runner`, `web-ui`, `mcp-server`, `strategy-controller` and `telegram-bot`
cannot call a broker at all — plus CLAUDE.md's "Do not" rule. That is a **build-time**
guarantee, not a runtime network one: it is checked by what a crate can link,
and nothing at the network layer would stop the traffic. **Since 2026-10-03**
`scripts/check_vendor_isolation.py` fails CI if one of those crates gains a
vendor client (writing it found agent-runner already linking
`alpaca-rs-client` through `backtester` → `marketdata`, now feature-gated).
**Since 2026-10-14** the runtime half exists too (`F-16`):
`deploy/k8s/base/networkpolicy.yaml` holds bot runners, `mcp-server`, `web-ui`,
`gateway`, `strategy-controller` and `telegram-bot` (which alone may also reach
Telegram's two published subnets on 443) to an in-cluster egress allow-list, and
every devbox deploy proves that a bot-runner pod reaches core-api but not
Alpaca (`deploy/runners/check-egress-policy.sh`). `agent-runner` is not
covered: it must reach LLM providers over HTTPS, which an IP-level policy
cannot tell apart from a broker, so it stays on the build-time guarantee.
Fills stream back via Alpaca's trade_updates into the
OMS and portfolio, then out to clients as live P&L. Every bot position
carries broker-side bracket/OCO protection, so a dead platform leaves no
naked position. Crypto orders are tagged by asset class: GTC time-in-force,
venue-deviation checks against the consolidated mid, protective closes sized
by broker qty_available (fee-shave lesson).

## Settlement & reconciliation

The order path decides what to send; this layer decides what is *true* — what
the account actually holds and owes after every fill, fee and cancel — and
proves the platform's ledger matches the broker's. It lives in `core-api`
beside the OMS and is the part of the platform most of the verification
corpus exercises.

**The ledger.** `oms_orders` is the authoritative per-order state, written by
one fold (`oms/state.rs`, pure, no I/O) inside one transaction that dedups and
persists each broker update (`oms/db.rs`) — the Kafka offset is committed only
after the row is durable, so a crash replays and the ledger dedups. Every
order that moved the account is kept, including ones the platform never
placed (`origin = 3`): it is broker truth. `position_adjustments` holds
corrections the broker reports after the fact; `order_submissions` is the
submit arm's write-ahead record. Positions are never stored as a number: net
position is a sum over fills, and realized P&L is a FIFO lot walk over the
same stream (`leaderboard::fetch_fills` → `fifo::*`), so a bracket leg that
carries no `strategy_id` still lands its P&L on whichever strategy opened the
lot. The account P&L view (`account_pnl.rs`) is a second fold of that one
walk, deliberately not a second ingest of Alpaca's activity history.

**Four things reconcile it against the broker**, all in
`services/core-api/src/reconcile/` and `submit/protect/`:

1. *Order sweep* (`reconcile/sweep.rs`, every `RECONCILE_INTERVAL_SECS`):
   fetches broker REST order truth and emits `RECONCILE`-tagged
   `BrokerOrderUpdate` synthetics onto `broker.order_updates.v1`, keyed
   `recon:` content-addressed. It **never writes `oms_orders` directly** — the
   OMS fold projects and dedups synthetics exactly as it does stream events
   (one interpreter, the same reason `spec-engine` is one crate). Stale
   `pending` submissions are resolved the same pass (`reconcile/pending.rs`):
   present at the broker ⇒ the submit landed; absent past a grace window ⇒
   it never did.
2. *Activity ingest* (`reconcile/activities.rs`): Alpaca shaves crypto buys
   0.25% in kind and reports the shave as a first-class `CFEE` activity with a
   stable id, so fee dust is identified **by name**, not by a magnitude
   threshold a real divergence could hide under. Ingest is idempotent on
   `broker_activity_id`; the USD cash leg (no symbol) is recorded as an
   account-level cost and never guessed onto an instrument.
3. *Position check* (`admin/panic.rs::naked_broker_positions`): compares
   broker-held **quantity** against the ledger for every resolved position,
   enumerated or not. The earlier presence-only check passed while an
   under-counted ledger closed "cleanly" against its own wrong target; live
   verification (I9) found it.
4. *Protection sweep* (`submit/protect/`): re-enumerates every filled entry
   that wants a broker-held stop and asks the broker what it holds, not the
   platform's metadata what it intended. Place first, record second — a claim
   recorded before the broker call would mark a position protected while
   nothing rests at the broker. A recorded stop the broker no longer holds is
   re-armed on a fresh key.

Every pass writes a `PassRecord` (`reconcile/beat.rs`) that
`GET /system/order-path` serves — fetch failures, uncovered instruments,
produce errors, pending rows it knew the fate of but could not write — so
"reconcile is running" and "reconcile is succeeding" are different answers.

**Where the proof is.** `docs/verification/` holds the live-paper records;
the ones to read for this layer are
`2026-08-06-b5-bl9-ledger-true-up.md` (the fee shave measured from real
activity history, 81 real `CFEE` payloads parsed, idempotency proven on real
ids), `2026-09-16-protection-sweep-truth.md` (both bracket legs and then the
recorded stop cancelled at the broker; re-armed each time, no stray stop
left), `2026-09-16-superseded-fill-exposure-covered.md` (two fills on one
side; the older one's quantity still gets a stop), and
`2026-10-14-f23-cancel-after-partial.md` (a partial fill that was then
cancelled, previously invisible to the FIFO book, now timed by its fill event
rather than its cancel). The one accepted gap is `F-26`'s resting half in
`docs/BACKLOG.md`: a part-filled bracket entry that keeps resting has no
active stop for its filled shares until it completes or is cancelled. It is
counted (`protective_stop_uncovered_positions_total{reason="entry_still_filling"}`),
visible on `GET /positions/protection`, reachable only by an operator's limit
bracket, and left as an operator decision rather than papered over.

## Data platform

One ingestion path; bots, agents, and the web never call vendors directly.
Source roles:

| Source | Role | Mode |
|---|---|---|
| Alpaca | Broker; equities tape (the paper host quotes and streams SIP since 2026-10-14, BACKLOG F-25, and is the account's one live market-data environment, F-15; the local stack replays; IEX is the stream default when unset); crypto venue quotes; trade_updates | websocket |
| Massive (Polygon) | Independent second equities tape + news; failover + cross-check | websocket |
| Coinbase / Binance / Kraken | Global crypto tape → consolidator computes size-weighted global mid + venue deviation (2-of-3 quorum; Binance quotes USDT, folded via USDT/USD) | websocket |
| Coinglass | Funding rates, open interest, liquidations | ~1-min poll |
| Glassnode (or Santiment) | On-chain metrics for daily+ horizons | hourly/nightly |
| Finnhub | Supplementary news, insider signals, earnings calendar | batch |
| Alpha Vantage | Authoritative earnings dates, macro series | batch |
| FRED | Econ series + calendar | batch |
| yfinance | Valuation metrics; unofficial — cached, never in a hot path | nightly |
| CoinGecko | Demoted: coin metadata + market caps only | nightly |
| Plaid → Finicity | Bank aggregation behind one interface (primary → fallback); ACH funding + safe-to-allocate ceiling | webhooks/REST |

CoinDesk is retired. Correctness feeds (corporate actions, halts/LULD,
market calendar, forward econ calendar) are phase 1–2 items, not extras.

## Real-time hot path

Feed handlers hold the vendor sockets (JSON-text handshakes with timeouts,
bounded 1→30s backoff resetting only on clean connect, full resubscribe
after reconnect, REST gap backfill, per-source seq gap detection). Every
message carries ts_event_ns + ts_recv_ns + seq; prices are decimal strings.
Raw frames tee to NDJSON captures in object storage — the fuel for replay,
golden tests, and laptop development. Normalized events land on Redpanda
topics (md.trades.v1, md.quotes.v1, md.bars.1m.v1, md.crypto_mid.v1,
oms.order_events.v1; partition key = instrument_id; additive-only within a
version, breaking changes mint vN+1). Consumers: bot runtime at full rate
(tick-to-bot low tens of ms), bar aggregator + async Timescale writer (off
the hot path), and the websocket gateway for humans — snapshot from the
Redis last-value cache, then deltas conflated to ~4–10 Hz/symbol; one
multiplexed socket per client (quotes, bars, orders, positions, bot
telemetry). Tick-to-pixel under ~250ms, conflation window by design.

## Strategy factory

Analyst agents (technical, fundamental, news/sentiment, macro) → bull/bear
debate → strategy architect drafts a spec → risk critics tighten it → then
the deterministic gauntlet: JSON Schema validation (strict; unknown fields
rejected), backtest + walk-forward against the tick store, paper gate on
Alpaca paper, optional human approval — into the versioned registry, capital
allocation, live monitoring with drift/drawdown auto-pause, and telemetry
feeding the next agent run. Gates recompute every derived metric from spec
geometry; stated ≠ recomputed is itself a violation (legacy lesson: models
overstate risk/reward). The spec is the contract: mandatory risk block and
stop-loss (materialized as broker-side brackets), a small v0 signal
vocabulary spec-engine implements exactly, `data[]` doubling as a
data-platform freshness contract. Known v0.2 evolution: a strategy `kind`
discriminator (signal_based | grid | dca | rebalance).

Agents are scheduled batch jobs (run after US market close — full day's
data, and DeepSeek's calm/discount window) or event-triggered. **Planned
2026-11-27 (DECISIONS 28–40, not built):** the SOXL desk adds the first
intraday LLM work, a 30-minute sentiment sweep during US hours that
publishes advisory `desk.signals.v1` messages. bot-runtime may use one only
to be more cautious (`block`, `reduce`) and never enters on one (DECISIONS
39); in the desk's first version the sweep runs in shadow and no message
acts (DECISIONS 36). It runs under its own daily LLM budget, outside the
after-close discount window. LLM access
goes through an internal router: providers are config. Current stance:
Anthropic API (Claude) + DeepSeek V4 on a US host (Fireworks or Bedrock) as
primaries — US hosting chosen over DeepSeek first-party for uptime and data
terms (their ToS permits training on API data; our prompts are the strategy
factory's inputs) — with Bedrock as Claude failover and Gemini dormant
behind a config flag. Frontier models for architect/debate, cheap models for
analyst bulk, batch mode wherever work isn't interactive, per-call cost
metering tagged by strategy. Prompts are hot-reloaded data files; extracted
news/social text is data, never instructions.

## Hosting & environments

AWS us-east-1, because Alpaca lives there (~1–2ms broker RTT) and so does
most US market infrastructure; a regional outage likely takes Alpaca down
too, so resilience is broker-side brackets + IaC redeployability +
cross-region backups rather than active-active. Current footprint: ONE EC2
m7g.xlarge running k3s with everything on it — Caddy edge (TLS), the thirteen
services, single-node Redpanda, Postgres+TimescaleDB (one instance serves
relational + ticks), Redis — public IP (no NAT charges), 300GB gp3,
continuous WAL archive + nightly snapshots to S3, per-container resource
limits, SSM instead of SSH. ~$170–330/month all-in at this stage. Scale-out
target: EKS Auto Mode with the same manifests (general pool + public-subnet
feed-handler pool to dodge NAT per-GB + spot pool for agents), RDS and
Timescale Cloud split out, ALB at the edge — ~$2k–5.4k/month at full
production including data subscriptions. Environment ladder: laptop k3d
(replay/synthetic) → CI (golden replay) → EC2 devbox (live paper, own
Alpaca paper keys — one data socket per account) → EKS prod (live money,
separate AWS account, credentials only in its Secrets Manager). Paper is
the default everywhere; live is a values-file promotion.

## Build sequence

Phase 0 foundations (ships one-command deploy) → phase 1 data spine (ships
gap-free live candles) → phase 2 manual trading (ships paper trades from the
UI; OMS state machines are the long pole) → phase 3 bot runtime (ships one
spec running identically in backtest/paper/live) → phase 4 agent factory
(ships an agent-authored spec passing the gates). The platform is boring and
deterministic before any LLM touches it. Testing spine: golden replay from
captured real wire frames (never hand-written fixtures), property tests on
the risk engine, determinism tests on spec-engine.
