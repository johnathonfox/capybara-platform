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

## Reconciliation — CLOSED 2026-08-06, 68 of 68

Every in-kind `CFEE` row on the account is reproduced **exactly** by:

```
fee = ceil(buy_qty × 0.0025, 9 decimal places)
```

| symbol | rows | reproduced |
|---|---|---|
| `BTCUSD` | 46 | **46** |
| `ETHUSD` | 1 | **1** |
| `XRPUSD` | 21 | **21** |
| **total** | **68** | **68** |

So tier 1's 0.25% taker rate is not merely corroborated by three round trips —
it accounts for every in-kind fee the broker has ever charged this account, to
the last decimal place. Pinned by `submit::fees` tests against real rows.

Two properties had to be measured; neither is in the documentation:

- **The fee rounds UP**, at 9 places. The broker rounds in its own favour.
- **The check must multiply, not divide.** `qty × rate == fee` works;
  `fee / rate == qty` does not, because dividing by 0.0025 amplifies the
  9th-place rounding by **400×**.

### Retraction: the "XRP anomaly" was my arithmetic, not Alpaca's

An earlier run of this reconciliation reported `XRPUSD` as **0 of 21** and
called it "systematic, not sampling noise, and unexplained", and warned that
adding XRP to the registry could let a mis-rated fee into the ledger. **That
was wrong and is withdrawn.**

The rate was correct the whole time. The check divided instead of multiplying,
and the 400× amplification pushed every XRP row outside a `1e-9` tolerance.
BTC rows mostly survived it only because their quantities are tiny enough that
the rounding is invisible — which is why the failure looked symbol-specific and
therefore looked like a property of XRP.

The tell was there and was misread: **every** naive deviation sat *above*
0.25% and never below. One-sided error is the signature of a rounding rule, not
of a different rate. It was noticed and attributed to a bad fee-to-fill pairing
instead.

No code ever consumed the wrong conclusion — `fees.rs` has always been
inert by design — so the cost was one incorrect entry in this file and in
`docs/BACKLOG.md`, both now corrected.

### Still not verified

**Tiers 2–8 remain pure transcription.** No trade of ours has reached 100,000
USD of 30-day crypto volume, and at single-operator size none ever will, so
seven of the eight rows above cannot be checked against this account. That part
of `B5-BL9b` is closed as *unverifiable*, not as *verified*.

## Sources

- [Crypto Spot Trading Fees — Alpaca API docs](https://docs.alpaca.markets/docs/crypto-fees)
- [Alpaca Crypto Maker/Taker Fee FAQ](https://alpaca.markets/support/crypto-maker-taker-gmt-faq)
- [Alpaca Crypto LLC Fee Disclosure (PDF)](https://files.alpaca.markets/disclosures/library/AlpacaCryptoLLCFeeDisclosure.pdf)
- [Regulatory fees — Alpaca support](https://alpaca.markets/support/regulatory-fees)
