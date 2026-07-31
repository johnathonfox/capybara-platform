# SP3 — Order-Path UI — Design

**Status:** design, approved in conversation 2026-07-28; pending written-spec review
**Date:** 2026-07-28
**Scope class:** first *mutating* surface in the new Dioxus app, plus the security and
protocol prerequisites that surface requires. Touches `services/web-ui`,
`services/core-api` (two additive changes), `services/gateway` (correctness fixes).

## Goal

Third slice of the React→Dioxus rebuild: bring the order path into
`services/web-ui` — an order ticket with a review-then-confirm flow, a positions
panel, an orders blotter, per-row Close / Cancel-open-orders, and a role-gated
admin panic screen. React `web/` stays live until SP5.

SP3 is the first place the new UI can *move money*. The design is therefore
weighted toward provable safety over feature parity: the legacy React ticket has
zero validation, no confirmation, and no double-submit guard, and none of that is
carried forward.

## Program context

Roadmap (`docs/superpowers/specs/2026-07-24-dioxus-ui-leaderboard-design.md`):
SP1 = foundation + leaderboard (DONE, merge `caa6845`). SP2 = Dashboard + live
market data (DONE, merge `b149352`). **SP3 (this spec) = order-path UI.**
SP4 = strategy factory. SP5 = cutover, delete `web/`.

## Decisions

Recorded from the design conversation. These are settled; do not re-derive.

1. **CSRF: synchronizer token as a server-fn body argument, plus a same-origin
   check.** Not the browser-invisible "web-ui fetches the token itself" approach
   that was initially proposed and approved — see Finding C1, which killed it.
2. **Idempotency: the client mints `client_order_id`.** `POST /orders` gains an
   optional caller-supplied id. Small, additive core-api change.
3. **Single-operator is a platform invariant.** Documented and enforced, not
   implicit. Per-user ownership was considered and rejected: positions are
   account-level broker facts and cannot be partitioned across users on one
   Alpaca account without inventing a sub-ledger that disagrees with broker truth.
4. **Five sequenced branches**, admin panic last and blocked on a safety fix.
5. **Review-then-confirm ticket**, HTTP-seed + WS-overlay data, and the four
   mutating actions (submit, close, cancel-orders, admin panic) — carried forward
   from the earlier design round.

## Findings that shape the design

Each was verified against source. They are the reason this spec differs from the
first design round.

**C1 — the original CSRF design made web-ui a confused deputy.**
`dioxus-fullstack-0.7.9/src/magic.rs:542-551` decodes a server-fn body with
`Bytes::from_request(...).unwrap()` then `serde_json::from_slice::<In>(bytes)` —
**no `Content-Type` check**. A cross-site `<form enctype="text/plain">` carrying a
JSON-shaped body is therefore a CORS-simple request (never preflighted) that
web-ui parses. `SameSite=Strict` (`core-api/src/auth/session.rs:61`) is
same-*site*, not same-*origin*, and `deploy/k8s/base/ingress.yaml` declares no
`host:` rule. Had web-ui fetched the CSRF token itself, it would have supplied
the correct token *on the attacker's behalf* and core-api's check
(`auth/session.rs:148-156`) could never fail. The claimed XSS benefit was
illusory — under XSS the attacker calls the same-origin endpoint and web-ui
fetches the token for them.

**C2 — a client-side state machine cannot prevent a duplicate live order.**
`submit/http.rs:296` — `supplied_id.unwrap_or_else(order::new_client_order_id)`,
and `supplied_id` is `None` at every call site. So the `ON CONFLICT
(client_order_id) DO NOTHING` dedup (`submit/db.rs:41-43`) can never fire for a
manual order. A lost 202, a page reload, or a second tab each place a second real
order. "Structurally impossible" was true only for the in-session double-click.

**I1 — the gateway drops order/position frames for unsubscribed instruments.**
`gateway/src/ws.rs:86-96` gates *both* Order and Position sends on the **quote**
subscription set, while `snapshot.rs:20` returns *all* orders. A resting order on
an instrument the socket didn't subscribe to shows as `accepted` in the snapshot
and never updates — the operator believes an order is live that already filled.
Compounded by `ws.rs:118-121`, where re-subscribe *replaces* the set.

**I2 — snapshot-vs-delta race, and the client folds snapshots by merging.**
`ws.rs:115-129` builds the snapshot outside the sender lock, so a newer
`order.update` can be overwritten by a stale snapshot. Client-side,
`web-ui/src/ws/protocol.rs:80-84` merges rather than replaces, so a reconnect
never *removes* rows that no longer exist (canceled, expired, post-cancel-all).

**I3 — three different "position" numbers.** Broker truth
(`submit/http.rs:113-118`), the gateway's Redis running net
(`gateway/src/ingest.rs:75-99`, no TTL, never reconciled, permanently wrong if
Redis is evicted), and the Postgres ledger (`submit/db.rs::net_position`).
`close_position` acts on the **third**. The number rendered beside a Close button
must be the number Close will act on.

**I4 — the review panel would display a time-in-force the server does not honor.**
`risk/validate.rs:93-100` checks only that `time_in_force` is non-empty;
`submit/order.rs:34-38` then **silently coerces crypto to `gtc`**. Reviewing
"BTC-USD.X market DAY" and having a GTC order rest overnight is a direct repeat
of the LESSONS rule *never trust stated numbers*.

**I5 — `SUBMIT_ENABLED=false` 404s the read endpoints too, and nothing reveals
paper-vs-live.** `main.rs:76-107` mounts an empty router when
`SubmitConfig::from_env()` is `None` (default false, `submit/config.rs:33`), so
`GET /orders`, `GET /positions`, `GET /account/equity` and all of `/admin/*`
vanish. The UI cannot distinguish "disarmed on purpose" from "broken", and
CLAUDE.md #7 makes paper the default with no way to display which mode is live.

**I7 — unknown enum values render as empty strings.** `gateway/src/events.rs:80-91`
returns `""` outside the known range; `submit/orders.rs:52-66` correctly falls
back to the number. Two panels disagree and neither is right. Worse,
`gateway/src/positions.rs:16-19` maps an unknown side to `Decimal::ZERO`, so such
an order contributes nothing to the net position, silently.

**I9 — `/admin/panic` leaves every bot position naked. FIXED** —
`docs/superpowers/plans/2026-07-30-admin-panic-safety.md`. It ran `cancel_all`
*then* `flatten_all`; `admin/cancel.rs:44` cancelled account-wide, including the
broker-held bracket/OCO legs that are the only protection for every bot position
(CLAUDE.md #6). If flatten then partially failed, those positions had no stop and
the endpoint still returned 200. Two clicks seconds apart could double-close.
The sweep is now sequenced per instrument (cancel that instrument's orders,
close that position, move on), a partial failure answers **500** with the full
body plus an **`unprotected[]`** array naming the exposed instruments, and
`admin::panic_guard` refuses a concurrent second sweep with a **409**
`{"code":"panic_in_progress"}` — an in-flight guard released when the sweep
finishes (including if it panics), not a time-window cooldown; see that
module's doc for why the two are not equivalent once the sweep is detached
from the request via `tokio::spawn`. `panic_all` itself has no automated test
against a live broker — there is no broker fake in this repo — so it is
covered by inspection and by its pure helpers (`cancel_scope_symbol`,
`fold_panic`, `panic_status`, `admit`, …); this has not been exercised against
Alpaca paper.

**B4-C1 — the Close button could double-close a SHORT into a LONG. FIXED** in
Branch 4. `close_position` took no body and passed `supplied_id: None`, so the
close order's `client_order_id` was always server-minted and the
`ON CONFLICT (client_order_id) DO NOTHING` dedup could never fire. On a long
this was incidentally harmless — the broker's `held_for_orders` drives
`qty_available` to zero, so a second close 409s. On a **short** it was not:
`close::closeable_side_qty` deliberately leaves the cover unclamped by
`qty_available` and sizes from the ledger, which does not move until the cover
*fills*, so two covers inside that window each buy the full short and the
position ends up long by the same size with no protective legs. The risk engine
does not catch it — its only net-position rule blocks a *sell* below zero
(`risk/validate.rs:245-246`), not a *buy* above zero. `POST
/positions/{id}/close` now accepts an optional `client_order_id`, and the UI
mints it at arm time so every retry reuses it. "Reuses it" is load-bearing and
was not true when Branch 4 first shipped: the settled phase has to carry the
armed snapshot forward, the panel has to offer a **Retry (same key)** control
on an ambiguous outcome, and re-arming the same row over such an outcome has to
carry the key over rather than remint — see `web-ui/src/trading/action.rs`.

**L1 — a live bug in the shipped login screen.** `web-ui/src/screens/login.rs:27`
never calls `evt.prevent_default()`, and Dioxus 0.7.9 does not intercept submits
(`dioxus-web-0.7.9/src/dom.rs:110-116`; the rsx `prevent_default` attribute is a
deprecated no-op, `dioxus-html-0.7.9/src/attribute_groups.rs:219-221`). A form
with no `action` natively submits as a GET to the current URL — putting the
password and TOTP code in the URL, history, and access logs. The file's own header
comment claims otherwise.

**Toolchain notes.** `use_action` (new in 0.7) is the correct hook for
user-triggered mutations — `use_resource`/`use_server_future` are declarative,
self-running, and `use_server_future` would execute the mutation *on the server
during SSR*. `dioxus-primitives` on crates.io remains a dead 0.0.0 placeholder;
the real components are an unpublished, untagged git repo (`version = "0.0.1"`,
zero releases). Keep hand-rolling with plain rsx + Tailwind; if a specific
component is ever needed, vendor it via `dx components add` or pin a git `rev` —
never an unpinned `git =`.

## Non-negotiable constraints

- **One order path.** Every order still flows gateway → OMS → risk → Alpaca.
  SP3 adds a UI and an idempotency key; it adds no new route to the broker.
- **Money is never a float.** Decimal strings on the wire, `rust_decimal` in the
  geometry recompute. The single sanctioned `f64` boundary in this app remains
  `components/chart.rs`, which `/trading` does not use. Display rounding never
  feeds the request body — the wire carries the user's original strings.
- **Client validation is advisory, never a gate.** It must never be *more*
  permissive than the server (a false-accept costs a round trip; a false-reject
  blocks a legitimate trade, which is worse).
- **Additive only.** `POST /orders` gains one optional field; `GET /capabilities`
  is new. No proto, topic, or existing-schema change. React `web/` untouched.
- **No secrets in code, logs, or manifests.** Error bodies from core-api are
  surfaced by code, never by internal detail.
- **WASM stays green** every task:
  `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`.

## Architecture

### Branch 1 — security prerequisites (no new screens)

1. **CSRF.** SSR fetches `GET /auth/csrf` once and passes the token into page
   state. Every mutating `#[server]` fn takes it as a body argument and forwards
   it as `x-csrf-token`. Each also rejects requests whose `Origin` /
   `Sec-Fetch-Site` is not same-origin. Two independent layers; the existing
   `proxy.rs` WARNING about `Set-Cookie` append is deleted rather than worked
   around, because no second cookie is ever needed.
2. **Idempotency.** `OrderRequest` gains `client_order_id: Option<String>`;
   `place` passes it as `supplied_id`. Validated as `capy-<uuid>` shape and
   length-capped. The existing duplicate branch already returns **200
   `{duplicate:true}`**, not 202 — every consumer must treat that as success.
3. **`GET /capabilities`** returning `{submit_enabled, admin_available, mode}`
   where mode is `paper|live`, derived server-side from the configured broker
   base URL. Drives a persistent paper/live badge and a disarmed banner.
4. **Fix L1** — `evt.prevent_default()` in the login submit handler, verified in
   a real browser.
5. **Document the single-operator invariant** in `CLAUDE.md` and
   `gateway/src/snapshot.rs`, where the assumption currently lives as a comment.

### Branch 2 — typed WS protocol + read-only panels

`ServerMsg::Order`/`Position` become typed structs replacing the
`serde_json::Value` placeholders; `Snapshot` gains orders + positions;
`MarketState` gains two maps; `fold` **replaces** rather than merges for snapshot
frames (I2). Gateway fixes: send account-state frames unfiltered by the quote
subscription set (I1), mirror the numeric enum fallback (I7), hold the sender
lock across clear-subs → build → send (I2).

Per CLAUDE.md #3, the WS order/position wire type moves under `contracts/` so the
gateway, core-api, and web-ui stop hand-maintaining three shapes for one entity.
Per LESSONS, the typed frames are validated against a **captured real gateway
frame**, never hand-written JSON.

Read-only blotter + positions panel: `GET /orders` / `GET /positions` seed,
WS overlays. **Positions display broker truth** and are labeled account-wide;
where the ledger and broker disagree, the UI shows both rather than picking
silently (I3).

### Branch 3 — the order ticket

A pure, WASM-safe `services/web-ui/src/order/` module — `request.rs` (wire
mirror), `ticket.rs` (draft + advisory validation), `geometry.rs` (recomputed
review numbers in `Decimal`, direction-dependent because the ticket carries
absolute bracket prices — a *sibling* of `crates/promotion/src/geometry.rs`,
which recomputes side-symmetric *percentages*; the module doc must say so, so
nobody "unifies" them into a bug), `state.rs` (Editing → Reviewing → Submitting →
Outcome), and `merge.rs` (seed ⊕ live, live-wins, keyed on `order_id` — which
*is* `client_order_id`, per `oms/state.rs::order_id_of`).

`time_in_force` is **derived, not validated** (I4), and the review panel shows
what will actually be sent, including the crypto GTC coercion.

The ticket **must remint `client_order_id` whenever any field of the draft
changes**, and may reuse an existing id only for a true retry of a
byte-identical request — the duplicate branch in `submit/http.rs` echoes the
prior row for a reused key without comparing bodies, so reusing a key across a
changed order silently drops the new order (see the `HAZARD` comment there).

### Branch 4 — Close / Cancel-open-orders (SHIPPED; live-verified 2026-07-30, one blocker found, fixed, and re-verified live)

Per-row inline arm-then-confirm (not an overlay): a single panel-owned
`ActionPhase` (`web-ui/src/trading/action.rs`), not per-row state, so only one
row can ever be armed and a re-sort cannot reattach an arm to a different
position — the arm names its instrument and a row renders confirm UI only when
that name matches. Fixes finding B4-C1: the close idempotency key is minted at
**arm** time, not at confirm time, and every retry after an ambiguous outcome
reuses that same key, which is what lets core-api's `ON CONFLICT
(client_order_id) DO NOTHING` dedup fire instead of placing a second live
order. Concretely, and only after the whole-branch review's finding C1 was
fixed: `ActionPhase::Settled` carries the whole `Armed` snapshot (key
included), `ActionOutcome::is_same_key_retryable` marks the ambiguous-fate
outcomes — the same set as `SubmitOutcome::is_same_id_retryable` — `action::
begin` accepts such a `Settled` and replays the stored key, the panel renders
a distinct **Retry (same key)** control on that row, and `action::arm` carries
the key over when it re-arms the same instrument and action over the same
outcome, so the ordinary Close button beside it cannot mint a second key
either. The staleness guard applies to the retry path too — core-api's
duplicate branch does **not** compare request bodies, so a reused key must only
ever replay the reviewed intent — but a refusal is careful to **refuse without
destroying the key**: the ambiguity it would be discarding belongs to the
earlier send, not to the confirm being refused. See "the staleness guard" below
for both halves of that, and for the live run which proved the guard could not
fire at all before it was rewired.
`POST /positions/{id}/cancel-orders` returns **200 even when
`failed > 0`** — non-zero `failed` renders as an error state
(`CancelOutcome::PartiallyFailed`/`is_error`), not a success, even though the
wire status is 200; a `canceled: 0` 200 renders as informational
(`NothingToCancel`) rather than an error, since a position with no resting
protective legs is the normal case. **The staleness guard, and why it needed a second check.** A confirm is
refused when the ledger quantity the operator armed against no longer matches
the server's current figure, compared as `Decimal` so `"10"` and `"10.00"`
agree. That rule is enforced in **two** places, and the second one is the one
that matters:

1. `action::begin` compares the armed snapshot against whatever figure the
   caller passes — which is the figure on screen. On a mismatch it refuses, and
   the panel names the stale figure rather than silently showing two numbers.
2. `on_action_confirm` then re-reads `GET /positions/ledger` **from the
   server**, after `begin` and before the close is sent, and refuses on a
   moved *or unreadable* figure (`action::still_matches_ledger`,
   `screens::trading::ledger_recheck`). Nothing is placed; the refusal settles
   the in-flight row with `ledger_moved` / `ledger_unverified`.

**A refusal never destroys an idempotency key.** Both refusals above used to,
and making check 1's input live is what turned that from dead code into the
modal path — "the ledger moved after an ambiguous close" is exactly what a
close that *did* reach the broker looks like. Check 1 collapsed the settled row
to `Idle`; check 2's refusal overwrote the ambiguous outcome, so
`is_same_key_retryable` read false, the panel dropped its Retry control, and
the next Close minted fresh while the original may still have been resting at
the broker. On a SHORT, where `close::closeable_side_qty` is deliberately
unclamped by `qty_available`, two covers each buy the full short and leave the
position **long by the same size and unprotected** — finding B4-C1 reopened.
So the fact is recorded on the key rather than inferred from the latest
outcome: `Armed::key_may_be_live` is set by a send that came back without an
answer, carried through every re-arm and replay, and left untouched by a
refusal. `ActionOutcome::Refused` is a variant of its own precisely so
`action::settle` can tell "nothing left the browser" from "the broker
answered"; it renders as **Nothing sent (…)**, not as a failure. `begin`
disarms on a stale confirm only when nothing was ever sent under that key, and
`ActionPhase::retryable` keys on the flag rather than on the settled outcome.
Preservation stays scoped: a different instrument, a different action, or a
definite answer under the replayed key all still mint fresh.

**And the carry-over is sourced from the key, not from the phase.** A third
door onto the same finding stayed open after the two above: `action::arm` read
its carry-over from `ActionPhase::retryable`, which matches only `Settled`, so
a row that had *already* been re-armed over an ambiguous close — phase `Armed`,
key carried, `key_may_be_live` set — offered nothing to carry and minted fresh.
That is reachable straight through the panel's own copy: a fill moves the
ledger under the armed row, the confirm is disabled with a note reading "arm it
again to act on the new figure", and doing exactly that discarded the key.
`arm` now consults `ActionPhase::live_key`, which is true of `Armed`,
`InFlight` and `Settled` alike (`InFlight` unreachable from `arm`, which
refuses in flight as its first statement) — with the instrument, action and
never-sent scoping unchanged and re-tested through the new door.

Check 1 alone was **unreachable in the running application**, and the live run
of 2026-07-30 proved it (rung 8). The screen's only ledger figure came from a
single `use_resource(api::ledger_positions)` fetch with no `restart()` and no
polling anywhere in the crate; the gateway's live frames feed a *different*
field (`live_qty`). Armed at `0.00050125`, a real fill moved the server ledger
to `0.00100125`, and the page still showed the arm-time figure, still quoted
it in the confirm copy, showed no stale note, and left Confirm enabled —
confirming would have sold roughly half the position while the copy claimed to
close it. `ledger_res`/`positions_res` are now re-seeded whenever an
`order.update` fill lands or any action settles, which is what lets check 1
and the on-screen number move at all; check 2 is what makes the refusal
*deterministic* rather than dependent on that refetch having landed in time.

**Residuals, stated rather than papered over.** (a) There is still a race
between the confirm-time read and core-api acting: a fill that lands inside
that window is not caught. Closing it properly needs a server-side
compare-and-close (an optional expected-net field on `CloseRequest`), not more
client-side reads. (b) The re-read is scoped to **Close**; cancel-open-orders
places no order and carries no quantity intent, so it is guarded only by check
1. (c) `action::disarm` — the confirm row's "Cancel" — still clears
`key_may_be_live` with the rest of the phase, so an operator who explicitly
abandons an armed row after an ambiguous close and then presses Close again
gets a fresh key. That mirrors the order ticket's accepted
`back_to_edit`→`review` remint and is an explicit abandonment rather than a
silent refusal, but it is the one remaining door. (d) The ledger re-seed
issues two fetches (`/positions/ledger` and `/positions`) on every
`(order_id, status, filled_qty)` transition, which a chatty crypto
partial-fill stream amplifies against core-api; not debounced, because a
debounce would trade freshness of the *displayed* figure for request volume
and the displayed figure is what check 1 reads. (e) **The action phase is not
persisted.** It is a plain `use_signal(ActionPhase::default)` with no
equivalent of the order ticket's `order::persist::save_in_flight` +
`SubmitOutcome::Resumed`, so a reload — or a second tab — after an ambiguous
close loses the key entirely and the next Close mints fresh. In practice this
is probably the likeliest remaining door, since reloading after a 502 is
exactly what an operator does; it is left open deliberately, because
persisting a live idempotency key is its own design question (scope, expiry,
cross-tab ownership). (f) **A narrow false negative in `settle`.** The
pre-dedup terminals — `session_expired`, `forbidden`, `unavailable` — are
`Fate::Known`, which is right about the attempt that produced them but wrong
as evidence about an *earlier* ambiguous send: answered on a replay of a
carried-over key, they clear `key_may_be_live` even though a 401 says nothing
about whether the original close reached the broker. Fixing it properly needs
`settle` to distinguish "the far side answered about this order" from "the far
side would not look at this order" — a fourth `Fate` and a change to every
mapper. Commented at the mapper site.

**Live-verified against Alpaca paper on 2026-07-30, twice** —
`docs/verification/2026-07-30-sp3-b4-live-paper.md`. The first run passed 7 of
8 rungs (cold-load hydration, the `Option<Json<CloseRequest>>` extractor
against real axum, the origin guard's ALLOW path with CSRF live, a long close
end to end, a genuine same-key duplicate replay returning `{"duplicate":true}`
with exactly one broker order, the Retry (same key) control, and both cancel
cases); rung 8 failed and is what the paragraphs above fix. **The fix was then
re-run live at `adef5a5` and passed all five items**: the rung-8 refusal now
reaches the running application and issues **zero** HTTP requests even when the
disabled Confirm is force-enabled from the console (`begin` returns `None`
before the first `.await`, and the broker's newest order is unchanged either
side of the click); the re-seed measured **6 requests for 3 fills inside 21 ms**
with no polling and no storm; Route A key preservation was proven against a
*genuinely* ambiguous close (a proxy that forwards upstream, waits for
core-api's real answer, then drops the socket) whose order really was filled at
the broker, with the follow-on Close sending a **byte-identical** key that
core-api answered `200 duplicate` — broker-side count for that key: exactly 1;
`ledger_unverified` fails closed with no `POST …/close` at all; and one broker
order per `client_order_id` regressed clean. Two things neither run proved, and
which must not be read as proven: the **SHORT** double-cover
that finding B4-C1 is actually about (every close verified was a long, where
the broker's `qty_available` clamp does the protective work and a second
attempt 409s before the dedup is consulted — and this paper account cannot
open a short), and the handler *wiring* itself. No test in this repo renders
the rsx tree, so that `on_action_confirm` calls `action::begin` as its
synchronous first statement before any `.await` (the double-submit guard),
that it consults `ledger_recheck` before `api::close_position`, that the
request is built only from the `sent` snapshot rather than re-read from the
row or signal, and that `action::settle` is called with `sent.client_order_id`
remain **review-verified only** in the automated suite — the pure functions
underneath them are unit-tested (307 tests in the `web-ui` crate as of this fix
— the 323 once printed here was core-api's count) and mutation-verified,
and the re-run's items A, C and D exercised that wiring end to end through a
real browser, which is as close as this repo gets.

### Branch 5 — admin panic (SHIPPED)

Shipped on `sp3-b5-admin-panic`. Live-paper verified 2026-07-31; the run record
is `docs/verification/2026-07-31-sp3-b5-live-paper.md`, which is where the
specifics live. What follows is what the screen actually is, and what that run
does and does not establish.

**What shipped.** Two pure WASM-safe modules (`web-ui/src/admin/panic.rs` for
response classification, `admin/confirm.rs` for the typed-phrase and in-flight
state machine), one `#[server]` proxy, and one screen on `/admin/panic` behind
a nav entry gated on `admin_available`.

Three things are worth stating plainly because each was a defect caught in
review rather than a design that arrived correct:

- **The banner has three states, not two.** `unprotected` being empty is *not*
  by itself good news: core-api returns exactly `unprotected: []` with a
  non-empty `errors` from `enumeration_failure` (the sweep never started) and
  from `task_lost` (the sweep's outcome is unknown), specifically *because*
  neither can prove anything is safe. The first implementation rendered the
  green "Clean sweep: nothing is unprotected" on both. It now renders
  **Unclear** — same red treatment as a named `unprotected`, naming no
  instrument and claiming no safety — and the green block is reachable only
  through the `Clean` arm of a three-way enum, so no code path can produce a
  clean claim while `errors` is non-empty. **This is the one behaviour the live
  run was designed around**, and it was verified against a real 500 carrying
  that exact shape.
- **The fire button re-disarms on settle.** The first implementation left the
  typed phrase in the input, so one click after a settled sweep re-ran the
  whole thing. A second sweep now costs a second full retype.
- **A late response is matched on attempt identity**, not on phase shape — the
  sweep is slow enough that a superseded attempt's answer can arrive while a
  newer one is in flight, and shape alone cannot tell them apart.

**Proven live** (Alpaca paper, single operator, browser-driven): cold-load
hydration with no console error; the gate refusing a non-admin at the nav, at
the route with the URL typed directly, *and* at core-api independently; exact
phrase matching against nine near-misses; a clean sweep end to end with the
position flat at the broker; the button re-disarming without a further operator
act; the 409 rendering informational and placing nothing; and both alarming
banners — a real `unprotected: ["BTC-USD.X"]` and the `Unclear` state.

**Not proven.** `SessionExpired`, `Forbidden`, `Unavailable`, `Unreadable` and
`Unreachable` were never rendered in a browser — their copy and the classifier
are unit-tested, and the server-fn proxy's own behaviour (409/401/403/404 and
the transport-`Err` branch) has no automated coverage beyond the origin-guard
test, matching the existing `place_order`/`close_position` convention. The
sweep was only ever exercised with one instrument in the book, only on crypto,
and only with the market open to it. The reload-mid-sweep gap is real,
unfixed, and filed as `B5-BL1`.

I9 is fixed in `docs/superpowers/plans/2026-07-30-admin-panic-safety.md`:
per-instrument cancel-then-close sequencing (flatten-before-cancel was
considered and rejected — a resting stop and a fresh market close can both
fill), a server-side in-flight guard returning `409
{"code":"panic_in_progress"}` for a concurrent second sweep, and honest
reporting. Not live-verified against Alpaca paper — only by inspection and
pure-helper unit tests, since `panic_all` needs a real `TradingClient` this
repo has no fake for.

What that leaves for this branch, all UI:

- `POST /admin/panic` now answers **500 with the full body** whenever `errors`
  is non-empty, so the screen must treat a non-2xx as "read the body", not as
  an opaque failure. It answers **409** for a refused concurrent sweep, which
  is informational — nothing new was done — and must not read as a disaster;
  the body says how long the in-flight sweep has been running.
- The response carries **`unprotected: string[]`**, the instrument ids whose
  stops were cancelled and whose close did not succeed. That is the single most
  important thing on the screen: render it first, largest, and as a blocking
  alert that does not auto-dismiss. `errors[]` renders beneath it, every entry,
  as text nodes.
- The sweep is now meaningfully slower (one open-orders list + N cancels + one
  position read + one place per instrument, all through one shared RateGate),
  so the screen needs a genuine in-flight state rather than an optimistic one —
  and the server's own in-flight guard means a stray retry while that state is
  showing is answered honestly with a 409, not a second sweep.

## UI component architecture

Full decomposition, signal ownership, and rsx sketches are in the design work
backing this spec; the load-bearing decisions:

- **Re-render isolation is the most important state decision.** Signals subscribe
  at whole-signal granularity and quotes tick continuously, so every consumer of
  orders/positions sits behind a `use_memo` whose output derives `PartialEq`.
  Reading whole-`MarketState` in a leaf table is a re-render storm.
- **`ReadSignal<T>` down, `EventHandler<T>` up.** Never pass a writable `Signal`
  to a child to mutate parent state.
- **Confirmation affordances:** inline expanding panel for the ticket review;
  per-row inline confirm for Close/Cancel; a dedicated route with a typed phrase
  for admin. No overlay modals — Dioxus 0.7.9 ships no focus trap, and native
  `<dialog>` only gets modal semantics via a JS `showModal()` call.
- **The reviewed order is snapshotted by value**, and inputs disable while
  reviewing, so the user cannot edit after reviewing and confirm something they
  never saw.
- **The double-submit guard is a synchronous read-and-set of the phase at the top
  of the handler, before the first `.await`** — `disabled:` alone takes effect
  only after a re-render, so two clicks in one frame both see an enabled button.
- Confirm buttons are `type="button"` with an explicit `onclick`; a `type="submit"`
  confirm would let Enter-Enter place a live order from a text field.
- Every row `for` is keyed on `order_id` / `instrument_id`, never an index.
- `violation.message` renders as a text node. No `dangerous_inner_html` on this
  screen. Rejection messages do not auto-dismiss.

## Error handling

401 → "session expired", re-login. 403 → surfaced explicitly, never swallowed
(the existing `api.rs:109` pattern of mapping any non-2xx login to `Ok(false)`
must **not** be repeated for admin or order actions). 404 → distinguish "trading
disarmed" from "broken" using `/capabilities`. 422 → render *every* violation;
the risk engine is not fail-fast. 5xx/502 → generic message, detail logged
server-side only. No unwrap on any render or network path.

## Observability

Cheap additions the design would otherwise lack, for debugging a bad order at 3am:
an `x-request-id` minted in the ticket and threaded browser → server fn →
core-api → broker call and echoed in the 202; operator identity recorded on
manual orders (`place` currently takes no `AuthedUser` and `order_submissions`
has no username column); and the *mapped* broker body persisted, not only the
pre-mapping echo — otherwise the crypto GTC coercion is invisible in the audit
trail.

## Testing

- **Pure units** for validation, geometry (proptest on sign/ratio invariants),
  the state machine, the WS fold, and merge idempotence + the no-duplicate-row
  guarantee.
- **Validation is never more permissive than the server** — asserted directly.
- **Position filtering compares as `Decimal`**, fixing the legacy string compare
  (`net_qty !== "0"`) that renders `"0.00"` as an open position.
- **Captured-frame fixtures** for the typed WS types (LESSONS: golden fixtures are
  captured real wire frames, never hand-written).
- **WASM build green** every task; `cargo clippy --workspace --all-targets -D warnings`.
- **Live verification** per branch, ending with a real paper order placed through
  the Dioxus UI and confirmed against the broker.

## Risks / follow-ups

- SP3 is the first mutating surface in the new UI; a bug places real paper orders.
  Mitigated by the branch split, the confirm step, server-authoritative
  validation, the idempotency key, and per-branch live verification.
- The client-side registry allow-list is baked in at build time, so web-ui and
  core-api deployed from different commits can disagree. Operational, not
  structural — but worth a deploy-skew note.
- Prod EKS has no ingress controller, so `/ws`, `/trading`, and `/admin` all
  inherit the existing tracked ingress gap.
- Multi-replica gateway would break the WS entirely (one Kafka consumer group,
  in-process broadcast fan-out). Not a today problem; recorded before the trading
  screen depends on the WS for order state.
- `lvc:orders` is an unbounded Redis set rebuilt with N sequential GETs on every
  subscribe, and the client re-subscribes on every reconnect. Seeding blotter
  history from `GET /orders` instead of the WS snapshot avoids making this worse.
