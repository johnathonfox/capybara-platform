# telegram-bot

The operator's phone, as a thin client of core-api. Design and alternatives:
`docs/superpowers/specs/2026-10-22-telegram-bot-design.md`.

**This slice:** alerts (a poller over core-api's read routes and the
in-cluster `/readyz` probes, with a state machine that fires once
(`service:` keys after a 120 s hold that rides out a rolling deploy),
reminds, resolves, and says "could not check" rather than staying silent)
and seven read-only commands. It places no orders and never will run a panic, a
flatten-all or a cancel-all.

| Variable | Required | Meaning |
|---|---|---|
| `TELEGRAM_ENABLED` | no (default false) | the whole service; false = health only |
| `TELEGRAM_BOT_TOKEN` | to serve | the bot token (`telegram-secrets`, mounted by this pod alone) |
| `TELEGRAM_OPERATOR_USER_ID` | to serve | the operator's Telegram user id: one, not a list (principle 9); a list is refused |
| `TELEGRAM_ALERT_CHAT_ID` | no | where alerts go; defaults to the operator's private chat |
| `CORE_API_TOKEN` | to serve | the bearer sent to core-api: `trading-secrets/BOT_SERVICE_TOKEN` by secretKeyRef in this slice, the operator token (DECISIONS 25) later by a Secret change alone |
| `TELEGRAM_POLL_SECS` | no (30) | alert poll cadence |
| `TELEGRAM_REMIND_MINS` | no (60) | reminder while a condition keeps firing |
| `TELEGRAM_UNKNOWN_AFTER` | no (3) | failed reads in a row before "could not check" |
| `TELEGRAM_READYZ_TARGETS` | no | `name=url,...` probed at `/readyz` (core-api's `SYSTEM_HEALTH_TARGETS` format) |
| `TELEGRAM_DIGEST_AT_ET` | no (08:15) | the daily digest's New York time, every day; empty disables it |
| `TELEGRAM_ACTIONS_ENABLED` | no (false) | slice 2; read and shown, acted on by nothing yet |

Transport is long polling (outbound HTTPS only, one consumer per token, so
one replica with `Recreate`), fetching only `message`, `callback_query` and
`my_chat_member` updates. Updates queued while the bot was down are dropped
on start. A forwarded message is not a command. A 409 on `getUpdates`
(another consumer on this token) is paged, once per ten minutes. Messages
are HTML with every dynamic string escaped. Nothing logs the token or the
bearer; the config's `Debug` redacts them, and teloxide strips the token
from a network error's URL before it is displayed.

`/healthz`, `/readyz`, `/metrics` are served always (`common::server`);
`/livez` is the bot's own, served on every path, and answers 503 only once
a running poll loop has missed three cycles (the Deployment's liveness
probe); health-only, booting and failed-boot pods answer 200. A bad token
keeps the service health-only and never ready, without restarts.
