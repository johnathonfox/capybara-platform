# Clearing everything that was not waiting on a decision — W-BL4, F-BL5, T-BL3, B5-BL5, B5-BL1, T-BL5

**2026-08-02. Live, against the Alpaca *paper* account. Account flat before and
after (0 positions, 0 open orders), confirmed at the broker both times.**

Six entries. The brief was to finish everything actionable and defer none of
it, so where a thing had been left open as "its own design question", the
question is answered in code and the reasoning is in the module doc rather than
in another backlog note.

## Rig

Plain `docker run` Postgres + Redis + Redpanda, `cargo run -p core-api` armed
against paper, `dx serve --web`. `SUBMIT_MAX_QUOTE_AGE_NS` widened as before
(no feed handler in this rig). Credentials from `.env`, never printed. The
panic sweep was fired only after confirming the account was flat.

## What was shown

### W-BL4 — Sign out disabled *only* while the token loads ✅ live

`csrf::use_csrf_state` is the new three-state accessor beside the collapsing
`use_csrf_token`; `NavHeader` is its single consumer. Sampled every 10 ms
across a reload, the button's transition sequence was exactly:

```
["disabled", "enabled"]   (375 samples, ended "enabled")
```

That is the whole of the fix. Disabling on the **collapsed** `None` was the
forbidden version — it also covers "no token exists in this deployment"
(`AUTH_ENABLED=false`) and would leave Sign out permanently dead there. The
sequence ending `enabled` is what shows this is the narrow one.

### B5-BL1 — a reload no longer destroys the report ✅ live

Fired the sweep, confirmed `sessionStorage["capybara.admin.last_sweep.v1"]` was
written (229 bytes), then did a full reload. The report came back:

```
This is the last sweep fired from this tab, about 1 minute(s) ago — not a new
one. Positions may have changed since. Firing again starts a real new sweep;
it is not a way to re-read this report.

EARLIER SWEEP RESULT
UNPROTECTED POSITIONS
1 position(s) may be sitting with NO broker-held stop right now: BTC-USD.X.
```

Before this, that reload left a blank screen on the one page in the app that
displays `unprotected` at all.

The four deferred questions are answered in `admin::persist`'s module doc:
`sessionStorage` (a stale *safety claim* should not outlive the browser
session, unlike a stale idempotency key — which is why this matches
`order::persist` rather than `live_keys`); no cross-tab problem as a
consequence; **no expiry**, because dropping the entry would recreate the blank
screen at exactly the wrong moment; and trustworthiness carried by the banner
above rather than by deleting anything.

### F-BL5 — the badge/chip contradiction ✅ live

`btc-reversion-iter` happened to be a real instance (v3 approved, v2 and v1
rejected). `/factory/btc-reversion-iter` now renders:

```
btc-reversion-iter   v3 Approved
Other versions of this strategy have a different status: v2 Rejected,
v1 Rejected. The Strategy Factory list filters by version, so a row there can
show a status that differs from the one above — both are correct, about
different versions.
```

The chip names its version, and the note appears only when versions actually
disagree. The other half of the entry — a version *selector* for the spec panel
— is F-BL2 and is still a genuine feature, still deferred.

### B5-BL5 — the five variants, and the proxy half ✅ offline

All seven `PanicOutcome` variants were rendered and asserted in the previous
slice. This one adds the piece that entry also named:
`api::panic_transport_failure`, extracted so the rule "a transport failure is
`Unreachable`, never `Err` and never anything that reads as *nothing
happened*" is nameable and tested. The status→outcome half was already
exhaustive in `admin::panic::classify_panic_response`.

### T-BL3 — the extractor, and the contract it exposed ✅ offline

Four `tower::oneshot` tests drive the real `Option<Json<CloseRequest>>`
extractor: no body and no `Content-Type` reaches the handler; a JSON body
delivers the key; mcp-server's `{}` gets through; **a malformed body is a
client error** rather than being silently treated as absent — the one case
where "optional" must not mean "ignore it", since a caller whose key was
garbled must be told rather than quietly given a server-minted one.

**The open question is settled: the body stays optional.** Not because of who
calls it today — the original caller (`web/src/api/orders.ts`) was deleted in
SP5 — but because `POST /positions/{id}/close` is a public authenticated route
a runbook or a `curl` can reach, and "no body" has an unambiguous meaning the
handler already implements. Tightening would trade a tolerance that is now
tested for a rejection that would not be.

### T-BL5 — closed, including the half the previous slice could not reach ✅ offline

The previous attempt stopped at one transition. Two harness details were the
obstacle, and both are now fixed:

- `testing::settle` must call `process_events` **before** the render as well as
  after. It is what drains the effect queue, and it returns early while any
  scope is still dirty — rendering first consumed the dirty flag, so the
  trailing call had nothing left to tell it an effect was pending.
- `AuthGate` takes its protected subtree as `children` instead of hard-coding
  `Outlet`, which had made the *authed* leg panic outside a `Router` — and the
  authed leg is exactly what the sequence has to pass through.

The full **anon → authed → anon** sequence now runs and the redirect count must
reach 2. **Mutation-checked with the original bug itself**: hoisting the
condition to `let stale = should_redirect(state());` outside the closure —
precisely what the code comment describes — drops the count to 0 and fails.

## Offline gates

`cargo test --workspace` (487 web-ui, 345 core-api, 0 failed),
`cargo clippy --workspace --all-targets -- -D warnings`,
`cargo fmt --all --check`, and the `wasm32-unknown-unknown` check — **all exit
0**.

## Not proven

- **`CsrfState::Absent` in a browser.** Reaching it needs `AUTH_ENABLED=false`,
  where there is no session and so no Sign out control to look at. Unit-tested,
  and the rule that matters (`is_pending()` is false for it) is asserted.
- **A restored report belonging to a different user.** Session-tagged and
  unit-tested; staging it live needs two operators, which this single-operator
  platform does not have (CLAUDE.md #9).
- **B5-BL9 recurred**, as expected: the sweep again reported `BTC-USD.X`
  unprotected from ledger dust the broker does not hold. Unchanged by this
  work; it is the one remaining item that genuinely needs a core-api decision.
