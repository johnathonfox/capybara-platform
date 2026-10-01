# F-14 — where the account P&L came from

**Goal:** `/dashboard` answers "how much" but never "from what". Give the
account panel realized P&L per symbol, the fees already being recorded, and
lifetime funding.

## What the backlog entry got wrong (verified 2026-09-08, in code)

The entry says `FILL`, `FEE`, `CFEE` and `JNLC` "are unreachable from the
platform today" and that this needs a new `GET /account/activities` route plus
a server-side FIFO. Three of those four are already reachable:

| Claim | Reality |
|---|---|
| no activities client | `submit/alpaca.rs:626` `list_activities`, page-token paging, RateGate-paced |
| `CFEE` unreachable | in-kind leg -> `position_adjustments` (B5-BL9); cash leg -> `account_costs` (B5-BL9a) |
| `FEE` unreachable | `TAF`/`REG`/`CAT` -> `account_costs`, ingested by `reconcile::sweep::ingest_adjustments` |
| needs a new FIFO | `leaderboard/fifo.rs` already keeps **per-instrument** lot books internally |
| `JNLC` unreachable | TRUE. Nothing anywhere touches it. |

**`FILL` activities do not need ingesting at all.** `oms_orders` already holds
every fill that moved the account, including orders this platform never placed:
migration `0015` reclassifies those as `origin = 3` and deliberately KEEPS them
because "it is broker truth: it moved the account". `leaderboard::fetch_fills`
already reads that stream plus handovers plus in-kind adjustments. Ingesting
broker `FILL` rows would create a second source of truth for facts we hold.

**The genuinely missing pieces are smaller than the entry implies:**
1. the engine reports per STRATEGY, never per instrument;
2. `account_costs::total` / `totals_by_kind` were written and have **never had a
   caller** — the fees are recorded and invisible;
3. `JNLC` funding is absent, so "all-time P&L" cannot be computed honestly;
4. no route and no panel surface.

## The one trap found while planning

Handover fills are synthetic transfer pairs at the mark. For *strategy* P&L they
are load-bearing. For *account-level per-instrument* P&L they must be excluded:
a handover realizes P&L at the mark while the broker position never closed, so
including them would inflate realized P&L for an account that flattened nothing.
Dropping the matched pair is correct rather than lossy — consume-X-at-mark plus
open-X-at-mark leaves the book equivalent, and the P&L then realizes when the
position actually closes. `FillSource::is_synthetic` exists for exactly this and
its doc says so.

## Slice 1 — per-instrument P&L + the fees we already record  ✅ DONE

- [x] `fifo::realized_pnl_by_instrument(&[Fill]) -> BTreeMap<String, Decimal>`,
      excluding synthetics. Unit tests incl. a handover pair contributing zero.
- [x] Mutation-checked instead of a proptest: the first handover test PASSED
      with the filter removed (totals telescope after a real close), so it was
      rewritten around the still-open case, which fails without it. Proptest: are unaffected by handover count.
- [x] `GET /account/pnl` on the submit router: per-instrument realized P&L,
      `account_costs` totals by kind, in-kind adjustment total.
- [x] Three-state handling mirrored from `account_panel` (Ready / Unavailable /
      Loading) — never a zero standing in for "we could not ask".
- [x] DB integration test over a seeded pool (4 seeded + 1 read-only invariant).

## Slice 2 — funding (`JNLC`)  ✅ DONE

- [x] Migration `0017_account_funding`: keyed on `broker_activity_id` (same
      re-ingestion-is-a-no-op-by-constraint shape as `account_costs`).
- [x] `JNLC` -> row. Needed its OWN walk after all: `activity_to_account_cost`
      errors on an unexpected activity type, and more importantly the funding
      bound must not be `deps.lookback` (see below).
- [x] Lifetime funding on `/account/pnl`; all-time P&L computed in the PANEL,
      where equity already lives, so the ledger read stays broker-free.
- [x] Captured the real payload with curl (one row, 30000, 2026-03-26) and used
      it verbatim. My hand-computed `ts_ns` was wrong and the test caught it.

## Slice 3 — the panel  ✅ DONE (merged into slice 1's PR: a route with no
## consumer would repeat the `account_costs` mistake this task just found)

- [x] Provenance breakdown under the existing figures; `use_resource`, never
      `use_server_future` (dioxus#2389).
- [x] rsx render tests, mutation-checked (forcing the empty branch fails two).

## A test-isolation bug I introduced and fixed

`account_costs` is account-wide BY DESIGN, so a before/after delta is not safe
under parallelism: a concurrent test's `-5` insert turned an expected `+0.21`
into `-4.79`. Fixed by documenting `--test-threads=1`, which CI already uses for
`-p core-api`, and which `leaderboard_db_it.rs` requires for the same class of
reason.

## Deliberately NOT doing

- [x] NOT BUILT, and recorded in BACKLOG rather than dropped silently:
      `GET /account/activities` as a raw paged passthrough. That is an audit
      browser, a different feature from P&L provenance, and once slices 1-2 land
      nothing in F-14 needs it. Flag to the operator rather than build silently.

## Verification (per CLAUDE.md, non-negotiable)

- [x] `cargo test --workspace` (0 failures), , `cargo clippy --workspace --all-targets -D warnings`, `cargo fmt --all --check`
- [x] Slice 1 verified against the REAL k3d trading ledger (read-only, no
      writes): 4 instruments, 2 cost buckets. `AAPL.US -0.24` and
      `SOXL.US -0.059999` recomputed BY HAND from raw `oms_orders` rows and
      matched to the last digit.
- [x] Panel opened in a real browser — locally against a seeded ledger on
      2026-09-08 (this box was stale; the verification doc section 6 already
      recorded it), and on the DEPLOYED k3d cluster against the real ledger on
      2026-09-10, zero console messages, every figure traced to the broker.
      `docs/verification/2026-09-08-f14-account-pnl.md`, follow-up section.
- [x] Slice 2 measured against the live paper account:
        after=2000-01-01T00:00:00Z -> HTTP 200 + the 30000 row
        after=now-86400s (the DEFAULT lookback) -> []
      So the windowed walk would have reported lifetime funding as zero forever.
      The design is justified by measurement, not by argument.
- [x] `ingest_funding` proven inside the LIVE reconcile sweep, on post-SDK
      code (2026-09-10): deleted the one `account_funding` row on k3d (backed
      up, operator-approved); the running sweep re-ingested it 37s later,
      identical in every column. Same doc, follow-up section.
- [x] Falsified: mutation removing the synthetic filter fails the open-position
      handover test.

# F-13 — the submitter's claim is recorded but invisible

Filed as "core-api DISCARDS the submitter's violations". Measured 2026-08-22
against a throwaway Postgres: it does not. `record_authoritative_violations`
(`core-api/src/strategy_registry/http.rs:223`) copies the submitted array to
`report->'claimed_violations'` before overwriting `violations` with core-api's
own, mirroring `backtest`/`claimed_backtest`.

The real gap: **nothing outside `http.rs` reads either `claimed_` field.** The
operator's promotion list renders `violations` and `backtest` only, so a
`StatedNeqRecomputed` the submitter itself reported is in the jsonb and on no
screen — and an unverifiable backtest renders as *no line at all* rather than
"claimed, unverified".

- [x] `strategy_detail.rs`: read `claimed_violations` / `claimed_backtest`
- [x] `strategy_detail.rs`: render them, labelled as the submitter's claim,
      suppressed when identical to the authoritative array
- [x] Unit + rsx-render tests for the above (both mutation-confirmed)
- [x] `strategy_registry_http_it.rs`: correct the comment that says the claim
      is discarded; assert `claimed_violations` holds it (mutation-confirmed)
- [x] `docs/BACKLOG.md`: close F-13 with the measured evidence
- [x] `just lint`, `just test`, WASM client build (`cargo check -p web-ui
      --target wasm32-unknown-unknown --no-default-features --features web`)
- [x] Live: core-api on a real Postgres serves the seeded promotion with both
      `violations` and `claimed_violations` over authenticated HTTP
- [x] **DONE 2026-09-03:** a real browser load of a factory detail route.
      Chrome loaded `/factory/btc-1h-mean-reversion` (real cluster data;
      `f13-demo` was only ever a local fixture) as a cold full-page load over
      an authenticated session: zero console messages, no hydration
      TypeError, and the submitter's claim rendered beside our recomputed
      verdict. This item used to read "BLOCKED, machine fault" and
      blamed an uncorrectable btrfs checksum error at logical 632509104128.
      **That diagnosis was wrong.** A full scrub of `/home` reports no errors
      found across 518.13 GiB with 0 io_errs, while `dx` still failed on a
      fresh inode; `corruption_errs` is cumulative and survives a clean scrub,
      so it never evidenced live damage. The real cause was the size of the
      linked debug binary (~287MB with DWARF inlined) tripping btrfs
      large-folio writeback — a write-side path no scrub can see. The container
      image never hit it because it builds release (27.8MB). Fixed by
      `[profile.dev] split-debuginfo = "unpacked"`: binary 287MB -> 107MB and
      `dx build --platform web` exits 0. Nothing about the machine blocks this
      check any more — it simply has not been performed yet.

      **Pointer, 2026-09-08: the cause recorded above is wrong too, and
      `split-debuginfo` did not fix it.** Re-measured with the setting
      applying (64,931 `.dwo` sidecars, binary at 108,864,632 bytes — the
      post-fix size this entry quotes as 107MB): `dx build` on `/home` still
      dies `Structure needs cleaning` (os error 117), while the same build
      with `CARGO_TARGET_DIR` on tmpfs exits 0. It is btrfs on `/home`, on a
      write-side path — not the file's size. This entry is left as written
      because it is a dated log of what was believed that day; the corrected
      record is `docs/BACKLOG.md` under `F-13`.

---

# Pre-market scanner — phase 1 (the screen)

Rank every tradable US equity by the size of its move against the previous
close, 04:00–09:30 ET, and show it. Plan:
`~/.claude/plans/snappy-dreaming-spindle.md`.

**Operator decisions:** everything unfiltered (all ~13,100 symbols, no price or
liquidity floor); rank server-side and filter client-side so thresholds change
without a redeploy; 60s cadence, pre-market window only.

## Measured live before building (2026-08-18/19, real credentials)

- SIP is entitled. IEX carries **0.65%** of pre-market volume — 3 AAPL
  pre-market bars against SIP's 320 — so a scanner on IEX ranks noise.
- **13,077** scannable symbols; a full pass is **7 requests in 7.6s**.
- Alpaca's own `/v1beta1/screener/stocks/movers` is **unusable**: frozen at
  19:59 ET and still frozen 5.6h later. We compute the ranking ourselves.

## Tasks

- [x] 1. `common::session::is_us_pre_market` — 04:00–09:30 ET, weekdays.
      Additive; the existing `UsExtendedHours` is one undifferentiated
      04:00–20:00 band and cannot express "pre-market only".
- [x] 2. `marketdata::decimal::raw_decimal` — parse a raw JSON scalar to
      `Decimal` without an f64 round trip. `money_string` now delegates to it.
- [x] 3. `services/scanner/` — new service. Loop shape copied from
      `agent-runner`'s factory scheduler; deliberately NOT inside
      `feed-handlers`, whose `RateGate` paces the backfill that keeps the live
      tape continuous.
- [x] 4. `rank.rs` — the pure core. Gap, session volume, spread; every metric
      either computed or `None`, never defaulted to zero.
- [x] 5. **`Reference`** — pick the reference close by DATE, not by assuming
      when the vendor rolls its daily bar. Before the roll, `prevDailyBar` is
      the day *before* yesterday and using it would shift every gap by a whole
      session, plausibly and silently. This is the legacy quote-card bug
      (`docs/legacy/LESSONS.md`) in a new place.
- [x] 6. `vendor.rs` — asset list, market calendar, batched snapshots. The
      calendar is load-bearing: `/v2/clock`'s `is_open` is `false` at 04:00 on
      an ordinary weekday exactly as on a holiday.
- [x] 7. `publish.rs` — ONE Redis document with a TTL, outside the `lvc:*`
      namespace the risk engine's freshness gate reads.
- [x] 8. core-api `GET /scanner/premarket` — passes the document through as a
      `RawValue` so the row schema is not redefined there. `503` when the cache
      is unreachable, `200 {"scan":null}` when there is genuinely no board.
- [x] 9. web-ui `/scanner` — `use_resource` only, client-side filters, 60s
      refresh (the first polling screen in the crate).
- [x] 10. k8s Deployment, local overlay, Tiltfile registration.
- [x] 11. `SCANNER_DATA_FEED` separate from `ALPACA_DATA_FEED`, so arming the
      scanner on SIP does not re-point feed-handlers' live equity WebSocket.
- [x] 12. Gates: fmt, clippy `-D warnings`, 1817 tests / 83 suites, and the
      **WASM client build** (which CI does not compile).
- [x] 13. Live vendor pass — `services/scanner/tests/live_scan_it.rs`,
      `#[ignore]`d. Ran 2026-08-19 02:30 ET: 13,062 symbols in 7.6s, 300
      ranked, 0 unrankable, board correctly ordered by absolute gap.

## In-window verification — DONE 2026-08-19 08:03 ET, and it found two defects

Both were invisible to 45 green unit tests, and both were on the board's top
row. This is the entry that justifies the whole "verify in the window" rule.

- [x] 14. Ran inside the window. The premise was **wrong**: Alpaca does NOT
      roll `dailyBar` at 04:00. At 08:04 ET it still read `2026-08-18`, so
      `Reference::Daily` fires all through pre-market — which is *correct*
      (that bar does hold yesterday's close), but means the expected
      `prev_daily` branch never runs here. The code was built to handle either,
      so the gaps were right the first time.
- [x] 15. **Session volume was empty for every row**, because it is not in the
      snapshot at all during pre-market — `dailyBar.v` is yesterday's FULL
      volume. "Min volume" is one of the four chosen filters, so an
      always-blank column made a quarter of the feature inert. Fixed with a
      second, small request: hourly bars since 04:00 ET, for the **ranked rows
      only** — 300 symbols is one request, 194 bars, 19KB, where 2,000 already
      paginated. `apply_session_volume` keeps the arithmetic pure and tested.
- [x] 16. **`FIXX` ranked #1 at +1690% and was pure garbage.** A symbol that
      stopped trading keeps answering snapshots with a frozen `dailyBar` and a
      frozen `latestTrade` from an unrelated date; their ratio is meaningless,
      and because it is enormous it sorts straight to the top. Not a reverse
      split — no corporate action, and no daily bar in the previous week.
      Fixed by refusing a reference bar older than 5 calendar days (a
      three-day weekend plus a holiday still passes). `unrankable` went 0 →
      331, so the exclusions are counted and visible rather than silent.

- [x] 17. **Opened it in a real browser** (headless Chrome over CDP, logged in
      with the operator's own credentials — there IS a `google-chrome-stable`
      on this machine). Everything rendered, the client-side filters really
      filtered (300 -> 4 at |gap| >= 100%, -> 2 adding volume >= 5M), and the
      60s auto-refresh advanced the board with no reload. One cosmetic defect
      only a rendered page shows: `VOL / PREV DAY` printed `8675.4238`, which
      under that header reads as a formatting bug rather than "8,675 times its
      previous full day's volume". Now rendered as a multiple with precision
      that narrows as magnitude grows — `8675×`, `28.8×`, `4.3×`, `0.02×`,
      `<0.01×`, `—`. Formatting only; the wire value keeps full precision.
- [x] 18. The TTL proved itself unprompted: at 09:39 ET, nine minutes after the
      window closed, the key had expired and the screen showed **"No current
      scan"** rather than this morning's stale board.

**Board after both fixes** (08:20 ET): MRNA +89.5% on 12.7M pre-market shares
at a 0.34% spread, TNON +119% on 12.6M, YJ +90% on 41M. 199 of 300 rows carry
volume; the rest genuinely did not trade pre-market.

## Follow-on found by activating a strategy (fixed, `d58e65d`)

- [x] 19. **A cold start replayed history through the LIVE order path.**
      `bus::Consumer` uses `auto.offset.reset = "earliest"`, so activating
      `soxl-long-only` v58 replayed ~36 hours of buckets in under a minute and
      submitted a market entry at 20:10 ET, four hours after the close. Only
      Alpaca stopped it (422: the stale bar's price made the bracket geometry
      invalid against a live `base_price`); **our own risk engine passed it**.
      The session gate was not at fault — the bar WAS in-session, the
      submission was hours late, and bar age is a different question from bar
      session. Fixed: a bucket older than 3 timeframe widths (floored at 10
      minutes) warms the indicators via `warmup::neutral_ctx` and reaches
      nothing else. Proved by A/B on identical input — consumer group seeked
      back to the start, same 147 buckets replayed, **147 skipped and 0
      orders**, where the pre-fix run produced one.
- [x] 20. `soxs-intraday-mean-reversion` has 27 submissions and its runner had
      restarted 3 times before the fix. Some of those fills are probably replay
      artifacts rather than real signals, so its P&L is suspect. Worth auditing
      before that strategy is judged on its record.
      **Audited 2026-09-10 (k3d ledger, read-only): the record is clean.** None
      of the pre-fix submissions filled — all 47 from 08-19..08-21 are
      `failed`/502 with no `broker_order_id`, and `SOXS.US` shows no fill of any
      origin in that window. All 19 fills are 09-02 or later, inside RTH, on the
      bar cadence (smallest gap between any two submissions: 4m56s — a replay
      burst would be seconds). Its P&L is real signals only.

## Deliberately NOT in this slice

- **The one-click ticket (phase 2).** A scanned symbol cannot be traded: the
  ticket's symbol field is a closed `<select>` over the registry,
  `risk::validate` rejects `UnknownInstrument`, and the registry is
  `include_str!`-compiled so adding a symbol is a rebuild. Making that work
  changes what "the only source of instrument identity" means — an operator
  decision and a `DECISIONS.md` entry, not a side effect of building a screen.
- **True relative volume.** Needs a 20-day per-symbol baseline. The shipped
  column is `vol_frac_prev_day` and is named that, not RVOL.
- **Float, and therefore low-float screening.** Alpaca does not publish it;
  it needs Massive/Polygon.
- **Reverse-split false gaps.** On an unfiltered 13k scan these will appear.
  Known, unhandled, and worth a corporate-actions cross-check later.

---

# F-3 (partial): operator-requested extended-hours orders

**Decision (operator, 2026-08-16):** equities may trade pre-market and
after-hours, but **only when the operator asks for it, per order**. Bots and
the factory never get it — the backtester cannot honestly judge a fill in a
thin book, which is the part of `F-3` that stays deferred.

**Alpaca's actual constraints** (confirmed from docs, not memory):
`extended_hours: true` requires `type: limit` with a limit price, and
`time_in_force` of `day` **or** `gtc` — anything else is rejected by the
broker. Sessions: pre-market 04:00–09:30 ET, after-hours 16:00–20:00 ET
(Alpaca also runs an overnight session 20:00–04:00).

## Tasks

- [x] 1. `OrderRequest.extended_hours: bool`, `#[serde(default)]` → false.
      Absent means regular hours, exactly as today.
- [x] 2. Risk validation (`risk/validate.rs`), all as violations so the
      rejection names its reason:
      - `extended_hours` with a non-`limit` type
      - `extended_hours` with a `time_in_force` outside {day, gtc}
      - `extended_hours` on a crypto instrument (24/7; the flag is meaningless
        and would otherwise read as though it did something)
- [x] 3. Bots may not set it. The risk engine deliberately never sees the
      caller — `strategy_id` is documented as metadata that MUST NOT influence
      risk evaluation — so this is enforced in `submit/http.rs` on the
      authenticated role: a `service` principal sending `extended_hours: true`
      is **rejected with a message**, never silently unset.
- [x] 4. `submit/order.rs`: emit `extended_hours` in the Alpaca body for
      equities when set. Crypto never carries it.
- [x] 5. Web UI order ticket: a checkbox, off by default on every order,
      shown for equities only and enabled only for a limit order.
- [x] 6. Tests: validator cases per rule above, payload mapping, and the
      service-principal rejection.
- [~] 7. **Live paper run** — PARTIAL, see below. (mandatory — order path). Place an equity limit
      order with `extended_hours: true` priced away from the market, confirm
      the broker accepts it and echoes the flag, then cancel and leave the
      account flat.

## Deliberately NOT in this slice

- **Marketability and freshness stay skipped outside RTH.** They already skip
  when `market_open` is false, and `market_open` comes from the broker clock,
  which reads closed during extended hours. Turning them on there would judge
  a thin extended-hours book with an RTH-shaped rule and produce false
  rejections. Recorded rather than changed.
- **Per-session slippage/fees, backtest fill realism, and a session field on
  the spec.** These are the bot half of `F-3` and stay open.

## Live run: what is proven, and the one gap

Proven against the paper account, 2026-08-16:

- A **service token** asking for `extended_hours` is refused `403
  {"error":"extended_hours may only be requested by an authenticated
  operator"}` through the real `/orders` path.
- An **ordinary bot order** on the same path still returns `202` — the change
  is narrow. (Placed and cancelled.)
- **Alpaca accepts the exact body the mapper builds** — `{"symbol":"AAPL",
  "type":"limit","time_in_force":"day","extended_hours":true,...}` came back
  `status=pending_new` with `extended_hours=True`. Cancelled; account flat
  (0 orders, 0 positions).

**Not proven:** an order placed by a HUMAN session travelling the whole path
(browser → web-ui → core-api → Alpaca). That hop needs an authenticated
operator session, which this session does not hold — obtaining one would mean
either the operator's own credentials or mutating the auth tables, neither of
which is mine to take. The operator can close it by placing one extended-hours
limit from the ticket at http://localhost:8080.

---

# F-7 — the protection sweep now asks the broker (`c332595`)

The sweep asked our own submission metadata "did this entry request a post-fill
stop?" — a question only the crypto shape ever answered. That produced two
failures from one cause:

- **False negative.** An equity's stop rides in its attached bracket legs, so
  `protective_stop_px` stayed NULL and the row was never a sweep candidate.
  `close_position` cancels those legs whenever the balance is reserved (always,
  for an equity), so a close that then failed left a live, unguarded position
  that nothing was looking for.
- **False positive.** Nothing ever marked a row done, so two BTC entries from
  2026-08-17 sat permanently at `not_settled: 2`. A real unprotected position
  would have read `not_settled: 3` and looked like more of the same.

## Done

- [x] `protection_state` — pure predicate, recognises protection structurally
      (live + stop-shaped + reducing side), never by our `-prot-N` key
- [x] `protection_shape` splits LEVEL from WHO-PLACES-IT; level now recorded for
      both shapes, derived server-side from the bracket's own `stop_loss` leg
- [x] `parse_position`/`position_snapshot` — a 404 is not a reserved balance
- [x] `protection_retired_at` — the missing terminal state
- [x] equity re-arm emits a plain `stop`, not crypto's `stop_limit`
- [x] migration `0016_protection_shape.sql`
- [x] 533 workspace tests, fmt, clippy `-D warnings`

## Verification state — READ THIS BEFORE CALLING IT DONE

- [x] Unit: 9 new tests across the three seams
- [ ] **Live paper, crypto** — the two ghost rows retire, sweep settles
- [x] **Live paper, EQUITY — needs 09:30 ET.** (Done 2026-08-21 — see "F-7 CLOSED" below.) Cancel the SOXL bracket leg and
      confirm the sweep re-arms it with a plain `stop`/`gtc`. **This is the only
      step that proves F-7 itself.** Everything above is the crypto half plus
      unit tests, and this platform has twice shipped a green suite over a
      broken live path. Leave the account as found.

## F-7 CLOSED 2026-08-21 — both halves verified live

- [x] Crypto/retirement half — two ghost rows retired against a real broker 404
- [x] **Equity re-arm — PASS.** Manual bracket, both legs cancelled, re-armed in
      ~40s with a plain `stop`/`gtc`. Account left flat.
- [x] Found + fixed mid-test: `status=open` hides `held` bracket legs (`4c360a5`)

Record: `docs/verification/2026-08-21-f7-equity-rearm.md`

Follow-ons, NOT done:
- [x] `stop_loss` is absent from `RequestEcho` — the audit record of a bracket
      omits the leg that constitutes its protection, and it is why pre-fix rows
      can never be backfilled. Fixed in `cb5dfd7` (`submit/db.rs`); this box
      was stale.
- [x] `"protective stop placed"` logs a `limit_price` for equity stops that have
      none (cosmetic; the body sent is correct). Fixed 2026-09-10: the line now
      reads `order_type` and `limit_price` from the body that was sent, so an
      equity stop logs `Stop` / `None`.

## Stop-loss protection fixes (#76, #79, #80, #95) — DONE 2026-09-16

From the 2026-09-16 full-codebase review. Live record:
`docs/verification/2026-09-16-protection-sweep-truth.md`.

- [x] **#76 + #95 — the sweep checks recorded stops against the broker.**
      `all_wanted` no longer filters `protective_order_id IS NULL` (the fill
      trigger's `wanted` still does). A recorded order not live at the broker is
      cleared with `clear_dead_protection` (exact-id guard, returns the new
      attempt) and re-armed; one missing from the newest-500 page is looked up
      by id first (`order_status_by_id`). A recorded stop that FILLED retires
      the row. **Proven live** (prot-0 cancelled at the broker → prot-1).
- [x] **#79 — no stop onto a close.** Sweep reads ORDERS before the position,
      so a close that fills in between reads flat and a resting one has
      reserved the quantity. Per-instrument `pg_try_advisory_xact_lock`
      (`protect::db`) taken by the sweep (never waits), the fill trigger (waits
      5s), `close_position` (waits 20s, then 503) and panic (waits 3s, then
      proceeds without it). `ExitInFlight` was tried and removed after review.
- [x] **#80 — direction check.** Opposite-side broker position retires the row.
- [x] Ghost rows: an older row is not ARMED when a newer FILLED entry exists
      for the same instrument and side (`plan::superseded`).
- [x] Unit + Postgres tests, each mutation-checked; independent code review
      addressed (blocker: unfilled newer rows superseding — fixed).
- [x] Live paper, AAPL, RTH — account AAPL flat, 0 AAPL orders.
- [x] Deferred: a FILLED recorded stop that covered only part of the entry
      now re-arms the remainder — PR #124.
- [ ] Deferred: one position/orders read per instrument per sweep pass — filed
      as #125 (not worth the lock-grouping refactor at today's scale).

## Follow-ups worked autonomously 2026-09-16 — stacked PRs, merge in order

`main` ← #119 ← #120 ← #121 ← #122 ← #123 ← #124 (each PR's base is the one
before it; retarget to `main` as each merges). k3d core-api currently runs the
#123 stack image `qty-cover-1789573182`.

- [x] **#77** SDK calls bounded by `ALPACA_HTTP_TIMEOUT_SECS` (the SDK's own
      client has no timeout and cannot be replaced) — PR #120, live smoke.
- [x] **#78 + #82** a `place_order` error is resolved by client_order_id:
      found → 202 submitted; 404 → failed (and a same-key retry RE-SENDS it,
      409 on a different body); lookup fails → pending, 502 outcome=unknown.
      web-ui stops rendering duplicates of failed/pending/rejected attempts as
      success — PR #121, proven live through a fault proxy (Alpaca accepted,
      SDK retries got 422, core-api answered 202).
- [x] **Close intent** equity protective stops send `sell_to_close` /
      `buy_to_close`; Alpaca refuses one that would open a position (measured:
      422 vs accepted-as-`sell_to_open`) — PR #122, live.
- [x] **#94** protection sums unfilled stop quantity against the position
      (1% dust tolerance) — PR #123, live (2 shares, 1-share stop → armed 1).

## F-3 slice 4, bot half — scheduled live run (set up 2026-09-15, runs 2026-09-16)

Vehicle: `soxl-long-only` **v70** = approved v42 re-versioned with ONLY
`schedule.sessions: extended`. core-api's own gate approved it (Sharpe 0.8253,
48 trades / 1095d, DD 0.61%, no violations). Activated 15:32:44 ET 2026-09-15
by `capyop` with zero SOXL exposure; the runner exited on the pointer change
(booted v58) and rebooted onto v70. **Fallback:** re-activate v58.

Why v42 and not v58 itself: v58 as extended fails the unchanged gate
(Sharpe −0.84). Of 26 approved `soxl-long-only` versions only v32, v42, v66
pass as extended; every approved SOXS version fails. v42 has the most
pre-market entries (15) and recent trades (17 in 90d), and 37/48 signal exits —
but that is still under ~10% odds of a pre-market trade on any given morning,
so the bot half may need several mornings.

Timers (user systemd, transient — a reboot or logout kills them):
- `f3-capture-20260915-ah` 15:55–20:10 ET tonight (after-hours)
- `f3-capture-20260916` 03:50–10:15 ET
- `f3-r2-20260916` 04:05 ET: operator AAPL buy 1 @ 50% of last,
  `extended_hours`, `day`; reads 04:12, 09:25, 09:29:30, 09:29:59, 09:30:30,
  09:31, 09:35; cancels via `POST /positions/AAPL.US/cancel-orders`

Evidence lands in `~/capybara-f3-capture/<ET date>/`
(`broker.ndjson`, `core-api.log`, `bot-soxl.log`, `r2.ndjson`).

Tomorrow's review:
- [x] R2: broker status of the pre-market extended `day` limit at 09:29:59 vs
      09:30:30/09:31 — `new`, `canceled` or `expired`? `extended_hours` still true?
      **`new` at every read through 09:35, `extended_hours` true, `expires_at` 20:00 ET.**
- [x] R2: at 04:12 the expiry sweep saw it and left it (`ours: 0`, operator-owned)
      **319 passes 04:10–09:34, all `expired: 1, ours: 0, canceled: 0`.**
- [ ] ~~**BLOCKED on the equity feed**~~ **UNBLOCKED 2026-09-30** — bot entry in
      pre-market routed as a marketable extended limit
      (`route_entry_to_extended_session`), and its PostFill stop placed
- [ ] `ours > 0`: the sweep cancelled a stale BOT extended order by id
      (only if one went stale)
- [ ] Re-arm after a missed exit (only if an exit missed)
- [x] (trivially — the bot never traded) Invariant at 09:30 from broker truth: SOXL flat or guarded by a
      broker-held stop, and no bot exit order resting across the open
- [x] Account left as found; record in `docs/verification/`
      → `docs/verification/2026-09-16-f3-premarket-bot-half.md`

## F-3 slice 4, bot half — second run (set up 2026-09-30)

**The blocker was stale, not real.** The 09-16 run concluded "needs SIP, not
more mornings" and read `.env` as saying SIP awaited an Algo Trader Plus
upgrade. Re-measured 2026-09-30: AAPL 04:00–08:00 ET on 09-29 gives **0 bars on
`iex`, 187 on `sip`**; both websockets authenticate; and in a live 62-second
after-hours window (19:33–19:34 ET) `iex` delivered **0** SOXL/AAPL/SPY trades
while `sip` delivered **40/16/21**. Record:
`docs/verification/2026-09-30-sip-entitlement-and-feed-switch.md`.

**Changed:** `ALPACA_DATA_FEED=sip` in the `local` overlay and in `.env`.
Applied to k3d as the rendered ConfigMap `trading-config-699hfgdm5g` with
feed-handlers and scanner repointed at it — **not** `kubectl apply -k`, which
would have reset every image to `:dev`. feed-handlers image is unchanged
(`tilt-b65a66914baebd2c`) and it now logs `wss://…/v2/sip`.

**Already proven on the cluster:** equity bars after 17:00 ET for the first
time — `SOXL.US` 19:37 ET, 73 trades, `source = 1` (`AlpacaSip`), alongside
AAPL/MSFT/SOXS/SPY. That column was 0 on every live day since 2026-08-18.

Vehicle unchanged and re-verified: `soxl-long-only` **v70** still active
(`strategy_active_versions`), spec reads
`{"evaluate":"on_bar_close","sessions":"extended","timeframe":"15m"}`.
**Fallback:** re-activate v58.

**No R2 script this time** — R2 is proven, so this run places no operator
order and is purely observational.

Timers (user systemd, transient — a reboot or logout kills them):
- tonight 2026-09-30, started by hand at 19:39 ET, `STOP_ET=20:10` — the
  after-hours tail, on the chance the 19:45 15m bucket signals
- `f3-capture-20261001` — fires 00:50 PDT = **03:50 ET**, `STOP_ET=10:15`

Evidence lands in `~/capybara-f3-capture/<ET date>/` as before.

Still to tick (unchanged — these are the three that need a fed bot):
- [ ] Bot entry routed as a marketable extended limit, PostFill stop placed
- [ ] `ours > 0`: the sweep cancelled a stale BOT extended order by id
- [ ] Re-arm after a missed exit
- [ ] Invariant at 09:30 from broker truth, **non-trivially** this time
- [ ] Account left flat; record in `docs/verification/`
