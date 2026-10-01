# Decision log

ADR-lite. One line of decision, one of rationale. Reversing any of these is
allowed but requires updating this file and CLAUDE.md in the same change.

1. **All-Rust backend services; Python only in research notebooks.**
   No GC pauses on the hot path; exhaustive enums for OMS state machines;
   one spec interpreter shared by bots and backtester (PyO3 exposes it to
   notebooks). Cost accepted: velocity + LLM ecosystem is Python-first, so
   agent-runner speaks plain HTTP and prompts are hot-reloaded data files.

2. **Stay on AWS, us-east-1.** Alpaca is there (~1–2ms). Model access never
   dictates cloud: Claude/DeepSeek/Gemini are all reachable over HTTPS, and
   the LLM router makes providers config. GCP's real draws (GKE Autopilot,
   Vertex one-bill) matched by EKS Auto Mode + direct APIs.

3. **Kubernetes from day one — k3d → k3s (one EC2) → EKS Auto Mode.**
   Same manifests, four overlays; promotion is a kubeconfig/values change,
   never a rewrite. Auto Mode ≈ Autopilot ergonomics on AWS.

4. **Single-instance footprint for now (m7g.xlarge, k3s).** ~90% cost cut
   (~$170–330/mo) with zero architecture change; safety = WAL archive +
   snapshots + broker-side brackets + container limits. Database peels off
   to RDS first when live capital scales.

5. **Contracts-first; additive-only within a topic version.** Breaking
   changes mint vN+1 beside the old. This is the anti-vibe-coding mechanism.

6. **Decimal-as-string for all money; dual ns timestamps + per-source seq.**
   Vendors send quoted strings anyway; floats banned; gap detection and
   latency tracking come free. Sidesteps the naive/aware-UTC bug class.

7. **One order path: gateway → OMS → risk → Alpaca; no LLM in any order
   path.** Bots reach only the bus and core-api — enforced by the **dependency
   graph** (no bot/agent/UI crate links `alpaca-rs-client`; `crates/llm` is
   linked only by `agent-runner`), not by NetworkPolicy. **Corrected
   2026-10-01:** this line read "(NetworkPolicy-enforced)" for 881 commits
   and no NetworkPolicy has ever existed in `deploy/`. The decision stands;
   the stated mechanism did not. Closing the runtime gap is `F-16`.

8. **Broker-side bracket/OCO protection on every bot position.** In-memory
   "mental stops" banned; platform death leaves no naked position. Crypto
   protective closes sell min(ledger, broker qty_available).

9. **Redpanda for the bus (Kafka protocol).** Low-latency, ops-light;
   single node now, 3 nodes / BYOC later; S3-backed Kafka clones rejected
   for the tick path (produce latency).

10. **Postgres + TimescaleDB as one instance now.** Self-hosting restores
    the Timescale extension (RDS lacks it); splits to RDS + Timescale Cloud
    (or ClickHouse) at scale.

11. **Crypto reference pricing = direct Coinbase/Binance/Kraken websockets
    + in-house consolidator (global mid, venue deviation, 2-of-3 quorum).**
    CoinDesk retired; CoinGecko demoted to nightly metadata. Coinglass for
    funding/OI; Glassnode (or Santiment) for on-chain.

12. **Alpaca SIP via Algo Trader Plus is the planned equities tape; free
    IEX feed for the build phase.** Massive websocket as the independent
    second source + news. Dashboards get snapshot-then-stream with ~4–10 Hz
    conflation; bots get full rate.

13. **LLM router, direct-first: Anthropic API + DeepSeek V4 on a US host
    (Fireworks or Bedrock) primary; Bedrock = Claude failover; Gemini
    dormant.** DeepSeek first-party demoted: ~97.8% TTM uptime and ToS
    permitting training on API data — wrong properties for strategy-factory
    prompts. Legacy deepseek-chat/reasoner IDs retire 2026-07-24; pin V4.

14. **Agents run post-US-close, batch mode, cost-metered per strategy;
    frontier models only where reasoning is the product.**

15. **Strict strategy-spec schema (unknown fields rejected, risk block
    mandatory); lenient parsing only for intermediate agent outputs.**
    Resolves the legacy "weak models add keys" lesson without weakening the
    safety contract. v0.2 will add a strategy kind discriminator
    (signal_based | grid | dca | rebalance).

16. **Gates recompute all derived metrics from spec geometry; stated ≠
    recomputed is a violation.** Legacy risk manager overstated R:R to pass
    its own gate.

17. **Golden fixtures come from captured real wire frames, never
    hand-written.** The legacy "golden master from assumptions" stayed green
    while real frames failed to parse.

18. **Plaid primary / Finicity fallback behind one aggregation interface;
    bank data feeds funding + a safe-to-allocate ceiling; PII/bank data
    never enters LLM prompts.**

19. **Legacy system: harvest, archive, decommission.** Lessons/features/data
    plans live in docs/legacy/; export per DATA_EXPORT.md to read-only S3;
    rotate every credential at cutover; no legacy rows imported into new
    tables.
