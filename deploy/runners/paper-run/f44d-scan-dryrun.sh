# paper-run-image: idea-scout
# paper-run-secrets: MASSIVE_API_KEY FINNHUB_API_KEY IDEA_ALPACA_KEY_ID IDEA_ALPACA_SECRET_KEY
# paper-run-deadline: 1500
# F-44 D slice 3: the scan dry run. Both funnels (movers_v1, swing_v1) on every
# session from 2026-10-02 to 2026-10-23, bars bounded at each session, in the
# deployed idea-scout image (`idea_scan_dryrun`). Read-only: no core-api token,
# no database, no order; vendor reads only (Massive grouped bars, Alpaca bars,
# news, corporate actions and the asset list, Finnhub earnings, Redis facts).
#
# What a replay cannot see, by design (the record says so):
#   - the live movers screener has no date: each session's movers are rebuilt
#     from its grouped bars (top 20 gainers and losers by % change, no filter);
#   - quotes: no snapshot is read, so the movers spread rule never drops;
#   - held positions: the empty set;
#   - the asset list, the facts hash and the earnings calendar are today's
#     (the run line says so): Finnhub's calendar for a past window gives the
#     dates as they finally stood, so a G0 miss whose replay reason is
#     earnings_blackout is named "earnings_blackout (today's calendar)"; it
#     stays a miss;
#   - corporate actions are answered as processed by the scan morning (the
#     feed has no announcement date). A merger processed later was unseeable
#     then (Alpaca lists one only once processed). Any other kind (a split,
#     spin-off, stock dividend, redemption or worthless removal) may have
#     been listed ahead, so each one processed later that names a swing
#     candidate and is dated in the funnel's windows [S - 30, S + 20] is
#     recorded beside the result (the swing line's ca_listed_ahead), and
#     compare reports G1's corporate-action clause, G3 and yield also with
#     those candidates removed, labelled "if Alpaca had listed them by the
#     scan morning", never gated;
#   - splits after the scan morning are undone from today's split-adjusted
#     bars.
#
# PRE-REGISTERED CRITERIA (written before the run; `idea_scan_dryrun compare`
# computes them from this run's DRYRUN lines and the paper host's stored ideas,
# read by `ideas-census`, paper-run run 40043892497).
#
# Populations: the census sessions are scan dates 2026-10-02 to 2026-10-19
# (12), with 70 stored scan rows (68 distinct session/symbol pairs). G0, G2,
# G3 and yield are judged on those 12; G1 on every session run; sessions
# 10-20 to 10-23 are reported, never gated.
#
# G0, faithfulness (gated). The stored set of a session is its rows posted at
#   the scheduled 08:30 New York scan (+/- 15 min) on the next weekday; other
#   posts are listed as re-scans. The replay walks the movers funnel to 15; its
#   first 5 are its set. A session is reproduced when the sets are equal, or
#   when every stored symbol is in the replay's 15 in the stored order and each
#   symbol the replay ranks ahead of the last stored one, not stored, is named
#   as an unseen live drop: cooldown or already_open (from the stored ideas),
#   else spread_or_held. Any other difference is a miss, named with its cause
#   (a replay drop, with no_recent_news named "news differs" and
#   earnings_blackout "today's calendar"; below 15; out of order; an
#   is_top_mover mismatch). Stored
#   facts (price, change_pct, volume, composite, is_top_mover, atr_14_pct) are
#   compared to 6 dp and every mismatch named. Pass: >= 10 of 12 reproduced.
# G1, structural (gated, all must hold, every session run; a swing session
#   that failed every try was never judged, so G1 does not pass: "not judged:
#   N sessions failed"). Every swing candidate: price >= IDEA_SWING_MIN_PRICE;
#   a short hint only where shortable is true; a setup; recomputed from its
#   rank_facts, never the stated numbers, and judged up to the 6-dp rounding
#   of the recorded values (the funnel admits on unrounded values and writes
#   price, level, invalidation, target_ref and atr14 each within 5e-7):
#   reward/risk >= 1.5, failing only when (reward + 1e-6) / (risk - 1e-6)
#   < 1.5 (a risk <= 1e-6 fails); level within 5% of the close, failing only
#   when (|level - close| - 1e-6) / close > 5%; stop >= 0.5 ATR(14), failing
#   only when risk + 1.5e-6 < 0.5 x atr14. A stated geometry_rr further from
#   the recomputed than its inputs' rounding allows, (1e-6 + rr x 1e-6) / risk
#   + 5e-7, is flagged, never gated. No listed corporate action dated in
#   [S - 30, S + 20] where the feed answered, unless a merger whose acquirer
#   is its own acquiree. --twice byte-identical per session and funnel
#   (request bytes and drops ledger), with every list input reversed, and no
#   read in the second pass that the first did not make (a replay never
#   reaches a vendor; the run line counts such reads as pass2_vendor_calls).
# G2, exclusion recall (gated). The 70 rows, classified by the census's own
#   keywords (list A, case-insensitive substrings of the stored thesis):
#   corporate action spin|split|merger|offer|pinned; not shortable
#   not shortable|shorting is off|cannot be shorted; illiquid, penny or frenzy
#   illiquid|thin|frenzy|penny|micro-cap|pump; extended or chasing
#   extend|chas|exhaust|overbought. A row is handled when swing does not post
#   it that session (corporate action, illiquid, extended) or does not post it
#   as a short (not shortable). Pass: corporate action >= 90%, not shortable
#   100%, illiquid/penny/frenzy >= 80%, extended/chasing >= 70%. A word-bounded
#   list B is printed beside it, not gated. Named cases, every session, both
#   funnels, with the rule that caught each: CTVA; AMTD CAPS FRGT GP INNI OBAI;
#   SDEV VEEA NXL; SLN PTC OPCH PCRX BMBL.
# G3, the pool (gated, at least 4 of 5), swing candidates on the 12 sessions:
#   median |one-day move| <= 6%; median price >= $10; every dollar volume
#   >= $20M; share whose symbol is among the 70 rows' symbols <= 10%; distinct
#   symbols >= 60% of candidates. Yield, gated with it: >= 3 candidates on
#   >= 10 of 12 sessions, >= 1 on all 12, 5 on >= 6. If yield fails, loosen in
#   this order only, re-running each time, each move named in the record:
#   IDEA_SWING_SHORTLIST 300 -> 500, IDEA_SWING_MAX_PER_SETUP 2 -> 3, base_break's
#   volume ratio 1.5 -> 1.3, IDEA_SWING_MIN_DOLLAR_VOLUME $20M -> $10M.
#   G3, yield and G1's corporate-action clause are also reported with the
#   candidates an action listed ahead names removed (see above), never gated.
# G4, hindsight (reported, never gated). From grouped bars over the next 5
#   sessions: the first touch of +1.5 ATR against -1.0 ATR from the session
#   close (both in one session counts as the stop), per setup and side; the
#   movers replay set and the 70 stored rows scored both ways; N, hit rate and
#   the 95% band; incomplete windows counted apart.
# Also reported: vendor calls per session (<= 90), seconds per session (<= 60),
# peak memory, and both funnels' top 5 per session side by side.
#
# The go-live PR may be opened only when G0 to G3 pass.
set -eu
start=$(date +%s)
STORED="2026-10-02:AMOD 2026-10-02:APUS 2026-10-02:CTVA 2026-10-02:NAUT 2026-10-02:PCVX 2026-10-02:PTC
2026-10-02:SDEV 2026-10-02:SSM 2026-10-02:VEEA 2026-10-02:XP 2026-10-05:EWZ 2026-10-05:PAGS 2026-10-05:PSKY
2026-10-05:SDEV 2026-10-05:STNE 2026-10-06:AIXI 2026-10-06:AMOD 2026-10-06:IPDN 2026-10-06:JAGX
2026-10-06:NXH 2026-10-06:OPCH 2026-10-06:SXTC 2026-10-06:VCIG 2026-10-07:AIXI 2026-10-07:BSP 2026-10-07:DKI
2026-10-07:LPCN 2026-10-07:XRPN 2026-10-08:AAOI 2026-10-08:CMG 2026-10-08:PCRX 2026-10-08:SAIQ 2026-10-08:SDEV
2026-10-09:CCI 2026-10-09:NAUT 2026-10-09:VZ 2026-10-09:WFF 2026-10-09:ZENA 2026-10-12:BMBL 2026-10-12:CTNM
2026-10-12:FIGS 2026-10-12:SVC 2026-10-12:YMAT 2026-10-13:BKYI 2026-10-13:BMBL 2026-10-13:FUN 2026-10-13:TCRT
2026-10-13:YFOR 2026-10-14:BSP 2026-10-14:GLND 2026-10-14:LQDA 2026-10-14:SKYD 2026-10-14:TCRT 2026-10-15:AMOD
2026-10-15:CRWV 2026-10-15:ERIC 2026-10-15:RKLB 2026-10-15:UWMC 2026-10-16:CRWV 2026-10-16:PLUG 2026-10-16:SOXL
2026-10-16:TCRT 2026-10-16:XLAB 2026-10-19:ANNX 2026-10-19:CANG 2026-10-19:CLF 2026-10-19:SLN 2026-10-19:WORX
2026-10-20:FISN 2026-10-20:GM 2026-10-20:SAIQ 2026-10-20:SE 2026-10-20:XPEV 2026-10-21:AMOD 2026-10-21:AVEX
2026-10-21:CYPH 2026-10-21:NFLX 2026-10-21:PDSB 2026-10-22:FPS 2026-10-22:JBLU 2026-10-22:NCPL 2026-10-22:NOK"
NAMED="CTVA AMTD CAPS FRGT GP INNI OBAI SDEV VEEA NXL SLN PTC OPCH PCRX BMBL"
set --
for p in $STORED; do set -- "$@" --explain "$p"; done
for s in $NAMED; do set -- "$@" --explain "*:$s"; done
RUST_LOG=warn idea_scan_dryrun run --from 2026-10-02 --to 2026-10-23 --twice "$@"
echo "RESULT read-only; nothing was sent ($(( $(date +%s) - start )) s)"
