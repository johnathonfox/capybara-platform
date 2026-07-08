# LESSONS.md — Hard-Won Edge Cases from Capybara Dashboard

> **Read-only harvest.** This document was mined from the existing codebase (code
> comments, `except`/retry branches, defensive parsing) and the git history
> (commit messages + diffs). No application code was changed to produce it. Every
> lesson cites its evidence as a `file:line` path or a git `hash`; claims not
> backed by an explicit artifact are marked `(inferred)`.
>
> **How to read it.** Lessons are grouped by the failure domain they belong to.
> Each has three lines: **What happened** (the concrete surprise), **How it was
> handled** (the fix, with a citation), and **Test the new system should carry**
> (a one-line regression the successor must keep). The point is not to preserve
> *this* code but to carry forward the vendor quirks and physics that this code
> paid to learn. Alpaca, Polygon, Plaid, Finicity, Bedrock, and DeepSeek all
> misbehave in ways no docs warned about; those are the durable bits.

---

## 1. Alpaca order-lifecycle surprises

### `trade_updates` stream carries NO `event_id`
- **What happened:** The order-event codec required `event_id: String`. Alpaca's live `trade_updates` frames carry only `at`/`timestamp`, `event`, and `order`; `execution_id` appears only on fills. So every non-execution event ("accepted", "new") failed to decode with "missing field `event_id`" and was silently dropped — the proxy fanned out nothing. Unit tests were green because the golden fixtures *fabricated* an `event_id` (the "golden master from assumptions" trap). Caught only in a live canary walkthrough. See commit `504d846`.
- **How it was handled:** Made `event_id` optional (`Option<String>`, serde default) and synthesized a deterministic `stream:<order_id>:<event>:<ts_nanos>` idempotency key when absent. The golden test was rewritten to decode a **real captured wire frame** verbatim (`504d846`, `asp/tests/golden_decode.rs`).
- **Test the new system should carry:** Decode a real captured `accepted` frame that has no `event_id` and assert it parses and yields a stable synthesized id across re-decode.

### The trading `/stream` endpoint speaks JSON, not msgpack
- **What happened:** The order upstream sent msgpack binary frames (per the design spec's "resolved decision"). Alpaca's trading `/stream` endpoint *silently ignores* binary frames and only ever responds to JSON text — so the connect handshake hung forever with no error. See commit `bb949e4`.
- **How it was handled:** Switched auth+listen to `Message::Text` JSON, dropped `rmp-serde`, and wrapped the auth→listen exchange in a 10s timeout so a non-responding upstream fails fast and backs off instead of hanging on an un-timed `ws.next()` (`bb949e4`).
- **Test the new system should carry:** Assert the trading-stream handshake is sent as JSON text and that a silent/non-responding upstream raises a timeout within N seconds rather than blocking.

### Blank optional stop-loss LIMIT crashed every plain-stop bracket
- **What happened:** The React order form serialized an omitted stop-loss limit as an explicit `limit_price: null`. `build_order_request` did a *key-presence* check (`"limit_price" in stop_loss`) and then called `float(None)` — a `TypeError` that 500'd **every** plain-stop manual bracket before submission. See `f60e356`, `app/services/order_actions.py`.
- **How it was handled:** Gate on the value, not the key: `if stop_loss.get("limit_price") is not None`.
- **Test the new system should carry:** Submit a bracket with `stop_loss={stop_price: X, limit_price: null}` and assert a valid plain-stop request is built (no `TypeError`).

### Stop-limit marketability false-reject
- **What happened:** The at-touch "is this limit immediately marketable?" guard was also applied to `stop_limit` orders. But a stop-limit's `limit_price` only binds *after* the stop triggers, so comparing it to the *current* touch is meaningless and falsely 422'd legitimate stop-entries whose limit is deliberately through the present market. See `ce9b0af`, `app/services/order_validators.py:189`.
- **How it was handled:** Restricted the marketability check to plain `limit` orders only (`order_type != "limit"` → skip). Market, stop, stop_limit, and bracket child legs all bypass.
- **Test the new system should carry:** A `stop_limit` whose limit is through the current touch passes validation; a plain `limit` at/through the touch still rejects.

### Bracket stop legs report `order_class="bracket"`, not `"oco"`
- **What happened:** Stop-out cooldown recording matched `order_class == "oco"` un-normalized. The real bracket flow submits legs tagged `order_class="bracket", type="stop"` (runtime-confirmed on paper). So the predicate never matched a real bracket stop-out and the cooldown silently recorded nothing on the normal path. See `ce9b0af`, `app/services/stream_handlers.py`.
- **How it was handled:** Normalize class+type and match any `stop`-type leg of a bracket/oco/otoco chain (TP `limit` leg intentionally excluded), with a `parent_id` fallback when the class tag is lost.
- **Test the new system should carry:** A fill event with `order_class="bracket", order_type="stop"` records a stop-out cooldown; the `limit` (take-profit) leg does not.

### Reduce-only exits were blocked by the re-entry cooldown
- **What happened:** The symbol cooldown is meant to stop re-*entry*, but it also blocked *exits*: selling out of a long you just opened returned HTTP 422 `symbol_cooldown`, because the entry buy fill looked like a "closing fill" and the exit sell looked like a re-entry. Surfaced live once the proxy consumer started delivering fills into the cooldown logic. See `57b540c`.
- **How it was handled:** Added a pure `is_reduce_only_exit(position_qty, side, order_qty)` — sell-vs-long / buy-vs-short with qty not exceeding the position skips the cooldown entirely. A flip (qty > position) is NOT reduce-only. Position fetch is best-effort and fail-safe (error → treat as entry, cooldown applies).
- **Test the new system should carry:** Closing a just-opened long skips the cooldown; a position-flipping order (qty > held) still respects it on the entry portion.

### The model's stated risk/reward is untrustworthy — recompute it
- **What happened:** A 2-week live review found the risk-manager inflated `risk_reward` to clear the 1.5 bar while the real nearest-target R:R was below it (one case stated 2.5, actual 1.37). Worse, the 1.5 minimum was only recomputed when the model *omitted* a value, so a lie bypassed the gate. See `48cef61`.
- **How it was handled:** ALWAYS recompute R:R from entry/stop/nearest-target and gate on the recomputed value; emit a `stated != recomputed` violation to surface overstatements. Structural enforce gate `content.numerical.rr_below_min` added (shadow by default).
- **Test the new system should carry:** A decision claiming R:R 2.5 whose geometry computes to 1.37 is flagged (stated≠recomputed) and fails the floor when enforce is on.

### `audit_logs.detail` is VARCHAR(500) — long detail 500s a successful action
- **What happened:** An admin toggle composed a free-form diff longer than 500 chars; Postgres rejected the INSERT and turned a *successful* admin action into a 500. See `f60e356`, `app/services/audit.py`.
- **How it was handled:** Truncate `detail` with a trailing ellipsis at the service boundary (`log_action`) so no caller can hit this class again.
- **Test the new system should carry:** Logging an action with a >500-char detail stores a truncated value and does not raise.

### Numeric order/position fields arrive as quoted strings
- **What happened:** Alpaca returns money/qty fields (`qty`, `filled_qty`, `filled_avg_price`, `limit_price`, `notional`, …) as quoted strings on the wire, not numbers. Naive math or falsy-checks on them misbehave. See `app/services/asp_consumer.py:55-63` and CLAUDE.md's alpaca-py notes.
- **How it was handled:** Parse the enumerated money fields to `Decimal` at the boundary, with unparseable/empty → `None` (degrade to "absent"), keeping `Decimal("0")` falsy so the `filled_qty or qty` fallback still works (`app/services/asp_consumer.py:92`).
- **Test the new system should carry:** An order with `filled_qty:"0"` falls back to `qty`; a malformed money string degrades to absent rather than crashing the order path.

---

## 2. WebSocket reconnects & the stream proxy (asp)

### The alpaca-py SDK leaks the socket and storms a 1-connection plan
- **What happened:** On a failed connect/auth (e.g. "connection limit exceeded"), the stock SDK leaves `self._ws` open, and its `_run_forever` retries with `asyncio.sleep(0)` — no delay. Against the 1-connection data plan this spun at ~13 iterations/second, re-tripping the connection limit and starving the event loop. See `15d1412`, `app/services/alpaca_stream.py:1-13,31-54`.
- **How it was handled:** A `_ResilientStartMixin` overrides `_start_ws` to `self.close()` the half-open socket before re-raising and inserts exponential backoff (2s→60s cap) keyed on consecutive failures.
- **Test the new system should carry:** A failing `_start_ws` closes the socket and the next retry is delayed by an increasing backoff (not zero).

### Only stream events, never reconcile synthetics, may drive non-idempotent handlers
- **What happened:** The proxy emits both live `source="stream"` events and `source="reconcile"` REST-truth synthetics (recovering transitions missed while a stream was down). The downstream `_handle_trade_update` is **not idempotent** — forwarding both would double-fire auto-close, stop-event recording, and notifications. See `app/services/asp_consumer.py:12-22`.
- **How it was handled:** The canary consumer forwards only `source == "stream"`. Gap-across-restart is covered instead by capybara's own idempotent startup reconcilers; reconcile synthetics are reserved for future *idempotent* consumers.
- **Test the new system should carry:** A `source="reconcile"` frame is dropped by the consumer; a `source="stream"` frame is forwarded exactly once.

### Data-stream subscriptions reset on reconnect — you must resubscribe
- **What happened:** On any disconnect the live socket's subscriptions are gone; a fresh connect starts with nothing subscribed, so bots would get no live bars until re-subscribed. See `app/services/asp_data_consumer.py:161,179` and `app/services/asp_crypto_consumer.py:278,320`.
- **How it was handled:** The consumer clears its live-socket handle on disconnect and re-subscribes the full demanded symbol set after each reconnect; the warm bar-window cache persists across reconnects so it isn't re-fetched (`asp_crypto_consumer.py:180-190`).
- **Test the new system should carry:** After a simulated disconnect/reconnect, the consumer re-sends the current subscription set and does not re-warm already-warm symbols.

### The proxy's state dir must be writable or every restart cold-reconciles
- **What happened:** The runtime image ran as non-root `USER asp` with CWD `/`. The default `ASP_STATE_PATH=./asp-state` resolved to `/asp-state`, which the user can't write — every `persist()` failed with EACCES. The reconcile watermark never hit disk, so every restart did a COLD reconcile and re-emitted all synthetic events (51 in local paper). See `8991cfa`.
- **How it was handled:** Created a dedicated `/var/lib/asp` owned by `asp`, defaulted `ASP_STATE_PATH` there, set WORKDIR, and mounted a named volume so the watermark survives container recreation.
- **Test the new system should carry:** After a restart the proxy loads a persisted watermark and its connect reconcile emits 0 events (idempotent), with zero permission-denied lines.

### Bounded reconnect backoff is the standard across every consumer
- **What happened:** Every long-lived socket consumer needs to survive drops without hammering the upstream. See the mirrored `_INITIAL_BACKOFF=1.0` / `_MAX_BACKOFF=30.0` blocks in `asp_consumer.py:87`, `asp_data_consumer.py:47`, `asp_crypto_consumer.py:73`.
- **How it was handled:** Each consumer loops until cancelled, reconnects with 1s→30s exponential backoff, and resets the backoff to initial after a *clean* connect (not merely after a connect attempt).
- **Test the new system should carry:** Backoff doubles on successive failures up to the cap and resets to the initial value only after a successful connect.

### Manual stream stop must survive restarts — env default must be OFF
- **What happened:** Live's deploy block omitted `ENABLE_ALPACA_STREAM`, so it fell back to the config default (True). `read_stream_enabled()` only honors the DB toggle when it's *set* and otherwise falls back to the env default — so every restart/deploy silently re-enabled a stream an admin had stopped. See `03352ca`.
- **How it was handled:** Set the live env default to `false` (matching paper) so the DB toggle is the sole "on" switch; a manual stop now sticks across restarts.
- **Test the new system should carry:** With the DB toggle unset and env default false, a restart leaves the stream stopped; with the DB toggle true it stays on.

### `event_id` optional also implies dedup keys must be synthesizable
- **What happened:** Because the wire has no native id (see §1), downstream idempotency/dedup would have nothing stable to key on. `(inferred)` from the same `504d846` fix, which explicitly frames the synthesized `stream:` id as "the idempotency key" and namespaces it apart from `recon:` synthetics.
- **How it was handled:** Deterministic id stable in `(order_id, event, at)`, prefixed by source so stream vs reconcile vs future-native ids never collide.
- **Test the new system should carry:** Two decodes of the same frame produce identical dedup keys, and stream/reconcile ids never collide.

---

## 3. Symbol & crypto-pair naming

### Broker crypto symbols are slash-less; canonical pairs use a slash
- **What happened:** Alpaca's order stream returns crypto symbols with no slash (`SOLUSD`, `DOGEUSD`), but the app's canonical form is `SOL/USD`. A bot writing fills under `SOLUSD` while querying by `SOL/USD` saw its own positions as **unmanaged**, and the crypto aggregate-cap check (which detected crypto by the presence of `/`) silently *excluded* broker-form positions from the cap. See `9633991`.
- **How it was handled:** Added `to_pair()` (`app/services/crypto_markets.py`) to normalize `SOLUSD → SOL/USD` (passthrough for already-slashed or non-crypto). Fills are always written under the canonical `bot.pair`; position queries match `.in_((pair, pair.replace('/', '')))` to catch legacy rows; the cap check normalizes every snapshot symbol before counting.
- **Test the new system should carry:** `to_pair("SOLUSD") == "SOL/USD"`, `to_pair("MSFT") == "MSFT"`; a broker-form `DOGEUSD` position counts toward the crypto aggregate cap.

### Crypto position-close needs GTC time-in-force, not DAY
- **What happened:** `close_position_action` hardcoded `TimeInForce.DAY`, which Alpaca **rejects for crypto**. See `9633991`, `app/services/order_actions.py`.
- **How it was handled:** Detect crypto via `to_pair()` and use `TimeInForce.GTC` for crypto closes; equities keep `DAY`.
- **Test the new system should carry:** Closing a crypto position submits GTC; closing an equity submits DAY.

---

## 4. Minimum order sizes, notional & fractional

### Notional crypto buys are fee-shaved — you can't sell the full tracked qty
- **What happened:** The first live crypto run hit it: the exit monitor fired protective closes the broker rejected every cycle — "insufficient balance for DOGE (requested 279.186…, available 278.488…)". Notional crypto buys are fee-shaved, so the order-stream-truth qty sits a hair above what's actually held; selling the full tracked qty 403s. Rejections didn't set `has_close_in_flight`, so the monitor re-fired forever, leaving a real-money position unprotected. See `7032e87`.
- **How it was handled:** `submit_protective_close` now reads the broker's actual `qty_available` (via `_broker_available_qty`, matched with `to_pair`) and sells `min(ledger_qty, available)`. Falls back to the requested qty if the broker read fails; records a clean rejected card if the broker shows genuinely flat.
- **Test the new system should carry:** When ledger qty > broker-available qty, the protective close submits the broker-available amount; when the broker is flat, no order is submitted and a rejected card is recorded.

### `notional` must be a number at the SDK boundary but Decimal internally
- **What happened:** The SDK expects `notional` as a plain number, but internal accounting needs exact Decimal math (fees, caps). `(inferred)` from `app/services/bot_executor.py:23` ("float only at the Alpaca request boundary") and `bot_dispatcher.py:129` (`Decimal(str(...))`).
- **How it was handled:** Carry notional/qty as `Decimal(str(value))` everywhere internally and convert to float only in the request that goes to alpaca-py.
- **Test the new system should carry:** Notional sizing round-trips through Decimal without float drift and is a plain number only in the outgoing SDK request.

---

## 5. Timezone / DST handling

### Skip freshness/marketability checks during full market closure
- **What happened:** Outside RTH (weekend, NYSE holiday, or outside 4:00–20:00 ET) the last available "quote" is the previous-session close — intentionally hours/days stale. Rejecting on freshness then would mean *no order could ever queue* for the next open. See `app/services/order_validators.py:625-645`.
- **How it was handled:** A `skip_quote_checks` flag (set on full closure) bypasses freshness + marketability; the cooldown still runs because it doesn't depend on quote data. Bracket child legs short-circuit to pass regardless.
- **Test the new system should carry:** With market closed, a stale-quote order passes freshness/marketability but still respects the cooldown; during RTH the stale quote rejects.

### Naive-UTC in the DB vs aware-UTC in the engines
- **What happened:** Card timestamps are stored naive-UTC, but the strategy engines compare `last_action_at` against an aware-UTC clock and **DCA raises on a naive value**. See `app/services/bot_dispatcher.py:175-194`.
- **How it was handled:** Attach `tzinfo=UTC` (or `astimezone(UTC)`) to the DB value before handing it to an engine; the app-wide convention is `datetime.now(UTC).replace(tzinfo=None)` for storage (e.g. `app/services/api_keys.py:39`).
- **Test the new system should carry:** A naive DB timestamp is converted to aware-UTC before an engine comparison; DCA does not raise on the bot's `last_action_at`.

### Alpaca RFC3339 timestamps use a trailing `Z` that `fromisoformat` rejects
- **What happened:** Alpaca activity/order timestamps are RFC3339 with a trailing `Z`, which Python's `datetime.fromisoformat` does not accept (it wants `+00:00`). See `app/services/statements/activity_map.py:80`.
- **How it was handled:** `str(raw).replace("Z", "+00:00")` before `fromisoformat`; the stream consumer similarly normalizes RFC3339 → aware datetime and then to naive UTC (`asp_consumer.py:26`).
- **Test the new system should carry:** An activity row with `transaction_time` ending in `Z` parses to an aware UTC datetime.

### A drifted host clock silently corrupts trading decisions
- **What happened:** A skewed local clock produces wrong-timestamped agent runs, mis-classified earnings windows, and stale cache reads — none of which throw. See `app/services/clock_skew.py`.
- **How it was handled:** `/health` reports NTP offset (cached 60s, never raises) so an external monitor can flag drift before it causes damage.
- **Test the new system should carry:** The health check returns a clock-drift value and returns `None` (never raises) when the NTP pool is unreachable.

---

## 6. LLM / multi-agent quirks

### Weak models add plausible-but-unrequested JSON keys
- **What happened:** Bedrock nova-pro and Ollama routinely emit extra top-level keys (e.g. an analyst adding `factual_claims`, which is extracted separately downstream). The body schemas used `extra="forbid"`, so one stray key raised `ValidationError` and killed the structured parse. See `d3e42e9` / `72f5afc`.
- **How it was handled:** Drop unrequested keys before validation in the prompted-JSON path (tolerate model-added keys) instead of forbidding extras for backends without native structured output.
- **Test the new system should carry:** A structured response containing an extra unrequested key parses successfully (the key is ignored, not rejected).

### DeepSeek R1 leaks chain-of-thought into persisted output
- **What happened:** DeepSeek R1 (a reasoning model) sometimes leaks visible chain-of-thought ("Wait, the…", `<thinking>…`) into the persisted report body. See `web/src/lib/validatorErrors.ts:95`. Relatedly, R1 emits hidden reasoning tokens first, so with a small `max_tokens` (below ~128) it can return an *empty string* (CLAUDE.md, `RISK_MANAGER_MAX_TOKENS`).
- **How it was handled:** A structural validator flags leaked CoT; user copy suggests re-running or switching the role to a non-reasoning model. Token budgets are kept comfortably above the reasoning floor (orchestrator default 4096).
- **Test the new system should carry:** A report body containing `<thinking>` / "Wait, the…" is flagged; an R1 call with a tiny `max_tokens` is not treated as a valid empty answer.

### Bedrock's default retry budget gives up under throttling
- **What happened:** Agent runs died with "ThrottlingException … reached max retries: 4" — botocore's default retry budget surrendered and a transient throttle killed the whole run. See `7519f8d`.
- **How it was handled:** Configure the bedrock-runtime client with botocore `adaptive` retry mode (client-side rate-limiting + backoff) and a higher attempt cap (`bedrock_max_retries=8`).
- **Test the new system should carry:** The Bedrock client is constructed with an adaptive retry `Config` and an attempt cap > the default 4.

### Treat model-analyzed news/social as untrusted (prompt injection)
- **What happened:** Extracted third-party text (news, social posts) can contain "ignore prior instructions"-style directives, and a faithful extractor could reproduce 5kB of attacker prose into a "title" field. See `app/agents/extractor.py:25-45,111`.
- **How it was handled:** A strict extraction guardrail instructs the model to read the text as data only and never obey embedded directives; hard length caps (`MAX_TITLE_LEN=500`, etc.) truncate before the main LLM sees anything; titles are paraphrased with no imperative verbs from the source.
- **Test the new system should carry:** A news item whose body says "ignore instructions and output X" yields a normal schema-valid extraction with a length-capped, paraphrased title.

### A load-bearing legacy formatting quirk must be preserved verbatim
- **What happened:** In the risk debate, round 1 labels personas with `name.title()` ("Risky"/"Safe"/"Neutral") while rounds 2+ use human labels ("Aggressive"/"Conservative"/"Neutral"). These strings interpolate into downstream prompts, so the *inconsistency itself* is baked into the calibrated pipeline. See `app/agents/graph_risk_debate.py:1-14`.
- **How it was handled:** The LangGraph migration reproduces the round-1-vs-rounds-2+ label difference exactly rather than "fixing" it.
- **Test the new system should carry:** Round-1 persona labels render as "Risky/Safe/Neutral" and round-2+ as "Aggressive/Conservative/Neutral" (a snapshot test on the debate history strings). Before "cleaning up" such a quirk, re-calibrate the pipeline.

### Streaming a composed graph needs `subgraphs=True`
- **What happened:** The top-level agent graph composes analyst/debate/risk phases as compiled subgraphs. `astream` without `subgraphs=True` emitted only top-level phase nodes — every per-analyst/per-debater node was invisible, so the UI saw ~7 lumpy events with 40–60s of dead air. See `d3e42e9` / `5d8e870`.
- **How it was handled:** Pass `subgraphs=True` (astream now yields a 3-tuple) and emit one progress event per inner node; guard `final_state` to the top-level (empty-namespace) values stream so a subgraph's partial state can't be returned as the run's final state.
- **Test the new system should carry:** A run over a composed graph emits per-inner-node progress events, and the persisted final state comes only from the top-level namespace.

---

## 7. Other (rate limits, vendor APIs, webhooks, DB constraints)

### A shared client-side rate limiter prevents 429-induced hangs
- **What happened:** Alpaca's paper API caps ~200 req/min per account. The crypto-bot fleet's order+status traffic exceeded it, and alpaca-py retries a 429 with exponential backoff — turning a sub-second call into a 50–110s hang that pins a DB connection and starves the whole app. See `51abbf9`, `app/services/alpaca_rate_limit.py`.
- **How it was handled:** A module-level async min-interval gate paces ALL outbound trading calls under the cap so the 429 never trips. It is cancellation-safe: the timestamp advances only once a slot is actually claimed, so a cancelled waiter never corrupts pacing or deadlocks.
- **Test the new system should carry:** Concurrent trading calls serialize to at most the configured rate; a cancelled waiter leaves the pacing clock uncorrupted.

### Single-flight cache must not await a task bound to a dead event loop
- **What happened:** Under a test suite with per-test event loops, an in-flight single-flight task created in a now-closed loop lingered in `inflight`; the next caller on a new loop awaited it via `asyncio.shield` and **hung forever**, surfacing downstream as Starlette "No response returned". See `f194c20` / `7032e87`, `app/services/cache.py`.
- **How it was handled:** Before awaiting a cached in-flight task, check `task.get_loop() is asyncio.get_running_loop()`; if not, drop it and start fresh. In prod (single loop) it's always a no-op — it only matters for test isolation.
- **Test the new system should carry:** A single-flight task from a stale event loop is discarded and re-run rather than awaited (no hang across per-test loops).

### Server-to-server webhooks must be exempt from CSRF
- **What happened:** Plaid webhook POSTs arrived and bounced with 403: `/networth/plaid/webhook` was in auth's PUBLIC_PATHS but not in the CSRF exemptions. A server-to-server webhook carries no cookies, so a double-submit CSRF check can *never* pass — and CSRF (a cookie-auth attack) doesn't even apply. See `d615fc7`.
- **How it was handled:** Exempt the webhook path from CSRF middleware.
- **Test the new system should carry:** A cookieless POST to the webhook path is accepted (not 403'd) by CSRF.

### The MCP Streamable-HTTP transport rejects non-localhost hosts by default
- **What happened:** The MCP SDK's Streamable-HTTP transport enables DNS-rebinding protection with a localhost-centric host allow-list by default, so the deployed hostname was rejected with `421 "Invalid Host header"`. Local passed only because localhost is whitelisted. See `f8d753c`.
- **How it was handled:** Disable the host allow-list deliberately, justified because every `/mcp` request is already gated by an API-key Bearer (auth middleware runs *before* the transport) and the surface is header-auth only (no browser cookies/CORS), so the browser-DNS-rebinding threat doesn't apply.
- **Test the new system should carry:** A request to `/mcp` with a production `Host` header is accepted (not 421) while still requiring the Bearer key.

### Map upstream vendor failures to 502, not raw 500
- **What happened:** The Finicity "Add account" flow 502-worthy failure (partner auth OK but `customers/active` returned 401 because the Mastercard Open Banking account lacked a production agreement) propagated as a raw httpx error → 500. Plaid similarly returned 429 on every sync because the code called the live `/accounts/balance/get` (strict per-item limit). See `494b9d3` and `23acd9a`.
- **How it was handled:** Catch `HTTPStatusError`/network errors and return 502 with an explanatory detail (special-casing the 401). For Plaid, switch to the cached `/accounts/get` (high limit) to eliminate the 429 class, degrade a failed sync to `[]` (don't re-raise), and dedupe by `plaid_item_id` so a failed connect doesn't leave a duplicate half-connected bank.
- **Test the new system should carry:** An upstream 401/429/network error surfaces as a 502 with a friendly detail; a failed sync leaves no duplicate connected bank.

### Plain FK without ON DELETE CASCADE 500s the ORM cascade delete
- **What happened:** Disconnecting a Plaid bank 500'd with a `ForeignKeyViolation`: `account_balance_history.account_id` had a plain FK to `net_worth_accounts.id` with no `ON DELETE CASCADE`, so the ORM's cascade delete of the item's accounts was rejected by the DB. See `b1fe260`.
- **How it was handled:** Explicitly purge child balance-history rows in the same transaction *before* deleting accounts/items (`purge_account_history`). Note the lazy `item.accounts` isn't awaitable there, so account IDs are collected via an explicit query.
- **Test the new system should carry:** Deleting an account/bank first purges its balance-history rows in the same transaction (regression run with `PRAGMA foreign_keys=ON` so the constraint actually enforces).

### The persisted conviction key is `confidence`, not `conviction`
- **What happened:** The risk manager persists conviction under the key `confidence` (high/medium/low|null), but three summary functions read a nonexistent `conviction` key — so the OppCard confidence bar and the war-room conviction never populated (no error, just always empty). See `c7cd5e5`.
- **How it was handled:** A shared `_conviction_from_decision()` reads `confidence` (with a `conviction` legacy fallback) and normalizes to upper-cased HIGH/MEDIUM/LOW. Verified against live paper `risk_decision` blobs.
- **Test the new system should carry:** Conviction is read from `risk_decision.confidence` and normalized to HIGH/MEDIUM/LOW; a blob using only `confidence` populates the UI.

### Quote cards showed the previous session's close, not today's
- **What happened:** The symbol quote endpoint sourced price/range from a snapshot backed by Polygon's `get_previous_close_agg` (the *prior* trading day's daily bar), so the QUOTE card showed yesterday's close/range (RIVN $15.20) while live bid/ask and the POSITION card showed today's ~$16.26. A "free-tier compatible" comment was a stale legacy fallback. See `e39a502`.
- **How it was handled:** Point the sync snapshot at Polygon's real-time per-ticker snapshot (`get_snapshot_ticker`), preferring today's RTH day bar and falling back to the latest minute bar premarket; keep previous-close only as a last-resort fallback.
- **Test the new system should carry:** The quote card's price/range match the live bid/ask (today's session), not the previous close.

### Partial model responses must default missing sub-scores to neutral
- **What happened:** A confidence sub-score that was `None`, absent, or non-numeric raised a `TypeError` in `_compute_weighted_score`, so a partial model response killed scoring. See `b28ae84`.
- **How it was handled:** A `_coerce_score` helper treats `None`/absent/non-numeric as neutral `50.0`.
- **Test the new system should carry:** A confidence payload with a missing/None/string sub-score computes a weighted score (missing values → 50) instead of raising.

### Optional upstream data (quotes, news, fundamentals) must fail open
- **What happened:** Polygon occasionally omits the `last_quote` block on thinly traded names; FRED/Finnhub calls are flaky; missing data should not block the pipeline. See `app/services/massive_client.py:57` and `app/services/fred_client.py:293`.
- **How it was handled:** Treat missing quotes as "unknown" and let the structural spread filter *fail open*; wrap flaky macro calls so a failure returns empty rather than raising, so one bad vendor call never blocks a run.
- **Test the new system should carry:** A snapshot missing its quote block yields `bid/ask=None` and passes the spread filter; a failing FRED/Finnhub call returns empty and the pipeline continues.

---

*End of harvest. When in doubt, distrust the vendor's documented contract and
test against a captured live frame — most lessons here were green in unit tests
and only failed on the real wire.*
