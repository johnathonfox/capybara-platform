"""Regenerate v1_signals_nvda.json: v1's mechanical screener run on the
captured NVDA daily bars, for every window length 55..80.

    python3 gen_v1_signals.py /path/to/capybara-dashboard > v1_signals_nvda.json

Build tooling only (CLAUDE.md allows Python for scripts, never services). The
output is v1's own floats; tests/parity.rs compares the Decimal port to it.
"""
import json, os, sys, types

dash = sys.argv[1]
stub = types.ModuleType("app.services.massive_client")
class Bar:
    def __init__(self, **k): self.__dict__.update(k)
stub.Bar = Bar
stub.MarketSnapshot = object
for name in ("app", "app.services"):
    sys.modules[name] = types.ModuleType(name)
sys.modules["app.services.massive_client"] = stub
ns = {}
src = open(os.path.join(dash, "app/services/mechanical_screener.py")).read()
exec(compile(src, "mechanical_screener.py", "exec"), ns)

here = os.path.dirname(os.path.abspath(__file__))
fixture = os.path.join(here, "../../../../crates/context-sources/tests/fixtures/alpaca/bars_1d_nvda.json")
raw = json.load(open(fixture))["bars"]
bars = [Bar(open=b["o"], high=b["h"], low=b["l"], close=b["c"], volume=b["v"]) for b in reversed(raw)]
def run(bars, n):
    s = ns["compute_signals"](bars[:n], symbol="X").__dict__
    s.pop("symbol")
    s["bars"] = n
    sig = ns["SignalSet"](symbol="X", **{k: v for k, v in s.items() if k != "bars"})
    s["composite_at_change_0"] = ns["composite_score"](sig, types.SimpleNamespace(change_pct=0.0))
    return s

# A synthetic series that trips the states NVDA never did: a slow decline,
# then a sharp rally on a volume spike (golden cross, breakout, RSI > 70,
# price above the upper band). Inputs are written out so Rust replays them.
synth = []
for i in range(60):
    if i < 55:
        c = 20.0 - i * 0.1
        v = 1_000_000.0
    else:
        c = 14.5 + (i - 54) * 6.0
        v = 1_000_000.0 if i < 59 else 5_000_000.0
    synth.append(dict(open=c - 0.2, high=c + 0.1, low=c - 0.3, close=c, volume=v))
synth_bars = [Bar(**b) for b in synth]

out = {"nvda": [run(bars, n) for n in range(55, len(bars) + 1)],
       "synthetic": {"bars": synth, "signals": run(synth_bars, len(synth_bars))}}
json.dump(out, sys.stdout, indent=1)
print()
