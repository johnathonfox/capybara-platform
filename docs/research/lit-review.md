# Crypto Trading Analyst — Literature Review

Index of foundational research for the crypto analyst project. Top three are
mandatory deep reads; four through seven are high-value skims; the remainder
are reference material to pull when a specific question lands on them.

## Reading order

1. **CryptoTrade** — closest prior art; sets the architectural baseline
2. **Look-Ahead-Bench** — read *before* writing any backtest code
3. **Meta-RL-Crypto** — for the reward decomposition
4. **Trading-R1** — TradingAgents lineage, post-2412.20138
5. **TradingAgents v0.2.0** — current state of the upstream codebase
6. **When Agents Trade** — cross-cutting findings about architecture vs LLM choice
7. **Explainable Zero-Shot Bitcoin Trading** — role-specific multi-agent + sentiment ablation
8. and below — reference material

## Index

| # | Title | Type | Why it matters | Where to get it |
|---|---|---|---|---|
| 1 | CryptoTrade | Paper + Repo | Closest prior art — reflective LLM agent for crypto, fuses on-chain + off-chain | [arxiv 2407.09546](https://arxiv.org/abs/2407.09546) · [github](https://github.com/Xtra-Computing/CryptoTrade) |
| 2 | Look-Ahead-Bench | Paper | Avoiding look-ahead bias in point-in-time LLM finance backtests | [arxiv 2601.13770](https://arxiv.org/abs/2601.13770) |
| 3 | Meta-RL-Crypto | Paper | Multi-objective reward design (profitability, risk, liquidity, sentiment) | [arxiv 2509.09751](https://arxiv.org/abs/2509.09751) |
| 4 | Trading-R1 | Paper | TradingAgents successor; RL + reasoning | [arxiv 2509.11420](https://arxiv.org/abs/2509.11420) |
| 5 | TradingAgents v0.2.0 | Repo | Current codebase — multi-provider LLM support, architectural improvements | [github](https://github.com/TauricResearch/TradingAgents) |
| 6 | When Agents Trade | Paper | Live multi-market benchmark; finding that agent architecture > LLM choice | [arxiv 2510.11695](https://arxiv.org/abs/2510.11695) |
| 7 | Explainable Zero-Shot BTC Trading | Paper | Role-specific multi-agent for crypto; "Reddit > news sentiment" empirical result | [sciencedirect](https://www.sciencedirect.com/science/article/abs/pii/S0306457325004078) |
| 8 | LLM Multi-Agent Crypto Portfolio Management | Paper | Portfolio-management framing of the same problem space | [arxiv 2501.00826](https://arxiv.org/abs/2501.00826) |
| 9 | QuantAgent | Paper | Price-only contrarian baseline; useful counter to signal-rich approaches | [arxiv 2509.09995](https://arxiv.org/abs/2509.09995) |
| 10 | LLMs for Nowcasting Crypto | Paper | Benchmarks 5 LLMs across 12 crypto assets at minute resolution | [mdpi](https://www.mdpi.com/2674-1032/4/4/53) |
| 11 | From Hypotheses to Factors | Paper | LLM-driven factor discovery via symbolic regression | [arxiv 2604.26747](https://arxiv.org/abs/2604.26747) |
| 12 | CryptoPanda | Article + Repo | Applied lessons; negative result on paid signal feeds | [medium](https://medium.com/@sean.j.moran/i-used-gpt4o-to-analyse-the-cryptocurrency-market-these-are-my-lessons-learnt-1429d0d9eea0) |

## Cross-cutting takeaways

These are the patterns that recur across the corpus — useful as priors when
making architectural decisions, not as ground truth.

- **On-chain + off-chain fusion is the dominant pattern.** Nearly every
  serious crypto-specific paper does both. Pure price-only is the contrarian
  position (QuantAgent), and the empirical case for it is weaker than its
  proponents claim.
- **Reddit/CT sentiment beats news sentiment for short-horizon crypto
  returns.** Multiple papers confirm; mainstream financial news is mostly
  lag. Reflect this in source weighting.
- **Look-ahead bias is the silent killer.** Several papers in the space have
  sloppy backtests; Look-Ahead-Bench exists because of how widespread the
  problem is. Bake point-in-time discipline into the data layer from day one.
- **Architecture matters more than LLM choice** at current capability
  levels. Reinforces the hybrid model strategy: high-stakes calls to a
  frontier model, mechanical work local. The agent structure does most of
  the work.

## Conventions

Per-paper annotations live alongside this file as `{number}-{slug}.md`
(e.g. `01-cryptotrade.md`, `02-look-ahead-bench.md`). Each annotation
should cover:

- **Core thesis** — one paragraph
- **What to steal** — patterns, code, reward designs, prompts worth porting
- **What to skip** — sections that don't apply or didn't hold up
- **Applicability to Capybara** — concrete connection points to our architecture
- **Open questions** — things this paper raised that we haven't resolved

Keep the priority numbering in the index table stable. New sources append
to the end with the next number; if a source is promoted to a higher
priority, add a `was: #N` note rather than renumbering.
