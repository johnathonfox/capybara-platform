# SOXL Desk — dedicated SOXL trading lane (design)

Status: **design, not started.** Written 2026-11-27 with the operator. Build
order and tasks: `PLAN.md` § "SOXL desk". Binding decisions: DECISIONS 28–35.
Anything under "Open decisions" is a **blocker** for the tasks that need it —
stop and ask the operator; do not pick a value.

## Purpose and scope

The SOXL Desk is a dedicated Capybara lane that trades one instrument, SOXL,
on a schedule, using its underlying semiconductor companies as the signal
source. It replaces manual SOXL trading: once it is live, SOXL trades happen
through the desk or not at all.

**It does**

- Scan SOXL and its underlying companies on fixed schedules, premarket through
  the Asia overnight session.
- Open, add to and exit SOXL positions through a deterministic strategy spec,
  with every position protected by broker-held stops.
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
bank-sync) that warns; whether to build it is an open decision.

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
| 2. Supply chain outside the index | SK Hynix and Samsung (Korea session), TSMC (Taiwan session and ADR) | Overnight read before the US open |
| 3. Demand side | Hyperscalers' capex: Microsoft, Alphabet, Amazon, Meta | Catalyst calendar only (earnings dates, capex guidance); never a price signal |

Rings 2 and 3 feed the brief and schedule gates (e.g. no new entries into a
hyperscaler print). Only Ring 1 feeds a deterministic signal, because it is
what SOXL holds.

## Components

Four parts in two lanes; only the deterministic lane can reach a broker.

```
 DETERMINISTIC LANE (executes)                LLM LANE (proposes only)

 [Market + overnight data]
   Alpaca SIP bars: SOXL + 30 index names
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
   adds, exits (same interpreter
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

## Schedules

Six fixed passes per trading day, Pacific time. **Nothing is entered before
7:00am PT** (operator rule, written into the spec's session window).

| Pass (PT) | What runs | Can it trade? |
| --- | --- | --- |
| 4:00pm–10:30pm prior evening (Korea 9:00–15:30 KST) | SK Hynix/Samsung session read; TSMC 5:00pm–9:30pm | No; writes the overnight brief section |
| 5:00am | Premarket: SOXL and Ring 1 gaps, news, catalyst calendar | No |
| 6:30–7:00am | Open: watch only, opening range forms | No (7:00am gate) |
| 7:00am–12:30pm, every 1-minute bar | Position manager: entries, adds, exits | Yes, inside the spec's limits |
| 12:30pm | Flatten check: positions not allowed overnight are closed | Exits only |
| 1:15pm | Post-close: run age, breadth, P&L, next-day brief | No |

The bar-by-bar pass is bot-runtime evaluating the spec on each 1-minute bar
close (`schedule.evaluate: on_bar_close`, exists today). Other passes are
scheduled jobs producing data and briefs, never orders.

## Sentiment sweep and desk signals (DECISIONS 29)

Every 30 minutes an LLM sweep scores news, price action and risk for SOXL and
all 30 index names, then fires a message; the Rust desk trades on it only if
its own rules agree. The agent never trades; the message never carries an
order.

**Two tiers**

| Tier | Runs | Does | Model |
| --- | --- | --- | --- |
| 1. Triage | Every 30 min, 5:00am–1:00pm PT (~17 runs/day) | One batched call over all 31 symbols: news since last run, move vs ATR, volume vs normal; sentiment score and risk flag per symbol | Low-cost model through the router (DeepSeek) |
| 2. Deep analysis | Only when triage flags a symbol | Full context on flagged names; written risk assessment for the brief | Claude |

Escalation triggers (starting values, tune on paper): a top-10 name moves
more than 1.5 ATR; an earnings/guidance surprise; export-control or legal
news; a symbol's sentiment flips sign.

**Message: `desk.signals.v1`** (new versioned topic; decimals as strings)

| Field | Meaning |
| --- | --- |
| `signal_id`, `ts_event_ns`, `ts_recv_ns`, `seq` | Identity and timing, as every bus message carries |
| `expires_at_ns` | After this the desk ignores the message; default 30 minutes |
| `action` | `consider_entry`, `reduce` or `block` |
| `symbol_scores` | Per symbol: sentiment (−1 to 1), risk flag, index weight |
| `weighted_sentiment` | Index-weighted score — **recomputed by Rust** from `symbol_scores` |
| `confidence` | Model's confidence; informational only |
| `reasons` | Short paraphrased text for the brief and audit log; never parsed for numbers |
| `horizon` | `intraday`, `1-5d`, `2-4w` or `1-3m`; a signal never controls another horizon |
| `thesis`, `supporting_evidence[]`, `contrary_evidence[]` | Named indicators with an observation each; evidence is checked against the desk's own values, never trusted |
| `invalidation_conditions[]` | What would make the thesis wrong; logged, and the desk may test them deterministically |
| `model`, `model_version`, `prompt_version`, `input_snapshot_id`, `raw_response_ref` | Audit and replay; a message missing any of them is rejected |

**Rust-side checks before acting**

1. Inside `expires_at_ns` and inside the 7:00am–12:30pm PT window.
2. For `consider_entry`: price action confirms independently (above VWAP,
   Ring 1 breadth above threshold). No confirmation, no trade.
3. Size, stop and target computed by Rust from ATR and caps; numbers in the
   message are ignored ("never trust model-stated numbers").
4. Risk caps, daily loss kill and add rules pass in the risk engine.
5. Every rejection logged with its reason.

**Authority is one-sided**

| Action | Effect |
| --- | --- |
| `block` | Immediate: no new entries or adds until it expires |
| `reduce` | Immediate: tighten the stop to a set ATR multiple or trim a set share; never a market sell beyond that rule |
| `consider_entry` | Only with the deterministic confirmation in check 2 |

A message can make the desk more cautious on its own; never more aggressive.

**Guards**

- News text is untrusted data: length-capped and paraphrased before any model
  sees it (legacy lesson).
- A separate daily LLM budget for the desk; when spent, the sweep stops and
  the desk trades on price rules alone.
- Sweep down or stale > 60 minutes: treated as `block` (fail closed).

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
| Stop distance | k × ATR(14), k tuned | SOXL ATR(14) ≈ $10–11 at ≈ $35 on 2026-11-27; a fixed-% stop inside one day's range is hit by noise |
| Target realism gate | Reject a target above the 90th percentile of SOXL's highest close within the hold window | SOXL daily closes since 2016: within 12 trading days, median peak +12%, top 10% +33%, top 1% +63%; a double within 8 days never happened |
| Time exit | Close after N bars of trend age, N tested | Operator's ~12-day average run; verify against history first |
| Adds | At most one per position, dollar-capped; added shares carry their own tighter stop and come off on a momentum fade or within 60 minutes | Operator rule 2026-11-27 |
| Position size | Trading capital capped at $10k; size from stop distance so one stop-out loses a fixed amount. Exact limit: **open decision** | Operator's $10k trading cap |
| Daily loss kill | Existing `daily_loss_kill_pct` | In the schema today |
| Overnight | Flat by 12:30pm PT unless the spec explicitly allows a hold | Operator's flat-daily rule; swing holds are an open decision |
| Oversized multi-day holds | Not allowed unless the operator explicitly changes this rule | Operator rule 2026-10-21 (no "Hercules" holds) |
| Inverse funds | Never trades SOXS | Operator rule |
| Averaging down | Only when written into the spec before entry | Operator rule |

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
readings came before larger drops.

## Desk page (`/desk`)

A dedicated, read-only web-ui page for the desk, **SOXL only**: what it
recommends, what it decided and why, and what it traded. It shows no other
instrument's strategies, positions or P&L (the operator, 2026-11-28: "just
for soxl"); Ring 1 constituents appear only as the inputs behind a SOXL
decision. It places no orders and changes no
settings; the kill switch stays on `/admin/panic`, linked from the page.
Positions, orders and equity are shown account-wide and labelled so
(principle 9); since the desk is the only SOXL lane (DECISIONS 28, 33), the
account's SOXL position is the desk's.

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
| Exit | Time, price, slippage, and the reason: stop, target, time exit, `reduce`/`block`, 12:30pm flatten, kill switch |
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

Checked against commit `5a0e2c6` (2026-11-01).

| Need | In the code today | Change required |
| --- | --- | --- |
| ATR | `trade_idea::levels::atr` (Wilder) feeds ticket brackets and idea-scout; spec-engine has none | Move to a shared pure crate both use (DECISIONS 30; principle 8) |
| ATR-multiple stops/targets | `Exit` has `stop_loss_pct`, `take_profit_pct`, `trailing_stop_pct`, `time_stop_bars` only | Done in D2: optional `exit.atr` on v0.2 (see "ATR exits as built") |
| Breadth / VWAP / RVOL / OBV signals | Signals: `sma_cross`, `rsi_threshold`, `zscore_reversion`, `news_sentiment`, `funding_rate_extreme` | New signal types fed by Ring 1 bars |
| Multi-instrument inputs | A spec trades its universe; no input-only symbols | Spec field for input instruments separate from the traded one |
| Trend age | idea-scout `run_too_extended`, `move_too_extended_atr` (filters only) | Bars-since-trend-start signal |
| Scale-in with its own exit | One entry per signal | Add semantics + per-lot broker-held stops |
| Target realism gate | None | Validation at spec registration, recomputed from history |
| Fund holdings | ETF look-through S0–S1 done; S2–S3 open | Finish S2–S3 (shared with the committee) |
| SOXL in the idea funnel | Swing funnel drops ATR(14) > `IDEA_SWING_MAX_ATR_PCT` (10%); SOXL ≈ 30% | Desk bypasses the swing funnel; the funnel keeps its gate |
| Brackets, protection sweep, overnight-gap risk, kill switches, paper host, promotion | Exist, verified on paper | None |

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

## Decision model, data quality and audit (DECISIONS 32)

Adopted 2026-11-28 from an external design review ("SOXL / SOXS Deterministic
Trading Intelligence Layer"), adapted to this platform. Three of its elements
conflict with binding rules and are adopted in changed form, listed last.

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
the desk's cash line is refused, and enabling margin for the desk would be its own decision.

**Sizing never happens in the risk engine.** Price-context and data-quality
size cuts are computed by the desk spec's sizing in spec-engine before the
order exists. The risk engine keeps F-11's rule: it refuses orders, it never
resizes them.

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
| Parallel paper portfolios on equal capital | Principle 9: one broker account | Comparison runs in the backtester and a shadow simulator: deterministic only; plus the triage model; plus Claude; plus both; cash baseline |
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
Where this section and an earlier one differ, this one wins.

**One frozen snapshot per cycle.** The Rust ingestion side is the only market
data and news broker. Each cycle it freezes an immutable `MarketSnapshot`
(`snapshot_id`, clock timestamp, filtered SIP state, the processed news
bundle, regime labels), and both the deterministic core and the LLM analysts
read that same snapshot. Agents never fetch prices or news themselves (already
the platform rule: only feed handlers and batch jobs touch vendors). A
`desk.signals.v1` message whose `snapshot_id` is not the current cycle's is
rejected.

**A pure decision core.** Signal engine, recommendation validator and risk
and lifecycle manager are pure functions of `(&MarketSnapshot,
&PortfolioState, TimestampUtc) -> DecisionArtifact`: no I/O, no system clock,
no async runtime. Newtypes make unit mistakes compile errors: `Price`,
`ShareQty`, `BasisPoints` (all `rust_decimal`, principle 4), `Score` clamped
to −100..+100 and `Confidence` in 0..1 (also decimal, so replay is
bit-for-bit across hosts), `TimestampUtc`, `DataQualityState`.

**A minimal orthogonal core first.** Phases 1–2 score only five measures, one
per market dimension: price vs 20-period EMA plus its slope (trend); ADX(14)
(trend strength); equal- vs index-weighted constituent breadth
(participation); SOXX/QQQ ratio slope (relative strength, labelled as a SOXX
proxy for ICESEMIT); ATR(14) as % of price plus 10-session realized
volatility (volatility). Every other indicator in this spec is a research
candidate that joins only after an ablation test shows it adds value out of
sample.

**Volatility sizes, it does not predict.** Volatility is out of the direction
score. Size is inverse-volatility: a fixed dollar risk per 1 × ATR(14) move,
so when realized volatility doubles, size halves. The final size is the
smallest of: the volatility-targeted size, the price-context multiplier
(DECISIONS 31), the data-quality cut, the position-size limit (open decision)
and the desk's cash line. Computed in spec-engine; the risk engine only
refuses (F-11).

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

Every entry inherits its signal's horizon as a time stop: at the deadline the
position is flattened or explicitly re-underwritten, never left to drift.
ATR trailing stops and partial profit-taking at set R multiples are allowed;
an automatic trim fires if volatility expands sharply against the position.
Intraday-horizon positions are flat by 12:30pm PT (the operator's rule, earlier
than the review's 3:55pm ET). Multi-day holds, if ever allowed (open
decision), size down or flatten ahead of top-weight constituent earnings and
tier-1 macro releases (CPI, FOMC, payrolls); hard stops do not protect
against overnight gaps. There is no SOXL↔SOXS flip: the only opposite of long
is flat.

**Order tactics.** Entries and planned exits use marketable limits collared at
a set distance from the NBBO. Hard risk and kill-switch exits use an
escalating limit: collared limit, re-price after N seconds, then market if
still unfilled, so an emergency exit never hangs in a fast selloff. The
broker-held bracket (principle 6) stays the protection while a position is
open.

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

**Bar parity: one trade filter, live and historical.** Live bars already come
from one filter: the consolidator builds minute bars from SIP trades using
`marketdata::eligibility::minute_bar` (F-25), which decides each print's
eligibility from its sale conditions and tape. Historical history does not:
`tools/backfill` loads Alpaca's own pre-aggregated `/v2/stocks/bars`, whose
condition rules may differ. Before any backtest result counts as evidence,
either rebuild historical bars from historical SIP trades through the same
filter, or measure the difference on overlapping days and show it is
immaterial.

**Unchanged from earlier decisions:** no SOXS (DECISIONS 28); comparison runs
live in the backtester and shadow simulator, not in parallel accounts, and
there is no GPT in the router (principle 9, DECISIONS 32); `block` and
`reduce` act immediately (DECISIONS 29).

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

**Gate use.** In the desk's rollout (step 2), a strategy passes robustness when
its basket result is positive after costs, its edge is not concentrated (top
3 names below a set share), and profitable names carry at least a set share of
index weight. Thresholds are set before the first run, not after.

## Validation and rollout

Each step has a gate; failing it sends the desk back one step.

0. **Observe only.** Data quality, raw indicators and the three scores
   computed and stored, with no orders, so their values can be checked
   against independent sources.
1. **Contracts and engine.** Additive v0.2 spec fields (ATR exits done in
   D2; input instruments and new signals next), new topics, golden fixtures from
   captured bars, property tests on new risk paths, leverage-arithmetic
   tests. Gate: CI green and v0.2 specs still decide identically.
2. **Backtest.** SOXL daily and 1-minute history, walk-forward with parameters
   fixed before each window, realistic spread/slippage/partial fills,
   sensitivity and ablation per indicator, and the comparison runs
   (deterministic only vs each LLM vs both vs cash). Measured: net return,
   max drawdown, downside deviation, Sharpe/Sortino with caveats, expectancy,
   profit factor, turnover, time in market, gap and tail losses, results by
   volatility regime, horizon and score. No look-ahead, survivorship or
   revised-data leakage; pre-2021-08-25 windows labelled as the old index.
   Gate: positive expectancy after costs in every window; max drawdown inside
   the risk block; LLM inputs kept only where they improve risk-adjusted
   results rather than just turnover; the basket backtest passes its
   robustness thresholds (DECISIONS 35); bar parity shown (DECISIONS 34).
3. **Paper.** Paper host (`devbox`) for a fixed 60–90 days, no mid-period
   parameter changes; LLM signals in shadow for the first part of the period,
   then live on paper only if shadow results support it. Gate: results within the backtest's range; zero
   unprotected positions on `GET /positions/protection`; flat at day end where
   required.
4. **Live, small.** Values-file promotion to `livebox` with a capped capital
   line. Gate: the operator's written go (principle 7; ask before live).
5. **Steady state.** Kill switch takes the desk flat, never larger. Any
   parameter change returns to step 2. Live-vs-paper divergence is
   monitored; critical faults disable new entries automatically.

## Open decisions (blockers — ask the operator)

- [x] **Timing.** Started 2026-11-29.
- [ ] **Overnight holds.** Flat daily only, or a swing hold with an
      overnight-gap budget? (Relates to the no-"Hercules"-holds rule.)
- [ ] **Position size limit.** Basis decided 2026-11-29: loss at the stop.
      Still open: the percent. Above 2%, exact figure TBD — percent of account
      held in SOXL, or percent of account lost if the stop fills?
- [ ] **Trading capital line.** The $10k cap, or a separate smaller allocation?
- [ ] **Human approval window.** Approve each live order for the first months,
      or rely on the paper gate and caps?
- [x] **Crate layout.** Decided 2026-11-29: `indicators` plus a separate
      `market-mood` crate. The options were: One `indicators` crate (ATR, moving averages,
      McClellan, percentile rank) with the mood composite inside; `indicators`
      plus a separate `market-mood` crate; or a standalone crate published to
      crates.io beside `massive-rs`.
- [x] **News source for the sweep.** Decided 2026-11-29: the Alpaca news API. Alpaca's news API, or Finnhub via
      `finnhub-client-rs` in a batch job?
      - During paper, count Alpaca articles per constituent per day, so a
        name the feed covers thinly is visible before the desk relies on it.
      - Finnhub company news (already in the stack) is the fallback for a
        constituent Alpaca covers poorly, fetched by the same batch job; no
        new vendor.
- [ ] **Desk LLM budget.** Daily dollar cap for triage plus deep analysis.
- [ ] **Mood data gaps.** A source for put/call volume and intraday VIX.
- [ ] **Data feed.** Massive and other subscriptions were cancelled 2026-11-06;
      Ring 1 minute bars need a feed (Alpaca SIP is live on the paper host).
- [x] **Existing SOXL/SOXS factory bots.** Decided 2026-11-28 (DECISIONS 33):
      SOXL and SOXS are reserved from the factory, the factory's schedule is
      emptied, and a SPY paper brief carries the order-path traffic. The
      question as first asked: `services/agent-runner/factory_schedule.yaml`
      still briefs `soxl-long-only` (SOXL.US) and `soxs-intraday-mean-reversion`
      (SOXS.US), the paper host's long-running order-path exercises. Keep them
      as paper-only test fixtures, or retire them, before the desk goes live?
      (DECISIONS 28 makes the desk the only SOXL lane and bans SOXS.)
- [ ] **Look-through news source.** The ETF look-through counts Massive's
      per-article sentiment labels; with Massive cancelled, that slice needs
      another source or is dropped.
- [ ] **Depth and NAV data.** Order-book depth and intraday indicative value
      are not in the stack; buy them, or keep those items out.
- [ ] **Basket thresholds.** Maximum share of the weighted result from the top
      3 names, and minimum share of index weight in profitable names.
- [x] **Bar parity.** Decided 2026-11-29: rebuild historical bars from
      historical SIP trades through the F-25 filter. The question was:
      rebuild historical bars from historical SIP trades
      through the F-25 filter, or measure Alpaca's pre-built bars against
      consolidator bars on overlapping days?
- [ ] **Lifecycle constants.** Cooldown length after an exit; seconds before
      an emergency exit escalates to market.
- [ ] **Cross-account tax ledger.** Read-only warning ledger outside the order
      path, or keep tax tracking out of Capybara?

Source doc (editable, with diagram): Claude Doc "SOXL Desk — Dedicated SOXL
Trading Agent Spec".
