# Backlog — known defects and deferred work

Real issues found by review or live verification, deliberately **not** fixed in
the branch that found them. Each entry says what breaks, how it is reached, and
why it was deferred. Nothing here is speculative cleanup — that belongs in
`PLAN.md`.

When you fix one, delete the entry and say so in the commit.

---

## Order path — idempotency key lifecycle (SP3 Branch 4)

Background: a close's `client_order_id` is minted client-side at arm time so a
retry after an ambiguous outcome replays the *same* key and hits core-api's
`ON CONFLICT (client_order_id) DO NOTHING` dedup. Finding **B4-C1** is what
happens when that fails on a SHORT: `close::closeable_side_qty` leaves a cover
unclamped by `qty_available` and sizes from the ledger, which does not move
until the cover *fills*, so two covers each buy the full short and the position
ends up **long by the same size with no protective legs**. The risk engine does
not catch it — its only net-position rule blocks a *sell* below zero
(`risk/validate.rs`), not a *buy* above zero.

Four doors onto that finding were found and closed during Branch 4. These are
the ones left open.

### B4-BL1 — arming a different row, or the other action, discards a live key

**Reached by:** an ambiguous close on X leaves `Settled { K, key_may_be_live }`.
Pressing **Cancel orders** on that same row, or **Close** on any other row,
replaces `ActionPhase` wholesale (`services/web-ui/src/trading/action.rs`,
`arm`'s mint arm) and destroys K permanently. The next Close on X mints fresh
while the original may still be resting at the broker.

**Why deferred:** no app copy instructs it, unlike the third door which the
stale note pointed straight at. Structurally the same single-`ActionPhase`
consequence as the accepted `disarm` residual, and strictly less likely than
B4-BL2. Found by review, never observed live.

**Shape of a fix:** the phase must be able to hold at most one live key
*independently* of what is currently armed — i.e. the key's lifetime is not the
arm's lifetime. That is a real refactor, not a patch.

### B4-BL2 — no persistence: a reload or a second tab loses the key entirely

**Reached by:** an operator reloads after a 502, or opens a second tab.
`action_phase` is a plain `use_signal(ActionPhase::default)`
(`services/web-ui/src/screens/trading.rs`) with nothing like the order ticket's
`persist::save_in_flight` / `SubmitOutcome::Resumed`. K is gone; the next Close
mints fresh.

**Why deferred:** it is the likeliest door in practice — reloading after an
error is exactly what an operator does — but the fix is the order ticket's
persistence machinery ported onto the panel, which is its own slice.

### B4-BL3 — `disarm` ("Cancel") clears a live key

Explicit abandonment, so less alarming than the above, but the nearby copy
still promises key reuse. Narrowed during Branch 4, not eliminated.

### B4-BL4 — a settled ambiguous outcome and its Retry control vanish when the row leaves the table

**Reached by:** the confirm row, retry control, and settled outcome are all
filtered to a matching table row (`components/positions_panel.rs`). When the
position stops appearing in the merged rows — which is exactly what a close
that *did* land causes — the "may or may not have reached the broker" warning
disappears with it. The key is stranded, not lost, and nothing can be placed.

**Why it matters:** the warning vanishes precisely when the close probably
succeeded, which is when the operator most needs to know the fate was unknown.

### B4-BL5 — a pre-dedup terminal on a *replay* clears a flag the original ambiguity set

If a replay is answered `session_expired` / `forbidden` / `unavailable` — all
`Fate::Known`, produced by core-api *before* the dedup lookup — `settle` clears
`key_may_be_live`. A 401 on a retry is not evidence about the original send.
A proper fix needs a fourth `Fate` and a change to every mapper.

---

## Order path — display and copy (SP3 Branch 4)

### B4-BL6 — a failed ledger fetch renders as `LEDGER QTY 0`, not "unknown"

Observed live. Safe (the confirm-time re-read fails closed), but *"we couldn't
ask"* looks identical to *"you hold nothing"*, which is the exact
category-error the positions panel's three-number design exists to avoid.

### B4-BL7 — the outcome that means the guard worked is labelled "Needs attention"

`SubmitOutcome::Duplicate` maps to `ActionOutcome::Attention`, so a successful
dedup — the entire protection this branch was built for — reads as
`Needs attention (duplicate)`.

### B4-BL8 — `Attention` and `Failed` render visually identical

One `text-xs text-slate-700` cell for both; only the label prefix differs. So
"success with a note" and "failed" read the same at a glance. Blunts B4-BL7
further.

---

## Testing infrastructure

### T-BL1 — nothing renders an rsx tree in any test

Every UI safety property on the order path — confirm-row gating, the armed
snapshot being displayed rather than the live cell, no auto-dismiss, per-row
keys, `can_act` conditional render, the retry control's wiring — is
**review-verified only**. Live paper runs have driven these through a real
browser, but no automated test protects them from the next edit. This is the
single largest coverage gap in the web UI.

### T-BL2 — the SHORT path cannot be exercised on this paper account

Three live runs have now verified only **long** closes, where the broker's
`qty_available` clamp does the protective work and a second attempt 409s
*before* the dedup is consulted. The account cannot open a short (403
`40310000`) and crypto cannot be shorted at Alpaca at all. **B4-C1 is a SHORT
hazard, so it has never been exercised end to end.** Do not let a green paper
run imply otherwise.

Unresolved contradiction: `GET /v2/account` reports `shorting_enabled: true`
while short opens return 403 `40310000`. Worth resolving before trusting any
short-path conclusion.

### T-BL3 — no axum-level test for the optional close body

`CloseRequest`'s three tests exercise `serde_json::from_str`, not the
extractor. The no-`Content-Type` path (the legacy React client) is covered only
by live curl. A `TestServer`/tower harness would close this and several
neighbours.

---

## Pre-existing, unrelated to Branch 4

### P-BL1 — `api::bars` has no auth check

A `#[server]` endpoint querying the marketdata DB, publicly reachable
regardless of the auth guard.

### P-BL2 — five `#[server]` GET proxies duplicate the same forward/log/status/json block

A `forward_get_json::<T>` helper would make the error-hygiene invariant
enforceable in one place instead of five.
