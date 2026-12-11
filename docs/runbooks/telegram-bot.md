# The operator's phone: telegram-bot

DECISIONS 25. Alerts and read-only commands over Telegram, as a thin client of
core-api. This slice places no orders and runs no panic, flatten-all or
cancel-all; what it may ever do from the phone is the spec's open decision
(`docs/superpowers/specs/2026-10-22-telegram-bot-design.md`).

## Shape

| Piece | What it does |
|---|---|
| `services/telegram-bot` | One pod, one long-polling consumer of the bot token (Telegram allows one; the Deployment is `Recreate`). Reads core-api with `CORE_API_TOKEN`: its own read-only token, `TELEGRAM_READ_TOKEN`, which core-api refuses 403 on every write (DECISIONS 25, amended 2026-11-30; never the shared `BOT_SERVICE_TOKEN`) and the `x-capybara-caller: telegram-bot` label, agent-runner's two worker reports, and every service's `/readyz` through the headless `*-probe` Services. Links no broker or vendor client (`scripts/check_vendor_isolation.py`). |
| `telegram-secrets` | `TELEGRAM_BOT_TOKEN` and `TELEGRAM_OPERATOR_USER_ID` (one id: principle 9), written by the deploy's "Telegram credentials" step from the `capybara-paper` GitHub environment; and `TELEGRAM_READ_TOKEN`, the bot's read-only bearer to core-api, which that step generates once (it is never in GitHub). Mounted by this pod; core-api takes only `TELEGRAM_READ_TOKEN`, by secretKeyRef, as its `READ_SERVICE_TOKEN`. To rotate it, delete the key and redeploy: the step generates a new one and restarts core-api and the bot. |
| `telegram-bot-egress` | Selected by the pod label `capybara.io/egress: telegram-bot`: namespace pods on 8080, DNS, NTP, and TCP 443 to Telegram's two published subnets (`149.154.160.0/20`, `91.108.4.0/22`). Nothing else; not Alpaca, not a vendor. The deploy's egress proof (`check-egress-policy.sh`) runs a pod under this label after every rollout and fails the deploy if Telegram is unreachable or Alpaca is. |

The gate admits one sender: a message is read only when `from.id` equals
`TELEGRAM_OPERATOR_USER_ID`, the chat is private, **and** it is not a
forward. Anything else is dropped and counted
(`telegram_updates_dropped_total`); added to a group or channel, the bot
leaves it. Only `message`, `callback_query` and `my_chat_member` updates are
fetched at all. Updates queued while the pod was down are dropped at start,
so a restart never replays stale commands. A 409 on `getUpdates` (Telegram:
"terminated by other getUpdates request") means a second consumer holds
this token: two pods, or a leaked token; it is paged once per ten minutes
and counted (`telegram_poll_conflicts_total`).

## Alerts

Every `TELEGRAM_POLL_SECS` (30) the poller reads, judges, and sends what
changed. Each condition is a key with a severity:

| Key | From | Fires when |
|---|---|---|
| `risk:<code>` | `/capabilities` `risk_degraded` | a risk check is degraded (`quote_cache`, `gap_stats`, `gap_stats_stale`, `gap_stats_unconnected`); PAGE while submission is armed, WARN disarmed. `quote_feed` is INFO, delivered silently, in either state: risk still has a quote from the account's default feed |
| `reconcile`, `broker_updates`, `reconcile:protection_sweep` | `/system/order-path` | reconcile off while armed, stalled or failing; broker updates unconfirmed (PAGE), not recording, or arriving only through reconcile while the stream is silent (`reconcile_only`; both WARN); the protective sweep failing to place a stop (a PAGE) |
| `feed:<name>` | `/feeds` | an armed feed is not running, or exited |
| `stale:equities`, `stale:crypto` | `/marketdata/feeds` against `/feeds` and `/market/session` | an armed, running feed whose class has stored no frame for longer than the session allows (equities: 180 s in regular hours, 900 s pre/after, never when closed; crypto: 300 s always). The case `feed:` cannot see: a socket that reconnects forever stays `running: true` and stores nothing |
| `protection:<id>` | `/positions/protection` | a position in the alarm: no resting stop. A row core-api could not judge (`status: unknown`: the broker's orders for it could not be read) is *unknown*, never clear, so it cannot resolve a page. A 404 means trading is disarmed, which is not a failure |
| `submission:<id>` | `/orders/submissions?status=pending` | a submission pending past its window |
| `drift:<id>` | `/strategies/drift` | a strategy's running spec differs from its registered one |
| `budget:ideas`, `budget:briefs` | `/ideas/budget`, `/briefs/budget` | a day's LLM cap reached |
| `watch:stale` | `/watch/board` | the index watch (DECISIONS 44) has not ticked for `TELEGRAM_WATCH_STALE_MINS` (10); no board at all (the watch never ran on this host) is not a row. Its events are not conditions: each notifying event is sent once, oldest first, ending `watch:<id>`, and never resolves (`docs/runbooks/index-watch.md`). On start the bot re-sends events created in the last `TELEGRAM_WATCH_CATCHUP_MINS` (10), so a restart inside that window can send one twice |
| `worker:<which>:stopped`, `worker:<which>:provider`, `worker:<which>:stalled` | agent-runner's worker reports | the ideas or briefs worker stopped; its last run failed on the provider (class `provider_status`, `throttled` or `misconfigured`, judged by the report's own timestamps, cleared by the next run that finishes; a `core_api` step error in between is *unknown*, never a resolve; the class only, never the text); or its loop stopped polling while the task lives. A worker reported disabled clears all three |
| `service:<name>` | `<name>-probe:8080/readyz` | a pod has answered anything but ready for 120 s (four polls at 30 s); a shorter spell is deliberately silent, to ride out a rolling deploy |
| `rec:<id>` | `/watch/recommendations?after_id=` | each desk recommendation (DECISIONS 45, W7), the rules' and the sweep's, sent once, oldest first, audibly: the action (long only), its source and horizon, why, what would make it wrong, and "UNVALIDATED" until its source passes the pre-registered test. Never a price, never an order. Like the watch's events, the first read after a start re-sends those issued in the last `TELEGRAM_WATCH_CATCHUP_MINS` (10); a failed read moves nothing (`check:watch-recs`) |
| `check:<source>` | the poller itself | a source could not be read `TELEGRAM_UNKNOWN_AFTER` (3) times in a row: the bot says so instead of going quiet, and the keys from that source freeze rather than resolve |

A condition fires once (`service:` keys after their 120 s hold, every
other key at once), reminds every `TELEGRAM_REMIND_MINS` (60) while it
holds, and resolves with its duration. PAGE and WARN ring; INFO is delivered
silently. Once a day at `TELEGRAM_DIGEST_AT_ET` (08:15 New York, every day:
crypto trades weekends) a silent digest says how long the bot has been up,
when its last complete check was, how many sends failed, and what is
firing: silence past that hour means the bot, not the platform, is dead.
Alert state is in memory: a redeploy restates what is firing in the
start-up line and resets the reminder clocks (slice 2 adds persistence
with the action rows; see the spec's open decisions). Every message carries the mode tag (`[paper]` / `[live]`, read
from `/capabilities`), so the phone always knows which account it is looking
at. The start-up line names the build, the mode, and whatever is already
firing.

## Commands

`/status` (mode, arming, risk checks, order path, what is firing),
`/positions` (broker positions, account-wide, with ledger quantity and stop
coverage), `/orders [n]`, `/account`, `/ideas` (ready ideas, and who submits:
only the operator, on the web ticket), `/budget`, `/help`. Every figure is
core-api's own; the bot computes nothing.

## Turning it on (devbox)

1. **BotFather**: `/newbot`, keep the token. Then `/setprivacy` is irrelevant
   (the bot never joins a group), but `/setjoingroups` → Disable is tidy.
2. **Your user id**: message `@userinfobot` (or any id bot) and note the
   number. One id: principle 9, one operator. The bot refuses a list.
   Then open your new bot and send it `/start` **now**: Telegram lets a bot
   message a person only after that person has messaged it, and the pod's
   first poll cycle sends the start-up line seconds after boot.
3. **GitHub → Settings → Environments → capybara-paper**: secret
   `TELEGRAM_BOT_TOKEN`; variable (or secret) `TELEGRAM_OPERATOR_USER_ID`.
4. **Overlay**: `TELEGRAM_ENABLED=true` in
   `deploy/k8s/overlays/devbox/kustomization.yaml`. `scripts/check_overlay_policy.py`
   allows `true` on devbox alone; `TELEGRAM_ACTIONS_ENABLED` must stay false
   everywhere until slice 2.
5. **Deploy**. The "Telegram credentials" step writes the Secret and refuses
   to arm the overlay without both values. The pod validates the token with
   `getMe` at boot. A token Telegram rejects keeps it health-only and never
   ready, so the rollout wait fails rather than a silent bot. A network that
   is not up yet (DNS after a host reboot, Telegram unreachable) is waited
   out with backoff, never given up on (2026-12-10: one failed getMe after a
   reboot left the bot health-only for 13 hours).
6. Within a minute of the rollout the start-up line arrives (build, mode,
   what is firing or could not be checked). `/help` returns the command
   list. If the line never comes, the chat did not exist at boot: send
   `/start`, then `kubectl -n trading rollout restart deploy/telegram-bot`.

To stop: `TELEGRAM_ENABLED=false` and deploy. The Secret stays; rotating the
token (BotFather `/revoke`) and re-deploying restarts the pod on the digest
change.

**livebox needs its own bot.** One token can be long-polled by one host;
a second poller makes both miss updates (and pages the 409). When the
live host's arming checklist reaches alerts, create a second BotFather bot
and a second chat, and the `[live]` tag on every message is then also a
different conversation.

## When it misbehaves

- **Pod never ready** (the rollout wait fails by name):
  `kubectl -n trading logs deploy/telegram-bot`. "cannot serve: set the
  named variables" names a missing `TELEGRAM_BOT_TOKEN`,
  `TELEGRAM_OPERATOR_USER_ID` or `CORE_API_TOKEN`, or a malformed
  `TELEGRAM_READYZ_TARGETS` entry (never a value); "telegram getMe failed"
  is the token. Repeated "dependency unreachable; retrying" with
  `dependency=telegram` is the network: DNS, or the egress policy if
  Telegram moved outside the pinned subnets (widen the list in `deploy/k8s/base/networkpolicy.yaml`, never to
  `0.0.0.0/0`; the deploy's egress probe fails first and says so). Only
  `TELEGRAM_ENABLED=false` is a ready pod that sends nothing: that host
  chose not to run it.
- **No alert after killing a pod**: `service:` keys hold 120 s before firing
  and never report a shorter spell; test the alert path with a feed or with
  protection (as the PLAN live check says), or keep the pod down past two
  minutes.
- **Pod restarting**: the liveness probe is `/livez`, which answers 503 once
  a running poll loop has missed three cycles (`3 × TELEGRAM_POLL_SECS + 60 s`).
  A dead core-api does not trip it (every read has a timeout and the cycle
  completes), nor does a health-only or failed-boot pod (alive, not ready);
  a wedged loop does, and a restart is the right answer.
- **No alerts, no replies**: `telegram_sends_total{outcome="error"}` and the
  WARN lines say why. A second pod polling the same token (a stuck rollout)
  makes both miss updates: `kubectl -n trading get pods -l app=telegram-bot`.
- **"Could not check <source>"**: core-api or a probe Service is unreachable
  from the pod; the other sources keep working, and the keys from that source
  neither fire nor resolve until it reads again.
- **A stranger's message**: dropped before parsing, counted in
  `telegram_updates_dropped_total`; nothing is answered.
