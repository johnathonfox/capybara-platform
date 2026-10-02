# The 2 TB/day of disk writes: root cause found and FIXED (all three layers)

**Date:** 2026-10-01. k3d `k3d-capybara`, Alpaca **paper**. **No orders placed**
by this investigation; the account was flat (0 positions, 0 open orders) at the
end. The legacy `capybara-dashboard-*` containers were left stopped throughout,
as instructed.

## What prompted it

The desktop became unusable: load average **41.9**, `io full` pressure **13.3%**
sustained, and processes parked in `balance_dirty_pages_ratelimited`. Memory was
never short (28 GiB available, swap idle) and only **one task was runnable out
of 2354** — the load was almost entirely IO-blocked tasks.

Write attribution found a single culprit:

| process | cumulative writes in 23h57m |
|---|---|
| `qemu-system-x86` (Docker Desktop VM) | **1,975 GiB** (23.5 MiB/s sustained) |
| chrome, all tabs | ~25 GiB |
| everything else combined | <8 GiB |

## The arithmetic that redirected the investigation

The first hypothesis was the 2026-09-30 IEX→SIP switch (PR #170) raising ingest
volume. **It cannot be the cause, and the numbers are not close:**

| | |
|---|---|
| measured qemu writes | **1,975 GiB/day** |
| SIP payload, generous upper bound — 5 symbols each as busy as SOXL's measured 325,809 pre-market trades, 24h, 500 B/record | **3.3 GiB/day** |
| measured `md.trades.v1` ingest rate | **17 msg/s** (≈3.4 KB/s) |

A factor of ~600×. Market data is a rounding error in that total. Recording
this because the SIP switch was the obvious suspect and was wrong.

## Layer 1 — btrfs CoW on the VM image (FIXED)

`~/.docker/desktop/vms/0/data/Docker.raw`, 226 GB, had **no `C` (nodatacow)
attribute** and neither did its parent directory, while `/` is mounted
`compress=zstd:1`. So every fsync'd write inside the VM became a copy-on-write
extent allocation plus a compression pass on the host.

The file had decayed to **1,282,502 extents** (~180 KB average).

Fixed by copy-and-swap with Docker Desktop fully stopped: a fresh directory with
`chattr +C`, then `cp --sparse=auto --reflink=never`.

| | before | after |
|---|---|---|
| extents | 1,282,509 | **2,193** |
| on-disk | 226 GB | **194 GB** |
| CoW | enabled | **nodatacow** |

**A false start worth recording:** the first attempt used
`cp --sparse=always`, which hunts for zero runs and punches a hole at each one.
It produced a *smaller* file (192 GB) with **2,392,190 extents** — nearly double
the source. `--sparse=auto` is correct here: it reproduces only the holes the
source already has, so data regions land contiguously.

Verified after the swap: apparent size identical byte-for-byte, 74 images /
95 volumes / 12 containers enumerating unchanged, and Postgres data read out of
the new image through a container (35.7 GB, `PG_VERSION` 16, WAL intact). The
226 GB original was kept until that verification passed, then deleted.

## Layer 2 — a checkpoint storm (FIXED)

With the cluster running, Postgres was completing **a full checkpoint every
~2.2 seconds** — 54 in two minutes — each flushing ~100,000 dirty buffers
(~800 MB), driven by **309 MB/s of WAL**.

The cause was a compounding misconfiguration, all from `postgresql.conf` inside
the PVC (written by the image's tuner; **the manifests do not control it**, so
this tuning is unmanaged and invisible to the repo — a finding in itself):

| setting | was | default | effect |
|---|---|---|---|
| `max_wal_size` | **1024 MB** | — | 309 MB/s blows it every ~3.4 s, forcing a checkpoint |
| `autovacuum_max_workers` | **10** | 3 | ten concurrent vacuums on ~3 GB chunks |
| `autovacuum_naptime` | **10 s** | 60 s | wakes 6× as often |
| `shared_buffers` | 6.0 GB | — | so each forced checkpoint flushes ~800 MB |

Applied via `ALTER SYSTEM` (persists in the PVC; one statement per call —
`ALTER SYSTEM` cannot run inside a transaction block, which `psql -c` with
multiple statements creates):

- `max_wal_size` → **8 GB** (reloadable, active; 1.8 TB free on the backing
  node, so the extra WAL is safe)
- `autovacuum_naptime` → **60 s** (reloadable, active)
- `autovacuum_max_workers` → **4** (`pending_restart`; deliberately not
  restarted mid-vacuum, which would discard the work in flight)

**Measured effect: checkpoints 27/min → 2/min**, a 13× reduction, and WAL
roughly halved to 115 MB/s.

## Layer 3 — the actual source (**FIXED 2026-10-01**, `1fec8dc`)

**Outcome first.** Two predicates, `t_window!()` on `t.ts_event` and
`b_window!()` on `b.ts_open`, bound from values computed in Rust and passed as
`$3`/`$4`. Measured on the same cluster and session:

| | with the defect | after |
|---|---|---|
| WAL generation | **309 MB/s** | **2 MB/s** |
| device writes | **508 MiB/s** | **37.5 MiB/s** |
| `md_trades` dead tuples | 237M, rising | **0** |

**Two near-misses, both measured, both now recorded in the code:**

1. **Mirroring `window!()` with `date_trunc('minute', $1)` excludes nothing.**
   `date_trunc` on a `timestamptz` is STABLE, not IMMUTABLE — its answer depends
   on the session TimeZone — so Postgres cannot fold it to a constant and all 12
   chunks were still planned. The bounds are computed by `t_bounds()` instead.
2. **Fixing only `md_trades` moves the churn, it does not remove it.** After the
   first deploy, `md_trades` dead tuples hit 0 and the hot statements became the
   `minutes!()` bar queries with autovacuum on `_hyper_5_*` — `md_bars_1m`, which
   has **164 chunks**. Both tables need the bound.

A third trap cost an hour and is worth naming: `corrections_it` tests share one
database and CI runs them with `--test-threads=1`. Run in parallel against a
reused database they fail in ways that look like regressions — which is how this
investigation briefly and wrongly concluded that the predicate broke
`a_correction_applies_to_an_already_compressed_chunk`. **A clean container plus
`--test-threads=1` is the only trustworthy signal here.**

### The defect, as found

`services/consolidator/src/corrections.rs`'s `MARK_AMENDED` and
`MARK_SUPERSEDED` run continuously — three concurrent at the moment of
observation, 5–9 s each — and **update every chunk of a 41 GB hypertable to
find at most 7 rows.**

`EXPLAIN` on the statement shape: **64 chunk nodes**, `Update on` each of
`_hyper_1_4_chunk`, `_hyper_1_8_chunk`, `_hyper_1_63_chunk` … with a cost
estimate of **6,553,984**. Those are the same chunks the ten autovacuum workers
were grinding.

The reason is chunk exclusion. The window predicate constrains the
**corrections** side only:

```
c.ts_event >= date_trunc('minute', $1) AND c.ts_event < date_trunc('minute', $2) + interval '1 minute'
```

while `t` is reached through `t.ts_event = c.ts_event` — a *join* condition, not
a constant. TimescaleDB cannot exclude chunks at plan time from a join
condition, so all 32 chunks are planned, **30 of them compressed**, and
updating a compressed chunk means decompressing it.

Consequence, measured: **182,103,219 dead tuples against 433 live** in the
`_hyper_1_*` relations, and *growing* (168M → 182M across the session) — the
UPDATE creates them faster than ten autovacuum workers clear them.

Two hypotheses tested and **disproved** on the way, recorded so they are not
re-tried:

- *Flip-flopping between conflicting corrections.* `md_trade_corrections` holds
  **7 rows, 7 distinct originals, 0 with differing `kind`**. The
  `IS DISTINCT FROM` guard is sound and the data has no collisions.
- *A missing compression or retention policy.* Both exist and run:
  compression every 12 h at `compress_after 7 days`, **30 of 32 chunks
  compressed**, 57 successful runs, 0 failures. `md.trades.v1` retention is 7
  days / unlimited bytes, which at 17 msg/s is ~2 GB/week — untuned but
  harmless.

**The fix is identified and small:** also bound `t.ts_event` with the same
literal window, giving the planner a constant. The correct pattern is already
in that file — the bar-rebuild statement at `corrections.rs:99` bounds
`t.ts_event >= m.ts_open AND t.ts_event < m.ts_open + interval '1 minute'`.
`MARK_AMENDED` and `MARK_SUPERSEDED` simply omit it. Not applied here: it is a
code change to the market-data write path and needs its own test and live
verification, not a maintenance action.

## F-17 confirmed by intervention, not just by EXPLAIN

With the stack running and the write rate climbing to **508.1 MiB/s** (21x the
23.5 MiB/s average that started this), `consolidator` was taken to 0 replicas:

| | before | after |
|---|---|---|
| device writes (30 s sample) | **508.1 MiB/s** | **55.9 MiB/s** |
| active `UPDATE md_trades` | 3 | **0** |
| dead tuples in `_hyper_1_%` | 236,976,205 and rising | **207,375,276 and falling** |

A 9x drop from removing one deployment, the UPDATEs gone, and the dead-tuple
count reversing direction for the first time — autovacuum only catches up once
the UPDATE stops. That is `F-17` proven causally, and it also means the
remaining 55.9 MiB/s is finite backlog drain rather than a steady state.

**`consolidator` is deliberately left at 0 replicas.** That stops the write
storm but also stops bar construction, so `md_bars_1m` is frozen and the bots
receive nothing — which makes the armed `f3-capture-20261002` run pointless
until this is resolved. Scaling it back to 1 replica restores it. The ordering
that makes sense is: land the `F-17` predicate fix, then scale back up.

## Also found and fixed: `k3d cluster start` does not start the registry

Bringing the cluster back left **6 pods in `ImagePullBackOff`** and all 4 bots
in `CrashLoopBackOff`:

```
Failed to pull image "k3d-capybara-registry:5000/capybara_core-api:tilt-124d4dc759c000b6":
  failed to resolve reference: dial tcp: lookup k3d-capybara-registry: Try again
```

`k3d cluster start capybara` starts server, agent and serverlb — **not the
`k3d-capybara-registry` container**, which is a separate Docker container and
stays `exited`. `docker start k3d-capybara-registry`, then deleting the stuck
pod, recovered all 16 pods to `1/1 Running`. Worth knowing for every future
cold start.

## State at the end

- All 16 `trading` pods `1/1 Running`; feed-handlers on `v2/sip`, trades
  flowing at 17 msg/s
- Account **flat** — 0 positions, 0 open orders
- `capybara-dashboard-*` left stopped, images and `pgdata` untouched
- Build cache pruned 41.29 GB → 0; host disk 694 G → 610 G used (17%)
- VM image 194 GB, 2,560 extents (grew from 2,193 under load, expected)

## Not proven

- **Steady-state write rate.** The device was at **339.8 MiB/s** when last
  sampled, *worse* than the 23.5 MiB/s average that started this — because the
  `F-17` UPDATE is still running and the vacuum backlog is still growing. The
  CoW and checkpoint fixes remove two multipliers, but the source is `F-17` and
  until that lands there is no steady state worth measuring. **Do not read the
  two fixes as having solved the write volume.**
- Whether the original 1,975 GiB/day was entirely `F-17`. It is the only writer
  found that is large enough, and it predates the SIP switch, but the 24h
  figure was measured before any of this was understood and cannot be
  decomposed after the fact.
