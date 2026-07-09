# PLAN.md — build plan

Work one phase per session where possible. Check boxes as tasks land.
Phases 2–4 get planned in detail when phase 1 ships — the seed lists below
capture what the legacy harvest proved is core, so nothing gets lost.

## Phase 0 — foundations  (ships: one-command deploy)

- [x] Cargo workspace matching the layout in CLAUDE.md; every service is an
      empty binary that boots, logs via `tracing`, and serves `/healthz`
- [x] `crates/contracts`: prost build for `contracts/proto/`, serde structs
      for the strategy spec, loader + validator for `instruments.yaml`
      (including slashless order-stream symbol normalization), round-trip tests
- [x] CI (GitHub Actions): fmt, clippy `-D warnings`, check, test on every PR;
      multi-arch images (arm64 primary — Apple Silicon dev, Graviton prod)
- [x] `deploy/k8s`: base manifests + overlays `local|ci|devbox|prod`;
      k3d bootstrap script; `justfile` targets `dev`, `test`, `replay`
- [x] Observability baseline in `crates/common`: tracing subscriber +
      Prometheus exporter + clock-drift (NTP offset) in `/healthz` — a skewed
      clock corrupts trading decisions silently; Grafana in the local overlay

**Milestone:** `just dev` brings up the full (empty) stack on a laptop; CI green.

> Status (2026-07-07): all phase 0 deliverables landed and verified. Green:
> `cargo fmt/clippy -D warnings/test` (13 tests), `validate_contracts.py`,
> services serve `/healthz`+`/readyz`+`/metrics`. `kustomize build` succeeds for
> all four overlays (local = 22 resources incl. Grafana; ci/devbox/prod = 20,
> no Grafana; prod core-api replicas=2; Postgres password only via secretKeyRef).
> The `gateway` image builds via the Dockerfile and the running container serves
> health + metrics. **Milestone verified end-to-end:** `just dev`'s path
> (bootstrap.sh + `tilt ci`) built all six service images into the k3d registry
> and reported "SUCCESS. All workloads are healthy" — all six services +
> redpanda/postgres/redis Available with passing `/readyz`, and in-cluster
> `/healthz` reported clock state `ok` (offset −1 ms). One follow-up: Grafana
> (the sole addon with no Tilt-built image) is pruned under `tilt ci`; the
> manifest is valid (kustomize/kubectl render + run it) — fix by rendering with
> the kustomize binary in the Tiltfile or labeling the addon into Tilt's set.

## Phase 1 — data spine  (ships: gap-free live candles)

- [x] `crates/bus`: topic constants, typed producers/consumers, CI check that
      schema changes are additive-only within a version
- [~] `feed-handlers`: Alpaca equities websocket (start on the free IEX feed),
      normalize → `md.trades.v1`. Requirements from the legacy harvest:
      JSON-text handshakes wrapped in timeouts (Alpaca silently ignores binary
      frames); close half-open sockets before retrying; bounded backoff
      (1s→30s) that resets only after a clean connect; resubscribe the full
      demanded symbol set after every reconnect; REST backfill on gaps
      → Streaming path done: `crates/marketdata` normalizer (money-never-float,
        registry symbol resolution, RFC3339→ns) + the ws stream handler with the
        timed JSON handshake, fresh-socket-per-retry, 1s→30s reset-on-clean
        backoff, and full resubscribe. Unit-tested; boots health-only without
        creds. **Remaining:** REST gap backfill on reconnect, and a live paper
        smoke test with real credentials.
- [ ] Fixture capture: record real wire frames as the golden set — including a
      no-`event_id` `accepted` trade_update and a slashless crypto fill
      (docs/legacy/LESSONS.md is the shopping list)
- [ ] Raw-payload capture: tee vendor frames as NDJSON to object storage
      (filesystem or MinIO locally, S3 on the box)
- [ ] `tools/replay`: play captures onto the local bus at 1x or Nx speed
- [x] `tools/synth`: random-walk trade generator + mock broker fills
      (trade generator done — deterministic SplitMix64 walk → `md.trades.v1`;
      mock broker fills defer to phase 2 with the OMS/order path)
- [x] Bar aggregator: trades → 1m bars → `md.bars.1m.v1`
      (`marketdata::bars::Aggregator` — deterministic decimal OHLCV; the
      `consolidator` service consumes `md.trades.v1` and produces bars, with a
      wall-clock flush for quiet instruments)
- [x] Timescale writer: consume topics → hypertables (compression policy on)
      (all four `md.*` topics — trades/quotes/bars/crypto_mid — land in
      `consolidator` hypertables; at-least-once via bus manual-commit +
      `ON CONFLICT DO NOTHING`; compression after 7 days; verified
      end-to-end: synth → bus → hypertables, with dedup and DB-outage
      resilience)
- [ ] Crypto: Coinbase/Kraken/Binance websockets → consolidator →
      `md.crypto_mid.v1` with venue-deviation vs the Alpaca crypto quote
- [ ] Golden replay test #1 wired into CI

**Milestone:** replaying a recorded day yields byte-identical candles every
run; a live paper feed streams into Grafana on the dev box.

## Phase 2 seeds — core per the legacy harvest (plan when phase 1 ships)

- Order reconciliation job: broker truth vs local state, idempotent, with
  reconcile-synthetic events tagged apart from stream events
- Emergency controls: cancel-all + flatten-all, admin-gated
- Client-side broker rate pacing: cancellation-safe min-interval gate on all
  outbound trading calls
- Asset-class order rules: crypto uses GTC; protective closes read broker
  `qty_available` and sell `min(ledger, available)`
- Validators: market-calendar-aware, order-type-aware, with a rejection DLQ
- Auth: MFA/TOTP, CSRF double-submit (webhook paths exempt), rate limiting
- Watchlist; warm positions cache; typed ws events
  (`quote.update` / `order.update` / `position.update`)

## Phase 3–4 seeds

- Spec v0.2: strategy `kind` discriminator (signal_based | grid | dca |
  rebalance) — the legacy grid/DCA engines don't fit the signal/entry/exit
  shape; additive change when it lands
- Promotion gates recompute every metric from spec geometry; stated ≠
  recomputed is itself a flag
- Router hygiene: token floors for reasoning models (tiny max_tokens returns
  empty strings), adaptive retries under throttling, CoT-leak validator;
  lenient parsing for intermediate agent outputs only
- Injection guardrails on extracted news/social text before any model call

## Legacy decommission checklist (run before cutover)

- [ ] Verify the live archive dir now — the default is /tmp/capybara_archives;
      if unconfigured, blobs are already being lost on every reboot
- [ ] `pg_dump -Fc` full baseline + schema-only dump, then CSV/JSONL per
      docs/legacy/DATA_EXPORT.md (JSONL for agent_runs, opportunities,
      monthly_statements, lifecycle events — preserve `audit_hash` and
      `event_metadata` byte-for-byte or chain verification breaks)
- [ ] Encrypt the export at rest: it contains plaintext Alpaca creds, TOTP
      seeds, and Plaid tokens, and production runs live money
- [ ] Archive to a read-only S3 bucket with a Glacier lifecycle; do not import
      legacy rows into the new system's tables
- [ ] Rotate Alpaca, Plaid, and every credential that ever touched the legacy
      repo; then freeze the repo read-only

## Deliberately dropped (nice-to-have; revisit post-phase-4)

Telegram delivery, statements/PDF, confidence leaderboard, dark-pool scanner,
StockTwits/FinBERT social sentiment, MCP server, net-worth UI, local LLMs.

## Parking lot (do not start)

- OMS / risk engine / gateway / web — phase 2
- spec-engine + backtester + registry — phase 3
- Anything involving an LLM — phase 4
