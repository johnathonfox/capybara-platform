# Sub-project C — Pre-trade risk engine (design)

Phase 2, slice C. Companion to A (broker ingestion) and B (OMS state machine).
This spec covers **C only**.

## Purpose

The pure, proptest-hardened validator that decides **Accept / Reject** for a
proposed order before it is submitted to the broker — the component "where a
missed edge case costs money." It sits in the one order path
(gateway → OMS → **risk** → Alpaca), before submission (slice D). Deterministic;
no LLM ever touches it.

Grounded in the legacy order-validator bugs (docs/legacy/LESSONS.md §2): the
blank stop-loss-limit crash, the stop-limit marketability false-reject, the
bracket-leg class normalization, and the skip-quote-checks-on-full-closure rule.

## Scope decisions (YAGNI + independent-shippability)

1. **Pure engine, no wiring, no DLQ.** C delivers a self-contained library —
   types + validators + `evaluate` — that the gateway/submission arm (D) will
   call. The rejection **DLQ** (persisting rejected orders for audit) belongs
   with the reject *producer*; no producer exists yet (gateway/D are later
   slices), so building the sink now is speculative. `Decision::Reject(Vec<
   Violation>)` **is** the reject contract D's DLQ will record. Deferred, not
   dropped.
2. **R:R-from-geometry recompute is out of scope** — it is about *LLM-stated*
   numbers (a model inflating risk/reward to clear a gate; LESSONS §5) and
   belongs to the phase-4 strategy-spec promotion gate. Manual orders have no
   stated R:R. C validates order **shape, marketability, and size**, not
   strategy quality.
3. **`OrderRequest` is a serde DTO, not a proto/topic.** Order intake is
   gateway → core-api over HTTP, not a Kafka topic, so the request is a plain
   serde struct. No new proto, no new topic. Money is decimal strings validated
   into `rust_decimal` (never float).

## Location

A new `risk` module in `core-api`, sibling to `oms`:

```
core-api/src/risk/
  request.rs    OrderRequest DTO + leg types
  context.rs    MarketContext + Touch + RiskLimits
  decision.rs   Decision + Violation + violation codes
  validate.rs   evaluate() + the validator suite
```

`core-api/src/risk.rs` declares the submodules; `lib.rs` adds `pub mod risk;`.
`proptest` is added as a dev-dependency (already in `[workspace.dependencies]`).

## Types

### `OrderRequest` (request.rs)

A serde struct — the proposed order. Money/qty are decimal **strings** on the
DTO (as they arrive from the web/HTTP boundary), parsed to `Decimal` inside the
validators.

- `instrument_id: String` (canonical, e.g. `AAPL.US`)
- `side: String` ("buy" / "sell")
- `order_type: String` (market / limit / stop / stop_limit)
- `order_class: String` (simple / bracket / oco / otoco)
- `qty: Option<String>`, `notional: Option<String>` (exactly one)
- `limit_price: Option<String>`, `stop_price: Option<String>`
- `take_profit: Option<TakeProfit { limit_price: String }>`
- `stop_loss: Option<StopLoss { stop_price: String, limit_price: Option<String> }>`
  — `limit_price` **optional**: `None` is a valid plain-stop leg (the f60e356
  crash was a null here); it must never be a rejection or a panic.
- `time_in_force: String` (day / gtc / …) — validated for presence only here;
  asset-class rules (crypto GTC) are slice D.
- `is_bracket_child: bool` — set by the caller when validating a generated child
  leg; such legs bypass marketability/freshness (LESSONS §2).

### `MarketContext` (context.rs)

The injected facts the validators need — the caller (D/gateway) sources these
from the Redis last-value cache and the market calendar; the engine stays pure.

- `quote: Option<Touch>` where `Touch { bid: Decimal, ask: Decimal, ts_ns: i64 }`
- `market_open: bool` (full-closure flag; drives skip_quote_checks)
- `now_ns: i64` (for freshness)
- `limits: RiskLimits { max_notional: Decimal, max_qty: Option<Decimal> }`
- `max_quote_age_ns: i64`

### `Decision` (decision.rs)

- `enum Decision { Accept, Reject(Vec<Violation>) }`
- `struct Violation { code: ViolationCode, message: String }` — a stable code
  (enum) plus a human message. `evaluate` collects **all** violations (not
  fail-fast) so the UI can show everything wrong at once.
- `ViolationCode`: `Malformed`, `UnknownInstrument`, `BadSize`, `MissingPrice`,
  `Marketable`, `StaleQuote`, `ExceedsNotional`, `ExceedsQty`, `BadBracketLeg`.

## `evaluate` (validate.rs)

```
evaluate(request: &OrderRequest, ctx: &MarketContext, registry: &Registry) -> Decision
```

Runs each validator, concatenating violations; `Accept` iff none fire. Pure and
**total** — arbitrary/garbage input yields a `Reject`, never a panic (proptest
enforces this).

### Validators

1. **well_formed** — `instrument_id` resolves in the registry (`registry.get`);
   `side ∈ {buy, sell}`; exactly one of `qty`/`notional` present and parseable to
   a **positive** `Decimal`; `order_type` known; price-presence matches type
   (`limit`⇒`limit_price`, `stop`⇒`stop_price`, `stop_limit`⇒both, `market`⇒
   neither required); every present money field parses. → `Malformed` /
   `UnknownInstrument` / `BadSize` / `MissingPrice`.
2. **bracket_legs** — for `bracket`/`oco`/`otoco`: `take_profit.limit_price`
   present and positive; `stop_loss.stop_price` present and positive;
   `stop_loss.limit_price` **optional** — when present it must parse and be
   positive, when absent the leg is a valid plain-stop (no violation). →
   `BadBracketLeg`.
3. **marketability** — applies **only** to a plain `limit` order that is not a
   bracket child, when `market_open` and a `quote` is present. A buy `limit`
   with `limit_price >= ask`, or a sell `limit` with `limit_price <= bid`, is
   immediately marketable → `Marketable`. All other types (market, stop,
   stop_limit), bracket children, market-closed, and no-quote **skip** (LESSONS
   §2: the stop-limit false-reject).
4. **freshness** — when `market_open` and a `quote` is present: `now_ns -
   quote.ts_ns > max_quote_age_ns` → `StaleQuote`. Market **closed** ⇒ skip (the
   last quote is an intentionally-stale prior close; rejecting would block all
   pre-open queuing — LESSONS §2). Bracket children skip.
5. **size_limits** — estimated notional = `notional` if given, else `qty ×
   reference_price` (limit_price, else quote mid, else stop_price; since
   2026-10-11 a two-sided quote's higher side `max(bid, ask)` instead of its
   mid, raised to the stop for a `stop` order, and no price from a quote with a
   side at or below zero: BACKLOG `F-30`; a sell's limit is raised to that
   higher side, since a sell below the market trades at the market: `F-32`). `>
   max_notional` → `ExceedsNotional`. When `qty` and `max_qty` are both present
   and `qty > max_qty` → `ExceedsQty`.

## Testing

- **Unit (AAA), per validator**, including the exact LESSON regressions:
  - a `bracket` with `stop_loss{stop_price, limit_price: None}` **Accepts** (no
    crash, no `BadBracketLeg`).
  - a `stop_limit` whose `limit_price` is through the current touch **Accepts**
    (marketability skips); a plain `limit` at/through the touch **Rejects**
    (`Marketable`).
  - a stale quote **skips** when `market_open == false`, **rejects**
    (`StaleQuote`) when open.
  - an order over `max_notional` **Rejects** (`ExceedsNotional`).
  - unknown instrument, zero/both/neither qty·notional, missing type price →
    the matching codes; multiple simultaneous violations all reported.
- **proptest** (the money-critical component):
  - `evaluate` never panics on arbitrary strings in any field (totality).
  - a well-formed in-limits `market` buy on a known instrument with a fresh
    quote always `Accept`s.
  - `marketability` never contributes a violation when `order_type != "limit"`.
  - `Reject` violation sets are deterministic (same input → same codes).

## Out of scope (later slices)

Order intake / HTTP handler + the rejection DLQ sink + submission to Alpaca +
rate pacing + asset-class order rules (crypto GTC, `min(ledger, available)`) —
all slice D. Market-context sourcing (Redis last-value, calendar) is D/gateway
wiring. Auth (F), gateway (G), UI (H). Strategy-spec R:R promotion gates
(phase 4).

## Definition of done

`fmt` / `clippy -D warnings` / `test --workspace` / `validate_contracts` green;
every validator unit-tested with its LESSON regression; proptest suite green;
`evaluate` proven total (no panics) over arbitrary input.
