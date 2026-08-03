# B4-BL1 / B4-BL2 / B4-BL3 / B4-BL4 — the close idempotency key outlives the arm

> **CORRECTION (2026-08-02).** This record repeats the claim that the paper
> account is not short-enabled (403 `40310000`). **That is wrong.** The account
> is short-enabled (`shorting_enabled: true`, `no_shorting: false`, margin
> multiplier 4, and an `AAPL` short-open accepted, 2026-08-02). The original
> 403 does not reproduce and remains unexplained; `SOXL` and all crypto are
> `shortable: false` at the **asset** level, which is a separate and real
> limit. See `docs/verification/2026-08-02-shorting-is-enabled.md`.
> Everything else in this record is unaffected.

**2026-08-02. Live, against the Alpaca *paper* account. Account left flat
(0 positions, 0 open orders), confirmed at the broker.**

Four backlog entries, one refactor. All four described the same sentence from a
different angle: **the key's lifetime was the arm's lifetime.** The close's
`client_order_id` lived on the `Armed` snapshot inside the panel's single
`ActionPhase`, so arming another row, arming the other action, pressing Cancel,
or reloading each destroyed a key the broker might still be holding — and the
next Close minted fresh. On a SHORT that is finding B4-C1: two covers each buy
the full short and leave the position long with no protective legs.

The key now lives in `services/web-ui/src/trading/live_keys.rs`, keyed by
`(instrument_id, action)`, persisted to `localStorage`, and held beside the
phase in `ActionState`. `Armed::key_may_be_live` is **deleted** — liveness is
membership in the store, so there is one source of truth and a snapshot can no
longer disagree with it.

## Rig

Plain `docker run` Postgres (TimescaleDB image) + Redis + Redpanda,
`cargo run -p core-api` armed against paper (`SUBMIT_ENABLED=true`,
`RECONCILE_ENABLED=true`, `AUTH_ENABLED=true`), and `dx serve --web`. No k3d,
no Tilt, no Compose. Credentials came from `.env` and were never printed.

Two deliberate rig deviations, both recorded because they weaken something:

- **`SUBMIT_MAX_QUOTE_AGE_NS` widened to 600 s** (production default 30 s). No
  feed handler runs in this rig, so the last-value quote cache ages out and the
  first order was refused `stale_quote` at 36 s. A config knob, not a code
  path, and unrelated to the key lifecycle.
- **A fault-injecting pass-through on :8090** (`scratchpad/faultproxy.py`,
  session-local) sitting between web-ui and core-api. It forwards everything
  verbatim except `POST /positions/{id}/close`, which it can fail on demand in
  two modes. **This is the only way to stage a genuine ambiguity** — a
  `Fate::Unknown` outcome — which is the precondition for every property under
  test, and which the previous B4 run explicitly could not reach (see
  `2026-08-02-order-path-trio-live-paper.md`, "Not proven").

## What was shown

A buy of `0.0005 BTC-USD.X` was placed through the ticket and filled
(`0.00049875` at the broker, `capy-447b4b12-…`). Then:

### B4-BL4 — the warning no longer lives inside a table row ✅ live

The proxy answered the close `502`. The browser learned nothing about what the
broker did, and the new banner rendered **above** the positions table:

```
Unresolved orders — check the orders blotter below
A close of BTC-USD.X (0.00050375) was sent and never answered.
  It may or may not have reached the broker.
capy-529c0386-5420-41cb-9fc6-8d0e7f2a1598
[ I checked the blotter — clear this ]
```

Then the harder case, in `lost_response` mode: the proxy **forwarded** the
close (broker `202`, position genuinely gone) and *then* answered `502`. That
is B4-BL4's actual scenario — the row disappears precisely because the close
succeeded. On the reload that followed, every row-scoped surface was gone (the
settled `Failed (bad_gateway)` cell and the `Retry (same key)` control both die
with the transient phase, by design) and **the banner and its key were still
there**. Before this change that reload left nothing on screen saying an order
might be outstanding.

**Partly staged.** The positions table did not end up *empty* — the ledger
carries a `0.00000625` dust residual from the crypto fee-shave across the day's
runs, so a row remained. What was demonstrated is the property that matters and
the one the entry is about: the warning survived the destruction of every
row-scoped surface. Row-independence is also structural — `UnresolvedKeys`
renders from `LiveKeys` and never reads `rows`.

### B4-BL2 — a reload no longer loses the key ✅ live

With `capy-529c0386-…` outstanding, a full page reload. The banner came back
carrying **the same key**. The `ActionPhase` is gone (correct — it is meant to
be), the key is not.

### B4-BL1 + B4-BL3 — arming elsewhere and disarming no longer discard it ✅ live

In one sequence, after that reload: armed **Cancel orders** on the same row
(B4-BL1's other-action half), pressed **Cancel** to disarm (B4-BL3), then armed
**Close** again and confirmed into a second injected `502`. The banner still
showed exactly one entry, still `capy-529c0386-…`.

### The key is what actually went on the wire ✅ live

The fault was disabled and **Retry (same key)** pressed. `oms_orders`:

```
capy-529c0386-5420-41cb-9fc6-8d0e7f2a1598 | side 2 | status 4 | 0.00049875
```

The real close landed under the key minted *before* the reload, *before* the
other-action arm and *before* the disarm. That is the whole chain proven at the
wire, not inferred from the UI.

### A definite answer still ends it ✅ live

The banner cleared on that fill, and the settled cell read `Done`. Making the
key durable did not make it immortal.

### The resolve control ✅ live

Pressed on the surviving key; the banner cleared and **stayed** cleared across
a reload, so the resolution persisted rather than only clearing in memory.

## Two defects this run found in the new code

Both were fixed and re-verified live in the same session.

**1. The resolve label presupposed the answer.** It read *"I checked the
blotter — no such order"*. That fits only one of the two ways the check ends:
an operator who looks and **finds** the order has resolved the ambiguity just
as completely, and under that wording had no honest button to press — so the
key would sit outstanding forever and every later close of that instrument
would dedup into a no-op. Now *"I checked the blotter — clear this"*, with the
supporting paragraph reworded to match, and pinned by
`the_resolve_label_names_the_check_and_not_its_result`.

**2. The session tag collapsed "still loading" into "no user".** The dx log
showed, on every mount: `discarding persisted live close keys: they belong to a
different authenticated user than the current session`. The restore effect ran
before `GET /auth/me` answered, so it compared a real store against the
anon-sentinel tag. Harmless on the restore side — the effect re-runs and the
second pass succeeds, which is why B4-BL2 passed anyway — but **the same
collapse on the save side would have written a key under the anon tag that no
later reload could read back**, losing it silently. `username_now` now returns
`Option<Option<String>>`, the outer `None` meaning "not answered yet", and both
save and restore wait for a real answer. A skipped save is logged, because a
key that fails to persist is a key a reload would drop. Confirmed live: no such
warning after the fix.

## Offline gates

`cargo test --workspace` (442 in web-ui alone, 0 failed),
`cargo clippy --workspace --all-targets -- -D warnings`,
`cargo fmt --all --check`, and the `wasm32-unknown-unknown` check — **all exit
0**, each captured without pipe-masking.

**The new tests were mutation-checked, not just observed green.** Two defects
were deliberately reintroduced and the suite caught each:

- `disarm` clearing the store → `disarming_does_not_discard_a_live_key` failed.
- `arm` sourcing its carry-over from the phase instead of the store (the shape
  the code actually had) → the two B4-BL1 tests *and* the B4-BL3 test failed,
  which is itself the evidence that the three entries share one root cause.

## Not proven

- **The SHORT path**, still — T-BL2 stands. This account cannot open a short
  (403 `40310000`) and crypto cannot be shorted at Alpaca at all, so B4-C1's
  actual hazard remains unexercised end to end. Every close verified here was a
  long.
- **The second-tab half of B4-BL2.** `localStorage` closes it by construction
  (unlike `order::persist`'s `sessionStorage`, and the trade-off is argued in
  `live_keys`'s module doc), but only the reload path was driven in a browser.
- **An empty positions table under an outstanding key** — see B4-BL4 above.
- **`GET /v2/account` still reports `shorting_enabled: true`** while short opens
  return 403. Unchanged by this work; noted because it was observed again.
