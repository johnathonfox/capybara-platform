# W6 on the paper host: the daily brief (2026-11-30)

Read-only verification through core-api (`deploy/runners/paper-run/w6-morning.sh`
on the `paper-run` branch), after PR #329 deployed. No order, position or
setting was touched; nothing in the brief can.

## What ran

- agent-runner started the morning worker at 23:50:14 UTC, live Anthropic,
  frontier `claude-opus-5-5`, cap $0.50. The prompt ConfigMap landed a
  minute after the pod; the worker waited, then started.
- Brief #1 for 2026-11-30 was claimed at once (past 5:00 Pacific) and
  written at 23:51:34: risk `extreme`, cost $0.084056. It said the rules
  and the sweep agree on `no_new_entries`, cited the composite against its
  20- and 50-day averages, breadth on those averages, the heavy names'
  moves, and the news (Morgan Stanley on AVGO and LRCX, NVDA's Senate
  appearance on December 3).
- `GET /watch/budget`: $0.102 spent today across triage, the sweep and the
  brief.

## What the output showed was wrong

1. The summary was cut mid-sentence at the 900-character limit; the prompt
   gave the model no length.
2. It cited SOXL twice: the watch's own SOXL volume event (the snapshot
   carried the fund's events) and "the fund's ATR at 31.08%" (from sweep
   #1, the sweep's first version, still inside the 24-hour window).
3. The paper check's SOXL test matched only "SOXL" followed by a price, so
   it passed both.

Fixed the same day: both snapshots drop the fund's own events; the brief
drops any sweep read or "why" that names the fund; the summary limit is
1,500 characters and the prompt asks for at most 900; the prompt says it is
given nothing about SOXL. The paper check now fails on any mention of SOXL.
