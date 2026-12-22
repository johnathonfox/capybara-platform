# F-51: a bot's limits counted every position in the account

**Question.** `soxl-us-fa0a` (SOXL 15m, SMA 8/21 cross-up) was active on the
paper host from 2026-10-23 22:57Z to 2026-12-22 and never sent an order. Its
gate backtest had 484 trades over 1,094 days. Why?

**Cause.** `driver::on_closed_bar` gave the interpreter every position from
`GET /positions`, which is the whole broker account. `max_positions` (1 here)
and `max_gross_exposure` (0.1, all of it used by the spec's own 10% entry) then
counted holdings the spec does not trade. The account held one hand-bought
share of BRZE from 2026-10-20 on. Each blocked entry logged only "no order".

**Replay.** SOXL 1m SIP bars (Alpaca, split-adjusted, 2026-10-01 to 12-22
16:30Z, 60,010 rows, sha256 `344d7431...afee50e`), regular session, warmed on
the bars before activation, 1,049 decisions after it. Holdings are the broker's
fills applied backwards from the positions held on 2026-12-22.

| Run | Entry signals | Entries |
|---|---|---|
| Backtester, alone | 25 | 25 |
| Interpreter, account as held, before the fix | 25 | 0 |
| Live driver (`on_closed_bar`), account as held, after the fix | not counted | 25 |

At no decision was the account otherwise empty. Fills in the driver replay were
simulated (every order fills at once), so it shows decisions, not P&L. The bars
are Alpaca's, not the host's own stored ones.

`aapl-us-f1fd` fits the same cause: it bought on 2026-10-16, when nothing else
was held, sold on 10-30, and could not have entered since. `soxl-us-c48c` has
the same limit; its signals were not replayed.

**Live paper, 2026-12-22, run 51117835546 (`f51`), BRZE and MDB held.** core-api
listed both among the account's positions as `BRZE.US` and `MDB.US`; a
bot-shaped 1-share AAPL bracket entry was accepted (202), filled, and was held
as a bracket; the close filled; the other two positions were unchanged; AAPL was
left flat with no open order.

**Not proven.** No strategy has been active since the fix, so no entry decided
by a deployed bot has been seen beside another holding. The first activated bot
to signal will show it: its log says `enter ...`, or names what blocked it.

**Still shared.** Positions are matched by symbol, not by who opened them,
because the broker nets a symbol to one position and an exit closes all of it.
Two strategies on one symbol (`soxl-us-c48c` and `soxl-us-fa0a`), or a strategy
and a hand-bought position in its symbol, still share that position: BACKLOG
F-52. The kill switches still read account equity: F-49.
