# An oversized qty no longer panics the overnight gap check (#92) — verified 2026-09-16

Live on k3d (ARMED, Alpaca paper), operator session, `POST /orders`
`SOXL.US buy limit qty=79228162514264337593543950335` (`Decimal::MAX`).
SOXL has gap stats (`p1 = -13.51%`, 746 samples).

| core-api image | limit | result |
|---|---|---|
| `combo8486-1789581906` (before) | 1.00 | 422 `exceeds_notional` — MAX × 1 × 0.135 does not overflow |
| `combo8486-1789581906` (before) | 10.00 | **connection closed without response**; log: `tokio-rt-worker panicked at rust_decimal-1.42.1/src/arithmetic_impls.rs:232:18` |
| `gap92-1789591218` (`sha256:81bb4e28…`, sole running pod) | 10.00 | 422 `exceeds_notional: estimated notional overflows`; WARN `operator order exceeds the overnight gap budget; allowed` `worst_case=10704290671123642468442027293 budget=1605.1215`; 0 panics |

The operator path is the one that reaches the risk engine after a breach (a bot
is refused at the gap check with `overnight_gap_exceeds_daily_kill`), so it
shows both halves: the check saturates to a breach, and the order still gets
the risk engine's clean rejection.

Broker after every attempt: `order not found` for the client_order_id,
0 open orders, 0 positions. The account was left flat.

Unit: `an_unrepresentable_position_is_a_breach_not_a_panic` panics inside
`rust_decimal` when `evaluate` is reverted to `*`.
