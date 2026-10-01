# F-3 slice 4 — the SIP pre-market run: the feed blocker is dead, the bot still did not signal

**2026-10-01, 03:50–10:15 ET.** Alpaca **paper**. Unattended: the
`f3-capture-20261001` user-systemd timer ran `f3-capture.sh` across the whole
pre-market session into the regular open. Evidence in
`~/capybara-f3-capture/2026-10-01/`.

## Rig

- k3d (`k3d-capybara`), `ALPACA_DATA_FEED=sip` as merged in PR #170.
- `soxl-long-only` **v70** active — v42 re-versioned with only
  `schedule.sessions: extended`; spec reads
  `{"evaluate":"on_bar_close","sessions":"extended","timeframe":"15m"}`,
  re-verified against `strategies` before the run.
- No R2 script this time: R2 was proven on 2026-09-16, so this run placed **no
  operator order** and was purely observational.

## 1. The feed blocker is dead

The 2026-09-16 run ended blocked on the equity tape: IEX keeps 08:00–17:00 ET
hours, so `md_bars_1m` held 0 SOXL bars before 08:00 on every live day from
2026-08-18. With SIP:

| | 2026-09-16 (IEX) | 2026-10-01 (SIP) |
|---|---|---|
| SOXL bars 04:00–08:00 ET | **0** | **236** |
| SOXL bars 08:00–09:30 | 21 of 90 min | **118** |
| total pre-market bars | 21 | **326** (04:00 → 09:29) |

Per-hour coverage was near-complete — 56–60 of 60 minutes every hour:

| ET hour | bars | trades |
|---|---|---|
| 04:00 | 56 | 84,852 |
| 05:00 | 60 | 22,710 |
| 06:00 | 60 | 28,563 |
| 07:00 | 60 | 43,697 |
| 08:00 | 60 | 34,743 |
| 09:00 | 58 | 111,244 |

## 2. The bars reached the interpreter

`bot-runtime-soxl-long-only` counters, no pod restart across the window:

| | 2026-09-16 | 2026-10-01 |
|---|---|---|
| `bot_bars_accepted_total` | 64 | **537** |
| `bot_timeframe_bars_total` | 8 | **40** (+32) |

**32 fresh 15-minute buckets closed and were evaluated.** The 09-16 run had 8,
and those were stale. So the full path — SIP → feed-handlers → Redpanda →
consolidator → `spec-engine` — carried a complete extended session for the
first time.

## 3. No order was placed

**0 SOXL orders** across all 383 broker snapshots in the window. `bot-soxl.log`
is 0 bytes: the bot logged nothing, which is its normal quiet behaviour (the
09-16 run produced one line in six hours).

So the three open `F-3` items are **still unticked** — a bot entry routed as a
marketable extended limit with its PostFill stop, the sweep cancelling a stale
*bot* order (`ours > 0`), and re-arm after a missed exit.

**But the reason has changed, and that matters.** On 09-16 the bot was starved:
it could not have signalled because it had no bars. Today it evaluated 32
buckets on a complete tape and chose not to enter. That is the strategy's
decision, and it is the "low odds per morning" case the original note predicted
— v42 trades roughly every 3–4 days with about a third of entries pre-market.
That estimate was *wrong* when the feed was broken (it assumed backtest-shaped
input the bot never received) and is *correct* now. The remaining work needs
more mornings, which is a claim that can finally be made honestly.

## 4. The capture rig fix held

The 2026-09-30 run left its parent and two `kubectl logs -f` followers alive for
2h33m past `STOP_ET`, and because the script `wait`s on them,
`broker.ndjson.done` was never written — a finished capture was
indistinguishable from a hung one. The followers are now bounded with
`timeout 60`, so each loop re-checks the clock.

This run wrote `broker.ndjson.done` — "capture finished
2026-10-01T14:16:28Z" — and left no stray processes. First production exercise
of that fix.

## Account

**Flat.** 0 positions, 0 open orders at 11:46 ET. This run placed nothing; the
`SOXS 9` position held overnight by the `soxs-intraday-mean-reversion` bot was
closed by that bot during the session and is unrelated to F-3.

## Next

`f3-capture-20261002` is armed for **03:50 ET 2026-10-02**, same shape, no
operator order. Note it is a transient user-systemd unit — a reboot or logout
kills it — and it needs the k3d cluster running, which is a separate
precondition the timer does not check.
