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

## Admin panic screen (SP3 Branch 5)

Filed from the Task 4 review and the live paper run
(`docs/verification/2026-07-31-sp3-b5-live-paper.md`). The screen itself
shipped and verified; these are the gaps it shipped with.

### B5-BL1 — a reload or navigation mid-sweep destroys the unprotected report

**Reached by:** an operator fires the sweep and then reloads, or navigates away
from `/admin/panic` and back, before or shortly after it settles.
`PanicPhase` is a plain `use_signal(PanicPhase::default)` owned by the
`AdminPanic` route component (`services/web-ui/src/screens/admin_panic.rs`).
A remount tears that scope down and starts at `Idle`, with **nothing on screen
to say a sweep ever ran**.

**Why that is worse here than anywhere else:** this app has no other surface
that shows `unprotected`. It exists only in core-api's `admin_actions` row,
unreachable without querying the database directly. So an F5 at the wrong
moment turns "these positions may have no stop" into a blank screen — the exact
"reads as nothing happened" failure the screen's own brief bans for
`Unreadable`/`Unreachable`, reached through a different door.

**The partial mitigation is unsignposted.** If the sweep is genuinely still
running server-side, a re-fire is answered 409 and renders `AlreadyRunning`, so
a reload *during* a sweep cannot silently start a second one. But if the sweep
already finished, a re-fire is simply a brand-new sweep, and nothing tells the
operator "you just reloaded — check `admin_actions` for the last report before
firing again."

**Why deferred:** persisting a live attempt id and report is its own design
question (scope, expiry, cross-tab ownership, and how long a stale report is
still trustworthy to display). `RequireAuth` is a better home — it is the
layout wrapping every protected route and is not remounted by navigating
between them, so a `provide_context` there would survive route changes though
not a full reload. Not a patch. The code comment at the `use_signal` site
describes this accurately; it is not a hidden gap, just an open one.

### B5-BL2 — first-paint red flash before `admin_available` resolves

`AdminPanic` fails **closed**, so `None` (capabilities still loading) renders
the same red "Admin access is required … Nothing here is armed" alert as an
actual refusal. For a legitimate admin that alert is briefly wrong. The
fail-closed posture is correct and must not be relaxed — the fix is a distinct
loading state, not a change of default. **Not observed in the live run** (the
capabilities fetch resolved fast against a local core-api), so this is
review-derived and unobserved rather than disproven.

### B5-BL3 — two `GET /capabilities` per render of the screen

Confirmed at the wire during the live run: `dx serve`'s log shows
`/api/capabilities` twice, ~20 ms apart, on every mount. The screen's own
`use_resource(api::capabilities)` and `NavHeader`'s are independent. Harmless
today (a cheap authenticated read), but it is the shape that turns into a
request storm the moment either gains a restart trigger. A shared context
resolves it.

### B5-BL4 — the alert sits below the fire-button card

Render order within the report is correct (`unprotected` → `errors` →
`flattened`/`canceled`), but the whole report block sits *below* the heading,
the warning paragraph, and the phrase/fire card — roughly 480 px down in the
live run. On a short viewport the operator must scroll to reach the one thing
this screen exists to show, immediately after the most stressful click in the
application.

### B5-BL5 — five outcome variants have never been rendered in a browser

`SessionExpired`, `Forbidden`, `Unavailable`, `Unreadable` and `Unreachable`
are unit-tested at the classifier and copy level but were not displayed by any
live run. Related: `admin_panic`'s server-fn proxy has only the origin-guard
test — its 200/500/409/401/403/404 routing and the transport-`Err` branch have
no automated coverage (this matches the existing `place_order` /
`close_position` / `cancel_orders` convention, so it is a shared gap, not a
regression). See also `T-BL1`.

---

### B5-BL1a — signpost that the screen shows only *this page's* sweep

Copy only; independent of B5-BL1's persistence design, and worth doing first
because it needs no decision. The `Idle` screen says nothing about the fact
that it only ever displays a sweep fired from this page, and the in-flight
banner does not warn against navigating away while the nav links sit live
above it. A few lines each.

### B5-BL6 — retire or redirect `PanicReport::has_unprotected`; its doc still names it the screen's lead

`services/web-ui/src/admin/panic.rs` documents it as *"Whether anything may be
sitting unprotected. **This is what the screen leads with.**"* That is no
longer true — the screen leads with `sweep_banner_state`, and
`has_unprotected` is the exact API whose use produced the shipped-then-fixed
false "Clean sweep" banner. Its only remaining call sites are its own tests.

**Why it matters:** a maintainer adding a second consumer will read that doc,
use the function, and reintroduce the Critical with every test still green.
Either delete it, or rewrite the doc to say what it is *not* sufficient for.

### B5-BL7 — the Clean-sweep copy claims "fully closed" on a core-api contract web-ui neither states nor tests

`screens/admin_panic.rs`'s `Clean` banner says *"Every position this sweep
touched still has its broker-held stop, or **was fully closed**."* That is
sound today — but only because `panic_all` takes a **second** broker-truth read
after the mop-up and folds it through `apply_naked_positions`
(`core-api/src/admin/panic.rs`), which is what makes `unprotected: []` mean "no
open broker position beyond dust" rather than "every close was submitted".

Nothing on the screen and no test in web-ui records that dependency. Remove
that second read and this copy silently becomes a false safety claim. Two
smaller wrinkles ride along: the claim is true only *beyond dust* (a residual
inside `naked_residual_shortfall`'s tolerance is not named in `unprotected` and
its stops were cancelled), and it sits directly above a section stating the
opposite about the same sweep ("submission status, not proof of a fill").

### B5-BL8 — three small accuracy fixes in the panic surface

Grouped because each is one line:
- `ErrorItem`'s doc enumerates the scopes as `cancel`/`flatten`/
  `flatten_shortfall`/`panic_task`, stated as exhaustive. core-api emits a
  fifth, `broker_unreconciled`. Non-functional (scope is interpolated
  verbatim), but the list is wrong and was already wrong when the plan was
  written.
- The in-flight banner says a second click "will be refused with 409"
  unconditionally. True while the sweep runs — it is a detached task holding an
  RAII guard, so a client disconnect does not release it — but false once the
  task ends: in the response-transit window, a reload-and-re-fire starts a
  genuine second sweep. The code comment already says this correctly; only the
  rendered copy overstates.
- `confirm.rs`'s `a_near_miss_does_not_match` covers leading/trailing space and
  case folding but has no `"\n"` case — the one near-miss the live run had to
  explain from DOM behaviour. One assertion pins strictness at the function
  level so nobody re-derives it. (The explanation held: `<input type=text>`
  strips CR/LF before any handler sees the value, and `phrase_matches` is plain
  byte equality either way.)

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

---

## Strategy registry

### R-BL1 — a non-admin human session can forge a strategy approval

**The most serious open item in this file.** `POST /strategies` and
`POST /strategies/{id}/versions/{version}/promotion`
(`services/core-api/src/strategy_registry/http.rs`) sit behind `require_auth`
with **no admin gate and no role check anywhere in `strategy_registry/`** —
`AuthedUser` is never read there. `require_auth` admits *either* a service
token *or* a human session + CSRF.

So a logged-in human can POST a hand-written `{"verdict": "Pass"}` at a
strategy version and flip it to **approved**, bypassing the geometry gate, the
backtest, and `crates/promotion` entirely. `Verdict::from_report_json` parses
only the `verdict` string; the rest of the report is stored as opaque jsonb and
never validated — nothing checks that a backtest ran or that the `recomputed`
block is self-consistent.

**Blast radius today** is a misleading UI rather than a live order, because
approved status does not cause trading (see R-BL2). But a forged strategy is
indistinguishable from a legitimately gated one, and it **is ranked on the
leaderboard** — `parse_backtest` reads `report->'backtest'` from whatever jsonb
was stored, so a fabricated backtest block scores.

**It is latent only because nothing calls those routes but `agent-runner`.**
It becomes reachable the moment a UI gains a `#[server]` proxy under
`/strategies`, since such a proxy is trivially copy-pasteable to the POST
paths. SP4's spec forbids adding one; that is a convention, not a guarantee.

**Why it is not a one-liner:** `require_admin` as written would also reject
`agent-runner`'s service token, which is the legitimate caller. The fix must
admit the service principal while denying a non-admin human — a small design
question, not a mechanical change.

### R-BL2 — `approved` does not mean the strategy trades, and nothing says so

`bot-runtime` loads its spec from `STRATEGY_SPEC_PATH`
(`services/bot-runtime/src/main.rs`), never reads the registry, and that
variable has **zero occurrences in any `deploy/k8s/overlays/`**. bot-runtime is
deployed in every environment and permanently idle. The registry→execution
bridge was deferred deliberately and is recorded as out of scope in both the
registry-promotion design and CLAUDE.md's phase-3 notes.

An operator reading `status: approved` will reasonably assume the strategy is
trading. Nothing on any screen corrects that. Raised during SP4 scoping; the
strict-React-parity scope was chosen deliberately, so this is filed rather than
designed around. The cheap fix is copy — an explicit "approved ≠ deployed;
deployment is a manual values-file step" line on the detail screen. The real
fix is the bridge, which is its own feature.

### R-BL3 — the `Retired` status is unreachable

`StrategyStatus::Retired` parses in the `?status=` filter and renders as a tab,
but **no code path sets it** — `Verdict::to_status` maps only Pass→Approved and
Fail→Rejected. The tab is empty by construction. Ported anyway under SP4's
strict-parity scope; either add a retire transition or drop the tab.

## Strategy factory UI (SP4)

### F-BL1 — the factory status tabs have no ARIA tab semantics

`/factory`'s status filter (`services/web-ui/src/screens/factory.rs`) is four
plain `button` elements with visual active/inactive styling only — no
`role="tablist"` on the container, no `role="tab"`/`aria-selected` on each
button, and no roving-tabindex/arrow-key navigation between them. The React
reference's MUI `Tabs`/`Tab` components provide all of this for free; the
Dioxus port does not.

**Reachable today, not hypothetical:** every operator using a screen reader
hits this the moment they land on `/factory` — the four buttons announce as
plain buttons in document order, with no indication they form a single
tab group or which one is currently selected.

**Operable, not broken:** each tab is a real, focusable `button` in the
normal Tab order, individually activatable with Enter/Space. What's missing
is the *semantic grouping and state*, not basic keyboard operability.

**Why deferred:** flagged during SP4 Task 3 review rather than fixed inline.
The crate already has an established `role` vocabulary (`role="status"` /
`role="alert"` appear throughout `screens/trading.rs`, `components/mod.rs`,
and this same file's own failure banner), so the fix is applying an existing
pattern, not inventing a new accessibility category from scratch — filed
specifically so "no prior pattern in this crate" isn't reused as a reason to
skip it again on `/factory/:id` (Task 4) or any later screen.

**Shape of a fix:** wrap the tab buttons in a `div { role: "tablist",
aria-label: "strategy status filter" }`; give each `button` `role: "tab"` and
`aria-selected: "{status() == s}"`; add roving `tabindex` (0 on the selected
tab, -1 on the rest) plus a keydown handler for Left/Right/Home/End, matching
the standard ARIA Authoring Practices tabs pattern MUI's `Tabs` already
implements.

### F-BL2 — only the newest version of a strategy is ever visible

`/factory/:id` fetches every version of an id and renders exactly one of them.
`screens/strategy_detail.rs`'s `SpecPanel` reads `versions.first()`; older
versions are fetched, held in memory, and never shown. The promotion history
below it lists attempts across *all* versions but **no entry says which version
it belongs to** — `PromotionEntry` renders verdict, timestamp, backtest line and
violations, and drops `promotion.version` on the floor.

**Reachable today, and it was staged during live verification**
(`docs/verification/2026-07-31-sp4-factory.md`): a strategy with three approved
versions lists three rows on `/factory`, all three linking to the same detail
page, which then shows one spec and two promotions with nothing tying either
promotion to a version. An operator asking "what did v2 look like, and which of
these two Passes was v2's?" cannot answer it from this UI.

**This is inherited, not introduced.** `web/src/screens/StrategyDetail.tsx:81`
(`web/` deleted in SP5 — last state at commit `be6220a`) did `const latest =
versions[0]` and its `PromotionEntry` omitted the version identically. The
Dioxus screen is a faithful port under SP4's strict-parity scope, so fixing
it here would have been a deliberate parity break — filed instead.

**Why it is not cosmetic:** the registry is versioned precisely because a
re-register does not overwrite (`migrations/0005_strategy_registry.sql`,
`PRIMARY KEY (id, version)`), and promotion rows are keyed to a specific
`(id, version)`. The one screen that exists to explain a strategy's history
discards the axis that history is recorded along.

**Shape of a fix:** show `version` on each promotion entry (the field is already
on `PromotionRow` and already deserialized), and add a version selector to the
spec panel defaulting to the newest — `versions` is already in hand, so neither
needs a new fetch.

### F-BL3 — an unknown id claims "No promotion attempts yet."

`/factory/does-not-exist` renders the Spec panel's amber "No such strategy, or
it could not be loaded." and, directly beneath it, the Promotion history panel's
plain "No promotion attempts yet." The second line is a confident, specific
claim about the history of something the line above just said does not exist,
and its "yet" implies it does.

**Not the B4-BL6 shape, and not a lie** — this is *not* "we couldn't ask"
rendering as "there is nothing". core-api was asked and truthfully answered
`[]`: `GET /strategies/{id}/promotions` returns an empty list for an unknown id
by design (`strategy_registry/http.rs::list_promotions`, whose doc says so), and
`api::strategy_promotions` deliberately does not treat that as an error. The
defect is only in the **copy**, which reads as though the strategy exists.

**Why the port and the reference differ here:** React collapses both fetches
into one `Promise.all().catch()`, so an unknown id there shows a single error
and neither panel. The Dioxus screen's independent fetches are the better
design — they are what let a *promotions* failure stay distinct from a
*strategy* failure, which was observed working during live verification — and
this is the one place that independence surfaces an awkward pairing.

**Shape of a fix:** when the strategy resource resolved to `Err`, render the
promotion panel's empty state as something that does not presuppose existence
(or suppress the panel body entirely) rather than reusing the
never-promoted-yet copy.

### F-BL4 — `/factory/:id` renders two contradictory "Dashboard" links

Found by the whole-branch review; **neither per-task review could see it**,
because Task 3 reviewed the list, Task 4 the detail, and `NavHeader` predates
both.

`services/web-ui/src/screens/factory.rs` drops React's in-page nav entirely and
relies on `NavHeader`. `services/web-ui/src/screens/strategy_detail.rs` keeps
React's in-page links **on top of** `NavHeader`. So the detail screen renders
`NavHeader`'s "Dashboard" → `Route::Dashboard` (`/dashboard`) and, a few pixels
below, its own "Dashboard" → `Route::Leaderboard` (`/`). Two identical labels,
two different destinations, one viewport.

**Shape of a fix:** align the detail screen's in-page nav with the list's
`NavHeader`-only port. Cosmetic, but it is the kind of thing that makes an
operator distrust the rest of the screen.

### F-BL5 — label each promotion entry with its version, and reconcile the badge/chip status contradiction

**Sharpens F-BL2, and the first half should have shipped.** F-BL2 bundles a
genuine feature (a version selector for the spec panel — correctly deferred)
with a change that is purely **additive**: `PromotionRow.version` is already
deserialized (`services/web-ui/src/factory/types.rs`) and then dropped on the
floor when the entry renders (`screens/strategy_detail.rs`). Stamping it onto
each promotion entry adds a field React omits rather than changing anything
React shows, so it is not a parity break in any meaningful sense — and an
operator looking at two `Pass` entries with no way to tell which version each
belongs to is reading a screen that is quietly wrong about the one axis the
registry is versioned along.

**The sharper instance F-BL2 misses:** `list_by_status` is per-`(id, version)`
while the detail chip is `versions.first()`. So a strategy at v3 Rejected /
v2 Approved makes `/factory?status=approved` show a row badged **Approved**
that links to a page chipped **Rejected**, with no version displayed anywhere
to explain the contradiction. `spec_version=0.2` in the headline actively
invites misreading it as the strategy's version.

### F-BL6 — three small consistency items in the SP4 surface

Grouped; each is small:
- **Status chips are capitalized** (`status_label(...)` → `Approved`) where
  React renders the raw wire value (`approved`). Harmless, arguably better —
  but this branch disclosed and test-pinned the raw-JSON alphabetization, which
  is equally cosmetic, and left this one silent in both code and docs. Match
  the standard: disclose or revert.
- **Two error-hygiene conventions across three sibling proxies added in one
  commit** — `strategies` and `strategy` surface core-api's status code into a
  browser-visible message; `strategy_promotions` returns an opaque string. Both
  have precedent, but choosing both inside one task makes P-BL2's proposed
  `forward_get_json` helper harder to land, and the guard tests assert message
  text, so those strings are now load-bearing.
- **Contradictory id-charset assumptions.** `factory.rs` says strategy ids have
  "no charset guarantee at this boundary"; `api.rs` applies the
  instrument-registry predicate to them. The real guarantee —
  `^[a-z0-9][a-z0-9-]{2,63}$`, enforced at `POST /strategies` by
  `contracts::spec::parse_any` — is written down in neither, only in the
  verification record. `is_registry_shaped` is a strict superset today, so
  nothing misfires; if a future spec version relaxes the id charset (signal ids
  already permit `_`), the list would link to a detail screen answering "No
  such strategy" for a strategy that exists — the B4-BL6 shape, at the id seam.
  Cite the schema pattern in `is_registry_shaped`'s doc and pin subset-hood
  with a test.
