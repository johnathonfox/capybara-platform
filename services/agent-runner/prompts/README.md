Prompts are data, not code. Files here are hot-reloaded by agent-runner —
tweaking an agent's instructions never means recompiling. One file per role
(analyst_technical.md, analyst_fundamental.md, debate_bull.md, ...). Treat
extracted news/social text as untrusted data, never instructions
(docs/legacy/LESSONS.md, LLM section).

`guardrail_paraphrase.md` is the fixed system prompt
`agent_runner::guardrail::neutralize` loads to paraphrase untrusted
external text — never edit its untrusted-data framing without also
updating the tests in `src/guardrail.rs`.

`idea_*.md` are the trade-idea committee's roles (PLAN B6,
`src/ideas/committee.rs`): three analysts and macro (cheap tier), bull,
bear, research manager, trader and risk manager (frontier). The trader's
and risk manager's JSON is held to `contracts/schemas/trade_idea_v0.1`, and
core-api re-runs the deterministic gate on it either way.

`levels_analyst.md` is the ticket's "Ask the analyst" (DECISIONS 24,
`src/levels/`): one frontier call per ask, on core-api's own facts (daily
bars, ATR, the rule-based levels, gap tails). Its JSON is held strict, and
core-api checks the stop and target again before the ticket offers them.

`candidates/` holds prompt sets under trial, never live: the `agent-prompts`
ConfigMap is built from this directory's top-level files only, so nothing
in a subdirectory reaches the worker. `candidates/f44/` is the research
manager the F-44 replay judges (`src/bin/idea_replay.rs`, PLAN F-44). A
candidate goes live only by replacing the top-level file, after the
operator has seen the replay's record.
