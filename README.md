# capybara-platform

A market-facing execution system for one US equities + crypto brokerage
account, with an LLM research layer beside it. All Rust. The execution core —
order path, risk engine, broker-held protection, and a ledger reconciled
against the broker — is deterministic and runs on Alpaca paper today. A
multi-agent LLM strategy factory authors machine-readable strategy specs and
trade ideas; it can propose, and nothing it emits can reach the broker.

## Invariants

The whole design follows from a few rules that are enforced, not aspired to
(`CLAUDE.md` is the binding list; `docs/architecture/DECISIONS.md` has the
why):

- **LLMs propose, deterministic systems execute.** No LLM output sits in any
  order path. Agents write specs; `spec-engine` runs them. A trade idea may
  pre-fill the order ticket; only the operator's submit sends an order.
- **One order path.** Human or bot, every order flows gateway → OMS → risk
  engine → Alpaca. The broker client is linkable only from three crates
  (`scripts/check_vendor_isolation.py` fails CI otherwise), and a
  NetworkPolicy holds bot runners to an in-cluster egress list — a build-time
  guarantee and a runtime one.
- **One interpreter.** The same `spec-engine` crate runs in `bot-runtime` and
  the backtester; a spec must decide identically in both.
- **Broker-side protection.** Every bot position is guarded by bracket/OCO
  orders held at Alpaca. A dead platform leaves no naked position.
- **Money is never a float.** Decimal strings on the wire, `rust_decimal` in
  code. Golden fixtures are captured real wire frames, never hand-written.
- **Paper is the default.** Live is a values-file promotion, not a code
  branch; live credentials exist only in the live AWS account.

## What is here

Thirteen services run in-cluster behind a live SIP equity spine and public
crypto venue sockets:

| Service | Role |
|---|---|
| `feed-handlers` | Vendor sockets → normalized `md.*` topics; raw frames captured for replay |
| `consolidator` | Bars, crypto global mid, Timescale writer |
| `core-api` | OMS, risk engine, submit arm, **reconciliation and protection sweeps**, P&L |
| `gateway` | One multiplexed websocket per client; Redis snapshot + conflated deltas |
| `bot-runtime` | Runs `spec-engine` against the live tape |
| `strategy-controller` | Reconciles bot-runtime Deployments from the strategy registry: activating a strategy makes it run |
| `agent-runner` | The only service that may call an LLM; strategy factory + trade-idea committee |
| `idea-scout` | Post-close and on-demand scans that seed trade ideas |
| `scanner` | Pre-market scanner: ranks the whole US equity universe by gap and volume |
| `mcp-server` | MCP research and action surface for a human operator over core-api |
| `bank-sync` | Read-only net worth from bank aggregation |
| `telegram-bot` | Alerts and read-only commands on the operator's phone; a thin client of core-api, health-only until armed |
| `web-ui` | Dioxus fullstack (SSR + WASM) — the sole frontend |

Plus tools (`replay`, `synth`, `backtester`, `backfill`, `gap-stats`,
`promote`) and shared crates (`spec-engine`, `contracts`, `bus`,
`marketdata`, `marketdata-store`, `llm`, `trade-idea`, `promotion`,
`context-sources`, `common`).

## Where to read

| Path | What it is |
|---|---|
| `docs/architecture/OVERVIEW.md` | The shape and the reasoning. Start with **Order path** and **Settlement & reconciliation**. |
| `docs/architecture/DECISIONS.md` | The decision log |
| `CLAUDE.md` | Binding rules, legacy lessons, test gates — loaded by every agent session |
| `docs/ENGINEERING.md` | How the repo is built: the constitution file, spec/plan pairs, record-beats-doc, the live-paper gate |
| `docs/verification/` | Live-paper evidence records. When a doc and a record disagree, the record wins. |
| `docs/BACKLOG.md` | The defect backlog, with what was accepted and why |
| `PLAN.md` | Phased task list and the legacy decommission checklist |
| `contracts/` | Protos, strategy-spec JSON Schema, instrument registry — language-neutral truth |
| `docs/legacy/` | Harvest from the decommissioned Capybara Dashboard |

## State

Phases 0–4 have shipped. The platform trades on paper from the UI and from
bots, the strategy factory is armed for authoring under per-run and daily LLM
caps, and an admin can ask it for a strategy from `/factory`. What is open is
`PLAN.md`'s legacy decommission checklist and the defects in `docs/BACKLOG.md`.

The environment ladder is laptop (k3d, replay) → CI (golden replay) → EC2
paper host (k3s, live Alpaca paper) → EKS Auto Mode (live). Identical
manifests; five overlays: `local`, `ci`, `devbox`, `livebox`, `prod`.
`livebox` exists and is disarmed.

## Working in it

`just test`, `just lint` (fmt + clippy `-D warnings`), `just contracts`. Any
change to the order path, the broker integration, or a UI surface that can
mutate account state is not done until it has run against the live paper
account and a record of that run is in `docs/verification/` — see
`CLAUDE.md` → Testing.
