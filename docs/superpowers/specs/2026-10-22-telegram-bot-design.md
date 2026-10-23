# Telegram interface: design

**Status:** design 2026-10-22; slice 1 scaffolded 2026-10-23 (PR #293) and
revised the same day with the cheap grafts from a five-design panel (section
"Design panel" below; the contested points are the open decisions at the
end). Nothing in it can place an order yet. DECISIONS 25 records the shape.
**Prompted by:** operator request 2026-10-22, "pull in teloxide and design a
telegram bot interface", with a Gemini-written sketch as a guide and an open
invitation to propose other architectures; and the go-live list in
`PLAN.md` ("Go-live"), whose first open item is alerts outside the app.
**Decides:** the service's shape, its principal against core-api, where
alerts come from, the transport, and the delivery slices. It does not arm
anything: `TELEGRAM_ENABLED` is false in every overlay until the operator
turns it on for the paper host.

## What the operator gets, in order

1. **Alerts on the phone** for the conditions the go-live list names, plus
   the ones that bit this month: a position unprotected, risk checks
   degraded, a data feed or the broker stream down, reconcile stalled, a
   submission never confirmed, a service not ready, an LLM provider failing
   or the day's LLM budget exhausted (today Anthropic answered "credit
   balance is too low" and nobody was told), a strategy without a runner.
   Each alert says what, since when, and when it clears; "could not check"
   is its own state, never silence.
2. **Read-only commands**: `/status`, `/positions`, `/orders`, `/account`,
   `/ideas`, `/budget`, `/help`.
3. **Operator actions with a confirm tap**, later and behind their own flag,
   reduce-only first (`/close`, `/cancel`), entries (`/buy`, `/sell`) only if
   the operator says so and then with a bracket mandatory. These go through
   the one order path exactly as the web ticket does, and are not done until
   run against the live Alpaca paper account.

## The constraints that decide the shape

These are CLAUDE.md rules; they rule out most of the Gemini sketch as
written and they are not negotiable here.

- **One order path** (principle 2). Every order flows gateway → OMS → risk
  engine → Alpaca. A Telegram service therefore holds no risk engine, no
  broker adapter and no execution pool: it is a *client of core-api*, like
  the web-ui's server half and `mcp-server`.
- **No vendor APIs from bots, agents or the web.** The service links no
  broker or data-vendor crate. `scripts/check_vendor_isolation.py` enforces
  that in CI for a fixed list of crates; `telegram-bot` joins the list.
- **LLMs propose, deterministic systems execute** (principle 1). No LLM is
  called from this service, and nothing an agent wrote reaches an order
  except as price fields the operator confirms (DECISIONS 21, 24).
- **Paper is the default** (principle 7). The service has no paper/live
  switch of its own; it inherits core-api's. Its own arming flags are false
  in `base`, and CI (`check_overlay_policy.py`) holds them false everywhere
  but the paper host.
- **Single operator** (principle 9). Exactly one Telegram user id is
  allowed; positions, orders and equity are shown account-wide and labelled
  so.
- **Money is never a float.** Prices and sizes travel as the operator's own
  decimal strings; the service never rounds or recomputes a figure it sends.
- **Live paper verification is mandatory** for any surface that can mutate
  account state. Slice 1 (alerts and reads) cannot; slice 2 can, and its
  acceptance is a recorded paper run that leaves the account flat.

## The Gemini sketch: what survives

The sketch (`telegram_rust_trading_architecture.md`) is a self-contained
trading bot. Measured against this repository:

| In the sketch | Here |
|---|---|
| Telegram as "control, authorization and alerting interface" | Kept. That is exactly the role. |
| Zero-trust gate on `chat.id`/`from.id` before command parsing | Kept, tightened: `from.id` in an allowlist **and** a private chat; group messages and callbacks from other users are dropped before parsing. |
| Two-stage confirm with an inline keyboard and a single-use nonce | Kept, and mapped onto core-api's client-minted idempotency key: the key is minted when the review card is shown and the nonce is single-use. |
| Its own "Risk & Validation Engine" | **Dropped.** A second risk engine is a second order path. core-api's risk engine judges every order. |
| "Execution Worker Pool" with a broker REST connector | **Dropped.** The service never speaks to Alpaca. `POST /orders`, `POST /positions/{id}/close` and the cancel routes are the whole execution surface. |
| `BrokerClient` trait, `tower` retries on 429 | **Dropped** with the connector. Pacing of broker calls is core-api's. |
| Bounded `mpsc` between Telegram and the engine, `broadcast` bus for fills | Not needed: there is no in-process engine. Fills come from core-api's records (slice 1 polls `GET /orders`; slice 3 may consume `oms.order_events.v1`). |
| UUIDv7 client order ids | **Replaced.** core-api accepts `capy-` + a lowercase hyphenated UUID, validated byte for byte; the web-ui mints v4. The service mints the same shape. |
| SQLite audit DB and SQLite dialogue storage | **Dropped.** The audit record is core-api's (`order_submissions`, `oms_orders`, `admin_actions`); Postgres is the only database here. Dialogue state is in memory, on purpose (below). |
| Webhook in production behind Caddy/Nginx | **Replaced by long polling.** The paper host has no public TLS endpoint (it is served over plain http on a LAN) and core-api is not on the ingress. Polling is outbound-only and spoof-proof; a webhook can be added later if latency ever matters. |
| `teloxide 0.13`, `tokio 1.39`, `tower 0.4`, `tokio-tungstenite 0.23` | **Updated.** teloxide is 0.17.0 (2025-07-11, MSRV 1.82); the workspace already pins reqwest 0.12 (rustls), axum 0.8, tokio 1. No WebSocket crate: the service has no socket to the broker. |
| Secrets via env, logs sanitized | Kept: the bot token in a Secret only the bot mounts; the config's `Debug` redacts it; no token or `Authorization` header is ever logged. |

What survives is the *interface* design: gate, parse, confirm, notify. The
engine beneath it already exists and is core-api.

## Architecture

```
  operator's phone ── Telegram ──(HTTPS, bot token, long polling)──┐
                                                                   ▼
  ┌──────────────────────────── telegram-bot (1 replica) ────────────────────────┐
  │ allowlist gate → commands → review card + nonce → core-api client (bearer)   │
  │ alert poller: reads core-api + /readyz probes every 30 s → state machine     │
  └──────────────────────────────────────┬───────────────────────────────────────┘
                                         │ HTTP, in-cluster only
                                         ▼
                      core-api (auth, risk engine, OMS, broker) ── Alpaca paper
```

### The service

`services/telegram-bot`, a 13th service in the `mcp-server` mould: zero
trading logic, every action a 1:1 forward to one core-api route, health-only
when unarmed, fail closed when a credential is missing (naming the variable,
never its value). One replica with `strategy: Recreate`: Telegram allows one
long-poll consumer per token, and a second replica fights it
(`TerminatedByOtherGetUpdates`).

Modules:

- `config`: env, `Debug` redacted. `TELEGRAM_ENABLED` (false), `TELEGRAM_BOT_TOKEN`
  (Secret), `TELEGRAM_OPERATOR_USER_ID` (one i64; a list is refused),
  `TELEGRAM_ALERT_CHAT_ID` (defaults to the operator's private chat),
  `TELEGRAM_ACTIONS_ENABLED` (false; slice 2), `TELEGRAM_POLL_SECS` (30),
  `TELEGRAM_REMIND_MINS` (60), `TELEGRAM_UNKNOWN_AFTER` (3),
  `TELEGRAM_READYZ_TARGETS`, `TELEGRAM_DIGEST_AT_ET` (08:15), `CORE_API_URL`,
  `AGENT_RUNNER_URL`, and `CORE_API_TOKEN`: the bearer slot, filled from
  `trading-secrets/BOT_SERVICE_TOKEN` in slice 1 and from the operator token
  in slice 2 by a Secret change alone.
- `gate`: the pure predicate every update passes before anything parses:
  a private chat, `from.id` equal to the operator's id, **and** not a
  forward. Callback queries are gated on `from.id` alone (a callback carries
  no chat kind of its own). Only `message`, `callback_query` and
  `my_chat_member` updates are fetched.
  Anything else is dropped, counted, and never answered. On a
  `my_chat_member` update that shows the bot added to a group, it leaves.
- `commands`: `BotCommands` derive; parsing is the only thing that reads
  message text. Symbols are resolved with the web ticket's rules (a
  registry id, a crypto pair by any spelling, else a US stock as `SYM.US`;
  `BTC`/`ETH` are ambiguous and never auto-picked).
- `core`: a reqwest client with timeouts (connect 3 s, request 10 s; the
  mcp-server's client has none, recorded as a gap), the bearer, and
  `x-capybara-caller: telegram-bot`. Responses are decoded status-aware: a
  non-2xx is never mistaken for data, and no core-api error text is
  forwarded to the chat, only fixed codes (the web-ui's rule).
- `alerts`: the poller and its state machine (below).
- `render`: HTML messages (`ParseMode::Html`, `utils::html::escape` on every
  dynamic string; MarkdownV2 escaping is a known teloxide trouble spot).
  Every figure is the decimal string core-api sent.
- `confirm` (slice 2): pending review cards keyed by nonce, single use,
  expiring.

### Transport: long polling

`Polling::builder(bot).timeout(10 s).drop_pending_updates()`: commands
queued while the bot was down are discarded on start rather than replayed
(a `/close` typed during an outage must not fire on recovery), and the
poller sleeps `retry_after` on flood control. The bot's `Throttle` adaptor
(1 msg/s per chat) is the innermost wrapper. No ingress, no public URL, no
secret-token header to protect: a spoofed update is only possible against a
webhook. If a webhook is ever wanted, the host first needs TLS and a public
hostname, neither of which exists today.

### The principal, in two steps

core-api knows two principals: a human session cookie (CSRF on every POST)
and one shared `BOT_SERVICE_TOKEN` bearer that becomes the synthetic
`bot-runtime` user with role `service`. There is no per-person long-lived
token, and no second human user can be created.

**Slice 1 uses the service token**, because everything it does is a read:
`/capabilities`, `/system/order-path`, `/feeds`, `/marketdata/feeds`,
`/orders`, `/orders/submissions`, `/positions`, `/positions/ledger`,
`/positions/protection`, `/account/*`, `/strategies/drift`, `/ideas`,
`/ideas/budget`, `/briefs/budget` carry no role layer. The human-only reads
it cannot make (`/system/health`, `/ideas/worker`, `/market/quote`) are
replaced by direct in-cluster probes of each service's `/readyz` (the same
targets core-api's `SYSTEM_HEALTH_TARGETS` lists) and of agent-runner's own
report and `/factory/health`.

**Slice 2 needs an operator token**, a third principal in core-api. An
order from Telegram is the operator's own hand, and core-api treats the
service role as a bot: an overnight-gap breach is refused rather than
warned, `extended_hours` is 403, an unpriceable extended-session close is
*sent as a queued market order* instead of refused with nothing sent, and
`/ideas/analyze`, `/market/quote` and `/market/levels` are closed. The last
of those is a safety regression for a human's click, so the service token
is not acceptable for actions. The design:

- `operator_tokens(token_hash TEXT PK, username TEXT REFERENCES users,
  label TEXT, created_at, last_used_at, revoked_at)`; the raw token is 32
  CSPRNG bytes url-safe base64 (`auth::token::new_opaque_token`) and only
  its sha256 is stored (`hash_token`), as sessions are.
- Minted by the admin, once, through `POST /auth/tokens {label}` (behind
  `require_admin`, CSRF as any POST); the raw value appears in that response
  only and goes into the bot's Secret out of band. `GET /auth/tokens` lists
  labels and last use; `DELETE /auth/tokens/{label}` revokes.
- `require_auth` gains a third branch: a presented bearer that is not the
  service token is hashed and looked up; a live row mints
  `AuthedUser{username, role: users.role, csrf_token: ""}`. Every existing
  guard and every `place()` branch then admits it as the operator without
  change: `is_human` is "non-empty and not service", `require_admin` is
  "admin", and the only user is the admin. CSRF is skipped as the service
  bearer's is (there is no cookie to double-submit against).
- Attribution: `order_submissions` records no principal today, so a
  Telegram order would be `MANUAL` like a web order. An additive
  `submitted_via TEXT` column (NULL for the web, the token's label
  otherwise) and a `via` field on the blotter's `OrderView` make the
  difference visible. `trade_ideas.requested_by` and
  `admin_actions.username` already record the username.
- The label-only `x-capybara-caller` header stays for audit; it grants
  nothing.

This is the one core-api change the design asks for, and it is also the
fix for a known gap: `mcp-server`'s orders are indistinguishable from
bot-runtime's (BACKLOG R-BL4, "service is one shared principal").

### Alerts

**Source: poll the read routes core-api already serves, at the cadence the
web-ui already uses (30 s).** The conditions, their sources and what the
message says:

| Condition | Source (every 30 s) | Fires when |
|---|---|---|
| Position unprotected | `GET /positions/protection` (submission arm only) and `GET /system/order-path` `reconcile.kind` | any `positions[].alarm == true`, or kind `protection_failing` |
| Risk checks degraded | `GET /capabilities` `risk_degraded[]` | non-empty; `gap_stats*` and `quote_cache` are severe, `quote_feed` is informational |
| Data feed down | `GET /feeds` rows, `GET /marketdata/feeds`, `GET /market/session` | an armed feed with `running: false`; or the newest trade older than 3 min in regular hours (15 min extended), 60 s for quotes |
| Broker stream down | `GET /feeds` row `alpaca_trade_updates`; order-path `broker_updates.kind` | the row armed and not running; or kind `unconfirmed` / `not_recording` / `reconcile_only` / `not_recording` |
| Reconcile unhealthy | order-path `reconcile.kind` | `stalled`, `fetch_failing`, `recovery_failing`; `disabled` while submission is armed |
| Submission unconfirmed | `GET /orders/submissions?status=pending` | a row with `settled: true` ("may or may not have reached the broker") |
| Service not ready | each `*-probe` Service's `/readyz`; agent-runner `/factory/health` | non-200 or unreachable |
| LLM provider failing / budget exhausted | agent-runner's worker reports; `GET /ideas/budget`, `GET /briefs/budget` | worker `stopped` or `paused_budget`; `remaining_usd == 0` |
| Strategy without a runner | `GET /strategies/drift` | `drifted[]` non-empty |
| Order fills, rejections | `GET /orders?limit=50` diffed against the last read | an order's status changed to filled, canceled, rejected, expired |

**State machine, per condition key** (a condition, plus the instrument or
feed name where there is one): `Clear`, `Firing{since}`, `Unknown{since}`.

- `Clear → Firing`: one message, with what and since when.
- `Firing`, still firing: a reminder every `TELEGRAM_REMIND_MINS` (60), not
  every poll.
- `Firing → Clear`: one "resolved" message with the duration.
- Any read that fails `TELEGRAM_UNKNOWN_AFTER` (3) polls in a row:
  `→ Unknown`, one message "could not check X" (the web-ui's rule: a failed
  read is never rendered as all clear). Back to a successful read: one
  message, with the current state.
- On start: every key is `Unknown` until its first read, and the bot posts
  one line, "telegram-bot up on `<build>`, paper, polling", followed by the
  conditions currently firing. State is in memory; a restart re-announces
  what is firing, which is the right failure mode for an alerting
  component. core-api holds the durable record of everything the bot
  reports on, so nothing is lost with it.

What is deliberately not alerted: anything only visible as a Prometheus
metric (ledger-vs-broker divergence, funding shortfalls, free disk). Nothing
scrapes `/metrics` today, and promoting those into JSON fields is a
core-api change this design does not ask for. They stay in the "later"
list below.

### Commands

Slice 1 (service token, read-only):

| Command | Reads |
|---|---|
| `/status` | `/capabilities` (mode, armed, risk degraded), order-path kinds, feeds, the alert states |
| `/positions` | `/positions` (broker truth) with `/positions/ledger` and `/positions/protection`, account-wide |
| `/orders [n]` | `/orders?limit=n` |
| `/account` | `/account/summary` |
| `/ideas` | `/ideas` with status analyzed, one line each with the gate verdict and recomputed R:R |
| `/budget` | `/ideas/budget`, `/briefs/budget` |
| `/help` | the command list; what the bot will never do |

Slice 2 (operator token, `TELEGRAM_ACTIONS_ENABLED`):

| Command | Route | Confirm |
|---|---|---|
| `/buy SYM QTY [LIMIT]`, `/sell …` | `POST /orders` | review card, one tap |
| `/close SYM` | `POST /positions/{id}/close` | review card with the ledger quantity, one tap, ledger re-read before sending |
| `/cancel SYM` | `POST /positions/{id}/cancel-orders` | one tap |
| `/analyze SYM` | `POST /ideas/analyze` | none (spends one of the day's analyses; a held symbol asks again) |

Never over Telegram, in any slice: `/admin/panic`, cancel-all, flatten-all,
strategy activation and deactivation, brief creation. A phone is the
wrong place for an account-wide sweep; those stay behind the admin
screens' confirmations.

### An order from Telegram, exactly

The web ticket's discipline, transposed (`services/web-ui/src/order/state.rs`
is the reference):

1. `/buy AAPL 10` resolves `AAPL` to `AAPL.US`, reads `GET /market/quote`
   and `GET /positions/ledger`, and builds the same draft the ticket would:
   a **day limit at the touch on the order's side** (the ask for a buy),
   **bracket by default** with take-profit and stop from
   `GET /market/levels` (ATR rule), unless legs are refused (crypto,
   notional size, trading against a held position). An explicit `LIMIT`
   replaces the touch.
2. The bot mints `client_order_id = capy-<uuid v4>` **now**, freezes the
   request body, and posts a review card: instrument and its provenance
   (registry or synthetic), side, qty, type, limit, time in force (crypto
   shows `gtc`), the legs, the estimated notional, the session phase, the
   quote's age, and the line "This places a real order, account-wide." The
   card's one button carries a 16-hex nonce in `callback_data` (the limit
   is 64 bytes); the nonce maps to the frozen body in memory and expires
   in 90 s.
3. A tap: the bot answers the callback first (unanswered queries expire),
   then atomically **takes** the pending entry. A second tap, or a
   duplicate delivery of the first, finds nothing and answers "already
   handled". The keyboard is removed from the card. Then
   `POST /orders` with the frozen body, byte for byte.
4. The answer is classified as the ticket classifies it: 202 placed; 200
   `duplicate: true` of a submitted row is success ("already submitted, no
   second order"); 422 is the violations, listed; 401/403/404 are named
   outcomes; a 5xx or no answer is "the order MAY have reached the broker",
   and only then is a **Retry with the same order id** button offered, for
   10 minutes, replaying the identical body. A rejection never reuses its
   key: core-api's duplicate branch does not compare bodies (a live HAZARD
   in `submit/http.rs`), so a key is reused only for a byte-identical
   retry, and every new `/buy` mints a new one.
5. A restart loses pending cards and retry buttons. That fails closed:
   nothing fires. The bot then reports what `GET /orders/submissions` holds
   as pending or failed, which is the durable record of any key whose fate
   was unknown, and the operator resolves it from the web-ui's
   "Ask the broker" as today.

`/close SYM` follows the positions panel: the card quotes the ledger
quantity it will act on and the shape the session implies (market in
regular hours, an extended-hours limit before and after, refused with
nothing sent when unpriceable); on tap the ledger is re-read and a moved
figure refuses the close; the body carries the arm-time `client_order_id`.

### Deployment

- **Image and build:** the shared `Dockerfile.services` `SERVICES` list,
  CI's `images` matrix, the host build's `SERVICES`, the devbox rollout
  wait, `deploy-devbox.sh`'s array, the Tiltfile and the local overlay all
  enumerate services by hand; each gains `telegram-bot`.
- **Manifests:** a Deployment (1 replica, `Recreate`, 10m/32Mi requests,
  500m/128Mi limits, `automountServiceAccountToken: false`, liveness on the
  bot's own `/livez`, which answers 503 once the poll loop has missed three
  cycles, because `common`'s `/healthz` is a fixed 200), a ClusterIP Service,
  a headless `telegram-bot-probe` Service, a new `core-api-probe` so the bot
  can watch core-api's own readiness, and an entry in core-api's
  `SYSTEM_HEALTH_TARGETS` so `/system/health` shows it.
- **Secrets:** a dedicated `telegram-secrets` Secret mounted only by this
  pod, on the `banking-secrets` precedent: `TELEGRAM_BOT_TOKEN` and
  `TELEGRAM_OPERATOR_USER_ID` now, `CORE_API_TOKEN` in slice 2. The bot token
  must not reach every pod through `trading-secrets`. The bearer the bot
  presents to core-api has its own env slot, `CORE_API_TOKEN`, filled in this
  slice from `trading-secrets/BOT_SERVICE_TOKEN` by `secretKeyRef`, so slice
  2's operator token is a Secret change and the shared service secret is never
  confused with the bot's own credential. The devbox deploy gains a "Telegram
  credentials" step that writes the keys from the GitHub environment, digests
  before and after, and restarts the one Deployment when it changed; when
  the overlay arms `TELEGRAM_ENABLED`, a missing key fails the deploy by
  name.
- **Flags and CI policy:** `TELEGRAM_ENABLED=false` and
  `TELEGRAM_ACTIONS_ENABLED=false` in `base`; `check_overlay_policy.py`
  holds `TELEGRAM_ENABLED` false everywhere but `devbox`, and
  `TELEGRAM_ACTIONS_ENABLED` false everywhere until slice 2's paper run is
  recorded. `TELEGRAM_OPERATOR_USER_ID` is one id, never a list (principle 9:
  a second operator is a design change, not a config append); it rides in
  the Secret because it is the operator's identity, not because it
  authenticates anything.
- **NetworkPolicy (F-16):** egress-only allow-list, selected by the pod
  label `capybara.io/egress: telegram-bot` (not `app`, so the deploy's probe
  pod can carry it without landing in a Service's endpoints): this
  namespace's pods on 8080 (core-api, agent-runner, every `*-probe`),
  CoreDNS, NTP, and TCP 443 **pinned to Telegram's two published Bot API
  subnets**, `149.154.160.0/20` and `91.108.4.0/22`. The first draft of this
  document proposed 443 to `0.0.0.0/0` as "the honest shape"; the pin is
  better because it keeps the file's invariant (no pod under a policy reaches
  a broker) true in substance rather than resting on `NO_VENDOR` alone, and
  its failure mode is loud: a renumbering fails the boot-time `getMe`, the
  pod never turns ready, the rollout wait fails, and
  `check-egress-policy.sh` now runs a second probe pod under this label
  (core-api 200, Telegram reachable, Alpaca and a public host 000) after
  every deploy.
- **livebox:** stays `TELEGRAM_ENABLED=false` today. Alerts are the part of
  this design the live host most needs; arming them there is a line in the
  livebox arming checklist once the paper host has run them for a while,
  with **its own BotFather bot and chat**: one token can be long-polled by
  one host, so a shared bot would silently page only one of them. Actions
  stay off on livebox regardless.

### Slices

1. **Scaffold, alerts and reads** (PR #293, `TELEGRAM_ENABLED=false`
   everywhere): the crate, health-only boot when unarmed or without a
   credential, the gate (one id, private chat, not a forward), the seven
   read commands, the alert poller and state machine with the staleness
   read, the 409 alarm, `/livez`, the daily digest, the registration above,
   unit tests on every pure part (34). Paper host, once the operator has a
   token: arm on devbox, see the start-up line, `/status`, one induced alert
   (disarm protection, or stop a feed) fire and resolve, a stranger's
   message dropped, a group left; record it under `docs/verification/`.
   Nothing mutates account state.
2. **Operator token, then reduce-only actions**, each its own PR: (a) the
   core-api principal (`operator_tokens`, `POST/GET/DELETE /auth/tokens`
   behind `require_admin` + CSRF from a cookie session only, the third
   `require_auth` branch, scope `read|act`, a TTL with a 7-day expiry
   self-alert, additive `order_submissions.submitted_via`), proven on the
   paper host by placing and closing a small BTC-USD.X order with the token
   by curl, revoking it, seeing 401, and leaving the account flat; the
   `require_auth` change is an order-path change and gets that run; (b) the
   bot's `CORE_API_TOKEN` moved to the operator token, with the bot refusing
   to arm actions unless `GET /auth/me` answers with the expected role, and
   a 401 at any time disarming them; (c) `/close` and `/cancel` with the
   confirm card, an action row in Postgres (the key minted at arm, the body
   frozen, one `UPDATE ... WHERE status='armed'` as the double-tap guard,
   boot-time resolution through `GET /orders/submissions?ids=`), and alert
   state persisted beside it. Paper verification on crypto (same-session
   fills): a close that fills, a duplicate tap, a close with a moved ledger
   refused, account left flat; recorded under `docs/verification/`.
3. **Later, each a small PR, each an operator decision first:** entries
   (`/buy`, `/sell`) with a bracket mandatory, under their own flag;
   account-wide sweeps (`/flatten`, `/cancelall`) with a typed word, if the
   phone is to be the remote kill switch; fill receipts from `GET /orders`
   deltas (or the existing `oms.order_events.v1`, no contract change);
   quiet hours and an hourly message budget; "Ask the analyst" from the
   review card (core-api's `check.ok` shown, never auto-applied); a webhook
   transport if the host ever gets TLS; `FeedStatus.last_frame_at_ns` and
   the other metric-only conditions promoted to JSON at their source.

## Alternatives considered

Six shapes were weighed when this document was drafted (A–F below); on
2026-10-23 five independent designs were then written from different angles
and judged on three lenses (the section after this one), which confirmed A
as the frame and changed several details of it.

**A. A thin client of core-api (chosen).** Described above. Smallest new
surface, every rule of the repo holds by construction, one core-api change
(the operator token) and that one is overdue anyway.

**B. Alerts only, through a push service** (ntfy self-hosted, or Pushover).
If the operator wanted only the go-live alerts, a push service is smaller
still: no bot token, no inbound command surface, one `POST` per alert.
Its cost is a second channel the day commands are wanted, and no confirm
UI. Telegram's value over it is precisely the command surface and the
inline-keyboard confirm, which the operator asked for. ntfy remains the
right answer for a machine that must page when *Telegram* is the problem.

**C. Event-driven, bus first.** PLAN.md's nice-to-have reads "push
fills/alerts off the bus". For fills it is the better source: an order
event arrives in seconds, not within a 30 s poll, and the gateway already
consumes `oms.order_events.v1` the same way. For health it is worse today:
the conditions live in core-api's read routes and in metrics, so a bus
design means a new `ops.alerts.v1` contract (proto, `topics.rs`,
`BusMessage`, the schema lock) and producers in core-api, feed-handlers and
agent-runner before the first alert can fire. The hybrid is the plan: poll
for health now, consume the bus for fills in slice 3.

**D. Inside an existing service.** A polling loop in web-ui's server or in
the gateway saves a Deployment. It couples a long-lived outbound poller to
a request-serving process with a different lifecycle, hands a Telegram
token to a pod that is on the ingress, and the gateway is held to an egress
allow-list that would have to open to the internet. `mcp-server` is the
precedent for a separate thin client, and it was the right call there.

**E. The sketch as written: a standalone bot with its own risk engine and
broker adapter.** Rejected on principle 2 and on the vendor-isolation rule;
it would also carry a second copy of every broker lesson in
`docs/legacy/LESSONS.md` (pacing, slashless crypto symbols, GTC on crypto
closes, fee-shaved notionals). The parts worth keeping are kept.

**F. Webhook transport.** Lower latency, but it needs a public HTTPS
endpoint on the trading host, which does not exist, turns the bot into an
inbound surface whose only protection is URL secrecy plus a secret header
(whose comparison in teloxide 0.17 is not constant-time), and gains the
operator nothing at one message a second. Long polling now; revisit with
TLS.

## Design panel (2026-10-23)

Five designs were written independently from one brief and the same fact
files, each from a different angle, then scored by three judges, each
reading all five against the repo (principles and decision log; the
operator's experience; failure modes). Scores out of 10:

| Angle | What it was | Principles | Operator | Failure |
|---|---|---|---|---|
| **alerts** | a pull-based sentinel outside core-api, alerts first, commands and orders later on the same client | **9** | **8.5** | 7.5 |
| **thin** | the mcp-server mould, reduce-only actions, an admin-bound operator token stored as a session row | 8 | 7.5 | **8** |
| **gemini** | the Gemini actor pipeline re-plumbed onto core-api, with a shared `crates/order-client` | 7.5 | 7 | 6.5 |
| **security** | a scoped `operator` role token from day one, TOTP on every exposure-changing action | 6.5 | 5.5 | 7 |
| **bus** | fills and health off a new `ops.alerts.v1` topic, with a polling floor | 5 | 4.5 | 5.5 |

The committed scaffold is the **alerts** design's first phase almost
verbatim, so the panel's output was grafts onto it, not a fresh service.
What every judge agreed on:

- **Principal:** two steps. Slice 1 on the shared service token (every read
  the sentinel needs has no role layer; the three human-only reports have
  in-cluster equivalents the scaffold already uses), so the go-live alerts
  item waits on no core-api change. Slice 2 on a dedicated `operator_tokens`
  table (never the `sessions` table: that edits the cookie lookup on the
  operator's own login path) with a third `require_auth` branch, scope
  `read|act`, a TTL and `submitted_via`. Never the service token for anything
  that mutates: core-api gives the service role bot semantics that are wrong
  for a human's hand (an unpriceable extended close is *sent* as a queued
  market order where the operator's is refused; a gap breach is refused
  instead of warned; the audit row reads `bot-runtime`).
- **Alert source:** poll core-api's closed-vocabulary read routes plus direct
  in-cluster `/readyz`; never scrape `/metrics` (not a contract here); never
  mint `ops.alerts.v1` (a push model cannot tell silence from health, and its
  producer sites land inside the protective-stop fail path, the OMS consume
  loop and the reconcile pass, each an order-path change owed a live-paper
  proof). Where a signal is metric-only, promote it to an additive JSON field
  at its source (`FeedStatus.last_frame_at_ns` first).
- **Transport:** long polling, for the reasons under F; keep the pinned
  Telegram subnets and prove them on every deploy.
- **Three scaffold defects**, all fixed in PR #293's second commit: a
  `Box::leak` per readiness target per cycle (~0.7 MB/day against a 128Mi
  limit); the readiness probes run one after another with a 10 s timeout
  each, so a dead host could stretch a cycle past 100 s; and
  `/marketdata/feeds` was not read, so a socket that reconnects forever
  (`running: true`, no frames) could never page.

Grafts taken from the panel into the scaffold the same day: one operator
id, a list refused (principle 9); the bearer slot `CORE_API_TOKEN`;
`allowed_updates` pinned to `message`, `callback_query`, `my_chat_member`
and forwards dropped; `stale:equities` / `stale:crypto` from
`/marketdata/feeds` against `/feeds` and `/market/session` (equities 180 s
in regular hours, 900 s extended, never when closed; crypto 300 s); a 409
on `getUpdates` paged as a leaked-token or second-replica signal; `/livez`
as the liveness probe; a daily digest (every day; crypto trades weekends)
as the human-visible dead-man line; `automountServiceAccountToken: false`;
the egress proof's second probe pod; the help text no longer promising
what a later slice may decide. Checked and not needed: a token-scrub
logging layer, because teloxide-core 0.13 already strips the token from a
network error's URL (`errors.rs` `hide_token`) before `Display`.

Grafts deliberately **not** taken yet, because they are the operator's
call or belong with slice 2: persisted alert state, an outbox with
`retry_after` and boot coalescing, an hourly message budget, quiet hours,
reduce-only actions, the second factor, `crates/order-client` extracted
from the web ticket (the right move before the first mutating command).

## Open decisions for the operator

Where the five designs disagreed, with the recommendation the judges
converged on. Nothing here blocks slice 1.

1. **What the phone may do at all.** Reduce-only (`/close`, `/cancel`) and
   nothing that opens exposure; or entries too, with a bracket mandatory;
   and whether account-wide sweeps (`/flatten`, `/cancelall`, `/panic`)
   exist from a phone. *Recommendation:* reduce-only first; sweeps later
   with a typed word rather than a tap, because the web UI is plain http on
   a LAN and the phone is the only remote kill switch; entries only if asked.
2. **The operator token's role.** Bound to the admin's `users` row (every
   guard admits it unchanged; `/panic` reachable from the phone) or a new
   least-privilege `operator` role string (passes `is_human`, fails
   `require_admin`, so admin routes are unreachable from the one pod with
   internet egress). *Recommendation:* the `operator` role with `scope`,
   and a separate admin-labelled token only if decision 1 wants sweeps.
3. **Bot-side persistence.** Process memory (the scaffold: a redeploy
   restates what is firing in one line and resets reminder clocks) or two
   Postgres tables in the trading database (every judge; the devbox
   redeploys on each push to main). *Recommendation:* add the tables with
   slice 2's action rows, which need Postgres anyway; until then the
   start-up line is the bounded cost.
4. **Second factor.** None (a tap), a typed word for sweeps only, or a
   core-api-verified TOTP code on exposure-opening requests (seed never in
   the pod). *Recommendation:* tap for `/close`, typed word for sweeps,
   TOTP as an opt-in token policy on the live host.
5. **Fill receipts on the phone.** `GET /orders` deltas every 30 s, a
   consumer of the existing `oms.order_events.v1`, or none; and whether
   bot-origin fills announce by default. *Recommendation:* deltas, manual
   and external always, bot fills opt-in.
6. **Quiet hours and the message budget.** None, or WARN/INFO delivered
   silently 22:00–07:00 ET with PAGE always loud, plus one "N suppressed"
   line per hour in a storm. *Recommendation:* the latter, in slice 2.
7. **livebox.** Arm alerts there before the host is armed (to prove the
   channel) with its own bot identity, or only as a line in the arming
   checklist. *Recommendation:* the checklist line, alerts only.
8. **Reminder cadence** while a PAGE keeps firing: 15, 30 or 60 minutes
   (today 60). *Recommendation:* 30 for PAGE, 60 for WARN.

## Crate stack (verified 2026-10-22)

```toml
teloxide = { version = "0.17", default-features = false,
             features = ["rustls", "macros", "throttle"] }
# plus the workspace's tokio, axum, reqwest (rustls), serde, serde_json,
# rust_decimal, chrono, chrono-tz, futures-util, tracing, thiserror,
# anyhow, common, contracts
```

A scratch build with these features beside the workspace's pins resolved
one reqwest (0.12.28) on rustls 0.23, no OpenSSL, no duplicate hyper, axum
or tokio, in 47 s cold. Notes: teloxide 0.17 implements Bot API 9.1 against
a current 10.3, so an update kind it does not know is logged and dropped
(`UpdateKind::Error`), which is harmless for a command bot; its
`postgres-storage-rustls` feature is broken in 0.17.0 (not used here); the
next release moves to reqwest 0.13, so the pin is deliberate; `dptree` 0.5
type-checks the handler tree at startup and panics on a missing dependency,
which a boot test catches.
