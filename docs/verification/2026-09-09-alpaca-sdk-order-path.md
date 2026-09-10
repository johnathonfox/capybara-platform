# The order path on `alpaca-rs-client`, verified live (paper)

**Date:** 2026-09-09 · **Account:** `PA34F0YHZ7B7` (Alpaca **paper**) · **Cluster:** k3d, armed

The submit path was migrated from hand-rolled HTTP onto `alpaca-rs-client`
0.2.0. A green `cargo test`, clean clippy and a passing wire-shape assertion are
NOT evidence for this platform — all three have passed while every authed route
crashed. So the migrated binary was deployed and made to place a real order.

## What was run

Deployed the migrated `core-api` to k3d (`SUBMIT_ENABLED=true`,
`ALPACA_CRYPTO_ENABLED=true`, `RECONCILE_ENABLED=true`), then drove
`POST /orders` and `POST /positions/{id}/close` as a service principal.

Crypto deliberately: it fills in-session, so a round trip is observable now
rather than at the next open.

## The buy, at the broker

`POST /orders` → **HTTP 202**, broker id `f1c229be-406b-474a-ac71-4fe4141865c4`.

| Field | Value | What it proves |
|---|---|---|
| `status` | `filled` | the path works end to end through the SDK |
| `time_in_force` | **`gtc`** | crypto still FORCED to GTC — the request asked for `day`, and Alpaca rejects DAY for crypto |
| `notional` / `qty` | `12` / `null` | the notional path survived; it was not coerced into `qty` |
| `client_order_id` | `capy-0f716f48-…` | our minted idempotency key carried through the typed field |
| `symbol` | `BTC/USD` | slashed venue symbol from the registry |
| `extended_hours` | `false` | crypto never carries the flag — there is no session to extend |
| fill | `0.000150538 @ 78165.232` | |

Those are exactly the asset-class rules the hand-rolled body builder existed to
enforce. They are now enforced by typed construction, and the wire says they
survived.

## The close

`POST /positions/BTC-USD.X/close` → **HTTP 202**, broker id
`37b608e0-4e80-4e12-8e5f-7416988e5bb5`, `filled`, `gtc`.

Sold `0.000150161` against a bought `0.000150538`. The difference is the
**fee-shave**: a notional crypto buy is charged in kind, so a close must sell
`min(ledger_qty, broker qty_available)` or be rejected for insufficient balance.
That rule survived the migration too.

## Reconcile

Both orders landed in `oms_orders` with fills matching the broker to the cent:

```
INSTRUMENT  SIDE  STATUS  FILLED       AVG_PX     ORIGIN
BTC-USD.X   2     4       0.000150161  78067.2    1
BTC-USD.X   1     4       0.000150538  78165.232  1
```

## Account left as found

- **0 BTC positions** — the test position was opened and closed.
- **1 SOXL long (qty 9)** with a resting protective `sell stop`, `accepted`.
  NOT a test artifact: the `soxl-long-only` bot opened it during the session,
  and it is guarded, which is principle 6 doing its job. Left alone
  deliberately — flattening another actor's protected position would be the
  more dangerous act.

## Not covered by this run

- The **equity** submit path (market closed; crypto was used precisely because
  it fills now). The asset-class branch is exercised by unit tests, not by this
  order.
- The **bracket** path — no bracket was placed here.
- The **short** path.
- WebSocket ingest (`broker_stream`, market data) is still hand-rolled; it was
  not part of this slice.

---

# Both WebSocket streams on the SDK, verified live (paper)

**Same day, after the REST slices.** `feed-handlers` migrated onto
`alpaca-rs-client` 0.2.2 and deployed to k3d.

## All three streams authenticate

```
broker order feed starting        wss://paper-api.alpaca.markets/stream
feed authenticated and subscribed symbol_count=5   (equities, SDK)
feed authenticated and subscribed symbol_count=2   (Alpaca crypto, SDK)
broker feed authenticated and listening            (trading stream, SDK)
crypto venue subscribed                            (coinbase/kraken, NOT the SDK)
```

No warnings, no errors.

## Market data flows, and money stayed exact

`feed_trades_produced_total 3` — the Alpaca stream is producing. It read zero
for the first minute, which was worth checking rather than assuming: Alpaca's
crypto feed is far lower-volume than Coinbase, and the equity market was closed
(19:42 ET), so an early zero is expected rather than a regression.

Bars written while the migrated stream was running:

```
BTC-USD.X  close 78211.6          volume 0.000406
ETH-USD.X  close 2465.297176675   volume 0.006773038
```

**Correction (same day).** An earlier version of this paragraph claimed
`2465.297176675` "does not survive a round trip through `f64`" and offered it as
proof. That is WRONG, and it was caught by writing the control assertion for the
library's own test: Rust prints the shortest string that maps back to the same
double, so a real price like this one prints identically whether it came from a
`Decimal` or an `f64`. `to_string` cannot expose the loss. It takes ~19
significant digits (`1234567890123456789`) before the nearest double prints
differently — which is the value the library test uses.

So this bar is evidence that data flowed and decoded, NOT that it avoided f64.
The actual guarantee is structural rather than observational: `handle_batch`
receives the raw wire text and parses it with `Decimal::from_str_exact`, and the
SDK's parsed batch is discarded, so no price passes through the typed stream
models at all. The exactness itself is proven in the library, against a value
f64 genuinely cannot hold.

## The broker stream carries order updates

Placed a live paper order through the migrated core-api:

- `POST /orders` → 202, broker id `1d59ae63-8c7d-467e-9ff9-e5c7932b9624`
- **`feed_broker_updates_produced_total 3`** — the full lifecycle
  (`pending_new` → `new` → `fill`) came through `TradingStream::next_with_raw`
- `oms_orders`: `BTC-USD.X` filled `0.000137878 @ 78255.21`

Closed afterwards; no BTC position remains. The SOXL long is the bot's, guarded
by a resting stop, deliberately untouched.

## Why `next_with_raw` and not `next`

Both streams use the raw half, for two different reasons:

1. **Captures must be verbatim.** The capture writer feeds the golden-fixture
   pipeline, and a re-serialization drops every field the SDK does not model —
   fixtures that stay green while real frames fail.
2. **Money is never a float.** The SDK's *stream* models use `f64`
   (`StreamTrade::price`, `StreamQuote::bid_price`, `StreamBar::open`), unlike
   its *trading* models, which use `Decimal`. Reading the parsed batch would
   have routed every trade price through a float.

All three golden replays (`golden_replay`, `golden_broker_replay`,
`crypto_trades_golden`) still pass unchanged — real captured frames decode
identically after the transport swap.

---

# Reconcile on SDK types, verified live (paper)

**Same day, after the stream slices.** `convert.rs` migrated onto
`alpaca_rs_client::trading::models::Order` (`alpaca-rs-client` 0.3.0) and
deployed to k3d.

## The risk this run existed to retire

The SDK's `Order` requires ten fields (`asset_id`, `asset_class`,
`time_in_force`, `extended_hours` among them) where the hand-rolled struct
defaulted everything. Unit tests could not settle whether REAL orders carry all
ten — the fixtures were hand-written, and making them pass proves only that the
fixtures were fixed.

First sweep after deploy:

```
SweepStats { orders_seen: 9, updates_emitted: 9, pending_submitted: 0, pending_failed: 0 }
```

**Nine real broker orders read, nine updates emitted — every one parsed.** Zero
malformed, zero parse errors, zero ERROR lines.

## Sustained

Seven sweeps over the following six minutes:

```
7 x SweepStats { orders_seen: 9, updates_emitted: 0, pending_submitted: 0, pending_failed: 0 }
```

`updates_emitted: 0` is the CORRECT reading, not a failure: updates are
content-addressed on the broker's own `updated_at`, so an unchanged order
re-emits nothing. A non-zero number here every minute would mean the key was
unstable.

The funding/adjustment ingest, which reads the broker on the same tick, stayed
clean throughout: `AdjustmentStats { seen: 5, inserted: 0, skipped: 5, errors: 0 }`.

16/16 pods Running.

## Not covered

The two behaviour changes recorded in the commit are asserted by unit tests, not
by this run, because neither occurs in healthy traffic: a vendor omitting a
required field, and an unparseable `updated_at`. Both were deliberately chosen
to fail loudly rather than silently, and `order_ref` still recovers identity in
the second case.

---

# The last hand-rolled REST code retired, verified live (paper)

**Same day.** `latest_quote` and the REST backfill moved onto the SDK
(`alpaca-rs-client` 0.3.1) and deployed to k3d.

## The quote path, proven positively

`latest_quote` feeds risk validation, so the question is not "did it error" — a
failure degrades silently to no-quote — but "did a real touch reach the
validator".

`marketability` only fires on a plain `limit` order **when a quote is present**,
and it flags a limit already through the touch. So an immediately-marketable
limit is a positive discriminator: it can only be refused if the quote arrived.

```
POST /orders  BTC-USD.X buy limit 200000 (market ~78k)
→ HTTP 422
{"status":"rejected","violations":[{"code":"marketable",
  "message":"plain buy limit 200000 is immediately marketable vs touch 78130.15/78130.16"}]}
```

**The refusal quotes the live touch** — `78130.15/78130.16`, exact decimals
fetched through the SDK's crypto data client and carried into the validator.
That is the whole path: SDK → `Touch` → `MarketContext` → `validate`.

A first attempt used a buy limit BELOW the market and was accepted, which is
correct and proves nothing: the check flags marketable limits, not unmarketable
ones. Recorded because the accepted order looked like evidence and was not.

## Error mapping, incidentally confirmed

The same run produced a broker refusal through the SDK:

```
place_order: alpaca returned 403: {"code":40310000,"message":"cost basis must be >= minimal amount of order 10"}
```

Status and body both survive `From<alpaca_rs_client::Error>` intact, which is
what the submit path branches on.

## Streams and order path still healthy

All three streams authenticated after the redeploy; `feed_trades_produced_total`
advancing; a market order filled and closed; 16/16 pods Running.

## Account left as found

No BTC position. The SOXL long is the bot's, guarded by a resting stop, left
alone.

## Not covered

The REST **backfill** did not fire during this window — it runs on reconnect
after a gap, and the streams stayed up. Its normalization is covered by unit
tests over real-shaped trades, and its paging by the library's `expect(1)` test,
but the live path is unexercised. Worth watching on the next reconnect.
