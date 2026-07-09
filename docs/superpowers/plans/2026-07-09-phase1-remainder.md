# Phase 1 remainder — implementation plan

> Autonomous completion of the remaining Phase 1 (data spine) PLAN.md tasks.
> Designs are derived from `docs/architecture/OVERVIEW.md` (settled records, not
> re-derived). Each task = its own stacked branch, one PLAN.md task per PR.

**Global constraints (every task):** money never a float (`marketdata::decimal`
→ `Decimal` → decimal-string on wire); every market message carries
`ts_event_ns`+`ts_recv_ns`+per-source `seq`; no config constants in code (env
via `common::config`); no secrets in code/manifests; `thiserror` in libs,
`anyhow` only at binary edges; contracts additive-only; vendor APIs only from
feed-handlers/batch jobs; **one normalizer** — replay and the live feed share
the exact decode path; golden fixtures are captured REAL wire frames, never
hand-written. Gate: `cargo fmt --all --check`, `cargo clippy --workspace
--all-targets -- -D warnings`, `cargo test --workspace`, `check_proto_additive.py`,
`validate_contracts.py`.

Branch stack (each off the previous): `phase-1-timescale-writer` → **capture** →
**replay** → **crypto** → **rest-backfill** → **golden**.

---

## R1 — Raw-payload capture + shared decode  (branch `phase-1-capture`)

PLAN task: "Raw-payload capture: tee vendor frames as NDJSON to object storage".
Also does the refactor that makes replay share the feed handler's normalizer.

**New `crates/marketdata/src/capture.rs`** — the NDJSON capture format shared by
the feed-handler tee and `tools/replay`:
- `CapturedFrame { source: String, ts_recv_ns: i64, payload: String }`
  (`serde` Serialize/Deserialize). `payload` = the raw websocket Text frame
  verbatim; `ts_recv_ns` = our receive clock at capture time (replay stamps it
  as `ts_recv` so replayed messages match, and it drives 1x pacing); `source`
  selects the normalizer on replay.
- `to_ndjson_line(&self) -> String`, `from_ndjson_line(&str) -> Result<Self,
  serde_json::Error>` (one JSON object per line).
- `CaptureWriter` over `BufWriter<File>`: `create(path)`, `write_frame(&frame)`
  (line + `\n`, flush per frame — capture favors durability over throughput).
- Unit tests: round-trip a frame; writer produces a readable NDJSON file.

**Extract the decode into `crates/marketdata/src/alpaca.rs`** (one normalizer):
- `struct BatchDecode { trades: Vec<Trade>, unknown: u64, malformed: u64 }`
- `decode_trade_batch(text: &str, registry: &Registry, ts_recv_ns: i64) ->
  BatchDecode` — parse the JSON array; for each element with tag `T=="t"`, parse
  `AlpacaTrade` then `normalize_trade(&frame, registry, ts_recv_ns)`; collect
  `Ok(Some)` into `trades`, count `Ok(None)` (unknown symbol) as `unknown`,
  count parse/normalize errors as `malformed`; an unparseable array → `malformed
  = 1`, empty trades. Non-`t` control frames are skipped silently.
- Unit tests: a batch with a known trade + an unknown-symbol trade + a control
  frame → 1 trade, unknown=1; malformed element counted; ts_recv_ns threaded
  through to the emitted Trade.

**Refactor `services/feed-handlers/src/stream.rs`:** replace `handle_batch`/
`handle_one`/`produce_trade` with a call to `decode_trade_batch`, then produce
each returned trade and add `unknown`/`malformed` to the existing
`M_UNKNOWN`/`M_NORMALIZE_ERR` counters (behavior-preserving; existing stream
tests stay green). Keep the `Tag`/`expect_ok`/`reject_errors` handshake code.

**Capture tee in feed-handlers:** `FeedConfig` gains `capture_path:
Option<String>` from `CAPTURE_PATH` (unset = disabled). `run` opens a
`CaptureWriter` if set; `stream_frames` writes a `CapturedFrame{source:"alpaca",
ts_recv_ns: now, payload: text}` for each Text frame BEFORE decoding. Add
`feed_frames_captured_total`. Disabled path unchanged.

Verify: `cargo test -p marketdata -p feed-handlers`; workspace clippy/fmt.

---

## R2 — tools/replay  (branch `phase-1-replay`)

PLAN task: "tools/replay: play captures onto the local bus at 1x or Nx speed".

`tools/replay` reads a capture NDJSON and republishes onto the bus via the SAME
decoder, so replay -> identical trades -> identical candles.
- Config (env): `KAFKA_BROKERS`, `REPLAY_PATH` (capture file), `REPLAY_SPEED`
  (`1`=realtime by `ts_recv_ns` deltas, `N`=Nx faster, `0`/`max`=as fast as
  possible; default `max`), `REPLAY_SOURCE_FILTER` (optional).
- For each `CapturedFrame` with `source=="alpaca"`: `decode_trade_batch(payload,
  registry, frame.ts_recv_ns)` -> produce each Trade (Producer keys by
  instrument_id). Pace between frames by `ts_recv_ns` delta / speed (skip pacing
  in max mode). Log a summary (frames read, trades produced).
- `src/pace.rs` — pure `fn delay_ns(prev_ns, cur_ns, speed) -> u64` (0 in max
  mode; clamps negative deltas to 0) — unit-tested.
- Reader iterates NDJSON lines (skip blank; a bad line is logged+counted, not
  fatal). Unit test: a 2-frame in-memory capture -> the expected Trades via the
  shared decoder (no broker needed for the decode assertion).
- Replace the `tools/replay` stub `main.rs`; wire `just replay <capture>` if the
  justfile stub points here.

Verify: `cargo test -p replay`; a local E2E (throwaway Redpanda): capture a
short NDJSON -> replay -> consolidator -> assert bars.

---

## R3 — Crypto consolidator  (branch `phase-1-crypto`)

PLAN task: "Crypto: Coinbase/Kraken/Binance websockets → consolidator →
`md.crypto_mid.v1` with venue-deviation vs the Alpaca crypto quote".
OVERVIEW: size-weighted global mid + venue deviation, 2-of-3 quorum, Binance
quotes USDT folded via USDT/USD.

- **Venue ws handlers** (extend `feed-handlers` with a `crypto` module + a
  second task): connect to Coinbase/Kraken/Binance public market-data websockets
  (no auth for md), subscribe best-bid/offer for the registry crypto instruments
  (venue symbols from `instruments.yaml`), normalize each venue's quote -> a
  `Quote` on `md.quotes.v1` with the venue's `Source` (COINBASE/BINANCE/KRAKEN).
  Reuse the hardening (timed handshake, 1->30s backoff, resubscribe). Frames
  capturable via R1's format (source = venue) for golden tests.
- **Mid computation** (`crates/marketdata` pure module `crypto_mid.rs`):
  given the latest venue quote per venue (with a staleness bound) and the
  USDT/USD rate for Binance folding, compute a size-weighted global mid across
  fresh venues; require >=2 of 3 (quorum) else emit nothing; `venue_deviation_bps`
  = deviation of the Alpaca crypto venue quote vs the global mid; `venue_count`
  = quorum size. All decimal, never float. Unit-tested (weighting, quorum gate,
  USDT fold, staleness eviction).
- **Consolidator task**: a `crypto_mid` task in `consolidator` (peer to the bar
  aggregator) consuming `md.quotes.v1`, keeping the latest quote per
  (instrument, venue), and producing `CryptoMid` on `md.crypto_mid.v1`.
  Venue quotes ride `md.quotes.v1` (Source already distinguishes venues;
  additive, no new topic).

Verify: unit tests on the mid math + quorum + fold; parse tests per venue with
representative frames; workspace gate.

---

## R4 — feed-handler REST gap backfill  (branch `phase-1-rest-backfill`)

PLAN task (finishes the `[~]` feed-handlers item): "REST backfill on gaps".
LESSONS: pace outbound broker calls client-side (paper ~ 200 req/min).

- Detect gaps via per-source `seq` discontinuity; on reconnect, fetch the
  missing window via Alpaca's REST trades endpoint
  (`/v2/stocks/{sym}/trades?start=&end=`), normalize through the SAME
  `normalize_trade`, produce onto `md.trades.v1` (still `Source::AlpacaSip`;
  overlap absorbed downstream by the Timescale writer's ON CONFLICT).
- Client-side pacing: a cancellation-safe min-interval gate on outbound REST
  calls (`REST_MIN_INTERVAL_MS`, default ~300ms ~= 200/min).
- `crates/marketdata`: parse Alpaca REST trades response (quoted-string money)
  -> `Vec<Trade>` (reuse decimal/time helpers). Unit-tested with a recorded REST
  JSON body.
- Backfill trigger + pacing gate unit-tested; the live fetch is a smoke test
  (needs paper creds — flag if not runnable offline).

Verify: unit tests (parse + pacing + gap detection); workspace gate.

---

## R5 — Real fixture capture + golden replay test #1  (branch `phase-1-golden`)

PLAN tasks: "Fixture capture" + "Golden replay test #1 wired into CI".
Milestone: replaying a recorded day yields byte-identical candles every run.

- **Capture REAL frames** (never hand-written): run the feed handler with
  `CAPTURE_PATH` set against Alpaca's 24/7 **crypto** stream
  (`wss://stream.data.alpaca.markets/v1beta3/crypto/us`, same `T:"t"` trade
  shape, registry resolves `BTC/USD`->`BTC-USD.X`) -> genuine wire frames now,
  regardless of equity market hours. Save a short capture as a committed fixture
  under `tests/fixtures/` (NDJSON). Per LESSONS, the no-`event_id` `accepted`
  trade_update and slashless crypto fill belong to the order stream — defer those
  to phase 2 if no live order path exists yet (note it); the capture mechanism is
  ready.
- **Golden replay test**: replays the fixture through `decode_trade_batch` +
  `marketdata::bars::Aggregator` and asserts the emitted 1m bars byte-match a
  committed golden `expected_bars.json`. The golden output is DERIVED from the
  captured real frames by the deterministic aggregator, then frozen — not
  hand-authored. Runs offline in `cargo test` (no broker). Part of `cargo test
  --workspace`, so CI runs it.
- If live capture is unreachable from this env, capture once locally, commit the
  fixture, and the test replays the committed bytes — deterministic and offline
  thereafter.

Verify: the golden test passes offline and is in `cargo test --workspace`;
document the capture provenance (source, when, symbol) beside the fixture.

---

## Notes / risks
- Equity golden fixtures need market-hours capture; crypto (24/7) unblocks a real
  fixture now — R5 uses crypto for the first golden test.
- Order-stream fixtures (no-`event_id` trade_update, slashless fill) belong with
  the phase-2 order path; capture-mechanism is ready, defer the actual order
  fixtures if there is no live order path in phase 1.
- Any task needing live paper creds/market hours that can't run offline is built
  + unit-tested, with the live smoke flagged for the user.
