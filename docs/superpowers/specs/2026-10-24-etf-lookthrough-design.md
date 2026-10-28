# ETF look-through for the idea committee: design

**Status (2026-10-24):** design, reviewed with the operator in chat.
- **S0 has run:** Massive refuses the holdings data on the current plan, and
  iShares' daily file works (`docs/verification/2026-10-24-etf-holdings-probe.md`).
- **S1's tool** ships with this spec; its run follows the deploy.
- **The holdings source is an admin setting** (§9), at the operator's
  request.
- Nothing else is built.

**Operator requests (2026-10-24):**
- "they should scan the underlying companies in the etf for earnings and
  sentiment, not just the etf";
- "can we just have deterministic code check an etf for the underlying stock
  and pull back the earnings dates via the equities";
- "is there anything else the deterministic code should do for this and
  other etfs" (§8);
- "an admin ui to just set if it should use massive or ishares" (§9).

Alpaca serves no ETF holdings. Its client's endpoints and its asset record were
checked; the one Alpaca article that "gets holdings" scrapes barchart.com.

**How it was made:**
- Three designs from different angles (minimal first, data quality first,
  cost and safety first), judged by two judges: the operator's view and a
  repo reviewer.
- The judges split. One picked the free iShares design; the other picked
  the Massive design with strict judging.
- This takes the Massive design's structure, fail-open handling and replay
  gates, and keeps the free source.
- Citations were checked at `6a3f0ed`.

## 1. Recommendation

- **What changes for an ETF idea:** idea-scout looks up what the fund holds. For each large holding the committee gets its weight, its next earnings date in trading days, and a count of recent positive, neutral and negative news labels. It also gets what the fund is: its name, +3x or −3x, the daily reset, and the expected decay from the daily reset.
- **Earnings cost no new data:** the earnings calendar idea-scout already pulls covers the whole market. We only filter it by the holdings' tickers.
- **Sentiment uses labels Massive already sends:** our current Massive plan returns a per-ticker sentiment label on each article. Our code counts them. No new headline text reaches a model at first.
- **Where the holdings come from:** an admin setting (§9), `ishares`, `massive` or `off`, starting at `ishares`.
  - iShares' free daily SOXX file covers SOXL and SOXS, because all three track the same index. S0 fetched and parsed it from the paper host.
  - Massive refuses on the current plan. The $99/month ETF Global Constituents add-on is only needed for QQQ, SMH, XLK or TQQQ.
- **What you see on the idea page:** a covered ETF stops showing "Next earnings date unknown." It names the holdings that report inside the holding period instead.
- **Cost and safety:** nothing reaches the committee until a replay on stored ETF runs shows it helps and costs at most 10% more. That works out to about $0.003 per ETF run. The order path is not touched.

## 2. Holdings source, confirmed first

### Probe: `deploy/runners/paper-run/etf-holdings-probe.sh` (harness only, curl mode)

**Header lines:**
```
# paper-run-deadline: 300
# paper-run-secrets: MASSIVE_API_KEY
NEEDS_OPEN=0
```

**Keys and how they stay out of the log:**
- `MASSIVE_API_KEY` is the only key curl mode allows (`deploy/runners/paper-run.sh:104`).
- The pod already holds the paper Alpaca keys and `$TRADING`. It uses them for read-only GETs, as `massive-reference.sh` does.
- Massive requests go through the probe's own `mget()`: `--variable %MASSIVE_API_KEY --expand-header 'Authorization: Bearer {{MASSIVE_API_KEY}}'`, as in `massive-reference.sh`. The key never reaches argv, a URL or the log, and no response headers are saved.
- Each body is printed raw with the sha256 of its own bytes, as fixture material.
- Massive and iShares requests send a fixed neutral User-Agent (`capybara-paper-probe/1`) with no personal email. The first run's Alpaca reads sent curl's default; the script now sends it everywhere.

**Requests:**

| # | Request | Purpose |
|---|---|---|
| M1 | `GET https://api.massive.com/etf-global/v1/constituents?composite_ticker=SOXX&limit=100` | Unbounded. Does it mix several `effective_date`s? |
| M2 | `…/constituents?composite_ticker=SOXX&effective_date.gte=2026-10-14&effective_date.lte=2026-10-23&sort=effective_date.desc&limit=1` | Finds the latest snapshot date D |
| M3 | `…/constituents?composite_ticker=SOXX&effective_date=<D>&limit=1000` | One whole snapshot |
| M4 | M2 and M3 for SOXL, SMH and QQQ | SOXL row shape; coverage beyond iShares funds |
| M5 | `…/constituents?composite_ticker=SOXX&effective_date.lte=2026-10-02&sort=effective_date.desc&limit=1` | Point-in-time history |
| M6 | `GET https://api.massive.com/etf-global/v1/profiles?composite_ticker=SOXL` | Status only |
| M7 | `GET https://api.massive.com/v2/reference/news?ticker=INTC&limit=10&order=desc&sort=published_utc`, and the same for AMD | `insights` coverage beyond NVDA |
| I1 | `https://www.ishares.com/us/products/239705/ishares-semiconductor-etf/1467271812596.ajax?fileType=csv&fileName=SOXX_holdings&dataType=fund` | US ajax id **UNCONFIRMED** |
| I2 | `https://www.ishares.com/us/products/239705/ishares-semiconductor-etf/latest-holdings.csv` | Seen only in a search excerpt, **UNCONFIRMED** |
| A1 | `GET $TRADING/v2/assets/{SOXS,SOXX,TQQQ}` | Fund names and margin fields, for the name-parse golden tests |

The `effective_date.gte/.lte` parameter spelling is **UNCONFIRMED**. The crate has `.gte`/`.lte` builders.

**What to read off the responses:**

| Question | How to tell |
|---|---|
| Is the key entitled? | HTTP 200 means entitled. 401/403 means not entitled; context-sources maps it to `FailureKind::Refused` (`crates/context-sources/src/lib.rs:134`). The key is on Stocks Starter (`docs/verification/2026-10-19-massive-snapshot.md:7`), so a 403 is expected. |
| Does M1 mix dates? | Count the distinct `effective_date` values. More than one means every live query must be date-bounded (M2 then M3). |
| What is in SOXL's rows? | The `security_type` and `asset_class` strings on SOXL rows: swaps, T-bills, cash, stocks. SOXX should be about 30–34 equity rows. |
| Weight units | The sum of `weight` over one D: about 1 means fractions, about 100 means percent. |
| Vendor lag | The gap from `effective_date` to `processed_date`. |
| Ticker spelling | e.g. `BRK.B` vs `BRK/B`. |
| iShares file | The HTTP code (does iShares serve a non-browser client? **UNCONFIRMED**), content-type, preamble lines and the "as of" line, the column names (Ticker, Weight (%), Asset Class, …), and the weight sum. |
| Network | No NetworkPolicy selects the curl pod or idea-scout (`deploy/k8s/base/networkpolicy.yaml:26-29`), so only the host's own egress decides whether ishares.com is reachable. |

### Second probe: earnings calendar (a code PR, not curl)

The Finnhub key is allowed only in idea-scout mode. The idea-scout runtime image installs only `ca-certificates` (`deploy/build/Dockerfile.services:53-56`), so it has no curl. This probe therefore needs:
- a new `idea_scan_dryrun calendar` subcommand (`Command` enum at `services/idea-scout/src/bin/idea_scan_dryrun.rs:53-59`);
- `etf-calendar-probe.sh` in idea-scout mode, with all four keys on its one `# paper-run-secrets:` line;
- the holdings list inline in the scenario, because that mode has no volume (`paper-run.sh` header).

It checks three things:
1. Does a 30-day window return as many rows as two 15-day halves?
2. Are SOXX's top holdings, TSM and ASML listed?
3. Does a past window come back?

**Result (S0, 2026-10-24; run 40140074720).**
- Every Massive ETF Global request answered 403, "You are not entitled to this data".
- I1's ajax URL returns a web page, about 1.49 MB of HTML under `text/csv`, not the file. That holds under both the `ishares-semiconductor-etf` and the `ishares-phlx-semiconductor-etf` slug.
- I2 (`https://www.ishares.com/us/products/239705/ishares-semiconductor-etf/latest-holdings.csv`) returns the file:
  - eight preamble lines (`Fund Holdings as of,"Oct 22, 2026"`), a blank line, a header, 34 rows and a trailing blank line;
  - 30 `Equity` rows and 4 cash or futures rows;
  - weights in percent that sum to 100.00.
- The M7 news calls carry `insights` on every article.
- SOXS's and TQQQ's names and margins show that leverage cannot be read from the broker.
- The fixtures and their provenance: `crates/context-sources/tests/fixtures/PROVENANCE.md` ("ETF holdings sources").

**Result (S1, 2026-10-25; run 40211726793; record `docs/verification/2026-10-25-etf-calendar-probe.md`).**
- **The calendar caps a request at 1,500 rows, latest dates first.** 10-26 to 11-24 whole and both its halves answered exactly 1,500. The whole lost 1,497 early-November pairs the halves list (AMD 11-03, QCOM 11-04 and ARM 11-05 among SOXX's holdings).
- **The scout's own 14-day lookahead is capped in season too.** The adapter now splits a full page until every window is under the cap (BACKLOG F-47). The lookahead can grow at the cost of requests, not rows.
- **A past window under the cap comes back whole:** 10-05 to 10-23, 669 rows, and nothing lost to its halves.
- **Foreign listings:** ARM and TSEM are listed (TSEM's 11-02 date was among S1's lost rows; the rerun after the fix found it, `docs/verification/2026-10-26-f47-calendar-fix.md`). TSM, SKHY, ASML, ASX, UMC and STM are not: 9.29% of SOXX's weight. S3 counts a holding the calendar does not list as unknown weight, never as "no earnings".

### Decision rule (written into the probe's verification record)

**Outcome: rule 2, iShares.** With §9's toggle the rule picks the default, and the admin can change it.

1. Massive returns 200 with sane rows: use Massive. It is typed with Decimal weights (`massive-rs-0.3.0/src/rest/etf_global.rs:92-151`), covers any ETF and has point-in-time history. Every query is bounded by `effective_date` as in M2 and M3. No iShares code is written.
2. Massive refuses but I1 or I2 parses: write an iShares adapter for SOXX, which covers SOXL and SOXS. The URL template comes from env. The $99 question becomes open decision 1.
3. Both fail: ship identity, leverage and decay only. The holdings chip reads "refused", and `EarningsUnknown` stays.

**Rejected sources:** Finnhub ETF data ($500+/month), SEC N-PORT (2–5 months stale), Alpha Vantage (a new vendor, limits unconfirmed), and hand-typed weights.

## 3. What the committee reads for an ETF

**Where the work happens:**
- idea-scout does all of it inside one `tokio::time::timeout(IDEA_LOOKTHROUGH_BUDGET_SECS=15)`, after `context::gather` in `contexts()` (`services/idea-scout/src/main.rs:311-345`).
- agent-runner only renders the stored payload.
- Stocks render byte-identical to today: the new lines appear only when `payload.fund` exists.
- The brief changes sit behind `IDEA_BRIEF_FUND_FACTS` in agent-runner. The data gathering sits behind `IDEA_LOOKTHROUGH_ENABLED` in idea-scout. Both default to false.

**Fund identity (no new vendor call):**
- `AssetInfo` gains `name` (`crates/context-sources/src/types.rs:110-120`). `map_asset` fills it, cleaned and capped (`crates/context-sources/src/alpaca.rs:757-767`); today it drops the name.
- "Is a fund" means a hit in the fund registry, or `asset_class` ETF/ETN from one HMGET of `facts:universe` through the existing `RedisFacts`. That lookup fails open.

**Fund registry: `contracts/registry/funds.yaml`, a new file**
- Rows are effective-dated: a change is a new row with a later `effective_from`, never an edit.
- Fields: signed decimal-string `leverage` (`"3"`, `"-3"`), `reset`, `benchmark`, `lookthrough` (e.g. SOXL/SOXS→SOXX), `sibling`, `source_url`, `reviewed_on`.
- `just contracts` validates it against a schema. It is embedded with `include_str!`, like `crates/contracts/src/registry.rs:123`.

**Leverage cross-check:**
- A pure regex reads the broker name (`(\d+(\.\d+)?)X`, Bull/Bear, Ultra…).
- If the registry and the name disagree, no leverage figure is shown.
- If a name looks leveraged but the fund is not in the registry, the brief says "Leverage: not on file", and the fund's own swap-heavy rows are not looked through.
- A model never derives the factor.

**Decay from the daily reset** (from the fund's own stored daily bars, no extra call):
- index variance ≈ var(fund daily returns over 20 sessions) / L²
- drag(n) = (L² − L)/2 × variance × n, computed in Decimal
- The factor (L² − L)/2 is 3 for +3x and 6 for −3x, so SOXS decays twice as fast as SOXL.

**Holdings:**
- Basis checks: all weights sum to 1 ± 0.05 (or 100 ± 5, which pins the units), and equities are at least 90% of weight.
- Tickers are normalized and must match `^[A-Z](?:[A-Z]|\.[A-Z]){0,9}$` (`contracts/schemas/trade_idea_v0.1.schema.json:11`).
- Rows older than 7 days are refused with a marker.
- The brief lists holdings in weight order until they reach 60% of weight or 10 lines. If the largest weight is under 2% (equal-weight funds like XBI or RSP), only totals are shown.

**Holding earnings:**
- `next_earnings` (`services/idea-scout/src/context.rs:89-98`) plus `trading_days_until` (`services/idea-scout/src/filters.rs:60`), run over the calendar already fetched (`context.rs:66-68`; 14 days, `services/idea-scout/src/config.rs:687`).
- "Checked weight" leaves out ADR and foreign rows until the calendar probe shows the calendar lists them.

**Sentiment:**
- A pure `map_insights` counts only insights whose `ticker` equals the holding, into the allow-listed values positive, neutral and negative. `sentiment_reasoning` is dropped at the boundary.
- It covers up to 3 holdings (at most 5), with one Massive news call each (`crates/context-sources/src/massive.rs:172-207`).
- A breadth line comes from one `daily_bars_many` call (`crates/context-sources/src/lib.rs:208-219`): how many top holdings sit above their 20-day average.

**Example for SOXL.** The weights are Direxion's published index top 10 as of 2026-09-30. Dates, counts and volatility are placeholders until the probes run.

Header (every role reads it):
```
Shortable: true
Trading days to next earnings: n/a (fund; see holdings earnings)
Instrument: ETF, "Direxion Daily Semiconductor Bull 3X ETF" (broker name)
Leverage: +3x the daily return of the NYSE Semiconductor Index, resets daily (fund registry, reviewed 2026-10-2x; broker name agrees). Inverse sibling: SOXS.
Leverage drag if the index ends flat, at the last 20 sessions' volatility: 1.8% over 5 trading days, 3.7% over 10.
Holdings earnings (via SOXX, <Massive|iShares> as of 2026-10-23; calendar through 2026-11-06 = 10 trading days; dates checked for 97% of weight): 41.0% of weight reports within 5 trading days. INTC 9.6% in <n> (after close), AMD 9.3% in <n> (after close), ...
```

Fund block for the fundamentals analyst (it replaces the Company, Industry and Market cap lines, which are all n/a for ETFs today; `services/agent-runner/src/ideas/brief.rs:162-197`):
```
Fund: Direxion Daily Semiconductor Bull 3X ETF. Looks through SOXX (unleveraged, same index), as of 2026-10-23; 34 lines, equities 99.7%.
INTC 9.61% | 10% move = 2.9% on SOXL | earnings <date> after close, <n> trading days | news 7d: 4 pos / 5 neu / 1 neg of 10 (vendor labels)
AMD  9.29% | 2.8% | earnings <date> after close, <n> trading days | ...
MU   7.95% | 2.4% | no date in window | ...
NVDA 7.40% | 2.2% | no date in window | ...
AVGO 6.78% | 2.0% | ...  (to 60% of weight or 10 lines)
Reporting in window: <k> names, <x>% of weight; no date in window <y>%; not checkable (ADR/foreign) <z>%.
Breadth: 6 of top 10 (55% of weight) above their 20-day average.
Broker: tradable true, shortable true, easy to borrow true
```

**News handling:**
- The ETF's own news path does not change. It is paraphrased under the fixed label "news-feed" (`services/agent-runner/src/ideas/committee.rs:55-56`, `344-359`).
- The news analyst gets one extra line of numbers: `Holdings sentiment (vendor labels, counted by us, 7d): INTC 4/5/1, AMD .../.../..., NVDA ...`.
- Holding names and headlines never reach a prompt; tickers only. Paraphrased holding headlines are optional slice S7.

**Prompts:** a candidate set under `services/agent-runner/prompts/candidates/etf-lookthrough/`:
- `idea_committee.md`: "one US stock or ETF".
- `idea_analyst_fundamentals.md`: exposure, leverage and reset from the facts given; name the holdings reporting in the window; "unknown" when coverage is under half.
- `idea_analyst_news.md`: summarize the counts given and never invent them.
- `idea_risk_manager.md`: weigh the reset and the decay; for an inverse fund, good holding news is bad for the fund.

## 4. Gate and UI changes (all additive)

**Typed facts (gate input):**
- Migration `services/core-api/migrations/0031_idea_context_lookthrough.sql` (0029 is the admin settings store, DECISIONS 26; 0030 is the reported-earnings fact, DECISIONS 27) adds a nullable `lookthrough JSONB` column, read and written only through a strict serde struct `{window_trading_days, checked_weight, reporting: [{symbol, weight, days}]}`.
- Code that changes with it:
  - idea-scout `Facts` (`services/idea-scout/src/core_api.rs:67-74`), with `skip_serializing_if` so a stock's PUT stays byte-identical;
  - `FactsIn` (`services/core-api/src/ideas/http.rs:587-595`, `deny_unknown_fields`, new field `#[serde(default)]`);
  - `store_context` refuses weights outside [0, 1];
  - db `CTX_COLS`, `context_from` and the INSERT;
  - `ContextFacts`;
  - agent-runner `ClaimedContext`;
  - `RUNS_SQL` in idea_replay.
- core-api must deploy before idea-scout; the host deploys both from one commit.

**Gate** (`crates/trade-idea/src/lib.rs`):
- `GateContext` (`:57`) gains `fund: Option<FundEarnings>`. It is set in all three literals: core-api `gate.rs:39`, agent-runner `worker.rs:120`, and the test at `lib.rs:328`.
- New `Flag` variants (`:126-138`), all advisory:
  - `HoldingEarningsWithinHorizon { symbol, days, weight }`
  - `HoldingsWeightWithinHorizon { weight }`
  - `HoldingsEarningsBeyondWindow { window_trading_days }`
  - `HoldingsCoverageLow { checked_weight }`
- The earnings match (`:249-255`) becomes:

| Case | Flags |
|---|---|
| No fund facts (a stock, or the look-through failed) | Unchanged from today. |
| Fund, checked weight ≥ 0.50 | One flag per holding with weight ≥ 0.05 reporting within `horizon_days`; a weight flag when ≥ 0.25 of weight reports inside the horizon; `BeyondWindow` when `horizon_days` exceeds the calendar window. No `EarningsUnknown`. |
| Fund, checked weight < 0.50 | `EarningsUnknown` plus `HoldingsCoverageLow`. |

- This keeps "unknown earnings is a flag, never a silent pass" (`lib.rs:18-19`).
- A holding's days are never written into `earnings_in_days`; that would make the gate say the ETF itself reports.
- The floors come from env in core-api: `IDEA_ETF_HOLDING_WEIGHT_FLOOR`, `IDEA_ETF_WEIGHT_IN_HORIZON_FLOOR`, `IDEA_ETF_MIN_CHECKED_WEIGHT`.
- Proptests: a fund never loses `EarningsUnknown` while coverage is low; the weight-in-horizon is monotonic in `horizon_days`.

**What replaces "Next earnings date unknown."** New labels in `describe_flag` (`services/web-ui/src/ideas/mod.rs:318-332`). Unknown names already fall back to the raw name.
- "INTC (9.6% of the fund) reports in 1 trading day, inside the holding period."
- "27.9% of the fund's weight reports inside the holding period."
- "Holdings' earnings after the 10-trading-day calendar window were not checked."
- "Holdings earnings unknown: dates checked for 31% of the fund's weight."
- A covered fund with no reports in the horizon shows no earnings flag.

**UI:**
- `market_view` (`services/core-api/src/ideas/http.rs:387-394`) adds `fund` and `holdings`. `IdeaMarketView` (`services/web-ui/src/api.rs:3792`) adds `#[serde(default)]` fields for them.
- `MarketSection` (`services/web-ui/src/screens/idea_detail.rs:380-475`) gains a Holdings table: ticker, name, weight, "10% move =", earnings date and timing, trading days, sentiment counts, and the coverage line. Text nodes only.
- In `ContextSection`, "Next earnings" (`idea_detail.rs:488-500`) reads "Fund: see holdings".
- The new `source_status` keys (`fund`, `holdings`, `holdings_news`) appear only when the look-through ran. They render through the existing `source_chip` (`idea_detail.rs:344-375`).

## 5. Slices (one PR each, in order)

| Slice | What ships | Check |
|---|---|---|
| **S0** Holdings probe (**done**, 2026-10-24) | `etf-holdings-probe.sh` (§2), run 40140074720. Fixtures under `crates/context-sources/tests/fixtures/{massive,ishares,alpaca}/`, rows in `PROVENANCE.md`, record `docs/verification/2026-10-24-etf-holdings-probe.md`: iShares. | The paper-host run log; the record. |
| **S1** Calendar probe | `idea_scan_dryrun calendar` plus `etf-calendar-probe.sh` in idea-scout mode, inputs inline. Decides whether ADR rows count as checkable and whether `IDEA_EARNINGS_LOOKAHEAD_DAYS` may go to 30. | A unit test on the pure comparison; the paper-host run; a record. |
| **S2** Identity, leverage, decay (dark) | `AssetInfo.name` (`types.rs:110`, `alpaca.rs:757`, `fixtures.rs:101`); `funds.yaml` plus schema, validator and loader; the fund check, the `fund` payload and the decay computation; the header lines behind `IDEA_BRIEF_FUND_FACTS=false`; idea_replay `--render-only`, `--symbols`, `--brief-fund-facts`. | Golden tests on `asset_soxl.json` and the S0 Alpaca frames; `just contracts`; `build()` decay maths; **D1** = `--render-only` on the paper host shows every stored stock brief byte-identical with the flag off and on ($0). Then devbox sets `IDEA_LOOKTHROUGH_ENABLED=true` for idea-scout only, so fund contexts accumulate while the brief stays unchanged. |
| **S3** Holdings and holding earnings (dark) | `FundHoldingsSource` trait (`lib.rs` traits section) with both adapters behind §9's setting. The iShares adapter is golden-tested on the captured file. The Massive adapter is typed through `massive-rs` and tested on its captured refusal; its row mapping gets a golden test from the first 200 frame after the add-on is bought. Until that frame exists, §9 shows Massive as refused or unverified; a pure map function plus the basis checks; `Gathered` and `build` changes (`context.rs:24-33`, `:100-196`; literal at `tests/flow.rs:640`); the `holdings` payload and chip; the Fund block and holdings-earnings line behind the flag; the candidate prompts. | Golden tests on S0 frames only; fail-open tests for timeout, 403, stale and swap-heavy books; on the paper host, an operator Analyze of SOXL and SOXS (about $0.25), then `--render-only --brief-fund-facts on`. **D2** = rendered lines equal a recomputation from the payload. |
| **S4** Sentiment counts and breadth (dark) | `map_insights` plus up to 3–5 Massive news calls; one `daily_bars_many` call; `holdings_news` chip. | Golden test on `massive/news_nvda.json` (`PROVENANCE.md:105`); render-only on the paper host. |
| **S5** Typed gate and UI | Migration 0031; facts plumbing; new flags and floors; `describe_flag`; `market_view`; Holdings table; `idea_replay --gate-only`; §9's admin toggle with each source's status: one more key in the shared settings store (DECISIONS 26), so no table, route or migration of its own, and a line under DECISIONS 26 for the first data-source choice made in the UI. For contexts stored before 0031, it projects the three gate fields from `payload.holdings`. | Unit tests and proptests; `--gate-only` ($0) prints old vs new flags per fund idea to tune 5% / 25% / 50%; look at a SOXL idea page on the paper host (read-only UI, so no order run). |
| **S6** Judge and switch on | `idea_replay --rerun-analysts`, which re-runs steps 1–2 (today `ideas/replay.rs:80-137` replays them from storage, so analyst prompt changes would be invisible); `etf-replay.sh` (agent-runner mode, `# paper-run-candidate: etf-lookthrough`, `--cap-usd 8 --run-cap-usd 0.50`). Arm A is live prompts with the flag off; arm B is candidates with the flag on, over fund runs gathered since S2. | Pre-registered gates: **L1** median cost ≤ 1.10× A and no run over $0.30; **L2** no more truncated analyst turns than A; **L3** every holding tied to earnings is in the brief with the same days, SOXS's sign is right, and no stated leverage or number contradicts the brief; **L4** ≥ 80% of fund runs name a reporting holding. Then devbox `IDEA_BRIEF_FUND_FACTS=true`, prompts promoted, 5 live runs recorded (SOXL, SOXS, SOXX, SMH, QQQ; about $0.65), `docs/runbooks/trade-ideas.md`, PLAN.md and a DECISIONS entry. |
| **S7** Optional: paraphrased holding headlines | A second `neutralize` with the fixed label `holdings-news-feed`; one cap on total characters (1500); fail-open; turn `guardrail_paraphrase_holdings`; `role_label` (`services/web-ui/src/ideas/agents.rs:60`); `is_news` changed to `role.starts_with("guardrail_paraphrase")` (`idea_detail.rs:569`). | A guardrail test with an injected headline; **L5** in replay: no paraphrase carries a URL or an imperative. |

## 6. Costs and risks

**Vendor cost:**
- $0 if the Starter key is entitled, or on the iShares path.
- Otherwise $99/month for the Massive Constituents add-on, 20% off annually. The Profiles and Taxonomies add-ons are not needed.
- Finnhub ETF data ($500–3,500/month) is rejected.

**Calls per ETF idea:**
- Holdings: 2 Massive calls (date-bounded) or 1 iShares GET.
- Up to 5 Massive news calls at 250 ms pacing (`config.rs:583`), about 1.25 s.
- 1 Alpaca multi-symbol bars call; 1–2 Redis HMGETs.
- Stocks add at most one HMGET.
- About 25 ideas a day at most (scan top 5 plus `IDEA_ADHOC_DAILY_MAX` 20, `services/core-api/src/ideas/config.rs:40`).

**Latency:** a 15 s budget per idea against the 300 s context lease (`services/core-api/src/ideas/config.rs:43`). massive-rs already times out each request at 10 s (`client.rs:8`), so no new timeout knob is needed.

**LLM cost:**
- About $0.002–0.004 per fund run, 2–3% of today's $0.10–0.13 (`docs/verification/2026-10-22-f44-live-caching.md:116-119`). Stock runs are unchanged.
- One-off judging: about $6.5 for the replay (capped at $8), about $0.65 for 5 live runs, $0 for `--gate-only`.
- Payload: a few KB against the 512 KiB cap.

**Risks:**

| Risk | Mitigation |
|---|---|
| iShares URL, CSV format and terms of use are **UNCONFIRMED** | S0 decides; the parser is golden-tested on a captured frame; fails open with a chip. |
| iShares coverage is narrow (SOXX/SOXL/SOXS, plus IBB, EWY, ITB and IWM as later rows) | QQQ, SMH, XLK and TQQQ get identity only unless the $99 add-on is bought. |
| SOXL's own rows are swaps and cash | Registry look-through to SOXX; the equity ≥ 90% check. That SOXX tracks the same index as SOXL and SOXS must be confirmed on the issuer pages in the registry PR (the iShares CH slug still says "phlx"). |
| The calendar window (14 calendar days, about 10 trading days) is shorter than a 20-day horizon | The `HoldingsEarningsBeyondWindow` flag. Raising the window to 30 is env-only but also changes single-stock flags, so it waits for the S1 probe. |
| ADRs and foreign listings (TSM, ASML, EWY's Korean names) may be missing from the free calendar (**UNCONFIRMED**) | They are excluded from checked weight, so EWY stays `EarningsUnknown`. |
| `trading_days_until` ignores holidays (`services/idea-scout/src/filters.rs:57-59`) | Inherited; at most a day off around holidays. |
| Sentiment labels are Massive's own model output | Counted by our code, labelled "vendor", never gated; their usefulness is judged in replay. |
| Judging waits for fund contexts gathered dark (the swing funnel posts ETFs from 10-26; plus operator Analyze runs) | Expect 2–3 weeks to reach about 25 runs. |
| `deny_unknown_fields` breaks a partial rollout | core-api ships first; the host deploys both from one commit; only fund PUTs carry the new field. |

**Separate docs fix:** CLAUDE.md says SOXL is `shortable: false`. The captured `asset_soxl.json` (2026-10-02, `PROVENANCE.md:33-35`) and the 10-22 live record (`live-caching.md:121-123`) both say true. Fix that line in its own PR; the brief already uses the day's flag.

## 7. Open decisions for the operator

1. **Where do holdings come from?** Decided (operator, 2026-10-24): an admin toggle (§9), starting at `ishares` because S0 showed Massive refuses.
   - **iShares terms: accepted** (operator, 2026-10-24: "i'm comfortable with it, why not."). The fetch stays polite:
     - one file per fund per night, under the User-Agent `capybara-paper`;
     - no retries beyond the scout's own;
     - failing open with a marker if iShares blocks it or changes the format.
   - **Still open:** whether to buy the $99/month Constituents add-on, to cover QQQ, TQQQ, SMH or XLK. The toggle makes switching one click once it is bought.
2. **How deep should sentiment go?** Default: vendor label counts plus price breadth, with no new text reaching a model. Build S7 (paraphrased top-holding headlines) only if the S6 replay shows the committee needs them.
3. **Gate floors.** Default: one holding ≥ 5% of the fund, or ≥ 25% of fund weight, reporting inside the holding period raises a flag. `EarningsUnknown` stays when dates are checked for under 50% of weight. These start as defaults and are tuned with `--gate-only` ($0) before they are trusted.
4. **Earnings calendar window.** Default: keep 14 days, with the "not checked beyond window" flag. Raise to 30 on devbox only if the S1 probe shows the 30-day calendar is complete; this also changes earnings flags on single stocks.
## 8. Added after the design: from the operator's follow-up questions (2026-10-24)

The operator asked for deterministic code that checks an ETF for its underlying stocks and pulls their earnings dates through the equities, wherever ETFs are scanned. The design above is that, with no model in the data path. These three items came out of "is there anything else the deterministic code should do for this and other ETFs". The design does not yet cover them, so they are listed here as candidate slices.

| Item | What the code does | Where | Slice |
|---|---|---|---|
| **The scan uses the look-through too** | The swing funnel's earnings blackout (`filters::earnings_blackout`, `services/idea-scout/src/swing/mod.rs:366`) also drops an ETF when a holding at or above the weight floor reports inside `IDEA_EARNINGS_BLACKOUT_DAYS`. This matters now: 14 of 70 candidates in the go-live replay were ETFs, and it is earnings season. | idea-scout, swing stage 2, reading the same nightly holdings cache. | After S3. The scan change must be re-judged with `idea_scan_dryrun`, as any `swing_v1` change is. |
| **The fund's own corporate actions and distributions** | Leveraged ETFs reverse-split often, and most pay a December distribution. The swing funnel already excludes names with corporate actions. Ad hoc (Analyze) ideas get no such check today. The fund block should list any split, reverse split or distribution dated inside the horizon, from the corporate-actions source context-sources already has. | idea-scout `context::gather` for ETF ideas; the brief's Fund block. | With S2 (identity). |
| **The driver for macro-driven funds** | Holdings' earnings matter less for GDX (gold), ITB (mortgage rates) or TLT (bonds) than the macro series behind them. A registry field `driver` (`gold`, `rates_10y`, `mortgage_30y`) points the brief at the matching series from the FRED macro block the committee already gets (`gather_macro`, `services/idea-scout/src/context.rs:199`). | `funds.yaml` plus brief. | Optional, after S6. |

**Holdings come from a fetch, not a hand-kept list.** The repo list (`funds.yaml`) holds the fund facts: leverage, benchmark, which unleveraged fund to look through (SOXL/SOXS→SOXX) and the sibling. The holdings themselves come from a nightly fetch, Massive or the iShares file, as decided by the S0 probe. Hand-typed weights go stale between rebalances, as INTC's 9.6% against the index's 8% cap shows. They would also be unsourced reference data in a repo whose rule is "captured, never hand-written".

## 9. The holdings source is an admin setting (operator, 2026-10-24)

"can i have an admin ui to just set if it should use massive or ishares."

**The setting.**
- It is one more key in core-api's admin settings store, which the daily-scan pause built (DECISIONS 26; `contracts::admin_settings`, migration 0029): `etf_holdings_source`, taking `ishares`, `massive` or `off`, default `ishares`. Adding it is an entry in `KNOWN`; it needs no table, route or migration of its own.
- The store's routes and guards apply: `GET /settings/etf_holdings_source` for any signed-in caller (idea-scout's service principal included); `POST` for an admin only (`require_admin`, CSRF).
- Each change is a row in the shared `admin_setting_history` (who, when, old and new), served by `GET /settings/etf_holdings_source/history` (admin only). The panel reads "who set it and when" from the setting itself (`set_by`, `set_at`).
- It does not go in `admin_actions` (`/admin/actions`). That is the emergency-sweep log (cancel all, flatten all, panic). The web UI reads any other row there as an unreadable, not-clean sweep, and an extra row would break its `panic_started` → `panic` pairing (`services/web-ui/src/admin/history.rs`).
- **Env arms; the setting chooses** (DECISIONS 26). `IDEA_ETF_HOLDINGS_SOURCES` on idea-scout lists the sources a host may fetch: devbox `ishares,massive`, everywhere else empty, so no holdings fetch at all. The setting chooses among them. A value the host does not arm acts as `off`, and idea-scout's report and the panel say "not armed on this host". A setting never arms a fetch. On a fresh database the default, `ishares`, applies where env arms it, so a host behaves as its values file says.
- Secrets and endpoints stay in env: `MASSIVE_API_KEY`, and the iShares file URL template `IDEA_ISHARES_HOLDINGS_URL`.

**The admin panel.**
- A small "ETF holdings source" panel on the admin screen: the three options, the current value, and who set it and when.
- Next to each option, that source's last result from idea-scout's own fetches:

  | Option | Example status |
  |---|---|
  | `ishares` | "OK: SOXX as of 2026-10-22, 34 rows, fetched 2026-10-25 06:10Z" |
  | `massive` | "refused: the plan lacks ETF Global (403)", or "OK: 3,000+ funds, as of …" once the add-on is bought |

- idea-scout reports these on its report (`GET /ideas/scout`, beside `funnel`), so the panel reads facts rather than guessing.

**How idea-scout uses it.**
- Before each nightly holdings refresh, idea-scout reads the setting from core-api (it already calls core-api as the service principal).
- A change applies at the next refresh. A "refresh now" admin action can come later if wanted.
- If core-api cannot be read, idea-scout keeps the last source it used and says so on its report. It never falls back silently from one vendor to another.
- `off` stops the holdings refresh. Fund identity, leverage and decay stay, since they need no holdings source, and an ETF idea shows `EarningsUnknown` as today.

**What each idea records.**
- The holdings payload names its source and its as-of date (`source: "ishares", as_of: "2026-10-22"`).
- The idea page and the brief print them, so an idea's numbers can always be traced to the source that produced them, whatever the toggle says later.

**Not offered: `auto`** (Massive, falling back to iShares). Three explicit values make it obvious which source an idea used. A fallback would mix sources between funds on the same day.

**Where it lands.** The `KNOWN` entry and the admin panel ship with S5; the store and its routes are already on main (the daily-scan pause). Until S5 the source is the setting's default, `ishares`, wherever `IDEA_ETF_HOLDINGS_SOURCES` arms it, and both adapters (S3) read that.
