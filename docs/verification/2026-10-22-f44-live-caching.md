# F-44 on the paper host, 2026-10-22: the new research manager live, and what prompt caching does

**Code:** #289 (`408f9b8`): the replayed manager prompt live, the manager's
and risk manager's token limits raised (2048, 4096), and the case file
prompt-cached across the bull, bear, manager and risk manager.
**Deploy:** ci run 39804131441; deploy-devbox ran 15:31:57Z to 15:32:44Z,
all green.
**Check:** paper-run `f44-replay`, run 39806077435 (job 119919527893).
- **Pod:** started 15:34:21Z and ran 440 s in
  `capybara-agent-runner:408f9b80cba837c6e75264504103786a224f1497`.
- **Scope:** the decision steps (manager, trader, risk manager) under the
  live prompts, on the completed runs since 2026-10-14.

| Prompt | sha256 |
|---|---|
| `idea_committee.md` | `31a11d74…10390` |
| `idea_research_manager.md` | `1855ed76…eb3bb` (the replayed candidate) |
| `idea_trader.md` | `b961ac42…c58e59` |
| `idea_risk_manager.md` | `086ee81b…ffa9be` |

**Dry run:** `idea_replay` read through a read-only session and sent
nothing.
- **Spend:** $3.53 of a $4 cap.
- **Coverage:** of 68 runs, the cap stopped the last 17 (run ids 72, 80, 87,
  94, 100, 107, 115, and 122 to 131). 51 were replayed, run ids 64 to 121.

## Decisions: as the candidate replay, and nothing cut

| On the same 51 runs | Candidate replay (2026-10-21, old layout and limits) | Live prompts (2026-10-22) |
|---|---|---|
| Manager `long` / `short` / `no_trade` | 19 / 28 / 3, and 1 reply cut | 22 / 27 / 2 |
| Reached the trader and the risk manager | 47 | 49 |
| Approved by the risk manager | 23 | **29** |
| Gate verdict on the approved ideas | all Pass | all **Pass** |
| Replies cut at a token limit | 5 (1 manager, 4 risk manager) | **0** |

- **The manager decided the same way on 46 of the 51 runs.**
  - 3 changed side: 2 short to long, 1 long to short.
  - 1 that was cut now reads `long`.
  - 1 `no_trade` now reads `long`.
- **The outcomes:**
  - 22 approved both times, and 16 were rejected by the risk manager both
    times.
  - The 5 runs cut before all finished: 3 approved, 2 rejected.
  - 4 rejected before are approved now, and 1 approved before is rejected.
  - The run the manager now reads as `long` instead of `no_trade` was
    rejected by the risk manager.
  - The other 2 `no_trade` runs are `no_trade` both times.
- **What this cannot separate:** these models do not answer identically
  twice. There was no repeat under one layout to measure that variation, so
  the record cannot say how much of the difference comes from the new
  layout and how much from ordinary variation.
- **The token limits hold:** no reply logged "stopped at max_tokens", and
  none failed to parse.

## Prompt caching: working, with one fault in where the breakpoints sit

**Every risk-manager call read the case file from the cache:** 49 of 49,
1,579 to 2,339 tokens each (median 2,134). In the replay the manager writes
the case file, and the risk manager reads it.

| Tokens, 51 runs | |
|---|---|
| Input, all | 412,455 |
| of which written to the cache | 153,143 |
| of which read from the cache | 102,075 |
| of which uncached | 157,237 |
| Output (thinking included) | 105,702 |

**Metering is exact.** At the configured prices, the totals come to:
- input: $4 per MTok;
- cache writes: $5;
- cache reads: $0.20;
- output: $20.

That is $3.5291180 to the last digit, the spend the per-run budgets
recorded.

**The saving:**
- Without caching, the input would have cost $1.650. With it, $1.415: $0.235
  less, 14% of the input cost.
- Output is 60% of the spend, and caching does not touch it.

**The fault:** the risk manager re-wrote the bear case the manager had
cached.
- **The evidence:**
  - Run 67, where the manager declined, wrote 2,674 tokens and read none.
  - Where the risk manager ran, each run's writes plus reads come to twice
    the full case file. The risk manager read all but 400 to 550 tokens of
    it (median 466), then wrote those again.
  - Run 65: 2,804 written, 1,887 read, a case file of about 2,346 tokens.
  - Runs 69 and 64: about 466 and 552 tokens re-written.
- **What was missed:** that is the size of the bear case. The risk manager
  read the brief and the bull case, and missed the entry at the bear case.
- **Why:**
  - In the manager's request, the bear case is the last block of its turn.
  - In the risk manager's request, the proposed idea follows it.
  - An entry written at a turn's last block was not read by a later request
    that adds a block after it.
- **The live cost:** in a live run every role ends its case file on a block
  it just added, so the fault costs more there than in the replay. The bear
  would read nothing the bull wrote, and the manager would miss the bear's
  entry at the bull case.
- **The fix:** `committee::CASE_END` closes the case file for every role
  that adds nothing after it, so no breakpoint is a turn's last block. A
  test holds that invariant, and removing the closing block fails it.

## The first live approvals, before the fix (operator's Analyze, 21:58Z to 22:08Z)

The operator ran four ad hoc analyses on build `408f9b8`, before the fix
deployed (paper-run `idea-live-cache`, run 39863753317, read through
`GET /ideas/{id}`):

| Symbol | Outcome | Gate | Recomputed reward to risk | Run cost |
|---|---|---|---|---|
| NVDA | short, approved | Pass | 2.29 | $0.110 |
| SOXL | short, approved | Pass | 1.63 | $0.131 |
| MU | short, approved | Pass | 1.75 | $0.104 |
| SOXS | rejected by the risk manager (stop 0.74 ATR on a 3x ETF) | n/a | n/a | $0.112 |

These are the committee's first live approvals. Every one of the 125 runs
before 2026-10-22 ended at the manager with `no_trade`. The broker's asset
record had SOXL as shortable on 10-22 (the context's `shortable: true`),
which is why the gate passed a short on it.

Their transcripts show the fault live, as predicted (tokens, median of the 4):

| Turn | Written to the cache | Read from it |
|---|---|---|
| bull | 1,506 (the brief) | 0 |
| bear | 1,967 (brief and bull case) | **0**: missed the bull's entry |
| research manager | 962 (the bear case, again) | 1,507 (the brief) |
| risk manager | 466 (the bear case, a third time) | 1,968 (brief and bull case) |

Each role read only what the previous role cached *before* its own last
block, and the entry on that last block was written again by the next role.

## After the fix (`6bc5c59`, deployed 22:14:30Z)

**Replay:** `f44-replay`, paper-run run 39863753317, pod 22:16:47Z to
22:17:22Z, six runs from 2026-10-20.
- **The 2 runs that completed:** the risk manager read the whole case file
  and wrote none of it.
  - Run 110, OLOX: 2,190 written, 2,190 read.
  - Run 111, SOXL: 2,415 written, 2,415 read.
  - Each run's writes are the manager's, and the risk manager read every
    one of those tokens. Before the fix it re-wrote 400 to 550 of them.
  - Both ideas were rejected by the risk manager, so no gate verdict.
- **The other 4 failed:** Anthropic answered 400, "Your credit balance is
  too low to access the Anthropic API". They cost nothing.
  - The account's credit ran out during this check.
  - Until it is topped up, every model call fails the same way: live
    analyses, Ask the analyst and strategy briefs.
- **Spend:** $0.1439 of the $1 cap.

## Still open

- **A live run after the fix:** the bear reads the brief, the manager reads
  the brief and the bull case, and the risk manager reads all three. The
  replay sees only the manager and the risk manager. This needs Anthropic
  credit first.

Account untouched: nothing was sent.
