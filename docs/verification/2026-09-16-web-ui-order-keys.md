# Web UI never mints a fresh key over an unknown-fate order (#81, #83)

**PASS, live paper, 2026-09-16 14:58–15:03 ET (regular session).** Alpaca
**paper** account `PA34F0YHZ7B7`. k3d web-ui
`capybara_web-ui:keys8183-1789584912@sha256:63975613…`, driven in headless
Chrome over CDP as `capyop` (credentials from `.env`, never printed). The
ambiguity was staged by scaling k3d core-api to 0 replicas mid-submission.

## #81 — the ticket keeps the key until the fate is known

| Step | Evidence |
|---|---|
| Ticket: `AAPL.US` buy 1 limit 166.03 `day` → Review | review panel shown |
| core-api scaled to 0, **Place order** | outcome "Could not reach the server. The order MAY have been placed…" plus "This order may have reached the broker. Retry with the same order id…" |
| Controls | **"Back to edit" disabled**, **"Start a new order" disabled**, "Retry with the same order id" offered; in-flight key persisted `capy-ed40c31d…` |
| core-api restored, **page reloaded** | "Resumed after a reload…"; in-flight marker **still persisted with the same key**; "Start a new order" still disabled |
| **Retry with the same order id** | "Order placed. order id `capy-ed40c31d…` · broker `36e66226…`"; broker holds that key `buy limit 166.03 new`; in-flight marker cleared |

Before the fix the in-flight marker was cleared on the `Unreachable` settle, so
the reload came back to a blank ticket and a re-entry minted a fresh key.

## #83 — a second tab cannot erase another tab's close key

Staging a lost Close response by scaling core-api to 0 does not work: the Close
path re-reads the ledger through core-api first and refuses before anything is
sent, so no key is recorded (observed). The defect is in how a tab writes the
SHARED store, so the precondition was staged directly: with tab B already
mounted, write the key another tab's ambiguous close would have written.

| Step | Evidence |
|---|---|
| AAPL buy 1 market at the broker | filled; row shown in tab B |
| Tab B mounted, store `entries: []` | — |
| Another tab's key written to `localStorage` | `AAPL.US` Close `capy-ca13559b…` |
| **Tab B: Cancel orders → Confirm** (a save of an unrelated change) | store afterwards **still holds `capy-ca13559b…`** |
| **Tab B: Close → Confirm** | broker order under **`capy-ca13559b…`**: `sell market filled` — B reused the other tab's key instead of minting |

Before the fix, B's save wrote its in-memory store (no key) over storage and
the Close minted a fresh key: on a short that is B4-C1's double cover.

## Account

AAPL flat, 0 open AAPL orders after both runs. The #81 limit order was
cancelled by tab B's "Cancel orders"; both AAPL buys were closed by tab B.
core-api restored to 1 replica.
