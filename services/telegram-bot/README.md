# telegram-bot

The operator's phone, as a thin client of core-api. Design and alternatives:
`docs/superpowers/specs/2026-10-22-telegram-bot-design.md`.

**This slice:** alerts (a poller over core-api's read routes and the
in-cluster `/readyz` probes, with a state machine that fires once, reminds,
resolves, and says "could not check" rather than staying silent) and seven
read-only commands. It places no orders and never will run a panic, a
flatten-all or a cancel-all.

| Variable | Required | Meaning |
|---|---|---|
| `TELEGRAM_ENABLED` | no (default false) | the whole service; false = health only |
| `TELEGRAM_BOT_TOKEN` | to serve | the bot token (`telegram-secrets`, mounted by this pod alone) |
| `TELEGRAM_ALLOWED_USER_IDS` | to serve | the operator's Telegram user id (one; principle 9) |
| `TELEGRAM_ALERT_CHAT_ID` | no | where alerts go; defaults to the first allowed id's private chat |
| `BOT_SERVICE_TOKEN` | to serve | the bearer sent to core-api in this slice |
| `TELEGRAM_POLL_SECS` | no (30) | alert poll cadence |
| `TELEGRAM_REMIND_MINS` | no (60) | reminder while a condition keeps firing |
| `TELEGRAM_UNKNOWN_AFTER` | no (3) | failed reads in a row before "could not check" |
| `TELEGRAM_READYZ_TARGETS` | no | `name=url,...` probed at `/readyz` (core-api's `SYSTEM_HEALTH_TARGETS` format) |
| `TELEGRAM_ACTIONS_ENABLED` | no (false) | slice 2; read and shown, acted on by nothing yet |

Transport is long polling (outbound HTTPS only, one consumer per token, so
one replica with `Recreate`). Updates queued while the bot was down are
dropped on start. Messages are HTML with every dynamic string escaped.
Nothing logs the token or the bearer; the config's `Debug` redacts them.

`/healthz`, `/readyz`, `/metrics` are served always (`common::server`). A
bad token keeps the service health-only and never ready.
