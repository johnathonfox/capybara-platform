# trading

Greenfield stock + crypto trading platform: manual trading, deterministic
strategy bots, and a multi-agent LLM strategy factory that authors
machine-readable strategy specs. Replaces the decommissioned Capybara
Dashboard. All-Rust services, contracts-first, no LLM in any order path.

## Start here

1. `git init && git add -A && git commit -m "scaffold"` — Claude Code keys
   its project memory off the git root.
2. Open Claude Code in this directory and say:
   **"Read CLAUDE.md and PLAN.md, then execute phase 0."**
3. Keep sessions phase-scoped. CLAUDE.md is the living constitution — when a
   decision changes, the edit lands there.

## Map

| Path | What it is |
|---|---|
| `CLAUDE.md` | Binding decisions, conventions, legacy lessons — loaded by every Claude Code session |
| `PLAN.md` | Phase 0–1 task lists, phase 2–4 seeds, legacy decommission checklist |
| `contracts/` | Language-neutral source of truth: protos, strategy-spec JSON Schema, instrument registry |
| `crates/` | Shared Rust libraries — `spec-engine` is the one interpreter bots and the backtester share |
| `services/` | The six deployables (feed-handlers, consolidator, core-api, gateway, bot-runtime, agent-runner) |
| `tools/` | replay, synth, backtester |
| `deploy/` | k8s base + `local/ci/devbox/prod` overlays, Terraform |
| `docs/architecture/` | Design overview + decision log (the output of the design process) |
| `docs/legacy/` | Harvest from the old system: LESSONS, FEATURES, DATA_EXPORT |
| `services/web-ui/` | Dioxus (Rust/WASM) fullstack app — the sole frontend |

## State of this repo

Scaffold only: the workspace compiles as empty stubs, `scripts/validate_contracts.py`
passes, and CI is wired for fmt/clippy/test plus contract validation. No
phase 0 work has started. The environment ladder is laptop (k3d, replay
data) → CI (golden replay) → EC2 dev box (k3s, live paper) → EKS Auto Mode
(live) — identical manifests, different overlay values.
