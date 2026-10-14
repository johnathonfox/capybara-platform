# F-20 order frames — provenance

Four REAL `GET /v2/orders?…&nested=true&symbols=AAPL` responses from the
Alpaca **paper** account, captured 2026-10-14 during regular trading hours by
the `paper-run` job on the paper host (`deploy/runners/paper-run.sh`,
scenarios `f20` and `f20-controls`).
- **Request:** the job's `curlimages/curl:8.10.1` pod sent each order through
  core-api's own `POST /orders`, as the service principal.
- **Read:** it then printed the broker's frame with the `frame` helper in
  `deploy/runners/paper-run/lib.sh`.
- **Keys:** they came from `trading-secrets` by `secretKeyRef` and never
  reached argv or the log.
- **Build:** core-api `dba74bd599574f909bd6dc8a896ee3131238a0aa`.

The session holds no GitHub token and its network policy refuses the log
archive host. So each body was copied from the job log's line after `== frame
NAME`, the way `alpaca_positions_aapl_short.json` was, and stored with the
newline the helper's `echo` adds.
- **Copy check:** each copy was checked to be compact JSON that re-serialises
  to itself, with one key order across every order. The broker ids match the
  ones core-api returned (`202` bodies) and reported (`GET
  /positions/protection`) in the same run.
- **Future captures:** the `frame` helper now also prints a sha256 of the
  body, so they can be checked exactly.

| File | Run | Captured (UTC) | What it is |
|---|---|---|---|
| `alpaca_orders_f20_resting.json` | [38574609021](https://github.com/johnathonfox/capybara-platform/actions/runs/38574609021) (`f20`) | 13:46:47–13:47:01 | `status=open`. A 2-share long's re-armed stop (`…-prot-1`, plain, `new`). Beside it, Y: a bracket buy limit of 2 at 311, about 10% under the bid, `new`, with both legs `held` (take-profit 380.11, stop 293.72). |
| `alpaca_orders_f20_oto_filled.json` | [38575606308](https://github.com/johnathonfox/capybara-platform/actions/runs/38575606308) (`f20-controls` A) | 13:53:1x | `status=all&after=…`. A market OTO buy of 1, `filled` at 345.54. Its stop leg at 325.47 went `new`. |
| `alpaca_orders_f20_bracket_filled.json` | 38575606308 (B) | 13:54:3x | `status=all&after=…`, read 70 s after the fill, past a sweep pass. A market bracket buy of 1, `filled` at 345.64: the take-profit at 365.63 is `new` and the stop at 325.58 is `held` (the OCO pair). |
| `alpaca_orders_f20_oto_resting.json` | 38575606308 (C) | 13:54:4x | `status=open`. An OTO buy limit of 1 at 311.11, `new`, with its stop leg at 293.83 `held`. |

**What the frames carry:**
- Every advanced order (`order_class` `bracket` or `oto`, on the parent and
  each leg) shares one `created_at` with its legs, byte for byte. That is
  `plan::coverage`'s pairing key.
- Each member also carries a shared `group_id` and its `group_role` (`entry`,
  `take_profit`, `stop_loss`). Neither field is in the 2026-07-15 capture
  (`alpaca_orders.json`), and core-api does not read them.

**Read by:** `tests/f20_frames_golden.rs`.

Never hand-edit any of these. A changed shape means a new capture: run
`f20` and `f20-controls` again, as the header of
`.github/workflows/paper-run.yml` describes.
