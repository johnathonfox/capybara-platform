# F-44 D on the paper host, 2026-10-24: the scan dry run against G0–G4

**Question:** before the paper host's morning scan uses the swing funnel
(`swing_v1`), would it have done what the spec claims on the sessions the
movers funnel actually scanned? The criteria G0–G4 were written into
`deploy/runners/paper-run/f44d-scan-dryrun.sh` in #298, before any run.

**Code:** #298 (`3c41c22`), deployed by ci run 40094818582 (deploy-devbox
12:48:23Z to 12:49:35Z, all green).
**Runs:**
- paper-run `f44d-scan-dryrun`, run 40096068759 (job 120878481571), 12:57Z to
  13:03Z, 357 s, in `ghcr.io/johnathonfox/capybara-idea-scout:3c41c22e…`. The
  registered defaults.
- paper-run `f44d-scan-dryrun-loosen`, run 40097413652 (job 120882453198),
  13:16Z to 13:28Z, 725 s. G3's registered loosening, steps 1 and 2 (below).
- The stored ideas: paper-run `ideas-census`, run 40043892497 (00:13Z, 141
  ideas, 84 from scans).

**Read-only:** the pod held the deployed idea-scout image, its ConfigMap and
exactly `MASSIVE_API_KEY FINNHUB_API_KEY IDEA_ALPACA_KEY_ID
IDEA_ALPACA_SECRET_KEY`. It had no core-api token, no database password and no
service-account token, and it sent no order.

**Judged by:** `idea_scan_dryrun compare` on each run's DRYRUN lines and the
census body. The full outputs are beside this record in
`2026-10-24-f44d-scan-dryrun/` (`compare-run1.md`, `compare-step1.md`,
`compare-step2.md`).

## Verdict

| Criterion | Registered defaults | Loosening step 1 (shortlist 500) | Step 2 (and 3 per family) |
|---|---|---|---|
| Population (12 sessions, 70 rows, 68 pairs) | as registered | as registered | as registered |
| **G0** faithfulness (≥ 10 of 12) | **FAIL**, 2 of 12 | FAIL, 2 of 12 | FAIL, 2 of 12 |
| **G1** structural (all, every session) | PASS, 0 of 67 | PASS, 0 of 69 | PASS, 0 of 80 |
| **G2** exclusion recall | PASS, 100% in all four | PASS, 100% | PASS, 100% |
| **G3** pool (4 of 5) | 5 of 5 | 5 of 5 | 5 of 5 |
| **G3** yield | **FAIL**, five on 2 of 12 | FAIL, five on 2 of 12 | **PASS**, five on 12 of 12 |
| G4 hindsight | reported | reported | reported |

**Go-live: not allowed.** G0 fails as registered, at every step. G1, G2 and
G3 pass at step 2, and the threshold commit beside this record makes step 2's
values the defaults, as the spec says it does when the loosening order is
used. Whether, and how, G0 is judged again is the operator's decision (below).

`--twice` came out identical at all three configurations: every scan's
request bytes and drops ledger, with every list input reversed and no read
in the second pass that the first did not make.

## What the replay could not see

These are as the scenario's header states them:
- The movers screener has no date. Each session's movers were rebuilt from
  its grouped bars: the top 20 gainers and top 20 losers by % change, with no
  filter.
- No quote was read, so the movers spread rule never dropped a name. This
  is what G0 turns on.
- Held positions are the empty set.
- The asset list, the facts hash and the earnings calendar are today's
  (14,398 assets).
- Corporate actions are as processed by each scan morning. Actions listed
  ahead but processed later are reported beside the result (G3 below).
- Splits after the scan morning were undone from today's split-adjusted bars.
  The run checked that this was right: **40 of 40** splits whose ex-date
  session and the session before it were both read show today's basis
  (`close_on / close_before` between 0.52 and 1.25, far from the split's
  ratio).

## G0: the movers funnel, replayed (FAIL, 2 of 12)

G0 says the replay's machinery is faithful before any swing number is read.
On each census session, the stored scheduled post (08:30 New York) had to
appear in the replay's first 15 movers candidates, in its stored order. Every
symbol the replay ranked ahead of the last stored one, and that live did not
post, had to be named as an unseen live drop.

| Session | Verdict | Why (`compare-run1.md` has every name) |
|---|---|---|
| 10-02 | miss | SSM below 15; the 11 walk names live did not post were named as unseen drops |
| 10-05 | miss | EWZ and PAGS below 15; PSKY dropped `below_shortlist` (live: "unknown to the broker") |
| 10-06 | miss | AIXI and JAGX below 15 |
| 10-07 | miss | BSP below 15; XRPN rebuilt as a mover, stored not one |
| 10-08 | miss | SDEV rebuilt as a mover, stored not one, so it ranks ahead of CMG and AAOI |
| 10-09 | miss | NAUT and VZ below 15 |
| 10-12 | miss | SVC below 15 |
| 10-13 | miss | YFOR and FUN below 15 |
| 10-14 | miss | order: SKYD (see below) |
| 10-15 | **reproduced** | stored set in the walk, in order; 9 unseen drops named |
| 10-16 | **reproduced** | stored set in the walk, in order; 3 unseen drops named |
| 10-19 | miss | ANNX below 15 |

The post-census sessions are reported, never gated. 10-21 and 10-22 align and
10-20 misses (XPEV below 15).

**Two kinds of difference.**
- **Depth only, on 6 of the 10 misses** (10-02, 10-06, 10-09, 10-12, 10-13,
  10-19). Every stored name the replay saw is in stored order, and one or
  more sit below position 15. The likely cause is drops live made and the
  replay cannot see. Live reads quotes for its first 15 ranked names and
  drops a wide spread, so it can walk past position 15 to fill five; a held
  position is the other unseen drop. This is inferred: no live drop ledger
  exists, only the posted rows.
- **Inputs, on the other 4**, which a deeper walk would not cure:
  - 10-05: PSKY, posted live, which the replay drops `below_shortlist`;
  - 10-07: XRPN, rebuilt as a mover where the stored row says not;
  - 10-08: SDEV, the same;
  - 10-14: SKYD's move (below).

So **even an unlimited walk, with every name ahead of a stored one excused,
reproduces at most 8 of 12**, short of the 10 G0 needs. Replaying the spread
from historical quotes would not change that either.

What does agree:
- **Movers.** The rebuilt list agrees with the stored `is_top_mover` on 72 of
  74 scheduled-post rows; the two differences are XRPN and SDEV, above. Of
  the 10 re-scan rows, 6 agree. The 4 that differ are 10-02's re-scans,
  posted after 10-05's open, which presumably read 10-05's live list.
- **Facts.** Price, change, composite and ATR% were compared only for stored
  names inside the replay's 15-deep walk: 47 of the 60 scheduled rows. They
  equal the stored values to 6 dp apart from:
  - SKYD;
  - on 10-07, the composites of LPCN, DKI, AIXI and XRPN and the ATR%s of
    LPCN and DKI, whose daily-bar windows differ;
  - volumes, in 27 cases. Six differ by under 10 shares; the largest is CRWV,
    612,242 shares (0.47%). These are likely the vendor's later revisions.
- **Order.** Where stored names appear, they appear in stored order on all
  but three sessions: 10-07, 10-08 and 10-14.

**SKYD, 10-14: the live movers scan posted a +52% move that was −24%.**
- The live post recorded `change_pct` 52.31931 at a close of 7.06, which
  implies a previous close of 4.635.
- The replay reads that previous close as 9.27, exactly twice 4.635. Today's
  bars put SKYD at 9.16 to 9.28 for the four sessions before 10-14.
- The replay's −23.84% is the real move.
- Alpaca lists no SKYD split, only a spin-off ex 10-14 (warrants: `SKYD.WS`
  trades from 10-15).
- Why the 08:30 read had half the previous close is not known.
- The movers funnel checks no corporate action. The swing funnel drops SKYD
  that day as `move_too_extended`, and as `corporate_action` once the
  spin-off is processed (10-21 and 10-22).

## G1: structural (PASS)

- **Registered defaults:** 67 swing candidates over 16 sessions, 38 with a
  short hint.
- **Step 2:** 80 candidates, 51 with a short hint.
- **Result, both:** 0 violations, 0 sessions failed.

Every candidate:
- closed at or above $5;
- carried a setup;
- was hinted short only where the asset list said `shortable: true`;
- had no listed corporate action dated in its windows.

Reward to risk, the level's distance and the stop against ATR(14) were
recomputed from `rank_facts`, up to the 6-dp rounding of the recorded values.
Every one met 1.5, 5% and 0.5 ATR.

## G2: exclusion recall (PASS, 100% in every category)

The 70 census rows were classified by the census's own keywords (list A)
and by a word-bounded list B, which is printed, not gated. None of the
categories' rows is posted by `swing_v1` at its session, and no
not-shortable row is posted as a short. At every step:
- corporate action: 11 of 11;
- not shortable: 28 of 28;
- illiquid, penny or frenzy: 25 of 25;
- extended or chasing: 30 of 30.

This is close to trivial: the swing pool shares 2 or 3 symbols with the 70
rows (G3). The registered question "which rule catches these" has an answer
that matters:

| Named case | What drops it in `swing_v1`, over the 16 sessions at the registered defaults |
|---|---|
| CTVA (the spin-off) | `too_volatile` or `move_too_extended` in its first week, then `below_shortlist` (at step 2's shortlist of 500, `too_volatile` on 7 sessions) |
| AMTD, CAPS, FRGT, GP, OBAI (the 10-19 reverse splits) | `price_below_floor` (AMTD also `move_too_extended`, `dollar_volume_below_floor`) |
| INNI | never in the grouped bars |
| SDEV, VEEA, NXL | `price_below_floor`, sometimes `move_too_extended` or `dollar_volume_below_floor` |
| SLN, PCRX, OPCH, BMBL (the cash takeovers) | `move_too_extended` on the offer day. Before or after it: `dollar_volume_below_floor` or `below_shortlist` (SLN and PCRX were dropped on dollar volume before their offer days). OPCH also `no_setup`; BMBL also `price_below_floor` |
| PTC (pinned to an offer) | `pinned_after_gap` on 7 sessions, `run_too_extended` on 2 |

The corporate-actions rule caught **none** of the named cases. Over every
session at step 2 it made 18 `corporate_action` drops of 4 symbols: ETHA
×13, MOD ×2, SKYD ×2 and APH ×1. It made 1 `pending_corporate_action` drop
(ETHA, 10-05). The price floor, the move limits and the
dollar-volume floor do that work. `pinned_after_gap` is the one rule that
holds a pinned takeover (PTC) after its gap, which is what it was built for.

## G3: the pool, and the registered loosening (PASS at step 2)

| Measure | Needs | Defaults | Step 1 | Step 2 |
|---|---|---|---|---|
| Swing candidates on the 12 sessions | | 49 | 50 | 60 |
| median one-day move | ≤ 6% | 1.82% | 1.76% | 1.80% |
| median price | ≥ $10 | $188.12 | $158.07 | $144.94 |
| every dollar volume ≥ $20M | all | all 49 | all 50 | all 60 |
| share among the 70 rows' symbols | ≤ 10% | 4.1% | 4.0% | 5.0% |
| distinct symbols / candidates | ≥ 60% | 81.6% | 86.0% | 85.0% |
| sessions with ≥ 3 | ≥ 10 of 12 | 12 | 12 | 12 |
| sessions with ≥ 1 | 12 of 12 | 12 | 12 | 12 |
| **sessions with 5** | **≥ 6 of 12** | **2** | **2** | **12** |

The 70 census rows had a median one-day move of 22.7% and 33 of 70 under $5.
The 10-20 census record gives 22.8% and 33 of 69, over its own read. The
swing pool's median move is 1.8% and none is under $5.

**Why yield failed at the defaults:** the quota, not the pool.
`IDEA_SWING_MAX_PER_SETUP` counts per family: pullback, breakout and
climax. Each session admitted 12 to 49 setups, and `setup_quota_full`
dropped 8 to 38 of them. The climax family rarely fires, so two families of
2 stopped the walk at 4.

**The loosening** followed the registered order, cumulatively, with a re-run
each time:
- step 1, `IDEA_SWING_SHORTLIST` 300 → 500: no change in yield;
- step 2, also `IDEA_SWING_MAX_PER_SETUP` 2 → 3 per family: five candidates
  on all 12 sessions.

Steps 3 and 4 were not needed.

**Listed ahead (sensitivity, never gated).** Some swing candidates are named
by an action Alpaca may have listed before the scan morning (processed later):
- at the defaults, one: SOXX's 11-05 forward split, on 10-16;
- at step 2, two: the same, and SKYD's 10-14 spin-off, on 10-07.

With them removed the verdicts are unchanged: G1's corporate-action clause,
G3 and yield. Step 2's figures move a little: five candidates on 10 of 12
sessions (still ≥ 6), 3.4% in the census symbols, 86.2% distinct.

**What G3 does not measure:** concentration. On 10-06 to 10-09 the step-2 pool
holds seven `rally_to_resistance` shorts on five utility names: ETR, AEP,
XLU, SO and XEL. 20 of the 80 step-2 candidates are ETFs, and 51 are hinted
short.

## G4: hindsight (reported, never gated)

Each candidate was scored on the first touch, within 5 sessions, of +1.5 ATR
against −1.0 ATR from the session close (both in one session = the stop).
Swing candidates are taken on their setup's side. The movers sets and the
stored rows are taken both ways. Step 2's figures:

| Group | N | Target first | Hit rate | ± 95% |
|---|---|---|---|---|
| base_break long | 11 | 3 | 27.3% | 26.3% |
| base_breakdown short | 26 | 8 | 30.8% | 17.7% |
| climax_top short | 1 | 0 | 0% | |
| rally_to_resistance short | 19 | 0 | **0%** | |
| trend_pullback long | 13 | 0 | **0%** | |
| swing, all long | 24 | 3 | 12.5% | 13.2% |
| swing, all short | 46 | 8 | 17.4% | 11.0% |
| movers replay sets, long / short | 67 / 67 | 15 / 23 | 22.4% / 34.3% | 10.0% / 11.4% |
| the stored 70 rows, long / short | 67 / 66 | 18 / 15 | 26.9% / 22.7% | 10.6% / 10.1% |

G4 is not gated. At N ≈ 60 it cannot separate a rule from noise, and the
fixed ±ATR geometry is not the setups' own levels. Its job is to catch a
systematically wrong side, and the pullback family (`trend_pullback` and
`rally_to_resistance`) hit the target first on **0 of 32**.

A hand recount from the forward lines gives the same counts. The labels are
not inverted:
- **The shorts.** Every one of the 19 scored `rally_to_resistance` shorts sat
  below a falling SMA50, and 18 rallied to the stop. The largest group is
  utilities (7, or 8 with CEG), then bond ETFs (IEF ×2, TLT, MBB ×2) and
  financials (PGR, XLF ×2).
- **The longs.** Every one of the 13 scored `trend_pullback` longs sat above
  a rising SMA50, and all 13 fell to the stop: CVX, QCOM, NVDA, SMH, TSM ×2,
  LITE, SPCX, IVV, DDOG, VST ×2 and SNPS.

The breakout family is near the movers sets' rates. The defaults' run shows
the same split: pullbacks 1 of 28.

## Operations

| | Defaults | Step 1 | Step 2 |
|---|---|---|---|
| sessions | 16 | 16 | 16 |
| seconds | 356.5 | 363.6 | 360.7 |
| vendor calls (Massive / Alpaca / Finnhub / Redis) | 1089 (23 / 1034 / 16 / 16) | 1093 | 1105 |
| peak memory (`VmHWM`) | 103,096 kB | 108,980 kB | 108,892 kB |

Per scan: at most 75 calls and 21.6 s for movers, which walks here until 15
candidates survive, where live stops at 5. Swing used at most 20 calls and 4.8 s. All are within the
spec's 90 calls and 60 s.

## Both funnels, top 5 per session (step 2)

| Session | movers_v1 (replay) | swing_v1 |
|---|---|---|
| 10-02 | ZNB, CYCU, AMOD, AIXI, QTEX | CBRS ↓ base_breakdown, APP ↓ base_breakdown, IBRX ↑ base_break, VRT ↓ rally_to_resistance, CVX ↑ trend_pullback |
| 10-05 | MI, SAIQ, PTC, QTEX, VEEA | CMG ↓, JNJ ↓, INSM ↓ base_breakdown; CEG ↓ rally_to_resistance; QCOM ↑ trend_pullback |
| 10-06 | XHG, VCIG, AVBP, IPDN, OLOX | MRVL ↑, ALAB ↑ base_break; XBI ↓ base_breakdown; PGR ↓, ETR ↓ rally_to_resistance |
| 10-07 | PFAI, LPCN, NXTS, LGCL, SXTC | TLN ↑ base_break; IREN ↓, SKYD ↓ base_breakdown; AEP ↓, XLU ↓ rally_to_resistance |
| 10-08 | FLYE, PCRX, AIXI, SAIQ, SDEV | ALB ↓, RVMD ↓ base_breakdown; PLTR ↑ base_break; SO ↓, XEL ↓ rally_to_resistance |
| 10-09 | ZYBT, WFF, XRTX, VEEA, JZ | PLTR ↑, GME ↑ base_break; XLU ↓, XLP ↓, SO ↓ rally_to_resistance |
| 10-12 | CLWT, MNDR, LNKS, SKYA, YMAT | NVDA ↑, SMH ↑, TSM ↑ trend_pullback; BMY ↓ base_breakdown; CCI ↑ base_break |
| 10-13 | JYD, YJ, IZM, TCRT, BMBL | KKR ↓, ASTS ↓ base_breakdown; TSM ↑, LITE ↑, SPCX ↑ trend_pullback |
| 10-14 | GENK, MXCT, AEHL, TDIC, GLND | KKR ↓, GDX ↓, ITB ↓ base_breakdown; GM ↓ rally_to_resistance; IVV ↑ trend_pullback |
| 10-15 | SPRC, XLAB, WETO, FMC, BETR | SOXX ↓, TSM ↓, SKHY ↓ base_breakdown; XLF ↓ rally_to_resistance; DDOG ↑ trend_pullback |
| 10-16 | XLAB, GUTS, SMX, WORX, CRWV | SMH ↓, SOXX ↓ base_breakdown; EXE ↑ base_break; XLF ↓, IEF ↓ rally_to_resistance |
| 10-19 | AAME, FUFU, EXYN, WORX, SLN | TLT ↓ rally_to_resistance; VST ↑, SNPS ↑ trend_pullback; FLEX ↓ base_breakdown; DKS ↓ climax_top |
| 10-20 | BRZE, SAIQ, MYGN, WORX, AIXI | RIO ↓ base_breakdown; ISRG ↑, NOC ↑ base_break; MBB ↓ rally_to_resistance; VST ↑ trend_pullback |
| 10-21 | POM, AHT, SPHL, OLOX, INVE | ALK ↓, T ↓, RIO ↓ base_breakdown; MBB ↓, IEF ↓ rally_to_resistance |
| 10-22 | STAK, AVTX, XLAB, POM, NCPL | GDX ↓, QQQ ↓ base_breakdown; IBM ↑ base_break; MSFT ↑ trend_pullback; VZ ↓ rally_to_resistance |
| 10-23 | BOLT, AARD, CLRO, AIOK, MGNX | HWM ↓, CBRE ↓ base_breakdown; AMT ↑ base_break; META ↑ climax_reversal; NTAP ↑ trend_pullback |

↑ long, ↓ short (the setup's side; the hint under `IDEA_SWING_HINT=setup`).
The movers column is the replay's first 5, which is not what live posted;
see G0.

## Decisions for the operator

1. **G0.** It fails as registered. No replay fix reaches the registered 10
   of 12. A deeper walk, with or without historical quotes, can reproduce at
   most 8, because 4 sessions differ in their inputs: the rebuilt movers on 2,
   PSKY and SKYD. The ways forward:
   - Re-register G0. For example, count a session reproduced when every
     stored name is in the full ranked walk in stored order, with each input
     difference named. That moves a gate after seeing the result.
   - Accept the diagnosis and go to the five live sessions on G1–G3 and the
     live gate, recording the override in the go-live PR.
   - Keep the gate as it is, which leaves the scout on `movers`.

   Each is a choice about a pre-registered gate, so none is made here.
2. **The pullback family's 0 of 32** (G4, never gated). Go live with all
   six setups, or arm only the breakout family (`IDEA_SWING_SETUPS`, one
   values line) until the live record says more.
3. **The spec's open decisions** still stand for the go-live PR: whether the
   hint binds from day one, ETFs in the pool (20 of 80 here), and the
   corporate-action lookahead.

## The operator's decision, and the go-live config replayed (slice 4)

**Decision, 2026-10-24:** "option 2, breakout setups only".
- G0 is overridden. The scout goes to the five-day live gate, recorded in
  DECISIONS 21's addendum.
- Only the breakout family is armed (`IDEA_SWING_SETUPS=base_break,
  base_breakdown`).
- The hint stays at `setup`, ETFs stay in, and the corporate-action
  lookahead stays at 20 days (the spec's defaults).

**Replayed before the flip, twice.** Both runs used the same sessions,
population and `--explain` lists as the registered run, in
`capybara-idea-scout:74a2c28…`, with the deployed defaults plus
`IDEA_SWING_SETUPS=base_break,base_breakdown`. The second also set
`IDEA_SWING_MAX_PER_SETUP=5` (the default is 3). Both were read-only, like the
others, and both are reported, not gated.

| | At 3 per family (the default) | At 5 per family (the go-live setting) |
|---|---|---|
| Scenario, run | `f44d-scan-dryrun-breakout`, 40133403178 (job 120989747522), 21:15Z to 21:21Z, 350 s | `f44d-scan-dryrun-breakout5`, 40135411849 (job 120995778000), 21:42Z to 21:48Z, 367 s |
| Output | `compare-breakout.md` | `compare-breakout5.md` |
| G1, G2 | PASS: 0 violations over 45 candidates in 16 sessions; recall 100% | PASS: 0 violations over 70 candidates in 16 sessions; recall 100% |
| G3's five metrics | 5 of 5: median \|change\| 3.4%, median price $146, 3 of 33 in the census symbols, 30 of 33 distinct | 5 of 5: median \|change\| 3.4%, median price $130, 3 of 50 in the census symbols, 43 of 50 distinct |
| G3's yield (12 census sessions) | **FAIL**: 5 on 0 of 12 (needs ≥ 6); ≥ 3 on 10; ≥ 1 on 12 | PASS: 5 on 8 of 12; ≥ 3 on 10; ≥ 1 on 12 |
| All 16 sessions | 3 on 14, 2 on 10-12, 1 on 10-19 | 5 on 12, 4 on 10-09, 3 on 10-06, 2 on 10-12, 1 on 10-19 |
| Shorts | 32 of 45; 6 sessions all shorts | 47 of 70; 4 sessions all shorts |
| ETFs | 9 of 45 | 14 of 70 |
| G4, `base_break` long | 3 of 11, 27.3% ± 26.3 | 4 of 16, 25.0% ± 21.2 |
| G4, `base_breakdown` short | 9 of 28, 32.1% ± 17.3 | 12 of 42, 28.6% ± 13.7 |
| Listed ahead removed (sensitivity) | ≥ 3 on 8 of 12 | 5 on 6 of 12, ≥ 3 on 10 of 12: still PASS, at the edge |

- **Why 5.** With one family armed, `IDEA_SWING_MAX_PER_SETUP` (3) caps a
  scan at 3, so G3's yield clause "5 on ≥ 6 sessions" cannot pass. At 5 per
  family the armed setting passes G1–G3, so G0 is the only gate overridden,
  as in the operator's option 2. A scan posts up to 5 again, as under
  `movers`. The value was chosen after the first run showed the cap, so it is
  a setting, not a registered loosening step. It is one values line
  (`IDEA_SWING_MAX_PER_SETUP=5`), and deleting it goes back to 3.
- **G4, never gated.** Both settings' rates are inside the movers sets'
  95% bands (22.4% ± 10.0 long, 34.3% ± 11.4 short). The fourth and fifth
  picks pull them down a little, well within noise. The pullback family's
  0 of 32 has no counterpart here.
- **Listed ahead.** Two candidates name an action that may have been listed
  by the scan morning: SOXX on 10-16 (a forward split dated 11-05) and SKYD
  on 10-07 (the 10-14 spin-off). A live scan that saw one would have left
  that name out, and what it would have posted instead is not known.

## Found on the way

- **The movers funnel posted SKYD on 10-14 at +52% when it moved −24%.**
  - The previous close it read was half today's.
  - SKYD's 10-14 is a spin-off ex-date (warrants), not a split. Alpaca lists
    no split, so F-41's split adjustment would not have caught it.
  - The cause is unknown.
  - Recorded in BACKLOG as `F-46`.
- **`compare` labelled every price, move and volume mismatch "split".** It now
  says "split or vendor revision", and the session line's `splits_undone`
  tells a split apart. Only the label changed. The appendix outputs were
  produced with the corrected label.
