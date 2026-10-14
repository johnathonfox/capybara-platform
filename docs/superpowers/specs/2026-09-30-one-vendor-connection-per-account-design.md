# One vendor connection per account: design

**Status:** design 2026-09-30. **Slices 1 and 2 built 2026-10-14** (BACKLOG
`F-15`, FIXED section); slice 3, capture distribution, is still open and still
needs the operator decisions listed under it. Operator chose "one env live, the
rest replay".

**As built, two narrowings of the text below.**
- `DATA_SOURCE` gates the **Alpaca** market-data sockets: the equities
  stream (and its REST backfill) and `ALPACA_CRYPTO_ENABLED`'s crypto trades.
  The public venues stay `CRYPTO_VENUES`'s alone, as "Crypto is untouched"
  below says. The broker's order-update stream is the order path, not market
  data, and is never gated.
- Slice 2's CI rule checks the labels, not rendered sockets: every overlay
  has a valid `DATA_SOURCE`, each live label is held by one overlay at most,
  and `none` sets no `CRYPTO_VENUES` (`scripts/check_overlay_policy.py`). The
  binary refusing to open a socket under a non-live label is what makes the
  label true.

Read the "nothing in Rust reads it" passages below as the state on
2026-09-30.
**Backlog:** `F-15`, filed 2026-09-30.
**Prompted by:** PR #170, which moved the `local` equity spine to SIP and in
doing so spent the account's second of two connection slots.

## The problem

**An Alpaca account gets 2 concurrent market-data stream connections.**
Measured 2026-09-30 against this paper account, with k3d's `feed-handlers`
already holding one `v2/sip` socket:

```
extra conn #1: [{"T":"success","msg":"authenticated"}]
extra conn #2: [{"T":"error","code":406,"msg":"connection limit exceeded"}]
```

Alpaca refuses the **newcomer**; it does not evict the incumbent.
`feed-handlers` took 0 restarts and logged no reconnect through the probe. That
is the benign failure mode, and it is the one that makes this a design problem
rather than an outage: **a third environment does not break the second, it
simply never receives data**, and the only symptom is a quiet feed.

There are five overlays — `local`, `ci`, `devbox`, `livebox`, `prod` — and
`feed-handlers` is deployed in every one. Today the budget happens to balance:

| Overlay | `DATA_SOURCE` says | Vendor socket in fact |
|---|---|---|
| `local` | `replay` | **live, SIP** (1 slot) |
| `devbox` | `live_paper` | live, IEX default (1 slot) |
| `ci` | `golden_replay` | none — no credentials |
| `livebox` | `none` | none — asserted absent |
| `prod` | `live` | not deployed |

Both slots are spent. Arming `prod`, standing up a second developer, or
running an ad-hoc verification rig against the paper account now costs somebody
else their data, silently.

## The reframe

`feed-handlers` is **already the fan-out**. It holds one vendor socket and
produces to Redpanda; every consumer downstream — consolidator, bots, the
backtester's bar table — reads topics, not vendors. CLAUDE.md already forbids
anything else touching a vendor ("only feed handlers and batch jobs touch
vendors").

So nothing new needs building to share a connection. The defect is narrower:
**the deployment unit is the overlay, when the vendor connection is a property
of the broker account.** One account, one tape, one producer — and
environments are consumers of a recording of it.

## The decision (operator, 2026-09-30)

**Exactly one environment holds a live vendor socket. Every other environment
replays.** Rejected alternatives, recorded so they are not re-proposed:

- **A shared bus across environments** — one ingest env produces, others
  consume its Redpanda remotely. One connection total and a byte-identical
  tape everywhere, which would strengthen the determinism guarantee. Rejected:
  `KAFKA_BROKERS` is identical in all five overlays today (`redpanda:9092`, an
  in-cluster name), and making it an inter-environment address turns a laptop
  into something that cannot work offline and the bus into a shared point of
  failure. Not worth it for a single-operator platform.
- **Budgeting both slots explicitly** — at most two live envs, enforced by a
  guard. Rejected as a ceiling that buys nothing: the second slot is worth more
  kept free, as headroom for exactly the kind of ad-hoc rig that verified the
  SIP switch on 2026-09-30.

The second slot stays **deliberately unallocated**. That is the design, not an
oversight: a verification rig must be able to open a socket without taking the
cluster's.

## What is actually wrong today: `DATA_SOURCE` is a label

There is already an axis for this, set in all five overlays, and **nothing in
Rust reads it.** `grep -rn DATA_SOURCE` over `services/ crates/ tools/` returns
nothing; the only hits are the overlays themselves. The `livebox` overlay says
so in as many words:

> Nothing in Rust reads `DATA_SOURCE` — it is a descriptive label — so this
> states the posture rather than selecting a code path.

Which is honest, and is also why `local` can read `DATA_SOURCE=replay` while
holding a live SIP socket and ingesting real money-bearing bars, as it does
right now. The label and the behaviour disagree and nothing can notice.

**This is the same failure shape as the two stale claims PR #170 corrected** —
`.env`'s "sip after the Algo Trader Plus upgrade", which cost F-3's bot half
two weeks, and BACKLOG's "Still open on R-BL6", which outlived its fix. A
written claim that nothing forces to be true drifts, and is then trusted.
`DATA_SOURCE` is that shape with a vendor connection behind it.

What really gates a vendor connection today is **credential reachability** plus
per-feed flags (`CRYPTO_VENUES`, `ALPACA_CRYPTO_ENABLED`, and now
`ALPACA_DATA_FEED`). `livebox` is the only overlay that enforces its posture
structurally rather than describing it: the `live-readiness` CI job asserts no
`ALPACA_*` credential is reachable in a job on that host. **That is the pattern
to generalise.** It works because it checks the thing that causes the
behaviour, not the thing that documents it.

## The work

Three slices, in order. Slice 1 is the whole value; 2 and 3 are what stop it
regressing.

### 1. `DATA_SOURCE` selects the data path

Make it the single switch, read in one place, with the overlays' existing five
values as the domain:

| Value | Meaning |
|---|---|
| `live` | vendor sockets, live credentials |
| `live_paper` | vendor sockets, paper credentials |
| `replay` | no vendor socket; bars from a capture |
| `golden_replay` | no vendor socket; bars from the CI golden fixtures |
| `none` | no market data at all |

Read in **exactly one place**, for the reason `AnySpec::equity_sessions()` is:
several call sites decide whether a vendor socket opens, and they must agree.
An unknown value is a boot error, never a guess — the same choice
`EquityFeed::parse` already makes, and for the same reason: a tape we cannot
name must not be stamped on data.

**A `replay`/`golden_replay`/`none` env must refuse to open a vendor socket
even when credentials are present.** Credentials-present-but-unused is the
normal state for a laptop that also runs `tools/promote`, so presence cannot be
the gate. This is the inverse of the existing arming convention (flags default
false, so credentials alone arm nothing) and it composes with it.

### 2. CI asserts the label matches the behaviour

In the `live-readiness` spirit, and the reason slice 1 is worth anything: for
every overlay, if `DATA_SOURCE` is not `live`/`live_paper`, assert the rendered
manifests cannot produce a vendor connection. A natural home is beside
`scripts/check_overlay_policy.py`, which already renders all five overlays with
`kubectl kustomize` and asserts a cross-overlay invariant — this is the same
shape of check.

This is the slice that makes the design real. Without it, slice 1 is one more
written claim.

### 3. Capture distribution for replay envs

`replay` needs something to replay. The pieces exist and are **not** to be
rebuilt: `CAPTURE_PATH` already tees every vendor text frame to NDJSON before
decoding, `tools/replay` consumes captures, and golden fixtures are already
"captured real wire frames, never hand-written" (CLAUDE.md, binding).

What is missing is only the plumbing: the live env publishes its captures
somewhere the others can fetch, with a retention policy. Open questions,
deliberately not answered here because they need a real operator decision:
where captures live, how far back, and whether a replay env tracks real time or
runs free.

**Deliberately out of scope:** making replay bars indistinguishable from live
ones. They must stay distinguishable — that is what `source` on every bar is
for, and the 2026-08-18 → 2026-09-30 stretch of `md_bars_1m` being
`AlpacaIex`-labelled is exactly the kind of boundary a reader needs to see.

## What this does not fix

- **The gate still reads whatever is in `md_bars_1m`.** PR #170 aligned the
  live tape to the backfilled one for `local`; a replay env introduces a third
  possibility (a *recording* of that tape). Whether a promotion verdict earned
  on a replay is admissible is a separate question, and the honest default is
  that it is not — `strategies-are-test-data` territory.
- **`devbox` is still on the IEX default.** Moving it is the operator call PR
  #170 left open, and under this design it is also the question of *which* env
  holds the live socket. They should be decided together.
- **Crypto is untouched.** `CRYPTO_VENUES` points at public venue sockets with
  no credentials and no comparable documented limit; nothing here measured one.
  Do not assume this constraint applies to Coinbase or Kraken.
- **Nothing here is verified live.** This is a design doc. The 2-connection
  measurement is the only empirical claim in it.
