#!/usr/bin/env python3
"""Every deployment overlay must judge strategies by the SAME promotion gate (#96).

The strict gate settings (3-year lookback, per-asset friction, min_trades) used
to live only in the `local` overlay. devbox and livebox -- the host meant to
become real-money -- fell back to the code defaults: a 30-day, frictionless,
single-trade backtest, the configuration every pre-2026-08-18 verdict was voided
for. Policy belongs in `base`; an environment may differ in WHERE it runs, never
in how strict the gate is.

Also requires the trade-idea worker flags (MUST_EQUAL) to render false in
every overlay (PLAN B10).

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
# PLAN B10: keys that must render exactly this value in EVERY overlay. The
# trade-idea workers are armed per session with `kubectl set env`, never by a
# values file (docs/runbooks/trade-ideas.md).
MUST_EQUAL = {
    "IDEA_SCOUT_ENABLED": "false",
    "IDEA_WORKER_ENABLED": "false",
}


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
    for key, want in MUST_EQUAL.items():
        wrong = {o: configs[o].get(key) for o in OVERLAYS if configs[o].get(key) != want}
        if wrong:
            failures.append(f"{key}: must render {want!r} in every overlay, got {wrong}")
    if failures:
        print("overlay policy check failed:")
        for f in failures:
            print("  - " + f)
        return 1
    print(f"promotion gate policy identical and idea workers disarmed across {', '.join(OVERLAYS)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
