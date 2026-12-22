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

And the overnight-gap statistics (BACKLOG F-21a): every overlay that arms
order submission must run the `gap-stats` CronJob, which base keeps
suspended. Without it every equity's statistic is missing and the gap gate
allows bot entries unchecked. `local`, the operator's laptop, is exempt.

And the followed equities' history loader (DECISIONS 23, #257): the
`history-loader` CronJob calls Alpaca with the host's keys every 10 minutes
whenever an equity is followed, so it runs only where an overlay below names
it (devbox today). livebox, the host meant to become real-money, never runs it
until a decision says so.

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
    # DECISIONS 23: bots may open followed equities on the paper host only;
    # never livebox, the future real-money host, by a values-file edit.
    "BOT_FOLLOWED_EQUITIES": ("false", {"devbox"}),
    # DECISIONS 25: the operator's phone (telegram-bot) runs on the paper
    # host only until a decision says otherwise, and no overlay may take an
    # action from it until slice 2 ships (then devbox alone, by decision).
    "TELEGRAM_ENABLED": ("false", {"devbox"}),
    "TELEGRAM_ACTIONS_ENABLED": ("false", set()),
    # DECISIONS 20: an operator may open a stock outside instruments.yaml on
    # the paper host only (operator decision 2026-10-19).
    "SUBMIT_DYNAMIC_EQUITIES": ("false", {"devbox"}),
    # DECISIONS 24: "Ask the analyst" spends LLM money on the operator's
    # asks; only the paper host takes them (core-api) or answers them
    # (agent-runner) (operator decision 2026-10-19).
    "LEVELS_ANALYST_ENABLED": ("false", {"devbox"}),
    "LEVELS_WORKER_ENABLED": ("false", {"devbox"}),
    # DECISIONS 44: the index watch (phase 1 of the SOXL desk's 24-hour
    # monitoring) runs on the paper host only (operator decision
    # 2026-11-29): index-watch polls vendors, and core-api's triage queue
    # leads to LLM spend.
    "INDEX_WATCH_ENABLED": ("false", {"devbox"}),
    "WATCH_TRIAGE_ENABLED": ("false", {"devbox"}),
    "TRIAGE_WORKER_ENABLED": ("false", {"devbox"}),
    # DECISIONS 45: the desk's recommendations on the watch, paper host only.
    "WATCH_DESK_ENABLED": ("false", {"devbox"}),
    # DECISIONS 45 (W5): the 30-minute sweep, paper host only.
    "WATCH_SWEEP_ENABLED": ("false", {"devbox"}),
    "SWEEP_WORKER_ENABLED": ("false", {"devbox"}),
    # The funds' flows (DECISIONS 45 amendment): FINRA fetch, paper host only.
    "WATCH_SHORT_VOLUME_ENABLED": ("false", {"devbox"}),
    "WATCH_EARNINGS_ENABLED": ("false", {"devbox"}),
    # DECISIONS 45 (W6): the daily brief, paper host only.
    "WATCH_MORNING_ENABLED": ("false", {"devbox"}),
    "MORNING_WORKER_ENABLED": ("false", {"devbox"}),
    # W3: the frontier take on a page, paper host only.
    "WATCH_REVIEW_ENABLED": ("false", {"devbox"}),
    "REVIEW_WORKER_ENABLED": ("false", {"devbox"}),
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

# Wherever the levels worker is armed, its caps and prices must be set (a
# missing price falls back to the shared LLM_* one, and the per-ask cap is
# only as honest as the prices it reserves at).
LEVELS_ARMED_NEEDS = [
    "LEVELS_RUN_CAP_USD",
    "LEVELS_ANALYST_DAILY_COST_CAP_USD",
    "LEVELS_LLM_PROVIDER",
    "LEVELS_LLM_PRICE_FRONTIER_IN_PER_1K",
    "LEVELS_LLM_PRICE_FRONTIER_OUT_PER_1K",
]


def levels_failures(configs):
    """The analyst is armed on both sides or neither: core-api taking asks
    nobody answers leaves the operator waiting on an expiry, and a worker
    with nothing to claim polls for nothing. Armed, it needs its caps."""
    failures = []
    for o in OVERLAYS:
        c = configs[o]
        takes = c.get("LEVELS_ANALYST_ENABLED") == "true"
        answers = c.get("LEVELS_WORKER_ENABLED") == "true"
        if takes != answers:
            failures.append(
                f"{o}: LEVELS_ANALYST_ENABLED and LEVELS_WORKER_ENABLED must be armed together"
            )
        if answers:
            unset = [k for k in LEVELS_ARMED_NEEDS if not c.get(k)]
            if unset:
                failures.append(f"{o}: LEVELS_WORKER_ENABLED=true needs {', '.join(unset)}")
    return failures


# Wherever the triage worker is armed, its cap and prices must be set: it
# runs on the cheap tier, so the cheap prices are what its cap reserves at.
TRIAGE_ARMED_NEEDS = [
    "TRIAGE_RUN_CAP_USD",
    "WATCH_TRIAGE_DAILY_COST_CAP_USD",
    "TRIAGE_LLM_PROVIDER",
    "TRIAGE_LLM_PRICE_CHEAP_IN_PER_1K",
    "TRIAGE_LLM_PRICE_CHEAP_OUT_PER_1K",
]


def triage_failures(configs):
    """DECISIONS 44: core-api queues news for triage and agent-runner
    labels it, both or neither (a queue nobody drains, or a worker with
    nothing to claim). Armed, the worker needs its cap and prices."""
    failures = []
    for o in OVERLAYS:
        c = configs[o]
        queues = c.get("WATCH_TRIAGE_ENABLED") == "true"
        labels = c.get("TRIAGE_WORKER_ENABLED") == "true"
        if queues != labels:
            failures.append(
                f"{o}: WATCH_TRIAGE_ENABLED and TRIAGE_WORKER_ENABLED must be armed together"
            )
        if labels:
            unset = [k for k in TRIAGE_ARMED_NEEDS if not c.get(k)]
            if unset:
                failures.append(f"{o}: TRIAGE_WORKER_ENABLED=true needs {', '.join(unset)}")
    return failures


# Wherever the sweep worker is armed, both tiers' caps and prices must be
# set: a page wakes it on the frontier tier.
SWEEP_ARMED_NEEDS = [
    "SWEEP_RUN_CAP_CHEAP_USD",
    "SWEEP_RUN_CAP_FRONTIER_USD",
    "WATCH_SWEEP_DAILY_COST_CAP_USD",
    "WATCH_TRIAGE_DAILY_COST_CAP_USD",
    "SWEEP_LLM_PROVIDER",
    "SWEEP_LLM_PRICE_CHEAP_IN_PER_1K",
    "SWEEP_LLM_PRICE_CHEAP_OUT_PER_1K",
    "SWEEP_LLM_PRICE_FRONTIER_IN_PER_1K",
    "SWEEP_LLM_PRICE_FRONTIER_OUT_PER_1K",
]


def sweep_failures(configs):
    """DECISIONS 45 (W5): core-api schedules sweeps and agent-runner runs
    them, both or neither; the sweep reads the desk's scores, so the desk
    must be armed too. Armed, the worker needs both tiers' caps and prices."""
    failures = []
    for o in OVERLAYS:
        c = configs[o]
        schedules = c.get("WATCH_SWEEP_ENABLED") == "true"
        runs = c.get("SWEEP_WORKER_ENABLED") == "true"
        if schedules != runs:
            failures.append(
                f"{o}: WATCH_SWEEP_ENABLED and SWEEP_WORKER_ENABLED must be armed together"
            )
        if schedules and c.get("WATCH_DESK_ENABLED") != "true":
            failures.append(f"{o}: WATCH_SWEEP_ENABLED=true needs WATCH_DESK_ENABLED=true")
        if runs:
            unset = [k for k in SWEEP_ARMED_NEEDS if not c.get(k)]
            if unset:
                failures.append(f"{o}: SWEEP_WORKER_ENABLED=true needs {', '.join(unset)}")
    return failures


# Wherever the morning worker is armed, its cap and frontier prices must be
# set: it writes on the frontier tier.
MORNING_ARMED_NEEDS = [
    "MORNING_RUN_CAP_USD",
    "WATCH_TRIAGE_DAILY_COST_CAP_USD",
    "MORNING_LLM_PROVIDER",
    "MORNING_LLM_PRICE_FRONTIER_IN_PER_1K",
    "MORNING_LLM_PRICE_FRONTIER_OUT_PER_1K",
]


def morning_failures(configs):
    """DECISIONS 45 (W6): core-api schedules the daily brief and
    agent-runner writes it, both or neither; it reads the desk's scores, so
    the desk must be armed too. Armed, the worker needs its cap and prices."""
    failures = []
    for o in OVERLAYS:
        c = configs[o]
        schedules = c.get("WATCH_MORNING_ENABLED") == "true"
        writes = c.get("MORNING_WORKER_ENABLED") == "true"
        if schedules != writes:
            failures.append(
                f"{o}: WATCH_MORNING_ENABLED and MORNING_WORKER_ENABLED must be armed together"
            )
        if schedules and c.get("WATCH_DESK_ENABLED") != "true":
            failures.append(f"{o}: WATCH_MORNING_ENABLED=true needs WATCH_DESK_ENABLED=true")
        if writes:
            unset = [k for k in MORNING_ARMED_NEEDS if not c.get(k)]
            if unset:
                failures.append(f"{o}: MORNING_WORKER_ENABLED=true needs {', '.join(unset)}")
    return failures


# Wherever the review worker is armed, its cap and frontier prices must be
# set: it writes on the frontier tier.
REVIEW_ARMED_NEEDS = [
    "REVIEW_RUN_CAP_USD",
    "WATCH_TRIAGE_DAILY_COST_CAP_USD",
    "REVIEW_LLM_PROVIDER",
    "REVIEW_LLM_PRICE_FRONTIER_IN_PER_1K",
    "REVIEW_LLM_PRICE_FRONTIER_OUT_PER_1K",
]


def review_failures(configs):
    """W3: core-api picks the page to review and agent-runner writes the
    take, both or neither; it reads the desk's scores, so the desk must be
    armed too. Armed, the worker needs its cap and prices."""
    failures = []
    for o in OVERLAYS:
        c = configs[o]
        picks = c.get("WATCH_REVIEW_ENABLED") == "true"
        writes = c.get("REVIEW_WORKER_ENABLED") == "true"
        if picks != writes:
            failures.append(
                f"{o}: WATCH_REVIEW_ENABLED and REVIEW_WORKER_ENABLED must be armed together"
            )
        if picks and c.get("WATCH_DESK_ENABLED") != "true":
            failures.append(f"{o}: WATCH_REVIEW_ENABLED=true needs WATCH_DESK_ENABLED=true")
        if writes:
            unset = [k for k in REVIEW_ARMED_NEEDS if not c.get(k)]
            if unset:
                failures.append(f"{o}: REVIEW_WORKER_ENABLED=true needs {', '.join(unset)}")
    return failures


# Wherever the scheduled factory runs on a live model, its cap and prices must
# be set.
FACTORY_ARMED_NEEDS = [
    "FACTORY_RUN_CAP_USD",
    "LLM_PRICE_FRONTIER_IN_PER_1K",
    "LLM_PRICE_FRONTIER_OUT_PER_1K",
    "LLM_PRICE_CHEAP_IN_PER_1K",
    "LLM_PRICE_CHEAP_OUT_PER_1K",
]
# `local` runs it on a vendor whose prices are not recorded, on the
# operator's own machine; agent-runner logs that it is uncapped.
FACTORY_CAP_EXEMPT = {"local"}


def factory_failures(configs):
    """A live scheduled factory is capped, and its cap has prices to count."""
    failures = []
    for o in OVERLAYS:
        c = configs[o]
        live = c.get("FACTORY_SCHEDULE_ENABLED") == "true" and c.get("LLM_LIVE_ENABLED") == "true"
        if live and o not in FACTORY_CAP_EXEMPT:
            unset = [k for k in FACTORY_ARMED_NEEDS if not c.get(k)]
            if unset:
                failures.append(f"{o}: a live FACTORY_SCHEDULE_ENABLED=true needs {', '.join(unset)}")
    return failures


# F-21a: overlays that may arm SUBMIT_ENABLED without running gap-stats.
# `local` is the operator's laptop: a nightly 1095-day SIP backfill is not
# wanted there, and its orders are the operator's own on paper. Its gap gate
# fails open (allows, counted) as it always has.
GAP_STATS_EXEMPT = {"local"}


def gap_stats_failures(configs: dict, gap_stats_on: dict) -> list:
    """F-21a: an overlay that arms order submission runs the gap-stats
    CronJob. Without its statistics every equity reads `NoRow`, and the
    overnight-gap gate allows bot entries unchecked (it fails open, F-11).
    livebox is disarmed today; this makes enabling gap-stats part of arming
    it, rather than a step to remember."""
    failures = []
    for o, c in configs.items():
        if o in GAP_STATS_EXEMPT or c.get("SUBMIT_ENABLED") != "true":
            continue
        if not gap_stats_on.get(o):
            failures.append(
                f"{o}: SUBMIT_ENABLED=true but the gap-stats CronJob is suspended or "
                "absent: every equity's overnight-gap statistic would be missing and "
                "the gate would allow bot entries unchecked (BACKLOG F-21a)")
    return failures


# DECISIONS 23 / #257: the only overlays that may run the history loader.
HISTORY_LOADER_OVERLAYS = {"devbox"}


def must_equal_failures(configs: dict) -> list:
    """PLAN B10: each MUST_EQUAL key renders its value in every overlay
    outside its exempt set. A missing key counts as wrong: a value file must
    say it."""
    failures = []
    for key, (want, exempt) in MUST_EQUAL.items():
        wrong = {o: c.get(key) for o, c in sorted(configs.items())
                 if o not in exempt and c.get(key) != want}
        if wrong:
            failures.append(f"{key}: must render {want!r} outside {sorted(exempt)}, got {wrong}")
    return failures


def history_loader_failures(loader_on: dict) -> list:
    """#257: the history-loader CronJob renders unsuspended only in
    HISTORY_LOADER_OVERLAYS."""
    return [
        f"{o}: the history-loader CronJob is unsuspended, but only "
        f"{sorted(HISTORY_LOADER_OVERLAYS)} may load followed equities' history "
        "(DECISIONS 23)"
        for o, on in sorted(loader_on.items())
        if on and o not in HISTORY_LOADER_OVERLAYS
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


def render(overlay: str) -> list:
    out = subprocess.run(
        ["kubectl", "kustomize", str(ROOT / "deploy/k8s/overlays" / overlay)],
        check=True, capture_output=True, text=True,
    ).stdout
    return [doc for doc in yaml.safe_load_all(out) if doc]


def trading_config(overlay: str, docs: list) -> dict:
    for doc in docs:
        if doc.get("kind") == "ConfigMap" and doc["metadata"]["name"].startswith("trading-config"):
            return doc.get("data") or {}
    raise SystemExit(f"{overlay}: no trading-config ConfigMap rendered")


def cronjob_enabled(docs: list, name: str) -> bool:
    """Whether the overlay renders the CronJob `name` unsuspended."""
    return any(
        doc.get("kind") == "CronJob" and doc["metadata"]["name"] == name
        and not (doc.get("spec") or {}).get("suspend", False)
        for doc in docs)


def gap_stats_enabled(docs: list) -> bool:
    """Whether the overlay renders the gap-stats CronJob unsuspended."""
    return cronjob_enabled(docs, "gap-stats")


def main() -> int:
    rendered = {o: render(o) for o in OVERLAYS}
    configs = {o: trading_config(o, rendered[o]) for o in OVERLAYS}
    gap_stats_on = {o: gap_stats_enabled(rendered[o]) for o in OVERLAYS}
    loader_on = {o: cronjob_enabled(rendered[o], "history-loader") for o in OVERLAYS}
    failures = []
    for key in POLICY_KEYS:
        values = {o: configs[o].get(key) for o in OVERLAYS}
        missing = [o for o, v in values.items() if v is None]
        if missing:
            failures.append(f"{key}: missing in {', '.join(missing)} (falls back to the lenient code default)")
        elif len(set(values.values())) != 1:
            failures.append(f"{key}: differs across overlays: {values}")
    failures.extend(must_equal_failures(configs))
    failures.extend(data_source_failures(configs))
    failures.extend(gap_stats_failures(configs, gap_stats_on))
    failures.extend(history_loader_failures(loader_on))
    failures.extend(levels_failures(configs))
    failures.extend(triage_failures(configs))
    failures.extend(sweep_failures(configs))
    failures.extend(morning_failures(configs))
    failures.extend(review_failures(configs))
    failures.extend(factory_failures(configs))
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
          "DATA_SOURCE valid everywhere, each live label held once; gap-stats runs wherever "
          "submission is armed (local exempt); the history loader runs only in "
          f"{', '.join(sorted(HISTORY_LOADER_OVERLAYS))}; the levels analyst is armed on both "
          "sides or neither, and only in devbox")
    return 0


if __name__ == "__main__":
    sys.exit(main())
