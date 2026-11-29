# Decision log

ADR-lite. One line of decision, one of rationale. Reversing any of these is
allowed but requires updating this file and CLAUDE.md in the same change.

1. **All-Rust backend services; Python only in research notebooks.**
   No GC pauses on the hot path; exhaustive enums for OMS state machines;
   one spec interpreter shared by bots and backtester (PyO3 exposes it to
   notebooks). Cost accepted: velocity + LLM ecosystem is Python-first, so
   agent-runner speaks plain HTTP and prompts are hot-reloaded data files.

2. **Stay on AWS, us-east-1.** Alpaca is there (~1–2ms). Model access never
   dictates cloud: Claude/DeepSeek/Gemini are all reachable over HTTPS, and
   the LLM router makes providers config. GCP's real draws (GKE Autopilot,
   Vertex one-bill) matched by EKS Auto Mode + direct APIs.

3. **Kubernetes from day one — k3d → k3s (one EC2) → EKS Auto Mode.**
   Same manifests, four overlays; promotion is a kubeconfig/values change,
   never a rewrite. Auto Mode ≈ Autopilot ergonomics on AWS.

4. **Single-instance footprint for now (m7g.xlarge, k3s).** ~90% cost cut
   (~$170–330/mo) with zero architecture change; safety = WAL archive +
   snapshots + broker-side brackets + container limits. Database peels off
   to RDS first when live capital scales.

5. **Contracts-first; additive-only within a topic version.** Breaking
   changes mint vN+1 beside the old. This is the anti-vibe-coding mechanism.

6. **Decimal-as-string for all money; dual ns timestamps + per-source seq.**
   Vendors send quoted strings anyway; floats banned; gap detection and
   latency tracking come free. Sidesteps the naive/aware-UTC bug class.

7. **One order path: gateway → OMS → risk → Alpaca; no LLM in any order
   path.** Bots reach only the bus and core-api — enforced by the **dependency
   graph** (no bot/agent/UI crate links `alpaca-rs-client`; `crates/llm` is
   linked only by `agent-runner`), not by NetworkPolicy. **Corrected
   2026-10-01:** this line read "(NetworkPolicy-enforced)" for 881 commits
   and no NetworkPolicy has ever existed in `deploy/`. The decision stands;
   the stated mechanism did not. The graph is CI-checked since 2026-10-03
   (`scripts/check_vendor_isolation.py`). The runtime gap closed 2026-10-14
   (`F-16`): egress NetworkPolicies for bot runners, mcp-server, web-ui,
   gateway and strategy-controller, proven on every devbox deploy.
   agent-runner stays on the graph alone (it must reach LLM providers over
   HTTPS).

8. **Broker-side bracket/OCO protection on every bot position.** In-memory
   "mental stops" banned; platform death leaves no naked position. Crypto
   protective closes sell min(ledger, broker qty_available).

9. **Redpanda for the bus (Kafka protocol).** Low-latency, ops-light;
   single node now, 3 nodes / BYOC later; S3-backed Kafka clones rejected
   for the tick path (produce latency).

10. **Postgres + TimescaleDB as one instance now.** Self-hosting restores
    the Timescale extension (RDS lacks it); splits to RDS + Timescale Cloud
    (or ClickHouse) at scale.

11. **Crypto reference pricing = direct Coinbase/Binance/Kraken websockets
    + in-house consolidator (global mid, venue deviation, 2-of-3 quorum).**
    CoinDesk retired; CoinGecko demoted to nightly metadata. Coinglass for
    funding/OI; Glassnode (or Santiment) for on-chain.

12. **Alpaca SIP via Algo Trader Plus is the planned equities tape; free
    IEX feed for the build phase.** Massive websocket as the independent
    second source + news. Dashboards get snapshot-then-stream with ~4–10 Hz
    conflation; bots get full rate. *(2026-10-09: the local stack streams SIP
    since 2026-09-30. The paper host pins its equity quotes to SIP behind a
    deploy-time entitlement check, and its trade stream stays IEX until
    live SIP bars apply sale conditions (BACKLOG F-25); see
    docs/runbooks/devbox-deploy.md. Unset, the trade stream is IEX and
    quotes are the account's default tape.)* *(2026-10-14: F-25 fixed; live
    bars apply Alpaca's minute-bar condition rules, and the paper host's
    trade stream is SIP. `DATA_SOURCE` now decides which environment holds
    the Alpaca market-data socket (F-15): the paper host, `live_paper`; the
    local stack replays.)* *(2026-10-09, operator: core-api
    also reads an equity's split-adjusted Alpaca daily bars, on the same
    pinned feed, for the ticket's suggested bracket levels
    (`submit::levels`): one paced read per symbol per session phase, display
    only, never read by the order path. Chosen over the stored 1m bars so
    any US stock gets levels, bare tickers included, from the bars
    idea-scout's ATR reads.)*

13. **LLM router, direct-first: Anthropic API + DeepSeek V4 on a US host
    (Fireworks or Bedrock) primary; Bedrock = Claude failover; Gemini
    dormant.** DeepSeek first-party demoted: ~97.8% TTM uptime and ToS
    permitting training on API data — wrong properties for strategy-factory
    prompts. Legacy deepseek-chat/reasoner IDs retire 2026-07-24; pin V4.

14. **Agents run post-US-close, batch mode, cost-metered per strategy;
    frontier models only where reasoning is the product.**

15. **Strict strategy-spec schema (unknown fields rejected, risk block
    mandatory); lenient parsing only for intermediate agent outputs.**
    Resolves the legacy "weak models add keys" lesson without weakening the
    safety contract. v0.2 will add a strategy kind discriminator
    (signal_based | grid | dca | rebalance).

16. **Gates recompute all derived metrics from spec geometry; stated ≠
    recomputed is a violation.** Legacy risk manager overstated R:R to pass
    its own gate.

17. **Golden fixtures come from captured real wire frames, never
    hand-written.** The legacy "golden master from assumptions" stayed green
    while real frames failed to parse.

18. **Plaid primary / Finicity fallback behind one aggregation interface;
    bank data feeds funding + a safe-to-allocate ceiling; PII/bank data
    never enters LLM prompts.**

19. **Legacy system: harvest, archive, decommission.** Lessons/features/data
    plans live in docs/legacy/; export per DATA_EXPORT.md to read-only S3;
    rotate every credential at cutover; no legacy rows imported into new
    tables.

20. **US equities are tradable on demand; crypto stays registry-only.** Any
    well-formed `SYM.US` id resolves to an equity whose Alpaca symbol is
    `SYM` (a pure rule in `contracts::registry`, no I/O). Opening such a
    position is gated on a cached Alpaca asset lookup (active, tradable,
    us_equity) that fails closed; closes, flatten and panic never consult it.
    Synthetic ids are open to human-submitted orders only, never bot or
    service principals. Rationale: trade ideas (21) cover the whole market, as
    the legacy opportunities flow did; a pure identity rule keeps every exit
    path free of network dependencies. (2026-10-01)

21. **Trade ideas: agents propose, the operator submits.** A post-close scan
    and an on-demand "Analyze symbol" request feed a multi-agent committee
    that sees real market data and writes a strict `TradeIdea` (direction,
    entry, stop, target). core-api re-runs the deterministic idea gate
    (recomputed R:R >= 1.5, geometry, entry band, direction consistency). The
    operator loads an idea into the existing order ticket, chooses the size
    and submits through the one order path. No LLM output is ever submitted
    without that human action, so principle 1 / decision 7 stand: the model
    fills in a form, it does not send it. Runs alongside the automated
    strategy factory, not instead of it. Rationale: the legacy edge came from
    this human-approved flow (see the 2026-10-01 audit). (2026-10-01)
    - **Addendum (2026-10-24, F-44 D): a scan funnel is judged before a
      values flip.**
      - A new version of idea-scout's funnel (`IDEA_SCAN_FUNNEL`) reaches the
        paper host's morning scan only after a dry run over past sessions,
        judged by criteria written down before the run (`idea_scan_dryrun`
        and its `compare`, through the paper-run harness's `idea-scout`
        mode).
      - Its algorithm constants (the setups' offsets and bands, the score's
        terms) are versioned with the funnel, as `swing_v1`. Changing one
        makes a new version, judged the same way. Its operating thresholds
        are configuration.
      - `swing_v1`'s dry run failed one gate, G0: the movers replay
        reproduced 2 of 12 sessions. G1–G3 passed with all six setups
        armed. The operator overrode G0 and chose the five-day live gate,
        with the breakout setups only (operator, 2026-10-24: "option 2,
        breakout setups only").
      - With one family armed, the default 3 per family caps a scan at 3,
        and G3's yield clause "5 candidates on ≥ 6 of 12 sessions" cannot
        pass (0 of 12). The devbox therefore runs 5 per family
        (`IDEA_SWING_MAX_PER_SETUP=5`). Replayed, breakout only at 5 passes
        G1–G3 (5 on 8 of 12), so G0 is the only gate overridden. The value
        was chosen after the first replay, so it is a setting, not a
        registered step. Record:
        `docs/verification/2026-10-24-f44d-scan-dryrun.md`.
      - What stands: the scan calls no model, and an idea still only fills
        in a form.

22. **Strategy briefs: the operator asks, agents author, the gate decides, an
    admin activates.** An admin writes a brief in the web UI: a registry
    instrument, an objective, long-only or not. core-api validates and queues
    it. agent-runner's brief worker claims it and runs the existing factory
    pipeline on demand: the deterministic gate inline, then registration and
    promotion. Each run is capped per run and per New York day. core-api's
    own promotion gate (it recomputes the spec's geometry and runs its own
    backtest) records approve or reject, and the brief shows core-api's
    verdict, never the worker's. Activation stays a separate admin step on
    `/factory/:id`.
    - What it revisits: SP4's "zero mutation on `/factory`" and the scheduler
      design's "a factory UI is separate scope". The browser gains a request
      to author. It does not gain a registry write, a promotion or an
      activation.
    - What stands: principle 1, principle 2 and decision 7. Live LLM spend for
      briefs is armed on the paper host only (`check_overlay_policy.py`).
    - Rationale: the operator could not create a strategy at all; briefs
      lived in a repo YAML read once at boot (operator, 2026-10-09: "there
      isn't really a workflow to create strategies"). (2026-10-09)

23. **Bots may trade followed US equities.** A `SYM.US` id outside the
    registry may be followed: core-api checks Alpaca's asset (active,
    tradable, us_equity) and a cap of 20, then the platform streams, stores
    and measures it like a registry equity. A bot or service principal may
    open a position only in a registry instrument or a followed equity,
    behind the same cached asset lookup, failing closed, and only where
    `BOT_FOLLOWED_EQUITIES` is armed (paper only). A bot entry on a followed
    equity with no known gap statistic is refused. The promotion gate
    refuses a pass on under one year of stored history.
    - What it amends: decision 20's "never bot or service principals".
      Human orders keep 20's any-`SYM.US` rule, crypto stays registry-only,
      and closes, flatten and panic never consult the set.
    - What stands: principles 1, 2, 6 and 7; the registry's ids.
    - Built in slices (epic #254). Until S6 (#261) ships, the order path
      still refuses a bot's `SYM.US` open, and activation is held for a
      non-registry instrument.
    - Rationale: the operator wants to author and run strategies on any
      stock (2026-10-17: "search for tickers to make a strategy on"); the
      seven registry instruments were the whole tradable set for bots.
      Design: `docs/superpowers/specs/2026-10-17-strategies-on-any-us-stock-design.md`.
      (2026-10-17)

24. **The ticket may ask an LLM analyst for a bracket's levels.** On the
    operator's click, core-api queues an ask with its own facts (the
    split-adjusted daily bars, ATR(14), the rule-based suggestion, the gap
    tails), and agent-runner's levels worker answers it with one model call.
    core-api checks the proposed stop and target before the ticket shows them
    as usable: sides, tick grid, and the idea gate's floors (recomputed
    reward/risk >= 1.5, stop at least 0.5 and at most 5 ATRs away). The
    model's stated ratio is flagged when it differs, never used. Only the
    operator's click fills the take-profit and stop-loss, and only their own
    submit sends the order.
    - What it extends: decision 21. The model fills in two fields of a form;
      it does not send it.
    - What stands: principle 1, principle 2 and decision 7. Spend is capped
      per ask (`LEVELS_RUN_CAP_USD`, $0.25) and per New York day by core-api
      (`LEVELS_ANALYST_DAILY_COST_CAP_USD`, $2, at most 20 asks), and the
      analyst is armed on the paper host only, both sides together
      (`check_overlay_policy.py`).
    - Rationale: the operator asked on 2026-10-09 and again on 2026-10-19
      ("have the trading analyst suggest a bracket"). The rule-based
      suggestion shipped first; this is the analyst, on a click, capped.
      (2026-10-19)

25. **The operator's phone is a thin client of core-api.** `telegram-bot`
    talks to Telegram by long polling and to core-api over the routes the web
    UI and the MCP server already use; it holds no broker client, no database
    and no order logic. It admits one Telegram user id, in a private chat,
    and leaves any group it is added to. Its first slice is alerts (core-api's
    read routes and every service's `/readyz`, through a state machine that
    fires once, reminds, resolves, and says "could not check" rather than
    staying silent) and read-only commands. An action from the phone (a
    close, a cancel, an order) is a later slice behind
    `TELEGRAM_ACTIONS_ENABLED`, and when it comes it is sent with the
    operator's own token, never the shared service token, so core-api judges
    it as the operator's (a gap breach warned, not refused; extended hours
    allowed) and records it as theirs.
    - What stands: principles 1, 2 and 9. Every order still enters at
      `POST /orders`; the bot adds a client, not a path. Principle 7: armed
      on the paper host only, by `check_overlay_policy.py`, and its one
      public egress is pinned to Telegram's published subnets.
    - What it refuses: bus-derived alerts (the Gemini sketch). The facts
      worth an alert are core-api's judgements (reconcile stalled,
      protection alarm, risk degraded), not raw order events; a push model
      cannot tell silence from health, and a second reader of the
      order-event topic would re-derive them, differently. Fill receipts
      from the existing `oms.order_events.v1`, if the operator ever wants
      them on the phone, are a separate, later slice with no contract
      change; they add nothing to the alerts.
    - What it clarifies: CLAUDE.md's "call vendor APIs from bots, agents,
      or web" names market and broker vendors. Telegram is a notification
      channel reached by `telegram-bot` alone, over an egress pinned to
      Telegram's published subnets; it is not a vendor, and `telegram-bot`
      is held to the no-vendor rule like `mcp-server`.
    - Rationale: the operator asked for a Telegram interface (2026-10-22),
      with a Gemini brainstorm to measure the design against. Design and
      the alternatives: `docs/superpowers/specs/2026-10-22-telegram-bot-design.md`.
      (2026-10-23)

26. **An admin setting may narrow what env arms; it never arms.** core-api
    stores a small allow-listed set of operational switches
    (`contracts::admin_settings`, `admin_settings` and
    `admin_setting_history`). An admin changes them in the web UI, and every
    change records who, when, the old value and the new. An unset key reads
    as its default. The first is `idea_daily_scan` (`on` | `paused`).
    Paused, idea-scout runs no scheduled scan, core-api refuses scan
    candidates and holds unanalysed scan ideas, and the operator's own
    Analyze requests still run.
    - What stands: env and the overlay values decide what is armed where.
      `check_overlay_policy.py` still enforces them, and principle 7 still
      holds, since livebox and prod arm nothing a setting could pause.
      Secrets and endpoints stay in env, and no setting sits in an order path
      (principles 1 and 2).
    - What it clarifies: CLAUDE.md's "config via env + overlay values" covers
      deployment configuration. An admin setting is operational state, like
      an activation pointer (22) or the followed set (23). It may only pause
      what env arms, or choose among options env arms. A new key is a code
      change: an entry in the allow-list, so core-api refuses keys and values
      it does not know.
    - What it refuses: reusing `admin_actions`, which is the emergency-sweep
      log. The web UI reads any other row there as an unreadable sweep, and
      an extra row breaks the `panic_started` → `panic` pairing.
    - Rationale: the operator asked for a toggle to stop the committee's
      automatic grading when they are not testing it (2026-10-24: "can i
      have an admin toggle to turn off the daily analysis of the
      scanner/ideas too"). Until now the only stop was a `kubectl set env`
      that a deploy does not undo. The ETF look-through's holdings source
      is the next setting. Design:
      `docs/superpowers/specs/2026-10-24-idea-scan-pause-design.md`.
      (2026-10-24)

27. **An earnings report already out is a past catalyst, not upcoming risk.**
    Finnhub's calendar lists a report on its date, so a stock that reported
    before today's open read as "earnings in 0 days" all day, and the scan's
    blackout dropped it. Now a report counts as out (`EarningsEvent::issued_at`)
    when its New York date is past, when it is today's before-open report and
    the session has opened, when it is today's during-market report and the
    session has closed, or when the vendor has actual figures. An after-close
    or untimed report dated today stays upcoming until the vendor has
    actuals.
    - The scan's earnings blackout and the context's `earnings_in_days` look
      only at reports not yet out. A replay of a past session strips today's
      actuals and reads the date and time alone.
    - The context reads the calendar `IDEA_EARNINGS_LOOKBACK_DAYS` (5)
      calendar days back as well. For the latest report out in that window
      it stores `earnings_reported_days_ago` (a typed fact, migration 0030),
      the EPS and revenue surprise idea-scout computes from the vendor's
      actual and estimate, and the counts of Massive's per-article sentiment
      labels for the symbol on up to `IDEA_REPORT_NEWS_LIMIT` (20) articles
      since the report. No article text is added: only labels, counted.
    - The gate flags it `EarningsReported { days_ago }` and drops
      `EarningsUnknown` beside it: the next report is a quarter away, not
      unknown. It is a flag, never a violation. The committee reads one
      "Last earnings" line in its header; no prompt file changed.
    - What it does not do: decide the trade from the sentiment. The labels
      are information for the committee and the operator; nothing gates on
      them.
    - Rationale: the operator, on a SOFI idea flagged "earnings in 0 days"
      for a report issued before that day's open (2026-10-28): "can we check
      if it's issued already, i think if it's issued read the sentiment and
      allow the trade". (2026-10-28)

28. **SOXL trades through a dedicated desk lane, decided by a spec.** A
    "SOXL desk" is a strategy spec run by bot-runtime on the one Alpaca
    account, fed by scheduled scan jobs over SOXL and its index constituents.
    Once it is live, SOXL trades happen through the desk or not at all.
    - What stands: every principle. The desk is a bot like any other (one
      order path, broker-held brackets, paper first, live by values file),
      and it trades only the platform's account (principle 9); the
      operator's other brokerage accounts stay outside the platform.
    - What it adds: ATR-multiple stops and targets, trend-age, breadth and
      VWAP/volume signals, input-only instruments and a target realism gate,
      all additive to the strategy spec (principle 3) — optional fields on
      v0.2, as `side` was, not a v0.3 (ATR exits shipped that way in D2,
      2026-11-29). Ring 1 holdings
      come from the ETF look-through (S2–S3), not a second loader.
    - What it refuses: an LLM deciding a desk trade, SOXS or any inverse
      fund, and oversized multi-day holds unless the operator changes that
      rule explicitly.
    - Rationale: the operator, after a fall of manual SOXL losses driven by
      position management rather than direction (2026-11-27: "a separate
      trading agent for it that actively scans on schedules and manages the
      position, just specializing in this stock and all companies supporting
      it"). Design: `docs/superpowers/specs/2026-11-27-soxl-desk-design.md`.
      (2026-11-27)

29. **LLM desk signals are advisory and one-sided.** A sentiment sweep in
    agent-runner scores news, price action and risk for SOXL and its index
    names every 30 minutes and publishes `desk.signals.v1`
    (`consider_entry` | `reduce` | `block`, with an expiry). bot-runtime reads
    it as one input to the desk spec.
    - `block` and `reduce` act at once: they can only make the desk more
      cautious. `consider_entry` trades only when the spec's own price and
      breadth conditions confirm it independently.
    - Rust recomputes every number it acts on (size, stop, target, weighted
      sentiment); numbers in the message are ignored. An expired or missing
      sweep counts as `block`.
    - What it refuses: a message that is an order, or a Rust consumer that
      obeys rather than decides (principle 1). The legacy validator that was
      not wired to block is the failure this prevents.
    - Rationale: the operator (2026-11-27: "it should just fire a message and
      tell our rust based container to trade, the agent shouldn't trade
      directly"). (2026-11-27)

30. **Indicator math lives in a pure decimal crate; the Desk Mood Index is
    computed, not scraped.** ATR (moved out of `trade_idea::levels`), moving
    averages, McClellan, percentile ranks and the Desk Mood Index — a 0–100
    composite of the seven indicators CNN's Fear & Greed uses, scored by the
    platform's own rules — live in a dedicated library crate with no network,
    vendor client or clock. Data reaches it from batch jobs through
    `context-sources`.
    - `rust_decimal` throughout (principle 4). Open-source TA crates (`ta`,
      `yata`) are allowed only as test dev-dependencies, to cross-check values.
    - The index recomputes on every `md.bars.1m.v1` bar close, timestamped
      from the bar, publishes `md.mood.v1` with per-component live/carried
      flags, and is stored as a TimescaleDB series (`mood_1m` plus
      aggregates) that agents read through an mcp-server tool returning
      Rust-computed trend features.
    - The desk acts on a smoothed value and never opens a trade on mood alone.
    - What it refuses: scraping CNN's unofficial feed, and hard-coding vendor
      API calls in the indicator crate.
    - Rationale: the operator (2026-11-27: "we can compute our own"; "we want
      a dedicated library/crate though, not hard coded calls to apis"; "i think
      every minute is good in theory"; "have it keep a tred/timeseries data for
      the agents to analyze"). Crate layout is open in the design. (2026-11-27)

31. **Price context only shrinks the desk.** An underlying risk level
    (normal / elevated / high) built from the index constituents' extension in
    ATRs, narrowing leadership, top-holding concentration and earnings
    clustering multiplies the desk's position size down (starting values 1.0 /
    0.75 / 0.5) and blocks adds at high. Drawdown-recovery statistics and a
    time-and-volume-at-price profile inform stop width and placement.
    - What it refuses: forcing an exit, skipping a stop, permitting an
      unplanned add, sizing above base, and treating "near the 52-week high"
      or "far below it" as a direction call. SOXL's history does not support
      either: near-high days led to a median +10.9% over 60 days, and the
      strong 80%-drawdown recoveries rest on about three episodes.
    - Drawdown is measured on the underlying index, not SOXL's decaying price.
    - Nothing changes live sizing until walk-forward tests show high readings
      preceded larger drops.
    - Rationale: the operator (2026-11-27: "it should look at pricing of all
      underlying stocks and see if near peak and declare that high risk";
      "i would treat it as something to highly consder position sizing
      reducition on"). Design:
      `docs/superpowers/specs/2026-11-27-soxl-desk-design.md`. (2026-11-27)

32. **The desk decides on three separate scores, under a data-quality gate,
    and every decision replays.** Adopted 2026-11-28 from an external design
    review, adapted to this platform
    (`docs/superpowers/specs/2026-11-27-soxl-desk-design.md` § "Decision
    model, data quality and audit").
    - Direction, relative value and risk are scored separately (−100..+100,
      confidence, per-input contributions, a declared horizon) and never
      blended; NO TRADE is a first-class, logged outcome. A signal never
      controls a horizon other than its own.
    - Data quality is a subsystem (GOOD / DEGRADED / UNRELIABLE /
      UNAVAILABLE); UNRELIABLE or UNAVAILABLE allows no new risk. Missing data
      is never zero-filled.
    - The desk trades cash only. Size cuts (DECISIONS 31, data quality) are
      computed in spec-engine before an order exists; the risk engine keeps
      F-11's refuse-never-resize rule.
    - Every cycle persists inputs, scores, rule outcomes and the LLM message
      with model and prompt versions, so a decision replays exactly. The LLM
      message gains horizon, thesis, evidence for and against, invalidation
      conditions and snapshot/version fields.
    - LLM signals start in shadow. Comparison runs (deterministic only, each
      model, both, cash) live in the backtester and a shadow simulator, not
      in extra broker accounts (principle 9).
    - Relative value (premium/discount to estimated NAV) is built last and in
      shadow; order-book depth waits for a depth feed; macro context folds
      into the Desk Mood Index.
    - What it refuses: SOXS entries on a bearish read (DECISIONS 28: shrink,
      flat or `block` instead), a second broker account for comparisons, and
      an LLM veto that only "requests review" (DECISIONS 29 stands).
    - Rationale: the operator (2026-11-28: "can you adopt all the elemens").
      (2026-11-28)

33. **SOXL and SOXS are reserved from the strategy factory; the factory's
    schedule is emptied.** The SOXL desk is built beside the factory, not
    through it.
    - `contracts/registry/instruments.yaml` gains an optional `factory` key
      (default `true`); SOXL.US and SOXS.US carry `factory: false`.
      `contracts::brief_ops::factory_allows` is the one check: core-api
      refuses a brief on a reserved instrument (`factory_excluded`, however
      the instrument is named), web-ui shows the same refusal before sending,
      and agent-runner drops a scheduled brief on one at load with an error
      log.
    - `services/agent-runner/factory_schedule.yaml` keeps one brief, a SPY
      paper order-path exercise (`spy-order-path-exercise`, long-only),
      replacing the SOXL/SOXS paper bots as the order path's regular traffic.
      The BTC, ETH, MSFT, SOXL and SOXS briefs are removed.
    - What this does not do: deactivate strategy versions already active on
      the paper host. That stays an admin's step (principle 1).
    - Rationale: the operator (2026-11-28: "build this next to the existing
      factory and remove existing strategies and set the factory layer not to
      work with soxl/soxs for requesting a new strategy"; chose "all factory
      strategies" removed and "add a SPY paper bot"; then "table the strategy
      engine for now and focus on this feature"). (2026-11-28)

34. **The desk's core is pure, fed by one frozen snapshot per cycle.**
    Adopted 2026-11-29 from the external review's Revision 2, adapted
    (`docs/superpowers/specs/2026-11-27-soxl-desk-design.md` § "Revision 2
    adoptions"; that section wins over earlier ones where they differ).
    - The ingestion side freezes an immutable `MarketSnapshot` per cycle;
      the deterministic core and the LLM analysts read the same one, and a
      `desk.signals.v1` message on any other `snapshot_id` is rejected.
    - The signal engine, recommendation validator and risk/lifecycle manager
      are pure functions of snapshot, portfolio state and an explicit
      timestamp; decimal newtypes (`Price`, `ShareQty`, `BasisPoints`,
      `Score`, `Confidence`) keep replay bit-for-bit.
    - Scoring starts from five orthogonal measures; everything else joins by
      ablation. Volatility sizes (inverse-ATR) and never votes on direction;
      the final size is the smallest of every cap. Relative value is only a
      dislocation gate that can block, never enter.
    - Positions follow an explicit lifecycle (FLAT, PENDING_ENTRY, OPEN,
      SCALING/TRIMMING, EXITING, COOLDOWN) with horizon time stops; there is
      no SOXL↔SOXS flip. Planned orders are collared limits; emergency exits
      escalate to market rather than hang.
    - News is deduplicated, stripped of price recaps, tagged by weight tier
      from current index weights, and timestamped published vs ingested
      before any model sees it. Models get news, the calendar and regime
      labels, never raw bars; the thesis is written blind to open positions,
      with a separate invalidation check for those.
    - Historical bars must match live bars' trade filter (F-25) before a
      backtest counts: `tools/backfill` loads Alpaca's pre-built bars today.
    - What it refuses: SOXS and flips (DECISIONS 28), parallel accounts and
      GPT comparisons (principle 9, DECISIONS 32), an advisory-only veto
      (DECISIONS 29), a fixed tier list, float scores.
    - Rationale: the operator (2026-11-28: "see if you agree with this review
      or modifications"; 2026-11-29: "spec it now, no building yet").
      (2026-11-29)

35. **Strategies are also tested on every index constituent, weighted by
    index weight.** A basket mode in the backtester runs one spec on each
    constituent from a weights file (the SOXX holdings) with the same costs
    and fill model, and reports weighted averages, worst case, breadth and
    concentration of the edge, coverage and a per-name table beside the
    spec's SOXL result.
    - It is an outer loop over the existing single-symbol engine (principle
      8); nothing inside the engine changes.
    - It can only veto: the SOXL backtest stays the primary result, because a
      weighted average of separate runs is not SOXL's path-dependent 3x
      daily return.
    - Fixed-percent-only specs are marked not comparable across names;
      today's weights applied to the past are labelled survivorship-biased;
      thresholds are fixed before the first run.
    - Rationale: the operator (2026-11-28: "backtest strategies against all
      the components of the index and average it by weight"). Specified, not
      built: the operator is holding code changes until the docs are done
      (2026-11-29). (2026-11-29)
