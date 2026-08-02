# R-BL4 — the promotion gate, live verification (2026-08-02)

core-api now **decides** the promotion verdict instead of reading it out of the
submitted body.

Not a broker run — the registry never touches Alpaca. Verified against a local
core-api with a throwaway Postgres, driving the **real `tools/promote --submit`
CLI** rather than hand-built bodies.

## The leverage

`promotion::geometry::recompute` takes **only the spec** — no bars, no
backtest, no external state — and core-api already holds the spec for every
`(id, version)` in `strategies.spec`. So the geometry half of the gauntlet is
reproducible server-side from data the submitter does not control. That is the
entire basis for this check, and it is why R-BL4 turned out to be closable at
all without moving the backtester onto the write path.

## The asymmetry

**A submitted `Fail` is trusted. A submitted `Pass` is not.**

core-api cannot reproduce the backtest half, so a `Fail` may rest on evidence
it cannot see and refusing it would be wrong. A `Pass` is a claim that *every*
gate passed, including the ones core-api can check itself — so any enforced
geometry violation contradicts it outright. This fails closed in the direction
that matters: the worst case is a legitimate strategy refused, never a forged
one approved.

## Live results — 4 of 4

| Case | Submitted | Result |
|---|---|---|
| Bare hand-written forgery `{"verdict":"Pass"}` | Pass | **422 `recomputed_missing`**, status stays `candidate` |
| Real `tools/promote --submit`, gauntlet returned Fail | Fail | **accepted**, recorded `Fail`, status `rejected` |
| Real `tools/promote --submit`, gauntlet returned Pass | Pass | **accepted**, status `approved` |
| Real report, `recomputed.risk_reward` tampered to `99.0` | Pass | **422 `recomputed_mismatch`**, status stays `candidate` |

The last row is the important one: a *well-formed* report, produced by the real
CLI, with one number changed. Nothing about its shape gives it away — only the
recompute does.

The two "accepted" rows matter just as much. A gate that refused everything
would satisfy both refusal rows and be worthless; these prove the real producer
still works end to end.

## Two checks that would have caught a silent break

**`a_real_producer_report_is_accepted`** feeds the gate a genuine
`promotion::report::PromotionReport`, whose `gate` field is
`#[serde(flatten)]`ed — which is what puts `recomputed`/`stated`/`verdict` at
the top level where the gate looks. Every other unit test uses a hand-built
body and would pass even if the real wire shape had moved.

**The Postgres suite is `#[ignore]`d**, so `cargo test --workspace` would have
stayed green while every promotion in it 422'd. It was run explicitly: 11
passed, including a new
`a_service_token_cannot_forge_a_promotion_verdict_either` that pairs with
R-BL1's human-forgery test — one proves the wrong *principal* is stopped, the
other that the right principal cannot assert whatever it likes.

## Offline gates

`cargo test --workspace`, `clippy --workspace --all-targets -- -D warnings`,
`cargo fmt --all --check` — all exit 0.

## Not closed

**The backtest block is still unverified.** `check::check` runs the geometry
gates only; Sharpe/drawdown/trade-count live in `fold_backtest_gates` on the
producer side. A token holder can still submit honest geometry with a
fabricated `backtest` block and have it stored and ranked on the leaderboard.

**`service` is still one shared principal** — `agent-runner` (the LLM service)
and `tools/promote` present the same token and are indistinguishable to the
registry.

Both are recorded in `docs/BACKLOG.md` under R-BL4, which is marked
**PARTLY FIXED** rather than closed.

---

# Part 2 — the backtest half (same day)

The first pass closed the geometry half and left the backtest block
unverified. This closes it, and R-BL4 is now **FIXED** rather than partly.

## The approach, and why not the obvious one

The obvious fix is to verify the submitted `sharpe`/`max_drawdown_pct`. That is
not possible honestly: the wire report carries no bar range, no capital and no
fee/slippage settings, and `tools/promote --bars` takes a **local file path**
core-api may never have seen. Verifying a claim requires reproducing the run
that produced it, and the inputs are simply not on the wire.

So core-api does not verify them. `strategy_registry::backtest_gate` runs
**its own backtest** over its own `md_bars_1m` bars, through the same
`backtester::run_backtest` → `spec_engine` interpreter the submitter used, and
gates on that. The submitted block never influences the verdict.

That is the LESSONS rule applied literally: *never trust model-stated numbers;
recompute every derived metric and gate on the recomputed value.*

## The leaderboard is fixed for free

`leaderboard::parse_backtest` ranks on `report->'backtest'`. The handler now
overwrites that key with core-api's own summary and preserves the submitter's
under `claimed_backtest`. **A fabricated Sharpe can no longer rank**, with no
change to the leaderboard code.

## Live results

Rig: throwaway Postgres with a `marketdata` database holding 3 000 seeded 1m
bars for `BTC-USD.X`; core-api with `MARKETDATA_DB` configured.

| Case | Result |
|---|---|
| Honest geometry + **fabricated backtest** (`sharpe 99`, `+500%`, 9 999 trades), proposed `Pass` | **`rejected`**. Stored `backtest` = core-api's own (`sharpe 0`, 0 trades); the fabrication preserved under `claimed_backtest` |
| Genuine report, core-api's own backtest clears core-api's configured gates | **`approved`**, stored `backtest` = core-api's own (136 trades over the seeded bars) |
| No marketdata reachable | **`rejected`** — `backtest_unavailable` (asserted by the Postgres suite) |

The middle row matters as much as the first: without it this would be a change
that merely blocks everything. It is the evidence that promotion still works.

## Two defects found by running it

**A hung write path.** With no marketdata reachable, the integration suite took
**60 s** — the marketdata connect timed out slowly on every promotion. There is
now a `budget_ms` (default 20 s, `PROMOTION_BACKTEST_BUDGET_MS`) around the
whole verification; a timeout is an `Unavailable`, so bounding it changes how
long a refusal takes, never whether it refuses. The suite now runs in ~5 s.

**Hardcoded policy.** The first cut passed `GateConfig::default()` at both call
sites, which violates CLAUDE.md's *config via env, no config constants in
code* — and left no way to shadow-mode a gate, which is exactly what
`GateConfig`'s `enforce_*` flags exist for. `gate::gate_config_from_env` now
reads all fourteen fields, defaulting to the previous values.

## Not closed

**Per-service tokens.** `agent-runner` and `tools/promote` still present the
same `BOT_SERVICE_TOKEN`. This is no longer a verdict-integrity issue — neither
can assert a passing verdict core-api has not reproduced — but distinguishing
the two principals is still worth having for audit.

**core-api's bars are its own.** It gates on the data it holds, which may
differ from what the submitter tested against. That is the intended design (its
numbers are authoritative), but it means a strategy can pass the submitter's
backtest and fail core-api's, and the operator sees only the latter.
