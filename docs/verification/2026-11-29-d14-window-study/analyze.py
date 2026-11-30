#!/usr/bin/env python3
"""D14 window study: apply the rules pre-registered in
../2026-11-29-d14-window-study.md to the bars pulled by paper-run scenario
`d14-bars`, and print the results section.

Research only (CLAUDE.md allows Python in research notebooks, never in a
service). Floats are fine here: nothing is traded on these numbers.

    python3 analyze.py d14_rows.csv

d14_rows.csv is the scenario's D14_DATA block, base64-decoded and gunzipped.
Every rule below cites the pre-registration section it implements; a rule
not in the pre-registration is marked REPORTED (shown, never gated).
"""

import csv
import io
import math
import pathlib
import statistics as st
import sys
from collections import defaultdict
from datetime import date, datetime, timedelta, timezone
from zoneinfo import ZoneInfo

ET = ZoneInfo("America/New_York")
HERE = pathlib.Path(__file__).parent
REPO = HERE.parents[2]
HOLDINGS = REPO / "crates/context-sources/tests/fixtures/ishares/soxx_holdings_2026-10-24.csv"

# Pre-registration: "Period".
STUDY_START = date(2021, 8, 25)
STUDY_END = date(2026, 5, 28)
# Pre-registration: "Days with an early close are dropped". NYSE early closes
# (13:00 ET) in the period, from the exchange's published calendars.
EARLY_CLOSES = {
    date(2021, 11, 26), date(2022, 11, 25), date(2023, 7, 3), date(2023, 11, 24),
    date(2024, 7, 3), date(2024, 11, 29), date(2024, 12, 24), date(2025, 7, 3),
    date(2025, 11, 28), date(2025, 12, 24),
}
# Pre-registration: "What passes".
T_MIN = 1.5
MIN_GO_DAYS = 100
COST = 0.0010
BASKET_SHARE = 0.60


def load_weights():
    raw = HOLDINGS.read_text(encoding="utf-8-sig").splitlines()
    i = next(k for k, line in enumerate(raw) if line.startswith("Ticker"))
    rows = csv.DictReader(io.StringIO("\n".join(raw[i:])))
    w = {r["Ticker"]: float(r["Weight (%)"]) for r in rows if r.get("Asset Class") == "Equity"}
    assert len(w) == 30, len(w)
    return w


def load_rows(path):
    daily = defaultdict(dict)        # sym -> date -> (o, h, l, c, v)
    bars30 = defaultdict(dict)       # sym -> utc datetime -> (o, c, v)
    sessions = defaultdict(dict)     # sym -> key -> (first_ts, first_o, last_ts, last_c, pre_v, ah_v)
    for line in open(path):
        f = line.rstrip("\n").split(",")
        if f[0] == "D":
            daily[f[1]][date.fromisoformat(f[2])] = tuple(float(x) for x in f[3:8])
        elif f[0] == "M":
            ts = datetime.fromisoformat(f[2]).replace(tzinfo=timezone.utc)
            bars30[f[1]][ts] = (float(f[3]), float(f[4]), float(f[5]))
        elif f[0] == "S":
            sessions[f[1]][f[2]] = (f[3], float(f[4]), f[5], float(f[6]), float(f[7]), float(f[8]))
    return daily, bars30, sessions


def utc_of(d, hh, mm):
    return datetime(d.year, d.month, d.day, hh, mm, tzinfo=ET).astimezone(timezone.utc)


# ---------------------------------------------------------------- composite
def composite_daily(daily, weights, dates):
    """Chained composite of the constituents' weighted daily returns; its
    high and low are the weighted high/low returns against the previous
    close (pre-registration, "The five measures")."""
    out = {}
    level = 100.0
    prev = None
    for d in dates:
        if prev is not None:
            num = hi = lo = wsum = 0.0
            for s, w in weights.items():
                a, b = daily[s].get(prev), daily[s].get(d)
                if a and b:
                    pc = a[3]
                    num += w * (b[3] / pc - 1)
                    hi += w * (b[1] / pc - 1)
                    lo += w * (b[2] / pc - 1)
                    wsum += w
            if wsum > 0:
                pc_level = level
                level = pc_level * (1 + num / wsum)
                out[d] = (pc_level * (1 + hi / wsum), pc_level * (1 + lo / wsum), level, wsum)
        prev = d
    return out  # date -> (high, low, close, weight covered)


def ema(values, n):
    k = 2 / (n + 1)
    out, e = [], None
    for v in values:
        e = v if e is None else e + k * (v - e)
        out.append(e)
    return out


def wilder(values, n):
    out, s = [], None
    for i, v in enumerate(values):
        if i < n - 1:
            out.append(None)
        elif i == n - 1:
            s = sum(values[:n]) / n
            out.append(s)
        else:
            s = (s * (n - 1) + v) / n
            out.append(s)
    return out


def measures(comp, daily, weights, qqq):
    """Each measure's go flag on each composite date, from that day's
    completed daily bar. The study reads the flag of the PREVIOUS session for
    each window (pre-registration: "from completed daily bars only")."""
    ds = sorted(comp)
    hi = [comp[d][0] for d in ds]
    lo = [comp[d][1] for d in ds]
    cl = [comp[d][2] for d in ds]
    go = {m: {} for m in range(1, 6)}

    # 1. Trend
    e20 = ema(cl, 20)
    for i, d in enumerate(ds):
        if i >= 25:
            go[1][d] = cl[i] > e20[i] and e20[i] > e20[i - 5]

    # 2. ADX(14), Wilder
    tr, pdm, ndm = [0.0], [0.0], [0.0]
    for i in range(1, len(ds)):
        up, dn = hi[i] - hi[i - 1], lo[i - 1] - lo[i]
        pdm.append(up if up > dn and up > 0 else 0.0)
        ndm.append(dn if dn > up and dn > 0 else 0.0)
        tr.append(max(hi[i] - lo[i], abs(hi[i] - cl[i - 1]), abs(lo[i] - cl[i - 1])))
    atr = wilder(tr[1:], 14)
    sp = wilder(pdm[1:], 14)
    sn = wilder(ndm[1:], 14)
    dx = []
    for a, p, n in zip(atr, sp, sn):
        if a is None or a == 0:
            dx.append(None)
            continue
        pdi, ndi = 100 * p / a, 100 * n / a
        dx.append((100 * abs(pdi - ndi) / (pdi + ndi) if pdi + ndi else 0.0, pdi, ndi))
    vals = [x[0] for x in dx if x is not None]
    adx = wilder(vals, 14)
    j = 0
    for i, x in enumerate(dx):
        if x is None:
            continue
        a = adx[j]
        j += 1
        if a is not None:
            go[2][ds[i + 1]] = a > 20 and x[1] > x[2]

    # 3. Participation: weighted share above own 20-day SMA
    closes = {s: sorted(daily[s].items()) for s in weights}
    above = defaultdict(dict)
    for s, series in closes.items():
        c = [v[3] for _, v in series]
        for i in range(19, len(series)):
            above[series[i][0]][s] = c[i] > sum(c[i - 19:i + 1]) / 20
    for d in ds:
        a = above.get(d)
        if a:
            wsum = sum(weights[s] for s in a)
            go[3][d] = sum(weights[s] for s, v in a.items() if v) / wsum > 0.60

    # 4. Relative strength: composite / QQQ, 10-session change
    ratio = [(d, comp[d][2] / qqq[d][3]) for d in ds if d in qqq]
    for i in range(10, len(ratio)):
        go[4][ratio[i][0]] = ratio[i][1] > ratio[i - 10][1]

    # 5. Volatility: ATR(14)% below its trailing 252-session median
    atrp = []
    for i, a in enumerate(atr):
        if a is not None:
            atrp.append((ds[i + 1], a / cl[i + 1]))
    for i in range(251, len(atrp)):
        window = [v for _, v in atrp[i - 251:i + 1]]
        go[5][atrp[i][0]] = atrp[i][1] < st.median(window)
    return go


# ------------------------------------------------------------------ window
def window_returns(bars30, syms, dates):
    """Per symbol, per date: open of the 10:00 ET bar to close of the 15:00
    ET bar (pre-registration, "The window and its return")."""
    out = defaultdict(dict)
    for d in dates:
        s_ts, e_ts = utc_of(d, 10, 0), utc_of(d, 15, 0)
        for s in syms:
            a, b = bars30[s].get(s_ts), bars30[s].get(e_ts)
            if a and b:
                out[s][d] = b[1] / a[0] - 1
    return out


def composite_window(win, weights, dates):
    out, cover = {}, {}
    for d in dates:
        num = wsum = 0.0
        for s, w in weights.items():
            r = win[s].get(d)
            if r is not None:
                num += w * r
                wsum += w
        if wsum > 0:
            out[d] = num / wsum
            cover[d] = wsum / sum(weights.values())
    return out, cover


def welch(a, b):
    if len(a) < 2 or len(b) < 2:
        return float("nan")
    va, vb = st.variance(a), st.variance(b)
    se = math.sqrt(va / len(a) + vb / len(b))
    return (st.mean(a) - st.mean(b)) / se if se else float("nan")


def split(flag_prev, ret, days):
    g = [ret[d] for d in days if d in ret and flag_prev.get(d) is True]
    n = [ret[d] for d in days if d in ret and flag_prev.get(d) is False]
    return g, n


def main(path):
    weights = load_weights()
    daily, bars30, sessions = load_rows(path)
    missing = [s for s in list(weights) + ["SOXL", "QQQ"] if not daily.get(s)]
    all_dates = sorted({d for s in weights for d in daily[s]})
    comp = composite_daily(daily, weights, all_dates)
    go = measures(comp, daily, weights, daily["QQQ"])

    # Study days: in the period, not an early close, with a previous session.
    cdates = sorted(comp)
    prev_of = {cdates[i]: cdates[i - 1] for i in range(1, len(cdates))}
    days = [d for d in cdates if STUDY_START <= d <= STUDY_END and d not in EARLY_CLOSES and d in prev_of]
    win = window_returns(bars30, list(weights) + ["SOXL"], days)
    cw, cover = composite_window(win, weights, days)
    days = [d for d in days if d in cw]
    # The flag a window is judged on is the previous session's.
    flag = {m: {d: go[m].get(prev_of[d]) for d in days} for m in go}
    mid = days[len(days) // 2]

    names = {1: "Trend", 2: "Trend strength (ADX)", 3: "Participation (breadth)",
             4: "Relative strength (vs QQQ)", 5: "Volatility (calm regime)"}
    print("## Results\n")
    print(f"Study days: {len(days)} ({days[0]} to {days[-1]}); halves split at {mid}.")
    print(f"Average constituent coverage of the window: {st.mean(cover[d] for d in days) * 100:.1f}% of index weight.")
    if missing:
        print(f"Symbols with no daily bars: {', '.join(missing)}.")
    print(f"Composite window return, all days: mean {st.mean(cw[d] for d in days) * 100:+.3f}%.\n")
    print("| # | Measure | Go days | No-go days | Go mean | No-go mean | Difference | t | 1st half | 2nd half | Basket | Passes |")
    print("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    results = {}
    for m in range(1, 6):
        g, n = split(flag[m], cw, days)
        diff = st.mean(g) - st.mean(n) if g and n else float("nan")
        t = welch(g, n)
        h1g, h1n = split(flag[m], cw, [d for d in days if d < mid])
        h2g, h2n = split(flag[m], cw, [d for d in days if d >= mid])
        d1 = st.mean(h1g) - st.mean(h1n) if h1g and h1n else float("nan")
        d2 = st.mean(h2g) - st.mean(h2n) if h2g and h2n else float("nan")
        same_half = (d1 > 0) == (d2 > 0) == (diff > 0)
        # Basket check
        agree = total = 0.0
        for s, w in weights.items():
            sg, sn = split(flag[m], win[s], days)
            if len(sg) >= MIN_GO_DAYS and sn:
                total += w
                if (st.mean(sg) - st.mean(sn) > 0) == (diff > 0):
                    agree += w
        basket = agree / total if total else float("nan")
        checks = {
            "t": t >= T_MIN,
            "halves": same_half,
            "go_days": len(g) >= MIN_GO_DAYS,
            "cost": bool(g) and st.mean(g) > COST,
            "basket": basket >= BASKET_SHARE,
        }
        passed = all(checks.values())
        results[m] = (t, passed, checks)
        print(f"| {m} | {names[m]} | {len(g)} | {len(n)} | {st.mean(g) * 100:+.3f}% | {st.mean(n) * 100:+.3f}% "
              f"| {diff * 100:+.3f}% | {t:.2f} | {d1 * 100:+.3f}% | {d2 * 100:+.3f}% | {basket * 100:.0f}% "
              f"| {'yes' if passed else 'no: ' + ', '.join(k for k, v in checks.items() if not v)} |")

    best = max(results, key=lambda m: results[m][0] if not math.isnan(results[m][0]) else -9)
    by_year = {}
    for y in sorted({d.year for d in days}):
        g, n = split(flag[best], cw, [d for d in days if d.year == y])
        if g and n:
            by_year[y] = st.mean(g) - st.mean(n)
    pos_years = sum(1 for v in by_year.values() if v > 0)
    any_pass = any(r[1] for r in results.values())
    stop = (not any_pass) or pos_years <= 1
    print(f"\nBest measure by t: {best} ({names[best]}). Go minus no-go by year: "
          + ", ".join(f"{y} {v * 100:+.3f}%" for y, v in by_year.items()) + f" ({pos_years} positive).")
    print(f"\n**Verdict: {'STOP — the build goes back to the operator' if stop else 'PASS — the measures that passed go into D3'}.** "
          f"Passed: {', '.join(names[m] for m in results if results[m][1]) or 'none'}.")

    # REPORTED: SOXL beside the composite.
    sw = win["SOXL"]
    both = [d for d in days if d in sw]
    x = [cw[d] for d in both]
    y = [sw[d] for d in both]
    beta = st.covariance(x, y) / st.variance(x)
    print(f"\n### SOXL beside the composite (reported, not gated)\n")
    print(f"SOXL window return against the composite's: beta {beta:.2f}, correlation {st.correlation(x, y):.3f}, "
          f"{len(both)} days. SOXL all-days window mean {st.mean(y) * 100:+.3f}% before costs.\n")
    print("| # | SOXL go-day mean after 0.10% | SOXL no-go-day mean | Difference |")
    print("| --- | --- | --- | --- |")
    for m in range(1, 6):
        g, n = split(flag[m], sw, both)
        print(f"| {m} | {(st.mean(g) - COST) * 100:+.3f}% | {st.mean(n) * 100:+.3f}% | {(st.mean(g) - st.mean(n)) * 100:+.3f}% |")

    # REPORTED: where the overnight move happens (DECISIONS 42).
    def segments(sym, d, nd):
        """after hours, dark, pre-market returns for session d -> next nd."""
        day = daily[sym].get(d)
        nxt = daily[sym].get(nd)
        if not day or not nxt:
            return None
        k_same, k_next = d.isoformat(), (d + timedelta(days=1)).isoformat() + "-"
        s_same, s_next = sessions[sym].get(k_same), sessions[sym].get(k_next)
        last = s_next if s_next else s_same
        first = sessions[sym].get(nd.isoformat())
        if not last or not first:
            return None
        close, ah_close, pm_open, open_ = day[3], last[3], first[1], nxt[0]
        return (ah_close / close - 1, pm_open / ah_close - 1, open_ / pm_open - 1, open_ / close - 1)

    for label, syms in (("Composite", list(weights)), ("SOXL", ["SOXL"])):
        rows = []
        for i in range(len(days) - 1):
            d, nd = days[i], days[i + 1]
            if (nd - d).days > 4:
                continue
            seg = [0.0, 0.0, 0.0, 0.0]
            wsum = 0.0
            for s in syms:
                w = weights.get(s, 1.0)
                r = segments(s, d, nd)
                if r:
                    for k in range(4):
                        seg[k] += w * r[k]
                    wsum += w
            if wsum:
                rows.append((d, [v / wsum for v in seg]))
        rows.sort(key=lambda r: r[1][3])
        worst = rows[: max(1, len(rows) // 20)]
        dark_share = [r[1][1] / r[1][3] for r in worst if r[1][3] < 0]
        dark_largest = sum(1 for r in worst if r[1][1] <= min(r[1][0], r[1][2]))
        print(f"\n### Overnight split, {label} (reported, not gated)\n")
        print(f"{len(rows)} nights. Mean after hours {st.mean(r[1][0] for r in rows) * 100:+.3f}%, dark "
              f"{st.mean(r[1][1] for r in rows) * 100:+.3f}%, pre-market {st.mean(r[1][2] for r in rows) * 100:+.3f}%, "
              f"close to open {st.mean(r[1][3] for r in rows) * 100:+.3f}%.")
        print(f"Worst 5% of nights ({len(worst)}): median share of the move in the dark stretch "
              f"{st.median(dark_share) * 100:.0f}%; the dark stretch was the largest fall on {dark_largest} of {len(worst)}.")

    # REPORTED: extended-hours volume, as a share of the regular session's.
    shares = []
    for s in weights:
        for key, v in sessions[s].items():
            if key.endswith("-"):
                continue
            d = date.fromisoformat(key)
            day = daily[s].get(d)
            if day and day[4]:
                shares.append((v[4] + v[5]) / day[4])
    print(f"\nExtended-hours volume (pre-market before 13:00Z plus after hours from 21:00Z), median across names and "
          f"days: {st.median(shares) * 100:.1f}% of the day's volume (undercounts by up to an hour in daylight time).")


if __name__ == "__main__":
    main(sys.argv[1])
