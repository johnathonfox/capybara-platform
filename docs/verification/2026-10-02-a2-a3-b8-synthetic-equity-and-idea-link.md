# A2 / A3 / B8: unregistered US equities open, refuse and close live; an order records its idea

**2026-10-02.** Alpaca **paper**. Refusal checks at 05:12–05:20 UTC (market
closed; no order reached the broker). Fills at 13:42–13:47 UTC (regular
session). Verdict: **PASS** for A2, A3 and B8.

## Rig

- `core-api` built from `feat/b8-order-idea-link` @ `b23235a` (A2 `6f63c08` +
  A3 `2eba833` + B8), `cargo run`-equivalent binary, local recipe: plain
  `docker run` Postgres/Redis/Redpanda, `AUTH_ENABLED=true`,
  `SUBMIT_ENABLED=true`, `SUBMIT_MAX_NOTIONAL=5000`, reconcile every 5 s.
  `SUBMIT_DYNAMIC_EQUITIES` toggled per step (process restarted each time).
- Operator principal: the `admin` session from `/auth/login` (MFA bypass is
  on because the broker base is the paper host; core-api logs that).
  Service principal: `BOT_SERVICE_TOKEN` bearer.
- Instrument: `F.US` (Ford). Not in `contracts/registry/instruments.yaml`;
  Alpaca lists it `active`, `tradable`, `us_equity`.
- Web UI for the B8 submit: `services/web-ui` from
  `feat/b9-load-idea-into-ticket` (see the companion A4/B9 record).

## A3: who may open an unregistered equity

| # | Flag | Principal | Order | Result |
|---|---|---|---|---|
| 1 | off | operator | buy 1 `F.US` limit 5 | 422 `not_tradable` "not in the instrument registry; opening it needs an operator order with SUBMIT_DYNAMIC_EQUITIES on" |
| 2 | off | service token | same | 422 `not_tradable`, same message |
| 3 | off | operator | buy 1 `ZZZQX.US` | 422 `not_tradable`, same message (the flag is checked before any broker lookup) |
| 4 | on | service token | buy 1 `F.US` | 422 `not_tradable` — service principals never open one, flag or not |
| 5 | on | operator | buy 1 `ZZZQX.US` | 422 `not_tradable` "the broker does not list it" (asset lookup 404, fail closed) |
| 6 | on | operator | buy 1 `F.X` | 422 `unknown_instrument` (not the `SYM.US` grammar) |
| 7 | on | operator | **buy 1 `F.US` market** | 202, `capy-44b6460f-…` / broker `753cad40-…`, **filled 1 @ 12.14** |
| 8 | off | operator | buy 1 `F.US` market | 422 `not_tradable` while holding the position |

Rows 1–6 ran with the market closed and none reached Alpaca.

## A2: reads and exits on an unregistered equity

- After row 7, `GET /positions` returned
  `{"instrument_id":"F.US","qty":"1","avg_price":"12.14"}`. Before A2,
  `map_positions` dropped any equity it could not map, so this row was missing.
- `GET /orders` showed the fill as `F.US`, `FILLED`, `avg_fill_px 12.14`.
  Reconcile converted the broker's `F` back to `F.US`.
- **Close with the flag off:** `POST /positions/F.US/close` returned 202
  `capy-405adb27-…` / broker `2a9428c2-…`, which **filled sell 1 @ 12.13**.
  `GET /positions` then had no `F.US` row. Exits never consult the opening
  gate (DECISIONS 20).
- **Cancel:** `POST /positions/F.US/cancel-orders` returned
  `{"canceled":1,"failed":0}` for the B8 bracket below. Alpaca shows the
  parent and both legs `canceled`.
- **Not run:** account-wide flatten and panic. See "Account state" below for
  why.

## B8: the order records its idea and the idea becomes `submitted`

The test ideas were seeded by hand into the throwaway local database with
`status = analyzed`, `requested_by = b9-live-check` and the status reason
"TEST IDEA: hand-seeded …, not committee output". No LLM ran. Each idea was
loaded through the web UI and submitted there as a 2-share bracket.

1. **First idea (`idea_3d2a79ab…`), entry 12.15.** The risk engine rejected
   the order as "marketable — plain buy limit 12.15 is immediately marketable
   vs touch 12.11/12.12". That rejection is the existing marketability gate;
   B8 changes nothing in risk.
   - `order_submissions` stored the row `capy-22b0030b-…` with
     `idea_id = idea_3d2a79ab…` and `status = rejected`.
   - The idea stayed `loaded`, not `submitted`: it only moves once the broker
     accepts the order.
   - Dismissed afterwards.
2. **Second idea (`idea_5051fc57…`), entry 12.13** (the bid at that moment),
   stop 11.64, target 13.10, $30 → 2 shares.
   - The web UI got `Order placed. capy-a649f4de-…`, broker `c620b451-…`.
   - Alpaca has a `bracket` buy with 2 @ 12.13 limit, a take-profit leg at
     13.10 and a stop leg at 11.64.
   - `order_submissions` row: `idea_id = idea_5051fc57…`, `status = submitted`.
   - `trade_ideas` row: `status = submitted`, `loaded_at 13:45:39`,
     `submitted_at 13:45:43`.
   - The entry did not fill within 75 s. It was cancelled through core-api
     (the A2 cancel above).

## Account state

- **This run left no `F` position or order.**
- Another `capy-` client was trading `SOXS` on the same paper account during
  the run. This session did not place those orders:
  - 13:36:31 bracket buy 36, later stopped out at 28.90;
  - 13:46:41 bracket buy 37, still open.
  Because of that, this session did not touch them and did not use flatten or
  panic, which act account-wide.
- At 13:48 UTC the account held **37 SOXS with its working bracket**. Neither
  belongs to this run.
- Principle 9 applies: account-level facts are not partitioned per client, so
  a second process on the paper account is visible to every view.
