#!/usr/bin/env python3
"""Every deployment overlay must judge strategies by the SAME promotion gate (#96).

The strict gate settings (3-year lookback, per-asset friction, min_trades) used
to live only in the `local` overlay. devbox and livebox -- the host meant to
become real-money -- fell back to the code defaults: a 30-day, frictionless,
single-trade backtest, the configuration every pre-2026-08-18 verdict was voided
for. Policy belongs in `base`; an environment may differ in WHERE it runs, never
in how strict the gate is.

Also requires the trade-idea worker flags and BANK_SYNC_ENABLED (MUST_EQUAL)
to render false in every overlay but devbox (PLAN B10, DECISIONS 18).

And DATA_SOURCE (BACKLOG F-15): every overlay declares one of the five labels
feed-handlers accepts (it refuses to boot on anything else), and at most one
overlay holds each live label. An Alpaca account allows two market-data
sockets and refuses a third silently, so only one environment per account may
be live; feed-handlers opens no Alpaca market-data socket under any other
label. The public crypto venues are CRYPTO_VENUES's alone, so an overlay whose
DATA_SOURCE is `none` (no market data at all) must leave CRYPTO_VENUES unset.

Renders each overlay with `kubectl kustomize` and requires every policy key to
be present with one identical value everywhere. A build/validation script, not a
service -- the same standing as scripts/validate_contracts.py.
"""
import pathlib
import subprocess
import sys

import yaml

ROOT = pathlib.Path(__file__).resolve().parent.parent
OVERLAYS = ["local", "ci", "devbox", "livebox", "prod"]
POLICY_KEYS = [
    "PROMOTION_BACKTEST_LOOKBACK_NS",
    "PROMOTION_BACKTEST_FEE_BPS",
    "PROMOTION_BACKTEST_SLIPPAGE_BPS",
    "PROMOTION_BACKTEST_EQUITY_FEE_BPS",
    "PROMOTION_BACKTEST_EQUITY_SLIPPAGE_BPS",
    "PROMOTION_MIN_TRADES",
    "PROMOTION_BACKTEST_BUDGET_MS",
]
# PLAN B10: keys that must render exactly this value in every overlay except
# the listed ones. The trade-idea workers run automatically on the paper host
# (devbox, operator decision 2026-10-03) and nowhere else: never on livebox
# (the future real-money host), prod, ci or local by a values-file edit.
MUST_EQUAL = {
    "IDEA_SCOUT_ENABLED": ("false", {"devbox"}),
    "IDEA_WORKER_ENABLED": ("false", {"devbox"}),
    # DECISIONS 18: bank-sync holds real bank credentials; only the paper
    # host runs it (operator decision 2026-10-04).
    "BANK_SYNC_ENABLED": ("false", {"devbox"}),
    # DECISIONS 22: the brief worker spends LLM money on the operator's
    # strategy briefs; only the paper host runs it (operator decision
    # 2026-10-09).
    "BRIEF_WORKER_ENABLED": ("false", {"devbox"}),
}
# Wherever the brief worker is armed, these must be set: it registers specs
# (so registry submission must be armed too, or every run spends for
# nothing), and its caps are only as honest as its prices (a missing price
# falls back to the shared LLM_* one, and a zero one is refused at start).
BRIEF_ARMED_NEEDS = [
    "AGENT_SUBMIT_ENABLED",
    "BRIEF_RUN_CAP_USD",
    "BRIEF_DAILY_COST_CAP_USD",
    "BRIEF_LLM_PROVIDER",
    "BRIEF_LLM_PRICE_FRONTIER_IN_PER_1K",
    "BRIEF_LLM_PRICE_FRONTIER_OUT_PER_1K",
    "BRIEF_LLM_PRICE_CHEAP_IN_PER_1K",
    "BRIEF_LLM_PRICE_CHEAP_OUT_PER_1K",
]

# F-15: the labels feed-handlers' `DataSource::parse` accepts, and the ones
# that open Alpaca market-data sockets.
DATA_SOURCES = {"live", "live_paper", "replay", "golden_replay", "none"}
LIVE_DATA_SOURCES = {"live", "live_paper"}


def data_source_failures(configs: dict) -> list:
    """F-15: DATA_SOURCE is valid in every overlay, each live label is held
    by at most one (one live environment per account), and `none` sets no
    CRYPTO_VENUES (DATA_SOURCE does not gate the public venues)."""
    failures = []
    holders = {}
    for o, c in configs.items():
        ds = c.get("DATA_SOURCE")
        if ds not in DATA_SOURCES:
            failures.append(
                f"{o}: DATA_SOURCE={ds!r} is not one of {sorted(DATA_SOURCES)} "
                "(feed-handlers refuses to boot)")
        elif ds in LIVE_DATA_SOURCES:
            holders.setdefault(ds, []).append(o)
        elif ds == "none" and c.get("CRYPTO_VENUES", "").strip():
            failures.append(
                f"{o}: DATA_SOURCE=none but CRYPTO_VENUES={c['CRYPTO_VENUES']!r}: "
                "`none` means no market data, and DATA_SOURCE does not gate the "
                "public crypto venues")
    for ds, overlays in sorted(holders.items()):
        if len(overlays) > 1:
            failures.append(
                f"DATA_SOURCE={ds} in {', '.join(sorted(overlays))}: only one environment "
                "per account may hold the live market-data socket (BACKLOG F-15)")
    return failures


def trading_config(overlay: str) -> dict:
    out = subprocess.run(
        ["kubectl", "kustomize", str(ROOT / "deploy/k8s/overlays" / overlay)],
        check=True, capture_output=True, text=True,
    ).stdout
    for doc in yaml.safe_load_all(out):
        if doc and doc.get("kind") == "ConfigMap" and doc["metadata"]["name"].startswith("trading-config"):
            return doc.get("data") or {}
    raise SystemExit(f"{overlay}: no trading-config ConfigMap rendered")


def main() -> int:
    configs = {o: trading_config(o) for o in OVERLAYS}
    failures = []
    for key in POLICY_KEYS:
        values = {o: configs[o].get(key) for o in OVERLAYS}
        missing = [o for o, v in values.items() if v is None]
        if missing:
            failures.append(f"{key}: missing in {', '.join(missing)} (falls back to the lenient code default)")
        elif len(set(values.values())) != 1:
            failures.append(f"{key}: differs across overlays: {values}")
    for key, (want, exempt) in MUST_EQUAL.items():
        wrong = {o: configs[o].get(key) for o in OVERLAYS
                 if o not in exempt and configs[o].get(key) != want}
        if wrong:
            failures.append(f"{key}: must render {want!r} outside {sorted(exempt)}, got {wrong}")
    failures.extend(data_source_failures(configs))
    for o in OVERLAYS:
        c = configs[o]
        if c.get("BRIEF_WORKER_ENABLED") != "true":
            continue
        unset = [k for k in BRIEF_ARMED_NEEDS if not c.get(k)]
        if unset:
            failures.append(f"{o}: BRIEF_WORKER_ENABLED=true needs {', '.join(unset)}")
        if c.get("AGENT_SUBMIT_ENABLED") not in (None, "true"):
            failures.append(f"{o}: BRIEF_WORKER_ENABLED=true needs AGENT_SUBMIT_ENABLED=true")
    if failures:
        print("overlay policy check failed:")
        for f in failures:
            print("  - " + f)
        return 1
    print(f"promotion gate policy identical across {', '.join(OVERLAYS)}; idea and brief workers off outside devbox; "
          "DATA_SOURCE valid everywhere, each live label held once")
    return 0


if __name__ == "__main__":
    sys.exit(main())
