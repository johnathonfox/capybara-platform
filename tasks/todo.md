# F-3 (partial): operator-requested extended-hours orders

**Decision (operator, 2026-08-16):** equities may trade pre-market and
after-hours, but **only when the operator asks for it, per order**. Bots and
the factory never get it — the backtester cannot honestly judge a fill in a
thin book, which is the part of `F-3` that stays deferred.

**Alpaca's actual constraints** (confirmed from docs, not memory):
`extended_hours: true` requires `type: limit` with a limit price, and
`time_in_force` of `day` **or** `gtc` — anything else is rejected by the
broker. Sessions: pre-market 04:00–09:30 ET, after-hours 16:00–20:00 ET
(Alpaca also runs an overnight session 20:00–04:00).

## Tasks

- [x] 1. `OrderRequest.extended_hours: bool`, `#[serde(default)]` → false.
      Absent means regular hours, exactly as today.
- [x] 2. Risk validation (`risk/validate.rs`), all as violations so the
      rejection names its reason:
      - `extended_hours` with a non-`limit` type
      - `extended_hours` with a `time_in_force` outside {day, gtc}
      - `extended_hours` on a crypto instrument (24/7; the flag is meaningless
        and would otherwise read as though it did something)
- [x] 3. Bots may not set it. The risk engine deliberately never sees the
      caller — `strategy_id` is documented as metadata that MUST NOT influence
      risk evaluation — so this is enforced in `submit/http.rs` on the
      authenticated role: a `service` principal sending `extended_hours: true`
      is **rejected with a message**, never silently unset.
- [x] 4. `submit/order.rs`: emit `extended_hours` in the Alpaca body for
      equities when set. Crypto never carries it.
- [x] 5. Web UI order ticket: a checkbox, off by default on every order,
      shown for equities only and enabled only for a limit order.
- [x] 6. Tests: validator cases per rule above, payload mapping, and the
      service-principal rejection.
- [~] 7. **Live paper run** — PARTIAL, see below. (mandatory — order path). Place an equity limit
      order with `extended_hours: true` priced away from the market, confirm
      the broker accepts it and echoes the flag, then cancel and leave the
      account flat.

## Deliberately NOT in this slice

- **Marketability and freshness stay skipped outside RTH.** They already skip
  when `market_open` is false, and `market_open` comes from the broker clock,
  which reads closed during extended hours. Turning them on there would judge
  a thin extended-hours book with an RTH-shaped rule and produce false
  rejections. Recorded rather than changed.
- **Per-session slippage/fees, backtest fill realism, and a session field on
  the spec.** These are the bot half of `F-3` and stay open.

## Live run: what is proven, and the one gap

Proven against the paper account, 2026-08-16:

- A **service token** asking for `extended_hours` is refused `403
  {"error":"extended_hours may only be requested by an authenticated
  operator"}` through the real `/orders` path.
- An **ordinary bot order** on the same path still returns `202` — the change
  is narrow. (Placed and cancelled.)
- **Alpaca accepts the exact body the mapper builds** — `{"symbol":"AAPL",
  "type":"limit","time_in_force":"day","extended_hours":true,...}` came back
  `status=pending_new` with `extended_hours=True`. Cancelled; account flat
  (0 orders, 0 positions).

**Not proven:** an order placed by a HUMAN session travelling the whole path
(browser → web-ui → core-api → Alpaca). That hop needs an authenticated
operator session, which this session does not hold — obtaining one would mean
either the operator's own credentials or mutating the auth tables, neither of
which is mine to take. The operator can close it by placing one extended-hours
limit from the ticket at http://localhost:8080.
