# Order-path trio — live paper verification (2026-08-02)

> **CORRECTION (2026-08-02).** This record repeats the claim that the paper
> account is not short-enabled (403 `40310000`). **That is wrong.** The account
> is short-enabled (`shorting_enabled: true`, `no_shorting: false`, margin
> multiplier 4, and an `AAPL` short-open accepted, 2026-08-02). The original
> 403 does not reproduce and remains unexplained; `SOXL` and all crypto are
> `shortable: false` at the **asset** level, which is a separate and real
> limit. See `docs/verification/2026-08-02-shorting-is-enabled.md`.
> Everything else in this record is unaffected.

Branch `order-path-trio`. Closes **B4-BL6**, **B4-BL7**, **B4-BL8** — three
display defects on the positions panel.

This is a **live Alpaca paper run**, as CLAUDE.md requires for any change to the
order path or a UI surface that can mutate account state. Real orders were
placed and closed at the broker.

## Account state

- Endpoint `https://paper-api.alpaca.markets`, account `ACTIVE`.
- **Before:** 0 positions, 0 open orders.
- **After:** 0 positions, 0 open orders. **Left flat.**
- Four real orders in total: two `buy 0.0005 BTC-USD.X`, both filled
  (`63252.487` and `63271`), and two closes, both filled (`0.00049875` each).
  Crypto chosen because it fills same-session.

`GET /v2/account` again reported `shorting_enabled: true`, which still
contradicts the 403 `40310000` recorded on short opens — the unresolved
contradiction in **T-BL2**. Unchanged by this work; noted because it was
observed again.

## Rig

Plain `docker run` Postgres + Redis + Redpanda (topics created by hand),
`cargo run -p core-api` with the submission arm **armed** against paper
(`SUBMIT_ENABLED=true`, `RECONCILE_ENABLED=true`), and `dx serve --web`. No
k3d, no Tilt, no Compose. Credentials came from `.env` and were never printed.

## What each item is, and how it was shown

### B4-BL8 — outcome severities were visually identical ✅ live

Every settled outcome rendered in one `text-xs text-slate-700`, so "succeeded
with a note" and "failed" differed only in a label prefix.

A real close was armed and confirmed through the browser. The settled cell's
class, read out of the DOM:

```
{"text": "Done", "cls": "px-4 pb-2 pt-1 text-xs bg-emerald-50 text-emerald-900"}
```

Pinned additionally by `every_outcome_severity_renders_distinctly`, which
asserts **pairwise** distinctness across all four variants — a partial collapse
(two of four sharing a class) is the same defect at smaller scale.

### B4-BL6 — a failed ledger fetch rendered as `LEDGER QTY 0` ✅ live

`merge_positions` defaults a missing id to `"0"`, which is correct when the
ledger genuinely has no row and wrong in the same shape as the existing
`broker_unavailable` case when the *fetch* failed and every id is "missing".

Staged with a fault-injecting pass-through (`scratchpad/faultproxy.py`,
session-local) that forwards everything to core-api verbatim **except**
`GET /positions/ledger`, which it answers 500. That isolation is the point: the
broker fetch still succeeds, so the row must still render while the ledger
column reports it could not be read. With a real broker position open:

```
BTC-USD.X | unknown (text-amber-700) | 0.00049875 | — | 63271 | Close …
```

Before the fix that cell read `0` — "we could not ask" indistinguishable from
"you hold nothing", the category error this panel's three-number design exists
to prevent.

**Display only.** `ledger_recheck` already re-reads authoritatively at confirm
time and refuses on error, so the close path fails closed independently of what
this cell shows. This changes what the operator sees, not what a Close does.

### B4-BL7 — a successful dedup was labelled "Needs attention" ⚠️ not live

`SubmitOutcome::Duplicate` mapped to `ActionOutcome::Attention`, so the outcome
that proves the arm-time idempotency key *working* — the entire protection
Branch 4 exists to provide — read as `Needs attention (duplicate)`. It now maps
to `Done`, carrying the same explanatory detail.

**This was not exercised against the broker.** Reaching a `Duplicate` through
the UI requires an *ambiguous* outcome first (a `Failed` with `Fate::Unknown`),
because after any known-fate outcome `key_may_be_live` is false and the next arm
mints a fresh key by design. Staging a genuine ambiguity means interrupting a
request mid-flight against a live broker, which was out of proportion to a
label change. Covered instead by
`a_duplicate_close_is_not_rendered_as_a_failure`, which now asserts the `Done`
mapping, that the detail still explains what happened, and that
`is_same_key_retryable()` remains false.

Two independent reasons the mapping change is safe: `settle` routes `Done` and
`Attention` through the *same* arm, and `is_same_key_retryable` was already
`false` for both — so the key lifecycle is untouched.

This also settles a disagreement inside the codebase: `order_ticket` has always
rendered `Duplicate` with its OK styling. The two surfaces now agree.

## Offline gates

`cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`,
`cargo fmt --all --check`, and the wasm32 check — **all exit 0**, each captured
without pipe-masking.

## Not proven

- **The B4-BL7 duplicate path, live** (above). The label is unit-tested only.
- **The SHORT path**, still — T-BL2 stands. This account cannot open a short and
  crypto cannot be shorted at Alpaca at all, so B4-C1's actual hazard remains
  unexercised end to end.
- **`Attention`, `Failed` and `Refused` rendering**, in a browser. Only `Done`
  was reached live; the other three severities are covered by the pairwise
  class test and were not displayed.
