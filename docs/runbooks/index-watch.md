# Index watch: 24-hour monitoring of the SOXL desk's underlying stocks

DECISIONS 44, phase 1. The desk is paused; this watches the SOXX constituents
and SOXL around the clock and tells the operator when something goes wrong.
**Alerts only:** nothing here can place, block or change an order.

## Shape

| Piece | What it does |
|---|---|
| `services/index-watch` | A batch job (vendor access through `context-sources`, never a model). Every `WATCH_TICK_SECS` (120): core-api's session phase, one Alpaca snapshot call for every name, one news call for the whole set, and once a New York day 60 daily bars a name. Detects moves, gaps and heavy volume against each name's 14-session ATR, posts them and the news to core-api, and replaces the board. |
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
| `gap` | The day's first pre-market trade, and the first regular trade before 10:00 ET, vs the last close: `WATCH_GAP_ATR` (1.5). Each judged once a day. | Down: WARN, PAGE at 2×. Up: board only. |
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
  today in regular hours.
- **News mood**: the last 24 hours' triage labels, positive minus negative
  over all labelled.
- **Stance** by the design's table: risk ELEVATED+ → no new entries;
  direction ≥ `WATCH_DIRECTION_STRONG` (40) → consider an entry; ≤ −40 →
  stay flat; else wait. A new stance that holds `WATCH_STANCE_PERSIST_TICKS`
  (2) ticks becomes a **recommendation** in the Notifications panel.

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

## Turning it on (devbox)

The devbox overlay sets `INDEX_WATCH_ENABLED`, `WATCH_TRIAGE_ENABLED`,
`TRIAGE_WORKER_ENABLED` and `WATCH_DESK_ENABLED` to true. `scripts/check_overlay_policy.py` fails if
any other overlay does, or arms the triage queue without its worker. The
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

- `/watch` shows "Last tick … ago" under 3 minutes, the session phase, and
  when news was last polled. "has not run on this host" means
  `INDEX_WATCH_ENABLED` is off; a red chip means the heartbeat is over 10
  minutes old (the phone says `INDEX WATCH NOT TICKING`).
- `kubectl -n trading logs deploy/index-watch` logs each tick's new events
  and news, and any step that failed (retried next tick).
- `kubectl -n trading logs deploy/agent-runner | grep 'triage worker'`:
  each item's labels and cost.

## Stopping it

Set the three flags to false in the devbox overlay and merge. Or, for the
session only: `kubectl -n trading set env deploy/index-watch
INDEX_WATCH_ENABLED=false` (and `TRIAGE_WORKER_ENABLED=false` on
agent-runner); a deploy restores the overlay.
