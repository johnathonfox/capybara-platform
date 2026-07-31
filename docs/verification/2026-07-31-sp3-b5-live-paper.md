# SP3 Branch 5 — live paper verification (`/admin/panic`)

Branch `sp3-b5-admin-panic` @ `8377e18`. Run 2026-07-31 ~15:42–15:57 UTC
against the **live Alpaca PAPER account** (`.env` credentials). User-authorized
run under the standing authorization in `CLAUDE.md` → Testing. No credential
was printed, echoed, or logged.

**Overall: 7 of 7 rungs PASS. Nothing found that should block the merge.**
The account was left **flat: 0 positions, 0 open orders**, verified directly at
`https://paper-api.alpaca.markets` (`GET /v2/positions` → `[]`,
`GET /v2/orders?status=open` → `[]`) with no proxy in the path.

**Exactly two orders were placed by this run**, both BTC/USD, both filled:
a 0.0005 open (`capy-0f9e31ed-…d07f` / `6d2cc9db-…2242`, 15:49:22, ≈ $31
notional) and the sweep's own close (`capy-e817a5bc-…9f0f` /
`921ce754-…7e1f`, sell 0.00049875, 15:50:21). Every other rung was staged so it
could place nothing at all, and the broker order list confirms it did not.

---

## Rung results

| # | Rung | Result |
|---|---|---|
| 1 | Cold-load hydration of `/admin/panic` | **PASS** |
| 2 | The gate — nav entry *and* route refuse a non-admin, URL typed directly | **PASS** |
| 3 | The phrase — exact match required, near-misses do not arm | **PASS** |
| 4 | A clean sweep — 200, `unprotected: []`, `errors: []`, flat at the broker, green Clean banner | **PASS** |
| 5 | The button re-disarms after a settled sweep, with no further operator act | **PASS** |
| 6 | The 409 — informational, carries the server's message, placed nothing | **PASS** |
| 7 | **The "Unclear" banner** — empty `unprotected` + non-empty `errors` | **PASS** |

Two things beyond the rung list were also observed live and are recorded below:
a **real `unprotected` render** (rung 6's first sweep produced one by accident,
which is the plan's own "most valuable and hardest to stage" case), and live
confirmation of two of the three deferred minors.

---

## Environment

Plain processes and throwaway containers. **No k3d, Tilt, or Compose was
started**, and no k3d cluster existed on this machine to disturb (`k3d cluster
list` was empty before and after; port 8080 was free throughout and was left
free).

| piece | where |
|---|---|
| Postgres 16 | container `capy-b5-pg`, host port 55432 |
| Redis 7 | container `capy-b5-redis`, host port 56379 |
| Redpanda v24.2.7 | container `capy-b5-redpanda`, host port 9092 |
| core-api | `127.0.0.1:8088` |
| gateway | `127.0.0.1:8090` |
| `dx serve --web --port 8081` | `127.0.0.1:8081` |
| front proxy (`/ws*` → gateway, else → dx) | `127.0.0.1:8082` ← the browser's origin |

`AUTH_ENABLED=true`, `COOKIE_SECURE=false`, `SUBMIT_ENABLED=true`,
`RECONCILE_ENABLED=true`, `RECONCILE_LOOKBACK_SECS=3600`,
`RECONCILE_INTERVAL_SECS=5`, `WEB_UI_PUBLIC_ORIGIN=http://localhost:8082`.
Topics `broker.order_updates.v1`, `oms.order_events.v1` and the four `md.*`
topics created fresh. `npm run build:css` was run before `dx serve` — `dx serve`
does not build the Tailwind bundle, and the screen renders unstyled without it.

Two users were bootstrapped against the throwaway database: `b5admin`
(role `admin`, via `/auth/setup` + TOTP) and `b5viewer` (role `viewer`, a
direct row insert copying the admin's password hash and TOTP secret — only one
user can ever be created through `/auth/setup`, and it is always `admin`).

`dx serve` was invoked as `dx serve --web`, and the WASM bundle was confirmed
loaded from the browser (`web-ui_bg.wasm` in `performance.getEntriesByType
('resource')`) rather than assumed.

### One deviation, stated rather than papered over

**Rung 7 only** ran with `ALPACA_TRADING_REST_URL` pointed at a local
fault-injecting pass-through (`127.0.0.1:8099`) that forwards every request
verbatim to `https://paper-api.alpaca.markets` except `GET /v2/orders`, which
it answers `503` **without forwarding**. Consequences, both recorded honestly:

- `capabilities.mode_for` derives the badge from the trading base URL's host,
  and only the exact host `paper-api.alpaca.markets` yields `paper`. With a
  localhost proxy configured, `GET /capabilities` reported `"mode":"live"` and
  the nav badge read **LIVE** for that rung. **The account was never anything
  but paper** — the proxy's sole upstream is the paper host, and no live
  credential exists on this machine. This is `mode_for` failing safe (an
  unrecognized host shows the cautious badge), working exactly as its doc says.
- The whole of rung 7's sweep, as logged by the proxy, was
  `GET /v2/positions` → `GET /v2/orders` (injected 503) → `GET /v2/positions`.
  **No POST, no DELETE, nothing mutated at the broker.**

Every other rung ran against `https://paper-api.alpaca.markets` directly, with
the badge reading **PAPER**.

---

## Rung 1 — cold-load hydration — PASS

Fresh full-document load of `http://localhost:8082/admin/panic` (a typed URL
navigation, not a client-side route push — the distinction that hid the
`authed-routes-hydration-broken` bug for two slices), DevTools open.

- The screen rendered completely: heading, the account-wide warning copy, the
  phrase label with `PANIC CLOSE EVERYTHING` in monospace, the text input, and
  the fire button correctly `disabled`.
- **Console errors: none.** The only console entry across every load in the
  whole run was the a11y issue `A form field element should have an id or name
  attribute` — the same one Branch 4 recorded. No `TypeError`, no
  `hydrate_node` failure, nothing wasm-bindgen.
- `web-ui_bg.wasm` confirmed in the resource timings.
- **Interactivity proven reactively, not visually**: typing the exact phrase
  flipped the fire button from `disabled: true` to `disabled: false` with no
  reload. That is a signal write driving a re-render, which cannot happen on an
  unhydrated page.

Repeated across five separate cold loads and reloads during the run. No
occurrence of the documented hydration failure mode.

## Rung 2 — the gate — PASS

Run in an isolated browser context signed in as `b5viewer` (role `viewer`).

- `GET /capabilities` for that session: `{"submit_enabled":true,
  "admin_available":false,"mode":"paper"}`.
- **Nav entry absent.** The viewer's `NavHeader` rendered Dashboard,
  Leaderboard, Trading — no Panic link.
- **The URL was typed directly**, as a full page load of
  `http://localhost:8082/admin/panic`. The route did **not** yield the screen.
  It rendered the fail-closed body: `role="alert"` — *"Admin access is required
  for this screen and could not be confirmed. Nothing here is armed."*
  Measured in the DOM rather than eyeballed: **zero `<button>` elements, zero
  `<input>` elements**, and the required phrase does not appear anywhere in the
  document text. There is nothing on that page to click.
- **The server refuses independently of the UI.** A direct
  `POST /admin/panic` at core-api with the viewer's own session cookie and a
  valid CSRF token returned **`403 {"error":"forbidden"}`**. The gate does not
  depend on the client honouring it.

## Rung 3 — the phrase — PASS

Every case below was driven through the real `input` event, and the fire
button's `disabled` property was read after each.

| typed | fire button |
|---|---|
| `PANIC CLOSE EVERYTHING` | **enabled** |
| `panic close everything` | disabled |
| `Panic Close Everything` | disabled |
| `PANIC CLOSE EVERYTHING ` (trailing space) | disabled |
| ` PANIC CLOSE EVERYTHING` (leading space) | disabled |
| `PANIC  CLOSE EVERYTHING` (double space) | disabled |
| `PANIC CLOSE EVERYTHIN` | disabled |
| `PANIC CLOSE EVERYTHING!` | disabled |
| `PANIC_CLOSE_EVERYTHING` | disabled |

One case needs explaining rather than being left to look like a hole.
`"PANIC CLOSE EVERYTHING\n"` **did** arm the button — because a single-line
`<input type="text">` sanitizes CR/LF out of its own value before any handler
runs. Verified directly: after setting that string, `input.value` was
`"PANIC CLOSE EVERYTHING"`. The application never saw a newline, so this is
DOM behaviour, not a lenient comparison. `confirm::phrase_matches` is
`typed == REQUIRED_PHRASE`, with no trim and no case fold.

## Rung 4 — a clean sweep — PASS

Preconditions established and verified first: **one small crypto long, no
resting orders.** `BTC-USD.X` bought 0.0005 (≈ $31 at 62,706) through
`POST /orders`; broker held `BTCUSD 0.00049875` (`qty_available` the same, the
fee-shave), ledger held `0.0005`, `GET /v2/orders?status=open` → `[]`.

Typed the phrase on a freshly loaded `/admin/panic` and clicked once.

- **HTTP 200** (`panic sweep proxied path="/admin/panic" status=200`).
- Screen rendered the **green Clean banner**, `role="status"`:
  *"Clean sweep — Clean sweep: nothing is unprotected. Every position this
  sweep touched still has its broker-held stop, or was fully closed."*
- No Errors section at all (`errors` empty).
- Flattened (1): `BTC-USD.X: qty 0.00049875, submission status "submitted"
  (broker order 921ce754-3d88-4a41-bb7b-3e218d0b7e1f)` — labelled a submission
  status, not a fill, in both the heading and the row.
- Canceled (0).
- core-api's own log: `panic: instrument settled … canceled=0 closed=true
  close_shortfall=false`, then `panic: complete, no positions left unprotected`.
- **At the broker:** `GET /v2/positions` → `[]`, `GET /v2/orders?status=open`
  → `[]`. The position was genuinely flat, and the sweep sold `0.00049875` —
  `min(ledger 0.0005, broker qty_available)` — not the ledger figure.

## Rung 5 — the button re-disarms — PASS

Read immediately after rung 4 settled, with no operator act in between:

- the phrase input's value was **`""`** (cleared), and
- the fire button was **`disabled: true`** again.

Then verified **past the button**, because a disabled attribute only proves the
render. The button was force-enabled from the console (`b.disabled = false;
b.click()`) so the click handler itself ran. Result: **no new
`/api/admin_panic` request** (resource-timing count unchanged at 1),
core-api logged **exactly one** `panic: sequencing per-instrument` line for the
whole rung, and the broker order list gained nothing. `confirm::begin` returns
`PhraseMismatch` on the empty string and exits before the first `spawn`.

A second sweep therefore costs a second deliberate act — the operator must
retype the whole phrase.

## Rung 6 — the 409 — PASS

Staged so it could not place anything: the account was left **flat at the
broker** and the rate gate widened (`REST_MIN_INTERVAL_MS=3000`) so the
in-flight window was tens of seconds rather than two. Two tabs in the same
session, phrase typed in both.

- Tab A fired at 15:52:53. It showed the genuine in-flight state — the amber
  `role="status"` "Sweep running…" block, and the button reading **"Working…"**,
  `disabled: true`.
- Tab B fired 11 s later, while A was still running. core-api logged
  `WARN panic refused: a sweep is already in flight username=b5admin
  since_ns=11405252790`.
- **Tab B rendered informational, not alarming** — the slate `role="status"`
  block, heading *"A sweep was already running"*, body *"This click did nothing
  — no second sweep was started. Do not retry; check the broker directly to see
  what the running sweep has done. The server's own instruction:"* followed by
  the server's message **verbatim**, including the warning that a second
  concurrent sweep "would close the same positions twice, which can turn a long
  into a short" and that the 2700 s backstop "is not a countdown to retry
  against". Nothing red, nothing that reads as a disaster.
- **At the broker: it placed nothing.** The newest order on the account
  remained `921ce754-…` at 15:50:21 — over two minutes earlier — and positions
  and open orders were both `[]`.

### The bonus: a real `unprotected` render, live

Tab A's own sweep, in the same rung, produced one. The ledger still held
`BTC-USD.X 0.00000125` of fee-shave dust while the broker held nothing, so the
sweep enumerated the instrument, found nothing closeable, and reported it:

- `role="alert"`, class `mb-6 rounded-lg border-4 border-red-700 bg-red-100
  p-6 text-red-900` — the alarming treatment, first and largest on the page.
- **"UNPROTECTED POSITIONS"**, then *"1 position(s) may be sitting with NO
  broker-held stop right now: BTC-USD.X."*
- Errors (1), rendered as a text node, verbatim:
  `[flatten] BTC-USD.X: nothing closeable`.
- Flattened (0), Canceled (0).
- core-api: `ERROR panic: positions left UNPROTECTED … unprotected=["BTC-USD.X"]`.

That is the plan's own rung 6 — *"the 500 path with a real `unprotected` entry,
the most valuable rung and the hardest to stage"* — reached without staging it,
and it renders exactly as the spec requires. (The dust itself is the known
residue documented in Branch 4's record and the naked-position dust work on
`main`; it is local-DB only.)

## Rung 7 — the "Unclear" banner — PASS

**The rung this branch's Critical 1 fix exists for**, and the one the Task 4
review flagged as previously rendering *"Clean sweep: nothing is unprotected"*
in green whenever `unprotected` was empty, errors or no errors.

Staged with the ledger truncated (so `db::net_positions` returns nothing and
the per-instrument loop does not run at all), reconcile off, the broker flat,
and the fault proxy failing only `GET /v2/orders` — the mop-up's open-orders
listing.

**The wire shape, read directly at core-api, is exactly the shape in question:**

```
HTTP 500
{"canceled":[],"flattened":[],
 "errors":[{"scope":"cancel","instrument_id":null,
            "error":"mop-up list_open_orders: alpaca returned 503: …"}],
 "unprotected":[]}
```

Empty `unprotected`, non-empty `errors` — and note core-api's *own* log line
for this sweep reads `panic: complete, no positions left unprotected`, which is
precisely the reassuring phrasing the screen must not echo.

**The screen rendered the Unclear banner, not the Clean one:**

- `role="alert"`, class `mb-6 rounded-lg border-4 border-red-700 bg-red-100
  p-6 text-red-900` — the same alarming treatment as a named `unprotected`.
- Heading **"NOT A CONFIRMED CLEAN SWEEP"**.
- Body: *"The sweep did NOT complete cleanly, and no position can be confirmed
  unprotected OR safe from this report alone. This is NOT a clean sweep —
  check the broker directly. See the errors below for what failed."* It names
  no instrument, and it claims neither safety nor a specific victim.
- **`document.body.innerHTML.includes('emerald')` was `false`.** The green
  Clean block is not merely visually overridden — it is absent from the DOM.
- Errors (1) rendered beneath it, verbatim: `[cancel] no instrument named —
  the sweep's own outcome is unknown; check the broker directly. mop-up
  list_open_orders: alpaca returned 503: {"message":"INJECTED FAULT (rung 7):
  open-orders listing unavailable"}`.
- Computed styles confirm Tailwind was genuinely applied (4 px red border,
  light-red fill, bold dark-red heading), so this is the real render, not an
  unstyled fallback that happens to contain the right words.
- The input cleared and the button re-disarmed here too (rung 5 again, on a
  non-clean outcome).

## Deferred minors — two of the three confirmed live

Not defects of this run; recorded because they were observed rather than
argued, and they are now in `docs/BACKLOG.md`.

- **Two `GET /capabilities` per render** — confirmed at the wire: `dx serve`'s
  log shows `/api/capabilities` twice, ~20 ms apart, on every mount of the
  screen.
- **The alert sits below the fire-button card.** Visible in the rendered page:
  the banner begins roughly 480 px down, under the heading, the warning
  paragraph, and the whole phrase/fire card. On a short viewport the operator
  must scroll to the thing the screen exists to show.
- The first-paint red flash before capabilities resolve was **not** observed on
  these loads (the capabilities fetch resolved fast against a local core-api);
  it is not disproven, only unobserved, and stays in the backlog.

## What this run does NOT prove

- **`SessionExpired`, `Forbidden`, `Unavailable`, `Unreadable`, and
  `Unreachable` were not rendered live.** Their copy is unit-tested and the
  classifier is unit-tested, but no browser in this run displayed those five
  blocks. `Swept` (all three banner states) and `AlreadyRunning` were.
- **The reload-mid-sweep gap was not exercised** — it is a known, filed gap
  (`B5-BL1`), not something this run closed.
- **No equity instrument was touched.** Crypto only, because it fills
  same-session; the sweep's behaviour on a `queued`-but-open equity close
  outside regular hours is untested here.
- **Only one instrument was ever in the book.** The sweep's pacing and ordering
  across N instruments is untested at N > 1.

## Cleanup

`dx serve`, core-api, gateway, the front proxy and the fault proxy were all
stopped; `capy-b5-pg`, `capy-b5-redis` and `capy-b5-redpanda` were removed.
Ports 8080–8099, 9092, 55432 and 56379 are all free again. No k3d cluster
existed and none was created.

**Final broker state, read directly at `paper-api.alpaca.markets` after
teardown: 0 positions, 0 open orders.**
