# Index watch: 24-hour monitoring of the SOXL desk's underlying stocks

DECISIONS 44, phase 1. The desk is paused; this watches the SOXX constituents
and SOXL around the clock and tells the operator when something goes wrong.
**Alerts only:** nothing here can place, block or change an order.

## Shape

| Piece | What it does |
|---|---|
| `services/index-watch` | A batch job (vendor access through `context-sources`, never a model). Every `WATCH_TICK_SECS` (60; 120 until 2026-12-04): core-api's session phase, one Alpaca snapshot call for every name, one news call for the whole set, and once a New York day 60 daily bars a name. Detects moves, gaps and heavy volume against each name's 14-session ATR, posts them and the news to core-api, and replaces the board. |
| core-api `/watch/*` | Stores events (`watch_events`), news and its triage queue (`watch_news`), and the board (`watch_board`), migration 0031. Turns a triage into an event by its own rule over the closed labels. Holds the triage day's spend against `WATCH_TRIAGE_DAILY_COST_CAP_USD`. |
| agent-runner triage worker | Claims one fresh item at a time, paraphrases it through the guardrail, labels it on the cheap tier (sentiment, impact, a one-line note), and reports the labels and their cost. Per-item cap `TRIAGE_RUN_CAP_USD`. |
| telegram-bot | Sends each notifying event once (`watch:<id>` in the message), and `watch:stale` when the watch's heartbeat is older than `TELEGRAM_WATCH_STALE_MINS` (10). |
| web-ui `/watch` | The board (fund first, then worst day first), the constituents' breadth, events and news, for all names or one (click a symbol). |

### What is detected

All thresholds are multiples of the name's own ATR(14) from completed daily
bars (today's partial bar never counts):

| Event | Rule (defaults) | Sent to the phone |
|---|---|---|
| `move` | last price vs the oldest price in the last `WATCH_MOVE_WINDOW_MINS` (30): `WATCH_MOVE_ATR` (1.5) for a constituent, `WATCH_INDEX_MOVE_ATR` (1.0) for the index composite. SOXL itself is never judged. Once per name and direction per `WATCH_COOLDOWN_MINS` (60). | Down: WARN, PAGE at `WATCH_SEVERE_MULT` (2×) the threshold. Up: board only. |
| `gap` | Every `WATCH_GAP_CHECK_MINS` (15) in pre-market, at the open (09:30–10:00), after hours, and overnight: last trade vs the last regular close, in percent. `WATCH_GAP_PCT` (2), and again at each further multiple (4%, 6%, ...), per close and direction. Constituents and the composite; never SOXL. See "Gaps" below. | Both directions: WARN; down from the second step (4%) PAGE. |
| `volume` | Regular hours, at least 10% of the session gone: today's volume ≥ `WATCH_VOLUME_X` (3) times the 20-session average, paced. Once a day. | Board only. |
| `news` | A triaged item, by core-api's rule: negative + major → PAGE, negative + minor → WARN, major otherwise → INFO. | Yes (INFO is silent). |

Nothing is judged while the session is closed (8:00pm–4:00am ET, weekends,
holidays), or on a trade from another day; news is polled every tick
regardless. A restart, or a new day, starts the move window empty.

News older than `WATCH_TRIAGE_HORIZON_SECS` (6 h) when it arrives, or that
arrives while triage is off, is stored as `skipped`: shown, never labelled
or sent. The first poll after a start reads `WATCH_NEWS_BACKFILL_MINS` (120);
later polls overlap the last by `WATCH_NEWS_OVERLAP_MINS` (15), and core-api
deduplicates.

### Gaps (operator 2026-12-02)

"can you send me alerts on significant price gaps up or down and check
every 15 minutes"; "price change greater than 2%". `services/index-watch/src/gaps.rs`.

- **Baseline:** the last regular close that has passed (the broker's
  calendar: today's from 16:00, or 13:00 on a half day; else the session
  before). Today's close is the platform feed's daily bar, which is the
  regular session's (MRVL 2026-12-02: 153.92, the 15:59 bar's close; its
  after-hours trades ran on to 152.11); earlier closes from the daily bars.
- **Price:** each name's last trade, if under `WATCH_GAP_STALE_MINS` (60)
  old. Pre-market, the open and after hours read the platform's SIP
  snapshots (SIP has trades 04:00–20:00 ET). Overnight (20:00–04:00 ET,
  Sunday to Thursday nights) reads **Alpaca's overnight feed**, one extra
  call per check, `WATCH_GAP_OVERNIGHT` (true), and from 2026-12-06 takes
  each name's fresher trade of that feed (the ATS) and the SIP's night
  session (Nasdaq, NYSE Arca and others, 21:00–04:00 ET, 23/5), which
  neither feed carries for the other. On weekends and holidays its trades
  are stale and nothing is judged.
- **Overnight guard:** overnight trading is thin, so a step there must be
  reached at two checks in a row (15 minutes apart) before it alerts.
- **The composite** is the constituents' gaps at the index weights, with
  the composite's 80%-of-weight coverage rule.
- **Risk:** up gaps notify but are kept out of the rules' "Watch events
  (24h)" risk input, which counts adverse alerts.
- Regular hours past 10:00 are the `move` rule's. The once-a-day ATR gap
  (`WATCH_GAP_ATR`) is gone.
- **Logs:** `index-watch: gap check` with the window, the close, readings
  and alerts.

## The index composite

Everything about SOXL comes from its constituents (operator 2026-11-30),
never from SOXL's own price. The **index composite** (`INDEX` on the board)
is the constituents at their index weights (`WATCH_WEIGHTS`, from SOXX's
holdings dated `WATCH_WEIGHTS_AS_OF`; SKHY left out and the rest
renormalized), chained from 100 over completed sessions; live, it is the
last close times the weighted mean of the constituents' moves today. A
session priced on under 80% of the weight is skipped. It gets the move and
gap alerts SOXL used to. SOXL stays on the board, greyed and marked
"reference only".

**The board's day rolls at 20:00 ET** (operator 2026-12-16). From the
overnight session on, the day's change, the references (ATR, 5 and 20
days) and the scores measure from the session that just closed, as the
chart, the price panel and the gap alerts already did; daily bars are read
again then. Before, the board kept the session before it until New York
midnight, so at 21:57 ET SOXL read +25.65% "today" beside +5.18% from the
12-16 close, and the scores' "index move today" and breadth counted the
whole of 12-16 plus the night. Overnight scores now move on thin overnight
trading (`board::bar_day`).

## The desk on the watch (DECISIONS 45)

With `WATCH_DESK_ENABLED=true`, each tick also computes the desk's read:

- **Direction** (−100 to +100, `1-5d`), every input at the index weights:
  the weight above its 20- and 50-day averages, the weight advancing vs
  declining, the composite's 5-day change, the composite against its
  20/50-day averages, the weight at 20-day highs vs lows. Inputs equally
  averaged; a starting guess.
- **Risk** (LOW / NORMAL / ELEVATED / EXTREME, the highest input): the
  composite's ATR against its last 40 sessions' and against fixed bands of
  ATR as a share of its level (2/3.5/5%), the composite's move today in
  ATRs, the watch's pages and warnings in 24 hours, the weight with no trade
  today in regular hours, and (W10, `rules` record 2 from 2026-12-03) the
  weight with a report due today and not out, or due the next session:
  5/15/25% for normal/elevated/extreme. At 15% or more the stance turns to
  no new entries around the report. Shown only once the earnings calendar
  has been read.
- **News mood**: the last 24 hours' triage labels, positive minus negative
  over all labelled.
- **Stance** by the design's table: risk ELEVATED+ → no new entries;
  direction ≥ `WATCH_DIRECTION_STRONG` (40) → consider an entry; ≤ −40 →
  stay flat; else wait. A new stance that holds `WATCH_STANCE_PERSIST_TICKS`
  (4, four minutes at the one-minute tick; 2 ticks of two minutes until
  2026-12-04) ticks becomes a **recommendation** in the Recommendations panel
  (called Notifications until 2026-12-04).

Every recommendation is graded by core-api on the index composite at `1h`,
`close`, `1d` and `5d`, from the constituents' prices at issue and at each
horizon (at least 80% of the weight priced at both ends); SOXL's move is
stored beside it for reference. The Track record panel shows the hit rate
and the composite's mean move, with SOXL's greyed beside it. The
pass marks are pre-registered in
`docs/verification/2026-11-30-recommendation-grading-preregistration.md`.
Recommendations are unvalidated until a source passes; none reaches an order.

Routes: `POST /watch/scores`, `POST /watch/recommendations`,
`POST /watch/recommendations/{id}/grades` (service); `GET
/watch/scores/latest`, `/watch/scores/history?hours=`,
`/watch/recommendations`, `/watch/recommendations/open-grades`,
`/watch/recommendations/record`. Tables `watch_scores`,
`watch_recommendations`, `watch_grades` (migration 0032).

**The record is per version, never pooled** (2026-12-21). Each recommendation
stores the version of its source: the sweep's from its row
(`watch::sweep::VERSION`), the rules' from index-watch
(`scores::RULES_VERSION`). Bump the constant when the pre-registration's run
log starts a new one. The panel shows the current versions, folds earlier
ones, and lists the agents (prompt, model and settings fingerprints) behind
the sweeps. An amber line means one version's tier ran more than one agent:
something changed without a new version, and its record mixes the two. From
the host: the devbox-diagnostics workflow with `agents=yes`.

## The market calendar (DECISIONS 45, amended 2026-12-01)

index-watch reads `GET /market/calendar` (core-api, from the broker's
`/v2/calendar`, cached per New York day) once a day for 40 days back to 30
ahead. A date in that range the calendar does not list is not a session day;
outside the range, and whenever the calendar cannot be read (core-api answers
503), the weekday rule stands.

- The earnings heads-up comes the session before a report (the Wednesday
  before Thanksgiving for a Friday report), not the weekday before.
- The FINRA fetch asks only for session days.
- The board carries `market`: today's regular hours or none (closed), the next
  session, and its close (13:00 on a half day). The sweep and the brief read
  it; `null` means the calendar could not be read, never a holiday.
- Logs: `index-watch: market calendar unavailable; weekdays stand in`.

## Each stock's earnings history (2026-12-16)

For the per-stock page (`/watch/:symbol`): its next scheduled report and its
last four quarters' EPS against the estimate.

- **Source:** Finnhub, two calls a name, every constituent once a New York
  day, `WATCH_EARNINGS_HISTORY_PER_TICK` (3) names a tick (about ten ticks;
  roughly 60 calls a day): `/calendar/earnings?symbol=` from 45 days back to
  150 ahead (the next report the market-wide 21-day read misses, and the
  last month's actuals with revenue), and `/stock/earnings` (EPS only, last
  four fiscal quarters, no report date, no revenue). A failed name is
  retried next tick. Needs the earnings config; 0 turns it off.
- **Stored:** calendar rows in `watch_earnings` (as the market-wide read);
  EPS rows in `watch_eps_surprises` (migration 0041), one per symbol and
  fiscal quarter.
- **Read:** `GET /watch/earnings?symbol=NVDA` returns `rows` and `surprises`.
  The page joins them on fiscal year and quarter; older quarters show EPS
  without a date or revenue.
- **Golden frames:** NVDA and MU, captured 2026-12-16 (PROVENANCE.md).
- Logs: `index-watch: earnings history` (`calendar`, `surprises`, `left`).

## The stocks' fundamentals (W11, 2026-12-03)

Revenue growth, margins and valuation for the index's stocks, for the
**daily brief only** (not the sweep, not the rules: they move quarterly).

- **Source:** Finnhub's basic financials (`/stock/metric?metric=all`),
  every constituent once a New York day, `WATCH_FUNDAMENTALS_PER_TICK` (5)
  names a tick, so the whole index takes about six ticks (6 minutes). A
  failed name is retried next tick. Needs the earnings config (Finnhub's
  key); 0 turns it off.
- **Stored:** `watch_fundamentals`, one row per symbol (migration 0038),
  with Finnhub's whole numeric `metric` object in `raw`.
- **Figures and Finnhub keys** (first found wins, `fundamentals.rs`):
  revenue growth TTM and quarterly YoY (`revenueGrowthTTMYoy`,
  `revenueGrowthQuarterlyYoy`), gross, operating and net margin TTM
  (`grossMarginTTM`, `operatingMarginTTM`, `netProfitMarginTTM`), P/E TTM
  (`peTTM`, else `peExclExtraTTM`, else `peBasicExclExtraTTM`), P/S TTM
  (`psTTM`). **Proven only on the paper host:** no golden frame of
  `/stock/metric` existed, and the runtime images cannot curl. Check with
  `GET /watch/fundamentals?raw=NVDA` (the raw object's key names) and the
  `index-watch: fundamentals` log's `with_pe`, `with_growth`, `with_margin`.
- **The brief's section:** growth and margins as index-weighted means;
  P/E and P/S as weighted harmonic means over positive ratios (loss-makers'
  weight given apart); each with its coverage of the index weight; the five
  heaviest names' own figures.

## The page's layout (2026-12-04)

Since 2026-12-06: SOXL's price leads the page (its last price, the change
today or, before a session, since the last close, 5 and 20 days, the last
trade), for the operator's eyes only; and the board is two tables, the
index (the composite and its stocks) and "Outside the index" (SOXL, SOXS
and the market markers, QQQ and SMH).

Since 2026-12-07 the SOXL card opens on its trading day ("1D"): the 1m
bars of the latest trading day across every hour it trades (the night
session dates to the day it trades into, then pre-market, regular and
after-hours), as 5-minute candles by default (1m and 15m beside), with the
regular session's VWAP, re-read every minute. The other views are daily:
Alpaca's daily bars count extended-hours trades (condition codes T and U)
in volume only, so a daily candle is the regular session's. The card's
daily trend chart: candles over
about nine months of sessions (3M, 6M and 9M views) with its 20-
and 50-day simple averages, the averages run over the whole history so the
50-day line spans a 3-month view. index-watch reads the fund's 180 daily
bars once a New York day (`trend bars` in the tick's errors if that read
fails; it retries next tick) and lays the snapshot's session bar over them,
so the last candle is today's while it trades; the board carries them as
`trend`. Display only: the sweep, the brief and the grader read the
board's rows, never `trend` (DECISIONS 45).

`/watch` reads top to bottom: a jump bar that stays at the top as the page
scrolls (one button per section, and the watch's freshness chip: last tick,
session phase, news poll), the desk-read strip (the rules' stance, risk and
direction, the only place the page states them), the board, the price
charts, the desk read beside the recommendations and the LLM sweep, the
daily brief folded to its headline and risk (click to read), the track
record, the off-exchange prints, then events and news. Events and news show
their latest 10 with "Show all"; three or more events of one kind and
severity within ten minutes read as one row ("9 names: GAP DOWN … AT THE
OPEN"; "names, events" when a name paged twice) that opens to the events. A news item's impact badge shows only when
it is major. The "Events and news for" picker, or a name on the board,
narrows both lists to one stock. The board's "5 min (ATR)" column (2026-12-04) is
the last price against the oldest sample in the last five minutes, in the
name's ATRs, beside the 30-minute one; it is shown only: nothing alerts,
scores or reaches the sweep from it.

**Market markers (2026-12-06).** `WATCH_MARKET_SYMBOLS` (QQQ and SMH on the
paper host, operator: "qqq isn't the worst marker and smh") puts rows on the
board marked "marker", after the funds. They are for the operator's eyes
only: no alert, score, breadth, composite, sweep, brief, page take or grade
reads them, and no news or short-sale data is fetched for them. While the
market is closed and `WATCH_GAP_OVERNIGHT` is on, their last price comes from
Alpaca's overnight feed whenever that trade is fresher than the regular
feed's, tagged "overnight" under the price; the day figure is then the move
since the last regular close. In practice that starts Sunday 20:00 ET (17:00
Pacific). Nasdaq futures open two hours earlier; these are a stand-in, and
overnight trading is thin. The brief and the sweep keep their own
risk and action: theirs, and they can differ from the rules'.

## The price panel (DECISIONS 45, amended 2026-12-01)

On `/watch`, under the board: today's 1m candles for **SOXX** (standing in for the
ICE Semiconductor Index, which Alpaca does not serve: `ICESEMI` answers 403)
and **SOXL**, side by side, each with the regular session's running VWAP
from 09:30 ET, priced at each bar's (high + low + close) / 3. 1m or 5m
candles; the figures are last price, change from the previous session's
regular close, VWAP, and last against VWAP. Refreshes every minute. The
axis reads New York time. The mouse wheel scrolls the page over a chart;
Ctrl and the wheel zoom it, and dragging pans it.

- **Display only.** web-ui's `watch_chart` reads the bars from TimescaleDB
  as the dashboard does; nothing reaches index-watch, a score, the sweep,
  the brief or a grade.
- **Where the bars come from.** SOXX.US is in `instruments.yaml`
  (`factory: false`), so the equity stream subscribes it like SOXL; its bars
  start from the deploy that added it. Being in the registry also lists it
  in the order ticket and the dashboard's quote table.
- **Outside regular hours** the chart shows the latest session with bars
  (pre-market and after-hours included); before 09:30 there is no VWAP yet.

## The stocks' earnings (DECISIONS 45, amended 2026-11-30)

With `WATCH_EARNINGS_ENABLED=true`, index-watch reads Finnhub's earnings
calendar (the shared `FINNHUB_API_KEY`, free tier paced at
`FINNHUB_MIN_INTERVAL_MS`, 1,100) every `WATCH_EARNINGS_REFRESH_MINS` (120),
from a week back to three weeks ahead, and posts the index's names to `POST
/watch/earnings` (table `watch_earnings`, migration 0037; a re-read replaces
the row, so actuals fill in after a report).

- **Heads-up:** an `earnings` event the weekday before each report not yet
  out (or on the day, if first seen then), titled e.g. "NVDA REPORTS
  TOMORROW AFTER THE CLOSE · 8.21% OF THE INDEX". It notifies the phone only
  for a name of `WATCH_EARNINGS_NOTIFY_WEIGHT` (2) percent of the index or
  more; lighter ones are on the page. "The day before" is the session before,
  by the broker's calendar (see "The market calendar").
- **Result** (operator 2026-12-01): an `earnings` event once Finnhub has the
  actual EPS or revenue, for a report dated today or back to the previous
  session, titled e.g. "NVDA BEAT · EPS 0.85 VS 0.8 EST · 8.21% OF THE
  INDEX". BEAT, MISSED or MET ESTIMATES is judged on EPS (revenue when EPS has
  no estimate; REPORTED when neither has one). The detail carries EPS and
  revenue against their estimates, with the surprise recomputed here. Dedupe
  `earnings-result:<SYM>:<date>`, so one per report even if Finnhub revises
  the figures. Same notify rule as the heads-up. **It lags the release** by
  Finnhub's fill-in time plus up to `WATCH_EARNINGS_REFRESH_MINS`, so an
  after-close report usually arrives that evening or the next morning; it is
  not a news alert.
- **Read by** the sweep and the brief (`earnings` in their snapshots) and the
  page's Earnings panel (`GET /watch/earnings`). Not by the rules' scores.
- **Logs:** `kubectl -n trading logs deploy/index-watch | grep earnings`
  (`heads_up`, `results`, `new` per read).

## The funds' flows (DECISIONS 45, amended 2026-11-30)

SOXL (role `fund`) and SOXS (role `inverse`, from `WATCH_INVERSE_SYMBOLS`)
are on the board for their flows only: relative volume and volume alerts.
Their move and gap alerts stay off, and their price reaches no model, score
or grade.

With `WATCH_SHORT_VOLUME_ENABLED=true`, index-watch fetches FINRA's daily
short-sale volume file (`WATCH_SHORT_VOLUME_URL`, `{date}` as YYYYMMDD) for
every watched name:

- today's file after `WATCH_SHORT_VOLUME_AFTER_ET` (18:15; FINRA posts by
  18:00 ET), and the last `WATCH_SHORT_VOLUME_BACKFILL_DAYS` (30) days core-api
  lacks, `WATCH_SHORT_VOLUME_PER_TICK` (3) files a tick;
- a weekday with no file (a holiday) is not asked for again until restart;
- a file whose layout changed is an error in the heartbeat, never zeros.

Stored in `watch_short_volume` (migration 0036) via `POST
/watch/short-volume`; `GET /watch/short-volume/days` lists the dates held;
`GET /watch/flows` is what the page, the sweep and the brief read. The
`/watch/flows` also carries "INDEX STOCKS": the same share for the index's
stocks, weighted by the index weights, against each name's own prior
average, with the weight covered and the heavy names (the ten heaviest)
that rose and fell most. A name with no row on the latest day is left out.
Each figure is the share of **off-exchange** volume that was short sales (FINRA's
facilities only, not the exchanges, not short interest), shown against the
fund's own prior average. In leveraged funds most of it is market makers
hedging.

## The 30-minute sweep (DECISIONS 45, W5)

**Closed days (version 9, 2026-12-06).** While the market is closed and
today's session has not begun (weekends, holidays, before 04:00 ET), the
board's change reaches the model as `since_last_close_pct`: the move since
the last regular close, mostly after-hours trading, not a session's change.
On a day with no session at all, a sweep still runs and shows on `/watch`,
but a changed action is never a recommendation, so nothing reaches the
phone over a weekend from the sweep.

With `WATCH_SWEEP_ENABLED=true` (core-api) and `SWEEP_WORKER_ENABLED=true`
(agent-runner), a model gives the desk a read: risk level, action
(long-only), horizon, a thesis, evidence for and against, what would make it
wrong, and how long it holds.

- **When:** core-api decides. Every `WATCH_SWEEP_INTERVAL_MINS` (30); sooner
  when a notifying event or news triaged major or negative arrives, but
  never within `WATCH_SWEEP_MIN_GAP_MINS` (10) of the last. The worker polls
  `POST /watch/sweep/claim` every `SWEEP_WORKER_POLL_MS` (30 s) and gets 204
  until one is due.
- **Tier:** frontier (Opus 5.5) when a page or major/negative news woke it,
  else cheap (Haiku 5.5).
- **What it reads:** a snapshot core-api freezes at the claim (stored in
  `watch_sweeps.input`): the latest scores, the board's figures, six hours of
  event titles, twelve hours of triage labels and notes. Never a vendor
  headline.
- **Recommendation:** when the action differs from the last finished
  sweep's, core-api stores a recommendation with source `sweep`, priced from
  the board, graded like the rules' and counted apart in the Track record.
- **Cost:** a cheap read is about a tenth of a cent, a frontier one about 4
  cents. Per sweep `SWEEP_RUN_CAP_CHEAP_USD` ($0.05) and
  `SWEEP_RUN_CAP_FRONTIER_USD` ($0.50); per New York day the sweep's own
  `WATCH_SWEEP_DAILY_COST_CAP_USD` ($5) inside the desk's $10. A claim
  refused for budget is a 409 and the worker waits for the next day.
- **Lease:** a claimed sweep not reported in `WATCH_SWEEP_LEASE_SECS` (300)
  fails at its cap (`lease_lapsed`) at the next claim.

Routes: `POST /watch/sweep/claim`, `/watch/sweep/{id}/report`,
`/watch/sweep/{id}/fail` (service); `GET /watch/sweeps?limit=`. Table
`watch_sweeps` (migration 0034). The panel is under Desk read on `/watch`.

The prompt and models are part of the sweep's pre-registered definition: a
change to either starts a new `sweep` record (log it in the
pre-registration first).

## The daily brief (DECISIONS 45, W6)

With `WATCH_MORNING_ENABLED=true` (core-api) and `MORNING_WORKER_ENABLED=true`
(agent-runner), a brief is written each Pacific day from
`WATCH_MORNING_HOUR_PT` (5:00): a headline, a summary, risk level, what
happened overnight, what to watch today, and the risks. It reports what the
watch, the rules and the sweep already said and makes no call of its own:
no action, nothing recommended or graded from it.

- **When:** core-api decides; the worker polls `POST /watch/morning/claim`
  every `MORNING_WORKER_POLL_MS` (60 s). Up to three attempts a day, ten
  minutes apart; the first written one is the day's. Every day, weekends
  included. Turned on after 5:00, the first brief is written at once.
- **What it reads:** the last 24 hours, frozen in `watch_morning.input`: the
  latest scores, the board without SOXL's row, event titles, triaged news
  (not `none`) as labels and notes, sweep reads, recommendations with their
  grades on the composite. No vendor headline, no SOXL price.
- **Cost:** the frontier tier (Opus 5.5), about ten cents; per brief
  `MORNING_RUN_CAP_USD` ($0.50), per day inside the desk's $10.
- **Lease:** `WATCH_MORNING_LEASE_SECS` (300); a lapsed attempt fails at its
  cap at the next claim.

Routes: `POST /watch/morning/claim`, `/watch/morning/{id}/report`,
`/watch/morning/{id}/fail` (service); `GET /watch/morning?limit=`. Table
`watch_morning` (migration 0035). The panel is the top of the desk section
on `/watch`.

## The take on a page (W3, 2026-12-03)

Operator 2026-12-03: "Review on page alerts". When the watch sends a PAGE
(a down gap of 4% or more, a severe move, major negative news), a frontier
model writes a short take, and the bot sends it after the page, **silently**
(the page already rang): what it means for the index's stocks, up to three
things that would confirm it, and up to three that would undo it.

- **A read, never a recommendation.** No action, no grade; neither the sweep
  nor the rules read it. Labelled "A model's read, not a recommendation."
- **Who picks:** core-api (`watch/review.rs`): the oldest page under
  `WATCH_REVIEW_MAX_AGE_MINS` (60) old with no finished review, one at a
  time, two attempts five minutes apart, never a fund's own page, at most
  `WATCH_REVIEW_DAILY_MAX` (6) a New York day. The snapshot: the page, the
  scores, the board (no fund price), the last six hours' other events and
  triaged news, earnings, the calendar.
- **One take a wave (2026-12-06):** a page is taken up once it is
  `WATCH_REVIEW_SETTLE_MINS` (2) old, together with every other page from
  the `WATCH_REVIEW_WAVE_MINS` (10) after it (a dozen at most); the take
  covers them all and the phone message names them ("one take on 5 pages:
  …"). A page a take covered is never taken up again. On 2026-12-04 the
  six takes, the whole day's allowance, went on one market-wide gap by
  06:37 PT. Each stock's row now carries `index_weight_pct`: those six
  takes all said the weight was not in the snapshot.
- **Who writes:** agent-runner's review worker (`watch/review.rs`,
  `prompts/watch_review.md`), the frontier tier, one strict retry, polling
  every 20 seconds (`REVIEW_WORKER_POLL_MS`).
- **Cost:** `REVIEW_RUN_CAP_USD` ($0.50) a take; the reviews' own
  `WATCH_REVIEW_DAILY_COST_CAP_USD` ($2) a day, within the desk's $10.
- **Stored:** `watch_reviews` (migration 0039); read with
  `GET /watch/reviews` (`?after_id=` for the bot's cursor).
- **Arming:** `WATCH_REVIEW_ENABLED` and `REVIEW_WORKER_ENABLED` together
  (`check_overlay_policy.py`), devbox only.

## Off-exchange prints (W8, 2026-12-03)

Operator 2026-12-03: "Collect and show only". The index's stocks ride the
equity SIP socket (`FEED_PRINTS_SYMBOLS`, devbox only), and feed-handlers
counts their trades without publishing them (`services/feed-handlers/src/
prints.rs`): per stock today, all prints and those reported off-exchange
(Alpaca exchange code `D`: FINRA's facilities, where dark pools and
internalizers report), and blocks of at least `FEED_PRINTS_BLOCK_NOTIONAL_USD`
($1M), the three largest kept.

- **Read:** feed-handlers `GET /prints`, passed through by core-api as
  `GET /watch/prints` (503 when it cannot be read, never "no prints"); the
  "Off-exchange prints today" panel on `/watch`, with the index-weighted
  off-exchange share.
- **Display only.** No model, score, alert or recommendation reads it. A
  print has no side.
- **In memory.** Counts reset each New York date; a restart counts from then
  (the panel says since when). The trades come through the shared decoder, so
  prices and sizes are decimals; corrections are not applied to the counts.
- **Risk to watch:** more trades on the one socket raise Alpaca's slow-client
  (407) risk. Watch `feed_reconnects_total`, `feed_prints_counted_total` and
  the stream's lag after arming; delete `FEED_PRINTS_SYMBOLS` from the devbox
  overlay to turn it off.

## Turning it on (devbox)

The devbox overlay sets `INDEX_WATCH_ENABLED`, `WATCH_TRIAGE_ENABLED`,
`TRIAGE_WORKER_ENABLED`, `WATCH_DESK_ENABLED`, `WATCH_SWEEP_ENABLED`,
`SWEEP_WORKER_ENABLED`, `WATCH_MORNING_ENABLED` and `MORNING_WORKER_ENABLED`
to true. `scripts/check_overlay_policy.py` fails if
any other overlay does, arms the triage queue without its worker, or the
sweep's schedule without its worker (or without the desk). The
watch uses the host's existing `ALPACA_KEY_ID`/`ALPACA_SECRET_KEY` and
`BOT_SERVICE_TOKEN`; the worker uses `ANTHROPIC_API_KEY`. No new secret.

**The phone needs telegram-bot armed** (`TELEGRAM_ENABLED=true` in the devbox
overlay), which needs `TELEGRAM_BOT_TOKEN` and `TELEGRAM_OPERATOR_USER_ID` in
the capybara-paper environment (`docs/runbooks/telegram-bot.md`). Until then,
events are on `/watch` only.

The watched names are `WATCH_SYMBOLS` and `WATCH_FUND_SYMBOLS` in base
`kustomization.yaml`: the constituents the desk's studies use (DECISIONS 41)
less SKHY, which has no bars on Alpaca.

## Cost

Vendor: three or four Alpaca data calls a tick, about 2,200 a day, far under
the account's pacing. LLM: two cheap-tier calls a news item (paraphrase,
label), about a tenth of a cent at the configured prices; a few hundred items
is well under a dollar a day, under a $10 cap. The budget line on `/watch`
shows the day's spend.

## Checking it

- `/watch`'s jump bar shows "Last tick … ago" under 3 minutes, the session phase, and
  when news was last polled. "has not run on this host" means
  `INDEX_WATCH_ENABLED` is off; a red chip means the heartbeat is over 10
  minutes old (the phone says `INDEX WATCH NOT TICKING`).
- `kubectl -n trading logs deploy/index-watch` logs each tick's new events
  and news, and any step that failed (retried next tick).
- `kubectl -n trading logs deploy/agent-runner | grep 'triage worker'`:
  each item's labels and cost.
- `kubectl -n trading logs deploy/index-watch | grep 'short volume'`: each
  FINRA file stored, with its row count.
- `kubectl -n trading logs deploy/agent-runner | grep 'sweep worker'`: each
  sweep's tier, action, risk and cost.
- `kubectl -n trading logs deploy/agent-runner | grep 'morning worker'`: each
  brief's day, risk and cost.

## Stopping it

Set the three flags to false in the devbox overlay and merge. Or, for the
session only: `kubectl -n trading set env deploy/index-watch
INDEX_WATCH_ENABLED=false` (and `TRIAGE_WORKER_ENABLED=false` on
agent-runner); a deploy restores the overlay. The sweep alone:
`WATCH_SWEEP_ENABLED=false` on core-api (the worker then gets 204 and idles)
and `SWEEP_WORKER_ENABLED=false` on agent-runner. The brief alone:
`WATCH_MORNING_ENABLED=false` on core-api.
