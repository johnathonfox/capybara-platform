# Index watch on the paper host: W1 (DECISIONS 44)

Read-only, through core-api as the service principal, by the paper-run
scenario `deploy/runners/paper-run/w1-watch.sh` (which also reads
agent-runner's and index-watch's logs). Nothing touches the account.

## Result: W1 passes, except the phone (W2)

| Check | Seen | Run |
|---|---|---|
| The watch ticks | Board `as_of` 16:15:41 UTC, read 16:16:50 (69 s old); no `last_error`. Ticking every 2 min since the deploy at 05:58 UTC | 46446509545,  |
| The board | 29 constituents and SOXL with last, day, 5- and 20-day change, ATR, closes |  |
| News arrives | Monday's pre-market and morning news stored for the watched names (e.g. NVIDIA's export-control compliance release, Morgan Stanley adding LRCX to its conviction list) |  |
| News is triaged, with its cost | 14 items `done`, 0 pending; $0.0034 spent today against the $10 cap, about $0.0002–0.0003 an item on the cheap tier |  |
| An event | `SOXL VOLUME 3.80x ITS PACE` at 15:10 UTC (114.7M shares with 10% of the session gone, +7.57% on the day): board only, `notify=false`, as designed |  |
| An event reaches the phone | **Not checked:** telegram-bot is not armed on the paper host (PLAN W2) | |

## What went wrong on the way

The first check (05:00 PT, run 46446509545) found no item triaged: at the
2026-11-30 05:58 UTC deploy, agent-runner rolled onto its new image a minute
before CI synced the new `watch_triage.md` into the `agent-prompts`
ConfigMap, and the worker, which checked its prompts once at boot, stopped:

```
05:58:22 ERROR agent-runner: triage worker stopped  error="triage worker: prompt watch_triage.md is missing"
```

Fixed in #323 (merged 15:58 UTC): the worker claims nothing while a prompt is
missing and rescans the directory each poll. After that deploy it labelled
the queue within a minute (16:10 UTC).

## Sample labels (the model's one-line notes)

| Sentiment | Impact | Note |
|---|---|---|
| neutral | minor | NVIDIA announced an expansion of its national security and export control compliance programs… |
| neutral | minor | Bernstein reiterated a Hold rating and unchanged $310 target on Texas Instruments |
| positive | minor | Morgan Stanley added Lam Research to its high-conviction buy list |
| neutral | none | Serve Robotics' collaboration with NVIDIA, "not material to NVDA" |

The labels look sensible and strict on "major" (none so far), as the prompt
asks. Nothing negative-and-minor or major has arrived yet, so no news event
has fired.
