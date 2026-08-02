# The panic-surface / GET-proxy sweep — B5-BL1a, B5-BL2, B5-BL3, B5-BL4, B5-BL7, P-BL2, F-BL6

**2026-08-02. Live, against the Alpaca *paper* account. Account flat before and
after (0 positions, 0 open orders), confirmed at the broker both times.**

Seven backlog entries with no open design question between them, done as one
branch so a single live run covers the lot. Five touch `/admin/panic`; two are
the `api.rs` GET-proxy duplication underneath every screen.

## Rig

Plain `docker run` Postgres (TimescaleDB image) + Redis + Redpanda,
`cargo run -p core-api` armed against paper (`SUBMIT_ENABLED=true`,
`RECONCILE_ENABLED=true`, `AUTH_ENABLED=true`), and `dx serve --web` pointed
straight at core-api — no fault proxy this time. `SUBMIT_MAX_QUOTE_AGE_NS`
widened as before (no feed handler runs in this rig, so the last-value quote
cache ages past the 30 s production default). Credentials came from `.env` and
were never printed.

**Firing the sweep was safe because the account was flat**, verified at the
broker immediately beforehand. Nothing was closed and nothing was cancelled.

## What was shown

### B5-BL3 — one `GET /capabilities` per page, down from two ✅ live

`RequireAuth` now provides a single shared resource; `NavHeader`,
`screens::trading` and `screens::admin_panic` consume it instead of each
mounting their own `use_resource(api::capabilities)`.

Counted in `dx serve`'s log across a load of `/admin/panic`: **one**
`/api/capabilities`. The run that filed this entry saw two, ~20 ms apart, on
every mount.

### B5-BL4 — the report renders above the fire card ✅ live

After firing, the accessibility tree reads, in order: the page heading, the
warning paragraph, **`LAST SWEEP RESULT` and its alert**, then the
`Type PANIC CLOSE EVERYTHING` input and the fire button. It used to be the
other way round, with the report roughly 480 px down.

### B5-BL1a — the Idle signpost ✅ live

Rendered on the Idle screen, verbatim:

> This page shows only a sweep fired from this page, and only until you leave or
> reload it — there is no history here and no other screen displays one. If a
> sweep may already have run, check core-api's `admin_actions` table for the
> last report before firing another: re-firing is a real new sweep, not a way to
> re-read the old one.

The in-flight banner's companion warning (do not navigate away or reload) is in
the same commit but was not displayed — this sweep settled too fast to catch the
banner.

### B5-BL7 — the Clean copy no longer claims a fill ⚠️ not displayed live

The `Clean` line dropped "was fully closed" — a claim about *fills* the report
does not carry — for a statement of what `unprotected: []` actually supports,
plus the dust carve-out and a redirect to the orders list. Three tests pin it,
and `unprotected_headline`'s doc now records the `panic_all` second-broker-read
dependency that makes even the narrower claim true.

**It was not rendered.** The sweep reported `Unprotected`, not `Clean` — see
B5-BL9 below, which this run discovered.

### B5-BL2 — the loading state ⚠️ verified by construction, transient not caught

`admin_gate` is a pure three-state function (`Checking`/`Denied`/`Allowed`) and
is unit-tested, including that **every** answer which is not a positive `true`
still refuses — a fetch that errored is `Denied`, not `Checking`. The
fail-closed posture is unchanged; the fix is a third state, not a softer
default.

The transient itself could not be observed in a browser. Server-side first paint
is `RequireAuth`'s own "Loading…" (the red alert is not in the SSR HTML at all),
and a `MutationObserver` installed at document-start caught neither state — in
practice because **B5-BL3 made this harder to reach**: capabilities is now
fetched in parallel with the auth check from the same layout, so it is usually
resolved by the time `AdminPanic` mounts at all.

### P-BL2 + F-BL6 — one helper, one convention ✅ offline

Seven plain GET proxies (`orders`, `positions`, `ledger_positions`,
`leaderboard`, `strategies`, `strategy`, `strategy_promotions`) now call one
`api::forward_get_json`. `current_user` and `csrf_token` keep bespoke bodies for
documented reasons (a 401 means `Ok(None)`; token extraction).

That helper is also where F-BL6's second bullet was settled: **the opaque error
form won.** `strategies` and `strategy` used to interpolate core-api's status
code into a browser-visible message, which is only useful to a reader who can
act on it — and no consumer of these can. The pre-network guard messages
(`invalid strategy status`, `invalid strategy id`, `unknown strategy`) are
unchanged, which is what keeps the existing guard tests meaningful:
`ServerFnError::new` always builds `ServerError { code: 500 }`, so `.is_err()`
cannot discriminate and those strings are load-bearing.

The helper also now **logs decode failures** on every proxy — `leaderboard` and
`current_user` did, the other five did not. A decode failure means core-api and
this build disagree about a payload shape, which is deploy skew someone has to
see.

F-BL6's first bullet (the undocumented status-chip capitalization) turned out to
have been closed by an earlier sweep — doc and
`status_label_is_the_wire_value_capitalized` both already present. Only the
backlog entry was stale.

## What this run found: B5-BL9

With the broker genuinely flat and the ledger carrying a `0.00000625 BTC-USD.X`
residual from crypto fee-shaving, the sweep reported:

```
UNPROTECTED POSITIONS
1 position(s) may be sitting with NO broker-held stop right now: BTC-USD.X.
Errors (1): [flatten] BTC-USD.X: nothing closeable
```

`fold_panic` treats any `close` `Err` as naked, and a 409 "nothing closeable" is
an `Err`, so ledger dust the broker does not hold raises this screen's loudest
alarm — routinely, since every fee-shaved crypto round trip leaves a residual.
Fail-safe in direction, but it is how an operator learns to skim the one alert
that must never be skimmed. Filed rather than fixed: narrowing it is a core-api
decision about whether a post-sweep broker read confirming flat counts as
evidence of safety. Full entry in `docs/BACKLOG.md`.

## Offline gates

`cargo test --workspace` (449 in web-ui, 0 failed),
`cargo clippy --workspace --all-targets -- -D warnings`,
`cargo fmt --all --check`, and the `wasm32-unknown-unknown` check — **all exit
0**, each captured without pipe-masking.

## Not proven

- **The `Clean` banner**, live — B5-BL9 above.
- **B5-BL2's transient**, in a browser — see that section.
- **`AdminGate::Denied` against a real non-admin session.** This deployment has
  one operator, who is an admin (CLAUDE.md #9), so the refusal path is
  unit-tested only. Same standing limit as B5-BL5.
