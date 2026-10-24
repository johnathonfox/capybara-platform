# F-44 D: the scout ranks swing setups, not top movers — design

**Status:** design 2026-10-23, synthesized from a three-design panel judged on
two lenses (repo rules; the operator's outcome). Nothing is built yet.
**Prompted by:** PLAN `F-44`'s last open box (operator 2026-10-20, "do both"):
"idea-scout: rank swing setups rather than top movers, and leave out
corporate-action repricings, non-shortable names as shorts and sub-$5
frenzies (with #235). Separate PR."
**Decides:** a second scan funnel behind a switch, its rules and sources, how
it is judged before the paper host's morning scan uses it, and the slices.
**Does not decide:** whether the scan's direction hint binds from day one
(open decision 1); it changes no prompt, no gate rule, no order path.

## Why

The committee approved 0 of 120 ideas before the manager was recalibrated
(`docs/verification/2026-10-20-idea-committee-census.md`). Half the cause was
the manager's default; the other half is what the scout hands it: the
session's biggest movers (median one-day move 22.8%, 33 of 69 under $5, no
direction hint). The manager's decline reasons over 118 theses were extended
or chasing (51), poor reward to risk at the price (50), illiquid, frenzy or
penny (33), not shortable (32), and corporate actions (16). The manager fix
shipped on 2026-10-22 and approves ideas the operator picks (3 of 4 live).
The scan's own candidates are still the census's population.

## The shape

A second funnel, `swing_v1`, beside today's, selected by
`IDEA_SCAN_FUNNEL=movers|swing`.

- **Code default and base stay `movers`.** The paper host flips with one
  devbox line, in its own PR, after the dry-run record exists. Rollback is
  that line, or at once
  `kubectl -n trading set env deploy/idea-scout IDEA_SCAN_FUNNEL=movers`.
- **`movers` is today's funnel, untouched,** and a new byte-for-byte snapshot
  test pins its `CandidatesReq` (the existing flow test pins counts and
  order, not the candidate set).
- Both funnels record `rank_facts.funnel` (`movers_v1` / `swing_v1`), and the
  scout board gains `funnel`, so any day's ideas are attributable after a
  flip.
- The candidate's wire shape is unchanged: core-api's `CandidateIn` is
  `deny_unknown_fields`, so everything new rides in `rank_facts` and in the
  existing `direction_hint`. core-api, the gate, the prompts and the order
  path are untouched.
- The scan stays deterministic and calls no model (principle 1). Ties break
  on dollar volume, then symbol. A shuffled-input test holds it.

## Stage 1: the whole market, cheaply

Inputs, per scan:
- Massive grouped daily bars for the session and the one before (today's two
  calls; adjusted, no OTC; fail closed, retried next tick, as today).
- **One** Alpaca trading call, `GET /v2/assets?status=active&asset_class=us_equity`,
  through the existing `AssetListSource`. `ListedAsset` gains `shortable`,
  `easy_to_borrow` and `name` additively (the SDK's `Asset` carries them).
  This replaces a per-symbol asset read. Fails open:
  `degraded::asset_list_unavailable`, and then no short is admitted that scan.
- **One** Redis `HMGET facts:universe` (#226's hash, `REDIS_URL` already in
  idea-scout's environment), for the rows that survive the bar rules. Fails
  open: `degraded::universe_facts_unavailable`, facts recorded as null. An
  absent symbol or field is kept, never dropped (Massive and Alpaca spell
  some class shares differently; a spelling must not cost a name).

No movers call in swing mode.

Rules, in order; the first failure is the drop reason (new reasons marked *):

| Rule | Threshold (env, default) | Drop reason |
|---|---|---|
| equity-symbol grammar | — | `not_equity_symbol` |
| held | — | `held` |
| close below floor | `IDEA_SWING_MIN_PRICE=5` | `price_below_floor` |
| no previous close | — | `no_previous_close` |
| one-day move too large | `IDEA_SWING_MAX_ABS_CHANGE_PCT=12` | `move_too_extended`* |
| session dollar volume too small | `IDEA_SWING_MIN_DOLLAR_VOLUME=20000000` | `dollar_volume_below_floor`* |
| absent from the asset list, or not tradable | (list answered) | `not_tradable_at_broker`* |
| cap tier excluded | `IDEA_SWING_EXCLUDED_CAP_TIERS=nano,micro` | `cap_tier_excluded`* |
| security type not allowed | `IDEA_SWING_ASSET_CLASSES=CS,ADRC,ETF` | `asset_class_excluded`* |
| blank-check company | `IDEA_SWING_EXCLUDE_SIC=6770` | `blank_check`* |

The facts rules apply only where the field is present.

Then the survivors are sorted by session dollar volume (close × volume),
descending, then symbol. The top `IDEA_SWING_SHORTLIST=500` are kept (300
until the dry run's registered loosening, step 1); the rest drop as
`below_shortlist`. Config validation holds
`IDEA_SCAN_TOP_N ≤ SHORTLIST ≤ 500`, so stage 2's bar request stays within
four pages.

Dollar volume is the key because it reproduces from the grouped bars alone
and it selects the liquid pool the committee approved on (NVDA, INTC, TSLA,
ASML in the replay). It orders the shortlist; the setups below select.

## Stage 2: setups on 80 daily bars

**Bars.** Two new additive trait methods, both with an `until` session:
- `MultiDailyBarSource::daily_bars_many(symbols, limit, until)`, on Alpaca's
  multi-symbol bars (the SDK pages at 10,000 bars, so 300 symbols × 80 bars
  is about 3 requests in one pacer slot). Split-adjusted, `end` = `until`'s
  23:59 New York.
- `DailyBarSource::daily_bars_until(symbol, limit, until)`, with a default
  body, for the movers path and Massive (`to`).

Live, `until` is the session, so nothing changes. In the dry run it is what
makes a past session exact: `daily_bars` today sets only `start`
(`context-sources/src/alpaca.rs:146`), so a replay without it would screen
past sessions on bars through today.

`IDEA_SWING_BENCHMARK=SPY` is one more symbol in the same call, for relative
strength. A whole-call failure is a `ScanError` (retried next tick, at most 3
attempts), never a zero-candidate post; a symbol missing from the response
drops as `bars_unavailable`.

**Per-symbol filters**, in order:

| Rule | Threshold (env, default) | Drop reason |
|---|---|---|
| fewer than 55 bars | — | `insufficient_history` |
| mean volume of the last 20 below floor | `IDEA_SWING_MIN_AVG_VOLUME_20D=1000000` | `avg_volume_below_floor` |
| ATR(14) % of price too high | `IDEA_SWING_MAX_ATR_PCT=10` | `too_volatile`* |
| one-day move over N ATRs | `IDEA_SWING_MAX_MOVE_ATR=3` | `move_too_extended_atr`* |
| 20-session run too large | `IDEA_SWING_MAX_RUN_20D_PCT=50` | `run_too_extended`* |
| volume frenzy | `IDEA_SWING_MAX_VOLUME_RATIO_20=5` | `volume_frenzy`* |
| pinned after a gap: a gap of `IDEA_SWING_PIN_GAP_PCT=15` within 30 bars, then at least `IDEA_SWING_PIN_MIN_SESSIONS=3` sessions each with range ≤ `IDEA_SWING_PIN_RANGE_PCT=1.5`% and closes within 2% | | `pinned_after_gap`* |
| corporate action in the window (below) | | `corporate_action`* / `pending_corporate_action`* |

`pinned_after_gap` is the only rule that catches an announced, not-yet-effective
cash takeover (SLN, PTC, OPCH, PCRX, BMBL: half the candidate manager's
`no_trade`s in the replay): the corporate-actions feed lists a merger only
when it is processed. Slice 0's captures confirm it: no merger of any kind is
listed ahead, and none of the five has one.

**Corporate actions.** One query per scan, on the SDK's typed
`CorporateActionsClient` (data host, `/v1/corporate-actions`). It is not a
hand-rolled wrapper.
- Types: reverse_split, forward_split, unit_split, stock_dividend, spin_off,
  cash_merger, stock_merger, stock_and_cash_merger, redemption,
  worthless_removal.
- The endpoint selects by processing date, and processing can lag the
  action's own date by up to 22 days and lead it by one (slice 0's captures).
  So the query window is the action-date window widened by 7 days before it
  and 30 days after it; limit 1000; at most 10 pages. Six weeks of the whole
  market was one page of 249 actions.
- The affected symbols are every symbol the action names except an
  acquirer: `symbol`, `source_symbol`, `new_symbol`, `old_symbol`,
  `alternate_symbol` and `acquiree_symbol`. The SDK's reverse-split model
  drops the wire's `new_symbol`, so a reverse split that renames is named
  by its old ticker only. Of 23 captured, 22 were OTC renames to a `D`
  suffix; one, VTAK to VJET, was listed, and Alpaca lists no name change for
  it (slice 1's review). Until the SDK's model carries `new_symbol`, a listed
  renaming reverse split escapes `corporate_action` under its new ticker.
  VJET itself sits under the $5 floor; the record names any such case the
  dry run meets.
- An action counts when its own date falls in the windows below. The date
  is the one the SDK's model carries for that type:
  - `ex_date` for forward and reverse splits, spin-offs and stock dividends;
  - `effective_date` for unit splits and the three mergers;
  - `payable_date`, else `process_date`, for redemptions;
  - `process_date` for worthless removals (it has no other date).

  The windows are `[session − IDEA_SWING_CA_LOOKBACK_DAYS=30, session]`
  (`corporate_action`) or `(session, session + IDEA_SWING_CA_LOOKAHEAD_DAYS=20]`
  (`pending_corporate_action`).
- A merger whose acquirer is its own acquiree (a fund reorganization) does
  not count (operator, 2026-10-23; open decision 4).
- Fails open: `degraded::corporate_actions_unavailable`; the bar rules still
  run.
- The mapping is a pure function, golden-tested on captured frames, never
  hand-written ones. Slice 0 captured them in
  `crates/context-sources/tests/fixtures/alpaca/corporate_actions_*_2026-10-23.json`
  (provenance in that folder's `PROVENANCE.md`). They hold CTVA's spin-off,
  the 2026-10-19 reverse splits and a page of announced actions. No
  redemption was processed in 2026 up to the capture, so that type has no
  frame; its rule is the date choice above.

**Setups.** Pure functions in `setups.rs` over oldest-first bars. Each
returns `Option<Setup { name, direction, level, level_kind, entry_zone,
invalidation, target_ref, geometry_rr, score, evidence }>`. Three families,
each with a mirrored short:

| Setup | Long when | Level / invalidation / target |
|---|---|---|
| `trend_pullback` (`rally_to_resistance` short) | SMA20 > SMA50, SMA50 rising over 10 bars, close ≥ SMA50, close within −1.5…+0.5 ATR of SMA20, the 20-bar high within 15 bars and ≥ 1 ATR above, RSI(14) ≥ 35, volume ratio ≤ 1.5 | SMA20 / min(L5, SMA50) − 0.25 ATR / H20 |
| `base_break` (`base_breakdown` short) | a 20-bar base no taller than 6 ATR, close above its high by at most min(1 ATR, 5%), close ≥ SMA50, volume ratio ≥ 1.5 | base high / base high − 1 ATR / base high + max(base height, 2 ATR) |
| `climax_reversal` (`climax_top` short) | SMA50 rising and 60-bar return > 0, close ≥ 0.95 × SMA50, 3+ ATR below the 20-bar high, RSI ≤ 30 or Bollinger position ≤ −1, a bar in the last 3 with volume ratio ≥ 1.5 against the trend, and a reversal bar | L3 / min(L3 − 0.25 ATR, close − 0.5 ATR) / SMA20 |

Every setup passes the manager's and the gate's own limits before it may
become a candidate, each with its own reason:
- The level is within `IDEA_SWING_LEVEL_MAX_DIST_PCT=5`% of the close
  (`level_too_far`*). That is the manager's "entry zone within 5%".
- `geometry_rr` = |target − close| / |close − invalidation| ≥
  `IDEA_SWING_MIN_GEOMETRY_RR=1.5` (`geometry_rr_below_floor`*). That is the
  gate's reward-to-risk floor.
- The stop sits at least 0.5 ATR away (`stop_too_tight`*). That is the
  gate's NoiseStop and the risk manager's commonest rejection: 48 of its 52
  in the replay weighed the stop against ATR.

A short variant is admitted only when the asset list says
`shortable == Some(true)`; unknown or false discards it. A symbol left with
no setup drops as `short_not_shortable`* if only a short fired, else
`no_setup`*. `IDEA_SWING_SETUPS` arms the list and fixes the tie order.

The pattern-internal constants (the 0.25 and 0.5 ATR offsets, 15 bars, the
RSI bands) are named constants in `setups.rs`, versioned as `swing_v1`, as
v1's composite weights are in `screener.rs`; a change to them is `swing_v2`,
judged the same way. The thresholds in the tables above are env knobs. This
gets a DECISIONS line, since CLAUDE.md says "no config constants in code":
algorithm-defining constants are versioned, operating thresholds are
configured.

**Score** (a sort key, not a forecast). There are six terms, each clipped to
[0, 1], and `rank_score` = their sum × 100 / 6:
- reward to risk: min(geometry_rr, 3) / 3;
- level distance: 1 − distance% / 5;
- trend strength: min(|SMA20 − SMA50| / ATR, 3) / 3; for a climax, the flush
  depth / 6;
- volume: min(ratio, 3) / 3 for breaks and climaxes, 1 − min(ratio, 1.5) / 1.5
  for pullbacks;
- relative strength: 20-session return against SPY's, signed for the side,
  scaled over ±10 points. SPY missing makes it 0.5 and marks
  `degraded::benchmark_unavailable`;
- liquidity: a dollar-volume tier (< $100M 0.25, < $500M 0.5, < $2B 0.75,
  else 1).

v1's composite is still computed and recorded as `legacy_composite`; the
mover bonus does not exist in swing mode.

## The walk to five, and the candidate

The walk keeps today's order until `IDEA_SCAN_TOP_N=5` survive:
- **Spread:** in swing mode it is applied only when the quote is stamped
  inside 09:30–16:00 ET on a session day. At the 08:30 scan the quote is a
  premarket one, and LESSONS says to skip marketability checks when the
  market is closed; the dollar-volume floor stands for liquidity. `spread_bps`
  and the quote time are recorded either way.
- **Earnings blackout** and **news:** unchanged.
- **Per-setup quota:** `IDEA_SWING_MAX_PER_SETUP=3` per family (pullback,
  breakout, climax; `setup_quota_full`*), so one family cannot fill the day.
  It was 2 until the dry run's registered loosening, step 2: at 2, yield
  failed (`docs/verification/2026-10-24-f44d-scan-dryrun.md`).

`direction_hint` follows `IDEA_SWING_HINT=setup|structural|off`:
- `setup` (the default): the setup's side.
- `structural`: long only on a non-shortable name (SB-2's stance), else none.
- `off`: no hint.

A hint binds. `DirectionHintMismatch` is a gate violation (`trade-idea`
`lib.rs:165`), so an idea the committee takes against the hint fails. That
is why the hint has a values-only way down (open decision 1).

`rank_facts` grows additively. The model never reads it; the idea page shows
it:
- `funnel`, `setup{…}`, `setups_matched`, `structure{sma20, sma50,
  sma50_slope_10, atr14, atr_pct, h20, l20, ret20, ret60, rs20_vs_spy}`;
- `facts{asset_class, cap_tier, market_cap_usd, sic_code, adv20, as_of}` or
  null, `shortable`, `easy_to_borrow`, `corporate_actions[]` or null;
- `exclusions_checked`, `dollar_volume`, `run_20d_pct`, `legacy_composite`,
  `spread_applied`, `quote_at`;
- a note: "a deterministic sort key, not a forecast; every level is a
  reference the gate recomputes".

The new drop reasons and degraded markers become constants in
`contracts::idea_ops` (additive). Every degraded one goes into
`degraded::ALL`, which is what makes the status page show it as a marker
rather than a drop. The idea page's rank rows gain Funnel and Setup.

**Vendor calls, swing scan:**
- Massive: 2.
- Alpaca trading: 1 (the asset list).
- Alpaca data: about 3 bar pages, 1–2 corporate-action pages, 1 snapshots
  call and at most 15 news calls.
- Finnhub: 1. Redis: 1.

That is about 25 calls, under a minute. The movers funnel stays at today's
~60.

## Judged before the morning scan uses it

The manager change was judged by a replay of stored runs before it went
live. This change gets the same discipline, without a model.

**The tool.** `idea_scan_dryrun` is a second binary in idea-scout's image
(ci.yml `bins:`, as agent-runner's `idea_replay` is).
- Its own config loader reads the scan sources only: never
  `BOT_SERVICE_TOKEN`, `CORE_API_URL` or FRED.
- It runs both funnels on every session from 2026-10-02 to the latest
  completed one, with `until` = that session, and prints JSON lines.
- It has `--twice` for a determinism check and `--explain SESSION:SYMBOL`
  for a per-symbol trace (the drops ledger keeps `(symbol, reason)` pairs
  behind the counts it posts).
- A `compare` subcommand joins its output with the stored ideas (the
  `ideas-census` read, committed to main from the `paper-run` branch) and
  prints the tables below. It needs no vendor and no database, so idea-scout
  gains no Postgres dependency.

It runs on the paper host through a new `# paper-run-image: idea-scout`
harness mode:
- the deployed idea-scout image and its ConfigMaps;
- exactly `MASSIVE_API_KEY`, `FINNHUB_API_KEY`, `IDEA_ALPACA_KEY_ID` and
  `IDEA_ALPACA_SECRET_KEY`;
- no core-api token, no database password, no service-account token, no
  flat check;
- the harness's 1500 s deadline.

The asset list and the facts hash are today's, not each session's; the
record says so.

**Pre-registered criteria**, written into the scenario's header before the
run.

- **G0, faithfulness (gated).** The movers funnel reproduces the stored
  posted set on ≥ 10 of the 12 sessions that posted. Every difference is a
  held, cooldown, spread or news drop (the four a replay cannot see) and is
  named. This proves the machinery before any swing number is read.
- **G1, structural (gated, all must hold):**
  - 0 swing candidates under $5;
  - 0 short hints where `shortable` is not `Some(true)`;
  - 0 candidates with a corporate action in the window when the feed
    answered;
  - every candidate carries a setup and meets its limits: geometry_rr ≥ 1.5,
    level within 5%, stop ≥ 0.5 ATR;
  - `--twice` is byte-identical.
- **G2, exclusion recall (gated).** Over the 70 stored scan candidates,
  classified by the census's keywords: corporate action ≥ 90%;
  not-shortable-as-short 100%; illiquid, penny or frenzy ≥ 80%; extended or
  chasing ≥ 70%. Named cases are printed:
  - CTVA;
  - the 10-19 reverse splits (AMTD, CAPS, FRGT, GP, INNI, OBAI);
  - SDEV, VEEA, NXL;
  - SLN, PTC, OPCH, PCRX, BMBL. Which rule catches these is itself a
    finding.
- **G3, the pool (gated, at least 4 of 5):**
  - median one-day move ≤ 6% (census 22.8%);
  - median price ≥ $10;
  - every candidate's dollar volume ≥ $20M;
  - symbol overlap with the old posted set ≤ 10%;
  - distinct symbols ≥ 60% of all candidates.

  **Yield** is gated with it: ≥ 3 candidates on ≥ 10 of 12 sessions, ≥ 1 on
  every session, 5 on ≥ 6. If yield fails, the funnel is loosened in this
  order only, re-run each time, with each move named in the record:
  `IDEA_SWING_SHORTLIST` 300 → 500, `IDEA_SWING_MAX_PER_SETUP` 2 → 3,
  base_break's volume ratio 1.5 → 1.3, `IDEA_SWING_MIN_DOLLAR_VOLUME`
  $20M → $10M.
- **G4, hindsight (reported, never gated).** From grouped bars over the next
  5 sessions: the first touch of +1.5 ATR against −1.0 ATR from the session
  close, both in one session counting as the stop. Shown per setup and side,
  old candidates scored both ways, with the ±13% binomial band stated. At
  N ≈ 60 it cannot separate a rule from noise; v1's backtest found its
  composite had no forward power. It is there to catch a systematically
  wrong side, not to tune.

Also recorded: vendor calls (≤ 90 per session), seconds per session (≤ 60)
and peak memory.

Record: `docs/verification/<date>-f44d-scan-dryrun.md`, both funnels' top 5
per session side by side. The go-live PR may be opened only when G0–G3 pass.

**Run, 2026-10-24** (`docs/verification/2026-10-24-f44d-scan-dryrun.md`):
- G0 failed, 2 of 12.
  - On 6 misses a posted name sits below the replay's 15-deep walk, likely
    because of live drops it cannot see (spread or held).
  - On 4 the inputs differ, so a deeper walk reproduces at most 8. The
    rebuilt movers differ on 2 sessions; the others are PSKY and SKYD.
  - The rebuilt movers agree on 72 of 74 scheduled-post flags.
- G1 and G2 passed.
- G3 passed after the registered loosening's step 2.
- Go-live is not allowed until G0 is resolved, which is the operator's call.

**Operator decision, 2026-10-24** ("option 2, breakout setups only"):
- G0 is overridden: no replay fix reaches the registered 10 of 12, and G1 to
  G3 passed with all six setups. The live gate below decides instead.
  DECISIONS 21's addendum records the override.
- Only the breakout family goes live (`IDEA_SWING_SETUPS=base_break,
  base_breakdown`). The pullback family hit its target first on 0 of 32, and
  the climax family stays off with it.
- With one family armed, the default `IDEA_SWING_MAX_PER_SETUP` (3) caps a
  scan at 3, and G3's yield clause "5 on ≥ 6 sessions" cannot pass (0 of
  12). The devbox sets it to 5. Replayed, breakout only at 5 passes G1–G3
  (5 on 8 of 12), so only G0 is overridden. The live gate's "no 0-candidate
  day" still applies.
- Unchanged from this spec: the hint binds at `setup`, ETFs stay in, and the
  corporate-action lookahead stays at 20 days.

**Live gate.** Five trading days on devbox with `IDEA_SCAN_FUNNEL=swing`,
and LLM spend inside the existing $5 daily cap (about 25 runs). Each must
hold:
- ≥ 40% of scan ideas approved by the risk manager and passing the gate
  (baselines: 0% live before F-44; 19 of 74, 26%, under the replayed
  manager; 3 of 4 ad hoc live);
- 0 `no_trade`s naming a corporate action, a penny or frenzy, or
  non-shortability;
- 0 `ShortNotShortable` violations on scan ideas;
- `DirectionHintMismatch` on ≤ 20% of scan runs, or the hint steps down
  to `structural` by a values line;
- no scan day with 0 candidates for a funnel reason.

Record: `docs/verification/<date>-f44d-scan-live.md`. Only then does PLAN
F-44's last box close.

## Slices

0. **Probes, no code** (curl mode, read-only). A `ca-types` scenario captures
   `/v1/corporate-actions` for every non-dividend type, process dates
   2026-09-15 to 2026-10-23, plus one multi-symbol bars body with `end` set.
   `ideas-census.sh` is committed to main from the `paper-run` branch.
   Fixtures go under `PROVENANCE`.
1. **Sources and vocabulary, no behaviour change.**
   - `daily_bars_until` and `daily_bars_many(…, until)`; `ListedAsset`'s
     additive fields; `CorporateActionsSource` on the SDK client, with a
     golden mapping test.
   - The `idea_ops` constants and `degraded::ALL`.
   - The drops ledger with its per-symbol trace.
   - The movers `CandidatesReq` snapshot test, which is the equality oracle
     for everything after it.
2. **The swing funnel behind `IDEA_SCAN_FUNNEL`, default `movers`.**
   - `facts.rs` (redis); `setups.rs`, with a unit test and a one-step
     mutation per setup; the new filters.
   - Config and validation; `rank_facts`, the hint and the board's `funnel`;
     the idea page's two rows.
   - The movers snapshot stays green. Its files are never edited: movers'
     one intended change, `rank_facts.funnel = "movers_v1"`, is checked as
     exactly that key added to each committed candidate, and anything else
     that differs fails.
3. **Evidence.** `idea_scan_dryrun` and `compare`; the harness's idea-scout
   mode; scenario `f44d-scan-dryrun.sh` with G0–G4 in its header; the run;
   the record. A threshold commit follows only if G3's loosening order was
   used.
4. **Go-live.** The devbox line `IDEA_SCAN_FUNNEL=swing`, with a comment
   naming the record. `docs/runbooks/trade-ideas.md` covers both funnels, the
   hint, the reasons and the flip back. A DECISIONS 21 addendum records that
   a funnel version is judged by a dry run before a values flip, and that
   its algorithm constants are versioned. After five sessions: the live
   record, the PLAN box, and a #235 comment (taken: the facts hash as
   structured inputs; deferred: boards, #232, #233, #234).
5. **Optional, its own decision.** One brief-header line from
   `rank_facts.setup` for the committee, judged by `idea_replay` first.

Each slice is its own PR. 1 and 2 change nothing on the paper host, since
the default is `movers`.

## Rejected, and why

- **Re-weighting the composite, or any mover bonus.** v1's backtest found
  no forward power, and |change| would still sort first.
- **A mover quota inside swing.** It re-creates the census.
- **21 grouped sessions for stage 1** (one design's relative-strength key).
  That is ten times today's fail-closed calls and about 45 MB in a pod sized
  for one grouped response; SPY's 80 bars in the multi call give relative
  strength instead.
- **Per-symbol asset reads in the walk.** One list call carries the same
  fields.
- **A raw corporate-actions wrapper.** The linked SDK has the typed client.
- **Fail-closed on missing facts.** A six-day-old reference job must not
  decide candidacy, which is #235's own caveat.
- **Excluding ETFs by default.** SOXL was one of the three live approvals,
  and levered funds mostly fall to `too_volatile` on their own ATR.
- **Postgres in idea-scout for the dry run.** The comparison joins two
  printed outputs.
- **A hard forward-return gate.** N ≈ 60 cannot separate a rule from noise.
- **Softening `DirectionHintMismatch` to a flag.** That is a gate change;
  `IDEA_SWING_HINT` tones the scout down instead.
- **Scanner boards as a source.** They are intraday mover boards, and no
  scan spec matches them yet.
- **An LLM anywhere in the scan.** Principle 1.
- **A swing default in base.** Rollback would be a code revert under
  pressure.

## Open decisions for the operator

1. **Does the hint bind from day one?** The default is `setup`, with a
   20%-mismatch trip-wire in the live gate. Your three live approvals were
   shorts on names in uptrends (NVDA, SOXL, MU), which a `setup` hint from a
   long pullback would fail. The alternative is to start the five live days
   at `structural` and move to `setup` after the live record. One values
   line either way, decided in the go-live PR.
2. **ETFs in the pool?** In by default; one values line removes them.
3. **Corporate-action lookahead** (20 days) excludes a name before an
   announced split, spin-off, stock dividend or worthless removal goes ex.
   Alpaca lists those ahead (slice 0 saw them up to two months out), but
   never a merger. Wanted, or the 30-day lookback only?
4. **Mergers whose acquirer is the acquiree: decided (operator,
   2026-10-23), skip them.** Slice 1's review of the captured frame found
   nine stock mergers naming the same symbol on both sides (DCOR, DFAC,
   DFAR, DFAS, DFAT, DFSV, DUHP, DXUV, PLMNF): fund reorganizations, three of
   them liquid Dimensional ETFs. The source maps them as they are; slice 2's
   rule skips a merger whose acquirer is its acquiree, so a reorganized fund
   is not excluded for 30 days.

The panel's other questions are decided above, each with its reason:
- dollar volume as the stage-1 key;
- 300 names in the shortlist;
- no easy-to-borrow requirement (the gate never asks for it);
- the movers call dropped in swing mode;
- versioned constants;
- no Postgres;
- the pre-named loosening order.
