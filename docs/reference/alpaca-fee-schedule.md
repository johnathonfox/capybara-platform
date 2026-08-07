# Alpaca fee schedule — ASSUMED from vendor documentation

**Date recorded:** 2026-08-06
**Status:** **assumption, not measurement.** Read the warning below before using
any number here for anything.

## What this file is for, and what it must never be used for

Everything in this file is **read from Alpaca's published documentation**, not
observed on our account. The repo's standing rule is the opposite — the crypto
bracket constraints and the in-kind shave in B5-BL9 were both *measured against
paper* precisely because documentation had been wrong before.

This table exists to give us an **independent expectation to check the broker
against**. It is deliberately not wired into any correction path.

> **NEVER use these rates to correct the ledger.**
>
> `position_adjustments` is populated only from Alpaca's own `CFEE` activity —
> a fee the broker *named*, with a signed quantity and a stable id. That is why
> B5-BL9 needed no tolerance threshold, and why nothing can hide under one.
> Computing a fee from this table and subtracting it would reintroduce exactly
> the invented number that design removed. These rates are for **expectation
> and alerting only**: "the fee we were charged is not the fee we expected" is
> a question worth raising, never a correction to apply.

## Crypto — volume-tiered maker/taker

Tiers are recalculated daily at 3am EST from the trailing 30-day **crypto**
volume in USD. Equities volume does not count toward the tier.

| Tier | 30-day crypto volume (USD) | Maker | Taker |
|---|---|---|---|
| 1 | 0 – 100,000 | 0.15% | **0.25%** |
| 2 | 100,000 – 500,000 | 0.12% | 0.22% |
| 3 | 500,000 – 1,000,000 | 0.10% | 0.20% |
| 4 | 1,000,000 – 10,000,000 | 0.08% | 0.18% |
| 5 | 10,000,000 – 25,000,000 | 0.05% | 0.15% |
| 6 | 25,000,000 – 50,000,000 | 0.02% | 0.13% |
| 7 | 50,000,000 – 100,000,000 | 0.02% | 0.12% |
| 8 | 100,000,000+ | 0.00% | 0.10% |

**We are tier 1.** At single-operator paper volume nothing else is reachable, so
tier 1 taker — **0.25%** — is the working assumption everywhere below.

### How the fee is charged

Alpaca's documentation: *"the crypto fee will be charged on the credited crypto
asset/fiat (what you receive) per trade."*

So the side of the pair you *receive* is the side the fee comes out of:

| Trade | You receive | Fee denominated in | Our record of it |
|---|---|---|---|
| BUY `BTC/USD` | BTC | **BTC — in kind** | `CFEE` "(Non USD)", carries `symbol` + signed `qty` |
| SELL `BTC/USD` | USD | **USD — cash** | `CFEE` "(USD)", carries `net_amount`, **no `symbol`** |

### This one is corroborated, not merely assumed

The in-kind mechanism above was **measured independently on 2026-08-06**, before
this documentation was read, and the two agree:

| buy `filled_qty` | sell `filled_qty` | ratio | implied rate |
|---|---|---|---|
| `0.0002` | `0.0001995` | 0.9975 | 0.25% |
| `0.000306621` | `0.000305854` | 0.9975 | 0.25% |
| `0.0005` | `0.00049875` | 0.9975 | 0.25% |

Measured taker rate **0.25%** == documented tier-1 taker **0.25%**. Record:
`docs/verification/2026-08-06-b5-bl9-ledger-true-up.md`.

That agreement is why tier 1 is a *safe* assumption today. It is not a reason to
trust the other seven rows, which no trade of ours has ever exercised.

## Equities — not tiered, and not attributable

Alpaca charges no commission on US equities. The regulatory pass-throughs do
appear as `FEE` activities, batched across trades:

| `activity_sub_type` | What it is |
|---|---|
| `TAF` | FINRA Trading Activity Fee |
| `REG` | SEC Section 31 regulatory fee |
| `CAT` | Consolidated Audit Trail fee |

Rates are set by the regulators and change; they are deliberately **not**
tabulated here, because nothing in this codebase can use them. These rows carry
no `symbol` and are often batched across several trades, so they cannot be
attributed to an instrument — let alone a strategy — from the activity record
alone. That is backlog entry `B5-BL9a`.

## First reconciliation — run 2026-08-06 against 68 real in-kind `CFEE` rows

Method: for each in-kind `CFEE`, compute the fill it *implies*
(`|qty_delta| / 0.0025`) and ask whether a real buy fill of exactly that
quantity exists for that symbol. This avoids guessing a pairing — Alpaca puts no
order id on a `CFEE` — by testing the rate rather than the match.

| symbol | implied fill found | not found | buy fills available |
|---|---|---|---|
| `BTCUSD` | **37** | 9 | 48 |
| `ETHUSD` | **1** | 0 | 1 |
| `XRPUSD` | **0** | **21** | 21 |

**For the crypto this platform actually trades, the assumed 0.25% holds.** 38 of
47 BTC/ETH fees imply a fill that exists to nine decimal places — an exact hit,
not a tolerance. A naive nearest-preceding-fill pairing instead scored 39/68 with
every deviation *above* 0.25% and never below, and the outliers all collapsed
onto a single repeated order quantity: the signature of several fees competing
for one fill, i.e. a broken matcher rather than a different rate.

### The genuinely open finding: XRP is 0 for 21

`XRPUSD` fees match the assumed rate **zero times out of 21**, with 21 XRP buy
fills present to match against. That is systematic, not sampling noise, and it is
not explained.

It cannot affect us today: `XRP` is **not in `contracts/registry/instruments.yaml`**
(the registry holds `AAPL.US`, `SPY.US`, `SOXL.US`, `BTC-USD.X`, `ETH-USD.X`), so
`cfee_to_adjustment` rejects the symbol as unresolvable and the row never reaches
`position_adjustments`. The account carries XRP history from trading outside this
platform.

**Before XRP — or any new crypto — is added to the registry, this must be
explained.** Candidate hypotheses, none tested: those fills were maker (0.15%)
rather than taker; XRP fill `qty` is reported net of the fee rather than gross,
making the divisor wrong; or the pair carries a different schedule. Adding the
instrument without resolving it would let a mis-rated fee into the ledger.

### Still not reconciled

- The 9 unmatched `BTCUSD` rows. Most likely the same matcher weakness, but
  unproven — a fee-to-fill pairing that consumes each fill at most once would
  settle it.
- **Tiers 2–8 remain pure transcription.** No trade of ours has ever reached
  100,000 USD of 30-day crypto volume, so seven of the eight rows in the table
  above are unverified against this account and always will be at current size.

Tracked as `B5-BL9b`.

## Sources

- [Crypto Spot Trading Fees — Alpaca API docs](https://docs.alpaca.markets/docs/crypto-fees)
- [Alpaca Crypto Maker/Taker Fee FAQ](https://alpaca.markets/support/crypto-maker-taker-gmt-faq)
- [Alpaca Crypto LLC Fee Disclosure (PDF)](https://files.alpaca.markets/disclosures/library/AlpacaCryptoLLCFeeDisclosure.pdf)
- [Regulatory fees — Alpaca support](https://alpaca.markets/support/regulatory-fees)
