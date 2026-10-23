# Telegram interface: design

**Status:** design 2026-10-22; the service is scaffolded alongside this
document (slice 1 below). Nothing in it can place an order yet.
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
3. **Operator actions with a confirm tap**, later and behind their own flag:
   `/buy`, `/sell`, `/close`, `/cancel`, `/analyze`. These go through the
   one order path exactly as the web ticket does, and are not done until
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
  (Secret), `TELEGRAM_ALLOWED_USER_IDS` (comma-separated i64; exactly one
  is the expected value), `TELEGRAM_ALERTS_ENABLED` (true when the service is
  enabled), `TELEGRAM_ACTIONS_ENABLED` (false; slice 2), `TELEGRAM_POLL_SECS`
  (30), `TELEGRAM_REMIND_MINS` (60), `CORE_API_URL`, `BOT_SERVICE_TOKEN`
  (slice 1), `TELEGRAM_OPERATOR_TOKEN` (slice 2).
- `gate`: the pure predicate every update passes before anything parses:
  a private chat **and** `from.id` in the allowlist. Callback queries are
  gated on `from.id` alone (a callback carries no chat kind of its own).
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
| Broker stream down | `GET /feeds` row `alpaca_trade_updates`; order-path `broker_updates.kind` | the row armed and not running; or kind `unconfirmed` / `not_recording` |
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
  500m/128Mi limits), a ClusterIP Service and a headless `telegram-bot-probe`
  Service, and an entry in core-api's `SYSTEM_HEALTH_TARGETS` so
  `/system/health` shows it.
- **Secrets:** a dedicated `telegram-secrets` Secret mounted only by this
  pod, on the `banking-secrets` precedent: `TELEGRAM_BOT_TOKEN` now,
  `TELEGRAM_OPERATOR_TOKEN` in slice 2. The bot token must not reach every
  pod through `trading-secrets`. The devbox deploy gains a "Telegram
  credentials" step that writes the key from the GitHub environment, digests
  before and after, and restarts the one Deployment when it changed; when
  the overlay arms `TELEGRAM_ENABLED`, a missing token fails the deploy by
  name.
- **Flags and CI policy:** `TELEGRAM_ENABLED=false` and
  `TELEGRAM_ACTIONS_ENABLED=false` in `base`; `check_overlay_policy.py`
  holds `TELEGRAM_ENABLED` false everywhere but `devbox`, and
  `TELEGRAM_ACTIONS_ENABLED` false everywhere until slice 2's paper run is
  recorded. `TELEGRAM_ALLOWED_USER_IDS` is an overlay literal (a Telegram
  user id identifies, it does not authenticate).
- **NetworkPolicy (F-16):** egress-only allow-list: core-api and
  agent-runner on 8080, the namespace's `*-probe` pods on 8080, CoreDNS,
  NTP, and TCP 443 to `0.0.0.0/0` for `api.telegram.org`. A hostname cannot
  be expressed in a NetworkPolicy and Telegram's address ranges are not
  something this repo wants to maintain; the broad 443 rule is the honest
  shape, and the service links no vendor client to use it with.
- **livebox:** stays `TELEGRAM_ENABLED=false` today. Alerts are the part of
  this design the live host most needs; arming them there is a values
  change once the paper host has run them for a while, and actions stay
  off on livebox regardless.

### Slices

1. **Scaffold, alerts and reads** (this PR, `TELEGRAM_ENABLED=false`
   everywhere): the crate, health-only boot when unarmed or without a token,
   the gate, the seven read commands, the alert poller and state machine,
   the registration above, unit tests on every pure part (gate, command
   parsing, symbol resolution, alert transitions, rendering, response
   classification). Paper host: arm on devbox with a token, see the "up"
   message, `/status`, and one induced alert (a disarmed feed or a paused
   worker) fire and resolve. Nothing mutates account state.
2. **Operator token and actions**: the core-api principal, the Secret key,
   `/buy /sell /close /cancel /analyze`, the confirm module. Paper
   verification on crypto (same-session fills): a bracket buy, a duplicate
   tap, a close with a moved ledger refused, a close that fills, account
   left flat; recorded under `docs/verification/`.
3. **Later, each a small PR:** fills off the bus (`oms.order_events.v1`
   consumer) instead of the 30 s diff; "Ask the analyst" from the review
   card (core-api's `check.ok` shown, never auto-applied); a webhook
   transport if the host ever gets TLS; the metric-only conditions once
   core-api exposes them as JSON; a morning brief (the legacy system had
   one; it would be new scope here).

## Alternatives considered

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

## Open decisions for the operator

1. **Scope of slice 2.** Reads and alerts need no decision. Orders from a
   phone are a new way to lose money quickly; the design makes them one
   tap after a review card. Say whether `/buy`/`/sell` should exist at all,
   or only `/close` and `/cancel` (reducing exposure only).
2. **The operator token.** It is the one core-api change. The alternative,
   acting as the service principal, is rejected above for safety; say if
   you disagree.
3. **Reminder cadence** (60 min while firing) and whether quiet hours
   apply. The default is no quiet hours: the conditions are the ones that
   lose money overnight.
4. **Fills on the phone**: every fill, or only manual and bot *exits*? The
   default announces every status change on the account's orders.

## Crate stack (verified 2026-10-22)

```toml
teloxide = { version = "0.17", default-features = false,
             features = ["rustls", "macros", "throttle"] }
# plus the workspace's tokio, axum, reqwest (rustls), serde, serde_json,
# rust_decimal, tracing, thiserror, anyhow, uuid, common, contracts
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
