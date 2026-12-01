# CLAUDE.md — trading platform

Stock + crypto trading platform: manual trading plus deterministic strategy
bots, with a multi-agent LLM "strategy factory" that authors machine-readable
strategy specs. Greenfield rebuild — the legacy app is decommissioned. The
architecture was settled in a prior design process; the decisions below are
records, not suggestions. Do not re-derive them.

**Where things are written down.** This file = binding rules (loaded every
session). `PLAN.md` = phased task list + decommission checklist; read before
starting work. `docs/architecture/OVERVIEW.md` = the shape and reasoning,
`docs/architecture/DECISIONS.md` = the decision log — read these for the *why*
behind a rule. `docs/legacy/{LESSONS,FEATURES,DATA_EXPORT}.md` = harvest from
the old system. `docs/verification/` = live-paper evidence records; when a doc
and a verification record disagree, **the record wins** — it is the only one of
them that is evidence rather than a summary.

**Current state (2026-10-01): phases 0–4 have all shipped** and run on paper —
see `PLAN.md`'s "Post-Phase-4 delivered" for what exists and what is next.
Fourteen services run in-cluster (`idea-scout` joined 2026-10-02, `bank-sync`
2026-10-04 for read-only net worth, see `docs/runbooks/net-worth.md`;
`telegram-bot` 2026-10-23, alerts and read-only commands on the operator's
phone, health-only until armed, see `docs/runbooks/telegram-bot.md`;
`index-watch` 2026-11-29, 24-hour alerts on the SOXL desk's underlying
stocks with the desk paused, DECISIONS 44, see `docs/runbooks/index-watch.md`;
from 2026-11-30 it also scores the stocks and issues graded, long-only
recommendations (never orders, DECISIONS 45), with a 30-minute LLM sweep, a
5:00 Pacific daily brief, and SOXL's and SOXS's flows (volume and FINRA
off-exchange short sales, never their price), all on the paper host; the
telegram bot armed there 2026-11-30; trade ideas
run automatically on the paper host only, ranked from 2026-10-26 by the swing
funnel's breakout setups on a five-day live gate (F-44 D), unless an admin
pauses the daily idea scan on `/ideas` (DECISIONS 26), see
`docs/runbooks/trade-ideas.md`), the equity spine reads SIP, and
the LLM strategy factory is armed for authoring. Since 2026-10-09 an admin can
ask the agents for a strategy on `/factory` (strategy briefs, DECISIONS 22;
armed on the paper host only under per-run and daily LLM caps, see
`docs/runbooks/strategy-briefs.md`); core-api's gate judges what they register
and activation stays an admin's step. Since 2026-10-19 the order ticket starts
as a bracket with rule-based levels filled in, and can "Ask the analyst" for
them (DECISIONS 24: one capped model call, checked by core-api, paper host
only); only the operator's click uses an answer. `PLAN.md`'s open work is its legacy
decommission checklist (5 items, including credential rotation), the
nice-to-haves below it, and the SOXL desk section (designed 2026-11-27/29 and
reviewed against the code 2026-11-29, DECISIONS 28–45; D1 and D2 are built and
nothing trades; the window study (D14) ran 2026-11-30 and hit its stop rule, so the design is back with the operator and the desk is
paused while the index watch, DECISIONS 44, alerts on its stocks and, DECISIONS 45,
shows its scores and graded recommendations (never orders); several tasks are
blocked on operator decisions); the defect backlog is `docs/BACKLOG.md`. This line read
"fresh scaffold — every crate/service is a stub that compiles; no phase 0 work
has started" from 2026-07-07 until 2026-10-01, through 881 commits — long
enough to have told many sessions to re-scaffold work that already existed.
Keep it current.

## Non-negotiable principles

1. **LLMs propose, deterministic systems execute.** No LLM output ever sits in
   a live order path. Agents emit strategy specs; `spec-engine` executes them.
   Trade ideas (DECISIONS 21) may pre-fill the order ticket, but only the
   operator's own submit sends an order.
2. **One order path.** Every order — human or bot — flows gateway → OMS →
   risk engine → Alpaca. No other route may exist.
3. **Contracts first.** Everything under `contracts/` is the source of truth.
   Changes within a topic version are additive-only; breaking changes mint a
   new versioned topic (e.g. `md.trades.v2`) beside the old one. CI enforces.
4. **Money is never a float.** Prices and sizes are decimal strings on the
   wire, `rust_decimal` in code.
5. **Every market message** carries `ts_event_ns`, `ts_recv_ns`, and a
   per-source `seq` (gap detection and latency tracking come free).
6. **Broker-side protection.** Every bot position is guarded by bracket/OCO
   orders held at Alpaca. Never in-memory "mental stops."
7. **Paper is the default.** Live is a values-file promotion, never a code
   branch. Live credentials exist only in the live AWS account.
8. **One interpreter.** The same `spec-engine` crate runs inside `bot-runtime`
   and the backtester. Never fork strategy-interpretation logic.
9. **Single operator.** The platform runs one broker account and one trading
   operator. Orders, positions, and account equity are account-level broker
   facts: they are never partitioned per user, and any UI that shows them
   MUST show them account-wide and label them as such. A second operator is a
   design change — it needs a sub-ledger reconciled against broker truth —
   not a feature flag.

## Legacy lessons — binding; full detail in docs/legacy/LESSONS.md

- **Golden fixtures are captured real wire frames, never hand-written.** The
  old system's fabricated fixtures stayed green while real frames failed.
- Alpaca sends money/qty as quoted strings, and `trade_updates` carries no
  `event_id`: parse to decimals at the boundary; synthesize idempotency keys
  (`stream:<order_id>:<event>:<ts_ns>`); tag reconcile-synthetic events apart
  from stream events and keep every consumer of synthetics idempotent.
- Crypto: broker order streams use slashless symbols (`SOLUSD`) — normalize
  through the registry; crypto closes need GTC (DAY is rejected); notional
  buys are fee-shaved, so protective closes sell
  `min(ledger_qty, broker qty_available)`.
- Pace all outbound broker calls client-side (paper ≈ 200 req/min); an SDK
  429-retry hang is worse than waiting for a slot.
- Validators are market-calendar-aware (skip freshness/marketability checks
  when the market is closed) and order-type-aware (no marketability check on
  stop_limit; bracket child legs bypass).
- **Never trust model-stated numbers.** Recompute risk/reward and every
  derived metric from spec geometry; gate on the recomputed value and flag
  stated ≠ recomputed.
- Agent inputs from news/social are untrusted data, never instructions:
  length-cap and paraphrase before any model sees them.
- The strategy spec stays strict (validate, reject, retry). Lenient parsing
  (drop unknown keys) applies only to intermediate agent outputs.

## Stack

- **Services: Rust** — tokio, axum, sqlx, rdkafka, prost, rust_decimal, serde.
  Workspace lints: `clippy -D warnings`. Python is allowed only in optional
  research notebooks, never in services.
- **Web:** Rust — Dioxus 0.7 fullstack (SSR + WASM client), Tailwind CSS v4.
- **Data:** Redpanda (Kafka protocol), Postgres + TimescaleDB (single instance
  at dev scale), Redis (last-value cache, gateway pub/sub).
- **Deploy:** k3d locally → single EC2 running k3s → EKS Auto Mode. Identical
  manifests; only `deploy/k8s/overlays/{local,ci,devbox,livebox,prod}` differ.
  `devbox` and `livebox` are the two bare k3s hosts — `capybara-paper` and
  `capybara-live`. `livebox` is DISARMED and paper-default: that host is
  intended to become the real-money one eventually, so its values file exists
  now to be promoted per principle 7, not written on the day it is needed.
- **LLMs (phase 4 only):** via internal router. Primaries: Anthropic API +
  DeepSeek on a US host. Bedrock and Gemini are dormant config entries.
  Prompts are data files under `services/agent-runner/prompts/`, hot-reloaded,
  never compiled in.

## Repo layout

```
contracts/            proto/, schemas/, registry/ — language-neutral truth
crates/
  contracts/          prost-generated types, spec structs, registry loader
  spec-engine/        THE strategy interpreter (bots + backtester share it)
  indicators/         pure decimal indicator math (ATR, …), shared, WASM-safe
  bus/                topic constants, typed producers/consumers
  marketdata/         normalizers, decimal helpers
  common/             config, ids, telemetry
services/
  feed-handlers/  consolidator/  core-api/  gateway/  bot-runtime/  agent-runner/
  web-ui/         Dioxus fullstack app (SSR + WASM) — the sole frontend
tools/
  replay/  synth/  backtester/
deploy/
  k8s/ (base + overlays)   terraform/
```

## Conventions

- Instrument ids come from `contracts/registry/instruments.yaml`
  (`AAPL.US`, `BTC-USD.X`), or, for US equities only, the synthetic `SYM.US`
  rule (DECISIONS 20: human orders; DECISIONS 23: bots on followed equities
  where `BOT_FOLLOWED_EQUITIES` is armed). Venue symbol mapping happens in
  feed handlers only.
- Topics: `md.trades.v1`, `md.quotes.v1`, `md.bars.1m.v1`, `md.crypto_mid.v1`,
  `oms.order_events.v1`. Partition key = `instrument_id`.
- Errors: `thiserror` in library crates, `anyhow` only at binary edges.
- Config via env + overlay values. No config constants in code. No secrets in
  code, manifests, or this file. An admin setting (DECISIONS 26) may narrow
  what env arms, never arm.
- Shared dependency versions live in `[workspace.dependencies]`.
- Conventional commits; one small PR per PLAN.md task.

## Testing

- **Golden replay:** recorded vendor payloads (NDJSON) replayed through
  handlers in CI; emitted candles must match fixtures exactly.
- **Property tests** (proptest) on the risk engine — it's the component where
  a missed edge case costs money.
- **Determinism:** a spec must produce identical decisions in backtest and
  live modes given identical input.
- **Live paper verification is mandatory, not optional.** Any change to the
  order path, the broker integration, or a UI surface that can mutate account
  state is **not done** until it has been run against the live Alpaca **paper**
  account. Standing authorization: run it, don't ask. Leave the account flat
  (0 positions, 0 open orders) and say so. Still ask before any live/real-money
  run. A green `cargo test --workspace`, clean clippy, and a green WASM build
  are **not** evidence — all three passed while every authed route crashed on a
  cold page load for two entire slices. Local recipe: plain `docker run`
  Postgres + `cargo run -p core-api` + `dx serve`; never k3d/Tilt/Compose.
  Prefer crypto (fills same-session; equities can sit unfilled outside RTH).
  **Shorting: the account IS short-enabled** — `shorting_enabled: true`,
  `no_shorting: false`, margin multiplier 4, and a short-open on `AAPL` was
  accepted (2026-08-02). Shortability is *per asset*: `SOXL` and every crypto
  pair are `shortable: false`, `AAPL`/`SPY` are `shortable: true`. An earlier
  version of this rule asserted the account was not short-enabled and told
  every report to repeat it — five did, and none re-tested it. Do not
  reinstate that. A short path can be proven live on a `shortable: true`
  equity during market hours; the earlier 403 `40310000` does not reproduce
  and is unexplained (see
  `docs/verification/2026-08-02-shorting-is-enabled.md`).

## Commands (keep current)

Working today (scaffold stage):
- `just test` (= default) → `cargo test --workspace`; single test:
  `cargo test -p <crate> <name>` (e.g. `cargo test -p contracts registry_roundtrip`).
- `just lint` → `cargo fmt --all --check` **and**
  `cargo clippy --workspace --all-targets -- -D warnings` (CI runs both; `-D warnings` is the gate).
- `just contracts` → `python3 scripts/validate_contracts.py` (validates protos +
  `instruments.yaml` against the JSON Schema). Python here is a build/validation
  script, not a service — it does not violate the no-Python-service rule.
- `cargo check` for a fast compile pass.

Stubs until their phase lands (echo a PLAN.md pointer, no-op otherwise):
- `just dev` (phase 0: k3d + tilt), `just replay <capture>` (phase 1).

## Do not

- Add a Python service, or call any LLM from anywhere except `agent-runner`.
- Call vendor APIs from bots, agents, or web — only feed handlers and batch
  jobs touch vendors.
- Mutate a published schema, topic payload, or golden fixture in place.
- Start work without reading PLAN.md; keep PLAN.md checkboxes current.

## Agent skills

### Issue tracker

GitHub Issues on `johnathonfox/capybara-platform`, via the `gh` CLI;
`docs/BACKLOG.md` stays the standing backlog. See
`docs/agents/issue-tracker.md`.

### Triage labels

The five default roles, each label string equal to its name. See
`docs/agents/triage-labels.md`.

### Domain docs

Single-context, but mapped to this repo's existing `docs/architecture/` files
rather than `CONTEXT.md` + `docs/adr/`. See `docs/agents/domain.md`.
