# SP3 Branch 4 — live paper verification (Close / Cancel-open-orders)

> **CORRECTION (2026-08-02).** This record repeats the claim that the paper
> account is not short-enabled (403 `40310000`). **That is wrong.** The account
> is short-enabled (`shorting_enabled: true`, `no_shorting: false`, margin
> multiplier 4, and an `AAPL` short-open accepted, 2026-08-02). The original
> 403 does not reproduce and remains unexplained; `SOXL` and all crypto are
> `shortable: false` at the **asset** level, which is a separate and real
> limit. See `docs/verification/2026-08-02-shorting-is-enabled.md`.
> Everything else in this record is unaffected.

**Committed copy of the run record.** The working notes were written under
`.superpowers/sdd/2026-07-30-sp3-branch4-close-cancel/b4-live-verification.md`,
which is gitignored (`.superpowers/sdd/.gitignore`), so the evidence PLAN.md and
the design spec point at would never have reached the repository. This file is
that record verbatim: the first run (7 of 8 rungs pass, rung 8 the merge
blocker) followed by the re-run at `adef5a5` (items A–E, all pass).

Both runs were user-authorized, against the **Alpaca PAPER account**. No
credential was printed, echoed, or logged in either run.

---

# SP3 Branch 4 — live paper verification

Branch `sp3-b4-close-cancel` @ `29fa4ee`. Run 2026-07-31 ~02:00–02:30 UTC
against the **live Alpaca PAPER account** (`.env` credentials; `mode: paper`
confirmed by `GET /capabilities`). User-authorized run.

**Overall: 7 of 8 rungs PASS, 1 FAIL.** One finding should block the merge
(rung 8). The account was left **flat: 0 positions, 0 open orders** (verified
by `GET /v2/positions` → `[]` and `GET /v2/orders?status=open` → `[]`).

---

## Rung results

| # | Rung | Result |
|---|---|---|
| 1 | Cold-load hydration of `/trading` | **PASS** |
| 2 | `Option<Json<CloseRequest>>` extractor vs real axum | **PASS** |
| 3 | Origin guard ALLOW path | **PASS** |
| 4 | A long close, end to end | **PASS** |
| 5 | Idempotency proof (one order per `client_order_id`) | **PASS** |
| 6 | Retry (same key) | **PASS** |
| 7 | Cancel-open-orders, both cases | **PASS** |
| 8 | Staleness refusal | **FAIL — guard is unreachable in the running app** |

---

## Environment (and two deviations from the brief)

Plain `docker run` Postgres + `cargo run -p core-api` + `dx serve`. No k3d,
Tilt, or Compose was started by this run.

Three deviations, all forced, all stated rather than papered over:

1. **`AUTH_ENABLED=true`, not `false`.** With auth disabled core-api never
   mounts `/auth/me`, so web-ui's `current_user` proxy gets a 404, `RequireAuth`
   fails closed, and every authed route bounces to `/login` — the UI rungs are
   unreachable. Running with auth on is also strictly better coverage: it
   exercises the CSRF token on these two routes, which the whole-branch review
   listed as live-run-only and previously unverified. A throwaway admin user
   was bootstrapped via `/auth/setup` + TOTP against the throwaway container.
2. **Ports 8088 (core-api) and 8081 (`dx serve`), not 8080.** Port 8080 was
   already held by a **pre-existing k3d cluster** (`k3d-capybara-serverlb`, up
   3 hours before this run) serving a deployed web-ui. That cluster was left
   completely untouched. Worth knowing: it responds `200` on `/healthz`, so a
   naive readiness probe on 8080 will report "core-api is up" when core-api is
   not running at all — that is what happened on the first attempt here.
3. **A Redpanda container was required.** `oms_orders` — and therefore
   `GET /positions/ledger`, the number every close acts on — is only populated
   by the OMS consume loop reading `broker.order_updates.v1`. With no broker
   running, the reconcile sweep emits into the void and the ledger stays empty
   forever, so *every* close answers 409 "nothing closeable". The brief's
   Postgres-only recipe cannot exercise rungs 4–8. Added
   `capy-b4-redpanda` + topic creation.
   Also note `RECONCILE_LOOKBACK_SECS` defaults to 86400: on a fresh DB the
   sweep replays a whole day of unrelated broker history and synthesizes a
   **negative** ledger position out of a partial order history (observed:
   `BTC-USD.X net_qty = -0.0014875` against a broker holding +0.0005). Scoped
   to 3600s so the ledger matched this session's own activity.

Also of note: `dx serve` **must** be invoked as `dx serve --web`. Plain
`dx serve` builds the server half only and serves SSR HTML with no WASM
bundle; the page then looks correct but no handler is bound, and the login
form falls through to a native GET submit that puts the password in the URL.
That is a local-tooling trap, not a product defect, but it is indistinguishable
from the documented hydration bug until you check the network panel for
`web-ui_bg.wasm`.

---

## Rung 1 — cold-load hydration — PASS

Fresh full-document load of `http://localhost:8081/trading` (not client-side
nav), DevTools open.

- Positions panel rendered with a real row: `BTC-USD.X`, LEDGER QTY `0.0005`,
  BROKER QTY `0.00049875`, plus the `Close` and `Cancel orders` buttons, both
  enabled.
- **Console errors: none.** The only console entries across every load were
  a11y issues: `No label associated with a form field` and `A form field
  element should have an id or name attribute`. No `TypeError`, no
  `hydrate_node` failure, nothing wasm-bindgen.
- Interactivity proven reactively, not just visually: typing into the ticket's
  Size field cleared the `quantity is required` message and enabled
  `Review order` without a reload; `Close` armed and produced the inline
  confirm row.

Repeated across five separate cold loads during the run. No occurrence of the
`authed-routes-hydration-broken` failure mode.

## Rung 2 — the `Option<Json<CloseRequest>>` extractor — PASS

Direct `curl` at **core-api** (`POST /positions/BTC-USD.X/close`), flat
instrument, so a 409 is the correct "the extractor worked" answer.

| case | result |
|---|---|
| (a) no body, no `Content-Type` | `409 {"error":"nothing closeable"}` |
| (b) `{}` with `content-type: application/json` | `409 {"error":"nothing closeable"}` |
| (c) `{"client_order_id":"capy-<uuid>"}` | `409 {"error":"nothing closeable"}` |

No 400 and no 415 from the extractor on any of the three. Both pre-existing
callers' shapes (no body / `{}`) are confirmed live against real axum 0.8.

Two extra probes:

- `{"nope":1}` with JSON content-type → `409` (unknown fields ignored, as
  documented).
- Malformed key `{"client_order_id":"not a valid key!!"}` →
  `422 {"client_order_id":null,"status":"rejected","violations":[{"code":"bad_client_order_id","message":"client_order_id must start with `capy-`"}]}`
  — the shared `bad_client_order_id` envelope, live.
- **Observation, not a defect:** a body sent with `content-type: text/plain`
  returns **415**, not `None`. No caller does this (the React client sends no
  header; MCP sends JSON), so nothing is broken — but the module doc's claim
  that a non-JSON content type "yields `None` and never a rejection" is only
  true for a *missing* header, not a wrong one.

## Rung 3 — origin guard ALLOW path — PASS

The guard is not over-strict for what `dx serve` produces. Captured at the
wire from the browser's own request to the server function:

```
POST /api/close_position…
  origin: http://localhost:8081
  sec-fetch-site: same-origin      <- the ALLOW branch
  → 200
```

and core-api's own log line the other side of the proxy:
`close proxied path="/positions/{}/close" status=202`. The request genuinely
reached core-api; no "The request was refused before it was sent." was ever
produced. Same for `cancel_orders_for_instrument`. CSRF was live for all of
these (`AUTH_ENABLED=true`), and the token crossed as an argument as designed.

## Rung 4 — a long close, end to end — PASS

Opened `BTC-USD.X` 0.0005 via the order ticket
(`capy-0c65b8e9-2b0b-4d7c-9d8e-29c743ebe16f`, filled @ 64491.8958). Panel
showed ledger `0.0005`. Armed Close — confirm copy read:

> Close BTC-USD.X: market **sell** against the ledger position of 0.0005.
> This places a real order, account-wide.

Confirmed. Result:

- **Exactly one** order at the broker: `capy-f20f2d52-dac3-4ee8-a028-ef6039a2e8ea`
  / broker id `57efd603-d1be-4828-9450-56a330018ff4`, sell **0.00049875**,
  `filled` @ 64294.5.
- Position flattened (`GET /v2/positions` → `[]`).
- Settled row rendered **`Done`**.
- The quantity confirms the fee-shave clamp live: it sold
  `min(ledger 0.0005, broker qty_available 0.00049875)`, not the ledger figure.

## Rung 5 — the idempotency proof — PASS

The literal "confirm twice in a row" cannot produce a duplicate by design: a
*successful* close is not `is_same_key_retryable`, so a second Close mints a
fresh key. So the proof was driven the way the branch actually delivers it —
a genuine replay of a **UI-minted** key against a **genuinely closeable**
position:

1. The panel minted `capy-2b473659-f473-41af-ad44-ee74e7cfd6aa` and (rung 6)
   used it to place broker order `1bf60c95-7a9b-49ce-ae80-62d21b05834b`
   (sell 0.0009975, filled).
2. A fresh long was opened so the instrument was genuinely closeable again
   (ledger `0.00050375`, broker `qty_available 0.00049875`).
3. That same key was replayed at `POST /positions/BTC-USD.X/close`:

```
200 {"broker_order_id":"1bf60c95-7a9b-49ce-ae80-62d21b05834b",
     "client_order_id":"capy-2b473659-f473-41af-ad44-ee74e7cfd6aa",
     "duplicate":true,"status":"submitted"}
```

4. Broker-side count for that `client_order_id`: **1**. The open long was
   **not** touched — no second order placed, position still 0.00049875.

That is B4-C1's mechanism proven live: the write-ahead
`ON CONFLICT (client_order_id) DO NOTHING` fires, and the caller-supplied key
threads browser → web-ui server fn → core-api → dedup.

Two related facts recorded rather than glossed:

- An earlier replay of the same key **while the instrument was flat** returned
  `409 nothing closeable`, not `200 duplicate`. That is correct and worth
  knowing: `close_position` checks `closeable_side_qty` **before** reaching
  `submit_order`, so on a long the broker's `qty_available` going to zero is
  the first line of defence and the dedup never gets asked. The dedup only
  becomes load-bearing when a close is genuinely still possible — which on a
  SHORT is exactly the unclamped case (not testable here, see below).
- The 200-duplicate answer reports `"status":"submitted"` and echoes a broker
  order that in fact did something else (it closed a larger, earlier
  position), while the current position stayed open. That is precisely the
  HAZARD documented at `submit/http.rs:369` — the duplicate branch does not
  compare request bodies. The panel never triggers it (it only ever replays
  its own armed snapshot), so this is not a live hole from the UI; it is a
  live hole for any other caller that reuses a key across different requests.

## Rung 6 — Retry (same key) — PASS

Induced safely: armed a Close, stopped core-api, then confirmed.

- Outcome rendered:
  `Failed (unreachable) — Could not reach the server. The close may or may not
  have landed. Use "Retry (same key)" — the original key is replayed.`
  with an enabled **`Retry (same key)`** button. **This closes carried-forward
  residual (a) — the retry control was previously render-unverified.**
- First attempt body (browser → web-ui):
  `{"instrument_id":"BTC-USD.X","client_order_id":"capy-2b473659-f473-41af-ad44-ee74e7cfd6aa",…}`
  → response `"Unreachable"`. Nothing reached the broker.
- core-api restarted; clicked **Retry (same key)**. Second request body:
  `{"instrument_id":"BTC-USD.X","client_order_id":"capy-2b473659-f473-41af-ad44-ee74e7cfd6aa",…}`
  — **byte-identical key**, not a fresh mint —
  → `{"Placed":{"client_order_id":"capy-2b473659-…","broker_order_id":"1bf60c95-…"}}`.
- The settled row then showed **`Done`** and **no** Retry control, confirming
  live that a terminal outcome offers no retry.

## Rung 7 — cancel-open-orders, both cases — PASS

**With a resting order.** Placed a far-from-market resting limit
(`buy 0.0005 @ 30000 GTC`, `capy-c27ffeb2-d178-410c-8ea9-798f0719f954` /
`4cafd9c5-3b6b-49d3-b4e9-b1d436105d3c`, status `new` at the broker). Armed
`Cancel orders` → confirm copy read "Cancel every resting order on BTC-USD.X.
This places no order and does not change the position…". Confirmed:

- Rendered: **`Done — 1 order(s) cancelled.`** (i.e. `canceled: 1, failed: 0`).
- Broker: that order is `canceled` at `2026-07-31T02:20:19.675Z`; open orders
  → `[]`.

**With no resting orders.** Same row, repeated:

- Rendered: **`Needs attention (nothing_to_cancel) — No resting orders on this
  instrument.`** in class `px-4 pb-2 text-xs text-slate-700` — the same neutral
  slate as a `Done`, i.e. **not** styled as an error. Informational, as
  intended.
- Caveat, matching the deferred Minor: the *word* is still "Needs attention",
  and Attention and Done are visually identical (both `text-slate-700`), so
  the split is carried entirely by the label text. Not a failure of this rung;
  worth knowing that colour carries no signal here.

## Rung 8 — the staleness refusal — **FAIL**

**The guard cannot fire in the running application, because the value it
compares against never changes while the page is open.**

`ActionPhase`'s staleness check compares the arm-time snapshot against
`position_rows()[…].ledger_qty`. That field has exactly one source:
`let ledger_res = use_resource(api::ledger_positions);`
(`screens/trading.rs:533`). It is a one-shot fetch — there is **no**
`ledger_res.restart()` anywhere in the crate, no polling, and no interval. The
gateway's live `position.update` frames populate a *different* field
(`live_qty`, `trading/positions.rs:112`), never `ledger_qty`. So `ledger_qty`
is frozen for the lifetime of the page mount.

Demonstrated live rather than argued:

1. Fresh load of `/trading`; panel ledger cell = `0.00050125`.
2. Armed Close. Confirm copy quoted `0.00050125`.
3. **While the arm was held**, a real buy of 0.0005 BTC was filled
   (`capy-311b23bd-324a-4b35-8c4a-282abdeb5a14`) and reconcile projected it —
   `GET /positions/ledger` moved to **`0.00100125`**, a doubling of the
   position.
4. Re-read the armed page:
   - ledger cell: still **`0.00050125`**
   - confirm copy: still "against the ledger position of 0.00050125"
   - stale note: **absent**
   - Confirm button: **still enabled** (`disabled: false`)

Disarmed without confirming.

**Why this matters.** The final-fix-wave document calls the staleness guard
"what keeps a reused key honest given the HAZARD at
`core-api/src/submit/http.rs:369-384`". On the evidence above it keeps nothing
honest in the deployed app: an operator who arms a Close and confirms a minute
later confirms against a figure that cannot have updated, with no warning. In
the case reproduced here, confirming would have sold roughly half the real
position while the copy asserted it was closing the position — a partial close
presented as a full one. The unit tests are correct and the guard's logic is
correct; the defect is that its input is wired to a resource that is fetched
once. That is exactly the class of bug a green suite cannot see.

Suggested minimal fix: restart `ledger_res` (and `positions_res`/`orders_res`)
after any settled action and/or on an interval, so the number the operator is
shown — and the number the guard compares — can actually move.

---

## The SHORT path was NOT proven, and cannot be on this account

**Finding B4-C1 is about a SHORT double-cover**, where
`close::closeable_side_qty` deliberately leaves the cover **unclamped** by
`qty_available`, so two covers inside the fill window each buy the full short
and leave the operator long by the same size. **Nothing in this run exercised
that path**, and nothing in this run should be read as evidence about it:

- The project's recorded finding is that this paper account rejects short
  opens with **403 `40310000`** (see `short-trading-shipped`), so a short
  equity position cannot be established here.
- Crypto — the only asset class that fills same-session, and the only one used
  in this run — cannot be shorted at Alpaca at all.
- Every close verified above was a **long** close, where the broker's
  `qty_available` clamp is doing the protective work (proven in rung 4: the
  close sold 0.00049875, not the ledger's 0.0005) and where a second attempt
  409s before the dedup is even consulted (rung 5).

One inconsistency worth someone's attention, reported without being tested:
`GET /v2/account` on this paper account currently reports
`shorting_enabled: true`, which contradicts the recorded 403 `40310000`. No
short was attempted here — deliberately, since opening one was outside this
run's remit — so which of the two is currently true is unresolved.

---

## Other observations

- **One unexplained client-side navigation.** Immediately after a close
  settled, the tab was found on `/dashboard` rather than `/trading`. The close
  itself was correct and complete (`capy-54a17299-66c9-4d6d-b43b-7dc675bca111`,
  sell 0.00049875, filled). A deliberate reproduction attempt (load `/trading`,
  arm, disarm) did **not** reproduce it — the route stayed `/trading`
  throughout. Recorded as unexplained; no order impact; not attributed to this
  branch.
- **Ledger dust survives a flat broker.** After the run the throwaway ledger
  held `BTC-USD.X 0.00000500` while the broker held nothing, and the panel
  still rendered a Close button on that row. This is the accumulated fee-shave
  residue (each close sells `qty_available`, which is less than the ledger
  qty). Local-DB only; consistent with the naked-position dust work already on
  `main`. A Close there would 409.
- **Confirm-copy correctness** was verified live for the long case: it named
  `sell`, the instrument, and the exact ledger figure, and warned "This places
  a real order, account-wide."

## Orders placed by this run (all on the PAPER account)

| time (UTC) | side | qty | type | status | client_order_id | broker id |
|---|---|---|---|---|---|---|
| 02:11:08 | buy | 0.0005 | market | filled | capy-0c65b8e9-…e16f | 16f09c3b-…a2ad |
| 02:17:21 | sell | 0.00049875 | market | filled | capy-f20f2d52-…a8ea | 57efd603-…8ff4 |
| 02:18:16 | buy | 0.0005 | market | filled | capy-a249c821-…0db0 | e587ec20-…76b0 |
| 02:19:56 | buy | 0.0005 | limit | **canceled** | capy-c27ffeb2-…f954 | 4cafd9c5-…5d3c |
| 02:21:49 | buy | 0.0005 | market | filled | capy-311b23bd-…da14 | 79b7481c-…f859e |
| 02:23:45 | sell | 0.0009975 | market | filled | capy-2b473659-…d6aa | 1bf60c95-…834b |
| 02:24:51 | buy | 0.0005 | market | filled | capy-42b46d37-…7884 | 424737c7-…56d6 |
| 02:25:49 | sell | 0.00049875 | market | filled | capy-54a17299-…a111 | 9adb2a66-…7eaa |

**Final state: 0 positions, 0 open orders.**

## Cleanup

`dx serve` stopped, core-api stopped, `capy-b4-pg` and `capy-b4-redpanda`
removed. The pre-existing k3d cluster was not touched.

---

# RE-RUN — 2026-07-31 ~03:06–03:29 UTC, branch `sp3-b4-close-cancel` @ `adef5a5`

Second live run against the **Alpaca PAPER account** (`.env` credentials;
`PAPER` shown in the app's own nav). User-authorized. Working tree clean at
`adef5a5` apart from one untracked, unrelated doc.

**Overall: A–E all PASS. Nothing found that should block the merge.** The
account was left **flat: 0 positions, 0 open orders** (`GET /v2/positions` →
`[]`, `GET /v2/orders?status=open` → `[]`).

| item | subject | result |
|---|---|---|
| A | Rung 8 re-run — staleness refusal reaches the running app | **PASS** |
| B | The refetch effect end to end (no flash, no vanish, no storm) | **PASS** |
| C | Route A key preservation + same-key replay dedup | **PASS** |
| D | `ledger_unverified` fails closed | **PASS** |
| E | Regression: one broker order per key | **PASS** |

---

## Environment — three things the previous recipe still did not say

Everything ran as plain processes and throwaway containers. **No k3d, Tilt or
Compose was started.** Port 8080 was again held by the pre-existing
`k3d-capybara-serverlb`; that cluster was not touched.

1. **The gateway (and therefore Redis) is REQUIRED to test A and B at all.**
   The refetch that this whole fix wave exists to add is driven by
   `fill_fingerprint`, a memo over `blotter_rows` — and `blotter_rows` merges
   the *one-shot* `orders_res` with `market().orders`, which is fed **only** by
   the gateway websocket. With no gateway, `market()` never changes, the
   fingerprint is frozen after mount, and the effect can never fire for a fill
   this tab did not itself place. A Postgres + Redpanda + core-api + `dx serve`
   stack — the previous run's corrected recipe — silently cannot exercise A or
   B. Added `capy-b4b-redis` (16379) and `services/gateway` on 8090.
2. **`dx serve` serves no `/ws`,** so the browser cannot reach the gateway on
   the same origin (`ws::socket::gateway_ws_url` is hard-wired to
   `ws://{host}/ws`). A ~60-line byte-splicing front proxy on **8082** routes
   `/ws*` → gateway:8090 and everything else → `dx serve`:8081. The browser's
   origin is then `http://localhost:8082` for both the document and the server
   functions, so `sec-fetch-site: same-origin` still holds and the origin
   guard's ALLOW path is unaffected.
3. **A stale Redpanda topic resurrects a previous run.** Dropping and
   recreating the Postgres database is not enough: the gateway replays
   `oms.order_events.v1` **from earliest** into the Redis LVC, so the first
   `/trading` load showed the *previous* run's eight orders and a
   `LIVE QTY 0.00000500` against an empty ledger. `rpk topic delete` +
   recreate on `broker.order_updates.v1` and `oms.order_events.v1`, plus
   `redis-cli FLUSHALL`, plus the DB drop, is the actual reset.

Also: `RECONCILE_LOOKBACK_SECS=900`, not 3600 — at 3600 the first sweep
replayed the previous run's eight orders (`orders_seen: 8`) and synthesized a
ledger out of them. `RECONCILE_INTERVAL_SECS=5`. `AUTH_ENABLED=true`,
`COOKIE_SECURE=false`, core-api on 8088, `dx serve --web --port 8081`.

**Two instruments were added to see what core-api does not report itself:**

- core-api installs **no `TraceLayer`** and logs no HTTP access line, so there
  is no "core-api request log" to watch for item B. A logging proxy on **8089**
  was placed between web-ui and core-api (`CORE_API_URL=http://localhost:8089`)
  and every request it forwarded is quoted verbatim below.
- That same proxy injects the two faults C and D need, which is a **deviation
  from the brief, in the strengthening direction**: rather than stopping
  core-api mid-call (which makes the ambiguous close reach nothing), the proxy
  forwards the close upstream, waits for core-api's real answer, and then drops
  the socket without replying. The browser sees `Unreachable`; the order
  genuinely exists at the broker. That is what an ambiguous close *actually*
  looks like, and it is the only way the replay's dedup can be exercised for
  real rather than assumed.

---

## A — RUNG 8 RE-RUN — **PASS**

The exact failure from the first run, reproduced step for step and now
refused.

1. Fresh `/trading`; opened `BTC-USD.X` 0.0005 from the order ticket
   (`capy-8b2a87a1-062f-4427-83c9-65f8ab0edbfe` / `9fe66a97-…525f`, filled).
   Panel: LEDGER `0.0005`, BROKER `0.00049875`.
2. **Armed Close.** Confirm copy: "Close BTC-USD.X: market **sell** against the
   ledger position of 0.0005. This places a real order, account-wide."
3. **While the arm was held**, a real buy of 0.0005 BTC was placed *outside the
   tab*, straight at core-api (`capy-fa80d869-…ecc7` / `acdc02ef-…7cef`, filled
   03:19:16), doubling the position.
4. Re-read the armed page — **all four of the first run's failures are gone:**
   - ledger cell: **`0.0005` → `0.0010`** (it moved; proxy log shows the
     re-seed at `03:19:18.520 GET /positions/ledger -> 200`)
   - stale note: **present** — "The ledger quantity changed from 0.0005 to
     0.0010 since you armed this row. Confirming is disabled — arm it again to
     act on the new figure."
   - Confirm button: **`disabled: true`**
   - the armed row did **not** vanish and the confirm row stayed rendered
5. **The no-order claim, verified past the button.** A disabled button only
   proves the render. The button was force-enabled from the console
   (`b.disabled = false; b.click()`) so the handler itself ran. Result:
   **zero HTTP requests of any kind** — the proxy log has no
   `POST /positions/BTC-USD.X/close` at all, because `action::begin` returns
   `None` before the first `.await`. **Broker-side:** the newest order remained
   `acdc02ef-…7cef` at 03:19:16 and the next order on the account was not until
   03:21:37. **Nothing reached the broker.**
6. The row then disarmed to Idle — correct, since this key had never been sent
   (`key_may_be_live == false`).

The confirm *copy* still quotes the arm-time figure (0.0005) while the note
names both figures. That is the intended shape (the copy describes the
reviewed intent), but it is worth knowing that two different numbers are on
screen at once during a refusal.

## B — the refetch effect end to end — **PASS**

**No loading flash, no vanishing row.** A 40 ms sampler recorded every change
to the positions panel's rendered text across a three-fill burst. It captured
**exactly two transitions** and nothing else:

```
03:21:40.826  BTC-USD.X  0.0010 -> 0.0016 ledger/live
03:21:41.706  BTC-USD.X  broker 0.0009975 -> 0.001596
```

At no sample did the panel render a loading state, "No open positions", or an
empty row — `Resource::restart` keeping the previous value is doing what the
fix report claims. Independently, in item A the armed row and its confirm row
survived a re-seed that changed the very number they were armed against.

**The request count, measured at the wire.** Three market buys of 0.0002 BTC
fired back to back (03:21:37.662 / :38.266 / :38.871). Everything core-api saw:

```
03:21:40.798 GET /positions/ledger -> 200
03:21:40.808 GET /positions/ledger -> 200
03:21:40.819 GET /positions/ledger -> 200
03:21:40.798 GET /positions      -> 200
03:21:40.808 GET /positions      -> 200
03:21:40.819 GET /positions      -> 200
```

**Six requests for three fills — one `(ledger, positions)` pair per fill,
inside 21 ms, and then nothing.** The log stayed at six lines for the next 30
seconds. A single ticket-placed order earlier produced two pairs (one from the
settled-action re-seed, one from the fingerprint effect); a single external
order produced one pair. There is no polling and no runaway: the volume is
bounded by the number of distinct `(order_id, status, filled_qty)` transitions,
exactly as residual (b) describes, and it is not debounced.

**Honest limit:** Alpaca paper fills a crypto market order in one go, so this
is a burst of three *whole* fills, not one order filling in many partials. The
amplification factor per event is what was measured (1 pair per transition);
the absolute number under a genuinely chatty partial-fill stream was not
observed and cannot be from this venue.

## C — Route A key preservation — **PASS**, including the dedup at the broker

Position: LEDGER `0.0016` / BROKER `0.001596`. Armed Close (key **K =
`capy-431e9b54-5088-4034-9a2f-38df643ec240`**), then confirmed with the proxy
eating the response:

```
03:24:52.114 GET  /positions/ledger        -> 200
03:24:52.122 POST /positions/BTC-USD.X/close -> 202 but RESPONSE EATEN
```

- UI settled to **"Failed (unreachable) — Could not reach the server. The close
  may or may not have landed. Use "Retry (same key)" — the original key is
  replayed."** with the **Retry (same key)** control present. **The key was
  preserved, not wiped.**
- The close really had landed: broker order **`391457a4-14b5-4f0f-9929-f6e8e4dec841`**,
  sell **0.001596** filled — `min(ledger 0.0016, qty_available 0.001596)`, the
  fee-shave clamp again.
- The refetch then moved the ledger to `0.000004` **and the Retry survived it**,
  now carrying the note "The ledger quantity changed from 0.0016 to 0.000004
  since you armed this row. Confirming is disabled — arm it again to act on the
  new figure." **`Retry (same key)` → `disabled: true`.** A disabled button
  with an explanation, not a live-looking button that silently does nothing —
  this is the newest fix, verified live.
- A fresh 0.0005 long was opened so the instrument was genuinely closeable
  again (`capy-dbe9ebe1-…e37`). The Retry stayed disabled and its note updated
  to "changed from 0.0016 to 0.000504" — the key still preserved across a
  second ledger move.
- The documented exit was then taken: the row's own **Close**, which carries K
  into the newly reviewed figure. The body that left the browser:

```
03:26:47.229   body: {"client_order_id":"capy-431e9b54-5088-4034-9a2f-38df643ec240"}
03:26:47.229 POST /positions/BTC-USD.X/close -> 200
```

  **Byte-identical to the ambiguous close's key**, not a fresh mint, and
  core-api answered **200** (the dedup branch), not 202.
- UI: **"Needs attention (duplicate) — Already submitted — no second order was
  placed. Prior status: submitted."**
- **Broker-side count for K: exactly 1** (`391457a4-…`, sell 0.001596, filled).
  The freshly opened 0.00049875 long was **not** touched. B4-C1's mechanism —
  the write-ahead `ON CONFLICT (client_order_id) DO NOTHING` — fired live under
  a key that had genuinely reached the broker once.

Carried forward unchanged from the first run: that 200-duplicate echoes an
order that in fact did something else (it closed the earlier, larger position),
which is the HAZARD at `submit/http.rs:369` — the duplicate branch does not
compare request bodies. Here that is the *desired* outcome; it remains a hole
for any caller that reuses a key across different requests. Also cosmetic: the
outcome that means "the guard worked" is labelled **Needs attention**.

## D — `ledger_unverified` fails closed — **PASS**

Armed a Close on LEDGER `0.0016`, then made the confirm-time re-read fail
(`GET /positions/ledger` → 503, injected at the proxy; core-api itself stayed
up and reachable), then confirmed:

```
03:23:34.254 GET /positions/ledger -> 503 (injected)
03:23:34.260 GET /positions/ledger -> 503 (injected)
03:23:34.261 GET /positions        -> 200
```

- UI: **"Nothing sent (ledger_unverified) — Nothing was sent. The current
  ledger position could not be read, so the figure you reviewed could not be
  confirmed. Try again."** — rendered as *Nothing sent*, not as Failed and not
  as Needs attention, which is the distinction the `Refused` variant exists to
  carry.
- **No `POST …/close` in the proxy log at all**, and no new broker order: the
  account's newest order was still `capy-cb0f1493-…` at 03:21:38 both before
  and after. **Nothing was placed.**

**One observation worth recording.** While the ledger fetch is failing the
panel renders **`LEDGER QTY 0`**, not "unknown" — `position_rows` folds the
`Err` through `unwrap_or_default()`. Safety is unaffected (an arm on `0` would
be refused by the confirm-time re-read the moment it succeeds, and
`ledger_net_qty` maps absent to `"0"` deliberately), but an operator reading
that column during a core-api outage is shown a number that means "we could
not ask", styled identically to a number that means "you hold nothing".

## E — regression spot-check — **PASS**

Small long open (LEDGER `0.000504` / BROKER `0.00049875`).

1. Armed Close, confirmed:
   `body: {"client_order_id":"capy-a8ab7edc-091c-4b6b-9f6e-95161defcb35"}` →
   `POST /positions/BTC-USD.X/close -> 202`. Broker: **exactly one** order for
   that key — `9448e271-3697-4b65-93fc-e19539f2b1df`, sell `0.00049875`,
   `filled`. Panel settled to **`Done`** with **no Retry control** (terminal
   outcome offers no retry).
2. **Immediately** armed and confirmed again. The second attempt minted a
   **fresh** key (`capy-6c0e2f1d-bbb6-44d8-9d72-21926410dec5`) — correct, since
   a definite answer clears `key_may_be_live` — and core-api answered **409**;
   panel: "Needs attention (conflict) — The server declined to close —
   commonly nothing closeable…". **Broker count for the second key: 0.**

So the literal double-confirm still cannot produce a duplicate by design (the
first run's finding, unchanged); the duplicate path is proven by C's replay.
Either way the invariant holds: **one broker order per `client_order_id`.**

---

## Still NOT proven, and still not provable here: the SHORT double-cover

**Finding B4-C1 is about a SHORT double-cover**, where
`close::closeable_side_qty` leaves the cover **unclamped** by `qty_available`.
**Nothing in this run exercised that path.** Every close above was a **long**
close. This paper account cannot open a short (recorded 403 `40310000`), and
crypto — the only asset class that fills same-session, and the only one used
here — cannot be shorted at Alpaca at all. Note again the unresolved
inconsistency from the first run: `GET /v2/account` reports
`shorting_enabled: true`, which contradicts the recorded 403. No short was
attempted.

Also unverified, unchanged: **the rsx handler wiring** is still review-verified
only in the automated suite — though items A, C and D above now exercise it end
to end through a real browser, which is as close as this repo gets.

## Orders placed by this run (all PAPER)

| time (UTC) | side | qty | type | status | client_order_id | broker id |
|---|---|---|---|---|---|---|
| 03:17:48 | buy | 0.0005 | market | filled | capy-8b2a87a1-…dbfe | 9fe66a97-…525f |
| 03:19:16 | buy | 0.0005 | market | filled | capy-fa80d869-…ecc7 | acdc02ef-…7cef |
| 03:21:37 | buy | 0.0002 | market | filled | capy-f146de7b-…250a | 345dcde4-…9592 |
| 03:21:38 | buy | 0.0002 | market | filled | capy-61fac0eb-…4755 | f55dbd23-…38fa |
| 03:21:38 | buy | 0.0002 | market | filled | capy-cb0f1493-…abc9 | 7f30c46a-…f028 |
| 03:24:53 | sell | 0.001596 | market | filled | capy-431e9b54-…c240 | 391457a4-…c841 |
| 03:25:45 | buy | 0.0005 | market | filled | capy-dbe9ebe1-…5e37 | 9d651fc8-…a420 |
| 03:27:57 | sell | 0.00049875 | market | filled | capy-a8ab7edc-…cb35 | 9448e271-…f1df |

Two further `client_order_id`s were minted but placed **nothing** at the
broker, which is the point of items C and E:
`capy-431e9b54-…c240` replayed (200 duplicate, still one order) and
`capy-6c0e2f1d-…dec5` (409, zero orders).

**Final state: 0 positions, 0 open orders.** Local ledger dust of
`BTC-USD.X 0.00000525` remained in the throwaway database (accumulated
fee-shave residue, as before) and went away with the container.

## Cleanup

`dx serve`, core-api, gateway, the front proxy and the logging proxy stopped;
`capy-b4b-pg`, `capy-b4b-redpanda`, `capy-b4b-redis` removed. The pre-existing
k3d cluster on 8080 was never touched. No credential was printed, echoed or
logged at any point in this run.

---

# THIRD-DOOR RE-RUN — 2026-07-31 ~04:00–04:13 UTC, branch `sp3-b4-close-cancel` @ `35ada8e`

Third user-authorized live run against the **Alpaca PAPER account** (`.env`
credentials; `GET /capabilities` → `{"submit_enabled":true,"admin_available":true,"mode":"paper"}`,
and the app's own nav rendered **PAPER**). Working tree clean at `35ada8e`
apart from one untracked, unrelated doc. No credential was printed, echoed or
logged at any point.

Subject: the **third door** onto finding B4-C1, closed at `5eec052` — re-arming
an **already-armed** row discarded the idempotency key, because `action::arm`
sourced its carry-over from `ActionPhase::retryable()` (which matches only
`Settled`) instead of from `ActionPhase::live_key()` (which is true of `Armed`,
`InFlight` and `Settled` alike). The panel's own stale note — *"Confirming is
disabled — arm it again to act on the new figure"* — walks the operator
straight into it.

**Overall: 6 of 6 scenario steps PASS; 3 of 3 must-mint-fresh spot-checks PASS
(one with a stated observability limit). Nothing found that should block the
merge.** The account was left **flat: 0 positions, 0 open orders**
(`GET /v2/positions` → `[]`, `GET /v2/orders?status=open` → `[]`).

| step | subject | result |
|---|---|---|
| 1 | Open a small crypto long | **PASS** |
| 2 | Ambiguous close; record the minted key **K** | **PASS** |
| 3 | Row's own **Close** re-arms, still carrying **K** | **PASS** |
| 4 | A real fill moves the ledger under the armed row → stale note, Confirm disabled | **PASS** |
| 5 | **Press Close again — the door** — key survives the second re-arm | **PASS** |
| 6 | Confirm: the wire carries **K**, and the broker holds exactly **one** order for K | **PASS** |
| S1 | Different **instrument** mints fresh | **PASS** |
| S2 | **Cancel orders** instead of Close mints fresh | **PASS (partial observability — see below)** |
| S3 | Arming after a terminal clean **`Done`** mints fresh | **PASS** |

---

## Environment

Plain processes and throwaway containers. **No k3d, Tilt or Compose was
started, and none was running** — unlike the two earlier runs, port 8080 was
free this time and `k3d cluster list` reported no cluster. The full recipe from
the second run was needed unchanged, plus one new note.

- `capy-b4c-pg` (postgres:16, 5433), `capy-b4c-redis` (redis:7, 16379),
  `capy-b4c-redpanda` (v24.2.7, 19092). Topics created explicitly:
  `broker.order_updates.v1`, `oms.order_events.v1`, `oms.rejections.v1`, the
  four `md.*`.
- core-api on **8088**: `SUBMIT_ENABLED=true`, `RECONCILE_ENABLED=true`,
  `RECONCILE_LOOKBACK_SECS=900`, `RECONCILE_INTERVAL_SECS=5`,
  `AUTH_ENABLED=true`, `COOKIE_SECURE=false`, `SUBMIT_MAX_NOTIONAL=2000`.
- `services/gateway` on **8090** (required: the `fill_fingerprint` re-seed is a
  memo over `blotter_rows`, which only moves when the gateway websocket
  delivers order frames).
- `dx serve --web --port 8081` with `CORE_API_URL=http://127.0.0.1:8089`.
- A byte-splicing **front proxy on 8082** (`/ws*` → gateway, else → `dx serve`)
  so the browser has one origin for both the document and the websocket.
  Browser origin was `http://localhost:8082` throughout; the origin guard's
  `sec-fetch-site: same-origin` ALLOW path was unaffected.
- A **logging + fault-injecting proxy on 8089** between web-ui's server half
  and core-api. core-api still installs no `TraceLayer`, so this remains the
  only way to see request bodies at the wire. Every quoted log line below is
  verbatim from it.

**New environment note (a third thing the recipe did not say).** `dx serve`
does not build the Tailwind bundle; `services/web-ui/assets/tailwind.css` must
be rebuilt (`npx tailwindcss -i ./input.css -o ./assets/tailwind.css --minify`)
before the app is styled. Cosmetic only, but a panel with no styling makes
"is Confirm disabled?" a much harder read.

**The ambiguity was injected the strengthening way**, as in the second run: the
proxy forwards the close upstream, waits for core-api's real answer, logs it,
and then drops the socket without replying. The browser sees `Unreachable`; the
order genuinely exists at the broker. Stopping core-api mid-call (the brief's
suggestion) would have made the close reach nothing, and the dedup at step 6
could then only have been assumed rather than exercised.

**Cold load was clean.** Fresh full-document load of
`http://localhost:8082/trading` hydrated with `web-ui_bg.wasm` present in the
resource list, a real positions row, and **zero console errors** across the
whole run (`list_console_messages` filtered to `error` → none, at every check).
No occurrence of the `authed-routes-hydration-broken` failure mode.

---

## Steps 1–2 — the ambiguous close, and the key **K** — PASS

1. Opened `BTC-USD.X` 0.0005 (`capy-efd0ce21-…82cd` / `eedf2c6b-…4db0`,
   filled @ 64358.7). Panel: LEDGER `0.0005`, BROKER `0.00049875`,
   LIVE `0.0005` — the live column proves the gateway socket was really
   feeding the tab.
2. Armed Close. Confirm copy: "Close BTC-USD.X: market **sell** against the
   ledger position of 0.0005. This places a real order, account-wide."
   Confirmed with the fault armed:

```
04:04:39.427 POST /positions/BTC-USD.X/close -> HTTP/1.1 202 Accepted but RESPONSE EATEN
   body: {"client_order_id":"capy-17007dd7-1220-4a59-95be-e5a4d95cdd1f"}
   resp: {"broker_order_id":"f54beecc-d89e-4f15-a806-e34f7e170d70", ... "status":"submitted"}
```

**K = `capy-17007dd7-1220-4a59-95be-e5a4d95cdd1f`**, broker order
`f54beecc-d89e-4f15-a806-e34f7e170d70`, sell `0.00049875` — the fee-shave clamp
(`min(ledger 0.0005, qty_available 0.00049875)`) — **filled**.

The UI settled to:

> **Failed (unreachable)** — Could not reach the server. The close may or may
> not have landed. Use "Retry (same key)" — the original key is replayed.

with the **Retry (same key)** control present but `disabled: true`, carrying the
note "The ledger quantity changed from 0.0005 to 0.00000125 since you armed
this row." — the re-seed had already fired and the second run's newest fix
(a disabled Retry with an explanation, not a live-looking dead button) was
visible before this run's own subject was even reached.

## Step 3 — the row's own **Close** re-arms, still carrying K — PASS

Pressed the row's **Close** (the nearer button, *not* Retry). The row became
`Armed` again on the current figure:

> Close BTC-USD.X: market sell against the ledger position of 0.00000125.

`Confirm` enabled, no stale note, and the settled outcome row correctly
replaced by the confirm row.

## Step 4 — a real fill moves the ledger under the armed row — PASS

**While the arm was held**, a real buy of 0.0005 BTC was placed *outside the
tab*, straight at core-api (`capy-c7237a1d-…7ba3` / `4a2c598b-…5ef2`, filled
04:05:31). The re-seed fired — proxy log:

```
04:05:32.340 GET /positions/ledger -> 200  resp: [{"instrument_id":"BTC-USD.X","net_qty":"0.00050125"}]
04:05:32.609 GET /positions       -> 200  resp: [{"instrument_id":"BTC-USD.X","qty":"0.00049875", ...}]
```

and the panel, read back from the DOM:

- ledger cell: **`0.00000125` → `0.00050125`**
- stale note **present**: "The ledger quantity changed from 0.00000125 to
  0.00050125 since you armed this row. Confirming is disabled — arm it again to
  act on the new figure."
- **`Confirm` → `disabled: true`**
- the row's own **`Close` → `disabled: false`** — the door is standing open,
  exactly as the note instructs.

## Steps 5–6 — **THE DOOR** — PASS

Pressed **Close** again, which is precisely what the note tells the operator to
do. The row re-armed on the new figure (confirm copy now quoting `0.00050125`,
Confirm enabled, stale note gone). Confirmed. What left the browser:

```
04:06:04.377 POST /positions/BTC-USD.X/close -> HTTP/1.1 200 OK
   body: {"client_order_id":"capy-17007dd7-1220-4a59-95be-e5a4d95cdd1f"}
   resp: {"broker_order_id":"f54beecc-d89e-4f15-a806-e34f7e170d70",
          "client_order_id":"capy-17007dd7-1220-4a59-95be-e5a4d95cdd1f",
          "duplicate":true,"status":"submitted"}
```

- **Byte-identical to K.** The second re-arm did **not** mint. This is the fix
  at `5eec052` working live: `arm` read `live_key()`, which sees an `Armed`
  row, where `retryable()` saw nothing.
- core-api answered **200** (the dedup branch), **not 202** — the write-ahead
  `ON CONFLICT (client_order_id) DO NOTHING` fired against a key the broker was
  already holding.
- **Broker-side count for K: exactly 1** — `f54beecc-…`, sell 0.00049875,
  filled. The freshly opened 0.00049875 long was **not** touched; no second
  order exists under K or under any new key at that timestamp.
- UI: **"Needs attention (duplicate) — Already submitted — no second order was
  placed. Prior status: submitted."** and, correctly, **no** Retry control —
  a duplicate is a definite answer, so `key_may_be_live` was cleared.

**This is the pre-fix bug's exact path**, and on `35ada8e` it terminates in a
dedup rather than in a second live close under a fresh key. On a SHORT that
second close is B4-C1 verbatim (`close::closeable_side_qty` leaves a cover
unclamped by `qty_available`, so two covers each buy the full short); that
consequence still cannot be exercised here — see below.

---

## Must-mint-fresh spot-checks

### S3 — after a terminal clean `Done` — PASS

Directly after the duplicate above, armed Close and confirmed on the (genuinely
closeable) long:

```
04:07:05.721 POST /positions/BTC-USD.X/close -> 202 Accepted
   body: {"client_order_id":"capy-34927249-8a5b-49fe-9335-f5b0373db57f"}
```

A **fresh** key, ≠ K — so a `Duplicate` outcome correctly counts as a definite
answer and clears the carry-over. One broker order for it
(`1bf76062-…62b34`, sell 0.00049875, filled); panel settled to plain **`Done`**
with **no** Retry control.

Armed Close **again** over that terminal `Done`:

```
04:07:35.136 POST /positions/BTC-USD.X/close -> 409 Conflict
   body: {"client_order_id":"capy-b67f6ccb-9fdc-4b4c-a225-a371886659d0"}
   resp: {"error":"nothing closeable"}
```

**Fresh again** (`capy-b67f6ccb-…` ≠ `capy-34927249-…`), and **0 broker orders**
for it.

### S1 — a different instrument — PASS (the one that would have been serious)

Opened `BTC-USD.X` 0.0005 and `ETH-USD.X` 0.01 together, reloaded `/trading`,
then made a **second** ambiguous close on BTC:

```
04:09:03.473 POST /positions/BTC-USD.X/close -> 202 but RESPONSE EATEN
   body: {"client_order_id":"capy-a4287233-5790-4a6a-8f94-d16449ba8453"}
```

**K_a = `capy-a4287233-…8453`**, live on the BTC row (Retry control rendered).
With that key live, pressed **Close on the ETH row** and confirmed:

```
04:09:41.618 POST /positions/ETH-USD.X/close -> 422 Unprocessable Entity
   body: {"client_order_id":"capy-16d44214-319d-40f1-bce4-9063fc489f91"}
```

**A fresh key. K_a did not cross instruments.** Broker count for K_a stayed at
**1**; broker count for the ETH key: **0**.

*Surprise, unrelated to this branch:* that ETH close was rejected
`422 stale_quote` — "quote age 41981122887ns exceeds max 30000000000ns". The
risk engine's freshness gate is doing its job; Alpaca's REST latest-quote for
`ETH/USD` on this paper account was lagging ~42 s, past the 30 s
`SUBMIT_MAX_QUOTE_AGE_NS` default. Every BTC close in this run passed the same
gate. Worth knowing before anyone concludes ETH closes are broken: this is the
documented REST-latency trade-off in `submit/config.rs`, not a Branch 4 defect.
The ETH position was closed at the broker during cleanup instead.

### S2 — Cancel orders instead of Close — PASS, with a stated observability limit

Reopened BTC and made a **third** ambiguous close:

```
04:10:40.239 POST /positions/BTC-USD.X/close -> 202 but RESPONSE EATEN
   body: {"client_order_id":"capy-9fdfb000-c646-43ab-a310-0a4399ca6d93"}
```

**K_b = `capy-9fdfb000-…6d93`**, live on the BTC row (Retry (same key) rendered,
disabled, with the stale note). Armed **Cancel orders** on that same row and
confirmed:

```
04:11:11.638 POST /positions/BTC-USD.X/cancel-orders -> 200 OK
   body: {}
   resp: {"canceled":0,"failed":0,"instrument_id":"BTC-USD.X"}
```

Then pressed **Close** on the same row and confirmed:

```
04:11:34.726 POST /positions/BTC-USD.X/close -> 409 Conflict
   body: {"client_order_id":"capy-8e481b99-67f9-45ae-9b63-b271b0f6399c"}
```

**Fresh** (≠ K_b), **0 broker orders** for it, and broker count for K_b stayed
at **1**. So arming Cancel over a live key demonstrably **discards** it.

**The honest limit, recorded rather than glossed.** A cancel-open-orders request
carries **no `client_order_id` at all** — the body above is literally `{}`,
which is the first live confirmation of `retry_label`'s premise that a cancel
"carries no key, so claiming one would be a lie". The key that the *cancel arm
itself* minted therefore never reaches any wire and **cannot be observed live**.
Worse, the observation above does not by itself discriminate: in the
counterfactual where the cancel arm *had* carried K_b, `arm`'s
`a.action == action` filter would still make the following Close mint fresh, so
the same log line would appear. What is proven live is the operator-visible
property — **a live key never survives a Cancel arm into a subsequent Close** —
and what remains unit-test-only is the narrower claim that the cancel arm's own
key is a fresh mint
(`action.rs::a_different_row_or_action_over_an_ambiguous_outcome_mints_fresh`,
`action.rs::cancel_orders_does_not_mint_an_order_key`). No wire-level test of
that claim is possible on this system.

---

## Still NOT proven, and still not provable here: the SHORT double-cover

**Finding B4-C1 is about a SHORT double-cover**, where
`close::closeable_side_qty` leaves the cover **unclamped** by `qty_available`,
so two covers inside the fill window each buy the full short and leave the
operator long and unprotected. **Nothing in this run exercised that path**, for
the third run in a row, and nothing here should be read as evidence about it:

- Every close above was a **long** close, where the broker's `qty_available`
  clamp does the protective work (visible again in every fill: 0.00049875 sold
  against a ledger of 0.0005).
- This paper account cannot open a short (recorded 403 `40310000`,
  `short-trading-shipped`), and **crypto — the only asset class that fills
  same-session, and the only one used here — cannot be shorted at Alpaca at
  all.**
- The unresolved inconsistency from both earlier runs stands unchanged:
  `GET /v2/account` reports `shorting_enabled: true`, which contradicts the
  recorded 403. No short was attempted; it is outside this run's remit.

What this run *does* establish is that the key survives the door, and therefore
that the dedup — the thing that would prevent the double-cover — is the code
that runs. The consequence on a short is still inference, not observation.

## Other observations

- **No loading flash and no vanishing row**, again. Across three ambiguous
  closes and four re-seeds the armed row and its confirm row stayed rendered
  through every ledger move; the panel never showed "No open positions" or a
  loading state mid-flight.
- **The confirm copy still quotes the arm-time figure while the stale note
  names both**, so two different numbers are on screen during a refusal. Same
  intended shape as the second run recorded; repeated here because it recurred
  at every one of the four refusals in this run.
- **`Needs attention (duplicate)` is still the label on the outcome that means
  "the guard worked."** Cosmetic, carried forward unchanged.
- **Ledger dust again.** After the run the throwaway ledger held
  `BTC-USD.X 0.00000500` against a flat broker — accumulated fee-shave residue,
  local-DB only, gone with the container.

## Orders placed by this run (all on the PAPER account)

| time (UTC) | symbol | side | qty | status | client_order_id | broker id |
|---|---|---|---|---|---|---|
| 04:03:38 | BTC/USD | buy | 0.0005 | filled | capy-efd0ce21-…82cd | eedf2c6b-…4db0 |
| 04:04:39 | BTC/USD | sell | 0.00049875 | filled | **K** capy-17007dd7-…dd1f | f54beecc-…70d70 |
| 04:05:31 | BTC/USD | buy | 0.0005 | filled | capy-c7237a1d-…7ba3 | 4a2c598b-…5ef2 |
| 04:07:05 | BTC/USD | sell | 0.00049875 | filled | capy-34927249-…b57f | 1bf76062-…62b34 |
| 04:08:17 | BTC/USD | buy | 0.0005 | filled | capy-0836be69-…8dbc | d3569600-…eae1 |
| 04:08:18 | ETH/USD | buy | 0.01 | filled | capy-0c58bffa-…833d | f7f0d780-…40ca |
| 04:09:03 | BTC/USD | sell | 0.00049875 | filled | **K_a** capy-a4287233-…8453 | 8e28dfaf-…ae39 |
| 04:10:13 | BTC/USD | buy | 0.0005 | filled | capy-390e00e4-…4f08 | 6020cd04-…ce47 |
| 04:10:40 | BTC/USD | sell | 0.00049875 | filled | **K_b** capy-9fdfb000-…6d93 | deed4b9f-…9db7 |
| 04:12:21 | ETH/USD | sell | 0.009975 | filled | *(cleanup, placed directly at the broker)* | e20928d7-…4b6b |

**Four further `client_order_id`s were minted and placed NOTHING at the broker**
— which is the point of the spot-checks:

| client_order_id | answer | broker orders |
|---|---|---|
| capy-17007dd7-…dd1f (**K**, replayed) | 200 `duplicate` | **1** (the original, unchanged) |
| capy-b67f6ccb-…59d0 | 409 nothing closeable | 0 |
| capy-16d44214-…8f91 | 422 stale_quote | 0 |
| capy-8e481b99-…399c | 409 nothing closeable | 0 |

**Final state: 0 positions, 0 open orders** (`GET /v2/positions` → `[]`,
`GET /v2/orders?status=open` → `[]`). The ETH leg was closed with the **slashed**
symbol `ETH/USD` and **GTC**, per LESSONS; the position had been looked up under
the slashless `ETHUSD`.

## Cleanup

`dx serve`, core-api, the gateway, the front proxy, the logging proxy and the
credential helper stopped; `capy-b4c-pg`, `capy-b4c-redpanda`, `capy-b4c-redis`
removed. No k3d cluster existed and none was created. No credential was printed,
echoed or logged at any point in this run.
