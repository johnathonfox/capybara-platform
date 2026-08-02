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
