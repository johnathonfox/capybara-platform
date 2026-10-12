# Positions/account golden fixtures — provenance

`alpaca_positions.json` — a REAL `GET /v2/positions` response captured live from
the Alpaca **paper** account (creds from `.env`, never committed), during
bot-runtime slice L (Task 2) implementation. Captured after placing one small
paper order ($15 notional `BTC/USD` market buy, GTC) so the array is non-empty.
Note the vendor returns the crypto symbol in slashless form (`BTCUSD`) on
`/v2/positions` — a real quirk (see `docs/legacy/LESSONS.md`), preserved here
verbatim rather than normalized.

`alpaca_account.json` — a REAL `GET /v2/account` response captured from the same
paper account, same session. Contains `equity`/`last_equity` (the intraday
kill-switch baseline inputs). No API credentials appear in the body — auth is
carried in request headers, not the response.

Never hand-edit either file. Regenerate by re-running the `curl` capture in
`docs/superpowers/plans/2026-07-17-bot-runtime.md` Task 2 Step 3 if the decoder's
expected shape ever changes.

`alpaca_positions_aapl_long.json` — a REAL `GET /v2/positions` response from
the Alpaca **paper** account, captured 2026-10-09 at about 16:15Z (during
regular trading hours) for S15b (gap #25). The operator bought 1 AAPL, market,
with no protection, and captured the response on the paper host
(`capybara-paper`) with a one-off `curlimages/curl:8.10.1` pod. The pod read
the keys from the `trading-secrets` Secret through `envFrom` and never echoed
them. The body was pasted into the session and stored byte for byte, with the
trailing newline from the capture's `echo`. The account held only this
position at capture time. The position was closed afterwards. It pins a long's
valuation: `market_value` = qty × `current_price`, and `unrealized_pl` =
`market_value` − `cost_basis`.

`alpaca_positions_aapl_short.json` — a REAL `GET /v2/positions` response from
the Alpaca **paper** account, captured 2026-10-12 at 19:13Z (15:13 ET, regular
trading hours) for S15b. The `s15b-short` scenario of the `paper-run` job
(`deploy/runners/paper-run/s15b-short.sh`, run
[38296148581](https://github.com/johnathonfox/capybara-platform/actions/runs/38296148581))
sold 1 AAPL at market through core-api while the account was flat, which
opened a short, and printed the response from a `curlimages/curl:8.10.1` pod
on the paper host. The keys came from `trading-secrets` by `secretKeyRef` and
never reached argv or the log. The body was copied from that job's log, the
line after `== positions HTTP 200`, byte for byte, with the trailing newline
from the capture's `echo`. The account held only this position. It was
covered at once, and the run ended flat. It pins a short's signs: `qty`,
`qty_available`, `market_value` and `cost_basis` are negative, `side` is
`short`, and `unrealized_pl` = `market_value` − `cost_basis` is positive when
the price falls.
