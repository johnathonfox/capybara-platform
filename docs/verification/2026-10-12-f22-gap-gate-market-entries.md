# `F-22`: the gap gate prices a bot's market entry at the quote

**Date:** 2026-10-12, 15:07:42–15:13:19 ET, regular session.
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account.
**Build:** core-api `ghcr.io/johnathonfox/capybara-core-api:ec69c4d7a3eca23150949693f202f3830d4aa2e6`.
**Driver:** this session, through the `paper-run` job on the host's runner
(`deploy/runners/paper-run.sh`, operator-approved 2026-10-12), scenario `f22`.
It sent bot-runtime's body (`sink.rs`: market, qty, OTO `stop_loss`,
`strategy_id`) to core-api's `POST /orders` with the **service token**, as
PLAN's F-22 item asks.

## Runs

| Run | ET | Request | Quote (SIP) | Answer |
|---|---|---|---|---|
| [38295506314](https://github.com/johnathonfox/capybara-platform/actions/runs/38295506314) | 15:07:43 | SOXL buy market 203, OTO stop 115.30 | 128.06 / 128.11 | **422** `exceeds_notional`: "estimated notional 26006.33 (203 at 128.11) exceeds max 25000" |
| [38296148581](https://github.com/johnathonfox/capybara-platform/actions/runs/38296148581) | 15:13:05 | SOXL buy market 470, OTO stop 115.13 | 127.88 / 127.92 | **422** "overnight_gap_exceeds_daily_kill: 470 SOXL.US would carry overnight gap risk of 8201.517783158970090240072647 against a daily-loss budget of 5901.0040, priced at 127.95 (quote)" |
| 38296148581 | 15:13:06 | control: SOXL buy market 1, OTO stop 115.16 | 127.91 / 127.95 | **202**; filled. A bot exit, `POST /positions/SOXL.US/close` with `cancel_resting`, cancelled the stop leg under the instrument lock and closed |

## What this shows

- **The gate prices a bot market entry at the quote.**
  - The refusal names its source, "priced at 127.95 (quote)". That is the ask
    of the gate's own paced read, one second after the scenario's.
  - `overnight_gap_priced_total{source="quote"}` went from 4 to 5 across the
    request (core-api's `/metrics`, read before and after). The first run's
    request moved it from 2 to 3: there the gate priced the entry and allowed
    it, because $26k was within the gap budget, and the size cap refused it.
- **Both checks hold, whichever refuses.** PLAN sized the request over both
  `max_notional` and the gap budget so that nothing could fill. The first
  run's $26k was over the cap but within the budget. The second run's $60k
  was over both, and the gate, which runs first, refused it.
- **No write-ahead for a gate refusal.** The refused key has no
  `order_submissions` row; only the control's row exists, reading `submitted`.
  Nothing reached the broker (`orders:by_client_order_id` found nothing).
- **The budget is 5% of equity:** 5901.0040.
- **The control entry was placed.** One quote read, then the protective sweep
  saw the instrument busy during the close ("retrying next pass") and did not
  race it. The close found the OTO's stop leg reserving the share, cancelled
  it under the lock ("pre-close cancel done under the instrument lock"), and
  sold.

## Noted, not a defect of F-22

- **The refusal message prints the gap risk unrounded**
  (`8201.517783158970090240072647`). It is cosmetic, and only bots and logs
  see it.
- **The gate's refusal body is `{"error": …}`, not the `violations` shape** a
  risk rejection uses. bot-runtime reads only the status, so it is
  unaffected.

Account left flat: 0 positions, 0 open orders.
