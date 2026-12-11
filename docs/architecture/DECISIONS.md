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
    - **Amended 2026-11-30: read-only by credential, not only by code**
      (operator, arming it: "we're not giving it write access to
      anything"). The bot had read core-api with the shared
      `BOT_SERVICE_TOKEN`, which bot-runtime places orders with: its code
      never wrote, but its credential could. It now holds its own
      `TELEGRAM_READ_TOKEN`, generated once by the deploy into
      `telegram-secrets`, and core-api (`READ_SERVICE_TOKEN`) refuses that
      token 403 on every POST, PUT, PATCH and DELETE in the auth middleware,
      before any route, so a route added later needs no guard of its own.
      This rests on no GET route changing state (audited the same day).
      Slice 2's actions, should they ever come, would need a different
      credential and a new decision. `TELEGRAM_ACTIONS_ENABLED` stays false
      on every overlay.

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
    - Revised 2026-11-29 by 39: `consider_entry` is logged only, and a sweep
      that is off on purpose is not a `block`.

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
    - Revised 2026-11-29: the scores are logged only until they beat the
      first version (36); the cash-only rule is enforced in the order path
      (37); model comparisons run forward only (39).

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
    - Revised 2026-11-29: the pure core and the scores wait for the first
      version (36); bar parity is re-decided (38); the sweep has its own
      snapshot (39); the first lifecycle has no SCALING or TRIMMING, and
      collared orders wait (40).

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

36. **Evidence comes before more engine work, and the desk's first version is
    small.** Adopted 2026-11-29 from a review of the desk design against the
    code and SOXL's price history
    (`docs/superpowers/specs/2026-11-27-soxl-desk-design.md` § "Build order
    and the first version").
    - The hours the desk would trade have had no upward drift that can be told
      from zero. Since 2016 SOXL's overnight sessions (close to open) sum to
      +723% (t 3.35) and its intraday sessions (open to close) to +171% (t
      0.65); since the 2021-08-25 index switch, +278% (t 1.58) and +78% (t
      0.37). Intraday still carried about 60% of the variance
      (`docs/verification/2026-11-29-soxl-overnight-intraday.md`). A
      long-only desk that is flat before the close has to earn everything
      from timing.
    - So the next task is a window study on 1-minute history: the 7:00am to
      12:30pm PT window's own returns, and whether each of the five core
      measures (DECISIONS 34) says anything about them. Its pass marks, and
      the result that stops the build, are written down before it runs.
    - The first version extends the existing `signal_based` spec: the core
      measures the study supports as pass/fail signals, an entry window and a
      flatten tied to the session, fixed-dollar-risk sizing, a daily stop.
      One bracket in, the whole position out.
    - The three scores (32), the sweep's messages (29), the Desk Mood Index
      (30) and the price-context level (31) are computed and stored and
      decide nothing. Each earns authority only by beating the first version
      in a forward comparison. A spec kind of the desk's own, with the pure
      core, is built only if the scores earn it.
    - Validation is pre-registered: pass marks are numbers set before a run;
      every backtest run of a desk spec is logged, so the number of tries is
      known; the most recent six months are held back to the end; "positive
      in every window" gives way to a stated share of windows and a pooled
      lower bound above zero. The paper period is an operations gate: at one
      trade a day it yields 60–90 trades, and an edge worth a tenth of the
      planned loss per trade needs about 400 to be told from luck.
    - What it revisits: the order of PLAN's desk tasks, and DECISIONS 32 and
      34, whose scores, lifecycle states and pure core stay the design's
      direction but are no longer what is built first.
    - What it refuses: more engine work ahead of the window study; reading
      the overnight result as a reason to hold overnight (34 nights since
      August 2021 opened more than 10% down, the worst since 2016 −31%; the
      decision stays open).
    - Rationale: the operator, on the review's recommendations (2026-11-29:
      "yes go ahead and update everything and add the misssing items, clean up
      the stale ones"). (2026-11-29)

37. **The desk's limits are dollar limits on SOXL, checked twice.** Design
    § "Limits".
    - In the spec: sizing risks a fixed dollar amount at the stop against a
      capital line stated in dollars. Exposure, a daily stop and a drawdown
      kill are measured on SOXL's own position and P&L, read from core-api's
      fills ledger, never on account equity.
    - Two loss limits, not one. The daily stop closes the position, ends new
      entries for the session and resets at the next open. The drawdown kill
      flattens and halts the desk until a person re-arms it; no new spec
      version is needed.
    - In the order path: core-api checks the same limits itself, keyed on the
      instrument. It refuses an order that would take SOXL above the position
      cap (the cash line: this is "no margin"), an opening order once the
      day's realized SOXL loss reaches the daily stop, and an opening desk
      order outside the session window. It refuses and never resizes (F-11).
    - SOXL is reserved in the order path while the desk is armed: an
      operator's opening order on SOXL is refused, and a service order on
      SOXL must carry the desk's strategy id. An opening order on SOXS is
      refused from everyone. A closing order always passes.
    - Before the desk is armed on an account, that account holds no SOXL and
      no SOXS: the desk adopts whatever SOXL position it finds and closes
      whole positions.
    - What stands: the risk validator stays blind to the caller
      (`risk/request.rs`: `strategy_id` is metadata). The instrument rules sit
      in `submit::http`, which already tells an operator from the service
      principal. Principle 9 stands: these are limits on one instrument in
      the one account, not a per-user partition.
    - What it replaces, for the desk: the spec's `daily_loss_kill_pct` and
      `max_drawdown_kill_pct`, which compare whole-account equity with the
      broker's prior-close equity (a cash transfer or another strategy moves
      them: BACKLOG F-49) and halt the version until a new one is activated.
    - What it refuses: a percent-of-account limit as the desk's only loss
      limit, and a limit only the bot enforces on itself.
    - Rationale: as 36. The amounts are open decisions in the design.
      (2026-11-29)

38. **A backtest has to see what the live desk sees.** Design § "Backtest and
    live see the same thing".
    - The backtester simulates the broker-held stop and target of an open
      position against each bar's low and high, stop first when one bar holds
      both, from the two prices fixed at entry. Today it exits only when a
      bar closes through the level (BACKLOG F-48).
    - One snapshot builder serves live and the backtester. A cycle decides
      when every input's bar for that minute has arrived or a deadline has
      passed; a name that missed is marked missing and never carried forward
      silently.
    - The bars a decision was made on are kept with it. The nightly repair
      (F-36) may correct the stored series; it never rewrites the as-decided
      copy.
    - Session gates come from a market calendar file (holidays and early
      closes) that live and backtests both read, stated as minutes after the
      open and before the close. A fixed 12:30pm PT flatten falls after a
      1:00pm ET close. `common::session` keeps its fixed windows for
      everything else.
    - ATR for stops is measured on a timeframe the spec names
      (`exit.atr.timeframe`); the D2 ATR uses the spec's own bars.
    - Input instruments arrive as Alpaca's minute bars, not as trades; SOXL
      keeps trades. The inputs are registry entries marked input-only,
      generated from the holdings file.
    - Bar parity is re-decided, revising DECISIONS 34 and the operator's
      first choice of 2026-11-29 ("rebuild from trades"): count decision
      flips first (the first version's rules replayed on the bars as seen
      live and on the repaired bars), then rebuild SOXL alone from trades
      only if flips appear. The measured differences were prints lost in the
      live stream and Alpaca's later revisions, which rebuilding history does
      not address, and five years of all 31 names is on the order of ten
      billion prints.
    - Rationale: as 36. (2026-11-29)

39. **The sweep's status and authority, corrected.** Revises DECISIONS 29, 32
    and 34. Design § "Sentiment sweep and desk signals".
    - `consider_entry` is logged and never acted on: entries come only from
      the spec's own rules. `block` and `reduce` are the only actions with
      authority, and both only shrink. (29 said `consider_entry` "trades
      only when the spec's own price and breadth conditions confirm it
      independently". Entries that need the spec's conditions either way are
      not changed by it.)
    - The sweep has its own 30-minute cycle and snapshot. A message is valid
      while it carries the latest sweep snapshot's id and has not expired.
      (34 rejected a message "on any other `snapshot_id`" than the current
      cycle's. Decision cycles last a minute, so that rejects every message.)
    - The sweep reports its state every cycle: `running`, or `off` by
      configuration or a spent budget. Off means the desk trades on its own
      rules. Configured on and silent for 60 minutes means `block`. (29's
      "An expired or missing sweep counts as `block`" made a spent budget and
      an outage one state, against the design's own "the desk trades on price
      rules alone".)
    - Until the order path can move a stop or sell part of a position (40),
      `reduce` is recorded and treated as `block`.
    - Models are compared forward only: a model has already read the history
      a backtest would replay. The comparison restarts when a model or prompt
      version changes. (32's comparison runs "in the backtester" now means
      the deterministic runs only.)
    - In the first version the sweep runs in shadow (36). Whether the live
      host runs it at all is an open decision: every LLM worker is
      paper-host-only by CI policy today.
    - Rationale: as 36. (2026-11-29)

40. **Position management starts with one bracket.** Revises DECISIONS 34's
    lifecycle and order tactics. Design § "Revision 2 adoptions" and
    "Limits".
    - Measured in this repo: a resting bracket's legs reserve every share
      (2026-08-20); a bot's only reducing action is a whole-position close;
      core-api has no call to change a resting order; and an order placed
      beside resting protection has been refused once as a wash trade
      (2026-08-04) and accepted once (2026-10-14).
    - So adds, trims, partial profit-taking and moved stops wait for three
      paper measurements: a second bracket beside the first, changing a stop
      leg's price, and selling part of a bracketed position.
    - First-version lifecycle: FLAT → PENDING_ENTRY → OPEN → EXITING →
      COOLDOWN. Lifecycle state (entry time, the levels resolved at entry,
      the cooldown's end) is stored in core-api and re-read at boot, so a
      restart resets nothing.
    - When partial exits are built, each is its own bracket placed at entry,
      so no share is ever without a stop. When moving a stop is built, a stop
      may only tighten.
    - First-version entries are market orders in regular hours, as every bot
      sends today, with slippage measured on paper. Collared limits and
      escalating exits wait: the risk engine refuses a plain limit that is
      already marketable.
    - Trading halts and limit bands on SOXL are read from the feed; a halted
      or band-limited SOXL allows no new risk.
    - Rationale: as 36. (2026-11-29)

41. **The desk's evidence is judged on the underlying stocks, not SOXX or
    SOXL.** The window study (D14), and the signals it tests, measure the
    index's constituents: each one's return over the desk's window, combined
    by index weight. SOXL is shown beside that in every report, after costs,
    with how closely it tracked 3 × the composite, and is not what a study
    passes or fails on.
    - SOXX is not used as a stand-in for the index in any backtest. The
      relative-strength measure (34's SOXX/QQQ ratio) becomes the
      constituents' weighted composite against QQQ.
    - Each signal that passes on the composite is also tested on each
      constituent alone (35's basket check), so an edge carried by a few
      names does not pass.
    - What stands: the desk trades SOXL, so the money is made or lost in
      SOXL's fills and costs. The walk-forward backtest (D11) still trades
      SOXL; this decision is about where a signal is found and judged.
    - Caveat, stated in every record: the weights are today's holdings
      applied to the past, which favours the names that grew.
    - Rationale: the operator (2026-11-29: "i don't consider backtests on
      soxx valid"; "you can validate against soxl and display in a report,
      but i don't trust soxl it's too volatile and the underlying stocks are
      really what we need to focus on to understand it"). (2026-11-29)

42. **The desk's risk monitoring runs around the clock.** Broker stops only
    trigger in the regular session (measured 2026-08-21), so the desk watches
    for itself outside it.
    - Deterministic monitoring covers every hour the stack can trade
      (4:00am–8:00pm ET): SOXL and the constituents' bars, gaps, halts and
      data quality, alerting through the Telegram bot.
    - The news sweep runs around the clock, weekends included, under the
      desk's LLM budget: at least every 30 minutes (the operator, 2026-11-29:
      "do the fucking checks ever half hour"), and sooner when news or an
      event wakes it (43).
    - Authority stays one-sided (29, 39): it may alert, `block` the next
      session's entries and, if overnight holds are ever allowed, exit a
      held position with an extended-hours limit (the F-3 path, verified
      2026-10-16). It never enters.
    - What it cannot do: exit during the dark stretch (8:00pm–4:00am ET,
      weekends, holidays), when nothing trades in the stack. A move there
      arrives as a gap at 4:00am, and only position size limits it. D14
      measures how much of the worst overnight moves landed there.
    - What it does not decide: whether the desk holds overnight. That stays
      open.
    - Rationale: the operator (2026-11-29: "no stops don't protect us that is
      the whole point of monitoring it 24h"; "i want the risk desk
      monitoring 24h"). (2026-11-29)

43. **The sweep wakes on news and events, not only on a clock.** A batch job
    polls the Alpaca news API every 2 minutes, with no model, and wakes
    triage when new articles arrive for SOXL or a constituent. The
    deterministic monitor (42) also wakes it on a significant event: a large
    move in ATRs, a gap, a halt or limit band, a volume spike. A 30-minute
    check runs regardless, so a silent sweep is told apart from a quiet
    market.
    - Why: news reaches the model in a minute or two instead of up to 30,
      and a quiet night costs almost nothing. At the configured prices
      triage was already cents a day; the deep-analysis calls, which are
      triggered by events, are most of the cost either way.
    - A story or event already escalated is not escalated again.
    - The poll is a plain HTTP read from a batch job (about 720 calls a
      day), inside the broker-call pacing rules; only feed handlers and
      batch jobs touch vendors, and only agent-runner calls a model.
    - Authority is unchanged (29, 39, 42).
    - Rationale: the operator, choosing it over a fixed 15-minute cadence
      (2026-11-29: "lets do option 3, we could always wake up the lllms on
      siginficant events from that"). (2026-11-29)

44. **The desk is paused; phase 1 of its monitoring is an index watch that
    only notifies.** The window study (D14) stopped the desk's design, so
    nothing trades. What runs instead is the monitoring of 42 and 43, cut to
    its alerting half, as three pieces:
    - `index-watch`, a new batch job (vendor access, never a model): every
      2 minutes, around the clock, one Alpaca snapshot call for the 29
      constituents with bars on Alpaca (DECISIONS 41; SKHY has none) and
      SOXL, one news call for the whole set, and once a New York day their
      daily bars. It detects, against each name's own 14-session ATR: a move
      inside a 30-minute window (1.5 ATR for a constituent, 1.0 for SOXL), a
      gap at the first pre-market trade and at the open (1.5 ATR), and
      volume running 3 times its pace. Falls and gaps down notify (twice the
      threshold pages); rises and volume go on the board only. The board of
      trends (day, 5- and 20-session change, the window's move in ATRs, ATR,
      relative volume, 20 closes) is replaced every tick.
    - agent-runner's triage worker labels each fresh news item: the
      guardrail's paraphrase, then one cheap-tier call that returns two
      closed labels (sentiment, impact) and a one-line note. core-api decides
      from the labels alone what is sent (negative and major pages, negative
      and minor warns, major otherwise informs); the model's words are shown,
      never acted on. Capped per item and at the desk's $10 a New York day
      (operator 2026-11-29).
    - telegram-bot sends each notifying event once, and warns when the watch
      stops ticking. web-ui's `/watch` page shows the board, the events and
      the news for one name or all.
    - Alerts only: none of it can place, block or change an order, and 42's
      `block` and extended-hours exit are not built. No frontier model is
      called in this phase; escalation of a major item to one is phase 2.
    - Paper host only (`check_overlay_policy.py`).
    - Rationale: the operator (2026-11-29: "lets pause the desk and do 24 h
      monitoring, it can watch for negative sentiment or events and notify
      me as phase 1, notifications via telegram"; "build the event watch and
      news watches, and a dedicated dashboard showing news, trends and events
      for the underlying stocks in the index"). (2026-11-29)

    - **Amended 2026-12-04: a tick a minute.** `WATCH_TICK_SECS` 60 (was
      120), so the board's prices and the desk's direction, risk and stance
      refresh every minute (operator: "can we also have the index watch
      update the pricing and direction on ticks once per minute"). One
      Alpaca snapshot call and one news call a minute, about 2,900 a day,
      inside the pacing rules. `WATCH_STANCE_PERSIST_TICKS` goes to 4 so a
      new stance still has to hold four minutes before it is recommended;
      the rules record is not split for it.

45. **The desk's features run on the watch, and its recommendations go only
    to a notification area, each graded against what SOXL did next.** The
    operator (2026-11-30: "can we build the desk features into watch and have
    it pass recommendations only to a notification area") chose the scores
    and "why" line, the 30-minute sweep, the daily brief and a mood measure,
    with recommendations on the page and on Telegram, every one graded. In
    four parts (PLAN W4–W7); the first, deterministic, is:
    - index-watch computes each tick a **direction** score (−100 to +100,
      `1-5d`: the share of constituents above their 20- and 50-day averages,
      advancers vs decliners, the equal-weight 5-day change, SOXL against its
      20/50-day averages, 20-day highs vs lows; equal weights) and a **risk**
      level (the highest of SOXL's ATR against its last 40 sessions' and against fixed bands of ATR as a share of price (6/10/15%), SOXL's
      move today in ATRs, the watch's pages and warnings in 24 hours, and
      regular-hours data freshness). Equal weights because the holdings
      loader (D4) is not built; every input and weight is a starting
      hypothesis, labelled so on the page.
    - **News mood** is the 24-hour balance of the triage labels. It is not
      DECISIONS 30's Desk Mood Index, which needs VIX, FRED spreads and
      put/call data the stack does not have.
    - The design's decision table (DECISIONS 32) turns the scores into a
      **stance**: risk ELEVATED or worse is "no new entries"; direction at or
      past ±`WATCH_DIRECTION_STRONG` (40) is "consider an entry" or "stay
      flat"; otherwise "wait". Never SOXS (DECISIONS 28). A stance that
      changes and holds `WATCH_STANCE_PERSIST_TICKS` (2) becomes a
      **recommendation**: the "why" line from templates (never a model), the
      evidence for and against from the inputs, and what would make it wrong.
    - Each recommendation is **graded** by core-api from SOXL's price at
      issue: an hour later (regular hours only), at the close, and one and
      five sessions on. The pass marks are pre-registered in
      `docs/verification/2026-11-30-recommendation-grading-preregistration.md`
      before the first one is sent. Relative value is not built (it needs a
      NAV the stack lacks).
    - This amends 36 in one respect: the scores are shown and recommended
      from, not only logged. It changes nothing that can trade: no
      recommendation reaches an order, a spec or a limit, and the desk stays
      paused. Paper host only. (2026-11-30)
    - **Amended the same day: everything comes from the constituents**
      (operator 2026-11-30: "all data about soxl should come from the
      underlying constituent stocks, not derived from soxl itself"; "the
      weights should equal the sox index"). An index composite, the
      constituents at SOXX's holding weights (the stand-in for the index's,
      as in 41) chained from 100, replaces SOXL in every input: direction's
      trend and 5-day change, risk's volatility (bands 2/3.5/5% of the
      composite's level) and day's move, and every share at the index
      weights. The watch's move and gap alerts on SOXL move to the composite.
      Grades are the composite's move from the constituents' prices; SOXL's
      is kept beside them as a reference and decides nothing.
    - **Amended again: the funds' flows are read, never their price**
      (operator 2026-11-30: "it's fine to look at the trading volumes, and
      shorts on the stock"; "look at soxs flows too"). SOXL and SOXS (the
      3x inverse fund, a new board role `inverse`, never SOXL's reference
      price) get relative volume and volume alerts only; their move and gap
      alerts stay off. index-watch fetches FINRA's daily short-sale volume
      file each evening after 18:15 ET (posted by 18:00 ET) and backfills
      30 days: off-exchange trades only (the TRFs and the ADF), not short
      interest, and in these funds mostly market makers hedging, so it is
      shown as the share against the fund's own prior average, never as a
      count of bets. The sweep and the brief read these as `flows`; the
      rules' scores do not change, so the rules' record is untouched.
      Recommendations stay long-only: SOXS is read, never recommended.
      Prices, changes and ATRs of either fund still reach no model, score or
      grade. The sweep source becomes version 3 (pre-registration).
      (2026-11-30)
      The same evening the stocks' share joined them (operator: "a", with
      live off-exchange prints backlogged as PLAN W8): the file already
      held every watched name, so the sweep and the brief now also read the
      index's stocks' off-exchange short-sale share weighted by the index
      weights, against each name's own average (sweep source version 4).
    - **The stocks' earnings** (operator 2026-11-30, choosing earnings
      before revenue, margins and valuation, and backlogging earnings in the
      rules' risk score). index-watch reads Finnhub's earnings calendar every
      two hours (a week back to three weeks ahead) and stores the index's
      names; the sweep and the brief read who reports in the next ten days
      with their weight, the weight reporting within a week, and the last
      five days' surprises (sweep source version 5). A heads-up event is
      raised the weekday before each report, or on the day if first seen
      then, and notifies the phone for a name of 2% of the index or more.
      The rules' scores do not read it, so their record is untouched; the
      page shows it. Revenue, margins and valuation are not here: they move
      quarterly and say little on a 1–5 day horizon. (2026-11-30)
    - **The market calendar** (operator 2026-12-01: "why doesn't the watch
      know market holidays and schedules, we have that data"). It should
      have from the start: `common::session` names the broker's
      `/v2/calendar` as the source for holidays, the scanner reads it, and
      core-api reads the broker's clock. core-api now serves `GET
      /market/calendar` from the broker's calendar, cached per New York
      day; index-watch reads it once a day and uses it for the earnings
      heads-up (the next real session, not the next weekday), the FINRA
      fetch (session days only), and the board's `market` (today's hours or
      closed, the next session, a half day's close), which the sweep and
      the brief read (sweep source version 6). Unreadable, the weekday rule
      stands and the snapshot says `market: null`, never a guessed holiday.
      (2026-12-01)
    - **The stocks' fundamentals in the daily brief** (W11, operator
      2026-12-03: "lets do the rest of the index watch"). Finnhub's basic
      financials once a day: revenue growth, margins, P/E and P/S at the
      index weights, for the brief only, as background. The sweep and the
      rules do not read them, so no graded source changes. (2026-12-03)
    - **Earnings in the rules' risk score** (W10, operator 2026-11-30,
      rule chosen 2026-12-03: "Weight reporting by next session"). A new
      risk input: the index weight reporting today (not yet out) or the
      next session, at least 5% normal, 15% elevated, 25% extreme. Starts
      `rules` record 2, pre-registered before deploy; sweep version 8.
      (2026-12-03)
    - **A frontier take on each page** (W3, operator 2026-12-03: "Review
      on page alerts"). After a PAGE, a frontier model writes what it means
      for the index's stocks and what would confirm or undo it, sent to the
      phone silently after the page. A read, never a recommendation: no
      action, no grade, and neither the sweep nor the rules read it. Six a
      day and $2 of the desk's $10 at most. (2026-12-03)
    - **The stocks' off-exchange prints, shown only** (W8, operator
      2026-12-03: "Collect and show only"). feed-handlers counts the 29
      stocks' SIP trades on the existing socket without publishing them:
      the off-exchange share and $1M+ blocks, on `/watch`. Nothing scores,
      alerts or recommends from them; the sweep reads them only after its
      own record says so. (2026-12-03)
    - **Gaps every 15 minutes, up and down, in percent** (operator
      2026-12-02: "can you send me alerts on significant price gaps up or
      down and check every 15 minutes"; "price change greater than 2%";
      overnight "with a guard"; "all stocks + the index"). Amends DECISIONS
      44's gap rule (once a day, ATRs, down only): a constituent or the
      composite 2% from the last regular close alerts, and again at each
      further 2%, in pre-market, at the open, after hours, and overnight
      from Alpaca's overnight feed, where a step must hold two checks. Up
      gaps notify but stay out of the rules' risk count. Sweep source
      version 7. (2026-12-02)
    - **A price panel for the operator** (operator 2026-12-01: "a chart
      ... that shows the current pricing action/candlesticks and also vwap
      information for icesemi and soxl"; "we can do soxx and soxl, it's
      close enough"). Alpaca does not serve the ICE Semiconductor Index, so
      SOXX, the fund that tracks it, stands in; SOXX joins the registry,
      reserved from the factory, for its bars. `/watch` charts SOXX and
      SOXL with their session VWAP. It is display only and amends nothing
      above: their prices still reach no model, score or grade. (2026-12-01)
    - **The 30-minute sweep (W5).** core-api, not the model, decides when a
      sweep runs (every `WATCH_SWEEP_INTERVAL_MINS`, 30, or sooner when a
      notifying event or news triaged major or negative arrives, never
      within `WATCH_SWEEP_MIN_GAP_MINS`, 10, of the last), on which tier
      (frontier when a page or such news woke it, else cheap), and what it
      reads: a frozen snapshot of the scores, the board's figures, six
      hours of event titles and twelve of triage labels and notes. No vendor
      headline reaches it. agent-runner runs one model call (one strict
      retry) under a per-sweep cap ($0.05 cheap, $0.50 frontier); its spend
      counts against the desk's $10 a day and, within that, the sweep's own
      $5, so it cannot starve triage. The answer is held to closed labels,
      long-only (DECISIONS 28), with an expiry of 15 to 240 minutes. When its
      action differs from the last finished sweep's, core-api makes it a
      recommendation (source `sweep`), priced from the board's constituents
      at their weights and graded like the rules' (DECISIONS 45 above), its
      record kept apart. It reaches nothing that can trade. Paper host only.
      (2026-11-30)
    - **The daily brief (W6).** Once a Pacific day from
      `WATCH_MORNING_HOUR_PT` (5:00, before the 6:30 open), core-api freezes
      a snapshot of the last day (scores, board figures, event titles,
      triage labels and notes, sweep reads, recommendations with their
      grades on the composite; no vendor headline, no SOXL price) and
      agent-runner writes it up on the frontier tier under $0.50, counted in
      the desk's $10. Up to three attempts a day, ten minutes apart. It is a
      report, not a call: its answer holds no action, so nothing is
      recommended or graded from it, and it needs no pre-registration. It
      runs every day, weekends included, and says so when the snapshot is
      thin. Paper host only. (2026-11-30)
46. **The scanner's new data comes from Alpaca or free public sources
    first.** After reviewing Signal8's scanner (2026-12-07), the operator
    chose (2026-12-07: "lets use free datasources/alpaca for what we can")
    to fill F-39's gaps from what Algo Trader Plus already includes and
    from free public sources, before any paid one. A paid vendor (Massive)
    is read only where neither has the fact, and each such read is named in
    the runbook so it can be swapped out.
    - **Halts (#233):** Nasdaq Trader's public trading-halts RSS, which the
      paper host reaches (2026-12-07: 209 halts). The whole-market
      `statuses`/`lulds` subscription on Alpaca's stream is not added yet:
      Alpaca allows one stock-data connection per account (406 on a
      second), feed-handlers holds it for the live trade stream, so that
      subscription is a change to the live feed, measured on its own when
      the high-of-day and time-of-day RVOL work starts.
    - **High and low of day, time-of-day RVOL (#231 stage 2):** Alpaca
      minute bars, whole market, when that work starts; not Massive
      Advanced (#228's upgrade is not needed for them).
    - **Short interest:** FINRA's bi-monthly short-interest data first;
      Massive's endpoint (one call returns the whole settlement date, 5
      calls a minute on our key) only if FINRA's cannot be read from the
      host.
    - **Float:** no free source carries free float. Massive's float is read
      with a guard: a float above the shares outstanding in
      `universe_facts`, or one dated before a split, shows as not measured
      (2026-12-07: FFAI's was 344M, dated 2026-06-17, about 27 times the
      12.7M its price and cap imply). ETFs have none.
    - **Filings (#232):** SEC EDGAR (filings index, XBRL company facts),
      Nasdaq's published noncompliant and pending-delisting lists, and the
      exchanges' daily Reg SHO threshold files, all free.
    - **No source, not bought:** biotech event dates (PDUFA, AdComm,
      readouts) and social spikes.
    - **Universe facts (F-50 option B, operator 2026-12-08: "go with b"):**
      Massive's plan refused the nightly job with 429s from 2026-12-03, so
      `universe-facts` left Massive entirely. Type comes from Nasdaq
      Trader's symbol directory, the company's share count and SIC from SEC
      EDGAR, ADV20 and the closes that price a cap from Alpaca's daily bars.
      A cap is sized only for a common line, and not for share classes far
      apart in price (BRK.A/BRK.B). SEC asks for a declared contact; it is
      the operator's, set as the `SEC_USER_AGENT` secret, never in code.
    Evidence: `docs/verification/2026-12-07-scanner-data-probe.md`.
    (2026-12-07; universe facts 2026-12-08)

47. **CI's test jobs may run on a dedicated, unprivileged CI VM.** `rust`,
    `contracts` and `integration` run on GitHub's hosted runners, or, when the
    repo variable `CI_RUNNER` is `self-hosted`, on runners labelled
    `capybara-ci` on a separate VM on the operator's VM host
    (`docs/runbooks/ci-runner.md`). Only the runner that also carries
    `capybara-ci-db` runs `integration`.
    - **What stands:** #115.
      - Pull-request code never runs on `capybara-paper` or `capybara-live`.
      - Those hosts take only push-only jobs (`images-host`,
        `deploy-devbox`, `paper-run`) and dispatch-only ones
        (`live-readiness`, `devbox-diagnostics`).
    - **What the CI VM must be:** a separate VM.
      - Its runner user has no sudo.
      - It holds no secret and no kubeconfig.
      - The VM host's firewall gives it no route to either trading host.
      - It is in the `docker` group, which is root on that VM. It is
        acceptable only because the VM holds nothing.
      - The three jobs' tokens are read-only (`permissions: contents:
        read`): runners persist between jobs, so a later push run's token
        must not be able to write. A pull request could still leave
        something that makes a later run's tests pass falsely. Nothing
        built on the VM is deployed, and only write-access collaborators
        open pull requests, so that risk is accepted.
    - **What it changes:**
      - The hosted-only steps (the disk reclaim, `apt-get`, `rust-cache`)
        are skipped there.
      - A per-runner cargo build directory outside the checkout persists
        between runs.
      - Unsetting the variable returns every job to the hosted runners with
        no other change.
    - **Rationale:** the operator asked to "reduce costs and increase speed"
      with spare capacity on the VM host (2026-12-11). Moving the jobs onto
      `capybara-paper` was ruled out: it would run PR code beside the
      paper order path and its keys (#115), and it would load the trading
      host. (2026-12-11)
