# F-26 order frames — provenance

Three REAL `GET /v2/orders…` responses from the Alpaca **paper** account,
captured 2026-10-15 in regular trading hours by the `paper-run` job on the
paper host (`deploy/runners/paper-run.sh`, scenario `f26`), run
[38744285239](https://github.com/johnathonfox/capybara-platform/actions/runs/38744285239).
- **Request:** the job's `curlimages/curl:8.10.1` pod sent a bracket BUY
  LIMIT for 5 AAPL at the bid (346.34; take profit 380.97, stop 311.71)
  through core-api's own `POST /orders`, as the service principal. It filled
  3 of 5 on the first attempt. The pod then cancelled it through `POST
  /positions/AAPL.US/cancel-orders`.
- **Read:** each frame was printed with the `frame` helper in
  `deploy/runners/paper-run/lib.sh`.
- **Keys:** they came from `trading-secrets` by `secretKeyRef` and never
  reached argv or the log.
- **Build:** core-api `d2ae466b955cc3a8b2fe6f5423940b3e58ab6742`.

Each body was copied from the job log's line after `== frame NAME`, with the
newline the helper's `echo` adds. Its sha256 matches the one the helper
printed beside it, which is the sha256 below.

| File | Frame | Read (UTC, about) | sha256 | What it is |
|---|---|---|---|---|
| `alpaca_orders_f26_partial.json` | `f26-partial` | 13:38:10 | `8cde6f5c…` | `/v2/orders:by_client_order_id?…&nested=true`: one object. The parent is `partially_filled`, 3 of 5 at 346.34. Both legs are `held` for 5. |
| `alpaca_orders_f26_canceled.json` | `f26-all-orders` | 13:38:16 | `2afdb14b…` | `/v2/orders?status=all&symbols=AAPL&limit=6&direction=desc`, the list the sweep reads. The parent is `canceled` at 13:38:12.027704Z with 3 filled. Both legs are `canceled` at 13:38:12.029642Z and 13:38:12.029662Z. Three older orders from 2026-10-14 follow. |
| `alpaca_orders_f26_rearmed.json` | `f26-all-after-sweep` | 13:38:57 | `add29e28…` | `…&limit=8&direction=desc`, 40 s later. It adds the sweep's stop: `…-prot-0`, `stop`, sell 3 at 311.71, `gtc`, `new`, created 13:38:36.676Z. |

Full sha256s:
- `alpaca_orders_f26_partial.json`: `8cde6f5c6fa8bad60aa924c9b918955ebf20f658556998efc4d5b57b88bf20af`
- `alpaca_orders_f26_canceled.json`: `2afdb14baa14e9e8bae7863f11ff210be09950b2e72022812c260fa5b9211bdc`
- `alpaca_orders_f26_rearmed.json`: `add29e28f436540017dc6a5c01cc56be4dcedb77e85fde38958b410122237b01`

**What the frames carry:**
- **The pairing key holds in both reads.** The nested read stamps
  `created_at` to the nanosecond (`13:38:01.20909377Z`), and the list read
  to the microsecond (`13:38:01.209094Z`). Within one response, parent and
  legs share it byte for byte, which is `plan::coverage`'s pairing key.
- **While the parent is partly filled, the take-profit is `held` too.** So
  neither leg is working, unlike a filled bracket (take-profit `new`, stop
  `held`; `F20_ORDERS_PROVENANCE.md`).

**Read by:** `tests/f26_frames_golden.rs`.

Never hand-edit any of these. A changed shape means a new capture: run `f26`
again, as the header of `.github/workflows/paper-run.yml` describes.
