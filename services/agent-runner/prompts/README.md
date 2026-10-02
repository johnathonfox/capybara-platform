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
