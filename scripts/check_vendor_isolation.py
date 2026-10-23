#!/usr/bin/env python3
"""Fail if a crate that must never reach a broker or vendor links one (BACKLOG F-16).

Principle 2 (one order path) and the "Do not call vendor APIs from bots,
agents, or web" rule are held up by the DEPENDENCY GRAPH, not the network: no
NetworkPolicy exists in deploy/. `bot-runtime`, `agent-runner`, `web-ui`,
`mcp-server`, `strategy-controller`, `gateway` and `telegram-bot` cannot place an order or call
a vendor because they do not link a client that can. One added dependency would
silently remove that property, and nothing failed when it did. This is the test
that fails.

It also enforces "call any LLM from nowhere except agent-runner": only
`agent-runner` may link the `llm` crate.

Each consumer's tree is resolved ON ITS OWN (`cargo tree -p <pkg>`), the way the
image build compiles it (`cargo build -p "$SERVICE"`). A workspace-wide resolve
(`cargo metadata`, `cargo tree --workspace`) unifies features across every
member, so a vendor feature turned on by feed-handlers would appear in
agent-runner's tree too. That is exactly how this rule was found broken: until
2026-10-03 `marketdata` linked `alpaca-rs-client` unconditionally, so the
backtester -- and through it agent-runner -- carried a broker client to use
three decimal helpers. `marketdata`'s Alpaca normalizer is now behind its
`alpaca` feature.

Normal and build dependencies count; dev-dependencies do not (they are never in
a shipped binary). A build/validation script, not a service -- the same
standing as scripts/validate_contracts.py.
"""
import subprocess
import sys

# Crates that hold a broker or market-data vendor client, or wrap one.
VENDOR_CRATES = frozenset({
    "alpaca-rs-client",
    "massive-rs",
    "finnhub-client-rs",
    "fred-client-rs",
    "context-sources",
    "plaid-client-rs",
})

# The Plaid client may be linked by bank-sync alone (DECISIONS 18): bank
# credentials and balances live in that one process. Not even core-api links
# it; core-api only forwards to bank-sync.
PLAID_CRATE = "plaid-client-rs"
PLAID_ALLOWED = frozenset({"bank-sync"})

# Workspace crates that must never link any of the above.
NO_VENDOR = (
    "bot-runtime",
    "agent-runner",
    "web-ui",
    "mcp-server",
    "strategy-controller",
    "gateway",
    # The operator's phone (DECISIONS 25): it reads core-api and talks to
    # Telegram, and must never be able to reach the broker on its own.
    "telegram-bot",
)

# The `llm` crate may be linked by agent-runner alone (CLAUDE.md "Do not").
LLM_CRATE = "llm"
LLM_ALLOWED = frozenset({"agent-runner", LLM_CRATE})


def tree(package: str) -> set:
    """Every package name in `package`'s normal+build dependency tree."""
    out = subprocess.run(
        ["cargo", "tree", "--locked", "-p", package, "-e", "normal,build",
         "--prefix", "none", "--format", "{p}"],
        check=True, capture_output=True, text=True,
    ).stdout
    names = set()
    for line in out.splitlines():
        line = line.strip()
        if line:
            names.add(line.split()[0])
    names.discard(package)
    return names


def workspace_members() -> list:
    import json
    out = subprocess.run(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
        check=True, capture_output=True, text=True,
    ).stdout
    return sorted(p["name"] for p in json.loads(out)["packages"])


def violations(trees: dict) -> list:
    """Pure: given {package: set(dependency names)}, the list of failures."""
    failures = []
    for pkg in NO_VENDOR:
        if pkg not in trees:
            failures.append(f"{pkg}: not in the workspace (update NO_VENDOR if it was renamed)")
            continue
        hit = sorted(trees[pkg] & VENDOR_CRATES)
        if hit:
            failures.append(f"{pkg} links {', '.join(hit)} (must never reach a broker or vendor)")
    for pkg, deps in sorted(trees.items()):
        if pkg not in LLM_ALLOWED and LLM_CRATE in deps:
            failures.append(f"{pkg} links {LLM_CRATE} (only agent-runner may call an LLM)")
        if pkg not in PLAID_ALLOWED and PLAID_CRATE in deps:
            failures.append(f"{pkg} links {PLAID_CRATE} (only bank-sync may reach Plaid)")
    return failures


def main() -> int:
    trees = {pkg: tree(pkg) for pkg in workspace_members()}
    failures = violations(trees)
    if failures:
        print("vendor isolation check failed:")
        for f in failures:
            print("  - " + f)
        print("Find the path with: cargo tree -p <pkg> -e normal,build -i <crate>")
        return 1
    print(f"no vendor client in {', '.join(NO_VENDOR)}; llm linked only by agent-runner; "
          "plaid-client-rs only by bank-sync")
    return 0


if __name__ == "__main__":
    sys.exit(main())
