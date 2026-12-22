# Sweep eval: does a changed agent still answer the same way? Design

**Operator (2026-12-22):** "i'd want the answers to be consistent or review why
they had changed."

**Status:** design, not built. Nothing here changes a live prompt, model or
order.

## What it does

Replay the same inputs through the current sweep agent and a changed one (a
prompt or a model), and list the cases where the answer changed, for the
operator to review. It reports. It never blocks, switches or deploys anything.

## What the data says first (paper host, 2026-12-22)

- **The last 100 sweeps (#972 to #1071, three days) all gave one answer:**
  `no_new_entries`, `extreme`, `1-5d`.
- **Since 2026-11-30 the 40 recommendations are only `no_new_entries` (20) and
  `stay_flat` (20).** One is written when the action changes on a trading day.
  None says `wait` or `consider_entry`.
- **The prompt mostly decides this.** It tells the agent not to rate risk below
  the rules' level, and to answer `no_new_entries` when risk is elevated or
  extreme. The rules' stored scores read `extreme` throughout 12-08 to 12-19.

So an eval on recent sweeps alone would report "consistent" for almost any
agent, including one that ignores its input. It needs cases with different
right answers.

## Cases: 40

| Group | Cases | From |
|---|---|---|
| Around a change | 12 | Stored sweeps on either side of an action change |
| Ordinary | 8 | Stored sweeps, quiet and busy, scheduled and woken |
| Edited: calm and rising | 5 | A stored input with its scores and board made calm and up |
| Edited: calm and mixed | 5 | The same, with no clear direction |
| Edited: calm and falling | 5 | The same, down |
| Edited: missing data | 5 | A stored input with scores or board removed |

- Edited cases are labelled as such everywhere, and drop `your_previous_read`,
  which would otherwise tell the agent to repeat `extreme`.
- Each edited case lists the actions the prompt allows for it (for example,
  calm and rising: `consider_entry` or `wait`). The operator confirms these
  before the first run.
- Stored cases keep `your_previous_read`. Both agents see it, so the comparison
  is fair, but it pulls both toward the old answer and can hide a difference.
- The repo holds sweep ids, edits and an input hash, not the inputs.

## Comparing

Each agent answers every case twice. Labels are the action and risk level.

| Result | Meaning | Review |
|---|---|---|
| Same | All four answers agree | No |
| **Changed** | Each agent agrees with itself, and they differ | Yes |
| **Unsteady** | An agent disagrees with itself | Listed apart, per agent |
| **Not allowed** | An edited case answered outside its allowed actions | Yes, first |
| **Failed** | No usable answer | Yes, first |

Changed cases are ordered: action first, then risk by two or more levels, then
by one. Horizon changes are counted, not sent for review. Wording is shown
beside a changed case and never compared.

Two runs show unsteadiness only roughly: an agent that flips one time in ten
will usually look steady. A close result is rerun, not read as proof.

## Reviewing

A report file per comparison: the counts, then one entry per case to review,
with what the agent read, both answers and both sets of reasons. The operator
marks each `better`, `worse` or `no difference`. Marks are kept in the repo by
case, so they become graded examples for later evals.

**Consistent is not correct.** A version that fixes a mistake shows up as
changed. That is why changes are reviewed, not failed. Whether sweeps predict
anything stays with the track record on `/watch`.

## Cost

Measured on the last 100 sweeps: Opus 5.5 averaged $0.079 a call, Opus 5.6
$0.072 (only 4 calls), Haiku 5.5 $0.002.

| Run | Calls | Expected on Opus | Hard cap |
|---|---|---|---|
| Pilot, 10 cases | 40 | about $3 | $5 |
| Full, 40 cases | 160 | about $12 | $20 |

A call starts only if its own worst case still fits under the cap, as
`idea_replay` does. The eval's spend is separate from the sweep's daily cap.

## Building it

- A binary in `agent-runner`, `sweep_eval`, modelled on `idea_replay`: reads
  the database in a read-only session, calls the sweep's own `render` and
  `parse`, and reports nothing to core-api. Every LLM call stays in
  `agent-runner`.
- Run on the paper host by a `paper-run` scenario in the agent-runner image,
  with a candidate prompt directory or model named in the scenario.
- Tests: the four-answer comparison, the cap, that an edit changes only what it
  names, and that a stored input renders exactly as the live worker renders it.

## Order of work

1. `sweep_eval`, the case file and the comparison.
2. Pilot: Opus 5.5 against 5.6, 10 cases (5 stored, 5 edited), cap $5. It answers
   whether the agent is steady and whether it reacts to its input at all.
3. The full Opus 5.5 against 5.6 comparison, cap $20.

If the pilot shows the agent repeating one answer whatever it reads, stop: the
prompt needs fixing before versions of it are worth comparing.

## Not in the first version

The idea committee and other agents, a model as judge, a review page in the UI,
running automatically on a prompt change, and any claim about profit.

## For the operator to decide

1. The caps: $5 for the pilot, $20 for a full run.
2. The allowed actions for the edited cases, once drafted.
