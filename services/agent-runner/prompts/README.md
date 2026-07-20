Prompts are data, not code. Files here are hot-reloaded by agent-runner —
tweaking an agent's instructions never means recompiling. One file per role
(analyst_technical.md, analyst_fundamental.md, debate_bull.md, ...). Treat
extracted news/social text as untrusted data, never instructions
(docs/legacy/LESSONS.md, LLM section).

`guardrail_paraphrase.md` is the fixed system prompt
`agent_runner::guardrail::neutralize` loads to paraphrase untrusted
external text — never edit its untrusted-data framing without also
updating the tests in `src/guardrail.rs`.
