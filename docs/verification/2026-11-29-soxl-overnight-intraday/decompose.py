#!/usr/bin/env python3
"""Split SOXL's daily returns into overnight and intraday, and print the tables
in ../2026-11-29-soxl-overnight-intraday.md.

Research only (CLAUDE.md: Python is for research and build scripts, never a
service). Standard library only; floats are fine here because nothing is
traded on these numbers.

    python3 decompose.py            # reads soxl_daily.csv beside this file

overnight = today's open / yesterday's close - 1
intraday  = today's close / today's open - 1
"""

import csv
import math
import pathlib
import statistics as st
from collections import defaultdict

HERE = pathlib.Path(__file__).parent
# SOXL has tracked the NYSE (ICE) Semiconductor Index since this date.
INDEX_SWITCH = "2021-08-25"


def load():
    with open(HERE / "soxl_daily.csv", newline="") as f:
        return [
            (r["date"], float(r["open"]), float(r["high"]), float(r["low"]), float(r["close"]))
            for r in csv.DictReader(f)
        ]


def split(rows):
    """(date, overnight, intraday) for every session after the first."""
    out = []
    for prev, cur in zip(rows, rows[1:]):
        date, o, _h, _l, c = cur
        out.append((date, o / prev[4] - 1, c / o - 1))
    return out


def compounded(xs):
    p = 1.0
    for x in xs:
        p *= 1 + x
    return p - 1


def t_stat(xs):
    return st.mean(xs) / (st.stdev(xs) / math.sqrt(len(xs)))


def percentile(xs, q):
    return sorted(xs)[int(len(xs) * q)]


def describe(label, parts):
    print(f"\n### {label}: {parts[0][0]} to {parts[-1][0]}, {len(parts)} sessions\n")
    print("| Part of day | Average | Std dev | t-stat | Sum | Compounded | Up | 1st pct | Worst |")
    print("| --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    series = {
        "Overnight (close to open)": [p[1] for p in parts],
        "Intraday (open to close)": [p[2] for p in parts],
    }
    for name, xs in series.items():
        print(
            f"| {name} | {st.mean(xs) * 100:+.3f}% | {st.stdev(xs) * 100:.2f}% | {t_stat(xs):.2f} "
            f"| {sum(xs) * 100:+.0f}% | {compounded(xs) * 100:+.0f}% "
            f"| {sum(x > 0 for x in xs) / len(xs) * 100:.1f}% "
            f"| {percentile(xs, 0.01) * 100:+.1f}% | {min(xs) * 100:+.1f}% |"
        )
    on, intra = series.values()
    v_on, v_in = st.pvariance(on), st.pvariance(intra)
    print(
        f"\nShare of variance: overnight {v_on / (v_on + v_in) * 100:.0f}%, "
        f"intraday {v_in / (v_on + v_in) * 100:.0f}%. "
        f"Correlation between the two parts of a session: {st.correlation(on, intra):+.3f}."
    )
    print(
        f"Nights opening more than 10% down: {sum(x < -0.10 for x in on)}. "
        f"Sessions falling more than 10% open to close: {sum(x < -0.10 for x in intra)}."
    )


def by_year(parts):
    print("\n### By calendar year, sum of daily returns\n")
    print("| Year | Sessions | Overnight | Intraday |")
    print("| --- | --- | --- | --- |")
    years = defaultdict(lambda: [0, 0.0, 0.0])
    for date, on, intra in parts:
        y = years[date[:4]]
        y[0] += 1
        y[1] += on
        y[2] += intra
    for year in sorted(years):
        n, on, intra = years[year]
        print(f"| {year} | {n} | {on * 100:+.0f}% | {intra * 100:+.0f}% |")
    positive = sum(1 for y in years.values() if y[2] > 0)
    print(f"\nIntraday sum above zero in {positive} of {len(years)} years; overnight in "
          f"{sum(1 for y in years.values() if y[1] > 0)}.")


def main():
    rows = load()
    parts = split(rows)
    describe("All history", parts)
    describe("Since the index switch", [p for p in parts if p[0] > INDEX_SWITCH])
    by_year(parts)


if __name__ == "__main__":
    main()
