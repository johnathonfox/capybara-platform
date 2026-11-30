# W5 on the paper host: the 30-minute sweep (2026-11-30)

Read-only verification through core-api (`deploy/runners/paper-run/w5-sweep.sh`
on the `paper-run` branch, run `46499391740`), after PR #327 deployed. No
order, position or setting was touched; nothing in the sweep can.

## What ran

- agent-runner started the sweep worker at 19:47:24 UTC, live Anthropic,
  cheap `claude-haiku-5-5` (cap $0.05) and frontier `claude-opus-5-5` (cap
  $0.50). The prompt ConfigMap landed 30 s after the pod; the worker waited
  without claiming, then started (the wait built after this morning's triage
  incident did its job).
- Sweep #1 was claimed at once (`first sweep`, cheap tier), read at
  19:48:00: risk `extreme`, action `no_new_entries`, horizon `1-5d`, expiry
  120 min, cost $0.0013034.
- core-api made it recommendation #3, source `sweep`, priced from the board.
- `GET /watch/budget`: $0.0056 spent today across triage and the sweep,
  nothing reserved, `sweep_enabled: true`.

## What the output showed was wrong

1. One evidence line cited SOXL's own 20-session move. The snapshot carried
   SOXL's board row, against the operator's constituents-only rule.
2. The bullish points sat under "evidence for" a `no_new_entries`. The
   prompt never said "for" meant for the action.

Both fixed in version 2 of the sweep source (snapshot without the fund row;
the prompt defines for/against relative to the action), logged in the
pre-registration before any further sweep counts.
