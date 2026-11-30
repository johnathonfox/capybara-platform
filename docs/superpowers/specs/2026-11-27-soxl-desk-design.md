# SOXL Desk — dedicated SOXL trading lane (design)

Status: **design; D1 and D2 built, nothing trades.** Written 2026-11-27 with
the operator. Reviewed against the code and SOXL's price history on
2026-11-29; that review reordered the build and corrected several sections
(DECISIONS 36–40, marked where they apply). Build order and tasks: `PLAN.md`
§ "SOXL desk". Binding decisions: DECISIONS 28–43. Anything under "Open
decisions" is a **blocker** for the tasks that need it — stop and ask the
operator; do not pick a value.

## Purpose and scope

The SOXL Desk is a dedicated Capybara lane that trades one instrument, SOXL,
on a schedule, using its underlying semiconductor companies as the signal
source. It replaces manual SOXL trading: once it is live, SOXL trades happen
through the desk or not at all.

**It does**

- Scan SOXL and its underlying companies on fixed schedules, premarket through
  the Asia overnight session.
- Open and exit SOXL positions through a deterministic strategy spec, with
  every position protected by broker-held stops. Adding to a position is
  deferred (DECISIONS 40).
- Size stops and targets from volatility (ATR), and reject targets SOXL's own
  history says are unrealistic.
- Produce a daily brief: run age, institutional flow, upcoming catalysts
  across the underlying companies.

**It never does**

- Place an order from LLM output. Models write briefs, emit advisory signals
  and propose spec changes; the spec decides.
- Trade SOXS or any inverse fund.
- Trade in any account other than the one Alpaca account the platform runs.
- Hold a position without a broker-side stop.

**Success criteria**

- Smaller, steadier gains over months, not large single days.
- No trade outside the spec: zero manual SOXL orders after go-live.
- Max loss per trade and per day enforced by the risk engine, never by memory.

## Build order and the first version (DECISIONS 36)

**Evidence comes before more engine work.** The desk is long-only and flat
before the close, and the hours it would trade have had no upward drift that
can be told from zero. SOXL's daily bars, split into overnight (close to open)
and intraday (open to close):

| Period | Part of day | Average per session | Sum of daily returns | t-stat |
| --- | --- | --- | --- | --- |
| 2016–2026 (2,741 sessions) | Overnight | +0.26% | +723% | 3.35 |
| | Intraday | +0.06% | +171% | 0.65 |
| Since the 2021-08-25 index switch (1,320 sessions) | Overnight | +0.21% | +278% | 1.58 |
| | Intraday | +0.06% | +78% | 0.37 |

A t-stat is the average divided by its own noise; under about 2 it cannot be
told from luck. Intraday still carried about 60% of the price swings. Record,
method and bars: `docs/verification/2026-11-29-soxl-overnight-intraday.md`.

- **What follows:** the desk has no tailwind, so everything it earns has to
  come from timing. That has to be shown before the rest is built.
- **What does not follow:** that the desk should hold overnight. A gap is the
  one loss a stop cannot limit: 34 nights since August 2021 opened more than
  10% down, and the worst since 2016 was −31%. "Overnight holds" stays an open
  decision, now with these numbers.

**The order of work**

| Step | What | Tasks |
| --- | --- | --- |
| 1. Evidence | The window study, judged on the underlying stocks: their index-weighted return over the 7:00am–12:30pm PT window on 1-minute history, and whether each of the five core measures says anything about it, with SOXL reported beside it (DECISIONS 41). Three broker measurements on paper. Pass marks, and the result that stops the build, are written down before the study runs | D14, D15 |
| 2. First version | The smallest desk that enforces the operator's rules, on today's interpreter (table below) | D2–D5, D10, D10c, D10e, D10g, D10j, D10k, D10m, D16–D19 |
| 3. Validate it | Walk-forward backtest with pre-set pass marks, the basket check, the decision-flip count, then the paper period ("Validation and rollout") | D10f, D10p, D10q, D11, D12, then D13 |
| 4. Logged only | The three scores, the sweep, the Desk Mood Index and the price-context level are computed and stored and decide nothing. Each earns authority only by beating the first version in a forward comparison | D10l, D10d, D9, D10o, D7, D8, D10b, D10h |
| 5. Deferred | Adds, trims, moved stops, collared limit orders, and a separate spec kind for the desk | D6, D10n, D20 |

**The first version**

| Part | First version | Later, if earned |
| --- | --- | --- |
| Where the logic lives | The existing `signal_based` spec with additive fields; spec-engine's interpreter, the backtester and the promotion gate as they are | A `desk` spec kind with the pure core and scores (DECISIONS 32, 34) |
| Entry | The core measures the window study supports, as pass/fail signals that must all agree | Scores with weights |
| When | The entry window opens 30 minutes after the open; flat 30 minutes before the session's close, from the market calendar | Overnight holds (open decision) |
| Size | A fixed dollar loss at the stop, against a dollar capital line (DECISIONS 37) | Price-context and data-quality multipliers |
| Stop and target | ATR multiples on daily ATR, bounded by percents (`exit.atr`); one bracket held at the broker. A trailing exit, if used, is the interpreter's own exit on a bar's close | Moving the broker's stop itself, tighten only |
| Position changes | One bracket in, the whole position out | Adds and partial exits as separate brackets (DECISIONS 40) |
| Loss limits | A daily stop and a drawdown kill in dollars on SOXL's own P&L, checked in the spec and again in the order path | |
| LLM lane | Runs in shadow | `block` and `reduce` |

This reorders the build; it does not withdraw the rest of this document. The
sections below describe the full design, and each says where the first
version stops short of it.

## Fit with the platform's principles

The desk is a new lane inside capybara-platform, not a separate system, and it
bends none of CLAUDE.md's nine principles. Where a principle limits an idea,
the limit wins.

| Principle | What it means for the desk |
| --- | --- |
| 1. LLMs propose, deterministic systems execute | "Manages the position" means a strategy spec run by bot-runtime. The LLM side writes the brief, emits advisory `desk.signals.v1` messages and proposes spec changes; an admin activates specs. |
| 2. One order path | Desk orders go gateway → OMS → risk engine → Alpaca like every other bot. |
| 3. Contracts first | New signals, ATR exits and new topics are additive: optional fields added in place on the v0.2 spec (as `side` was; shipped for ATR exits in D2) and new versioned topics. Nothing existing changes meaning, and v0.2 specs decide identically. |
| 4. Money is never a float | All desk math is `rust_decimal`, including the mood index (DECISIONS 30). |
| 6. Broker-side protection | Every desk position carries a bracket/OCO at Alpaca; the protection sweep re-arms missing stops. |
| 7. Paper is the default | Paper host first; live is a values-file promotion. |
| 8. One interpreter | Desk logic lives in spec-engine (and pure crates it depends on) so backtest and live decide identically. |
| 9. Single operator, single account | The desk sees and trades only the Alpaca account. The operator's Robinhood (IRA and taxable) and Chase accounts are outside it. |

Principle 9 means the platform cannot block an IRA buy or match wash sales
across brokers. A cross-account tax ledger would be a read-only add-on (like
bank-sync) that warns; whether to build it is an open decision. One fact
bears on it: a desk that sells SOXL at a loss on most trading days keeps the
30-day wash-sale window open all the time, so while it runs in a taxable
account, any SOXL purchase in another account lands inside that window. The
ledger's warning would be standing, not occasional. (Not tax advice.)

## Coverage universe

The desk trades only SOXL and watches three rings of companies around it. SOXL
seeks 3x the daily return of the NYSE Semiconductor Index (ICESEMIT), the 30
largest US-listed semiconductor companies
([Direxion](https://direxion.com/product/daily-semiconductor-bull-bear-3x-etfs)).

**Benchmark history.** SOXL and SOXS switched from the PHLX Semiconductor
Sector Index to the ICE (now NYSE) Semiconductor Index on 2021-08-25
([NYSE Arca bulletin](https://www.nyse.com/publicdocs/nyse/markets/nyse-arca/rule-interpretations/2021/NYSE%20Arca%20Equities%20RB-21-075.pdf));
SOXX switched on 2021-06-21. Any backtest or statistic reaching before
2021-08-25 mixes two different indexes and must say so; between 2021-06-21 and
2021-08-25 SOXX and SOXL tracked different indexes. Exact historical
constituents and weights of ICESEMIT are licensed ICE data and are not in the
stack: until they are, historical breadth uses today's SOXX holdings and is
labelled survivorship-biased.

**Reuse the ETF look-through.** `PLAN.md` § "ETF look-through" (design
`2026-10-24-etf-lookthrough-design.md`) already reads a fund's holdings:
iShares' SOXX `latest-holdings.csv` parses (30 equities, weights summing to
100%, one session behind), and the Finnhub calendar fix (F-47) is done. Its
S2 (fund identity + leverage registry `contracts/registry/funds.yaml`) and S3
(holdings adapters) are the desk's Ring 1 source. **Build Ring 1 on those
tasks; do not write a second holdings loader.** Known gap from that work: TSM,
ASML and four other foreign listings are not in the Finnhub calendar.

**Ring 1 reference: index top ten** (Direxion, index data as of 2026-09-30;
weights drift — the desk reads them from the holdings source, never from this
table)

| Company | Index weight |
| --- | --- |
| Intel | 9.61% |
| Advanced Micro Devices | 9.29% |
| Micron Technology | 7.95% |
| Nvidia | 7.40% |
| Broadcom | 6.78% |
| Marvell Technology | 4.46% |
| Applied Materials | 3.99% |
| KLA | 3.97% |
| Analog Devices | 3.92% |
| Lam Research | 3.90% |

**How each ring is used**

| Ring | Members | Used for |
| --- | --- | --- |
| 1. Index constituents | All 30, weighted by index weight | Breadth (share above VWAP and their 20-day average), weighted move vs SOXL's implied move, earnings calendar |
| 2. Supply chain outside the index | SK Hynix and Samsung (Korea session), TSMC (Taiwan session and ADR) | Overnight read before the US open. **No data source yet:** nothing in the stack carries Korean or Taiwanese quotes (open decision) |
| 3. Demand side | Hyperscalers' capex: Microsoft, Alphabet, Amazon, Meta | Catalyst calendar only (earnings dates, capex guidance); never a price signal |

Rings 2 and 3 feed the brief and schedule gates (e.g. no new entries into a
hyperscaler print). Only Ring 1 feeds a deterministic signal, because it is
what SOXL holds.

## Components

Four parts in two lanes; only the deterministic lane can reach a broker.

```
 DETERMINISTIC LANE (executes)                LLM LANE (proposes only)

 [Market + overnight data]
   Alpaca SIP: SOXL trades, bars for 30 names
   Asia sessions: SK Hynix, Samsung, TSMC
            |
            v
 [Desk scan jobs, scheduled] ---- facts ----> [agent-runner (LLM)]
   breadth, ATR, trend age,                     30-min sweep fires desk.signals.v1
   VWAP/volume flow, md.mood.v1                 writes the brief, proposes specs
   writes facts; never orders                        |                 |
            |                                        | signals         v
            v                                        |      [Admin activation]
 [SOXL desk spec in bot-runtime] <-------------------+        backtest + paper gates
   spec-engine decides entries,  <----- new spec version ---- operator approves
   and exits (same interpreter
   as the backtester)
            |
            v
 [core-api risk engine -> gateway -> OMS]
   caps, kill switches, the one order path
            |
            v
 [Alpaca] bracket/OCO stops held at the broker
```

Scan jobs follow "only batch jobs touch vendors"; agent-runner stays the only
place an LLM is called.

**Data path (DECISIONS 38).** SOXL keeps the path every traded equity has: its
trades stream in and the consolidator builds its bars. The 30 index names are
inputs only, and they arrive as Alpaca's own minute bars, not as trades. In
the week of 2026-11-23 SOXL printed about 3 million trades a day and NVDA 4–9
million (the trade counts on Alpaca's daily bars); the equity stream and its
trade store were sized for the registry's five equities and up to 20 followed
names. The inputs are registry entries marked
input-only, generated from the holdings file and never tradable. The
followed-equities list (capped at 20, the operator's own) is not used for
them.

## Schedules

Six fixed passes per trading day. Times are Pacific on a full session. The two
gates that can trade are defined against the session itself, read from the
market calendar (DECISIONS 38), so they hold on early closes and need no
daylight-saving arithmetic:

- **The entry window opens 30 minutes after the regular open**: 7:00am PT.
  Operator rule: nothing is entered earlier.
- **The desk is flat 30 minutes before the session's close**: 12:30pm PT on a
  full day, 9:30am PT when the market closes at 1:00pm ET (as on 2026-11-27).
  A fixed 12:30pm PT would fall after an early close. The position would then
  be held past the close (over a weekend, on the day after Thanksgiving), its
  bracket legs expired, behind a re-armed stop that cannot limit a gap.

| Pass (PT, full session) | What runs | Can it trade? |
| --- | --- | --- |
| Prior evening: Korea 9:00–15:30 KST, Taiwan 9:00–13:30 local | SK Hynix/Samsung and TSMC session read. Scheduled in each exchange's own time: neither keeps daylight saving, so the Pacific hour moves (Korea is 4:00pm–10:30pm PST, 5:00pm–11:30pm PDT). No data source yet (open decision) | No; writes the overnight brief section |
| 5:00am | Premarket: SOXL and Ring 1 gaps, news, catalyst calendar | No |
| 6:30–7:00am | Open: watch only, opening range forms | No (the entry window is not open) |
| 7:00am–12:30pm, each decision bar | Position manager: entries and exits (adds are deferred, DECISIONS 40) | Yes, inside the spec's limits |
| 12:30pm (30 minutes before the close) | Flatten check: positions not allowed overnight are closed | Exits only |
| 1:15pm | Post-close: run age, breadth, P&L, next-day brief | No |
| Around the clock | Risk monitoring (DECISIONS 42): bars, gaps, halts and data quality in every tradable hour (4:00am–8:00pm ET); news, including the dark stretch | Never enters. Alerts and `block`s the next session; exits a held position only if overnight holds are allowed |

The bar-by-bar pass is bot-runtime evaluating the spec on each bar close
(`schedule.evaluate: on_bar_close`, exists today). Other passes are scheduled
jobs producing data and briefs, never orders.

**1-minute or 5-minute decision bars** is a question for the window study
(D14), not a settled choice. The broker's stop acts on every trade either way.
Five-minute bars cut the number of decisions fivefold and blunt the 2–7% of
live 1-minute bars that arrive short of prints (F-36).

## Sentiment sweep and desk signals (DECISIONS 29, corrected by 39)

Every 30 minutes an LLM sweep scores news, price action and risk for SOXL and
all 30 index names, then fires a message. A message can only make the desk
more cautious; the desk enters on its own rules alone. The agent never trades;
the message never carries an order. **In the first version the sweep runs in
shadow** (DECISIONS 36): every message is stored and compared with what the
desk did, and none acts.

**Two tiers**

| Tier | Runs | Does | Model |
| --- | --- | --- | --- |
| 1. Triage | When the news poll finds new articles or a deterministic trigger fires, and every 30 min regardless, around the clock (DECISIONS 43) | One batched call over all 31 symbols: news since last run, move vs ATR, volume vs normal; sentiment score and risk flag per symbol | Low-cost model through the router (DeepSeek) |
| 2. Deep analysis | Only when triage flags a symbol | Full context on flagged names; written risk assessment for the brief | Claude |

**What wakes the models (DECISIONS 43).** A batch job polls the Alpaca news
API every 2 minutes with no model involved, deduplicates against what triage
has already seen, and wakes triage when new articles arrive for SOXL or a
constituent. The deterministic monitor (D21) also wakes it on a significant
event. Starting triggers, tuned on paper:

- a top-10 name moves more than 1.5 ATR, or SOXL more than 1 ATR, within 30
  minutes;
- a gap at 4:00am or at the open beyond a set ATR multiple;
- a trading halt or limit band on SOXL or a top-10 name;
- volume several times its usual rate for the minute of day.

A 30-minute check runs whether or not anything woke it, so a silent sweep is
told apart from a quiet market. A story or event already escalated is not
escalated again.

Escalation from triage to deep analysis (starting values): a top-10 name
moves more than 1.5 ATR; an earnings/guidance surprise; export-control or
legal news; a symbol's sentiment flips sign.

**Message: `desk.signals.v1`** (new versioned topic; decimals as strings)

| Field | Meaning |
| --- | --- |
| `signal_id`, `ts_event_ns`, `ts_recv_ns`, `seq` | Identity and timing, as every bus message carries |
| `status` | `running`, or `off` with a reason (`config` or `budget`). Sent every sweep, whether or not there is an action, so the desk can tell a sweep that is off on purpose from one that has gone silent |
| `expires_at_ns` | After this the desk ignores the message; default 30 minutes |
| `action` | `block`, `reduce`, `consider_entry`, or none. `consider_entry` is logged only |
| `symbol_scores` | Per symbol: sentiment (−1 to 1), risk flag, index weight |
| `weighted_sentiment` | Index-weighted score — **recomputed by Rust** from `symbol_scores` |
| `confidence` | Model's confidence; informational only |
| `reasons` | Short paraphrased text for the brief and audit log; never parsed for numbers |
| `horizon` | `intraday`, `1-5d`, `2-4w` or `1-3m`; a signal never controls another horizon. A flat-daily desk can act only on `intraday`; the longer horizons are stored |
| `thesis`, `supporting_evidence[]`, `contrary_evidence[]` | Named indicators with an observation each; evidence is checked against the desk's own values, never trusted |
| `invalidation_conditions[]` | What would make the thesis wrong; logged, and the desk may test them deterministically |
| `model`, `model_version`, `prompt_version`, `input_snapshot_id`, `raw_response_ref` | Audit and replay; a message missing any of them is rejected. `input_snapshot_id` is the sweep snapshot's id |

**Sweep snapshots.** The sweep has its own cycle: each wake and each 30-minute check. Each sweep reads
one frozen snapshot, made by the same builder as the decision cycle's
(DECISIONS 34, 38), and stamps its id on the message. A message is valid while
it carries the latest sweep snapshot's id and has not expired. Decision cycles
last a minute and a model call takes longer than that, so tying a message to
"the current decision cycle" would reject every message on arrival.

**Rust-side checks before acting**

1. The message carries the latest sweep snapshot's id and is inside
   `expires_at_ns`.
2. `block`: no new entries until it expires.
3. `reduce`: by rule only, never a market sell beyond the rule. Until the
   order path can move a stop or sell part of a position (DECISIONS 40),
   `reduce` is recorded and treated as `block`.
4. `consider_entry`: stored beside the desk's own verdict at that moment, for
   the forward comparison. It is never an input to an entry.
5. Numbers in the message are ignored ("never trust model-stated numbers");
   the index-weighted sentiment is recomputed in Rust.
6. Every rejection logged with its reason.

**Authority is one-sided**

| Action | Effect |
| --- | --- |
| `block` | Immediate: no new entries until it expires |
| `reduce` | Immediate: tighten the stop to a set ATR multiple or trim a set share, once the order path can do either; until then, as `block` |
| `consider_entry` | None. Logged for the comparison |

A message can make the desk more cautious on its own; never more aggressive.

**Sweep states**

| State | How the desk knows | Effect |
| --- | --- | --- |
| Running | A `status: running` message inside the last 60 minutes | Messages apply as above |
| Off on purpose | `status: off` (`config` or `budget`), or the sweep is disabled in this environment's values file | The desk trades on its own rules |
| Silent | The sweep is configured on and no status message has arrived for 60 minutes | `block` (fail closed) |

The first draft of this section treated "budget spent" and "sweep down" as one
state with two different effects; the table above is the correction. Whether
the live host runs the sweep at all is an open decision: every LLM worker is
paper-host-only by CI policy today (`scripts/check_overlay_policy.py`).

**Guards**

- News text is untrusted data: length-capped and paraphrased before any model
  sees it (legacy lesson).
- A separate daily LLM budget for the desk; when spent, the sweep reports
  `off` with reason `budget`.
- Models are compared forward only. A model has already read the history a
  backtest would replay, so a backtest of its messages tests memory, not
  judgement. The comparison restarts when a model or prompt version changes.

## Desk Mood Index — self-computed Fear & Greed (DECISIONS 30)

A 0–100 market mood score built from the seven indicators CNN's Fear & Greed
Index uses, computed by the platform so it is reproducible and backtestable.
Named the Desk Mood Index so nobody mistakes it for CNN's number. CNN does not
publish its weighting ([CNN](https://money.cnn.com/data/fear-and-greed/)); the
scoring here is the desk's own.

| Indicator (CNN's definition) | Desk measure | Data source | Intraday? |
| --- | --- | --- | --- |
| Market momentum: S&P 500 vs 125-day average | SPY vs its 125-day average | Alpaca bars | Yes |
| Market volatility: VIX | VIX vs its 50-day average | FRED `VIXCLS` (daily); intraday source TBD | Source needed |
| Safe haven demand: bonds vs stocks, 20 trading days | TLT vs SPY 20-day return | Alpaca bars | Yes |
| Junk bond demand: junk vs investment-grade spread | HY OAS − IG OAS (daily); HYG vs LQD ratio intraday | FRED `BAMLH0A0HYM2`, `BAMLC0A0CM`; Alpaca bars | Proxy |
| Stock price strength: 52-week highs vs lows | Count over the scanner's US universe | Alpaca bars, universe-facts | Yes (incremental) |
| Stock price breadth: McClellan Volume Summation | Advancing − declining volume, summed | Alpaca bars | Yes (incremental) |
| Put/call options, 5 days | 5-day put/call volume ratio | Not in the stack yet | No — excluded until sourced |

**Scoring:** each indicator percentile-ranked against its own trailing
one-year history (0 = most fearful, 100 = most greedy); score = equal-weighted
average of the indicators available. Fewer than five available: no score.

**Packaging:** a dedicated, pure library crate — typed inputs in, component
scores and composite out; no network, vendor client or clock inside. Fetching
stays in batch jobs through `crates/context-sources` (the only crate allowed
the vendor clients). In-house `rust_decimal`, in the style of spec-engine's
indicators. No Rust crate computes a stock Fear & Greed composite, and the
open-source indicator crates use `f64`. `ta` (ta-rs) or `yata` may be added as
**test-only dev-dependencies** to cross-check ATR, moving averages and volume
indicators within a tolerance.

**Cadence: every 1-minute bar.** Deterministic; costs compute, not LLM spend.

- Event-driven on `md.bars.1m.v1` bar close; timestamped from the bar, never
  the wall clock, so replay reproduces every value.
- Incremental: highs/lows and breadth update per symbol as its bar arrives; no
  full-universe rescan each minute.
- Published on new topic `md.mood.v1` with `ts_event_ns`, `ts_recv_ns`, `seq`
  and a per-component flag: live vs carried from the prior close.
- Consumed smoothed: the desk acts on a short moving average (5 bars to start)
  or a move past a set threshold, never a single print. Older than two bars =
  no signal.
- Authority as signals: extremes may tighten stops or block adds; never open a
  trade. Whether extremes predict anything for SOXL is a walk-forward
  question.
- First version: computed and stored only; it decides nothing (DECISIONS 36).

**History for analysis.** Every `md.mood.v1` message is kept as a time series,
following `consolidator`'s pattern (TimescaleDB hypertables + `retention.rs`).

| Layer | Stored | Kept |
| --- | --- | --- |
| `mood_1m` hypertable | Composite, each component's raw value and percentile, live/carried flags, `seq` | 1 year to start |
| Continuous aggregates | 5-minute, hourly, daily OHLC of the score | Daily forever; others TBD |
| Derived trend features | Change over 30 min / 1 day / 5 days; slope; days in current regime | Computed on read |

Agents read it through a new `mcp-server` tool beside `get_bars` that returns
the Rust-computed trend features plus a small window — never thousands of raw
rows. The backtester reads the same table.

## Position management rules

Every rule is a spec field the risk engine or spec-engine enforces. Numbers are
starting values to backtest, not settled choices.

| Rule | Starting value | Origin |
| --- | --- | --- |
| Stop distance | k × ATR(14) on daily bars, k tuned; bounded by a percent (`exit.atr`) | SOXL ATR(14) ≈ $10–11 at ≈ $35 on 2026-11-27; a fixed-% stop inside one day's range is hit by noise. The spec names the ATR's timeframe (D2c): D2's ATR uses the spec's own bars |
| Target realism gate | Reject a target above the 90th percentile of SOXL's best move within the hold the spec allows | For a flat-daily desk the hold is hours, so the percentile comes from 1-minute history (D5). The multi-day figures (SOXL daily closes since 2016: within 12 trading days, median peak +12%, top 10% +33%, top 1% +63%; a double within 8 days never happened) apply only if overnight holds are allowed |
| Time exit | Close after N bars held, N tested | For a flat-daily desk this falls within the session. The operator's ~12-day average run is a multi-day figure; verify it against history before it is used |
| Adds | Deferred (DECISIONS 40). When built: at most one per position, dollar-capped, in its own bracket; the added shares come off on a momentum fade or within 60 minutes | Operator rule 2026-11-27; the order path cannot yet be relied on to hold two brackets on one position |
| Position size | A fixed dollar loss at the stop, against a dollar capital line (DECISIONS 37). Amounts: **open decisions** | Operator's $10k trading cap; basis decided 2026-11-29 |
| Daily loss | A daily stop in dollars on SOXL's own P&L: close, enter nothing more that session, reset at the next open | Replaces `daily_loss_kill_pct` for the desk; that field measures whole-account equity and halts the version (DECISIONS 37) |
| Drawdown | A drawdown kill in dollars on SOXL's own P&L: flatten and halt until a person re-arms | DECISIONS 37 |
| Overnight | Flat 30 minutes before the session's close unless the spec explicitly allows a hold | Operator's flat-daily rule; swing holds are an open decision (evidence under "Build order and the first version") |
| Oversized multi-day holds | Not allowed unless the operator explicitly changes this rule | Operator rule 2026-10-21 (no "Hercules" holds) |
| Inverse funds | The desk never trades SOXS, and the order path refuses a SOXS opening order from anyone (DECISIONS 37) | Operator rule |
| Averaging down | Only when written into the spec before entry | Operator rule |

## Limits (DECISIONS 37)

The desk's limits are dollar limits on SOXL, checked in the spec and again in
the order path. A limit only the bot enforces on itself is one bug away from
not existing.

| Limit | Measured on | In the spec (spec-engine) | In the order path (core-api) |
| --- | --- | --- | --- |
| Loss at the stop | Shares × (entry − stop), dollars | Sizing: shares = the risk amount ÷ the stop distance, floored to whole shares; the smallest of every cap wins | |
| Position cap, the cash line | SOXL position value, dollars | One of sizing's caps | Refuses an order that would take SOXL above it. This is "no margin" |
| Daily stop | SOXL's realized plus open P&L since the session opened, dollars | At the limit: close the position, enter nothing more that session, reset at the next open | Refuses opening SOXL orders once the day's realized SOXL loss reaches it |
| Drawdown kill | SOXL P&L below its high-water mark since arming, dollars | Flatten and halt until a person re-arms. No new spec version is needed | |
| Session window | The market calendar | The entry window and the flatten | Refuses opening desk orders outside it |
| Instrument reservation | | | While the desk is armed: an operator's opening order on SOXL is refused, and a service order on SOXL must carry the desk's strategy id. An opening order on SOXS is refused from everyone. A closing order always passes |

- **Why not the existing kill switches.** They compare whole-account equity
  with the broker's prior-close equity (`spec-engine/src/risk.rs`,
  `GET /account/equity`). A deposit hides a loss, a withdrawal reads as one,
  and another strategy's position moves the desk's limit (BACKLOG F-49). A
  tripped kill also halts the version until a new one is activated, so one bad
  day would end the desk until a new spec was promoted.
- **Where the numbers come from.** SOXL's P&L is read from core-api's fills
  ledger (the one behind `/strategies/{id}/pnl`), never from account equity.
- **The order path refuses; it never resizes** (F-11). Its checks are keyed on
  the instrument, so the risk validator stays blind to the caller
  (`risk/request.rs`: `strategy_id` is metadata and must not influence risk).
  The reservation rules sit in `submit::http`, which already tells an operator
  from the service principal. Every bot shares one service token today, so
  the strategy-id check is only as strong as that; a credential of the desk's
  own is the stronger form.
- **A close is never refused.** The operator can always get flat, on the
  ticket or with `/admin/panic`.
- **Before the desk is armed on an account,** that account holds no SOXL and
  no SOXS. The desk adopts whatever SOXL position it finds and closes whole
  positions, so shares that are not its own would be managed and sold as if
  they were.
- The amounts are open decisions.

## Price-context risk — sizing only (DECISIONS 31)

Three price-context measures feed one rule: when the move is stretched or
fragile, the desk trades smaller. They never force an exit, never skip a stop,
never permit an unplanned add, and never size above the base.

**Underlying risk level** (normal / elevated / high), computed each bar from
the 30 index constituents:

| Measure | What it catches | In the code today |
| --- | --- | --- |
| Extension in ATRs: each constituent's distance above its 20- and 50-day average, in ATRs, index-weighted | Moves that ran too far too fast | Partly: idea-scout's `move_too_extended_atr`, `run_too_extended` |
| Narrowing leadership: index near its high while fewer constituents are near theirs | Rallies carried by a few names | No |
| Concentration: share of the index's recent gain from its top 3 holdings | The same, weighted by index weight | No; needs holdings (ETF look-through S3) |
| Earnings clustering: several top-10 holdings reporting inside the hold | Stacked event risk | Partly: the look-through's earnings flag |

| Level | Effect |
| --- | --- |
| Normal | Base size |
| Elevated | Size × 0.75 (starting value) |
| High | Size × 0.5 (starting value); no adds |

**Why not "near the peak = high risk":** SOXL daily closes since 2017 do not
support it as a direction call. Days within 20% of the 52-week high returned a
median +10.9% over the next 60 trading days and ended higher 60% of the time.
What is worse near highs is the size of a drop when one comes (worst 10%:
−52% within 60 days), so this measure shrinks size rather than calling a top.

**Drawdown context** (informational; may allow a modestly wider ATR stop, never
a skipped stop or an add). Measured on the underlying index's distance below
its 52-week high, not SOXL's price — a 3x fund's price drifts down with
daily-reset decay.

| SOXL below 52-week high | Days | 60-day median return | Ended higher | Median further dip first |
| --- | --- | --- | --- | --- |
| 0–20% | 1,086 | +10.9% | 60% | −19.5% |
| 20–40% | 539 | +20.6% | 71% | −13.9% |
| 40–60% | 385 | −0.2% | 50% | −25.5% |
| 60–80% | 287 | +6.4% | 54% | −24.5% |
| 80%+ | 133 | +32.3% | 79% | −18.8% |

The 80%+ group comes from about three episodes (March 2020, June 2022 – January
2023, April – May 2025), all in a decade when semis recovered: three data
points, not 133. (Computed 2026-11-27 from Alpaca daily bars, all adjustments,
2016-01-04 onward; everything before 2021-08-25 is SOXL on its old index.)

**Time and volume at price:** a profile of minutes and volume traded per price
band, used to place stops just beyond heavily traded bands and to sanity-check
targets against bands that capped past rallies. Deterministic, in the
indicator crate.

**Gate:** none of these change sizing live until walk-forward tests show high
readings came before larger drops. In the first version the level is computed
and stored only (DECISIONS 36).

## Desk page (`/desk`)

A dedicated, read-only web-ui page for the desk, **SOXL only**: what it
recommends, what it decided and why, and what it traded. It shows no other
instrument's strategies, positions or P&L (the operator, 2026-11-28: "just
for soxl"); Ring 1 constituents appear only as the inputs behind a SOXL
decision. It places no orders and changes no
settings; the kill switch stays on `/admin/panic`, linked from the page.
Positions, orders and equity are shown account-wide and labelled so
(principle 9); since the desk is the only SOXL lane (DECISIONS 28, 33), the
account's SOXL position is the desk's. While the scores and the sweep are
logged only (DECISIONS 36), their panels show stored values that decided
nothing, and say so.

| Panel | Shows | Source |
| --- | --- | --- |
| Status bar | Paper or live; desk active, paused or killed; net revenue today and since start; data quality state; price-context risk level; smoothed Desk Mood Index; next scheduled pass | Desk state, `md.mood.v1` |
| Position | Account-wide SOXL position, broker-held stop and target, size vs the cap, unrealized P&L | Existing positions and protection views |
| Recommendations | Each `desk.signals.v1` message: action, horizon, thesis, evidence for and against, invalidation conditions, expiry; the desk's verdict (acted, rejected, expired) with the rule that decided it; shadow-mode messages marked as shadow | Decision log |
| Scores and decisions | Direction, relative value and risk with per-input contributions and horizons; each cycle's decision, including NO TRADE with its reasons and any timeframe conflict | Decision log |
| Trade history | Desk orders and fills, newest first: side, size, fill vs decision-time mid (slippage), stop and target, realized P&L, and a link to the decision that placed it | Existing `strategy_pnl` and order views, filtered to the desk's strategy |
| Daily brief | The latest brief: overnight Asia read, catalysts, risk notes | agent-runner brief output |
| Charts | SOXL with entries and exits marked; Desk Mood Index history | Bars, `mood_1m` aggregates |

The operator asked for a very detailed status: why, trading and revenue
(2026-11-28). Three panels carry that in depth.

**Why: the desk's current stance, in plain words.** One block at the top:
"Flat: direction +12 (1-5d) but risk ELEVATED from narrowing leadership; adds
blocked until 11:30am PT; last sweep `block` on export-control news, expires
11:05am." It is rendered by deterministic templates from the decision log's
rule outcomes and score contributions, never written by a model; any LLM
thesis it quotes is shown as quoted and labelled as the model's view. Below
it, every rule evaluated in the latest cycle with pass or fail and the value
it saw (window open, data quality, spread, cash line, caps, daily loss,
risk level, signal expiry, confirmation checks), so "why not" is as visible
as "why".

**Trading: each trade in full.**

| Field | Meaning |
| --- | --- |
| Entry | Time, price, size, decision-time mid, slippage; the scores, risk level and signal (if any) behind it |
| Adds | Each add with its own stop and how it came off |
| Exit | Time, price, slippage, and the reason: stop, target, time exit, `reduce`/`block`, the flatten before the close, the daily stop, the drawdown kill |
| Hold | Duration; maximum adverse and favourable excursion while open |
| Result | Realized P&L in dollars, percent and R (multiples of the planned risk) |
| Audit | Link to the decision and replay record |

**Revenue: what the desk earns, net of what it costs.**

| Measure | Windows |
| --- | --- |
| Realized and unrealized P&L; equity curve | Today, week, month, year to date, since start |
| Costs: commissions and fees, slippage cost, and the desk's LLM spend (triage, deep analysis, briefs) | Same windows |
| **Net revenue** = P&L − all costs above | Same windows |
| Win rate, average win and loss, expectancy, profit factor, max drawdown, time in market | Since start and rolling 30 days |
| Benchmarks: SOXL buy-and-hold, cash, and the deterministic-only shadow run over the same period | Since start |

LLM spend is counted as a cost of the desk, so the page answers directly
whether the sentiment sweep pays for itself. Tax lots and wash-sale effects
are out of scope here: the desk sees only the platform's account (principle
9).

Every row in Recommendations, Scores and Trade history links to its replay
record, so any decision can be traced from the message that suggested it to
the fill. The page reuses `/factory/:id`'s strategy P&L and working-orders
views rather than writing new ones.

## Gaps vs current code

Re-checked against `4721a49` (2026-11-29, the D2 branch). First checked
against `5a0e2c6` (2026-11-01).

| Need | In the code today | Change required |
| --- | --- | --- |
| ATR | `crates/indicators::atr` (Wilder), shared by trade-idea, idea-scout and spec-engine | Done (D1) |
| ATR-multiple stops/targets | Optional `exit.atr` on v0.2 (see "ATR exits as built"), measured on the spec's own bars | Paper check (D15); a named ATR timeframe (D2c) |
| The five core measures | Signals: `sma_cross`, `rsi_threshold`, `zscore_reversion`, `news_sentiment`, `funding_rate_extreme` | EMA slope, ADX, breadth, SOXX/QQQ ratio slope, ATR% and realized volatility as pass/fail signals; only those the window study supports (D3) |
| Multi-instrument inputs | A spec trades its universe; each symbol's bar is decided as it arrives; the backtester takes one symbol | Input-only instruments (D2b); one snapshot builder with a deadline rule (D10k); the backtester merges input streams |
| Input data path | The equity stream carries trades only, one subscription per symbol; the registry has 7 instruments; the followed list is capped at 20 | Alpaca's minute-bar channel for inputs; input-only registry entries generated from holdings (D17) |
| Session gates | `schedule.sessions` is `regular` or `extended`; `common::session` has fixed windows and, on purpose, no holidays or early closes | A market calendar file; an entry window and a flatten defined against the session (D16) |
| Sizing | `fixed_fraction` and `vol_target`, both a fraction of whole-account equity | A fixed dollar loss at the stop against a dollar capital line (D18) |
| Loss limits | Kill switches on whole-account equity against the prior close; a kill halts the version until a new one is activated; core-api's risk engine checks one order at a time and is built not to see who sent it | A daily stop and a drawdown kill on SOXL's own P&L (D18); the same limits in the order path, keyed on the instrument (D10e) |
| Instrument reservation | `factory: false` keeps the strategy factory off SOXL and SOXS; the order ticket still takes both | Order-path rules (D10e) |
| Position changes short of a full close | A bot's only reducing action closes the whole position; core-api has no call to change a resting order; a bracket's legs reserve every share | Three paper measurements (D15) before adds, trims or moved stops (D6, D10m) |
| Entry order type | Bots send market orders; the risk engine refuses a plain limit that is already marketable | The first version keeps market orders; collars need their own rule (D10n) |
| Backtest fills | A stop or target exit is decided on a bar's close; no resting order is simulated (BACKLOG F-48) | Simulate the broker-held legs against each bar's range (D19) |
| Position state across restarts | A restarted runner re-adopts a position with its holding age at zero and without the levels resolved at entry | Lifecycle state stored in core-api and re-read at boot (D10m) |
| Trading halts | The stream subscribes to trades only | Status and limit-band channels for SOXL (D10c) |
| Decision record | One log line per bar (`driver::decision_log`), not stored | Decision log and replay (D10g) |
| Target realism gate | None | Validation at spec registration, recomputed from history (D5) |
| Fund holdings | ETF look-through S0–S1 done; S2–S3 open | Finish S2–S3 (D4, shared with the committee) |
| LLM workers on the live host | Every LLM worker is paper-host-only (`scripts/check_overlay_policy.py`) | Open decision: the live host and the sweep |
| Trend age, VWAP, RVOL, OBV | idea-scout `run_too_extended`, `move_too_extended_atr` (filters only) | Research candidates: computed and stored, deciding nothing (D10l) |
| Scale-in with its own exit | One entry per signal | Deferred (D6) |
| SOXL in the idea funnel | Swing funnel drops ATR(14) > `IDEA_SWING_MAX_ATR_PCT` (10%); SOXL ≈ 30% | Desk bypasses the swing funnel; the funnel keeps its gate |
| Brackets, protection sweep, overnight-gap risk, paper host, promotion | Exist, verified on paper | None |

### ATR exits as built (D2, 2026-11-29)

An optional `exit.atr` block on the v0.2 spec, added in place like `side`
rather than a v0.3: a new version would have touched every `AnySpec::V2`
match (41 sites in 11 files) to carry one optional field.

```json
"exit": {
  "stop_loss_pct": 4, "take_profit_pct": 10, "trailing_stop_pct": 6,
  "atr": { "period": 14, "stop_loss_mult": 1.5, "take_profit_mult": 3, "trailing_stop_mult": 2 }
}
```

- **Each leg is the nearer of two.** `multiple × ATR(period)` from the
  decision close, or the leg's percent, whichever is closer. The percent stays
  the outer bound, so a multiple needs its percent twin (the schema and
  `Interpreter::new` refuse one without it), and `stop_loss_pct` is still the
  worst-case loss the promotion gate reads.
- **Resolved once, at entry.** spec-engine computes the legs on the deciding
  bar and carries them in `Intent::Enter::exit_override`. bot-runtime prices
  the broker-held bracket from them and the backtester its fills, so the stop
  at Alpaca is the stop the interpreter evaluates.
- **A bounded window.** The ATR is Wilder's over the last `4 × period + 1`
  bars only, so a backtest that started years ago and a runner warmed with 600
  bars compute the same number.
- **No ATR, no entry.** Until the window fills (or if it never moved), an ATR
  spec does not enter: it was written for ATR geometry. A position first seen
  in the broker's context after a restart falls back to the percents, which
  are never nearer than the ATR legs, so the bracket placed at entry still
  fires first.
- **Promotion gate.** `risk_reward` becomes the lowest ratio any ATR can
  produce: both legs ATR → the smaller of `take_profit_mult / stop_loss_mult`
  and `take_profit_pct / stop_loss_pct`; ATR stop only → the percent ratio;
  ATR target over a percent stop → 0, which fails the 1.5 floor (a quiet tape
  shrinks that target toward nothing). The history-based target realism gate
  (D5) judges what the ATR actually was.
- **Without `exit.atr`, nothing changes:** the override is empty, every
  consumer uses the spec's percents through the same conversions as before,
  and no serialized intent or report gains a key.
- **Two limits, found in the 2026-11-29 review (DECISIONS 38).**
  - The ATR is measured on the spec's own bars. That is right for an hourly
    or daily spec; a 1-minute desk would get a 14-minute ATR where this
    design means daily. `exit.atr.timeframe` is task D2c.
  - The entry intent carries percents of the decision close. The backtester
    applies them to its fill price and bot-runtime to the mark, so the three
    levels can differ by the slip between a close and the next open. D19
    carries the two prices instead.

## Decision model, data quality and audit (DECISIONS 32)

Adopted 2026-11-28 from an external design review ("SOXL / SOXS Deterministic
Trading Intelligence Layer"), adapted to this platform. Three of its elements
conflict with binding rules and are adopted in changed form, listed last.

**First version (DECISIONS 36):** the three scores are computed and stored
each cycle and decide nothing. Entries come from pass/fail signals on the
core measures. The scores take over only if a forward comparison shows they
do better.

**Three separate scores, never blended.** Each is −100 to +100 with its own
confidence and data-quality measure, a per-input contribution breakdown, and a
declared horizon. None is a probability unless calibrated and validated as one.

| Score | Question | Inputs |
| --- | --- | --- |
| Direction | Will the underlying semiconductor index rise or fall over the horizon? | Trend (EMA 5/10/20/50, slope, ROC, ADX, MACD, structure, VWAP) on 5-minute, 30-minute and daily bars; breadth (equal- and index-weighted, % above 20/50-day, advance/decline, 20-day highs/lows, top-5 contribution, dispersion); relative strength vs QQQ and SPY |
| Relative value | Is SOXL cheap or rich against an estimate of its fair value? | Premium/discount to estimated NAV and its change; tracking deviation vs 3x the index's **daily** return; spread; fair-value uncertainty. **Built last, shadow only** (see below) |
| Risk | Is the position acceptable now? | Volatility regime (LOW / NORMAL / ELEVATED / EXTREME from ATR, realized vol, gaps, VIX); event risk; liquidity and spread; exposure; daily loss and drawdown; data quality; broker health; the price-context level (DECISIONS 31) |

A bullish direction score never by itself makes SOXL a buy at today's price,
and **NO TRADE is a first-class outcome** logged with its reasons. Starting
weights inside the direction score are research hypotheses: selected on
training windows only, validated out of sample. Volatility enters as risk, not
direction. Macro context (QQQ/SPY trend, 2- and 10-year yields, DXY, VIX,
MOVE, the economic calendar) is folded into the Desk Mood Index and the event
calendar rather than built as a separate score; any input (oil included) joins
only if an ablation test shows it adds value.

**Decision policy (intent, not unconditional rules):**

| Direction | Relative value | Risk | Decision |
| --- | --- | --- | --- |
| Strong bullish | Fair or cheap | Acceptable | Consider a SOXL entry, sized by DECISIONS 31 |
| Strong bullish | Rich | Acceptable | Wait; do not chase |
| Any | Any | ELEVATED / EXTREME | Shrink or no new entries |
| Bearish | Any | Any | Shrink, go flat, or `block`; **never SOXS** |
| Neutral or conflicting horizons | Any | Any | No trade |
| Any | Any | Data UNRELIABLE / UNAVAILABLE | No new risk |

A timeframe conflict (daily trend down, intraday up) is flagged and blocks
entries on the longer horizon's thesis. Hysteresis, persistence and cooldowns
damp flip-flopping but never delay a stop, a hard risk exit or the kill switch.

**Data quality is a subsystem.** States: GOOD (normal), DEGRADED (lower
confidence, smaller allowed size), UNRELIABLE and UNAVAILABLE (no new risk;
existing positions keep broker-held stops). Tracked per input: source and
ingest timestamps, quote age, missing or stale constituents, crossed quotes,
outlier returns, corporate actions (fund and constituent splits), constituent
and weight validity, cross-instrument time sync, session status, vendor
outages. Missing data is never filled with zero; any imputation is explicit,
timestamped and lowers confidence.

**Execution quality.** A maximum-spread and minimum-liquidity gate per order;
slippage recorded against decision-time mid, arrival price and fill;
partial fills tracked. Order-book depth, imbalance and cancellation rates are a
later item: they need a depth feed the stack does not have, and SOXL's
liquidity makes spread plus slippage the first-order measure. Nothing infers a
buyer's identity or intent from the book.

**No margin.** The desk trades cash only. The Alpaca accounts are margin
accounts (the paper account's multiplier is 4); a desk order whose cost exceeds
the desk's cash line is refused, and enabling margin for the desk would be its
own decision. The refusal is the order path's SOXL position cap ("Limits",
DECISIONS 37), not a check the bot runs on itself.

**Sizing never happens in the risk engine.** Price-context and data-quality
size cuts are computed by the desk spec's sizing in spec-engine before the
order exists. The risk engine keeps F-11's rule: it refuses orders, it never
resizes them. The order path's instrument limits (DECISIONS 37) follow the
same rule.

**Leverage arithmetic is tested.** Multi-day SOXL returns are never 3x the
index's cumulative return. Tests prove the daily-reset compounding, the
look-through design's decay formula (drag ≈ (L² − L)/2 × variance × n), and
fees/financing where data allows, against recorded SOXL and index history.

**Audit and replay.** Every cycle persists: the input snapshot reference, data
quality states, raw and normalized indicator values, score contributions,
config hash and code commit, the LLM message (model, prompt version, raw
output, parsed form) with its validation result and disagreement reasons, every
risk rule outcome, and intended order, fills, rejects and slippage. Any past
decision replays exactly from stored inputs. LLM agreement between models is
not treated as independent evidence; disagreements are recorded.

**Adopted in changed form**

| External design said | Conflict | Adopted as |
| --- | --- | --- |
| SOXS entries on a bearish read | DECISIONS 28, operator's standing rule | Bearish = shrink, flat or `block` |
| Parallel paper portfolios on equal capital | Principle 9: one broker account | Deterministic runs in the backtester. Model runs forward only, in a shadow simulator beside the paper desk (DECISIONS 39): deterministic only; plus the triage model; plus Claude; plus both; cash baseline |
| LLM `VETO` only requests review | Weaker than DECISIONS 29 | `block` and `reduce` act at once; nothing an LLM sends can loosen a limit |

**Relative value, built last.** Large ETFs like this one usually trade very
close to NAV, and the stack has no intraday indicative value. The score is
built after everything else, runs in shadow, and earns any authority only if
backtests show SOXL premiums or discounts mattered at the desk's horizon. When
fair-value uncertainty exceeds the measured deviation, the deviation is
ignored. Official NAV, indicative value and the desk's own estimate are kept
distinct.

## Revision 2 adoptions (DECISIONS 34)

Adopted 2026-11-29 from the external review's Revision 2 ("SOXL / SOXS
Deterministic Trading Intelligence Layer", rev. 2), adapted to this platform.
Where this section and an earlier one differ, this one wins. The 2026-11-29
review corrected several items here (DECISIONS 36, 38, 39, 40); each is
marked.

**One frozen snapshot per cycle.** The Rust ingestion side is the only market
data and news broker. Each cycle it freezes an immutable `MarketSnapshot`
(`snapshot_id`, clock timestamp, filtered SIP state, the processed news
bundle, regime labels), and both the deterministic core and the LLM analysts
read that same snapshot. Agents never fetch prices or news themselves (already
the platform rule: only feed handlers and batch jobs touch vendors).

- **The sweep has its own snapshot (DECISIONS 39).** A `desk.signals.v1`
  message must carry the latest sweep snapshot's id. This sentence first said
  "the current cycle's", which would reject every message: decision cycles
  last a minute and a model call takes longer.
- **One builder (DECISIONS 38).** The same code builds every snapshot, for
  live and for the backtester, with a deadline rule for inputs that arrive
  late, and the as-decided snapshot is kept.

**A pure decision core.** Signal engine, recommendation validator and risk
and lifecycle manager are pure functions of `(&MarketSnapshot,
&PortfolioState, TimestampUtc) -> DecisionArtifact`: no I/O, no system clock,
no async runtime. Newtypes make unit mistakes compile errors: `Price`,
`ShareQty`, `BasisPoints` (all `rust_decimal`, principle 4), `Score` clamped
to −100..+100 and `Confidence` in 0..1 (also decimal, so replay is
bit-for-bit across hosts), `TimestampUtc`, `DataQualityState`. These types
arrive with a spec kind of the desk's own, if the scores earn one (DECISIONS
36). The first version runs on spec-engine's existing interpreter, which
already has no I/O, clock or randomness.

**A minimal orthogonal core first.** Phases 1–2 score only five measures, one
per market dimension: price vs 20-period EMA plus its slope (trend); ADX(14)
(trend strength); equal- vs index-weighted constituent breadth
(participation); the slope of the constituents' index-weighted composite
against QQQ (relative strength; first written as the SOXX/QQQ ratio, replaced
by DECISIONS 41); ATR(14) as % of price plus 10-session realized volatility
(volatility). Every other indicator in this spec is a research
candidate that joins only after an ablation test shows it adds value out of
sample. In the first version these five are pass/fail signals, and only the
ones the window study supports are used (DECISIONS 36).

**Volatility sizes, it does not predict.** Volatility is out of the direction
score. Size is inverse-volatility: a fixed dollar risk per 1 × ATR(14) move,
so when realized volatility doubles, size halves. The final size is the
smallest of: the volatility-targeted size, the price-context multiplier
(DECISIONS 31), the data-quality cut, the position-size limit (open decision)
and the desk's cash line. Computed in spec-engine; the risk engine only
refuses (F-11). The first version's form of this is a fixed dollar loss at an
ATR stop ("Limits", DECISIONS 37).

**Relative value becomes a dislocation gate.** At the desk's cadence, fair
value arbitrage belongs to authorized participants and market makers, so the
module only blocks entries: when the spread blows out, when SOXL deviates
abnormally from 3 × the index's daily return or from SOXX, or in illiquid
extended hours. It never generates an entry.

**Position lifecycle.** An explicit state machine:

| State | Leaves when |
| --- | --- |
| FLAT | An entry passes every gate → PENDING_ENTRY |
| PENDING_ENTRY | Filled → OPEN; not filled within its window → FLAT |
| OPEN | Add allowed → SCALING; trim, time stop, stop, target, `reduce`, flatten or kill → TRIMMING or EXITING |
| SCALING / TRIMMING | Fill done → OPEN |
| EXITING | Flat → COOLDOWN |
| COOLDOWN | Cooldown elapsed → FLAT |

**First version (DECISIONS 40):** FLAT → PENDING_ENTRY → OPEN → EXITING →
COOLDOWN. SCALING and TRIMMING wait for the broker measurements (D15).
Lifecycle state (the entry time, the levels resolved at entry, the cooldown's
end) is stored in core-api and re-read at boot, so a restart resets nothing.
Today a restarted runner re-adopts a position with its holding age at zero.

Every entry inherits its signal's horizon as a time stop: at the deadline the
position is flattened or explicitly re-underwritten, never left to drift.
ATR trailing stops and partial profit-taking at set R multiples are allowed;
an automatic trim fires if volatility expands sharply against the position.
(Partial exits, trims and moving the broker's stop are deferred: DECISIONS
40. When they are built, a partial exit is its own bracket placed at entry,
so no share is ever without a stop, and a stop may only tighten.)
Intraday-horizon positions are flat 30 minutes before the session's close,
12:30pm PT on a full day (the operator's rule, earlier than the review's
3:55pm ET). Multi-day holds, if ever allowed (open decision), size down or
flatten ahead of top-weight constituent earnings and tier-1 macro releases
(CPI, FOMC, payrolls); hard stops do not protect against overnight gaps.
There is no SOXL↔SOXS flip: the only opposite of long is flat.

**Order tactics.** The design's direction: entries and planned exits use
marketable limits collared at a set distance from the NBBO, and hard risk and
kill-switch exits use an escalating limit (collared limit, re-price after N
seconds, then market if still unfilled), so an emergency exit never hangs in
a fast selloff. **First version (DECISIONS 40):** market orders in regular
hours, as every bot sends today, with slippage measured on paper. Collars
wait, because the risk engine refuses a plain limit that is already
marketable (`risk::validate::marketability`) and they need their own rule
there. The broker-held bracket (principle 6) stays the protection while a
position is open.

**News pre-processor (deterministic, in the ingestion layer).** Before any
model sees news: deduplicate syndicated and reworded stories within a rolling
window; drop automated price-recap articles ("why X is moving today"); tag
each item with the constituent's weight tier, **derived from current index
weights**, not a fixed list (the review's list omits Intel, the largest
holding); store `published_at` and `ingested_at` so late headlines are flagged
as likely priced in. Text stays untrusted data: length-capped and paraphrased
(legacy lesson).

**What the models see.** The processed news bundle, the event calendar and the
deterministic regime labels ("Daily trend: BULLISH", "Vol regime:
ELEVATED"), never raw intraday bars, which invite after-the-fact stories about
recent candles. The directional thesis is generated **blind to open
positions**, so the model cannot defend a losing trade; a separate, structured
invalidation check asks only whether new catalysts break an open position's
written thesis.

**Data quality, added checks:** WebSocket heartbeat age, crossed or zero-size
quotes, abnormal spread spikes, outlier prints, trade-condition filter
anomalies, news ingestion lag. UNRELIABLE or UNAVAILABLE allows no new risk;
existing positions keep their broker-held stops, and the configured response
(hold with closer monitoring, or flatten) depends on the fault's severity.
Trading halts and limit-up/limit-down bands on SOXL are read from the feed's
status and limit-band channels, which the stream does not subscribe to today.
A halted or band-limited SOXL allows no new risk, and a broker stop cannot
fill while trading is halted (DECISIONS 40).

**Bar parity: one trade filter, live and historical.** Live bars already come
from one filter: the consolidator builds minute bars from SIP trades using
`marketdata::eligibility::minute_bar` (F-25), which decides each print's
eligibility from its sale conditions and tape. Historical history does not:
`tools/backfill` loads Alpaca's own pre-aggregated `/v2/stocks/bars`, whose
condition rules may differ. Before any backtest result counts as evidence,
the difference has to be shown not to matter. How was re-decided on
2026-11-29 (DECISIONS 38): see "Backtest and live see the same thing".

**Unchanged from earlier decisions:** no SOXS (DECISIONS 28); comparison runs
are never in parallel accounts, and there is no GPT in the router (principle
9, DECISIONS 32); `block` and `reduce` act immediately once the sweep has
authority (DECISIONS 29, 39).

## Backtest and live see the same thing (DECISIONS 38)

A backtest counts as evidence only if it sees what the live desk would have
seen and fills what the broker would have filled. Five gaps found on
2026-11-29, each with its fix:

| Gap | Today | Fix |
| --- | --- | --- |
| The broker's stop and target | The backtester exits only when a bar closes through a level. The broker's stop fires on any trade through it, and its target fills on any touch (BACKLOG F-48) | After an entry fills, simulate its resting stop and target against each later bar's low and high, before the interpreter's own close-based exits. Stop first when one bar holds both. The entry intent carries the two prices fixed at entry (D19) |
| Inputs that arrive late | Live, each symbol's bar is decided as it arrives, so a breadth reading would use whichever of the 30 names had reported. The backtester has every bar | One snapshot builder for live and backtest. A cycle decides when every input's bar for that minute has arrived or a deadline has passed. A name that missed is marked missing, counted by the data-quality gate, and never silently carried forward. The backtester applies the same rule, including minutes in which a name did not trade (D10k) |
| The bars a decision used | 2–7% of live 1-minute bars arrive short of prints, and the nightly repair replaces them with Alpaca's (F-36). Alpaca also revises its bars later | The as-decided bars are stored with the decision and never rewritten. The repair keeps correcting the stored series (D10k, D10g) |
| The clock | `common::session` has fixed windows and, on purpose, no holidays or early closes. A flatten at a fixed 12:30pm PT falls after a 1:00pm ET close | A market calendar file (holidays, early closes), written from Alpaca's calendar by a batch job and validated in CI. The spec's entry window and flatten are minutes after the open and before the close, read from it. Live and backtests load the same file; a date missing from it allows no entry (D16) |
| ATR's timeframe | D2 measures ATR on the spec's own bars: a 1-minute desk would get a 14-minute ATR, and the design means daily | `exit.atr.timeframe` names it; the interpreter is fed that timeframe's bars, and warm-up reaches far enough back: 57 daily bars for ATR(14), against a 600-bar seed (D2c) |

**Bar parity, re-decided.** DECISIONS 34 required historical bars to match
live bars' trade filter, and on 2026-11-29 the operator first chose to rebuild
history from trades. Two findings changed that the same day:

- **What was measured.** The differences between live and stored bars came
  from prints lost in the live stream and from Alpaca revising its bars
  afterwards (`docs/verification/2026-10-15-f36-slow-client.md`). Rebuilding
  history through the same filter addresses neither.
- **The size.** In the week of 2026-11-23 SOXL printed about 3 million trades
  a day and NVDA 4–9 million. Five years of all 31 names is on the order of
  ten billion prints (a rough estimate, from an unusually heavy week).

So, in order:

1. **Count decision flips.** Replay the first version's rules over the paper
   period twice, on the bars as seen live and on the repaired bars, and count
   the decisions that differ. This measures what matters: whether bar
   differences change what the desk does (D10p).
2. **Rebuild SOXL alone** from historical trades through
   `marketdata::eligibility::minute_bar`, only if flips appear. SOXL is where
   stops and fills are priced.
3. **The 30 inputs use Alpaca's own bars**, live and historical alike, so both
   sides come from one vendor's aggregation. What remains (a late revision) is
   covered by the flip count.

## Basket backtest (DECISIONS 35)

A robustness test for any strategy spec: run it on each constituent of the
index the desk trades, then combine the results by index weight. It answers
whether a strategy's logic holds across the companies SOXL is made of, or only
fits one price series. Asked for by the operator on 2026-11-28; specified
here, not built.

**What it does.** The backtester today runs exactly one symbol per spec
(`run::resolve_single_symbol` refuses more). Basket mode is an outer loop: for
each constituent in a weights file, substitute the symbol, run the same
single-symbol backtest with the same costs and fill model, and keep each
`Report`. Nothing inside the engine changes, so it stays the one interpreter
(principle 8).

```
backtester --spec desk.json --basket weights.csv --from 2021-08-25 --to ...
weights.csv: instrument_id, weight, as_of   (from the ETF look-through's SOXX holdings)
```

**What it reports.**

| Output | Meaning |
| --- | --- |
| Weighted averages | Net return, expectancy, win rate, profit factor, average max drawdown, each weighted by index weight |
| Worst case | Worst single-name drawdown; weighted drawdown of the bottom quartile |
| Breadth of the edge | Count of profitable names, and the share of index weight they make up |
| Concentration | Share of the weighted result coming from the top 3 names |
| Coverage | Per name: bars available vs the window; weights renormalized over names with history |
| Per-name table | Each constituent's full report |
| Comparison | The same spec's SOXL backtest over the same window, beside the basket |

**Rules.**

- **A check, never a substitute.** A weighted average of 30 independent
  strategy runs is not what SOXL does: trades are path-dependent and SOXL is
  3 × the index's daily return. The SOXL backtest remains the primary result;
  the basket test can only veto (a strategy whose edge exists in one or two
  names, or in little index weight, fails robustness).
- **Exits must scale with volatility.** Fixed-percent stops mean different
  things on a calm and a volatile name. Specs using only fixed-percent exits
  are marked "not comparable across names"; ATR-multiple exits (`exit.atr`,
  D2) make the comparison fair.
- **Weights are today's.** The weights file is the current SOXX holdings, the
  best available proxy for ICESEMIT; applying it to past years is
  survivorship-biased and the report says so. Names without history for part
  of the window are reweighted over the years they exist. Windows before
  2021-08-25 are on SOXL's old index and labelled.
- **History has to be loaded.** All constituents need bars for the window.
  `tools/backfill --load-followed` already loads history for followed
  equities; the basket either follows the constituents or loads them by an
  explicit list. Bar-parity rules above apply.
- **Costs per name.** Each run uses the same fee and slippage settings; names
  with wider spreads are not given SOXL's costs.

**Gate use.** In the desk's rollout (step 3), a strategy passes robustness when
its basket result is positive after costs, its edge is not concentrated (top
3 names below a set share), and profitable names carry at least a set share of
index weight. Thresholds are set before the first run, not after.

## Validation and rollout

Each step has a gate; failing it sends the desk back one step. Reordered
2026-11-29 (DECISIONS 36): evidence first, and a pass mark is a number written
down before a run, never after.

0. **Evidence.** The window study (D14) and the broker measurements (D15).
   Gate: the study's pass marks. A fail stops the build or returns the design
   to the operator; it is not tuned around.
1. **Observe only.** Data quality, the core measures and the research
   candidates, the three scores, the Desk Mood Index, the price-context level
   and the sweep's messages are computed and stored, with no orders, so their
   values can be checked against independent sources. They keep running this
   way beside the first version.
2. **First-version engine.** Additive `signal_based` fields (input
   instruments, the core measures as signals, session gates, fixed-risk
   sizing, the daily stop and drawdown kill), the calendar file, the limits in
   the order path, the snapshot builder, resting-leg simulation in the
   backtester, golden fixtures from captured bars, property tests on new risk
   paths, leverage-arithmetic tests. Gate: CI green; existing specs still
   decide identically; every order-path change verified on the paper account.
3. **Backtest.** SOXL 1-minute history, walk-forward with parameters fixed
   before each window, realistic spread/slippage/partial fills, the broker's
   legs simulated, sensitivity and ablation per measure, and the basket check
   (DECISIONS 35). Rules:
   - Every run of a desk spec is logged (spec hash, window, result), so the
     number of tries is known and the result can be read against it.
   - The most recent six months are held back and run once, at the end.
   - No model runs here: a model has already read this history (DECISIONS
     39).
   - Measured: net return, max drawdown, downside deviation, Sharpe/Sortino
     with caveats, expectancy, profit factor, turnover, time in market, gap
     and tail losses, results by volatility regime. No look-ahead,
     survivorship or revised-data leakage; pre-2021-08-25 windows labelled as
     the old index.

   Gate: the pre-set pass marks (a stated share of windows positive after
   costs and a pooled result whose lower bound clears zero, replacing
   "positive in every window"); max drawdown inside the limits; the basket
   thresholds; a decision-flip count the operator accepts (DECISIONS 38).
4. **Paper.** Paper host (`devbox`) for a fixed 60–90 days, no mid-period
   parameter changes. This is an operations gate:
   - zero unprotected positions on `GET /positions/protection`;
   - flat when required, early closes included;
   - slippage inside the backtest's model;
   - every decision replays from its stored snapshot;
   - the daily stop and the order path's limits each seen to act.

   Results must also sit inside the backtest's range, but the period cannot
   prove an edge. At one trade a day it yields 60–90 trades; telling an edge
   worth a tenth of the planned loss per trade from luck takes about 400
   (taking a trade's result to vary by about one planned loss). The logged
   lanes (scores, sweep, mood, price context) are compared forward here. One
   earns authority only by beating the first version, and its clock restarts
   when its model or prompt changes.
5. **Live, small.** Values-file promotion to `livebox` with a capped capital
   line. Before arming: the account holds no SOXL or SOXS and carries no
   margin debit (the desk adopts whatever SOXL it finds and closes whole
   positions), and the live host's sweep setting is decided. Gate: the
   operator's written go (principle 7; ask before live).
6. **Steady state.** Kill switch takes the desk flat, never larger. Any
   parameter change returns to step 3. Live-vs-paper divergence is
   monitored; critical faults disable new entries automatically.

## Open decisions (blockers — ask the operator)

**Open**

- [ ] **Pass marks and the stop rule.** For the window study (D14):
      decided 2026-11-29, the moderate set (t ≥ 1.5), pre-registered in
      `docs/verification/2026-11-29-d14-window-study.md`. Still open: the
      walk-forward's (D11), set before it runs.
- [ ] **Overnight holds.** Flat daily only, or a hold with an overnight-gap
      budget? The candidates and what history says about each are in the
      table below. (Relates to the no-"Hercules"-holds rule.)
- [ ] **Position size limit.** Basis decided 2026-11-29: a fixed dollar loss
      at the stop (DECISIONS 37). Still open: the amount. The operator's
      figure so far is "something higher than 2%" (2026-11-27), with its base
      not yet stated; the spec needs it as dollars lost at the stop.
- [ ] **Trading capital line.** The $10k cap, or a separate smaller
      allocation? Stated in dollars; it is also the order path's SOXL
      position cap.
- [ ] **Daily stop and drawdown kill.** The two dollar amounts (DECISIONS
      37).
- [ ] **Human approval window.** Approve each live order for the first months,
      or rely on the paper gate and caps?
- [ ] **The live host and the sweep.** Arm the sweep on the live host under
      its own cap, or run live on the desk's own rules only? Every LLM worker
      is paper-host-only today (DECISIONS 39).
- [x] **Desk LLM budget.** Decided 2026-11-29: $10 a day, of which $0.50
      is reserved for triage, so deep analysis cannot spend the overnight
      checks. Estimate at the configured prices: about $1 a quiet day, $4 a
      busy one, $8 if every check escalated.
- [ ] **Mood data gaps.** A source for put/call volume and intraday VIX. The
      two market-wide components (52-week highs against lows, advancing
      against declining volume) also need every listed stock each minute,
      which the desk's own stream does not carry.
- [ ] **Ring 2 data source.** Nothing in the stack carries Korean or
      Taiwanese quotes for the overnight read.
- [ ] **Look-through news source.** The ETF look-through counts Massive's
      per-article sentiment labels; with Massive cancelled, that slice needs
      another source or is dropped.
- [ ] **Depth and NAV data.** Order-book depth and intraday indicative value
      are not in the stack; buy them, or keep those items out.
- [ ] **Basket thresholds.** Maximum share of the weighted result from the top
      3 names, and minimum share of index weight in profitable names.
- [ ] **Lifecycle constants.** Cooldown length after an exit. (The seconds
      before an emergency exit escalates to market wait with collared orders,
      D10n.)
- [ ] **Cross-account tax ledger.** Read-only warning ledger outside the order
      path, or keep tax tracking out of Capybara?

**Overnight holds: the candidates**

| Candidate | Drift it has had | Risk it adds |
| --- | --- | --- |
| Flat daily, as designed | None that can be told from zero | None overnight |
| Flat daily, plus a small overnight position sized so a −30% gap costs one planned stop-out | Part of the overnight average | Gap risk, limited only by size |
| No desk trading unless the window study shows an edge | Not applicable | None |

History, not a forecast: `docs/verification/2026-11-29-soxl-overnight-intraday.md`.

**Decided**

- [x] **Timing.** Started 2026-11-29.
- [x] **Crate layout.** `indicators` plus a separate `market-mood` crate
      (2026-11-29).
- [x] **News source for the sweep.** The Alpaca news API (2026-11-29).
      - During paper, count Alpaca articles per constituent per day, so a
        name the feed covers thinly is visible before the desk relies on it.
      - Finnhub company news (already in the stack) is the fallback for a
        constituent Alpaca covers poorly, fetched by the same batch job; no
        new vendor.
- [x] **Existing SOXL/SOXS factory bots.** SOXL and SOXS are reserved from
      the factory, the factory's schedule is emptied, and a SPY paper brief
      carries the order-path traffic (DECISIONS 33, 2026-11-28).
- [x] **Where the first version's logic lives.** The existing `signal_based`
      spec, extended; the three scores are logged only (DECISIONS 36,
      2026-11-29).
- [x] **Position changes.** One bracket in, the whole position out, until
      three broker measurements are in (DECISIONS 40, 2026-11-29).
- [x] **Clock gates.** Minutes after the open and before the close, from a
      market calendar file (DECISIONS 38, 2026-11-29).
- [x] **Data feed for the index names.** Alpaca SIP: trades for SOXL, the
      minute-bar channel for the 30 inputs (DECISIONS 38, 2026-11-29). Massive
      and the other subscriptions were cancelled 2026-11-06.
- [x] **Bar parity.** First decided 2026-11-29 as "rebuild historical bars
      from trades"; re-decided the same day (DECISIONS 38): count decision
      flips first, rebuild SOXL alone only if flips appear, Alpaca's bars for
      the inputs.

A reading copy of this design, with a diagram, is the Claude Doc "SOXL Desk —
Dedicated SOXL Trading Agent Spec" (brought up to this review on 2026-11-29).
This file carries the task ids, the code references and the decision log;
where the two differ, this file is the design.
